#![allow(clippy::result_large_err)]
//! `launch` — единственная терминальная операция словаря `run`: запуск
//! клиента или конфигуратора 1С. Вариант А развилки A-1 зонтика #871:
//! вызов как опубликовано — `execution: terminal`, `run {op, args}` запускает
//! сразу, `dryRun: true` допускается как необязательный неисполняющий план,
//! `ifRev` не принимается: операция не меняет ни исходники, ни базу, и забору
//! ревизии нечего охранять.
//!
//! Платформу ищет только раннер: превью зовёт `v8-runner launch --dry-run`,
//! которое доходит до составленного `ProcessRequest` и останавливается до
//! spawn (ADR-0025 форка). Наружу уходит выбранная платформа — версия и
//! источник, — но не командная строка, не путь к бинарю и не строка
//! соединения: у выгрузок то же правило (`INV.RUNTIME.V13-INFOBASE-EXPORTS`).

use super::protocol::InvocationRequest;
use super::v13_infobase_exports::{
    closed_workspace_relative_path, digest_optional_workspace_file, digest_required_workspace_file,
    missing_runner_rejection, note_config_warnings, resolve_bundled_runner,
    runner_envelope_refusal, runner_rejection, runner_start_rejection, RunnerAbsence, CONFIG_NAME,
    RUNNER_OUTPUT_LIMIT,
};
use crate::application::v13::tool_catalog::PINNED_RUNNER;
use crate::infrastructure::workspace::discover_workspace;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use unica_artifact_delivery::engine::BundledTool;
use unica_execution::invocation_store::ToolIdentity;
use unica_execution_contract::invocation::{DomainResult, SafeIdentityHash};
use unica_process::runner::{ProcessCommand, ProcessOutput, ProcessRunner, ProcessStreamFailure};
use unica_process::PendingProcessHandoff;
use unica_refusal::RefusalCode;
use unica_source_contract::{debug_source::DebugServerUrl, workspace::WorkspaceContext};
use unica_work_control::cancellation::{CancellationToken, CANCELLED_PREFIX};

pub(super) const OPERATION: &str = "launch";
/// Имя команды в конверте раннера: у `launch` оно не совпадает с именем
/// операции словаря, в отличие от семейства `infobase`.
const RUNNER_COMMAND: &str = "launch";
// resource-limit: run.launch-wait-timeout-max-ms
// class: deadline
// unit: ms
// scope: operation
// value: 86400000
// resource: Наибольшее значение waitTimeoutMs, которое принимает launch клиента платформы.
// status: unproven
// origin: fdc96f905 (#886)
// problem: неизвестно
// on-reach: Отказ bad_value «launch waitTimeoutMs must be an integer from 1 to 86400000».
const WAIT_TIMEOUT_MAX_MS: u64 = 86_400_000;
const PROCESSOR_EXTENSIONS: [&str; 2] = ["epf", "erf"];
const CLIENT_OWNER_ENV: &str = "V8_RUNNER_CLIENT_OWNER";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClientMode {
    Designer,
    Thin,
    Thick,
    Ordinary,
}

impl ClientMode {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "designer" => Some(Self::Designer),
            "thin" => Some(Self::Thin),
            "thick" => Some(Self::Thick),
            "ordinary" => Some(Self::Ordinary),
            _ => None,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Designer => "designer",
            Self::Thin => "thin",
            Self::Thick => "thick",
            Self::Ordinary => "ordinary",
        }
    }
}

#[derive(Debug, Clone)]
struct LaunchArguments {
    after_push: Option<String>,
    mode: ClientMode,
    interactive_login: bool,
    debug_url: Option<String>,
    /// Внешняя обработка для `/Execute`: относительный путь для ответа и
    /// абсолютный для раннера. Проверена как обычный файл внутри рабочего
    /// пространства до вызова: превью раннера существование не проверяет.
    execute: Option<(PathBuf, PathBuf)>,
    /// Passed unchanged as a single typed /C value, never echoed in receipts.
    application_parameter: Option<String>,
    /// Ожидание выхода клиента; у раннера флаг и срок обязательны
    /// вместе, поэтому здесь один слот.
    wait_timeout_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub(super) struct PreparedClientRun {
    arguments: LaunchArguments,
    dry_run: bool,
    context: WorkspaceContext,
}

#[derive(Debug)]
pub(super) enum PreparedTerminalRun {
    Client(PreparedClientRun),
    Web(super::v13_web_run::PreparedWebRun),
    DebugServer(super::v13_debug_server::PreparedDebugServer),
    Standalone(super::v13_standalone::PreparedStandalone),
}

impl PreparedTerminalRun {
    pub(super) fn workspace_identity_hash(&self) -> SafeIdentityHash {
        match self {
            Self::Client(run) => run.workspace_identity_hash(),
            Self::Web(run) => run.workspace_identity_hash(),
            Self::DebugServer(run) => run.workspace_identity_hash(),
            Self::Standalone(run) => run.workspace_identity_hash(),
        }
    }

    pub(super) fn execute(&self, cancellation: CancellationToken) -> DomainResult {
        match self {
            Self::Client(run) => run.execute(cancellation),
            Self::Web(run) => run.execute(cancellation),
            Self::DebugServer(run) => run.execute(cancellation),
            Self::Standalone(run) => run.execute(cancellation),
        }
    }
}

pub(super) enum Preparation {
    NotApplicable,
    Rejected(Box<DomainResult>),
    Ready(Arc<PreparedTerminalRun>),
}

pub(super) fn prepare(request: &InvocationRequest) -> Preparation {
    if request.tool() != ToolIdentity::Run {
        return Preparation::NotApplicable;
    }
    let operation = request.arguments().get("op").and_then(Value::as_str);
    let prepared = match operation {
        Some(super::v13_web_run::PUBLISH) => {
            super::v13_web_run::PreparedWebRun::parse(request, super::v13_web_run::PUBLISH)
                .map(PreparedTerminalRun::Web)
        }
        Some(OPERATION)
            if request
                .arguments()
                .get("args")
                .and_then(|args| args.get("clientMode"))
                .and_then(Value::as_str)
                == Some("web") =>
        {
            super::v13_web_run::PreparedWebRun::parse(request, OPERATION)
                .map(PreparedTerminalRun::Web)
        }
        Some(OPERATION) => PreparedClientRun::parse(request).map(PreparedTerminalRun::Client),
        Some(operation @ (super::v13_debug_server::START | super::v13_debug_server::STOP)) => {
            super::v13_debug_server::PreparedDebugServer::parse(request, operation)
                .map(PreparedTerminalRun::DebugServer)
        }
        Some(op) if super::v13_standalone::is_operation(op) => {
            super::v13_standalone::PreparedStandalone::parse(request, op)
                .map(PreparedTerminalRun::Standalone)
        }
        _ => return Preparation::NotApplicable,
    };
    match prepared {
        Ok(prepared) => Preparation::Ready(Arc::new(prepared)),
        Err(result) => Preparation::Rejected(Box::new(result)),
    }
}

impl PreparedClientRun {
    fn parse(request: &InvocationRequest) -> Result<Self, DomainResult> {
        let arguments = request.arguments();
        let args = arguments
            .get("args")
            .and_then(Value::as_object)
            .ok_or_else(|| reject(RefusalCode::BadValue, "run args must be an object"))?;
        let dry_run = match arguments.get("dryRun") {
            None => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => {
                return Err(reject(
                    RefusalCode::BadValue,
                    "launch dryRun must be boolean",
                ))
            }
        };
        if arguments.get("ifRev").is_some() {
            return Err(reject(
                RefusalCode::BadValue,
                "launch is terminal and takes no ifRev: it changes neither sources nor the infobase",
            ));
        }
        let context =
            discover_workspace(Some(PathBuf::from(request.workspace_hint()))).map_err(|error| {
                reject(
                    RefusalCode::ProviderUnavailable,
                    format!("workspace discovery failed: {error}"),
                )
            })?;
        if args.contains_key("afterPush") && !PINNED_RUNNER.linked_launch {
            return Err(reject(
                RefusalCode::UnsupportedOperation,
                "this runner does not support linked launch",
            ));
        }
        let arguments = parse_launch_arguments(args, &context)?;
        Ok(Self {
            arguments,
            dry_run,
            context,
        })
    }

    pub(super) fn workspace_identity_hash(&self) -> SafeIdentityHash {
        let mut hasher = Sha256::new();
        hasher.update(b"unica-v13-client-run-workspace-v1\0");
        hasher.update(self.context.workspace_root.as_os_str().as_encoded_bytes());
        SafeIdentityHash::from_sha256(hasher.finalize().into())
    }

    pub(super) fn execute(&self, cancellation: CancellationToken) -> DomainResult {
        super::runner::with_bundled_runner(
            &self.context.workspace_root,
            &self.context.cwd,
            OPERATION,
            cancellation,
            |runner, cancellation| execute_with_runner(self, runner, cancellation),
        )
    }
}

fn parse_launch_arguments(
    args: &Map<String, Value>,
    context: &WorkspaceContext,
) -> Result<LaunchArguments, DomainResult> {
    parse_launch_arguments_for_runner(args, context, PINNED_RUNNER.interactive_login)
}

fn parse_launch_arguments_for_runner(
    args: &Map<String, Value>,
    context: &WorkspaceContext,
    supports_interactive_login: bool,
) -> Result<LaunchArguments, DomainResult> {
    const ACCEPTED: [&str; 8] = [
        "afterPush",
        "clientMode",
        "interactiveLogin",
        "debugUrl",
        "execute",
        "applicationParameter",
        "waitForExit",
        "waitTimeoutMs",
    ];
    if let Some(unknown) = args.keys().find(|key| !ACCEPTED.contains(&key.as_str())) {
        return Err(reject(
            RefusalCode::BadValue,
            format!(
                "launch does not accept `{unknown}`; see the launch argsSchema in unica.run({{}})"
            ),
        ));
    }
    let mode = args
        .get("clientMode")
        .and_then(Value::as_str)
        .and_then(ClientMode::parse)
        .ok_or_else(|| {
            reject(
                RefusalCode::BadValue,
                "launch clientMode must be one of designer, thin, thick, ordinary",
            )
        })?;
    let after_push = match args.get("afterPush") {
        None => None,
        Some(Value::String(handle)) if mode == ClientMode::Thin && !handle.trim().is_empty() => {
            Some(handle.clone())
        }
        _ => {
            return Err(reject(
                RefusalCode::BadValue,
                "afterPush requires a nonempty launchReceipt and a direct thin client",
            ))
        }
    };
    let interactive_login = match args.get("interactiveLogin") {
        None => false,
        Some(Value::Bool(_)) if mode != ClientMode::Thin => {
            return Err(reject(
                RefusalCode::BadValue,
                "launch interactiveLogin requires clientMode thin",
            ));
        }
        Some(Value::Bool(true)) if !supports_interactive_login => {
            return Err(reject(
                RefusalCode::UnsupportedOperation,
                "the pinned v8-runner does not support launch interactiveLogin",
            ));
        }
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            return Err(reject(
                RefusalCode::BadValue,
                "launch interactiveLogin must be boolean",
            ))
        }
    };
    let debug_url = if let Some(value) = args.get("debugUrl") {
        let endpoint = value.as_str().and_then(DebugServerUrl::parse);
        let Some(endpoint) = endpoint.filter(|_| mode == ClientMode::Thin) else {
            return Err(reject(
                RefusalCode::BadValue,
                "launch debugUrl requires clientMode thin and a canonical http://host:port address",
            ));
        };
        Some(endpoint.to_string())
    } else {
        None
    };
    let application_parameter =
        match args.get("applicationParameter") {
            None => None,
            Some(Value::String(value)) if mode != ClientMode::Designer && !value.contains('\0') => {
                Some(value.clone())
            }
            Some(_) => return Err(reject(
                RefusalCode::BadValue,
                "launch applicationParameter must be a string without NUL for an enterprise client",
            )),
        };
    let execute = match args.get("execute") {
        None => None,
        Some(Value::String(value)) => {
            if mode == ClientMode::Designer {
                return Err(reject(
                    RefusalCode::BadValue,
                    "launch execute needs an enterprise client: designer runs no external processor",
                ));
            }
            let relative = closed_workspace_relative_path(value).map_err(|reason| {
                reject(RefusalCode::BadValue, format!("launch execute {reason}"))
            })?;
            let has_processor_extension = relative
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    PROCESSOR_EXTENSIONS
                        .iter()
                        .any(|accepted| accepted.eq_ignore_ascii_case(extension))
                });
            if !has_processor_extension {
                return Err(reject(
                    RefusalCode::BadValue,
                    "launch execute must name an .epf or .erf external processor",
                ));
            }
            // Превью раннера существование файла не проверяет: оно составит
            // план и по несуществующему пути. Проверка здесь, до вызова.
            match digest_optional_workspace_file(&context.workspace_root, &relative) {
                Ok(Some((_, size))) if size > 0 => {}
                Ok(Some(_)) => {
                    return Err(reject(
                        RefusalCode::BadValue,
                        "launch execute names an empty file",
                    ))
                }
                Ok(None) => {
                    return Err(reject(
                        RefusalCode::BadValue,
                        "launch execute names a file that does not exist in the workspace",
                    ))
                }
                Err(error) => return Err(reject(RefusalCode::BadValue, error)),
            }
            Some((relative.clone(), context.workspace_root.join(relative)))
        }
        Some(_) => {
            return Err(reject(
                RefusalCode::BadValue,
                "launch execute must be a workspace-relative path",
            ))
        }
    };
    let wait_for_exit = match args.get("waitForExit") {
        None => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            return Err(reject(
                RefusalCode::BadValue,
                "launch waitForExit must be boolean",
            ))
        }
    };
    let wait_timeout_ms = match args.get("waitTimeoutMs") {
        None => None,
        Some(value) => Some(
            value
                .as_u64()
                .filter(|timeout| (1..=WAIT_TIMEOUT_MAX_MS).contains(timeout))
                .ok_or_else(|| {
                    reject(
                        RefusalCode::BadValue,
                        format!("launch waitTimeoutMs must be an integer from 1 to {WAIT_TIMEOUT_MAX_MS}"),
                    )
                })?,
        ),
    };
    // Both wait forms require an explicit bounded deadline.
    match (
        wait_for_exit,
        wait_timeout_ms.is_some(),
        execute.is_some() || application_parameter.is_some(),
    ) {
        (true, false, _) => {
            return Err(reject(
                RefusalCode::BadValue,
                "launch waitForExit requires waitTimeoutMs",
            ))
        }
        (false, true, _) => {
            return Err(reject(
                RefusalCode::BadValue,
                "launch waitTimeoutMs requires waitForExit: true",
            ))
        }
        (true, true, false) => {
            return Err(reject(
                RefusalCode::BadValue,
                "launch waitForExit needs execute or applicationParameter",
            ))
        }
        _ => {}
    }
    if wait_for_exit {
        if interactive_login {
            return Err(reject(
                RefusalCode::BadValue,
                "launch interactiveLogin cannot wait for exit",
            ));
        }
        if mode != ClientMode::Thin {
            return Err(reject(
                RefusalCode::BadValue,
                "launch waitForExit is supported only for clientMode thin",
            ));
        }
        let is_epf = execute
            .as_ref()
            .and_then(|(relative, _)| relative.extension())
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("epf"));
        if execute.is_some() && !is_epf {
            return Err(reject(
                RefusalCode::BadValue,
                "launch waitForExit requires execute to name an .epf file",
            ));
        }
    }
    Ok(LaunchArguments {
        mode,
        after_push,
        interactive_login,
        debug_url,
        execute,
        application_parameter,
        wait_timeout_ms: if wait_for_exit { wait_timeout_ms } else { None },
    })
}

fn execute_with_runner(
    prepared: &PreparedClientRun,
    runner: &dyn ProcessRunner,
    cancellation: CancellationToken,
) -> DomainResult {
    let tool = match resolve_bundled_runner(&prepared.context.cwd) {
        Ok(resolved) => resolved.tool,
        Err(message) => return reject_absent_runner(message),
    };
    execute_with_resolved_runner(prepared, runner, cancellation, &tool)
}

fn execute_with_resolved_runner(
    prepared: &PreparedClientRun,
    runner: &dyn ProcessRunner,
    cancellation: CancellationToken,
    tool: &BundledTool,
) -> DomainResult {
    if let Err(error) =
        digest_required_workspace_file(&prepared.context.workspace_root, Path::new(CONFIG_NAME))
    {
        let mut result = reject(RefusalCode::InvalidState, error);
        result.next.push(json!({
            "tool": "unica.view",
            "args": {},
            "reason": "inspect workspace setup and the required v8project.yaml recipe"
        }));
        return result;
    }
    if cancellation.is_cancelled() {
        return reject(RefusalCode::Cancelled, "launch cancelled before launch");
    }
    let RunnerInvocation {
        envelope,
        outcome,
        mut handoff,
    } = match invoke_runner(prepared, tool, runner, &cancellation) {
        Ok(invocation) => invocation,
        Err(result) => return result,
    };
    let data = &envelope["data"];
    if prepared.arguments.debug_url.as_deref() != data["debug"]["url"].as_str() {
        return reject(
            RefusalCode::InvalidResult,
            "v8-runner did not confirm the requested client debug URL",
        );
    }
    if prepared.dry_run {
        if data["mode"] != prepared.arguments.mode.as_str() {
            return reject(
                RefusalCode::InvalidResult,
                "v8-runner answered for a different client mode",
            );
        }
        let platform = match platform_of(data) {
            Some(platform) => platform,
            None => {
                return reject(
                    RefusalCode::InvalidResult,
                    "v8-runner did not name the platform installation it selected",
                )
            }
        };
        if data["ok"] != true
            || data["provider_dispatched"] != false
            || !data["pid"].is_null()
            || !data["client_wait"].is_null()
            || !data["external_epf_wait"].is_null()
            || data["plan"]["program"].as_str().is_none_or(str::is_empty)
        {
            return reject(
                RefusalCode::InvalidResult,
                "v8-runner preview did not prove that no client was dispatched",
            );
        }
        let mut result = DomainResult::success(format!(
            "launch planned a {} session without launching a client",
            prepared.arguments.mode.as_str()
        ));
        result.data = Some(json!({
            "op": OPERATION,
            "dryRun": true,
            "mode": prepared.arguments.mode.as_str(),
            "execute": execute_text(prepared),
            "wait": wait_plan(prepared),
            "platform": platform,
            "providerDispatched": false,
            "requiresPlatform": true,
        }));
        if let Some(url) = &prepared.arguments.debug_url {
            if let Some(Value::Object(data)) = result.data.as_mut() {
                data.insert("debugUrl".into(), json!(url));
            }
        }
        // A runnable continuation must not silently drop /C, nor expose its value.
        if prepared.arguments.application_parameter.is_none() {
            result.next.push(json!({
                "tool": "unica.run",
                "args": {
                    "op": OPERATION,
                    "args": public_arguments(prepared),
                    "dryRun": false,
                },
                "reason": "launch exactly this previewed client session"
            }));
        }
        note_config_warnings(&mut result, &envelope);
        return result;
    }
    let ValidatedLaunchReceipt {
        pid,
        platform,
        waited,
    } = match ValidatedLaunchReceipt::parse(prepared, data, outcome) {
        Ok(receipt) => receipt,
        Err(result) => return result,
    };
    let summary = match &waited {
        Some(waited) => format!(
            "launch waited for a {} session; it exited with code {}",
            prepared.arguments.mode.as_str(),
            waited["exitCode"]
        ),
        None => format!(
            "launch launched a {} session (pid {pid})",
            prepared.arguments.mode.as_str()
        ),
    };
    let mut result = match outcome {
        RunnerOutcome::Completed => DomainResult::success(summary),
        RunnerOutcome::StructuralWaitTimeout => reject(
            RefusalCode::ProviderFailed,
            format!(
                "launch exceeded the {} ms client wait; v8-runner terminated the client (pid {pid})",
                prepared.arguments.wait_timeout_ms.unwrap_or_default()
            ),
        ),
    };
    result.data = Some(json!({
        "op": OPERATION,
        "dryRun": false,
        "mode": prepared.arguments.mode.as_str(),
        "execute": execute_text(prepared),
        "pid": pid,
        "platform": platform,
        "providerDispatched": true,
        "wait": waited,
    }));
    if let Some(url) = &prepared.arguments.debug_url {
        if let Some(Value::Object(data)) = result.data.as_mut() {
            data.insert("debugUrl".into(), json!(url));
            data.insert("debugState".into(), json!("requested"));
        }
    }
    if outcome == RunnerOutcome::StructuralWaitTimeout {
        return result;
    }
    // Сеанс — внешний эффект, не файл рабочего пространства: путь сюда не
    // кладётся, иначе запись читалась бы как правка исходников.
    result.changed.push(json!({
        "clientSession": true,
        "mode": prepared.arguments.mode.as_str(),
        "pid": pid,
    }));
    if let Some(handoff) = &mut handoff {
        if let Err(error) = cancellation.handoff_with_gate(|| handoff.release()) {
            return if error.starts_with(CANCELLED_PREFIX) {
                reject(
                    RefusalCode::Cancelled,
                    "launch cancelled before process handoff",
                )
            } else {
                reject(
                    RefusalCode::ProviderFailed,
                    "cannot transfer ownership of the launched client",
                )
            };
        }
    }
    note_config_warnings(&mut result, &envelope);
    result
}

struct ValidatedLaunchReceipt {
    pid: u32,
    platform: Value,
    waited: Option<Value>,
}

impl ValidatedLaunchReceipt {
    fn parse(
        prepared: &PreparedClientRun,
        data: &Value,
        outcome: RunnerOutcome,
    ) -> Result<Self, DomainResult> {
        if data["ok"] != (outcome == RunnerOutcome::Completed)
            || data["mode"] != prepared.arguments.mode.as_str()
        {
            return Err(reject(
                RefusalCode::InvalidResult,
                "v8-runner returned an inconsistent launch result",
            ));
        }
        let platform = platform_of(data).ok_or_else(|| {
            reject(
                RefusalCode::InvalidResult,
                "v8-runner did not name the platform installation it selected",
            )
        })?;
        if data["provider_dispatched"] != true {
            return Err(reject(
                RefusalCode::InvalidResult,
                "v8-runner reported success without dispatching the client",
            ));
        }
        let pid = data["pid"]
            .as_u64()
            .and_then(|pid| u32::try_from(pid).ok())
            .filter(|pid| *pid > 0)
            .ok_or_else(|| {
                reject(
                    RefusalCode::InvalidResult,
                    "v8-runner dispatched the client without reporting its process",
                )
            })?;
        let (expected_wait, unexpected_wait) = if prepared.arguments.execute.is_some() {
            ("external_epf_wait", "client_wait")
        } else {
            ("client_wait", "external_epf_wait")
        };
        if !data[unexpected_wait].is_null() {
            return Err(reject(
                RefusalCode::InvalidResult,
                "v8-runner returned an unexpected wait result variant",
            ));
        }
        let wait = &data[expected_wait];
        let waited = if prepared.arguments.wait_timeout_ms.is_some() {
            if wait["pid"].as_u64() != Some(u64::from(pid)) {
                return Err(reject(
                    RefusalCode::InvalidResult,
                    "v8-runner wait result names a different process",
                ));
            }
            let expected_execute = prepared
                .arguments
                .execute
                .as_ref()
                .map(|(_, absolute)| absolute.to_string_lossy().replace('\\', "/"));
            let execute_matches = match expected_execute.as_deref() {
                Some(path) => wait["execute_path"].as_str() == Some(path),
                None => wait.get("execute_path").is_none(),
            };
            if !execute_matches {
                return Err(reject(
                    RefusalCode::InvalidResult,
                    "v8-runner wait result names a different external processor",
                ));
            }
            let timed_out = wait["timed_out"].as_bool().ok_or_else(|| {
                reject(
                    RefusalCode::InvalidResult,
                    "v8-runner waited for the processor without reporting the outcome",
                )
            })?;
            let exit_code = match wait.get("exit_code") {
                Some(Value::Null) => None,
                Some(value) => Some(
                    value
                        .as_i64()
                        .and_then(|code| i32::try_from(code).ok())
                        .ok_or_else(|| {
                            reject(
                                RefusalCode::InvalidResult,
                                "v8-runner returned an invalid processor exit code",
                            )
                        })?,
                ),
                None => {
                    return Err(reject(
                        RefusalCode::InvalidResult,
                        "v8-runner omitted the processor exit code",
                    ));
                }
            };
            let expected_timeout = outcome == RunnerOutcome::StructuralWaitTimeout;
            if timed_out != expected_timeout || exit_code.is_none() != expected_timeout {
                return Err(reject(
                    RefusalCode::InvalidResult,
                    "v8-runner returned an inconsistent processor wait outcome",
                ));
            }
            Some(json!({"exitCode": exit_code, "timedOut": timed_out}))
        } else {
            if !wait.is_null() {
                return Err(reject(
                    RefusalCode::InvalidResult,
                    "v8-runner answered with an unrequested wait result",
                ));
            }
            None
        };
        Ok(Self {
            pid,
            platform,
            waited,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunnerOutcome {
    Completed,
    StructuralWaitTimeout,
}

struct RunnerInvocation {
    envelope: Value,
    outcome: RunnerOutcome,
    handoff: Option<PendingProcessHandoff>,
}

fn invoke_runner(
    prepared: &PreparedClientRun,
    tool: &BundledTool,
    runner: &dyn ProcessRunner,
    cancellation: &CancellationToken,
) -> Result<RunnerInvocation, DomainResult> {
    let mut args = vec![
        "--config".to_string(),
        prepared
            .context
            .workspace_root
            .join(CONFIG_NAME)
            .display()
            .to_string(),
        "--json-message".to_string(),
        RUNNER_COMMAND.to_string(),
        prepared.arguments.mode.as_str().to_string(),
    ];
    if let Some(url) = &prepared.arguments.debug_url {
        args.extend(["--debug".to_string(), url.clone()]);
    }
    if prepared.arguments.interactive_login {
        args.push("--interactive-login".to_string());
    }
    if let Some((_, absolute)) = &prepared.arguments.execute {
        args.extend(["--execute".to_string(), absolute.display().to_string()]);
    }
    if let Some(value) = &prepared.arguments.application_parameter {
        args.push(format!("--c={value}"));
    }
    let log_directory = if !prepared.dry_run && prepared.arguments.wait_timeout_ms.is_some() {
        let directory = tempfile::Builder::new()
            .prefix("unica-launch-")
            .tempdir()
            .and_then(|directory| {
                let parent = unica_workspace::state_fs::open_state_namespace_root_nofollow(
                    directory.path(),
                )?;
                let logs = unica_workspace::state_fs::create_state_directory_child(
                    &parent,
                    std::ffi::OsStr::new("logs"),
                )?;
                for name in ["output.log", "stderr.log"] {
                    unica_workspace::state_fs::create_state_file_child(
                        &logs,
                        std::ffi::OsStr::new(name),
                    )?;
                }
                Ok(directory)
            })
            .map_err(|_| {
                reject(
                    RefusalCode::InvalidState,
                    "cannot create private launch logs",
                )
            })?;
        Some(directory)
    } else {
        None
    };
    if prepared.dry_run {
        args.push("--dry-run".to_string());
    } else if let (Some(timeout), Some(directory)) =
        (prepared.arguments.wait_timeout_ms, &log_directory)
    {
        args.extend([
            "--wait-for-exit".to_string(),
            "--wait-timeout-ms".to_string(),
            timeout.to_string(),
            "--output".to_string(),
            directory
                .path()
                .join("logs/output.log")
                .display()
                .to_string(),
            "--stderr-output".to_string(),
            directory
                .path()
                .join("logs/stderr.log")
                .display()
                .to_string(),
        ]);
    }
    if let Some(handle) = &prepared.arguments.after_push {
        let ticket = super::v13_launch_receipt::resolve(&prepared.context.workspace_root, handle, prepared.dry_run)
            .ok_or_else(|| reject(RefusalCode::InvalidState, "launchReceipt is unavailable, expired, already used or belongs to a different target"))?;
        args.splice(
            2..2,
            [
                "--infobase".to_string(),
                super::v13_source_import::INFOBASE_NAME.to_string(),
            ],
        );
        args.extend(["--after-push".to_string(), ticket]);
    }
    let owns_client = !prepared.dry_run && prepared.arguments.wait_timeout_ms.is_none();
    let command = ProcessCommand {
        program: tool.program.clone(),
        args,
        cwd: prepared.context.workspace_root.clone(),
        env: if owns_client {
            vec![(CLIENT_OWNER_ENV.into(), "unica".into())]
        } else {
            Vec::new()
        },
        env_remove: vec![CLIENT_OWNER_ENV.into()],
        capture_limits: Some((RUNNER_OUTPUT_LIMIT, RUNNER_OUTPUT_LIMIT)),
        timeout: None,
        cancellation: cancellation.clone(),
    };
    let execution = if owns_client {
        runner
            .run_pending_handoff_staged(&command)
            .map(|(output, handoff)| (output, Some(handoff)))
    } else {
        runner.run_staged(&command).map(|output| (output, None))
    };
    let (output, handoff) = execution.map_err(|error| {
        if error.message().starts_with(CANCELLED_PREFIX) || cancellation.is_cancelled() {
            reject(
                RefusalCode::Cancelled,
                "launch cancelled while reading the runner result",
            )
        } else if owns_client && matches!(error, ProcessStreamFailure::Run(_)) {
            // Владеемый запуск, который начался, мог оставить клиента:
            // его причина не публикуется, а исход — сбой поставщика. Раннер,
            // который не возник, — тот же отказ «нет движка», что у всех (#549).
            reject(
                RefusalCode::ProviderFailed,
                "v8-runner could not complete the owned launch",
            )
        } else {
            runner_start_rejection(Some(OPERATION.to_string()), &error, &tool.program)
        }
    })?;
    let (envelope, outcome) = parse_runner_output(output, prepared)?;
    Ok(RunnerInvocation {
        envelope,
        outcome,
        handoff,
    })
}

fn parse_runner_output(
    output: ProcessOutput,
    prepared: &PreparedClientRun,
) -> Result<(Value, RunnerOutcome), DomainResult> {
    if output.cancelled {
        return Err(reject(RefusalCode::Cancelled, "v8-runner was cancelled"));
    }
    if output.timed_out {
        return Err(reject(
            RefusalCode::DeadlineExceeded,
            "v8-runner exceeded its execution deadline",
        ));
    }
    if output.stdout_truncated || output.stdout_had_invalid_utf8 {
        return Err(reject(
            RefusalCode::InvalidResult,
            "v8-runner returned an unreadable or oversized JSON result",
        ));
    }
    let envelope: Value = serde_json::from_str(&output.stdout).map_err(|_| {
        reject(
            RefusalCode::InvalidResult,
            "v8-runner returned an invalid JSON result",
        )
    })?;
    if envelope["command"] != RUNNER_COMMAND {
        return Err(reject(
            RefusalCode::InvalidResult,
            "v8-runner returned a result for a different operation",
        ));
    }
    if !output.status_success || envelope["ok"] != true {
        // Отказ превью, которое всё же запустило клиента, — не отказ раннера,
        // а нарушение его же контракта: и он важнее любого кода ошибки.
        if prepared.dry_run && envelope["data"]["provider_dispatched"] == true {
            return Err(reject(
                RefusalCode::InvalidResult,
                "failed v8-runner preview did not prove that no client was dispatched",
            ));
        }
        // A failed waited launch can carry a complete receipt. Classify only
        // its structural candidate here; the shared receipt parser proves all
        // session and wait fields before any provider data reaches the caller.
        if !prepared.dry_run
            && prepared.arguments.wait_timeout_ms.is_some()
            && !output.status_success
            && envelope["ok"] == false
            && envelope["error"]["code"] == "runtime_failure"
            && envelope["error"]["kind"] == "runtime"
            && (envelope["data"]["external_epf_wait"].is_object()
                || envelope["data"]["client_wait"].is_object())
        {
            return Ok((envelope, RunnerOutcome::StructuralWaitTimeout));
        }
        let code = envelope["error"]["code"]
            .as_str()
            .unwrap_or("provider_failed");
        // Runner errors may contain its command line and private capture paths.
        // The typed code supplies the continuation; raw provider text is private.
        if prepared.arguments.after_push.is_some() {
            return Err(runner_rejection(
                Some(OPERATION.to_string()),
                code,
                envelope["error"]["layer"].as_str(),
                "The runner could not confirm this launch. Check the client and infobase before continuing.",
            ));
        }
        let message = "v8-runner refused the launch".to_string();
        return Err(runner_envelope_refusal(
            runner_rejection(
                Some(OPERATION.to_string()),
                code,
                envelope["error"]["layer"].as_str(),
                message,
            ),
            &envelope,
        ));
    }
    Ok((envelope, RunnerOutcome::Completed))
}

/// Выбранная платформа без путей: версия и способ, которым раннер её нашёл.
/// Путь к бинарю и корень установки наружу не идут — как командная строка.
fn platform_of(data: &Value) -> Option<Value> {
    let resolution = &data["platform_resolution"];
    let source = resolution["source"].as_str()?;
    if !matches!(source, "explicit" | "default-root" | "path") {
        return None;
    }
    let version = match resolution.get("version")? {
        Value::Null => Value::Null,
        Value::String(version) => {
            let mut components = version.split('.');
            let valid = (0..4).all(|_| {
                components.next().is_some_and(|component| {
                    !component.is_empty()
                        && component.bytes().all(|byte| byte.is_ascii_digit())
                        && component.parse::<u32>().is_ok()
                })
            }) && components.next().is_none();
            if !valid {
                return None;
            }
            Value::String(version.clone())
        }
        _ => return None,
    };
    Some(json!({
        "version": version,
        "source": source,
    }))
}

fn execute_text(prepared: &PreparedClientRun) -> Value {
    match &prepared.arguments.execute {
        Some((relative, _)) => Value::String(relative.to_string_lossy().replace('\\', "/")),
        None => Value::Null,
    }
}

fn wait_plan(prepared: &PreparedClientRun) -> Value {
    match prepared.arguments.wait_timeout_ms {
        Some(timeout) => json!({"timeoutMs": timeout}),
        None => Value::Null,
    }
}

fn public_arguments(prepared: &PreparedClientRun) -> Value {
    let mut args = Map::new();
    if let Some(handle) = &prepared.arguments.after_push {
        args.insert("afterPush".into(), json!(handle));
    }
    args.insert(
        "clientMode".to_string(),
        Value::String(prepared.arguments.mode.as_str().to_string()),
    );
    if let Some(url) = &prepared.arguments.debug_url {
        args.insert("debugUrl".to_string(), json!(url));
    }
    if prepared.arguments.interactive_login {
        args.insert("interactiveLogin".to_string(), Value::Bool(true));
    }
    if let Value::String(execute) = execute_text(prepared) {
        args.insert("execute".to_string(), Value::String(execute));
    }
    if let Some(timeout) = prepared.arguments.wait_timeout_ms {
        args.insert("waitForExit".to_string(), Value::Bool(true));
        args.insert("waitTimeoutMs".to_string(), json!(timeout));
    }
    Value::Object(args)
}

fn reject(code: RefusalCode, message: impl Into<String>) -> DomainResult {
    DomainResult::canonical_rejection(Some(OPERATION.to_string()), code, message)
}

/// Поставляемого раннера нет: маршрут один на все операции `run`, уточнение
/// `provider_absent` назначает общий помощник.
fn reject_absent_runner(absence: RunnerAbsence) -> DomainResult {
    missing_runner_rejection(Some(OPERATION.to_string()), absence)
}

#[cfg(test)]
mod medium_tests {
    use super::*;
    use std::fs;
    use std::sync::Mutex;

    struct SequenceRunner {
        outputs: Mutex<Vec<ProcessOutput>>,
        calls: Mutex<Vec<ProcessCommand>>,
        released: Arc<std::sync::atomic::AtomicUsize>,
        discarded: Arc<std::sync::atomic::AtomicUsize>,
        cancel_after_output: bool,
    }

    impl SequenceRunner {
        fn new(outputs: Vec<ProcessOutput>) -> Self {
            Self {
                outputs: Mutex::new(outputs.into_iter().rev().collect()),
                calls: Mutex::new(Vec::new()),
                released: Arc::default(),
                discarded: Arc::default(),
                cancel_after_output: false,
            }
        }
    }

    impl ProcessRunner for SequenceRunner {
        fn run(&self, command: &ProcessCommand) -> Result<ProcessOutput, String> {
            self.calls.lock().unwrap().push(command.clone());
            Ok(self.outputs.lock().unwrap().pop().expect("runner output"))
        }

        fn run_pending_handoff(
            &self,
            command: &ProcessCommand,
        ) -> Result<(ProcessOutput, PendingProcessHandoff), String> {
            let output = self.run(command)?;
            if self.cancel_after_output {
                command.cancellation.cancel();
            }
            Ok((
                output,
                PendingProcessHandoff::for_test(
                    Arc::clone(&self.released),
                    Arc::clone(&self.discarded),
                ),
            ))
        }
    }

    fn process(envelope: Value, success: bool) -> ProcessOutput {
        ProcessOutput {
            status_success: success,
            status: if success {
                "exit status: 0"
            } else {
                "exit status: 2"
            }
            .to_string(),
            stdout: serde_json::to_string(&envelope).unwrap(),
            stderr: String::new(),
            timed_out: false,
            cancelled: false,
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_had_invalid_utf8: false,
            stderr_had_invalid_utf8: false,
        }
    }

    fn context(root: &Path) -> WorkspaceContext {
        WorkspaceContext {
            cwd: root.to_path_buf(),
            workspace_root: root.to_path_buf(),
            cache_root: root.join(".build/unica"),
            workspace_epoch: 1,
        }
    }

    fn workspace() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join(CONFIG_NAME), "format: DESIGNER\n").unwrap();
        fs::create_dir_all(root.path().join("tools")).unwrap();
        fs::write(root.path().join("tools/Report.epf"), b"epf").unwrap();
        root
    }

    fn tool(root: &Path) -> BundledTool {
        BundledTool {
            program: root.join("v8-runner"),
            warnings: Vec::new(),
            missing: None,
        }
    }

    fn prepared(root: &Path, args: Value, dry_run: bool) -> PreparedClientRun {
        let context = context(root);
        let arguments = parse_launch_arguments(args.as_object().unwrap(), &context)
            .unwrap_or_else(|result| panic!("valid launch arguments: {result:?}"));
        PreparedClientRun {
            arguments,
            dry_run,
            context,
        }
    }

    // rule: INV.RUNTIME.RUNNER-BASE-REFUSALS
    #[test]
    fn linked_launch_reports_busy_without_issuing_another_attempt() {
        let root = workspace();
        let prepared = prepared(
            root.path(),
            json!({"clientMode":"thin","afterPush":"u_once"}),
            false,
        );
        let result=parse_runner_output(process(json!({"command":"launch","ok":false,"error":{"code":"infobase_busy","message":"r_private"}}),false),&prepared).err().unwrap();
        assert_eq!(result.diagnostics[0]["code"], "concurrent_change");
        assert!(!format!("{result:?}").contains("r_private"));
        assert!(result.next.is_empty());
    }

    // rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn linked_launch_never_dispatches_an_unknown_reference_even_in_preview() {
        let root = workspace();
        let args = json!({"clientMode":"thin", "afterPush":"u_unknown"});
        for dry_run in [true, false] {
            let prepared = prepared(root.path(), args.clone(), dry_run);
            let runner = SequenceRunner::new(vec![]);
            let result = execute_with_resolved_runner(
                &prepared,
                &runner,
                CancellationToken::new(),
                &tool(root.path()),
            );
            assert!(!result.ok);
            assert!(result.next.is_empty());
            assert!(runner.calls.lock().unwrap().is_empty());
        }
    }

    // rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn linked_preview_preserves_public_condition_and_lost_result_spends_it() {
        use super::super::v13_launch_receipt::{issue, Target};
        let root = workspace();
        let handle = issue(Target::current(root.path()).unwrap(), "r_private").unwrap();
        let args = json!({"clientMode":"thin","afterPush":handle});
        let runner = SequenceRunner::new(vec![
            process(preview_envelope("thin", None), true),
            process(Value::Null, false),
        ]);
        let invoke = |preview| {
            execute_with_resolved_runner(
                &prepared(root.path(), args.clone(), preview),
                &runner,
                CancellationToken::new(),
                &tool(root.path()),
            )
        };
        let preview = invoke(true);
        assert!(preview.ok, "{preview:?}");
        assert_eq!(preview.next[0]["args"]["args"], args);
        assert!(!format!("{preview:?}").contains("r_private"));
        assert!(!invoke(false).ok);
        assert!(!invoke(false).ok);
        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        for cmd in calls.iter() {
            assert!(cmd
                .args
                .windows(2)
                .any(|pair| pair == ["--after-push", "r_private"]));
            assert!(!cmd.args.contains(&handle));
        }
        for bad in [
            json!({"clientMode":"thick","afterPush":handle}),
            json!({"clientMode":"thin","afterPush":" "}),
        ] {
            assert!(
                parse_launch_arguments(bad.as_object().unwrap(), &context(root.path())).is_err()
            );
        }
    }

    /// Конверт превью, снятый с v8-runner 0.9.0 на 8.3.27.2074 14.09.2026.
    /// С 0.18.1 интерактивный enterprise-клиент без ожидания запускается
    /// без `/DisableStartupDialogs`: окна лицензии и входа остаются человеку.
    /// Ключ остаётся только у Конфигуратора (сверено превью 0.18.1 на 8.3.27.2342).
    fn preview_envelope(mode: &str, execute: Option<&str>) -> Value {
        let mut args = if mode == "designer" {
            vec!["DESIGNER".to_string(), "/DisableStartupDialogs".to_string()]
        } else {
            vec!["ENTERPRISE".to_string()]
        };
        args.extend([
            "/IBConnectionString".to_string(),
            "File=/opt/ib/sendbox".to_string(),
        ]);
        if let Some(execute) = execute {
            args.extend(["/Execute".to_string(), execute.to_string()]);
        }
        json!({
            "ok": true,
            "command": "launch",
            "duration_ms": 7,
            "data": {
                "ok": true,
                "mode": mode,
                "pid": null,
                "binary": "/opt/1cv8/8.3.27.2074/1cv8",
                "platform_resolution": {
                    "path": "/opt/1cv8/8.3.27.2074/1cv8",
                    "version": "8.3.27.2074",
                    "source": "default-root",
                    "installation_root": "/opt/1cv8/8.3.27.2074"
                },
                "provider_dispatched": false,
                "plan": {"program": "/opt/1cv8/8.3.27.2074/1cv8", "args": args},
                "message": "Previewed; client process not dispatched"
            },
            "warnings": [],
            "steps": []
        })
    }

    fn launched_envelope(mode: &str, pid: u64, wait: Option<Value>) -> Value {
        let mut envelope = preview_envelope(mode, None);
        envelope["data"]["pid"] = json!(pid);
        envelope["data"]["provider_dispatched"] = json!(true);
        envelope["data"]["plan"] = Value::Null;
        envelope["data"].as_object_mut().unwrap().remove("plan");
        if let Some(wait) = wait {
            envelope["data"]["external_epf_wait"] = wait;
        }
        envelope
    }

    fn runner_payload_path(path: &Path) -> String {
        path.to_string_lossy().replace('\\', "/")
    }

    fn fake_launch_executable() -> (tempfile::TempDir, BundledTool) {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("fake_launch.rs");
        let program =
            unica_process::test_support::fixture_executable_path(directory.path(), "fake-launch");
        fs::write(
            &source,
            r#"
use std::{env, fs, path::Path, thread};
fn main() {
    let args: Vec<String> = env::args().collect();
    let value = |flag: &str| -> &str {
        let index = args.iter().position(|arg| arg == flag).expect(flag);
        args.get(index + 1).expect(flag)
    };
    assert!(args.iter().any(|arg| arg == "--wait-for-exit"));
    assert_eq!(value("--wait-timeout-ms"), "1500");
    assert!(Path::new(value("--execute")).is_file());
    let output = Path::new(value("--output"));
    let stderr = Path::new(value("--stderr-output"));
    assert!(output.is_absolute() && stderr.is_absolute());
    assert_ne!(output, stderr);
    assert_eq!(output.parent(), stderr.parent());
    assert!(output.parent().unwrap().is_dir());
    let scenario = fs::read_to_string("scenario").unwrap();
    if scenario != "runner-timeout" {
        fs::write(output, "PRIVATE-CLIENT-OUTPUT").unwrap();
        fs::write(stderr, "PRIVATE-CLIENT-STDERR").unwrap();
    }
    assert_eq!(fs::read_to_string(output).unwrap(), "PRIVATE-CLIENT-OUTPUT");
    assert_eq!(fs::read_to_string(stderr).unwrap(), "PRIVATE-CLIENT-STDERR");
    fs::write("observed-paths", format!("{}\n{}", output.display(), stderr.display())).unwrap();
    eprintln!("PRIVATE-RUNNER-STDERR {} {}", output.display(), stderr.display());
    if scenario == "runner-timeout" || scenario == "runner-cancel" {
        loop { thread::park(); }
    }
    let escape = |path: &Path| path.to_str().unwrap().replace('\\', "\\\\").replace('"', "\\\"");
    let execute_path = value("--execute").replace('\\', "/");
    let reply = fs::read_to_string("reply.json").unwrap()
        .replace("EXECUTE_PATH", &escape(Path::new(&execute_path)))
        .replace("OUTPUT_PATH", &escape(output))
        .replace("STDERR_PATH", &escape(stderr));
    fs::write(output, "PRIVATE-CLIENT-OUTPUT-terminal").unwrap();
    fs::write(stderr, "PRIVATE-CLIENT-STDERR-terminal").unwrap();
    println!("{reply}");
    if scenario == "refusal" { std::process::exit(2); }
    if scenario == "timeout" { std::process::exit(3); }
}
"#,
        )
        .unwrap();
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let compilation = std::process::Command::new(rustc)
            .arg("--edition=2021")
            .arg(&source)
            .arg("-o")
            .arg(&program)
            .output()
            .expect("compile fake launch executable");
        assert!(
            compilation.status.success(),
            "{}",
            String::from_utf8_lossy(&compilation.stderr)
        );
        (
            directory,
            BundledTool {
                program,
                warnings: Vec::new(),
                missing: None,
            },
        )
    }

    #[derive(Default)]
    struct ObservedSystemRunner {
        paths: Mutex<Vec<(PathBuf, PathBuf)>>,
        timeout: bool,
        cancel_after_output: bool,
    }

    impl ProcessRunner for ObservedSystemRunner {
        fn run(&self, command: &ProcessCommand) -> Result<ProcessOutput, String> {
            self.run_staged(command)
                .map_err(|failure| failure.message().to_string())
        }

        fn run_staged(
            &self,
            command: &ProcessCommand,
        ) -> Result<ProcessOutput, ProcessStreamFailure> {
            let path = |flag: &str| {
                let index = command
                    .args
                    .iter()
                    .position(|arg| arg == flag)
                    .unwrap_or_else(|| panic!("waited launch is missing {flag}"));
                PathBuf::from(&command.args[index + 1])
            };
            let output = path("--output");
            let stderr = path("--stderr-output");
            assert_ne!(output, stderr);
            let directory = output.parent().unwrap();
            assert_eq!(Some(directory), stderr.parent());
            assert!(directory.is_dir());
            assert!(!directory.starts_with(&command.cwd));
            for path in [&output, &stderr] {
                let file =
                    fs::File::open(path).expect("private log must exist before runner starts");
                assert_eq!(file.metadata().unwrap().len(), 0);
                unica_workspace::state_fs::verify_state_owner_only(
                    &unica_workspace::state_fs::test_support::state_handle_from_fixture_file(file),
                )
                .unwrap();
            }
            if let Some(mode) =
                unica_workspace::test_support::unix_mode_for_test(directory).unwrap()
            {
                assert_eq!(mode & 0o077, 0, "launch output directory must be private");
            }
            self.paths
                .lock()
                .unwrap()
                .push((output.clone(), stderr.clone()));
            let mut command = command.clone();
            if self.timeout {
                // Timeout can precede the fixture's first instruction. Seed
                // private bytes here; that scenario never truncates them.
                assert_eq!(
                    fs::read_to_string(command.cwd.join("scenario")).unwrap(),
                    "runner-timeout"
                );
                fs::write(&output, "PRIVATE-CLIENT-OUTPUT").unwrap();
                fs::write(&stderr, "PRIVATE-CLIENT-STDERR").unwrap();
                command.timeout = Some(std::time::Duration::from_secs(1));
            }
            let result = std::thread::scope(|scope| {
                if self.cancel_after_output {
                    scope.spawn(|| {
                        let ready = command.cwd.join("observed-paths");
                        let deadline =
                            std::time::Instant::now() + std::time::Duration::from_secs(5);
                        while !ready.exists() {
                            if std::time::Instant::now() >= deadline {
                                command.cancellation.cancel();
                                panic!("fixture did not open its logs before cancellation");
                            }
                            std::thread::sleep(std::time::Duration::from_millis(5));
                        }
                        command.cancellation.cancel();
                    });
                }
                unica_process::runner::SystemProcessRunner.run_staged(&command)
            });
            if let Ok(result) = &result {
                let suffix = if result.timed_out || result.cancelled {
                    ""
                } else {
                    "-terminal"
                };
                assert_eq!(
                    fs::read_to_string(&output).unwrap(),
                    format!("PRIVATE-CLIENT-OUTPUT{suffix}")
                );
                assert_eq!(
                    fs::read_to_string(&stderr).unwrap(),
                    format!("PRIVATE-CLIENT-STDERR{suffix}")
                );
                for path in [&output, &stderr] {
                    let file = fs::File::open(path).unwrap();
                    unica_workspace::state_fs::verify_state_owner_only(
                        &unica_workspace::state_fs::test_support::state_handle_from_fixture_file(
                            file,
                        ),
                    )
                    .unwrap();
                }
            }
            result
        }
    }

    fn assert_private_launch_cleanup(result: &DomainResult, paths: &(PathBuf, PathBuf)) {
        let encoded = serde_json::to_string(result).unwrap();
        assert!(result.artifacts.is_empty(), "{result:?}");
        for path in [
            &paths.0,
            &paths.1,
            paths.0.parent().unwrap(),
            paths.0.parent().unwrap().parent().unwrap(),
        ] {
            assert!(
                !path.exists(),
                "private output survived terminal result: {path:?}"
            );
            let json_path = serde_json::to_string(&path.to_string_lossy()).unwrap();
            assert!(
                !encoded.contains(json_path.trim_matches('"')),
                "path leaked: {encoded}"
            );
        }
        for text in [
            "PRIVATE-CLIENT-",
            "PRIVATE-RUNNER-",
            "--output",
            "--stderr-output",
            "output_path",
            "stderr_path",
        ] {
            assert!(!encoded.contains(text), "private output leaked: {encoded}");
        }
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn waited_launch_real_process_has_private_writable_logs_until_terminal_and_cleans_up() {
        let (_executable_directory, executable) = fake_launch_executable();
        let runner = ObservedSystemRunner::default();
        for scenario in [
            "success",
            "nonzero",
            "timeout",
            "refusal",
            "malformed",
            "invalid-result",
        ] {
            let root = workspace();
            let prepared = prepared(
                root.path(),
                json!({"clientMode": "thin", "execute": "tools/Report.epf", "waitForExit": true, "waitTimeoutMs": 1500}),
                false,
            );
            let mut envelope = launched_envelope(
                "thin",
                77,
                Some(json!({
                    "pid": 77,
                    "exit_code": if scenario == "timeout" { Value::Null } else { json!(if scenario == "nonzero" { 3 } else { 0 }) },
                    "timed_out": scenario == "timeout",
                    "execute_path": "EXECUTE_PATH",
                    "output_path": "OUTPUT_PATH",
                    "stderr_path": "STDERR_PATH",
                    "stdout": "PRIVATE-CLIENT-OUTPUT",
                    "stderr": "PRIVATE-CLIENT-STDERR",
                })),
            );
            if scenario == "refusal" {
                envelope["ok"] = json!(false);
                envelope["error"] = json!({
                    "code": "platform_failure",
                    "message": "OUTPUT_PATH STDERR_PATH PRIVATE-CLIENT-OUTPUT PRIVATE-CLIENT-STDERR",
                });
            }
            // v8-runner 0.11.3 reports an EPF wait timeout as runtime_failure,
            // with a nonzero process status, rather than a successful receipt.
            if scenario == "timeout" {
                envelope["ok"] = json!(false);
                envelope["data"]["ok"] = json!(false);
                envelope["error"] = json!({
                    "code": "runtime_failure",
                    "kind": "runtime",
                    "message": "OUTPUT_PATH STDERR_PATH PRIVATE-CLIENT-OUTPUT wait timed out",
                });
            }
            if scenario == "invalid-result" {
                envelope["data"]["mode"] = json!("designer");
            }
            fs::write(root.path().join("scenario"), scenario).unwrap();
            fs::write(
                root.path().join("reply.json"),
                if scenario == "malformed" {
                    "not-json OUTPUT_PATH STDERR_PATH PRIVATE-CLIENT-OUTPUT".to_string()
                } else {
                    serde_json::to_string(&envelope).unwrap()
                },
            )
            .unwrap();
            let result = execute_with_resolved_runner(
                &prepared,
                &runner,
                CancellationToken::new(),
                &executable,
            );
            let paths = runner.paths.lock().unwrap().last().unwrap().clone();
            assert_eq!(
                fs::read_to_string(root.path().join("observed-paths")).unwrap(),
                format!("{}\n{}", paths.0.display(), paths.1.display())
            );
            assert_private_launch_cleanup(&result, &paths);
            match scenario {
                "timeout" => {
                    assert!(!result.ok, "{result:?}");
                    assert_eq!(result.diagnostics[0]["code"], "provider_failed");
                    assert_eq!(result.diagnostics[0]["outcome"], "deadEnd");
                    let data = result.data.as_ref().expect("failed wait keeps its receipt");
                    assert_eq!(data["pid"], 77);
                    assert_eq!(data["providerDispatched"], true);
                    assert_eq!(data["wait"], json!({"timedOut": true, "exitCode": null}));
                    assert!(result.changed.is_empty());
                    assert!(result.next.is_empty());
                }
                "refusal" => {
                    assert!(!result.ok, "{result:?}");
                    assert_eq!(result.diagnostics[0]["code"], "provider_unavailable");
                    assert!(result.changed.is_empty());
                }
                "malformed" | "invalid-result" => {
                    assert!(!result.ok, "{result:?}");
                    assert_eq!(result.diagnostics[0]["code"], "invalid_result");
                }
                _ => {
                    assert!(result.ok, "{result:?}");
                    let data = result.data.as_ref().unwrap();
                    assert_eq!(data["pid"], 77);
                    assert_eq!(data["wait"]["timedOut"], false);
                    assert_eq!(
                        data["wait"]["exitCode"],
                        envelope["data"]["external_epf_wait"]["exit_code"]
                    );
                }
            }
            assert_eq!(
                fs::read(root.path().join(CONFIG_NAME)).unwrap(),
                b"format: DESIGNER\n"
            );
            assert_eq!(
                fs::read(root.path().join("tools/Report.epf")).unwrap(),
                b"epf"
            );
        }
        let paths = runner.paths.lock().unwrap();
        let directories: std::collections::HashSet<_> = paths
            .iter()
            .map(|(output, _)| output.parent().unwrap())
            .collect();
        assert_eq!(
            directories.len(),
            paths.len(),
            "waited applies reused a private directory"
        );
    }

    /// Владеемый запуск, раннер которого не возник, — тот же отказ
    /// «нет движка» на шаге `start`, что у остальных операций; владеемый
    /// запуск, который начался и не завершился, остаётся сбоем поставщика без
    /// полей движка.
    /// rule: INV.WIRE.MISSING-ENGINE-REFUSAL
    #[test]
    fn owned_launch_that_never_started_is_a_missing_engine() {
        let root = workspace();
        let prepared = prepared(root.path(), json!({"clientMode": "thin"}), false);
        assert!(
            prepared.arguments.wait_timeout_ms.is_none(),
            "launch is owned"
        );
        let missing = tool(root.path());

        let result = execute_with_resolved_runner(
            &prepared,
            &unica_process::runner::SystemProcessRunner,
            CancellationToken::new(),
            &missing,
        );
        assert!(!result.ok, "{result:?}");
        assert_eq!(result.diagnostics[0]["code"], "provider_unavailable");
        assert_eq!(result.diagnostics[0]["detailCode"], "provider_absent");
        let data = result.data.as_ref().expect("поля движка в data");
        assert_eq!(data["tool"], "v8-runner");
        assert_eq!(data["stage"], "start");
        assert_eq!(data["path"], json!(missing.program.display().to_string()));
        let message = result.diagnostics[0]["message"].as_str().unwrap();
        assert!(message.contains("; cause: "), "{message}");
        assert!(
            !message.contains(&root.path().display().to_string()),
            "{message}"
        );

        struct FailsAfterStart;
        impl ProcessRunner for FailsAfterStart {
            fn run(&self, _command: &ProcessCommand) -> Result<ProcessOutput, String> {
                unreachable!("an owned launch hands its process tree over")
            }
            fn run_pending_handoff(
                &self,
                _command: &ProcessCommand,
            ) -> Result<(ProcessOutput, PendingProcessHandoff), String> {
                Err("process_failed: launcher output ended early".to_string())
            }
        }
        let result = execute_with_resolved_runner(
            &prepared,
            &FailsAfterStart,
            CancellationToken::new(),
            &missing,
        );
        assert_eq!(
            result.diagnostics[0]["code"], "provider_failed",
            "{result:?}"
        );
        assert!(
            result.diagnostics[0].get("detailCode").is_none(),
            "{result:?}"
        );
        assert!(result.data.is_none(), "{result:?}");
    }

    #[test]
    fn waited_launch_real_process_timeout_cancel_and_spawn_failure_clean_up_private_logs() {
        let (_executable_directory, executable) = fake_launch_executable();
        for scenario in ["runner-timeout", "runner-cancel", "spawn-failure"] {
            let root = workspace();
            fs::write(root.path().join("scenario"), scenario).unwrap();
            let prepared = prepared(
                root.path(),
                json!({"clientMode": "thin", "execute": "tools/Report.epf", "waitForExit": true, "waitTimeoutMs": 1500}),
                false,
            );
            let runner = ObservedSystemRunner {
                timeout: scenario == "runner-timeout",
                cancel_after_output: scenario == "runner-cancel",
                ..Default::default()
            };
            let missing = tool(root.path());
            let result = execute_with_resolved_runner(
                &prepared,
                &runner,
                CancellationToken::new(),
                if scenario == "spawn-failure" {
                    &missing
                } else {
                    &executable
                },
            );
            assert!(!result.ok, "{result:?}");
            assert_eq!(
                result.diagnostics[0]["code"],
                match scenario {
                    "spawn-failure" => "provider_unavailable",
                    "runner-cancel" => "cancelled",
                    _ => "deadline_exceeded",
                }
            );
            assert_private_launch_cleanup(&result, &runner.paths.lock().unwrap()[0]);
            let mut published = result.clone();
            if scenario == "spawn-failure" {
                // Раннер, который не стартовал, — отказ «нет движка»:
                // путь к движку назван только полем `data.path`, а не текстом.
                let data = published.data.take().expect("поля движка в data");
                assert_eq!(data["stage"], "start", "{data}");
                assert_eq!(data["path"], json!(missing.program.display().to_string()));
            }
            assert!(!serde_json::to_string(&published)
                .unwrap()
                .contains(&root.path().display().to_string()));
        }
    }

    #[test]
    fn waited_preview_and_nonwait_launch_omit_private_output_and_wait_flags() {
        let root = workspace();
        for dry_run in [true, false] {
            let args = if dry_run {
                json!({"clientMode": "thin", "execute": "tools/Report.epf", "waitForExit": true, "waitTimeoutMs": 1500})
            } else {
                json!({"clientMode": "thin", "execute": "tools/Report.epf"})
            };
            let prepared = prepared(root.path(), args.clone(), dry_run);
            let runner = SequenceRunner::new(vec![process(
                if dry_run {
                    preview_envelope("thin", None)
                } else {
                    launched_envelope("thin", 77, None)
                },
                true,
            )]);
            let result = execute_with_resolved_runner(
                &prepared,
                &runner,
                CancellationToken::new(),
                &tool(root.path()),
            );
            assert!(result.ok, "{result:?}");
            let calls = runner.calls.lock().unwrap();
            for flag in [
                "--output",
                "--stderr-output",
                "--wait-for-exit",
                "--wait-timeout-ms",
            ] {
                assert!(
                    !calls[0].args.iter().any(|arg| arg == flag),
                    "unexpected {flag}"
                );
            }
            if dry_run {
                assert_eq!(result.next[0]["args"]["args"], args);
            }
        }
        for field in ["output", "stderrOutput", "stderr-output", "logDirectory"] {
            let mut args = json!({"clientMode": "thin", "execute": "tools/Report.epf", "waitForExit": true, "waitTimeoutMs": 1500});
            args[field] = json!("private.log");
            let result = parse_launch_arguments(args.as_object().unwrap(), &context(root.path()))
                .unwrap_err();
            assert_eq!(result.diagnostics[0]["code"], "bad_value");
        }
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn interactive_login_uses_only_the_opted_in_thin_launch_and_survives_preview() {
        let root = workspace();
        let ctx = context(root.path());
        let url = "http://127.0.0.1:1561";
        for opt_in in [None, Some(false), Some(true)] {
            let mut args = json!({"clientMode":"thin","debugUrl":url});
            if let Some(value) = opt_in {
                args["interactiveLogin"] = json!(value);
            }
            for dry_run in [true, false] {
                let prepared = PreparedClientRun {
                    arguments: parse_launch_arguments_for_runner(
                        args.as_object().unwrap(),
                        &ctx,
                        true,
                    )
                    .unwrap(),
                    dry_run,
                    context: ctx.clone(),
                };
                let mut receipt = if dry_run {
                    preview_envelope("thin", None)
                } else {
                    launched_envelope("thin", 137, None)
                };
                receipt["data"]["debug"] = json!({"url":url});
                let runner = SequenceRunner::new(vec![process(receipt, true)]);
                let result = execute_with_resolved_runner(
                    &prepared,
                    &runner,
                    CancellationToken::new(),
                    &tool(root.path()),
                );
                assert!(result.ok, "{:?}", result.diagnostics);
                let calls = runner.calls.lock().unwrap();
                assert_eq!(calls.len(), 1);
                assert_eq!(
                    calls[0]
                        .args
                        .iter()
                        .filter(|arg| *arg == "--interactive-login")
                        .count(),
                    usize::from(opt_in == Some(true))
                );
                assert!(calls[0]
                    .args
                    .windows(2)
                    .any(|pair| pair == ["--debug", url]));
                if dry_run {
                    let next_args = &result.next[0]["args"]["args"];
                    assert_eq!(
                        next_args["interactiveLogin"].as_bool(),
                        opt_in.filter(|v| *v)
                    );
                    assert_eq!(next_args["debugUrl"], url);
                }
            }
        }
        for args in [
            json!({"clientMode":"designer","interactiveLogin":true}),
            json!({"clientMode":"thick","interactiveLogin":true}),
            json!({"clientMode":"ordinary","interactiveLogin":true}),
            json!({"clientMode":"thin","interactiveLogin":"true"}),
            json!({"clientMode":"thin","interactiveLogin":true,"waitForExit":true,"waitTimeoutMs":2000,"applicationParameter":""}),
        ] {
            let error = parse_launch_arguments_for_runner(args.as_object().unwrap(), &ctx, true)
                .unwrap_err();
            assert_eq!(error.diagnostics[0]["code"], "bad_value", "{args}");
        }
        let args = json!({"clientMode":"thin","interactiveLogin":true});
        let error =
            parse_launch_arguments_for_runner(args.as_object().unwrap(), &ctx, false).unwrap_err();
        assert_eq!(error.diagnostics[0]["code"], "unsupported_operation");
        let plain = json!({"clientMode":"thin","interactiveLogin":false});
        let arguments =
            parse_launch_arguments_for_runner(plain.as_object().unwrap(), &ctx, false).unwrap();
        assert!(!arguments.interactive_login);
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn thin_debug_url_is_typed_and_forwarded_without_relaunch() {
        let root = workspace();
        let url = "http://127.0.0.1:11856";
        for args in [
            json!({"clientMode":"thick","debugUrl":url}),
            json!({"clientMode":"thin","debugUrl":"http://127.0.0.1:65536"}),
            json!({"clientMode":"thin","debugUrl":"http://127.0.0.1:11856/path"}),
        ] {
            assert!(
                parse_launch_arguments(args.as_object().unwrap(), &context(root.path())).is_err()
            );
        }
        let prepared = prepared(
            root.path(),
            json!({"clientMode":"thin","debugUrl":url}),
            false,
        );
        let runner = SequenceRunner::new(vec![process(
            json!({
                "command":"launch","ok":false,"error":{"code":"environment_unavailable"}
            }),
            false,
        )]);
        let answer = execute_with_resolved_runner(
            &prepared,
            &runner,
            CancellationToken::new(),
            &tool(root.path()),
        );
        assert!(!answer.ok);
        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0]
            .args
            .windows(2)
            .any(|pair| pair == ["--debug", url]));
        assert_eq!(public_arguments(&prepared)["debugUrl"], url);
        let runner = SequenceRunner::new(vec![process(
            json!({"command":"launch", "ok":true, "data":{"debug":{"url":"http://127.0.0.1:12345"}}}),
            true,
        )]);
        let answer = execute_with_resolved_runner(
            &prepared,
            &runner,
            CancellationToken::new(),
            &tool(root.path()),
        );
        assert_eq!(answer.diagnostics[0]["code"], "invalid_result");
        assert_eq!(
            runner.discarded.load(std::sync::atomic::Ordering::Relaxed),
            1
        );
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn thin_launch_previews_and_dispatches_the_exact_external_debug_server() {
        let root = workspace();
        let url = "http://dbgs.example.test:80";
        for dry_run in [true, false] {
            let prepared = prepared(
                root.path(),
                json!({"clientMode":"thin", "debugUrl":url}),
                dry_run,
            );
            let mut receipt = if dry_run {
                preview_envelope("thin", None)
            } else {
                launched_envelope("thin", 131, None)
            };
            receipt["data"]["debug"] = json!({"url":url});
            let runner = SequenceRunner::new(vec![process(receipt, true)]);
            let result = execute_with_resolved_runner(
                &prepared,
                &runner,
                CancellationToken::new(),
                &tool(root.path()),
            );
            assert!(result.ok, "{:?}", result.diagnostics);
            let calls = runner.calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert!(calls[0]
                .args
                .windows(2)
                .any(|pair| pair == ["--debug", url]));
            let data = result.data.unwrap();
            assert_eq!(data["debugUrl"], url);
            assert_eq!(data["providerDispatched"], !dry_run);
            if dry_run {
                assert_eq!(result.next[0]["args"]["args"]["debugUrl"], url);
            } else {
                assert_eq!(data["pid"], 131);
                assert_eq!(data["debugState"], "requested");
            }
        }
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn application_parameter_uses_exact_argv_and_private_receipts() {
        let root = workspace();
        for value in [
            "",
            "Обновить базу \"точно\"",
            "--execute=ignored",
            "$(touch NEVER)",
        ] {
            for timeout in [false, true] {
                let prepared = prepared(
                    root.path(),
                    json!({"clientMode":"thin",
                    "applicationParameter":value,"waitForExit":true,"waitTimeoutMs":1500}),
                    false,
                );
                let mut envelope = launched_envelope("thin", 77, None);
                envelope["data"]["client_wait"] = json!({"pid":77,
                    "exit_code":if timeout {Value::Null} else {json!(7)}, "timed_out":timeout});
                if timeout {
                    envelope["ok"] = json!(false);
                    envelope["data"]["ok"] = json!(false);
                    envelope["error"] = json!({"kind":"runtime","code":"runtime_failure"});
                }
                let runner = SequenceRunner::new(vec![process(envelope, !timeout)]);
                let result = execute_with_resolved_runner(
                    &prepared,
                    &runner,
                    CancellationToken::new(),
                    &tool(root.path()),
                );
                assert_eq!(result.ok, !timeout, "{result:?}");
                let data = result.data.as_ref().expect("terminal receipt");
                assert_eq!(data["wait"]["timedOut"], timeout);
                assert_eq!(
                    data["wait"]["exitCode"],
                    if timeout { Value::Null } else { json!(7) }
                );
                assert!(data.get("applicationParameter").is_none());
                assert!(data["args"].get("applicationParameter").is_none());
                let calls = runner.calls.lock().unwrap();
                assert_eq!(
                    calls[0]
                        .args
                        .iter()
                        .filter(|arg| arg.starts_with("--c="))
                        .collect::<Vec<_>>(),
                    vec![&format!("--c={value}")]
                );
                assert!(!calls[0].args.iter().any(|arg| arg == "--execute"));
                if !value.is_empty() {
                    assert!(!serde_json::to_string(&result).unwrap().contains(value));
                }
            }
        }
    }

    #[test]
    fn application_parameter_preview_does_not_echo_or_drop_the_parameter_in_a_continuation() {
        let root = workspace();
        let prepared = prepared(
            root.path(),
            json!({"clientMode":"thin",
            "applicationParameter":"private-value","waitForExit":true,"waitTimeoutMs":1500}),
            true,
        );
        let runner = SequenceRunner::new(vec![process(preview_envelope("thin", None), true)]);
        let result = execute_with_resolved_runner(
            &prepared,
            &runner,
            CancellationToken::new(),
            &tool(root.path()),
        );
        assert!(result.ok, "{result:?}");
        assert!(result.next.is_empty());
        assert!(!serde_json::to_string(&result)
            .unwrap()
            .contains("private-value"));
        let calls = runner.calls.lock().unwrap();
        assert!(calls[0].args.contains(&"--c=private-value".into()));
        assert!(calls[0].args.contains(&"--dry-run".into()));
        assert!(!calls[0].args.contains(&"--wait-for-exit".into()));
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn application_parameter_rejects_invalid_inputs_and_wrong_wait_variants() {
        let root = workspace();
        for args in [
            json!({"clientMode":"designer","applicationParameter":""}),
            json!({"clientMode":"thin","applicationParameter":null}),
            json!({"clientMode":"thin","applicationParameter":12}),
            json!({"clientMode":"thin","applicationParameter":"bad\0value"}),
            json!({"clientMode":"thick","applicationParameter":"","waitForExit":true,"waitTimeoutMs":100}),
        ] {
            assert!(
                parse_launch_arguments(args.as_object().unwrap(), &context(root.path())).is_err()
            );
        }
        for with_epf in [false, true] {
            let mut args = json!({"clientMode":"thin","applicationParameter":"",
                "waitForExit":true,"waitTimeoutMs":1500});
            if with_epf {
                args["execute"] = json!("tools/Report.epf");
            }
            let prepared = prepared(root.path(), args, false);
            let key = if with_epf {
                "external_epf_wait"
            } else {
                "client_wait"
            };
            let other = if with_epf {
                "client_wait"
            } else {
                "external_epf_wait"
            };
            let mut valid = launched_envelope("thin", 77, None);
            valid["data"][key] = json!({"pid":77,"exit_code":0,"timed_out":false});
            if with_epf {
                valid["data"][key]["execute_path"] = json!(runner_payload_path(
                    &prepared.arguments.execute.as_ref().unwrap().1
                ));
            }
            assert!(ValidatedLaunchReceipt::parse(
                &prepared,
                &valid["data"],
                RunnerOutcome::Completed
            )
            .is_ok());
            for defect in ["both", "wrong", "path", "pid", "terminal"] {
                let mut invalid = valid.clone();
                match defect {
                    "both" => invalid["data"][other] = invalid["data"][key].clone(),
                    "wrong" => {
                        invalid["data"][other] = invalid["data"][key].clone();
                        invalid["data"].as_object_mut().unwrap().remove(key);
                    }
                    "path" => invalid["data"][key]["execute_path"] = Value::Null,
                    "pid" => invalid["data"][key]["pid"] = json!(78),
                    "terminal" => invalid["data"][key]["timed_out"] = json!(true),
                    _ => unreachable!(),
                }
                assert!(
                    ValidatedLaunchReceipt::parse(
                        &prepared,
                        &invalid["data"],
                        RunnerOutcome::Completed
                    )
                    .is_err(),
                    "{defect}: {invalid}"
                );
            }
        }
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn application_parameter_allows_a_bounded_wait_without_execute() {
        let root = workspace();
        for value in ["", "Обновить базу \"точно\"", "--execute=ignored"] {
            let result = parse_launch_arguments(
                json!({"clientMode": "thin", "applicationParameter": value,
                    "waitForExit": true, "waitTimeoutMs": 1500})
                .as_object()
                .unwrap(),
                &context(root.path()),
            )
            .unwrap();
            assert!(result.execute.is_none());
            assert_eq!(result.wait_timeout_ms, Some(1500));
        }
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn arguments_are_closed_and_each_refusal_names_the_fix() {
        let root = workspace();
        let context = context(root.path());
        for (args, expected) in [
            (json!({}), "clientMode must be one of"),
            (json!({"clientMode": "web"}), "clientMode must be one of"),
            (
                json!({"clientMode": "thin", "mcpPort": 1}),
                "does not accept `mcpPort`",
            ),
            (
                json!({"clientMode": "designer", "execute": "tools/Report.epf"}),
                "designer runs no external processor",
            ),
            (
                json!({"clientMode": "thin", "execute": root.path().join("tools/Report.epf").to_string_lossy()}),
                "must be workspace-relative",
            ),
            (
                json!({"clientMode": "thin", "execute": "../Report.epf"}),
                "parent traversal",
            ),
            (
                json!({"clientMode": "thin", "execute": "tools/Report.txt"}),
                ".epf or .erf",
            ),
            (
                json!({"clientMode": "thin", "execute": "tools/Missing.epf"}),
                "does not exist",
            ),
            (
                json!({"clientMode": "thin", "waitForExit": true}),
                "requires waitTimeoutMs",
            ),
            (
                json!({"clientMode": "thin", "waitTimeoutMs": 500}),
                "requires waitForExit",
            ),
            (
                json!({"clientMode": "thin", "waitForExit": true, "waitTimeoutMs": 500}),
                "needs execute",
            ),
            (
                json!({"clientMode": "thin", "execute": "tools/Report.epf", "waitForExit": true, "waitTimeoutMs": 0}),
                "from 1 to",
            ),
        ] {
            let result = parse_launch_arguments(args.as_object().unwrap(), &context)
                .err()
                .unwrap_or_else(|| panic!("{args} must be refused"));
            assert_eq!(result.diagnostics[0]["code"], "bad_value", "{args}");
            assert_eq!(result.diagnostics[0]["outcome"], "fixCall", "{args}");
            assert!(
                result.diagnostics[0]["message"]
                    .as_str()
                    .unwrap()
                    .contains(expected),
                "{args}: {result:?}"
            );
        }
        let accepted = parse_launch_arguments(
            json!({"clientMode": "thin", "execute": "tools/Report.epf", "waitForExit": true, "waitTimeoutMs": 1500})
                .as_object()
                .unwrap(),
            &context,
        )
        .unwrap();
        assert_eq!(accepted.mode, ClientMode::Thin);
        assert_eq!(accepted.wait_timeout_ms, Some(1500));
        assert_eq!(
            accepted
                .execute
                .as_ref()
                .map(|(relative, _)| relative.clone()),
            Some(PathBuf::from("tools/Report.epf"))
        );
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn preview_names_the_platform_without_dispatching_or_exposing_the_command() {
        let root = workspace();
        let prepared = prepared(
            root.path(),
            json!({"clientMode": "thin", "execute": "tools/Report.epf"}),
            true,
        );
        let execute = root.path().join("tools/Report.epf");
        let runner = SequenceRunner::new(vec![process(
            preview_envelope("thin", Some(&execute.display().to_string())),
            true,
        )]);

        let result = execute_with_resolved_runner(
            &prepared,
            &runner,
            CancellationToken::new(),
            &tool(root.path()),
        );

        assert!(result.ok, "{result:?}");
        assert!(
            result.rev.is_none(),
            "a terminal operation has no revision to fence"
        );
        let data = result.data.as_ref().unwrap();
        assert_eq!(data["dryRun"], true);
        assert_eq!(data["mode"], "thin");
        assert_eq!(data["execute"], "tools/Report.epf");
        assert_eq!(data["providerDispatched"], false);
        assert_eq!(data["platform"]["version"], "8.3.27.2074");
        assert_eq!(data["platform"]["source"], "default-root");
        assert_eq!(result.next[0]["args"]["dryRun"], false);
        assert_eq!(result.next[0]["args"]["args"]["clientMode"], "thin");
        assert!(result.next[0]["args"].get("ifRev").is_none());
        let call = &runner.calls.lock().unwrap()[0];
        assert!(call.args.iter().any(|argument| argument == "--dry-run"));
        assert!(call.args.iter().any(|argument| argument == "launch"));
        assert!(!call
            .args
            .iter()
            .any(|argument| argument == "--wait-for-exit"));
        let encoded = serde_json::to_string(&result).unwrap();
        for leaked in ["1cv8", "/IBConnectionString", "File=", "--config", "/opt/"] {
            assert!(!encoded.contains(leaked), "{leaked} leaked: {encoded}");
        }
        assert!(!encoded.contains(&root.path().display().to_string()));
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn launch_reports_the_session_the_provider_attests() {
        let root = workspace();
        let prepared = prepared(root.path(), json!({"clientMode": "designer"}), false);
        let runner = SequenceRunner::new(vec![process(
            launched_envelope("designer", 4242, None),
            true,
        )]);

        let result = execute_with_resolved_runner(
            &prepared,
            &runner,
            CancellationToken::new(),
            &tool(root.path()),
        );

        assert!(result.ok, "{result:?}");
        let data = result.data.as_ref().unwrap();
        assert_eq!(data["pid"], 4242);
        assert_eq!(data["providerDispatched"], true);
        assert!(data["wait"].is_null());
        assert_eq!(result.changed[0]["clientSession"], true);
        assert_eq!(result.changed[0]["pid"], 4242);
        assert!(result.artifacts.is_empty());
        let call = &runner.calls.lock().unwrap()[0];
        assert!(!call.args.iter().any(|argument| argument == "--dry-run"));
        assert_eq!(call.env, vec![(CLIENT_OWNER_ENV.into(), "unica".into())]);
        assert_eq!(
            runner.released.load(std::sync::atomic::Ordering::Acquire),
            1
        );
        assert_eq!(
            runner.discarded.load(std::sync::atomic::Ordering::Acquire),
            0
        );
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn unverified_launch_receipts_discard_owned_processes() {
        let root = workspace();
        let prepared = prepared(root.path(), json!({"clientMode": "thin"}), false);
        let valid = launched_envelope("thin", 4242, None);
        let mutations = [
            ("/ok", json!(false)),
            ("/data/ok", json!(false)),
            ("/data/mode", json!("designer")),
            ("/data/provider_dispatched", json!(false)),
            ("/data/pid", json!(0)),
            ("/data/pid", json!(-1)),
            ("/data/pid", json!(u64::from(u32::MAX) + 1)),
            ("/data/platform_resolution/source", json!("unknown")),
        ];
        for (pointer, value) in mutations {
            let mut envelope = valid.clone();
            *envelope.pointer_mut(pointer).unwrap() = value;
            let runner = SequenceRunner::new(vec![process(envelope, true)]);
            let token = CancellationToken::new();
            let result =
                execute_with_resolved_runner(&prepared, &runner, token.clone(), &tool(root.path()));
            assert!(!result.ok, "{pointer}: {result:?}");
            assert!(!token.protected_process_started());
            assert_eq!(
                runner.released.load(std::sync::atomic::Ordering::Acquire),
                0,
                "{pointer}"
            );
            assert_eq!(
                runner.discarded.load(std::sync::atomic::Ordering::Acquire),
                1,
                "{pointer}"
            );
        }
        for (case, mut output) in [
            process(valid.clone(), false),
            process(valid.clone(), true),
            process(valid.clone(), true),
            process(valid.clone(), true),
        ]
        .into_iter()
        .enumerate()
        {
            match case {
                0 => {}
                1 => output.stdout_truncated = true,
                2 => output.stdout_had_invalid_utf8 = true,
                _ => output.stdout = "{incomplete".into(),
            }
            let runner = SequenceRunner::new(vec![output]);
            let result = execute_with_resolved_runner(
                &prepared,
                &runner,
                CancellationToken::new(),
                &tool(root.path()),
            );
            assert!(!result.ok);
            assert_eq!(
                runner.released.load(std::sync::atomic::Ordering::Acquire),
                0
            );
            assert_eq!(
                runner.discarded.load(std::sync::atomic::Ordering::Acquire),
                1
            );
        }
        let mut envelope = valid;
        envelope["data"]["external_epf_wait"] =
            json!({"pid": 4242, "timed_out": false, "exit_code": 0});
        let runner = SequenceRunner::new(vec![process(envelope, true)]);
        let result = execute_with_resolved_runner(
            &prepared,
            &runner,
            CancellationToken::new(),
            &tool(root.path()),
        );
        assert!(!result.ok);
        assert_eq!(
            runner.discarded.load(std::sync::atomic::Ordering::Acquire),
            1
        );
    }

    #[test]
    fn owned_launch_failure_is_not_an_absent_provider_and_has_no_fallback() {
        struct UnsupportedRunner;
        impl ProcessRunner for UnsupportedRunner {
            fn run(&self, _command: &ProcessCommand) -> Result<ProcessOutput, String> {
                panic!("owned launch must never fall back to unmanaged run")
            }
        }
        let root = workspace();
        let prepared = prepared(root.path(), json!({"clientMode": "thin"}), false);
        let result = execute_with_resolved_runner(
            &prepared,
            &UnsupportedRunner,
            CancellationToken::new(),
            &tool(root.path()),
        );
        assert!(!result.ok);
        assert_eq!(result.diagnostics[0]["code"], "provider_failed");
        assert!(result.diagnostics[0].get("detailCode").is_none());
        assert!(!serde_json::to_string(&result)
            .unwrap()
            .contains(&root.path().display().to_string()));
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn cancellation_before_verified_handoff_discards_the_client() {
        let root = workspace();
        let prepared = prepared(root.path(), json!({"clientMode": "thin"}), false);
        let mut runner =
            SequenceRunner::new(vec![process(launched_envelope("thin", 4242, None), true)]);
        runner.cancel_after_output = true;
        let token = CancellationToken::new();
        let result =
            execute_with_resolved_runner(&prepared, &runner, token.clone(), &tool(root.path()));
        assert!(!result.ok);
        assert_eq!(result.diagnostics[0]["code"], "cancelled");
        assert!(!token.protected_process_started());
        assert_eq!(
            runner.released.load(std::sync::atomic::Ordering::Acquire),
            0
        );
        assert_eq!(
            runner.discarded.load(std::sync::atomic::Ordering::Acquire),
            1
        );
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn waited_launch_reports_the_exit_code_and_the_timeout() {
        let root = workspace();
        let prepared = prepared(
            root.path(),
            json!({"clientMode": "thin", "execute": "tools/Report.epf", "waitForExit": true, "waitTimeoutMs": 1500}),
            false,
        );
        let execute_path = runner_payload_path(&prepared.arguments.execute.as_ref().unwrap().1);
        let mut timeout = launched_envelope(
            "thin",
            78,
            Some(json!({
                "pid": 78,
                "execute_path": execute_path,
                "exit_code": null,
                "timed_out": true,
                "output_path": "/private/out.log",
                "stderr_path": "/private/err.log"
            })),
        );
        timeout["ok"] = json!(false);
        timeout["data"]["ok"] = json!(false);
        timeout["error"] = json!({"code": "runtime_failure", "kind": "runtime", "message": "/private/provider-output"});
        let mut timeout = process(timeout, false);
        timeout.status = "exit status: 3".into();
        let runner = SequenceRunner::new(vec![
            process(
                launched_envelope(
                    "thin",
                    77,
                    Some(json!({
                        "pid": 77,
                        "execute_path": execute_path,
                        "exit_code": 3,
                        "timed_out": false,
                        "output_path": "/w/build/logs/out.log",
                        "stderr_path": "/w/build/logs/err.log"
                    })),
                ),
                true,
            ),
            process(
                launched_envelope(
                    "thin",
                    79,
                    Some(json!({
                        "pid": 79,
                        "execute_path": execute_path,
                        "exit_code": -1,
                        "timed_out": false
                    })),
                ),
                true,
            ),
            timeout,
        ]);

        let exited = execute_with_resolved_runner(
            &prepared,
            &runner,
            CancellationToken::new(),
            &tool(root.path()),
        );
        assert!(exited.ok, "{exited:?}");
        assert_eq!(exited.data.as_ref().unwrap()["wait"]["exitCode"], 3);
        assert_eq!(exited.data.as_ref().unwrap()["wait"]["timedOut"], false);
        assert!(exited.summary.contains("exited with code 3"));
        let encoded = serde_json::to_string(&exited).unwrap();
        assert!(
            !encoded.contains("build/logs"),
            "log paths leaked: {encoded}"
        );
        let joined = runner.calls.lock().unwrap()[0].args.join(" ");
        assert!(
            joined.contains("--wait-for-exit --wait-timeout-ms 1500"),
            "{joined}"
        );

        let signalled = execute_with_resolved_runner(
            &prepared,
            &runner,
            CancellationToken::new(),
            &tool(root.path()),
        );
        assert!(signalled.ok, "{signalled:?}");
        let data = signalled.data.as_ref().unwrap();
        assert_eq!(data["pid"], 79);
        assert_eq!(data["providerDispatched"], true);
        assert_eq!(data["wait"], json!({"exitCode": -1, "timedOut": false}));

        let timed_out = execute_with_resolved_runner(
            &prepared,
            &runner,
            CancellationToken::new(),
            &tool(root.path()),
        );
        assert!(!timed_out.ok, "{timed_out:?}");
        assert_eq!(timed_out.diagnostics[0]["code"], "provider_failed");
        assert_eq!(timed_out.diagnostics[0]["outcome"], "deadEnd");
        let data = timed_out.data.as_ref().unwrap();
        assert_eq!(data["pid"], 78);
        assert_eq!(data["providerDispatched"], true);
        assert_eq!(data["wait"], json!({"timedOut": true, "exitCode": null}));
        assert!(timed_out.changed.is_empty());
        assert!(timed_out.next.is_empty());
        assert!(!serde_json::to_string(&timed_out)
            .unwrap()
            .contains("/private/"));
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn waiting_requires_a_thin_epf_but_nonwait_launch_modes_stay_available() {
        let root = workspace();
        fs::write(root.path().join("tools/Report.erf"), b"erf").unwrap();
        let context = context(root.path());
        for (mode, execute) in [
            ("thick", "tools/Report.epf"),
            ("ordinary", "tools/Report.epf"),
            ("thin", "tools/Report.erf"),
        ] {
            let mut args = json!({"clientMode": mode, "execute": execute});
            assert!(parse_launch_arguments(args.as_object().unwrap(), &context).is_ok());
            args["waitForExit"] = json!(true);
            args["waitTimeoutMs"] = json!(1500);
            let rejected = parse_launch_arguments(args.as_object().unwrap(), &context)
                .expect_err("unsupported wait must fail before any runner dispatch or preview");
            assert_eq!(rejected.diagnostics[0]["code"], "bad_value");
            assert!(rejected.changed.is_empty());
        }
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn waited_receipts_reject_inconsistent_identity_and_terminal_evidence() {
        let root = workspace();
        let prepared = prepared(
            root.path(),
            json!({
                "clientMode": "thin", "execute": "tools/Report.epf",
                "waitForExit": true, "waitTimeoutMs": 1500
            }),
            false,
        );
        for timed_out in [false, true] {
            let mut valid = launched_envelope(
                "thin",
                77,
                Some(json!({
                    "pid": 77,
                    "execute_path": runner_payload_path(&prepared.arguments.execute.as_ref().unwrap().1),
                    "timed_out": timed_out,
                    "exit_code": if timed_out { Value::Null } else { json!(7) }
                })),
            );
            if timed_out {
                valid["ok"] = json!(false);
                valid["data"]["ok"] = json!(false);
                valid["error"] =
                    json!({"code":"runtime_failure", "kind":"runtime", "message":"private"});
            }
            for (pointer, value) in [
                ("/data/pid", json!(0)),
                ("/data/pid", json!(u64::from(u32::MAX) + 1)),
                ("/data/external_epf_wait/pid", json!(78)),
                (
                    "/data/external_epf_wait/execute_path",
                    json!("/private/another.epf"),
                ),
                ("/data/external_epf_wait/timed_out", json!("true")),
                ("/data/external_epf_wait/timed_out", json!(!timed_out)),
                ("/data/external_epf_wait/exit_code", json!("7")),
                (
                    "/data/external_epf_wait/exit_code",
                    json!(i64::from(i32::MAX) + 1),
                ),
                (
                    "/data/external_epf_wait/exit_code",
                    if timed_out { json!(0) } else { Value::Null },
                ),
                ("/data/ok", json!(timed_out)),
            ] {
                let mut envelope = valid.clone();
                *envelope.pointer_mut(pointer).unwrap() = value;
                let mut output = process(envelope, !timed_out);
                if timed_out {
                    output.status = "exit status: 3".into();
                }
                let runner = SequenceRunner::new(vec![output]);
                let result = execute_with_resolved_runner(
                    &prepared,
                    &runner,
                    CancellationToken::new(),
                    &tool(root.path()),
                );
                assert!(!result.ok, "timeout={timed_out} {pointer}: {result:?}");
                assert_eq!(
                    result.diagnostics[0]["code"], "invalid_result",
                    "{pointer}: {result:?}"
                );
                assert!(result.data.is_none());
                assert!(result.changed.is_empty());
                assert!(!serde_json::to_string(&result)
                    .unwrap()
                    .contains("/private/"));
            }
            let mut missing_exit = valid;
            missing_exit["data"]["external_epf_wait"]
                .as_object_mut()
                .unwrap()
                .remove("exit_code");
            let mut output = process(missing_exit, !timed_out);
            if timed_out {
                output.status = "exit status: 3".into();
            }
            let runner = SequenceRunner::new(vec![output]);
            let result = execute_with_resolved_runner(
                &prepared,
                &runner,
                CancellationToken::new(),
                &tool(root.path()),
            );
            assert_eq!(result.diagnostics[0]["code"], "invalid_result");
        }
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn platform_receipts_keep_only_a_typed_version_or_explicit_unknown() {
        let root = workspace();
        for dry_run in [false, true] {
            let prepared = prepared(root.path(), json!({"clientMode":"thin"}), dry_run);
            for (version, accepted) in [
                (Some(json!("8.3.27.2074")), true),
                (Some(Value::Null), true),
                (None, false),
                (Some(json!("/private/platform/8.3.27.2074")), false),
                (Some(json!("8.3.27")), false),
                (Some(json!("8.3.27.4294967296")), false),
                (Some(json!(123)), false),
                (Some(json!({"path":"/private/platform"})), false),
            ] {
                let mut envelope = if dry_run {
                    preview_envelope("thin", None)
                } else {
                    launched_envelope("thin", 77, None)
                };
                match version {
                    Some(value) => envelope["data"]["platform_resolution"]["version"] = value,
                    None => {
                        envelope["data"]["platform_resolution"]
                            .as_object_mut()
                            .unwrap()
                            .remove("version");
                    }
                }
                let runner = SequenceRunner::new(vec![process(envelope, true)]);
                let result = execute_with_resolved_runner(
                    &prepared,
                    &runner,
                    CancellationToken::new(),
                    &tool(root.path()),
                );
                assert_eq!(result.ok, accepted, "preview={dry_run}: {result:?}");
                if !accepted {
                    assert_eq!(result.diagnostics[0]["code"], "invalid_result");
                    assert!(result.changed.is_empty());
                }
                assert!(!serde_json::to_string(&result)
                    .unwrap()
                    .contains("/private/"));
                if !dry_run {
                    assert_eq!(
                        runner.released.load(std::sync::atomic::Ordering::Acquire),
                        usize::from(accepted)
                    );
                }
            }
        }
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn a_preview_that_dispatched_a_client_is_refused_as_a_broken_contract() {
        let root = workspace();
        let prepared = prepared(root.path(), json!({"clientMode": "thin"}), true);
        let mut envelope = preview_envelope("thin", None);
        envelope["data"]["provider_dispatched"] = json!(true);
        envelope["data"]["pid"] = json!(9);
        let runner = SequenceRunner::new(vec![process(envelope, true)]);

        let result = execute_with_resolved_runner(
            &prepared,
            &runner,
            CancellationToken::new(),
            &tool(root.path()),
        );

        assert!(!result.ok);
        assert_eq!(result.diagnostics[0]["code"], "invalid_result");
    }

    #[test]
    fn runner_refusals_keep_their_outcome_and_a_missing_platform_asks_for_a_human() {
        let root = workspace();
        let prepared = prepared(root.path(), json!({"clientMode": "thin"}), false);
        let runner = SequenceRunner::new(vec![process(
            json!({
                "ok": false,
                "command": "launch",
                "duration_ms": 0,
                "data": {"message": "platform 8.3.27.2074 is not installed"},
                "warnings": [],
                "steps": [],
                "error": {
                    "code": "environment_unavailable",
                    "kind": "environment",
                    "message": "platform 8.3.27.2074 is not installed; V8_RUNNER_CLIENT_OWNER=unica /private/config File=/private/ib"
                }
            }),
            false,
        )]);

        let result = execute_with_resolved_runner(
            &prepared,
            &runner,
            CancellationToken::new(),
            &tool(root.path()),
        );

        assert!(!result.ok);
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0]["code"], "provider_unavailable");
        // The runner said the platform is absent: the refusal names that as
        // its detail, so the agent sees the reason, not just the outcome.
        assert_eq!(result.diagnostics[0]["detailCode"], "provider_absent");
        assert_eq!(result.diagnostics[0]["outcome"], "needsHuman");
        let public = serde_json::to_string(&result).unwrap();
        for private in [
            "V8_RUNNER_CLIENT_OWNER",
            "/private/config",
            "File=/private/ib",
        ] {
            assert!(!public.contains(private), "{public}");
        }
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn timeout_words_without_a_wait_receipt_remain_an_ordinary_runner_failure() {
        let root = workspace();
        let prepared = prepared(
            root.path(),
            json!({
                "clientMode": "thin", "execute": "tools/Report.epf",
                "waitForExit": true, "waitTimeoutMs": 1500
            }),
            false,
        );
        let mut output = process(
            json!({
                "ok": false,
                "command": "launch",
                "data": {"message": "wait timed out for /private/client.epf"},
                "error": {"code": "runtime_failure", "kind": "runtime", "message": "wait timed out for /private/client.epf"}
            }),
            false,
        );
        output.status = "exit status: 3".into();
        let runner = SequenceRunner::new(vec![output]);
        let result = execute_with_resolved_runner(
            &prepared,
            &runner,
            CancellationToken::new(),
            &tool(root.path()),
        );
        assert!(!result.ok);
        assert_eq!(result.diagnostics[0]["code"], "provider_failed");
        assert!(
            result.data.is_none(),
            "prose must not invent a timed-out client receipt"
        );
        assert!(result.changed.is_empty());
        assert!(result.next.is_empty());
        assert!(!serde_json::to_string(&result)
            .unwrap()
            .contains("/private/"));
    }

    #[test]
    fn a_missing_project_file_is_named_before_the_runner_is_called() {
        let root = tempfile::tempdir().unwrap();
        let prepared = prepared(root.path(), json!({"clientMode": "thin"}), true);
        let runner = SequenceRunner::new(Vec::new());

        let result = execute_with_resolved_runner(
            &prepared,
            &runner,
            CancellationToken::new(),
            &tool(root.path()),
        );

        assert!(!result.ok);
        assert_eq!(result.diagnostics[0]["code"], "invalid_state");
        assert_eq!(result.next[0]["tool"], "unica.view");
        assert!(runner.calls.lock().unwrap().is_empty());
    }
}
