use serde_json::{json, Value};

/// Latest confirmed progress of one runner stream. The task owner adds taskId
/// and assigns a revision across all streams belonging to that task.
#[derive(Default)]
pub struct RunnerProgress {
    step: u64,
    snapshot: Option<Value>,
}

const PHASES: &[&str] = &[
    "preview",
    "session",
    "wait",
    "inspect",
    "forecast",
    "convert",
    "dump",
    "load",
    "update_db",
    "reset",
    "extensions",
    "check",
    "package",
    "infobase",
    "test",
    "launch",
    "publish",
];

impl RunnerProgress {
    pub fn observe(&mut self, frame: &Value) -> Option<&Value> {
        let version = frame["version"].as_u64()?;
        if !matches!(version, 1 | 2) {
            return None;
        }
        let step = frame["step_index"].as_u64()?;
        match frame["event"].as_str()? {
            "step" if step > self.step => {
                let phase = frame["phase"].as_str()?;
                if !PHASES.contains(&phase) {
                    return None;
                }
                let mut snapshot = json!({"phase": {"id": phase}, "stepIndex": step});
                if let Some(set) = frame["set"].as_str().filter(|set| {
                    !set.is_empty()
                        && set.len() <= 256
                        && set
                            .chars()
                            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.'))
                }) {
                    snapshot["phase"]["params"] = json!({"sourceSet": set});
                }
                if version == 2 {
                    if let Some(previous) = frame["retry_of_step_index"].as_u64() {
                        if previous > 0 && previous < step {
                            snapshot["retryOfStepIndex"] = json!(previous);
                        }
                    }
                }
                self.step = step;
                self.snapshot = Some(snapshot);
            }
            "agent" if version == 2 && step == self.step && frame["agent_type"] == "progress" => {
                let percent = frame["percent"]
                    .as_f64()
                    .filter(|value| (0.0..=100.0).contains(value))?;
                let snapshot = self.snapshot.as_mut()?;
                if snapshot["percent"]
                    .as_f64()
                    .is_some_and(|last| percent <= last)
                {
                    return None;
                }
                snapshot["percent"] = json!(percent);
            }
            _ => return None,
        }
        self.snapshot.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_discards_the_previous_percentage_and_keeps_its_link() {
        let mut progress = RunnerProgress::default();
        let step = |index| json!({"version":2,"event":"step","phase":"update_db","set":"main","step_index":index});
        let percent = |index, value| json!({"version":2,"event":"agent","agent_type":"progress","step_index":index,"percent":value});
        progress.observe(&step(3)).unwrap();
        assert_eq!(progress.observe(&percent(3, 78)).unwrap()["percent"], 78.0);
        let mut retry = step(4);
        retry["retry_of_step_index"] = json!(3);
        let snapshot = progress.observe(&retry).unwrap();
        assert!(snapshot.get("percent").is_none());
        assert_eq!(snapshot["retryOfStepIndex"], 3);
        assert!(progress.observe(&percent(3, 99)).is_none());
        let snapshot = progress.observe(&percent(4, 12)).unwrap();
        let recovered: Value = serde_json::from_str(&snapshot.to_string()).unwrap();
        assert_eq!(recovered["phase"]["id"], "update_db");
        assert_eq!(recovered["percent"], 12.0);
        assert_eq!(recovered["retryOfStepIndex"], 3);
    }

    #[test]
    fn v1_only_contributes_a_phase() {
        let mut progress = RunnerProgress::default();
        let snapshot = progress
            .observe(&json!({"version":1,"event":"step","phase":"dump","step_index":1}))
            .unwrap();
        assert_eq!(snapshot["phase"]["id"], "dump");
        assert!(snapshot.get("percent").is_none());
        assert!(progress.observe(&json!({"version":1,"event":"agent","agent_type":"progress","step_index":1,"percent":42})).is_none());
    }
}
