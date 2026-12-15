use super::*;
use serde_json::json;
use std::sync::Mutex;
use unica_process::{runner::ProcessStreamOutput, ProcessLineReply};
use unica_work_control::cancellation::CancellationToken;

struct Script {
    frames: Vec<Value>,
    replies: Mutex<Vec<Vec<u8>>>,
    calls: Mutex<Vec<Vec<String>>>,
    success: bool,
}

impl ProcessRunner for Script {
    fn run(&self, _: &ProcessCommand) -> Result<ProcessOutput, String> {
        panic!("history requires live stdin, never replay the command")
    }

    fn run_jsonl_staged(
        &self,
        command: &ProcessCommand,
        _: usize,
        consumer: &mut dyn JsonlConsumer,
    ) -> Result<ProcessOutput, ProcessStreamFailure> {
        self.calls.lock().unwrap().push(command.args.clone());
        for frame in &self.frames {
            match consumer.on_line(&serde_json::to_vec(frame).unwrap()) {
                ProcessLineReply::Reply(bytes) => self.replies.lock().unwrap().push(bytes),
                ProcessLineReply::Continue => (),
                other => panic!("unexpected reply {other:?}"),
            }
            if frame["event"] == "step" && command.cancellation.observes_task_progress() {
                assert_eq!(
                    command.cancellation.task_progress().unwrap().1["stepIndex"],
                    frame["step_index"]
                );
            }
        }
        Ok(consumer.finish(ProcessStreamOutput {
            status_success: self.success,
            status: "exit".into(),
            stderr: String::new(),
            timed_out: false,
            cancelled: false,
            stopped_by_consumer: false,
            line_error: None,
        }))
    }
}

fn command(observe: bool) -> ProcessCommand {
    let cancellation = CancellationToken::new();
    ProcessCommand {
        program: "v8-runner".into(),
        args: ["--json-message", "push", "main"]
            .map(String::from)
            .to_vec(),
        cwd: ".".into(),
        env: vec![],
        env_remove: vec![],
        capture_limits: None,
        timeout: None,
        cancellation: if observe {
            cancellation.with_task_progress()
        } else {
            cancellation
        },
    }
}

fn script(frames: Vec<Value>) -> Script {
    Script {
        frames,
        replies: Mutex::default(),
        calls: Mutex::default(),
        success: true,
    }
}

fn request(nonce: &str, set: &str) -> Value {
    json!({"version":1,"phase":"request","nonce":nonce,"binding":format!("private-{set}"),
           "source_set":set,"position":null})
}

fn terminal() -> Value {
    json!({"version":1,"phase":"terminal","analyses":[],
           "result":{"command":"push","ok":true,"data":{"provider_dispatched":false}}})
}

/// rule: CTR.WIRE.PROVIDER-INDEPENDENT-SURFACE
#[test]
fn project_history_exchanges_requests_before_terminal_with_or_without_progress() {
    for observe in [false, true] {
        let mut second = request("b", "Тесты");
        second["position"] = json!({"epoch":"previous","number":42});
        let runner = script(vec![
            request("a", "main"),
            json!({"version":2,"event":"step","phase":"load","set":"main","step_index":1,
                   "step_count":1,"command":"push","at":"2026-12-15T09:00:00Z"}),
            second,
            json!({"version":2,"event":"agent","agent_type":"log","text":"private",
                   "command":"push","at":"2026-12-15T09:00:01Z"}),
            terminal(),
        ]);
        let output = run_source_with(&runner, command(observe), true, true).unwrap();
        assert!(!output.stdout_truncated);
        assert_eq!(
            serde_json::from_str::<Value>(&output.stdout).unwrap(),
            terminal()["result"]
        );
        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].ends_with(&["push".into(), PROJECT.into(), "main".into()]));
        assert!(calls[0].windows(2).any(|w| w == ["--events", "-"]));
        let replies = runner.replies.lock().unwrap();
        assert_eq!(replies.len(), 2);
        for (reply, (nonce, set)) in replies.iter().zip([("a", "main"), ("b", "Тесты")]) {
            assert_eq!(reply.last(), Some(&b'\n'));
            let data: Value = serde_json::from_slice(reply).unwrap();
            assert_eq!(data["nonce"], nonce);
            assert_eq!(data["binding"], format!("private-{set}"));
            assert_eq!(data["complete"], false);
            assert_eq!(data["events"], json!([]));
            assert_eq!(data["from"], data["to"]);
            assert_ne!(data["epoch"], "previous");
        }
    }
}
#[test]
fn progress_retry_and_cancellation_do_not_replace_the_runner_answer() {
    let mut cmd = command(true);
    let token = cmd.cancellation.clone();
    cmd.cancellation = token.protect_process_on_spawn();
    let step = json!({"version":2,"event":"step","at":"2026-12-15T09:00:00Z",
        "command":"push","phase":"update_db","step_index":1,"step_count":2,"set":"main"});
    let mut retry = step.clone();
    retry["step_index"] = json!(2);
    retry["retry_of_step_index"] = json!(1);
    let runner = script(vec![
        step,
        request("n", "main"),
        retry,
        json!({"version":2,"event":"cancel","at":"2026-12-15T09:00:01Z",
            "command":"push","reason":"cancelled"}),
        terminal(),
    ]);
    let output = run_source_with(&runner, cmd, true, true).unwrap();
    assert_eq!(token.task_progress().unwrap().1["retryOfStepIndex"], 1);
    assert_eq!(
        serde_json::from_str::<Value>(&output.stdout).unwrap(),
        terminal()["result"]
    );
    assert_eq!(runner.replies.lock().unwrap().len(), 1);
    assert_eq!(runner.calls.lock().unwrap().len(), 1);
}

#[test]
fn lost_or_conflicting_answers_do_not_repeat_the_operation() {
    let mut wrong = terminal();
    wrong["result"]["command"] = json!("test");
    let mut bad_request = request("n", "main");
    bad_request["position"] = json!({"number":8});
    let mut bad_terminal = terminal();
    bad_terminal["analyses"] = Value::Null;
    for frames in [
        vec![],
        vec![request("a", "main")],
        vec![terminal(), terminal()],
        vec![terminal(), request("late", "main")],
        vec![wrong],
        vec![bad_terminal],
        vec![terminal()["result"].clone()],
        vec![bad_request, terminal()],
        vec![
            json!({"version":2,"phase":"request","binding":"a","nonce":"n"}),
            terminal(),
        ],
        vec![
            json!({"version":1,"phase":"request","nonce":"n","binding":"a","source_set":"main"}),
            terminal(),
        ],
    ] {
        let runner = script(frames);
        let output = run_source_with(&runner, command(false), true, true).unwrap();
        assert!(
            output.stdout_truncated && output.stdout.is_empty(),
            "{output:?}"
        );
        assert_eq!(runner.calls.lock().unwrap().len(), 1);
        assert!(runner.replies.lock().unwrap().len() <= 1);
    }
    let mut runner = script(vec![terminal()]);
    runner.success = false;
    let output = run_source_with(&runner, command(false), true, true).unwrap();
    assert!(output.stdout_truncated && output.stdout.is_empty());
    assert_eq!(runner.calls.lock().unwrap().len(), 1);
}

#[test]
fn reply_limit_counts_encoded_bytes_and_never_clips_the_binding() {
    let exchange = |suffix: &str| {
        let runner = script(vec![request("n", suffix), terminal()]);
        let output = run_source_with(&runner, command(false), false, true).unwrap();
        let replies = runner.replies.into_inner().unwrap();
        (output, replies)
    };
    let overhead = exchange("я").1[0].len() - "я".len();
    let remaining = STREAM_REPLY_LIMIT - overhead;
    let set = "я".repeat(remaining / 2) + &"x".repeat(remaining % 2);
    let (output, replies) = exchange(&set);
    assert!(!output.stdout_truncated);
    assert_eq!(replies[0].len(), STREAM_REPLY_LIMIT);
    assert_eq!(replies[0].last(), Some(&b'\n'));
    let (output, replies) = exchange(&format!("{set}x"));
    assert!(!output.stdout_truncated);
    let reply: Value = serde_json::from_slice(&replies[0]).unwrap();
    assert_eq!(reply["binding"], format!("private-{set}x"));
    assert_eq!(reply["complete"], false);
    assert!(replies[0].len() <= STREAM_REPLY_LIMIT);
    let (output, replies) = exchange(&format!("{set}xxxxxxxxxx"));
    assert!(output.stdout_truncated && replies.is_empty());
}

#[test]
fn yaxunit_keeps_one_preparation_and_the_report_on_a_failed_test() {
    use unica_coder::infrastructure::daemon_adapters::runtime::{yaxunit_argv, YaxunitScope};
    let mut cmd = command(true);
    cmd.args = yaxunit_argv(
        "v8project.yaml".as_ref(),
        "qa",
        "Tests",
        &YaxunitScope::All,
        None,
    )
    .unwrap();
    let mut end = terminal();
    end["result"] = json!({"command":"test","ok":false,"data":{"error_kind":"test_failures",
        "report":{"summary":{"failed":1}}}});
    let mut runner = script(vec![
        request("a", "main"),
        request("b", "Tests"),
        end.clone(),
    ]);
    runner.success = false;
    let result = run_source_with(&runner, cmd, true, true).unwrap();
    assert!(!result.status_success && !result.stdout_truncated);
    assert_eq!(
        serde_json::from_str::<Value>(&result.stdout).unwrap(),
        end["result"]
    );
    assert_eq!(runner.replies.lock().unwrap().len(), 2);
    let calls = runner.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].ends_with(
        &[
            "--infobase",
            "qa",
            "--json-message",
            "test",
            PROJECT,
            "yaxunit",
            "--full",
            "--source-set",
            "Tests",
            "all"
        ]
        .map(String::from)
    ));
}

#[test]
fn old_bundle_and_test_without_preparation_keep_their_original_protocol() {
    struct Plain;
    impl ProcessRunner for Plain {
        fn run(&self, cmd: &ProcessCommand) -> Result<ProcessOutput, String> {
            assert!(!cmd.args.iter().any(|item| item == PROJECT));
            let mut stdout = String::new();
            if cmd.args.iter().any(|item| item == "--events") {
                stdout.push_str(
                    "{\"version\":1,\"event\":\"step\",\"step_index\":1,\"phase\":\"load\"}\n",
                );
            }
            stdout.push_str(&terminal()["result"].to_string());
            Ok(ProcessOutput {
                status_success: true,
                status: "0".into(),
                stdout,
                stderr: String::new(),
                timed_out: false,
                cancelled: false,
                stdout_truncated: false,
                stderr_truncated: false,
                stdout_had_invalid_utf8: false,
                stderr_had_invalid_utf8: false,
            })
        }
    }
    for observe in [false, true] {
        let cmd = command(observe);
        let token = cmd.cancellation.clone();
        let output = run_source_with(&Plain, cmd, true, false).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&output.stdout).unwrap(),
            terminal()["result"]
        );
        assert_eq!(token.task_progress().is_some(), observe);
        let mut cmd = command(observe);
        cmd.args = ["--json-message", "test", "--no-push", "yaxunit", "all"]
            .map(String::from)
            .to_vec();
        assert!(
            run_source_with(&Plain, cmd, true, true)
                .unwrap()
                .status_success
        );
    }
}
