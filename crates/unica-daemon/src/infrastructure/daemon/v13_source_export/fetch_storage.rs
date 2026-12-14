//! Закрытые записи связывают незавершённый или готовый снимок с его каталогом.
use super::merge::{Binding, MergeSnapshot};
use super::{valid_snapshot_id, SNAPSHOT_ROOT};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use unica_work_control::cancellation::CancellationToken;
use unica_workspace::runner_lock::RunnerLockFailure;
use unica_workspace::state_fs::{
    is_file_lock_contended, open_state_ownership_lock, RetainedPublicationObservation,
    StateDirectory, StateFile, StateHandle, StateTreeRemovalError,
};

type SnapshotIdentity = [u8; 16];
const IDENTITY_LEN: usize = std::mem::size_of::<SnapshotIdentity>();
// resource-limit: run.fetch-merge-record-bytes
// class: format
// unit: bytes
// scope: record
// value: 8192
// resource: Размер JSON-записи привязки снимка к набору исходников и поколению ИБ.
// status: unproven
// origin: 733a467d4 (#3195)
// problem: Повреждённая запись на диске может оказаться больше ожидаемой. Для порога 8192 байта замеров нет.
// on-reach: При размере до 8192 байт включительно запись можно сохранить и прочитать. При превышении запись не публикуется, а уже лежащая на диске отклоняется при чтении.
// evidence: merge_record_accepts_the_byte_limit_and_refuses_one_more_on_write_and_read
const MERGE_RECORD_LIMIT: usize = 8 * 1024;

struct Retirement {
    stage: SnapshotIdentity,
    owner: Option<SnapshotIdentity>,
}

impl Retirement {
    fn bytes(&self) -> Vec<u8> {
        let mut bytes = self.stage.to_vec();
        if let Some(owner) = self.owner {
            bytes.extend(owner);
        }
        bytes
    }

    fn read(record: &StateFile) -> io::Result<Self> {
        record.validate_named_identity()?;
        let bytes = record.read_bounded(IDENTITY_LEN * 2)?;
        let (stage, rest) = bytes
            .split_at_checked(IDENTITY_LEN)
            .ok_or_else(ownership_changed)?;
        let stage = stage.try_into().expect("identity slice has checked length");
        let owner = if rest.is_empty() {
            None
        } else {
            Some(rest.try_into().map_err(|_| ownership_changed())?)
        };
        Ok(Self { stage, owner })
    }
}

pub(super) struct SnapshotStorage {
    directory: StateDirectory,
    records: Option<StateDirectory>,
}

pub(super) struct OwnedSnapshot {
    pub(super) id: String,
    directory: StateDirectory,
    ownership: StateFile,
}

pub(super) enum DropTarget {
    Ready(OwnedSnapshot),
    Preparing(StateFile),
    Retiring(StateFile),
}

#[derive(Debug)]
pub(super) enum RememberFailure {
    Rejected(io::Error, Option<StateFile>),
    Uncertain(CleanupFailure),
}

#[derive(Debug)]
pub(super) enum CleanupFailure {
    Tree(StateTreeRemovalError),
    Ownership(io::Error, Option<PathBuf>),
}

impl CleanupFailure {
    pub(super) fn ownership(error: io::Error, directory: Option<&StateDirectory>) -> Self {
        let path = directory
            .filter(|directory| directory.validate_named_identity().is_ok())
            .map(|directory| directory.path().to_path_buf());
        Self::Ownership(error, path)
    }

    pub(super) fn preserved_path(&self) -> Option<&Path> {
        match self {
            Self::Tree(error) => error.preserved_path(),
            Self::Ownership(_, path) => path.as_deref(),
        }
    }
}

impl std::fmt::Display for CleanupFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tree(error) => error.fmt(formatter),
            Self::Ownership(error, _) => error.fmt(formatter),
        }
    }
}

impl OwnedSnapshot {
    pub(super) fn owner(&self) -> &StateFile {
        &self.ownership
    }

    pub(super) fn directory(&self) -> &StateDirectory {
        &self.directory
    }

    pub(super) fn modified(&self) -> SystemTime {
        self.directory
            .open_retained_handle()
            .and_then(|handle| handle.metadata())
            .and_then(|metadata| metadata.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH)
    }
}

impl SnapshotStorage {
    /// Удерживает каждый компонент от уже выбранного корня. Ссылки и точки
    /// повторной обработки Windows отвергаются средствами StateDirectory.
    pub(super) fn open(root: &Path, create: bool) -> io::Result<Option<Self>> {
        let mut directory = StateDirectory::open(root)?;
        for name in SNAPSHOT_ROOT.map(OsStr::new) {
            directory = match directory.retain_directory_child(name) {
                Ok(child) => child,
                Err(error) if error.kind() == io::ErrorKind::NotFound && create => {
                    match directory.create_directory_child(name) {
                        Ok(created) => {
                            // На Windows дескриптор создания не даёт читать список имён.
                            let child = directory.retain_directory_child(name)?;
                            if child.identity() != created.identity() {
                                return Err(io::Error::other(
                                    "the new fetch directory changed before it could be opened",
                                ));
                            }
                            child
                        }
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                            directory.retain_directory_child(name)?
                        }
                        Err(error) => return Err(error),
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            };
        }
        let records = if create {
            Some(directory.retain_cleanup_area(true)?)
        } else {
            optional_child(directory.retain_cleanup_area(false))?
        };
        Ok(Some(Self { directory, records }))
    }

    /// Одновременно один fetch или fetch.drop одной рабочей копии. Другие
    /// операции, в том числе правку исходников, эта блокировка не удерживает.
    pub(super) fn lock(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<StateHandle, RunnerLockFailure> {
        let invalid = |error: io::Error| {
            RunnerLockFailure::InvalidState(format!(
                "could not lock the fetch snapshot directory: {error}"
            ))
        };
        let lock = self.open_lock().map_err(invalid)?;
        loop {
            if cancellation.is_cancelled() {
                return Err(RunnerLockFailure::Cancelled);
            }
            match lock.try_lock_exclusive() {
                Ok(()) => {
                    self.directory.validate_named_identity().map_err(invalid)?;
                    return Ok(lock);
                }
                Err(error) if is_file_lock_contended(&error) => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(invalid(error)),
            }
        }
    }

    pub(super) fn open_lock(&self) -> io::Result<StateHandle> {
        let parent = self.directory.open_retained_handle()?;
        open_state_ownership_lock(&parent, OsStr::new(".fetch-lock"))
    }

    pub(super) fn create_stage(&self, id: &str) -> io::Result<StateDirectory> {
        self.directory.create_directory_child(OsStr::new(id))
    }

    /// The Windows creation handle does not have FILE_LIST_DIRECTORY.
    pub(super) fn readable_stage(
        &self,
        id: &str,
        stage: &StateDirectory,
    ) -> io::Result<StateDirectory> {
        let reader = self.directory.retain_directory_child(OsStr::new(id))?;
        if reader.identity() != stage.identity() {
            return Err(ownership_changed());
        }
        Ok(reader)
    }

    /// Сохраняет право удалить незавершённую стадию до запуска раннера.
    pub(super) fn prepare(&self, id: &str, stage: &StateDirectory) -> io::Result<StateFile> {
        stage.validate_named_identity()?;
        let record = self.write_preparing(&preparing_name(id), &stage.identity().stable_bytes())?;
        stage.validate_named_identity()?;
        Ok(record)
    }

    fn write_preparing(&self, name: &str, bytes: &SnapshotIdentity) -> io::Result<StateFile> {
        let record = self
            .require_records()?
            .create_regular_child_atomically(
                OsStr::new(&marker_stage_name()),
                OsStr::new(name),
                bytes,
            )
            .map_err(|failure| failure.into_observation().0)?;
        self.confirm_record(name, &record, bytes)?;
        Ok(record)
    }

    /// Запись владения хранится в закрытом каталоге, отдельно от выгрузки.
    /// Каталог по имени UUID сам по себе не даёт право удаления.
    pub(super) fn remember(
        &self,
        id: &str,
        stage: &StateDirectory,
        preparing: &StateFile,
    ) -> Result<(), RememberFailure> {
        stage.validate_named_identity().map_err(|error| {
            RememberFailure::Uncertain(CleanupFailure::ownership(error, Some(stage)))
        })?;
        let pending = marker_stage_name();
        let owner = ownership_name(id);
        let records = self.require_records().map_err(|error| {
            RememberFailure::Uncertain(CleanupFailure::ownership(error, Some(stage)))
        })?;
        match records.create_regular_child_atomically(
            OsStr::new(&pending),
            OsStr::new(&owner),
            &stage.identity().stable_bytes(),
        ) {
            Ok(published) => {
                #[cfg(test)]
                AFTER_OWNER_PUBLICATION.with(|hook| {
                    if let Some(hook) = hook.take() {
                        hook();
                    }
                });
                let expected = stage.identity().stable_bytes();
                let preparation = preparing_name(id);
                let confirm_owner = || self.confirm_record(&owner, &published, &expected);
                let finish_preparing = || {
                    self.confirm_record(&preparation, preparing, &expected)?;
                    preparing.remove_named_identity()?;
                    #[cfg(test)]
                    AFTER_PREPARING_REMOVAL.with(|hook| {
                        if let Some(hook) = hook.take() {
                            hook();
                        }
                    });
                    Ok(())
                };
                let confirm_ready =
                    || confirm_owner().and_then(|()| stage.validate_named_identity());
                let Err(error) = confirm_ready()
                    .and_then(|()| finish_preparing())
                    .and_then(|()| confirm_ready())
                else {
                    return Ok(());
                };
                // Keep cleanup authority even if the last observation fails
                // after removing the original preparation record.
                let revoke = (|| {
                    match self.record(&preparation)? {
                        Some(current) => same_record(preparing, &current, &expected)?,
                        None => {
                            self.write_preparing(&preparation, &expected)?;
                        }
                    }
                    confirm_owner()?;
                    published.remove_named_identity()
                })();
                let error = revoke.err().unwrap_or(error);
                Err(RememberFailure::Uncertain(CleanupFailure::ownership(
                    error,
                    Some(stage),
                )))
            }
            Err(failure) => {
                let (error, observation) = failure.into_observation();
                let current = self.record(&owner);
                let expected: SnapshotIdentity = stage.identity().stable_bytes();
                match (observation, current) {
                    (RetainedPublicationObservation::NoArtifact, Ok(None)) => {
                        Err(RememberFailure::Rejected(error, None))
                    }
                    (RetainedPublicationObservation::Expected(retained), Ok(Some(current)))
                        if same_record(&retained, &current, &expected).is_ok() =>
                    {
                        Err(RememberFailure::Rejected(error, Some(current)))
                    }
                    _ => Err(RememberFailure::Uncertain(CleanupFailure::ownership(
                        error,
                        Some(stage),
                    ))),
                }
            }
        }
    }

    fn records(&self) -> io::Result<Option<StateDirectory>> {
        match &self.records {
            Some(records) => {
                records.validate_named_identity()?;
                Ok(Some(records.clone()))
            }
            // A concurrent fetch may have initialized storage before we
            // acquired this copy's lock.
            None => optional_child(self.directory.retain_cleanup_area(false)),
        }
    }

    fn require_records(&self) -> io::Result<StateDirectory> {
        self.records()?.ok_or_else(ownership_changed)
    }

    fn record(&self, name: &str) -> io::Result<Option<StateFile>> {
        match self.records()? {
            Some(records) => optional_child(records.retain_regular_child(OsStr::new(name))),
            None => Ok(None),
        }
    }

    pub(super) fn external_record(&self, id: &str) -> io::Result<Option<StateFile>> {
        self.record(&format!("{id}.external"))
    }

    pub(super) fn remember_external(&self, id: &str, bytes: &[u8]) -> io::Result<StateFile> {
        let record = self
            .require_records()?
            .create_regular_child_atomically(
                OsStr::new(&marker_stage_name()),
                OsStr::new(&format!("{id}.external")),
                bytes,
            )
            .map_err(|failure| failure.into_observation().0)?;
        record.validate_named_identity()?;
        if record.read_bounded(bytes.len())? != bytes {
            return Err(ownership_changed());
        }
        Ok(record)
    }

    fn confirm_record(
        &self,
        name: &str,
        expected: &StateFile,
        bytes: &SnapshotIdentity,
    ) -> io::Result<()> {
        let current = self.record(name)?.ok_or_else(ownership_changed)?;
        same_record(expected, &current, bytes)
    }

    pub(super) fn drop_target(&self, id: &str) -> io::Result<Option<DropTarget>> {
        if let Some(retiring) = self.record(&retirement_name(id))? {
            return Ok(Some(DropTarget::Retiring(retiring)));
        }
        if let Some(preparing) = self.record(&preparing_name(id))? {
            return Ok(Some(DropTarget::Preparing(preparing)));
        }
        self.owned_snapshot(id)
            .map(|target| target.map(DropTarget::Ready))
    }

    pub(super) fn owned_snapshot(&self, id: &str) -> io::Result<Option<OwnedSnapshot>> {
        let owner = ownership_name(id);
        let Some(ownership) = self.record(&owner)? else {
            return Ok(None);
        };
        if self.record(&retirement_name(id))?.is_some()
            || self.record(&preparing_name(id))?.is_some()
        {
            return Ok(None);
        }
        let Some(directory) =
            optional_child(self.directory.retain_directory_child(OsStr::new(id)))?
        else {
            return Ok(None);
        };
        let identity = directory.identity().stable_bytes();
        if ownership.read_bounded(identity.len())?.as_slice() != identity.as_slice() {
            return Ok(None);
        }
        Ok(Some(OwnedSnapshot {
            id: id.to_string(),
            directory,
            ownership,
        }))
    }

    pub(super) fn owned_snapshots(&self) -> io::Result<Vec<OwnedSnapshot>> {
        let mut snapshots = Vec::new();
        self.directory
            .visit_immediate_names(|name| -> io::Result<()> {
                if let Some(id) = name.to_str().filter(|name| valid_snapshot_id(name)) {
                    if let Some(snapshot) = self.owned_snapshot(id)? {
                        snapshots.push(snapshot);
                    }
                }
                Ok(())
            })?;
        Ok(snapshots)
    }

    pub(super) fn remember_merge(
        &self,
        id: &str,
        stage: &StateDirectory,
        snapshot: &MergeSnapshot,
    ) -> io::Result<()> {
        stage.validate_named_identity()?;
        let name = merge_name(id);
        let encoded = serde_json::to_vec(snapshot)?;
        if encoded.len() > MERGE_RECORD_LIMIT {
            return Err(io::Error::other(
                "fetch merge binding exceeds the record limit",
            ));
        }
        self.require_records()?
            .create_regular_child_atomically(
                OsStr::new(&marker_stage_name()),
                OsStr::new(&name),
                &encoded,
            )
            .map_err(|failure| failure.into_observation().0)?
            .validate_named_identity()?;
        stage.validate_named_identity()
    }

    pub(super) fn merge_snapshot(
        &self,
        owned: &OwnedSnapshot,
    ) -> io::Result<Option<MergeSnapshot>> {
        let Some(record) = self.record(&merge_name(&owned.id))? else {
            return Ok(None);
        };
        let snapshot = read_merge_record(&record)?;
        if owned.directory.identity().stable_bytes() != snapshot.stage_identity {
            return Err(ownership_changed());
        }
        owned.directory.validate_named_identity()?;
        Ok(Some(snapshot))
    }

    pub(super) fn mark_merge_base(
        &self,
        owned: &OwnedSnapshot,
        snapshot: &MergeSnapshot,
    ) -> io::Result<()> {
        owned.directory.validate_named_identity()?;
        self.require_records()?
            .replace_regular_child_atomically(
                OsStr::new(&marker_stage_name()),
                OsStr::new(&snapshot.binding.base_key()),
                owned.id.as_bytes(),
            )
            .map_err(|failure| failure.into_observation().0)?
            .validate_named_identity()
    }

    pub(super) fn merge_base(&self, binding: &Binding) -> io::Result<Option<OwnedSnapshot>> {
        let Some(id) = self.merge_base_id(binding)? else {
            return Ok(None);
        };
        self.owned_snapshot(&id)
    }

    fn merge_base_id(&self, binding: &Binding) -> io::Result<Option<String>> {
        let Some(record) = self.record(&binding.base_key())? else {
            return Ok(None);
        };
        record.validate_named_identity()?;
        let bytes = record.read_bounded(32)?;
        let id = String::from_utf8(bytes).map_err(|_| ownership_changed())?;
        if !valid_snapshot_id(&id) {
            return Err(ownership_changed());
        }
        Ok(Some(id))
    }

    pub(super) fn retained_as_base(&self, owned: &OwnedSnapshot) -> io::Result<bool> {
        let Some(snapshot) = self.merge_snapshot(owned)? else {
            return Ok(false);
        };
        Ok(self.merge_base_id(&snapshot.binding)?.as_deref() == Some(owned.id.as_str()))
    }

    pub(super) fn prunable_snapshots(&self) -> io::Result<Vec<OwnedSnapshot>> {
        let mut prunable = Vec::new();
        for snapshot in self.owned_snapshots()? {
            if !self.retained_as_base(&snapshot)? {
                prunable.push(snapshot);
            }
        }
        Ok(prunable)
    }

    pub(super) fn remove(&self, snapshot: &OwnedSnapshot) -> Result<bool, CleanupFailure> {
        self.remove_stage(&snapshot.id, &snapshot.directory, Some(&snapshot.ownership))
    }

    pub(super) fn remove_preparing(
        &self,
        id: &str,
        preparing: &StateFile,
    ) -> Result<bool, CleanupFailure> {
        let unknown = |error| CleanupFailure::ownership(error, None);
        let stage = read_record(preparing).map_err(unknown)?;
        // A stopped fetch may have written the owner just before promotion.
        let owner = self
            .record(&ownership_name(id))
            .map_err(unknown)?
            .map(|record| {
                if read_record(&record)? != stage {
                    return Err(ownership_changed());
                }
                Ok(record.identity().stable_bytes())
            })
            .transpose()
            .map_err(unknown)?;
        let retiring = self
            .begin_retirement(id, Retirement { stage, owner })
            .map_err(unknown)?;
        self.remove_retiring(id, &retiring, Some(preparing))
    }

    pub(super) fn remove_stage(
        &self,
        id: &str,
        stage: &StateDirectory,
        owner: Option<&StateFile>,
    ) -> Result<bool, CleanupFailure> {
        let failure = |error| CleanupFailure::ownership(error, Some(stage));
        stage.validate_named_identity().map_err(failure)?;
        let bytes: SnapshotIdentity = stage.identity().stable_bytes();
        let current = self.record(&ownership_name(id)).map_err(failure)?;
        match (owner, current.as_ref()) {
            (Some(expected), Some(current)) => {
                same_record(expected, current, &bytes).map_err(failure)?
            }
            (None, None) => {}
            _ => return Err(failure(ownership_changed())),
        }
        // The retiring record is the last record removed. It identifies the
        // same physical directory at its original name or in quarantine.
        let retirement = Retirement {
            stage: bytes,
            owner: owner.map(|owner| owner.identity().stable_bytes()),
        };
        let retiring = self.begin_retirement(id, retirement).map_err(failure)?;
        self.remove_retiring(id, &retiring, None)
    }

    fn begin_retirement(&self, id: &str, retirement: Retirement) -> io::Result<StateFile> {
        self.require_records()?
            .create_regular_child_atomically(
                OsStr::new(&marker_stage_name()),
                OsStr::new(&retirement_name(id)),
                &retirement.bytes(),
            )
            .map_err(|error| error.into_observation().0)
    }

    pub(super) fn remove_retiring(
        &self,
        id: &str,
        retiring: &StateFile,
        expected_preparing: Option<&StateFile>,
    ) -> Result<bool, CleanupFailure> {
        let unknown = |error| CleanupFailure::ownership(error, None);
        let expected = Retirement::read(retiring).map_err(unknown)?;
        super::integrity::forget(&self.directory.path().join(id));
        let name = OsStr::new(id);
        self.directory.validate_named_identity().map_err(unknown)?;
        let quarantined = self
            .require_records()
            .and_then(|records| optional_child(records.retain_directory_child(name)))
            .map_err(|error| {
                let public = self.directory.retain_directory_child(name).ok();
                let public = public
                    .as_ref()
                    .filter(|directory| directory.identity().stable_bytes() == expected.stage);
                CleanupFailure::ownership(error, public)
            })?;
        let stage = match quarantined {
            Some(directory) => Some((directory, true)),
            None => optional_child(self.directory.retain_directory_child(name))
                .map_err(unknown)?
                .map(|directory| (directory, false)),
        };
        let verified = stage.as_ref().and_then(|(directory, _)| {
            (directory.identity().stable_bytes() == expected.stage).then_some(directory)
        });
        let failure = |error| CleanupFailure::ownership(error, verified);
        if stage.is_some() && verified.is_none() {
            return Err(failure(ownership_changed()));
        }
        let preparing = self.record(&preparing_name(id)).map_err(failure)?;
        if let Some(admitted) = expected_preparing {
            let observed = preparing
                .as_ref()
                .ok_or_else(|| failure(ownership_changed()))?;
            same_record(admitted, observed, &expected.stage).map_err(failure)?;
        } else if let Some(preparing) = &preparing {
            if read_record(preparing).map_err(failure)? != expected.stage {
                return Err(failure(ownership_changed()));
            }
        }
        retiring.validate_named_identity().map_err(failure)?;
        if let Some(owner) = self.record(&ownership_name(id)).map_err(failure)? {
            if Some(owner.identity().stable_bytes()) != expected.owner
                || read_record(&owner).map_err(failure)? != expected.stage
            {
                return Err(failure(ownership_changed()));
            }
            owner.remove_named_identity().map_err(failure)?;
        }
        if let Some((directory, quarantined)) = &stage {
            if *quarantined {
                self.directory
                    .remove_quarantined_directory_child(name, directory)
            } else {
                self.directory
                    .remove_retained_directory_tree_child(name, directory)
            }
            .map_err(CleanupFailure::Tree)?;
        }
        if let Some(preparing) = preparing {
            preparing.remove_named_identity().map_err(unknown)?;
        }
        if let Some(merge) = self.record(&merge_name(id)).map_err(unknown)? {
            if read_merge_record(&merge).map_err(unknown)?.stage_identity != expected.stage {
                return Err(unknown(ownership_changed()));
            }
            merge.remove_named_identity().map_err(unknown)?;
        }
        retiring.remove_named_identity().map_err(unknown)?;
        Ok(stage.is_some())
    }
}

fn read_record(file: &StateFile) -> io::Result<SnapshotIdentity> {
    file.validate_named_identity()?;
    file.read_bounded(IDENTITY_LEN)?
        .try_into()
        .map_err(|_| ownership_changed())
}

fn same_record(
    expected: &StateFile,
    observed: &StateFile,
    bytes: &SnapshotIdentity,
) -> io::Result<()> {
    if expected.identity() != observed.identity() || read_record(observed)? != *bytes {
        return Err(ownership_changed());
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    pub(super) static AFTER_OWNER_PUBLICATION: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
    pub(super) static AFTER_PREPARING_REMOVAL: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

fn ownership_changed() -> io::Error {
    io::Error::other("fetch snapshot ownership could not be confirmed")
}

pub(super) fn optional_child<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(child) => Ok(Some(child)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn ownership_name(id: &str) -> String {
    format!("{id}.owner")
}

fn preparing_name(id: &str) -> String {
    format!("{id}.preparing")
}

fn retirement_name(id: &str) -> String {
    format!("{id}.retiring")
}

fn marker_stage_name() -> String {
    format!(".marker-stage-{}", uuid::Uuid::new_v4().simple())
}

fn merge_name(id: &str) -> String {
    format!("{id}.merge")
}

fn read_merge_record(file: &StateFile) -> io::Result<MergeSnapshot> {
    file.validate_named_identity()?;
    let record: MergeSnapshot = serde_json::from_slice(&file.read_bounded(MERGE_RECORD_LIMIT)?)?;
    if !record.runner.is_valid() {
        return Err(ownership_changed());
    }
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rule: INV.RUNTIME.RESOURCE-LIMIT-EVIDENCE
    #[test]
    fn merge_record_accepts_the_byte_limit_and_refuses_one_more_on_write_and_read() {
        let workspace = tempfile::tempdir().unwrap();
        let root = unica_workspace::paths::normalize_path_identity(workspace.path()).unwrap();
        let storage = SnapshotStorage::open(&root, true).unwrap().unwrap();
        let id = "1".repeat(32);
        let stage = storage.create_stage(&id).unwrap();
        let snapshot = |target: &str| -> MergeSnapshot {
            serde_json::from_value(serde_json::json!({
                "stage_identity": stage.identity().stable_bytes(),
                "fingerprint": "a".repeat(64),
                "binding": {
                    "source_set": "main", "extension": null, "target": target,
                    "config_sha256": "b".repeat(64), "local_config_sha256": null
                },
                "runner": {
                    "id": "fb9824d8-6c77-4219-86b6-54f935a83c8e", "generation": "g",
                    "provider": "ibcmd", "base_generation": null
                }
            }))
            .unwrap()
        };
        let remaining = 8192 - serde_json::to_vec(&snapshot("src")).unwrap().len();
        let segment = "/я";
        let mut target = "src".to_owned();
        target.push_str(&segment.repeat(remaining / segment.len()));
        target.push_str(&"x".repeat(remaining % segment.len()));
        let at_limit = snapshot(&target);
        let at_limit_bytes = serde_json::to_vec(&at_limit).unwrap();
        assert_eq!(at_limit_bytes.len(), 8192);
        target.push('x');
        let oversized = snapshot(&target);
        let oversized_bytes = serde_json::to_vec(&oversized).unwrap();
        assert_eq!(oversized_bytes.len(), 8193);

        let name = merge_name(&id);
        let refusal = storage.remember_merge(&id, &stage, &oversized).unwrap_err();
        assert_eq!(
            refusal.to_string(),
            "fetch merge binding exceeds the record limit"
        );
        assert!(storage.record(&name).unwrap().is_none());

        storage.remember_merge(&id, &stage, &at_limit).unwrap();
        let stored = storage.record(&name).unwrap().unwrap();
        let decoded = read_merge_record(&stored).unwrap();
        assert_eq!(serde_json::to_vec(&decoded).unwrap(), at_limit_bytes);

        let oversized_name = merge_name(&"2".repeat(32));
        let records = storage.require_records().unwrap();
        std::fs::write(records.path().join(&oversized_name), oversized_bytes).unwrap();
        let oversized_file = storage.record(&oversized_name).unwrap().unwrap();
        assert_eq!(
            read_merge_record(&oversized_file).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
