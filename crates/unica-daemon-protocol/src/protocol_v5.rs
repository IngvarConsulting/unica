pub use unica_lsp_contract::protocol as lsp;

use super::identity::CoreIdentity;
use lsp::{
    V5LspCall, V5LspCapabilities, V5LspFailure, V5LspNotification, V5LspOutcome,
    V5LspServerNotification, V5LspSessionId, V5LspWorkspaceFolder, V5LspWorkspaceSpace,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fmt;
use std::io::{self, BufRead};
use std::net::{Ipv4Addr, SocketAddrV4};
use unica_execution::invocation::normalized_arguments_hash;
use unica_execution::receipt_ledger::CoreIdentityDigest;
use unica_execution::receipt_ledger::{
    canonical_v5_terminal_from_shared, receipt_key_digest, request_scope_hash, ReceiptKey,
    RequestIdentity, TerminalDigest, V5ToolIdentity, MAX_REQUEST_SCOPE_BYTES,
};
use unica_execution::receipt_runtime::ports::{
    DecodedSubmit, InvocationRequestFacts, StrictSubmit,
};
use unica_execution::receipt_runtime::response::{
    V5AcknowledgedReceipt, V5DaemonTaskSnapshot, V5InvocationResponse,
};
use unica_execution_contract::invocation::{InvocationId, TaskId};
use uuid::{Uuid, Variant, Version};
use {
    unica_execution_contract::result_size::MAX_CANONICAL_RESULT_BYTES,
    unica_execution_contract::result_size::MAX_TASK_RECORD_ENVELOPE_BYTES,
};

pub const DAEMON_PROTOCOL_VERSION: u32 = super::identity::DAEMON_PROTOCOL_VERSION;
pub const DAEMON_PROTOCOL_IDENTITY: &str = "unica-daemon-jsonl-5";
pub const V5_ENDPOINT_SCHEMA_VERSION: u32 = 1;
// resource-limit: daemon.v5-endpoint-record-bytes
// class: format
// unit: bytes
// scope: record
// value: 16384
// resource: Размер файла записи конечной точки демона v5.
// status: unproven
// origin: коммит 4ed8661c6 (feat(v13): wire hidden receipt ledger shell)
// problem: неизвестно
// on-reach: запись отвергается: «v5 daemon endpoint record exceeds the byte limit»
pub const MAX_V5_ENDPOINT_RECORD_BYTES: usize = 16 * 1024;
/// Bound of the first frame of a connection, `\n` included. Before the token
/// is checked only a `hello` of a few hundred bytes is legitimate, and the
/// number of connections is not capped (`INV.RUNTIME.DAEMON-CONNECTION-ADMISSION`):
/// an unauthenticated peer can make the daemon hold at most this much.
// resource-limit: daemon.v5-handshake-line-bytes
// class: format
// unit: bytes
// scope: frame
// value: 16384
// resource: Размер первой строки соединения до проверки токена, вместе с переводом строки.
// status: unproven
// origin: #1309 (#1402)
// problem: Число соединений не ограничено, поэтому неаутентифицированный пир может заставить демон держать не больше этого объёма.
// on-reach: кадр отвергается ответом invalid_request, соединение закрывается
// decision: закреплено правилом
// decision-source: arch/rules/runtime/daemon-request-framing.md
pub const MAX_V5_HANDSHAKE_LINE_BYTES: usize = 16 * 1024;
/// Bound of one authenticated request frame, `\n` included.
///
/// Temporary, without a measured basis (#1309, #1312): the former 16 KiB cut
/// an ordinary `unica.apply` with a BSL procedure of a few pages. The value is
/// chosen far above the payloads seen in work: the largest module of a typical
/// configuration (UT, 7.6 MB) is 7.9 MB as a JSON string, so its whole text
/// fits eight times over, and twice over the 32 MiB file ceiling of `apply`.
/// The daemon holds a frame, its parsed arguments and their canonical hash at
/// once, so one request costs several times its size; the bound keeps that
/// finite. The frontend refuses a larger call before sending it and names both
/// numbers (`V5TransportError::RequestTooLarge`).
// resource-limit: daemon.v5-request-line-bytes
// class: format
// unit: bytes
// scope: frame
// value: 67108864
// resource: Размер одного аутентифицированного кадра запроса JSONL, вместе с переводом строки.
// status: unproven
// origin: #1309 (#1402)
// problem: Демон держит кадр, разобранные аргументы и их канонический хеш одновременно; предел делает этот расход конечным, а прежние 16 КиБ резали обычный apply.
// on-reach: frontend отказывает до отправки: provider_limit_exceeded, исход fixCall, предел и фактический размер; демон отвергает больший кадр
// decision: закреплено правилом
// decision-source: arch/rules/runtime/daemon-request-framing.md
pub const MAX_V5_REQUEST_LINE_BYTES: usize = 64 * 1024 * 1024;
// resource-limit: daemon.v5-response-line-bytes
// class: result
// unit: bytes
// scope: frame
// derived: true
// resource: Размер одного кадра ответа демона по протоколу v5: канонический результат плюс запас конверта.
// status: unproven
// origin: коммит de0ae463d (feat(daemon): add strict protocol v5 shell)
// problem: неизвестно
// on-reach: кадр отвергается ошибкой «v5 daemon response frame exceeds the byte limit»
// issue: #1119
// decision: закреплено правилом INV.WIRE.DAEMON-RESPONSE-SIZE
// decision-source: arch/rules/runtime/daemon-response-size.md
// review: #1119 PR9
pub const MAX_V5_RESPONSE_LINE_BYTES: usize =
    MAX_CANONICAL_RESULT_BYTES + MAX_TASK_RECORD_ENVELOPE_BYTES;
// resource-limit: daemon.v5-wait-ms
// class: deadline
// unit: ms
// scope: request
// value: 7000
// resource: Верхняя граница бюджета прямого ответа и ожидания задания в запросе протокола v5.
// status: unproven
// origin: коммит de0ae463d (feat(daemon): add strict protocol v5 shell)
// problem: неизвестно
// on-reach: запрос отвергается: «v5 invocation response budget exceeds 7000 ms» или «v5 task wait exceeds 7000 ms»
// decision: закреплено правилом
// decision-source: arch/rules/runtime/daemon-protocol.md
const MAX_V5_WAIT_MS: u64 = 7_000;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5EndpointRecord {
    schema_version: u32,
    protocol_version: u32,
    core_identity: CoreIdentity,
    pid: u32,
    host: String,
    port: u16,
    token: String,
    instance_id: String,
}

impl fmt::Debug for V5EndpointRecord {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("V5EndpointRecord")
            .field("schema_version", &self.schema_version)
            .field("protocol_version", &self.protocol_version)
            .field("core_identity", &self.core_identity)
            .field("pid", &self.pid)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("token", &"<redacted>")
            .field("instance_id", &"<redacted>")
            .finish()
    }
}

impl V5EndpointRecord {
    pub fn new(core_identity: CoreIdentity, port: u16) -> Result<Self, String> {
        if core_identity != CoreIdentity::production_v5() {
            return Err("v5 endpoint requires the exact protocol-v5 core identity".to_string());
        }
        let record = Self {
            schema_version: V5_ENDPOINT_SCHEMA_VERSION,
            protocol_version: DAEMON_PROTOCOL_VERSION,
            core_identity,
            pid: std::process::id(),
            host: Ipv4Addr::LOCALHOST.to_string(),
            port,
            token: Uuid::new_v4().to_string(),
            instance_id: Uuid::new_v4().to_string(),
        };
        record.validate()?;
        Ok(record)
    }

    pub fn validate(&self) -> Result<(), String> {
        self.validate_for_core(&CoreIdentity::production_v5())
    }

    fn validate_for_core(&self, expected: &CoreIdentity) -> Result<(), String> {
        if self.schema_version != V5_ENDPOINT_SCHEMA_VERSION {
            return Err("unsupported v5 daemon endpoint schema".to_string());
        }
        if self.protocol_version != DAEMON_PROTOCOL_VERSION {
            return Err("unsupported v5 daemon endpoint protocol".to_string());
        }
        if &self.core_identity != expected {
            return Err("v5 endpoint has a non-v5 core identity".to_string());
        }
        if self.pid == 0 || self.port == 0 || self.host != Ipv4Addr::LOCALHOST.to_string() {
            return Err("v5 daemon endpoint is not a valid loopback process record".to_string());
        }
        validate_uuid_v4(&self.token, "v5 daemon endpoint token")?;
        validate_uuid_v4(&self.instance_id, "v5 daemon endpoint instance")
    }

    pub fn core_identity(&self) -> &CoreIdentity {
        &self.core_identity
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub fn loopback_addr(&self) -> Result<SocketAddrV4, String> {
        self.validate()?;
        Ok(SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.port))
    }
}

pub fn parse_v5_endpoint_record(bytes: &[u8]) -> Result<V5EndpointRecord, String> {
    let record = decode_endpoint_record(bytes)?;
    record.validate()?;
    Ok(record)
}

/// Archive admission can recognize an abandoned endpoint of the known origin.
/// This never returns credentials or opens a connection to the old daemon.
pub(crate) fn validate_retained_v5_endpoint(
    bytes: &[u8],
    origin: &CoreIdentity,
) -> Result<(), String> {
    decode_endpoint_record(bytes)?.validate_for_core(origin)
}

fn decode_endpoint_record(bytes: &[u8]) -> Result<V5EndpointRecord, String> {
    if bytes.len() > MAX_V5_ENDPOINT_RECORD_BYTES {
        return Err("v5 daemon endpoint record exceeds the byte limit".to_string());
    }
    serde_json::from_slice(bytes)
        .map_err(|_| "v5 daemon endpoint record is not strict JSON".to_string())
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum V5HandshakeServerResponse {
    Ready {
        #[serde(rename = "protocolVersion")]
        protocol_version: u32,
        #[serde(rename = "coreIdentity")]
        core_identity: CoreIdentity,
        #[serde(rename = "daemonPid")]
        daemon_pid: u32,
        #[serde(rename = "instanceId")]
        instance_id: String,
    },
}

impl fmt::Debug for V5HandshakeServerResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ready {
                protocol_version,
                core_identity,
                daemon_pid,
                ..
            } => formatter
                .debug_struct("V5Ready")
                .field("protocol_version", protocol_version)
                .field("core_identity", core_identity)
                .field("daemon_pid", daemon_pid)
                .field("instance_id", &"<redacted>")
                .finish(),
        }
    }
}

impl V5HandshakeServerResponse {
    pub fn ready(record: &V5EndpointRecord) -> Self {
        Self::Ready {
            protocol_version: DAEMON_PROTOCOL_VERSION,
            core_identity: record.core_identity.clone(),
            daemon_pid: record.pid,
            instance_id: record.instance_id.clone(),
        }
    }

    pub fn matches_record(&self, record: &V5EndpointRecord) -> bool {
        matches!(
            self,
            Self::Ready {
                protocol_version: DAEMON_PROTOCOL_VERSION,
                core_identity,
                daemon_pid,
                instance_id,
            } if core_identity == record.core_identity()
                && *daemon_pid == record.pid()
                && instance_id == record.instance_id()
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum V5ClientRequestKind {
    Hello,
    Ping,
    Release,
    SubmitInvocation,
    GetTask,
    WaitTask,
    CancelTask,
    RecoverInvocationReceipt,
    AcknowledgeInvocationReceipt,
    CancelInvocation,
    FenceInvocationReceipt,
    LspOpen,
    LspNotify,
    LspCall,
    LspCancel,
    LspPoll,
    LspClose,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5InvocationRequest {
    invocation_id: InvocationId,
    reserved_task_id: TaskId,
    tool: V5ToolIdentity,
    arguments: Map<String, Value>,
    workspace_hint: String,
    /// Which host channel chose `workspace_hint`. It explains the directory to
    /// the caller and is not part of the request identity.
    workspace_origin: unica_bootstrap::WorkspaceOrigin,
    response_budget_ms: u64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present_bytes"
    )]
    response_budget_bytes: Option<usize>,
}

fn present_bytes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<usize>, D::Error> {
    usize::deserialize(d).map(Some)
}

impl V5InvocationRequest {
    fn is_change_control(&self) -> bool {
        self.tool == V5ToolIdentity::View
            && self
                .arguments
                .get("at")
                .and_then(Value::as_str)
                .is_some_and(|s| s.ends_with(".ChangeControl"))
    }
    /// This affects delivery only. It is not a public tool argument.
    pub fn with_control_budget(mut self, budget: unica_bootstrap::ResponseBudget) -> Self {
        if self.is_change_control() {
            self.response_budget_bytes = Some(budget.bytes());
        }
        self
    }

    pub fn response_budget_bytes(&self) -> Option<usize> {
        self.response_budget_bytes
    }

    pub fn new(
        invocation_id: InvocationId,
        reserved_task_id: TaskId,
        tool: V5ToolIdentity,
        arguments: Map<String, Value>,
        workspace: unica_bootstrap::ResolvedWorkspace,
        response_budget_ms: u64,
    ) -> Result<Self, String> {
        let request = Self {
            invocation_id,
            reserved_task_id,
            tool,
            arguments,
            workspace_hint: workspace.directory,
            workspace_origin: workspace.origin,
            response_budget_ms,
            response_budget_bytes: None,
        };
        request.validate()?;
        Ok(request)
    }

    pub fn invocation_id(&self) -> InvocationId {
        self.invocation_id
    }

    pub fn reserved_task_id(&self) -> TaskId {
        self.reserved_task_id
    }

    pub fn tool(&self) -> V5ToolIdentity {
        self.tool
    }

    pub fn arguments(&self) -> &Map<String, Value> {
        &self.arguments
    }

    pub fn workspace_hint(&self) -> &str {
        &self.workspace_hint
    }

    pub fn workspace_origin(&self) -> &unica_bootstrap::WorkspaceOrigin {
        &self.workspace_origin
    }

    pub fn response_budget_ms(&self) -> u64 {
        self.response_budget_ms
    }

    fn validate(&self) -> Result<(), String> {
        if self.response_budget_bytes.is_some_and(|n| {
            !self.is_change_control() || !(1024..=unica_bootstrap::MAX_RESPONSE_BUDGET).contains(&n)
        }) {
            return Err("invalid ChangeControl response size".into());
        }
        if self.response_budget_ms > MAX_V5_WAIT_MS {
            return Err("v5 invocation response budget exceeds 7000 ms".to_string());
        }
        if self.workspace_hint.is_empty() || self.workspace_hint.chars().any(char::is_control) {
            return Err("v5 invocation workspace hint must be non-empty text".to_string());
        }
        // The request scope hashes at most this much; the frame bound is far
        // larger and no longer keeps an oversized hint out by itself.
        if self.workspace_hint.len() > MAX_REQUEST_SCOPE_BYTES {
            return Err("v5 invocation workspace hint exceeds the request scope limit".to_string());
        }
        // The origin names a host capability or a project variable; both are
        // short identifiers that a result quotes verbatim.
        let name = match &self.workspace_origin {
            unica_bootstrap::WorkspaceOrigin::RequestMetadata { capability } => Some(capability),
            unica_bootstrap::WorkspaceOrigin::StartupEnvironment { variable, .. } => Some(variable),
            _ => None,
        };
        if name.is_some_and(|name| {
            name.is_empty() || name.len() > 128 || name.chars().any(char::is_control)
        }) {
            return Err("v5 invocation workspace origin must name a short identifier".to_string());
        }
        Ok(())
    }
}

impl fmt::Debug for V5InvocationRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("V5InvocationRequest")
            .field("invocation_id", &self.invocation_id)
            .field("reserved_task_id", &self.reserved_task_id)
            .field("tool", &self.tool)
            .field("arguments", &"<redacted>")
            .field("workspace_hint", &"<redacted>")
            .field("response_budget_ms", &self.response_budget_ms)
            .finish()
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum V5ClientRequest {
    Hello {
        #[serde(rename = "protocolVersion")]
        protocol_version: u32,
        token: String,
        #[serde(rename = "coreIdentity")]
        core_identity: CoreIdentity,
        #[serde(rename = "ownerLease")]
        owner_lease: String,
    },
    Ping {},
    Release {},
    SubmitInvocation {
        invocation: V5InvocationRequest,
    },
    GetTask {
        #[serde(rename = "taskId")]
        task_id: TaskId,
    },
    WaitTask {
        #[serde(rename = "taskId")]
        task_id: TaskId,
        #[serde(rename = "waitMs")]
        wait_ms: u64,
    },
    CancelTask {
        #[serde(rename = "taskId")]
        task_id: TaskId,
    },
    RecoverInvocationReceipt {
        #[serde(rename = "receiptKey")]
        receipt_key: ReceiptKey,
    },
    AcknowledgeInvocationReceipt {
        #[serde(rename = "receiptKey")]
        receipt_key: ReceiptKey,
        #[serde(rename = "terminalDigest")]
        terminal_digest: TerminalDigest,
    },
    CancelInvocation {
        #[serde(rename = "receiptKey")]
        receipt_key: ReceiptKey,
    },
    /// After a lost submit response with no receipt yet: keep a frame of
    /// this exact key that is still on its way from ever running, for as
    /// long as such a frame can still arrive. A key the daemon already holds
    /// is answered like its recovery.
    FenceInvocationReceipt {
        #[serde(rename = "receiptKey")]
        receipt_key: ReceiptKey,
    },
    /// Open an LSP session bound to this connection: it ends when the
    /// connection ends. Its notifications travel on the same connection.
    LspOpen {
        #[serde(rename = "workspaceFolders")]
        workspace_folders: Vec<V5LspWorkspaceFolder>,
        /// The editor declared `workspace.diagnostics.refreshSupport`.
        #[serde(
            rename = "diagnosticsRefresh",
            default,
            skip_serializing_if = "std::ops::Not::not"
        )]
        diagnostics_refresh: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        locale: Option<lsp::V5LspLocale>,
    },
    LspNotify {
        session: V5LspSessionId,
        notification: V5LspNotification,
    },
    /// One editor request on the LSP lane. `request` is the frontend's own
    /// number for it, unique among the session's requests in flight.
    LspCall {
        session: V5LspSessionId,
        request: u64,
        #[serde(rename = "budgetMs")]
        budget_ms: u64,
        call: V5LspCall,
    },
    LspCancel {
        session: V5LspSessionId,
        request: u64,
    },
    LspPoll {
        session: V5LspSessionId,
        #[serde(rename = "waitMs")]
        wait_ms: u64,
    },
    LspClose {
        session: V5LspSessionId,
    },
}

impl V5ClientRequest {
    pub fn kind(&self) -> V5ClientRequestKind {
        match self {
            Self::Hello { .. } => V5ClientRequestKind::Hello,
            Self::Ping {} => V5ClientRequestKind::Ping,
            Self::Release {} => V5ClientRequestKind::Release,
            Self::SubmitInvocation { .. } => V5ClientRequestKind::SubmitInvocation,
            Self::GetTask { .. } => V5ClientRequestKind::GetTask,
            Self::WaitTask { .. } => V5ClientRequestKind::WaitTask,
            Self::CancelTask { .. } => V5ClientRequestKind::CancelTask,
            Self::RecoverInvocationReceipt { .. } => V5ClientRequestKind::RecoverInvocationReceipt,
            Self::AcknowledgeInvocationReceipt { .. } => {
                V5ClientRequestKind::AcknowledgeInvocationReceipt
            }
            Self::CancelInvocation { .. } => V5ClientRequestKind::CancelInvocation,
            Self::FenceInvocationReceipt { .. } => V5ClientRequestKind::FenceInvocationReceipt,
            Self::LspOpen { .. } => V5ClientRequestKind::LspOpen,
            Self::LspNotify { .. } => V5ClientRequestKind::LspNotify,
            Self::LspCall { .. } => V5ClientRequestKind::LspCall,
            Self::LspCancel { .. } => V5ClientRequestKind::LspCancel,
            Self::LspPoll { .. } => V5ClientRequestKind::LspPoll,
            Self::LspClose { .. } => V5ClientRequestKind::LspClose,
        }
    }

    pub fn hello_protocol_version(&self) -> Option<u32> {
        match self {
            Self::Hello {
                protocol_version, ..
            } => Some(*protocol_version),
            _ => None,
        }
    }

    pub fn hello_parts(&self) -> Option<(u32, &str, &CoreIdentity, &str)> {
        match self {
            Self::Hello {
                protocol_version,
                token,
                core_identity,
                owner_lease,
            } => Some((*protocol_version, token, core_identity, owner_lease)),
            _ => None,
        }
    }

    fn validate(&self) -> Result<(), String> {
        match self {
            Self::Hello {
                token, owner_lease, ..
            } => {
                validate_uuid_v4(token, "v5 daemon handshake token")?;
                validate_uuid_v4(owner_lease, "v5 daemon owner lease")
            }
            Self::SubmitInvocation { invocation } => invocation.validate(),
            Self::WaitTask { wait_ms, .. } if *wait_ms > MAX_V5_WAIT_MS => {
                Err("v5 task wait exceeds 7000 ms".to_string())
            }
            Self::LspOpen {
                workspace_folders, ..
            } => lsp::validate_open(workspace_folders),
            Self::LspNotify {
                session,
                notification,
            } => {
                session.validate()?;
                lsp::validate_notification(notification)
            }
            Self::LspCall { budget_ms, .. } if *budget_ms > MAX_V5_WAIT_MS => {
                Err("v5 lsp call budget exceeds 7000 ms".to_string())
            }
            Self::LspCall { session, call, .. } => {
                session.validate()?;
                lsp::validate_call(call)
            }
            Self::LspPoll { wait_ms, .. } if *wait_ms > MAX_V5_WAIT_MS => {
                Err("v5 lsp poll wait exceeds 7000 ms".to_string())
            }
            Self::LspCancel { session, .. }
            | Self::LspPoll { session, .. }
            | Self::LspClose { session } => session.validate(),
            Self::Ping {}
            | Self::Release {}
            | Self::GetTask { .. }
            | Self::WaitTask { .. }
            | Self::CancelTask { .. }
            | Self::RecoverInvocationReceipt { .. }
            | Self::AcknowledgeInvocationReceipt { .. }
            | Self::CancelInvocation { .. }
            | Self::FenceInvocationReceipt { .. } => Ok(()),
        }
    }
}

impl fmt::Debug for V5ClientRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hello {
                protocol_version,
                core_identity,
                ..
            } => formatter
                .debug_struct("V5Hello")
                .field("protocol_version", protocol_version)
                .field("token", &"<redacted>")
                .field("core_identity", core_identity)
                .field("owner_lease", &"<redacted>")
                .finish(),
            Self::Ping {} => formatter.write_str("V5Ping"),
            Self::Release {} => formatter.write_str("V5Release"),
            Self::SubmitInvocation { invocation } => formatter
                .debug_struct("V5SubmitInvocation")
                .field("invocation", invocation)
                .finish(),
            Self::GetTask { task_id } => formatter
                .debug_struct("V5GetTask")
                .field("task_id", task_id)
                .finish(),
            Self::WaitTask { task_id, wait_ms } => formatter
                .debug_struct("V5WaitTask")
                .field("task_id", task_id)
                .field("wait_ms", wait_ms)
                .finish(),
            Self::CancelTask { task_id } => formatter
                .debug_struct("V5CancelTask")
                .field("task_id", task_id)
                .finish(),
            Self::RecoverInvocationReceipt { .. } => {
                formatter.write_str("V5RecoverInvocationReceipt")
            }
            Self::AcknowledgeInvocationReceipt { .. } => {
                formatter.write_str("V5AcknowledgeInvocationReceipt")
            }
            Self::CancelInvocation { .. } => formatter.write_str("V5CancelInvocation"),
            Self::FenceInvocationReceipt { .. } => formatter.write_str("V5FenceInvocationReceipt"),
            Self::LspOpen {
                workspace_folders,
                diagnostics_refresh,
                ..
            } => formatter
                .debug_struct("V5LspOpen")
                .field("workspace_folders", &workspace_folders.len())
                .field("diagnostics_refresh", diagnostics_refresh)
                .finish(),
            Self::LspNotify { notification, .. } => formatter
                .debug_struct("V5LspNotify")
                .field("notification", notification)
                .finish_non_exhaustive(),
            Self::LspCall {
                request, budget_ms, ..
            } => formatter
                .debug_struct("V5LspCall")
                .field("request", request)
                .field("budget_ms", budget_ms)
                .finish_non_exhaustive(),
            Self::LspCancel { request, .. } => formatter
                .debug_struct("V5LspCancel")
                .field("request", request)
                .finish_non_exhaustive(),
            Self::LspPoll { wait_ms, .. } => formatter
                .debug_struct("V5LspPoll")
                .field("wait_ms", wait_ms)
                .finish_non_exhaustive(),
            Self::LspClose { .. } => formatter.write_str("V5LspClose"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum V5DaemonErrorCode {
    InvalidRequest,
    HandshakeRequired,
    ProtocolMismatch,
    CoreMismatch,
    Unauthorized,
    DuplicateLease,
    Overloaded,
    OwnerCapacity,
    ReceiptNotFound,
    ReceiptExpired,
    ReceiptCapacity,
    TombstoneCapacity,
    InvocationIdentityMismatch,
    TaskNotFound,
    TaskExpired,
    StoreFailed,
    DurabilityUncertain,
    StoreCommitUncertain,
}

impl V5DaemonErrorCode {
    pub const ALL: [Self; 18] = [
        Self::InvalidRequest,
        Self::HandshakeRequired,
        Self::ProtocolMismatch,
        Self::CoreMismatch,
        Self::Unauthorized,
        Self::DuplicateLease,
        Self::Overloaded,
        Self::OwnerCapacity,
        Self::ReceiptNotFound,
        Self::ReceiptExpired,
        Self::ReceiptCapacity,
        Self::TombstoneCapacity,
        Self::InvocationIdentityMismatch,
        Self::TaskNotFound,
        Self::TaskExpired,
        Self::StoreFailed,
        Self::DurabilityUncertain,
        Self::StoreCommitUncertain,
    ];
}

impl fmt::Display for V5DaemonErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let code = match self {
            Self::InvalidRequest => "invalid_request",
            Self::HandshakeRequired => "handshake_required",
            Self::ProtocolMismatch => "protocol_mismatch",
            Self::CoreMismatch => "core_mismatch",
            Self::Unauthorized => "unauthorized",
            Self::DuplicateLease => "duplicate_lease",
            Self::Overloaded => "overloaded",
            Self::OwnerCapacity => "owner_capacity",
            Self::ReceiptNotFound => "receipt_not_found",
            Self::ReceiptExpired => "receipt_expired",
            Self::ReceiptCapacity => "receipt_capacity",
            Self::TombstoneCapacity => "tombstone_capacity",
            Self::InvocationIdentityMismatch => "invocation_identity_mismatch",
            Self::TaskNotFound => "task_not_found",
            Self::TaskExpired => "task_expired",
            Self::StoreFailed => "store_failed",
            Self::DurabilityUncertain => "durability_uncertain",
            Self::StoreCommitUncertain => "store_commit_uncertain",
        };
        formatter.write_str(code)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum V5ProbeResponseKind {
    Pong,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum V5ProbeServerResponse {
    Pong {},
    Error { code: V5DaemonErrorCode },
}

impl V5ProbeServerResponse {
    pub fn kind(&self) -> V5ProbeResponseKind {
        match self {
            Self::Pong {} => V5ProbeResponseKind::Pong,
            Self::Error { .. } => V5ProbeResponseKind::Error,
        }
    }

    pub fn error_code(&self) -> Option<V5DaemonErrorCode> {
        match self {
            Self::Error { code } => Some(*code),
            Self::Pong {} => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum V5ServerResponse {
    Ready {
        protocol_version: u32,
        core_identity: CoreIdentity,
        daemon_pid: u32,
        instance_id: String,
    },
    Pong,
    Released,
    Invocation {
        outcome: V5InvocationResponse,
    },
    Task {
        snapshot: V5DaemonTaskSnapshot,
    },
    InvocationAcknowledged {
        acknowledgement: V5AcknowledgedReceipt,
    },
    Error {
        code: V5DaemonErrorCode,
    },
    LspOpened {
        session: V5LspSessionId,
        capabilities: V5LspCapabilities,
        workspaces: Vec<V5LspWorkspaceSpace>,
    },
    LspAnswer {
        outcome: V5LspOutcome,
    },
    /// The LSP notification, cancellation or close was taken.
    LspAccepted {},
    LspNotifications {
        items: Vec<V5LspServerNotification>,
    },
    LspRefused {
        failure: V5LspFailure,
    },
}

pub struct DecodedV5Request {
    raw_frame: Vec<u8>,
    request: V5ClientRequest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrictV5SubmitError {
    NonSubmitFrame,
    ForeignCoreIdentity,
    InvalidRequestScope,
}

impl fmt::Display for StrictV5SubmitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NonSubmitFrame => "strict v5 submit requires a submit_invocation frame",
            Self::ForeignCoreIdentity => {
                "strict v5 submit requires the runtime-owned production-v5 identity"
            }
            Self::InvalidRequestScope => "strict v5 submit has an invalid request scope",
        })
    }
}

impl std::error::Error for StrictV5SubmitError {}

impl DecodedV5Request {
    pub fn raw_frame(&self) -> &[u8] {
        &self.raw_frame
    }

    pub fn request(&self) -> &V5ClientRequest {
        &self.request
    }

    pub fn into_request(self) -> V5ClientRequest {
        self.request
    }

    pub fn into_strict_submit(
        self,
        runtime_core_identity: &CoreIdentity,
    ) -> Result<StrictSubmit<V5InvocationRequest>, StrictV5SubmitError> {
        if runtime_core_identity != &CoreIdentity::production_v5() {
            return Err(StrictV5SubmitError::ForeignCoreIdentity);
        }
        let V5ClientRequest::SubmitInvocation { invocation } = self.request else {
            return Err(StrictV5SubmitError::NonSubmitFrame);
        };
        let scope = request_scope_hash(invocation.workspace_hint())
            .map_err(|_| StrictV5SubmitError::InvalidRequestScope)?;
        let identity = RequestIdentity::new(
            runtime_core_identity.digest().clone(),
            invocation.tool(),
            normalized_arguments_hash(invocation.arguments()),
            scope,
        );
        let receipt_key = ReceiptKey::new(
            invocation.invocation_id(),
            invocation.reserved_task_id(),
            identity,
        );
        let receipt_key_digest = receipt_key_digest(&receipt_key);
        Ok(StrictSubmit::new(
            invocation,
            receipt_key,
            receipt_key_digest,
        ))
    }
}

#[derive(Debug)]
pub enum V5RequestFrameError {
    Read(io::Error),
    InvalidRequest(String),
}

impl fmt::Display for V5RequestFrameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(error) => write!(formatter, "read v5 daemon request frame: {error}"),
            Self::InvalidRequest(error) => formatter.write_str(error),
        }
    }
}

impl std::error::Error for V5RequestFrameError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read(error) => Some(error),
            Self::InvalidRequest(_) => None,
        }
    }
}

pub fn read_and_decode_v5_request<R: BufRead>(
    reader: &mut R,
) -> Result<DecodedV5Request, V5RequestFrameError> {
    let raw_frame = read_bounded_v5_request_frame(reader).map_err(V5RequestFrameError::Read)?;
    decode_v5_request_frame(raw_frame)
}

pub fn read_and_decode_v5_request_before<R, F>(
    reader: &mut R,
    before_fill: F,
) -> Result<DecodedV5Request, V5RequestFrameError>
where
    R: BufRead,
    F: FnMut(&mut R) -> io::Result<()>,
{
    let raw_frame = read_bounded_v5_request_frame_before(reader, before_fill)
        .map_err(V5RequestFrameError::Read)?;
    decode_v5_request_frame(raw_frame)
}

pub fn decode_v5_request_frame(
    raw_frame: Vec<u8>,
) -> Result<DecodedV5Request, V5RequestFrameError> {
    let request =
        decode_v5_client_request(&raw_frame).map_err(V5RequestFrameError::InvalidRequest)?;
    Ok(DecodedV5Request { raw_frame, request })
}

pub fn read_bounded_v5_request_frame<R: BufRead>(reader: &mut R) -> io::Result<Vec<u8>> {
    read_bounded_json_line_with_limit(reader, MAX_V5_REQUEST_LINE_BYTES)
}

pub fn read_bounded_v5_request_frame_before<R, F>(
    reader: &mut R,
    before_fill: F,
) -> io::Result<Vec<u8>>
where
    R: BufRead,
    F: FnMut(&mut R) -> io::Result<()>,
{
    read_bounded_json_line_with_limit_before(reader, MAX_V5_REQUEST_LINE_BYTES, before_fill)
}

/// The first frame of a connection, read before its token is checked.
pub fn read_bounded_v5_handshake_frame_before<R, F>(
    reader: &mut R,
    before_fill: F,
) -> io::Result<Vec<u8>>
where
    R: BufRead,
    F: FnMut(&mut R) -> io::Result<()>,
{
    read_bounded_json_line_with_limit_before(reader, MAX_V5_HANDSHAKE_LINE_BYTES, before_fill)
}

pub fn read_bounded_v5_probe_response_frame<R: BufRead>(reader: &mut R) -> io::Result<Vec<u8>> {
    read_bounded_json_line_with_limit(reader, MAX_V5_RESPONSE_LINE_BYTES)
}

pub fn read_bounded_v5_probe_response_frame_before<R, F>(
    reader: &mut R,
    before_fill: F,
) -> io::Result<Vec<u8>>
where
    R: BufRead,
    F: FnMut(&mut R) -> io::Result<()>,
{
    read_bounded_json_line_with_limit_before(reader, MAX_V5_RESPONSE_LINE_BYTES, before_fill)
}

fn read_bounded_json_line_with_limit<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> io::Result<Vec<u8>> {
    read_json_line_with_polling(reader, max_bytes, FramePolling::ReturnError, |_| Ok(()))
}

fn read_bounded_json_line_with_limit_before<R, F>(
    reader: &mut R,
    max_bytes: usize,
    before_fill: F,
) -> io::Result<Vec<u8>>
where
    R: BufRead,
    F: FnMut(&mut R) -> io::Result<()>,
{
    read_json_line_with_polling(
        reader,
        max_bytes,
        FramePolling::CheckAndContinue,
        before_fill,
    )
}

enum FramePolling {
    ReturnError,
    CheckAndContinue,
}

fn read_json_line_with_polling<R, F>(
    reader: &mut R,
    max_bytes: usize,
    polling: FramePolling,
    mut before_fill: F,
) -> io::Result<Vec<u8>>
where
    R: BufRead,
    F: FnMut(&mut R) -> io::Result<()>,
{
    let mut line = Vec::new();
    loop {
        before_fill(reader)?;
        let buffer = match reader.fill_buf() {
            Ok(buffer) => buffer,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error)
                if matches!(polling, FramePolling::CheckAndContinue)
                    && matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
            {
                // Keep the consumed prefix owned by this read. Its checkpoint
                // decides whether the original deadline or an explicit stop
                // ends the request before another socket poll.
                continue;
            }
            Err(error) => return Err(error),
        };
        if buffer.is_empty() {
            return if line.is_empty() {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "v5 JSON line ended before data",
                ))
            } else {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "v5 JSON line is missing its terminator",
                ))
            };
        }
        let newline = buffer.iter().position(|byte| *byte == b'\n');
        let take = newline.map_or(buffer.len(), |position| position + 1);
        if line.len().saturating_add(take) > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "v5 daemon JSON line exceeds the byte limit",
            ));
        }
        line.extend_from_slice(&buffer[..take]);
        reader.consume(take);
        if newline.is_some() {
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "v5 daemon JSON line is empty",
                ));
            }
            return Ok(line);
        }
    }
}

pub fn decode_v5_client_request(bytes: &[u8]) -> Result<V5ClientRequest, String> {
    ensure_frame_fits(bytes, MAX_V5_REQUEST_LINE_BYTES, "request")?;
    let request: V5ClientRequest = serde_json::from_slice(bytes)
        .map_err(|_| "v5 daemon request is not strict versioned JSON".to_string())?;
    request.validate()?;
    Ok(request)
}

pub fn decode_v5_probe_response(bytes: &[u8]) -> Result<V5ProbeServerResponse, String> {
    ensure_frame_fits(bytes, MAX_V5_RESPONSE_LINE_BYTES, "response")?;
    serde_json::from_slice(bytes)
        .map_err(|_| "v5 daemon probe response is not strict versioned JSON".to_string())
}

pub fn decode_v5_server_response(bytes: &[u8]) -> Result<V5ServerResponse, String> {
    ensure_frame_fits(bytes, MAX_V5_RESPONSE_LINE_BYTES, "response")?;
    let response: V5ServerResponse = serde_json::from_slice(bytes)
        .map_err(|_| "v5 daemon response is not strict versioned JSON".to_string())?;
    if let V5ServerResponse::Invocation {
        outcome: V5InvocationResponse::Direct { receipt },
    } = &response
    {
        // This receipt already owns a saved terminal. Recheck its canonical
        // bytes and digest without applying the current admission policy.
        let terminal =
            canonical_v5_terminal_from_shared(std::sync::Arc::new(receipt.terminal().clone()))
                .map_err(|_| "v5 daemon direct receipt terminal is not canonical".to_string())?;
        if terminal.digest() != receipt.terminal_digest() {
            return Err("v5 daemon direct receipt terminal digest does not match".to_string());
        }
    }
    match &response {
        V5ServerResponse::LspOpened {
            session,
            workspaces,
            ..
        } => {
            session.validate()?;
            workspaces
                .iter()
                .try_for_each(V5LspWorkspaceSpace::validate)?
        }
        V5ServerResponse::LspNotifications { items } => items
            .iter()
            .try_for_each(V5LspServerNotification::validate)?,
        _ => {}
    }
    Ok(response)
}

#[cfg(feature = "receipt-ledger-test-support")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrictV5EnvelopeCase {
    MissingInvocationId,
    NoncanonicalInvocationId,
    MissingReservedTaskId,
    NoncanonicalReservedTaskId,
    UnknownTool,
    UnknownField,
    MalformedArguments,
    OversizedArguments,
    ResponseBudgetAboveMaximum,
    EmptyWorkspaceHint,
    WorkspaceHintWithControl,
    MalformedWorkspaceHint,
    OversizedWorkspaceHint,
}

#[cfg(all(test, feature = "receipt-ledger-test-support"))]
impl StrictV5EnvelopeCase {
    const ALL: [Self; 13] = [
        Self::MissingInvocationId,
        Self::NoncanonicalInvocationId,
        Self::MissingReservedTaskId,
        Self::NoncanonicalReservedTaskId,
        Self::UnknownTool,
        Self::UnknownField,
        Self::MalformedArguments,
        Self::OversizedArguments,
        Self::ResponseBudgetAboveMaximum,
        Self::EmptyWorkspaceHint,
        Self::WorkspaceHintWithControl,
        Self::MalformedWorkspaceHint,
        Self::OversizedWorkspaceHint,
    ];
}

#[cfg(feature = "receipt-ledger-test-support")]
pub fn strict_envelope_case_frame(case: StrictV5EnvelopeCase) -> Result<Vec<u8>, String> {
    use serde_json::{json, Value};

    let mut envelope = json!({
        "kind": "submit_invocation",
        "invocation": {
            "invocationId": "11111111-1111-4111-8111-111111111111",
            "reservedTaskId": "22222222-2222-4222-8222-222222222222",
            "tool": "unica.view",
            "arguments": {},
            "workspaceHint": "workspace-a",
            "workspaceOrigin": {"channel": "launchCwd"},
            "responseBudgetMs": 7_000
        }
    });
    let invocation = envelope
        .get_mut("invocation")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| "strict envelope fixture lost invocation object".to_string())?;
    match case {
        StrictV5EnvelopeCase::MissingInvocationId => {
            invocation.remove("invocationId");
        }
        StrictV5EnvelopeCase::NoncanonicalInvocationId => {
            invocation.insert("invocationId".to_string(), json!("not-a-uuid"));
        }
        StrictV5EnvelopeCase::MissingReservedTaskId => {
            invocation.remove("reservedTaskId");
        }
        StrictV5EnvelopeCase::NoncanonicalReservedTaskId => {
            invocation.insert("reservedTaskId".to_string(), json!("not-a-uuid"));
        }
        StrictV5EnvelopeCase::UnknownTool => {
            invocation.insert("tool".to_string(), json!("unica.unknown"));
        }
        StrictV5EnvelopeCase::UnknownField => {
            invocation.insert("unknownField".to_string(), json!(true));
        }
        StrictV5EnvelopeCase::MalformedArguments => {
            invocation.insert("arguments".to_string(), json!([]));
        }
        StrictV5EnvelopeCase::OversizedArguments => {
            invocation.insert(
                "arguments".to_string(),
                json!({"oversized": "x".repeat(MAX_V5_REQUEST_LINE_BYTES)}),
            );
        }
        StrictV5EnvelopeCase::ResponseBudgetAboveMaximum => {
            invocation.insert("responseBudgetMs".to_string(), json!(7_001));
        }
        StrictV5EnvelopeCase::EmptyWorkspaceHint => {
            invocation.insert("workspaceHint".to_string(), json!(""));
        }
        StrictV5EnvelopeCase::WorkspaceHintWithControl => {
            invocation.insert("workspaceHint".to_string(), json!("workspace\u{0}a"));
        }
        StrictV5EnvelopeCase::MalformedWorkspaceHint => {
            invocation.insert("workspaceHint".to_string(), json!({"not": "text"}));
        }
        StrictV5EnvelopeCase::OversizedWorkspaceHint => {
            invocation.insert(
                "workspaceHint".to_string(),
                json!("x".repeat(MAX_REQUEST_SCOPE_BYTES + 1)),
            );
        }
    }
    serde_json::to_vec(&envelope)
        .map_err(|_| "encode strict protocol-v5 malformed-envelope fixture".to_string())
}

fn ensure_frame_fits(bytes: &[u8], max_bytes: usize, kind: &str) -> Result<(), String> {
    if bytes.len().saturating_add(1) > max_bytes {
        return Err(format!("v5 daemon {kind} frame exceeds the byte limit"));
    }
    Ok(())
}

fn validate_uuid_v4(value: &str, field: &str) -> Result<(), String> {
    let parsed = Uuid::parse_str(value).map_err(|_| format!("{field} is not a UUID"))?;
    if value.len() != 36
        || parsed.hyphenated().to_string() != value
        || parsed.get_variant() != Variant::RFC4122
        || parsed.get_version() != Some(Version::Random)
    {
        return Err(format!("{field} is not a canonical UUIDv4"));
    }
    Ok(())
}

/// Task response frames shared by the client and MCP tests: one strict
/// `completed` frame and complete frames the strict decoder must refuse.
#[cfg(any(test, feature = "test-support"))]
pub mod task_frame_fixtures {
    use super::{V5DaemonTaskSnapshot, V5ServerResponse};
    use unica_execution_contract::invocation::{DomainResult, InvocationId, TaskId};

    /// Carried by the strict frame's result; it must never reach a caller
    /// unless the whole frame is accepted.
    pub const RESULT_MARKER: &str = "task-frame-secret";

    pub fn completed_task_response(task_id: TaskId) -> serde_json::Value {
        let snapshot = V5DaemonTaskSnapshot::Completed {
            choice_request: None,
            task_id,
            invocation_id: InvocationId::new(),
            receipt_key_digest: "07".repeat(32).parse().unwrap(),
            created_at_epoch_ms: 1_777_012_345_678,
            updated_at_epoch_ms: 1_777_012_346_789,
            ttl_ms: 3_600_000,
            poll_interval_ms: 250,
            version: 2,
            cancel_requested: false,
            terminal_epoch_ms: 1_777_012_346_789,
            terminal_digest: "09".repeat(32).parse().unwrap(),
            result: Box::new(DomainResult::success(format!(
                "/private/{RESULT_MARKER} bearer-{RESULT_MARKER}"
            ))),
        };
        serde_json::to_value(V5ServerResponse::Task { snapshot }).unwrap()
    }

    pub fn frame(value: &serde_json::Value) -> Vec<u8> {
        let mut bytes = serde_json::to_vec(value).unwrap();
        bytes.push(b'\n');
        bytes
    }

    /// Complete frames that violate the status/result/failure matrix, break
    /// the JSON or carry an unknown response kind.
    pub fn malformed_task_frames(task_id: TaskId) -> Vec<(&'static str, Vec<u8>)> {
        let mut completed_without_result = completed_task_response(task_id);
        completed_without_result["snapshot"]
            .as_object_mut()
            .unwrap()
            .remove("result");
        let mut failed_with_result = completed_task_response(task_id);
        failed_with_result["snapshot"]["status"] = "failed".into();
        failed_with_result["snapshot"]["reason"] = "invocation_failed".into();
        let mut working_with_result = completed_task_response(task_id);
        working_with_result["snapshot"]["status"] = "working".into();
        let mut broken_json = frame(&completed_task_response(task_id));
        broken_json.truncate(broken_json.len() / 2);
        broken_json.push(b'\n');
        vec![
            ("completed without result", frame(&completed_without_result)),
            ("failed with result", frame(&failed_with_result)),
            ("working with result", frame(&working_with_result)),
            ("broken json", broken_json),
            (
                "unknown kind",
                frame(&serde_json::json!({"kind": "mystery", "snapshot": {}})),
            ),
        ]
    }
}

#[cfg(feature = "receipt-ledger-test-support")]
pub fn encode_strict_v5_response_jsonl(response: &V5ServerResponse) -> Result<Vec<u8>, String> {
    let mut encoded = serde_json::to_vec(response)
        .map_err(|_| "protocol-v5 response could not be serialized".to_owned())?;
    if encoded.len().saturating_add(1) > MAX_V5_RESPONSE_LINE_BYTES {
        return Err("protocol-v5 response exceeds the byte limit".to_owned());
    }
    let decoded = decode_v5_server_response(&encoded)?;
    if &decoded != response {
        return Err("protocol-v5 response changed across its strict codec".to_owned());
    }
    encoded.push(b'\n');
    Ok(encoded)
}

impl InvocationRequestFacts for V5InvocationRequest {
    fn reserved_task_id(&self) -> TaskId {
        V5InvocationRequest::reserved_task_id(self)
    }

    fn response_budget_ms(&self) -> u64 {
        V5InvocationRequest::response_budget_ms(self)
    }

    fn workspace_hint(&self) -> &str {
        V5InvocationRequest::workspace_hint(self)
    }
}

pub struct DecodedSubmitAdapter {
    decoded: DecodedV5Request,
    core_identity: CoreIdentity,
}

impl DecodedSubmitAdapter {
    pub fn new(decoded: DecodedV5Request, core_identity: CoreIdentity) -> Self {
        Self {
            decoded,
            core_identity,
        }
    }
}

impl DecodedSubmit<V5InvocationRequest> for DecodedSubmitAdapter {
    type Error = StrictV5SubmitError;

    fn reserved_task_id(&self) -> Option<TaskId> {
        match self.decoded.request() {
            V5ClientRequest::SubmitInvocation { invocation } => Some(invocation.reserved_task_id()),
            _ => None,
        }
    }

    fn into_strict_submit(
        self,
        expected_core: &CoreIdentityDigest,
    ) -> Result<StrictSubmit<V5InvocationRequest>, Self::Error> {
        if self.core_identity.digest() != expected_core {
            return Err(StrictV5SubmitError::ForeignCoreIdentity);
        }
        self.decoded.into_strict_submit(&self.core_identity)
    }
}

#[cfg(test)]
mod medium_tests {
    use super::*;
    use std::io::{BufRead, BufReader, Cursor, Read};

    const INVOCATION_ID: &str = "11111111-1111-4111-8111-111111111111";
    const TASK_ID: &str = "22222222-2222-4222-8222-222222222222";
    const CORE_IDENTITY: &str = "884b76181583ce34907a2a9758e2b493e5b40883e7cbb0d7f88dcec0e468cfa0";
    const ZERO_DIGEST: &str = "0000000000000000000000000000000000000000000000000000000000000000";
    const LSP_SESSION: &str = "55555555-5555-4555-8555-555555555555";
    const CANCELLED_DIGEST: &str =
        "f2d0423d2613a0d09397b750542e4542f7653d78ebd5e0448f1326d09145d9ae";

    fn receipt_key_json() -> String {
        format!(
            "{{\"invocationId\":\"{INVOCATION_ID}\",\"reservedTaskId\":\"{TASK_ID}\",\"coreIdentityDigest\":\"{CORE_IDENTITY}\",\"tool\":\"unica.view\",\"normalizedArgumentsHash\":\"{ZERO_DIGEST}\",\"requestScopeHash\":\"{ZERO_DIGEST}\"}}"
        )
    }

    /// rule: CTR.WIRE.DAEMON-INVOCATION-PROTOCOL
    #[test]
    fn strict_v5_server_response_round_trips_the_cr0_invocation_algebra() {
        let frames = [
            format!(
                "{{\"kind\":\"invocation\",\"outcome\":{{\"resultType\":\"receipt_pending\",\"receiptKey\":{},\"phase\":\"cancel_reserved\",\"acceptedEpochMs\":1700000000000,\"originalBudgetMs\":0,\"cancelRequested\":true}}}}",
                receipt_key_json()
            ),
            format!(
                "{{\"kind\":\"invocation\",\"outcome\":{{\"resultType\":\"direct\",\"receipt\":{{\"receiptKey\":{},\"terminal\":{{\"status\":\"cancelled\"}},\"terminalDigest\":\"{CANCELLED_DIGEST}\",\"terminalEpochMs\":1700000000000}}}}}}",
                receipt_key_json()
            ),
            "{\"kind\":\"error\",\"code\":\"receipt_not_found\"}".to_string(),
            "{\"kind\":\"lsp_opened\",\"session\":\"55555555-5555-4555-8555-555555555555\",\"capabilities\":{\"textDocumentSync\":\"incremental\",\"hover\":true,\"textDocumentContent\":true},\"workspaces\":[{\"folder\":\"file:///work\",\"space\":\"w1\"},{\"folder\":\"file:///other\",\"failure\":\"workspace_unavailable\"}]}".to_string(),
            "{\"kind\":\"lsp_answer\",\"outcome\":{\"result\":\"text\",\"text\":\"Процедура А()\"}}".to_string(),
            "{\"kind\":\"lsp_answer\",\"outcome\":{\"result\":\"hover\",\"contents\":\"**x**\"}}".to_string(),
            "{\"kind\":\"lsp_answer\",\"outcome\":{\"result\":\"hover\"}}".to_string(),
            "{\"kind\":\"lsp_answer\",\"outcome\":{\"result\":\"cancelled\"}}".to_string(),
            "{\"kind\":\"lsp_answer\",\"outcome\":{\"result\":\"failed\",\"failure\":\"deadline_exceeded\"}}".to_string(),
            "{\"kind\":\"lsp_accepted\"}".to_string(),
            "{\"kind\":\"lsp_notifications\",\"items\":[{\"kind\":\"log_message\",\"level\":\"info\",\"message\":\"ready\"}]}".to_string(),
            "{\"kind\":\"lsp_refused\",\"failure\":\"session_unknown\"}".to_string(),
        ];

        for frame in frames {
            let decoded = decode_v5_server_response(frame.as_bytes())
                .unwrap_or_else(|error| panic!("decode frozen response {frame}: {error}"));
            let encoded = serde_json::to_vec(&decoded).expect("encode typed response");
            let round_tripped =
                decode_v5_server_response(&encoded).expect("decode encoded typed response");
            assert_eq!(round_tripped, decoded);
        }
    }

    /// rule: CTR.WIRE.DAEMON-INVOCATION-PROTOCOL
    #[test]
    fn strict_v5_server_response_rejects_unknown_kinds_extra_fields_and_invalid_enums() {
        let cases = [
            ("unknown kind", "{\"kind\":\"future_response\"}".to_string()),
            (
                "provider failure code",
                "{\"kind\":\"lsp_refused\",\"failure\":\"bsl_ls_crashed\"}".to_string(),
            ),
            (
                "lsp outcome extra field",
                "{\"kind\":\"lsp_answer\",\"outcome\":{\"result\":\"cancelled\",\"reason\":\"x\"}}"
                    .to_string(),
            ),
            (
                "non-canonical lsp session",
                "{\"kind\":\"lsp_opened\",\"session\":\"x\",\"capabilities\":{\"textDocumentSync\":\"none\",\"hover\":false,\"textDocumentContent\":false},\"workspaces\":[]}"
                    .to_string(),
            ),
            (
                "workspace with both space and failure",
                "{\"kind\":\"lsp_opened\",\"session\":\"55555555-5555-4555-8555-555555555555\",\"capabilities\":{\"textDocumentSync\":\"none\",\"hover\":false,\"textDocumentContent\":false},\"workspaces\":[{\"folder\":\"file:///w\",\"space\":\"w1\",\"failure\":\"workspace_unavailable\"}]}"
                    .to_string(),
            ),
            (
                "space that is not an address segment",
                "{\"kind\":\"lsp_opened\",\"session\":\"55555555-5555-4555-8555-555555555555\",\"capabilities\":{\"textDocumentSync\":\"none\",\"hover\":false,\"textDocumentContent\":false},\"workspaces\":[{\"folder\":\"file:///w\",\"space\":\"a/b\"}]}"
                    .to_string(),
            ),
            (
                "top-level extra field",
                "{\"kind\":\"error\",\"code\":\"receipt_not_found\",\"unexpected\":true}"
                    .to_string(),
            ),
            (
                "nested outcome extra field",
                format!(
                    "{{\"kind\":\"invocation\",\"outcome\":{{\"resultType\":\"receipt_pending\",\"receiptKey\":{},\"phase\":\"cancel_reserved\",\"acceptedEpochMs\":1700000000000,\"originalBudgetMs\":0,\"cancelRequested\":true,\"unexpected\":true}}}}",
                    receipt_key_json()
                ),
            ),
            (
                "nested direct receipt extra field",
                format!(
                    "{{\"kind\":\"invocation\",\"outcome\":{{\"resultType\":\"direct\",\"receipt\":{{\"receiptKey\":{},\"terminal\":{{\"status\":\"cancelled\"}},\"terminalDigest\":\"{CANCELLED_DIGEST}\",\"terminalEpochMs\":1700000000000,\"unexpected\":true}}}}}}",
                    receipt_key_json()
                ),
            ),
            (
                "invalid invocation phase",
                format!(
                    "{{\"kind\":\"invocation\",\"outcome\":{{\"resultType\":\"receipt_pending\",\"receiptKey\":{},\"phase\":\"future_phase\",\"acceptedEpochMs\":1700000000000,\"originalBudgetMs\":0,\"cancelRequested\":true}}}}",
                    receipt_key_json()
                ),
            ),
            (
                "invalid terminal outcome",
                format!(
                    "{{\"kind\":\"invocation\",\"outcome\":{{\"resultType\":\"direct\",\"receipt\":{{\"receiptKey\":{},\"terminal\":{{\"status\":\"future_terminal\"}},\"terminalDigest\":\"{CANCELLED_DIGEST}\",\"terminalEpochMs\":1700000000000}}}}}}",
                    receipt_key_json()
                ),
            ),
        ];

        for (case, frame) in cases {
            assert!(
                decode_v5_server_response(frame.as_bytes()).is_err(),
                "strict decoder accepted {case}: {frame}"
            );
        }
    }

    /// rule: INV.WIRE.DAEMON-RECEIPT-KEY
    #[test]
    fn strict_v5_direct_receipt_rejects_a_terminal_digest_mismatch() {
        let frame = format!(
            "{{\"kind\":\"invocation\",\"outcome\":{{\"resultType\":\"direct\",\"receipt\":{{\"receiptKey\":{},\"terminal\":{{\"status\":\"cancelled\"}},\"terminalDigest\":\"{ZERO_DIGEST}\",\"terminalEpochMs\":1700000000000}}}}}}",
            receipt_key_json()
        );

        assert!(
            decode_v5_server_response(frame.as_bytes()).is_err(),
            "strict decoder accepted a digest that does not bind the terminal"
        );
    }

    #[test]
    fn strict_v5_direct_receipt_rejects_an_over_limit_canonical_result() {
        use unica_execution::receipt_ledger::ReceiptTerminalOutcome;
        use unica_execution::receipt_runtime::response::V5PendingDirectReceipt;
        use unica_execution_contract::invocation::DomainResult;

        let mut result = DomainResult::success("");
        let overhead = serde_json::to_vec(&result).unwrap().len();
        result.summary = "x".repeat(MAX_CANONICAL_RESULT_BYTES - overhead + 1);
        assert_eq!(
            serde_json::to_vec(&result).unwrap().len(),
            MAX_CANONICAL_RESULT_BYTES + 1
        );
        let response = V5ServerResponse::Invocation {
            outcome: V5InvocationResponse::Direct {
                receipt: V5PendingDirectReceipt::new(
                    serde_json::from_str(&receipt_key_json()).unwrap(),
                    ReceiptTerminalOutcome::Completed {
                        result: Box::new(result),
                    },
                    serde_json::from_value(serde_json::json!(ZERO_DIGEST)).unwrap(),
                    1_700_000_000_000,
                ),
            },
        };
        let frame = serde_json::to_vec(&response).unwrap();
        assert!(frame.len() < MAX_V5_RESPONSE_LINE_BYTES);
        assert_eq!(
            decode_v5_server_response(&frame).unwrap_err(),
            "v5 daemon direct receipt terminal is not canonical",
            "restore must enforce the canonical limit before comparing the digest"
        );
    }

    /// rule: CTR.WIRE.NATIVE-TASK-PROJECTION
    #[test]
    fn strict_v5_direct_receipt_restores_a_legacy_result_without_new_delivery_admission() {
        use unica_execution::receipt_ledger::ReceiptTerminalOutcome;
        use unica_execution::receipt_runtime::response::V5PendingDirectReceipt;
        use unica_execution_contract::invocation::DomainResult;

        use std::sync::Arc;
        use {
            unica_execution::receipt_ledger::canonical_v5_terminal,
            unica_execution::receipt_ledger::CanonicalTerminalError,
        };

        let mut result = DomainResult::success("ambiguous target");
        result.ok = false;
        result.next = vec![serde_json::json!({
            "tool": "unica.view", "args": {"at": "x".repeat(4_300_000)}
        })];
        assert!(serde_json::to_vec(&result).unwrap().len() < MAX_CANONICAL_RESULT_BYTES);
        let outcome = ReceiptTerminalOutcome::Completed {
            result: Box::new(result),
        };
        assert_eq!(
            canonical_v5_terminal(&outcome, 73_728),
            Err(CanonicalTerminalError::ResultTooLarge),
            "new terminals must fit the current duplicated error projection"
        );
        let terminal = canonical_v5_terminal_from_shared(Arc::new(outcome.clone()))
            .expect("the saved terminal still fits its canonical size bound");
        let response = V5ServerResponse::Invocation {
            outcome: V5InvocationResponse::Direct {
                receipt: V5PendingDirectReceipt::new(
                    serde_json::from_str(&receipt_key_json()).unwrap(),
                    outcome,
                    terminal.digest().clone(),
                    1_700_000_000_000,
                ),
            },
        };
        let frame = serde_json::to_vec(&response).unwrap();
        assert!(frame.len() < MAX_V5_RESPONSE_LINE_BYTES);
        let restored = decode_v5_server_response(&frame)
            .expect("decoding an existing terminal must not readmit its delivery projection");
        assert_eq!(restored, response);
        assert_eq!(serde_json::to_vec(&restored).unwrap(), frame);
    }

    fn valid_request_frames() -> Vec<(V5ClientRequestKind, String)> {
        vec![
            (
                V5ClientRequestKind::Hello,
                format!(
                    "{{\"kind\":\"hello\",\"protocolVersion\":5,\"token\":\"33333333-3333-4333-8333-333333333333\",\"coreIdentity\":\"{CORE_IDENTITY}\",\"ownerLease\":\"44444444-4444-4444-8444-444444444444\"}}"
                ),
            ),
            (V5ClientRequestKind::Ping, "{\"kind\":\"ping\"}".into()),
            (
                V5ClientRequestKind::Release,
                "{\"kind\":\"release\"}".into(),
            ),
            (
                V5ClientRequestKind::SubmitInvocation,
                format!(
                    "{{\"kind\":\"submit_invocation\",\"invocation\":{{\"invocationId\":\"{INVOCATION_ID}\",\"reservedTaskId\":\"{TASK_ID}\",\"tool\":\"unica.view\",\"arguments\":{{}},\"workspaceHint\":\"workspace-a\",\"workspaceOrigin\":{{\"channel\":\"launchCwd\"}},\"responseBudgetMs\":7000}}}}"
                ),
            ),
            (
                V5ClientRequestKind::GetTask,
                format!("{{\"kind\":\"get_task\",\"taskId\":\"{TASK_ID}\"}}"),
            ),
            (
                V5ClientRequestKind::WaitTask,
                format!(
                    "{{\"kind\":\"wait_task\",\"taskId\":\"{TASK_ID}\",\"waitMs\":7000}}"
                ),
            ),
            (
                V5ClientRequestKind::CancelTask,
                format!("{{\"kind\":\"cancel_task\",\"taskId\":\"{TASK_ID}\"}}"),
            ),
            (
                V5ClientRequestKind::RecoverInvocationReceipt,
                format!(
                    "{{\"kind\":\"recover_invocation_receipt\",\"receiptKey\":{}}}",
                    receipt_key_json()
                ),
            ),
            (
                V5ClientRequestKind::AcknowledgeInvocationReceipt,
                format!(
                    "{{\"kind\":\"acknowledge_invocation_receipt\",\"receiptKey\":{},\"terminalDigest\":\"{ZERO_DIGEST}\"}}",
                    receipt_key_json()
                ),
            ),
            (
                V5ClientRequestKind::CancelInvocation,
                format!(
                    "{{\"kind\":\"cancel_invocation\",\"receiptKey\":{}}}",
                    receipt_key_json()
                ),
            ),
            (
                V5ClientRequestKind::FenceInvocationReceipt,
                format!(
                    "{{\"kind\":\"fence_invocation_receipt\",\"receiptKey\":{}}}",
                    receipt_key_json()
                ),
            ),
            (
                V5ClientRequestKind::LspOpen,
                "{\"kind\":\"lsp_open\",\"workspaceFolders\":[{\"uri\":\"file:///work\",\"name\":\"work\"}]}".into(),
            ),
            (
                V5ClientRequestKind::LspOpen,
                "{\"kind\":\"lsp_open\",\"workspaceFolders\":[],\"diagnosticsRefresh\":true}".into(),
            ),
            (
                V5ClientRequestKind::LspNotify,
                format!(
                    "{{\"kind\":\"lsp_notify\",\"session\":\"{LSP_SESSION}\",\"notification\":{{\"method\":\"textDocument/didChange\",\"uri\":\"file:///work/a.bsl\",\"version\":2,\"changes\":[{{\"range\":{{\"start\":{{\"line\":0,\"character\":1}},\"end\":{{\"line\":0,\"character\":2}}}},\"text\":\"x\"}},{{\"text\":\"full\"}}]}}}}"
                ),
            ),
            (
                V5ClientRequestKind::LspCall,
                format!(
                    "{{\"kind\":\"lsp_call\",\"session\":\"{LSP_SESSION}\",\"request\":7,\"budgetMs\":7000,\"call\":{{\"method\":\"textDocument/hover\",\"uri\":\"file:///work/a.bsl\",\"position\":{{\"line\":1,\"character\":2}}}}}}"
                ),
            ),
            (
                V5ClientRequestKind::LspCancel,
                format!("{{\"kind\":\"lsp_cancel\",\"session\":\"{LSP_SESSION}\",\"request\":7}}"),
            ),
            (
                V5ClientRequestKind::LspPoll,
                format!("{{\"kind\":\"lsp_poll\",\"session\":\"{LSP_SESSION}\",\"waitMs\":2000}}"),
            ),
            (
                V5ClientRequestKind::LspClose,
                format!("{{\"kind\":\"lsp_close\",\"session\":\"{LSP_SESSION}\"}}"),
            ),
        ]
    }

    /// rule: INV.WIRE.DAEMON-REQUEST-FRAMING
    #[test]
    fn bounded_v5_reader_rejects_oversized_empty_and_unterminated_frames() {
        let mut exact = vec![b'x'; MAX_V5_REQUEST_LINE_BYTES - 1];
        exact.push(b'\n');
        assert_eq!(
            read_bounded_v5_request_frame(&mut BufReader::new(Cursor::new(exact)))
                .unwrap()
                .len(),
            MAX_V5_REQUEST_LINE_BYTES - 1
        );

        let mut oversized = vec![b'x'; MAX_V5_REQUEST_LINE_BYTES];
        oversized.push(b'\n');
        let error =
            read_bounded_v5_request_frame(&mut BufReader::new(Cursor::new(oversized))).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);

        let error =
            read_bounded_v5_request_frame(&mut BufReader::new(Cursor::new(b"\n"))).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);

        let error =
            read_bounded_v5_request_frame(&mut BufReader::new(Cursor::new(b"{\"kind\":\"ping\"}")))
                .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn bounded_v5_read_and_decode_returns_raw_frame_and_typed_kind() {
        let expected = b"{\"kind\":\"ping\"}";
        let mut wire = expected.to_vec();
        wire.push(b'\n');
        let decoded = read_and_decode_v5_request(&mut BufReader::new(Cursor::new(wire))).unwrap();

        assert_eq!(decoded.raw_frame(), expected);
        assert_eq!(decoded.request().kind(), V5ClientRequestKind::Ping);
    }

    #[test]
    fn secret_bearing_v5_protocol_debug_is_redacted_consistently() {
        const TOKEN: &str = "33333333-3333-4333-8333-333333333333";
        const INSTANCE: &str = "44444444-4444-4444-8444-444444444444";
        const OWNER_LEASE: &str = "55555555-5555-4555-8555-555555555555";
        let endpoint = parse_v5_endpoint_record(
            format!(
                "{{\"schemaVersion\":1,\"protocolVersion\":5,\"coreIdentity\":\"{CORE_IDENTITY}\",\"pid\":1,\"host\":\"127.0.0.1\",\"port\":1234,\"token\":\"{TOKEN}\",\"instanceId\":\"{INSTANCE}\"}}\n"
            )
            .as_bytes(),
        )
        .expect("strict endpoint fixture");
        let hello = decode_v5_client_request(
            format!(
                "{{\"kind\":\"hello\",\"protocolVersion\":5,\"token\":\"{TOKEN}\",\"coreIdentity\":\"{CORE_IDENTITY}\",\"ownerLease\":\"{OWNER_LEASE}\"}}"
            )
            .as_bytes(),
        )
        .expect("strict hello fixture");
        let submit = decode_v5_client_request(
            format!(
                "{{\"kind\":\"submit_invocation\",\"invocation\":{{\"invocationId\":\"{INVOCATION_ID}\",\"reservedTaskId\":\"{TASK_ID}\",\"tool\":\"unica.view\",\"arguments\":{{\"secret\":\"raw-argument-secret\"}},\"workspaceHint\":\"private/workspace\",\"workspaceOrigin\":{{\"channel\":\"launchCwd\"}},\"responseBudgetMs\":7000}}}}"
            )
            .as_bytes(),
        )
        .expect("strict submit fixture");
        let debug = format!(
            "{:?} {:?} {:?} {:?}",
            endpoint,
            V5HandshakeServerResponse::ready(&endpoint),
            hello,
            submit
        );

        for secret in [
            TOKEN,
            INSTANCE,
            OWNER_LEASE,
            "raw-argument-secret",
            "private/workspace",
        ] {
            assert!(!debug.contains(secret), "v5 Debug leaked secret {secret}");
        }
        assert!(debug.contains("<redacted>"));
    }

    #[test]
    fn bounded_v5_reader_retries_an_interrupted_buffer_fill() {
        struct InterruptedOnce<R> {
            inner: R,
            interrupted: bool,
        }

        impl<R: Read> Read for InterruptedOnce<R> {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                self.inner.read(buffer)
            }
        }

        impl<R: BufRead> BufRead for InterruptedOnce<R> {
            fn fill_buf(&mut self) -> io::Result<&[u8]> {
                if !self.interrupted {
                    self.interrupted = true;
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                self.inner.fill_buf()
            }

            fn consume(&mut self, amount: usize) {
                self.inner.consume(amount);
            }
        }

        let mut reader = InterruptedOnce {
            inner: BufReader::new(Cursor::new(b"{\"kind\":\"ping\"}\n")),
            interrupted: false,
        };

        assert_eq!(
            read_bounded_v5_request_frame(&mut reader).unwrap(),
            b"{\"kind\":\"ping\"}"
        );
    }

    struct PollingFrameReader {
        steps: std::collections::VecDeque<Result<Vec<u8>, io::ErrorKind>>,
        offset: usize,
        fills: usize,
    }

    impl PollingFrameReader {
        fn split_task_request() -> Self {
            Self {
                steps: std::collections::VecDeque::from([
                    Ok(b"{\"kind\":\"get_task\",\"taskId\":\"".to_vec()),
                    Err(io::ErrorKind::WouldBlock),
                    Ok(TASK_ID.as_bytes().to_vec()),
                    Err(io::ErrorKind::TimedOut),
                    Ok(b"\"}\r\n".to_vec()),
                ]),
                offset: 0,
                fills: 0,
            }
        }
    }

    impl Read for PollingFrameReader {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            let input = self.fill_buf()?;
            let copied = input.len().min(output.len());
            output[..copied].copy_from_slice(&input[..copied]);
            self.consume(copied);
            Ok(copied)
        }
    }

    impl BufRead for PollingFrameReader {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            self.fills += 1;
            if let Some(Err(kind)) = self.steps.front() {
                let kind = *kind;
                self.steps.pop_front();
                return Err(io::Error::from(kind));
            }
            match self.steps.front() {
                Some(Ok(bytes)) => Ok(&bytes[self.offset..]),
                _ => Ok(&[]),
            }
        }

        fn consume(&mut self, amount: usize) {
            let Some(Ok(bytes)) = self.steps.front() else {
                assert_eq!(amount, 0);
                return;
            };
            self.offset += amount;
            assert!(self.offset <= bytes.len());
            if self.offset == bytes.len() {
                self.steps.pop_front();
                self.offset = 0;
            }
        }
    }

    /// rule: INV.RUNTIME.TIMERS-PRESERVE-WORK
    #[test]
    fn no_deadline_frame_keeps_its_consumed_prefix_across_socket_polling() {
        use unica_work_control::operation_deadline::OperationDeadline;
        let deadline: OperationDeadline = OperationDeadline::NoDeadline;
        let mut reader = PollingFrameReader::split_task_request();
        let frame = read_bounded_v5_request_frame_before(&mut reader, |_| {
            if deadline.is_elapsed_at(std::time::Instant::now()) {
                Err(io::Error::from(io::ErrorKind::TimedOut))
            } else {
                Ok(())
            }
        })
        .expect("socket polling must preserve the original owned frame");
        assert_eq!(
            frame,
            format!("{{\"kind\":\"get_task\",\"taskId\":\"{TASK_ID}\"}}").as_bytes()
        );
        assert_eq!(
            decode_v5_client_request(&frame).unwrap().kind(),
            V5ClientRequestKind::GetTask
        );
        assert_eq!(reader.fills, 5);
        assert!(reader.steps.is_empty());
    }

    /// rule: INV.RUNTIME.TIMERS-PRESERVE-WORK
    #[test]
    fn finite_frame_expiry_checks_the_original_anchor_before_consuming_the_suffix() {
        use unica_work_control::operation_deadline::OperationDeadline;
        let started = std::time::Instant::now();
        let boundary = started + std::time::Duration::from_millis(1);
        let deadline = OperationDeadline::Finite(boundary);
        let mut reader = PollingFrameReader::split_task_request();
        let error = read_bounded_v5_request_frame_before(&mut reader, |reader| {
            let now = if reader.fills == 0 { started } else { boundary };
            if deadline.is_elapsed_at(now) {
                Err(io::Error::from(io::ErrorKind::TimedOut))
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(reader.fills, 1);
        assert_eq!(reader.steps.len(), 4);
        assert_eq!(reader.offset, 0);
    }

    #[test]
    fn plain_frame_and_decoder_return_poll_errors_without_consuming_the_suffix() {
        for decode in [false, true] {
            let mut reader = PollingFrameReader::split_task_request();
            let kind = if decode {
                match read_and_decode_v5_request(&mut reader) {
                    Err(V5RequestFrameError::Read(error)) => error.kind(),
                    Err(error) => panic!("plain decoder changed the transport error: {error:?}"),
                    Ok(_) => panic!("plain decoder consumed a suffix after its transport error"),
                }
            } else {
                read_bounded_v5_request_frame(&mut reader)
                    .unwrap_err()
                    .kind()
            };
            assert_eq!(kind, io::ErrorKind::WouldBlock);
            assert_eq!(reader.fills, 2);
            assert_eq!(reader.steps.front(), Some(&Ok(TASK_ID.as_bytes().to_vec())));
            assert_eq!(reader.offset, 0);
        }
    }

    /// rule: CTR.WIRE.DAEMON-INVOCATION-PROTOCOL
    #[test]
    fn strict_v5_client_decoder_round_trips_every_closed_request_kind() {
        for (expected_kind, frame) in valid_request_frames() {
            let request = decode_v5_client_request(frame.as_bytes()).unwrap();

            assert_eq!(request.kind(), expected_kind);
            assert_eq!(serde_json::to_vec(&request).unwrap(), frame.as_bytes());
        }
    }

    /// Источник каталога объясняет его вызывающему и в идентичность запроса
    /// не входит: тот же каталог из другого канала — тот же ключ квитанции.
    /// rule: INV.WORKSPACE.HOST-CONTEXT
    #[test]
    fn workspace_origin_is_not_part_of_the_strict_submit_receipt_identity() {
        let frame = |origin: &str| {
            format!(
                "{{\"kind\":\"submit_invocation\",\"invocation\":{{\"invocationId\":\"{INVOCATION_ID}\",\"reservedTaskId\":\"{TASK_ID}\",\"tool\":\"unica.view\",\"arguments\":{{}},\"workspaceHint\":\"workspace-a\",\"workspaceOrigin\":{origin},\"responseBudgetMs\":7000}}}}"
            )
        };
        let digests = [
            r#"{"channel":"launchCwd"}"#,
            r#"{"channel":"clientRoots"}"#,
            r#"{"channel":"startupEnvironment","variable":"PROJECT_DIR","roots":"timeout"}"#,
            r#"{"channel":"requestMetadata","capability":"host/meta"}"#,
        ]
        .map(|origin| {
            read_and_decode_v5_request(&mut BufReader::new(Cursor::new(frame(origin) + "\n")))
                .expect("strict submit with a workspace origin")
                .into_strict_submit(&CoreIdentity::production_v5())
                .expect("derive strict submit")
                .receipt_key_digest()
                .clone()
        });

        assert!(
            digests.windows(2).all(|pair| pair[0] == pair[1]),
            "{digests:?}"
        );
    }

    /// rule: INV.WIRE.DAEMON-RECEIPT-KEY
    #[test]
    fn strict_decoded_submit_derives_the_frozen_application_receipt_key() {
        let frame = format!(
            "{{\"kind\":\"submit_invocation\",\"invocation\":{{\"invocationId\":\"{INVOCATION_ID}\",\"reservedTaskId\":\"{TASK_ID}\",\"tool\":\"unica.view\",\"arguments\":{{}},\"workspaceHint\":\"workspace-a\",\"workspaceOrigin\":{{\"channel\":\"launchCwd\"}},\"responseBudgetMs\":7000}}}}\n"
        );
        let decoded = read_and_decode_v5_request(&mut BufReader::new(Cursor::new(frame)))
            .expect("bounded strict submit frame");
        let strict = decoded
            .into_strict_submit(&CoreIdentity::production_v5())
            .expect("derive authoritative strict submit");

        assert_eq!(
            strict.receipt_key_digest().as_str(),
            "65c1bfbbe25a8485efe1c52d9cc43cfc1d96987ca5b0b6ac6699915e0b4bd7e7"
        );
        assert_eq!(strict.response_budget_ms(), 7_000);
    }

    #[test]
    fn response_budget_is_not_part_of_the_strict_submit_receipt_identity() {
        let decode = |budget| {
            let frame = format!(
                "{{\"kind\":\"submit_invocation\",\"invocation\":{{\"invocationId\":\"{INVOCATION_ID}\",\"reservedTaskId\":\"{TASK_ID}\",\"tool\":\"unica.view\",\"arguments\":{{}},\"workspaceHint\":\"workspace-a\",\"workspaceOrigin\":{{\"channel\":\"launchCwd\"}},\"responseBudgetMs\":{budget}}}}}\n"
            );
            read_and_decode_v5_request(&mut BufReader::new(Cursor::new(frame)))
                .expect("bounded strict submit frame")
                .into_strict_submit(&CoreIdentity::production_v5())
                .expect("derive authoritative strict submit")
        };

        assert_eq!(
            decode(7_000).receipt_key_digest(),
            decode(6_000).receipt_key_digest()
        );
    }

    #[test]
    fn non_submit_frame_cannot_become_a_strict_receipt_submission() {
        for frame in [
            b"{\"kind\":\"ping\"}\n".as_slice(),
            b"{\"kind\":\"release\"}\n",
        ] {
            let decoded = read_and_decode_v5_request(&mut BufReader::new(Cursor::new(frame)))
                .expect("bounded strict non-submit frame");
            assert!(decoded
                .into_strict_submit(&CoreIdentity::production_v5())
                .is_err());
        }
    }

    #[test]
    fn v5_hello_probe_preserves_a_predecessor_version_for_protocol_mismatch_dispatch() {
        let frame = format!(
            "{{\"kind\":\"hello\",\"protocolVersion\":3,\"token\":\"33333333-3333-4333-8333-333333333333\",\"coreIdentity\":\"{CORE_IDENTITY}\",\"ownerLease\":\"44444444-4444-4444-8444-444444444444\"}}"
        );

        let request = decode_v5_client_request(frame.as_bytes()).unwrap();

        assert_eq!(request.kind(), V5ClientRequestKind::Hello);
        assert_eq!(request.hello_protocol_version(), Some(3));
    }

    /// rule: CTR.WIRE.DAEMON-INVOCATION-PROTOCOL
    #[test]
    fn strict_v5_client_decoder_rejects_unknown_missing_cross_variant_and_invalid_values() {
        let invalid = [
            "{\"kind\":\"ping\",\"unexpected\":true}".to_string(),
            "{\"kind\":\"get_task\"}".to_string(),
            format!("{{\"kind\":\"get_task\",\"taskId\":\"{TASK_ID}\",\"waitMs\":1}}"),
            format!(
                "{{\"kind\":\"wait_task\",\"taskId\":\"{TASK_ID}\",\"waitMs\":7001}}"
            ),
            format!(
                "{{\"kind\":\"submit_invocation\",\"invocation\":{{\"invocationId\":\"not-a-uuid\",\"reservedTaskId\":\"{TASK_ID}\",\"tool\":\"unica.view\",\"arguments\":{{}},\"workspaceHint\":\"workspace-a\",\"workspaceOrigin\":{{\"channel\":\"launchCwd\"}},\"responseBudgetMs\":1}}}}"
            ),
            format!(
                "{{\"kind\":\"submit_invocation\",\"invocation\":{{\"invocationId\":\"{INVOCATION_ID}\",\"reservedTaskId\":\"{TASK_ID}\",\"tool\":\"unica.unknown\",\"arguments\":{{}},\"workspaceHint\":\"workspace-a\",\"workspaceOrigin\":{{\"channel\":\"launchCwd\"}},\"responseBudgetMs\":1}}}}"
            ),
            format!(
                "{{\"kind\":\"submit_invocation\",\"invocation\":{{\"invocationId\":\"{INVOCATION_ID}\",\"reservedTaskId\":\"{TASK_ID}\",\"tool\":\"unica.view\",\"arguments\":{{}},\"workspaceHint\":\"\",\"workspaceOrigin\":{{\"channel\":\"launchCwd\"}},\"responseBudgetMs\":1}}}}"
            ),
            format!(
                "{{\"kind\":\"submit_invocation\",\"invocation\":{{\"invocationId\":\"{INVOCATION_ID}\",\"reservedTaskId\":\"{TASK_ID}\",\"tool\":\"unica.view\",\"arguments\":{{}},\"workspaceHint\":\"workspace\\u0000a\",\"workspaceOrigin\":{{\"channel\":\"launchCwd\"}},\"responseBudgetMs\":1}}}}"
            ),
            format!(
                "{{\"kind\":\"submit_invocation\",\"invocation\":{{\"invocationId\":\"{INVOCATION_ID}\",\"reservedTaskId\":\"{TASK_ID}\",\"tool\":\"unica.view\",\"arguments\":{{}},\"workspaceHint\":\"workspace-a\",\"workspaceOrigin\":{{\"channel\":\"launchCwd\"}},\"responseBudgetMs\":7001}}}}"
            ),
            // The workspace origin is required: a frontend that does not say
            // which host channel chose the directory is refused, not guessed.
            format!(
                "{{\"kind\":\"submit_invocation\",\"invocation\":{{\"invocationId\":\"{INVOCATION_ID}\",\"reservedTaskId\":\"{TASK_ID}\",\"tool\":\"unica.view\",\"arguments\":{{}},\"workspaceHint\":\"workspace-a\",\"responseBudgetMs\":1}}}}"
            ),
            format!(
                "{{\"kind\":\"submit_invocation\",\"invocation\":{{\"invocationId\":\"{INVOCATION_ID}\",\"reservedTaskId\":\"{TASK_ID}\",\"tool\":\"unica.view\",\"arguments\":{{}},\"workspaceHint\":\"workspace-a\",\"workspaceOrigin\":{{\"channel\":\"launchDirectory\"}},\"responseBudgetMs\":1}}}}"
            ),
            format!(
                "{{\"kind\":\"submit_invocation\",\"invocation\":{{\"invocationId\":\"{INVOCATION_ID}\",\"reservedTaskId\":\"{TASK_ID}\",\"tool\":\"unica.view\",\"arguments\":{{}},\"workspaceHint\":\"workspace-a\",\"workspaceOrigin\":{{\"channel\":\"launchCwd\",\"roots\":\"clientText\"}},\"responseBudgetMs\":1}}}}"
            ),
            format!(
                "{{\"kind\":\"submit_invocation\",\"invocation\":{{\"invocationId\":\"{INVOCATION_ID}\",\"reservedTaskId\":\"{TASK_ID}\",\"tool\":\"unica.view\",\"arguments\":{{}},\"workspaceHint\":\"workspace-a\",\"workspaceOrigin\":{{\"channel\":\"clientRoots\",\"roots\":\"timeout\"}},\"responseBudgetMs\":1}}}}"
            ),
            format!(
                "{{\"kind\":\"submit_invocation\",\"invocation\":{{\"invocationId\":\"{INVOCATION_ID}\",\"reservedTaskId\":\"{TASK_ID}\",\"tool\":\"unica.view\",\"arguments\":{{}},\"workspaceHint\":\"workspace-a\",\"workspaceOrigin\":{{\"channel\":\"startupEnvironment\",\"variable\":\"PROJECT\\u0000DIR\"}},\"responseBudgetMs\":1}}}}"
            ),
            format!(
                "{{\"kind\":\"recover_invocation_receipt\",\"receiptKey\":{{\"invocationId\":\"{INVOCATION_ID}\"}}}}"
            ),
            format!(
                "{{\"kind\":\"acknowledge_invocation_receipt\",\"receiptKey\":{},\"terminalDigest\":\"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\"}}",
                receipt_key_json()
            ),
        ];

        let lsp_invalid = [
            "{\"kind\":\"lsp_open\",\"workspaceFolders\":[{\"uri\":\"\",\"name\":\"work\"}]}".to_string(),
            "{\"kind\":\"lsp_open\",\"workspaceFolders\":[{\"uri\":\"file:///w\",\"name\":\"w\",\"extra\":1}]}".to_string(),
            "{\"kind\":\"lsp_close\",\"session\":\"not-a-uuid\"}".to_string(),
            format!("{{\"kind\":\"lsp_poll\",\"session\":\"{LSP_SESSION}\",\"waitMs\":7001}}"),
            format!(
                "{{\"kind\":\"lsp_call\",\"session\":\"{LSP_SESSION}\",\"request\":1,\"budgetMs\":7001,\"call\":{{\"method\":\"textDocument/hover\",\"uri\":\"file:///a\",\"position\":{{\"line\":0,\"character\":0}}}}}}"
            ),
            format!(
                "{{\"kind\":\"lsp_call\",\"session\":\"{LSP_SESSION}\",\"request\":1,\"budgetMs\":1,\"call\":{{\"method\":\"textDocument/typeDefinition\",\"uri\":\"file:///a\",\"position\":{{\"line\":0,\"character\":0}}}}}}"
            ),
            format!(
                "{{\"kind\":\"lsp_call\",\"session\":\"{LSP_SESSION}\",\"request\":-1,\"budgetMs\":1,\"call\":{{\"method\":\"textDocument/hover\",\"uri\":\"file:///a\",\"position\":{{\"line\":0,\"character\":0}}}}}}"
            ),
            format!(
                "{{\"kind\":\"lsp_notify\",\"session\":\"{LSP_SESSION}\",\"notification\":{{\"method\":\"textDocument/didClose\",\"uri\":\"file:///a\\u0000\"}}}}"
            ),
            format!(
                "{{\"kind\":\"lsp_notify\",\"session\":\"{LSP_SESSION}\",\"notification\":{{\"method\":\"textDocument/didOpen\",\"uri\":\"file:///a\",\"version\":1,\"text\":\"\"}}}}"
            ),
        ];
        for frame in invalid.into_iter().chain(lsp_invalid) {
            assert!(
                decode_v5_client_request(frame.as_bytes()).is_err(),
                "invalid v5 request was accepted: {frame}"
            );
        }

        let oversized_workspace = format!(
            "{{\"kind\":\"submit_invocation\",\"invocation\":{{\"invocationId\":\"{INVOCATION_ID}\",\"reservedTaskId\":\"{TASK_ID}\",\"tool\":\"unica.view\",\"arguments\":{{}},\"workspaceHint\":\"{}\",\"workspaceOrigin\":{{\"channel\":\"launchCwd\"}},\"responseBudgetMs\":1}}}}",
            "x".repeat(MAX_REQUEST_SCOPE_BYTES + 1)
        );
        assert!(decode_v5_client_request(oversized_workspace.as_bytes()).is_err());
    }

    #[cfg(feature = "receipt-ledger-test-support")]
    #[test]
    fn bounded_read_or_strict_decode_pipeline_rejects_every_closed_malformed_envelope_case() {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum StrictV5EnvelopeRejectionKind {
            BoundedFrame,
            StrictDecode,
        }
        let mut bounded_frame_rejections = 0;
        let mut strict_decode_rejections = 0;
        for case in StrictV5EnvelopeCase::ALL {
            let raw_frame = strict_envelope_case_frame(case).expect("closed malformed fixture");
            let mut wire_frame = raw_frame;
            wire_frame.push(b'\n');
            let actual_rejection =
                match read_and_decode_v5_request(&mut BufReader::new(Cursor::new(wire_frame))) {
                    Ok(_) => panic!("{case:?} was accepted by the malformed-envelope pipeline"),
                    Err(V5RequestFrameError::Read(error))
                        if error.kind() == io::ErrorKind::InvalidData =>
                    {
                        StrictV5EnvelopeRejectionKind::BoundedFrame
                    }
                    Err(V5RequestFrameError::Read(error)) => {
                        panic!("{case:?} failed outside the bounded/strict split: {error}")
                    }
                    Err(V5RequestFrameError::InvalidRequest(_)) => {
                        StrictV5EnvelopeRejectionKind::StrictDecode
                    }
                };
            let expected_rejection = match case {
                StrictV5EnvelopeCase::OversizedArguments => {
                    StrictV5EnvelopeRejectionKind::BoundedFrame
                }
                _ => StrictV5EnvelopeRejectionKind::StrictDecode,
            };
            assert_eq!(
                actual_rejection, expected_rejection,
                "{case:?} crossed the wrong malformed-envelope boundary"
            );
            match actual_rejection {
                StrictV5EnvelopeRejectionKind::BoundedFrame => bounded_frame_rejections += 1,
                StrictV5EnvelopeRejectionKind::StrictDecode => strict_decode_rejections += 1,
            }
        }
        assert_eq!(bounded_frame_rejections, 1);
        assert_eq!(strict_decode_rejections, 12);
    }

    #[test]
    fn strict_v5_probe_response_accepts_only_pong_and_closed_error_codes() {
        let pong = b"{\"kind\":\"pong\"}";
        let response = decode_v5_probe_response(pong).unwrap();
        assert_eq!(response.kind(), V5ProbeResponseKind::Pong);
        assert_eq!(serde_json::to_vec(&response).unwrap(), pong);

        for code in V5DaemonErrorCode::ALL {
            let frame = format!("{{\"kind\":\"error\",\"code\":\"{code}\"}}");
            let response = decode_v5_probe_response(frame.as_bytes()).unwrap();
            assert_eq!(response.kind(), V5ProbeResponseKind::Error);
            assert_eq!(response.error_code(), Some(code));
            assert_eq!(serde_json::to_vec(&response).unwrap(), frame.as_bytes());
        }

        for frame in [
            "{\"kind\":\"pong\",\"unexpected\":true}",
            "{\"kind\":\"error\"}",
            "{\"kind\":\"error\",\"code\":\"workspace_capacity\"}",
            "{\"kind\":\"task\"}",
        ] {
            assert!(decode_v5_probe_response(frame.as_bytes()).is_err());
        }
    }
}

#[cfg(test)]
#[path = "../tests/pure/receipt_wire.rs"]
mod receipt_wire_tests;

#[cfg(test)]
mod change_control_protocol_tests {
    use super::*;
    /// rule: CTR.WIRE.DAEMON-INVOCATION-PROTOCOL
    #[test]
    fn change_control_response_bytes_are_closed_and_bounded() {
        let make = |address: &str, bytes: Value| {
            let frame = serde_json::json!({"kind":"submit_invocation","invocation":{
                "invocationId": InvocationId::new(),"reservedTaskId":TaskId::new(),
                "workspaceHint":"sample","workspaceOrigin":{"channel":"launchCwd"},
                "tool":"unica.view","arguments":{"at":address},"responseBudgetMs":7000,
                "responseBudgetBytes":bytes
            }});
            decode_v5_client_request(&serde_json::to_vec(&frame).unwrap())
        };
        let address = "demo:CommonModule.Calc.ChangeControl";
        assert!(make(address, 16384.into()).is_ok());
        for value in [
            Value::Null,
            0.into(),
            (unica_bootstrap::MAX_RESPONSE_BUDGET + 1).into(),
        ] {
            assert!(make(address, value).is_err());
        }
        assert!(make("demo:CommonModule.Calc.Relations", 16384.into()).is_err());
    }
}
