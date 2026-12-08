//! Prevent a released v5 daemon from reopening the source selected for archival.
//! The archive publisher supplies the read-only check for the supported codec
//! and for the actual outcomes of protected mutations. No reader route is
//! published by this module.
use crate::identity::CoreIdentity;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use unica_execution::receipt_ledger::ArtifactSha256;
use unica_workspace::read::SourceDirectory;
use unica_workspace::state_fs::{self, FileIdentity, StateDirectory, StateFile, StateHandle};
use uuid::Uuid;

// On POSIX these owners all lock the corresponding directory inode. In
// particular, a ledger port finishing a timed-out startup write can still
// hold receipts after the failed startup releases its stable authority.
const STORE_DIRECTORIES: [&str; 4] = [
    ".receipt-authority",
    "receipts",
    "tasks",
    "task-lifecycle-links",
];

pub struct LegacyFenceRequest<'a> {
    pub origin: &'a CoreIdentity,
    pub generation: Uuid,
    /// The namespace selected during inventory, before a collector or a
    /// replacement daemon could substitute another directory for that name.
    pub source_identity: FileIdentity,
}

/// The publisher can copy the admitted bytes while the origin remains fenced.
pub struct FencedLegacySource {
    source: StateDirectory,
    origin: CoreIdentity,
    generation: Uuid,
    closure_digest: ArtifactSha256,
    _locks: LegacyLocks,
}

impl FencedLegacySource {
    pub fn source(&self) -> SourceDirectory {
        self.retained_source().as_source()
    }

    pub(crate) fn retained_source(&self) -> &StateDirectory {
        &self.source
    }

    pub fn origin(&self) -> &CoreIdentity {
        &self.origin
    }

    pub fn generation(&self) -> Uuid {
        self.generation
    }

    pub fn closure_digest(&self) -> &ArtifactSha256 {
        &self.closure_digest
    }
}

#[derive(Debug)]
pub enum FenceError<E> {
    Busy,
    IdentityMismatch,
    Admission(E),
    Io(io::Error),
}

impl<E> From<io::Error> for FenceError<E> {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

struct LegacyLocks {
    // Independent opens: a retained reader can outlive this value without
    // extending flock ownership through a duplicate of a locked descriptor.
    files: Vec<StateHandle>,
}

impl LegacyLocks {
    fn acquire<E>(
        parent: &StateDirectory,
        name: &OsStr,
        expected: &StateDirectory,
    ) -> Result<Self, FenceError<E>> {
        let root = state_fs::open_state_directory_child(&parent.open_retained_handle()?, name)?;
        let mut files = vec![Self::lock(root)?];
        for child in STORE_DIRECTORIES {
            let file = state_fs::open_state_directory_child(&files[0], OsStr::new(child))?;
            files.push(Self::lock(file)?);
        }
        let locks = Self { files };
        locks.validate(expected)?;
        Ok(locks)
    }

    fn lock<E>(file: StateHandle) -> Result<StateHandle, FenceError<E>> {
        state_fs::verify_state_owner_only(&file)?;
        if let Err(error) = file.try_lock_exclusive() {
            return Err(if state_fs::is_file_lock_contended(&error) {
                FenceError::Busy
            } else {
                FenceError::Io(error)
            });
        }
        Ok(file)
    }

    fn validate<E>(&self, source: &StateDirectory) -> Result<(), FenceError<E>> {
        source.verify_owner_only()?;
        if state_fs::state_file_identity(&self.files[0])? != source.identity() {
            return Err(FenceError::IdentityMismatch);
        }
        for (name, file) in STORE_DIRECTORIES.into_iter().zip(&self.files[1..]) {
            let child = source.retain_directory_child(OsStr::new(name))?;
            if child.identity() != state_fs::state_file_identity(file)? {
                return Err(FenceError::IdentityMismatch);
            }
        }
        Ok(())
    }
}

impl LegacyFenceRequest<'_> {
    fn live_name(&self) -> String {
        format!("daemon-p5-{}", self.origin)
    }

    fn displaced_name(&self) -> String {
        format!(".unica-seal-{}-{}", self.origin, self.generation)
    }

    // Fixed-width bindings allow verification without parsing untrusted
    // state or accepting an unbounded marker. The parent binds the namespace.
    fn marker_bytes(&self, parent: &StateDirectory, digest: &ArtifactSha256) -> Vec<u8> {
        let mut bytes = b"Unica sealed v5 namespace\0v1\0".to_vec();
        bytes.extend_from_slice(self.origin.as_str().as_bytes());
        bytes.extend_from_slice(self.generation.as_bytes());
        bytes.extend_from_slice(&parent.identity().stable_bytes());
        bytes.extend_from_slice(&self.source_identity.stable_bytes());
        bytes.extend_from_slice(digest.as_str().as_bytes());
        bytes
    }
}

fn marker_matches(marker: &StateFile, bytes: &[u8]) -> io::Result<bool> {
    state_fs::verify_state_owner_only(&marker.open_retained_handle()?)?;
    let matches = marker.hard_link_count()? == 1 && marker.read_bounded(bytes.len())? == bytes;
    marker.validate_named_identity()?;
    Ok(matches)
}

fn validate_marker<E>(marker: &StateFile, bytes: &[u8]) -> Result<(), FenceError<E>> {
    if !marker_matches(marker, bytes)? {
        return Err(FenceError::IdentityMismatch);
    }
    Ok(())
}

/// Cold observation of a committed archive's refusal. The publisher has
/// already crossed the durability barrier. This requires neither the displaced
/// copy nor a writer lock and never creates, syncs, or repairs anything.
pub(crate) fn verify_committed_marker(
    parent: &StateDirectory,
    request: &LegacyFenceRequest<'_>,
    digest: &ArtifactSha256,
) -> io::Result<FileIdentity> {
    state_fs::check_directory_file_exchange_support()?;
    state_fs::verify_directory_file_exchange_parent(parent)?;
    let marker = parent.retain_regular_child(OsStr::new(&request.live_name()))?;
    if !marker_matches(&marker, &request.marker_bytes(parent, digest))? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "legacy refusal does not match the committed archive",
        ));
    }
    Ok(marker.identity())
}

fn publish_marker(parent: &StateDirectory, name: &OsStr, bytes: &[u8]) -> io::Result<StateFile> {
    // One reserved staging name per migration. Resume can recover an
    // interrupted partial write while the verified original still exists.
    let mut stage_name = OsString::from(".stage");
    stage_name.push(name);
    match parent.retain_regular_child(&stage_name) {
        Ok(prior) => {
            state_fs::verify_state_owner_only(&prior.open_retained_handle()?)?;
            if prior.hard_link_count()? != 1
                || !bytes.starts_with(&prior.read_bounded(bytes.len())?)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unrecognized legacy refusal stage",
                ));
            }
            prior.remove_named_identity()?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let directory = parent.open_retained_handle()?;
    let mut stage = state_fs::create_state_file_child(&directory, &stage_name)?;
    let id = state_fs::state_file_identity(&stage)?;
    if let Err(error) = stage.write_all(bytes).and_then(|()| stage.sync_all()) {
        state_fs::remove_state_regular_child(&directory, &stage_name, id, &stage)?;
        return Err(error);
    }
    state_fs::rename_state_regular_child_no_replace(
        &directory,
        &stage_name,
        id,
        &stage,
        &directory,
        name,
    )?;
    let marker = parent.retain_regular_child(name)?;
    if marker.identity() != id {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "prepared refusal identity changed",
        ));
    }
    Ok(marker)
}

fn prepare_marker<E>(
    parent: &StateDirectory,
    name: &OsStr,
    bytes: &[u8],
) -> Result<StateFile, FenceError<E>> {
    let marker = match parent.retain_regular_child(name) {
        Ok(existing) => existing,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            publish_marker(parent, name, bytes)?
        }
        Err(error) => return Err(error.into()),
    };
    validate_marker(&marker, bytes)?;
    marker.open_retained_handle()?.sync_all()?;
    state_fs::flush_directory(parent)?;
    Ok(marker)
}

/// Inspects exactly the selected history under all five legacy locks. The
/// callback must reject unknown schemas, incomplete outcomes of protected
/// mutations, and anything it cannot bind to a complete canonical closure.
/// The same admission runs on resume. Its digest is bound to the physical
/// directory, origin and generation before the first exchange.
pub fn seal_or_resume<E>(
    parent: &StateDirectory,
    request: &LegacyFenceRequest<'_>,
    admit: impl FnOnce(&LegacyFenceRequest<'_>, &SourceDirectory) -> Result<ArtifactSha256, E>,
) -> Result<FencedLegacySource, FenceError<E>> {
    seal_or_resume_retained(parent, request, |binding, retained| {
        admit(binding, &retained.as_source())
    })
}

pub(crate) fn seal_or_resume_retained<E>(
    parent: &StateDirectory,
    request: &LegacyFenceRequest<'_>,
    admit: impl FnOnce(&LegacyFenceRequest<'_>, &StateDirectory) -> Result<ArtifactSha256, E>,
) -> Result<FencedLegacySource, FenceError<E>> {
    state_fs::check_directory_file_exchange_support()?;
    state_fs::verify_directory_file_exchange_parent(parent)?;
    let live = request.live_name();
    let displaced = request.displaced_name();
    let live = OsStr::new(&live);
    let displaced = OsStr::new(&displaced);
    let (source_name, source, prior_marker) = match parent.retain_directory_child(live) {
        Ok(source) => (live, source, None),
        Err(_) => {
            // After an exchange the old name must still be an existing
            // regular file. An absent or ambiguous pair never recreates it.
            let marker = parent.retain_regular_child(live)?;
            (
                displaced,
                parent.retain_directory_child(displaced)?,
                Some(marker),
            )
        }
    };
    if source.identity() != request.source_identity {
        return Err(FenceError::IdentityMismatch);
    }
    let locks = LegacyLocks::acquire(parent, source_name, &source)?;
    let digest = admit(request, &source).map_err(FenceError::Admission)?;
    locks.validate(&source)?;
    let bytes = request.marker_bytes(parent, &digest);
    let marker_id = if let Some(marker) = prior_marker {
        validate_marker(&marker, &bytes)?;
        marker.identity()
    } else {
        let marker = prepare_marker(parent, displaced, &bytes)?;
        state_fs::exchange_state_directory_and_file(
            parent,
            live,
            source.identity(),
            displaced,
            marker.identity(),
        )?;
        marker.identity()
    };
    // A previous process may have exited after the exchange but before its
    // parent sync. Complete that barrier on either path, without swapping back.
    state_fs::flush_directory_file_exchange(parent)?;
    if verify_committed_marker(parent, request, &digest)? != marker_id {
        return Err(FenceError::IdentityMismatch);
    }
    let fenced = parent.retain_directory_child(displaced)?;
    locks.validate(&fenced)?;
    Ok(FencedLegacySource {
        source: fenced,
        origin: request.origin.clone(),
        generation: request.generation,
        closure_digest: digest,
        _locks: locks,
    })
}

#[cfg(test)]
#[path = "../tests/platform/legacy_fence.rs"]
mod tests;
