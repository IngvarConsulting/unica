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
    ProcessLineReply, StreamControl,
};
use unica_work_control::cancellation::CancellationToken;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use unica_workspace::project_history::{Cut, Position, Tree};
const PROJECT: &str = "--source-history-stdio";

/// Source analysis belongs to the runner. Only opt in for a verified bundle,
/// before starting the command. An unsuccessful exchange is never retried.
pub(super) fn run_source(
    runner: &dyn ProcessRunner,
    command: ProcessCommand,
    live: bool,
    capture: impl FnOnce() -> Cut,
) -> Result<ProcessOutput, ProcessStreamFailure> {
    exchange(runner, command, live, capture())
}

fn exchange(
    runner: &dyn ProcessRunner,
    mut command: ProcessCommand,
    live: bool,
    cut: Cut,
) -> Result<ProcessOutput, ProcessStreamFailure> {
    let index = command
        .args
        .windows(2)
        .position(|w| w[0] == "--json-message" && matches!(w[1].as_str(), "status" | "push"))
        .ok_or_else(|| ProcessStreamFailure::Run("invalid source analysis command".into()))?;
    let operation = command.args[index + 1].clone();
    command.args.insert(index + 2, PROJECT.into());
    command.args.splice(0..0, ["--events".into(), "-".into()]);
    runner.run_jsonl_staged(
        &command,
        super::v13_infobase_exports::RUNNER_OUTPUT_LIMIT,
        &mut HistoryStream {
            cut,
            token: command.cancellation.clone(),
            requested: Default::default(),
            nonces: Default::default(),
            operation,
            observer: (live && command.cancellation.observes_task_progress())
                .then_some(&command.cancellation),
            progress: RunnerProgress::default(),
            result: None,
            invalid: false,
        },
    )
}

// serde_json::Value normally keeps only the last occurrence. Reject duplicates
// before interpreting any event, including fields nested in the command result.
struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Json;
        impl<'de> serde::de::Visitor<'de> for Json {
            type Value = Unique;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("JSON with unique object keys")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Unique, M::Error> {
                let mut object = serde_json::Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    if object.contains_key(&key) {
                        return Err(serde::de::Error::custom("duplicate runner JSON field"));
                    }
                    object.insert(key, map.next_value::<Unique>()?.0);
                }
                Ok(Unique(Value::Object(object)))
            }
            fn visit_seq<S: serde::de::SeqAccess<'de>>(
                self,
                mut seq: S,
            ) -> Result<Unique, S::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element::<Unique>()? {
                    items.push(item.0);
                }
                Ok(Unique(Value::Array(items)))
            }
            fn visit_unit<E>(self) -> Result<Unique, E> {
                Ok(Unique(Value::Null))
            }
            fn visit_bool<E>(self, v: bool) -> Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_str<E>(self, v: &str) -> Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Unique, E> {
                Ok(Unique(v.into()))
            }
        }
        d.deserialize_any(Json)
    }
}

#[derive(Deserialize)]
#[serde(tag = "phase", rename_all = "lowercase", deny_unknown_fields)]
enum HistoryFrame {
    Request {
        version: u32,
        nonce: String,
        binding: String,
        source_set: String,
        root: String,
        scope: String,
        #[serde(deserialize_with = "read_position")]
        position: Option<Position>,
    },
    Terminal {
        version: u32,
        analyses: Vec<Value>,
        result: Value,
    },
}

fn read_position<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Position>, D::Error> {
    let value = Option::<Position>::deserialize(d)?;
    if value
        .as_ref()
        .is_some_and(|v| v.epoch.trim().is_empty() || v.epoch.len() > 256)
    {
        return Err(serde::de::Error::custom("invalid source epoch"));
    }
    Ok(value)
}

pub(super) fn send_project(
    out: &mut dyn Write,
    token: &CancellationToken,
    nonce: &str,
    binding: &str,
    base: Option<&Position>,
    tree: Option<&Tree>,
) -> io::Result<()> {
    let check = || {
        if token.is_cancelled() {
            Err(io::Error::from(io::ErrorKind::Interrupted))
        } else {
            Ok(())
        }
    };
    check()?;
    let Some(tree) = tree else {
        serde_json::to_writer(
            &mut *out,
            &json!({"version":2,"phase":"unavailable","nonce":nonce,"binding":binding}),
        )?;
        return check();
    };
    let changes = base.and_then(|pos| tree.changes_since(pos));
    let accepted = base.filter(|_| changes.is_some());
    // Preserve the wire order, including the final count. No buffered JSON array.
    out.write_all(br#"{"version":2,"nonce":"#)?;
    serde_json::to_writer(&mut *out, nonce)?;
    out.write_all(br#","binding":"#)?;
    serde_json::to_writer(&mut *out, binding)?;
    out.write_all(br#","phase":"project","base":"#)?;
    serde_json::to_writer(&mut *out, &accepted)?;
    out.write_all(br#","position":"#)?;
    serde_json::to_writer(&mut *out, &tree.position)?;
    out.write_all(br#","entries":["#)?;
    let mut count = 0u64;
    let mut entry = |path: &str, hash: Option<&str>| -> io::Result<()> {
        check()?;
        if count != 0 {
            out.write_all(b",")?;
        }
        serde_json::to_writer(&mut *out, &(path, hash))?;
        count += 1;
        Ok(())
    };
    if let Some(diff) = changes {
        for (path, hash) in diff {
            entry(path, hash)?;
        }
    } else {
        for (path, hash) in tree.entries() {
            entry(path, Some(hash))?;
        }
    }
    write!(out, "],\"count\":{count}}}")?;
    check()
}

struct HistoryStream<'a> {
    cut: Cut,
    token: CancellationToken,
    requested: BTreeMap<String, (String, Option<Position>)>,
    nonces: BTreeSet<String>,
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
        // also carries a phase, but can never be a history request.
        let Unique(value) = serde_json::from_slice(line).ok()?;
        if value.get("event").is_some()
            && !matches!(value["phase"].as_str(), Some("request" | "terminal"))
        {
            return self.event(value);
        }
        match serde_json::from_value::<HistoryFrame>(value).ok()? {
            HistoryFrame::Request {
                version: 2,
                nonce,
                binding,
                source_set,
                root,
                scope,
                position,
            } if !nonce.is_empty()
                && !binding.is_empty()
                && !source_set.is_empty()
                && !root.is_empty()
                && matches!(scope.as_str(), "Push" | "ProjectRootPush" | "Build")
                && !self.requested.contains_key(&binding)
                && self.nonces.insert(nonce.clone()) =>
            {
                let tree = self.cut.resolve(&source_set, &root, &scope).ok()?.cloned();
                if let (Some(tree), Some(base)) = (&tree, &position) {
                    if tree.position.epoch == base.epoch && tree.position.number < base.number {
                        return None;
                    }
                }
                self.requested.insert(
                    binding.clone(),
                    (source_set, tree.as_ref().map(|t| t.position.clone())),
                );
                let token = self.token.clone();
                Some(ProcessLineReply::stream(move |out| {
                    send_project(
                        out,
                        &token,
                        &nonce,
                        &binding,
                        position.as_ref(),
                        tree.as_ref(),
                    )
                }))
            }
            HistoryFrame::Terminal {
                version: 2,
                analyses,
                result,
            } if self.valid_analyses(&analyses)
                && result["command"] == self.operation
                && result["ok"].is_boolean() =>
            {
                self.result = Some(result);
                Some(ProcessLineReply::Continue)
            }
            _ => None,
        }
    }

    fn valid_analyses(&self, analyses: &[Value]) -> bool {
        let mut seen = BTreeSet::new();
        analyses.len() == self.requested.len()
            && analyses.iter().all(|a| {
                if !valid_analysis(a) {
                    return false;
                }
                let Some(binding) = a["binding"].as_str() else {
                    return false;
                };
                let Some((name, sent)) = self.requested.get(binding) else {
                    return false;
                };
                if a["source_set"] != *name || !seen.insert(binding) {
                    return false;
                }
                match a["mode"].as_str() {
                    Some("project") => {
                        sent.is_some() && a["checked"] == json!(sent) && a["hashed"] == 0
                    }
                    Some("scan" | "metadata") => sent.is_none() && a["checked"].is_null(),
                    Some("unavailable") => a["checked"].is_null(),
                    _ => false,
                }
            })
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
            && value["epoch"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && s.len() <= 256)
            && value["number"].is_u64())
}

fn valid_analysis(value: &Value) -> bool {
    value.as_object().is_some_and(|fields| fields.len() == 7)
        && value["binding"].is_string()
        && value["source_set"].is_string()
        && matches!(
            value["mode"].as_str(),
            Some("project" | "scan" | "metadata" | "unavailable")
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
    let mut invalid_utf8 = false;
    let max_line_bytes = command
        .capture_limits
        .map_or(super::v13_infobase_exports::RUNNER_OUTPUT_LIMIT, |limits| {
            limits.0
        });
    let output = runner.run_streaming_staged(&command, max_line_bytes, &mut |_, line| {
        if !terminal.is_empty() {
            invalid = true;
            return StreamControl::Continue;
        }
        let Ok(line) = std::str::from_utf8(line) else {
            invalid_utf8 = true;
            invalid = true;
            return StreamControl::Continue;
        };
        let Ok(frame) = serde_json::from_str::<Value>(line) else {
            invalid = true;
            return StreamControl::Continue;
        };

        if let Some(snapshot) = progress.observe(&frame) {
            command.cancellation.publish_task_progress(snapshot.clone());
        } else if frame.get("event").is_none() {
            terminal.push_str(line);
        }
        StreamControl::Continue
    })?;

    // Source export treats a damaged stream as incomplete. YAxUnit distinguishes
    // malformed JSON and encoding errors from actual capture failures.
    if invalid
        && command
            .args
            .windows(3)
            .any(|args| args == ["--json-message", "test", "yaxunit"])
    {
        let mut result = as_output(output, Some(String::new()));
        result.stdout_had_invalid_utf8 = invalid_utf8;
        return Ok(result);
    }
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
