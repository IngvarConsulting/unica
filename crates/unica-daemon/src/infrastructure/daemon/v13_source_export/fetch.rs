//! `fetch` — снимок рабочей конфигурации базы в отдельный каталог рабочего
//! пространства (INV.RUNTIME.FETCH-LEAVES-THE-WORKING-COPY).
//!
//! Раннер выгружает набор целиком внешней полной выгрузкой
//! (`pull <набор> --force --publication-stdio <стадия>`, CTR.WIRE.FULL-PULL-
//! PUBLICATION раннера): Unica согласует исполнителя, на готовое дерево
//! отвечает отказом от публикации, и стадия становится снимком. Каталог
//! набора и память раннера при отказе от публикации не меняются; Unica
//! сверяет это по итоговому кадру. Каталог снимка, не ставший готовым,
//! удаляется.
use super::*;
use serde::Deserialize;
use std::ffi::OsStr;
use unica_process::ProcessLineReply;
use unica_process::STREAM_LINE_TOO_LONG_ERROR;
use unica_workspace::path_policy::WorkspacePathPolicy;
use unica_workspace::paths::{
    host_directory_child_identity, metadata_is_link_or_reparse_point, GENERATED_DIR_NAME,
};
use unica_workspace::runner_lock::RunnerLockFailure;
use unica_workspace::state_fs::{DirectoryCursor, StateDirectory, StateFile};

#[path = "fetch_storage.rs"]
mod storage;
use storage::{CleanupFailure, DropTarget, RememberFailure, SnapshotStorage};
#[path = "fetch_external_stage.rs"]
mod external_stage;
#[path = "fetch_paths.rs"]
mod input_paths;
#[path = "fetch_integrity.rs"]
mod integrity;
#[path = "fetch_merge.rs"]
mod merge;

/// Версия кадров внешней полной выгрузки раннера.
const PROTOCOL_VERSION: u32 = 1;

// resource-limit: run.fetch-snapshots-kept
// class: retention
// unit: count
// scope: workspace
// value: 4
// resource: Снимки `unica.run fetch` в `.build/unica/fetch` одной рабочей копии.
// status: unproven
// origin: #3195
// problem: неизвестно
// on-reach: Новый fetch до выгрузки удаляет самые старые снимки так, чтобы вместе с ним их осталось не больше четырёх; снимок, который не удалось удалить, называет предупреждение.
const SNAPSHOTS_KEPT: usize = 4;

/// Каталог снимков относительно корня рабочего пространства.
const SNAPSHOT_ROOT: [&str; 3] = [GENERATED_DIR_NAME, "unica", "fetch"];

/// Предупреждение: прежний снимок не удалось удалить.
const SNAPSHOT_KEPT_WARNING: &str = "fetch_snapshot_kept";

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Publication {
    NotPublished,
    Published,
    Unknown,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Memory {
    Unchanged,
    Saved,
    NotSaved,
}

/// Кадр внешней полной выгрузки. Поля, которые снимку не нужны, разбирает
/// serde и не читает Unica: форма кадра закрыта схемой раннера.
#[derive(Debug, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
enum Frame {
    Selected {
        version: u32,
        nonce: String,
    },
    Ready {
        version: u32,
        nonce: String,
        command: String,
        requested_mode: String,
        mode: String,
        extension: Option<String>,
        source_set: String,
        target_path: PathBuf,
        stage_path: PathBuf,
        merge_baseline: Option<Box<merge::RunnerBaseline>>,
    },
    Terminal {
        version: u32,
        nonce: String,
        publication: Publication,
        memory: Memory,
        result: Value,
    },
}

impl Frame {
    fn identity(&self) -> (u32, &str) {
        match self {
            Self::Selected { version, nonce }
            | Self::Ready { version, nonce, .. }
            | Self::Terminal { version, nonce, .. } => (*version, nonce),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Phase {
    Selected,
    Ready,
    Terminal,
    Done,
}

impl PreparedSourceExport {
    /// `fetch {sourceSet?, extension?}`: набор выгружается всегда целиком, в
    /// новый каталог снимка; согласия человека не нужно — ничего не заменяется.
    pub(super) fn parse_fetch(request: &InvocationRequest) -> Result<Self, DomainResult> {
        let arguments = request.arguments();
        let args = arguments
            .get("args")
            .and_then(Value::as_object)
            .ok_or_else(|| reject_fetch(RefusalCode::BadValue, "run args must be an object"))?;
        let dry_run = arguments
            .get("dryRun")
            .and_then(Value::as_bool)
            .ok_or_else(|| {
                reject_fetch(
                    RefusalCode::BadValue,
                    "fetch requires dryRun: true to preview or dryRun: false to execute",
                )
            })?;
        if let Some(unknown) = args
            .keys()
            .find(|key| !["sourceSet", "extension"].contains(&key.as_str()))
        {
            return Err(reject_fetch(
                RefusalCode::BadValue,
                format!(
                    "fetch does not accept `{unknown}`; the closed args are sourceSet and extension"
                ),
            ));
        }
        let source_set = match args.get("sourceSet") {
            None => None,
            Some(Value::String(value)) if valid_source_set_name_spelling(value) => {
                Some(value.clone())
            }
            Some(_) => {
                return Err(reject_fetch(
                    RefusalCode::BadValue,
                    exchange_source_set_name_guidance(FETCH),
                ))
            }
        };
        let extension = match args.get("extension") {
            None => None,
            Some(Value::String(value)) if valid_1c_identifier(value) => Some(value.clone()),
            Some(_) => {
                return Err(reject_fetch(
                    RefusalCode::BadValue,
                    "fetch extension must be a non-empty 1C identifier",
                ))
            }
        };
        let context = discover_context(request).map_err(retag)?;
        Ok(Self {
            arguments: ExportArguments {
                mode: ExportMode::Full,
                source_set,
                extension,
            },
            dry_run,
            context,
            reexport: None,
            fetch: true,
            drop: None,
            accept: None,
            git_before_pull: None,
            call: request.arguments().clone(),
        })
    }
}

impl PreparedSourceExport {
    /// `fetch.drop {snapshotId}`: один снимок по идентификатору из ответа
    /// `fetch`. Раннер не нужен.
    pub(super) fn parse_fetch_drop(request: &InvocationRequest) -> Result<Self, DomainResult> {
        Self::parse_snapshot_action(request, FETCH_DROP)
    }

    pub(super) fn parse_fetch_accept(request: &InvocationRequest) -> Result<Self, DomainResult> {
        Self::parse_snapshot_action(request, FETCH_ACCEPT)
    }

    fn parse_snapshot_action(
        request: &InvocationRequest,
        operation: &'static str,
    ) -> Result<Self, DomainResult> {
        let reject = |message: String| reject_at(operation, RefusalCode::BadValue, message);
        let arguments = request.arguments();
        let args = arguments
            .get("args")
            .and_then(Value::as_object)
            .ok_or_else(|| reject("run args must be an object".into()))?;
        let dry_run = arguments
            .get("dryRun")
            .and_then(Value::as_bool)
            .ok_or_else(|| {
                reject(format!(
                    "{operation} requires dryRun: true to preview or dryRun: false to execute"
                ))
            })?;
        if args.keys().any(|key| key != "snapshotId") {
            return Err(reject(format!(
                "{operation} accepts only snapshotId, the identifier from the answer of fetch"
            )));
        }
        let id = args
            .get("snapshotId")
            .and_then(Value::as_str)
            .filter(|id| valid_snapshot_id(id))
            .ok_or_else(|| {
                reject(format!("{operation} snapshotId must be the 32 lowercase hexadecimal digits that fetch returned"))
            })?
            .to_string();
        let context = discover_context(request).map_err(|mut refusal| {
            refusal.at = Some(operation.to_string());
            refusal
        })?;
        Ok(Self {
            arguments: ExportArguments {
                mode: ExportMode::Full,
                source_set: None,
                extension: None,
            },
            dry_run,
            context,
            reexport: None,
            fetch: true,
            drop: (operation == FETCH_DROP).then(|| id.clone()),
            accept: (operation == FETCH_ACCEPT).then_some(id),
            git_before_pull: None,
            call: request.arguments().clone(),
        })
    }
}

/// Идентификатор снимка: 32 строчные шестнадцатеричные цифры. Другое имя не
/// может указать за пределы каталога снимков.
fn valid_snapshot_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Удаляет каталог одного снимка. Отсутствующий снимок уже удалён: ответ
/// называет это `removed: false`.
pub(super) fn drop_snapshot(
    prepared: &PreparedSourceExport,
    id: &str,
    cancellation: CancellationToken,
) -> DomainResult {
    let Ok(root) = normalize_path_identity(&prepared.context.workspace_root) else {
        return reject_at(
            FETCH_DROP,
            RefusalCode::InvalidState,
            "fetch.drop could not resolve the workspace root",
        );
    };
    let path = root
        .join(SNAPSHOT_ROOT.iter().collect::<PathBuf>())
        .join(id);
    let snapshot = relative(&path, &root);
    let storage = match open_storage(&root, false, FETCH_DROP) {
        Ok(storage) => storage,
        Err(result) => return result,
    };
    let _lock = match (&storage, prepared.dry_run) {
        (Some(storage), false) => match storage.lock(&cancellation) {
            Ok(lock) => Some(lock),
            Err(error) => return lock_refusal(FETCH_DROP, error),
        },
        _ => None,
    };
    let owned = match storage
        .as_ref()
        .map(|storage| storage.drop_target(id))
        .transpose()
    {
        Ok(owned) => owned.flatten(),
        Err(error) => return storage_refusal(FETCH_DROP, error),
    };
    if let (Some(storage), Some(DropTarget::Ready(owned))) = (&storage, &owned) {
        match storage.retained_as_base(owned) {
            Ok(true) => {
                let mut result = DomainResult::success(
                    "fetch.drop retained the current accepted comparison base",
                );
                result.data = Some(json!({
                    "op": FETCH_DROP, "dryRun": prepared.dry_run, "snapshotId": id,
                    "snapshot": snapshot, "removed": false, "retainedAsBase": true,
                    "plan": {"snapshotId": id, "snapshot": snapshot, "exists": true},
                }));
                return result;
            }
            Ok(false) => {}
            Err(error) => return storage_refusal(FETCH_DROP, error),
        }
    }
    let external = match storage
        .as_ref()
        .map(|storage| storage.external_record(id))
        .transpose()
    {
        Ok(record) => record.flatten(),
        Err(error) => return storage_refusal(FETCH_DROP, error),
    };
    if prepared.dry_run {
        let exists = matches!(&owned, Some(DropTarget::Ready(_)));
        let mut result = DomainResult::success(match &owned {
            Some(DropTarget::Ready(_)) => format!("fetch.drop plans to delete the snapshot {snapshot}"),
            Some(DropTarget::Preparing(_) | DropTarget::Retiring(_)) => format!(
                "fetch.drop found an unfinished snapshot record for {id}; execution will verify any remaining directory under the snapshot lock"
            ),
            None if external.is_some() => format!("fetch.drop will verify the remaining temporary export for {id}"),
            None => format!("fetch.drop finds no snapshot {snapshot}; there is nothing to delete"),
        });
        result.data = Some(json!({
            "op": FETCH_DROP,
            "dryRun": true,
            "plan": {"snapshotId": id, "snapshot": snapshot, "exists": exists},
        }));
        result.next.push(json!({
            "tool": "unica.run",
            "args": {"op": FETCH_DROP, "args": {"snapshotId": id}, "dryRun": false},
            "reason": "execute with the current arguments",
        }));
        return result;
    }
    let removed_external = match external
        .as_ref()
        .map(|record| external_stage::resume(&root, id, record))
        .transpose()
    {
        Ok(removed) => removed.unwrap_or(false),
        Err(error) => {
            let mut result = reject_at(
                FETCH_DROP,
                cleanup_refusal_code(&error),
                format!("fetch.drop could not remove the temporary export ({error})"),
            );
            result.warnings.push(snapshot_cleanup_warning(
                &root,
                id,
                "fetch.drop could not finish removing the temporary export",
                &error,
            ));
            return result;
        }
    };
    let (Some(storage), Some(owned)) = (storage, owned) else {
        let mut result = DomainResult::success(if removed_external {
            format!("fetch.drop deleted the remaining temporary export for {id}")
        } else {
            format!("fetch.drop found no snapshot {snapshot}; it is already deleted")
        });
        result.data = Some(json!({
            "op": FETCH_DROP, "dryRun": false, "snapshotId": id, "snapshot": snapshot, "removed": removed_external,
        }));
        return result;
    };
    let removal = match owned {
        DropTarget::Ready(snapshot) => storage.remove(&snapshot),
        DropTarget::Preparing(record) => storage.remove_preparing(id, &record),
        DropTarget::Retiring(record) => storage.remove_retiring(id, &record, None),
    };
    match removal {
        Ok(removed) => {
            let mut result = DomainResult::success(if removed {
                format!("fetch.drop deleted the snapshot {snapshot}")
            } else {
                format!("fetch.drop cleared the snapshot record for {id}; no snapshot directory remained")
            });
            result.data = Some(json!({
                "op": FETCH_DROP,
                "dryRun": false, "snapshotId": id, "snapshot": snapshot, "removed": removed,
            }));
            if removed {
                result
                    .changed
                    .push(json!({"path": snapshot, "kind": "deleted"}));
            }
            result
        }
        Err(error) => {
            let mut result = reject_at(
                FETCH_DROP,
                cleanup_refusal_code(&error),
                format!("fetch.drop could not finish deleting the snapshot {snapshot} ({error})"),
            );
            result.warnings.push(snapshot_cleanup_warning(
                &root,
                id,
                "fetch.drop could not clean up the snapshot",
                &error,
            ));
            result
        }
    }
}

pub(super) fn validate_snapshot_storage(root: &Path) -> Result<(), DomainResult> {
    let root = normalize_path_identity(root).map_err(|_| {
        reject_fetch(
            RefusalCode::InvalidState,
            "fetch could not resolve the workspace root",
        )
    })?;
    open_storage(&root, false, FETCH).map(|_| ())
}

fn open_storage(
    root: &Path,
    create: bool,
    operation: &str,
) -> Result<Option<SnapshotStorage>, DomainResult> {
    SnapshotStorage::open(root, create).map_err(|error| storage_refusal(operation, error))
}

fn storage_refusal(operation: &str, error: std::io::Error) -> DomainResult {
    reject_at(
        operation,
        RefusalCode::InvalidState,
        format!("{operation} could not access its snapshot directory: {error}"),
    )
}

fn lock_refusal(operation: &str, error: RunnerLockFailure) -> DomainResult {
    match error {
        RunnerLockFailure::Cancelled => reject_at(
            operation,
            RefusalCode::Cancelled,
            format!("{operation} cancelled while waiting for the snapshot directory"),
        ),
        RunnerLockFailure::InvalidState(message) => {
            reject_at(operation, RefusalCode::InvalidState, message)
        }
    }
}

pub(super) fn execute(
    prepared: &PreparedSourceExport,
    cancellation: CancellationToken,
) -> DomainResult {
    let Some(tool) =
        super::super::v13_run_dictionary::installed_snapshot_runner(&prepared.context.cwd)
    else {
        return reject_at(
            prepared.operation(),
            RefusalCode::UnsupportedOperation,
            "snapshot operations require the compatible bundled v8-runner",
        );
    };
    super::super::runner::with_runner_receipt(
        &prepared.context.workspace_root,
        &tool.program,
        |runner| execute_with_tool(prepared, runner, cancellation, &tool),
    )
}

fn execute_with_tool(
    prepared: &PreparedSourceExport,
    runner: &dyn ProcessRunner,
    cancellation: CancellationToken,
    tool: &BundledTool,
) -> DomainResult {
    let root = &prepared.context.workspace_root;
    let capabilities =
        match merge::capabilities(root, prepared.operation(), runner, &cancellation, tool) {
            Ok(capabilities) => capabilities,
            Err(result) => return result,
        };
    if let Some(id) = &prepared.accept {
        if !capabilities.prepare_merge {
            return reject_at(
                FETCH_ACCEPT,
                RefusalCode::UnsupportedOperation,
                "the bundled v8-runner cannot attest a merge baseline for this infobase",
            );
        }
        return merge::execute_with_tool(prepared, id, runner, &cancellation, tool);
    }
    if cancellation.is_cancelled() {
        return reject_fetch(RefusalCode::Cancelled, "fetch cancelled before preparation");
    }
    let inputs = match capture_inputs(prepared) {
        Ok(value) => value,
        Err(result) => return retag(result),
    };
    let Ok(root) = normalize_path_identity(&prepared.context.workspace_root) else {
        return reject_fetch(
            RefusalCode::InvalidState,
            "fetch could not resolve the workspace root",
        );
    };
    let Some((source_set, directory)) = selected_source_set(&root, &prepared.arguments) else {
        return reject_fetch(
            RefusalCode::InvalidState,
            format!("{CONFIG_NAME} declares no directory of the selected source set"),
        );
    };
    let directory = match WorkspacePathPolicy::new(&prepared.context).resolve_write(directory) {
        Ok(directory) => directory,
        Err(_) => {
            return reject_fetch(
                RefusalCode::InvalidState,
                "fetch requires a source set inside the workspace",
            )
        }
    };
    if prepared.dry_run || capabilities.confirm_cluster_target {
        let mut request = prepared.clone();
        request.arguments.source_set = Some(source_set.clone());
        let plan = preview(
            prepared,
            &request,
            &inputs,
            &root,
            runner,
            &cancellation,
            tool,
            &directory,
        );
        if prepared.dry_run || !plan.ok {
            return plan;
        }
    }
    let runner_paths = match input_paths::RunnerPaths::read(&root) {
        Ok(paths) => paths,
        Err(error) => return reject_fetch(RefusalCode::InvalidState, error),
    };
    let mut excludes = runner_paths.fingerprint_excludes(&root, &directory);
    let storage = match open_storage(&root, true, FETCH) {
        Ok(Some(storage)) => storage,
        Ok(None) => {
            return reject_fetch(
                RefusalCode::InvalidState,
                "fetch found no snapshot directory",
            )
        }
        Err(result) => return result,
    };
    let _lock = match storage.lock(&cancellation) {
        Ok(lock) => lock,
        Err(error) => return lock_refusal(FETCH, error),
    };
    // Если набор невозможно прочитать, прежние снимки не удаляются.
    // Отпечаток снимается до выгрузки: правка набора во время неё — уже расхождение.
    let fingerprint = match source_fingerprint(&root, &directory, &mut excludes, &cancellation) {
        Ok(fingerprint) => fingerprint,
        Err(result) => return result,
    };
    let mut warnings = match prune_snapshots(&root, &storage, SNAPSHOTS_KEPT - 1, |snapshot| {
        storage.remove(snapshot)
    }) {
        Ok(warnings) => warnings,
        Err(result) => return result,
    };
    let id = uuid::Uuid::new_v4().simple().to_string();
    let stage = match storage.create_stage(&id) {
        Ok(stage) => stage,
        Err(error) => {
            let mut result = storage_refusal(FETCH, error);
            result.warnings.append(&mut warnings);
            return result;
        }
    };
    let preparing = match storage.prepare(&id, &stage) {
        Ok(preparing) => preparing,
        Err(error) => {
            let result = storage_refusal(
                FETCH,
                std::io::Error::other(format!(
                    "could not confirm the cleanup record before starting the runner: {error}"
                )),
            );
            return finish_failed_fetch(result, &storage, &id, &stage, None, warnings, &root);
        }
    };
    let export = |provider_stage: &StateDirectory| {
        exchange(
            prepared,
            &root,
            &source_set,
            &directory,
            provider_stage,
            runner,
            &cancellation,
            tool,
            capabilities,
        )
    };
    let result = if runner_paths.provider_stage_overlaps(stage.path(), &directory) {
        external_stage::export(
            &root,
            &id,
            &storage,
            &runner_paths,
            &stage,
            &cancellation,
            export,
        )
    } else {
        export(&stage)
    };
    let (envelope, receipt) = match result {
        Ok(envelope) => envelope,
        Err(result) => {
            return finish_failed_fetch(result, &storage, &id, &stage, None, warnings, &root);
        }
    };
    if !capture_inputs(prepared).is_ok_and(|current| current == inputs) {
        let failure = reject_fetch(
            RefusalCode::ConcurrentChange,
            "the project recipe changed during the snapshot export; fetch again",
        );
        return finish_failed_fetch(failure, &storage, &id, &stage, None, warnings, &root);
    }
    let metadata = if let Some(runner) = receipt {
        let metadata = storage
            .readable_stage(&id, &stage)
            .and_then(|reader| integrity::scan(&reader, &cancellation))
            .and_then(|(fingerprint, proof)| {
                let snapshot = merge::MergeSnapshot {
                    stage_identity: stage.identity().stable_bytes(),
                    fingerprint,
                    binding: merge::Binding::new(
                        prepared,
                        &inputs,
                        &source_set,
                        relative(&directory, &root),
                    ),
                    runner,
                };
                storage.remember_merge(&id, &stage, &snapshot)?;
                Ok((snapshot, proof))
            });
        match metadata {
            Ok(metadata) => Some(metadata),
            Err(error) => {
                let result = if cancellation.is_cancelled() {
                    reject_fetch(
                        RefusalCode::Cancelled,
                        "fetch was cancelled while verifying the snapshot",
                    )
                } else {
                    storage_refusal(FETCH, error)
                };
                return finish_failed_fetch(result, &storage, &id, &stage, None, warnings, &root);
            }
        }
    } else {
        None
    };
    let base = metadata
        .as_ref()
        .and_then(|(snapshot, _)| merge::comparison_base(&storage, snapshot, &root, &cancellation));
    let Some(remembered) =
        cancellation.publish_snapshot_with_gate(|| storage.remember(&id, &stage, &preparing))
    else {
        drop(metadata);
        let result = reject_fetch(
            RefusalCode::Cancelled,
            "fetch was cancelled before snapshot publication",
        );
        return finish_failed_fetch(result, &storage, &id, &stage, None, warnings, &root);
    };
    match remembered {
        Ok(()) => {}
        Err(RememberFailure::Rejected(error, owner)) => {
            drop(metadata);
            let result = storage_refusal(FETCH, error);
            return finish_failed_fetch(
                result,
                &storage,
                &id,
                &stage,
                owner.as_ref(),
                warnings,
                &root,
            );
        }
        Err(RememberFailure::Uncertain(error)) => {
            let mut result = reject_fetch(
                cleanup_refusal_code(&error),
                format!("fetch could not confirm the registration of its snapshot ({error})"),
            );
            result.warnings.append(&mut warnings);
            result.warnings.push(snapshot_cleanup_warning(
                &root,
                &id,
                "fetch kept the snapshot because ownership could not be confirmed",
                &error,
            ));
            return result;
        }
    }
    let metadata = metadata.map(|(snapshot, proof)| {
        if let (Some(proof), Ok(Some(owned))) = (proof, storage.owned_snapshot(&id)) {
            integrity::remember(&owned, &snapshot, proof);
        }
        snapshot
    });
    let snapshot = relative(stage.path(), &root);
    let mut result = DomainResult::success(format!(
        "fetch exported source set `{source_set}` of the infobase into {snapshot}; the sources, the runner's memory and the infobase are unchanged"
    ));
    let mut data = json!({
        "op": FETCH,
        "dryRun": false,
        "snapshotId": id,
        "snapshot": snapshot,
        "sourceSet": source_set,
        "extension": prepared.arguments.extension,
        "target": relative(&directory, &root),
        "performedMode": ExportMode::Full.public_name(),
        "sourceFingerprint": fingerprint,
        "generation": metadata.as_ref().map(|snapshot| &snapshot.runner.generation),
    });
    if !excludes.is_empty() {
        data["sourceFingerprintExcludes"] = json!(excludes
            .iter()
            .map(|path| path_text(path))
            .collect::<Vec<_>>());
    }
    if let Some(base) = base {
        data["baseSnapshot"] = json!(base);
    }
    if metadata.is_none() {
        data["generationReason"] =
            json!("v8-runner did not confirm the infobase generation of the snapshot");
    }
    result.data = Some(data);
    result
        .changed
        .push(json!({"path": snapshot, "kind": "created"}));
    note_runner_warnings(&mut result, &envelope);
    result.warnings.append(&mut warnings);
    result
}

fn finish_failed_fetch(
    mut result: DomainResult,
    storage: &SnapshotStorage,
    id: &str,
    stage: &StateDirectory,
    owner: Option<&StateFile>,
    mut warnings: Vec<Value>,
    root: &Path,
) -> DomainResult {
    result.warnings.append(&mut warnings);
    if let Err(error) = storage.remove_stage(id, stage, owner) {
        if cleanup_refusal_code(&error) == RefusalCode::RollbackIncomplete {
            let summary = format!("{} ({error})", result.summary);
            let mut uncertain = reject_fetch(cleanup_refusal_code(&error), summary);
            uncertain.diagnostics.append(&mut result.diagnostics);
            result.diagnostics = uncertain.diagnostics;
            result.summary = uncertain.summary;
        }
        result.warnings.push(snapshot_cleanup_warning(
            root,
            id,
            "fetch could not remove its unfinished snapshot",
            &error,
        ));
    }
    result
}

/// Превью: план полной выгрузки у раннера (`pull --force --dry-run`), без
/// каталога снимка и без записи.
#[allow(clippy::too_many_arguments)]
fn preview(
    prepared: &PreparedSourceExport,
    request: &PreparedSourceExport,
    inputs: &StableInputs,
    root: &Path,
    runner: &dyn ProcessRunner,
    cancellation: &CancellationToken,
    tool: &BundledTool,
    directory: &Path,
) -> DomainResult {
    let envelope = match invoke_runner(
        request,
        tool,
        runner,
        cancellation,
        true,
        &merge::SNAPSHOT_FLAGS,
    ) {
        Ok(envelope) => envelope,
        Err(result) => return retag(result),
    };
    let plan = match validate_envelope(request, inputs, root, &envelope, false) {
        Ok(plan) => plan,
        Err(result) => return retag(result),
    };
    if !same_path(&plan.target_absolute, directory) {
        return invalid("the runner preview named a different snapshot target");
    }
    let snapshots = path_text(&SNAPSHOT_ROOT.iter().collect::<PathBuf>());
    let mut result = DomainResult::success(format!(
        "fetch plans a full export of source set `{}` into a new snapshot under {snapshots}",
        plan.source_set
    ));
    result.data = Some(json!({
        "op": FETCH,
        "dryRun": true,
        "plan": {
            "sourceSet": plan.source_set,
            "extension": prepared.arguments.extension,
            "target": path_text(&plan.target),
            "snapshots": snapshots,
            "replacesLocalSources": false,
        },
        "providerDispatched": false,
        "requiresPlatform": true,
    }));
    result.next.push(json!({
        "tool": "unica.run",
        "args": {"op": FETCH, "args": fetch_arguments(prepared), "dryRun": false},
        "reason": "execute with the current arguments",
    }));
    note_runner_warnings(&mut result, &envelope);
    result
}

/// Обмен кадрами с раннером: исполнитель согласуется, готовое дерево
/// отклоняется, итог должен подтвердить, что ничего не опубликовано и память
/// не тронута. Успех — конверт итогового кадра.
#[allow(clippy::too_many_arguments)]
fn exchange(
    prepared: &PreparedSourceExport,
    root: &Path,
    source_set: &str,
    directory: &Path,
    stage: &StateDirectory,
    runner: &dyn ProcessRunner,
    cancellation: &CancellationToken,
    tool: &BundledTool,
    capabilities: merge::Capabilities,
) -> Result<(Value, Option<merge::RunnerBaseline>), DomainResult> {
    stage
        .validate_named_identity()
        .map_err(|error| storage_refusal(FETCH, error))?;
    let mut args = vec![
        "--config".to_string(),
        root.join(CONFIG_NAME).display().to_string(),
        "--infobase".to_string(),
        "origin".to_string(),
        RUNNER_COMMAND.to_string(),
        source_set.to_string(),
        "--force".to_string(),
        "--publication-stdio".to_string(),
        stage.path().display().to_string(),
    ];
    if let Some(extension) = &prepared.arguments.extension {
        args.extend(["--extension".to_string(), extension.clone()]);
    }
    args.extend(capabilities.stage_flags());
    let command = ProcessCommand {
        program: tool.program.clone(),
        args,
        cwd: root.to_path_buf(),
        env: Vec::new(),
        env_remove: Vec::new(),
        capture_limits: Some((RUNNER_OUTPUT_LIMIT, RUNNER_OUTPUT_LIMIT)),
        timeout: None,
        cancellation: cancellation.clone(),
    };
    let mut phase = Phase::Selected;
    let mut nonce: Option<String> = None;
    let mut problem: Option<DomainResult> = None;
    let mut terminal: Option<(Publication, Memory, Value)> = None;
    let mut ready = false;
    let mut receipt = None;
    let output = runner.run_controlled_streaming_staged(
        &command,
        RUNNER_OUTPUT_LIMIT,
        &mut |_, bytes| {
            let Ok(frame) = serde_json::from_slice::<Frame>(bytes) else {
                problem = Some(invalid("v8-runner returned an invalid publication frame"));
                return ProcessLineReply::Stop;
            };
            let (version, frame_nonce) = frame.identity();
            if version != PROTOCOL_VERSION
                || uuid::Uuid::parse_str(frame_nonce).is_err()
                || nonce.as_deref().is_some_and(|expected| expected != frame_nonce)
            {
                problem = Some(invalid(
                    "v8-runner publication version or nonce does not match",
                ));
                return ProcessLineReply::Stop;
            }
            let nonce = nonce.get_or_insert_with(|| frame_nonce.to_owned()).clone();
            match frame {
                Frame::Selected { .. } if phase == Phase::Selected => {
                    if cancellation.is_cancelled() {
                        problem = Some(reject_fetch(
                            RefusalCode::Cancelled,
                            "fetch cancelled before the export started",
                        ));
                        phase = Phase::Terminal;
                        return reply(&nonce, "selected", "reject");
                    }
                    phase = Phase::Ready;
                    reply(&nonce, "selected", "continue")
                }
                Frame::Ready {
                    command,
                    requested_mode,
                    mode,
                    extension,
                    source_set: reported_set,
                    target_path,
                    stage_path,
                    merge_baseline,
                    ..
                } if phase == Phase::Ready => {
                    phase = Phase::Terminal;
                    ready = true;
                    if command != RUNNER_COMMAND
                        || requested_mode != "FULL"
                        || mode != "FULL"
                        || extension != prepared.arguments.extension
                        || reported_set != source_set
                        || !same_path(&target_path, directory)
                        || !same_path(&stage_path, stage.path())
                        || merge_baseline.as_ref().is_some_and(|baseline| !capabilities.prepare_merge || !baseline.is_valid())
                    {
                        problem = Some(invalid(
                            "v8-runner prepared a different operation, mode, extension, source set, target or stage",
                        ));
                    }
                    receipt = merge_baseline.map(|baseline| *baseline);
                    // Публикации нет ни в каком случае: снимок — сама стадия.
                    reply(&nonce, "ready", "rejected")
                }
                Frame::Terminal {
                    publication,
                    memory,
                    result,
                    ..
                } if phase != Phase::Done => {
                    terminal = Some((publication, memory, result));
                    phase = Phase::Done;
                    ProcessLineReply::Continue
                }
                _ => {
                    problem.get_or_insert_with(|| {
                        invalid("v8-runner publication frame is out of order")
                    });
                    ProcessLineReply::Stop
                }
            }
        },
    );
    if let Some(problem) = problem {
        return Err(problem);
    }
    let output = match output {
        Ok(output) => output,
        Err(error) => {
            return Err(retag(runner_start_rejection(
                Some(FETCH.into()),
                &error,
                &tool.program,
            )))
        }
    };
    if output.cancelled {
        return Err(reject_fetch(RefusalCode::Cancelled, "fetch was cancelled"));
    }
    if output.timed_out {
        return Err(reject_fetch(
            RefusalCode::DeadlineExceeded,
            "fetch timed out",
        ));
    }
    if output
        .line_error
        .as_ref()
        .is_some_and(|(_, reason)| reason == STREAM_LINE_TOO_LONG_ERROR)
    {
        return Err(invalid(&format!(
            "v8-runner sent a publication frame longer than the {RUNNER_OUTPUT_LIMIT}-byte line limit"
        )));
    }
    if output.line_error.is_some() || output.stopped_by_consumer {
        return Err(invalid(
            "v8-runner returned an unreadable publication stream",
        ));
    }
    let Some((publication, memory, envelope)) = terminal else {
        return Err(invalid("v8-runner ended without a publication outcome"));
    };
    if publication != Publication::NotPublished || memory != Memory::Unchanged {
        return Err(invalid(
            "v8-runner did not confirm that the sources and its memory stayed unchanged",
        ));
    }
    if envelope["command"] != RUNNER_COMMAND {
        return Err(invalid(
            "v8-runner returned a result for a different operation",
        ));
    }
    if !ready {
        // До `ready` раннер отказал сам: его отказ — ответ.
        let code = envelope["error"]["code"]
            .as_str()
            .unwrap_or("provider_failed");
        let message = envelope["error"]["message"]
            .as_str()
            .map(redactor)
            .unwrap_or_else(|| "v8-runner failed without a typed message".to_string());
        return Err(runner_envelope_refusal(
            runner_rejection(
                Some(FETCH.to_string()),
                code,
                envelope["error"]["layer"].as_str(),
                message,
            ),
            &envelope,
        ));
    }
    stage
        .validate_named_identity()
        .map_err(|error| storage_refusal(FETCH, error))?;
    remove_legacy_dump_info(stage)?;
    let mut entries =
        DirectoryCursor::open(stage).map_err(|error| storage_refusal(FETCH, error))?;
    if entries
        .next_name()
        .map_err(|error| storage_refusal(FETCH, error))?
        .is_none()
    {
        return Err(invalid("v8-runner prepared an empty fetch snapshot"));
    }
    Ok((envelope, receipt))
}

/// Раннер может перенести старую опись из исходников в стадию.
fn remove_legacy_dump_info(stage: &StateDirectory) -> Result<(), DomainResult> {
    let remove = stage
        .retain_regular_child(OsStr::new("ConfigDumpInfo.xml"))
        .and_then(|file| file.remove_named_identity_relative());
    match remove {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(invalid(&format!(
            "fetch could not remove ConfigDumpInfo.xml from its snapshot: {error}"
        ))),
    }
}

/// Отпечаток набора: sha256 строк «путь от каталога набора через `/`, NUL,
/// sha256 содержимого в шестнадцатеричной записи, перевод строки», по
/// возрастанию байтов пути. Учитываются обычные файлы; символические ссылки,
/// каталоги `.git` и каталог `.build` рабочего пространства — нет.
/// Отсутствующий каталог набора — пустой набор.
pub(super) fn source_fingerprint(
    root: &Path,
    directory: &Path,
    excludes: &mut Vec<PathBuf>,
    cancellation: &CancellationToken,
) -> Result<String, DomainResult> {
    let excluded = excludes
        .iter()
        .map(|relative| directory.join(relative))
        .collect::<Vec<_>>();
    let mut files = Vec::new();
    let mut pending = vec![directory.to_path_buf()];
    while let Some(current) = pending.pop() {
        if cancellation.is_cancelled() {
            return Err(reject_fetch(
                RefusalCode::Cancelled,
                "fetch cancelled while reading the source set",
            ));
        }
        let entries = match std::fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && current == directory => {
                break
            }
            Err(error) => return Err(unreadable(&current, root, &error)),
        };
        for entry in entries {
            let entry = entry.map_err(|error| unreadable(&current, root, &error))?;
            let path = entry.path();
            if excluded
                .iter()
                .any(|item| unica_workspace::paths::same_host_path(item, &path))
            {
                continue;
            }
            let metadata = entry
                .metadata()
                .map_err(|error| unreadable(&path, root, &error))?;
            if metadata_is_link_or_reparse_point(&metadata) {
                continue;
            }
            if metadata.is_dir() {
                let name = entry.file_name();
                match fingerprint_metadata_directory(root, &current, &name)
                    .map_err(|error| unreadable(&path, root, &error))?
                {
                    Some(GENERATED_DIR_NAME) if name != GENERATED_DIR_NAME => {
                        // Clients can skip the generated directory using its on-disk spelling.
                        excludes.push(PathBuf::from(name));
                        excludes.sort();
                    }
                    Some(_) => {}
                    None => pending.push(path),
                }
            } else if metadata.is_file() {
                files.push(path);
            }
        }
    }
    let mut lines = files
        .into_iter()
        .map(|path| {
            let relative = path
                .strip_prefix(directory)
                .map(path_text)
                .unwrap_or_else(|_| path_text(&path));
            (relative, path)
        })
        .collect::<Vec<_>>();
    lines.sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
    let mut digest = Sha256::new();
    for (relative, path) in lines {
        let hash = file_hash(&path).map_err(|error| unreadable(&path, root, &error))?;
        digest.update(relative.as_bytes());
        digest.update([0]);
        digest.update(hash.as_bytes());
        digest.update(b"\n");
    }
    Ok(format!("sha256:{:x}", digest.finalize()))
}

fn fingerprint_metadata_directory(
    root: &Path,
    parent: &Path,
    name: &OsStr,
) -> std::io::Result<Option<&'static str>> {
    let bytes = name.as_encoded_bytes();
    let reserved = if bytes.eq_ignore_ascii_case(b".git") {
        ".git"
    } else if parent == root && bytes.eq_ignore_ascii_case(GENERATED_DIR_NAME.as_bytes()) {
        GENERATED_DIR_NAME
    } else {
        return Ok(None);
    };
    if name == reserved {
        return Ok(Some(reserved));
    }
    let Some(expected) = host_directory_child_identity(parent, OsStr::new(reserved))? else {
        return Ok(None);
    };
    Ok((host_directory_child_identity(parent, name)? == Some(expected)).then_some(reserved))
}

/// Хеш одного файла в отпечатке набора: шестнадцатеричный sha256 его байтов.
fn file_hash(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut content = Sha256::new();
    std::io::copy(&mut file, &mut content)?;
    Ok(format!("{:x}", content.finalize()))
}

/// Удаляет самые старые снимки, оставляя `keep` самых новых.
fn prune_snapshots(
    root: &Path,
    storage: &SnapshotStorage,
    keep: usize,
    remove: impl Fn(&storage::OwnedSnapshot) -> Result<bool, CleanupFailure>,
) -> Result<Vec<Value>, DomainResult> {
    let mut existing: Vec<_> = storage
        .prunable_snapshots()
        .map_err(|error| storage_refusal(FETCH, error))?
        .into_iter()
        .map(|snapshot| (snapshot.modified(), snapshot))
        .collect();
    existing.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| left.1.id.cmp(&right.1.id))
    });
    let warnings: Vec<_> = existing
        .into_iter()
        .skip(keep)
        .filter_map(|(_, snapshot)| {
            remove(&snapshot).err().map(|error| {
                snapshot_cleanup_warning(
                    root,
                    &snapshot.id,
                    "fetch could not remove the older snapshot",
                    &error,
                )
            })
        })
        .collect();
    if !warnings.is_empty() {
        // Retirement can fail before revoking the old ready record. If it
        // succeeded, a residual tree remains removable by fetch.drop and no
        // longer occupies a ready slot.
        let refusal = match storage.prunable_snapshots() {
            Ok(ready) if ready.len() <= keep => None,
            Ok(_) => Some(reject_fetch(RefusalCode::InvalidState,
                "fetch could not retire an older ready snapshot; close the preview and retry fetch.drop")),
            Err(error) => Some(storage_refusal(FETCH,error)),
        };
        if let Some(mut refusal) = refusal {
            refusal.warnings.extend(warnings);
            return Err(refusal);
        }
    }
    Ok(warnings)
}

fn cleanup_refusal_code(error: &CleanupFailure) -> RefusalCode {
    match error {
        CleanupFailure::Tree(error) if error.preserved_path().is_some() => {
            RefusalCode::InvalidState
        }
        _ => RefusalCode::RollbackIncomplete,
    }
}

fn snapshot_cleanup_warning(root: &Path, id: &str, context: &str, error: &CleanupFailure) -> Value {
    if let Some(path) = error.preserved_path() {
        let path = relative(path, root);
        json!({
            "code": SNAPSHOT_KEPT_WARNING,
            "message": format!("{context} at {path} ({error})"),
            "snapshotId": id,
            "path": path,
        })
    } else {
        json!({
            "code": SNAPSHOT_KEPT_WARNING,
            "message": format!("{context} ({error}); the remaining directory could not be located"),
            "snapshotId": id,
        })
    }
}

fn fetch_arguments(prepared: &PreparedSourceExport) -> Value {
    let mut args = Map::new();
    if let Some(source_set) = &prepared.arguments.source_set {
        args.insert("sourceSet".to_string(), Value::String(source_set.clone()));
    }
    if let Some(extension) = &prepared.arguments.extension {
        args.insert("extension".to_string(), Value::String(extension.clone()));
    }
    Value::Object(args)
}

fn reply(nonce: &str, phase: &str, decision: &str) -> ProcessLineReply {
    let mut bytes = serde_json::to_vec(
        &json!({"version": PROTOCOL_VERSION, "nonce": nonce, "phase": phase, "decision": decision}),
    )
    .expect("a closed publication reply is serializable");
    bytes.push(b'\n');
    ProcessLineReply::Reply(bytes)
}

/// Раннер называет каталог своим написанием: на Windows это расширенная форма
/// `\\?\E:\…`. Сравнивается то, что путь значит, а не его запись.
fn same_path(reported: &Path, expected: &Path) -> bool {
    matches!(
        (normalize_path_identity(reported), normalize_path_identity(expected)),
        (Ok(reported), Ok(expected)) if reported == expected
    )
}

fn relative(path: &Path, root: &Path) -> String {
    let relative = unica_workspace::paths::host_path_relative_to(path, root);
    let path = relative.as_deref().unwrap_or(path);
    if path.as_os_str().is_empty() {
        ".".to_string()
    } else {
        path_text(path)
    }
}

fn unreadable(path: &Path, root: &Path, error: &std::io::Error) -> DomainResult {
    reject_fetch(
        RefusalCode::InvalidState,
        format!(
            "fetch could not read {} of the source set: {error}",
            relative(path, root)
        ),
    )
}

fn invalid(message: &str) -> DomainResult {
    reject_fetch(RefusalCode::InvalidResult, message)
}

fn reject_fetch(code: RefusalCode, message: impl Into<String>) -> DomainResult {
    reject_at(FETCH, code, message)
}

/// Отказ общего помощника `pull` относится к `fetch`.
fn retag(mut result: DomainResult) -> DomainResult {
    if result.at.as_deref() == Some(OPERATION) {
        result.at = Some(FETCH.to_string());
    }
    result
}

#[cfg(test)]
#[path = "fetch_tests.rs"]
mod tests;
