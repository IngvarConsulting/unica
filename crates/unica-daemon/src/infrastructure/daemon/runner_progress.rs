//! Read runner events without changing ownership of the final command envelope.
use serde_json::Value;
use unica_coder::infrastructure::daemon_adapters::runtime::RunnerProgress;
use unica_process::{
    runner::{ProcessCommand, ProcessOutput, ProcessRunner, ProcessStreamFailure},
    StreamControl,
};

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
    Ok(ProcessOutput {
        status_success: output.status_success,
        status: output.status,
        stdout: terminal,
        stderr: output.stderr,
        timed_out: output.timed_out,
        cancelled: output.cancelled,
        stdout_truncated: invalid || output.line_error.is_some() || output.stopped_by_consumer,
        stderr_truncated: false,
        stdout_had_invalid_utf8: false,
        stderr_had_invalid_utf8: false,
    })
}
