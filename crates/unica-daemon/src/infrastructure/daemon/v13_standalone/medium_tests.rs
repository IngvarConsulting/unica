use super::super::v13_client_run::{prepare, Preparation, PreparedTerminalRun};
use super::*;
use std::cell::RefCell;
use std::fs;
use unica_execution::invocation_store::ToolIdentity;
use unica_work_control::cancellation::FactualOutcomeAuthority;

const LOCAL: &str = "v8project.local.yaml";
const MANAGED: &str = "infobases:\n  origin:\n    standalone:\n      managed:\n        name: demo\n        db-path: ib\n";
const ADDRESS: &str = "http://127.0.0.1:8083/";

fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join(CONFIG_NAME),
        "workPath: work\nformat: DESIGNER\n",
    )
    .unwrap();
    fs::write(dir.path().join(LOCAL), MANAGED).unwrap();
    dir
}

fn request(root: &Path, args: Value) -> InvocationRequest {
    InvocationRequest::new(ToolIdentity::Run, args, root.to_string_lossy(), 7000).unwrap()
}

struct Provider {
    response: Value,
    calls: RefCell<Vec<Vec<String>>>,
    cancel_on_reply: bool,
}

impl ProcessRunner for Provider {
    fn run(&self, command: &ProcessCommand) -> Result<ProcessOutput, String> {
        self.calls.borrow_mut().push(command.args.clone());
        if self.cancel_on_reply {
            command.cancellation.cancel();
        }
        Ok(ProcessOutput {
            status_success: self.response["ok"] == true,
            status: "fixture".into(),
            stdout: self.response.to_string(),
            stderr: "/secret/password".into(),
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_had_invalid_utf8: false,
            stderr_had_invalid_utf8: false,
            timed_out: false,
            cancelled: false,
        })
    }
}

fn provider(subcommand: &str, action: &str) -> Provider {
    Provider {
        response: json!({"command":format!("standalone {subcommand}"),"ok":true,"warnings":["/secret/log"],
            "data":{"ok":true,"action":action,"infobase":"origin","state":"started_by_this_copy",
                "ready":true,"http_ready":true,"pid":79,"http":ADDRESS,"connection":"secret",
                "gate":"secret","data_dir":"/secret/data","log_path":"/secret/log","diagnostics":[{"path":"/secret/log"}]}}),
        calls: RefCell::default(),
        cancel_on_reply: false,
    }
}

fn invoke(root: &Path, args: Value, runner: &Provider, cancel: CancellationToken) -> DomainResult {
    let Preparation::Ready(op) = prepare(&request(root, args)) else {
        panic!("standalone not routed")
    };
    let PreparedTerminalRun::Standalone(prepared) = op.as_ref() else {
        panic!("wrong handler")
    };
    let result = prepared.invoke(Path::new("runner"), runner, cancel);
    assert!(!format!("{result:?}").contains("secret"));
    result
}

#[test]
fn rejects_untyped_input_before_dispatch() {
    let project = project();
    for args in [
        json!({"op":START}),
        json!({"op":STOP,"dryRun":"false"}),
        json!({"op":STATUS,"dryRun":false}),
        json!({"op":START,"dryRun":false,"args":{"debug":"true"}}),
        json!({"op":RESTART,"dryRun":false,"args":{"debug":null}}),
        json!({"op":STOP,"dryRun":true,"args":{"debug":false}}),
        json!({"op":STATUS,"args":{"debug":true}}),
        json!({"op":STATUS,"args":[]}),
        json!({"op":START,"dryRun":true,"args":{"open":true}}),
        json!({"op":STATUS,"infobase":"other"}),
        json!({"op":STATUS,"ifRev":""}),
    ] {
        let Preparation::Rejected(refusal) = prepare(&request(project.path(), args)) else {
            panic!("invalid request accepted")
        };
        assert_eq!(refusal.diagnostics[0]["code"], "bad_value");
    }
}

#[test]
fn wrong_target_and_early_cancellation_do_not_dispatch() {
    let project = project();
    let runner = provider("start", "started");
    let args = json!({"op":START,"dryRun":false});
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = invoke(project.path(), args.clone(), &runner, cancel);
    assert_eq!(result.diagnostics[0]["code"], "cancelled");
    for origin in [
        "{connection: file}",
        "{standalone: {gate: secret}}",
        "{standalone: {managed: {name: demo}}}",
        "{standalone: {managed: {db-path: ib}}, connection: secret}",
        "{standalone: {managed: {db-path: ib}}, dbms: {name: other}}",
        "{standalone: {managed: {db-path: ib}, gate: secret}}",
    ] {
        fs::write(
            project.path().join(LOCAL),
            format!("infobases:\n  origin: {origin}\n"),
        )
        .unwrap();
        let result = invoke(
            project.path(),
            args.clone(),
            &runner,
            CancellationToken::new(),
        );
        assert_eq!(result.diagnostics[0]["code"], "invalid_state");
    }
    assert!(runner.calls.borrow().is_empty());
}

#[test]
fn preview_and_status_leave_both_yaml_files_without_platform_unchanged() {
    let project = project();
    let root = project.path();
    let base = fs::read(root.join(CONFIG_NAME)).unwrap();
    for (op, action) in [
        (START, "planned"),
        (RESTART, "planned"),
        (STOP, "planned"),
        (STATUS, "reported"),
    ] {
        let subcommand = op.split_once('.').unwrap().1;
        let mut runner = provider(subcommand, action);
        let mut args = json!({"op":op});
        if op != STATUS {
            args["dryRun"] = json!(true);
            runner.response["data"]["ready"] = json!(false);
            runner.response["data"]["http_ready"] = json!(false);
            runner.response["data"]["debug_url"] = json!("http://127.0.0.1:6666");
        }
        let result = invoke(root, args, &runner, CancellationToken::new());
        assert!(result.ok && result.changed.is_empty(), "{result:?}");
        let data = result.data.unwrap();
        assert_eq!(data["url"].is_string(), op == STATUS);
        assert!(data.get("debugUrl").is_none());
        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            &calls[0][2..7],
            [
                "--infobase",
                "origin",
                "--json-message",
                "standalone",
                subcommand
            ]
        );
        assert_eq!(
            calls[0].get(7).map(String::as_str),
            (op != STATUS).then_some("--dry-run")
        );
        assert_eq!(fs::read(root.join(CONFIG_NAME)).unwrap(), base);
        assert_eq!(fs::read_to_string(root.join(LOCAL)).unwrap(), MANAGED);
    }
}

#[test]
fn lifecycle_preserves_debug_choice_and_reports_only_verified_public_fields() {
    let project = project();
    for (op, action, debug, flag) in [
        (START, "started", Some(true), Some("--debug")),
        (START, "already_running", None, None),
        (RESTART, "started", Some(false), Some("--no-debug")),
        (RESTART, "started", None, None),
        (STOP, "stopped", None, None),
    ] {
        let mut args = json!({"op":op,"infobase":"origin","dryRun":false});
        if let Some(debug) = debug {
            args["args"] = json!({"debug":debug});
        }
        let mut runner = provider(op.split_once('.').unwrap().1, action);
        let data = &mut runner.response["data"];
        if op == STOP {
            *data = json!({"ok":true,"infobase":"origin","action":"stopped","state":"not_running","ready":false,"http_ready":false,"stopped_pid":78});
        }
        if op == RESTART {
            data["stopped_pid"] = json!(78);
        }
        if op == START {
            data["debug_url"] = json!("http://127.0.0.1:8888");
        }
        runner.cancel_on_reply = true;
        let cancel = CancellationToken::new();
        let result = invoke(project.path(), args, &runner, cancel.clone());
        assert!(result.ok, "{result:?}");
        assert_eq!(
            cancel.factual_outcome_authority(),
            FactualOutcomeAuthority::AnsweredInterrupt
        );
        assert_eq!(result.changed.is_empty(), action == "already_running");
        let data = result.data.unwrap();
        assert_eq!(data["action"], action);
        assert_eq!(data["op"], op);
        assert_eq!(data["ready"], op != STOP);
        assert_eq!(data["httpReady"], op != STOP);
        if op != STOP {
            assert_eq!(data["url"], ADDRESS);
            assert_eq!(data["pid"], 79);
        }
        if op == START {
            assert_eq!(data["debugUrl"], "http://127.0.0.1:8888");
        } else {
            assert_eq!(data["stoppedPid"], 78);
        }
        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].get(7).map(String::as_str), flag);
        assert_eq!(calls[0].len(), 7 + usize::from(flag.is_some()));
    }
}

#[test]
fn http_readiness_is_independent_and_foreign_servers_are_never_advertised() {
    let dir = project();
    for (state, ready, http_ready) in [
        ("started_by_this_copy", true, false),
        ("started_by_this_copy", false, true),
        ("foreign", false, false),
    ] {
        let mut runner = provider("status", "reported");
        let body = &mut runner.response["data"];
        body["state"] = json!(state);
        body["ready"] = json!(ready);
        body["http_ready"] = json!(http_ready);
        if state == "foreign" {
            body["occupant_pid"] = body["pid"].take();
            body["debug_url"] = json!("http://127.0.0.1:8888");
        }
        let result = invoke(
            dir.path(),
            json!({"op":STATUS}),
            &runner,
            CancellationToken::new(),
        );
        assert!(result.ok, "{result:?}");
        let data = result.data.unwrap();
        assert_eq!(data["ready"], ready);
        assert_eq!(data["httpReady"], http_ready);
        assert_eq!(data["url"].is_string(), http_ready);
        assert_eq!(data["diagnostic"].is_string(), !http_ready);
        assert!(data.get("debugUrl").is_none());
        if state == "foreign" {
            assert_eq!(data["occupantPid"], 79);
        }
    }
}

#[test]
fn an_occupied_port_without_a_known_pid_still_reports_foreign() {
    let dir = project();
    for (command, action, args) in [
        ("status", "reported", json!({"op": STATUS})),
        (
            "stop",
            "nothing_to_stop",
            json!({"op": STOP, "dryRun": false}),
        ),
    ] {
        let mut runner = provider(command, action);
        runner.response["data"] = json!({
            "ok": true, "infobase": "origin", "action": action, "state": "foreign",
            "occupant_pid": 0, "http": ADDRESS, "ready": false, "http_ready": false
        });
        let result = invoke(dir.path(), args, &runner, CancellationToken::new());
        assert!(result.ok, "{result:?}");
        let data = result.data.unwrap();
        assert_eq!(data["state"], "foreign");
        assert!(data["diagnostic"].is_string());
        for hidden in ["pid", "occupantPid", "url", "debugUrl"] {
            assert!(data.get(hidden).is_none());
        }
    }
}

#[test]
fn target_mismatch_preserves_the_owned_pid_without_exposing_the_old_address() {
    let dir = project();
    let mut runner = provider("status", "reported");
    runner.response["ok"] = json!(false);
    runner.response["data"]["ok"] = json!(false);
    runner.response["error"] = json!({"code": "environment_unavailable", "message": "secret"});
    let result = invoke(
        dir.path(),
        json!({"op": STATUS}),
        &runner,
        CancellationToken::new(),
    );
    assert!(!result.ok);
    assert!(result.summary.contains("standalone.managed.db-path"));
    assert!(!format!("{result:?}").contains("secret"));
    let data = result.data.unwrap();
    assert_eq!(data["state"], "started_by_this_copy");
    assert_eq!(data["pid"], 79);
    for hidden in ["url", "debugUrl", "gate", "connection"] {
        assert!(data.get(hidden).is_none());
    }
}

#[test]
fn refusal_exposes_no_runner_text_or_foreign_address() {
    let dir = project();
    let mut runner = provider("restart", "reported");
    runner.response = json!({"ok":false,"command":"standalone restart",
        "error":{"message":"secret", "code":"workspace_busy", "layer":"secret"},
        "data":{"ok":false,"infobase":"origin","state":"foreign","occupant_pid":77,"http":ADDRESS,"debug_url":"secret"}});
    let result = invoke(
        dir.path(),
        json!({"op":RESTART,"dryRun":false}),
        &runner,
        CancellationToken::new(),
    );
    assert!(!result.ok);
    assert_eq!(result.diagnostics[0]["code"], "concurrent_change");
    assert_eq!(
        result.data.unwrap(),
        json!({"state":"foreign","occupantPid":77})
    );
}

#[test]
fn rejects_mismatched_receipts_and_untrusted_addresses() {
    let dir = project();
    for (field, invalid) in [
        ("/command", json!("standalone.status")),
        ("/data/infobase", json!("other")),
        ("/data/pid", json!("/secret/path")),
        ("/data/pid", json!(0)),
        ("/data/action", json!("planned")),
        ("/data/state", json!("foreign")),
        ("/data/http_ready", json!("yes")),
        ("/data/http", Value::Null),
        ("/data/http", json!("http://127.0.0.1:8083/secret")),
        ("/data/http", json!("http://127.0.0.1:8083/?secret")),
        ("/data/http", json!("http://127.0.0.1:8083/#secret")),
        ("/data/http", json!("http://secret@127.0.0.1:8083/")),
        ("/data/http", json!("http://127.0.0.1:8083@secret:90/")),
        ("/data/http", json!("http://127.0.0.1:0/")),
        ("/data/http", json!("http://127.0.0.1:65536/")),
        ("/data/http", json!("http://127.0.0.1:08083/")),
        ("/data/http", json!("http://localhost:8083/")),
        ("/data/http", json!("https://127.0.0.1:8083/")),
        ("/data/debug_url", json!("http://127.0.0.1:8083?secret")),
    ] {
        let mut runner = provider("status", "reported");
        runner.response["data"]["debug_url"] = Value::Null;
        *runner.response.pointer_mut(field).unwrap() = invalid;
        let result = invoke(
            dir.path(),
            json!({"op":STATUS}),
            &runner,
            CancellationToken::new(),
        );
        assert_eq!(result.diagnostics[0]["code"], "invalid_result", "{field}");
    }
}
