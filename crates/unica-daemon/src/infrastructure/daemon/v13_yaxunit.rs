use std::{fs::File, io::Read, path::PathBuf, sync::Arc};

use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use unica_coder::infrastructure::daemon_adapters::runtime::{yaxunit_argv, YaxunitScope};
use unica_execution::invocation_store::ToolIdentity;
use unica_execution_contract::invocation::{DomainResult, SafeIdentityHash};
use unica_execution_contract::result_size::MAX_CANONICAL_RESULT_BYTES;
use unica_process::runner::{ProcessCommand, ProcessOutput};
use unica_refusal::RefusalCode;
use unica_source_contract::debug_source::DebugServerUrl;
use unica_work_control::cancellation::CancellationToken;

use super::protocol::InvocationRequest;
use super::v13_infobase_exports::{
    missing_runner_rejection, resolve_runner_with, runner_start_rejection, CONFIG_NAME,
    LOCAL_CONFIG_NAME, RUNNER_OUTPUT_LIMIT,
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
    scope: Value,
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
    let argv = yaxunit_argv(
        &root.join(CONFIG_NAME),
        &args.infobase,
        &args.source_set,
        &scope,
        debug.as_ref(),
    )
    .map_err(|error| reject_arguments(RefusalCode::BadValue, error))?;
    Ok(PreparedYaxunit {
        scope: arguments["args"]["scope"].clone(),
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
        if cancellation.is_cancelled() {
            return refuse(
                RefusalCode::Cancelled,
                "the YAxUnit invocation was cancelled",
            );
        }
        if self.dry_run {
            let mut result = DomainResult::success("YAxUnit selection for the existing infobase. The tests will use the code already loaded in that infobase.");
            result.data = Some(json!({
                "op": OP, "dryRun":true, "providerDispatched":false,
                "infobase":self.infobase, "sourceSet":self.source_set,
                "scope":self.scope, "steps":[],
            }));
            return result;
        }
        let (runner, stamp) = match resolve_runner_with(&self.root, |root, name| {
            crate::infrastructure::bundled_tools::resolve_stamped_tool(root, name, &|v| {
                super::runner::check_version(v).is_ok()
            })
        }) {
            Ok((runner, stamp)) if runner.version == YAXUNIT_RUNNER_VERSION => (runner, stamp),
            Ok(_) => {
                return refuse(
                    RefusalCode::UnsupportedOperation,
                    &format!("test.yaxunit requires v8-runner {YAXUNIT_RUNNER_VERSION}"),
                )
            }
            Err(absence) => return missing_runner_rejection(Some(OP.into()), absence),
        };
        let command = self.command(runner.tool.program.clone(), cancellation);
        let pinned = super::runner::PinnedRunner::default();
        pinned.pin(stamp);
        let output = match super::runner_progress::run(&pinned, command, true) {
            Ok(output) => output,
            Err(error) => {
                return runner_start_rejection(Some(OP.into()), &error, &runner.tool.program)
            }
        };
        self.result(&output)
    }

    fn command(&self, program: PathBuf, cancellation: CancellationToken) -> ProcessCommand {
        ProcessCommand {
            program,
            args: self.argv.clone(),
            cwd: self.root.clone(),
            env: vec![],
            env_remove: vec![],
            // The full report occurs twice on stdout. Use the existing result budget
            // as a temporary input bound, not a measure of memory or final wire size.
            capture_limits: Some((MAX_CANONICAL_RESULT_BYTES, RUNNER_OUTPUT_LIMIT)),
            timeout: None,
            cancellation,
        }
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

        let invalid = |reason| refuse(RefusalCode::InvalidResult, reason);
        if output.stdout_truncated {
            return invalid("YAxUnit JSON capture was truncated or interrupted");
        }
        if output.stdout_had_invalid_utf8 {
            return invalid("YAxUnit JSON output is not UTF-8");
        }

        let Ok(mut envelope) = serde_json::from_str::<Value>(&output.stdout) else {
            return invalid("YAxUnit output lacks a single valid terminal JSON result");
        };
        if envelope["command"] != "test" {
            return invalid("YAxUnit JSON result does not identify the test command");
        }
        if envelope["ok"].as_bool() != Some(output.status_success) {
            return invalid("YAxUnit JSON result does not match the process status");
        }

        let report = &envelope["data"]["report"];
        let has_report = report["suites"].is_array();
        let failed_tests = envelope["data"]["error_kind"] == "test_failures";
        let invalid_report = |reason| {
            let mut result = invalid(reason);
            result.data = Some(junit_failure_diagnostics(&envelope));
            result
        };
        if output.status_success && failed_tests {
            return invalid_report("YAxUnit test failures contradict the process status");
        }
        if (output.status_success || failed_tests) && !complete_report(report, failed_tests) {
            return invalid_report("YAxUnit JSON report is incomplete or inconsistent");
        }

        // The runner removes successful run artifacts. A failed run with a
        // report still needs its bounded diagnostic JUnit from this run.
        let junit = if !output.status_success && has_report {
            let xml = match self.read_junit(&envelope["data"]["retained_paths"]) {
                Ok(xml) => xml,
                Err(reason) => return invalid_report(reason),
            };
            if failed_tests {
                if let Err(reason) = compare_junit(report, &xml) {
                    return invalid_report(reason);
                }
            }
            Some(xml)
        } else {
            None
        };

        redact(&mut envelope);
        let mut result = if failed_tests {
            DomainResult::success("YAxUnit completed with failing tests")
        } else if output.status_success {
            DomainResult::success("YAxUnit completed")
        } else {
            refuse(
                RefusalCode::ProviderFailed,
                "v8-runner reported an unsuccessful YAxUnit invocation",
            )
        };

        let mut data = json!({
            "op": OP,
            "dryRun": false,
            "infobase": self.infobase,
            "sourceSet": self.source_set,
            "runnerCode": envelope["error"]["code"],
        });
        data["steps"] = envelope["steps"].take();
        data["result"] = envelope["data"].take();
        data["warnings"] = envelope["warnings"].take();
        data["junit"] = junit.map(Value::String).unwrap_or_default();
        result.data = Some(data);
        result
    }

    // Read only the report of this run inside the runner's project-local artifact directory.
    fn read_junit(&self, paths: &Value) -> Result<String, &'static str> {
        let config_error = "YAxUnit JUnit workPath configuration is invalid";
        let unavailable = "YAxUnit JUnit artifact is unavailable";
        let wrong_run = "YAxUnit JUnit path does not belong to this run";
        let root = self.root.canonicalize().map_err(|_| unavailable)?;

        // Only failing runs need the retained artifact. The local layer takes precedence.
        let mut work = PathBuf::from(".build/v8-runner");
        for name in [LOCAL_CONFIG_NAME, CONFIG_NAME] {
            if let Some(layer) = super::v13_workspace_bootstrap::read_yaml_config(&root, name)
                .map_err(|_| config_error)?
            {
                if let Some(path) = layer.get("workPath") {
                    work = PathBuf::from(path.as_str().ok_or(config_error)?);
                    break;
                }
            }
        }
        let work = root.join(work).canonicalize().map_err(|_| unavailable)?;
        if !work.starts_with(&root) {
            return Err(wrong_run);
        }

        let artifact_root = work.join("temp/yaxunit/runs");
        let run_dir = PathBuf::from(paths["run_dir"].as_str().ok_or(wrong_run)?)
            .canonicalize()
            .map_err(|_| unavailable)?;
        let report = PathBuf::from(paths["junit_xml"].as_str().ok_or(wrong_run)?)
            .canonicalize()
            .map_err(|_| unavailable)?;
        if run_dir.parent() != Some(artifact_root.as_path()) || report != run_dir.join("report.xml")
        {
            return Err(wrong_run);
        }

        let mut bytes = Vec::new();
        File::open(report)
            .map_err(|_| unavailable)?
            .take((MAX_CANONICAL_RESULT_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| "YAxUnit JUnit artifact could not be read")?;
        if bytes.len() > MAX_CANONICAL_RESULT_BYTES {
            return Err("YAxUnit JUnit artifact exceeds the read limit");
        }

        let mut xml =
            String::from_utf8(bytes).map_err(|_| "YAxUnit JUnit artifact is not UTF-8")?;
        let bom_bytes = xml.len() - xml.trim_start_matches('\u{feff}').len();
        xml.drain(..bom_bytes);
        if xml.trim().is_empty() {
            return Err("YAxUnit JUnit artifact is empty");
        }
        Ok(xml)
    }
}

// A rejected path or unreadable file must not publish the runner's paths,
// raw logs or arbitrary metadata alongside the refusal.
fn junit_failure_diagnostics(envelope: &Value) -> Value {
    let text = |value: &Value| {
        value.as_str().map(|message| {
            if message.contains(['/', '\\']) {
                "<redacted>".to_owned()
            } else {
                unica_redaction::redactor(message)
            }
        })
    };
    let messages = |items: &Value| {
        let values = items
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(text)
            .map(Value::String);
        Value::Array(values.collect())
    };
    let steps = envelope["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|step| {
            let name = text(&step["name"])?;
            let status = text(&step["status"])?;
            Some(json!({"name":name, "status":status}))
        });

    let mut data = json!({
        "op": OP, "dryRun":false, "junit":null,
        "runnerCode":text(&envelope["error"]["code"]),
        "result":{"error_kind":text(&envelope["data"]["error_kind"])}
    });
    data["steps"] = Value::Array(steps.collect());
    data["warnings"] = messages(&envelope["warnings"]);
    data["result"]["diagnostics"] = messages(&envelope["data"]["diagnostics"]);
    data
}

/// A full report contains one named case per count in the runner's summary.
fn complete_report(report: &Value, failed_tests: bool) -> bool {
    let summary = &report["summary"];
    let Some(total) = summary["total"].as_u64().filter(|count| *count > 0) else {
        return false;
    };
    let Some(suites) = report["suites"].as_array() else {
        return false;
    };
    let mut passed = 0;
    let mut skipped = 0;
    let mut failed = 0;
    let mut errors = 0;
    for suite in suites {
        let Some(cases) = suite["cases"].as_array() else {
            return false;
        };
        for case in cases {
            if case["name"]
                .as_str()
                .is_none_or(|name| name.trim().is_empty())
            {
                return false;
            }
            match case["status"].as_str() {
                Some("PASSED") => passed += 1,
                Some("SKIPPED") => skipped += 1,
                Some("FAILED") => failed += 1,
                Some("ERROR") => errors += 1,
                _ => return false,
            }
        }
    }
    passed + skipped + failed + errors == total
        && failed_tests == (failed + errors > 0)
        && summary["failed"].as_u64() == Some(failed)
        && summary["errors"].as_u64() == Some(errors)
        && summary["passed"].as_u64() == Some(passed)
        && summary["skipped"].as_u64() == Some(skipped)
}

/// Compare cases, including duplicates, before redaction. The runner flattens
/// nested suites, and diagnostics on a suite do not count as test cases.
fn compare_junit(report: &Value, xml: &str) -> Result<(), &'static str> {
    const MISMATCH: &str = "YAxUnit JUnit cases disagree with the JSON report";
    let doc = roxmltree::Document::parse(xml).map_err(|_| "YAxUnit JUnit XML is malformed")?;
    let root = doc.root_element();
    if !matches!(root.tag_name().name(), "testsuite" | "testsuites") {
        return Err("YAxUnit JUnit root is invalid");
    }
    let mut remaining = std::collections::HashMap::new();
    for suite in report["suites"].as_array().ok_or(MISMATCH)? {
        let group = suite["name"].as_str().unwrap_or_default();
        for case in suite["cases"].as_array().ok_or(MISMATCH)? {
            let key = (
                group,
                case["name"].as_str().ok_or(MISMATCH)?,
                case["status"].as_str().ok_or(MISMATCH)?,
            );
            *remaining.entry(key).or_insert(0usize) += 1;
        }
    }
    let mut pending = vec![root];
    while let Some(suite) = pending.pop() {
        for node in suite.children().filter(roxmltree::Node::is_element) {
            match node.tag_name().name() {
                "testsuite" => pending.push(node),
                "testcase" if suite.has_tag_name("testsuite") => {
                    let key = (
                        suite.attribute("name").unwrap_or_default(),
                        node.attribute("name").ok_or(MISMATCH)?,
                        junit_status(node),
                    );
                    let count = remaining.get_mut(&key).ok_or(MISMATCH)?;
                    *count -= 1;
                    if *count == 0 {
                        remaining.remove(&key);
                    }
                }
                "testcase" => return Err(MISMATCH),
                _ => {}
            }
        }
    }
    if !remaining.is_empty() {
        return Err(MISMATCH);
    }
    Ok(())
}

fn junit_status(case: roxmltree::Node<'_, '_>) -> &'static str {
    let mut status = "PASSED";
    for child in case.children().filter(roxmltree::Node::is_element) {
        match child.tag_name().name() {
            "error" => return "ERROR",
            "failure" => status = "FAILED",
            "skipped" if status == "PASSED" => status = "SKIPPED",
            _ => {}
        }
    }
    status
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

    fn runner_output(status_success: bool, data: Value) -> ProcessOutput {
        ProcessOutput {
            status_success,
            status: if status_success { "0" } else { "3" }.into(),
            stdout: json!({
                "command": "test", "ok": status_success, "data": data,
                "steps": [{"name":"test","status":"succeeded"}],
            })
            .to_string(),
            stderr: String::new(),
            timed_out: false,
            cancelled: false,
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_had_invalid_utf8: false,
            stderr_had_invalid_utf8: false,
        }
    }

    fn prepare_call(root: &std::path::Path, scope: Value) -> PreparedYaxunit {
        std::fs::write(root.join(CONFIG_NAME), "format: DESIGNER\nsource-set: []\n").unwrap();
        let request = InvocationRequest::new(
            ToolIdentity::Run,
            json!({
                "op": OP, "dryRun": false,
                "args": {"infobase":"qa", "sourceSet":"Tests", "scope":scope,
                         "debugUrl":"http://127.0.0.1:1550"}
            }),
            root.to_str().unwrap(),
            0,
        )
        .unwrap();
        parse(&request, request.arguments()).unwrap()
    }

    #[test]
    fn test_selection_does_not_prepare_sources_or_launch_the_platform_in_preview() {
        for scope in [
            json!({"mode":"all"}),
            json!({"mode":"module","module":"Обмен"}),
            json!({"mode":"procedure","module":"Обмен","name":"Загрузка"}),
            json!({"mode":"rerun","tests":["Обмен.Загрузка"]}),
        ] {
            let workspace = tempfile::tempdir().unwrap();
            let mut test = prepare_call(workspace.path(), scope.clone());
            assert_eq!(test.argv[5..8], ["test", "yaxunit", "--full"]);
            assert!(!test
                .argv
                .iter()
                .any(|arg| arg == "push" || arg == "--source-history-stdio" || arg == "--dry-run"));
            test.dry_run = true;
            let preview = test.execute(CancellationToken::new());
            assert!(preview.ok && preview.changed.is_empty(), "{preview:?}");
            let data = preview.data.unwrap();
            assert_eq!(data["dryRun"], true);
            assert_eq!(data["providerDispatched"], false);
            assert_eq!(data["infobase"], "qa");
            assert_eq!(data["sourceSet"], "Tests");
            assert_eq!(data["scope"], scope);
            assert!(data["steps"].as_array().unwrap().is_empty());
            assert!(!data.to_string().contains("127.0.0.1"));
        }
    }

    /// rule: INV.RUNTIME.RUNNER-MUTATION-CANCELLATION
    #[test]
    fn test_on_an_existing_infobase_can_be_cancelled_before_and_after_dispatch() {
        let workspace = tempfile::tempdir().unwrap();
        let test = prepare_call(workspace.path(), json!({"mode":"all"}));
        let command = |test: &PreparedYaxunit, token: &CancellationToken| {
            test.command("v8-runner".into(), token.clone()).cancellation
        };
        let early = CancellationToken::new();
        let dispatch = command(&test, &early);
        early.cancel();
        assert!(dispatch.is_cancelled());
        let refusal = test.execute(early.clone());
        assert!(!refusal.ok);
        assert_eq!(refusal.diagnostics[0]["code"], "cancelled");
        assert!(!early.protected_process_started());

        let late = CancellationToken::new();
        let (_, child) = command(&test, &late).spawn_with_gate(|| Ok(())).unwrap();
        late.cancel();
        assert!(!late.protected_process_started());
        assert!(child.is_cancelled());
    }

    fn passing_report(names: &[&str]) -> Value {
        let cases = names.iter().map(|name| json!({
            "name":name, "class_name":format!("Suite.{name}"), "status":"PASSED", "duration_ms":8
        })).collect::<Vec<_>>();
        json!({
            "summary":{"total":cases.len(),"passed":cases.len(),"failed":0,"skipped":0,"errors":0},
            "suites":[{"name":"Suite", "context":"Сервер", "cases":cases, "duration_ms":8}],
            "extracted_errors":[]
        })
    }

    #[test]
    fn green_all_and_rerun_keep_the_named_json_cases_after_cleanup() {
        let workspace = tempfile::tempdir().unwrap();
        for (scope, selector, names) in [
            (
                json!({"mode":"all"}),
                vec!["all"],
                vec!["First", "Second", "Third"],
            ),
            (
                json!({"mode":"rerun","tests":["Suite.Second.Сервер"]}),
                vec!["rerun", "--test", "Suite.Second.Сервер"],
                vec!["Second"],
            ),
        ] {
            let invocation = prepare_call(workspace.path(), scope);
            assert!(invocation.argv.iter().any(|arg| arg == "--full"));
            assert!(invocation
                .argv
                .windows(2)
                .any(|args| args == ["--debug", "http://127.0.0.1:1550"]));
            assert_eq!(&invocation.argv[12..], selector);
            let report = passing_report(&names);
            let result = invocation.result(&runner_output(true, json!({"report":report})));
            assert!(result.ok, "{result:#?}");
            let data = result.data.unwrap();
            assert_eq!(data["result"]["report"], report);
            assert_eq!(data["junit"], Value::Null);
            assert!(!workspace
                .path()
                .join(".build/v8-runner/temp/yaxunit/runs")
                .exists());
        }
    }

    #[test]
    fn green_reports_reject_missing_cases_bad_counts_and_truncated_output() {
        let workspace = tempfile::tempdir().unwrap();
        let invocation = prepare_call(workspace.path(), json!({"mode":"all"}));
        let mut short = passing_report(&["First", "Second", "Third"]);
        short["suites"][0]["cases"].as_array_mut().unwrap().pop();
        let mut unnamed = passing_report(&["First", ""]);
        unnamed["suites"][0]["cases"][1]
            .as_object_mut()
            .unwrap()
            .remove("name");
        let mut mixed_summary = passing_report(&["First", "Second"]);
        mixed_summary["suites"][0]["cases"][1]["status"] = json!("SKIPPED");
        let mut inconsistent = passing_report(&["First"]);
        inconsistent["suites"][0]["cases"][0]["status"] = json!("ERROR");
        for report in [
            short,
            unnamed,
            mixed_summary,
            inconsistent,
            passing_report(&[]),
            Value::Null,
        ] {
            let result = invocation.result(&runner_output(true, json!({"report":report})));
            assert!(!result.ok, "{report:#}");
            assert_eq!(result.diagnostics[0]["code"], "invalid_result");
        }
        let mut truncated = runner_output(true, json!({"report":passing_report(&["First"])}));
        truncated.stdout_truncated = true;
        let result = invocation.result(&truncated);
        assert!(!result.ok);
        assert_eq!(result.diagnostics[0]["code"], "invalid_result");

        let mut skipped = passing_report(&["First", "Second"]);
        skipped["summary"]["passed"] = json!(1);
        skipped["summary"]["skipped"] = json!(1);
        skipped["suites"][0]["cases"][1]["status"] = json!("SKIPPED");
        let accepted = invocation.result(&runner_output(true, json!({"report":skipped})));
        assert!(accepted.ok, "{accepted:#?}");
        assert_eq!(accepted.data.unwrap()["result"]["report"], skipped);
    }

    #[test]
    fn failing_yaxunit_reads_only_the_configured_project_local_run() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let invocation = PreparedYaxunit {
            scope: json!({"mode":"all"}),
            root: root.to_owned(),
            infobase: "qa".into(),
            source_set: "Tests".into(),
            dry_run: false,
            argv: vec![],
        };
        let retained = |work: &std::path::Path, id: &str| {
            let run = work.join("temp/yaxunit/runs").join(id);
            std::fs::create_dir_all(&run).unwrap();
            let report = run.join("report.xml");
            std::fs::write(&report, id).unwrap();
            json!({"run_dir":run,"junit_xml":report})
        };
        let base = retained(&root.join(".build"), "base");
        let local = retained(&root.join("local work"), "override");
        let other = retained(&root.join("local work"), "other");
        std::fs::write(root.join(CONFIG_NAME), "workPath: .build\n").unwrap();
        assert_eq!(invocation.read_junit(&base).as_deref(), Ok("base"));
        assert!(invocation.read_junit(&local).is_err());
        let configure = |path: &std::path::Path| {
            std::fs::write(
                root.join(LOCAL_CONFIG_NAME),
                json!({"workPath":path}).to_string(),
            )
            .unwrap()
        };
        configure(&root.join("local work"));
        assert_eq!(invocation.read_junit(&local).as_deref(), Ok("override"));
        assert!(invocation.read_junit(&base).is_err());
        assert!(invocation
            .read_junit(&json!({
                "run_dir":local["run_dir"], "junit_xml":other["junit_xml"]
            }))
            .is_err());
        let outside = tempfile::tempdir().unwrap();
        let foreign = retained(outside.path(), "foreign");
        configure(outside.path());
        assert!(invocation.read_junit(&foreign).is_err());
    }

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
            scope: json!({"mode":"all"}),
            root: workspace.path().to_owned(),
            infobase: "qa".into(),
            source_set: "Tests".into(),
            dry_run: false,
            argv: vec![],
        };
        let report = json!({
            "summary": {"total":3, "passed":1, "failed":1, "errors":1, "skipped":0},
            "suites": [{"cases":[{"name":"pass","status":"PASSED"},{"name":"fail","status":"FAILED"},{"name":"error","status":"ERROR"}]}],
        });
        let result = invocation.result(&ProcessOutput {
            status_success: false,
            status: "3".into(),
            stdout: json!({
                "command":"test", "ok":false, "error":{"code":"runtime_failure"},
                "steps":[{"name":"test","status":"succeeded"}],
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

        std::fs::remove_file(&junit_path).unwrap();
        let result = invocation.result(&runner_output(
            false,
            json!({
                "error_kind":"test_failures", "report":report,
                "retained_paths":{"run_dir":run,"junit_xml":junit_path},
            }),
        ));
        assert!(!result.ok);
        assert_eq!(result.diagnostics[0]["code"], "invalid_result");
    }

    fn one_failure() -> Value {
        json!({"summary":{"total":1,"passed":0,"skipped":0,"failed":1,"errors":0},
               "suites":[{"cases":[{"name":"X","status":"FAILED"}]}]})
    }

    #[test]
    fn mixed_reports_require_named_cases_matching_all_counts_and_exit_status() {
        let report = one_failure();
        assert!(complete_report(&report, true));
        assert!(!complete_report(&report, false));
        for field in ["total", "passed", "skipped", "failed", "errors"] {
            let mut bad = report.clone();
            bad["summary"][field] = json!(2);
            assert!(!complete_report(&bad, true));
        }
        for (field, value) in [("name", " "), ("status", "UNKNOWN")] {
            let mut bad = report.clone();
            bad["suites"][0]["cases"][0][field] = json!(value);
            assert!(!complete_report(&bad, true));
        }
        let project = tempfile::tempdir().unwrap();
        let invocation = prepare_call(project.path(), json!({"mode":"all"}));
        for success in [true, false] {
            let result = invocation.result(&runner_output(
                success,
                json!({
                    "error_kind":"test_failures", "report":passing_report(&["X"])
                }),
            ));
            assert_eq!(result.diagnostics[0]["code"], "invalid_result");
        }
    }

    #[test]
    fn junit_matches_duplicate_cases_per_suite_regardless_of_order() {
        let report = json!({"suites":[
            {"name":"A","cases":[{"name":"X","status":"ERROR"},{"name":"X","status":"ERROR"}]},
            {"name":"B","cases":[{"name":"X","status":"FAILED"}]}
        ]});
        let xml = r#"<testsuites><testsuite name="B"><testcase name="X"><failure><error/></failure></testcase>
            <testsuite name="A"><testcase name="X"><error/><failure/><skipped/></testcase>
            <testcase name="X"><error/></testcase></testsuite></testsuite></testsuites>"#;
        assert!(compare_junit(&report, xml).is_ok());
        for bad in [
            xml.replace("name=\"B\"", "name=\"A\""),
            xml.replace("<testcase name=\"X\"><error/></testcase>", ""),
            xml.replace("<error/>", "<skipped/>"),
            "<testsuite>".into(),
            "<testsuite/>".into(),
        ] {
            assert!(compare_junit(&report, &bad).is_err());
        }
    }

    #[test]
    fn large_full_output_uses_the_result_budget_only_for_stdout_and_junit() {
        let project = tempfile::tempdir().unwrap();
        let invocation = prepare_call(project.path(), json!({"mode":"all"}));
        let cmd = invocation.command("runner".into(), CancellationToken::new());
        assert_eq!(
            cmd.capture_limits,
            Some((MAX_CANONICAL_RESULT_BYTES, RUNNER_OUTPUT_LIMIT))
        );

        let run = project
            .path()
            .join(".build/v8-runner/temp/yaxunit/runs/one");
        std::fs::create_dir_all(&run).unwrap();
        let file = run.join("report.xml");
        let output = runner_output(
            false,
            json!({
                "error_kind":"test_failures","report":one_failure(),
                "retained_paths":{"run_dir":run,"junit_xml":file}
            }),
        );
        let mut xml =
            r#"<testsuite><testcase name="X"><failure/></testcase></testsuite>"#.to_owned();
        xml.push_str(&" ".repeat(MAX_CANONICAL_RESULT_BYTES - xml.len()));
        assert_eq!(xml.len(), MAX_CANONICAL_RESULT_BYTES);
        std::fs::write(&file, &xml).unwrap();
        let result = invocation.result(&output);
        assert!(result.ok, "{}", result.summary);
        assert_eq!(result.data.unwrap()["junit"], xml);

        let oversized = format!("{}я", &xml[..xml.len() - 1]);
        std::fs::write(&file, oversized).unwrap();
        let result = invocation.result(&output);
        assert!(!result.ok);
        assert!(result.summary.contains("JUnit") && result.summary.contains("exceeds"));
    }

    #[test]
    fn unreadable_junit_keeps_safe_diagnostics_without_exposing_process_data() {
        let project = tempfile::tempdir().unwrap();
        let invocation = prepare_call(project.path(), json!({"mode":"all"}));
        let run = project
            .path()
            .join(".build/v8-runner/temp/yaxunit/runs/private-path");
        std::fs::create_dir_all(&run).unwrap();
        let file = run.join("report.xml");
        let mut output = runner_output(false, json!({}));
        output.stdout = json!({
            "command":"test","ok":false,"error":{"code":"runtime_failure"},
            "steps":[0, null, {}, {"name":"test","status":"succeeded","token":"hidden-step","artifacts":{"path":file}}],
            "warnings":["mixed run", "password=hidden-warning", file],
            "data":{"error_kind":"test_failures","diagnostics":["test failed","secret=hidden-note",file],
                    "execution":{"artifacts":{"root_dir":run}},"report":one_failure(),
                    "retained_paths":{"run_dir":run,"junit_xml":file}}
        }).to_string();
        output.stderr = "hidden-stderr".into();

        for (content, cause) in [
            (None, "unavailable"),
            (Some("\u{feff}  ".as_bytes()), "empty"),
            (Some(&[0xff][..]), "UTF-8"),
        ] {
            if let Some(bytes) = content {
                std::fs::write(&file, bytes).unwrap();
            }
            let result = invocation.result(&output);
            assert!(!result.ok);
            assert_eq!(result.diagnostics[0]["code"], "invalid_result");
            assert!(
                result.summary.contains("JUnit") && result.summary.contains(cause),
                "{}",
                result.summary
            );
            let wire = serde_json::to_string(&result).unwrap();
            assert!(!wire.contains("hidden-") && !wire.contains("private-path"));
            let data = result.data.unwrap();
            assert_eq!(data["steps"].as_array().unwrap().len(), 1);
            assert_eq!(data["steps"][0]["name"], "test");
            assert_eq!(data["warnings"][0], "mixed run");
            assert_eq!(data["result"]["diagnostics"][0], "test failed");
            assert_eq!(data["runnerCode"], "runtime_failure");
            assert!(data["junit"].is_null());
        }
    }

    #[test]
    fn capture_json_and_envelope_refusals_identify_the_failing_stage() {
        let project = tempfile::tempdir().unwrap();
        let invocation = prepare_call(project.path(), json!({"mode":"all"}));
        let mut output = runner_output(false, json!({"error_kind":"test_setup_failed"}));
        assert_eq!(
            invocation.result(&output).diagnostics[0]["code"],
            "provider_failed"
        );
        let check = |out: &ProcessOutput, cause: &str| {
            let result = invocation.result(out);
            assert!(!result.ok);
            assert_eq!(result.diagnostics[0]["code"], "invalid_result");
            assert!(result.summary.contains(cause), "{}", result.summary);
            assert!(result.diagnostics[0]["message"]
                .as_str()
                .unwrap()
                .contains(cause));
        };

        output.status_success = true;
        check(&output, "status");
        output.stdout = r#"{"command":"push","ok":true}"#.into();
        check(&output, "command");
        output.stdout = "{".into();
        check(&output, "JSON");
        output.stdout_had_invalid_utf8 = true;
        check(&output, "UTF-8");
        output.stdout_truncated = true;
        check(&output, "truncated");

        output.timed_out = true;
        assert_eq!(
            invocation.result(&output).diagnostics[0]["code"],
            "deadline_exceeded"
        );
        output.cancelled = true;
        assert_eq!(
            invocation.result(&output).diagnostics[0]["code"],
            "cancelled"
        );
    }
}
