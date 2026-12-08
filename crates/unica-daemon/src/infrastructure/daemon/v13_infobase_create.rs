#![allow(clippy::result_large_err)]
//! `infobase.create` — создание отсутствующей базы по соединению из `v8project.yaml`
//! силами `v8-runner infobase create` (A-3 зонтика #871). Пара к `infobase.restore`: тот
//! наполняет базу из DT, этот заводит новую.
//!
//! Соединение задаёт проектный файл. Явные файловые режимы в `file`
//! создают пустую базу либо загружают готовый CF/DT. Превью зовёт `infobase create --dry-run` и читает шаги
//! раннера по их статусам: базу можно создать только если шаг `infobase`
//! запланирован. Существующую файловую базу раннер 0.15 отвергает отказом
//! проверки с проваленным шагом `infobase` ещё в превью; это отказ до применения,
//! а не тихий пропуск. При исполнении этот отказ спрашивает человека
//! (`infobase.exists`), и по его выбору тот же вызов пересоздаёт базу ключом
//! раннера `--recreate`. Шаг EDT-пространства обязан быть пропущен: Unica работает
//! с выгрузкой Designer и проект другого формата не заводит.
//!
//! Квитанцию после создания даёт сам раннер: повторное превью обязано
//! ответить, что база уже есть. Состояние базы Unica иначе не проверяет и
//! называет его засвидетельствованным провайдером. Путь к базе, платформе и
//! командная строка наружу не идут.
//!
//! Раннер 0.15 собирает файловую базу сразу с основной конфигурацией проекта —
//! набором `CONFIGURATION` (`ibcmd infobase create --import`, запасной путь —
//! Конфигуратор) — и записывает память об этом наборе: первый `push` его не
//! грузит, а остальные наборы досылает целиком. База в кластере создаётся
//! пустой, и первый `push` грузит все наборы. Ответ называет, загружает ли
//! создание основную конфигурацию (`initializesSources`) и из какого набора.
//! Записи поколения после создания нет: первый `push` поколение не сверяет.

use super::protocol::InvocationRequest;
use super::runner::{origin_kind, OriginKind};
use super::v13_infobase_exports::{
    configuration_source_set, digest_optional_workspace_file, digest_required_workspace_file,
    missing_runner_rejection, note_config_warnings, resolve_bundled_runner,
    runner_envelope_refusal, runner_rejection, runner_start_rejection, RunnerAbsence, CONFIG_NAME,
    LOCAL_CONFIG_NAME, RUNNER_OUTPUT_LIMIT,
};
use super::v13_source_import::INFOBASE_NAME;
use crate::infrastructure::workspace::discover_workspace;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use unica_artifact_delivery::engine::BundledTool;
use unica_execution::invocation_store::ToolIdentity;
use unica_execution_contract::invocation::{DomainResult, HumanChoice, SafeIdentityHash};
use unica_process::runner::{ProcessCommand, ProcessOutput, ProcessRunner};
use unica_redaction::redactor;
use unica_refusal::RefusalCode;
use unica_source_contract::workspace::WorkspaceContext;
use unica_work_control::cancellation::CancellationToken;

mod file;

pub(super) const OPERATION: &str = "infobase.create";
/// Команда раннера: в командной строке два слова, в конверте — они же через
/// пробел. `init` у раннера 0.12 — другая команда: она пишет проектный файл.
const RUNNER_ARGV: [&str; 2] = ["infobase", "create"];
const RUNNER_COMMAND: &str = "infobase create";
const INFOBASE_STEP: &str = "infobase";
const EDT_STEP: &str = "edt_workspace";

#[derive(Debug, Clone)]
pub(super) struct PreparedInfobaseCreate {
    dry_run: bool,
    context: WorkspaceContext,
    file: Option<file::Seed>,
    /// The call as made: a question about the busy infobase repeats it.
    call: Map<String, Value>,
}

pub(super) enum Preparation {
    NotApplicable,
    Rejected(Box<DomainResult>),
    Ready(Arc<PreparedInfobaseCreate>),
}

pub(super) fn prepare(request: &InvocationRequest) -> Preparation {
    if request.tool() != ToolIdentity::Run
        || request.arguments().get("op").and_then(Value::as_str) != Some(OPERATION)
    {
        return Preparation::NotApplicable;
    }
    match PreparedInfobaseCreate::parse(request) {
        Ok(prepared) => Preparation::Ready(Arc::new(prepared)),
        Err(result) => Preparation::Rejected(Box::new(result)),
    }
}

impl PreparedInfobaseCreate {
    fn parse(request: &InvocationRequest) -> Result<Self, DomainResult> {
        let arguments = request.arguments();
        let args = arguments
            .get("args")
            .and_then(Value::as_object)
            .ok_or_else(|| reject(RefusalCode::BadValue, "run args must be an object"))?;
        let file = file::Seed::parse(args)?;
        let dry_run = arguments
            .get("dryRun")
            .and_then(Value::as_bool)
            .ok_or_else(|| {
                reject(
                    RefusalCode::BadValue,
                    "infobase.create requires dryRun: true to preview or dryRun: false to execute",
                )
            })?;
        let mut context = discover_workspace(Some(PathBuf::from(request.workspace_hint())))
            .map_err(|error| {
                reject(
                    RefusalCode::ProviderUnavailable,
                    format!("workspace discovery failed: {error}"),
                )
            })?;
        if file.is_some() {
            // The host may name the workspace through an alias. Bind the runner and
            // the no-follow input reads to the same physical root.
            context.workspace_root = unica_workspace::paths::normalize_path_identity(
                &context.workspace_root,
            )
            .map_err(|_| {
                reject(
                    RefusalCode::InvalidState,
                    "the selected workspace directory cannot be resolved",
                )
            })?;
        }
        Ok(Self {
            dry_run,
            context,
            file,
            call: request.arguments().clone(),
        })
    }

    pub(super) fn workspace_identity_hash(&self) -> SafeIdentityHash {
        let mut hasher = Sha256::new();
        hasher.update(b"unica-v13-infobase-create-workspace-v1\0");
        hasher.update(self.context.workspace_root.as_os_str().as_encoded_bytes());
        SafeIdentityHash::from_sha256(hasher.finalize().into())
    }

    pub(super) fn execute(&self, cancellation: CancellationToken) -> DomainResult {
        if self.file.is_some() {
            // A wizard may have no XML. Persisting the source-derived platform line
            // would change its profile and replace the runner's platform selection.
            return execute_with_runner(
                self,
                &super::runner::PinnedRunner::default(),
                cancellation,
            );
        }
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

/// Проектный файл с локальным дополнением: соединение живёт там, и план
/// действителен, пока они прежние.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StableInputs {
    config_sha256: String,
    local_config_sha256: Option<String>,
}

fn capture_inputs(prepared: &PreparedInfobaseCreate) -> Result<StableInputs, DomainResult> {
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
    Ok(StableInputs {
        config_sha256,
        local_config_sha256,
    })
}

fn execute_with_runner(
    prepared: &PreparedInfobaseCreate,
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

/// Статус шага раннера — закрытый словарь; всё вне его читается как негодный
/// результат, а не как «наверное, получилось».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepStatus {
    Planned,
    Skipped,
    Ok,
    Failed,
}

impl StepStatus {
    fn parse(value: &Value) -> Option<Self> {
        match value.as_str()? {
            "planned" => Some(Self::Planned),
            "skipped" => Some(Self::Skipped),
            "ok" => Some(Self::Ok),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

fn step_status(envelope: &Value, target: &str) -> Result<StepStatus, DomainResult> {
    let steps = envelope["data"]["steps"].as_array().ok_or_else(|| {
        reject(
            RefusalCode::InvalidResult,
            "v8-runner init answered without its step list",
        )
    })?;
    let step = steps
        .iter()
        .find(|step| step["target"] == target)
        .ok_or_else(|| {
            reject(
                RefusalCode::InvalidResult,
                format!("v8-runner init answered without the `{target}` step"),
            )
        })?;
    StepStatus::parse(&step["status"]).ok_or_else(|| {
        reject(
            RefusalCode::InvalidResult,
            format!("v8-runner init reported an unknown status for the `{target}` step"),
        )
    })
}

fn execute_with_resolved_runner(
    prepared: &PreparedInfobaseCreate,
    runner: &dyn ProcessRunner,
    cancellation: CancellationToken,
    tool: &BundledTool,
    _runner_version: &str,
) -> DomainResult {
    if cancellation.is_cancelled() {
        return reject(
            RefusalCode::Cancelled,
            "infobase.create cancelled before preflight",
        );
    }
    if let Some(seed) = &prepared.file {
        return seed.execute(prepared, runner, tool, &cancellation);
    }
    // «Создать свою базу» (вопрос `infobase.another_copy`): сначала раннер
    // объявляет этой копии свою базу в местном слое, затем она создаётся как
    // обычно — уже по новому соединению.
    let own_base =
        !prepared.dry_run && super::v13_infobase_another_copy::declares_own_base(&prepared.call);
    if own_base {
        if let Err(result) = declare_own_base(prepared, tool, runner, &cancellation) {
            return result;
        }
    }
    let result = create_with_resolved_runner(prepared, runner, cancellation, tool);
    if own_base {
        return own_base_result(result);
    }
    result
}

/// Ответ «Создать свою базу»: создана — согласованный текст; не создана —
/// отказ создания с предупреждением, что база уже объявлена.
fn own_base_result(mut result: DomainResult) -> DomainResult {
    if result.ok {
        result.summary = "infobase.create declared an infobase of this working copy in v8project.local.yaml and created it; the infobase of the other working copy is kept as infobases.upstream and is not changed; repeat the original call on the new infobase".to_string();
        if let Some(Value::Object(data)) = result.data.as_mut() {
            data.insert("ownInfobaseDeclared".to_string(), Value::Bool(true));
        }
    } else {
        result.warnings.push(json!({
            "code": OWN_INFOBASE_DECLARED_CODE,
            "message": "the infobase of this working copy is declared in v8project.local.yaml, but it was not created; the infobase of the other working copy is kept as infobases.upstream; create the new one with infobase.create",
        }));
    }
    result
}

/// Предупреждение: своя база объявлена, но не создана.
const OWN_INFOBASE_DECLARED_CODE: &str = "own_infobase_declared";

/// Объявляет этой копии свою файловую базу раннером:
/// `init --infobase "File=<localPath>/db"`. Прежняя секция `origin` уходит в
/// `upstream`; занятое имя `upstream` — отказ до записи.
fn declare_own_base(
    prepared: &PreparedInfobaseCreate,
    tool: &BundledTool,
    runner: &dyn ProcessRunner,
    cancellation: &CancellationToken,
) -> Result<(), DomainResult> {
    let root = &prepared.context.workspace_root;
    match std::fs::symlink_metadata(root.join(LOCAL_CONFIG_NAME)) {
        Ok(metadata) if !metadata.file_type().is_file() => {
            return Err(local_layer_unwritable("it is a link"))
        }
        Ok(metadata) if metadata.permissions().readonly() => {
            return Err(local_layer_unwritable("the file is read-only"))
        }
        _ => {}
    }
    let layer = |name: &str| {
        super::v13_workspace_bootstrap::read_yaml_config(root, name)
            .map_err(|error| reject(RefusalCode::InvalidState, redactor(&error)))
    };
    let base = layer(CONFIG_NAME)?;
    let local = layer(LOCAL_CONFIG_NAME)?;
    if local
        .as_ref()
        .and_then(|local| local.get("infobases"))
        .and_then(|infobases| infobases.get("upstream"))
        .is_some()
    {
        return Err(upstream_taken());
    }
    // Каталог своей базы — `localPath` раннера (местный слой важнее
    // проектного), по умолчанию `.local`; путь считается от каталога
    // `v8project.yaml`.
    let local_path = [local.as_ref(), base.as_ref()]
        .into_iter()
        .flatten()
        .find_map(|layer| layer.get("localPath").and_then(serde_yaml::Value::as_str))
        .unwrap_or(".local")
        .trim_end_matches(['/', '\\'])
        .to_string();
    if cancellation.is_cancelled() {
        return Err(reject(
            RefusalCode::Cancelled,
            "infobase.create cancelled before declaring the infobase of this working copy",
        ));
    }
    let output = runner
        .run_staged(&ProcessCommand {
            program: tool.program.clone(),
            args: vec![
                "--json-message".to_string(),
                "init".to_string(),
                // The global `--config` is refused by `init`: the project file
                // it writes beside is named by `--output`.
                "--output".to_string(),
                root.join(CONFIG_NAME).display().to_string(),
                "--infobase".to_string(),
                format!("File={local_path}/db"),
            ],
            // Only from the project root: started elsewhere, a refusal of the
            // runner leaves a partial write (v8-runner-rust#718).
            cwd: root.clone(),
            env: Vec::new(),
            env_remove: Vec::new(),
            capture_limits: Some((RUNNER_OUTPUT_LIMIT, RUNNER_OUTPUT_LIMIT)),
            timeout: None,
            cancellation: cancellation.protect_process_on_spawn(),
        })
        .map_err(|error| {
            runner_start_rejection(Some(OPERATION.to_string()), &error, &tool.program)
        })?;
    let envelope: Value = serde_json::from_str(&output.stdout).unwrap_or(Value::Null);
    if output.status_success && envelope["ok"] == true {
        return Ok(());
    }
    let code = envelope["error"]["code"]
        .as_str()
        .unwrap_or("provider_failed");
    let message = envelope["error"]["message"].as_str().unwrap_or_default();
    if code == "invalid_argument" && message.contains("upstream") {
        return Err(upstream_taken());
    }
    Err(runner_rejection(
        Some(OPERATION.to_string()),
        code,
        envelope["error"]["layer"].as_str(),
        if message.is_empty() {
            "v8-runner could not declare the infobase of this working copy".to_string()
        } else {
            redactor(message)
        },
    ))
}

fn upstream_taken() -> DomainResult {
    reject(
        RefusalCode::InvalidState,
        "this working copy already keeps another infobase as infobases.upstream in v8project.local.yaml; remove or rename that section, then answer again",
    )
}

fn local_layer_unwritable(reason: &str) -> DomainResult {
    reject(
        RefusalCode::InvalidState,
        format!("v8project.local.yaml cannot be written: {reason}; declare infobases.origin with this working copy's own connection there, then create it with infobase.create"),
    )
}

fn create_with_resolved_runner(
    prepared: &PreparedInfobaseCreate,
    runner: &dyn ProcessRunner,
    cancellation: CancellationToken,
    tool: &BundledTool,
) -> DomainResult {
    let before = match capture_inputs(prepared) {
        Ok(inputs) => inputs,
        Err(result) => return result,
    };
    let contents = match creation_contents(prepared) {
        Ok(contents) => contents,
        Err(result) => return result,
    };
    // Пересоздание — только по выбору человека и только при исполнении.
    let recreate = !prepared.dry_run && recreates(&prepared.call);
    let preview = match invoke_runner(
        prepared,
        &contents,
        tool,
        runner,
        &cancellation,
        Pass::Preview { recreate },
    ) {
        Ok(envelope) => envelope,
        Err(result) => return result,
    };
    if let Err(mut result) = validate_preview(&preview) {
        if !prepared.dry_run && refuses_an_existing_file_infobase(&preview, &contents) {
            result.human_choice = Some(Box::new(recreate_choice(&prepared.call)));
        }
        return result;
    }
    let after = match capture_inputs(prepared) {
        Ok(inputs) => inputs,
        Err(result) => return result,
    };
    if before != after {
        return reject(
            RefusalCode::ConcurrentChange,
            "infobase.create inputs changed during preview; run dryRun: true again",
        );
    }

    if prepared.dry_run {
        let mut result = DomainResult::success(
            "infobase.create planned creating the infobase without touching anything".to_string(),
        );
        result.data = Some(json!({
            "op": OPERATION,
            "dryRun": true,
            "plan": {
                "target": "infobase",
                "action": "create",
                "connectionFrom": CONFIG_NAME,
                "edtWorkspace": "skipped",
                // Файловую базу раннер собирает с основной конфигурацией проекта.
                // Защита поколения — свойство `push`, а не создания: поля
                // `generationProtection` здесь нет.
                "initializesSources": contents.initializes_sources(),
                "sourceSet": contents.loaded_source_set(),
                // Что превью узнать не может, названо, а не умолчано.
                "targetStateKnownBeforeApply": false,
            },
            "providerDispatched": false,
            "requiresPlatform": true,
        }));

        if contents.kind == OriginKind::Cluster {
            result.warnings.push(cluster_database_warning(true));
        }
        result.next.push(json!({
            "tool": "unica.run",
            "args": {
                "op": OPERATION,
                "args": {},
                "dryRun": false,
            },
            "reason": "create using the current workspace inputs"
        }));
        note_config_warnings(&mut result, &preview);
        return result;
    }
    if cancellation.is_cancelled() {
        return reject(
            RefusalCode::Cancelled,
            "infobase.create cancelled before provider launch",
        );
    }
    let applied = match invoke_runner(
        prepared,
        &contents,
        tool,
        runner,
        &cancellation,
        Pass::Apply { recreate },
    ) {
        Ok(envelope) => envelope,
        Err(result) => return result,
    };
    // Между превью и применением базу завёл кто-то другой: наш план
    // исполнен не нами, и выдавать чужую базу за созданную нельзя.
    if refuses_an_existing_file_infobase(&applied, &contents) {
        return reject(
            RefusalCode::ConcurrentChange,
            "the infobase appeared between preview and apply; it was not created by this call",
        );
    }
    if applied["data"]["provider_dispatched"] != true {
        return reject(
            RefusalCode::InvalidResult,
            "v8-runner reported success without dispatching the platform",
        );
    }
    match step_status(&applied, INFOBASE_STEP) {
        Ok(StepStatus::Ok) => {}
        // Раннер, пропустивший создание на применении, базу не создавал.
        Ok(StepStatus::Skipped) => {
            return reject(
                RefusalCode::ConcurrentChange,
                "the infobase appeared between preview and apply; it was not created by this call",
            )
        }
        Ok(_) => {
            return reject(
                RefusalCode::InvalidResult,
                "v8-runner reported success without creating the infobase",
            )
        }
        Err(result) => return result,
    }
    // Базу в кластере раннер 0.15 до создания не видит: его превью планирует её
    // всегда, и повторное превью квитанцией быть не может. Ответ это называет.
    if contents.kind == OriginKind::Cluster {
        let mut result = DomainResult::success(
            "infobase.create created an empty infobase in the cluster; the first push loads every source set in full; the creation is attested by the provider alone: the runner cannot observe a cluster infobase before creating it, so no repeated preview confirms it".to_string(),
        );
        result.data = Some(json!({
            "op": OPERATION,
            "dryRun": false,
            "target": "infobase",
            "state": "created",
            "initializesSources": false,
            "sourceSet": Value::Null,
            "connectionFrom": CONFIG_NAME,
            "targetStateAttestedBy": "provider",
            "receipt": "provider step only; a cluster infobase is not observable by a repeated preview",
        }));
        result.warnings.push(cluster_database_warning(false));
        note_config_warnings(&mut result, &applied);
        result
            .changed
            .push(json!({"infobase": true, "kind": "created"}));
        return result;
    }
    // Квитанция у раннера, не со слов применения: повторное превью обязано
    // сказать, что создавать больше нечего.
    // A cancellation after creation cannot discard the confirmation that the
    // infobase now exists. Finish the read-only receipt probe as part of this
    // already-dispatched mutation.
    let receipt = match invoke_runner(
        prepared,
        &contents,
        tool,
        runner,
        &CancellationToken::new(),
        Pass::Preview { recreate: false },
    ) {
        Ok(envelope) => envelope,
        Err(result) => return result,
    };
    // Раннер 0.15 на существующей файловой базе отказывает ещё в превью. Пропуск
    // шага — квитанция прежних раннеров.
    let confirmed = refuses_an_existing_file_infobase(&receipt, &contents)
        || (receipt["ok"] == true
            && matches!(
                step_status(&receipt, INFOBASE_STEP),
                Ok(StepStatus::Skipped)
            ));
    if !confirmed {
        return match step_status(&receipt, INFOBASE_STEP) {
            Ok(_) => reject(
                RefusalCode::InvalidResult,
                "v8-runner reported the infobase created, but its preview still plans to create it",
            ),
            Err(result) => result,
        };
    }
    // **Улику о состоянии базы Unica не подделывает.** Файлы базы за
    // соединением Unica не читает; создание засвидетельствовано провайдером
    // и его же повторным превью, и источник признания назван прямо.
    let (verb, kind) = if recreate {
        ("recreated", "recreated")
    } else {
        ("created", "created")
    };
    let mut result = DomainResult::success(match contents.loaded_source_set() {
        Some(set) => format!("infobase.create {verb} the infobase with the main configuration of source set `{set}`; the first push loads that set only if it changed since, and the other sets in full; the state is attested by the provider and confirmed by a repeated preview"),
        None => format!("infobase.create {verb} an empty infobase; the first push loads every source set in full; the state is attested by the provider and confirmed by a repeated preview"),
    });
    result.data = Some(json!({
        "op": OPERATION,
        "dryRun": false,
        "target": "infobase",
        "state": kind,
        "initializesSources": contents.initializes_sources(),
        "sourceSet": contents.loaded_source_set(),
        "connectionFrom": CONFIG_NAME,
        "targetStateAttestedBy": "provider",
        "receipt": "repeated preview reports nothing left to create",
    }));
    // Изменилась база, а не файл рабочего пространства: путь сюда не кладётся.
    result.changed.push(json!({
        "infobase": true,
        "kind": kind,
    }));
    note_config_warnings(&mut result, &applied);

    result
}

/// Код вопроса о существующей базе.
const EXISTS_CODE: &str = "infobase.exists";
const RUN_TOOL: &str = "unica.run";

/// Вопрос о существующей файловой базе: «Пересоздать базу» — тот же вызов с
/// отметкой согласия. Клиент без вопросов получает прежний отказ.
fn recreate_choice(call: &Map<String, Value>) -> HumanChoice {
    let mut choice = HumanChoice::confirmation(
        EXISTS_CODE,
        recreate_question(),
        "Пересоздать базу",
        "данные и конфигурация базы пропадут",
        RUN_TOOL,
        call,
    )
    .with_data(json!({"infobase": INFOBASE_NAME}));
    choice.options[0].id = "recreate".to_string();
    choice.proceeds_unasked = false;
    choice
}

fn recreate_question() -> String {
    format!("База «{INFOBASE_NAME}» уже существует.")
}

/// Вызов несёт согласие человека пересоздать базу.
fn recreates(call: &Map<String, Value>) -> bool {
    HumanChoice::is_confirmed(&recreate_question(), RUN_TOOL, call)
}

/// Проход раннера: превью или применение, с пересозданием или без.
#[derive(Debug, Clone, Copy)]
enum Pass {
    Preview { recreate: bool },
    Apply { recreate: bool },
}

fn validate_preview(envelope: &Value) -> Result<(), DomainResult> {
    if envelope["ok"] != true {
        // Сюда пропущен только отказ раннера на существующей файловой базе.
        return Err(existing_infobase_rejection());
    }
    let data = &envelope["data"];
    if data["provider_dispatched"] != false {
        return Err(reject(
            RefusalCode::InvalidResult,
            "v8-runner preview did not prove that nothing was created",
        ));
    }
    match step_status(envelope, INFOBASE_STEP)? {
        StepStatus::Planned => {}
        // Существующая база — не «нечего делать», а отказ: план создания
        // применять нельзя.
        StepStatus::Skipped => return Err(existing_infobase_rejection()),
        StepStatus::Ok | StepStatus::Failed => {
            return Err(reject(
                RefusalCode::InvalidResult,
                "v8-runner preview reported an executed step instead of a plan",
            ))
        }
    }
    // Unica заводит только выгрузку Designer: проект, которому раннер
    // планирует EDT-пространство, здесь не обслуживается.
    if step_status(envelope, EDT_STEP)? != StepStatus::Skipped {
        return Err(reject(
            RefusalCode::InvalidState,
            "v8project.yaml declares a format that needs an EDT workspace; infobase.create serves Designer projects only",
        ));
    }
    Ok(())
}

/// Существующая база — отказ до применения, а замена её содержимого — дело
/// `infobase.restore`.
fn existing_infobase_rejection() -> DomainResult {
    reject(
        RefusalCode::InvalidState,
        "the infobase at the configured connection already exists; infobase.create recreates it only by the person's choice, use infobase.restore with mode replace to overwrite its data",
    )
}

/// Код предупреждения о базе данных кластера.
const CLUSTER_DATABASE_WARNING_CODE: &str = "cluster_database_unverified";

/// Раннер 0.15 создаёт базу в кластере с `CrSQLDB=Y`: база данных СУБД с тем же
/// именем, если она есть, берётся молча, а существование самой базы до
/// создания не видно. Это называют и превью, и ответ.
fn cluster_database_warning(preview: bool) -> Value {
    json!({
        "code": CLUSTER_DATABASE_WARNING_CODE,
        "message": if preview {
            "a cluster infobase is created with CrSQLDB=Y: an existing DBMS database with the same name is taken silently, even one of another infobase, and whether the infobase already exists is not observable before creation; check infobases.origin.dbms.name before executing"
        } else {
            "the cluster infobase was created with CrSQLDB=Y: an existing DBMS database with the same name would have been taken silently; whether it existed before was not observable"
        },
    })
}

/// Что создание кладёт в новую базу: вид цели и основная конфигурация проекта.
#[derive(Debug, Clone)]
struct CreationContents {
    kind: OriginKind,
    main_configuration: Option<String>,
}

impl CreationContents {
    /// Раннер 0.15 собирает с основной конфигурацией только файловую базу.
    fn loaded_source_set(&self) -> Option<&str> {
        (self.kind == OriginKind::File)
            .then_some(self.main_configuration.as_deref())
            .flatten()
    }

    fn initializes_sources(&self) -> bool {
        self.loaded_source_set().is_some()
    }
}

fn creation_contents(prepared: &PreparedInfobaseCreate) -> Result<CreationContents, DomainResult> {
    let root = &prepared.context.workspace_root;
    let kind =
        origin_kind(root).map_err(|error| reject(RefusalCode::InvalidSource, redactor(&error)))?;
    let main_configuration = configuration_source_set(root)
        .map_err(|error| reject(RefusalCode::InvalidSource, error))?;
    Ok(CreationContents {
        kind,
        main_configuration,
    })
}

/// Отказ раннера 0.15 на уже существующей файловой базе: отказ проверки до
/// запуска платформы с проваленным шагом `infobase`. Других отказов проверки
/// у этого шага файловой цели нет; у кластера тот же род значит нехватку
/// реквизитов СУБД, поэтому признак читается только у файловой цели.
/// Отказ шага пересоздания (`action: recreate`) — не о существующей базе.
fn refuses_an_existing_file_infobase(envelope: &Value, contents: &CreationContents) -> bool {
    contents.kind == OriginKind::File
        && envelope["ok"] == false
        && envelope["error"]["kind"] == "validation"
        && envelope["data"]["provider_dispatched"] == false
        && envelope["data"]["steps"]
            .as_array()
            .and_then(|steps| steps.iter().find(|step| step["target"] == INFOBASE_STEP))
            .is_some_and(|step| step["status"] == "failed" && step["action"] != "recreate")
}

fn invoke_runner(
    prepared: &PreparedInfobaseCreate,
    contents: &CreationContents,
    tool: &BundledTool,
    runner: &dyn ProcessRunner,
    cancellation: &CancellationToken,
    pass: Pass,
) -> Result<Value, DomainResult> {
    let (dry_run, recreate) = match pass {
        Pass::Preview { recreate } => (true, recreate),
        Pass::Apply { recreate } => (false, recreate),
    };
    let flags = if recreate {
        vec!["--recreate".to_owned()]
    } else {
        Vec::new()
    };
    let output = run_create(prepared, tool, runner, cancellation, &flags, dry_run)?;
    parse_runner_output(output, contents)
}

fn run_create(
    prepared: &PreparedInfobaseCreate,
    tool: &BundledTool,
    runner: &dyn ProcessRunner,
    cancellation: &CancellationToken,
    flags: &[String],
    dry_run: bool,
) -> Result<ProcessOutput, DomainResult> {
    if cancellation.is_cancelled() {
        return Err(reject(
            RefusalCode::Cancelled,
            "infobase.create cancelled before provider launch",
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
    ];
    if prepared.file.is_some() {
        args.extend(["--infobase".to_owned(), INFOBASE_NAME.to_owned()]);
    }
    args.extend(RUNNER_ARGV.map(str::to_string));
    args.extend_from_slice(flags);
    if dry_run {
        args.push("--dry-run".to_string());
    }
    runner
        .run_staged(&ProcessCommand {
            program: tool.program.clone(),
            args,
            cwd: prepared.context.workspace_root.clone(),
            env: Vec::new(),
            env_remove: Vec::new(),
            capture_limits: Some((RUNNER_OUTPUT_LIMIT, RUNNER_OUTPUT_LIMIT)),
            timeout: None,
            cancellation: if dry_run {
                cancellation.clone()
            } else {
                cancellation.protect_process_on_spawn()
            },
        })
        .map_err(|error| runner_start_rejection(Some(OPERATION.to_string()), &error, &tool.program))
}

/// Конверт раннера; неудачный — отказом, кроме отказа на существующей файловой
/// базе: его значение решает вызывающий (превью, применение или квитанция).
fn parse_runner_output(
    output: ProcessOutput,
    contents: &CreationContents,
) -> Result<Value, DomainResult> {
    let envelope = read_envelope(&output)?;
    if refuses_an_existing_file_infobase(&envelope, contents) {
        return Ok(envelope);
    }
    if !output.status_success || envelope["ok"] != true {
        let code = envelope["error"]["code"]
            .as_str()
            .unwrap_or("provider_failed");
        let message = envelope["error"]["message"]
            .as_str()
            .map(redactor)
            .unwrap_or_else(|| "v8-runner failed without a typed message".to_string());
        return Err(runner_envelope_refusal(
            runner_rejection(
                Some(OPERATION.to_string()),
                code,
                envelope["error"]["layer"].as_str(),
                message,
            ),
            &envelope,
        ));
    }
    Ok(envelope)
}

fn read_envelope(output: &ProcessOutput) -> Result<Value, DomainResult> {
    if output.cancelled {
        return Err(reject(RefusalCode::Cancelled, "v8-runner was cancelled"));
    }
    if output.timed_out {
        return Err(reject(
            RefusalCode::DeadlineExceeded,
            "v8-runner exceeded its execution deadline",
        ));
    }
    if output.stdout_truncated || output.stdout_had_invalid_utf8 {
        return Err(reject(
            RefusalCode::InvalidResult,
            "v8-runner returned an unreadable or oversized JSON result",
        ));
    }
    let envelope: Value = serde_json::from_str(&output.stdout).map_err(|_| {
        reject(
            RefusalCode::InvalidResult,
            "v8-runner returned an invalid JSON result",
        )
    })?;
    if envelope["command"] != RUNNER_COMMAND {
        return Err(reject(
            RefusalCode::InvalidResult,
            "v8-runner returned a result for a different operation",
        ));
    }
    Ok(envelope)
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
mod tests {
    mod file_modes;

    use super::super::v13_infobase_exports::map_runner_code;
    use super::*;
    use std::fs;
    use std::sync::Mutex;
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
        let parent =
            unica_workspace::paths::normalize_path_identity(&std::env::temp_dir()).unwrap();
        workspace_in(&parent)
    }

    fn workspace_in(parent: &Path) -> tempfile::TempDir {
        let root = tempfile::tempdir_in(parent).unwrap();
        fs::write(
            root.path().join(CONFIG_NAME),
            "format: DESIGNER\ninfobase:\n  connection: 'File=build/ib'\n",
        )
        .unwrap();
        root
    }

    fn prepared(root: &Path, dry_run: bool) -> PreparedInfobaseCreate {
        PreparedInfobaseCreate {
            call: Map::new(),
            dry_run,
            file: None,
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

    /// Конверт `init` раннера 0.9.0, снятый с живой пробы: превью планирует
    /// шаг базы, существующая база даёт `skipped`, применение — `ok`.
    fn envelope(root: &Path, infobase: &str, edt: &str, dispatched: bool) -> Value {
        json!({
            "ok": true,
            "command": "infobase create",
            "duration_ms": 0,
            "data": {
                "ok": true,
                "provider_dispatched": dispatched,
                "steps": [
                    {
                        "target": "infobase",
                        "action": "create",
                        "status": infobase,
                        "message": format!(
                            "would create a file infobase at '{}' via /opt/1cv8/8.3.27.2074/1cv8",
                            root.join("build/ib").display()
                        ),
                        "duration_ms": 0
                    },
                    {
                        "target": "edt_workspace",
                        "action": "import",
                        "status": edt,
                        "message": "EDT workspace initialization is not applicable for format=DESIGNER",
                        "duration_ms": 0
                    }
                ],
                "duration_ms": 0
            },
            "warnings": [],
            "steps": []
        })
    }

    fn run(
        root: &Path,
        prepared: &PreparedInfobaseCreate,
        runner: &SequenceRunner,
    ) -> DomainResult {
        execute_with_resolved_runner(
            prepared,
            runner,
            CancellationToken::new(),
            &tool(root),
            "0.9.0",
        )
    }

    #[test]
    fn a_missing_project_file_is_named_before_the_runner_is_called() {
        let root = tempfile::tempdir().unwrap();
        let runner = SequenceRunner::new(Vec::new());
        let result = run(root.path(), &prepared(root.path(), true), &runner);
        assert_eq!(result.diagnostics[0]["code"], "invalid_state");
        assert_eq!(result.next[0]["tool"], "unica.view");
        assert_eq!(runner.call_count(), 0);
    }

    /// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
    #[test]
    fn preview_plans_the_infobase_without_creating_anything_or_naming_its_path() {
        let root = workspace();
        let runner = SequenceRunner::new(vec![process(
            envelope(root.path(), "planned", "skipped", false),
            true,
        )]);
        let result = run(root.path(), &prepared(root.path(), true), &runner);

        assert!(result.ok, "{result:?}");
        let data = result.data.as_ref().unwrap();
        assert_eq!(data["providerDispatched"], false);
        assert_eq!(data["plan"]["target"], "infobase");
        assert_eq!(data["plan"]["action"], "create");
        assert_eq!(data["plan"]["connectionFrom"], "v8project.yaml");
        assert_eq!(data["plan"]["targetStateKnownBeforeApply"], false);
        assert!(result.rev.is_none());
        assert_eq!(result.next[0]["args"]["dryRun"], false);
        assert!(result.next[0]["args"].get("ifRev").is_none());
        assert_eq!(result.next[0]["args"]["args"], json!({}));
        assert!(result.changed.is_empty());
        let encoded = serde_json::to_string(&result).unwrap();
        assert!(
            !encoded.contains("build/ib"),
            "infobase path leaked: {encoded}"
        );
        assert!(!encoded.contains("1cv8"), "platform path leaked: {encoded}");
        assert!(!encoded.contains("--config"));
        assert!(runner
            .joined_args(0)
            .ends_with("--json-message infobase create --dry-run"));
    }

    /// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
    #[test]
    fn an_existing_infobase_is_refused_at_preview_and_points_to_import() {
        let root = workspace();
        let runner = SequenceRunner::new(vec![process(
            envelope(root.path(), "skipped", "skipped", false),
            true,
        )]);
        let result = run(root.path(), &prepared(root.path(), true), &runner);

        assert_eq!(result.diagnostics[0]["code"], "invalid_state", "{result:?}");
        assert!(result.diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .contains("infobase.restore with mode replace"));
        assert!(result.rev.is_none());
    }

    /// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
    #[test]
    fn a_project_that_needs_an_edt_workspace_is_refused() {
        let root = workspace();
        let runner = SequenceRunner::new(vec![process(
            envelope(root.path(), "planned", "planned", false),
            true,
        )]);
        let result = run(root.path(), &prepared(root.path(), true), &runner);

        assert_eq!(result.diagnostics[0]["code"], "invalid_state", "{result:?}");
        assert!(result.diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .contains("Designer projects only"));
    }

    /// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
    #[test]
    fn apply_without_prior_preview_creates_and_confirms_the_provider_receipt() {
        let root = workspace();
        let runner = SequenceRunner::new(vec![
            process(envelope(root.path(), "planned", "skipped", false), true),
            process(envelope(root.path(), "ok", "skipped", true), true),
            process(envelope(root.path(), "skipped", "skipped", false), true),
        ]);

        let result = run(root.path(), &prepared(root.path(), false), &runner);

        assert!(result.ok, "{result:?}");
        assert_eq!(runner.call_count(), 3);
        assert!(runner.joined_args(0).ends_with("--dry-run"));
        assert!(runner
            .joined_args(1)
            .ends_with("--json-message infobase create"));
        assert!(runner.joined_args(2).ends_with("--dry-run"));
        let data = result.data.as_ref().unwrap();
        assert_eq!(data["state"], "created");
        assert_eq!(data["targetStateAttestedBy"], "provider");
        assert_eq!(result.changed[0]["infobase"], true);
        assert_eq!(result.changed[0]["kind"], "created");
        assert!(result.changed[0].get("path").is_none());
        assert!(result.rev.is_none());
        let encoded = serde_json::to_string(&result).unwrap();
        assert!(
            !encoded.contains("build/ib"),
            "infobase path leaked: {encoded}"
        );
        assert!(!encoded.contains("1cv8"), "platform path leaked: {encoded}");
    }

    /// rule: INV.RUNTIME.RUNNER-MUTATION-CANCELLATION
    #[test]
    fn cancellation_after_create_keeps_the_confirmation_probe_and_receipt() {
        struct CancelAfterMutationRunner {
            inner: SequenceRunner,
            signal: CancellationToken,
        }
        impl ProcessRunner for CancelAfterMutationRunner {
            fn run(&self, command: &ProcessCommand) -> Result<ProcessOutput, String> {
                let _child = command.cancellation.spawn_with_gate(|| Ok(()))?;
                let output = self.inner.run(command)?;
                if !command.args.iter().any(|argument| argument == "--dry-run") {
                    self.signal.cancel();
                }
                Ok(output)
            }
        }

        let root = workspace();
        let cancellation = CancellationToken::new();
        let runner = CancelAfterMutationRunner {
            inner: SequenceRunner::new(vec![
                process(envelope(root.path(), "planned", "skipped", false), true),
                process(envelope(root.path(), "ok", "skipped", true), true),
                process(envelope(root.path(), "skipped", "skipped", false), true),
            ]),
            signal: cancellation.clone(),
        };
        let result = execute_with_resolved_runner(
            &prepared(root.path(), false),
            &runner,
            cancellation.clone(),
            &tool(root.path()),
            "0.9.0",
        );
        assert!(cancellation.is_cancelled());
        assert!(result.ok, "{result:?}");
        assert_eq!(result.data.unwrap()["state"], "created");
        let calls = runner.inner.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert!(calls[1].cancellation.protected_process_started());
        assert!(!calls[2].cancellation.is_cancelled());
    }

    /// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
    #[test]
    fn apply_refuses_an_infobase_created_elsewhere() {
        let root = workspace();
        let runner = SequenceRunner::new(vec![
            process(envelope(root.path(), "planned", "skipped", false), true),
            process(envelope(root.path(), "skipped", "skipped", true), true),
        ]);
        let result = run(root.path(), &prepared(root.path(), false), &runner);
        assert_eq!(
            result.diagnostics[0]["code"], "concurrent_change",
            "{result:?}"
        );
        assert!(result.diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .contains("not created by this call"));
    }

    /// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
    #[test]
    fn apply_refuses_a_receipt_that_still_plans_to_create() {
        let root = workspace();
        let runner = SequenceRunner::new(vec![
            process(envelope(root.path(), "planned", "skipped", false), true),
            process(envelope(root.path(), "ok", "skipped", true), true),
            process(envelope(root.path(), "planned", "skipped", false), true),
        ]);
        let result = run(root.path(), &prepared(root.path(), false), &runner);
        assert_eq!(
            result.diagnostics[0]["code"], "invalid_result",
            "{result:?}"
        );
        assert!(result.diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .contains("still plans to create"));
    }

    fn captured(name: &str) -> Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/v8_runner_015")
            .join(name);
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    /// Проект с основной конфигурацией, как у снятых конвертов раннера 0.15.1.
    fn workspace_with_main(connection: &str) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join(CONFIG_NAME),
            "format: DESIGNER\nworkPath: build\nsource-set:\n  - name: main\n    type: CONFIGURATION\n    path: src\n  - name: ext-sales\n    type: EXTENSION\n    path: ext-sales\n",
        )
        .unwrap();
        fs::write(
            root.path().join(LOCAL_CONFIG_NAME),
            format!("infobases:\n  origin:\n    connection: '{connection}'\n"),
        )
        .unwrap();
        root
    }

    /// Конверты раннера 0.15.1, снятые вживую (`tests/fixtures/v8_runner_015`):
    /// превью планирует базу, применение собирает её с основной конфигурацией,
    /// повторное превью отказывает на существующей базе — это и есть квитанция.
    /// Ответ называет загруженный набор, не называет путь базы и платформы и
    /// не обещает защиту поколения: она — свойство `push`, а не создания.
    /// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
    #[test]
    fn captured_runner_015_create_is_confirmed_by_its_repeated_preview() {
        let root = workspace_with_main("File=build/ib");
        let runner = SequenceRunner::new(vec![process(
            captured("infobase-create-preview.json"),
            true,
        )]);
        let preview = run(root.path(), &prepared(root.path(), true), &runner);
        assert!(preview.ok, "{preview:?}");
        let plan = &preview.data.as_ref().unwrap()["plan"];
        assert_eq!(plan["initializesSources"], true);
        assert_eq!(plan["sourceSet"], "main");
        assert!(plan.get("generationProtection").is_none(), "{plan}");

        let runner = SequenceRunner::new(vec![
            process(captured("infobase-create-preview.json"), true),
            process(captured("infobase-create-apply.json"), true),
            process(captured("infobase-create-receipt-preview.json"), false),
        ]);
        let result = run(root.path(), &prepared(root.path(), false), &runner);
        assert!(result.ok, "{result:?}");
        assert_eq!(runner.call_count(), 3);
        let data = result.data.as_ref().unwrap();
        assert_eq!(data["state"], "created");
        assert_eq!(data["initializesSources"], true);
        assert_eq!(data["sourceSet"], "main");
        assert_eq!(data["targetStateAttestedBy"], "provider");
        assert!(data.get("generationProtection").is_none(), "{data}");
        assert!(result.summary.contains("source set `main`"), "{result:?}");
        for encoded in [
            serde_json::to_string(&preview).unwrap(),
            serde_json::to_string(&result).unwrap(),
        ] {
            for leaked in ["/workspace", "1Cv8.1CD", "1cv8", "/platform", "ibcmd"] {
                assert!(!encoded.contains(leaked), "{leaked} leaked: {encoded}");
            }
        }
    }

    /// Существующую файловую базу раннер 0.15.1 отвергает отказом проверки ещё
    /// в превью. Для `infobase.create` это не правка вызова (аргументов нет), а
    /// состояние: превью отказывает `invalid_state`, применение, на котором база
    /// появилась после превью, — `concurrent_change`.
    /// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
    #[test]
    fn captured_existing_infobase_refusal_is_a_state_not_a_call_error() {
        let root = workspace_with_main("File=build/ib");
        let runner = SequenceRunner::new(vec![process(
            captured("infobase-create-receipt-preview.json"),
            false,
        )]);
        let result = run(root.path(), &prepared(root.path(), true), &runner);
        assert_eq!(result.diagnostics[0]["code"], "invalid_state", "{result:?}");
        assert!(result.diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .contains("already exists"));

        let mut raced = captured("infobase-create-receipt-preview.json");
        raced["data"]["steps"][0]["status"] = json!("failed");
        let runner = SequenceRunner::new(vec![
            process(captured("infobase-create-preview.json"), true),
            process(raced, false),
        ]);
        let result = run(root.path(), &prepared(root.path(), false), &runner);
        assert_eq!(
            result.diagnostics[0]["code"], "concurrent_change",
            "{result:?}"
        );
        assert_eq!(runner.call_count(), 2);

        // Тот же род отказа у базы в кластере — нехватка реквизитов СУБД, а не
        // существующая база: он остаётся отказом раннера.
        let root = workspace_with_main("Srvr=srv;Ref=demo");
        let runner = SequenceRunner::new(vec![process(
            captured("infobase-create-receipt-preview.json"),
            false,
        )]);
        let result = run(root.path(), &prepared(root.path(), true), &runner);
        assert_eq!(result.diagnostics[0]["code"], "bad_value", "{result:?}");
    }

    /// Конверт `infobase create --recreate`: шаг пересоздания идёт первым.
    fn recreating(root: &Path, status: &str, dispatched: bool) -> Value {
        let mut envelope = envelope(root, status, "skipped", dispatched);
        envelope["data"]["steps"].as_array_mut().unwrap().insert(
            0,
            json!({"target": "infobase", "action": "recreate", "status": status,
                       "message": "the base is this working copy's own", "duration_ms": 0}),
        );
        envelope["data"]["removed"] =
            json!([{"kind": "file", "name": "1Cv8.1CD", "state": status}]);
        envelope
    }

    fn call(dry_run: bool) -> Map<String, Value> {
        json!({"op": OPERATION, "args": {}, "dryRun": dry_run})
            .as_object()
            .unwrap()
            .clone()
    }

    /// Существующая файловая база при исполнении получает вопрос человеку;
    /// «Пересоздать базу» — тот же вызов с отметкой согласия, и раннер
    /// пересоздаёт базу ключом `--recreate`. Превью не спрашивает.
    /// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
    /// rule: INV.MCP.HUMAN-CHOICE
    #[test]
    fn an_existing_file_infobase_is_recreated_by_the_persons_choice() {
        let root = workspace_with_main("File=build/ib");
        let existing = || process(captured("infobase-create-receipt-preview.json"), false);

        let runner = SequenceRunner::new(vec![existing()]);
        let mut preview = prepared(root.path(), true);
        preview.call = call(true);
        let result = run(root.path(), &preview, &runner);
        assert_eq!(result.diagnostics[0]["code"], "invalid_state", "{result:?}");
        assert!(result.human_choice.is_none(), "{result:?}");

        let runner = SequenceRunner::new(vec![existing()]);
        let mut executed = prepared(root.path(), false);
        executed.call = call(false);
        let refused = run(root.path(), &executed, &runner);
        assert_eq!(
            refused.diagnostics[0]["message"],
            "the infobase at the configured connection already exists; infobase.create recreates it only by the person's choice, use infobase.restore with mode replace to overwrite its data"
        );
        let choice = refused.human_choice.as_deref().expect("a question");
        assert_eq!(choice.code, "infobase.exists");
        assert_eq!(choice.question, "База «origin» уже существует.");
        assert!(!choice.proceeds_unasked);
        assert_eq!(choice.options.len(), 1);
        assert_eq!(choice.options[0].id, "recreate");
        assert_eq!(choice.options[0].title, "Пересоздать базу");
        assert_eq!(
            choice.options[0].description,
            "данные и конфигурация базы пропадут"
        );
        assert!(!recreates(&executed.call));

        let mut answered = prepared(root.path(), false);
        answered.call = choice.options[0].arguments.clone();
        assert!(recreates(&answered.call));
        let runner = SequenceRunner::new(vec![
            process(recreating(root.path(), "planned", false), true),
            process(recreating(root.path(), "ok", true), true),
            existing(),
        ]);
        let result = run(root.path(), &answered, &runner);
        assert!(result.ok, "{result:?}");
        assert!(runner
            .joined_args(0)
            .ends_with("infobase create --recreate --dry-run"));
        assert!(runner
            .joined_args(1)
            .ends_with("infobase create --recreate"));
        assert!(runner.joined_args(2).ends_with("infobase create --dry-run"));
        assert_eq!(result.data.as_ref().unwrap()["state"], "recreated");
        assert_eq!(result.changed[0]["kind"], "recreated");
        assert!(result.summary.contains("recreated"), "{result:?}");
    }

    /// The call of «Создать свою базу» as the question about the infobase of
    /// another copy offers it.
    fn own_base_call() -> Map<String, Value> {
        let warned = json!({"ok": true, "warnings": [
            "push writes the infobase '/x/ib' of another working copy: it is held by /y (pid 1)"
        ]});
        let push = json!({"op": "push", "args": {}, "dryRun": false});
        let refused = super::super::v13_infobase_another_copy::refusal_for(
            "push",
            &warned,
            push.as_object().unwrap(),
        )
        .unwrap();
        refused.human_choice.unwrap().options[1].arguments.clone()
    }

    /// «Создать свою базу»: раннер объявляет этой копии свою базу
    /// `File=.local/db` в местном слое, затем она создаётся, и ответ говорит,
    /// что база другой копии осталась секцией `upstream`.
    /// rule: INV.RUNTIME.RUNNER-BASE-REFUSALS
    #[test]
    fn the_own_infobase_is_declared_by_the_runner_and_created() {
        let root = workspace_with_main("File=../other/ib");
        let mut answered = prepared(root.path(), false);
        answered.call = own_base_call();
        let declared = json!({"ok": true, "command": "init", "data": {"kind": "local",
            "origin": {"change": "redirected", "connection": "File=.local/db"}}});
        let runner = SequenceRunner::new(vec![
            process(declared, true),
            process(captured("infobase-create-preview.json"), true),
            process(captured("infobase-create-apply.json"), true),
            process(captured("infobase-create-receipt-preview.json"), false),
        ]);
        let result = run(root.path(), &answered, &runner);
        assert!(result.ok, "{result:?}");
        assert!(runner
            .joined_args(0)
            .ends_with("v8project.yaml --infobase File=.local/db"));
        assert!(!runner.joined_args(0).contains("--config"));
        assert!(runner.joined_args(0).contains("init --output "));
        // `init` runs from the project root: started elsewhere, a refusal of the
        // runner leaves a partial write (v8-runner-rust#718).
        assert_eq!(runner.calls.lock().unwrap()[0].cwd, root.path());
        assert!(runner.joined_args(1).ends_with("infobase create --dry-run"));
        assert_eq!(
            result.summary,
            "infobase.create declared an infobase of this working copy in v8project.local.yaml and created it; the infobase of the other working copy is kept as infobases.upstream and is not changed; repeat the original call on the new infobase"
        );
        assert_eq!(result.data.as_ref().unwrap()["ownInfobaseDeclared"], true);

        // A localPath of the project names the directory of the own infobase.
        let root = workspace_with_main("File=../other/ib");
        fs::write(
            root.path().join(CONFIG_NAME),
            format!(
                "localPath: state/
{}",
                fs::read_to_string(root.path().join(CONFIG_NAME)).unwrap()
            ),
        )
        .unwrap();
        let runner = SequenceRunner::new(vec![process(
            json!({"ok": false, "command": "init", "error": {"code": "invalid_argument",
                "message": "infobases.upstream already exists"}}),
            false,
        )]);
        let refused = run(root.path(), &answered_in(root.path()), &runner);
        assert!(runner
            .joined_args(0)
            .ends_with("v8project.yaml --infobase File=state/db"));
        assert_eq!(
            refused.diagnostics[0]["message"],
            "this working copy already keeps another infobase as infobases.upstream in v8project.local.yaml; remove or rename that section, then answer again"
        );
    }

    fn answered_in(root: &Path) -> PreparedInfobaseCreate {
        let mut answered = prepared(root, false);
        answered.call = own_base_call();
        answered
    }

    /// An `upstream` already declared, or a local layer that cannot be
    /// written, refuses before the runner is called; nothing changes.
    /// rule: INV.RUNTIME.RUNNER-BASE-REFUSALS
    #[test]
    fn the_own_infobase_is_not_declared_over_an_upstream_or_an_unwritable_layer() {
        let root = workspace_with_main("File=../other/ib");
        let local = root.path().join(LOCAL_CONFIG_NAME);
        let text = format!(
            "{}  upstream:
    connection: 'File=../old/ib'
",
            fs::read_to_string(&local).unwrap()
        );
        fs::write(&local, &text).unwrap();
        let runner = SequenceRunner::new(Vec::new());
        let refused = run(root.path(), &answered_in(root.path()), &runner);
        assert_eq!(
            refused.diagnostics[0]["code"], "invalid_state",
            "{refused:?}"
        );
        assert!(refused.diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .starts_with("this working copy already keeps another infobase as infobases.upstream"));
        assert_eq!(runner.call_count(), 0);

        let root = workspace_with_main("File=../other/ib");
        let local = root.path().join(LOCAL_CONFIG_NAME);
        let mut permissions = fs::metadata(&local).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&local, permissions.clone()).unwrap();
        let refused = run(root.path(), &answered_in(root.path()), &runner);
        assert_eq!(
            refused.diagnostics[0]["message"],
            "v8project.local.yaml cannot be written: the file is read-only; declare infobases.origin with this working copy's own connection there, then create it with infobase.create"
        );
        assert_eq!(runner.call_count(), 0);
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(&local, permissions).unwrap();
    }

    /// Отказ самого шага пересоздания — не «база есть»: вопрос не повторяется.
    /// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
    #[test]
    fn a_refused_recreation_is_not_read_as_an_existing_infobase() {
        let root = workspace_with_main("File=build/ib");
        let mut refused = recreating(root.path(), "failed", false);
        refused["ok"] = json!(false);
        refused["error"] = json!({"code": "invalid_state", "kind": "validation",
                                  "message": "a leftover of an interrupted recreation"});
        let runner = SequenceRunner::new(vec![process(refused, false)]);
        let mut answered = prepared(root.path(), false);
        answered.call = recreate_choice(&call(false)).options[0].arguments.clone();
        let result = run(root.path(), &answered, &runner);
        assert!(!result.ok);
        assert!(result.human_choice.is_none(), "{result:?}");
        assert!(result.diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .contains("leftover"));
    }

    /// База в кластере создаётся пустой: ответ не обещает загрузку исходников.
    /// rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
    #[test]
    fn a_cluster_infobase_is_created_without_sources() {
        let root = workspace_with_main("Srvr=srv;Ref=demo");
        let runner = SequenceRunner::new(vec![process(
            envelope(root.path(), "planned", "skipped", false),
            true,
        )]);
        let result = run(root.path(), &prepared(root.path(), true), &runner);
        assert!(result.ok, "{result:?}");
        let plan = &result.data.as_ref().unwrap()["plan"];
        assert_eq!(plan["initializesSources"], false);
        assert!(plan["sourceSet"].is_null(), "{plan}");
        assert_eq!(result.warnings[0]["code"], "cluster_database_unverified");

        // Повторное превью кластера снова планирует создание: квитанцией оно
        // не служит, ответ держится на шаге провайдера и говорит это.
        let runner = SequenceRunner::new(vec![
            process(envelope(root.path(), "planned", "skipped", false), true),
            process(envelope(root.path(), "ok", "skipped", true), true),
        ]);
        let result = run(root.path(), &prepared(root.path(), false), &runner);
        assert!(result.ok, "{result:?}");
        assert_eq!(runner.call_count(), 2);
        let data = result.data.as_ref().unwrap();
        assert_eq!(data["state"], "created");
        assert_eq!(data["initializesSources"], false);
        assert_eq!(data["targetStateAttestedBy"], "provider");
        assert!(data["receipt"].as_str().unwrap().contains("not observable"));
        assert_eq!(result.warnings[0]["code"], "cluster_database_unverified");
    }

    #[test]
    fn runner_refusals_keep_their_outcome() {
        let root = workspace();
        let failure = |code: &str| {
            json!({
                "ok": false,
                "command": "infobase create",
                "duration_ms": 0,
                "data": {"ok": false, "provider_dispatched": true, "steps": [
                    {"target": "infobase", "action": "create", "status": "failed", "message": "refused", "duration_ms": 0}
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
        ] {
            let runner = SequenceRunner::new(vec![process(failure(code), false)]);
            let result = run(root.path(), &prepared(root.path(), true), &runner);
            assert_eq!(result.diagnostics[0]["code"], expected, "{code}");
            assert_eq!(map_runner_code(code).outcome(), outcome, "{code}");
        }
    }
}
