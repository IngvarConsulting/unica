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
                ProcessLineReply::Stream(line) => {
                    let mut bytes = Vec::new();
                    line.write_to(&mut bytes).unwrap();
                    self.replies.lock().unwrap().push(bytes);
                }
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

fn run_source_with(
    runner: &dyn ProcessRunner,
    cmd: ProcessCommand,
    live: bool,
) -> Result<ProcessOutput, ProcessStreamFailure> {
    run_source(runner, cmd, live, || {
        Cut::unavailable(
            ["main", "ext", "Tests", "Тесты"]
                .into_iter()
                .map(String::from)
                .chain(std::iter::once("я".repeat(5000)))
                .map(|name| (name.clone(), format!("C:/example/{name}"), "Push")),
        )
    })
}

fn script(mut frames: Vec<Value>) -> Script {
    let mut analyses = Vec::new();
    for frame in &mut frames {
        if frame["phase"] == "request" {
            analyses.push(json!({"binding":frame["binding"],"source_set":frame["source_set"],"mode":"scan","checked":null,"stored":null,"hashed":2,"reused":0}));
        } else if frame["phase"] == "terminal" && frame["analyses"] == json!([]) {
            frame["analyses"] = json!(analyses);
        }
    }
    Script {
        frames,
        replies: Mutex::default(),
        calls: Mutex::default(),
        success: true,
    }
}

fn request(nonce: &str, set: &str) -> Value {
    json!({"version":2,"phase":"request","nonce":nonce,"binding":format!("private-{set}"),
           "source_set":set,"root":format!("C:/example/{set}"),"scope":"Push","position":null})
}

fn terminal() -> Value {
    json!({"version":2,"phase":"terminal","analyses":[],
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
        let output = run_source_with(&runner, command(observe), true).unwrap();
        assert!(!output.stdout_truncated);
        assert_eq!(
            serde_json::from_str::<Value>(&output.stdout).unwrap(),
            terminal()["result"]
        );
        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].ends_with(&[
            "push".into(),
            "--source-history-stdio".into(),
            "main".into()
        ]));
        assert!(calls[0].windows(2).any(|w| w == ["--events", "-"]));
        let replies = runner.replies.lock().unwrap();
        assert_eq!(replies.len(), 2);
        for (reply, (nonce, set)) in replies.iter().zip([("a", "main"), ("b", "Тесты")]) {
            assert_eq!(reply.last(), Some(&b'\n'));
            let data: Value = serde_json::from_slice(reply).unwrap();
            assert_eq!(data["nonce"], nonce);
            assert_eq!(data["binding"], format!("private-{set}"));
            assert_eq!(
                data,
                json!({"version":2,"nonce":data["nonce"],"binding":format!("private-{set}"),"phase":"unavailable"})
            );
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
    let output = run_source_with(&runner, cmd, true).unwrap();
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
        let output = run_source_with(&runner, command(false), true).unwrap();
        assert!(
            output.stdout_truncated && output.stdout.is_empty(),
            "{output:?}"
        );
        assert_eq!(runner.calls.lock().unwrap().len(), 1);
        assert!(runner.replies.lock().unwrap().len() <= 1);
    }
    let mut runner = script(vec![terminal()]);
    runner.success = false;
    let output = run_source_with(&runner, command(false), true).unwrap();
    assert!(output.stdout_truncated && output.stdout.is_empty());
    assert_eq!(runner.calls.lock().unwrap().len(), 1);
}

#[test]
fn project_history_streams_large_identifiers_and_u64_without_clipping() {
    let set = "я".repeat(5000);
    let mut ask = request("n", &set);
    ask["position"] = json!({"epoch":"old","number":u64::MAX});
    let runner = script(vec![ask, terminal()]);
    let output = run_source_with(&runner, command(false), false).unwrap();
    assert!(!output.stdout_truncated);
    let replies = runner.replies.lock().unwrap();
    let reply: Value = serde_json::from_slice(&replies[0]).unwrap();
    assert_eq!(reply["binding"], format!("private-{set}"));
    assert_eq!(replies[0].last(), Some(&b'\n'));
}

#[test]
fn test_events_keep_the_report_without_any_source_request() {
    struct Plain;
    impl ProcessRunner for Plain {
        fn run(&self, cmd: &ProcessCommand) -> Result<ProcessOutput, String> {
            assert!(!cmd
                .args
                .iter()
                .any(|item| item == PROJECT || item == "push"));
            assert!(cmd.args.ends_with(
                &["test", "yaxunit", "--full", "--source-set", "Tests", "all"].map(String::from)
            ));
            let mut stdout = String::new();
            if cmd.args.iter().any(|item| item == "--events") {
                stdout.push_str(&json!({"version":2,"event":"step","phase":"test","command":"test","step_index":1,"step_count":1}).to_string());
                stdout.push('\n');
            }
            stdout.push_str(&json!({"command":"test","ok":false,"data":{"error_kind":"test_failures","report":{"summary":{"failed":1}}}}).to_string());
            Ok(ProcessOutput {
                status_success: false,
                status: "3".into(),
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
        let mut cmd = command(observe);
        cmd.args = unica_coder::infrastructure::daemon_adapters::runtime::yaxunit_argv(
            "v8project.yaml".as_ref(),
            "qa",
            "Tests",
            &unica_coder::infrastructure::daemon_adapters::runtime::YaxunitScope::All,
            None,
        )
        .unwrap();
        let result = run(&Plain, cmd, true).unwrap();
        assert!(!result.status_success && !result.stdout_truncated);
        assert_eq!(
            serde_json::from_str::<Value>(&result.stdout).unwrap()["data"]["report"]["summary"]
                ["failed"],
            1
        );
    }
}

#[test]
fn project_history_rejects_a_downgrade_and_duplicate_request_without_retry() {
    let mut legacy = request("a", "main");
    legacy["version"] = json!(1);
    for frames in [
        vec![legacy, terminal()],
        vec![request("a", "main"), request("a", "ext"), terminal()],
        vec![request("a", "main"), request("b", "main"), terminal()],
    ] {
        let runner = script(frames);
        let output = run_source_with(&runner, command(false), true).unwrap();
        assert!(output.stdout_truncated);
        assert_eq!(runner.calls.lock().unwrap().len(), 1);
        assert!(runner.replies.lock().unwrap().len() <= 1);
    }
}

#[test]
fn project_history_validates_the_request_position_before_replying() {
    let mut ask = request("a", "main");
    let epoch = "я".repeat(128);
    ask["position"] = json!({"epoch":epoch,"number":u64::MAX});
    let runner = script(vec![ask.clone(), terminal()]);
    assert!(
        !run_source_with(&runner, command(false), true)
            .unwrap()
            .stdout_truncated
    );
    let duplicate = ask.to_string().replacen('{', r#"{"nonce":"duplicate","#, 1);
    assert!(serde_json::from_str::<HistoryFrame>(&duplicate).is_err());
    for bad in [
        Some(json!({"epoch":format!("{epoch}x"),"number":0})),
        Some(json!({"epoch":" ","number":0})),
        Some(json!({"epoch":"ok","number":-1})),
        Some(json!({"epoch":"ok","number":1.5})),
        None,
    ] {
        let mut frame = ask.clone();
        if let Some(value) = bad {
            frame["position"] = value;
        } else {
            frame.as_object_mut().unwrap().remove("position");
        }
        let runner = script(vec![frame, terminal()]);
        assert!(
            run_source_with(&runner, command(false), true)
                .unwrap()
                .stdout_truncated
        );
        assert_eq!(runner.calls.lock().unwrap().len(), 1);
        assert!(runner.replies.lock().unwrap().is_empty());
    }
}

#[test]
fn project_history_checks_the_terminal_against_each_request_once() {
    let frames = script(vec![request("a", "main"), request("b", "ext"), terminal()]).frames;
    for (key, value) in [
        ("binding", json!("private-ext")),
        ("binding", json!("unknown")),
        ("source_set", json!("ext")),
        ("checked", json!({"epoch":"p","number":1})),
        ("stored", json!({"epoch":"p","number":-1})),
        ("hashed", json!(-1)),
        ("reused", json!(1.5)),
        ("mode", json!("project")),
        ("unknown", Value::Null),
    ] {
        let mut invalid = frames.clone();
        invalid[2]["analyses"][0][key] = value;
        let runner = script(invalid);
        let output = run_source_with(&runner, command(false), true).unwrap();
        assert!(output.stdout_truncated && output.stdout.is_empty(), "{key}");
        assert_eq!(runner.calls.lock().unwrap().len(), 1);
    }
}

#[test]
fn project_history_cancelled_before_lf_does_not_commit_the_reply() {
    let token = CancellationToken::new();
    let protected = token.protect_process_on_spawn();
    let line =
        ProcessLineReply::stream(move |out| send_project(out, &protected, "n", "b", None, None));
    token.cancel();
    let ProcessLineReply::Stream(line) = line else {
        unreachable!()
    };
    let mut bytes = Vec::new();
    assert_eq!(
        line.write_to(&mut bytes).unwrap_err().kind(),
        std::io::ErrorKind::Interrupted
    );
    assert!(!bytes.contains(&b'\n'));
}

#[test]
fn project_history_rejects_repeated_keys_in_terminal_objects() {
    let frames = script(vec![request("a", "main"), terminal()]).frames;
    let valid = frames[1].to_string();
    assert!(serde_json::from_str::<Unique>(&valid).is_ok());
    for (old, duplicate) in [
        (r#""hashed":2"#, r#""hashed":7,"hashed":2"#),
        (r#""ok":true"#, r#""ok":false,"ok":true"#),
        (
            r#""provider_dispatched":false"#,
            r#""provider_dispatched":true,"provider_dispatched":false"#,
        ),
    ] {
        let invalid = valid.replacen(old, duplicate, 1);
        assert_ne!(invalid, valid);
        assert!(serde_json::from_str::<Unique>(&invalid).is_err(), "{old}");
    }
}

struct TestEvents(Vec<u8>);

type Sink<'a> = dyn FnMut(usize, &[u8]) -> StreamControl + 'a;
type Stream = Result<ProcessStreamOutput, ProcessStreamFailure>;

impl ProcessRunner for TestEvents {
    fn run(&self, _: &ProcessCommand) -> Result<ProcessOutput, String> {
        panic!("event output must be streamed")
    }

    fn run_streaming_staged(&self, _: &ProcessCommand, max: usize, emit: &mut Sink<'_>) -> Stream {
        let mut line_error = None;
        for (index, record) in self.0.split_inclusive(|byte| *byte == b'\n').enumerate() {
            let line = record.strip_suffix(b"\n").unwrap_or(record);
            if line.len() > max {
                line_error = Some((index + 1, "line too long".to_owned()));
            } else {
                emit(index + 1, line);
            }
        }

        Ok(ProcessStreamOutput {
            status_success: false,
            status: "3".into(),
            stderr: String::new(),
            timed_out: false,
            cancelled: false,
            stopped_by_consumer: false,
            line_error,
        })
    }
}

fn test_command() -> ProcessCommand {
    let mut cmd = command(true);
    cmd.args = ["--json-message", "test", "yaxunit"]
        .map(String::from)
        .to_vec();
    cmd
}

#[test]
fn export_still_rejects_bad_frames_and_keeps_observing_steps() {
    let mut cmd = command(true);
    cmd.args = ["--json-message", "pull"].map(String::from).to_vec();
    let terminal = r#"{"command":"pull","ok":false}"#;
    let step = r#"{"version":2,"event":"step","command":"pull","phase":"load","step_index":1,"step_count":1}"#;
    let bad = TestEvents(format!("bad JSON\n{step}\n{terminal}\n").into_bytes());
    let result = run(&bad, cmd.clone(), true).unwrap();
    assert!(cmd.cancellation.task_progress().is_some());
    assert!(result.stdout_truncated && result.stdout.is_empty());

    let repeated = TestEvents(format!("{terminal}\n{terminal}").into_bytes());
    let result = run(&repeated, cmd, true).unwrap();
    assert!(result.stdout_truncated && result.stdout.is_empty());
}

#[test]
fn the_final_event_line_uses_the_commands_stdout_budget() {
    use super::super::v13_infobase_exports::RUNNER_OUTPUT_LIMIT;
    use unica_execution_contract::result_size::MAX_CANONICAL_RESULT_BYTES;

    let mut cmd = test_command();
    cmd.capture_limits = Some((MAX_CANONICAL_RESULT_BYTES, RUNNER_OUTPUT_LIMIT));
    let mut terminal = br#"{"command":"test","ok":false}"#.to_vec();
    terminal.resize(MAX_CANONICAL_RESULT_BYTES, b' ');
    let mut events = TestEvents(terminal);
    let output = run(&events, cmd.clone(), true).unwrap();
    assert!(!output.stdout_truncated);
    assert_eq!(output.stdout.as_bytes(), events.0);

    events.0.push(b'\n');
    assert!(!run(&events, cmd.clone(), true).unwrap().stdout_truncated);
    events.0.pop();
    events.0.extend_from_slice(b"\r\n");
    assert!(run(&events, cmd, true).unwrap().stdout_truncated);
    events.0.truncate(RUNNER_OUTPUT_LIMIT + 1);
    assert!(run(&events, command(true), true).unwrap().stdout_truncated);
}

#[test]
fn events_require_one_final_json_record_and_report_encoding_separately() {
    let terminal = r#"{"command":"test","ok":false}"#;
    let step = r#"{"version":2,"event":"step","command":"test","phase":"test","step_index":1,"step_count":1}"#;
    for invalid in [
        step.to_owned(),
        format!("{terminal}\n{terminal}"),
        format!("{terminal}\n{step}"),
        format!("not JSON\n{terminal}"),
    ] {
        let output = run(&TestEvents(invalid.into_bytes()), test_command(), true).unwrap();
        assert!(output.stdout.is_empty());
        assert!(!output.stdout_truncated && !output.stdout_had_invalid_utf8);
    }

    let output = run(&TestEvents(vec![0xff]), test_command(), true).unwrap();
    assert!(output.stdout_had_invalid_utf8 && !output.stdout_truncated);
}
