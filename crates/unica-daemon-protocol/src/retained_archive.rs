//! Publication and lookup of read-only v5 terminal history. The origin remains
//! fenced across failed publications; an index is committed only after verifying
//! the original and the copied canonical records.
mod closure;
mod location;
mod refusal;
mod startup;
mod windows;
#[cfg(any(test, feature = "test-support"))]
pub use startup::official_predecessor_for_test;
pub use startup::prepare_official_predecessor;
#[cfg(test)]
#[path = "../tests/platform/retained_archive_recovery.rs"]
mod recovery_tests;
#[cfg(test)]
mod tests;

use crate::client_v5::{TaskObservationStage, TaskObservationTimer, V5TaskExchangeError};
use crate::identity::CoreIdentity;
use crate::legacy_fence;
use crate::legacy_fence::LegacyFenceRequest;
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
use unica_workspace::state_fs::{
    self, FileIdentity, HistoryNamespaceFence, PublishMode, Stage, StateDirectory,
};
use uuid::Uuid;
type CapacityCheck = fn(&state_fs::StateHandle) -> io::Result<bool>;

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}
fn check_time(cutoff: Instant) -> io::Result<()> {
    if Instant::now() >= cutoff {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "legacy history budget elapsed",
        ));
    }
    Ok(())
}

// The marker may permanently displace a namespace. Its recovery path must be
// durable even when those names were first created by an interrupted process.
fn sync_publication_parent(parent: &StateDirectory) -> io::Result<()> {
    #[cfg(test)]
    if FAIL_SYNC.with(|fault| fault.get() == Some(parent.identity())) {
        return Err(io::Error::other("injected archive parent sync failure"));
    }
    state_fs::flush_history_directory(parent)
}

#[cfg(test)]
thread_local! { static FAIL_SYNC: std::cell::Cell<Option<FileIdentity>> = const { std::cell::Cell::new(None) }; }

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
    fn inspect(
        source: &StateDirectory,
        origin: &Origin,
        cutoff: Instant,
        released_endpoint: Option<&CoreIdentity>,
    ) -> io::Result<Self> {
        let tasks = inspect_v5_archive_origin(source, origin.core.digest(), cutoff)
            .map_err(|_| invalid("unsupported or incomplete v5 Task history"))?;
        Ok(Self {
            raw: Closure::scan(source, cutoff, released_endpoint)?,
            tasks,
            origin: origin.clone(),
            protocol: 5,
            schema: 1,
            codec: V5_RETAINED_TASK_CODEC.to_owned(),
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
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    task: TaskId,
    generation: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    conflict: Option<Conflict>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Conflict {
    origin: Origin,
    digest: ArtifactSha256,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    archives: Vec<Selection>,
    routes: Vec<Route>,
}

impl Index {
    fn validate(&self, provider: &StateDirectory) -> io::Result<()> {
        let mut generations = BTreeSet::new();
        let mut origins = BTreeSet::new();
        for selection in &self.archives {
            if selection.origin.provider != provider.identity().stable_bytes()
                || !origins.insert(selection.origin.core.as_str())
                || !generations.insert(selection.origin.generation)
            {
                return Err(invalid("duplicate or misbound legacy index entry"));
            }
        }
        let mut last = None;
        for route in &self.routes {
            let id = route.task.to_string();
            if !generations.contains(&route.generation)
                || last.as_ref().is_some_and(|prior| prior >= &id)
                || route.conflict.as_ref().is_some_and(|conflict| {
                    conflict.origin.provider != provider.identity().stable_bytes()
                        || generations.contains(&conflict.origin.generation)
                        || origins.contains(conflict.origin.core.as_str())
                })
            {
                return Err(invalid("ambiguous or unsorted legacy Task route"));
            }
            last = Some(id);
        }
        Ok(())
    }

    fn position(&self, task: TaskId) -> Option<usize> {
        let id = task.to_string();
        self.routes
            .binary_search_by_key(&id, |row| row.task.to_string())
            .ok()
    }

    fn lookup(&self, task: TaskId) -> io::Result<Option<&Selection>> {
        let Some(ordinal) = self.position(task) else {
            return Ok(None);
        };
        let route = &self.routes[ordinal];
        if route.conflict.is_some() {
            return Err(invalid("ambiguous retained Task identity"));
        }
        Ok(self
            .archives
            .iter()
            .find(|entry| entry.origin.generation == route.generation))
    }
}

fn publish_json<T: Serialize>(
    root: &StateDirectory,
    name: &str,
    value: &T,
    mode: PublishMode,
) -> io::Result<FileIdentity> {
    let mut stage = Stage::create_history(root, OsStr::new(&format!(".stage.{}", Uuid::new_v4())))?;
    {
        let mut buffered = io::BufWriter::new(&mut stage);
        serde_json::to_writer(&mut buffered, value).map_err(io::Error::other)?;
        buffered.flush()?;
    }
    let published = stage
        .seal()?
        .publish(OsStr::new(name), mode)
        .map_err(io::Error::other)?;
    state_fs::flush_history_directory(root)?;
    Ok(published.identity())
}

fn load<T: DeserializeOwned>(
    root: &StateDirectory,
    name: &str,
    cutoff: Instant,
) -> io::Result<(T, FileIdentity, ArtifactSha256)> {
    let file = root.retain_regular_child(OsStr::new(name))?;
    let mut stream = file.open_named_identity_for_read()?;
    stream.verify_owner_only()?;
    if stream.hard_link_count()? != 1 {
        return Err(invalid("linked archive metadata"));
    }
    let stamp = stream.stamp()?;
    // The transport budget also bounds streaming an index or manifest from disk.
    struct TimedReader<'a> {
        input: &'a mut unica_workspace::read::ReadFile,
        digest: &'a mut Sha256,
        cutoff: Instant,
    }
    impl Read for TimedReader<'_> {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            check_time(self.cutoff)?;
            let count = self.input.read(bytes)?;
            self.digest.update(&bytes[..count]);
            Ok(count)
        }
    }
    let mut digest = Sha256::new();
    let input = io::BufReader::new(TimedReader {
        input: &mut stream,
        digest: &mut digest,
        cutoff,
    });
    let value = serde_json::from_reader(input).map_err(io::Error::other)?;
    file.validate_named_identity()?;
    if stream.stamp()? != stamp {
        return Err(invalid("archive metadata changed while reading"));
    }
    check_time(cutoff)?;
    Ok((
        value,
        file.identity(),
        ArtifactSha256::from_sha256(digest.finalize().into()),
    ))
}

fn prior<T: DeserializeOwned>(
    root: &StateDirectory,
    name: &str,
    cutoff: Instant,
) -> io::Result<Option<(T, FileIdentity)>> {
    match load(root, name, cutoff) {
        Ok((record, identity, _)) => Ok(Some((record, identity))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn publish(
    provider: &StateDirectory,
    vault: &StateDirectory,
    core: &CoreIdentity,
    cutoff: Instant,
    capacity: CapacityCheck,
    publisher: Option<refusal::Publisher<'_>>,
) -> io::Result<()> {
    check_time(cutoff)?;
    let fence = state_fs::history_namespace_fence()?;
    if fence == HistoryNamespaceFence::InPlaceAcl {
        state_fs::verify_in_place_history_privileges()?;
        state_fs::verify_in_place_history_parent(provider)?;
    }
    vault.verify_owner_only()?;
    let handle = state_fs::open_state_ownership_lock(
        &vault.open_retained_handle()?,
        OsStr::new(".publisher.lock"),
    )?;
    state_fs::verify_state_owner_only(&handle)?;
    handle.try_lock_exclusive().map_err(|error| {
        if state_fs::is_file_lock_contended(&error) {
            io::Error::new(io::ErrorKind::WouldBlock, "archive publisher is busy")
        } else {
            error
        }
    })?;
    let (mut index, mode) = match prior::<Index>(vault, "index-v1.json", cutoff)? {
        Some((index, expected)) => (index, PublishMode::Replace { expected }),
        None => (Index::default(), PublishMode::CreateNew),
    };
    index.validate(provider)?;
    if let Some(selection) = index
        .archives
        .iter()
        .find(|entry| &entry.origin.core == core)
    {
        verify_committed_seal(
            provider,
            vault,
            &selection.origin,
            &selection.digest,
            cutoff,
        )?;
        sync_publication_parent(vault)?;
        return Ok(());
    }
    let intent = format!("origin-{core}.json");
    let (origin, expected) = match prior::<Origin>(vault, &intent, cutoff)? {
        Some((origin, expected))
            if &origin.core == core && origin.provider == provider.identity().stable_bytes() =>
        {
            (origin, expected)
        }
        Some(_) => return Err(invalid("wrong legacy seal intent")),
        None => {
            let source =
                provider.retain_directory_child(OsStr::new(&format!("daemon-p5-{core}")))?;
            source.verify_owner_only()?;
            let origin = Origin {
                core: core.clone(),
                provider: provider.identity().stable_bytes(),
                source: source.identity().stable_bytes(),
                generation: Uuid::new_v4(),
            };
            let id = publish_json(vault, &intent, &origin, PublishMode::CreateNew)?;
            (origin, id)
        }
    };
    // A previous process can leave a readable file before its directory sync.
    // Both the exact intent and the directory entry must survive the exchange.
    sync_intent(vault, &intent, expected)?;
    let admit = |origin: &Origin, source: &StateDirectory| {
        refusal::qualify(publisher, provider, vault, origin, source, cutoff, || {
            let released_endpoint =
                (fence == HistoryNamespaceFence::InPlaceAcl).then_some(&origin.core);
            let manifest = Manifest::inspect(source, origin, cutoff, released_endpoint)?;
            let digest = manifest.digest()?;
            // A conflicting UUID cannot be made a readable legacy route.
            let mut ambiguous = false;
            let mut changed = false;
            for entry in &manifest.tasks {
                if let Some(ordinal) = index.position(entry.key.reserved_task_id()) {
                    ambiguous = true;
                    if index.routes[ordinal].conflict.is_none() {
                        index.routes[ordinal].conflict = Some(Conflict {
                            origin: origin.clone(),
                            digest: digest.clone(),
                        });
                        changed = true;
                    }
                }
            }
            if ambiguous {
                // The first sealed origin remains intact. Once a second canonical
                // outcome is observed, neither outcome may be returned by UUID.
                source.validate_named_identity()?;
                if changed {
                    index.validate(provider)?;
                    publish_json(vault, "index-v1.json", &index, mode)?;
                }
                return Err(invalid("duplicate TaskId across sealed origins"));
            }
            closure::check_capacity_schema(source, capacity)?;
            let now = epoch_ms()?;
            if manifest
                .tasks
                .iter()
                .any(|entry| entry.witness.promises_unreadable_payload_at(now))
            {
                return Err(refusal::unsupported_authority());
            }
            Ok(manifest)
        })
    };
    let manifest = match fence {
        HistoryNamespaceFence::ExchangeNames => {
            prepare_exchanged_archive(provider, vault, &origin, cutoff, admit)?
        }
        HistoryNamespaceFence::InPlaceAcl => {
            windows::prepare_archive(provider, vault, origin, expected, cutoff, admit)?
        }
    };
    let origin = manifest.origin.clone();
    let digest = manifest.digest()?;
    verify_committed_seal(provider, vault, &origin, &digest, cutoff)
        .map_err(|_| invalid("legacy seal is not committed"))?;
    index
        .routes
        .extend(manifest.tasks.iter().map(|entry| Route {
            task: entry.key.reserved_task_id(),
            generation: origin.generation,
            conflict: None,
        }));
    index.routes.sort_by_cached_key(|row| row.task.to_string());
    index.archives.push(Selection { origin, digest });
    index.validate(provider)?;
    check_time(cutoff)?;
    publish_json(vault, "index-v1.json", &index, mode).map(|_| ())
}

fn sync_intent(vault: &StateDirectory, name: &str, expected: FileIdentity) -> io::Result<()> {
    let confirmed = vault.retain_regular_child(OsStr::new(name))?;
    if confirmed.identity() != expected {
        return Err(invalid("legacy intent was replaced"));
    }
    state_fs::flush_history_file(&confirmed)?;
    sync_publication_parent(vault)?;
    confirmed.validate_named_identity()
}

fn generation_name(origin: &Origin) -> String {
    format!("archive-{}", origin.generation)
}

fn write_archive(
    vault: &StateDirectory,
    source: &StateDirectory,
    manifest: &Manifest,
    cutoff: Instant,
    released_endpoint: Option<&CoreIdentity>,
) -> io::Result<(StateDirectory, FileIdentity, ArtifactSha256)> {
    let generation = closure::directory(vault, OsStr::new(&generation_name(&manifest.origin)))?;
    let raw = closure::directory(&generation, OsStr::new("raw"))?;
    manifest
        .raw
        .copy_to(source, &raw, cutoff, released_endpoint)?;
    if Manifest::inspect(&raw, &manifest.origin, cutoff, None)? != *manifest {
        return Err(invalid("archived v5 records disagree with their origin"));
    }
    if prior::<Manifest>(&generation, "manifest.json", cutoff)?.is_none() {
        publish_json(
            &generation,
            "manifest.json",
            manifest,
            PublishMode::CreateNew,
        )?;
    }
    let (written, identity, bytes_digest) = load::<Manifest>(&generation, "manifest.json", cutoff)?;
    if written != *manifest || bytes_digest != manifest.digest()? {
        return Err(invalid(
            "published manifest does not match the admitted origin",
        ));
    }
    Ok((generation, identity, bytes_digest))
}

fn prepare_exchanged_archive(
    provider: &StateDirectory,
    vault: &StateDirectory,
    origin: &Origin,
    cutoff: Instant,
    admit: impl FnOnce(&Origin, &StateDirectory) -> io::Result<Manifest>,
) -> io::Result<Manifest> {
    let mut manifest = None;
    let fenced =
        legacy_fence::seal_or_resume_retained(provider, &origin.fence_request(), |_, source| {
            let admitted = admit(origin, source)?;
            let digest = admitted.digest()?;
            manifest = Some(admitted);
            Ok(digest)
        })
        .map_err(|failure| match failure {
            legacy_fence::FenceError::Busy => io::Error::new(
                io::ErrorKind::WouldBlock,
                "previous daemon still owns its history",
            ),
            legacy_fence::FenceError::Admission(error) | legacy_fence::FenceError::Io(error) => {
                error
            }
            legacy_fence::FenceError::IdentityMismatch => invalid("legacy fence identity changed"),
        })?;
    let manifest = manifest.ok_or_else(|| invalid("archive was not admitted"))?;
    let (_, _, digest) = write_archive(vault, fenced.retained_source(), &manifest, cutoff, None)?;
    if digest != *fenced.closure_digest() {
        return Err(invalid(
            "published manifest does not match the sealed origin",
        ));
    }
    Ok(manifest)
}

fn verify_committed_seal(
    provider: &StateDirectory,
    vault: &StateDirectory,
    origin: &Origin,
    digest: &ArtifactSha256,
    cutoff: Instant,
) -> io::Result<FileIdentity> {
    match state_fs::history_namespace_fence()? {
        HistoryNamespaceFence::ExchangeNames => {
            legacy_fence::verify_committed_marker(provider, &origin.fence_request(), digest)
        }
        HistoryNamespaceFence::InPlaceAcl => {
            windows::verify_committed_seal(provider, vault, origin, digest, cutoff)
        }
    }
}

enum Lookup {
    Found(V5DaemonTaskSnapshot),
    Missing,
    AwaitPredecessor,
}

fn no_route(expected: Option<&CoreIdentity>) -> Lookup {
    if expected.is_some() {
        Lookup::AwaitPredecessor
    } else {
        Lookup::Missing
    }
}

fn read_current_result(
    provider: &StateDirectory,
    vault: &StateDirectory,
    task: TaskId,
    workspace_hint: &str,
    cutoff: Instant,
    expected: Option<&CoreIdentity>,
) -> Result<Lookup, V5ArchiveReadError> {
    use V5ArchiveReadError::InvalidHistory;
    let index_file = match vault.retain_regular_child(OsStr::new("index-v1.json")) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(no_route(expected)),
        Err(_) => return Err(InvalidHistory),
    };
    let (index, id, _) =
        load::<Index>(vault, "index-v1.json", cutoff).map_err(|_| InvalidHistory)?;
    if id != index_file.identity() {
        return Err(InvalidHistory);
    }
    index.validate(provider).map_err(|_| InvalidHistory)?;
    let selection = index.lookup(task).map_err(|_| InvalidHistory)?;
    if let Some(expected) = expected {
        // A UUID in another archive is not unique until the current launch's
        // predecessor was accounted for, even if its daemon is still alive.
        if selection.is_none_or(|entry| &entry.origin.core != expected) {
            let Some(previous) = index
                .archives
                .iter()
                .find(|entry| &entry.origin.core == expected)
            else {
                return Ok(Lookup::AwaitPredecessor);
            };
            verify_committed_seal(provider, vault, &previous.origin, &previous.digest, cutoff)
                .map_err(|_| InvalidHistory)?;
        }
    }
    let Some(selection) = selection else {
        return Ok(Lookup::Missing);
    };
    let marker = verify_committed_seal(
        provider,
        vault,
        &selection.origin,
        &selection.digest,
        cutoff,
    )
    .map_err(|_| InvalidHistory)?;
    let archive = vault
        .retain_directory_child(OsStr::new(&format!(
            "archive-{}",
            selection.origin.generation
        )))
        .map_err(|_| InvalidHistory)?;
    archive.verify_owner_only().map_err(|_| InvalidHistory)?;
    let (manifest, _, bytes_digest) =
        load::<Manifest>(&archive, "manifest.json", cutoff).map_err(|_| InvalidHistory)?;
    if manifest.origin != selection.origin
        || manifest.protocol != 5
        || manifest.schema != 1
        || bytes_digest != selection.digest
    {
        return Err(InvalidHistory);
    }
    let row = manifest
        .tasks
        .binary_search_by_key(&task.to_string(), |e| e.key.reserved_task_id().to_string())
        .map_err(|_| InvalidHistory)?;
    let entry = &manifest.tasks[row];
    let raw = archive
        .retain_directory_child(OsStr::new("raw"))
        .map_err(|_| InvalidHistory)?;
    manifest
        .raw
        .verify_related(&raw, cutoff)
        .map_err(|_| InvalidHistory)?;
    let namespace = format!("daemon-p5-{}", selection.origin.core);
    let identity = V5ArchiveIdentity {
        origin_core: selection.origin.core.digest(),
        namespace: &namespace,
        manifest_digest: &selection.digest,
        codec: &manifest.codec,
    };
    let authority =
        request_scope_hash(workspace_hint).map_err(|_| V5ArchiveReadError::ScopeMismatch)?;
    let now_epoch_ms = epoch_ms().map_err(|_| InvalidHistory)?;
    let result = read_sealed_v5_task(
        &SealedV5Archive {
            root: &raw,
            identity,
        },
        &V5LegacyTaskHandle {
            archive: identity,
            key: &entry.key,
            witness: &entry.witness,
        },
        V5ArchiveReadRequest {
            task_id: task,
            request_scope: &authority,
            now_epoch_ms,
            cutoff,
        },
    )?;
    if verify_committed_seal(
        provider,
        vault,
        &selection.origin,
        &selection.digest,
        cutoff,
    )
    .map_err(|_| InvalidHistory)?
        != marker
    {
        return Err(InvalidHistory);
    }
    archive
        .validate_named_identity()
        .map_err(|_| InvalidHistory)?;
    vault
        .validate_named_identity()
        .map_err(|_| InvalidHistory)?;
    index_file
        .validate_named_identity()
        .map_err(|_| InvalidHistory)?;
    Ok(Lookup::Found(result))
}

fn epoch_ms() -> io::Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis()
        .try_into()
        .map_err(io::Error::other)
}

pub(crate) struct RetainedRequest<'a> {
    pub own: &'a CoreIdentity,
    pub instance: Uuid,
    pub task: TaskId,
    pub workspace_hint: &'a str,
    pub wait_until: Instant,
    pub cutoff: Instant,
}

pub(crate) fn task_result(
    provider: &Path,
    request: RetainedRequest<'_>,
) -> Result<V5DaemonTaskSnapshot, V5TaskExchangeError> {
    let RetainedRequest {
        own,
        task,
        workspace_hint,
        cutoff,
        ..
    } = request;
    let timer = TaskObservationTimer::start(cutoff);
    let access = |error: io::Error| {
        if error.kind() == io::ErrorKind::NotFound {
            V5ArchiveReadError::NotFound
        } else {
            V5ArchiveReadError::InvalidHistory
        }
    };
    let result = (|| {
        // No archive can have a committed writer fence on an unsupported host.
        if let Err(error) = state_fs::history_namespace_fence() {
            return Err(if error.kind() == io::ErrorKind::Unsupported {
                V5ArchiveReadError::NotFound
            } else {
                V5ArchiveReadError::InvalidHistory
            });
        }
        let provider = StateDirectory::open(provider).map_err(access)?;
        let lookup = |expected| match location::vault(&provider, false) {
            Ok(vault) => {
                read_current_result(&provider, &vault, task, workspace_hint, cutoff, expected)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(no_route(expected)),
            Err(error) => Err(access(error)),
        };
        let expected = startup::official_predecessor(own);
        let first = lookup(expected.as_ref())?;
        let observation = match (first, expected.as_ref()) {
            (Lookup::AwaitPredecessor, Some(origin)) => {
                match startup::wait_for_publication(&provider, origin, &request)? {
                    startup::Publication::Absent => lookup(None)?,
                    startup::Publication::Pending => return Ok(None),
                    startup::Publication::Published => lookup(Some(origin))?,
                }
            }
            (observation, _) => observation,
        };
        match observation {
            Lookup::Found(value) => Ok(Some(value)),
            Lookup::Missing => Err(V5ArchiveReadError::NotFound),
            Lookup::AwaitPredecessor => Err(V5ArchiveReadError::InvalidHistory),
        }
    })();
    if Instant::now() >= cutoff || matches!(result, Err(V5ArchiveReadError::DeadlineExceeded)) {
        return Err(V5TaskExchangeError::Transport(timer.failed(
            TaskObservationStage::ReadResponse,
            Instant::now(),
            None,
        )));
    }
    result
        .map_err(|failure| {
            V5TaskExchangeError::Protocol(match failure {
                V5ArchiveReadError::NotFound => Code::TaskNotFound,
                V5ArchiveReadError::Expired => Code::TaskExpired,
                V5ArchiveReadError::ScopeMismatch | V5ArchiveReadError::UnsupportedAuthority => {
                    Code::Unauthorized
                }
                _ => Code::StoreFailed,
            })
        })?
        .ok_or(V5TaskExchangeError::Protocol(Code::Overloaded))
}

#[cfg(any(test, feature = "test-support"))]
pub fn publish_predecessor_for_test(
    provider: &Path,
    vault_parent: &Path,
    origin: &CoreIdentity,
    cutoff: Instant,
    capacity: CapacityCheck,
) -> io::Result<()> {
    let provider = StateDirectory::open(provider)?;
    let vault = location::under(&provider, vault_parent, true)?;
    publish(&provider, &vault, origin, cutoff, capacity, None)
}
