//! Read runner events without changing ownership of the final command envelope.
use serde::Deserialize;
use serde_json::{json, Value};
#[cfg(test)]
mod tests;
use unica_coder::infrastructure::daemon_adapters::runtime::RunnerProgress;
use unica_process::{
    runner::{
        JsonlConsumer, ProcessCommand, ProcessOutput, ProcessRunner, ProcessStreamFailure,
        ProcessStreamOutput,
    },
    ProcessLineReply, StreamControl, STREAM_REPLY_LIMIT,
};
use unica_work_control::cancellation::CancellationToken;

const PROJECT: &str = "--source-history-stdio=project";

/// Source analysis belongs to the runner. Only opt in for a verified bundle,
/// before starting the command. An unsuccessful exchange is never retried.
pub(super) fn run_source(
    runner: &dyn ProcessRunner,
    command: ProcessCommand,
    live: bool,
) -> Result<ProcessOutput, ProcessStreamFailure> {
    run_source_with(
        runner,
        command,
        live,
        crate::application::v13::tool_catalog::PINNED_RUNNER.project_history,
    )
}

fn run_source_with(
    runner: &dyn ProcessRunner,
    mut command: ProcessCommand,
    live: bool,
    supported: bool,
) -> Result<ProcessOutput, ProcessStreamFailure> {
    if !supported || command.args.iter().any(|arg| arg == "--no-push") {
        return run(runner, command, live);
    }
    // Place the flag on the parent test command, before its yaxunit subcommand.
    let index = command
        .args
        .windows(2)
        .position(|w| {
            w[0] == "--json-message" && matches!(w[1].as_str(), "status" | "push" | "test")
        })
        .ok_or_else(|| ProcessStreamFailure::Run("invalid source analysis command".into()))?;
    let operation = command.args[index + 1].clone();
    command.args.insert(index + 2, PROJECT.into());
    command.args.splice(0..0, ["--events".into(), "-".into()]);
    runner.run_jsonl_staged(
        &command,
        super::v13_infobase_exports::RUNNER_OUTPUT_LIMIT,
        &mut HistoryStream {
            operation,
            observer: (live && command.cancellation.observes_task_progress())
                .then_some(&command.cancellation),
            progress: RunnerProgress::default(),
            result: None,
            invalid: false,
        },
    )
}

#[derive(Deserialize)]
#[serde(tag = "phase", rename_all = "lowercase", deny_unknown_fields)]
enum HistoryFrame {
    Request {
        version: u32,
        nonce: String,
        binding: String,
        source_set: String,
        position: Value,
    },
    Terminal {
        version: u32,
        analyses: Vec<Value>,
        result: Value,
    },
}

struct HistoryStream<'a> {
    operation: String,
    observer: Option<&'a CancellationToken>,
    progress: RunnerProgress,
    result: Option<Value>,
    invalid: bool,
}

impl HistoryStream<'_> {
    fn accept(&mut self, line: &[u8]) -> Option<ProcessLineReply> {
        if self.result.is_some() {
            return None;
        }
        // Parse the potentially large command envelope only once. A v2 step
        // also carries a phase, but can never be a v1 history request.
        let Ok(frame) = serde_json::from_slice::<HistoryFrame>(line) else {
            return self.event(serde_json::from_slice(line).ok()?);
        };
        match frame {
            HistoryFrame::Request {
                version: 1,
                nonce,
                binding,
                source_set,
                position,
            } if !nonce.is_empty()
                && !binding.is_empty()
                && !source_set.is_empty()
                && valid_position(&position) =>
            {
                // No independent observation boundary is available. Never
                // acknowledge a cursor or treat silence as a complete interval.
                let mut interval = json!({
                    "version":1,"phase":"history","nonce":nonce,"binding":binding,
                    "epoch":"unknown","from":0,"to":0,"complete":false,"events":[]
                });
                let mut reply = serde_json::to_vec(&interval).ok()?;
                if reply.len() >= STREAM_REPLY_LIMIT {
                    // Only our own epoch can be shortened. Never truncate or
                    // substitute either opaque identifier supplied by the peer.
                    interval["epoch"] = json!("?");
                    reply = serde_json::to_vec(&interval).ok()?;
                }
                reply.push(b'\n');
                (reply.len() <= STREAM_REPLY_LIMIT).then_some(ProcessLineReply::Reply(reply))
            }
            HistoryFrame::Terminal {
                version: 1,
                analyses,
                result,
            } if analyses.iter().all(valid_analysis)
                && result["command"] == self.operation
                && result["ok"].is_boolean() =>
            {
                self.result = Some(result);
                Some(ProcessLineReply::Continue)
            }
            _ => None,
        }
    }

    fn event(&mut self, frame: Value) -> Option<ProcessLineReply> {
        if frame["version"] != 2 || frame["command"] != self.operation || !frame["at"].is_string() {
            return None;
        }
        match frame["event"].as_str()? {
            "step"
                if frame["step_index"].as_u64()? > 0
                    && frame["step_count"].as_u64()? >= frame["step_index"].as_u64()?
                    && (frame.get("set")?.is_null() || frame["set"].is_string()) =>
            {
                let snapshot = self.progress.observe(&frame)?;
                if let Some(observer) = self.observer {
                    observer.publish_task_progress(snapshot.clone());
                }
            }
            "agent"
                if frame["text"].is_string()
                    && matches!(
                        frame["agent_type"].as_str(),
                        Some("progress" | "log" | "loading_issue")
                    ) =>
            {
                if let (Some(observer), Some(snapshot)) =
                    (self.observer, self.progress.observe(&frame))
                {
                    observer.publish_task_progress(snapshot.clone());
                }
            }
            "cancel" if matches!(frame["reason"].as_str(), Some("cancelled" | "timed_out")) => (),
            _ => return None,
        }
        Some(ProcessLineReply::Continue)
    }
}

fn valid_position(value: &Value) -> bool {
    value.is_null()
        || (value.as_object().is_some_and(|fields| fields.len() == 2)
            && value["epoch"].is_string()
            && value["number"].is_u64())
}

fn valid_analysis(value: &Value) -> bool {
    value.as_object().is_some_and(|fields| fields.len() == 7)
        && value["binding"].is_string()
        && value["source_set"].is_string()
        && matches!(
            value["mode"].as_str(),
            Some("git" | "scan" | "metadata" | "history" | "unavailable")
        )
        && value["hashed"].is_u64()
        && value["reused"].is_u64()
        && value.get("checked").is_some_and(valid_position)
        && value.get("stored").is_some_and(valid_position)
}

impl JsonlConsumer for HistoryStream<'_> {
    fn on_line(&mut self, line: &[u8]) -> ProcessLineReply {
        if !self.invalid {
            if let Some(reply) = self.accept(line) {
                return reply;
            }
            self.invalid = true;
        }
        // Drain the owned process. A protocol failure cannot undo a write.
        ProcessLineReply::Continue
    }

    fn finish(&mut self, stream: ProcessStreamOutput) -> ProcessOutput {
        let answer = self.result.take().filter(|result| {
            !self.invalid
                && stream.line_error.is_none()
                && !stream.stopped_by_consumer
                && result["ok"] == stream.status_success
        });
        as_output(stream, answer.map(|value| value.to_string()))
    }
}

pub(super) fn run(
    runner: &dyn ProcessRunner,
    mut command: ProcessCommand,
    live: bool,
) -> Result<ProcessOutput, ProcessStreamFailure> {
    if !live || !command.cancellation.observes_task_progress() {
        return runner.run_staged(&command);
    }
    command.args.splice(0..0, ["--events".into(), "-".into()]);
    let mut progress = RunnerProgress::default();
    let mut terminal = String::new();
    let mut invalid = false;
    let output = runner.run_streaming_staged(
        &command,
        super::v13_infobase_exports::RUNNER_OUTPUT_LIMIT,
        &mut |_, line| {
            if !terminal.is_empty() {
                invalid = true;
                return StreamControl::Continue;
            }
            let Ok(frame) = serde_json::from_slice::<Value>(line) else {
                invalid = true;
                return StreamControl::Continue;
            };
            if let Some(snapshot) = progress.observe(&frame) {
                command.cancellation.publish_task_progress(snapshot.clone());
            } else if frame.get("event").is_none() {
                if let Ok(line) = std::str::from_utf8(line) {
                    terminal = line.to_owned();
                }
            }
            StreamControl::Continue
        },
    )?;
    Ok(as_output(output, (!invalid).then_some(terminal)))
}

fn as_output(output: ProcessStreamOutput, terminal: Option<String>) -> ProcessOutput {
    ProcessOutput {
        status_success: output.status_success,
        status: output.status,
        stdout_truncated: terminal.is_none()
            || output.line_error.is_some()
            || output.stopped_by_consumer,
        stdout: terminal.unwrap_or_default(),
        stderr: output.stderr,
        timed_out: output.timed_out,
        cancelled: output.cancelled,
        stderr_truncated: false,
        stdout_had_invalid_utf8: false,
        stderr_had_invalid_utf8: false,
    }
}
