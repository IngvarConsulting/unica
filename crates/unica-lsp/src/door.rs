//! Цикл двери: кадры LSP от редактора, сессия и запросы к демону.

use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use unica_daemon_protocol::client_v5::{V5DaemonClient, V5DaemonProcessOwner, V5LspExchangeError};
use unica_daemon_protocol::protocol_v5::V5EndpointRecord;
use unica_lsp_contract::protocol::{
    V5LspCall, V5LspContentChange, V5LspDiagnostic, V5LspFailure, V5LspMessageLevel,
    V5LspNotification, V5LspOpening, V5LspOutcome, V5LspPosition, V5LspRange,
    V5LspServerNotification, V5LspSessionId, V5LspSeverity, V5LspTextSync, V5LspWorkspaceFolder,
};
use unica_lsp_contract::protocol::{V5LspCompletionData, V5LspCompletionItem, V5LspCompletionKind};

use crate::progress::WorkDoneProgress;

/// Бюджет запроса на полосе демона.
// resource-limit: lsp.call-budget
// class: deadline
// unit: ms
// scope: request
// value: 5000
// resource: Бюджет одного запроса редактора на полосе LSP демона.
// status: unproven
// origin: #2173
// problem: неизвестно
// on-reach: работа запроса отменяется, при окончательном тайм-ауте редактор получает 10007
// issue: #2173
pub const LSP_CALL_BUDGET: Duration = Duration::from_secs(5);
/// Запас на обмен поверх бюджета запроса.
pub const LSP_EXCHANGE_MARGIN: Duration = Duration::from_secs(1);
/// Срок обмена сессии: открытие, уведомление, закрытие.
/// Above the daemon's own budget for these steps (7 s), so the daemon
/// answers, even with a refusal, before the frontend gives up.
// resource-limit: lsp.session-exchange-timeout
// class: deadline
// unit: ms
// scope: session
// value: 8000
// resource: Срок обмена сессии LSP с демоном: открытие, уведомление о документе, закрытие.
// status: unproven
// origin: #2173
// problem: неизвестно
// on-reach: initialize отвечает RequestFailed; сбой уведомления завершает `unica lsp` с кодом 1
// issue: #2173
pub const LSP_SESSION_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(8);
/// Ожидание уведомлений демона одним опросом.
// resource-limit: lsp.poll-wait
// class: deadline
// unit: ms
// scope: request
// value: 2000
// resource: Ожидание уведомлений демона одним опросом frontend LSP.
// status: unproven
// origin: #2173
// problem: неизвестно
// on-reach: опрос возвращает пустой список и повторяется
// issue: #2173
pub const LSP_POLL_WAIT_MS: u64 = 2_000;
/// Подряд неудавшихся опросов, после которых сессия считается потерянной.
// resource-limit: lsp.poll-failures
// class: retry
// unit: count
// scope: session
// value: 3
// resource: Подряд потерянных обменов опроса уведомлений, после которых frontend LSP считает сессию потерянной.
// status: unproven
// origin: #2173
// problem: неизвестно
// on-reach: `unica lsp` пишет причину в stderr и завершается с кодом 1; редактор перезапускает сервер
// issue: #2173
pub const MAX_LSP_POLL_FAILURES: u32 = 3;
/// Запросов редактора, ждущих ответа демона.
// resource-limit: lsp.frontend-requests-in-flight
// class: concurrency
// unit: count
// scope: session
// value: 32
// resource: Запросов редактора, одновременно ждущих ответа демона в одном соединении LSP.
// status: unproven
// origin: #2173
// problem: неизвестно
// on-reach: новый запрос сразу получает RequestFailed с кодом unica: lsp_busy
// issue: #2173
pub const MAX_LSP_REQUESTS_IN_FLIGHT: usize = 32;

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const SERVER_NOT_INITIALIZED: i64 = -32002;
pub const REQUEST_FAILED: i64 = -32803;
pub const CONTENT_MODIFIED: i64 = -32801;
pub const REQUEST_CANCELLED: i64 = -32800;

const DOCUMENT_UNKNOWN: i64 = 10000;
const POSITION_INVALID: i64 = 10001;
const OPERATION_TIMED_OUT: i64 = 10007;
const UNAVAILABLE: i64 = 10008;

/// Called once the daemon no longer serves this connection's session.
pub type SessionLost = Arc<dyn Fn() + Send + Sync>;

/// Обслужить одно соединение редактора до `exit` или конца ввода.
/// Возвращает код выхода процесса.
pub fn serve(
    input: impl BufRead,
    output: impl Write + Send + 'static,
    client: Arc<V5DaemonClient>,
    session_lost: SessionLost,
) -> i32 {
    serve_frontend(input, Frontend::new(output, client, session_lost))
}

/// Обслужить тестовый stdio-поток с управляемой границей завершения worker.
/// Вызывают только тесты `unica-daemon` через `test_support`; в собственных
/// тестах крейта её нет, поэтому `cfg(test)` сделал бы её мёртвым кодом.
#[cfg(feature = "test-support")]
pub fn serve_with_worker_hook(
    input: impl BufRead,
    output: impl Write + Send + 'static,
    client: Arc<V5DaemonClient>,
    session_lost: SessionLost,
    worker_hook: WorkerHook,
) -> i32 {
    let mut frontend = Frontend::new(output, client, session_lost);
    frontend.worker_hook = Some(worker_hook);
    serve_frontend(input, frontend)
}

fn serve_frontend(mut input: impl BufRead, mut frontend: Frontend) -> i32 {
    let code = loop {
        let body = match crate::codec::read_message(&mut input) {
            Ok(Some(body)) => body,
            // A closed input without `exit` is an editor that went away.
            Ok(None) => break 1,
            Err(error) => {
                eprintln!("unica lsp input is not a valid LSP stream: {error}");
                break 1;
            }
        };
        match frontend.handle(&body) {
            Flow::Continue => {}
            Flow::Exit(code) => break code,
            Flow::Fail(error) => {
                eprintln!("unica lsp lost its daemon session: {error}");
                break 1;
            }
        }
    };
    frontend.end();
    code
}

pub type Output = Arc<Mutex<Box<dyn Write + Send>>>;

pub struct Frontend {
    client: Arc<V5DaemonClient>,
    session_lost: SessionLost,
    output: Output,
    phase: Phase,
    snippet_support: bool,
    in_flight: InFlight,
    next_request: u64,
    /// Documents whose text the daemon lost track of. Requests about them
    /// are refused until the editor opens them again.
    unsynced: std::collections::HashSet<String>,
    /// Work done progress tokens of this editor.
    progress: Arc<WorkDoneProgress>,
    #[cfg(any(test, feature = "test-support"))]
    worker_hook: Option<WorkerHook>,
}

/// Границы завершения запроса для детерминированных тестов двери.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WorkerStage {
    BeforePendingRemoval,
    AfterPendingRemoval,
}
/// Наблюдение одного экземпляра frontend; аргумент — внутренний ticket.
#[cfg(any(test, feature = "test-support"))]
pub type WorkerHook = Arc<dyn Fn(u64, WorkerStage) + Send + Sync>;

pub enum Phase {
    Uninitialized,
    Running(Box<Session>),
    ShutDown,
}

pub struct Session {
    id: V5LspSessionId,
    locale: Option<unica_lsp_contract::protocol::V5LspLocale>,
    /// The connection that owns the session; it ends the session when it closes.
    anchor: V5DaemonProcessOwner,
    endpoint: V5EndpointRecord,
    poll_stop: Arc<AtomicBool>,
}

/// Editor requests waiting for the daemon, keyed by their JSON-RPC id.
/// Whoever removes an entry answers it, exactly once.
pub type InFlight = Arc<Mutex<HashMap<String, PendingRequest>>>;

pub struct PendingRequest {
    id: Value,
    request: u64,
    uri: Option<String>,
}

pub enum Flow {
    Continue,
    Exit(i32),
    Fail(String),
}

impl Frontend {
    fn new(
        output: impl Write + Send + 'static,
        client: Arc<V5DaemonClient>,
        session_lost: SessionLost,
    ) -> Self {
        Self {
            client,
            session_lost,
            output: Arc::new(Mutex::new(Box::new(output))),
            phase: Phase::Uninitialized,
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            next_request: 0,
            unsynced: std::collections::HashSet::new(),
            progress: Arc::new(WorkDoneProgress::new(false)),
            snippet_support: false,
            #[cfg(any(test, feature = "test-support"))]
            worker_hook: None,
        }
    }
    fn handle(&mut self, body: &[u8]) -> Flow {
        let Ok(message) = serde_json::from_slice::<Value>(body) else {
            self.send(error_response(
                Value::Null,
                PARSE_ERROR,
                "message is not JSON",
            ));
            return Flow::Continue;
        };
        let method = message.get("method").and_then(Value::as_str);
        let id = message.get("id").cloned();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match (method, id) {
            (Some(method), Some(id)) => self.request(method, id, params),
            (Some(method), None) => self.notification(method, params),
            // Answers to server requests: a created progress token lets its
            // waiting progress go; other answers need nothing.
            (None, Some(id))
                if message.get("result").is_some() || message.get("error").is_some() =>
            {
                let created = message.get("error").is_none();
                for waiting in self.progress.answered(&id, created).unwrap_or_default() {
                    self.send(waiting);
                }
                Flow::Continue
            }
            (None, id) => {
                self.send(error_response(
                    id.unwrap_or(Value::Null),
                    INVALID_REQUEST,
                    "message has no method",
                ));
                Flow::Continue
            }
        }
    }

    fn request(&mut self, method: &str, id: Value, params: Value) -> Flow {
        match (&self.phase, method) {
            (Phase::Uninitialized, "initialize") => return self.initialize(id, &params),
            (_, "initialize") => {
                self.send(error_response(id, INVALID_REQUEST, "already initialized"));
            }
            (Phase::Uninitialized, _) => {
                self.send(error_response(
                    id,
                    SERVER_NOT_INITIALIZED,
                    "server is not initialized",
                ));
            }
            (Phase::ShutDown, _) => {
                self.send(error_response(id, INVALID_REQUEST, "server is shut down"));
            }
            (Phase::Running(_), "shutdown") => {
                self.close_session();
                self.phase = Phase::ShutDown;
                self.send(json!({"jsonrpc": "2.0", "id": id, "result": null}));
            }
            (
                Phase::Running(_),
                "textDocument/hover"
                | "textDocument/definition"
                | "textDocument/references"
                | "textDocument/signatureHelp",
            ) => match position_call(method, &params) {
                Some(call) => self.dispatch(id, call),
                None => self.send(error_response(
                    id,
                    INVALID_PARAMS,
                    "invalid position params",
                )),
            },
            (Phase::Running(_), "textDocument/completion") => {
                match position_call(method, &params) {
                    Some(call) => self.dispatch(id, call),
                    None => self.send(error_response(
                        id,
                        INVALID_PARAMS,
                        "invalid completion params",
                    )),
                }
            }
            (Phase::Running(_), "unica/expressionCompletion" | "unica/expressionHover") => {
                match position_call(method, &params).filter(call_is_valid) {
                    Some(call) => self.dispatch(id, call),
                    None => self.send(error_response(
                        id,
                        INVALID_PARAMS,
                        "invalid expression params",
                    )),
                }
            }
            (Phase::Running(_), "completionItem/resolve") => {
                match completion_item(&params).map(|item| V5LspCall::CompletionResolve {
                    item: Box::new(item),
                }) {
                    Some(call) if call_is_valid(&call) => self.dispatch(id, call),
                    // An item this server did not give is answered as it came.
                    _ => self.send(json!({"jsonrpc": "2.0", "id": id, "result": params})),
                }
            }
            (Phase::Running(_), "textDocument/documentSymbol") => match document_uri(&params) {
                Some(uri) => self.dispatch(id, V5LspCall::DocumentSymbol { uri }),
                None => self.send(error_response(
                    id,
                    INVALID_PARAMS,
                    "invalid document symbol params",
                )),
            },
            (Phase::Running(_), "textDocument/semanticTokens/full") => {
                match document_uri(&params) {
                    Some(uri) => self.dispatch(id, V5LspCall::SemanticTokens { uri }),
                    None => self.send(error_response(
                        id,
                        INVALID_PARAMS,
                        "invalid semantic token params",
                    )),
                }
            }
            (Phase::Running(_), "textDocument/diagnostic") => match document_uri(&params) {
                Some(uri) => self.dispatch(id, V5LspCall::Diagnostic { uri }),
                None => self.send(error_response(
                    id,
                    INVALID_PARAMS,
                    "invalid diagnostic params",
                )),
            },
            (Phase::Running(_), "workspace/textDocumentContent") => {
                match params.get("uri").and_then(Value::as_str) {
                    Some(uri) => self.dispatch(
                        id,
                        V5LspCall::TextDocumentContent {
                            uri: uri.to_owned(),
                        },
                    ),
                    None => self.send(error_response(id, INVALID_PARAMS, "invalid content params")),
                }
            }
            (Phase::Running(_), _) => {
                self.send(error_response(
                    id,
                    METHOD_NOT_FOUND,
                    "method is not supported",
                ));
            }
        }
        Flow::Continue
    }

    fn notification(&mut self, method: &str, params: Value) -> Flow {
        match method {
            "exit" => {
                let code = if matches!(self.phase, Phase::ShutDown) {
                    0
                } else {
                    1
                };
                Flow::Exit(code)
            }
            "$/cancelRequest" => {
                if let Some(id) = params.get("id") {
                    self.withdraw(&request_key(id), REQUEST_CANCELLED, "request cancelled");
                }
                Flow::Continue
            }
            "workspace/didChangeWatchedFiles" => {
                let Some(changes) = params.get("changes").and_then(Value::as_array) else {
                    return Flow::Continue;
                };
                for uri in changes.iter().filter_map(watched_project_declaration) {
                    let notification = V5LspNotification::ProjectDeclarationChanged {
                        uri: uri.to_owned(),
                    };
                    if notification.validate().is_ok() {
                        match self.forward(notification) {
                            Flow::Continue => {}
                            terminal => return terminal,
                        }
                    }
                }
                Flow::Continue
            }
            "textDocument/didOpen" | "textDocument/didChange" | "textDocument/didClose" => {
                let Phase::Running(_) = self.phase else {
                    return Flow::Continue;
                };
                let notification = document_notification(method, &params)
                    .filter(|notification| notification.validate().is_ok());
                let Some(notification) = notification else {
                    return self.forget_document(&params);
                };
                if !matches!(notification, V5LspNotification::DidOpen { .. }) {
                    // A request about an older version would answer about a
                    // state the editor no longer has.
                    self.withdraw_document(notification.document_uri());
                }
                if !matches!(notification, V5LspNotification::DidChange { .. }) {
                    // Opening sends the whole text again; closing ends it.
                    self.unsynced.remove(notification.document_uri());
                }
                self.forward(notification)
            }
            _ => Flow::Continue,
        }
    }

    fn initialize(&mut self, id: Value, params: &Value) -> Flow {
        let deadline = Instant::now() + LSP_SESSION_EXCHANGE_TIMEOUT;
        let refresh = params
            .pointer("/capabilities/workspace/diagnostics/refreshSupport")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.snippet_support = params
            .pointer("/capabilities/textDocument/completion/completionItem/snippetSupport")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.progress = Arc::new(WorkDoneProgress::new(
            params
                .pointer("/capabilities/window/workDoneProgress")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        ));
        let locale = params
            .get("locale")
            .and_then(Value::as_str)
            .and_then(client_locale);
        let opened = self
            .client
            .connect_peer_before(deadline)
            .map_err(|error| V5LspExchangeError::Transport(error.to_string()))
            .and_then(|mut anchor| {
                let (session, opening) =
                    anchor.lsp_open_before(workspace_folders(params), refresh, locale, deadline)?;
                Ok((anchor, session, opening))
            });
        let (anchor, session, opening) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                self.send(error_response(
                    id,
                    REQUEST_FAILED,
                    &exchange_message(&error),
                ));
                return Flow::Continue;
            }
        };
        let poll_stop = Arc::new(AtomicBool::new(false));
        spawn_poller(
            Arc::clone(&self.client),
            session.clone(),
            Arc::clone(&self.output),
            Arc::clone(&poll_stop),
            Arc::clone(&self.session_lost),
            refresh,
            Arc::clone(&self.progress),
        );
        self.phase = Phase::Running(Box::new(Session {
            id: session,
            locale,
            endpoint: anchor.control_endpoint(),
            anchor,
            poll_stop,
        }));
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "capabilities": capabilities_json(opening),
                "serverInfo": {"name": "unica", "version": env!("CARGO_PKG_VERSION")},
            }
        }));
        Flow::Continue
    }

    fn dispatch(&mut self, id: Value, mut call: V5LspCall) {
        if call
            .document_uri()
            .is_some_and(|uri| self.unsynced.contains(uri))
        {
            self.send(error_response(
                id,
                CONTENT_MODIFIED,
                "document is out of sync",
            ));
            return;
        }
        let Phase::Running(session) = &self.phase else {
            return;
        };
        if let V5LspCall::Completion { locale, .. } = &mut call {
            *locale = session.locale;
        }
        let key = request_key(&id);
        self.next_request += 1;
        let request = self.next_request;
        {
            let mut in_flight = lock(&self.in_flight);
            if in_flight.len() >= MAX_LSP_REQUESTS_IN_FLIGHT || in_flight.contains_key(&key) {
                drop(in_flight);
                self.send(error_response(id, REQUEST_FAILED, "unica: lsp_busy"));
                return;
            }
            in_flight.insert(
                key.clone(),
                PendingRequest {
                    id,
                    request,
                    uri: call.document_uri().map(str::to_owned),
                },
            );
        }
        let endpoint = session.endpoint.clone();
        let session = session.id.clone();
        let in_flight = Arc::clone(&self.in_flight);
        let output = Arc::clone(&self.output);
        let worker_key = key.clone();
        let snippet_support = self.snippet_support;
        #[cfg(any(test, feature = "test-support"))]
        let worker_hook = self.worker_hook.clone();
        let spawned = thread::Builder::new()
            .name("unica-lsp-request".into())
            .spawn(move || {
                let still_pending = || {
                    lock(&in_flight)
                        .get(&worker_key)
                        .is_some_and(|pending| pending.request == request)
                };
                let answer = call_daemon(
                    &endpoint,
                    &session,
                    request,
                    call,
                    snippet_support,
                    still_pending,
                );
                #[cfg(any(test, feature = "test-support"))]
                if let Some(hook) = &worker_hook {
                    hook(request, WorkerStage::BeforePendingRemoval);
                }
                let pending = {
                    let mut in_flight = lock(&in_flight);
                    if in_flight
                        .get(&worker_key)
                        .is_some_and(|pending| pending.request == request)
                    {
                        in_flight.remove(&worker_key)
                    } else {
                        None
                    }
                };
                if let Some(pending) = pending {
                    write(&output, &answer(pending.id));
                }
                #[cfg(any(test, feature = "test-support"))]
                if let Some(hook) = &worker_hook {
                    hook(request, WorkerStage::AfterPendingRemoval);
                }
            });
        if spawned.is_err() {
            self.withdraw(&key, REQUEST_FAILED, "unica: lsp_unavailable");
        }
    }

    /// Answer a waiting request with `code` and stop its work in the daemon.
    fn withdraw(&self, key: &str, code: i64, message: &str) {
        let Some(pending) = lock(&self.in_flight).remove(key) else {
            return;
        };
        self.send(error_response(pending.id, code, message));
        self.cancel_in_daemon(pending.request);
    }

    fn withdraw_document(&self, uri: &str) {
        let keys = lock(&self.in_flight)
            .iter()
            .filter(|(_, pending)| pending.uri.as_deref() == Some(uri))
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        for key in keys {
            self.withdraw(&key, CONTENT_MODIFIED, "document changed");
        }
    }

    fn cancel_in_daemon(&self, request: u64) {
        let Phase::Running(session) = &self.phase else {
            return;
        };
        let (endpoint, id) = (session.endpoint.clone(), session.id.clone());
        let _ = thread::Builder::new()
            .name("unica-lsp-cancel".into())
            .spawn(move || {
                let _ = V5DaemonProcessOwner::lsp_cancel_at_endpoint(endpoint, &id, request);
            });
    }

    /// A document notification the daemon would not take. Its requests are
    /// withdrawn and the daemon drops the document, so no answer is given
    /// about a text the editor no longer has; the session itself stays.
    fn forget_document(&mut self, params: &Value) -> Flow {
        let Some(uri) = document_uri(params) else {
            return Flow::Continue;
        };
        eprintln!("unica lsp ignored a document notification it cannot pass on");
        self.withdraw_document(&uri);
        self.unsynced.insert(uri.clone());
        let close = V5LspNotification::DidClose { uri };
        if close.validate().is_err() {
            return Flow::Continue;
        }
        self.forward(close)
    }

    fn forward(&mut self, notification: V5LspNotification) -> Flow {
        let Phase::Running(session) = &mut self.phase else {
            return Flow::Continue;
        };
        let changed = match &notification {
            V5LspNotification::DidOpen { uri, .. } | V5LspNotification::DidChange { uri, .. } => {
                Some(uri.clone())
            }
            V5LspNotification::DidClose { .. }
            | V5LspNotification::ProjectDeclarationChanged { .. } => None,
        };
        let deadline = Instant::now() + LSP_SESSION_EXCHANGE_TIMEOUT;
        match session
            .anchor
            .lsp_notify_before(&session.id, notification, deadline)
        {
            Ok(()) => Flow::Continue,
            // The daemon refused this document; the session stays. A refused
            // change leaves the daemon's buffer behind the editor's text, so
            // the document is dropped there rather than answered from it.
            Err(V5LspExchangeError::Refused(failure))
                if failure != V5LspFailure::SessionUnknown =>
            {
                // The daemon closed the document on its side.
                if let Some(uri) = changed {
                    self.withdraw_document(&uri);
                    self.unsynced.insert(uri);
                }
                Flow::Continue
            }
            Err(error) => Flow::Fail(exchange_message(&error)),
        }
    }

    fn close_session(&mut self) {
        if !matches!(self.phase, Phase::Running(_)) {
            return;
        }
        let keys = lock(&self.in_flight).keys().cloned().collect::<Vec<_>>();
        for key in keys {
            self.withdraw(&key, REQUEST_CANCELLED, "server is shutting down");
        }
        let Phase::Running(session) = &mut self.phase else {
            return;
        };
        session.poll_stop.store(true, Ordering::Release);
        let deadline = Instant::now() + LSP_SESSION_EXCHANGE_TIMEOUT;
        let _ = session.anchor.lsp_close_before(&session.id, deadline);
    }

    /// Leave the daemon: closing the anchor ends the session there too.
    fn end(&mut self) {
        self.close_session();
        self.phase = Phase::ShutDown;
    }

    fn send(&self, message: Value) {
        write(&self.output, &message);
    }
}

pub fn call_daemon(
    endpoint: &V5EndpointRecord,
    session: &V5LspSessionId,
    request: u64,
    call: V5LspCall,
    snippet_support: bool,
    still_pending: impl Fn() -> bool,
) -> impl FnOnce(Value) -> Value {
    let is_completion_or_hover =
        matches!(call, V5LspCall::Completion { .. } | V5LspCall::Hover { .. });
    let deadline = Instant::now() + LSP_CALL_BUDGET + LSP_EXCHANGE_MARGIN;
    let outcome = request_peer(endpoint, deadline, &still_pending).and_then(|mut peer| {
        if !still_pending() {
            return Ok(V5LspOutcome::Cancelled {});
        }
        let budget = deadline
            .saturating_duration_since(Instant::now())
            .saturating_sub(LSP_EXCHANGE_MARGIN)
            .min(LSP_CALL_BUDGET);
        if budget.as_millis() == 0 {
            return Ok(V5LspOutcome::Failed {
                failure: V5LspFailure::DeadlineExceeded,
            });
        }
        peer.lsp_call_before(session, request, budget.as_millis() as u64, call, deadline)
            .map_err(|error| (REQUEST_FAILED, exchange_message(&error)))
    });
    move |id| match outcome {
        Ok(V5LspOutcome::Hover { contents, range }) => {
            let result = contents.map(|value| {
                let mut hover = json!({"contents": {"kind": "markdown", "value": value}});
                if let Some(range) = range {
                    hover["range"] = json!(range);
                }
                hover
            });
            json!({"jsonrpc": "2.0", "id": id, "result": result})
        }
        Ok(V5LspOutcome::DocumentSymbols { symbols }) => {
            json!({"jsonrpc":"2.0","id":id,"result":symbols})
        }
        Ok(V5LspOutcome::SemanticTokens { data }) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {"data": data},
        }),
        Ok(V5LspOutcome::Text { text }) => {
            let rev = unica_source_contract::read::module_text_revision(text.as_bytes());
            json!({"jsonrpc": "2.0", "id": id, "result": {"text": text, "rev": rev}})
        }
        Ok(V5LspOutcome::CompletionList {
            incomplete,
            items,
            unfiltered_item_count,
        }) => {
            let mut result = json!({
                "isIncomplete": incomplete,
                "items": items.iter().filter(|item| snippet_support || item.kind != V5LspCompletionKind::Snippet).map(|item| completion_item_json(item, snippet_support)).collect::<Vec<_>>(),
            });
            if let Some(count) = unfiltered_item_count {
                result["unicaUnfilteredItemCount"] = json!(count);
            }
            json!({"jsonrpc": "2.0", "id": id, "result": result})
        }
        Ok(V5LspOutcome::SignatureHelp { signature }) => {
            let result = signature.map(|signature| {
                let signatures: Vec<_> = signature
                    .signatures
                    .into_iter()
                    .map(|variant| json!(variant))
                    .collect();
                json!({
                    "signatures": signatures,
                    "activeSignature": signature.active_signature,
                    "activeParameter": signature.active_parameter
                })
            });
            json!({"jsonrpc": "2.0", "id": id, "result": result})
        }
        Ok(V5LspOutcome::CompletionItem { item }) => {
            json!({"jsonrpc": "2.0", "id": id, "result": completion_item_json(&item, snippet_support)})
        }
        Ok(V5LspOutcome::Locations { locations }) => {
            json!({"jsonrpc": "2.0", "id": id, "result": locations})
        }
        // Always a full report: an incomplete one must be asked anew, never
        // kept as unchanged.
        Ok(V5LspOutcome::Diagnostics { items }) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {"kind": "full", "items": items.iter().map(diagnostic_json).collect::<Vec<_>>()},
        }),
        Ok(V5LspOutcome::Cancelled {}) => {
            error_response(id, REQUEST_CANCELLED, "request cancelled")
        }
        Ok(V5LspOutcome::Failed {
            failure: V5LspFailure::NotSupported,
        }) => error_response(id, METHOD_NOT_FOUND, "method is not supported"),
        Ok(V5LspOutcome::Failed {
            failure: V5LspFailure::DocumentUnknown,
        }) if is_completion_or_hover => {
            error_response(id, DOCUMENT_UNKNOWN, "unica: lsp_document_unknown")
        }
        Ok(V5LspOutcome::Failed {
            failure: V5LspFailure::InvalidPosition,
        }) if is_completion_or_hover => {
            error_response(id, POSITION_INVALID, "unica: lsp_position_invalid")
        }
        Ok(V5LspOutcome::Failed {
            failure: V5LspFailure::InvalidPosition,
        }) => error_response(id, INVALID_PARAMS, "invalid expression or context position"),
        Ok(V5LspOutcome::Failed {
            failure: V5LspFailure::DeadlineExceeded,
        }) => error_response(id, OPERATION_TIMED_OUT, "unica: lsp_deadline_exceeded"),
        Ok(V5LspOutcome::Failed { failure }) => {
            error_response(id, REQUEST_FAILED, &failure_message(failure))
        }
        Err((code, message)) => error_response(id, code, &message),
    }
}

fn request_peer(
    endpoint: &V5EndpointRecord,
    deadline: Instant,
    still_pending: impl Fn() -> bool,
) -> Result<V5DaemonProcessOwner, (i64, String)> {
    let connect = || V5DaemonProcessOwner::connect_before(endpoint.clone(), deadline);
    match connect() {
        Ok(peer) => Ok(peer),
        Err(_) if Instant::now() >= deadline => Err((
            OPERATION_TIMED_OUT,
            failure_message(V5LspFailure::DeadlineExceeded),
        )),
        // A failed handshake cannot have delivered the LSP request.
        // The session and its open documents belong to this endpoint.
        Err(_) if still_pending() => {
            connect().map_err(|_| (UNAVAILABLE, failure_message(V5LspFailure::Unavailable)))
        }
        Err(_) => Err((REQUEST_FAILED, failure_message(V5LspFailure::Unavailable))),
    }
}

pub fn spawn_poller(
    client: Arc<V5DaemonClient>,
    session: V5LspSessionId,
    output: Output,
    stop: Arc<AtomicBool>,
    session_lost: SessionLost,
    refresh: bool,
    progress: Arc<WorkDoneProgress>,
) {
    let _ = thread::Builder::new()
        .name("unica-lsp-notifications".into())
        .spawn(move || {
            let mut peer: Option<V5DaemonProcessOwner> = None;
            let mut failures = 0;
            while !stop.load(Ordering::Acquire) {
                let deadline =
                    Instant::now() + Duration::from_millis(LSP_POLL_WAIT_MS) + LSP_EXCHANGE_MARGIN;
                let polled = match peer.as_mut() {
                    Some(owner) => owner.lsp_poll_before(&session, LSP_POLL_WAIT_MS, deadline),
                    None => client
                        .connect_peer_before(deadline)
                        .map_err(|error| V5LspExchangeError::Transport(error.to_string()))
                        .and_then(|owner| {
                            peer.insert(owner)
                                .lsp_poll_before(&session, LSP_POLL_WAIT_MS, deadline)
                        }),
                };
                if stop.load(Ordering::Acquire) {
                    return;
                }
                match polled {
                    Ok(items) => {
                        failures = 0;
                        for item in items {
                            if let V5LspServerNotification::AnalysisProgress {
                                token,
                                phase,
                                title,
                                message,
                            } = &item
                            {
                                for message in
                                    progress.stage(token, *phase, title.as_deref(), message)
                                {
                                    write(&output, &message);
                                }
                            } else if let Some(message) = server_notification_json(item, refresh) {
                                write(&output, &message);
                            }
                        }
                    }
                    // The daemon answered: this session is gone there.
                    Err(V5LspExchangeError::Refused(_) | V5LspExchangeError::Unexpected) => {
                        return session_lost();
                    }
                    // A lost exchange may be load; a fresh connection decides.
                    Err(V5LspExchangeError::Transport(_)) => {
                        peer = None;
                        failures += 1;
                        if failures >= MAX_LSP_POLL_FAILURES {
                            return session_lost();
                        }
                    }
                }
            }
        });
}

pub fn write(output: &Output, message: &Value) {
    let mut output = lock(output);
    if crate::codec::write_message(&mut *output, message).is_err() {
        // The editor stopped reading; its input end decides when we exit.
    }
}

pub fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn request_key(id: &Value) -> String {
    id.to_string()
}

pub fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

pub fn failure_message(failure: V5LspFailure) -> String {
    format!("unica: {}", failure_code(failure))
}

pub fn failure_code(failure: V5LspFailure) -> &'static str {
    match failure {
        V5LspFailure::NotSupported => "lsp_not_supported",
        V5LspFailure::SessionUnknown => "lsp_session_unknown",
        V5LspFailure::DuplicateRequest => "lsp_duplicate_request",
        V5LspFailure::Busy => "lsp_busy",
        V5LspFailure::DeadlineExceeded => "lsp_deadline_exceeded",
        V5LspFailure::Unavailable => "lsp_unavailable",
        V5LspFailure::WorkspaceUnavailable => "lsp_workspace_unavailable",
        V5LspFailure::InvalidPosition => "lsp_invalid_position",
        V5LspFailure::DocumentUnknown => "lsp_document_unknown",
        V5LspFailure::Incomplete => "lsp_answer_incomplete",
    }
}

pub fn exchange_message(error: &V5LspExchangeError) -> String {
    match error {
        V5LspExchangeError::Refused(failure) => failure_message(*failure),
        V5LspExchangeError::Transport(_) | V5LspExchangeError::Unexpected => {
            failure_message(V5LspFailure::Unavailable)
        }
    }
}

/// Возможности по готовности службы и пространство каждой рабочей папки
/// в `experimental.unica.workspaces`, в порядке папок `initialize`.
pub fn capabilities_json(opening: V5LspOpening) -> Value {
    let capabilities = opening.capabilities;
    let mut result = Map::new();
    result.insert("positionEncoding".into(), json!("utf-16"));
    let sync = match capabilities.text_document_sync {
        V5LspTextSync::None => None,
        V5LspTextSync::Full => Some(1),
        V5LspTextSync::Incremental => Some(2),
    };
    if let Some(change) = sync {
        result.insert(
            "textDocumentSync".into(),
            json!({"openClose": true, "change": change}),
        );
    }
    if capabilities.hover {
        result.insert("hoverProvider".into(), json!(true));
    }
    if capabilities.definition {
        result.insert("definitionProvider".into(), json!(true));
    }
    if capabilities.references {
        result.insert("referencesProvider".into(), json!(true));
    }
    if capabilities.signature_help {
        result.insert(
            "signatureHelpProvider".into(),
            json!({"triggerCharacters": ["(", ","], "retriggerCharacters": [")"]}),
        );
    }
    if capabilities.document_symbol {
        result.insert("documentSymbolProvider".into(), json!(true));
    }
    if capabilities.semantic_tokens {
        use unica_lsp_contract::protocol::{SEMANTIC_TOKEN_MODIFIERS, SEMANTIC_TOKEN_TYPES};
        result.insert("semanticTokensProvider".into(), json!({
            "legend": {"tokenTypes": SEMANTIC_TOKEN_TYPES, "tokenModifiers": SEMANTIC_TOKEN_MODIFIERS},
            "full": true,
        }));
    }
    if capabilities.completion {
        result.insert(
            "completionProvider".into(),
            json!({"triggerCharacters": [".", " ", "#"], "resolveProvider": true}),
        );
    }
    if capabilities.diagnostics {
        result.insert(
            "diagnosticProvider".into(),
            // A module's findings depend on other modules and the metadata.
            json!({"interFileDependencies": true, "workspaceDiagnostics": false}),
        );
    }
    if capabilities.text_document_content {
        result.insert(
            "workspace".into(),
            json!({"textDocumentContent": {"schemes": ["unica"]}}),
        );
    }
    let workspaces = opening
        .workspaces
        .into_iter()
        .map(|workspace| match (workspace.space, workspace.failure) {
            (Some(space), _) => json!({"folder": workspace.folder, "space": space}),
            (None, failure) => json!({
                "folder": workspace.folder,
                "failure": failure_code(failure.unwrap_or(V5LspFailure::Unavailable)),
            }),
        })
        .collect::<Vec<_>>();
    result.insert(
        "experimental".into(),
        json!({"unica": {"workspaces": workspaces}}),
    );
    Value::Object(result)
}

/// LSP `CompletionItemKind` of each kind.
pub const COMPLETION_KINDS: [(V5LspCompletionKind, u64); 10] = [
    (V5LspCompletionKind::Method, 2),
    (V5LspCompletionKind::Function, 3),
    (V5LspCompletionKind::Field, 5),
    (V5LspCompletionKind::Variable, 6),
    (V5LspCompletionKind::Class, 7),
    (V5LspCompletionKind::Module, 9),
    (V5LspCompletionKind::Property, 10),
    (V5LspCompletionKind::Keyword, 14),
    (V5LspCompletionKind::Snippet, 15),
    (V5LspCompletionKind::Struct, 22),
];

/// A completion item as LSP `CompletionItem`. Its document and method ride
/// in `data`, so `completionItem/resolve` finds the description.
pub fn completion_item_json(item: &V5LspCompletionItem, snippet_support: bool) -> Value {
    let kind = COMPLETION_KINDS
        .iter()
        .find(|(kind, _)| *kind == item.kind)
        .map_or(1, |(_, number)| *number);
    let mut json = json!({"label": item.label, "kind": kind, "sortText": item.sort_text});
    if item.kind == V5LspCompletionKind::Snippet {
        json["insertTextFormat"] = json!(2);
        // The generated edit already contains document indentation.
        json["insertTextMode"] = json!(1);
    }
    if let Some(filter) = &item.filter_text {
        json["filterText"] = json!(filter);
    }
    if let Some(detail) = &item.detail {
        json["detail"] = json!(detail);
    }
    if let Some(documentation) = &item.documentation {
        json["documentation"] = json!({"kind": "plaintext", "value": documentation});
    }
    if let Some(edit) = &item.text_edit {
        let new_text = match &edit.snippet_text {
            Some(snippet) if snippet_support => {
                json["insertTextFormat"] = json!(2);
                if snippet.contains('\n') {
                    json["insertTextMode"] = json!(1);
                }
                snippet
            }
            _ => &edit.new_text,
        };
        json["textEdit"] = json!({"range": edit.range, "newText": new_text});
    }
    if let Some(data) = &item.data {
        json["data"] = json!({
            "unicaDocument": data.uri,
            "method": data.method,
            "commonModule": data.common_module,
        });
        if let Some(owner) = &data.platform_owner {
            json["data"]["platformOwner"] = json!(owner);
        }
        if let Some(owner) = &data.applied_owner {
            json["data"]["appliedOwner"] = json!(owner);
        }
    }
    if let Some(recommendation) = &item.recommendation {
        json["data"]["unicaRecommendation"] = json!(recommendation);
    }
    json
}

/// The item an editor sends back to `completionItem/resolve`, if this
/// server gave it.
pub fn completion_item(params: &Value) -> Option<V5LspCompletionItem> {
    let number = params.get("kind")?.as_u64()?;
    let kind = COMPLETION_KINDS
        .iter()
        .find(|(_, known)| *known == number)?
        .0;
    let text = |name: &str| params.get(name).and_then(Value::as_str).map(str::to_owned);
    let data = params.get("data")?;
    Some(V5LspCompletionItem {
        label: text("label")?,
        filter_text: text("filterText"),
        kind,
        sort_text: text("sortText").unwrap_or_default(),
        recommendation: data
            .get("unicaRecommendation")
            .and_then(|value| serde_json::from_value(value.clone()).ok()),
        detail: text("detail"),
        documentation: None,
        // Some editors put the resolved item in place of the offered one: it
        // keeps the range it replaces.
        text_edit: params.get("textEdit").and_then(|edit| {
            let new_text = edit.get("newText")?.as_str()?.to_owned();
            Some(unica_lsp_contract::protocol::V5LspTextEdit {
                range: serde_json::from_value(edit.get("range")?.clone()).ok()?,
                snippet_text: (kind != V5LspCompletionKind::Snippet
                    && params.get("insertTextFormat").and_then(Value::as_u64) == Some(2))
                .then(|| new_text.clone()),
                new_text,
            })
        }),
        data: Some(V5LspCompletionData {
            applied_owner: data
                .get("appliedOwner")
                .and_then(Value::as_str)
                .map(str::to_owned),
            platform_owner: data
                .get("platformOwner")
                .and_then(Value::as_str)
                .map(str::to_owned),
            uri: data.get("unicaDocument")?.as_str()?.to_owned(),
            method: data.get("method")?.as_str()?.to_owned(),
            common_module: data
                .get("commonModule")
                .and_then(Value::as_str)
                .map(str::to_owned),
        }),
    })
}

pub fn call_is_valid(call: &V5LspCall) -> bool {
    unica_lsp_contract::protocol::validate_call(call).is_ok()
}

/// One finding as LSP `Diagnostic`, told by Unica.
pub fn diagnostic_json(item: &V5LspDiagnostic) -> Value {
    let severity = match item.severity {
        V5LspSeverity::Error => 1,
        V5LspSeverity::Warning => 2,
        V5LspSeverity::Information => 3,
        V5LspSeverity::Hint => 4,
    };
    let mut diagnostic = json!({
        "range": item.range,
        "severity": severity,
        "code": item.code,
        "source": "unica",
        "message": item.message,
    });
    // The incomplete answer's marker names its reasons as codes, so the
    // editor shows them without reading the message.
    if !item.reasons.is_empty() {
        diagnostic["data"] = json!({"reasons": item.reasons});
    }
    diagnostic
}

/// A notification of the daemon as the editor's message. A diagnostics
/// refresh is a server request the editor answers; a client that declared no
/// refresh support asks for findings again by itself, on its own events.
pub fn server_notification_json(
    notification: V5LspServerNotification,
    refresh: bool,
) -> Option<Value> {
    static REFRESHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    Some(match notification {
        V5LspServerNotification::DiagnosticsRefresh {} => {
            if !refresh {
                return None;
            }
            let id = REFRESHES.fetch_add(1, Ordering::Relaxed);
            json!({
                "jsonrpc": "2.0",
                "id": format!("unica-refresh-{id}"),
                "method": "workspace/diagnostic/refresh",
            })
        }
        // Progress needs its token created first: the poller sends it.
        V5LspServerNotification::AnalysisProgress { .. } => return None,
        V5LspServerNotification::LogMessage { level, message } => {
            let kind = match level {
                V5LspMessageLevel::Error => 1,
                V5LspMessageLevel::Warning => 2,
                V5LspMessageLevel::Info => 3,
            };
            json!({
                "jsonrpc": "2.0",
                "method": "window/logMessage",
                "params": {"type": kind, "message": message},
            })
        }
    })
}

pub fn workspace_folders(params: &Value) -> Vec<V5LspWorkspaceFolder> {
    if let Some(folders) = params.get("workspaceFolders").and_then(Value::as_array) {
        return folders
            .iter()
            .filter_map(|folder| {
                Some(V5LspWorkspaceFolder {
                    uri: folder.get("uri")?.as_str()?.to_owned(),
                    name: folder
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                })
            })
            .collect();
    }
    // An editor without workspace folders names one root.
    params
        .get("rootUri")
        .and_then(Value::as_str)
        .map(|uri| {
            vec![V5LspWorkspaceFolder {
                uri: uri.to_owned(),
                name: uri.rsplit('/').next().unwrap_or_default().to_owned(),
            }]
        })
        .unwrap_or_default()
}

pub fn document_uri(params: &Value) -> Option<String> {
    Some(params.get("textDocument")?.get("uri")?.as_str()?.to_owned())
}

pub fn position(value: &Value) -> Option<V5LspPosition> {
    Some(V5LspPosition {
        line: u32::try_from(value.get("line")?.as_u64()?).ok()?,
        character: u32::try_from(value.get("character")?.as_u64()?).ok()?,
    })
}

/// A request about one position of a document.
pub fn position_call(method: &str, params: &Value) -> Option<V5LspCall> {
    let uri = document_uri(params)?;
    let position = position(params.get("position")?)?;
    match method {
        "textDocument/hover" => Some(V5LspCall::Hover { uri, position }),
        "textDocument/definition" => Some(V5LspCall::Definition { uri, position }),
        "textDocument/references" => Some(V5LspCall::References {
            uri,
            position,
            include_declaration: params
                .pointer("/context/includeDeclaration")
                .map_or(Some(true), Value::as_bool)?,
        }),
        "textDocument/signatureHelp" => Some(V5LspCall::SignatureHelp { uri, position }),
        "textDocument/completion" => Some(V5LspCall::Completion {
            uri,
            position,
            locale: None,
            filter_prefix: params
                .get("unicaFilterPrefix")
                .and_then(Value::as_str)
                .filter(|prefix| !prefix.is_empty() && prefix.len() <= 128)
                .map(str::to_owned),
        }),
        "unica/expressionCompletion" | "unica/expressionHover" => {
            let context_line = u32::try_from(params.get("contextLine")?.as_u64()?).ok()?;
            let expression = params.get("expression")?.as_str()?.to_owned();
            if method == "unica/expressionCompletion" {
                Some(V5LspCall::ExpressionCompletion {
                    uri,
                    context_line,
                    expression,
                    position,
                })
            } else {
                Some(V5LspCall::ExpressionHover {
                    uri,
                    context_line,
                    expression,
                    position,
                })
            }
        }
        _ => None,
    }
}

fn client_locale(locale: &str) -> Option<unica_lsp_contract::protocol::V5LspLocale> {
    use unica_lsp_contract::protocol::V5LspLocale;
    match locale.split('-').next()?.to_ascii_lowercase().as_str() {
        "ru" => Some(V5LspLocale::Ru),
        "en" => Some(V5LspLocale::En),
        _ => None,
    }
}

fn watched_project_declaration(change: &Value) -> Option<&str> {
    if !matches!(change.get("type")?.as_u64()?, 1..=3) {
        return None;
    }
    let uri = change.get("uri")?.as_str()?;
    (uri.starts_with("file:") && uri.ends_with("/v8project.yaml")).then_some(uri)
}

pub fn document_notification(method: &str, params: &Value) -> Option<V5LspNotification> {
    let document = params.get("textDocument")?;
    let uri = document.get("uri")?.as_str()?.to_owned();
    let version = || i32::try_from(document.get("version")?.as_i64()?).ok();
    match method {
        "textDocument/didOpen" => Some(V5LspNotification::DidOpen {
            uri,
            language_id: document.get("languageId")?.as_str()?.to_owned(),
            version: version()?,
            text: document.get("text")?.as_str()?.to_owned(),
        }),
        "textDocument/didChange" => Some(V5LspNotification::DidChange {
            uri,
            version: version()?,
            changes: params
                .get("contentChanges")?
                .as_array()?
                .iter()
                .map(|change| {
                    let range = match change.get("range") {
                        Some(range) => Some(V5LspRange {
                            start: position(range.get("start")?)?,
                            end: position(range.get("end")?)?,
                        }),
                        None => None,
                    };
                    Some(V5LspContentChange {
                        range,
                        text: change.get("text")?.as_str()?.to_owned(),
                    })
                })
                .collect::<Option<Vec<_>>>()?,
        }),
        "textDocument/didClose" => Some(V5LspNotification::DidClose { uri }),
        _ => None,
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use std::io::BufReader;
    use std::net::{Ipv4Addr, TcpListener};
    use std::sync::mpsc;
    use unica_daemon_protocol::identity::CoreIdentity;
    use unica_daemon_protocol::protocol_v5::{V5HandshakeServerResponse, V5ServerResponse};

    #[derive(Clone, Copy)]
    enum Peer {
        FailedHandshake,
        Answer,
        LostResponse,
    }

    fn run_request(peers: &[Peer]) -> Value {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let endpoint = V5EndpointRecord::new(
            CoreIdentity::production_v5(),
            listener.local_addr().unwrap().port(),
        )
        .unwrap();
        let ready = V5HandshakeServerResponse::ready(&endpoint);
        let (finished, attempts) = mpsc::channel();
        let script = peers.to_vec();
        thread::spawn(move || {
            for action in script {
                let (socket, _) = listener.accept().unwrap();
                if !matches!(action, Peer::FailedHandshake) {
                    socket.set_read_timeout(Some(LSP_CALL_BUDGET)).unwrap();
                    let mut socket = BufReader::new(socket);
                    let mut frame = String::new();
                    assert!(socket.read_line(&mut frame).unwrap() > 0);
                    writeln!(
                        socket.get_mut(),
                        "{}",
                        serde_json::to_string(&ready).unwrap()
                    )
                    .unwrap();
                    frame.clear();
                    assert!(socket.read_line(&mut frame).unwrap() > 0);
                    if matches!(action, Peer::Answer) {
                        let response = V5ServerResponse::LspAnswer {
                            outcome: V5LspOutcome::Hover {
                                contents: None,
                                range: None,
                            },
                        };
                        writeln!(
                            socket.get_mut(),
                            "{}",
                            serde_json::to_string(&response).unwrap()
                        )
                        .unwrap();
                    }
                }
                finished.send(()).unwrap();
            }
        });
        let reply = call_daemon(
            &endpoint,
            &V5LspSessionId::new(),
            1,
            V5LspCall::Hover {
                uri: "unica://test".to_owned(),
                position: V5LspPosition {
                    line: 0,
                    character: 0,
                },
            },
            false,
            || true,
        )(json!(3));
        for _ in peers {
            attempts.recv_timeout(LSP_EXCHANGE_MARGIN).unwrap();
        }
        reply
    }

    /// rule: INV.LSP.ERROR-CODES
    #[test]
    fn only_failed_recovery_returns_the_terminal_unavailable_code() {
        assert_eq!(
            run_request(&[Peer::FailedHandshake, Peer::FailedHandshake]),
            json!({"jsonrpc":"2.0","id":3,"error":{"code":10008,"message":"unica: lsp_unavailable"}})
        );
        assert_eq!(
            run_request(&[Peer::FailedHandshake, Peer::Answer]),
            json!({"jsonrpc":"2.0","id":3,"result":null})
        );
        for script in [
            vec![Peer::LostResponse],
            vec![Peer::FailedHandshake, Peer::LostResponse],
        ] {
            assert_eq!(
                run_request(&script),
                json!({"jsonrpc":"2.0","id":3,"error":{"code":-32803,"message":"unica: lsp_unavailable"}})
            );
        }
    }
}
