//! Publication and lookup of read-only v5 terminal history. The origin remains
//! fenced across failed publications; an index is committed only after verifying
//! the original and the copied canonical records.
mod closure;
mod location;

use crate::client_v5::{TaskObservationStage, TaskObservationTimer, V5TaskExchangeError};
use crate::identity::CoreIdentity;
use crate::legacy_fence::{self, LegacyFenceRequest};
use crate::protocol_v5::V5DaemonErrorCode as Code;
use closure::Closure;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use unica_execution::receipt_ledger::{request_scope_hash, ArtifactSha256};
use unica_execution::receipt_runtime::response::V5DaemonTaskSnapshot;
use unica_execution::retained_history::{
    inspect_v5_archive_origin, read_sealed_v5_task, SealedV5Archive, V5ArchiveIdentity,
    V5ArchiveReadError, V5ArchiveReadRequest, V5ArchivedTaskEntry, V5LegacyTaskHandle,
    V5_RETAINED_TASK_CODEC,
};
use unica_execution_contract::invocation::TaskId;
use unica_workspace::state_fs::{self, FileIdentity, PublishMode, Stage, StateDirectory};
use uuid::Uuid;

/// The v0.17.0 immutable schema-v2 assets for b5c5547f. Neither directory
/// ordering nor the presence of another daemon establishes predecessor status.
fn predecessor(target: unica_artifact_delivery::HostTarget, packaged: bool) -> Option<CoreIdentity> {
    use unica_artifact_delivery::HostTarget::*;
    let core = match (target, packaged) {
        (LinuxX64, true) => "bdd5d9d5cc39208e8ad648364c9303dfdbb52b79e3bc70c99c16234866a7cf18",
        (LinuxX64, false) => "c6c84d393730bf5c4111231a50fc625b079ffbfdb653497c8511ded0e5de2da8",
        (DarwinArm64, true) => "5d038e22f2e64283daa3ca5198dbda11b357471a637d16f897a90f851a009b9e",
        (DarwinArm64, false) => "f3d7f079411679709269c89318a59a5e89940764b0ff30c62b0c6132b0b3bc93",
        (WinX64, _) => return None,
    };
    core.parse().ok()
}

/// A supported update seals only its previously shipped build and only in the
/// current provider tree. Absence is the normal case for a fresh installation.
pub fn prepare_official_predecessor(root: &Path, own: &CoreIdentity, cutoff: Instant) -> io::Result<()> {
    use unica_artifact_delivery::HostTarget;
    if env!("CARGO_PKG_VERSION_MAJOR") != "0" || env!("CARGO_PKG_VERSION_MINOR") != "18" { return Ok(()); }
    let Ok(target) = HostTarget::current() else { return Ok(()) };
    if target == HostTarget::WinX64 { return Ok(()); }
    let Some(packaged) = crate::identity::packaged_history_origin(own) else { return Ok(()) };
    let Some(origin) = predecessor(target, packaged) else { return Ok(()) };
    if &origin == own { return Ok(()); }
    let provider = StateDirectory::open(root)?;
    let name = format!("daemon-p5-{origin}");
    if let Err(e) = provider.retain_directory_child(OsStr::new(&name)) {
        if e.kind() == io::ErrorKind::NotFound { return Ok(()); }
        // Recovery after a committed exchange sees the marker at the old name.
        provider.retain_regular_child(OsStr::new(&name))?;
    }
    let vault = location::vault(&provider, true)?;
    publish(&provider, &vault, &origin, cutoff)
}

fn invalid(reason: &'static str) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, reason) }
fn check_time(cutoff: Instant) -> io::Result<()> {
    if Instant::now() >= cutoff { return Err(io::Error::new(io::ErrorKind::TimedOut, "legacy history budget elapsed")); }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Origin {
    core: CoreIdentity,
    provider: [u8; 16],
    source: [u8; 16],
    generation: Uuid,
}

impl Origin {
    fn fence_request(&self) -> LegacyFenceRequest<'_> {
        let (volume, file) = self.source.split_at(8);
        LegacyFenceRequest {
            origin: &self.core,
            generation: self.generation,
            source_identity: FileIdentity::from_observation(
                u64::from_le_bytes(volume.try_into().expect("eight volume bytes")),
                u64::from_le_bytes(file.try_into().expect("eight file bytes")),
            ),
        }
    }
}

#[derive(Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    origin: Origin,
    protocol: u32,
    schema: u32,
    codec: String,
    raw: Closure,
    tasks: Vec<V5ArchivedTaskEntry>,
}

impl Manifest {
    fn inspect(source: &StateDirectory, origin: &Origin, cutoff: Instant) -> io::Result<Self> {
        let tasks = inspect_v5_archive_origin(source, origin.core.digest(), cutoff)
            .map_err(|_| invalid("unsupported or incomplete v5 Task history"))?;
        Ok(Self {
            raw: Closure::scan(source, cutoff)?,
            tasks,
            origin: origin.clone(),
            protocol: 5, schema: 1, codec: V5_RETAINED_TASK_CODEC.to_owned(),
        })
    }
    fn digest(&self) -> io::Result<ArtifactSha256> {
        let mut hash = Sha256::new();
        serde_json::to_writer(&mut hash, self).map_err(io::Error::other)?;
        Ok(ArtifactSha256::from_sha256(hash.finalize().into()))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Selection {
    origin: Origin,
    digest: ArtifactSha256,
    // A publication attempt owns a fresh directory. Its name is irrelevant
    // until the complete generation becomes visible in the atomic index.
    copy: Uuid,
    tasks: Vec<TaskId>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index { archives: Vec<Selection> }

impl Index {
    fn validate(&self, provider: &StateDirectory) -> io::Result<()> {
        let mut archived = BTreeSet::new();
        let mut origins = BTreeSet::new();
        for selection in &self.archives {
            if selection.origin.provider != provider.identity().stable_bytes()
                || !origins.insert(selection.origin.core.as_str())
                || !selection.tasks.iter().all(|task| archived.insert(task.to_string()))
            { return Err(invalid("duplicate or misbound legacy index entry")); }
        }
        Ok(())
    }
}

fn publish_json<T: Serialize>(root: &StateDirectory, name: &str, value: &T, mode: PublishMode) -> io::Result<()> {
    let mut stage = Stage::create(root, OsStr::new(&format!(".stage.{}", Uuid::new_v4())))?;
    serde_json::to_writer(&mut stage, value).map_err(io::Error::other)?;
    stage.flush()?;
    stage.seal()?.publish(OsStr::new(name), mode).map_err(io::Error::other)?;
    state_fs::flush_directory(root)
}

fn load<T: DeserializeOwned>(root: &StateDirectory, name: &str, cutoff: Instant) -> io::Result<(T, FileIdentity)> {
    let file = root.retain_regular_child(OsStr::new(name))?;
    let mut stream = file.open_named_identity_for_read()?;
    stream.verify_owner_only()?;
    if stream.hard_link_count()? != 1 { return Err(invalid("linked archive metadata")); }
    let stamp = stream.stamp()?;
    // The transport budget also bounds streaming an index or manifest from disk.
    struct TimedReader<'a> { input: &'a mut unica_workspace::read::ReadFile, cutoff: Instant }
    impl Read for TimedReader<'_> {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            check_time(self.cutoff)?;
            self.input.read(bytes)
        }
    }
    let input = io::BufReader::new(TimedReader { input: &mut stream, cutoff });
    let value = serde_json::from_reader(input).map_err(io::Error::other)?;
    file.validate_named_identity()?;
    if stream.stamp()? != stamp { return Err(invalid("archive metadata changed while reading")); }
    check_time(cutoff)?;
    Ok((value, file.identity()))
}

fn prior<T: DeserializeOwned>(root: &StateDirectory, name: &str, cutoff: Instant) -> io::Result<Option<(T, FileIdentity)>> {
    match load(root, name, cutoff) {
        Ok(record) => Ok(Some(record)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn publish(provider: &StateDirectory, vault: &StateDirectory, core: &CoreIdentity, cutoff: Instant) -> io::Result<()> {
    check_time(cutoff)?;
    vault.verify_owner_only()?;
    let handle = state_fs::open_state_ownership_lock(&vault.open_retained_handle()?, OsStr::new(".publisher.lock"))?;
    state_fs::verify_state_owner_only(&handle)?;
    handle.try_lock_exclusive()?;
    let (mut index, mode) = match prior::<Index>(vault, "index-v1.json", cutoff)? {
        Some((index, expected)) => (index, PublishMode::Replace { expected }),
        None => (Index::default(), PublishMode::CreateNew),
    };
    index.validate(provider)?;
    if index.archives.iter().any(|entry| &entry.origin.core == core) { return Ok(()); }
    let intent = format!("origin-{core}.json");
    let origin = match prior::<Origin>(vault, &intent, cutoff)? {
        Some((origin, _)) if &origin.core == core && origin.provider == provider.identity().stable_bytes() => origin,
        Some(_) => return Err(invalid("wrong legacy seal intent")),
        None => {
            let source = provider.retain_directory_child(OsStr::new(&format!("daemon-p5-{core}")))?;
            source.verify_owner_only()?;
            let origin = Origin { core: core.clone(), provider: provider.identity().stable_bytes(),
                source: source.identity().stable_bytes(), generation: Uuid::new_v4() };
            publish_json(vault, &intent, &origin, PublishMode::CreateNew)?;
            origin
        }
    };
    let request = origin.fence_request();
    let mut admitted = None;
    let fenced = legacy_fence::seal_or_resume_retained(provider, &request, |_, source| {
        let manifest = Manifest::inspect(source, &origin, cutoff)?;
        let digest = manifest.digest()?;
        // A conflicting UUID cannot be made a readable legacy route.
        let ids: BTreeSet<_> = index.archives.iter().flat_map(|e| e.tasks.iter().map(ToString::to_string)).collect();
        if manifest.tasks.iter().any(|e| ids.contains(&e.key.reserved_task_id().to_string())) {
            return Err(invalid("duplicate TaskId across sealed origins"));
        }
        admitted = Some(manifest);
        Ok(digest)
    }).map_err(|_| invalid("legacy writer fence or origin admission refused"))?;
    let manifest = admitted.ok_or_else(|| invalid("archive was not admitted"))?;
    let copy = Uuid::new_v4();
    let generation = state_fs::create_owner_only_directory(vault, OsStr::new(&format!("archive-{copy}")))?;
    state_fs::flush_directory(vault)?;
    let raw = state_fs::create_owner_only_directory(&generation, OsStr::new("raw"))?;
    manifest.raw.copy_to(fenced.retained_source(), &raw, cutoff)?;
    if Manifest::inspect(&raw, &origin, cutoff)? != manifest {
        return Err(invalid("archived v5 records disagree with their origin"));
    }
    publish_json(&generation, "manifest.json", &manifest, PublishMode::CreateNew)?;
    let (written, _) = load::<Manifest>(&generation, "manifest.json", cutoff)?;
    if written != manifest || written.digest()? != *fenced.closure_digest() {
        return Err(invalid("published manifest does not match the sealed origin"));
    }
    let digest = written.digest()?;
    legacy_fence::verify_committed_marker(provider, &request, &digest)
        .map_err(|_| invalid("legacy marker is not committed"))?;
    index.archives.push(Selection { origin, digest, copy, tasks: manifest.tasks.iter().map(|e| e.key.reserved_task_id()).collect() });
    index.validate(provider)?;
    check_time(cutoff)?;
    publish_json(vault, "index-v1.json", &index, mode)
}

fn read_current_result(
    provider: &StateDirectory, vault: &StateDirectory, task: TaskId, workspace_hint: &str, cutoff: Instant,
) -> Result<V5DaemonTaskSnapshot, V5ArchiveReadError> {
    use V5ArchiveReadError::{InvalidHistory, NotFound};
    let (index, _) = prior::<Index>(vault, "index-v1.json", cutoff)
        .map_err(|_| InvalidHistory)?.ok_or(NotFound)?;
    index.validate(provider).map_err(|_| InvalidHistory)?;
    let selection = index.archives.iter().find(|entry| entry.tasks.contains(&task)).ok_or(NotFound)?;
    let request = selection.origin.fence_request();
    let marker = legacy_fence::verify_committed_marker(provider, &request, &selection.digest).map_err(|_| InvalidHistory)?;
    let archive = vault.retain_directory_child(OsStr::new(&format!("archive-{}", selection.copy))).map_err(|_| InvalidHistory)?;
    archive.verify_owner_only().map_err(|_| InvalidHistory)?;
    let (manifest, _) = load::<Manifest>(&archive, "manifest.json", cutoff).map_err(|_| InvalidHistory)?;
    if manifest.origin != selection.origin || manifest.protocol != 5 || manifest.schema != 1 ||
        manifest.digest().map_err(|_| InvalidHistory)? != selection.digest {
        return Err(InvalidHistory);
    }
    let mut matching = manifest.tasks.iter().filter(|entry| entry.key.reserved_task_id() == task);
    let entry = matching.next().ok_or(InvalidHistory)?;
    if matching.next().is_some() { return Err(InvalidHistory); }
    let raw = archive.retain_directory_child(OsStr::new("raw")).map_err(|_| InvalidHistory)?;
    let namespace = format!("daemon-p5-{}", selection.origin.core);
    let identity = V5ArchiveIdentity { origin_core: selection.origin.core.digest(), namespace:&namespace,
        manifest_digest: &selection.digest, codec:&manifest.codec };
    let authority = request_scope_hash(workspace_hint).map_err(|_| V5ArchiveReadError::ScopeMismatch)?;
    let now_epoch_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| InvalidHistory)?.as_millis().try_into().map_err(|_| InvalidHistory)?;
    let result = read_sealed_v5_task(&SealedV5Archive {root:&raw, identity},
        &V5LegacyTaskHandle {archive:identity,key:&entry.key,witness:&entry.witness},
        V5ArchiveReadRequest {task_id:task, request_scope:&authority, now_epoch_ms, cutoff})?;
    if legacy_fence::verify_committed_marker(provider, &request, &selection.digest).map_err(|_| InvalidHistory)? != marker {
        return Err(InvalidHistory);
    }
    Ok(result)
}

pub(crate) fn task_result(
    provider: &Path, task: TaskId, workspace_hint: &str, cutoff: Instant,
) -> Result<V5DaemonTaskSnapshot, V5TaskExchangeError> {
    let timer = TaskObservationTimer::start(cutoff);
    let access = |error: io::Error| if error.kind() == io::ErrorKind::NotFound {
        V5ArchiveReadError::NotFound
    } else { V5ArchiveReadError::InvalidHistory };
    let result = (|| {
        let provider = StateDirectory::open(provider).map_err(access)?;
        let vault = location::vault(&provider, false).map_err(access)?;
        read_current_result(&provider, &vault, task, workspace_hint, cutoff)
    })();
    if Instant::now() >= cutoff || matches!(result, Err(V5ArchiveReadError::DeadlineExceeded)) {
        return Err(V5TaskExchangeError::Transport(timer.failed(TaskObservationStage::ReadResponse, Instant::now(), None)));
    }
    result.map_err(|failure| V5TaskExchangeError::Protocol(match failure {
        V5ArchiveReadError::NotFound => Code::TaskNotFound,
        V5ArchiveReadError::Expired => Code::TaskExpired,
        V5ArchiveReadError::ScopeMismatch | V5ArchiveReadError::UnsupportedAuthority => Code::Unauthorized,
        _ => Code::StoreFailed,
    }))
}

#[cfg(any(test, feature = "test-support"))]
pub fn publish_predecessor_for_test(
    provider: &Path, vault_parent: &Path, origin: &CoreIdentity, cutoff: Instant,
) -> io::Result<()> {
    let provider = StateDirectory::open(provider)?;
    let vault = location::under(&provider, vault_parent, true)?;
    publish(&provider, &vault, origin, cutoff)
}
