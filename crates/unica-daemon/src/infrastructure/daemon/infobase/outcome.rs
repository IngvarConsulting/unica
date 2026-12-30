#![allow(clippy::result_large_err)]
//! Проверка режима и фактического эффекта каждого шага импорта.
use super::super::v13_source_set_name::valid_source_set_name_spelling;
use super::reject_push as reject;
use serde_json::{json, Value};
use unica_execution_contract::invocation::DomainResult;
use unica_refusal::RefusalCode;

// resource-limit: push.runner-step-count
// class: format
// unit: count
// scope: record
// value: 64
// resource: Число шагов в ответе v8-runner push.
// status: unproven
// origin: bfaf9b009 (#891)
// problem: неизвестно
// on-reach: Отказ invalid_result «v8-runner push answered with an empty or oversized step list».
pub(super) const STEPS_MAX: usize = 64;

/// Режим шага раннера — закрытый словарь. `partial` приходит объектом с числом
/// файлов, остальные — словом; `edt_export` здесь не обслуживается.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum StepMode {
    Full,
    Partial { file_count: u64 },
    Skipped,
}

impl StepMode {
    pub(super) fn parse(value: &Value) -> Option<Self> {
        match value {
            Value::String(mode) if mode == "full" => Some(Self::Full),
            Value::String(mode) if mode == "skipped" => Some(Self::Skipped),
            Value::Object(mode) => {
                let file_count = mode.get("partial")?.get("file_count")?.as_u64()?;
                Some(Self::Partial { file_count })
            }
            _ => None,
        }
    }

    pub(super) const fn as_str(&self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Partial { .. } => "partial",
            Self::Skipped => "skipped",
        }
    }

    pub(super) fn public(&self) -> Value {
        match self {
            Self::Partial { file_count } => json!({"mode": "partial", "files": file_count}),
            other => json!({"mode": other.as_str()}),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PlannedStep {
    pub(super) source_set: String,
    pub(super) mode: StepMode,
    /// Признак `applied` шага раннера 0.15: дошёл ли шаг до конфигурации базы
    /// данных. У превью всегда `false`; у загруженного набора после исполнения
    /// `push` без `--no-apply` — `true`; у пропущенного `true` значит, что раннер
    /// применил загрузку, которую прежний `push` оставил непринятой.
    pub(super) applied: bool,
    /// Набор внешних обработок или отчётов: его шаг пропущен всегда, раннер
    /// только готовит артефакты к упаковке.
    pub(super) external: bool,
}

impl PlannedStep {
    pub(super) fn skipped_by_memory(&self) -> bool {
        !self.external && !self.changed_infobase()
    }

    /// Пропущенный набор, у которого раннер применил прежнюю загрузку: грузить
    /// было нечего, но конфигурация базы данных изменилась.
    pub(super) fn applied_earlier_load(&self) -> bool {
        self.mode == StepMode::Skipped && self.applied
    }

    /// Шаг изменил базу: загрузил набор или применил его прежнюю загрузку.
    pub(super) fn changed_infobase(&self) -> bool {
        self.mode != StepMode::Skipped || self.applied
    }
}

pub(super) fn planned_steps(
    envelope: &Value,
    external: &[String],
) -> Result<Vec<PlannedStep>, DomainResult> {
    if envelope["data"]["ok"] != true {
        return Err(reject(
            RefusalCode::InvalidResult,
            "v8-runner did not confirm success of the push plan",
        ));
    }
    let steps = envelope["data"]["steps"]
        .as_array()
        .filter(|steps| !steps.is_empty() && steps.len() <= STEPS_MAX)
        .ok_or_else(|| {
            reject(
                RefusalCode::InvalidResult,
                "v8-runner push answered with an empty or oversized step list",
            )
        })?;
    let mut planned: Vec<PlannedStep> = Vec::with_capacity(steps.len());
    for step in steps {
        let source_set = step["source_set"]
            .as_str()
            .filter(|name| valid_source_set_name_spelling(name))
            .ok_or_else(|| {
                reject(
                    RefusalCode::InvalidResult,
                    "v8-runner push reported a step without a valid source set name",
                )
            })?
            .to_string();
        if planned.iter().any(|step| step.source_set == source_set) {
            return Err(reject(
                RefusalCode::InvalidResult,
                format!("v8-runner push reported source set `{source_set}` twice"),
            ));
        }
        if step["ok"] != true {
            return Err(reject(
                RefusalCode::InvalidResult,
                format!("v8-runner push reported success with a failed step for `{source_set}`"),
            ));
        }
        let mode = StepMode::parse(&step["mode"]).ok_or_else(|| {
            if step["mode"] == "edt_export" {
                reject(
                    RefusalCode::InvalidState,
                    format!("source set `{source_set}` is declared in a format that needs EDT; push serves Designer sources only"),
                )
            } else {
                reject(
                    RefusalCode::InvalidResult,
                    format!("v8-runner push reported an unknown mode for `{source_set}`"),
                )
            }
        })?;
        // С 0.15 у каждого шага обязателен boolean `applied` (CTR.WIRE.PUSH-DATA v4).
        let applied = step["applied"].as_bool().ok_or_else(|| {
            reject(
                RefusalCode::InvalidResult,
                format!("v8-runner push reported a step without a boolean applied flag for `{source_set}`"),
            )
        })?;
        let external = external.contains(&source_set);
        planned.push(PlannedStep {
            source_set,
            mode,
            applied,
            external,
        });
    }
    Ok(planned)
}
