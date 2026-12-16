//! Hand off a managed file infobase to the runner. Only the runner owns the
//! server and its ports. Never invoke a web launcher or edit the project here.
#![allow(clippy::result_large_err)]

use super::protocol::InvocationRequest;
use super::runner::{origin_section, PinnedRunner};
use super::v13_infobase_exports::{
    digest_required_workspace_file, runner_rejection, runner_start_rejection, CONFIG_NAME,
    RUNNER_OUTPUT_LIMIT,
};
use super::v13_run_dictionary::standalone_runner;
use crate::application::v13::tool_catalog::PINNED_RUNNER;
use crate::domain::engine::MissingEngineRefusal;
use crate::infrastructure::bundled_tools::{engine_absence, DeclaredTool};
use crate::infrastructure::plugin_runtime::find_plugin_root;
use crate::infrastructure::workspace::discover_workspace;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use unica_execution_contract::invocation::{DomainResult, SafeIdentityHash};
use unica_process::runner::{ProcessCommand, ProcessOutput, ProcessRunner};
use unica_refusal::{RefusalCode, RefusalDetail};
use unica_source_contract::workspace::WorkspaceContext;
use unica_work_control::cancellation::CancellationToken;

const START: &str = "standalone.start";
const STATUS: &str = "standalone.status";
const RESTART: &str = "standalone.restart";
const STOP: &str = "standalone.stop";

pub(super) fn is_operation(op: &str) -> bool {
    matches!(op, START | STATUS | RESTART | STOP)
}

#[derive(Debug)]
pub(super) struct PreparedStandalone {
    context: WorkspaceContext,
    op: String,
    dry_run: bool,
    debug: Option<bool>,
}

impl PreparedStandalone {
    pub(super) fn parse(request: &InvocationRequest, op: &str) -> Result<Self, DomainResult> {
        let reject = |message| failure(op, RefusalCode::BadValue, message);
        let input = request.arguments();
        if !is_operation(op)
            || input
                .keys()
                .any(|k| !matches!(k.as_str(), "op" | "infobase" | "args" | "dryRun"))
        {
            return Err(reject("unsupported standalone request"));
        }
        if input.get("infobase").is_some_and(|base| base != "origin") {
            return Err(reject("standalone requires origin"));
        }
        let dry_run = match (op, input.get("dryRun")) {
            (STATUS, None) => false,
            (STATUS, _) => {
                return Err(reject("standalone.status is read-only and takes no dryRun"))
            }
            (_, Some(Value::Bool(value))) => *value,
            _ => {
                return Err(reject(
                    "provide dryRun: true to preview or dryRun: false to execute",
                ))
            }
        };
        let debug = match input.get("args") {
            None => None,
            Some(Value::Object(args)) if args.is_empty() => None,
            Some(Value::Object(args)) if args.len() == 1 && matches!(op, START | RESTART) => Some(
                args.get("debug")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| reject("only a boolean debug argument is supported"))?,
            ),
            _ => return Err(reject("invalid arguments for the standalone operation")),
        };
        let context =
            discover_workspace(Some(PathBuf::from(request.workspace_hint()))).map_err(|_| {
                DomainResult::canonical_rejection_detailed(
                    Some(op.into()),
                    RefusalDetail::ProviderAbsent,
                    "cannot discover the standalone server workspace",
                )
            })?;
        Ok(Self {
            context,
            op: op.into(),
            dry_run,
            debug,
        })
    }

    pub(super) fn workspace_identity_hash(&self) -> SafeIdentityHash {
        let mut hash = Sha256::new();
        hash.update(b"unica-v13-standalone-workspace-v1\0");
        hash.update(self.context.workspace_root.as_os_str().as_encoded_bytes());
        SafeIdentityHash::from_sha256(hash.finalize().into())
    }

    pub(super) fn execute(&self, cancellation: CancellationToken) -> DomainResult {
        let declared = standalone_runner(&self.context.cwd, &PINNED_RUNNER);
        if matches!(declared, Some(DeclaredTool::AwaitingDelivery)) {
            if let Some(absence) = find_plugin_root(&self.context.cwd)
                .and_then(|root| engine_absence(&root, "v8-runner"))
            {
                return absence.refusal(Some(self.op.clone()));
            }
        }
        let Some(tool) = declared.and_then(DeclaredTool::verified_tool) else {
            return failure(
                &self.op,
                RefusalCode::UnsupportedOperation,
                "install the verified runner with managed standalone server support",
            );
        };
        // PinnedRunner serializes calls and handles interrupts. Normal platform
        // preparation may rewrite local settings, even during preview.
        self.invoke(&tool.program, &PinnedRunner::default(), cancellation)
    }

    fn invoke(
        &self,
        program: &Path,
        runner: &dyn ProcessRunner,
        cancellation: CancellationToken,
    ) -> DomainResult {
        let op = self.op.as_str();
        let root = &self.context.workspace_root;
        if cancellation.is_cancelled() {
            return failure(
                op,
                RefusalCode::Cancelled,
                "standalone operation cancelled before dispatch",
            );
        }
        if digest_required_workspace_file(root, Path::new(CONFIG_NAME)).is_err() {
            return failure(
                op,
                RefusalCode::InvalidState,
                "a readable project configuration is required",
            );
        }
        let Ok(Some(origin)) = origin_section(root) else {
            return failure(op, RefusalCode::InvalidState, "declare the origin infobase with standalone.managed.db-path in the local project settings");
        };
        let managed = &origin["standalone"]["managed"];
        if !managed["db-path"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
            || !origin["dbms"].is_null()
            || !origin["connection"].is_null()
            || !origin["standalone"]["gate"].is_null()
        {
            return failure(op, RefusalCode::InvalidState, "use a managed file infobase, for example infobases.origin.standalone.managed: {name: demo, db-path: <existing directory>}. Remove connection, gate and dbms from this target");
        }
        let subcommand = op
            .strip_prefix("standalone.")
            .expect("closed operation name");
        let mut args = vec![
            "--config".into(),
            root.join(CONFIG_NAME).display().to_string(),
            "--infobase".into(),
            "origin".into(),
            "--json-message".into(),
            "standalone".into(),
            subcommand.into(),
        ];
        if let Some(debug) = self.debug {
            args.push(if debug { "--debug" } else { "--no-debug" }.into());
        }
        if self.dry_run {
            args.push("--dry-run".into());
        }
        let command = ProcessCommand {
            program: program.into(),
            args,
            cwd: root.clone(),
            env: Vec::new(),
            env_remove: Vec::new(),
            capture_limits: Some((RUNNER_OUTPUT_LIMIT, RUNNER_OUTPUT_LIMIT)),
            timeout: None,
            cancellation: cancellation.clone(),
        };
        let output = match runner.run_staged(&command) {
            Ok(output) => output,
            Err(error) => return runner_start_rejection(Some(op.into()), &error, program),
        };
        if output.cancelled {
            return failure(
                op,
                RefusalCode::Cancelled,
                "standalone operation cancelled. Check standalone.status before retrying",
            );
        }
        let result = self.receipt(&output, subcommand).unwrap_or_else(|| {
            failure(
                op,
                RefusalCode::InvalidResult,
                "invalid standalone server receipt. Check standalone.status before retrying",
            )
        });
        if result.ok && !self.dry_run && op != STATUS {
            cancellation.record_answered_interrupt();
        }
        result
    }

    fn receipt(&self, output: &ProcessOutput, subcommand: &str) -> Option<DomainResult> {
        if output.stdout_had_invalid_utf8 || output.stdout_truncated || output.timed_out {
            return None;
        }
        let envelope: Value = serde_json::from_str(&output.stdout).ok()?;
        if envelope["command"] != format!("standalone {subcommand}")
            || envelope["ok"] != output.status_success
        {
            return None;
        }
        if !output.status_success {
            return Some(self.refusal(&envelope["error"], &envelope["data"]));
        }
        if !envelope["error"].is_null()
            || (self.dry_run && envelope["data"]["provider_dispatched"] == true)
        {
            return None;
        }
        let data: Receipt = serde_json::from_value(envelope["data"].clone()).ok()?;
        self.project(data)
    }

    fn refusal(&self, error: &Value, data: &Value) -> DomainResult {
        let code = error["code"].as_str().unwrap_or("provider_failed");
        let foreign = data["state"] == "foreign" && data["infobase"] == "origin";
        let pid = |key: &str| {
            data[key]
                .as_u64()
                .and_then(|id| u32::try_from(id).ok())
                .and_then(NonZeroU32::new)
        };
        let owned_pid = if data["state"] == "started_by_this_copy" && data["infobase"] == "origin" {
            pid("pid")
        } else {
            None
        };
        let message = match code {
            "workspace_busy" | "infobase_busy" if foreign =>
                "Another process owns the infobase or its port. Release it with its owner before starting the server.",
            "workspace_busy" | "infobase_busy" =>
                "The workspace or infobase is busy. Check standalone.status and wait for the other operation to finish.",
            "invalid_argument" => "Check the managed file infobase and requested debug mode. A mode change requires standalone.restart.",
            "environment_unavailable" if owned_pid.is_some() =>
                "This working copy has a running server. Check standalone.managed.db-path and name against its original settings, and verify process access.",
            "environment_unavailable" => "Check the server installation, current user's process access and local ports.",
            "cancelled" => "The request was cancelled. Check standalone.status before retrying.",
            _ => "The standalone operation failed. Check standalone.status and the local server log.",
        };
        let mut result = runner_rejection(
            Some(self.op.clone()),
            code,
            error["layer"].as_str(),
            message,
        );
        if foreign {
            let details = result.data.get_or_insert_with(|| json!({}));
            details["state"] = json!("foreign");
            if let Some(id) = pid("occupant_pid") {
                details["occupantPid"] = json!(id);
            }
        } else if let Some(id) = owned_pid {
            let details = result.data.get_or_insert_with(|| json!({}));
            details["state"] = json!("started_by_this_copy");
            details["pid"] = json!(id);
        }
        result
    }

    fn project(&self, data: Receipt) -> Option<DomainResult> {
        let owned = data.state == "started_by_this_copy";
        let stopped = data.state == "not_running";
        let foreign = data.state == "foreign";
        let matches_action = match (self.dry_run, self.op.as_str(), data.action.as_str()) {
            (true, _, "planned") => !data.ready && !data.http_ready,
            (false, STATUS, "reported") => true,
            (false, START | RESTART, "started") | (false, START, "already_running") => owned,
            (false, STOP, "stopped") => stopped && data.stopped_pid.is_some(),
            (false, STOP, "nothing_to_stop") => stopped || foreign,
            _ => false,
        };
        if !matches_action
            || !data.ok
            || data.infobase != "origin"
            || !(owned || stopped || foreign || data.state == "starting")
            || (owned && data.pid.is_none())
            || (!owned && (data.ready || data.http_ready))
            || ((stopped || foreign) && data.pid.is_some())
            || (data.occupant_pid.is_some() && !foreign)
            || (data.stopped_pid.is_some()
                && !matches!(
                    (self.op.as_str(), data.action.as_str()),
                    (STOP, "stopped") | (RESTART, "started")
                ))
        {
            return None;
        }
        let mut public = json!({
            "op": self.op,
            "infobase": "origin",
            "state": data.state,
            "action": data.action,
            "ready": data.ready,
            "httpReady": data.http_ready,
            "staleRecord": data.stale_record,
        });
        for (name, pid) in [
            ("pid", data.pid),
            ("occupantPid", data.occupant_pid.and_then(NonZeroU32::new)),
            ("stoppedPid", data.stopped_pid),
        ] {
            if let Some(pid) = pid {
                public[name] = json!(pid);
            }
        }
        if foreign {
            public["diagnostic"] =
                json!("Another process owns the infobase or its port. Release it with its owner.");
        }
        if owned && !self.dry_run {
            if data.http_ready {
                public["url"] = json!(loopback(data.http.as_deref()?, "/")?);
            } else {
                public["diagnostic"] = json!("The web client is not available. Check standalone.status and the server's HTTP listener.");
            }
            if let Some(url) = data.debug_url.as_deref() {
                public["debugUrl"] = json!(loopback(url, "")?);
            }
        }
        let mut result = DomainResult::success("standalone server state reported");
        if matches!(data.action.as_str(), "started" | "stopped") {
            result
                .changed
                .push(json!({"standaloneServer":true, "action":data.action}));
        }
        result.data = Some(public);
        Some(result)
    }
}

// Read only fields with a public meaning. A runner receipt can also contain
// address strings, local directories, log paths and provider diagnostics.
#[derive(Deserialize)]
struct Receipt {
    ok: bool,
    infobase: String,
    state: String,
    action: String,
    pid: Option<NonZeroU32>,
    // A listener without an identifiable owner is reported as PID zero.
    occupant_pid: Option<u32>,
    stopped_pid: Option<NonZeroU32>,
    ready: bool,
    http_ready: bool,
    #[serde(default)]
    stale_record: bool,
    http: Option<String>,
    debug_url: Option<String>,
}

fn loopback<'a>(url: &'a str, suffix: &str) -> Option<&'a str> {
    let port = url
        .strip_prefix("http://127.0.0.1:")?
        .strip_suffix(suffix)?;
    let parsed = port.parse::<u16>().ok()?;
    (parsed != 0 && parsed.to_string() == port).then_some(url)
}

fn failure(op: &str, code: RefusalCode, message: &str) -> DomainResult {
    DomainResult::canonical_rejection(Some(op.into()), code, message)
}

#[cfg(test)]
mod medium_tests;
