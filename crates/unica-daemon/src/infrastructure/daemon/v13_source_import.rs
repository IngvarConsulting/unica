#![allow(clippy::result_large_err)]
//! `push` — импорт исходников рабочего пространства в базу силами
//! `v8-runner push` (A-4 зонтика #871). Пара к `pull`: тот выносит
//! базу в исходники, этот вносит исходники в базу.
//!
//! Аргументы закрыты: `sourceSet` — имя одного объявленного набора (без него
//! импортируются все); `full` — сбросить кэш изменений раннера и загрузить всё
//! целиком; `force:true` — перезаписать базу (`push --force`): каждый набор
//! грузится целиком без сверки памяти и поколения базы, сделанное в базе
//! теряется. Без `force` раннер 0.14 перед загрузкой набора сверяет поколение
//! базы с записью о прошлом обмене и отказывает `non_fast_forward`, если база
//! ушла вперёд, или `untracked_base`, если памяти о базе нет. Превью зовёт
//! `push --dry-run`: раннер выбирает для каждого набора режим, не запуская
//! конфигуратор. Исполнение сверяет фактический состав с запросом.
//!
//! Состояние базы подтверждает раннер. Обычный пропуск по памяти не
//! подтверждает поколение. При prepareLaunch требуется отдельное
//! подтверждение раннера даже при пропуске загрузки. Проза
//! шагов и предупреждений раннера наружу не идёт. Запись в базу другой
//! рабочей копии, которую раннер 0.14 больше не отказывает, ответ называет
//! своим предупреждением `infobase_of_another_copy`.

use super::protocol::InvocationRequest;
use super::v13_infobase_exports::{
    digest_optional_workspace_file, digest_required_workspace_file, missing_runner_rejection,
    note_runner_warnings, resolve_bundled_runner, runner_envelope_refusal, runner_rejection,
    runner_start_rejection, BaseDivergence, RunnerAbsence, CONFIG_NAME, LOCAL_CONFIG_NAME,
    RUNNER_OUTPUT_LIMIT,
};
use super::v13_source_set_name::{
    exchange_source_set_name_guidance, valid_source_set_name_spelling,
};
use crate::infrastructure::workspace::discover_workspace;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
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

pub(super) const OPERATION: &str = "push";
/// Имя базы в вопросе человеку: адаптер раннера 0.15 обслуживает только её.
pub(super) const INFOBASE_NAME: &str = "origin";
/// Имя команды раннера и в командной строке, и в конверте: с 0.12 раннер
/// называет её словом словаря.
const RUNNER_COMMAND: &str = "push";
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
const STEPS_MAX: usize = 64;

#[derive(Debug, Clone)]
struct ImportArguments {
    prepare_launch: bool,
    /// Один объявленный набор; `None` — все наборы `v8project.yaml`.
    source_set: Option<String>,
    full_rebuild: bool,
    /// `push --force`: перезапись базы без сверки памяти и поколения.
    force: bool,
}

#[derive(Debug, Clone)]
pub(super) struct PreparedSourceImport {
    arguments: ImportArguments,
    dry_run: bool,
    context: WorkspaceContext,
    /// The call as made: a question about the busy infobase repeats it, and
    /// the person's consent to end sessions or restart the server is read
    /// from it.
    call: Map<String, Value>,
}

pub(super) enum Preparation {
    NotApplicable,
    Rejected(Box<DomainResult>),
    Ready(Arc<PreparedSourceImport>),
}

pub(super) fn prepare(request: &InvocationRequest) -> Preparation {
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
        Self::parse_for(
            request,
            crate::application::v13::tool_catalog::PINNED_RUNNER.linked_launch,
        )
    }

    fn parse_for(request: &InvocationRequest, linked_launch: bool) -> Result<Self, DomainResult> {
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
        let context =
            discover_workspace(Some(PathBuf::from(request.workspace_hint()))).map_err(|error| {
                reject(
                    RefusalCode::ProviderUnavailable,
                    format!("workspace discovery failed: {error}"),
                )
            })?;
        if let Some(unknown) = args.keys().find(|k| {
            !["sourceSet", "full", "force", "noApply", "prepareLaunch"].contains(&k.as_str())
        }) {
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
        let prepare_launch = match public.remove("prepareLaunch") {
            None => false,
            Some(_) if !linked_launch => {
                return Err(reject(
                    RefusalCode::UnsupportedOperation,
                    "this runner cannot prepare a linked launch",
                ))
            }
            Some(Value::Bool(value)) => value,
            _ => {
                return Err(reject(
                    RefusalCode::BadValue,
                    "prepareLaunch must be boolean",
                ))
            }
        };
        if public.get("noApply").is_some_and(|v| v != false) {
            return Err(reject(RefusalCode::UnsupportedOperation, "push noApply is not supported by this adapter; default push applies the database configuration"));
        }
        public.remove("noApply");
        if let Some(full) = public.remove("full") {
            public.insert("fullRebuild".into(), full);
        }
        let mut arguments = parse_import_arguments(&public)?;
        arguments.force = force;
        if prepare_launch
            && (dry_run
                || force
                || arguments.full_rebuild
                || arguments.source_set.as_deref() != Some("main"))
        {
            return Err(reject(
                RefusalCode::BadValue,
                "prepareLaunch requires dryRun:false and sourceSet main without force or full",
            ));
        }
        arguments.prepare_launch = prepare_launch;
        // Перезапись базы исполняется только с согласия человека. Вопрос
        // задаётся до допуска: вызов, ушедший в фоновую задачу, спросить уже
        // не может. Превью ничего не меняет и не спрашивает.
        if force && !dry_run {
            let sets = match &arguments.source_set {
                Some(source_set) => vec![source_set.clone()],
                None => declared_source_sets(&context.workspace_root.join(CONFIG_NAME))?.0,
            };
            if !HumanChoice::is_confirmed(
                &push_force_question(&sets),
                "unica.run",
                request.arguments(),
            ) {
                return Err(push_force_unconfirmed(&sets, request.arguments()));
            }
        }
        Ok(Self {
            arguments,
            dry_run,
            context,
            call: request.arguments().clone(),
        })
    }

    /// The workspace root whose lane of source writes the execution holds.
    pub(super) fn workspace_root(&self) -> &std::path::Path {
        &self.context.workspace_root
    }

    /// A preview neither writes nor loads sources, so it takes no lane.
    pub(super) fn is_preview(&self) -> bool {
        self.dry_run
    }
    pub(super) fn workspace_identity_hash(&self) -> SafeIdentityHash {
        let mut hasher = Sha256::new();
        hasher.update(b"unica-v13-source-import-workspace-v1\0");
        hasher.update(self.context.workspace_root.as_os_str().as_encoded_bytes());
        SafeIdentityHash::from_sha256(hasher.finalize().into())
    }

    pub(super) fn execute(&self, cancellation: CancellationToken) -> DomainResult {
        let result = super::runner::with_bundled_runner(
            &self.context.workspace_root,
            &self.context.cwd,
            OPERATION,
            cancellation,
            |runner, cancellation| execute_with_runner(self, runner, cancellation),
        );
        super::v13_infobase_sessions::bind_to_call(result, &self.call)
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
fn push_force_confirmation(sets: &[String], call: &Map<String, Value>) -> HumanChoice {
    HumanChoice::confirmation(
        PUSH_FORCE_CODE,
        push_force_question(sets),
        "Перезаписать базу",
        "изменения, сделанные в базе после последнего обмена, пропадут",
        "unica.run",
        call,
    )
    .with_data(json!({"infobase": INFOBASE_NAME, "sourceSets": sets}))
}

/// Отказ `cancelled` без согласия человека: база не тронута. Клиенту, который
/// умеет спрашивать, дверь задаёт вопрос; остальным исполняет вызов как прежде.
fn push_force_unconfirmed(sets: &[String], call: &Map<String, Value>) -> DomainResult {
    let mut rejection = reject(
        RefusalCode::Cancelled,
        "push with force:true overwrites the infobase and runs only with the person's confirmation; it was not given, and the infobase is unchanged",
    );
    rejection.human_choice = Some(Box::new(push_force_confirmation(sets, call)));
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
        prepare_launch: false,
        source_set,
        full_rebuild,
        force: false,
    })
}

/// Состояние входов, обязанное совпасть у превью и применения: проектный файл
/// с локальным дополнением и объявленный в нём состав наборов. Содержимое
/// деревьев исходников сюда не входит: его перемену раннер показывает
/// режимом шага, и она ловится сверкой режимов, а не байтов.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StableInputs {
    config_sha256: String,
    local_config_sha256: Option<String>,
    declared: Vec<String>,
    /// Наборы внешних обработок и отчётов: раннер готовит их к упаковке и в
    /// базу не грузит, их шаг всегда пропущен.
    external: Vec<String>,
}

impl StableInputs {
    fn target(&self, root: &Path) -> super::v13_launch_receipt::Target {
        super::v13_launch_receipt::Target::new(
            root,
            self.config_sha256.clone(),
            self.local_config_sha256.clone(),
        )
    }

    fn matches_target(&self, root: &Path) -> bool {
        super::v13_launch_receipt::Target::current(root) == Some(self.target(root))
    }
}

fn capture_inputs(prepared: &PreparedSourceImport) -> Result<StableInputs, DomainResult> {
    let root = &prepared.context.workspace_root;
    let config_sha256 =
        digest_required_workspace_file(root, Path::new(CONFIG_NAME)).map_err(|error| {
            let mut result = reject(RefusalCode::InvalidState, error);
            result.next.push(json!({
                "tool": "unica.view",
                "args": {},
                "reason": "inspect workspace setup and the required v8project.yaml recipe"
            }));
            result
        })?;
    let local_config_sha256 = digest_optional_workspace_file(root, Path::new(LOCAL_CONFIG_NAME))
        .map_err(|error| reject(RefusalCode::InvalidState, error))?
        .map(|(digest, _)| digest);
    let (declared, external) = declared_source_sets(&root.join(CONFIG_NAME))?;
    if let Some(source_set) = &prepared.arguments.source_set {
        if !declared.contains(source_set) {
            return Err(reject(
                RefusalCode::BadValue,
                format!(
                    "push sourceSet `{source_set}` is not declared in v8project.yaml; declared source sets: {}",
                    declared.join(", ")
                ),
            ));
        }
    }
    Ok(StableInputs {
        config_sha256,
        local_config_sha256,
        declared,
        external,
    })
}

/// Имена наборов из `v8project.yaml` в объявленном порядке и, отдельно, имена
/// наборов внешних обработок и отчётов. Файл уже проверен
/// как обычный файл рабочего пространства при взятии дайджеста.
fn declared_source_sets(config: &Path) -> Result<(Vec<String>, Vec<String>), DomainResult> {
    let text = std::fs::read_to_string(config)
        .map_err(|error| reject(RefusalCode::InvalidState, format!("{CONFIG_NAME}: {error}")))?;
    let document: serde_yaml::Value = serde_yaml::from_str(&text).map_err(|error| {
        reject(
            RefusalCode::InvalidState,
            format!(
                "{CONFIG_NAME} is not valid YAML: {}",
                redactor(&error.to_string())
            ),
        )
    })?;
    // Исполнение не повторяет preview раннера, поэтому проект EDT отклоняется
    // до любого запуска раннера, а не по его плану.
    if document
        .get("format")
        .and_then(serde_yaml::Value::as_str)
        .is_some_and(|format| format.eq_ignore_ascii_case("EDT"))
    {
        return Err(reject(
            RefusalCode::InvalidState,
            format!("{CONFIG_NAME} declares EDT sources; push serves Designer sources only"),
        ));
    }
    let mut names = Vec::new();
    let mut external = Vec::new();
    for entry in document
        .get("source-set")
        .and_then(serde_yaml::Value::as_sequence)
        .into_iter()
        .flatten()
    {
        let Some(name) = entry.get("name").and_then(serde_yaml::Value::as_str) else {
            return Err(reject(
                RefusalCode::InvalidState,
                format!("{CONFIG_NAME} declares a source-set without a name"),
            ));
        };
        if matches!(
            entry.get("type").and_then(serde_yaml::Value::as_str),
            Some("EXTERNAL_DATA_PROCESSORS" | "EXTERNAL_REPORTS")
        ) {
            external.push(name.to_string());
        }
        names.push(name.to_string());
    }
    if names.is_empty() {
        return Err(reject(
            RefusalCode::InvalidState,
            format!("{CONFIG_NAME} declares no source-set; there is nothing to import"),
        ));
    }
    Ok((names, external))
}

fn execute_with_runner(
    prepared: &PreparedSourceImport,
    runner: &dyn ProcessRunner,
    cancellation: CancellationToken,
) -> DomainResult {
    let runner_tool = match resolve_bundled_runner(&prepared.context.cwd) {
        Ok(resolved) => resolved,
        Err(message) => return reject_absent_runner(message),
    };
    let tool = runner_tool.tool;
    let runner_version = runner_tool.version;
    execute_with_resolved_runner(prepared, runner, cancellation, &tool, &runner_version)
}

/// Режим шага раннера — закрытый словарь. `partial` приходит объектом с числом
/// файлов, остальные — словом; `edt_export` здесь не обслуживается.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StepMode {
    Full,
    Partial { file_count: u64 },
    Skipped,
}

impl StepMode {
    fn parse(value: &Value) -> Option<Self> {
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

    const fn as_str(&self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Partial { .. } => "partial",
            Self::Skipped => "skipped",
        }
    }

    fn public(&self) -> Value {
        match self {
            Self::Partial { file_count } => json!({"mode": "partial", "files": file_count}),
            other => json!({"mode": other.as_str()}),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PlannedStep {
    source_set: String,
    mode: StepMode,
    /// Признак `applied` шага раннера 0.15: дошёл ли шаг до конфигурации базы
    /// данных. У превью всегда `false`; у загруженного набора после исполнения
    /// `push` без `--no-apply` — `true`; у пропущенного `true` значит, что раннер
    /// применил загрузку, которую прежний `push` оставил непринятой.
    applied: bool,
    /// Набор внешних обработок или отчётов: его шаг пропущен всегда, раннер
    /// только готовит артефакты к упаковке.
    external: bool,
}

impl PlannedStep {
    /// Пропущенный набор, у которого раннер применил прежнюю загрузку: грузить
    /// было нечего, но конфигурация базы данных изменилась.
    fn applied_earlier_load(&self) -> bool {
        self.mode == StepMode::Skipped && self.applied
    }

    /// Шаг изменил базу: загрузил набор или применил его прежнюю загрузку.
    fn changed_infobase(&self) -> bool {
        self.mode != StepMode::Skipped || self.applied
    }
}

fn planned_steps(envelope: &Value, external: &[String]) -> Result<Vec<PlannedStep>, DomainResult> {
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

fn named_file_origin(root: &Path) -> bool {
    use super::runner::{origin_kind, OriginKind};
    use super::v13_workspace_bootstrap::read_yaml_config;
    if !matches!(origin_kind(root), Ok(OriginKind::File)) {
        return false;
    }
    let mut named = false;
    for file in [CONFIG_NAME, LOCAL_CONFIG_NAME] {
        match read_yaml_config(root, file) {
            Err(_) => return false,
            Ok(None) => continue,
            Ok(Some(layer)) => {
                if layer.get("infobase").is_some() {
                    return false;
                }
                named |= layer
                    .get("infobases")
                    .and_then(|bases| bases.get(INFOBASE_NAME))
                    .is_some();
            }
        }
    }
    named
}

fn execute_with_resolved_runner(
    prepared: &PreparedSourceImport,
    runner: &dyn ProcessRunner,
    cancellation: CancellationToken,
    tool: &BundledTool,
    _runner_version: &str,
) -> DomainResult {
    if cancellation.is_cancelled() {
        return reject(RefusalCode::Cancelled, "push cancelled before preflight");
    }
    let before = match capture_inputs(prepared) {
        Ok(inputs) => inputs,
        Err(result) => return result,
    };
    if !prepared.dry_run {
        // Для связанного запуска нужен единственный владелец даже при
        // согласии записать в базу другой копии обычным push.
        let linked = prepared.arguments.prepare_launch;
        if linked
            && (!named_file_origin(&prepared.context.workspace_root)
                || before.declared != ["main"]
                || !before.external.is_empty())
        {
            return reject(RefusalCode::InvalidState, "prepareLaunch requires a named file infobase origin and a single main Designer configuration");
        }
        if linked
            || super::v13_infobase_another_copy::needs_preview(
                &prepared.context.workspace_root,
                &prepared.call,
            )
        {
            // A lost preview is not evidence that the selected base is ours.
            let preview = match invoke_runner(prepared, &before, tool, runner, &cancellation, true)
            {
                Ok(preview) => preview,
                Err(refusal) => return refusal,
            };
            if linked
                && (preview["data"]["ok"] != true
                    || preview["data"].get("launch_receipt").is_some())
            {
                return reject(
                    RefusalCode::InvalidResult,
                    "the owner preview did not confirm a valid plan",
                );
            }
            if linked && super::v13_infobase_exports::another_copy_warning(&preview).is_some() {
                return reject(
                    RefusalCode::InvalidState,
                    "prepareLaunch requires sole ownership of the file infobase",
                );
            }
            if let Some(refusal) =
                super::v13_infobase_another_copy::refusal_for(OPERATION, &preview, &prepared.call)
            {
                return refusal;
            }
            if let Err(refusal) = validate_preview(prepared, &before, &preview) {
                return refusal;
            }
        }
        if linked
            && (!before.matches_target(&prepared.context.workspace_root)
                || super::v13_infobase_sessions::terminates_sessions(&prepared.call)
                || super::v13_infobase_sessions::restarts_server(&prepared.call))
        {
            return reject(
                RefusalCode::InvalidState,
                "prepareLaunch requires an unchanged target without session cleanup",
            );
        }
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
    let summary = if nothing_planned {
        format!(
            "push planned no load for {}: the runner found no changes against its memory of earlier exchanges; executing loads nothing and does not verify the infobase state; it compares the infobase generation only to apply a load that an earlier push of this working copy left unapplied, and only then changes the infobase",
            subject_summary(&plan)
        )
    } else if prepared.arguments.force {
        format!(
            "push planned overwriting the infobase with {} without touching it yet; executing loads every set in full without checking the infobase generation, and changes made in the infobase since this working copy's last exchange are lost",
            subject_summary(&plan)
        )
    } else {
        let mut summary = format!(
            "push planned importing {} without touching the infobase",
            subject_summary(&plan)
        );
        let skipped_count = plan
            .iter()
            .filter(|step| step.mode == StepMode::Skipped)
            .count();
        if skipped_count > 0 {
            summary.push_str(&format!(
                "; {skipped_count} of them skipped by the runner's memory and will not be loaded"
            ));
        }
        summary
    };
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
        "reason": if nothing_planned {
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
    note_runner_warnings(&mut result, &preview);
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
    let performed = match planned_steps(&applied, &inputs.external) {
        Ok(steps) => steps,
        Err(result) => return result,
    };
    // `push` Unica всегда применяет конфигурацию БД (`--no-apply` не передаётся):
    // загруженный, но не применённый набор при успехе — не тот ответ. База при
    // этом уже изменена, и отказ называет загруженные наборы.
    let loaded_unapplied: Vec<&PlannedStep> = performed
        .iter()
        .filter(|step| step.mode != StepMode::Skipped && !step.applied)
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
            .extend(loaded_unapplied.into_iter().map(changed_entry));
        note_runner_warnings(&mut result, &applied);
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
    if anything_changed && !dispatched {
        return reject(
            RefusalCode::InvalidResult,
            "v8-runner reported success without dispatching the platform",
        );
    }
    if check_plan(prepared, inputs, &performed).is_err() {
        // Иной состав или режим значит, что раннер импортировал не то, что
        // просил вызов: проектный файл сменился после чтения входов.
        // Если при этом что-то загружено или применено, база уже изменена —
        // отказ говорит это прямо и называет наборы, чтобы следующий шаг не
        // исходил из прежнего состояния базы (#1265).
        let changed: Vec<&PlannedStep> = performed
            .iter()
            .filter(|step| step.changed_infobase())
            .collect();
        if changed.is_empty() {
            return reject(
                RefusalCode::ConcurrentChange,
                "push performed a different plan than the call requested and loaded nothing: v8project.yaml changed during the call; run dryRun: true again",
            );
        }
        let names: Vec<&str> = changed
            .iter()
            .map(|step| step.source_set.as_str())
            .collect();
        let mut result = reject(
            RefusalCode::ConcurrentChange,
            format!(
                "push performed a different plan than the call requested and already loaded {} into the infobase: the infobase configuration was changed and applied; v8project.yaml changed during the call; run dryRun: true again before relying on the infobase state",
                names.join(", ")
            ),
        );
        result
            .changed
            .extend(changed.into_iter().map(changed_entry));
        note_runner_warnings(&mut result, &applied);
        return result;
    }
    let receipt = if prepared.arguments.prepare_launch {
        let root = &prepared.context.workspace_root;
        let ticket = applied["data"]["launch_receipt"].as_str().filter(|_| {
            applied["data"]["ok"] == true
                && dispatched
                && inputs.matches_target(root)
                && super::v13_infobase_exports::another_copy_warning(&applied).is_none()
        });
        let Some(handle) =
            ticket.and_then(|ticket| super::v13_launch_receipt::issue(inputs.target(root), ticket))
        else {
            return unconfirmed_push(&performed);
        };
        Some(handle)
    } else {
        None
    };
    if !anything_changed {
        if let Some(handle) = receipt {
            let mut result = DomainResult::success("push loaded nothing and the runner verified the applied version for one thin launch");
            result.data = Some(json!({
                "op":OPERATION,"dryRun":false,"providerDispatched":dispatched,
                "full":false,"force":false,"generationProtection":true,
                "generationChecked":true,"steps":public_steps(&performed),
                "targetStateAttestedBy":"provider","launchReceipt":handle
            }));
            note_runner_warnings(&mut result, &applied);
            return result;
        }
        let mut result = nothing_loaded(prepared, &performed, &applied, dispatched);
        note_runner_warnings(&mut result, &applied);
        super::v13_infobase_sessions::note_terminated(&mut result, &applied);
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
        .filter(|step| !step.changed_infobase())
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
            "push imported {}; before loading, the runner compared the infobase generation with its record of the last exchange wherever it had one made by the same tool; the infobase state is attested by the provider",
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
    if let (Some(handle), Some(data)) = (receipt, result.data.as_mut()) {
        data["launchReceipt"] = json!(handle);
        if loaded.is_empty() {
            data["generationChecked"] = json!(true);
        }
    }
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
    note_runner_warnings(&mut result, &applied);
    super::v13_infobase_sessions::note_terminated(&mut result, &applied);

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
        .filter(|step| !step.changed_infobase() && !step.external)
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
    let mut summary = format!(
        "push loaded nothing into the infobase for {}: the runner found no changes against its memory of earlier exchanges and, loading nothing, did not compare the infobase generation; the infobase state was not verified",
        subject_summary(plan)
    );
    if dispatched {
        summary.push_str(
            "; the runner read the infobase generation to apply a load that an earlier push of this working copy left unapplied, and did not apply it",
        );
    }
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
    let notes: Vec<Value> =
        envelope["data"]["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|step| {
                let set = step["source_set"].as_str()?;
                plan.iter().any(|planned| planned.source_set == set).then(|| {
                json!({
                    "sourceSet": set,
                    "runnerNote": step["message"].as_str().map(redactor).unwrap_or_default(),
                })
            })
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
        "reason": "only if the infobase may have been changed outside this working copy: preview a full push; executing it loads every set in full and, before loading, is refused with non_fast_forward if the infobase moved ahead of this working copy's record"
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
    let plan = planned_steps(envelope, &inputs.external)?;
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
    let expected: Vec<&str> = match &prepared.arguments.source_set {
        Some(source_set) => vec![source_set.as_str()],
        None => inputs.declared.iter().map(String::as_str).collect(),
    };
    let planned: Vec<&str> = plan.iter().map(|step| step.source_set.as_str()).collect();
    if planned != expected {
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

fn unconfirmed_push(steps: &[PlannedStep]) -> DomainResult {
    let mut result = reject(
        RefusalCode::InvalidResult,
        "push did not confirm a linked launch; inspect the infobase before any further action",
    );
    result.changed.extend(
        steps
            .iter()
            .filter(|s| s.changed_infobase())
            .map(changed_entry),
    );
    result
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
    if prepared.arguments.prepare_launch {
        args.splice(2..2, ["--infobase".to_string(), INFOBASE_NAME.to_string()]);
        if !dry_run {
            args.push("--prepare-launch".to_string());
        }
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
    } else if super::v13_infobase_sessions::terminates_sessions(&prepared.call) {
        // Только по согласию человека (INV.RUNTIME.INFOBASE-SESSIONS-QUESTION).
        args.extend(["--sessions".to_string(), "force".to_string()]);
    }
    if !dry_run && super::v13_infobase_sessions::restarts_server(&prepared.call) {
        super::v13_infobase_sessions::restart_server(
            &prepared.context.workspace_root.join(CONFIG_NAME),
            &prepared.context.workspace_root,
            tool,
            runner,
            cancellation,
        )?;
    }
    let output = super::runner_progress::run_source(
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
    )
    .map_err(|error| runner_start_rejection(Some(OPERATION.to_string()), &error, &tool.program))?;
    parse_runner_output(output).map_err(|(rejection, envelope)| {
        let mut result = if prepared.arguments.prepare_launch && !envelope.is_null() {
            linked_refusal(prepared, inputs, &envelope, dry_run)
        } else {
            exchange_refusal(prepared, inputs, rejection, &envelope["error"])
        };
        note_unapplied_load(prepared, inputs, &mut result, &envelope);
        note_runner_warnings(&mut result, &envelope);
        result
    })
}

fn linked_refusal(
    prepared: &PreparedSourceImport,
    inputs: &StableInputs,
    envelope: &Value,
    dry_run: bool,
) -> DomainResult {
    // A failed receipt can accompany a completed, applied push.
    if !dry_run && envelope["data"]["ok"] == true && envelope["data"]["provider_dispatched"] == true
    {
        if let Ok(steps) = planned_steps(envelope, &inputs.external) {
            if steps
                .iter()
                .all(|s| s.mode == StepMode::Skipped || s.applied)
            {
                return unconfirmed_push(&steps);
            }
        }
    }
    let error = &envelope["error"];
    // A lost binding uses the same code as a generation conflict.
    // Never offer a destructive recovery on that code alone.
    let code = error["code"].as_str().unwrap_or("provider_failed");
    let typed = runner_rejection(
        Some(OPERATION.to_string()),
        code,
        error["layer"].as_str(),
        "The runner could not prepare a linked launch. Check the infobase before continuing.",
    );
    let diverged = code == "untracked_base"
        || (code == "non_fast_forward"
            && error["next"]["source_set"] == "main"
            && error["base_generation"].is_string()
            && error["local_generation"].is_string()
            && error["base_generation"] != error["local_generation"]);
    if diverged {
        exchange_refusal(prepared, inputs, typed, error)
    } else {
        runner_envelope_refusal(typed, envelope)
    }
}

fn selected_source_set(prepared: &PreparedSourceImport, inputs: &StableInputs, name: &str) -> bool {
    valid_source_set_name_spelling(name)
        && match prepared.arguments.source_set.as_deref() {
            Some(selected) => selected == name,
            None => inputs.declared.iter().any(|declared| declared == name),
        }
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
        .filter(|name| selected_source_set(prepared, inputs, name))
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
    let loaded_now = failed_mode != StepMode::Skipped;
    result.summary.push_str(&format!(
        "; source set `{source_set}` {} but not applied to its database configuration, and the runner remembers that load as unapplied: a repeated push with nothing new to load applies it while the infobase generation still matches the runner's record; unica.run has no separate apply yet (https://github.com/IngvarConsulting/unica/issues/1246)",
        if loaded_now {
            "was loaded into the main configuration of the infobase"
        } else {
            "stays loaded into the main configuration of the infobase by an earlier push"
        }
    ));
    for step in steps {
        let Some(set) = step["source_set"].as_str().filter(|set| *set != source_set) else {
            continue;
        };
        if step["ok"] == true && step["applied"] == true {
            if let Some(mode) = StepMode::parse(&step["mode"]) {
                let mut entry = json!({
                    "infobase": true,
                    "kind": "configuration",
                    "sourceSet": set,
                    "mode": mode.as_str(),
                    "appliedToDatabaseConfiguration": true,
                });
                // Пропущенный набор с `applied: true` применил прежнюю загрузку.
                if mode == StepMode::Skipped {
                    entry["appliedEarlierLoad"] = Value::Bool(true);
                }
                result.changed.push(entry);
            }
        }
    }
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
) -> DomainResult {
    let Some(divergence) = error["code"]
        .as_str()
        .and_then(BaseDivergence::from_runner_code)
    else {
        return rejection;
    };
    let code = divergence.runner_code();
    debug_assert_eq!(rejection.diagnostics[0]["code"], "invalid_state");
    let source_set = error["next"]["source_set"]
        .as_str()
        .filter(|name| selected_source_set(prepared, inputs, name))
        .map(str::to_owned)
        .or_else(|| prepared.arguments.source_set.clone());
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
    let message = if divergence == BaseDivergence::MovedAhead {
        format!(
            "push loaded nothing: the infobase moved ahead of this working copy's record of the last exchange for {subject} (its configuration generation differs from the recorded one; both are in data), so loading would overwrite changes made in the infobase. Choose: pull the infobase into the source set, or overwrite the infobase with push force:true"
        )
    } else {
        format!(
            "push loaded nothing: this working copy has no memory of the infobase for {subject} — the runner does not carry over what it remembered before an upgrade, or this copy has never exchanged with this infobase — so nothing proves that the sources derive from its state. Next: pull the infobase into the source set in full once (preview it first; uncommitted work in the set is asked about), then push as usual. Only if the sources, not the infobase, hold the right state: overwrite the infobase with push force:true"
        )
    };
    let mut rejection =
        DomainResult::canonical_rejection(rejection.at.clone(), RefusalCode::InvalidState, message);
    rejection.data = Some(data);
    let mut pull_args = json!({"force": true});
    if let Some(source_set) = &source_set {
        pull_args["sourceSet"] = json!(source_set);
    }
    rejection.next.push(json!({
        "tool": "unica.run",
        "args": {"op": "pull", "args": pull_args, "dryRun": true},
        "reason": "if the infobase holds the right state: preview a full pull that takes it into the source set, replacing the set and discarding its uncommitted work; an extension source set also needs extension"
    }));
    // Перезапись — того же набора, о котором отказ, а не всех наборов вызова.
    let mut push_args = public_arguments(prepared);
    push_args["force"] = Value::Bool(true);
    if let Some(source_set) = &source_set {
        push_args["sourceSet"] = json!(source_set);
    }
    rejection.next.push(json!({
        "tool": "unica.run",
        "args": {"op": OPERATION, "args": push_args, "dryRun": true},
        "reason": "if the sources hold the right state: preview push with force:true, which loads every set in full and overwrites the infobase; changes made in the infobase since this working copy's last exchange are lost"
    }));
    if let (false, Some(source_set)) = (prepared.dry_run, &source_set) {
        let choice = base_divergence_choice(source_set, push_args, pull_args);
        rejection.human_choice = Some(Box::new(choice));
    }
    rejection
}

/// Вопрос человеку на расхождение базы и набора. Надписи вопроса и вариантов
/// согласованы и закреплены тестом: путей проекта и команд раннера в них нет.
/// Выбор исполняется отдельным вызовом: `push` с `force:true` или полный
/// `pull` того же набора. Адаптер раннера 0.15 обслуживает только базу
/// `infobases.origin`, поэтому вопрос называет её.
fn base_divergence_choice(source_set: &str, push_args: Value, pull_args: Value) -> HumanChoice {
    let call = |op: &str, args: Value| {
        let mut call = Map::new();
        call.insert("op".to_string(), json!(op));
        call.insert("args".to_string(), args);
        call.insert("dryRun".to_string(), Value::Bool(false));
        call
    };
    HumanChoice {
        code: "source.base_divergence".to_string(),
        question: format!("База «{INFOBASE_NAME}» и исходники набора «{source_set}» разошлись."),
        data: Some(json!({"infobase": INFOBASE_NAME, "sourceSet": source_set})),
        options: vec![
            HumanChoiceOption {
                id: "overwrite".to_string(),
                title: "Перезаписать базу".to_string(),
                description: "изменения, сделанные в базе, пропадут".to_string(),
                tool: "unica.run".to_string(),
                // Выбор «Перезаписать базу» и есть согласие на перезапись:
                // второй вопрос тот же вызов не задаёт.
                arguments: push_force_confirmation(
                    &[source_set.to_string()],
                    &call(OPERATION, push_args),
                )
                .options
                .remove(0)
                .arguments,
                then: Vec::new(),
            },
            HumanChoiceOption {
                id: "pull".to_string(),
                title: "Перезаписать исходники".to_string(),
                description: "несохранённые правки файлов пропадут".to_string(),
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

fn reject(code: RefusalCode, message: impl Into<String>) -> DomainResult {
    DomainResult::canonical_rejection(Some(OPERATION.to_string()), code, message)
}

/// Поставляемого раннера нет: маршрут один на все операции `run`, уточнение
/// `provider_absent` назначает общий помощник.
fn reject_absent_runner(absence: RunnerAbsence) -> DomainResult {
    missing_runner_rejection(Some(OPERATION.to_string()), absence)
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::v13_infobase_exports::map_runner_code;
    use super::*;
    use std::fs;
    use std::sync::Mutex;
    use unica_execution_contract::invocation::without_confirmation;
    use unica_refusal::Outcome;

    struct SequenceRunner {
        outputs: Mutex<Vec<ProcessOutput>>,
        calls: Mutex<Vec<ProcessCommand>>,
    }

    impl SequenceRunner {
        fn new(outputs: Vec<ProcessOutput>) -> Self {
            Self {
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
        fn run(&self, command: &ProcessCommand) -> Result<ProcessOutput, String> {
            self.calls.lock().unwrap().push(command.clone());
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

    fn prepared(
        root: &Path,
        source_set: Option<&str>,
        full_rebuild: bool,
        dry_run: bool,
    ) -> PreparedSourceImport {
        PreparedSourceImport {
            call: super::super::v13_infobase_another_copy::with_consent(&Map::new()),
            arguments: ImportArguments {
                prepare_launch: false,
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
    fn linked_push_requires_supported_explicit_protected_main_execution() {
        let root = workspace();
        let parse = |args: Value, dry: bool, linked: bool| {
            let req = InvocationRequest::new(
                ToolIdentity::Run,
                json!({"op":"push","args":args,"dryRun":dry}),
                root.path().display().to_string(),
                5000,
            )
            .unwrap();
            PreparedSourceImport::parse_for(&req, linked)
        };
        let good = json!({"sourceSet":"main","prepareLaunch":true});
        assert!(
            parse(good.clone(), false, true)
                .unwrap()
                .arguments
                .prepare_launch
        );
        assert!(parse(good.clone(), false, false).is_err());
        assert!(parse(good.clone(), true, true).is_err());
        for args in [
            json!({"prepareLaunch":true}),
            json!({"sourceSet":"ext","prepareLaunch":true}),
            json!({"sourceSet":"main","prepareLaunch":true,"force":true}),
            json!({"sourceSet":"main","prepareLaunch":true,"full":true}),
            json!({"sourceSet":"main","prepareLaunch":true,"noApply":true}),
            json!({"sourceSet":"main","prepareLaunch":"true"}),
        ] {
            assert!(parse(args, false, true).is_err());
        }
        let request = parse(good, false, true).unwrap();
        let runner = SequenceRunner::new(vec![]);
        assert!(!run(root.path(), &request, &runner).ok);
        assert_eq!(runner.call_count(), 0);
    }

    // rule: INV.RUNTIME.RUNNER-BASE-REFUSALS
    #[test]
    fn linked_push_distinguishes_busy_diverged_and_unconfirmed_base() {
        let root = workspace();
        fs::write(root.path().join(CONFIG_NAME),
            "format: DESIGNER\ninfobases:\n  origin:\n    connection: 'File=build/ib'\nsource-set:\n  - name: main\n    type: CONFIGURATION\n    path: main\n").unwrap();
        let mut request = prepared(root.path(), Some("main"), false, false);
        request.arguments.prepare_launch = true;
        let refused = |error: Value| {
            let preview = envelope(&[("main", json!("skipped"))], false);
            let runner = SequenceRunner::new(vec![
                process(preview, true),
                process(json!({"ok":false,"command":"push","error":error}), false),
            ]);
            let result = run(root.path(), &request, &runner);
            assert_eq!(runner.call_count(), 2);
            assert!(!result.ok && result.changed.is_empty());
            result
        };
        let busy = refused(json!({"code":"infobase_busy"}));
        assert_eq!(busy.diagnostics[0]["code"], "concurrent_change");
        let moved = refused(
            json!({"code":"non_fast_forward","base_generation":"b","local_generation":"a","next":{"source_set":"main"}}),
        );
        assert_eq!(moved.diagnostics[0]["code"], "invalid_state");
        assert_eq!(moved.data.unwrap()["baseGeneration"], "b");
        assert_eq!(moved.next.len(), 2);
        let lost = refused(json!({"code":"non_fast_forward","message":"r_private"}));
        assert!(lost.next.is_empty() && lost.human_choice.is_none());
        assert!(!format!("{lost:?}").contains("r_private"));
    }

    // rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    #[test]
    fn linked_push_checks_skipped_once_and_reports_only_real_changes() {
        let root = workspace();
        fs::write(root.path().join(CONFIG_NAME),
            "format: DESIGNER\ninfobases:\n  origin:\n    connection: 'File=build/ib'\nsource-set:\n  - name: main\n    type: CONFIGURATION\n    path: main\n").unwrap();
        let mut request = prepared(root.path(), Some("main"), false, false);
        request.arguments.prepare_launch = true;
        let mut foreign = envelope(&[("main", json!("skipped"))], false);
        foreign["warnings"] = json!([
            "push writes the infobase '/x/ib' of another working copy: it is held by /y (pid 1)"
        ]);
        let runner = SequenceRunner::new(vec![process(foreign, true)]);
        let refusal = run(root.path(), &request, &runner);
        assert!(!refusal.ok && refusal.human_choice.is_none());
        assert_eq!(runner.call_count(), 1);
        for (mode, applied, issued, success) in [
            ("skipped", false, true, true),
            ("skipped", true, true, true),
            ("full", true, true, true),
            ("full", true, false, true),
            ("full", true, false, false),
        ] {
            let preview = envelope(&[("main", json!("skipped"))], false);
            let mut response = envelope(&[("main", json!(mode))], true);
            response["data"]["steps"][0]["applied"] = json!(applied);
            if issued {
                response["data"]["launch_receipt"] = json!("r_private");
            }
            if !success {
                response["ok"] = json!(false);
                response["error"] = json!({"code":"non_fast_forward"});
            }
            let runner =
                SequenceRunner::new(vec![process(preview, true), process(response, success)]);
            let result = run(root.path(), &request, &runner);
            assert_eq!(runner.call_count(), 2, "{result:?}");
            assert!(!runner.joined_args(0).contains("--prepare-launch"));
            assert!(runner.joined_args(1).contains("push main --prepare-launch"));
            assert_eq!(result.ok, issued, "{result:?}");
            assert!(!format!("{result:?}").contains("r_private"));
            assert_eq!(result.changed.len(), usize::from(applied));
            if applied && mode == "skipped" {
                assert_eq!(result.changed[0]["appliedEarlierLoad"], true);
            }
            if issued {
                let data = result.data.unwrap();
                assert!(data["launchReceipt"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty()));
                if !applied {
                    assert_eq!(data["generationChecked"], true);
                    assert!(result.next.is_empty());
                }
            } else {
                assert!(result.next.is_empty() && result.human_choice.is_none());
            }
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
        execute_with_resolved_runner(
            prepared,
            runner,
            CancellationToken::new(),
            &tool(root),
            "0.9.0",
        )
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
        let result = super::super::runner::with_prepared_working_copy(
            root.path(),
            OPERATION,
            CancellationToken::new(),
            |cancellation| {
                execute_with_resolved_runner(
                    &prepared,
                    &runner,
                    cancellation,
                    &tool(root.path()),
                    "0.9.0",
                )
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

    /// Без `force` push идёт под защитой раннера: память и поколение базы
    /// сверяются, ключа `--force` в командной строке нет. `force:true` — и
    /// только он — передаёт раннеру `--force`, а ответ называет перезапись.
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
            .ends_with("--json-message push --force"));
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
            .ends_with("--json-message push --dry-run"));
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
            .ends_with("push ext-sales --full --dry-run"));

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
                .ends_with(&format!("push {name} --dry-run")));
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
        assert!(runner.joined_args(0).ends_with(&format!("push {name}")));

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
        assert!(runner.joined_args(0).ends_with("--json-message push"));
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
            "push imported 2 source sets; before loading, the runner compared the infobase generation with its record of the last exchange wherever it had one made by the same tool; the infobase state is attested by the provider"
        );
        assert_eq!(data["force"], false);
        assert_eq!(data["generationProtection"], true);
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
            "push imported source set `main`; before loading, the runner compared the infobase generation with its record of the last exchange wherever it had one made by the same tool; the infobase state is attested by the provider; 1 skipped source set(s) were not loaded and their infobase state was not verified"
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

    /// Первые `push` после `infobase create` раннера 0.14.0, снятые вживую
    /// (`tests/fixtures/v8_runner_014/README.md`). Создание собрало базу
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
        assert_eq!(
            result.summary,
            "push imported source set `main`; before loading, the runner compared the infobase generation with its record of the last exchange wherever it had one made by the same tool; the infobase state is attested by the provider"
        );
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
        assert!(runner.joined_args(0).ends_with("push main --full"));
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
        // Выбор «Перезаписать базу» уже согласие на перезапись: вызов несёт
        // подтверждение вопроса о перезаписи этого набора.
        assert!(HumanChoice::is_confirmed(
            &push_force_question(&["main".to_string()]),
            "unica.run",
            &choice.options[0].arguments
        ));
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
        assert!(runner.joined_args(0).ends_with("push main --force"));
        assert_eq!(result.warnings[0]["code"], "infobase_overwritten");
        // Раннер 0.14 пишет в базу другой рабочей копии с предупреждением.
        // Ответ называет его своим предупреждением и выходом к своей базе —
        // ни в превью, ни после исполнения не теряет и прозы раннера не несёт.
        assert_another_copy_is_named(&result);

        let runner = SequenceRunner::new(vec![process(
            captured("push-other-copy-force-preview.json"),
            true,
        )]);
        forced.dry_run = true;
        let preview = run(root.path(), &forced, &runner);
        assert!(preview.ok, "{preview:?}");
        assert_another_copy_is_named(&preview);
        // Первый выход превью — исполнение этого же плана, своя база — после.
        assert_eq!(preview.next[0]["args"]["op"], "push");
        assert_eq!(preview.next[0]["args"]["dryRun"], false);

        // Отказ без памяти в чужой копии называет её так же, третьим выходом.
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
        assert_another_copy_is_named(&refused);
        assert_eq!(refused.next[0]["args"]["op"], "pull");
        assert_eq!(refused.next[1]["args"]["op"], "push");
    }

    /// Своё предупреждение Unica о базе другой копии: код, текст без путей,
    /// метки владельца и команд раннера, выход — превью `infobase.create`.
    /// Прочие предупреждения раннера наружу не идут.
    pub(in super::super) fn assert_another_copy_is_named(result: &DomainResult) {
        let named: Vec<&Value> = result
            .warnings
            .iter()
            .filter(|warning| warning["code"] == "infobase_of_another_copy")
            .collect();
        assert_eq!(named.len(), 1, "{result:?}");
        assert!(
            result
                .warnings
                .iter()
                .all(|warning| warning["code"] != "runner_warning"),
            "{result:?}"
        );
        let encoded = serde_json::to_string(result).unwrap();
        for leaked in [
            "/workspace",
            "owners.json",
            "v8-runner",
            "--from",
            "init --infobase",
            "held by the working copy",
        ] {
            assert!(!encoded.contains(leaked), "{leaked} leaked: {encoded}");
        }
        let create = result
            .next
            .iter()
            .find(|next| next["args"]["op"] == "infobase.create")
            .unwrap_or_else(|| panic!("no infobase.create preview: {result:?}"));
        assert_eq!(create["args"]["dryRun"], true);
        assert_eq!(create["args"]["args"], json!({}));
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
    fn missing_owner_preview_does_not_start_a_file_database_write() {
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
        assert!(runner.joined_args(0).ends_with("push main --dry-run"));
        assert_eq!(result.diagnostics[0]["code"], "invalid_result");
    }

    /// rule: INV.RUNTIME.RUNNER-BASE-REFUSALS
    #[test]
    fn owner_preview_checks_the_set_and_never_substitutes_for_execution() {
        let root = workspace();
        let mut request = prepared(root.path(), Some("main"), false, false);
        request.call = Map::new();
        for set in ["main", "ext-sales"] {
            let runner = SequenceRunner::new(vec![
                process(envelope(&[(set, json!("skipped"))], false), true),
                process(envelope(&[("main", full())], true), true),
            ]);
            let result = run(root.path(), &request, &runner);
            assert_eq!(result.ok, set == "main", "{result:?}");
            assert_eq!(runner.call_count(), if result.ok { 2 } else { 1 });
            assert!(runner.joined_args(0).ends_with("push main --dry-run"));
            if result.ok {
                assert!(runner.joined_args(1).ends_with("push main"));
            }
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
