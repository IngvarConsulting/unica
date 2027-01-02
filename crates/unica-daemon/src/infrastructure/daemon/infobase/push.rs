#![allow(clippy::result_large_err)]
//! `push` — импорт исходников рабочего пространства в базу силами
//! `v8-runner push` (A-4 зонтика #871). Пара к `pull`: тот выносит
//! базу в исходники, этот вносит исходники в базу.
//!
//! Аргументы закрыты: `sourceSet` — имя одного объявленного набора (без него
//! импортируются все); `full` — сбросить кэш изменений раннера и загрузить всё
//! целиком; `force:true` — перезаписать базу (`push --force`): каждый набор
//! грузится целиком без сверки памяти и поколения базы, сделанное в базе
//! теряется. Без `force` защита поколения включена. При наличии сравнимой
//! записи и ответа инструмента раннер сверяет поколение перед загрузкой.
//! Успешный шаг не сообщает, состоялась ли сверка. Если база ушла вперёд,
//! раннер отказывает `non_fast_forward`, если памяти о базе нет —
//! `untracked_base`. Превью зовёт
//! `push --dry-run`: раннер выбирает для каждого набора режим, не запуская
//! конфигуратор. Исполнение сверяет фактический состав с запросом.
//!
//! Состояние базы подтверждает раннер. Обычный пропуск по памяти не
//! подтверждает поколение. Внешние артефакты в базу не загружаются.

use super::super::protocol::InvocationRequest;
use super::super::v13_infobase_exports::{
    note_config_warnings, runner_envelope_refusal, runner_rejection, runner_start_rejection,
    BaseDivergence, CONFIG_NAME, RUNNER_OUTPUT_LIMIT,
};
use super::super::v13_source_set_name::{
    exchange_source_set_name_guidance, valid_source_set_name_spelling,
};
use super::inputs::{self, PushSelection, StableInputs};
use super::outcome::{planned_steps, PlannedStep, StepMode};
use super::{reject_push as reject, INFOBASE_NAME, PUSH as OPERATION};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use unica_artifact_delivery::engine::BundledTool;
use unica_execution::invocation_store::ToolIdentity;
use unica_execution_contract::invocation::{
    DomainResult, HumanChoice, HumanChoiceOption, SafeIdentityHash,
};
use unica_process::runner::{ProcessCommand, ProcessOutput, ProcessRunner};
use unica_redaction::redactor;
use unica_refusal::RefusalCode;
use unica_source_contract::workspace::WorkspaceContext;
use unica_work_control::cancellation::CancellationToken;

/// Имя команды раннера и в командной строке, и в конверте: с 0.12 раннер
/// называет её словом словаря.
const RUNNER_COMMAND: &str = "push";
#[derive(Debug, Clone)]
struct ImportArguments {
    /// Один объявленный набор; `None` — все наборы `v8project.yaml`.
    source_set: Option<String>,
    full_rebuild: bool,
    /// `push --force`: перезапись базы без сверки памяти и поколения.
    force: bool,
}

#[derive(Debug, Clone)]
pub(in super::super) struct PreparedSourceImport {
    pub(in super::super) projects: super::super::live_project::Projects,
    arguments: ImportArguments,
    confirmed_selection: Option<PushSelection>,
    dry_run: bool,
    context: WorkspaceContext,
    /// The call as made: a question about the busy infobase repeats it, and
    /// the person's consent to end sessions or restart the server is read
    /// from it.
    call: Map<String, Value>,
}

pub(in super::super) enum Preparation {
    NotApplicable,
    Rejected(Box<DomainResult>),
    Ready(Arc<PreparedSourceImport>),
}

pub(in super::super) fn prepare(request: &InvocationRequest) -> Preparation {
    if request.tool() != ToolIdentity::Run
        || request.arguments().get("op").and_then(Value::as_str) != Some(OPERATION)
    {
        return Preparation::NotApplicable;
    }
    match PreparedSourceImport::parse(request) {
        Ok(prepared) => Preparation::Ready(Arc::new(prepared)),
        Err(result) => Preparation::Rejected(Box::new(result)),
    }
}

impl PreparedSourceImport {
    fn parse(request: &InvocationRequest) -> Result<Self, DomainResult> {
        let arguments = request.arguments();
        let args = arguments
            .get("args")
            .and_then(Value::as_object)
            .ok_or_else(|| reject(RefusalCode::BadValue, "run args must be an object"))?;
        let dry_run = arguments
            .get("dryRun")
            .and_then(Value::as_bool)
            .ok_or_else(|| {
                reject(
                    RefusalCode::BadValue,
                    "push requires dryRun: true to preview or dryRun: false to execute",
                )
            })?;
        let context = super::request_workspace(request, OPERATION)?;
        if let Some(unknown) = args
            .keys()
            .find(|k| !["sourceSet", "full", "force", "noApply"].contains(&k.as_str()))
        {
            return Err(reject(
                RefusalCode::BadValue,
                format!("push does not accept `{unknown}`; use its published argsSchema"),
            ));
        }
        let force = match args.get("force") {
            None => false,
            Some(Value::Bool(force)) => *force,
            Some(_) => return Err(reject(RefusalCode::BadValue, "push force must be boolean")),
        };
        let mut public = args.clone();
        public.remove("force");
        if public.get("noApply").is_some_and(|v| v != false) {
            return Err(reject(RefusalCode::UnsupportedOperation, "push noApply is not supported by this adapter; default push applies the database configuration"));
        }
        public.remove("noApply");
        if let Some(full) = public.remove("full") {
            public.insert("fullRebuild".into(), full);
        }
        let mut arguments = parse_import_arguments(&public)?;
        arguments.force = force;
        // Перезапись базы исполняется только с согласия человека. Вопрос
        // задаётся до допуска: вызов, ушедший в фоновую задачу, спросить уже
        // не может. Превью ничего не меняет и не спрашивает.
        let confirmed_selection = if force && !dry_run {
            let selection = inputs::selection_for_confirmation(
                &context.workspace_root,
                arguments.source_set.as_deref(),
            )?;
            let sets = selection.overwrite_sets();
            if !HumanChoice::is_confirmed(
                &selection.confirmation_subject(&push_force_question(&sets)),
                "unica.run",
                request.arguments(),
            ) {
                return Err(push_force_unconfirmed(&selection, request.arguments()));
            }
            Some(selection)
        } else {
            None
        };
        Ok(Self {
            projects: Default::default(),
            arguments,
            confirmed_selection,
            dry_run,
            context,
            call: request.arguments().clone(),
        })
    }

    /// The workspace root whose lane of source writes the execution holds.
    pub(in super::super) fn workspace_root(&self) -> &std::path::Path {
        &self.context.workspace_root
    }

    /// A preview neither writes nor loads sources, so it takes no lane.
    pub(in super::super) fn is_preview(&self) -> bool {
        self.dry_run
    }
    pub(in super::super) fn workspace_identity_hash(&self) -> SafeIdentityHash {
        let mut hasher = Sha256::new();
        hasher.update(b"unica-v13-source-import-workspace-v1\0");
        hasher.update(self.context.workspace_root.as_os_str().as_encoded_bytes());
        SafeIdentityHash::from_sha256(hasher.finalize().into())
    }

    fn bind_overwrite(&self, runner: &super::super::runner::PinnedRunner) {
        let Some(approved) = self.confirmed_selection.clone() else {
            return;
        };
        let root = self.context.workspace_root.clone();
        let target = self.arguments.source_set.clone();
        runner.check_before_dispatch(move || {
            inputs::selection_for_confirmation(&root, target.as_deref())
                .is_ok_and(|current| current == approved)
        });
    }

    pub(in super::super) fn execute(&self, cancellation: CancellationToken) -> DomainResult {
        let result = super::runner::execute(
            &self.context.workspace_root,
            &self.context.cwd,
            OPERATION,
            cancellation,
            |runner, cancellation, resolved| {
                self.bind_overwrite(runner);
                let result =
                    execute_with_resolved_runner(self, runner, cancellation, &resolved.tool);
                if runner.dispatch_refused() {
                    return reject(
                        RefusalCode::ConcurrentChange,
                        "push dependencies changed after overwrite confirmation",
                    );
                }
                result
            },
        );
        super::super::v13_infobase_sessions::bind_to_call(result, &self.call)
    }
}

/// Код вопроса о перезаписи базы: по нему клиент рисует свой экран.
const PUSH_FORCE_CODE: &str = "infobase.push_force";

/// Согласованный текст вопроса о перезаписи базы. Набор один — «набора», их
/// несколько — «наборов» через запятую.
fn push_force_question(sets: &[String]) -> String {
    let named: Vec<String> = sets.iter().map(|set| format!("«{set}»")).collect();
    let noun = if sets.len() == 1 {
        "набора"
    } else {
        "наборов"
    };
    format!(
        "Перезаписать базу «{INFOBASE_NAME}» исходниками {noun} {}?",
        named.join(", ")
    )
}

/// Подтверждение перезаписи базы этим же вызовом: надпись варианта и то, что
/// пропадёт, согласованы и закреплены тестом.
fn push_force_confirmation(selection: &PushSelection, call: &Map<String, Value>) -> HumanChoice {
    let sets = selection.overwrite_sets();
    let question = push_force_question(&sets);
    // Привязка ответа учитывает зависимости. Человек видит затрагиваемые
    // наборы, служебный граф не попадает в вопрос или аргументы клиента.
    let mut choice = HumanChoice::confirmation(
        PUSH_FORCE_CODE,
        selection.confirmation_subject(&question),
        "Перезаписать базу",
        "изменения, сделанные в базе после последнего обмена, пропадут",
        "unica.run",
        call,
    )
    .with_data(json!({"infobase": INFOBASE_NAME, "sourceSets": sets}));
    choice.question = question;
    choice
}

/// Отказ `cancelled` без согласия человека: база не тронута. Клиенту, который
/// умеет спрашивать, дверь задаёт вопрос; остальным исполняет вызов как прежде.
fn push_force_unconfirmed(selection: &PushSelection, call: &Map<String, Value>) -> DomainResult {
    let mut rejection = reject(
        RefusalCode::Cancelled,
        "push with force:true overwrites the infobase and runs only with the person's confirmation; it was not given, and the infobase is unchanged",
    );
    rejection.human_choice = Some(Box::new(push_force_confirmation(selection, call)));
    rejection
}

fn parse_import_arguments(args: &Map<String, Value>) -> Result<ImportArguments, DomainResult> {
    const ACCEPTED: [&str; 2] = ["sourceSet", "fullRebuild"];
    if let Some(unknown) = args.keys().find(|key| !ACCEPTED.contains(&key.as_str())) {
        return Err(reject(
            RefusalCode::BadValue,
            format!(
                "push does not accept `{unknown}`; the closed args are sourceSet and fullRebuild"
            ),
        ));
    }
    let source_set = match args.get("sourceSet") {
        None => None,
        Some(Value::String(value)) if valid_source_set_name_spelling(value) => Some(value.clone()),
        Some(_) => {
            return Err(reject(
                RefusalCode::BadValue,
                exchange_source_set_name_guidance(OPERATION),
            ))
        }
    };
    let full_rebuild = match args.get("fullRebuild") {
        None => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            return Err(reject(
                RefusalCode::BadValue,
                "push fullRebuild must be boolean",
            ))
        }
    };
    Ok(ImportArguments {
        source_set,
        full_rebuild,
        force: false,
    })
}

fn capture_inputs(prepared: &PreparedSourceImport) -> Result<StableInputs, DomainResult> {
    let inputs = inputs::observe(
        &prepared.context.workspace_root,
        prepared.arguments.source_set.as_deref(),
    )?;
    if prepared
        .confirmed_selection
        .as_ref()
        .is_some_and(|before| *before != inputs.selection)
    {
        return Err(reject(
            RefusalCode::ConcurrentChange,
            "push dependencies changed after overwrite confirmation",
        ));
    }
    Ok(inputs)
}

fn execute_with_resolved_runner(
    prepared: &PreparedSourceImport,
    runner: &dyn ProcessRunner,
    cancellation: CancellationToken,
    tool: &BundledTool,
) -> DomainResult {
    if cancellation.is_cancelled() {
        return reject(RefusalCode::Cancelled, "push cancelled before preflight");
    }
    let before = match capture_inputs(prepared) {
        Ok(inputs) => inputs,
        Err(result) => return result,
    };
    if let Err(message) = before
        .selection
        .check_registrars(&prepared.context.workspace_root, &cancellation)
    {
        if cancellation.is_cancelled() {
            return reject(RefusalCode::Cancelled, "push cancelled during preflight");
        }
        return reject(RefusalCode::InvalidState, message);
    }
    if !prepared.dry_run {
        return apply(prepared, &before, tool, runner, &cancellation);
    }
    let preview = match invoke_runner(prepared, &before, tool, runner, &cancellation, true) {
        Ok(envelope) => envelope,
        Err(result) => return result,
    };
    let plan = match validate_preview(prepared, &before, &preview) {
        Ok(plan) => plan,
        Err(result) => return result,
    };
    let after = match capture_inputs(prepared) {
        Ok(inputs) => inputs,
        Err(result) => return result,
    };
    if before != after {
        return reject(
            RefusalCode::ConcurrentChange,
            "push inputs changed during preview; run dryRun: true again",
        );
    }

    let nothing_planned = plan.iter().all(|step| step.mode == StepMode::Skipped);
    let subject = infobase_subject(&plan);
    let mut summary = if subject.is_empty() {
        "push planned no infobase load".to_string()
    } else if nothing_planned {
        format!(
            "push planned no load for {}: the runner found no changes against its memory of earlier exchanges; executing loads nothing and does not verify the infobase state; it compares the infobase generation only to apply a load that an earlier push of this working copy left unapplied, and only then changes the infobase",
            subject
        )
    } else if prepared.arguments.force {
        format!(
            "push planned overwriting the infobase with {} without touching it yet; executing loads every set in full without checking the infobase generation, and changes made in the infobase since this working copy's last exchange are lost",
            subject
        )
    } else {
        let mut summary = format!(
            "push planned importing {} without touching the infobase",
            subject
        );
        let skipped_count = plan.iter().filter(|step| step.skipped_by_memory()).count();
        if skipped_count > 0 {
            summary.push_str(&format!(
                "; {skipped_count} of them skipped by the runner's memory and will not be loaded"
            ));
        }
        summary
    };
    describe_external_skips(&mut summary, &plan);
    let mut result = DomainResult::success(summary);
    result.warnings.extend(skipped_warning(&plan));
    result.warnings.extend(overwrite_warning(prepared, &plan));
    result.data = Some(json!({
        "op": OPERATION,
        "dryRun": true,
        "plan": public_plan(prepared, &plan),
        "providerDispatched": false,
        "requiresPlatform": true,
    }));

    result.next.push(json!({
        "tool": "unica.run",
        "args": {
            "op": OPERATION,
            "args": public_arguments(prepared),
            "dryRun": false,
        },
        "reason": if subject.is_empty() {
            "external source sets are built separately and do not update the infobase"
        } else if nothing_planned {
            "execute with the current arguments; it loads nothing and does not verify the infobase state, but applies a load that an earlier push of this working copy left unapplied"
        } else {
            "execute with the current arguments"
        }
    }));
    // Исполнение пустого плана ничего не загрузит. Полная загрузка нужна,
    // только если базу могли изменить вне этой рабочей копии, поэтому она
    // идёт второй и с условием.
    if nothing_planned {
        result.next.push(full_preview_hint(prepared));
    }
    // Выход к своей базе идёт после исполнения: первый `next` превью —
    // всегда исполнение этого же плана.
    note_config_warnings(&mut result, &preview);
    result
}

/// Исполнение `push`: один вызов раннера по аргументам текущего вызова.
fn apply(
    prepared: &PreparedSourceImport,
    inputs: &StableInputs,
    tool: &BundledTool,
    runner: &dyn ProcessRunner,
    cancellation: &CancellationToken,
) -> DomainResult {
    if cancellation.is_cancelled() {
        return reject(
            RefusalCode::Cancelled,
            "push cancelled before provider launch",
        );
    }
    let applied = match invoke_runner(prepared, inputs, tool, runner, cancellation, false) {
        Ok(envelope) => envelope,
        Err(result) => return result,
    };
    let performed = match planned_steps(&applied, &inputs.selection.external) {
        Ok(steps) => steps,
        Err(mut result) => {
            result
                .changed
                .extend(applied_before_refusal(inputs, &applied));
            return result;
        }
    };
    // `push` Unica всегда применяет конфигурацию БД (`--no-apply` не передаётся):
    // загруженный, но не применённый набор при успехе — не тот ответ. База при
    // этом уже изменена, и отказ называет загруженные наборы.
    let loaded_unapplied: Vec<&PlannedStep> = performed
        .iter()
        .filter(|step| !step.external && step.mode != StepMode::Skipped && !step.applied)
        .collect();
    if !loaded_unapplied.is_empty() {
        let names: Vec<&str> = loaded_unapplied
            .iter()
            .map(|step| step.source_set.as_str())
            .collect();
        let mut result = reject(
            RefusalCode::InvalidResult,
            format!(
                "v8-runner push reported success but left {} loaded into the main configuration without applying it to the database configuration, although push applies it",
                names.join(", ")
            ),
        );
        result
            .changed
            .extend(applied_before_refusal(inputs, &applied));
        result
            .changed
            .extend(loaded_unapplied.into_iter().map(changed_entry));
        note_config_warnings(&mut result, &applied);
        return result;
    }
    // Раннер запускает платформу, если какому-то набору есть что грузить или,
    // с 0.15, есть загрузка, которую прежний `push` оставил непринятой: тогда он
    // читает поколение базы и применяет её, только пока поколение равно записи.
    // Поэтому платформа без изменений базы допустима (поколение прочитано, база
    // ушла от записи); изменения без платформы — нет.
    let anything_changed = performed.iter().any(PlannedStep::changed_infobase);
    let Some(dispatched) = applied["data"]["provider_dispatched"].as_bool() else {
        return reject(
            RefusalCode::InvalidResult,
            "v8-runner push did not report whether it dispatched the platform",
        );
    };
    if performed
        .iter()
        .any(|step| step.external && step.changed_infobase())
    {
        let mut result = reject(
            RefusalCode::ConcurrentChange,
            "push returned an inconsistent step for an external source set",
        );
        result
            .changed
            .extend(applied_before_refusal(inputs, &applied));
        return result;
    }
    if dispatched && performed.iter().all(|step| step.external) {
        return reject(
            RefusalCode::InvalidResult,
            "v8-runner reported a platform dispatch for external source sets only",
        );
    }
    if anything_changed && !dispatched {
        return reject(
            RefusalCode::InvalidResult,
            "v8-runner reported success without dispatching the platform",
        );
    }
    if check_plan(prepared, inputs, &performed).is_err() {
        // Расхождение состава, порядка зависимостей или режима само по
        // себе не доказывает, что проектный файл изменился.
        // Если при этом что-то загружено или применено, база уже изменена —
        // отказ говорит это прямо и называет наборы, чтобы следующий шаг не
        // исходил из прежнего состояния базы (#1265).
        let changed: Vec<&PlannedStep> = performed
            .iter()
            .filter(|step| !step.external && step.changed_infobase())
            .collect();
        if changed.is_empty() {
            return reject(
                RefusalCode::ConcurrentChange,
                "push performed a different plan than the call requested and loaded nothing; run dryRun: true again before relying on the infobase state",
            );
        }
        let names: Vec<&str> = changed
            .iter()
            .map(|step| step.source_set.as_str())
            .collect();
        let mut result = reject(
            RefusalCode::ConcurrentChange,
            format!(
                "push performed a different plan than the call requested and already loaded {} into the infobase: the infobase configuration was changed and applied; run dryRun: true again before relying on the infobase state",
                names.join(", ")
            ),
        );
        result
            .changed
            .extend(changed.into_iter().map(changed_entry));
        note_config_warnings(&mut result, &applied);
        return result;
    }
    if !anything_changed {
        let mut result = nothing_loaded(prepared, &performed, &applied, dispatched);
        note_config_warnings(&mut result, &applied);
        super::super::v13_infobase_sessions::note_terminated(&mut result, &applied);
        return result;
    }
    // **Улику о состоянии базы Unica не подделывает.** База живёт за
    // соединением, и её состояние здесь засвидетельствовано провайдером, а не
    // проверено нами; источник признания назван прямо.
    let loaded: Vec<PlannedStep> = performed
        .iter()
        .filter(|step| step.mode != StepMode::Skipped)
        .cloned()
        .collect();
    let applied_earlier: Vec<PlannedStep> = performed
        .iter()
        .filter(|step| step.applied_earlier_load())
        .cloned()
        .collect();
    let untouched_count = performed
        .iter()
        .filter(|step| step.skipped_by_memory())
        .count();
    let mut summary = if loaded.is_empty() {
        format!(
            "push loaded nothing new for {}: it applied to the database configuration the configuration that an earlier push of this working copy had loaded without applying; the runner applies it only while the infobase generation still matches its record of that load; the infobase state is attested by the provider",
            subject_summary(&applied_earlier)
        )
    } else if prepared.arguments.force {
        format!(
            "push overwrote the infobase with {}: every set was loaded in full without checking the infobase generation, and changes made in the infobase since this working copy's last exchange are lost; the infobase state is attested by the provider",
            subject_summary(&loaded)
        )
    } else {
        format!(
            "push imported {}; generation protection was enabled; the runner did not report which sets, if any, had their generation checked before loading; the infobase state is attested by the provider",
            subject_summary(&loaded)
        )
    };
    if !loaded.is_empty() && !applied_earlier.is_empty() {
        summary.push_str(&format!(
            "; for {} it applied the configuration loaded earlier without applying",
            subject_summary(&applied_earlier)
        ));
    }
    if untouched_count > 0 {
        summary.push_str(&format!(
            "; {untouched_count} skipped source set(s) were not loaded and their infobase state was not verified"
        ));
    }
    describe_external_skips(&mut summary, &performed);
    let mut result = DomainResult::success(summary);
    result.data = Some(json!({
        "op": OPERATION,
        "dryRun": false,
        "providerDispatched": true,
        "full": prepared.arguments.full_rebuild,
        "force": prepared.arguments.force,
        "generationProtection": !prepared.arguments.force,
        "appliesDatabaseConfiguration": true,
        "steps": public_steps(&performed),
        "targetStateAttestedBy": "provider",
    }));
    // Изменилась база, а не файл рабочего пространства: путь сюда не кладётся.
    // Пропущенный набор, который ничего не применил, в `changed` не попадает.
    result.changed.extend(
        performed
            .iter()
            .filter(|step| step.changed_infobase())
            .map(changed_entry),
    );
    if let Some(warning) = skipped_warning(&performed) {
        result.warnings.push(warning);
    }
    result
        .warnings
        .extend(overwrite_warning(prepared, &performed));
    note_config_warnings(&mut result, &applied);
    super::super::v13_infobase_sessions::note_terminated(&mut result, &applied);

    result
}

/// Запись `changed` о наборе, изменившем конфигурацию базы. Применение прежней
/// загрузки без новой загрузки названо `appliedEarlierLoad`.
fn changed_entry(step: &PlannedStep) -> Value {
    let mut entry = json!({
        "infobase": true,
        "kind": "configuration",
        "sourceSet": step.source_set,
        "mode": step.mode.as_str(),
    });
    if step.applied_earlier_load() {
        entry["appliedEarlierLoad"] = Value::Bool(true);
    }
    entry
}

/// Код предупреждения о наборах, которые раннер не загрузил.
const SKIPPED_WARNING_CODE: &str = "infobase_state_unverified";

/// Раннер пропускает набор, когда исходники совпали с его памятью о прошлой
/// загрузке. Память лежит в рабочем каталоге раннера, а не в базе: другой
/// worktree, другой инструмент или отказ на полпути могли изменить базу,
/// не тронув её. Пропуск поэтому не свидетельствует о состоянии базы.
fn skipped_warning(plan: &[PlannedStep]) -> Option<Value> {
    let skipped: Vec<&str> = plan
        .iter()
        .filter(|step| step.skipped_by_memory())
        .map(|step| step.source_set.as_str())
        .collect();
    (!skipped.is_empty()).then(|| {
        json!({
            "code": SKIPPED_WARNING_CODE,
            "sourceSets": skipped,
            "message": "these source sets were neither loaded nor applied: the runner found no changes against its memory of earlier exchanges with this infobase. It compares the infobase generation only before loading a set, so for these sets it did not check the infobase, and the infobase state was not verified. If the infobase may have been changed outside this working copy (another worktree, the Designer, a manual load), a full push loads the sources and, before loading, is refused with non_fast_forward if the infobase moved ahead of this working copy's record; if only this working copy loads it, nothing needs to be done",
        })
    })
}

/// Код предупреждения о перезаписи базы по `force:true`.
const OVERWRITE_WARNING_CODE: &str = "infobase_overwritten";

/// `force:true` грузит наборы целиком без сверки памяти и поколения: то, что
/// изменили в базе после прошлого обмена этой рабочей копии, теряется. Ответ
/// называет это и в превью, и после исполнения.
fn overwrite_warning(prepared: &PreparedSourceImport, plan: &[PlannedStep]) -> Option<Value> {
    if !prepared.arguments.force {
        return None;
    }
    let sets: Vec<&str> = plan
        .iter()
        .filter(|step| step.mode != StepMode::Skipped)
        .map(|step| step.source_set.as_str())
        .collect();
    (!sets.is_empty()).then(|| {
        json!({
            "code": OVERWRITE_WARNING_CODE,
            "sourceSets": sets,
            "message": if prepared.dry_run {
                "force:true overwrites the infobase: these sets are loaded in full without checking the infobase generation or this working copy's memory of it, and changes made in the infobase since the last exchange are lost"
            } else {
                "force:true overwrote the infobase: these sets were loaded in full without checking the infobase generation or this working copy's memory of it, and changes made in the infobase since the last exchange are lost"
            },
        })
    })
}

/// Исполнение, в котором раннер пропустил все наборы: загрузки не было, базу
/// никто не проверял. Ответ так и говорит и не выдаёт пропуск за импорт.
///
/// `dispatched` у такого исполнения значит, что раннер 0.15 читал поколение
/// базы, чтобы применить загрузку, которую прежний `push` оставил непринятой,
/// и не применил её: база ушла от его записи или запись сделана другим
/// инструментом. Непринятое остаётся в основной конфигурации базы; ответ
/// называет это предупреждением и передаёт заметки шагов раннера.
fn nothing_loaded(
    prepared: &PreparedSourceImport,
    plan: &[PlannedStep],
    envelope: &Value,
    dispatched: bool,
) -> DomainResult {
    let subject = infobase_subject(plan);
    let mut summary = if subject.is_empty() {
        "push loaded nothing into the infobase".to_string()
    } else {
        format!(
            "push loaded nothing into the infobase for {subject}: the runner found no changes against its memory of earlier exchanges and, loading nothing, did not compare the infobase generation; the infobase state was not verified"
        )
    };
    if dispatched {
        summary.push_str(
            "; the runner read the infobase generation to apply a load that an earlier push of this working copy left unapplied, and did not apply it",
        );
    }
    describe_external_skips(&mut summary, plan);
    let mut result = DomainResult::success(summary);
    result.data = Some(json!({
        "op": OPERATION,
        "dryRun": false,
        "providerDispatched": dispatched,
        "full": prepared.arguments.full_rebuild,
        "force": prepared.arguments.force,
        "generationProtection": !prepared.arguments.force,
        "generationChecked": false,
        "steps": public_steps(plan),
        "targetStateKnownAfterApply": false,
    }));
    result.warnings.extend(skipped_warning(plan));
    if dispatched {
        result
            .warnings
            .push(unapplied_load_kept_warning(plan, envelope));
    }
    result.next.push(full_preview_hint(prepared));
    result
}

/// Код предупреждения о загрузке, которую прежний `push` оставил непринятой
/// и которую этот `push` не применил.
const UNAPPLIED_LOAD_KEPT_CODE: &str = "unapplied_load_kept";

fn unapplied_load_kept_warning(plan: &[PlannedStep], envelope: &Value) -> Value {
    let notes: Vec<Value> = envelope["data"]["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|step| {
            let set = step["source_set"].as_str()?;
            if !plan
                .iter()
                .any(|planned| !planned.external && planned.source_set == set)
            {
                return None;
            }
            Some(json!({
                "sourceSet": set,
                "runnerNote": step["message"].as_str().map(redactor).unwrap_or_default(),
            }))
        })
        .collect();
    json!({
        "code": UNAPPLIED_LOAD_KEPT_CODE,
        "notes": notes,
        "message": "the runner remembers a load of this working copy that an earlier push made into the main configuration without applying it, and this push did not apply it: the infobase moved away from the runner's record of that load, or another tool made it. The main configuration of the infobase may differ from its database configuration. unica.run has no separate apply yet (https://github.com/IngvarConsulting/unica/issues/1246); a full push loads and applies the sets again and, before loading, is refused with non_fast_forward if the infobase moved ahead of this working copy's record",
    })
}

/// Полная загрузка не смотрит в хеш-память раннера, но поколение базы перед
/// загрузкой сверяет: ушедшую вперёд базу она не перезапишет, а откажет
/// `non_fast_forward`. Нужна она, только если базу могли изменить вне этой
/// рабочей копии; обычный повтор без правок её не требует. Поэтому причина
/// названа с условием, и предлагается превью, не исполнение.
fn full_preview_hint(prepared: &PreparedSourceImport) -> Value {
    let mut args = public_arguments(prepared);
    args["full"] = Value::Bool(true);
    json!({
        "tool": "unica.run",
        "args": {"op": OPERATION, "args": args, "dryRun": true},
        "reason": "only if the infobase may have been changed outside this working copy: preview a full push; executing it loads each configuration and extension in full and, before loading, is refused with non_fast_forward if the infobase moved ahead of this working copy's record"
    })
}

fn public_steps(plan: &[PlannedStep]) -> Vec<Value> {
    plan.iter()
        .map(|step| {
            let mut value = step.mode.public();
            value["sourceSet"] = json!(step.source_set);
            if step.applied_earlier_load() {
                value["appliedEarlierLoad"] = Value::Bool(true);
            }
            value
        })
        .collect()
}

fn validate_preview(
    prepared: &PreparedSourceImport,
    inputs: &StableInputs,
    envelope: &Value,
) -> Result<Vec<PlannedStep>, DomainResult> {
    if envelope["data"]["provider_dispatched"] != false {
        return Err(reject(
            RefusalCode::InvalidResult,
            "v8-runner preview did not prove that Designer was not dispatched",
        ));
    }
    let plan = planned_steps(envelope, &inputs.selection.external)?;
    check_plan(prepared, inputs, &plan)?;
    Ok(plan)
}

/// План превью или исполнения называет ровно запрошенные наборы, а `full`
/// и `force:true` — полный режим каждого из них.
fn check_plan(
    prepared: &PreparedSourceImport,
    inputs: &StableInputs,
    plan: &[PlannedStep],
) -> Result<(), DomainResult> {
    if !inputs.selection.matches(plan) {
        return Err(reject(
            RefusalCode::InvalidResult,
            "v8-runner preview planned different source sets than v8project.yaml declares",
        ));
    }
    if (prepared.arguments.full_rebuild || prepared.arguments.force)
        && plan
            .iter()
            .any(|step| step.mode != StepMode::Full && !step.external)
    {
        return Err(reject(
            RefusalCode::InvalidResult,
            "v8-runner preview planned a partial import despite fullRebuild or force",
        ));
    }
    Ok(())
}

fn invoke_runner(
    prepared: &PreparedSourceImport,
    inputs: &StableInputs,
    tool: &BundledTool,
    runner: &dyn ProcessRunner,
    cancellation: &CancellationToken,
    dry_run: bool,
) -> Result<Value, DomainResult> {
    if cancellation.is_cancelled() {
        return Err(reject(
            RefusalCode::Cancelled,
            "push cancelled before provider launch",
        ));
    }
    let mut args = vec![
        "--config".to_string(),
        prepared
            .context
            .workspace_root
            .join(CONFIG_NAME)
            .display()
            .to_string(),
        "--json-message".to_string(),
        RUNNER_COMMAND.to_string(),
    ];
    // Набор — позиционный аргумент: `--source-set` и `--full-rebuild` у раннера 0.12
    // скрытые синонимы прежнего словаря.
    if let Some(source_set) = &prepared.arguments.source_set {
        args.push(source_set.clone());
    }
    if prepared.arguments.full_rebuild {
        args.push("--full".to_string());
    }
    // Единственный ключ, который обходит сверку памяти и поколения базы.
    if prepared.arguments.force {
        args.push("--force".to_string());
    }
    if dry_run {
        args.push("--dry-run".to_string());
    } else if super::super::v13_infobase_sessions::terminates_sessions(&prepared.call) {
        // Только по согласию человека (INV.RUNTIME.INFOBASE-SESSIONS-QUESTION).
        args.extend(["--sessions".to_string(), "force".to_string()]);
    }
    if !dry_run && super::super::v13_infobase_sessions::restarts_server(&prepared.call) {
        super::super::v13_infobase_sessions::restart_server(
            &prepared.context.workspace_root.join(CONFIG_NAME),
            &prepared.context.workspace_root,
            tool,
            runner,
            cancellation,
        )?;
    }
    let output = super::super::runner_progress::run_source(
        runner,
        ProcessCommand {
            program: tool.program.clone(),
            args,
            cwd: prepared.context.workspace_root.clone(),
            env: Vec::new(),
            env_remove: Vec::new(),
            capture_limits: Some((RUNNER_OUTPUT_LIMIT, RUNNER_OUTPUT_LIMIT)),
            timeout: None,
            // A dispatched push may be inside the runner's non-abortable
            // database phase. Cancellation remains effective before launch.
            cancellation: if dry_run {
                cancellation.clone()
            } else {
                cancellation.protect_process_on_spawn()
            },
        },
        !dry_run,
        || {
            prepared
                .projects
                .capture(&prepared.context.workspace_root, Some(inputs))
        },
    )
    .map_err(|error| runner_start_rejection(Some(OPERATION.to_string()), &error, &tool.program))?;
    parse_runner_output(output).map_err(|(rejection, envelope)| {
        // При отказе apply доверяем шагам только после сверки цели
        // неприменённой загрузки в note_unapplied_load.
        let changed = if dry_run || envelope["error"]["next"]["command"] == "apply" {
            Vec::new()
        } else {
            applied_before_refusal(inputs, &envelope)
        };
        let mut result = exchange_refusal(
            prepared,
            inputs,
            rejection,
            &envelope["error"],
            !changed.is_empty(),
        );
        result.changed.extend(changed);
        if !dry_run {
            note_unapplied_load(prepared, inputs, &mut result, &envelope);
        }
        note_config_warnings(&mut result, &envelope);
        result
    })
}

fn applied_before_refusal(inputs: &StableInputs, envelope: &Value) -> Vec<Value> {
    let mut seen = std::collections::BTreeSet::new();
    envelope["data"]["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|step| {
            let name = step["source_set"].as_str()?;
            if step["ok"] != true
                || step["applied"] != true
                || !inputs.selection.writes(name)
                || !seen.insert(name)
            {
                return None;
            }
            let mut entry = changed_entry(&PlannedStep {
                source_set: name.into(),
                mode: StepMode::parse(&step["mode"])?,
                applied: true,
                external: false,
            });
            entry["appliedToDatabaseConfiguration"] = json!(true);
            Some(entry)
        })
        .collect()
}

/// Отказ `push`, у которого не удалось применение к конфигурации базы данных
/// (раннер 0.15: выход `next` — команда `apply`). Раннер помнит загрузку набора
/// непринятой; если этот `push` её и сделал, основная конфигурация базы уже
/// изменена. Наборы, которые до отказа загружены и применены, база тоже уже
/// несёт. Отдельного `apply` у Unica пока нет (#1246), поэтому ответ называет
/// изменённые наборы и выход через повторный `push`: отправка без новых
/// изменений применяет свою непринятую загрузку, пока поколение базы равно
/// записи раннера. Набор берётся только из шагов этого же конверта и только
/// из выбора вызова.
fn note_unapplied_load(
    prepared: &PreparedSourceImport,
    inputs: &StableInputs,
    result: &mut DomainResult,
    envelope: &Value,
) {
    let error = &envelope["error"];
    if error["next"]["command"] != "apply" {
        return;
    }
    let Some(source_set) = error["next"]["source_set"]
        .as_str()
        .filter(|name| valid_source_set_name_spelling(name) && inputs.selection.writes(name))
    else {
        return;
    };
    let steps: &[Value] = envelope["data"]["steps"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let Some(failed_mode) = steps
        .iter()
        .find(|step| step["source_set"] == source_set && step["applied"] == false)
        .and_then(|step| StepMode::parse(&step["mode"]))
    else {
        return;
    };
    result
        .changed
        .extend(applied_before_refusal(inputs, envelope));
    let loaded_now = failed_mode != StepMode::Skipped;
    result.summary.push_str(&format!(
        "; source set `{source_set}` {} but not applied to its database configuration, and the runner remembers that load as unapplied: a repeated push with nothing new to load applies it while the infobase generation still matches the runner's record; unica.run has no separate apply yet (https://github.com/IngvarConsulting/unica/issues/1246)",
        if loaded_now {
            "was loaded into the main configuration of the infobase"
        } else {
            "stays loaded into the main configuration of the infobase by an earlier push"
        }
    ));
    if loaded_now {
        result.changed.push(json!({
            "infobase": true,
            "kind": "configuration",
            "sourceSet": source_set,
            "mode": failed_mode.as_str(),
            "appliedToDatabaseConfiguration": false,
        }));
    }
    result.next.push(json!({
        "tool": "unica.run",
        "args": {"op": OPERATION, "args": public_arguments(prepared), "dryRun": true},
        "reason": "once the cause of the failed apply is gone (often an open session): preview push again; with nothing new to load it applies the load the failed push left unapplied"
    }));
}

/// Отказ обмена с базой: база ушла вперёд записанного поколения или памяти
/// рабочей копии о базе нет ([`BaseDivergence`]).
///
/// Выбор за тем, кто знает, чья правка верна, поэтому отказ ничего не
/// перезаписывает сам и называет оба выхода превью: выгрузить базу в набор
/// (`pull`) или перезаписать базу набором (`push` с `force:true`). Поколения
/// базы и записи идут в `data` так, как их назвал раннер.
///
/// Исполняемый `push` с известным набором несёт ещё и вопрос человеку
/// ([`HumanChoice`]): дверь, которая умеет спросить в ходе вызова, задаёт его
/// и исполняет выбранный вызов; наружу вопрос не идёт. Превью не спрашивает:
/// ответ превью ничего не меняет, а выбор исполнял бы изменение.
fn exchange_refusal(
    prepared: &PreparedSourceImport,
    inputs: &StableInputs,
    rejection: DomainResult,
    error: &Value,
    applied: bool,
) -> DomainResult {
    let Some(divergence) = error["code"]
        .as_str()
        .and_then(BaseDivergence::from_runner_code)
    else {
        return rejection;
    };
    let code = divergence.runner_code();
    debug_assert_eq!(rejection.diagnostics[0]["code"], "invalid_state");
    let reported = &error["next"]["source_set"];
    let source_set = reported
        .as_str()
        .filter(|name| valid_source_set_name_spelling(name) && inputs.selection.writes(name))
        .map(str::to_owned)
        .or_else(|| match &inputs.selection.names[..] {
            [set] if reported.is_null() && inputs.selection.writes(set) => Some(set.clone()),
            _ => None,
        });
    let mut data = json!({"op": OPERATION, "runnerCode": code});
    if let Some(source_set) = &source_set {
        data["sourceSet"] = json!(source_set);
    }
    for (from, to) in [
        ("base_generation", "baseGeneration"),
        ("local_generation", "localGeneration"),
    ] {
        if let Some(generation) = error[from].as_str() {
            data[to] = json!(generation);
        }
    }
    // Проза раннера здесь не идёт наружу: она называет команды его
    // командной строки с путями проекта, в том числе `push --force`, а выход
    // через Unica — превью в `next`. Факты отказа — в `data`.
    let subject = source_set.as_deref().map_or_else(
        || "the selected source sets".to_string(),
        |set| format!("source set `{set}`"),
    );
    let outcome = if applied {
        "push stopped after applying earlier steps"
    } else {
        "push loaded nothing"
    };
    let message = if divergence == BaseDivergence::MovedAhead
        && !(data["baseGeneration"].is_string()
            && data["localGeneration"].is_string()
            && data["baseGeneration"] != data["localGeneration"])
    {
        format!("{outcome}: the last exchange for {subject} does not establish the current infobase state. Choose whether to pull the infobase or overwrite it with push force:true")
    } else if divergence == BaseDivergence::MovedAhead {
        format!(
            "{outcome}: the infobase moved ahead of this working copy's record of the last exchange for {subject} (its configuration generation differs from the recorded one; both are in data), so loading would overwrite changes made in the infobase. Choose: pull the infobase into the source set, or overwrite the infobase with push force:true"
        )
    } else {
        format!(
            "{outcome}: this working copy has no record of the infobase generation for {subject}. Review local changes and preview a full pull before replacing local sources. To keep the local sources and overwrite the infobase instead, preview push with force:true and review all affected sets before confirming."
        )
    };
    let mut rejection =
        DomainResult::canonical_rejection(rejection.at.clone(), RefusalCode::InvalidState, message);
    rejection.data = Some(data);
    if source_set.is_none() && (!reported.is_null() || prepared.arguments.source_set.is_some()) {
        return rejection;
    }
    let mut pull_args = json!({"force": true});
    if let Some(source_set) = &source_set {
        pull_args["sourceSet"] = json!(source_set);
        if let Some(extension) = inputs
            .selection
            .pull_extension(prepared.workspace_root(), source_set)
        {
            pull_args["extension"] = json!(extension);
        }
    }
    rejection.next.push(json!({
        "tool": "unica.run",
        "args": {"op": "pull", "args": pull_args, "dryRun": true},
        "reason": "if the infobase holds the right state: preview a full pull that replaces the set and discards its uncommitted work; extension and source set names must match for pull"
    }));
    // Для перезаписи выбираем набор из отказа со всеми его зависимостями.
    let mut push_args = public_arguments(prepared);
    push_args["force"] = Value::Bool(true);
    if let Some(source_set) = &source_set {
        push_args["sourceSet"] = json!(source_set);
    }
    rejection.next.push(json!({
        "tool": "unica.run",
        "args": {"op": OPERATION, "args": push_args, "dryRun": true},
        "reason": "if the sources hold the right state: preview push with force:true, which loads each selected configuration and extension in full and overwrites the infobase; changes made in the infobase since this working copy's last exchange are lost"
    }));
    if let (false, Some(source_set)) = (prepared.dry_run, &source_set) {
        let selection = inputs.selection.subset(source_set);
        let choice = base_divergence_choice(source_set, &selection, push_args, pull_args);
        rejection.human_choice = Some(Box::new(choice));
    }
    rejection
}

/// Вопрос человеку на расхождение базы и набора. Надписи вопроса и вариантов
/// согласованы и закреплены тестом: путей проекта и команд раннера в них нет.
/// Выбор исполняется отдельным вызовом: `push` с `force:true` или полный
/// `pull` того же набора. Адаптер раннера 0.15 обслуживает только базу
/// `infobases.origin`, поэтому вопрос называет её.
fn base_divergence_choice(
    source_set: &str,
    selection: &PushSelection,
    push_args: Value,
    pull_args: Value,
) -> HumanChoice {
    let call = |op: &str, args: Value| {
        let mut call = Map::new();
        call.insert("op".to_string(), json!(op));
        call.insert("args".to_string(), args);
        call.insert("dryRun".to_string(), Value::Bool(false));
        call
    };
    let sets = selection.overwrite_sets();
    let mut data = json!({"infobase": INFOBASE_NAME, "sourceSet": source_set});
    let mut question =
        format!("База «{INFOBASE_NAME}» и исходники набора «{source_set}» разошлись.");
    if sets.len() > 1 {
        data["sourceSets"] = json!(sets);
        question.push(' ');
        question.push_str(&push_force_question(&sets));
    }
    HumanChoice {
        code: "source.base_divergence".to_string(),
        question,
        data: Some(data),
        options: vec![
            HumanChoiceOption {
                id: "overwrite".to_string(),
                title: "Перезаписать базу".to_string(),
                description: "изменения, сделанные в базе, пропадут".to_string(),
                tool: "unica.run".to_string(),
                // Выбор «Перезаписать базу» и есть согласие на перезапись:
                // второй вопрос тот же вызов не задаёт.
                arguments: push_force_confirmation(selection, &call(OPERATION, push_args))
                    .options
                    .remove(0)
                    .arguments,
                then: Vec::new(),
            },
            HumanChoiceOption {
                id: "pull".to_string(),
                title: "Перезаписать исходники".to_string(),
                description: match pull_args["extension"].as_str() {
                    Some(extension) if extension != source_set => format!(
                        "для выгрузки расширения «{extension}» имя набора «{source_set}» должно совпадать с именем расширения. При выгрузке несохранённые правки файлов пропадут"
                    ),
                    _ => "несохранённые правки файлов пропадут".to_string(),
                },
                tool: "unica.run".to_string(),
                arguments: call("pull", pull_args),
                then: Vec::new(),
            },
        ],
        cancel_description: None,
        proceeds_unasked: false,
    }
}

fn parse_runner_output(output: ProcessOutput) -> Result<Value, (DomainResult, Value)> {
    if output.cancelled {
        return Err((
            reject(RefusalCode::Cancelled, "v8-runner was cancelled"),
            Value::Null,
        ));
    }
    if output.timed_out {
        return Err((
            reject(
                RefusalCode::DeadlineExceeded,
                "v8-runner exceeded its execution deadline",
            ),
            Value::Null,
        ));
    }
    if output.stdout_truncated || output.stdout_had_invalid_utf8 {
        return Err((
            reject(
                RefusalCode::InvalidResult,
                "v8-runner returned an unreadable or oversized JSON result",
            ),
            Value::Null,
        ));
    }
    let envelope: Value = serde_json::from_str(&output.stdout).map_err(|_| {
        (
            reject(
                RefusalCode::InvalidResult,
                "v8-runner returned an invalid JSON result",
            ),
            Value::Null,
        )
    })?;
    if envelope["command"] != RUNNER_COMMAND {
        return Err((
            reject(
                RefusalCode::InvalidResult,
                "v8-runner returned a result for a different operation",
            ),
            Value::Null,
        ));
    }
    if !output.status_success || envelope["ok"] != true {
        let code = envelope["error"]["code"]
            .as_str()
            .unwrap_or("provider_failed");
        let message = envelope["error"]["message"]
            .as_str()
            .map(redactor)
            .unwrap_or_else(|| "v8-runner failed without a typed message".to_string());
        return Err((
            runner_envelope_refusal(
                runner_rejection(
                    Some(OPERATION.to_string()),
                    code,
                    envelope["error"]["layer"].as_str(),
                    message,
                ),
                &envelope,
            ),
            envelope,
        ));
    }
    Ok(envelope)
}

fn infobase_subject(plan: &[PlannedStep]) -> String {
    let mut sets = plan.iter().filter(|step| !step.external);
    match (sets.next(), sets.next()) {
        (None, _) => String::new(),
        (Some(step), None) => format!("source set `{}`", step.source_set),
        _ => format!("{} source sets", 2 + sets.count()),
    }
}

fn describe_external_skips(summary: &mut String, plan: &[PlannedStep]) {
    let count = plan.iter().filter(|step| step.external).count();
    if count > 0 {
        let noun = if count == 1 { "set" } else { "sets" };
        summary.push_str(&format!(
            "; {count} external source {noun} skipped because external processors and reports are built separately"
        ));
    }
}

fn subject_summary(plan: &[PlannedStep]) -> String {
    match plan {
        [single] => format!("source set `{}`", single.source_set),
        steps => format!("{} source sets", steps.len()),
    }
}

fn public_plan(prepared: &PreparedSourceImport, plan: &[PlannedStep]) -> Value {
    json!({
        "full": prepared.arguments.full_rebuild,
        "force": prepared.arguments.force,
        "generationProtection": !prepared.arguments.force,
        "appliesDatabaseConfiguration": true,
        "steps": public_steps(plan),
        // Что превью узнать не может, названо, а не умолчано.
        "targetStateKnownBeforeApply": false,
    })
}

fn public_arguments(prepared: &PreparedSourceImport) -> Value {
    let mut args = Map::new();
    if prepared.arguments.force {
        args.insert("force".to_string(), Value::Bool(true));
    }
    if let Some(source_set) = &prepared.arguments.source_set {
        args.insert("sourceSet".to_string(), Value::String(source_set.clone()));
    }
    if prepared.arguments.full_rebuild {
        args.insert("full".to_string(), Value::Bool(true));
    }
    Value::Object(args)
}

#[cfg(test)]
pub(in super::super) mod tests {
    use super::super::super::v13_infobase_exports::map_runner_code;
    use super::super::super::v13_infobase_exports::LOCAL_CONFIG_NAME;
    use super::*;
    use std::fs;
    use std::path::Path;
    use std::sync::Mutex;
    use unica_execution_contract::invocation::without_confirmation;
    use unica_refusal::Outcome;

    struct SequenceRunner {
        before_reply: Option<fn(&ProcessCommand)>,
        outputs: Mutex<Vec<ProcessOutput>>,
        calls: Mutex<Vec<ProcessCommand>>,
    }

    impl SequenceRunner {
        fn new(outputs: Vec<ProcessOutput>) -> Self {
            Self {
                before_reply: None,
                outputs: Mutex::new(outputs.into_iter().rev().collect()),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn call_count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }

        fn joined_args(&self, index: usize) -> String {
            self.calls.lock().unwrap()[index].args.join(" ")
        }
    }

    impl ProcessRunner for SequenceRunner {
        fn run_jsonl_staged(
            &self,
            command: &ProcessCommand,
            _: usize,
            consumer: &mut dyn unica_process::runner::JsonlConsumer,
        ) -> Result<ProcessOutput, unica_process::runner::ProcessStreamFailure> {
            let output = self.run_staged(command)?;
            let result = serde_json::from_str::<Value>(&output.stdout).unwrap();
            let frame = json!({"version":2,"phase":"terminal","analyses":[],"result":result});
            consumer.on_line(&serde_json::to_vec(&frame).unwrap());
            Ok(consumer.finish(unica_process::runner::ProcessStreamOutput {
                status_success: output.status_success,
                status: output.status,
                stderr: output.stderr,
                timed_out: output.timed_out,
                cancelled: output.cancelled,
                stopped_by_consumer: false,
                line_error: None,
            }))
        }

        fn run(&self, command: &ProcessCommand) -> Result<ProcessOutput, String> {
            self.calls.lock().unwrap().push(command.clone());
            if let Some(before_reply) = self.before_reply {
                before_reply(command);
            }
            Ok(self.outputs.lock().unwrap().pop().expect("runner output"))
        }
    }

    fn process(envelope: Value, success: bool) -> ProcessOutput {
        ProcessOutput {
            status_success: success,
            status: if success {
                "exit status: 0"
            } else {
                "exit status: 2"
            }
            .to_string(),
            stdout: serde_json::to_string(&envelope).unwrap(),
            stderr: String::new(),
            timed_out: false,
            cancelled: false,
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_had_invalid_utf8: false,
            stderr_had_invalid_utf8: false,
        }
    }

    fn workspace() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join(CONFIG_NAME),
            "format: DESIGNER\ninfobase:\n  connection: 'File=build/ib'\nsource-set:\n  - name: main\n    type: CONFIGURATION\n    path: main\n  - name: ext-sales\n    type: EXTENSION\n    path: ext-sales\n",
        )
        .unwrap();
        root
    }

    fn linked_workspace() -> tempfile::TempDir {
        let root = workspace();
        let config = root.path().join(CONFIG_NAME);
        let text = fs::read_to_string(&config).unwrap();
        fs::write(
            config,
            format!(
                "{text}    dependsOn: [main]
  - name: tools
    type: EXTERNAL_DATA_PROCESSORS
    path: tools
    dependsOn: [main]
  - name: reports
    type: EXTERNAL_REPORTS
    path: reports
    dependsOn: [main]
"
            ),
        )
        .unwrap();
        root
    }

    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn external_skips_are_separate_from_unverified_infobase_sets() {
        let root = linked_workspace();
        let config = root.path().join(CONFIG_NAME);
        let original = fs::read(&config).unwrap();
        for (force, load_extension) in [(true, true), (false, true), (false, false)] {
            let plan = [
                ("main", full()),
                ("ext-sales", if load_extension { full() } else { skipped() }),
                ("tools", skipped()),
                ("reports", skipped()),
            ];
            for preview in [true, false] {
                let mut request = prepared(root.path(), None, false, preview);
                request.arguments.force = force;
                let runner = SequenceRunner::new(vec![process(envelope(&plan, !preview), true)]);
                let result = run(root.path(), &request, &runner);
                assert!(result.ok, "{result:?}");
                let calls = runner.calls.lock().unwrap();
                assert_eq!(calls.len(), 1);
                let args = &calls[0].args;
                let config_at = args.iter().position(|arg| arg == "--config").unwrap();
                assert_eq!(Path::new(&args[config_at + 1]), config);
                assert_eq!(args.iter().filter(|arg| *arg == "--config").count(), 1);
                assert_eq!(
                    args.iter()
                        .filter(|arg| *arg == "--source-history-stdio")
                        .count(),
                    1
                );
                assert_eq!(args.contains(&"--dry-run".to_string()), preview);
                assert_eq!(args.contains(&"--force".to_string()), force);
                assert_eq!(fs::read(&config).unwrap(), original);
                let data = result.data.unwrap();
                let steps = if preview {
                    &data["plan"]["steps"]
                } else {
                    &data["steps"]
                };
                assert_eq!(steps.as_array().unwrap().len(), 4);
                for i in [2, 3] {
                    assert_eq!(steps[i]["mode"], "skipped");
                    assert!(steps[i].get("appliedEarlierLoad").is_none());
                }
                assert_eq!(
                    result.changed.len(),
                    if preview {
                        0
                    } else if load_extension {
                        2
                    } else {
                        1
                    }
                );
                assert!(
                    result.summary.contains("2 external source sets"),
                    "{}",
                    result.summary
                );
                let warning = result
                    .warnings
                    .iter()
                    .find(|w| w["code"] == "infobase_state_unverified");
                if load_extension {
                    assert!(warning.is_none());
                    assert!(!result.summary.contains("not verified"));
                    assert!(!result.summary.contains("runner's memory"));
                } else {
                    assert_eq!(warning.unwrap()["sourceSets"], json!(["ext-sales"]));
                    assert!(result.summary.contains(if preview {
                        "1 of them skipped"
                    } else {
                        "1 skipped source set"
                    }));
                }
            }
        }
    }

    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn external_only_skip_does_not_claim_a_memory_comparison() {
        let root = workspace();
        let config = root.path().join(CONFIG_NAME);
        fs::write(&config,"format: DESIGNER\nsource-set:\n  - name: tools\n    type: EXTERNAL_DATA_PROCESSORS\n    path: tools\n").unwrap();
        for preview in [true, false] {
            let runner = SequenceRunner::new(vec![process(skipped_envelope(&["tools"]), true)]);
            let result = run(
                root.path(),
                &prepared(root.path(), Some("tools"), false, preview),
                &runner,
            );
            assert!(result.ok, "{result:?}");
            assert!(
                result.summary.contains("external source set"),
                "{}",
                result.summary
            );
            assert!(!result.summary.contains("memory"));
            assert!(result.changed.is_empty() && result.warnings.is_empty());
        }
        let mut response = skipped_envelope(&["tools"]);
        response["data"]["provider_dispatched"] = json!(true);
        let runner = SequenceRunner::new(vec![process(response, true)]);
        let result = run(
            root.path(),
            &prepared(root.path(), Some("tools"), false, false),
            &runner,
        );
        assert!(!result.ok && result.changed.is_empty());
    }

    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn only_infobase_sets_can_account_for_dispatch_on_an_empty_plan() {
        let root = linked_workspace();
        let mut response = skipped_envelope(&["main", "ext-sales", "tools", "reports"]);
        response["data"]["provider_dispatched"] = json!(true);
        let runner = SequenceRunner::new(vec![process(response, true)]);
        let result = run(
            root.path(),
            &prepared(root.path(), None, false, false),
            &runner,
        );
        assert!(result.ok && result.changed.is_empty());
        let warning = result
            .warnings
            .iter()
            .find(|w| w["code"] == UNAPPLIED_LOAD_KEPT_CODE)
            .unwrap();
        let notes = warning["notes"].as_array().unwrap();
        assert_eq!(
            notes
                .iter()
                .map(|note| note["sourceSet"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["main", "ext-sales"]
        );
    }

    #[test]
    fn push_requires_explicit_document_records_in_the_selected_dependency() {
        let root = dependency_project();
        let src = root.path().join("main");
        fs::create_dir_all(src.join("Documents")).unwrap();
        let descriptor = |content: &str| {
            format!(
                r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:xr="http://v8.1c.ru/8.3/xcf/readable">{content}</MetaDataObject>"#
            )
        };
        fs::write(src.join("Configuration.xml"),descriptor("<Configuration><ChildObjects><Document>Sale</Document><AccumulationRegister>Stock</AccumulationRegister></ChildObjects></Configuration>")).unwrap();
        let document = |name: &str, records: &str| {
            descriptor(&format!("<Document><Properties><Name>{name}</Name><Comment>AccumulationRegister.Stock</Comment><RegisterRecords>{records}</RegisterRecords></Properties></Document>"))
        };
        let item = "<xr:Item>AccumulationRegister.Stock</xr:Item>";
        fs::write(src.join("Documents/Other.xml"), document("Other", item)).unwrap();
        fs::write(src.join("Documents/Sale.xml"), document("Sale", "")).unwrap();
        let runner = SequenceRunner::new(vec![]);
        for target in [None, Some("report"), Some("main")] {
            for dry in [false, true] {
                let result = run(
                    root.path(),
                    &prepared(root.path(), target, false, dry),
                    &runner,
                );
                assert!(!result.ok);
                assert!(
                    result.summary.contains("AccumulationRegister.Stock"),
                    "{result:?}"
                );
                assert!(result.changed.is_empty());
            }
        }
        assert_eq!(runner.call_count(), 0);
        let check = |target| {
            capture_inputs(&prepared(root.path(), target, false, true))
                .unwrap()
                .selection
                .check_registrars(root.path(), &CancellationToken::new())
        };
        assert!(check(Some("other")).is_ok());
        fs::write(src.join("Documents/Sale.xml"), document("Sale", item)).unwrap();
        assert!(check(None).is_ok());
    }

    #[test]
    fn registrar_applicability_uses_full_mode_and_extension_ownership() {
        let root = dependency_project();
        let ext = root.path().join("ext");
        fs::create_dir_all(ext.join("InformationRegisters")).unwrap();
        let descriptor = |content: &str| {
            format!(
                r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses">{content}</MetaDataObject>"#
            )
        };
        fs::write(ext.join("Configuration.xml"),descriptor("<Configuration><ChildObjects><InformationRegister>Prices</InformationRegister></ChildObjects></Configuration>")).unwrap();
        for (fields, valid) in [
            ("<WriteMode>Independent</WriteMode>", true),
            (
                r#"<WriteMode>Independent</WriteMode><WriteMode xmlns="urn:other">RecorderSubordinate</WriteMode>"#,
                false,
            ),
            (
                "<WriteMode>Independent</WriteMode><WriteMode>RecorderSubordinate</WriteMode>",
                false,
            ),
            (
                "<ObjectBelonging>Adopted</ObjectBelonging><ObjectBelonging>Own</ObjectBelonging>",
                false,
            ),
            (
                "<WriteMode> Recorder<!--x-->Subordinate </WriteMode>",
                false,
            ),
            ("<ObjectBelonging>Adopted</ObjectBelonging>", true),
            (
                "<ObjectBelonging>Own</ObjectBelonging><WriteMode>RecorderSubordinate</WriteMode>",
                false,
            ),
            ("", false),
        ] {
            fs::write(ext.join("InformationRegisters/Prices.xml"),descriptor(&format!("<InformationRegister><Properties><Name>Prices</Name>{fields}</Properties></InformationRegister>"))).unwrap();
            let selection = capture_inputs(&prepared(root.path(), Some("ext"), false, true))
                .unwrap()
                .selection;
            assert_eq!(
                selection
                    .check_registrars(root.path(), &CancellationToken::new())
                    .is_ok(),
                valid,
                "{fields}"
            );
        }
    }

    fn dependency_project() -> tempfile::TempDir {
        let root = workspace();
        fs::write(
            root.path().join(CONFIG_NAME),
            "format: DESIGNER
infobase:
  connection: 'File=build/ib'
source-set:
  - {name: report, type: EXTERNAL_REPORTS, path: report, dependsOn: [ext, main]}
  - {name: ext, type: EXTENSION, path: ext, dependsOn: [main]}
  - {name: main, type: CONFIGURATION, path: main}
  - {name: other, type: CONFIGURATION, path: other}
",
        )
        .unwrap();
        root
    }

    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn selected_push_checks_the_dependency_closure_and_precedence() {
        let root = dependency_project();
        for (selected, steps, ok) in [
            (None, vec!["main", "other", "ext", "report"], true),
            (Some("report"), vec!["main", "ext", "report"], true),
            (Some("ext"), vec!["main", "ext"], true),
            (Some("ext"), vec!["ext", "main"], false),
            (Some("ext"), vec!["ext"], false),
            (Some("ext"), vec!["main", "other", "ext"], false),
            (Some("ext"), vec!["main", "main", "ext"], false),
        ] {
            let plan: Vec<_> = steps
                .iter()
                .map(|&set| (set, if set == "report" { skipped() } else { full() }))
                .collect();
            for preview in [true, false] {
                let runner = SequenceRunner::new(vec![process(envelope(&plan, !preview), true)]);
                let result = run(
                    root.path(),
                    &prepared(root.path(), selected, true, preview),
                    &runner,
                );
                assert_eq!(result.ok, ok, "{result:?}");
                assert_eq!(runner.call_count(), 1);
                if ok && !preview {
                    assert_eq!(
                        result.changed.len(),
                        steps.iter().filter(|&&set| set != "report").count()
                    );
                }
            }
        }
        let request = prepared(root.path(), Some("report"), false, true);
        let plan = [("main", full()), ("ext", full()), ("report", skipped())];
        for (mode, applied, success) in [
            (full(), false, true),
            (skipped(), true, true),
            (skipped(), false, false),
        ] {
            let mut invalid = envelope(&plan, false);
            invalid["data"]["ok"] = json!(success);
            invalid["data"]["steps"][2]["mode"] = mode;
            invalid["data"]["steps"][2]["applied"] = json!(applied);
            let runner = SequenceRunner::new(vec![process(invalid.clone(), true)]);
            assert!(!run(root.path(), &request, &runner).ok);
            invalid["data"]["provider_dispatched"] = json!(true);
            for i in [0, 1] {
                invalid["data"]["steps"][i]["applied"] = json!(true);
            }
            let runner = SequenceRunner::new(vec![process(invalid, true)]);
            let mut execution = request.clone();
            execution.dry_run = false;
            let result = run(root.path(), &execution, &runner);
            assert!(!result.ok);
            if success {
                assert!(result.summary.contains("external source set"), "{result:?}");
                assert!(!result.summary.contains("report loaded"));
            }
            assert_eq!(
                result
                    .changed
                    .iter()
                    .map(|entry| entry["sourceSet"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                ["main", "ext"]
            );
        }
        let config = root.path().join(CONFIG_NAME);
        let text = fs::read_to_string(&config).unwrap();
        fs::write(
            config,
            text.replace("dependsOn: [main]", "dependsOn: [ext]"),
        )
        .unwrap();
        let runner = SequenceRunner::new(vec![]);
        assert!(!run(root.path(), &request, &runner).ok);
        assert_eq!(runner.call_count(), 0);
    }

    // rule: INV.RUNTIME.DESTRUCTIVE-CONFIRMATION
    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn overwrite_rechecks_the_graph_at_dispatch_after_the_initial_capture() {
        use super::super::super::runner::{lock_working_copy, PinnedRunner};
        let root = dependency_project();
        let mut request = prepared(root.path(), Some("ext"), false, false);
        request.arguments.force = true;
        request.confirmed_selection =
            Some(inputs::selection_for_confirmation(root.path(), Some("ext")).unwrap());
        let runner = PinnedRunner::default();
        request.bind_overwrite(&runner);
        let _before = capture_inputs(&request).unwrap();
        let command = ProcessCommand {
            program: root.path().join("must-not-launch"),
            args: vec![
                "--config".into(),
                root.path().join(CONFIG_NAME).display().to_string(),
                "push".into(),
                "ext".into(),
                "--force".into(),
            ],
            cwd: root.path().to_owned(),
            env: vec![],
            env_remove: vec![],
            capture_limits: None,
            timeout: None,
            cancellation: CancellationToken::new(),
        };
        // A previous operation changes the dependency while it holds this workspace's lock.
        let prior = lock_working_copy(root.path(), &command.cancellation).unwrap();
        let config = root.path().join(CONFIG_NAME);
        let text = fs::read_to_string(&config).unwrap();
        fs::write(
            config,
            text.replace("dependsOn: [main]", "dependsOn: [other]"),
        )
        .unwrap();
        drop(prior);
        assert!(runner.run_staged(&command).is_err());
        assert!(runner.dispatch_refused());
    }

    // rule: INV.RUNTIME.RUNNER-BASE-REFUSALS
    #[test]
    fn a_diverged_extension_offers_pull_with_its_exact_name_only() {
        let dir = dependency_project();
        let path = dir.path().join("ext/Configuration.xml");
        fs::create_dir(path.parent().unwrap()).unwrap();
        let model = |name: &str| {
            format!(
                r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses"><Configuration><Properties>{name}</Properties></Configuration></MetaDataObject>"#
            )
        };
        for (name, expected) in [
            ("<Name>ext</Name>", Some("ext")),
            ("<Name>ExtAlias</Name>", Some("ExtAlias")),
            ("<Name>one</Name><Name>two</Name>", None),
            ("", None),
        ] {
            fs::write(&path, model(name)).unwrap();
            let mut refused = captured("push-non-fast-forward-apply.json");
            refused["error"]["next"]["source_set"] = json!("ext");
            let runner = SequenceRunner::new(vec![process(refused, false)]);
            let reply = run(
                dir.path(),
                &prepared(dir.path(), Some("ext"), false, false),
                &runner,
            );
            assert_eq!(runner.call_count(), 1);
            let pull = &reply.next[0]["args"]["args"];
            assert_eq!(pull["sourceSet"], "ext");
            assert_eq!(pull["extension"].as_str(), expected);
            assert_eq!(
                reply.human_choice.unwrap().options[1].arguments["args"],
                *pull
            );
        }
    }

    // rule: INV.RUNTIME.DESTRUCTIVE-CONFIRMATION
    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn overwrite_does_not_follow_a_change_of_source_set_kind() {
        let root = workspace();
        let parse = |args: Value| {
            PreparedSourceImport::parse(
                &InvocationRequest::new(
                    ToolIdentity::Run,
                    args,
                    root.path().display().to_string(),
                    7000,
                )
                .unwrap(),
            )
        };
        let ask = json!({"op":"push","args":{"sourceSet":"main","force":true},"dryRun":false});
        let question = parse(ask).unwrap_err().human_choice.unwrap();
        let answer = Value::Object(question.options[0].arguments.clone());
        let admitted = parse(answer.clone()).unwrap();
        let path = root.path().join(CONFIG_NAME);
        let prior = fs::read_to_string(&path).unwrap();
        fs::write(
            &path,
            prior
                .replace("CONFIGURATION", "OLD")
                .replace("EXTENSION", "CONFIGURATION")
                .replace("OLD", "EXTENSION"),
        )
        .unwrap();
        assert!(parse(answer).is_err());
        let runner = SequenceRunner::new(vec![]);
        assert!(!run(root.path(), &admitted, &runner).ok);
        assert_eq!(runner.call_count(), 0);
    }

    /// rule: INV.RUNTIME.DESTRUCTIVE-CONFIRMATION
    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn overwrite_covers_dependencies_and_stops_on_a_changed_selection() {
        let root = dependency_project();
        let parse = |args: Value| {
            PreparedSourceImport::parse(
                &InvocationRequest::new(
                    ToolIdentity::Run,
                    args,
                    root.path().display().to_string(),
                    7000,
                )
                .unwrap(),
            )
        };
        let call = json!({"op":"push","args":{"sourceSet":"report","force":true},"dryRun":false});
        let choice = parse(call).unwrap_err().human_choice.unwrap();
        assert_eq!(
            choice.data.as_ref().unwrap()["sourceSets"],
            json!(["main", "ext"])
        );
        let confirmed = Value::Object(choice.options[0].arguments.clone());
        let admitted = parse(confirmed.clone()).unwrap();
        let config = root.path().join(CONFIG_NAME);
        let original = fs::read_to_string(&config).unwrap();
        fs::write(
            &config,
            original.replace("dependsOn: [main]", "dependsOn: [other]"),
        )
        .unwrap();
        assert!(parse(confirmed).is_err());
        let runner = SequenceRunner::new(vec![]);
        assert!(!run(root.path(), &admitted, &runner).ok);
        assert_eq!(runner.call_count(), 0);
    }

    /// rule: INV.RUNTIME.RUNNER-BASE-REFUSALS
    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn divergence_on_a_dependency_keeps_previous_effects_and_targets_that_dependency() {
        let root = dependency_project();
        fs::create_dir(root.path().join("ext")).unwrap();
        fs::write(root.path().join("ext/Configuration.xml"),"<MetaDataObject><Configuration><Properties><Name>CorpusExtension</Name></Properties></Configuration></MetaDataObject>").unwrap();
        for target in ["ext", "unknown", "report"] {
            let mut failed = captured("push-non-fast-forward-apply.json");
            failed["error"]["next"]["source_set"] = json!(target);
            failed["data"]["steps"] = json!([
                {"source_set":"main","ok":true,"mode":"full","applied":true},
                {"source_set":"ext","ok":false,"mode":"full","applied":false},
                {"source_set":"report","ok":true,"mode":"skipped","applied":false}
            ]);
            let runner = SequenceRunner::new(vec![process(failed, false)]);
            let result = run(
                root.path(),
                &prepared(root.path(), Some("report"), false, false),
                &runner,
            );
            assert!(!result.ok);
            assert_eq!(result.changed.len(), 1);
            assert_eq!(result.changed[0]["sourceSet"], "main");
            assert!(!result.summary.contains("loaded nothing"));
            if target == "ext" {
                let choice = result.human_choice.unwrap();
                assert!(choice.question.contains("«main»") && choice.question.contains("«ext»"));
                let data = choice.data.as_ref().unwrap();
                assert_eq!(data["sourceSet"], "ext");
                assert_eq!(data["sourceSets"], json!(["main", "ext"]));
                assert_eq!(choice.options[1].arguments["args"]["sourceSet"], "ext");
                assert_eq!(
                    choice.options[1].arguments["args"]["extension"],
                    "CorpusExtension"
                );
                assert_eq!(
                    result.next[0]["args"]["args"]["extension"],
                    "CorpusExtension"
                );
                assert!(choice.options[1].description.contains("CorpusExtension"));
                assert!(PreparedSourceImport::parse(
                    &InvocationRequest::new(
                        ToolIdentity::Run,
                        Value::Object(choice.options[0].arguments.clone()),
                        root.path().display().to_string(),
                        7000,
                    )
                    .unwrap()
                )
                .is_ok());
            } else {
                assert!(result.human_choice.is_none());
                assert!(result.next.is_empty());
            }
        }
    }

    /// rule: INV.RUNTIME.DESTRUCTIVE-CONFIRMATION
    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn changed_graph_with_the_same_write_set_invalidates_confirmation_and_admission() {
        let root = dependency_project();
        let parse = |args| {
            PreparedSourceImport::parse(
                &InvocationRequest::new(
                    ToolIdentity::Run,
                    args,
                    root.path().display().to_string(),
                    7000,
                )
                .unwrap(),
            )
        };
        let question =
            parse(json!({"op":"push","args":{"sourceSet":"report","force":true},"dryRun":false}))
                .unwrap_err()
                .human_choice
                .unwrap();
        let confirmed = Value::Object(question.options[0].arguments.clone());
        let admitted = parse(confirmed.clone()).unwrap();
        let config = root.path().join(CONFIG_NAME);
        let original = fs::read_to_string(&config).unwrap();
        fs::write(config, original.replace("[ext, main]", "[ext]")).unwrap();
        assert!(parse(confirmed).is_err());
        let runner = SequenceRunner::new(vec![]);
        let result = run(root.path(), &admitted, &runner);
        assert_eq!(runner.call_count(), 0);
        assert_eq!(result.diagnostics[0]["code"], "concurrent_change");
        assert!(result.changed.is_empty());
    }

    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn check_only_selected_step_names_and_count_before_writing() {
        let root = workspace();
        let config = root.path().join(CONFIG_NAME);
        let runner = SequenceRunner::new(vec![]);
        let main = prepared(root.path(), Some("main"), false, false);
        let invalid = "source-set: [{name: main, dependsOn: ['bad name']}, {name: 'bad name'}]";
        fs::write(&config, invalid).unwrap();
        assert!(!run(root.path(), &main, &runner).ok);
        let mut large = String::from("source-set:\n  - name: main\n");
        for n in 0..super::super::outcome::STEPS_MAX {
            large.push_str(&format!("  - name: unrelated{n}\n"));
        }
        fs::write(config, large).unwrap();
        let all = prepared(root.path(), None, false, false);
        assert!(!run(root.path(), &all, &runner).ok);
        assert_eq!(runner.call_count(), 0);
        let runner = SequenceRunner::new(vec![process(envelope(&[("main", full())], true), true)]);
        assert!(run(root.path(), &main, &runner).ok);
        assert_eq!(runner.call_count(), 1);
    }

    fn prepared(
        root: &Path,
        source_set: Option<&str>,
        full_rebuild: bool,
        dry_run: bool,
    ) -> PreparedSourceImport {
        PreparedSourceImport {
            projects: Default::default(),
            confirmed_selection: None,
            call: Map::new(),
            arguments: ImportArguments {
                source_set: source_set.map(str::to_string),
                full_rebuild,
                force: false,
            },
            dry_run,
            context: WorkspaceContext {
                cwd: root.to_path_buf(),
                workspace_root: root.to_path_buf(),
                cache_root: root.join(".build/unica"),
                workspace_epoch: 1,
            },
        }
    }

    fn tool(root: &Path) -> BundledTool {
        BundledTool {
            program: root.join("v8-runner"),
            warnings: Vec::new(),
            missing: None,
        }
    }

    /// Конверт `push` раннера 0.15.1 (форма шагов та же, что у `build` 0.9.0 с живой
    /// пробы): шаг на набор с режимом, `partial` приходит объектом с числом файлов,
    /// `applied` — дошёл ли шаг до конфигурации базы данных.
    fn envelope(steps: &[(&str, Value)], dispatched: bool) -> Value {
        json!({
            "ok": true,
            "command": "push",
            "duration_ms": 4,
            "data": {
                "ok": true,
                "provider_dispatched": dispatched,
                "steps": steps.iter().map(|(set, mode)| json!({
                    "source_set": set,
                    "mode": mode,
                    "ok": true,
                    "applied": dispatched && *mode != json!("skipped"),
                    "message": if dispatched {
                        "loaded via /opt/1cv8/8.3.27.2074/1cv8"
                    } else {
                        "full load selected by partial-load rules; planned, Designer not dispatched"
                    },
                    "duration_ms": 0
                })).collect::<Vec<_>>(),
                "duration_ms": 4
            },
            "warnings": [],
            "steps": []
        })
    }

    // rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn push_refuses_unknown_launch_options_before_dispatch() {
        let root = workspace();
        for dry_run in [true, false] {
            let request = InvocationRequest::new(
                ToolIdentity::Run,
                json!({"op":"push","args":{"sourceSet":"main","prepareLaunch":true},"dryRun":dry_run}),
                root.path().display().to_string(),
                5000,
            ).unwrap();
            let error = PreparedSourceImport::parse(&request).expect_err("unsupported argument");
            assert_eq!(error.diagnostics[0]["code"], "bad_value");
        }
    }

    fn full() -> Value {
        json!("full")
    }

    /// Набор внешних обработок раннер 0.17 только готовит к упаковке: его шаг
    /// пропущен и при полной загрузке, и это не частичный импорт и не пропуск
    /// по памяти раннера.
    #[test]
    fn an_external_set_is_skipped_even_by_a_full_push() {
        let root = workspace();
        let config = root.path().join(CONFIG_NAME);
        let text = fs::read_to_string(&config).unwrap();
        fs::write(
            &config,
            format!(
                "{text}  - name: tools
    type: EXTERNAL_DATA_PROCESSORS
    path: tools
"
            ),
        )
        .unwrap();
        let request = prepared(root.path(), None, true, true);
        let inputs = capture_inputs(&request).unwrap();
        let preview = envelope(
            &[
                ("main", full()),
                ("ext-sales", full()),
                ("tools", json!("skipped")),
            ],
            false,
        );
        let plan = validate_preview(&request, &inputs, &preview).unwrap();
        assert!(plan
            .iter()
            .any(|step| step.source_set == "tools" && step.external));
        assert_eq!(skipped_warning(&plan), None);

        // Набор конфигурации, пропущенный при полной загрузке, — по-прежнему
        // негодный план.
        let partial_plan = envelope(
            &[
                ("main", json!("skipped")),
                ("ext-sales", full()),
                ("tools", json!("skipped")),
            ],
            false,
        );
        assert!(validate_preview(&request, &inputs, &partial_plan).is_err());
    }

    fn partial(files: u64) -> Value {
        json!({"partial": {"file_count": files}})
    }

    fn run(root: &Path, prepared: &PreparedSourceImport, runner: &SequenceRunner) -> DomainResult {
        execute_with_resolved_runner(prepared, runner, CancellationToken::new(), &tool(root))
    }

    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn push_preview_rejects_a_plan_if_the_connection_changed_while_planning() {
        for name in [CONFIG_NAME, LOCAL_CONFIG_NAME] {
            let root = workspace();
            if name == LOCAL_CONFIG_NAME {
                fs::write(
                    root.path().join(name),
                    "infobases:\n  origin:\n    connection: 'File=build/ib'\n",
                )
                .unwrap();
            }
            let mut runner = SequenceRunner::new(vec![process(
                envelope(&[("main", full()), ("ext-sales", partial(3))], false),
                true,
            )]);
            runner.before_reply = Some(|command| {
                assert!(command.args.iter().any(|arg| arg == "--dry-run"));
                let local = command.cwd.join(LOCAL_CONFIG_NAME);
                let path = if local.exists() {
                    local
                } else {
                    command.cwd.join(CONFIG_NAME)
                };
                let old = fs::read_to_string(&path).unwrap();
                fs::write(path, old.replace("File=build/ib", "File=build/db")).unwrap();
            });
            let result = run(
                root.path(),
                &prepared(root.path(), None, false, true),
                &runner,
            );
            assert_eq!(
                result.diagnostics[0]["code"], "concurrent_change",
                "{result:?}"
            );
            assert!(result.data.is_none() && result.changed.is_empty());
            assert_eq!(runner.call_count(), 1);
        }
    }

    /// Перед вызовом раннера рабочая копия подготовлена: приватной копии
    /// конфигурации прежних версий Unica нет, а раннер читает конфигурацию
    /// проекта на месте по `--config`.
    /// rule: INV.RUNTIME.PLATFORM-LINE
    #[test]
    fn the_runner_reads_the_project_config_once_the_former_copy_is_gone() {
        let root = workspace();
        let former = root.path().join(".build/unica/runner-project");
        fs::create_dir_all(&former).unwrap();
        fs::write(former.join(LOCAL_CONFIG_NAME), "password: secret\n").unwrap();
        let runner = SequenceRunner::new(vec![process(json!({}), false)]);
        let prepared = prepared(root.path(), None, false, true);
        let result = super::super::super::runner::with_prepared_working_copy(
            root.path(),
            OPERATION,
            CancellationToken::new(),
            |cancellation| {
                execute_with_resolved_runner(&prepared, &runner, cancellation, &tool(root.path()))
            },
        );
        assert!(
            result
                .warnings
                .iter()
                .any(|warning| warning["code"] == "platform_line_written"),
            "{result:?}"
        );
        assert!(!former.exists());
        let args = runner.calls.lock().unwrap()[0].args.clone();
        let config = args.iter().position(|arg| arg == "--config").unwrap() + 1;
        assert_eq!(
            unica_workspace::paths::normalize_path_identity(Path::new(&args[config])).unwrap(),
            unica_workspace::paths::normalize_path_identity(&root.path().join(CONFIG_NAME))
                .unwrap()
        );
        let local = fs::read_to_string(root.path().join(LOCAL_CONFIG_NAME)).unwrap();
        assert!(local.contains("version: sources"), "{local}");
    }

    /// Без `force` защита поколения включена. Только при `force:true`
    /// раннер получает `--force`, а ответ называет перезапись.
    /// rule: INV.RUNTIME.COMPATIBLE-DEVELOPMENT-CYCLE
    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn force_is_optional_and_only_force_overwrites_the_infobase() {
        let root = workspace();
        let request = |args| {
            InvocationRequest::new(
                ToolIdentity::Run,
                json!({"op":"push","args":args,"dryRun":true}),
                root.path().display().to_string(),
                7000,
            )
            .unwrap()
        };
        for args in [json!({}), json!({"force": false}), json!({"full": true})] {
            let parsed = PreparedSourceImport::parse(&request(args.clone()))
                .unwrap_or_else(|_| panic!("{args} must be accepted"));
            assert!(!parsed.arguments.force, "{args}");
        }
        let forced = PreparedSourceImport::parse(&request(json!({"force":true,"full":true})))
            .unwrap_or_else(|_| panic!("force:true must be accepted"));
        assert!(forced.arguments.force && forced.arguments.full_rebuild);
        let refused = PreparedSourceImport::parse(&request(json!({"force":"yes"})))
            .expect_err("non-boolean force is refused");
        assert_eq!(refused.diagnostics[0]["code"], "bad_value");

        let runner = SequenceRunner::new(vec![process(
            envelope(&[("main", full()), ("ext-sales", full())], false),
            true,
        )]);
        let mut preview = prepared(root.path(), None, false, true);
        preview.arguments.force = true;
        let result = run(root.path(), &preview, &runner);
        assert!(result.ok, "{result:?}");
        let plan = &result.data.as_ref().unwrap()["plan"];
        assert_eq!(plan["force"], true);
        assert_eq!(plan["generationProtection"], false);
        assert_eq!(result.warnings[0]["code"], "infobase_overwritten");
        assert_eq!(
            result.warnings[0]["sourceSets"],
            json!(["main", "ext-sales"])
        );
        assert!(result.summary.contains("changes made in the infobase"));
        assert_eq!(result.next[0]["args"]["args"], json!({"force": true}));

        // Перезапись грузит всё целиком: частичный план под force — не наш план.
        let runner = SequenceRunner::new(vec![process(
            envelope(&[("main", full()), ("ext-sales", partial(1))], false),
            true,
        )]);
        let result = run(root.path(), &preview, &runner);
        assert_eq!(
            result.diagnostics[0]["code"], "invalid_result",
            "{result:?}"
        );

        let runner = SequenceRunner::new(vec![process(
            envelope(&[("main", full()), ("ext-sales", full())], true),
            true,
        )]);
        let mut apply = prepared(root.path(), None, false, false);
        apply.arguments.force = true;
        let result = run(root.path(), &apply, &runner);
        assert!(result.ok, "{result:?}");
        assert!(runner
            .joined_args(0)
            .ends_with("--json-message push --source-history-stdio --force"));
        let data = result.data.as_ref().unwrap();
        assert_eq!(data["force"], true);
        assert_eq!(data["generationProtection"], false);
        assert_eq!(result.warnings[0]["code"], "infobase_overwritten");
        assert!(result.summary.starts_with("push overwrote the infobase"));
    }

    #[test]
    fn arguments_are_closed_and_each_refusal_names_the_fix() {
        for (args, expected) in [
            (
                json!({"connection": "File=/x"}),
                "does not accept `connection`",
            ),
            (json!({"sourceSet": 7}), "must be the name of a source set"),
            (
                json!({"sourceSet": "../main"}),
                "must be the name of a source set",
            ),
            (json!({"fullRebuild": "yes"}), "fullRebuild must be boolean"),
        ] {
            let result = parse_import_arguments(args.as_object().unwrap())
                .err()
                .unwrap_or_else(|| panic!("{args} must be refused"));
            assert_eq!(result.diagnostics[0]["code"], "bad_value", "{args}");
            assert_eq!(result.diagnostics[0]["outcome"], "fixCall", "{args}");
            assert!(
                result.diagnostics[0]["message"]
                    .as_str()
                    .unwrap()
                    .contains(expected),
                "{args}: {result:?}"
            );
        }
        let accepted = parse_import_arguments(
            json!({"sourceSet": "main", "fullRebuild": true})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(accepted.source_set.as_deref(), Some("main"));
        assert!(accepted.full_rebuild);

        let root = workspace();
        let runner = SequenceRunner::new(Vec::new());
        let result = run(
            root.path(),
            &prepared(root.path(), Some("ext-purchases"), false, true),
            &runner,
        );
        assert_eq!(result.diagnostics[0]["code"], "bad_value", "{result:?}");
        assert!(result.diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .contains("declared source sets: main, ext-sales"));
        assert_eq!(runner.call_count(), 0);
    }

    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn preview_plans_every_declared_source_set_with_its_mode_without_dispatching_designer() {
        let root = workspace();
        let runner = SequenceRunner::new(vec![process(
            envelope(&[("main", full()), ("ext-sales", partial(3))], false),
            true,
        )]);
        let result = run(
            root.path(),
            &prepared(root.path(), None, false, true),
            &runner,
        );

        assert!(result.ok, "{result:?}");
        let data = result.data.as_ref().unwrap();
        assert_eq!(data["providerDispatched"], false);
        assert_eq!(data["plan"]["full"], false);
        assert_eq!(data["plan"]["steps"][0]["sourceSet"], "main");
        assert_eq!(data["plan"]["steps"][0]["mode"], "full");
        assert_eq!(data["plan"]["steps"][1]["sourceSet"], "ext-sales");
        assert_eq!(data["plan"]["steps"][1]["mode"], "partial");
        assert_eq!(data["plan"]["steps"][1]["files"], 3);
        assert_eq!(data["plan"]["targetStateKnownBeforeApply"], false);
        assert_eq!(data["plan"]["force"], false);
        assert_eq!(data["plan"]["generationProtection"], true);
        assert!(result.warnings.is_empty(), "{result:?}");
        assert!(result.rev.is_none());
        assert!(result.next[0]["args"].get("ifRev").is_none());
        assert_eq!(result.next[0]["args"]["dryRun"], false);
        assert_eq!(result.next[0]["args"]["args"], json!({}));
        assert!(result.changed.is_empty());
        let encoded = serde_json::to_string(&result).unwrap();
        assert!(!encoded.contains("1cv8"), "platform path leaked: {encoded}");
        assert!(!encoded.contains("--config"));
        assert!(runner
            .joined_args(0)
            .ends_with("--json-message push --source-history-stdio --dry-run"));
    }

    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn preview_of_one_source_set_with_full_rebuild_asks_the_runner_for_exactly_that() {
        let root = workspace();
        let runner = SequenceRunner::new(vec![process(
            envelope(&[("ext-sales", full())], false),
            true,
        )]);
        let result = run(
            root.path(),
            &prepared(root.path(), Some("ext-sales"), true, true),
            &runner,
        );

        assert!(result.ok, "{result:?}");
        assert_eq!(
            result.next[0]["args"]["args"],
            json!({"sourceSet": "ext-sales", "full": true})
        );
        assert!(result.summary.contains("source set `ext-sales`"));
        assert!(runner
            .joined_args(0)
            .ends_with("push --source-history-stdio ext-sales --full --dry-run"));

        // Частичный план вопреки полной пересборке — не наш план.
        let runner = SequenceRunner::new(vec![process(
            envelope(&[("ext-sales", partial(1))], false),
            true,
        )]);
        let result = run(
            root.path(),
            &prepared(root.path(), Some("ext-sales"), true, true),
            &runner,
        );
        assert_eq!(
            result.diagnostics[0]["code"], "invalid_result",
            "{result:?}"
        );
    }

    #[test]
    fn preview_accepts_cyrillic_and_legacy_ascii_source_set_from_public_run_request() {
        for name in ["Доработки", "1foo", "ДемонстрационноеРасширениеПримера1"]
        {
            let root = workspace();
            let config = root.path().join(CONFIG_NAME);
            let yaml = fs::read_to_string(&config)
                .unwrap()
                .replace("ext-sales", name);
            fs::write(config, yaml).unwrap();
            let request = InvocationRequest::new(
                ToolIdentity::Run,
                json!({"op": "push", "args": {"sourceSet": name}, "dryRun": true}),
                root.path().display().to_string(),
                7000,
            )
            .unwrap();
            let prepared = PreparedSourceImport::parse(&request).expect("declared source set");
            let runner =
                SequenceRunner::new(vec![process(envelope(&[(name, full())], false), true)]);
            let result = run(root.path(), &prepared, &runner);
            assert!(result.ok, "{name}: {result:?}");
            assert_eq!(
                result.data.as_ref().unwrap()["plan"]["steps"][0]["sourceSet"],
                name
            );
            assert!(runner
                .joined_args(0)
                .ends_with(&format!("push --source-history-stdio {name} --dry-run")));
            assert!(result.changed.is_empty());
        }
    }

    #[test]
    fn push_keeps_the_long_declared_name_in_the_applied_receipt() {
        let name = "ДемонстрационноеРасширениеПримера1";
        let root = workspace();
        let config = root.path().join(CONFIG_NAME);
        let yaml = fs::read_to_string(&config)
            .unwrap()
            .replace("ext-sales", name);
        fs::write(config, yaml).unwrap();
        let runner = SequenceRunner::new(vec![process(envelope(&[(name, full())], true), true)]);
        let result = run(
            root.path(),
            &prepared(root.path(), Some(name), false, false),
            &runner,
        );
        assert!(result.ok, "{result:?}");
        assert_eq!(result.data.unwrap()["steps"][0]["sourceSet"], name);
        assert_eq!(result.changed[0]["sourceSet"], name);
        assert!(runner
            .joined_args(0)
            .ends_with(&format!("push --source-history-stdio {name}")));

        let unknown = format!("{name}0");
        let runner = SequenceRunner::new(Vec::new());
        let result = run(
            root.path(),
            &prepared(root.path(), Some(&unknown), false, true),
            &runner,
        );
        assert_eq!(result.diagnostics[0]["code"], "bad_value");
        assert!(result.summary.contains("not declared in v8project.yaml"));
        assert_eq!(runner.call_count(), 0);
    }

    #[test]
    fn preview_of_all_sets_accepts_cyrillic_runner_step() {
        let root = workspace();
        let config = root.path().join(CONFIG_NAME);
        let yaml = fs::read_to_string(&config)
            .unwrap()
            .replace("ext-sales", "Доработки");
        fs::write(config, yaml).unwrap();
        let request = InvocationRequest::new(
            ToolIdentity::Run,
            json!({"op": "push", "args": {"force": true}, "dryRun": true}),
            root.path().display().to_string(),
            7000,
        )
        .unwrap();
        let prepared = PreparedSourceImport::parse(&request).unwrap();
        let runner = SequenceRunner::new(vec![process(
            envelope(&[("main", full()), ("Доработки", full())], false),
            true,
        )]);
        let result = run(root.path(), &prepared, &runner);
        assert!(result.ok, "{result:?}");
        assert_eq!(
            result.data.as_ref().unwrap()["plan"]["steps"][1]["sourceSet"],
            "Доработки"
        );
        assert!(result.changed.is_empty());
    }

    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn preview_refuses_other_sets_a_dispatched_designer_and_edt_sources() {
        let root = workspace();
        let runner = SequenceRunner::new(vec![process(envelope(&[("main", full())], false), true)]);
        let result = run(
            root.path(),
            &prepared(root.path(), None, false, true),
            &runner,
        );
        assert_eq!(
            result.diagnostics[0]["code"], "invalid_result",
            "{result:?}"
        );

        let runner = SequenceRunner::new(vec![process(
            envelope(&[("main", full()), ("ext-sales", full())], true),
            true,
        )]);
        let result = run(
            root.path(),
            &prepared(root.path(), None, false, true),
            &runner,
        );
        assert_eq!(
            result.diagnostics[0]["code"], "invalid_result",
            "{result:?}"
        );
        assert!(result.diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .contains("not dispatched"));

        let runner = SequenceRunner::new(vec![process(
            envelope(
                &[("main", json!("edt_export")), ("ext-sales", full())],
                false,
            ),
            true,
        )]);
        let result = run(
            root.path(),
            &prepared(root.path(), None, false, true),
            &runner,
        );
        assert_eq!(result.diagnostics[0]["code"], "invalid_state", "{result:?}");
        assert!(result.diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .contains("Designer sources only"));
    }

    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn direct_apply_checks_its_plan_and_attributes_the_infobase_state_to_the_provider() {
        let root = workspace();
        let plan = [("main", full()), ("ext-sales", partial(3))];
        let runner = SequenceRunner::new(vec![process(envelope(&plan, true), true)]);

        let result = run(
            root.path(),
            &prepared(root.path(), None, false, false),
            &runner,
        );

        assert!(result.ok, "{result:?}");
        assert_eq!(runner.call_count(), 1);
        assert!(runner
            .joined_args(0)
            .ends_with("--json-message push --source-history-stdio"));
        let data = result.data.as_ref().unwrap();
        assert_eq!(data["providerDispatched"], true);
        assert_eq!(data["steps"][1]["mode"], "partial");
        assert_eq!(data["steps"][1]["files"], 3);
        assert_eq!(data["targetStateAttestedBy"], "provider");
        assert_eq!(result.changed.len(), 2);
        assert_eq!(result.changed[0]["infobase"], true);
        assert_eq!(result.changed[0]["sourceSet"], "main");
        assert_eq!(result.changed[1]["mode"], "partial");
        assert!(result.changed[0].get("path").is_none());
        assert!(result.artifacts.is_empty());
        assert!(result.rev.is_none());
        // Настоящая загрузка всех наборов отвечает как прежде: импорт,
        // засвидетельствованный провайдером, без оговорок о пропуске.
        assert_eq!(
            result.summary,
            "push imported 2 source sets; generation protection was enabled; the runner did not report which sets, if any, had their generation checked before loading; the infobase state is attested by the provider"
        );
        assert_eq!(data["force"], false);
        assert_eq!(data["generationProtection"], true);
        assert!(data.get("generationChecked").is_none(), "{data}");
        assert!(result.warnings.is_empty(), "{result:?}");
        assert!(result.next.is_empty(), "{result:?}");
        assert!(data.get("targetStateKnownAfterApply").is_none());
        let encoded = serde_json::to_string(&result).unwrap();
        assert!(!encoded.contains("1cv8"), "platform path leaked: {encoded}");
    }

    fn skipped() -> Value {
        json!("skipped")
    }

    /// Пропуск раннера 0.12.0, снятый вживую (#1240): шаг `skipped` с
    /// `no changes`, платформа не запускалась.
    fn skipped_envelope(sets: &[&str]) -> Value {
        let mut envelope = envelope(
            &sets.iter().map(|set| (*set, skipped())).collect::<Vec<_>>(),
            false,
        );
        for step in envelope["data"]["steps"].as_array_mut().unwrap() {
            step["message"] = json!("no changes");
        }
        envelope
    }

    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn apply_where_the_runner_skipped_every_set_names_the_infobase_state_unverified() {
        let root = workspace();
        let sets = ["main", "ext-sales"];
        let runner = SequenceRunner::new(vec![process(skipped_envelope(&sets), true)]);

        let result = run(
            root.path(),
            &prepared(root.path(), None, false, false),
            &runner,
        );

        assert!(result.ok, "{result:?}");
        assert_eq!(runner.call_count(), 1);
        assert_eq!(
            result.summary,
            "push loaded nothing into the infobase for 2 source sets: the runner found no changes against its memory of earlier exchanges and, loading nothing, did not compare the infobase generation; the infobase state was not verified"
        );
        let data = result.data.as_ref().unwrap();
        // Защита поколения включена, но сверки не было: раннер сверяет
        // поколение только перед загрузкой набора.
        assert_eq!(data["generationProtection"], true);
        assert_eq!(data["generationChecked"], false);
        assert_eq!(data["providerDispatched"], false);
        assert_eq!(data["targetStateKnownAfterApply"], false);
        assert!(data.get("targetStateAttestedBy").is_none(), "{data}");
        assert!(data.get("appliesDatabaseConfiguration").is_none(), "{data}");
        assert_eq!(data["steps"][0]["mode"], "skipped");
        assert_eq!(data["steps"][1]["mode"], "skipped");
        assert!(result.changed.is_empty(), "{result:?}");
        assert_eq!(result.warnings.len(), 1, "{result:?}");
        assert_eq!(result.warnings[0]["code"], "infobase_state_unverified");
        assert_eq!(
            result.warnings[0]["sourceSets"],
            json!(["main", "ext-sales"])
        );
        // Полная загрузка нужна не всегда: предупреждение называет условие.
        let message = result.warnings[0]["message"].as_str().unwrap();
        assert!(
            message.contains("changed outside this working copy")
                && message.contains("did not check the infobase")
                && message.contains("non_fast_forward")
                && message.contains("nothing needs to be done"),
            "{message}"
        );
        assert!(result.diagnostics.is_empty(), "{result:?}");
        // Путь к известному состоянию — превью полной загрузки, а не исполнение.
        assert_eq!(result.next.len(), 1, "{result:?}");
        assert_eq!(result.next[0]["args"]["dryRun"], true);
        // Полная загрузка без force: перед загрузкой она сверит поколение и
        // ушедшую вперёд базу не перезапишет.
        assert_eq!(result.next[0]["args"]["args"], json!({"full": true}));
        assert!(
            result.next[0]["reason"].as_str().unwrap().starts_with(
                "only if the infobase may have been changed outside this working copy"
            ),
            "{:?}",
            result.next[0]
        );

        // Превью того же пропуска говорит то же заранее.
        let runner = SequenceRunner::new(vec![process(skipped_envelope(&sets), true)]);
        let preview = run(
            root.path(),
            &prepared(root.path(), None, false, true),
            &runner,
        );
        assert!(preview.ok, "{preview:?}");
        assert!(
            preview
                .summary
                .starts_with("push planned no load for 2 source sets"),
            "{}",
            preview.summary
        );
        assert_eq!(preview.warnings[0]["code"], "infobase_state_unverified");
        // Первой идёт исполнение текущих аргументов, полная загрузка — второй
        // и с условием.
        assert_eq!(preview.next[0]["args"]["dryRun"], false);
        assert!(preview.next[0]["args"]["args"].get("full").is_none());
        assert_eq!(preview.next[1]["args"]["args"]["full"], true);
        assert_eq!(preview.next[1]["args"]["dryRun"], true);
        assert!(preview.next[1]["reason"]
            .as_str()
            .unwrap()
            .starts_with("only if"));
    }

    /// Исполнение не запускает preview раннера: проект EDT отклоняется до
    /// любого вызова раннера, и база не трогается.
    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn an_edt_project_is_refused_before_any_runner_call() {
        let root = workspace();
        let config = root.path().join(CONFIG_NAME);
        let text = fs::read_to_string(&config).unwrap();
        assert!(text.contains("format: DESIGNER"), "{text}");
        fs::write(&config, text.replace("format: DESIGNER", "format: EDT")).unwrap();
        for dry_run in [true, false] {
            let runner = SequenceRunner::new(vec![]);
            let result = run(
                root.path(),
                &prepared(root.path(), None, false, dry_run),
                &runner,
            );
            assert_eq!(runner.call_count(), 0, "{dry_run}");
            assert_eq!(result.diagnostics[0]["code"], "invalid_state", "{result:?}");
            assert!(result.summary.contains("EDT"), "{result:?}");
        }
    }

    /// `force:true` требует полной загрузки каждого набора: пропуск под ним —
    /// не тот план, но база не тронута.
    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn apply_that_skips_a_set_under_force_is_a_concurrent_change() {
        let root = workspace();
        let sets = ["main", "ext-sales"];
        let runner = SequenceRunner::new(vec![process(skipped_envelope(&sets), true)]);
        let mut apply = prepared(root.path(), None, false, false);
        apply.arguments.force = true;
        let result = run(root.path(), &apply, &runner);
        assert_eq!(
            result.diagnostics[0]["code"], "concurrent_change",
            "{result:?}"
        );
        assert!(result.diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .contains("loaded nothing"));
        assert!(result.changed.is_empty(), "{result:?}");
    }

    /// Частичная загрузка под `force:true` — не тот план, а база уже
    /// изменена: отказ говорит это и называет наборы, чтобы следующий шаг
    /// не исходил из прежнего состояния базы.
    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn apply_that_loads_partially_under_force_names_the_changed_infobase() {
        let root = workspace();
        let runner = SequenceRunner::new(vec![process(
            envelope(&[("main", partial(2)), ("ext-sales", skipped())], true),
            true,
        )]);
        let mut apply = prepared(root.path(), None, false, false);
        apply.arguments.force = true;
        let result = run(root.path(), &apply, &runner);
        assert!(!result.ok);
        assert_eq!(
            result.diagnostics[0]["code"], "concurrent_change",
            "{result:?}"
        );
        let message = result.diagnostics[0]["message"].as_str().unwrap();
        assert!(
            message.contains("already loaded main into the infobase")
                && message.contains("infobase configuration was changed"),
            "{message}"
        );
        assert_eq!(result.changed.len(), 1, "{result:?}");
        assert_eq!(result.changed[0]["infobase"], true);
        assert_eq!(result.changed[0]["sourceSet"], "main");
        assert_eq!(result.changed[0]["mode"], "partial");
    }

    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn apply_names_only_loaded_sets_as_changed_and_the_skipped_ones_as_unverified() {
        let root = workspace();
        let plan = [("main", full()), ("ext-sales", skipped())];
        let runner = SequenceRunner::new(vec![process(envelope(&plan, true), true)]);

        let result = run(
            root.path(),
            &prepared(root.path(), None, false, false),
            &runner,
        );

        assert!(result.ok, "{result:?}");
        assert_eq!(
            result.data.as_ref().unwrap()["targetStateAttestedBy"],
            "provider"
        );
        assert_eq!(result.changed.len(), 1, "{result:?}");
        assert_eq!(result.changed[0]["sourceSet"], "main");
        assert_eq!(result.warnings.len(), 1, "{result:?}");
        assert_eq!(result.warnings[0]["code"], "infobase_state_unverified");
        assert_eq!(result.warnings[0]["sourceSets"], json!(["ext-sales"]));
        assert_eq!(
            result.summary,
            format!("{MAIN_IMPORT_SUMMARY}; 1 skipped source set(s) were not loaded and their infobase state was not verified")
        );
    }

    /// Конверт закреплённого раннера 0.15.1, снятый вживую
    /// (`tests/fixtures/v8_runner_015/README.md`).
    fn captured(name: &str) -> Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/v8_runner_015")
            .join(name);
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    /// Конверт раннера 0.17 (`tests/fixtures/v8_runner_017`).
    fn captured_017(name: &str) -> Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/v8_runner_017")
            .join(name);
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    /// Отказ без памяти о базе в чужой рабочей копии, снятый на 0.15.1, под
    /// кодом раннера 0.17: конверт 5 переименовал `no_memory` в
    /// `untracked_base`, не меняя ни условий, ни остального конверта.
    fn untracked_015(name: &str) -> Value {
        let mut envelope = captured(name);
        assert_eq!(envelope["error"]["code"], "no_memory", "{name}");
        envelope["error"]["code"] = json!("untracked_base");
        envelope["error"]["kind"] = json!("untracked_base");
        envelope
    }

    /// Конверт раннера 0.14.0 (`tests/fixtures/v8_runner_014`): только отказы
    /// до шагов, форма которых в 0.15 не менялась; на 0.15.1 вживую не сняты.
    fn captured_014(name: &str) -> Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/v8_runner_014")
            .join(name);
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    /// Конверты раннера 0.14.0, снятые вживую: базу
    /// перезаписала другая рабочая копия, а раннер этой копии пропустил набор
    /// по своей памяти и поколение базы не сверял.
    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn captured_runner_skip_is_answered_as_an_unverified_infobase_state() {
        let root = workspace();
        let runner = SequenceRunner::new(vec![process(captured("push-skipped-apply.json"), true)]);
        let result = run(
            root.path(),
            &prepared(root.path(), Some("main"), false, false),
            &runner,
        );
        assert!(result.ok, "{result:?}");
        assert!(
            result.summary.starts_with("push loaded nothing"),
            "{result:?}"
        );
        assert!(result.changed.is_empty(), "{result:?}");
        assert_eq!(result.warnings[0]["code"], "infobase_state_unverified");
        assert_eq!(result.warnings[0]["sourceSets"], json!(["main"]));
        let data = result.data.as_ref().unwrap();
        assert_eq!(data["targetStateKnownAfterApply"], false);
        assert!(data.get("targetStateAttestedBy").is_none(), "{data}");

        // Без признака запуска платформы ответ раннера не принимается.
        let mut apply = captured("push-skipped-apply.json");
        apply["data"]
            .as_object_mut()
            .unwrap()
            .remove("provider_dispatched");
        let runner = SequenceRunner::new(vec![process(apply, true)]);
        let result = run(
            root.path(),
            &prepared(root.path(), Some("main"), false, false),
            &runner,
        );
        assert_eq!(
            result.diagnostics[0]["code"], "invalid_result",
            "{result:?}"
        );
        assert!(result.diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .contains("did not report whether"));
    }

    const MAIN_IMPORT_SUMMARY: &str = "push imported source set `main`; generation protection was enabled; the runner did not report which sets, if any, had their generation checked before loading; the infobase state is attested by the provider";

    /// Первая загрузка в пустую базу, повтор с записью поколения и смена
    /// инструмента могут дать одинаковые шаги. Исполнитель загрузки известен,
    /// но результат сверки перед ней в шаге не передаётся.
    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    /// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
    #[test]
    fn a_full_import_does_not_infer_a_generation_check_from_the_loading_tool() {
        let root = workspace();
        let request = prepared(root.path(), Some("main"), true, false);

        for tool in ["designer", "designer", "ibcmd"] {
            let mut answer = envelope(&[("main", full())], true);
            answer["data"]["provider"] = json!({
                "selected": tool,
                "origin": {"kind": "override", "file": "v8project.yaml"}
            });
            let runner = SequenceRunner::new(vec![process(answer, true)]);

            let result = run(root.path(), &request, &runner);
            assert!(result.ok, "{result:?}");
            let data = result.data.as_ref().unwrap();
            assert_eq!(data["generationProtection"], true);
            assert!(data.get("generationChecked").is_none(), "{data}");
            assert_eq!(data["targetStateAttestedBy"], "provider");
            assert_eq!(result.changed.len(), 1);
            assert_eq!(result.changed[0]["sourceSet"], "main");
            assert_eq!(result.changed[0]["mode"], "full");
            assert_eq!(result.summary, MAIN_IMPORT_SUMMARY);
        }
    }

    /// Первые `push` после `infobase create`, снятые вживую
    /// (`tests/fixtures/v8_runner_015/README.md`). Создание собрало базу
    /// с основной конфигурацией и записало память о наборе: первый `push` без
    /// правок ничего не грузит и честно называет состояние базы непроверенным,
    /// а `push` после правки грузит набор без отказа `untracked_base`. Записи
    /// поколения до этой загрузки нет, и ответ не выдаёт её за сверенную.
    /// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
    #[test]
    fn captured_first_pushes_after_create_skip_the_assembled_set_and_load_an_edit() {
        let root = workspace();
        let runner = SequenceRunner::new(vec![process(
            captured("push-after-create-apply.json"),
            true,
        )]);
        let result = run(
            root.path(),
            &prepared(root.path(), Some("main"), false, false),
            &runner,
        );
        assert!(result.ok, "{result:?}");
        assert!(
            result.summary.starts_with("push loaded nothing"),
            "{result:?}"
        );
        assert!(result.changed.is_empty(), "{result:?}");
        assert_eq!(result.warnings[0]["code"], "infobase_state_unverified");

        let runner =
            SequenceRunner::new(vec![process(captured("push-after-edit-apply.json"), true)]);
        let result = run(
            root.path(),
            &prepared(root.path(), Some("main"), false, false),
            &runner,
        );
        assert!(result.ok, "{result:?}");
        assert!(!runner.joined_args(0).contains("--force"));
        let data = result.data.as_ref().unwrap();
        assert_eq!(data["force"], false);
        assert_eq!(data["providerDispatched"], true);
        assert_eq!(data["steps"][0]["mode"], "partial");
        assert_eq!(data["targetStateAttestedBy"], "provider");
        assert_eq!(result.changed.len(), 1, "{result:?}");
        assert_eq!(result.changed[0]["sourceSet"], "main");
        assert_eq!(result.changed[0]["mode"], "partial");
        // Режим защиты включён, но записи поколения у раннера ещё нет:
        // ответ не выдаёт эту загрузку за сверенную.
        assert_eq!(data["generationProtection"], true);
        assert!(data.get("generationChecked").is_none(), "{data}");
        assert_eq!(result.summary, MAIN_IMPORT_SUMMARY);
    }

    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn apply_refuses_a_dispatch_flag_that_contradicts_the_steps() {
        let root = workspace();
        // Набор загружен и применён, а платформа не запускалась.
        let plan = [("main", full()), ("ext-sales", skipped())];
        let mut undispatched = envelope(&plan, false);
        undispatched["data"]["steps"][0]["applied"] = json!(true);
        let runner = SequenceRunner::new(vec![process(undispatched, true)]);
        let result = run(
            root.path(),
            &prepared(root.path(), None, false, false),
            &runner,
        );
        assert_eq!(
            result.diagnostics[0]["code"], "invalid_result",
            "{result:?}"
        );
        assert!(result.diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .contains("without dispatching the platform"));
    }

    /// Исполнение не повторяет preview: план, который раннер исполнил,
    /// сверяется с аргументами вызова. Лишний набор — не тот план, и база
    /// уже изменена: отказ называет загруженные наборы.
    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn apply_refuses_a_plan_for_other_source_sets_than_requested() {
        let root = workspace();
        let runner = SequenceRunner::new(vec![process(
            envelope(&[("main", full()), ("ext-sales", full())], true),
            true,
        )]);
        let result = run(
            root.path(),
            &prepared(root.path(), Some("main"), false, false),
            &runner,
        );
        assert_eq!(runner.call_count(), 1);
        assert!(!runner.joined_args(0).contains("--dry-run"));
        assert_eq!(
            result.diagnostics[0]["code"], "concurrent_change",
            "{result:?}"
        );
        let message = result.diagnostics[0]["message"].as_str().unwrap();
        assert!(
            message.contains("different plan than the call requested")
                && message.contains("already loaded main, ext-sales"),
            "{message}"
        );
        assert_eq!(result.changed.len(), 2, "{result:?}");
    }

    /// rule: INV.RUNTIME.RUNNER-BASE-REFUSALS
    #[test]
    fn runner_refusals_keep_their_outcome() {
        let root = workspace();
        let failure = |code: &str| {
            json!({
                "ok": false,
                "command": "push",
                "duration_ms": 0,
                "data": {"ok": false, "provider_dispatched": true, "steps": [
                    {"source_set": "main", "mode": "full", "ok": false, "message": "refused", "duration_ms": 0}
                ]},
                "warnings": [],
                "steps": [],
                "error": {"code": code, "kind": "platform", "message": "refused"}
            })
        };
        for (code, expected, outcome) in [
            (
                "platform_failure",
                "provider_unavailable",
                Outcome::NeedsHuman,
            ),
            ("workspace_busy", "concurrent_change", Outcome::RetryAsIs),
            ("infobase_busy", "concurrent_change", Outcome::RetryAsIs),
            ("non_fast_forward", "invalid_state", Outcome::NeedsHuman),
            ("untracked_base", "invalid_state", Outcome::NeedsHuman),
            ("invalid_argument", "bad_value", Outcome::FixCall),
        ] {
            let runner = SequenceRunner::new(vec![process(failure(code), false)]);
            let result = run(
                root.path(),
                &prepared(root.path(), None, false, true),
                &runner,
            );
            assert_eq!(result.diagnostics[0]["code"], expected, "{code}");
            assert_eq!(result.diagnostics[0]["outcome"], outcome.as_str(), "{code}");
            assert_eq!(map_runner_code(code).outcome(), outcome, "{code}");
        }
    }

    /// Живые отказы раннера 0.14.0 (`tests/fixtures/v8_runner_014/`): база ушла
    /// вперёд записи и памяти о базе нет. Unica ничего не перезаписывает сама:
    /// отказ несёт оба поколения и два выхода превью — выгрузку набора и
    /// перезапись базы через `force:true`.
    /// rule: INV.RUNTIME.RUNNER-BASE-REFUSALS
    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn captured_exchange_refusals_name_both_ways_out_and_the_generations() {
        let root = workspace();
        let runner = SequenceRunner::new(vec![process(
            captured("push-non-fast-forward-apply.json"),
            false,
        )]);
        let result = run(
            root.path(),
            &prepared(root.path(), Some("main"), true, false),
            &runner,
        );
        assert!(runner
            .joined_args(0)
            .ends_with("push --source-history-stdio main --full"));
        assert_eq!(result.diagnostics[0]["code"], "invalid_state", "{result:?}");
        assert_eq!(result.diagnostics[0]["outcome"], "needsHuman");
        let message = result.diagnostics[0]["message"].as_str().unwrap();
        assert!(message.contains("moved ahead"), "{message}");
        // Команды командной строки раннера и пути проекта наружу не идут.
        assert!(
            !message.contains("v8-runner")
                && !message.contains("--force")
                && !message.contains("/workspace"),
            "{message}"
        );
        let data = result.data.as_ref().unwrap();
        assert_eq!(data["runnerCode"], "non_fast_forward");
        assert_eq!(data["sourceSet"], "main");
        assert_eq!(
            data["baseGeneration"],
            "59b683d1a9fe984f8fe7fa810e5702a000000000"
        );
        assert_eq!(
            data["localGeneration"],
            "32fdb66afb9dda48acedb7152cf0cb3500000000"
        );
        assert!(result.changed.is_empty(), "{result:?}");
        assert_eq!(result.next.len(), 2, "{result:?}");
        assert_eq!(result.next[0]["args"]["op"], "pull");
        assert_eq!(result.next[0]["args"]["dryRun"], true);
        assert_eq!(
            result.next[0]["args"]["args"],
            json!({"force": true, "sourceSet": "main"})
        );
        assert_eq!(result.next[1]["args"]["op"], "push");
        assert_eq!(result.next[1]["args"]["dryRun"], true);
        assert_eq!(
            result.next[1]["args"]["args"],
            json!({"force": true, "sourceSet": "main", "full": true})
        );

        // Превью без памяти о базе отказывает тем же родом и до запуска платформы.
        let runner = SequenceRunner::new(vec![process(
            captured_017("push-untracked-base-preview.json"),
            false,
        )]);
        let result = run(
            root.path(),
            &prepared(root.path(), None, false, true),
            &runner,
        );
        assert_eq!(runner.call_count(), 1);
        assert_eq!(result.diagnostics[0]["code"], "invalid_state", "{result:?}");
        let data = result.data.as_ref().unwrap();
        assert_eq!(data["runnerCode"], "untracked_base");
        assert_eq!(data["sourceSet"], "main");
        assert!(data.get("baseGeneration").is_none(), "{data}");
        assert_eq!(result.next[0]["args"]["op"], "pull");
        // Перезапись — того набора, о котором отказ, а не всех наборов.
        assert_eq!(
            result.next[1]["args"]["args"],
            json!({"force": true, "sourceSet": "main"})
        );
    }

    /// При смене инструмента отказ возможен и без сравнимой записи.
    /// Даже текст о расхождении без пары поколений не подтверждает его.
    /// rule: INV.RUNTIME.RUNNER-BASE-REFUSALS
    #[test]
    fn a_non_fast_forward_without_generations_does_not_claim_the_base_moved_ahead() {
        let root = workspace();
        let mut refusal = captured("push-non-fast-forward-apply.json");
        let error = refusal["error"].as_object_mut().unwrap();
        error.remove("base_generation");
        error.remove("local_generation");
        let runner = SequenceRunner::new(vec![process(refusal, false)]);

        let result = run(
            root.path(),
            &prepared(root.path(), Some("main"), true, false),
            &runner,
        );
        assert!(!result.ok, "{result:?}");
        let data = result.data.as_ref().unwrap();
        assert_eq!(data["runnerCode"], "non_fast_forward");
        assert_eq!(data["sourceSet"], "main");
        assert!(data.get("baseGeneration").is_none(), "{data}");
        assert!(data.get("localGeneration").is_none(), "{data}");
        let message = result.diagnostics[0]["message"].as_str().unwrap();
        assert!(
            message.contains("does not establish the current infobase state"),
            "{message}"
        );
        assert!(!message.contains("moved ahead"), "{message}");
        assert!(result.changed.is_empty());
    }

    /// Исполняемый `push` с `force:true` идёт только с согласия человека.
    /// Без него — отказ `cancelled` с вопросом-подтверждением по
    /// согласованному тексту: база названа, набор один — «набора», несколько —
    /// «наборов». Подтверждение годится только для того же вызова. Превью не
    /// спрашивает.
    /// rule: INV.RUNTIME.DESTRUCTIVE-CONFIRMATION
    /// rule: INV.MCP.HUMAN-CHOICE
    #[test]
    fn an_executing_push_with_force_runs_only_with_the_persons_confirmation() {
        let root = workspace();
        let request = |arguments: Value| {
            InvocationRequest::new(
                ToolIdentity::Run,
                arguments,
                root.path().display().to_string(),
                7000,
            )
            .unwrap()
        };
        let call = json!({"op":"push","args":{"force":true,"sourceSet":"main"},"dryRun":false});

        let refused = PreparedSourceImport::parse(&request(call.clone()))
            .expect_err("force without a confirmation is not executed");
        assert_eq!(refused.diagnostics[0]["code"], "cancelled");
        let choice = refused.human_choice.as_deref().expect("a confirmation");
        // Надписи согласованы: менять их — только вместе с этим тестом.
        assert_eq!(choice.code, "infobase.push_force");
        assert_eq!(
            choice.question,
            "Перезаписать базу «origin» исходниками набора «main»?"
        );
        assert!(choice.proceeds_unasked);
        assert_eq!(choice.options.len(), 1);
        assert_eq!(choice.options[0].title, "Перезаписать базу");
        assert_eq!(
            choice.options[0].description,
            "изменения, сделанные в базе после последнего обмена, пропадут"
        );
        assert_eq!(
            choice.data,
            Some(json!({"infobase": "origin", "sourceSets": ["main"]}))
        );
        assert_eq!(
            Value::Object(without_confirmation(&choice.options[0].arguments)),
            call
        );

        let confirmed = choice.options[0].arguments.clone();
        let executed = PreparedSourceImport::parse(&request(Value::Object(confirmed.clone())))
            .expect("a confirmed force is executed");
        assert!(executed.arguments.force && !executed.dry_run);

        // Подтверждение одного набора не перезаписывает базу другим.
        let mut other = confirmed;
        other["args"]["sourceSet"] = json!("ext-sales");
        assert!(PreparedSourceImport::parse(&request(Value::Object(other))).is_err());

        let all = PreparedSourceImport::parse(&request(
            json!({"op":"push","args":{"force":true},"dryRun":false}),
        ))
        .expect_err("all sets need a confirmation too");
        assert_eq!(
            all.human_choice.as_deref().unwrap().question,
            "Перезаписать базу «origin» исходниками наборов «main», «ext-sales»?"
        );

        let preview = PreparedSourceImport::parse(&request(
            json!({"op":"push","args":{"force":true,"sourceSet":"main"},"dryRun":true}),
        ))
        .expect("a preview is not asked");
        assert!(preview.arguments.force && preview.dry_run);
        let unforced = PreparedSourceImport::parse(&request(
            json!({"op":"push","args":{"sourceSet":"main"},"dryRun":false}),
        ))
        .expect("a push without force is not asked");
        assert!(!unforced.arguments.force);
    }
    /// Исполняемый `push`, которому база и набор разошлись, несёт вопрос
    /// человеку с согласованными надписями — базу, набор и что теряет каждый
    /// выбор — и готовые вызовы: `push` с `force:true` и полный `pull` того
    /// же набора. Превью вопроса не несёт: выбор исполнял бы
    /// изменение. Сам `force` вопрос не добавляет — только выбранный вызов.
    /// rule: INV.RUNTIME.RUNNER-BASE-REFUSALS
    /// rule: INV.RUNTIME.DESTRUCTIVE-CONFIRMATION
    #[test]
    fn an_executing_push_offers_the_person_a_choice_and_a_preview_does_not() {
        let root = workspace();
        let runner = SequenceRunner::new(vec![process(
            captured("push-non-fast-forward-apply.json"),
            false,
        )]);
        let result = run(
            root.path(),
            &prepared(root.path(), Some("main"), true, false),
            &runner,
        );
        let choice = result.human_choice.as_deref().expect("a choice");
        assert!(choice.data.as_ref().unwrap().get("sourceSets").is_none());
        // Надписи согласованы: менять их — только вместе с этим тестом.
        assert_eq!(
            choice.question,
            "База «origin» и исходники набора «main» разошлись."
        );
        let labels: Vec<(&str, &str, &str)> = choice
            .options
            .iter()
            .map(|option| {
                (
                    option.id.as_str(),
                    option.title.as_str(),
                    option.description.as_str(),
                )
            })
            .collect();
        assert_eq!(
            labels,
            [
                (
                    "overwrite",
                    "Перезаписать базу",
                    "изменения, сделанные в базе, пропадут"
                ),
                (
                    "pull",
                    "Перезаписать исходники",
                    "несохранённые правки файлов пропадут"
                ),
            ]
        );
        assert_eq!(choice.options[0].tool, "unica.run");
        assert_eq!(
            Value::Object(without_confirmation(&choice.options[0].arguments)),
            json!({"op": "push", "args": {"force": true, "sourceSet": "main", "full": true}, "dryRun": false})
        );
        // Выбор уже разрешает загрузить именно те исходники, о которых спрашивали.
        let overwrite = InvocationRequest::new(
            ToolIdentity::Run,
            Value::Object(choice.options[0].arguments.clone()),
            root.path().display().to_string(),
            7000,
        )
        .unwrap();
        PreparedSourceImport::parse(&overwrite).unwrap();
        assert_eq!(
            Value::Object(choice.options[1].arguments.clone()),
            json!({"op": "pull", "args": {"force": true, "sourceSet": "main"}, "dryRun": false})
        );
        // «Перезаписать исходники» согласием не засчитывается: несохранённые
        // правки проверяет вопрос самого `pull` (INV.RUNTIME.DESTRUCTIVE-CONFIRMATION).
        assert!(!choice.options[1]
            .arguments
            .contains_key(unica_execution_contract::invocation::HUMAN_CONFIRMATION_KEY));

        let runner = SequenceRunner::new(vec![process(
            untracked_015("push-no-memory-preview.json"),
            false,
        )]);
        let preview = run(
            root.path(),
            &prepared(root.path(), None, false, true),
            &runner,
        );
        assert_eq!(preview.diagnostics[0]["code"], "invalid_state");
        assert!(preview.human_choice.is_none(), "{preview:?}");

        let project = root.path().join(CONFIG_NAME);
        let config = fs::read_to_string(&project).unwrap();
        fs::write(&project, config.replace("path: main", "path: other")).unwrap();
        let refused = PreparedSourceImport::parse(&overwrite).unwrap_err();
        let again = refused.human_choice.unwrap();
        assert_eq!(again.code, PUSH_FORCE_CODE);
        assert_eq!(again.question, push_force_question(&["main".to_string()]));
        assert_ne!(again.options[0].arguments, choice.options[0].arguments);
    }

    /// Живой отказ занятой базы (раннер 0.14.0): другая команда держит базу —
    /// повтор. База другой рабочей копии отказом больше не бывает: раннер 0.14
    /// пишет в неё с предупреждением, а `force:true` называет перезапись.
    /// rule: INV.RUNTIME.RUNNER-BASE-REFUSALS
    #[test]
    fn captured_base_contention_refusals_keep_their_outcomes() {
        let root = workspace();
        let runner = SequenceRunner::new(vec![process(
            captured_014("push-infobase-busy-apply.json"),
            false,
        )]);
        let result = run(
            root.path(),
            &prepared(root.path(), Some("main"), true, false),
            &runner,
        );
        assert_eq!(
            result.diagnostics[0]["code"], "concurrent_change",
            "{result:?}"
        );
        assert_eq!(result.diagnostics[0]["outcome"], "retry");
        assert!(result.diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .contains("retry when it finishes"));

        let runner = SequenceRunner::new(vec![process(
            captured("push-other-copy-force-apply.json"),
            true,
        )]);
        let mut forced = prepared(root.path(), Some("main"), false, false);
        forced.arguments.force = true;
        let result = run(root.path(), &forced, &runner);
        assert!(result.ok, "{result:?}");
        assert!(runner
            .joined_args(0)
            .ends_with("push --source-history-stdio main --force"));
        assert_eq!(result.warnings[0]["code"], "infobase_overwritten");
        assert_eq!(result.warnings.len(), 1);
        assert!(result.human_choice.is_none());

        let runner = SequenceRunner::new(vec![process(
            captured("push-other-copy-force-preview.json"),
            true,
        )]);
        forced.dry_run = true;
        let preview = run(root.path(), &forced, &runner);
        assert!(preview.ok, "{preview:?}");
        assert_eq!(preview.warnings.len(), 1);
        assert_eq!(preview.warnings[0]["code"], "infobase_overwritten");
        assert_eq!(preview.next[0]["args"]["op"], "push");
        assert_eq!(preview.next[0]["args"]["dryRun"], false);

        let runner = SequenceRunner::new(vec![process(
            untracked_015("push-no-memory-preview.json"),
            false,
        )]);
        let refused = run(
            root.path(),
            &prepared(root.path(), None, false, true),
            &runner,
        );
        assert_eq!(refused.diagnostics[0]["code"], "invalid_state");
        assert_eq!(refused.next.len(), 2);
        assert_eq!(refused.next[0]["args"]["op"], "pull");
        assert_eq!(refused.next[1]["args"]["op"], "push");
    }

    /// Раннер 0.14.0 убрал ключ `shared` секции базы. Unica его не пишет и не
    /// толкует: старый местный слой с ним доходит до вызывающего типизированным
    /// отказом раннера, а не сбоем и не молчаливым пропуском.
    #[test]
    fn captured_removed_shared_key_is_a_typed_refusal() {
        let root = workspace();
        let runner = SequenceRunner::new(vec![process(
            captured_014("shared-key-refused.json"),
            false,
        )]);
        let result = run(
            root.path(),
            &prepared(root.path(), None, false, true),
            &runner,
        );
        assert_eq!(runner.call_count(), 1);
        assert_eq!(result.diagnostics[0]["code"], "bad_value", "{result:?}");
        assert!(result.diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .contains("unknown field `shared`"));
    }

    /// rule: INV.RUNTIME.RUNNER-BASE-REFUSALS
    #[test]
    fn lost_execution_response_does_not_repeat_the_write() {
        let root = workspace();
        let mut request = prepared(root.path(), Some("main"), false, false);
        request.call = Map::new();
        let mut lost = process(Value::Null, true);
        lost.stdout_truncated = true;
        let runner = SequenceRunner::new(vec![
            lost,
            process(envelope(&[("main", full())], true), true),
        ]);
        let result = run(root.path(), &request, &runner);
        assert_eq!(runner.call_count(), 1);
        assert!(runner
            .joined_args(0)
            .ends_with("push --source-history-stdio main"));
        assert_eq!(result.diagnostics[0]["code"], "invalid_result");
    }

    /// rule: INV.RUNTIME.RUNNER-BASE-REFUSALS
    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn execution_invokes_push_once_and_checks_its_actual_set() {
        let root = workspace();
        let request = prepared(root.path(), Some("main"), false, false);
        for set in ["main", "ext-sales"] {
            let runner = SequenceRunner::new(vec![process(envelope(&[(set, full())], true), true)]);
            let result = run(root.path(), &request, &runner);
            assert_eq!(result.ok, set == "main", "{result:?}");
            assert_eq!(runner.call_count(), 1);
            assert!(runner
                .joined_args(0)
                .ends_with("push --source-history-stdio main"));
            assert!(result.human_choice.is_none());
        }
    }

    /// rule: INV.RUNTIME.RUNNER-MUTATION-CANCELLATION
    #[test]
    fn push_detaches_only_its_executing_runner_call() {
        let root = workspace();
        let prepared = prepared(root.path(), None, false, false);
        let plan = [("main", full()), ("ext-sales", partial(3))];
        let runner = SequenceRunner::new(vec![process(envelope(&plan, true), true)]);
        let cancellation = CancellationToken::new();
        assert!(invoke_runner(
            &prepared,
            &capture_inputs(&prepared).unwrap(),
            &tool(root.path()),
            &runner,
            &cancellation,
            false,
        )
        .is_ok());
        let (_, child) = runner.calls.lock().unwrap()[0]
            .cancellation
            .spawn_with_gate(|| Ok(()))
            .unwrap();
        cancellation.cancel();
        assert!(!child.is_cancelled());
        assert!(cancellation.protected_process_started());

        let runner = SequenceRunner::new(vec![process(envelope(&plan, false), true)]);
        let cancellation = CancellationToken::new();
        assert!(invoke_runner(
            &prepared,
            &capture_inputs(&prepared).unwrap(),
            &tool(root.path()),
            &runner,
            &cancellation,
            true,
        )
        .is_ok());
        let (_, child) = runner.calls.lock().unwrap()[0]
            .cancellation
            .spawn_with_gate(|| Ok(()))
            .unwrap();
        cancellation.cancel();
        assert!(child.is_cancelled());
        assert!(!cancellation.protected_process_started());
    }

    /// На живых конвертах раннера 0.15.1 (`tests/fixtures/v8_runner_015`):
    /// модуль восстановлен из сохранённой копии с прежним временем изменения
    /// после временной загрузки. Превью планирует загрузку, исполнение грузит
    /// набор и называет его изменённым, а не отвечает «ничего не загружено».
    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn captured_runner_015_loads_a_module_restored_with_its_old_mtime() {
        let root = workspace();
        let runner =
            SequenceRunner::new(vec![process(captured("push-restored-preview.json"), true)]);
        let preview = run(
            root.path(),
            &prepared(root.path(), Some("main"), false, true),
            &runner,
        );
        assert!(preview.ok, "{preview:?}");
        let plan = &preview.data.as_ref().unwrap()["plan"];
        assert_eq!(plan["steps"][0]["mode"], "partial", "{preview:?}");
        assert!(preview.warnings.is_empty(), "{preview:?}");

        let runner = SequenceRunner::new(vec![process(captured("push-restored.json"), true)]);
        let result = run(
            root.path(),
            &prepared(root.path(), Some("main"), false, false),
            &runner,
        );
        assert!(result.ok, "{result:?}");
        assert!(
            result
                .summary
                .starts_with("push imported source set `main`"),
            "{result:?}"
        );
        assert_eq!(result.changed.len(), 1, "{result:?}");
        assert_eq!(result.changed[0]["sourceSet"], "main");
        assert_eq!(result.changed[0]["mode"], "partial");
        assert!(result.changed[0].get("appliedEarlierLoad").is_none());
        assert!(result.warnings.is_empty(), "{result:?}");

        // Следующая отправка без правок ничего не грузит и так и говорит.
        let runner = SequenceRunner::new(vec![process(captured("push-again.json"), true)]);
        let again = run(
            root.path(),
            &prepared(root.path(), Some("main"), false, false),
            &runner,
        );
        assert!(again.ok, "{again:?}");
        assert!(
            again.summary.starts_with("push loaded nothing"),
            "{again:?}"
        );
        assert!(again.changed.is_empty(), "{again:?}");
    }

    /// Раннер 0.15 применяет при отправке без изменений загрузку, которую
    /// прежняя отправка оставила непринятой: шаг `skipped`, `applied: true`,
    /// платформа запущена. База изменилась — ответ называет это, а не
    /// «ничего не загружено» и не отвергает конверт как противоречивый.
    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn apply_names_an_earlier_unapplied_load_the_runner_applied() {
        let root = workspace();
        let sets = [("main", skipped()), ("ext-sales", skipped())];
        let mut applied = envelope(&sets, true);
        applied["data"]["steps"][0]["applied"] = json!(true);
        let runner = SequenceRunner::new(vec![process(applied, true)]);
        let result = run(
            root.path(),
            &prepared(root.path(), None, false, false),
            &runner,
        );
        assert!(result.ok, "{result:?}");
        assert!(
            result
                .summary
                .starts_with("push loaded nothing new for source set `main`: it applied"),
            "{result:?}"
        );
        assert!(
            result
                .summary
                .contains("1 skipped source set(s) were not loaded"),
            "{result:?}"
        );
        assert_eq!(result.changed.len(), 1, "{result:?}");
        assert_eq!(result.changed[0]["sourceSet"], "main");
        assert_eq!(result.changed[0]["mode"], "skipped");
        assert_eq!(result.changed[0]["appliedEarlierLoad"], true);
        let data = result.data.as_ref().unwrap();
        assert_eq!(data["providerDispatched"], true);
        assert_eq!(data["targetStateAttestedBy"], "provider");
        assert_eq!(data["steps"][0]["appliedEarlierLoad"], true);
        assert!(data["steps"][1].get("appliedEarlierLoad").is_none());
        assert_eq!(result.warnings[0]["code"], "infobase_state_unverified");
        assert_eq!(result.warnings[0]["sourceSets"], json!(["ext-sales"]));

        // Применение без запуска платформы — противоречивый конверт.
        let mut undispatched = envelope(&sets, false);
        undispatched["data"]["steps"][0]["applied"] = json!(true);
        let runner = SequenceRunner::new(vec![process(undispatched, true)]);
        let result = run(
            root.path(),
            &prepared(root.path(), None, false, false),
            &runner,
        );
        assert_eq!(
            result.diagnostics[0]["code"], "invalid_result",
            "{result:?}"
        );

        // Признак применения обязателен в 0.15 и обязан быть boolean: конверт
        // без него (форма 0.14) не принимается.
        for value in [json!("yes"), Value::Null] {
            let mut malformed = envelope(&sets, false);
            match &value {
                Value::Null => {
                    malformed["data"]["steps"][0]
                        .as_object_mut()
                        .unwrap()
                        .remove("applied");
                }
                _ => malformed["data"]["steps"][0]["applied"] = value.clone(),
            }
            let runner = SequenceRunner::new(vec![process(malformed, true)]);
            let result = run(
                root.path(),
                &prepared(root.path(), None, false, true),
                &runner,
            );
            assert_eq!(
                result.diagnostics[0]["code"], "invalid_result",
                "{result:?}"
            );
            assert!(result.diagnostics[0]["message"]
                .as_str()
                .unwrap()
                .contains("without a boolean applied flag"));
        }
        let legacy = captured_014("push-skipped-preview.json");
        let runner = SequenceRunner::new(vec![process(legacy, true)]);
        let result = run(
            root.path(),
            &prepared(root.path(), Some("main"), false, true),
            &runner,
        );
        assert_eq!(
            result.diagnostics[0]["code"], "invalid_result",
            "{result:?}"
        );

        // Набор загружен, но не применён, хотя `push` Unica применяет: база
        // изменена, ответ не успех и называет набор.
        let plan = [("main", partial(2))];
        let mut unapplied = envelope(&plan, true);
        unapplied["data"]["steps"][0]["applied"] = json!(false);
        let runner = SequenceRunner::new(vec![process(unapplied, true)]);
        let result = run(
            root.path(),
            &prepared(root.path(), Some("main"), false, false),
            &runner,
        );
        assert_eq!(
            result.diagnostics[0]["code"], "invalid_result",
            "{result:?}"
        );
        assert_eq!(result.changed[0]["sourceSet"], "main");
        assert_eq!(result.changed[0]["mode"], "partial");
    }

    /// Живые конверты раннера 0.15.1 (`tests/fixtures/v8_runner_015`): `push
    /// --no-apply`, затем `push` без изменений применяет эту загрузку. После
    /// второй загрузки без применения база ушла от записи (`push --force` другой
    /// рабочей копии), и `push` без изменений читает поколение, запуская
    /// платформу, но ничего не применяет. Это не противоречивый конверт:
    /// ответ — пропуск, а заметка раннера доходит предупреждением.
    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn captured_unapplied_loads_are_applied_or_named_when_the_infobase_moved() {
        let root = workspace();
        let runner =
            SequenceRunner::new(vec![process(captured("push-unapplied-preview.json"), true)]);
        let preview = run(
            root.path(),
            &prepared(root.path(), Some("main"), false, true),
            &runner,
        );
        assert!(preview.ok, "{preview:?}");
        assert!(
            preview
                .summary
                .contains("apply a load that an earlier push"),
            "{preview:?}"
        );

        let runner =
            SequenceRunner::new(vec![process(captured("push-unapplied-applied.json"), true)]);
        let result = run(
            root.path(),
            &prepared(root.path(), Some("main"), false, false),
            &runner,
        );
        assert!(result.ok, "{result:?}");
        assert!(
            result
                .summary
                .starts_with("push loaded nothing new for source set `main`: it applied"),
            "{result:?}"
        );
        assert_eq!(result.changed[0]["appliedEarlierLoad"], true, "{result:?}");

        let runner =
            SequenceRunner::new(vec![process(captured("push-unapplied-moved.json"), true)]);
        let result = run(
            root.path(),
            &prepared(root.path(), Some("main"), false, false),
            &runner,
        );
        assert!(result.ok, "{result:?}");
        assert!(
            result.summary.starts_with("push loaded nothing"),
            "{result:?}"
        );
        assert!(result.summary.contains("did not apply it"), "{result:?}");
        assert!(result.changed.is_empty(), "{result:?}");
        let data = result.data.as_ref().unwrap();
        assert_eq!(data["providerDispatched"], true);
        let kept = result
            .warnings
            .iter()
            .find(|warning| warning["code"] == "unapplied_load_kept")
            .expect("the runner note reaches the answer");
        assert_eq!(kept["notes"][0]["sourceSet"], "main");
        assert!(kept["notes"][0]["runnerNote"]
            .as_str()
            .unwrap()
            .contains("moved away from that record"));
        assert!(kept["message"].as_str().unwrap().contains("issues/1246"));
    }

    /// Загрузка удалась, применение нет (раннер 0.15: выход `next` — `apply`).
    /// Основная конфигурация базы уже изменена: ответ называет набор
    /// в `changed` и выход через повторный `push`, отдельного `apply` у Unica нет.
    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn a_push_whose_apply_failed_names_the_load_left_unapplied() {
        let root = workspace();
        let plan = [("main", partial(2))];
        let mut failed = envelope(&plan, true);
        failed["ok"] = json!(false);
        failed["data"]["ok"] = json!(false);
        failed["data"]["steps"][0]["ok"] = json!(false);
        failed["data"]["steps"][0]["applied"] = json!(false);
        failed["error"] = json!({
            "code": "platform_failure",
            "kind": "platform",
            "message": "apply failed for source-set 'main' with exit code 1; source-set 'main' is loaded into the main configuration but not applied to the database configuration",
            "next": {"command": "apply", "source_set": "main"}
        });
        let runner = SequenceRunner::new(vec![process(failed, false)]);
        let result = run(
            root.path(),
            &prepared(root.path(), Some("main"), false, false),
            &runner,
        );
        assert!(!result.ok, "{result:?}");
        assert!(
            result
                .summary
                .contains("source set `main` was loaded into the main configuration of the infobase but not applied"),
            "{result:?}"
        );
        assert!(result.summary.contains("issues/1246"), "{result:?}");
        assert_eq!(result.changed.len(), 1, "{result:?}");
        assert_eq!(result.changed[0]["sourceSet"], "main");
        assert_eq!(result.changed[0]["appliedToDatabaseConfiguration"], false);
        let retry = result.next.last().unwrap();
        assert_eq!(retry["args"]["op"], "push");
        assert_eq!(retry["args"]["dryRun"], true);
        assert_eq!(retry["args"]["args"]["sourceSet"], "main");
    }

    /// Два набора: первый загружен и применён, у второго не удалось применение.
    /// Ответ называет изменёнными оба, с признаком применения у каждого. Набор
    /// выхода `next`, которого нет среди шагов этого конверта, не называется.
    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn a_failed_apply_after_an_applied_set_names_both_sets() {
        let root = workspace();
        let plan = [("main", partial(2)), ("ext-sales", full())];
        let failed_apply = |next_set: &str| {
            let mut failed = envelope(&plan, true);
            failed["ok"] = json!(false);
            failed["data"]["ok"] = json!(false);
            failed["data"]["steps"][1]["ok"] = json!(false);
            failed["data"]["steps"][1]["applied"] = json!(false);
            failed["error"] = json!({
                "code": "platform_failure",
                "kind": "platform",
                "message": "apply failed",
                "next": {"command": "apply", "source_set": next_set}
            });
            failed
        };
        let runner = SequenceRunner::new(vec![process(failed_apply("ext-sales"), false)]);
        let result = run(
            root.path(),
            &prepared(root.path(), None, false, false),
            &runner,
        );
        assert!(!result.ok, "{result:?}");
        assert_eq!(result.changed.len(), 2, "{result:?}");
        assert_eq!(result.changed[0]["sourceSet"], "main");
        assert_eq!(result.changed[0]["mode"], "partial");
        assert_eq!(result.changed[0]["appliedToDatabaseConfiguration"], true);
        assert_eq!(result.changed[1]["sourceSet"], "ext-sales");
        assert_eq!(result.changed[1]["mode"], "full");
        assert_eq!(result.changed[1]["appliedToDatabaseConfiguration"], false);

        let runner = SequenceRunner::new(vec![process(failed_apply("other"), false)]);
        let result = run(
            root.path(),
            &prepared(root.path(), None, false, false),
            &runner,
        );
        assert!(!result.ok, "{result:?}");
        assert!(result.changed.is_empty(), "{result:?}");
        assert!(!result.summary.contains("issues/1246"), "{result:?}");
    }

    #[test]
    fn a_failed_apply_names_a_skipped_set_that_applied_an_earlier_load() {
        let root = workspace();
        let plan = [("main", skipped()), ("ext-sales", full())];
        let mut failed = envelope(&plan, true);
        failed["ok"] = json!(false);
        failed["data"]["ok"] = json!(false);
        failed["data"]["steps"][0]["applied"] = json!(true);
        failed["data"]["steps"][1]["ok"] = json!(false);
        failed["data"]["steps"][1]["applied"] = json!(false);
        failed["error"] = json!({
            "code": "platform_failure",
            "kind": "platform",
            "message": "apply failed",
            "next": {"command": "apply", "source_set": "ext-sales"}
        });
        let runner = SequenceRunner::new(vec![process(failed, false)]);
        let result = run(
            root.path(),
            &prepared(root.path(), None, false, false),
            &runner,
        );
        assert!(!result.ok, "{result:?}");
        assert_eq!(result.changed.len(), 2, "{result:?}");
        assert_eq!(result.changed[0]["sourceSet"], "main");
        assert_eq!(result.changed[0]["mode"], "skipped");
        assert_eq!(result.changed[0]["appliedEarlierLoad"], true);
        assert_eq!(result.changed[0]["appliedToDatabaseConfiguration"], true);
        assert_eq!(result.changed[1]["sourceSet"], "ext-sales");
        assert!(result.changed[1].get("appliedEarlierLoad").is_none());
    }
}
