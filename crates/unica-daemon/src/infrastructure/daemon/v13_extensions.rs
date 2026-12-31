#![allow(clippy::result_large_err)]
//! Installed extensions belong to the infobase, not to the source-set tree.
//! Even inventory starts a platform session, so every operation is previewApply.

use super::infobase::INFOBASE_NAME;
use super::protocol::InvocationRequest;
use super::v13_infobase_exports::{
    digest_optional_workspace_file, digest_required_workspace_file, missing_runner_rejection,
    resolve_bundled_runner, runner_envelope_refusal, runner_rejection, runner_start_rejection,
    valid_1c_identifier, validate_provider_receipt, CONFIG_NAME, LOCAL_CONFIG_NAME,
    RUNNER_OUTPUT_LIMIT,
};
use crate::infrastructure::workspace::discover_workspace;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use unica_artifact_delivery::engine::BundledTool;
use unica_execution::invocation_store::ToolIdentity;
use unica_execution_contract::invocation::{DomainResult, HumanChoice, SafeIdentityHash};
use unica_process::runner::{ProcessCommand, ProcessRunner};
use unica_redaction::redactor;
use unica_refusal::RefusalCode;
use unica_source_contract::workspace::WorkspaceContext;
use unica_work_control::cancellation::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    List,
    Delete,
    Activate,
    Create,
}

const IBCMD_DBMS_REQUIRED: &str = "server-based IBCMD connection requires infobase.dbms";

fn published_runner_error(operation: Operation, code: &str, message: &str) -> String {
    // This exact v8-runner diagnostic is a known, credential-free constant.
    // General runner prose still goes through the fail-closed secret redactor.
    if operation == Operation::List && code == "invalid_argument" && message == IBCMD_DBMS_REQUIRED
    {
        message.to_owned()
    } else {
        redactor(message)
    }
}

impl Operation {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "extensions.list" => Some(Self::List),
            "extensions.create" => Some(Self::Create),
            "push" => Some(Self::Delete),
            "extensions.set" => Some(Self::Activate),
            _ => None,
        }
    }
    const fn name(self) -> &'static str {
        match self {
            Self::List => "extensions.list",
            Self::Create => "extensions.create",
            Self::Delete => "push",
            Self::Activate => "extensions.set",
        }
    }
    const fn command(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Create => "create",
            Self::Delete => "delete",
            Self::Activate => "activate",
        }
    }
    const fn reads(self) -> bool {
        matches!(self, Self::List)
    }
}

#[derive(Debug, Clone)]
pub(super) struct PreparedExtensions {
    operation: Operation,
    args: Map<String, Value>,
    dry_run: bool,
    context: WorkspaceContext,
    /// The call as made: a question about the busy infobase repeats it.
    call: Map<String, Value>,
}
pub(super) enum Preparation {
    NotApplicable,
    Rejected(Box<DomainResult>),
    Ready(Arc<PreparedExtensions>),
}
pub(super) fn prepare(request: &InvocationRequest) -> Preparation {
    if request.tool() != ToolIdentity::Run {
        return Preparation::NotApplicable;
    }
    let Some(operation) = request
        .arguments()
        .get("op")
        .and_then(Value::as_str)
        .and_then(Operation::parse)
    else {
        return Preparation::NotApplicable;
    };
    if operation == Operation::Create
        && !crate::application::v13::tool_catalog::PINNED_RUNNER.extension_create_from_sources
    {
        return Preparation::Rejected(Box::new(rejection(
            operation,
            RefusalCode::UnsupportedOperation,
            "extension creation by source set is unavailable with the bundled runner",
        )));
    }
    if operation == Operation::Delete
        && request
            .arguments()
            .get("args")
            .and_then(|v| v.get("delete"))
            .is_none()
    {
        return Preparation::NotApplicable;
    }
    match PreparedExtensions::parse(request, operation) {
        Ok(prepared) => Preparation::Ready(Arc::new(prepared)),
        Err(result) => Preparation::Rejected(Box::new(result)),
    }
}
impl PreparedExtensions {
    fn parse(request: &InvocationRequest, operation: Operation) -> Result<Self, DomainResult> {
        let reject = |message: &str| rejection(operation, RefusalCode::BadValue, message);
        let args = request
            .arguments()
            .get("args")
            .and_then(Value::as_object)
            .ok_or_else(|| reject("run args must be an object"))?;
        validate_arguments(operation, args).map_err(reject)?;
        let dry_run = request
            .arguments()
            .get("dryRun")
            .and_then(Value::as_bool)
            .ok_or_else(|| {
                reject("extension operations require explicit dryRun: true, or false to execute")
            })?;
        let context =
            discover_workspace(Some(PathBuf::from(request.workspace_hint()))).map_err(|error| {
                rejection(
                    operation,
                    RefusalCode::InvalidState,
                    format!("workspace discovery failed: {error}"),
                )
            })?;
        // Удаление расширения стирает его данные в базе и исполняется только с
        // согласия человека. Вопрос задаётся до допуска: вызов, ушедший в
        // фоновую задачу, спросить уже не может. Превью не спрашивает.
        if operation == Operation::Delete && !dry_run {
            let extension = args["delete"].as_str().unwrap_or_default();
            if !HumanChoice::is_confirmed(
                &extension_delete_question(extension),
                "unica.run",
                request.arguments(),
            ) {
                return Err(extension_delete_unconfirmed(extension, request.arguments()));
            }
        }
        Ok(Self {
            operation,
            args: args.clone(),
            dry_run,
            context,
            call: request.arguments().clone(),
        })
    }
    pub(super) fn source_write_root(&self) -> Option<&Path> {
        (self.operation == Operation::Create && !self.dry_run)
            .then_some(&self.context.workspace_root)
    }
    pub(super) fn workspace_identity_hash(&self) -> SafeIdentityHash {
        let mut hasher = Sha256::new();
        hasher.update(b"unica-v13-extension-workspace-v1\0");
        hasher.update(self.context.workspace_root.as_os_str().as_encoded_bytes());
        SafeIdentityHash::from_sha256(hasher.finalize().into())
    }
    pub(super) fn execute(&self, cancellation: CancellationToken) -> DomainResult {
        let result = super::runner::with_bundled_runner(
            &self.context.workspace_root,
            &self.context.cwd,
            self.operation.name(),
            cancellation,
            |runner, cancellation| match resolve_bundled_runner(&self.context.cwd) {
                Ok(resolved) => {
                    self.execute_with(runner, &resolved.tool, &resolved.version, cancellation)
                }
                Err(message) => {
                    missing_runner_rejection(Some(self.operation.name().into()), message)
                }
            },
        );
        super::v13_infobase_sessions::bind_to_call(result, &self.call)
    }

    fn fail(&self, code: RefusalCode, message: impl Into<String>) -> DomainResult {
        rejection(self.operation, code, message)
    }
    fn inputs(&self) -> Result<Value, DomainResult> {
        let root = &self.context.workspace_root;
        let config = digest_required_workspace_file(root, Path::new(CONFIG_NAME))
            .map_err(|e| self.fail(RefusalCode::InvalidState, e))?;
        let local = digest_optional_workspace_file(root, Path::new(LOCAL_CONFIG_NAME))
            .map_err(|e| self.fail(RefusalCode::InvalidState, e))?;
        let mut inputs = json!({"config":config, "localConfig":local});
        if self.operation == Operation::Create {
            let yaml = super::v13_workspace_bootstrap::read_yaml_config(root, CONFIG_NAME)
                .map_err(|e| self.fail(RefusalCode::InvalidState, e))?
                .unwrap_or_default();
            let name = self.args["sourceSet"]
                .as_str()
                .expect("validated source set");
            let mut declared = yaml["source-set"]
                .as_sequence()
                .into_iter()
                .flatten()
                .filter(|entry| entry["name"].as_str() == Some(name));
            let Some(set) = declared.next().filter(|set| {
                set["type"].as_str() == Some("EXTENSION") && declared.next().is_none()
            }) else {
                return Err(self.fail(
                    RefusalCode::BadValue,
                    "extensions.create requires one declared extension source set",
                ));
            };
            let path = set["path"].as_str().ok_or_else(|| {
                self.fail(RefusalCode::InvalidState, "missing extension source path")
            })?;
            let descriptor = super::v13_infobase_exports::closed_workspace_relative_path(path)
                .map_err(|e| self.fail(RefusalCode::InvalidState, e))?
                .join("Configuration.xml");
            let digest = digest_required_workspace_file(root, &descriptor)
                .map_err(|e| self.fail(RefusalCode::InvalidState, e))?;
            inputs["descriptor"] = json!({"path":descriptor,"sha256":digest});
        }
        Ok(inputs)
    }
    /// Display declarations from structured config, never parse the runner's prose.
    /// Relative connection paths retain their declared form and name their base.
    fn target_description(&self) -> Result<Value, DomainResult> {
        let mut connection = Value::Null;
        let mut account = Value::Null;
        let mut gate = Value::Null;
        let mut connection_from = CONFIG_NAME;
        for name in [CONFIG_NAME, LOCAL_CONFIG_NAME] {
            let config = super::v13_workspace_bootstrap::read_yaml_config(
                &self.context.workspace_root,
                name,
            )
            .map_err(|error| self.fail(RefusalCode::InvalidState, error))?;
            let Some(config) = config else { continue };
            let Some(infobase) = config
                .get("infobases")
                .and_then(|v| v.get("origin"))
                .or_else(|| config.get("infobase"))
                .and_then(serde_yaml::Value::as_mapping)
            else {
                continue;
            };
            if let Some(value) = infobase.get(serde_yaml::Value::from("connection")) {
                connection_from = name;
                connection = value
                    .as_str()
                    .map(|text| {
                        // Raw CLI connection syntax may carry /P credentials. It is not
                        // echoed; the configuration reference remains explicit.
                        if text.trim_start().starts_with(['/', '-']) {
                            json!("[raw connection arguments withheld]")
                        } else {
                            json!(redactor(text))
                        }
                    })
                    .unwrap_or(Value::Null);
            }
            if let Some(value) = infobase.get(serde_yaml::Value::from("user")) {
                account = value
                    .as_str()
                    .map(|v| json!(redactor(v)))
                    .unwrap_or(Value::Null);
            }
            if let Some(value) = infobase.get(serde_yaml::Value::from("standalone")) {
                if value.is_null() {
                    gate = Value::Null;
                } else if let Some(value) = value.get("gate") {
                    gate = value
                        .as_str()
                        .map(|v| json!(redactor(v)))
                        .unwrap_or(Value::Null);
                }
            }
        }
        Ok(
            json!({"declaredConnection":connection,"connectionFrom":connection_from,"relativePathsFrom":"workspace","account":account,"standaloneGate":gate}),
        )
    }

    fn extension_name(&self) -> &Value {
        &self.args[if self.operation == Operation::Delete {
            "delete"
        } else {
            "name"
        }]
    }
    fn requested(&self) -> Value {
        json!({"kind":"all"})
    }
    fn action(&self) -> &str {
        if self.operation == Operation::Activate && self.args["active"] == false {
            "deactivate"
        } else {
            self.operation.command()
        }
    }
    fn invoke(
        &self,
        runner: &dyn ProcessRunner,
        tool: &BundledTool,
        cancellation: &CancellationToken,
        preview: bool,
    ) -> Result<Value, DomainResult> {
        if cancellation.is_cancelled() {
            return Err(self.fail(
                RefusalCode::Cancelled,
                "extension operation cancelled before provider launch",
            ));
        }
        let mut args = vec![
            "--config".into(),
            self.context
                .workspace_root
                .join(CONFIG_NAME)
                .display()
                .to_string(),
            "--json-message".into(),
            "extensions".into(),
            self.operation.command().into(),
        ];
        if self.operation == Operation::Create {
            args.extend([
                "--source-set".into(),
                self.args["sourceSet"]
                    .as_str()
                    .expect("validated source set")
                    .into(),
            ]);
        } else if self.operation != Operation::List {
            args.extend([
                "--name".into(),
                self.extension_name()
                    .as_str()
                    .expect("validated name")
                    .into(),
            ]);
        }
        if let Some(active) = self.args.get("active").and_then(Value::as_bool) {
            args.extend(["--active".into(), if active { "yes" } else { "no" }.into()]);
        }
        if preview {
            args.push("--dry-run".into());
        }
        let output = runner
            .run_staged(&ProcessCommand {
                program: tool.program.clone(),
                args,
                cwd: self.context.workspace_root.clone(),
                env: Vec::new(),
                env_remove: Vec::new(),
                capture_limits: Some((RUNNER_OUTPUT_LIMIT, RUNNER_OUTPUT_LIMIT)),
                timeout: None,
                // Listing and previews remain cancellable. A dispatched
                // mutation must return its provider receipt before settling.
                cancellation: if preview || self.operation.reads() {
                    cancellation.clone()
                } else {
                    cancellation.protect_process_on_spawn()
                },
            })
            .map_err(|error| {
                runner_start_rejection(Some(self.operation.name().into()), &error, &tool.program)
            })?;
        if output.cancelled {
            return Err(self.fail(RefusalCode::Cancelled, "v8-runner was cancelled"));
        }
        if output.timed_out {
            return Err(self.fail(
                RefusalCode::DeadlineExceeded,
                "v8-runner exceeded its deadline",
            ));
        }
        if output.stdout_truncated || output.stdout_had_invalid_utf8 {
            return Err(self.fail(
                RefusalCode::InvalidResult,
                "v8-runner returned unreadable or oversized JSON",
            ));
        }
        let envelope: Value = serde_json::from_str(&output.stdout).map_err(|_| {
            self.fail(
                RefusalCode::InvalidResult,
                "v8-runner returned invalid JSON",
            )
        })?;
        if envelope["command"] != "extensions" {
            return Err(self.fail(
                RefusalCode::InvalidResult,
                "v8-runner answered for another command",
            ));
        }
        if preview && envelope["data"]["provider_dispatched"] == true {
            return Err(self.fail(
                RefusalCode::InvalidResult,
                "v8-runner dispatched the platform during preview",
            ));
        }
        if !output.status_success || envelope["ok"] != true {
            let code = envelope["error"]["code"]
                .as_str()
                .unwrap_or("provider_failed");
            return Err(runner_envelope_refusal(
                runner_rejection(
                    Some(self.operation.name().into()),
                    code,
                    envelope["error"]["layer"].as_str(),
                    envelope["error"]["message"]
                        .as_str()
                        .map(|message| published_runner_error(self.operation, code, message))
                        .unwrap_or_else(|| "v8-runner failed without a typed message".into()),
                ),
                &envelope,
            ));
        }
        Ok(envelope)
    }
    fn validate(&self, envelope: &Value, preview: bool) -> Result<Value, DomainResult> {
        let invalid = |message| self.fail(RefusalCode::InvalidResult, message);
        let data = &envelope["data"];
        if data["ok"] != true || data["provider_dispatched"] != !preview {
            return Err(invalid(
                "extension result does not prove its execution state",
            ));
        }
        let receipt = validate_provider_receipt(&data["provider"]).map_err(invalid)?;
        if self.operation.reads() {
            if data["requested"] != self.requested() {
                return Err(invalid("extension inventory answered for another subject"));
            }
            let items = data["extensions"]
                .as_array()
                .ok_or_else(|| invalid("extension inventory has no records"))?;
            if preview {
                if !items.is_empty() {
                    return Err(invalid(
                        "extension preview claims to have read the platform",
                    ));
                }
            } else {
                // resource-limit: extensions.inventory-items
                // class: format
                // unit: count
                // scope: request
                // value: 4096
                // literal: items.len() > 4096
                // count: 1
                // expr: 4096
                // resource: Число расширений в инвентаре информационной базы, полученном от раннера.
                // status: unproven
                // origin: неизвестно
                // problem: неизвестно
                // on-reach: отказ: ответ раннера «exceeds the result limit»
                if items.len() > 4096 {
                    return Err(invalid("extension inventory exceeds the result limit"));
                }
                let mut names = std::collections::BTreeSet::new();
                for item in items {
                    let name = item["name"]
                        .as_str()
                        .filter(|v| valid_inventory_name(v))
                        .ok_or_else(|| invalid("extension record has no valid name"))?;
                    if !names.insert(name) || !valid_inventory_record(item) {
                        return Err(invalid(
                            "extension inventory contains duplicate or malformed records",
                        ));
                    }
                }
            }
        } else {
            let steps = data["steps"]
                .as_array()
                .ok_or_else(|| invalid("extension change has no steps"))?;
            if steps.len() != 1
                || if self.operation == Operation::Create {
                    !steps[0]["target"]
                        .as_str()
                        .is_some_and(|v| v.len() <= 256 && valid_1c_identifier(v))
                } else {
                    steps[0]["target"] != *self.extension_name()
                }
                || steps[0]["action"] != self.action()
                || steps[0]["ok"] != true
            {
                return Err(invalid(
                    "extension change does not match its requested target and action",
                ));
            }
        }
        Ok(receipt)
    }
    fn execute_with(
        &self,
        runner: &dyn ProcessRunner,
        tool: &BundledTool,
        version: &str,
        cancellation: CancellationToken,
    ) -> DomainResult {
        match self.execute_checked(runner, tool, version, cancellation) {
            Ok(result) | Err(result) => result,
        }
    }
    fn execute_checked(
        &self,
        runner: &dyn ProcessRunner,
        tool: &BundledTool,
        _version: &str,
        cancellation: CancellationToken,
    ) -> Result<DomainResult, DomainResult> {
        if cancellation.is_cancelled() {
            return Err(self.fail(
                RefusalCode::Cancelled,
                "extension operation cancelled before preview",
            ));
        }
        let before = self.inputs()?;
        let preview = self.invoke(runner, tool, &cancellation, true)?;
        let receipt = self.validate(&preview, true)?;
        let target = self.target_description()?;
        if before != self.inputs()? {
            return Err(self.fail(
                RefusalCode::ConcurrentChange,
                "project configuration changed during preview",
            ));
        }

        let mut plan = json!({"op":self.operation.name(),"args":self.args,"target":target,"provider":receipt["selected"],"providerOrigin":receipt["origin"]["kind"],"requiresPlatform":true,"deletesExtensionData":self.operation == Operation::Delete});
        if self.operation == Operation::Create {
            plan["name"] = preview["data"]["steps"][0]["target"].clone();
            plan["action"] = json!("create");
        }
        if self.dry_run {
            let mut result =
                DomainResult::success("extension operation planned without starting the platform");
            result.data = Some(json!({"op":self.operation.name(),"dryRun":true,"plan":plan}));

            result.next.push(json!({"tool":"unica.run","args":{"op":self.operation.name(),"args":self.args,"dryRun":false},"reason":"execute with the current arguments; preview does not inspect infobase state"}));
            super::v13_infobase_exports::note_config_warnings(&mut result, &preview);
            return Ok(result);
        }
        let applied = self.invoke(runner, tool, &cancellation, false)?;
        let applied_receipt = self.validate(&applied, false)?;
        if applied_receipt != receipt {
            return Err(self.fail(
                RefusalCode::InvalidResult,
                "extension operation used a different provider than previewed",
            ));
        }
        let mut result = DomainResult::success(
            "extension operation completed; infobase facts are attested by the platform provider",
        );
        let mut data = json!({"op":self.operation.name(),"dryRun":false,"provider":receipt["selected"],"targetStateAttestedBy":"provider"});
        if self.operation.reads() {
            data["requested"] = self.requested();
            let items = applied["data"]["extensions"]
                .as_array()
                .expect("validated records");
            data["extensions"] = Value::Array(items.iter().map(public_record).collect());
            data["namePrefixAvailable"] = json!(
                !items.is_empty() && items.iter().all(|item| item["name_prefix"].is_string())
            );
        } else if self.operation == Operation::Create {
            let step = &applied["data"]["steps"][0];
            if step["target"] != plan["name"] || self.inputs().as_ref().ok() != Some(&before) {
                return Err(self.fail(RefusalCode::InvalidResult,"extension creation outcome is uncertain; read the installed inventory before any further action"));
            }
            data["sourceSet"] = self.args["sourceSet"].clone();
            data["name"] = step["target"].clone();
            data["action"] = json!("create");
            data["target"] = plan["target"].clone();
            result.changed.push(json!({"infobase":true,"extension":step["target"],"sourceSet":self.args["sourceSet"],"kind":"create"}));
            if step["message"]
                .as_str()
                .is_some_and(|v| !v.trim().is_empty())
            {
                result.warnings.push(json!({"code":"extension_creation_notice","message":"The provider returned a notice during extension creation. Verify the installed extension before pushing sources."}));
            }
        } else {
            data["name"] = self.extension_name().clone();
            data["action"] = json!(self.action());
            result.changed.push(
                json!({"infobase":true,"extension":self.extension_name(),"kind":self.action()}),
            );
        }
        result.data = Some(data);
        super::v13_infobase_exports::note_config_warnings(&mut result, &applied);

        Ok(result)
    }
}
fn validate_arguments(op: Operation, args: &Map<String, Value>) -> Result<(), &'static str> {
    let allowed: &[&str] = match op {
        Operation::List => &[],
        Operation::Create => &["sourceSet"],
        Operation::Delete => &["delete"],
        Operation::Activate => &["name", "active"],
    };
    if args.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err("unsupported argument for runner 0.14 extension operation");
    }
    if op == Operation::Create {
        return args
            .get("sourceSet")
            .and_then(Value::as_str)
            .filter(|name| super::v13_source_set_name::valid_source_set_name_spelling(name))
            .map(|_| ())
            .ok_or("extensions.create requires a valid sourceSet");
    }
    if op != Operation::List
        && !args
            .get(if op == Operation::Delete {
                "delete"
            } else {
                "name"
            })
            .and_then(Value::as_str)
            .is_some_and(|v| v.len() <= 256 && valid_1c_identifier(v))
    {
        return Err("extension name must be a bounded 1C identifier");
    }
    if op == Operation::Activate && !args.get("active").is_some_and(Value::is_boolean) {
        return Err("active must be boolean");
    }
    Ok(())
}
/// Имя установленного расширения передаётся таким, каким его вернула
/// платформа: оно не обязано быть идентификатором 1С и может содержать точку
/// (#3238). Ответ раннера отклоняется только при пустом имени, имени длиннее
/// текстового поля записи или с управляющими символами.
fn valid_inventory_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= EXTENSION_FIELD_BYTES
        && !name.chars().any(char::is_control)
}

// resource-limit: extensions.field-bytes
// class: format
// unit: bytes
// scope: record
// value: 4096
// resource: Байты одного текстового поля записи расширения (имя, синоним, префикс и др.) в ответе раннера.
// status: unproven
// origin: неизвестно
// problem: неизвестно
// on-reach: запись с длинным полем считается некорректным ответом раннера
const EXTENSION_FIELD_BYTES: usize = 4096;
fn valid_inventory_record(item: &Value) -> bool {
    // Пакетный Конфигуратор называет только имя расширения (раннер 0.17,
    // `ExtensionInventoryEntry::NameOnly`).
    if name_only_record(item) {
        return true;
    }
    [
        "active",
        "safe_mode",
        "unsafe_action_protection",
        "used_in_distributed_infobase",
    ]
    .iter()
    .all(|k| item[k].is_boolean())
        && ["purpose", "scope", "hash_sum"].iter().all(|k| {
            item[k]
                .as_str()
                .is_some_and(|v| v.len() <= EXTENSION_FIELD_BYTES)
        })
        && ["version", "security_profile_name"].iter().all(|k| {
            item[k].is_null()
                || item[k]
                    .as_str()
                    .is_some_and(|v| v.len() <= EXTENSION_FIELD_BYTES)
        })
        && item.get("name_prefix").is_some_and(|prefix| {
            prefix.is_null()
                || prefix
                    .as_str()
                    .is_some_and(|value| value.len() <= EXTENSION_FIELD_BYTES)
        })
}
/// A record of batch Designer: the name and nothing else.
fn name_only_record(item: &Value) -> bool {
    item.as_object()
        .is_some_and(|record| record.len() == 1 && record.contains_key("name"))
}

/// The runner's text fields pass through the secret redactor: a record is
/// provider prose like any other (#2124). A record of batch Designer passes as
/// the name alone: the other facts are not known.
fn public_record(item: &Value) -> Value {
    if name_only_record(item) {
        return json!({"name": item["name"]});
    }
    let text = |key: &str| match item[key].as_str() {
        Some(value) => Value::String(redactor(value)),
        None => item[key].clone(),
    };
    json!({"name":item["name"],"version":text("version"),"namePrefix":text("name_prefix"),"purpose":text("purpose"),"active":item["active"],"safeMode":item["safe_mode"],"unsafeActionProtection":item["unsafe_action_protection"],"usedInDistributedInfobase":item["used_in_distributed_infobase"],"scope":text("scope"),"hashSum":text("hash_sum"),"securityProfileName":text("security_profile_name")})
}
fn rejection(operation: Operation, code: RefusalCode, message: impl Into<String>) -> DomainResult {
    DomainResult::canonical_rejection(Some(operation.name().into()), code, message)
}

/// Код вопроса об удалении расширения: по нему клиент рисует свой экран.
const EXTENSION_DELETE_CODE: &str = "extension.delete";

/// Согласованный текст вопроса об удалении расширения.
fn extension_delete_question(extension: &str) -> String {
    format!("Удалить расширение «{extension}» из базы «{INFOBASE_NAME}»?")
}

/// Подтверждение удаления расширения этим же вызовом: надпись варианта и то,
/// что пропадёт, согласованы и закреплены тестом.
fn extension_delete_confirmation(extension: &str, call: &Map<String, Value>) -> HumanChoice {
    HumanChoice::confirmation(
        EXTENSION_DELETE_CODE,
        extension_delete_question(extension),
        "Удалить расширение",
        "данные расширения в базе пропадут",
        "unica.run",
        call,
    )
    .with_data(json!({"infobase": INFOBASE_NAME, "extension": extension}))
}

/// Отказ `cancelled` без согласия человека: база не тронута. Клиенту, который
/// умеет спрашивать, дверь задаёт вопрос; остальным исполняет вызов как прежде.
fn extension_delete_unconfirmed(extension: &str, call: &Map<String, Value>) -> DomainResult {
    let mut result = rejection(
        Operation::Delete,
        RefusalCode::Cancelled,
        "deleting an installed extension erases its data in the infobase and runs only with the person's confirmation; it was not given, and the infobase is unchanged",
    );
    result.human_choice = Some(Box::new(extension_delete_confirmation(extension, call)));
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use unica_process::runner::ProcessOutput;

    struct SequenceRunner {
        outputs: Mutex<std::collections::VecDeque<Value>>,
        calls: Mutex<Vec<ProcessCommand>>,
    }
    impl SequenceRunner {
        fn new(values: Vec<Value>) -> Self {
            Self {
                outputs: Mutex::new(values.into()),
                calls: Mutex::new(Vec::new()),
            }
        }
    }
    impl ProcessRunner for SequenceRunner {
        fn run(&self, command: &ProcessCommand) -> Result<ProcessOutput, String> {
            self.calls.lock().unwrap().push(command.clone());
            let value = self
                .outputs
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected provider call");
            Ok(ProcessOutput {
                status_success: value["ok"] == true,
                status: "fixture".into(),
                stdout: value.to_string(),
                stderr: "private stderr".into(),
                timed_out: false,
                cancelled: false,
                stdout_truncated: false,
                stderr_truncated: false,
                stdout_had_invalid_utf8: false,
                stderr_had_invalid_utf8: false,
            })
        }
    }
    fn fixture(root: &Path, op: Operation) -> PreparedExtensions {
        std::fs::write(
            root.join(CONFIG_NAME),
            "format: DESIGNER\ninfobase:\n  connection: 'File=base'\n",
        )
        .unwrap();
        let args = match op {
            Operation::List => json!({}),
            Operation::Activate => json!({"name":"Тест","active":false}),
            _ => json!({"delete":"Тест"}),
        };
        let request = InvocationRequest::new(
            ToolIdentity::Run,
            json!({"op":op.name(),"args":args,"dryRun":true}),
            root.display().to_string(),
            7_000,
        )
        .unwrap();
        PreparedExtensions::parse(&request, op).unwrap()
    }
    fn tool(root: &Path) -> BundledTool {
        BundledTool {
            program: root.join("v8-runner"),
            warnings: Vec::new(),
            missing: None,
        }
    }
    fn create_request(root: &Path) -> PreparedExtensions {
        let mut p = fixture(root, Operation::List);
        std::fs::write(root.join(CONFIG_NAME),"format: DESIGNER\ninfobase:\n  connection: 'File=base'\nsource-set:\n  - {name: demo, type: EXTENSION, path: ext}\n").unwrap();
        std::fs::create_dir(root.join("ext")).unwrap();
        std::fs::write(root.join("ext/Configuration.xml"), "<Configuration/>").unwrap();
        p.operation = Operation::Create;
        p.args = json!({"sourceSet":"demo"}).as_object().unwrap().clone();
        p
    }

    /// rule: INV.RUNTIME.EXTENSION-OPERATIONS
    #[test]
    fn create_uses_the_extension_identity_returned_for_the_source_set() {
        let root = tempfile::tempdir().unwrap();
        let mut p = create_request(root.path());
        assert!(validate_arguments(Operation::Create, &p.args).is_ok());
        // The shared spelling permits hyphens. An undeclared name still
        // must not reach the provider as a command-line option.
        let mut undeclared = p.clone();
        undeclared.args.insert("sourceSet".into(), json!("--force"));
        let unused = SequenceRunner::new(vec![]);
        let refused = undeclared.execute_with(
            &unused,
            &tool(root.path()),
            "0.20.0",
            CancellationToken::new(),
        );
        assert!(!refused.ok && unused.calls.lock().unwrap().is_empty());
        for bad in [
            json!({}),
            json!({"sourceSet":"../other"}),
            json!({"sourceSet":"demo","name":"Other"}),
        ] {
            assert!(validate_arguments(Operation::Create, bad.as_object().unwrap()).is_err());
        }
        let preview = envelope(&p, true);
        let applied = envelope(&p, false);
        let runner = SequenceRunner::new(vec![preview.clone(), preview, applied]);
        let read = p.execute_with(
            &runner,
            &tool(root.path()),
            "0.20.0",
            CancellationToken::new(),
        );
        assert!(read.ok && read.changed.is_empty(), "{read:?}");
        let data = read.data.unwrap();
        let plan = &data["plan"];
        assert_eq!(plan["args"]["sourceSet"], "demo");
        assert_eq!(plan["name"], "Тест");
        assert_eq!(plan["action"], "create");
        assert_eq!(plan["deletesExtensionData"], false);
        assert!(p.source_write_root().is_none());
        p.dry_run = false;
        assert_eq!(p.source_write_root(), Some(root.path()));
        let result = p.execute_with(
            &runner,
            &tool(root.path()),
            "0.20.0",
            CancellationToken::new(),
        );
        assert!(result.ok, "{result:?}");
        assert!(!serde_json::to_string(&result).unwrap().contains("PRIVATE"));
        let data = result.data.unwrap();
        assert_eq!(data["op"], "extensions.create");
        assert_eq!(data["sourceSet"], "demo");
        assert_eq!(data["target"], plan["target"]);
        assert_eq!(data["name"], plan["name"]);
        assert_eq!(data["action"], "create");
        assert_eq!(data["targetStateAttestedBy"], "provider");
        assert_eq!(
            result.changed,
            [json!({"infobase":true,"extension":"Тест","sourceSet":"demo","kind":"create"})]
        );
        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        for (i, call) in calls.iter().enumerate() {
            assert_eq!(
                &call.args[3..7],
                ["extensions", "create", "--source-set", "demo"]
            );
            assert_eq!(call.args.contains(&"--dry-run".to_owned()), i < 2);
        }
    }

    /// rule: INV.RUNTIME.EXTENSION-OPERATIONS
    #[test]
    fn create_never_retries_or_confirms_an_unproven_effect() {
        let root = tempfile::tempdir().unwrap();
        let mut p = create_request(root.path());
        p.dry_run = false;
        for defect in [
            "name",
            "action",
            "step",
            "provider",
            "dispatch",
            "error",
            "empty",
            "duplicate",
        ] {
            let mut a = envelope(&p, false);
            match defect {
                "name" => a["data"]["steps"][0]["target"] = json!("тест"),
                "action" => a["data"]["steps"][0]["action"] = json!("delete"),
                "step" => a["data"]["steps"][0]["ok"] = json!(false),
                "provider" => a["data"]["provider"]["selected"] = json!("agent"),
                "dispatch" => a["data"]["provider_dispatched"] = json!(false),
                "error" => a["ok"] = json!(false),
                "empty" => a["data"]["steps"] = json!([]),
                _ => {
                    let step = a["data"]["steps"][0].clone();
                    a["data"]["steps"] = json!([step, step]);
                }
            }
            let runner = SequenceRunner::new(vec![envelope(&p, true), a]);
            let result = p.execute_with(
                &runner,
                &tool(root.path()),
                "0.20.0",
                CancellationToken::new(),
            );
            assert!(
                !result.ok && result.changed.is_empty(),
                "{defect} {result:?}"
            );
            assert_eq!(runner.calls.lock().unwrap().len(), 2);
        }
        let mut preview = envelope(&p, true);
        preview["data"]["steps"][0]["target"] = json!("");
        let runner = SequenceRunner::new(vec![preview]);
        assert!(
            !p.execute_with(
                &runner,
                &tool(root.path()),
                "0.20.0",
                CancellationToken::new()
            )
            .ok
        );
        assert_eq!(runner.calls.lock().unwrap().len(), 1);
    }

    /// rule: INV.RUNTIME.EXTENSION-OPERATIONS
    #[test]
    fn create_stops_if_the_selected_descriptor_changes_during_preview() {
        struct ChangeDuringPreview(SequenceRunner);
        impl ProcessRunner for ChangeDuringPreview {
            fn run(&self, command: &ProcessCommand) -> Result<ProcessOutput, String> {
                assert!(command.args.contains(&"--dry-run".to_string()));
                std::fs::write(command.cwd.join("ext/Configuration.xml"), "changed").unwrap();
                self.0.run(command)
            }
        }
        let root = tempfile::tempdir().unwrap();
        let mut p = create_request(root.path());
        p.dry_run = false;
        let runner = ChangeDuringPreview(SequenceRunner::new(vec![envelope(&p, true)]));
        let result = p.execute_with(
            &runner,
            &tool(root.path()),
            "0.20.0",
            CancellationToken::new(),
        );
        assert!(!result.ok && result.changed.is_empty());
        assert_eq!(result.diagnostics[0]["code"], "concurrent_change");
    }

    /// rule: INV.RUNTIME.EXTENSION-OPERATIONS
    #[test]
    fn create_honors_cancellation_before_writing() {
        let root = tempfile::tempdir().unwrap();
        let mut p = create_request(root.path());
        p.dry_run = false;
        p.call = json!({"op":"extensions.create","args":p.args,"dryRun":false})
            .as_object()
            .unwrap()
            .clone();
        let cancellation = CancellationToken::new();
        cancellation.cancel();
        let runner = SequenceRunner::new(vec![]);
        let cancelled = p.execute_with(&runner, &tool(root.path()), "0.20.0", cancellation);
        assert_eq!(cancelled.diagnostics[0]["code"], "cancelled");
        assert!(runner.calls.lock().unwrap().is_empty());
    }

    fn record() -> Value {
        json!({"name":"Тест","version":null,"name_prefix":null,"purpose":"Patch","active":false,"safe_mode":true,"unsafe_action_protection":false,"used_in_distributed_infobase":false,"scope":"Infobase","hash_sum":"abc","security_profile_name":null})
    }
    fn envelope(prepared: &PreparedExtensions, preview: bool) -> Value {
        let mut data = json!({"ok":true,"provider_dispatched":!preview,"provider":{"selected":"ibcmd","origin":{"kind":"default"}}});
        if prepared.operation.reads() {
            data["requested"] = prepared.requested();
            data["extensions"] = if preview {
                json!([])
            } else {
                json!([record()])
            };
            data["plan"] = json!("PRIVATE CONNECTION AND EXECUTABLE");
        } else {
            data["steps"] = json!([{"target":"Тест","action":prepared.action(),"ok":true,"duration_ms":0,"message":"PRIVATE CONNECTION AND EXECUTABLE"}]);
        }
        json!({"ok":true,"command":"extensions","data":data})
    }
    /// rule: INV.RUNTIME.EXTENSION-OPERATIONS
    #[test]
    fn delete_preview_explicitly_names_the_extension_data_loss() {
        let root = tempfile::tempdir().unwrap();
        let prepared = fixture(root.path(), Operation::Delete);
        let result = prepared.execute_with(
            &SequenceRunner::new(vec![envelope(&prepared, true)]),
            &tool(root.path()),
            super::super::runner::VERSION,
            CancellationToken::new(),
        );
        assert!(result.ok);
        assert_eq!(result.data.unwrap()["plan"]["deletesExtensionData"], true);
    }

    /// rule: INV.RUNTIME.EXTENSION-OPERATIONS
    /// rule: INV.RUNTIME.EXTENSION-RESULT
    #[test]
    fn all_extension_operations_preview_then_apply_with_a_provider_receipt() {
        for op in [Operation::List, Operation::Delete, Operation::Activate] {
            let root = tempfile::tempdir().unwrap();
            let mut prepared = fixture(root.path(), op);
            let tool = tool(root.path());
            let preview = envelope(&prepared, true);
            let applied = envelope(&prepared, false);
            let runner = SequenceRunner::new(vec![preview.clone()]);
            let result = prepared.execute_with(
                &runner,
                &tool,
                super::super::runner::VERSION,
                CancellationToken::new(),
            );
            assert!(result.ok, "{result:?}");
            assert!(result.changed.is_empty());
            assert_eq!(runner.calls.lock().unwrap().len(), 1);
            assert!(runner.calls.lock().unwrap()[0]
                .args
                .contains(&"--dry-run".into()));
            assert!(!serde_json::to_string(&result).unwrap().contains("PRIVATE"));
            prepared.dry_run = false;

            let runner = SequenceRunner::new(vec![preview, applied]);
            let result = prepared.execute_with(
                &runner,
                &tool,
                super::super::runner::VERSION,
                CancellationToken::new(),
            );
            assert!(result.ok, "{op:?}: {result:?}");
            assert_eq!(result.changed.is_empty(), op.reads());
            let calls = runner.calls.lock().unwrap();
            assert_eq!(calls.len(), 2);
            assert!(!calls[1].args.contains(&"--dry-run".into()));
            if op == Operation::Activate {
                assert!(calls[1].args.windows(2).any(|v| v == ["--active", "no"]));
            }
            if op.reads() {
                assert_eq!(
                    result.data.as_ref().unwrap()["extensions"][0]["safeMode"],
                    true
                );
            }
            assert!(!serde_json::to_string(&result).unwrap().contains("PRIVATE"));
        }
    }
    /// rule: INV.RUNTIME.EXTENSION-OPERATIONS
    #[test]
    fn extension_execution_uses_current_arguments_config_and_runner() {
        for change in ["args", "config", "local", "version"] {
            let root = tempfile::tempdir().unwrap();
            let mut p = fixture(root.path(), Operation::Activate);
            let tool = tool(root.path());
            let preview = p.execute_with(
                &SequenceRunner::new(vec![envelope(&p, true)]),
                &tool,
                super::super::runner::VERSION,
                CancellationToken::new(),
            );
            assert!(preview.ok);
            assert!(preview.rev.is_none());
            match change {
                "args" => {
                    p.args.insert("active".into(), json!(true));
                }
                "config" => std::fs::write(
                    root.path().join(CONFIG_NAME),
                    "format: DESIGNER\ninfobase:\n  connection: 'File=other'\n",
                )
                .unwrap(),
                "local" => std::fs::write(
                    root.path().join(LOCAL_CONFIG_NAME),
                    "infobase:\n  user: another\n",
                )
                .unwrap(),
                _ => {}
            }
            p.dry_run = false;
            let runner = SequenceRunner::new(vec![envelope(&p, true), envelope(&p, false)]);
            let version = if change == "version" {
                "0.11.1"
            } else {
                super::super::runner::VERSION
            };
            let result = p.execute_with(&runner, &tool, version, CancellationToken::new());
            assert!(result.ok, "{change}: {result:?}");
            assert!(result.rev.is_none());
            let calls = runner.calls.lock().unwrap();
            assert_eq!(calls.len(), 2);
            let active = if change == "args" { "yes" } else { "no" };
            assert!(calls[1]
                .args
                .windows(2)
                .any(|pair| pair == ["--active", active]));
        }
    }
    /// rule: INV.RUNTIME.EXTENSION-RESULT
    #[test]
    fn extension_contract_rejects_wrong_subject_action_and_false_execution_claims() {
        let root = tempfile::tempdir().unwrap();
        for op in [Operation::List, Operation::Delete, Operation::Activate] {
            let p = fixture(root.path(), op);
            let mut wrong = envelope(&p, true);
            wrong["data"]["provider_dispatched"] = json!(true);
            assert!(p.validate(&wrong, true).is_err());
            let mut wrong = envelope(&p, false);
            wrong["data"]["provider_dispatched"] = json!(false);
            assert!(p.validate(&wrong, false).is_err());
            let mut wrong = envelope(&p, false);
            if op.reads() {
                wrong["data"]["requested"] = json!({"kind":"named","name":"Other"});
            } else {
                wrong["data"]["steps"][0]["action"] = json!("other");
            }
            assert!(p.validate(&wrong, false).is_err());
        }
        let p = fixture(root.path(), Operation::List);
        let mut wrong = envelope(&p, false);
        wrong["data"]["extensions"] = json!([record(), record()]);
        assert!(p.validate(&wrong, false).is_err());
        wrong = envelope(&p, false);
        wrong["data"]["extensions"][0]["active"] = json!("yes");
        assert!(p.validate(&wrong, false).is_err());
        wrong = envelope(&p, false);
        wrong["data"]["extensions"][0]
            .as_object_mut()
            .unwrap()
            .remove("name_prefix");
        assert!(p.validate(&wrong, false).is_err());
        wrong = envelope(&p, false);
        wrong["data"]["extensions"][0]["name_prefix"] = json!(42);
        assert!(p.validate(&wrong, false).is_err());
    }
    /// rule: INV.RUNTIME.EXTENSION-RESULT
    #[test]
    fn inventory_keeps_platform_names_with_dots_and_rejects_missing_names() {
        let root = tempfile::tempdir().unwrap();
        let mut prepared = fixture(root.path(), Operation::List);
        let preview = envelope(&prepared, true);
        let mut applied = envelope(&prepared, false);
        let mut plain = record();
        plain["name"] = json!("ДемоДокумент");
        let mut dotted = record();
        dotted["name"] = json!("Демо.Документ");
        applied["data"]["extensions"] = json!([plain, dotted]);
        let tool = tool(root.path());
        prepared.dry_run = false;
        let result = prepared.execute_with(
            &SequenceRunner::new(vec![preview, applied]),
            &tool,
            super::super::runner::VERSION,
            CancellationToken::new(),
        );
        assert!(result.ok, "{result:?}");
        let data = result.data.unwrap();
        let names: Vec<_> = data["extensions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["name"].clone())
            .collect();
        assert_eq!(names, [json!("ДемоДокумент"), json!("Демо.Документ")]);

        let p = fixture(root.path(), Operation::List);
        for name in [
            None,
            Some(json!("")),
            Some(json!("  ")),
            Some(json!(42)),
            Some(json!(
                "A
B"
            )),
        ] {
            let mut wrong = envelope(&p, false);
            let item = wrong["data"]["extensions"][0].as_object_mut().unwrap();
            match name {
                Some(name) => {
                    item.insert("name".into(), name);
                }
                None => {
                    item.remove("name");
                }
            }
            let refusal = p.validate(&wrong, false).unwrap_err();
            assert_eq!(
                refusal.diagnostics[0]["code"], "invalid_result",
                "{refusal:?}"
            );
        }
    }
    /// rule: INV.RUNTIME.EXTENSION-RESULT
    #[test]
    fn installed_prefix_keeps_known_value_empty_value_and_unknown_distinct() {
        for (prefix, available) in [
            (json!("A8_"), true),
            (json!(""), true),
            (Value::Null, false),
        ] {
            let root = tempfile::tempdir().unwrap();
            let mut prepared = fixture(root.path(), Operation::List);
            let preview = envelope(&prepared, true);
            let mut applied = envelope(&prepared, false);
            applied["data"]["extensions"][0]["name_prefix"] = prefix.clone();
            let tool = tool(root.path());
            prepared.dry_run = false;

            let result = prepared.execute_with(
                &SequenceRunner::new(vec![preview, applied]),
                &tool,
                super::super::runner::VERSION,
                CancellationToken::new(),
            );
            assert!(result.ok, "{result:?}");
            let data = result.data.unwrap();
            assert_eq!(data["extensions"][0]["namePrefix"], prefix);
            assert_eq!(data["namePrefixAvailable"], available);
        }
        for prefixes in [Vec::<Value>::new(), vec![json!("A8_"), Value::Null]] {
            let root = tempfile::tempdir().unwrap();
            let mut prepared = fixture(root.path(), Operation::List);
            let preview = envelope(&prepared, true);
            let mut applied = envelope(&prepared, false);
            applied["data"]["extensions"] = Value::Array(
                prefixes
                    .iter()
                    .enumerate()
                    .map(|(index, prefix)| {
                        let mut item = record();
                        item["name"] = json!(format!("Extension{index}"));
                        item["name_prefix"] = prefix.clone();
                        item
                    })
                    .collect(),
            );
            let tool = tool(root.path());
            prepared.dry_run = false;

            let result = prepared.execute_with(
                &SequenceRunner::new(vec![preview, applied]),
                &tool,
                super::super::runner::VERSION,
                CancellationToken::new(),
            );
            assert!(result.ok, "{result:?}");
            let data = result.data.unwrap();
            assert_eq!(data["namePrefixAvailable"], false);
            assert_eq!(data["extensions"].as_array().unwrap().len(), prefixes.len());
        }
        // Пакетный Конфигуратор (раннер 0.17) называет только имя: запись
        // принимается и передаётся одним именем.
        let root = tempfile::tempdir().unwrap();
        let mut prepared = fixture(root.path(), Operation::List);
        let preview = envelope(&prepared, true);
        let mut applied = envelope(&prepared, false);
        applied["data"]["extensions"] = json!([{"name": "Sales"}, {"name": "Audit"}]);
        let tool = tool(root.path());
        prepared.dry_run = false;
        let result = prepared.execute_with(
            &SequenceRunner::new(vec![preview, applied]),
            &tool,
            super::super::runner::VERSION,
            CancellationToken::new(),
        );
        assert!(result.ok, "{result:?}");
        let data = result.data.unwrap();
        assert_eq!(
            data["extensions"],
            json!([{"name": "Sales"}, {"name": "Audit"}])
        );
        assert_eq!(data["namePrefixAvailable"], false);
    }
    /// rule: INV.RUNTIME.EXTENSION-OPERATIONS
    #[test]
    fn extension_arguments_are_closed_and_execution_requires_a_boolean_mode() {
        let root = tempfile::tempdir().unwrap();
        let _fixture = fixture(root.path(), Operation::List);
        for (op, args) in [
            (Operation::List, json!({"name":"X"})),
            (Operation::Activate, json!({"name":"X","active":"yes"})),
            (Operation::Delete, json!({"name":"X","all":true})),
        ] {
            assert!(validate_arguments(op, args.as_object().unwrap()).is_err());
        }
        for dry in [json!(true), json!(false)] {
            let req = InvocationRequest::new(
                ToolIdentity::Run,
                json!({"op":"extensions.list","args":{},"dryRun":dry}),
                root.path().display().to_string(),
                7_000,
            )
            .unwrap();
            assert!(PreparedExtensions::parse(&req, Operation::List).is_ok());
        }
        for args in [
            json!({"op":"extensions.list","args":{}}),
            json!({"op":"extensions.list","args":{},"dryRun":"false"}),
        ] {
            let req = InvocationRequest::new(
                ToolIdentity::Run,
                args,
                root.path().display().to_string(),
                7_000,
            )
            .unwrap();
            assert!(PreparedExtensions::parse(&req, Operation::List).is_err());
        }
    }
    /// rule: INV.RUNTIME.EXTENSION-OPERATIONS
    #[test]
    fn extension_execution_uses_its_current_workspace() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let p1 = fixture(first.path(), Operation::Delete);
        let mut p2 = fixture(second.path(), Operation::Delete);
        let receipt = p1.execute_with(
            &SequenceRunner::new(vec![envelope(&p1, true)]),
            &tool(first.path()),
            super::super::runner::VERSION,
            CancellationToken::new(),
        );
        p2.dry_run = false;

        let runner = SequenceRunner::new(vec![envelope(&p2, true), envelope(&p2, false)]);
        let result = p2.execute_with(
            &runner,
            &tool(second.path()),
            super::super::runner::VERSION,
            CancellationToken::new(),
        );
        assert!(
            result.ok,
            "an independent request executes in its own workspace"
        );
        assert!(receipt.ok);
        assert!(receipt.rev.is_none());
        assert!(result.rev.is_none());
        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert!(calls.iter().all(|call| call.cwd == second.path()));
    }

    #[test]
    fn extension_preview_names_the_effective_target_and_account_without_credentials() {
        let root = tempfile::tempdir().unwrap();
        let p = fixture(root.path(), Operation::List);
        std::fs::write(root.path().join(LOCAL_CONFIG_NAME),"infobase:\n  connection: 'Srvr=server;Ref=test;Pwd=hidden'\n  user: operator\n  password: another-hidden\n").unwrap();
        let result = p.execute_with(
            &SequenceRunner::new(vec![envelope(&p, true)]),
            &tool(root.path()),
            super::super::runner::VERSION,
            CancellationToken::new(),
        );
        assert!(result.ok);
        let plan = &result.data.as_ref().unwrap()["plan"];
        assert_eq!(plan["target"]["account"], "operator");
        assert_eq!(plan["target"]["connectionFrom"], LOCAL_CONFIG_NAME);
        assert!(plan["target"]["declaredConnection"]
            .as_str()
            .unwrap()
            .contains("Ref=test"));
        let encoded = serde_json::to_string(&result).unwrap();
        assert!(!encoded.contains("hidden"));
    }

    #[test]
    fn local_exchange_override_preserves_the_primary_standalone_target() {
        let root = tempfile::tempdir().unwrap();
        let p = fixture(root.path(), Operation::List);
        std::fs::write(
            root.path().join(CONFIG_NAME),
            "format: DESIGNER\ninfobase:\n  standalone:\n    gate: localhost:1543\n",
        )
        .unwrap();
        std::fs::write(
            root.path().join(LOCAL_CONFIG_NAME),
            "infobase:\n  standalone:\n    exchange: sftp\n",
        )
        .unwrap();
        assert_eq!(
            p.target_description().unwrap()["standaloneGate"],
            "localhost:1543"
        );
    }

    #[test]
    fn captured_runner_014_extension_envelopes_match_the_adapter() {
        let root = tempfile::tempdir().unwrap();
        for (op, label) in [
            (Operation::List, "list-final"),
            (Operation::Delete, "delete"),
            (Operation::Activate, "deactivate"),
        ] {
            let mut p = fixture(root.path(), op);
            if op != Operation::List {
                p.args.insert(
                    if op == Operation::Delete {
                        "delete"
                    } else {
                        "name"
                    }
                    .into(),
                    json!("UnicaRunnerProbe"),
                );
            }
            for preview in [true, false] {
                let phase = if preview { "preview" } else { "apply" };
                let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/v8_runner_014")
                    .join(format!("{label}-{phase}.json"));
                let envelope: Value =
                    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
                assert!(p.validate(&envelope, preview).is_ok(), "{op:?} {phase}");
            }
        }
    }

    fn captured_014(name: &str) -> Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/v8_runner_014")
            .join(name);
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    /// rule: INV.RUNTIME.RUNNER-BASE-REFUSALS
    #[test]
    fn extension_checks_its_preview_and_executes_without_an_ownership_question() {
        let root = tempfile::tempdir().unwrap();
        let mut p = fixture(root.path(), Operation::Activate);
        p.args.insert("name".into(), json!("UnicaOtherCopy"));
        let preview = captured_014("other-copy-extensions-deactivate-preview.json");
        let applied = captured_014("other-copy-extensions-deactivate-apply.json");
        let result = p.execute_with(
            &SequenceRunner::new(vec![preview.clone()]),
            &tool(root.path()),
            super::super::runner::VERSION,
            CancellationToken::new(),
        );
        assert!(result.ok, "{result:?}");
        assert!(result.human_choice.is_none());
        // Исполнение без согласия человека отменяется с вопросом: база не тронута.
        p.dry_run = false;
        let result = p.execute_with(
            &SequenceRunner::new(vec![preview, applied]),
            &tool(root.path()),
            super::super::runner::VERSION,
            CancellationToken::new(),
        );
        assert!(result.ok, "{result:?}");
        assert!(result.human_choice.is_none());
        assert_eq!(result.changed.len(), 1);
    }

    #[test]
    fn cancelled_extension_request_never_starts_the_runner() {
        let root = tempfile::tempdir().unwrap();
        let p = fixture(root.path(), Operation::List);
        let runner = SequenceRunner::new(vec![]);
        let cancellation = CancellationToken::new();
        cancellation.cancel();
        assert!(
            !p.execute_with(
                &runner,
                &tool(root.path()),
                super::super::runner::VERSION,
                cancellation
            )
            .ok
        );
        assert!(runner.calls.lock().unwrap().is_empty());
    }
    #[test]
    fn extension_provider_failure_is_not_reported_as_a_change() {
        let root = tempfile::tempdir().unwrap();
        let p = fixture(root.path(), Operation::Delete);
        let runner = SequenceRunner::new(vec![
            json!({"ok":false,"command":"extensions","error":{"code":"environment_unavailable","message":"platform missing"}}),
        ]);
        let result = p.execute_with(
            &runner,
            &tool(root.path()),
            super::super::runner::VERSION,
            CancellationToken::new(),
        );
        assert!(!result.ok);
        assert!(result.changed.is_empty());
        assert_eq!(result.diagnostics[0]["detailCode"], "provider_absent");
    }

    #[test]
    fn extension_list_keeps_known_dbms_requirement_without_exposing_other_runner_text() {
        let root = tempfile::tempdir().unwrap();
        let prepared = fixture(root.path(), Operation::List);
        let known = "server-based IBCMD connection requires infobase.dbms";
        let exact = prepared.execute_with(
            &SequenceRunner::new(vec![json!({
                "ok": false,
                "command": "extensions",
                "error": {"code": "invalid_argument", "message": known}
            })]),
            &tool(root.path()),
            super::super::runner::VERSION,
            CancellationToken::new(),
        );
        assert!(!exact.ok);
        assert_eq!(exact.summary, known);
        assert_eq!(exact.diagnostics[0]["message"], known);
        assert_eq!(exact.diagnostics[0]["code"], "bad_value");

        for (operation, code) in [
            (Operation::List, "environment_unavailable"),
            (Operation::Delete, "invalid_argument"),
        ] {
            let other = fixture(root.path(), operation).execute_with(
                &SequenceRunner::new(vec![json!({
                    "ok": false,
                    "command": "extensions",
                    "error": {"code": code, "message": known}
                })]),
                &tool(root.path()),
                super::super::runner::VERSION,
                CancellationToken::new(),
            );
            assert!(
                !other.summary.contains("requires infobase.dbms"),
                "{other:?}"
            );
        }

        for message in [
            "password private-secret",
            "server-based IBCMD connection requires infobase.dbms Pwd=private-secret",
        ] {
            let result = prepared.execute_with(
                &SequenceRunner::new(vec![json!({
                    "ok": false,
                    "command": "extensions",
                    "error": {"code": "invalid_argument", "message": message}
                })]),
                &tool(root.path()),
                super::super::runner::VERSION,
                CancellationToken::new(),
            );
            let published = serde_json::to_string(&result).unwrap();
            assert!(!published.contains("private-secret"), "{published}");
        }
    }

    /// rule: INV.RUNTIME.RUNNER-MUTATION-CANCELLATION
    #[test]
    fn only_mutating_extension_calls_detach_from_cancellation() {
        for operation in [Operation::List, Operation::Delete, Operation::Activate] {
            let root = tempfile::tempdir().unwrap();
            let prepared = fixture(root.path(), operation);
            let runner = SequenceRunner::new(vec![envelope(&prepared, false)]);
            let cancellation = CancellationToken::new();
            assert!(prepared
                .invoke(&runner, &tool(root.path()), &cancellation, false)
                .is_ok());
            let (_, child) = runner.calls.lock().unwrap()[0]
                .cancellation
                .spawn_with_gate(|| Ok(()))
                .unwrap();
            cancellation.cancel();
            assert_eq!(child.is_cancelled(), operation.reads());
            assert_eq!(cancellation.protected_process_started(), !operation.reads());
        }
    }

    /// Исполняемое удаление расширения идёт только с согласия человека. Без
    /// него — отказ `cancelled` с вопросом-подтверждением по согласованному
    /// тексту. Подтверждение годится только для того же расширения. Превью не
    /// спрашивает.
    /// rule: INV.RUNTIME.DESTRUCTIVE-CONFIRMATION
    /// rule: INV.RUNTIME.EXTENSION-OPERATIONS
    /// rule: INV.MCP.HUMAN-CHOICE
    #[test]
    fn an_executing_extension_delete_runs_only_with_the_persons_confirmation() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join(CONFIG_NAME),
            "format: DESIGNER\ninfobase:\n  connection: 'File=base'\n",
        )
        .unwrap();
        let request = |arguments: Value| {
            InvocationRequest::new(
                ToolIdentity::Run,
                arguments,
                root.path().display().to_string(),
                7_000,
            )
            .unwrap()
        };
        let call = json!({"op": "push", "args": {"delete": "Тест"}, "dryRun": false});

        let Err(refused) = PreparedExtensions::parse(&request(call.clone()), Operation::Delete)
        else {
            panic!("a delete without a confirmation is not executed");
        };
        assert_eq!(refused.diagnostics[0]["code"], "cancelled");
        let choice = refused.human_choice.as_deref().expect("a confirmation");
        // Надписи согласованы: менять их — только вместе с этим тестом.
        assert_eq!(choice.code, "extension.delete");
        assert_eq!(
            choice.question,
            "Удалить расширение «Тест» из базы «origin»?"
        );
        assert!(choice.proceeds_unasked);
        assert_eq!(choice.options.len(), 1);
        assert_eq!(choice.options[0].title, "Удалить расширение");
        assert_eq!(
            choice.options[0].description,
            "данные расширения в базе пропадут"
        );
        assert_eq!(
            choice.data,
            Some(json!({"infobase": "origin", "extension": "Тест"}))
        );
        assert_eq!(
            Value::Object(unica_execution_contract::invocation::without_confirmation(
                &choice.options[0].arguments
            )),
            call
        );

        let confirmed = choice.options[0].arguments.clone();
        let Ok(executed) = PreparedExtensions::parse(
            &request(Value::Object(confirmed.clone())),
            Operation::Delete,
        ) else {
            panic!("a confirmed delete is executed");
        };
        assert!(!executed.dry_run);

        // Согласие на одно расширение не удаляет другое.
        let mut other = confirmed;
        other["args"]["delete"] = json!("Другое");
        assert!(
            PreparedExtensions::parse(&request(Value::Object(other)), Operation::Delete).is_err()
        );

        let Ok(preview) = PreparedExtensions::parse(
            &request(json!({"op": "push", "args": {"delete": "Тест"}, "dryRun": true})),
            Operation::Delete,
        ) else {
            panic!("a preview is not asked");
        };
        assert!(preview.dry_run);
    }
}
