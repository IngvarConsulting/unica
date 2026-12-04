use std::{fs::File, io::Read, path::PathBuf, sync::Arc};

use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use unica_coder::infrastructure::daemon_adapters::runtime::{yaxunit_argv, YaxunitScope};
use unica_execution::invocation_store::ToolIdentity;
use unica_execution_contract::invocation::{DomainResult, SafeIdentityHash};
use unica_process::runner::{BreakawayProcessRunner, ProcessCommand, ProcessOutput};
use unica_refusal::RefusalCode;
use unica_source_contract::debug_source::DebugServerUrl;
use unica_work_control::cancellation::CancellationToken;

use super::protocol::InvocationRequest;
use super::v13_infobase_exports::{
    missing_runner_rejection, resolve_bundled_runner, runner_start_rejection, CONFIG_NAME,
    RUNNER_OUTPUT_LIMIT,
};
use crate::infrastructure::workspace::discover_workspace;

pub(super) const OP: &str = "test.yaxunit";
use crate::application::v13::tool_catalog::YAXUNIT_RUNNER_VERSION;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Args {
    infobase: String,
    source_set: String,
    scope: Scope,
    debug_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, tag = "mode", rename_all = "camelCase")]
enum Scope {
    All,
    Module { module: String },
    Procedure { module: String, name: String },
    Rerun { tests: Vec<String> },
}

pub(super) struct PreparedYaxunit {
    root: PathBuf,
    infobase: String,
    source_set: String,
    dry_run: bool,
    argv: Vec<String>,
}

pub(super) fn prepare(
    request: &InvocationRequest,
) -> Option<Result<Arc<PreparedYaxunit>, Box<DomainResult>>> {
    let arguments = request.arguments();
    if request.tool() != ToolIdentity::Run || arguments.get("op")?.as_str()? != OP {
        return None;
    }
    Some(parse(request, arguments).map(Arc::new))
}

fn parse(
    request: &InvocationRequest,
    arguments: &serde_json::Map<String, Value>,
) -> Result<PreparedYaxunit, Box<DomainResult>> {
    let args: Args = serde_json::from_value(arguments.get("args").cloned().unwrap_or_default())
        .map_err(|_| {
            reject_arguments(
                RefusalCode::BadValue,
                "test.yaxunit requires infobase, sourceSet and scope",
            )
        })?;
    let dry_run = arguments
        .get("dryRun")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            reject_arguments(
                RefusalCode::BadValue,
                "test.yaxunit requires an explicit dryRun",
            )
        })?;
    let debug = args
        .debug_url
        .as_deref()
        .map(|url| {
            DebugServerUrl::parse(url).ok_or_else(|| {
                reject_arguments(
                    RefusalCode::BadValue,
                    "debugUrl must be a canonical HTTP dbgs endpoint",
                )
            })
        })
        .transpose()?;
    let scope = match args.scope {
        Scope::All => YaxunitScope::All,
        Scope::Module { module } => YaxunitScope::Module(module),
        Scope::Procedure { module, name } => YaxunitScope::Procedure { module, name },
        Scope::Rerun { tests } => YaxunitScope::Rerun(tests),
    };
    let root = discover_workspace(Some(PathBuf::from(request.workspace_hint())))
        .map_err(|_| {
            reject_arguments(
                RefusalCode::InvalidState,
                "the YAxUnit project could not be opened",
            )
        })?
        .workspace_root;
    let mut argv = yaxunit_argv(
        &root.join(CONFIG_NAME),
        &args.infobase,
        &args.source_set,
        &scope,
        debug.as_ref(),
    )
    .map_err(|error| reject_arguments(RefusalCode::BadValue, error))?;
    if dry_run {
        argv.truncate(5);
        argv.extend([
            "push".into(),
            "--source-set".into(),
            args.source_set.clone(),
            "--dry-run".into(),
        ]);
    }
    Ok(PreparedYaxunit {
        root,
        infobase: args.infobase,
        source_set: args.source_set,
        dry_run,
        argv,
    })
}

fn reject_arguments(code: RefusalCode, summary: &str) -> Box<DomainResult> {
    Box::new(refuse(code, summary))
}

impl PreparedYaxunit {
    pub(super) fn workspace_identity_hash(&self) -> SafeIdentityHash {
        let mut hash = Sha256::new();
        hash.update(b"unica-v13-yaxunit-workspace-v1\0");
        hash.update(self.root.as_os_str().as_encoded_bytes());
        SafeIdentityHash::from_sha256(hash.finalize().into())
    }

    pub(super) fn execute(&self, cancellation: CancellationToken) -> DomainResult {
        let runner = match resolve_bundled_runner(&self.root) {
            Ok(runner) if runner.version == YAXUNIT_RUNNER_VERSION => runner,
            Ok(_) => {
                return refuse(
                    RefusalCode::UnsupportedOperation,
                    &format!("test.yaxunit requires v8-runner {YAXUNIT_RUNNER_VERSION}"),
                )
            }
            Err(absence) => return missing_runner_rejection(Some(OP.into()), absence),
        };
        let command = ProcessCommand {
            program: runner.tool.program.clone(),
            args: self.argv.clone(),
            cwd: self.root.clone(),
            env: vec![],
            env_remove: vec![],
            capture_limits: Some((RUNNER_OUTPUT_LIMIT, RUNNER_OUTPUT_LIMIT)),
            timeout: None,
            cancellation,
        };
        let output =
            match super::runner_progress::run(&BreakawayProcessRunner, command, !self.dry_run) {
                Ok(output) => output,
                Err(error) => {
                    return runner_start_rejection(Some(OP.into()), &error, &runner.tool.program)
                }
            };
        self.result(&output)
    }

    fn result(&self, output: &ProcessOutput) -> DomainResult {
        if output.cancelled {
            return refuse(
                RefusalCode::Cancelled,
                "the YAxUnit invocation was cancelled",
            );
        }
        if output.timed_out {
            return refuse(
                RefusalCode::DeadlineExceeded,
                "the YAxUnit invocation exceeded its deadline",
            );
        }
        let invalid = || {
            refuse(
                RefusalCode::InvalidResult,
                "v8-runner did not return a valid YAxUnit result",
            )
        };
        if output.stdout_truncated || output.stdout_had_invalid_utf8 {
            return invalid();
        }
        let Ok(mut envelope) = serde_json::from_str::<Value>(&output.stdout) else {
            return invalid();
        };
        if envelope["command"] != if self.dry_run { "push" } else { "test" }
            || envelope["ok"].as_bool() != Some(output.status_success)
        {
            return invalid();
        }
        let junit = if !self.dry_run && envelope["data"]["report"]["suites"].is_array() {
            let Some(xml) = self.read_junit(&envelope["data"]["retained_paths"]) else {
                return invalid();
            };
            Some(xml)
        } else {
            None
        };
        if !self.dry_run && output.status_success && junit.is_none() {
            return invalid();
        }
        redact(&mut envelope);
        let completed_with_failures = !self.dry_run
            && envelope["data"]["error_kind"] == "test_failures"
            && envelope["data"]["report"]["suites"].is_array();
        let mut result = if completed_with_failures {
            DomainResult::success("YAxUnit completed with failing tests")
        } else if output.status_success {
            DomainResult::success(if self.dry_run {
                "YAxUnit preparation planned"
            } else {
                "YAxUnit completed"
            })
        } else {
            refuse(
                RefusalCode::ProviderFailed,
                "v8-runner reported an unsuccessful YAxUnit invocation",
            )
        };
        result.data = Some(json!({
            "op": OP,
            "dryRun": self.dry_run,
            "infobase": self.infobase,
            "sourceSet": self.source_set,
            "runnerCode": envelope["error"]["code"],
            "steps": envelope["steps"],
            "result": envelope["data"],
            "warnings": envelope["warnings"],
            "junit": junit,
        }));
        result
    }

    // Read only the report of this run inside the runner's project-local artifact directory.
    fn read_junit(&self, paths: &Value) -> Option<String> {
        let root = self.root.canonicalize().ok()?;
        let artifact_root = root.join(".build/v8-runner/temp/yaxunit/runs");
        let run_dir = PathBuf::from(paths["run_dir"].as_str()?)
            .canonicalize()
            .ok()?;
        let report = PathBuf::from(paths["junit_xml"].as_str()?)
            .canonicalize()
            .ok()?;
        if run_dir.parent()? != artifact_root || report != run_dir.join("report.xml") {
            return None;
        }
        let mut xml = String::new();
        File::open(&report)
            .ok()?
            .take((RUNNER_OUTPUT_LIMIT + 1) as u64)
            .read_to_string(&mut xml)
            .ok()?;
        (!xml.trim().is_empty() && xml.len() <= RUNNER_OUTPUT_LIMIT)
            .then(|| xml.trim_start_matches('\u{feff}').to_owned())
    }
}

fn redact(value: &mut Value) {
    match value {
        Value::String(text) => *text = unica_redaction::redactor(text),
        Value::Array(items) => items.iter_mut().for_each(redact),
        Value::Object(map) => map.values_mut().for_each(redact),
        _ => {}
    }
}

fn refuse(code: RefusalCode, summary: &str) -> DomainResult {
    DomainResult::canonical_rejection(Some(OP.into()), code, summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_cases_when_the_runner_exits_for_test_failures() {
        let workspace = tempfile::tempdir().unwrap();
        let run = workspace
            .path()
            .join(".build/v8-runner/temp/yaxunit/runs/fixture");
        std::fs::create_dir_all(&run).unwrap();
        let junit_path = run.join("report.xml");
        let junit = r#"<testsuite tests="3"><testcase name="pass"/><testcase name="fail"><failure/></testcase><testcase name="error"><error/></testcase></testsuite>"#;
        std::fs::write(&junit_path, junit).unwrap();
        let invocation = PreparedYaxunit {
            root: workspace.path().to_owned(),
            infobase: "qa".into(),
            source_set: "Tests".into(),
            dry_run: false,
            argv: vec![],
        };
        let report = json!({
            "summary": {"passed":1, "failed":1, "errors":1},
            "suites": [{"cases":[{"status":"PASSED"},{"status":"FAILED"},{"status":"ERROR"}]}],
        });
        let result = invocation.result(&ProcessOutput {
            status_success: false,
            status: "3".into(),
            stdout: json!({
                "command":"test", "ok":false, "error":{"code":"runtime_failure"},
                "steps":[{"name":"prepare_source_set","status":"succeeded"}],
                "data":{
                    "error_kind":"test_failures", "report":report,
                    "retained_paths":{"run_dir":run,"junit_xml":junit_path}
                },
            })
            .to_string(),
            stderr: String::new(),
            timed_out: false,
            cancelled: false,
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_had_invalid_utf8: false,
            stderr_had_invalid_utf8: false,
        });
        let data = result
            .data
            .expect("the failed tests must retain the report");
        assert_eq!(data["result"]["report"], report);
        assert_eq!(data["junit"], junit);
        assert_eq!(data["steps"][0]["status"], "succeeded");
    }
}
