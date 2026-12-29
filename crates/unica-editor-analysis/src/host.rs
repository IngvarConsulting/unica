//! Служба LSP демона над документами соединения.
//!
//! Рабочую папку допускает продукт, тем же путём, что `workspace_hint` вызова
//! MCP, поэтому редактор и агент приходят к одному актору: буферы лежат в его
//! overlay и видны только чтениям этой сессии.
//!
//! Сессия не держит актора: его держит реестр, пока в overlay есть буферы.
//! Актор, чей корень подменили, сессия при следующем обращении заменяет
//! тем, которого реестр выдаёт и MCP, и переносит в него свои буферы.

use crate::completion::{LspCompletion, LspCompletionRequest};
use crate::diagnostics::{
    merge, wire_diagnostics, AnalysisKey, EditorAnalysis, LspAnalysis, LspAnalysisProgress,
    LspDiagnosticGap, LspDiagnostics,
};
use crate::document::ContentChange;
use crate::documents::ModuleSourceRead;
use crate::documents::{LspDocumentError, LspDocuments, SourceSetLayout, SpaceLayout};
use crate::module_document::ModuleDocument;
use crate::position::{LineIndex, Utf16Position};
use crate::symbols::{
    reason_code, LspSymbolAnswer, LspSymbolOperation, LspSymbolRequest, LspSymbols,
};
use crate::uri::{DocumentUri, WorkspaceFolder};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, RwLock, Weak};
use std::time::{Duration, Instant};
use unica_code_model::completion::{CompletionKind, CompletionMethod};
use unica_code_model::symbols::{
    Incompleteness, SymbolAnswer, SymbolInfo, SymbolLocation, SymbolPosition, SymbolRequestContext,
};
use unica_lsp_contract::host::{LspCallContext, LspClientChannel, LspHost};
use unica_lsp_contract::protocol::{
    V5LspCall, V5LspCapabilities, V5LspContentChange, V5LspFailure, V5LspLocation,
    V5LspMessageLevel, V5LspNotification, V5LspOpening, V5LspOutcome, V5LspPosition,
    V5LspProgressPhase, V5LspRange, V5LspServerNotification, V5LspSessionId, V5LspTextSync,
    V5LspWorkspaceFolder, V5LspWorkspaceSpace,
};
use unica_lsp_contract::protocol::{
    V5LspCompletionData, V5LspCompletionItem, V5LspCompletionKind, V5LspTextEdit,
};
use unica_work_control::cancellation::CancellationToken;
use unica_work_control::provider_deadline::ProviderDeadline;
use unica_workspace::actor::WorkspaceActor;
use unica_workspace::documents::{DocumentOverlay, DocumentOverlayError, DocumentText};

/// Актор рабочей области глазами службы: его буферы и живы ли его корни.
pub trait LspActor: Send + Sync {
    fn documents(&self) -> &DocumentOverlay;
    fn retains_named_roots(&self) -> bool;
}

impl<R, C> LspActor for WorkspaceActor<R, C>
where
    Self: Send + Sync,
{
    fn documents(&self) -> &DocumentOverlay {
        WorkspaceActor::documents(self)
    }

    fn retains_named_roots(&self) -> bool {
        matches!(WorkspaceActor::retains_named_roots(self), Ok(true))
    }
}

/// Чтения модулей одной допущенной рабочей области.
pub trait LspModuleReads: Send + Sync {
    /// Чтение набора `source_set`, которое видит буферы сессии `session`.
    fn read(
        &self,
        session: &str,
        source_set: &str,
    ) -> Result<Box<dyn ModuleSourceRead>, V5LspFailure>;
    /// Чтение сохранённых файлов набора, без буферов какой-либо сессии.
    fn saved(&self, source_set: &str) -> Result<Box<dyn ModuleSourceRead>, V5LspFailure>;

    /// Чтение документа после того, как обычное чтение не нашло его файл.
    /// Пустой текст допустим только для существующего логического модуля.
    fn read_missing_document(
        &self,
        source_set: &str,
        module: &ModuleDocument,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<String, V5LspFailure>;
}

/// Папка редактора, допущенная как рабочая область. Вызывающий держит актора,
/// только пока он ему нужен.
pub struct AdmittedWorkspace {
    pub actor: Arc<dyn LspActor>,
    pub source_sets: Vec<SourceSetLayout>,
    pub reads: Box<dyn LspModuleReads>,
    pub symbols: Arc<dyn LspSymbols>,
    pub diagnostics: Arc<dyn LspDiagnostics>,
    pub completion: Arc<dyn LspCompletion>,
    pub declaration_revision: Option<[u8; 32]>,
    pub source_roots_revision: [u8; 32],
}

/// Допуск папки редактора. Реализует продукт: у папки и у `workspace_hint`
/// вызова MCP одни обнаружение, наборы и реестр акторов.
pub trait LspWorkspaces: Send + Sync + 'static {
    /// `None` — папка не открывается как рабочая область Unica.
    fn admit(&self, folder: &Path, deadline: Instant) -> Option<AdmittedWorkspace>;

    fn declaration_file(&self, folder: &Path) -> PathBuf {
        folder.join("v8project.yaml")
    }

    fn declaration_revision(
        &self,
        _folder: &Path,
        _deadline: Instant,
    ) -> Result<Option<[u8; 32]>, V5LspFailure> {
        Ok(None)
    }

    /// Queues cleanup of resident diagnostic processes whose declaration changed.
    fn refresh_diagnostic_sessions(&self, _folder: &Path) {}

    /// Сессия открылась с этой допущенной папкой.
    fn session_opened(&self, _folder: &Path) {}

    /// Сессия, в которой была эта допущенная папка, закрылась.
    fn session_closed(&self, _folder: &Path) {}
}

pub struct UnicaLspHost {
    workspaces: Arc<dyn LspWorkspaces>,
    sessions: Mutex<HashMap<V5LspSessionId, Arc<RwLock<Session>>>>,
    /// Анализы сохранённых текстов, общие для всех сессий.
    pub(crate) analysis: Arc<EditorAnalysis>,
}

struct Session {
    documents: LspDocuments,
    spaces: BTreeMap<String, AdmittedSpace>,
    client: LspClientChannel,
    /// Preparations of this session's spaces still under way, by space: a
    /// space whose analyzer builds its database answers `warming`.
    warming: Warming,
}

type Warming = Arc<Mutex<BTreeMap<String, usize>>>;

struct AdmittedSpace {
    folder: PathBuf,
    actor: Weak<dyn LspActor>,
    source_sets: Vec<SourceSetLayout>,
    reads: Box<dyn LspModuleReads>,
    symbols: Arc<dyn LspSymbols>,
    diagnostics: Arc<dyn LspDiagnostics>,
    completion: Arc<dyn LspCompletion>,
    declaration_revision: Option<[u8; 32]>,
    source_roots_revision: [u8; 32],
    preparation: CancellationToken,
    preparation_round: u64,
}

impl UnicaLspHost {
    pub fn new(workspaces: Arc<dyn LspWorkspaces>) -> Self {
        Self {
            workspaces,
            sessions: Mutex::new(HashMap::new()),
            analysis: Arc::new(EditorAnalysis::default()),
        }
    }

    fn session(&self, session: &V5LspSessionId) -> Result<Arc<RwLock<Session>>, V5LspFailure> {
        lock(&self.sessions)
            .get(session)
            .cloned()
            .ok_or(V5LspFailure::SessionUnknown)
    }
}

impl LspHost for UnicaLspHost {
    fn open(
        &self,
        session: &V5LspSessionId,
        folders: &[V5LspWorkspaceFolder],
        client: LspClientChannel,
        deadline: Instant,
    ) -> Result<V5LspOpening, V5LspFailure> {
        // A folder without admitted sources takes no space name.
        let admitted = folders
            .iter()
            .map(|folder| {
                let root = folder_path(&folder.uri)?;
                let (space, _) = admit(self.workspaces.as_ref(), &root, deadline)?;
                Some((root, space))
            })
            .collect::<Vec<_>>();
        let layouts = folders
            .iter()
            .zip(&admitted)
            .filter_map(|(folder, admitted)| {
                let (root, space) = admitted.as_ref()?;
                Some(SpaceLayout {
                    folder: WorkspaceFolder {
                        name: folder.name.clone(),
                        root: root.clone(),
                    },
                    source_sets: space.source_sets.clone(),
                })
            })
            .collect();
        let documents = LspDocuments::new(session.as_str(), layouts);
        let warming = Warming::default();
        let mut spaces = BTreeMap::new();
        let mut workspaces = Vec::with_capacity(folders.len());
        for (folder, admitted) in folders.iter().zip(admitted) {
            let named = admitted.and_then(|(root, space)| {
                Some((documents.spaces().space_of_root(&root)?.to_owned(), space))
            });
            match named {
                Some((name, space)) => {
                    prepare_analysis(&name, &space, &client, &warming);
                    workspaces.push(V5LspWorkspaceSpace::opened(&folder.uri, &name));
                    // A space the session already has is counted once: its
                    // close counts each space of the session once.
                    let folder = space.folder.clone();
                    if spaces.insert(name, space).is_none() {
                        self.workspaces.session_opened(&folder);
                    }
                }
                None => workspaces.push(V5LspWorkspaceSpace::refused(
                    &folder.uri,
                    V5LspFailure::WorkspaceUnavailable,
                )),
            }
        }
        lock(&self.sessions).insert(
            session.clone(),
            Arc::new(RwLock::new(Session {
                documents,
                spaces,
                client,
                warming,
            })),
        );
        Ok(V5LspOpening {
            capabilities: V5LspCapabilities {
                text_document_sync: V5LspTextSync::Incremental,
                hover: true,
                definition: true,
                references: true,
                diagnostics: true,
                completion: true,
                signature_help: true,
                document_symbol: true,
                semantic_tokens: true,
                text_document_content: true,
            },
            workspaces,
        })
    }

    fn notify(
        &self,
        session: &V5LspSessionId,
        notification: V5LspNotification,
        deadline: Instant,
    ) -> Result<(), V5LspFailure> {
        let session = self.session(session)?;
        let mut session = write(&session);
        if let V5LspNotification::ProjectDeclarationChanged { uri } = notification {
            if let Some(path) = folder_path(&uri) {
                let spaces = session
                    .spaces
                    .iter()
                    .filter(|(_, space)| {
                        workspaces_declaration_matches(
                            self.workspaces.as_ref(),
                            &space.folder,
                            &path,
                        )
                    })
                    .map(|(name, _)| name.clone())
                    .collect::<Vec<_>>();
                for space in spaces {
                    session.current_actor(self.workspaces.as_ref(), &space, deadline)?;
                }
            }
            return Ok(());
        }
        let uri = notification.document_uri().to_owned();
        let Some(space) = session.space_of(&uri) else {
            return Ok(());
        };
        let actor = session.current_actor(self.workspaces.as_ref(), &space, deadline);
        let Ok(location) = session.documents.locate(&uri) else {
            // Not a module of this connection: the editor may open anything,
            // the service keeps only modules.
            return Ok(());
        };
        let actor = match actor {
            Ok(actor) => actor,
            Err(failure) => {
                // Without its actor the session cannot keep the editor's
                // text: the document is dropped here and refused, so no
                // answer is given from a buffer that missed this change. The
                // actor may serve again once its root is back, so its copy of
                // the buffer goes too.
                let held = session
                    .spaces
                    .get(&location.document.space)
                    .and_then(|space| space.actor.upgrade());
                let gone = DocumentOverlay::default();
                let overlay = held.as_ref().map_or(&gone, |actor| actor.documents());
                let _ = session.documents.close(overlay, &uri);
                return match notification {
                    V5LspNotification::DidClose { .. } => Ok(()),
                    _ => Err(failure),
                };
            }
        };
        let overlay = actor.documents();
        let documents = &mut session.documents;
        let applied = match notification {
            V5LspNotification::ProjectDeclarationChanged { .. } => unreachable!(),
            V5LspNotification::DidOpen { version, text, .. } => {
                documents.open(overlay, &uri, version, text).map(drop)
            }
            V5LspNotification::DidChange {
                version, changes, ..
            } => {
                let changes = changes.into_iter().map(content_change).collect::<Vec<_>>();
                documents.change(overlay, &uri, version, &changes).map(drop)
            }
            V5LspNotification::DidClose { .. } => {
                let _ = documents.close(overlay, &uri);
                // Nobody in this session asks about the module any more.
                if let (Some(space), Some(module)) = (
                    session.spaces.get(&location.document.space),
                    location.document.module(),
                ) {
                    self.analysis.forget(
                        &session_waiter(session.documents.session()),
                        Some((&space.folder.display().to_string(), module.module())),
                    );
                }
                return Ok(());
            }
        };
        // A text the buffer cannot take would leave it apart from the
        // editor's: the document is closed here and the refusal makes the
        // frontend hold its requests until the editor opens it again.
        applied.map_err(|error| {
            let _ = documents.close(overlay, &uri);
            match error {
                LspDocumentError::Overlay(_) => V5LspFailure::Unavailable,
                _ => V5LspFailure::DocumentUnknown,
            }
        })
    }

    fn call(
        &self,
        session: &V5LspSessionId,
        call: V5LspCall,
        context: &LspCallContext,
    ) -> V5LspOutcome {
        let failed = |failure| V5LspOutcome::Failed { failure };
        let session = match self.session(session) {
            Ok(session) => session,
            Err(failure) => return failed(failure),
        };
        if context.is_cancelled() {
            return V5LspOutcome::Cancelled {};
        }
        // A replaced actor is swapped under the write lock; the answer itself
        // reads under the read lock, beside other requests of the session.
        let space = call
            .document_uri()
            .and_then(|uri| read(&session).space_of(uri));
        if let Some(space) = space {
            if !read(&session).is_current(self.workspaces.as_ref(), &space, context.deadline()) {
                if let Err(failure) = write(&session).current_actor(
                    self.workspaces.as_ref(),
                    &space,
                    context.deadline(),
                ) {
                    return failed(failure);
                }
            }
        }
        if context.is_cancelled() {
            return V5LspOutcome::Cancelled {};
        }
        if let V5LspCall::Hover { uri, position } = &call {
            match hover_at(&session, uri, *position, None, context) {
                Ok(Some(answer)) => return answer,
                Ok(None) => {}
                Err(failure) => return failed(failure),
            }
        }
        if let Some(operation) = symbol_operation(&call) {
            return symbol_answer(&session, &call, operation, context).unwrap_or_else(failed);
        }
        if let V5LspCall::Diagnostic { uri } = &call {
            return diagnostic_answer(
                self.workspaces.as_ref(),
                &self.analysis,
                &session,
                uri,
                context,
            )
            .unwrap_or_else(failed);
        }
        match call {
            V5LspCall::Completion {
                uri,
                position,
                locale,
                filter_prefix,
            } => completion_at(
                &session,
                &uri,
                position,
                locale,
                None,
                filter_prefix.as_deref(),
                context,
            )
            .unwrap_or_else(failed),
            V5LspCall::ExpressionCompletion {
                uri,
                context_line,
                expression,
                position,
            } => {
                let expression = ExpressionInput {
                    context_line,
                    text: &expression,
                };
                completion_at(
                    &session,
                    &uri,
                    position,
                    None,
                    Some(expression),
                    None,
                    context,
                )
                .unwrap_or_else(failed)
            }
            V5LspCall::ExpressionHover {
                uri,
                context_line,
                expression,
                position,
            } => {
                let expression = ExpressionInput {
                    context_line,
                    text: &expression,
                };
                hover_at(&session, &uri, position, Some(expression), context)
                    .map(|answer| {
                        answer.unwrap_or(V5LspOutcome::Hover {
                            contents: None,
                            range: None,
                        })
                    })
                    .unwrap_or_else(failed)
            }
            V5LspCall::SignatureHelp { uri, position } => {
                signature_answer(&session, &uri, position, context).unwrap_or_else(failed)
            }
            V5LspCall::DocumentSymbol { uri } => {
                let text = document_text(&read(&session), &uri, context);
                match text {
                    Ok(text) => crate::document_symbols::answer(&text, context),
                    Err(error) => failed(error),
                }
            }
            V5LspCall::SemanticTokens { uri } => {
                semantic_tokens_answer(&session, &uri, context).unwrap_or_else(failed)
            }
            V5LspCall::CompletionResolve { item } => V5LspOutcome::CompletionItem {
                item: Box::new(resolve_item(&session, *item, context)),
            },
            call => {
                let session = read(&session);
                answer(&session, call, context).unwrap_or_else(failed)
            }
        }
    }

    fn close(&self, session: &V5LspSessionId) {
        let Some(session) = lock(&self.sessions).remove(session) else {
            return;
        };
        let session = read(&session);
        for space in session.spaces.values() {
            space.preparation.cancel();
            self.workspaces.session_closed(&space.folder);
        }
        self.analysis
            .forget(&session_waiter(session.documents.session()), None);
        // An open buffer keeps its actor from eviction: every actor of the
        // session lets go of this session's buffers.
        for actor in session
            .spaces
            .values()
            .filter_map(|space| space.actor.upgrade())
        {
            let _ = actor.documents().close_session(session.documents.session());
        }
    }
}

impl Session {
    /// The space of the document `uri` names, if this session has it.
    fn space_of(&self, uri: &str) -> Option<String> {
        Some(self.documents.spaces().parse(uri).ok()?.space)
    }

    fn is_current(&self, workspaces: &dyn LspWorkspaces, space: &str, deadline: Instant) -> bool {
        self.spaces.get(space).is_some_and(|admitted| {
            admitted
                .actor
                .upgrade()
                .is_some_and(|actor| actor.retains_named_roots())
                && workspaces.declaration_revision(&admitted.folder, deadline)
                    == Ok(admitted.declaration_revision)
        })
    }

    /// The actor of `space`, the one the registry gives MCP. An actor gone or
    /// with a replaced root is admitted again, and the session's buffers of
    /// the space move into the new one.
    fn current_actor(
        &mut self,
        workspaces: &dyn LspWorkspaces,
        space: &str,
        deadline: Instant,
    ) -> Result<Arc<dyn LspActor>, V5LspFailure> {
        let admitted = self
            .spaces
            .get_mut(space)
            .ok_or(V5LspFailure::DocumentUnknown)?;
        let revision = workspaces.declaration_revision(&admitted.folder, deadline)?;
        if let Some(actor) = admitted.actor.upgrade() {
            if actor.retains_named_roots() && admitted.declaration_revision == revision {
                return Ok(actor);
            }
        }
        if admitted.declaration_revision != revision {
            workspaces.refresh_diagnostic_sessions(&admitted.folder);
        }
        let (mut renewed, actor) = admit(workspaces, &admitted.folder, deadline)
            .ok_or(V5LspFailure::WorkspaceUnavailable)?;
        if renewed.declaration_revision != revision {
            return Err(V5LspFailure::Unavailable);
        }
        renewed.preparation_round = admitted.preparation_round.saturating_add(1);
        // Every buffer reaches the new actor before the session switches to
        // it; a failure keeps the old one and the next request tries again.
        for set in &renewed.source_sets {
            for uri in self.documents.changed_documents(space, &set.name, None) {
                let Ok(location) = self.documents.locate(&uri) else {
                    continue;
                };
                let Some(document) = self.documents.open_document(&location.document) else {
                    continue;
                };
                match actor.documents().put(
                    self.documents.session(),
                    &set.name,
                    &location.relative,
                    DocumentText {
                        version: document.version(),
                        text: Arc::from(document.text()),
                    },
                ) {
                    // The registry gave back an actor still held by a call:
                    // it already has this buffer.
                    Ok(()) | Err(DocumentOverlayError::StaleVersion { .. }) => {}
                    Err(_) => return Err(V5LspFailure::Unavailable),
                }
            }
        }
        self.documents
            .replace_source_sets(space, renewed.source_sets.clone());
        if let Some(admitted) = self.spaces.get_mut(space) {
            let replaced = std::mem::replace(admitted, renewed);
            replaced.preparation.cancel();
            if replaced.declaration_revision == admitted.declaration_revision
                && replaced.source_roots_revision != admitted.source_roots_revision
            {
                workspaces.refresh_diagnostic_sessions(&admitted.folder);
            }
            prepare_analysis(space, admitted, &self.client, &self.warming);
            let _ = self
                .client
                .push(V5LspServerNotification::DiagnosticsRefresh {});
            // The old actor is out of the session's reach from here on. A
            // buffer left in it would retain it for the life of the daemon.
            if let Some(old) = replaced
                .actor
                .upgrade()
                .filter(|old| !std::ptr::addr_eq(Arc::as_ptr(old), Arc::as_ptr(&actor)))
            {
                let _ = old.documents().close_session(self.documents.session());
            }
        }
        Ok(actor)
    }
}

/// The answer to one editor request, from the document as this session
/// sees it: its open buffer, otherwise the file.
fn answer(
    session: &Session,
    call: V5LspCall,
    context: &LspCallContext,
) -> Result<V5LspOutcome, V5LspFailure> {
    match call {
        V5LspCall::TextDocumentContent { uri } => Ok(V5LspOutcome::Text {
            text: document_text(session, &uri, context)?,
        }),
        V5LspCall::Hover { .. }
        | V5LspCall::Definition { .. }
        | V5LspCall::References { .. }
        | V5LspCall::Diagnostic { .. }
        | V5LspCall::DocumentSymbol { .. }
        | V5LspCall::SemanticTokens { .. }
        | V5LspCall::SignatureHelp { .. }
        | V5LspCall::ExpressionCompletion { .. }
        | V5LspCall::ExpressionHover { .. }
        | V5LspCall::Completion { .. }
        | V5LspCall::CompletionResolve { .. } => Err(V5LspFailure::NotSupported),
    }
}

fn symbol_operation(call: &V5LspCall) -> Option<LspSymbolOperation> {
    match call {
        V5LspCall::Hover { .. } => Some(LspSymbolOperation::Hover),
        V5LspCall::Definition { .. } => Some(LspSymbolOperation::Definition),
        V5LspCall::References { .. } => Some(LspSymbolOperation::References),
        V5LspCall::TextDocumentContent { .. }
        | V5LspCall::Diagnostic { .. }
        | V5LspCall::DocumentSymbol { .. }
        | V5LspCall::SemanticTokens { .. }
        | V5LspCall::SignatureHelp { .. }
        | V5LspCall::ExpressionCompletion { .. }
        | V5LspCall::ExpressionHover { .. }
        | V5LspCall::Completion { .. }
        | V5LspCall::CompletionResolve { .. } => None,
    }
}

/// What a symbol call takes from the session, under its lock.
struct SymbolCall {
    session: String,
    space: String,
    source_set: String,
    module: ModuleDocument,
    buffer: Option<String>,
    buffers: Vec<(String, String)>,
    symbols: Arc<dyn LspSymbols>,
    client: LspClientChannel,
}

fn symbol_call(
    session: &Session,
    uri: &str,
    operation: LspSymbolOperation,
) -> Result<SymbolCall, V5LspFailure> {
    let location = session
        .documents
        .locate(uri)
        .map_err(|_| V5LspFailure::DocumentUnknown)?;
    let space = session
        .spaces
        .get(&location.document.space)
        .ok_or(V5LspFailure::DocumentUnknown)?;
    let buffer = session
        .documents
        .open_document(&location.document)
        .map(|document| document.text().to_owned());
    // The symbol service names modules, not their bodies.
    let module = location
        .document
        .module()
        .ok_or(V5LspFailure::DocumentUnknown)?;
    let buffers = match operation {
        LspSymbolOperation::References => session.documents.other_module_buffers(&location),
        _ => Vec::new(),
    };
    Ok(SymbolCall {
        buffers,
        session: session.documents.session().to_owned(),
        symbols: Arc::clone(&space.symbols),
        client: session.client.clone(),
        module,
        space: location.document.space,
        source_set: location.source_set,
        buffer,
    })
}

/// A symbol call. The provider may take seconds, so it is asked without the
/// session's lock: the editor's notifications never wait for it. It gets the
/// request's deadline and cancellation.
fn symbol_answer(
    session: &RwLock<Session>,
    call: &V5LspCall,
    operation: LspSymbolOperation,
    context: &LspCallContext,
) -> Result<V5LspOutcome, V5LspFailure> {
    let (uri, position, include_declaration) = match call {
        V5LspCall::Hover { uri, position } | V5LspCall::Definition { uri, position } => {
            (uri, *position, true)
        }
        V5LspCall::References {
            uri,
            position,
            include_declaration,
        } => (uri, *position, *include_declaration),
        V5LspCall::TextDocumentContent { .. }
        | V5LspCall::Diagnostic { .. }
        | V5LspCall::DocumentSymbol { .. }
        | V5LspCall::SemanticTokens { .. }
        | V5LspCall::SignatureHelp { .. }
        | V5LspCall::ExpressionCompletion { .. }
        | V5LspCall::ExpressionHover { .. }
        | V5LspCall::Completion { .. }
        | V5LspCall::CompletionResolve { .. } => return Err(V5LspFailure::NotSupported),
    };
    let asked = symbol_call(&read(session), uri, operation)?;
    let cancellation = context.cancellation();
    let answer = asked.symbols.ask(
        LspSymbolRequest {
            session: &asked.session,
            source_set: &asked.source_set,
            module: &asked.module,
            buffer: asked.buffer.as_deref(),
            buffers: &asked.buffers,
            include_declaration,
            position: SymbolPosition {
                line: position.line as usize,
                column: position.character as usize,
            },
            operation,
        },
        &SymbolRequestContext {
            deadline: request_provider_deadline(context),
            cancellation,
        },
    );
    // A read stopped by the request's own cancellation is a cancellation,
    // not a failure of the service.
    if context.is_cancelled() {
        return Ok(V5LspOutcome::Cancelled {});
    }
    let answer = answer?;
    match (operation, answer) {
        (LspSymbolOperation::Hover, LspSymbolAnswer::Info(info)) => Ok(V5LspOutcome::Hover {
            contents: hover_markdown(&info),
            range: None,
        }),
        (
            LspSymbolOperation::Definition | LspSymbolOperation::References,
            LspSymbolAnswer::Places(places),
        ) => {
            let mut places = places;
            let mut locations = Vec::with_capacity(places.value.len());
            let mut unaddressable = 0;
            {
                let session = read(session);
                for place in &places.value {
                    let location = match place.range {
                        Some(_) => lsp_location(&session, &asked.space, place),
                        None if operation == LspSymbolOperation::Definition => {
                            lsp_metadata_location(&session, &asked.space, &place.at)
                        }
                        None => continue,
                    };
                    match location {
                        Some(location) => locations.push(location),
                        None => unaddressable += 1,
                    }
                }
            }
            // A place in code the session cannot name is left out, and the
            // answer no longer says it is whole.
            if unaddressable > 0 {
                places.complete = false;
                places
                    .reasons
                    .push(Incompleteness::Unaddressable(unaddressable));
            }
            if !places.complete {
                // Nothing found while a source was not ready is not "none".
                if locations.is_empty() {
                    return Err(V5LspFailure::Incomplete);
                }
                let _ = asked.client.push(V5LspServerNotification::LogMessage {
                    level: V5LspMessageLevel::Info,
                    message: format!("unica: the answer is incomplete: {}", reasons(&places)),
                });
            }
            Ok(V5LspOutcome::Locations { locations })
        }
        _ => Err(V5LspFailure::Unavailable),
    }
}

/// What a diagnostic call takes from the session, under its lock.
struct DiagnosticCall {
    folder: PathBuf,
    declaration_revision: Option<[u8; 32]>,
    source_roots_revision: [u8; 32],
    actor: Weak<dyn LspActor>,
    source_set: String,
    module: ModuleDocument,
    buffer: Option<String>,
    /// The saved files of the set and the module's file in them, read after
    /// the session's lock is let go.
    saved: (
        Box<dyn ModuleSourceRead>,
        unica_address::source_target::MetadataAddress,
    ),
    diagnostics: Arc<dyn LspDiagnostics>,
    session: String,
    client: LspClientChannel,
    /// The space's analyzer is still building its database.
    warming: bool,
}

fn diagnostic_call(session: &Session, uri: &str) -> Result<DiagnosticCall, V5LspFailure> {
    let location = session
        .documents
        .locate(uri)
        .map_err(|_| V5LspFailure::DocumentUnknown)?;
    let space = session
        .spaces
        .get(&location.document.space)
        .ok_or(V5LspFailure::DocumentUnknown)?;
    let buffer = session
        .documents
        .open_document(&location.document)
        .map(|document| document.text().to_owned());
    let module = location
        .document
        .module()
        .ok_or(V5LspFailure::DocumentUnknown)?;
    let read = space.reads.saved(&location.source_set)?;
    let target = session
        .documents
        .saved_target(uri, read.as_ref())
        .map_err(|_| V5LspFailure::DocumentUnknown)?;
    Ok(DiagnosticCall {
        saved: (read, target),
        session: session.documents.session().to_owned(),
        client: session.client.clone(),
        warming: lock(&session.warming).contains_key(&location.document.space),
        folder: space.folder.clone(),
        declaration_revision: space.declaration_revision,
        source_roots_revision: space.source_roots_revision,
        actor: space.actor.clone(),
        source_set: location.source_set,
        diagnostics: Arc::clone(&space.diagnostics),
        module,
        buffer,
    })
}

/// The findings of a document: Unica's own checks over the text the session
/// sees, and the code analysis of the saved file when the buffer is that
/// file. The analysis runs in the background; the request waits for it no
/// longer than its own deadline, and an answer without it says so.
fn diagnostic_answer(
    workspaces: &dyn LspWorkspaces,
    analysis: &Arc<EditorAnalysis>,
    session: &RwLock<Session>,
    uri: &str,
    context: &LspCallContext,
) -> Result<V5LspOutcome, V5LspFailure> {
    let asked = diagnostic_call(&read(session), uri)?;
    let (read, target) = &asked.saved;
    let saved = read
        .module_source(target)
        .map_err(|_| V5LspFailure::Unavailable)?
        .map(|text| text.trim_start_matches('\u{feff}').to_owned());
    let text = asked
        .buffer
        .clone()
        .or_else(|| saved.clone())
        .ok_or(V5LspFailure::DocumentUnknown)?;
    let own = asked.diagnostics.own_findings(&text);
    let analysed = match saved {
        // A module without a file is judged by no analysis.
        None => LspAnalysis::default(),
        Some(saved)
            if asked
                .buffer
                .as_deref()
                .is_some_and(|buffer| buffer.trim_start_matches('\u{feff}') != saved) =>
        {
            LspAnalysis {
                findings: Vec::new(),
                gaps: vec![LspDiagnosticGap::UnsavedBuffer],
            }
        }
        Some(saved) => match analysis_within(analysis, &asked, &saved, context) {
            Some(analysed) => analysed,
            None if cancelled(context) => return Ok(V5LspOutcome::Cancelled {}),
            None => LspAnalysis {
                findings: Vec::new(),
                gaps: vec![if asked.warming {
                    LspDiagnosticGap::AnalysisWarming
                } else {
                    LspDiagnosticGap::AnalysisNotReady
                }],
            },
        },
    };
    if cancelled(context) {
        return Ok(V5LspOutcome::Cancelled {});
    }
    if workspaces.declaration_revision(&asked.folder, context.deadline())?
        != asked.declaration_revision
        || !asked
            .actor
            .upgrade()
            .is_some_and(|actor| actor.retains_named_roots())
    {
        return Err(V5LspFailure::Unavailable);
    }
    Ok(V5LspOutcome::Diagnostics {
        items: wire_diagnostics(&text, &merge(own, analysed)),
    })
}

/// How often a request waiting for an analysis looks at its cancellation.
const ANALYSIS_WAIT_SLICE: Duration = Duration::from_millis(50);
/// How long before its deadline a request stops waiting for the analysis,
/// so that the answer without it still reaches the editor in time.
const ANALYSIS_ANSWER_RESERVE: Duration = Duration::from_millis(250);
/// How long a request of an editor that hears the refresh waits for an
/// analysis: enough for a ready analyzer to answer about one module, so the
/// answer is whole instead of "not ready" followed by a refresh.
// resource-limit: lsp.editor-ready-analysis-wait
// class: deadline
// unit: ms
// scope: request
// value: 1000
// resource: Ожидание анализа модуля запросом редактора, который слышит `workspace/diagnostic/refresh`.
// status: unproven
// origin: #2790
// problem: неизвестно
// on-reach: ответ уходит с пометкой `analysis_not_ready`, а по окончании анализа редактор слышит refresh
// issue: #2790
const READY_ANALYSIS_WAIT: Duration = Duration::from_secs(1);

/// The request was cancelled by its editor, as opposed to running out of
/// time: an answer is still owed until the deadline.
fn cancelled(context: &LspCallContext) -> bool {
    context.cancellation().is_cancelled()
}

/// The analysis of the saved text, waited for until shortly before the
/// request's deadline or its cancellation; `None` when it is not ready by
/// then.
fn analysis_within(
    analysis: &Arc<EditorAnalysis>,
    asked: &DiagnosticCall,
    saved: &str,
    context: &LspCallContext,
) -> Option<LspAnalysis> {
    static REQUESTS: AtomicU64 = AtomicU64::new(0);
    let waiter = format!("request-{}", REQUESTS.fetch_add(1, Ordering::Relaxed));
    let key = AnalysisKey::new(
        asked.folder.display().to_string(),
        asked.module.module(),
        saved,
    )
    .with_source_revision(asked.declaration_revision, asked.source_roots_revision);
    let (ready, finished) = mpsc::channel::<()>();
    let ready = Mutex::new(ready);
    let ready: crate::diagnostics::AnalysisWaiter = Arc::new(move || {
        let _ = lock(&ready).send(());
    });
    // The session hears of the analysis too, after this request is gone: its
    // editor is offered to ask again.
    let client = asked.client.clone();
    let refresh: crate::diagnostics::AnalysisWaiter = Arc::new(move || {
        let _ = client.push(V5LspServerNotification::DiagnosticsRefresh {});
    });
    loop {
        let port = Arc::clone(&asked.diagnostics);
        let (set, module) = (asked.source_set.clone(), asked.module.clone());
        let text = saved.to_owned();
        if let Some(done) = analysis.findings(
            key.clone(),
            &waiter,
            move |cancellation| port.analyse(&set, &module, &text, cancellation),
            Arc::clone(&ready),
        ) {
            return Some(done);
        }
        // An analysis that ended between the two calls is answered now: it
        // took no session waiter, so no refresh would tell of it.
        if let Some(done) = analysis.findings(
            key.clone(),
            &session_waiter(&asked.session),
            |_| LspAnalysis::default(),
            Arc::clone(&refresh),
        ) {
            return Some(done);
        }
        // An editor that hears the refresh asks again once the analysis is
        // ready, so it waits only as long as a ready analysis takes to
        // answer; another has no such signal and waits for the analysis as
        // long as its deadline allows.
        let latest = context
            .deadline()
            .checked_sub(ANALYSIS_ANSWER_RESERVE)
            .unwrap_or_else(Instant::now);
        let until = if asked.client.hears_refresh() {
            latest.min(Instant::now() + READY_ANALYSIS_WAIT)
        } else {
            latest
        };
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if cancelled(context) || left.is_zero() {
                // The session still waits while its document stays open.
                analysis.forget(&waiter, None);
                return None;
            }
            match finished.recv_timeout(left.min(ANALYSIS_WAIT_SLICE)) {
                Ok(()) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            }
        }
    }
}

/// What a completion call takes from the session, under its lock.
struct CompletionCall {
    session: String,
    source_set: String,
    module: ModuleDocument,
    text: String,
    completion: Arc<dyn LspCompletion>,
    locale: Option<unica_lsp_contract::protocol::V5LspLocale>,
}

fn completion_call(
    session: &Session,
    uri: &str,
    context: &LspCallContext,
) -> Result<CompletionCall, V5LspFailure> {
    let location = session
        .documents
        .locate(uri)
        .map_err(|_| V5LspFailure::DocumentUnknown)?;
    let space = session
        .spaces
        .get(&location.document.space)
        .ok_or(V5LspFailure::DocumentUnknown)?;
    let module = location
        .document
        .module()
        .ok_or(V5LspFailure::DocumentUnknown)?;
    Ok(CompletionCall {
        text: document_text(session, uri, context)?,
        session: session.documents.session().to_owned(),
        source_set: location.source_set,
        completion: Arc::clone(&space.completion),
        locale: session.client.locale(),
        module,
    })
}

/// Coordinates of a request, expressed in the text the editor is editing.
struct ExpressionInput<'a> {
    context_line: u32,
    text: &'a str,
}

struct RequestPosition {
    offset: usize,
    view: std::ops::Range<usize>,
    lines: LineIndex,
}

impl RequestPosition {
    fn prepare(
        module: &mut String,
        position: V5LspPosition,
        expression: Option<ExpressionInput<'_>>,
    ) -> Result<Self, V5LspFailure> {
        let position = Utf16Position {
            line: position.line,
            character: position.character,
        };
        let module_lines = LineIndex::new(module);
        let Some(expression) = expression else {
            let offset = module_lines
                .offset(module, position)
                .map_err(|_| V5LspFailure::InvalidPosition)?;
            return Ok(Self {
                offset,
                view: 0..module.len(),
                lines: module_lines,
            });
        };
        let line_start = module_lines
            .offset(
                module,
                Utf16Position {
                    line: expression.context_line,
                    character: 0,
                },
            )
            .map_err(|_| V5LspFailure::InvalidPosition)?;
        let start = unica_bsl::outline::expression_anchor(module, line_start);
        let lines = LineIndex::new(expression.text);
        let relative = lines
            .offset(expression.text, position)
            .map_err(|_| V5LspFailure::InvalidPosition)?;

        // Use the same module and scope as the editor, with a statement boundary
        // before the original line. This string belongs only to this request.
        let inserted = format!("{};\n", expression.text);
        module.insert_str(start, &inserted);
        Ok(Self {
            offset: start + relative,
            view: start..start + expression.text.len(),
            lines,
        })
    }

    fn range(&self, module: &str, range: std::ops::Range<usize>) -> Option<V5LspRange> {
        if range.start < self.view.start || range.end > self.view.end {
            return None;
        }
        let text = &module[self.view.clone()];
        let point = |offset| {
            let point = self.lines.position(text, offset - self.view.start);
            V5LspPosition {
                line: point.line,
                character: point.character,
            }
        };
        Some(V5LspRange {
            start: point(range.start),
            end: point(range.end),
        })
    }
}

fn hover_at(
    session: &RwLock<Session>,
    uri: &str,
    position: V5LspPosition,
    expression: Option<ExpressionInput<'_>>,
    context: &LspCallContext,
) -> Result<Option<V5LspOutcome>, V5LspFailure> {
    let mut asked = completion_call(&read(session), uri, context)?;
    let position = RequestPosition::prepare(&mut asked.text, position, expression)?;
    let hover = asked.completion.hover(
        LspCompletionRequest {
            session: &asked.session,
            source_set: &asked.source_set,
            module: &asked.module,
            text: &asked.text,
            offset: position.offset,
            locale: asked.locale,
        },
        context.cancellation(),
    )?;
    if context.is_cancelled() {
        return Ok(Some(V5LspOutcome::Cancelled {}));
    }
    Ok(hover.and_then(|hover| {
        Some(V5LspOutcome::Hover {
            contents: Some(hover.markdown),
            range: Some(position.range(&asked.text, hover.range)?),
        })
    }))
}

fn semantic_tokens_answer(
    session: &RwLock<Session>,
    uri: &str,
    context: &LspCallContext,
) -> Result<V5LspOutcome, V5LspFailure> {
    let asked = completion_call(&read(session), uri, context)?;
    let tokens = asked.completion.semantic_tokens(
        LspCompletionRequest {
            session: &asked.session,
            source_set: &asked.source_set,
            module: &asked.module,
            text: &asked.text,
            offset: 0,
            locale: asked.locale,
        },
        context.cancellation(),
    )?;
    if context.is_cancelled() {
        return Ok(V5LspOutcome::Cancelled {});
    }
    let data = LineIndex::new(&asked.text).encode_semantic_tokens(&asked.text, tokens);
    Ok(V5LspOutcome::SemanticTokens { data })
}

fn signature_answer(
    session: &RwLock<Session>,
    uri: &str,
    position: V5LspPosition,
    context: &LspCallContext,
) -> Result<V5LspOutcome, V5LspFailure> {
    let asked = completion_call(&read(session), uri, context)?;
    let offset = LineIndex::new(&asked.text)
        .offset(
            &asked.text,
            Utf16Position {
                line: position.line,
                character: position.character,
            },
        )
        .map_err(|_| V5LspFailure::DocumentUnknown)?;
    let signature = asked.completion.signature_help(
        LspCompletionRequest {
            session: &asked.session,
            source_set: &asked.source_set,
            module: &asked.module,
            text: &asked.text,
            offset,
            locale: asked.locale,
        },
        context.cancellation(),
    )?;
    if cancelled(context) {
        Ok(V5LspOutcome::Cancelled {})
    } else {
        Ok(V5LspOutcome::SignatureHelp { signature })
    }
}

/// `textDocument/completion`: the names the code at `position` can use, in
/// the text this session sees. The sources are asked without the session's
/// lock; the list is incomplete while the platform's global context loads.
fn completion_at(
    session: &RwLock<Session>,
    uri: &str,
    position: V5LspPosition,
    locale: Option<unica_lsp_contract::protocol::V5LspLocale>,
    expression: Option<ExpressionInput<'_>>,
    filter_prefix: Option<&str>,
    context: &LspCallContext,
) -> Result<V5LspOutcome, V5LspFailure> {
    let mut asked = completion_call(&read(session), uri, context)?;
    let document_completion = expression.is_none();
    let position = RequestPosition::prepare(&mut asked.text, position, expression)?;
    let answer = asked.completion.complete(
        LspCompletionRequest {
            session: &asked.session,
            source_set: &asked.source_set,
            module: &asked.module,
            text: &asked.text,
            offset: position.offset,
            locale: locale.or(asked.locale),
        },
        filter_prefix,
        context.cancellation(),
    )?;
    if cancelled(context) {
        return Ok(V5LspOutcome::Cancelled {});
    }
    let Some(completion) = answer.completion else {
        return Ok(V5LspOutcome::CompletionList {
            incomplete: false,
            items: Vec::new(),
            unfiltered_item_count: None,
        });
    };
    let Some(replaces) = position.range(&asked.text, completion.replaces.clone()) else {
        return Ok(V5LspOutcome::CompletionList {
            incomplete: !answer.complete,
            items: Vec::new(),
            unfiltered_item_count: None,
        });
    };
    let mut following = asked.text[completion.replaces.end..position.view.end].trim_start();
    while let Some(comment) = following.strip_prefix("//") {
        following = comment
            .split_once(['\r', '\n'])
            .map_or("", |(_, rest)| rest.trim_start());
    }
    let has_arguments = following.starts_with('(');
    let mut items = completion
        .items
        .into_iter()
        .filter(|item| document_completion || item.kind != CompletionKind::Punctuation)
        .filter_map(|item| {
            let range = match &item.edit {
                Some(edit) => position.range(&asked.text, edit.replaces.clone())?,
                None => replaces,
            };
            Some((item, range))
        })
        .map(|(item, range)| V5LspCompletionItem {
            filter_text: item.edit.as_ref().map(|edit| edit.filter_text.clone()),
            sort_text: format!(
                "{}{}{}",
                item.recommendation.map_or(0, |advice| advice.group),
                item.rank,
                item.label.to_lowercase()
            ),
            recommendation: item.recommendation.map(|advice| {
                unica_lsp_contract::protocol::V5LspCompletionRecommendation {
                    group: advice.group,
                    reason: advice.reason.to_owned(),
                    source: advice.source.map(str::to_owned),
                }
            }),
            kind: match item.kind {
                CompletionKind::Method => V5LspCompletionKind::Method,
                CompletionKind::Function => V5LspCompletionKind::Function,
                CompletionKind::Field => V5LspCompletionKind::Field,
                CompletionKind::Variable => V5LspCompletionKind::Variable,
                CompletionKind::Class => V5LspCompletionKind::Class,
                CompletionKind::Module => V5LspCompletionKind::Module,
                CompletionKind::Property => V5LspCompletionKind::Property,
                CompletionKind::Keyword | CompletionKind::Punctuation => {
                    V5LspCompletionKind::Keyword
                }
                CompletionKind::Snippet => V5LspCompletionKind::Snippet,
                CompletionKind::Struct => V5LspCompletionKind::Struct,
            },
            text_edit: Some(match item.edit {
                Some(edit) => V5LspTextEdit {
                    range,
                    new_text: edit.new_text,
                    snippet_text: edit.snippet_text,
                },
                None if !has_arguments
                    && matches!(item.kind, CompletionKind::Method | CompletionKind::Function) =>
                {
                    V5LspTextEdit {
                        range,
                        new_text: format!("{}()", item.label),
                        snippet_text: Some(format!("{}($0)", item.label)),
                    }
                }
                None => V5LspTextEdit {
                    range,
                    new_text: item.label.clone(),
                    snippet_text: None,
                },
            }),
            data: item.method.map(|method| V5LspCompletionData {
                platform_owner: method.platform_owner,
                applied_owner: method.applied_owner,
                uri: uri.to_owned(),
                method: method.name,
                common_module: method.common_module,
            }),
            detail: item.detail,
            documentation: None,
            label: item.label,
        })
        .collect::<Vec<_>>();
    items.sort_by(|left, right| left.sort_text.cmp(&right.sort_text));
    Ok(V5LspOutcome::CompletionList {
        incomplete: !answer.complete || completion.unfiltered_item_count.is_some(),
        items,
        unfiltered_item_count: completion.unfiltered_item_count,
    })
}

/// `completionItem/resolve`: the description of the method an item names,
/// found in the document the item came from. An item the service did not
/// give, or of a document no longer open here, comes back as it was. The
/// description is read without the session's lock.
fn resolve_item(
    session: &RwLock<Session>,
    mut item: V5LspCompletionItem,
    context: &LspCallContext,
) -> V5LspCompletionItem {
    let Some(data) = &item.data else {
        return item;
    };
    let asked = {
        let session = read(session);
        let Ok(location) = session.documents.locate(&data.uri) else {
            return item;
        };
        let (Some(space), Some(module)) = (
            session.spaces.get(&location.document.space),
            location.document.module(),
        ) else {
            return item;
        };
        (
            Arc::clone(&space.completion),
            session.documents.session().to_owned(),
            location.source_set,
            module,
            session.client.locale(),
        )
    };
    let (completion, session, source_set, module, locale) = asked;
    if let Some(owner) = &data.platform_owner {
        if let Some(resolved) =
            completion.resolve_platform(owner, &data.method, data.applied_owner.as_deref(), locale)
        {
            item.detail = resolved.detail.or(item.detail);
            item.documentation = resolved.documentation;
        }
        return item;
    }
    let method = CompletionMethod {
        platform_owner: None,
        applied_owner: None,
        name: data.method.clone(),
        common_module: data.common_module.clone(),
    };
    if let Some(resolved) = completion.describe(
        &session,
        &source_set,
        &module,
        &method,
        locale,
        context.cancellation(),
    ) {
        item.detail = resolved.detail.or(item.detail);
        item.documentation = resolved.documentation;
    }
    item
}

/// The name a session waits for analyses under.
fn session_waiter(session: &str) -> String {
    format!("session-{session}")
}

fn reasons<T>(answer: &SymbolAnswer<T>) -> String {
    answer
        .reasons
        .iter()
        .map(reason_code)
        .collect::<Vec<_>>()
        .join(", ")
}

/// A place in a module as the document of its body in this session's space,
/// if the session has it: a module of no admitted source set is no document.
fn lsp_location(session: &Session, space: &str, place: &SymbolLocation) -> Option<V5LspLocation> {
    let range = place.range?;
    let uri = session
        .documents
        .spaces()
        .format(&DocumentUri {
            space: space.to_owned(),
            address: ModuleDocument::of_module(place.at.as_str()).document(),
        })
        .ok()?;
    session.documents.locate(&uri).ok()?;
    let point = |position: SymbolPosition| {
        Some(V5LspPosition {
            line: u32::try_from(position.line).ok()?,
            character: u32::try_from(position.column).ok()?,
        })
    };
    Some(V5LspLocation {
        uri,
        range: V5LspRange {
            start: point(range.start)?,
            end: point(range.end)?,
        },
    })
}

/// Metadata definitions point to a tree node and carry no text coordinates.
fn lsp_metadata_location(session: &Session, space: &str, at: &str) -> Option<V5LspLocation> {
    let (source_set, _) = at.split_once(':')?;
    session.documents.source_set(space, source_set).ok()?;
    let uri = session
        .documents
        .spaces()
        .format(&DocumentUri {
            space: space.to_owned(),
            address: at.to_owned(),
        })
        .ok()?;
    let zero = V5LspPosition {
        line: 0,
        character: 0,
    };
    Some(V5LspLocation {
        uri,
        range: V5LspRange {
            start: zero,
            end: zero,
        },
    })
}

/// Hover in markdown. LSP has no field for an incomplete hover, so its text
/// says so with Unica's reason codes.
fn hover_markdown(answer: &SymbolAnswer<Option<SymbolInfo>>) -> Option<String> {
    let note = (!answer.complete)
        .then(|| format!("_unica: the answer is incomplete ({})_", reasons(answer)));
    let Some(info) = &answer.value else {
        return note;
    };
    let head = info.signature.as_deref().unwrap_or(&info.name);
    let mut text = format!("```bsl\n{head}\n```");
    if let Some(returns) = &info.return_type {
        text.push_str(&format!("\n\n→ {returns}"));
    }
    if let Some(note) = note {
        text.push_str(&format!("\n\n{note}"));
    }
    Some(text)
}

fn document_text(
    session: &Session,
    uri: &str,
    context: &LspCallContext,
) -> Result<String, V5LspFailure> {
    let location = session
        .documents
        .locate(uri)
        .map_err(|_| V5LspFailure::DocumentUnknown)?;
    let space = session
        .spaces
        .get(&location.document.space)
        .ok_or(V5LspFailure::DocumentUnknown)?;
    let read = space
        .reads
        .read(session.documents.session(), &location.source_set)?;
    let text = session
        .documents
        .content(uri, read.as_ref())
        .map_err(|error| match error {
            LspDocumentError::Read(_) | LspDocumentError::Overlay(_) => V5LspFailure::Unavailable,
            _ => V5LspFailure::DocumentUnknown,
        })?;
    if let Some(text) = text {
        return Ok(text);
    }
    let module = location
        .document
        .module()
        .ok_or(V5LspFailure::DocumentUnknown)?;
    space.reads.read_missing_document(
        &location.source_set,
        &module,
        request_provider_deadline(context),
        context.cancellation(),
    )
}

fn request_provider_deadline(context: &LspCallContext) -> ProviderDeadline {
    ProviderDeadline::new(context.deadline())
}

/// The analysis of an opened space starts preparing at once, in the
/// background, each source set on its own: the first question about a
/// module then finds it closer to ready instead of starting it. The editor
/// hears how the preparation goes; while it goes, the space answers
/// `warming`.
fn prepare_analysis(
    name: &str,
    space: &AdmittedSpace,
    client: &LspClientChannel,
    warming: &Warming,
) {
    for set in &space.source_sets {
        let diagnostics = Arc::clone(&space.diagnostics);
        let round = space.preparation_round;
        let cancellation = space.preparation.clone();
        let (space, set) = (name.to_owned(), set.name.clone());
        let mut token = format!("{ANALYSIS_PROGRESS_TOKEN}{space}-{set}");
        if round != 0 {
            token.push_str(&format!("-{round}"));
        }
        let (client, warming) = (client.clone(), Arc::clone(warming));
        std::thread::spawn(move || {
            let began = std::cell::Cell::new(false);
            let mark = |warm: bool| {
                let mut spaces = lock(&warming);
                let count = spaces.entry(space.clone()).or_default();
                *count = if warm {
                    *count + 1
                } else {
                    count.saturating_sub(1)
                };
                if *count == 0 {
                    spaces.remove(&space);
                }
            };
            let progress = |stage: LspAnalysisProgress| {
                let (phase, title, message) = match stage {
                    LspAnalysisProgress::Begin { title, message } => {
                        if began.replace(true) {
                            return;
                        }
                        mark(true);
                        (V5LspProgressPhase::Begin, Some(title), message)
                    }
                    LspAnalysisProgress::Report { message } => {
                        if !began.get() {
                            return;
                        }
                        (V5LspProgressPhase::Report, None, message)
                    }
                    LspAnalysisProgress::End { message } => {
                        if !began.replace(false) {
                            return;
                        }
                        mark(false);
                        (V5LspProgressPhase::End, None, message)
                    }
                };
                client.push(V5LspServerNotification::AnalysisProgress {
                    token: token.clone(),
                    phase,
                    title,
                    message,
                });
            };
            diagnostics.prepare(&set, &progress, &cancellation);
            // A preparation that stopped without its end still ends here.
            if began.get() {
                progress(LspAnalysisProgress::End {
                    message: ANALYSIS_STOPPED.to_owned(),
                });
            }
        });
    }
}

/// The start of every analysis progress token: the editor tells Unica's
/// preparations by it.
const ANALYSIS_PROGRESS_TOKEN: &str = "unica-analysis-";
/// The end of a preparation that stopped before it could tell its own end.
const ANALYSIS_STOPPED: &str = "Подготовка анализа остановлена";

/// The admitted space and its actor, held only while the caller needs it.
fn admit(
    workspaces: &dyn LspWorkspaces,
    folder: &Path,
    deadline: Instant,
) -> Option<(AdmittedSpace, Arc<dyn LspActor>)> {
    let admitted = workspaces.admit(folder, deadline)?;
    Some((
        AdmittedSpace {
            folder: folder.to_path_buf(),
            actor: Arc::downgrade(&admitted.actor),
            source_sets: admitted.source_sets,
            reads: admitted.reads,
            symbols: admitted.symbols,
            diagnostics: admitted.diagnostics,
            completion: admitted.completion,
            declaration_revision: admitted.declaration_revision,
            source_roots_revision: admitted.source_roots_revision,
            preparation: CancellationToken::new(),
            preparation_round: 0,
        },
        admitted.actor,
    ))
}

fn workspaces_declaration_matches(
    workspaces: &dyn LspWorkspaces,
    folder: &Path,
    path: &Path,
) -> bool {
    use unica_workspace::paths::normalize_path_identity;
    matches!(
        (normalize_path_identity(&workspaces.declaration_file(folder)), normalize_path_identity(path)),
        (Ok(expected), Ok(received)) if expected == received
    )
}

fn folder_path(uri: &str) -> Option<PathBuf> {
    url::Url::parse(uri)
        .ok()
        .filter(|url| url.scheme() == "file")?
        .to_file_path()
        .ok()
}

fn content_change(change: V5LspContentChange) -> ContentChange {
    match change.range {
        None => ContentChange::Full(change.text),
        Some(range) => ContentChange::Range {
            start: Utf16Position {
                line: range.start.line,
                character: range.start.character,
            },
            end: Utf16Position {
                line: range.end.line,
                character: range.end.character,
            },
            text: change.text,
        },
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn write<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
