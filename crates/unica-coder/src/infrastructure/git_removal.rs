//! Planning a single object removal from a Git index snapshot.
use super::git_source_snapshot::GitSourceSnapshot;
use super::source_reference_index::IndexHistory;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};

use unica_metadata_designer::remove::reference_query::{ReferenceIndex, ReferenceQuery};
use unica_source_contract::proposal::{
    ApplyProposal, ApplyStagingError, ApplyStagingErrorKind, ProposalBinding, SourceProposal,
    StagedApplyChange,
};
use unica_source_designer::layout::MetadataLayout;
use unica_work_control::{cancellation::CancellationToken, provider_deadline::ProviderDeadline};
use unica_workspace::actor::ProviderRootBinding;
use unica_workspace::apply::ApplyStagedState;

fn unavailable(error: impl std::fmt::Display) -> ApplyStagingError {
    ApplyStagingError::new(
        ApplyStagingErrorKind::UnsupportedProvider,
        error.to_string(),
    )
}

fn is_reference_input(path: &Path) -> bool {
    path != Path::new("ConfigDumpInfo.xml")
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("xml") || ext.eq_ignore_ascii_case("bsl"))
}

#[derive(Default)]
struct CachedReferences {
    snapshot_id: Option<[u8; 32]>,
    entries: BTreeMap<PathBuf, String>,
    index: ReferenceIndex,
    history_loaded: bool,
    history: Option<IndexHistory>,
}

#[derive(Default)]
pub(crate) struct GitReferences {
    cache: Mutex<CachedReferences>,
    warming_started: AtomicBool,
}

impl GitReferences {
    pub(crate) fn start(self: &Arc<Self>, binding: &ProviderRootBinding) {
        if self.warming_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let binding = binding.clone();
        let index = Arc::downgrade(self);
        let started = std::thread::Builder::new()
            .name("unica-git-references".into())
            .spawn(move || {
                let Some(index) = index.upgrade() else {
                    return;
                };
                let cancellation = CancellationToken::new();
                let deadline = ProviderDeadline::no_deadline();
                let result = GitSourceSnapshot::capture(&binding, &cancellation, deadline)
                    .map_err(unavailable)
                    .and_then(|snapshot| {
                        if let Some(snapshot) = snapshot {
                            drop(index.with_current(&snapshot, &cancellation, deadline, None)?);
                        }
                        Ok(())
                    });
                if result.is_err() {
                    index.warming_started.store(false, Ordering::Release);
                }
            });
        if started.is_err() {
            self.warming_started.store(false, Ordering::Release);
        }
    }

    pub(crate) fn candidates(
        &self,
        snapshot: &GitSourceSnapshot,
        layout: &MetadataLayout,
        name: &str,
        cancellation: &CancellationToken,
        deadline: ProviderDeadline,
        progress: Option<&dyn Fn(usize, usize)>,
    ) -> Result<Vec<PathBuf>, ApplyStagingError> {
        let payload = PathBuf::from(layout.directory).join(name);
        let descriptor = payload.with_extension("xml");
        let bytes = snapshot
            .read_blob(&descriptor, cancellation, deadline)
            .map_err(unavailable)?;
        let query = ReferenceQuery::new(layout, name, &bytes, |form| {
            snapshot
                .read_blob(
                    &payload.join("Forms").join(form).with_extension("xml"),
                    cancellation,
                    deadline,
                )
                .map_err(|error| error.to_string())
        })
        .map_err(unavailable)?;
        let Some(ids) = query.index_ids() else {
            return Ok(snapshot
                .entries()
                .keys()
                .filter(|path| is_reference_input(path))
                .cloned()
                .collect());
        };
        if !ReferenceIndex::supports_kind(layout.tag) {
            return Ok(snapshot
                .entries()
                .keys()
                .filter(|path| {
                    is_reference_input(path)
                        || (layout.tag == "XDTOPackage"
                            && path
                                .file_name()
                                .is_some_and(|name| name.eq_ignore_ascii_case("Package.bin"))
                            && path
                                .iter()
                                .next()
                                .is_some_and(|folder| folder.eq_ignore_ascii_case("XDTOPackages")))
                })
                .cloned()
                .collect());
        }
        let cache = self.with_current(snapshot, cancellation, deadline, progress)?;
        let paths = cache
            .index
            .candidates_for(layout.tag, name, &ids)
            .ok_or_else(|| unavailable("Git reference index did not cover the object kind"))?;
        Ok(paths.into_iter().map(Path::to_owned).collect())
    }

    fn with_current(
        &self,
        snapshot: &GitSourceSnapshot,
        cancellation: &CancellationToken,
        deadline: ProviderDeadline,
        progress: Option<&dyn Fn(usize, usize)>,
    ) -> Result<MutexGuard<'_, CachedReferences>, ApplyStagingError> {
        let mut cache = loop {
            match self.cache.try_lock() {
                Ok(cache) => break cache,
                Err(TryLockError::Poisoned(_)) => {
                    return Err(unavailable("Git reference index unavailable"));
                }
                Err(TryLockError::WouldBlock) => {
                    if cancellation.is_cancelled() || deadline.is_elapsed() {
                        return Err(ApplyStagingError::new(
                            ApplyStagingErrorKind::Cancelled,
                            "waiting for the Git reference index was cancelled",
                        ));
                    }
                    std::thread::sleep(super::name_index::NAME_INDEX_YIELD_POLL);
                }
            }
        };
        if !cache.history_loaded {
            cache.history = IndexHistory::open(snapshot.source_root());
            if let Some(index) = cache.history.as_ref().and_then(IndexHistory::read) {
                cache.index = index;
            }
            cache.history_loaded = true;
        }
        if cache.snapshot_id != Some(snapshot.id()) {
            cache.snapshot_id = None;
            let changed: Vec<_> = snapshot
                .entries()
                .iter()
                .filter_map(|(path, entry)| {
                    (is_reference_input(path)
                        && cache.entries.get(path).map(String::as_str) != Some(entry.oid()))
                    .then_some(path.clone())
                })
                .collect();
            let removed: Vec<_> = cache
                .entries
                .keys()
                .filter(|path| !snapshot.entries().contains_key(*path))
                .cloned()
                .collect();
            let inputs_changed = !changed.is_empty() || !removed.is_empty();
            for path in removed {
                cache.index.remove(&path);
                cache.entries.remove(&path);
            }
            let total = changed.len();
            let mut done = 0;
            snapshot
                .read_blobs(&changed, cancellation, deadline, |path, bytes| {
                    cache.index.replace(path, bytes);
                    cache
                        .entries
                        .insert(path.to_owned(), snapshot.entries()[path].oid().to_owned());
                    done += 1;
                    if let Some(report) = progress.filter(|_| {
                        done == total || done.is_multiple_of(total.div_ceil(100).max(1))
                    }) {
                        report(done, total);
                    }
                    Ok(())
                })
                .map_err(unavailable)?;
            cache.snapshot_id = Some(snapshot.id());
            cache.index.finish_verifying_history();
            if let Some(history) = cache.history.as_ref().filter(|_| inputs_changed) {
                history.save(&cache.index);
            }
        }
        Ok(cache)
    }
}

pub(crate) struct GitRemovalProposal<'a> {
    workspace: &'a mut ApplyStagedState,
    snapshot: &'a GitSourceSnapshot,
    deadline: ProviderDeadline,
    cancellation: &'a CancellationToken,
    blobs: BTreeMap<PathBuf, Vec<u8>>,
    updated: BTreeMap<PathBuf, Option<Vec<u8>>>,
    conflicts: BTreeSet<PathBuf>,
}

impl<'a> GitRemovalProposal<'a> {
    pub(crate) fn new(
        workspace: &'a mut ApplyStagedState,
        snapshot: &'a GitSourceSnapshot,
        deadline: ProviderDeadline,
        cancellation: &'a CancellationToken,
    ) -> Self {
        Self {
            workspace,
            snapshot,
            deadline,
            cancellation,
            blobs: BTreeMap::new(),
            updated: BTreeMap::new(),
            conflicts: BTreeSet::new(),
        }
    }

    pub(crate) fn preload(&mut self, paths: &[PathBuf]) -> Result<(), ApplyStagingError> {
        self.snapshot
            .read_blobs(paths, self.cancellation, self.deadline, |path, bytes| {
                self.blobs.insert(path.to_owned(), bytes.to_vec());
                Ok(())
            })
            .map_err(unavailable)
    }

    pub(crate) fn proposal(&mut self) -> ApplyProposal<'_> {
        ApplyProposal::from_port(self)
    }

    pub(crate) fn into_conflicts(self) -> BTreeSet<PathBuf> {
        self.conflicts
    }

    fn live_preimage(
        &mut self,
        path: &Path,
        expected: &[u8],
    ) -> Result<Option<Vec<u8>>, ApplyStagingError> {
        let actual = self.workspace.read(path)?;
        if !actual
            .as_deref()
            .is_some_and(|bytes| corresponds(path, bytes, expected))
        {
            self.conflicts.insert(path.to_owned());
        }
        Ok(actual)
    }

    fn paths_under(&self, relative: &Path) -> Vec<PathBuf> {
        let mut paths: BTreeSet<_> = self
            .snapshot
            .entries()
            .range(relative.to_owned()..)
            .take_while(|(path, _)| path.starts_with(relative))
            .map(|(path, _)| path.clone())
            .collect();
        for (path, value) in &self.updated {
            if path.starts_with(relative) {
                if value.is_some() {
                    paths.insert(path.clone());
                } else {
                    paths.remove(path);
                }
            }
        }
        paths.into_iter().collect()
    }
}

fn xml_or_bsl(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("xml") || ext.eq_ignore_ascii_case("bsl"))
}

fn without_crlf(bytes: &[u8]) -> impl Iterator<Item = u8> + '_ {
    bytes.iter().enumerate().filter_map(|(index, byte)| {
        (*byte != b'\r' || bytes.get(index + 1) != Some(&b'\n')).then_some(*byte)
    })
}

fn corresponds(path: &Path, live: &[u8], snapshot: &[u8]) -> bool {
    live == snapshot || (xml_or_bsl(path) && without_crlf(live).eq(snapshot.iter().copied()))
}

fn physical_image(path: &Path, live: &[u8], replacement: &[u8]) -> Vec<u8> {
    if !xml_or_bsl(path)
        || !live.windows(2).any(|pair| pair == b"\r\n")
        || live
            .iter()
            .enumerate()
            .any(|(index, byte)| *byte == b'\n' && (index == 0 || live[index - 1] != b'\r'))
    {
        return replacement.to_vec();
    }
    let mut output = Vec::with_capacity(replacement.len());
    for byte in without_crlf(replacement) {
        if byte == b'\n' {
            output.push(b'\r');
        }
        output.push(byte);
    }
    output
}

impl SourceProposal for GitRemovalProposal<'_> {
    fn checkpoint(&self, phase: &str) -> Result<(), ApplyStagingError> {
        SourceProposal::checkpoint(self.workspace, phase)
    }

    fn binding(&self) -> ProposalBinding {
        SourceProposal::binding(self.workspace)
    }

    fn child_names(&mut self, relative: &Path) -> Result<Vec<OsString>, ApplyStagingError> {
        let names: BTreeSet<_> = self
            .paths_under(relative)
            .iter()
            .filter_map(|path| {
                path.strip_prefix(relative)
                    .ok()?
                    .iter()
                    .next()
                    .map(OsString::from)
            })
            .collect();
        Ok(names.into_iter().collect())
    }

    fn enumerate_tree(&mut self, relative: &Path) -> Result<Vec<PathBuf>, ApplyStagingError> {
        Ok(self.paths_under(relative))
    }

    fn enumerate_tree_with_root_absence(
        &mut self,
        relative: &Path,
    ) -> Result<(Vec<PathBuf>, bool), ApplyStagingError> {
        let paths = self.paths_under(relative);
        let absent = paths.is_empty();
        Ok((paths, absent))
    }

    fn read(&mut self, path: &Path) -> Result<Option<Vec<u8>>, ApplyStagingError> {
        if let Some(value) = self.updated.get(path) {
            return Ok(value.clone());
        }
        if let Some(bytes) = self.blobs.get(path) {
            return Ok(Some(bytes.clone()));
        }
        if !self.snapshot.entries().contains_key(path) {
            return Ok(None);
        }
        let bytes = self
            .snapshot
            .read_blob(path, self.cancellation, self.deadline)
            .map_err(unavailable)?;
        self.blobs.insert(path.to_owned(), bytes.clone());
        Ok(Some(bytes))
    }

    fn retained_relative_path(&mut self, relative: &Path) -> Result<PathBuf, ApplyStagingError> {
        Ok(relative.to_owned())
    }

    fn require_exact_path_spelling(&mut self, relative: &Path) -> Result<(), ApplyStagingError> {
        self.workspace.require_exact_path_spelling(relative)
    }

    fn read_bounded(
        &mut self,
        path: &Path,
        limit: usize,
    ) -> Result<Option<Vec<u8>>, ApplyStagingError> {
        if self.updated.contains_key(path) || self.blobs.contains_key(path) {
            let bytes = self.read(path)?;
            if bytes.as_ref().is_some_and(|bytes| bytes.len() > limit) {
                return Err(unavailable(
                    "Git source blob exceeds the planning read limit",
                ));
            }
            return Ok(bytes);
        }
        if !self.snapshot.entries().contains_key(path) {
            return Ok(None);
        }
        let bytes = self
            .snapshot
            .read_blob_bounded(path, limit, self.cancellation, self.deadline)
            .map_err(unavailable)?;
        self.blobs.insert(path.to_owned(), bytes.clone());
        Ok(Some(bytes))
    }

    fn original_image(&self, relative: &Path) -> Option<&[u8]> {
        self.blobs.get(relative).map(Vec::as_slice)
    }

    fn read_guarded_bounded(
        &mut self,
        relative: &Path,
        limit: usize,
    ) -> Result<Option<Vec<u8>>, ApplyStagingError> {
        self.read_bounded(relative, limit)
    }

    fn create(&mut self, relative: &Path, bytes: Vec<u8>) -> Result<(), ApplyStagingError> {
        self.workspace.create(relative, bytes.clone())?;
        self.updated.insert(relative.to_owned(), Some(bytes));
        Ok(())
    }

    fn replace(
        &mut self,
        relative: &Path,
        expected: &[u8],
        bytes: Vec<u8>,
    ) -> Result<(), ApplyStagingError> {
        if let Some(actual) = self.live_preimage(relative, expected)? {
            self.workspace
                .replace(relative, &actual, physical_image(relative, &actual, &bytes))?;
        } else {
            self.workspace.create(relative, bytes.clone())?;
        }
        self.updated.insert(relative.to_owned(), Some(bytes));
        Ok(())
    }

    fn remove(&mut self, relative: &Path, expected: &[u8]) -> Result<(), ApplyStagingError> {
        if let Some(actual) = self.live_preimage(relative, expected)? {
            self.workspace.remove(relative, &actual)?;
        }
        self.updated.insert(relative.to_owned(), None);
        Ok(())
    }

    fn remove_owned_directories(
        &mut self,
        payload: &Path,
        descriptor: &Path,
        collection: &Path,
    ) -> Result<(), ApplyStagingError> {
        if !self.conflicts.contains(descriptor) {
            self.workspace
                .remove_owned_directories(payload, descriptor, collection)?;
        }
        Ok(())
    }

    fn planned_changes(&self) -> Vec<StagedApplyChange> {
        self.workspace.planned_changes()
    }
}

pub(crate) struct GitRemovalFence {
    binding: unica_workspace::actor::ProviderRootBinding,
    snapshot_id: [u8; 32],
    conflicts: BTreeSet<PathBuf>,
}

impl GitRemovalFence {
    pub(crate) fn new(
        binding: &unica_workspace::actor::ProviderRootBinding,
        snapshot: &GitSourceSnapshot,
        conflicts: BTreeSet<PathBuf>,
    ) -> Self {
        Self {
            binding: binding.clone(),
            snapshot_id: snapshot.id(),
            conflicts,
        }
    }
}

impl std::fmt::Debug for GitRemovalFence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitRemovalFence").finish_non_exhaustive()
    }
}

impl unica_workspace::apply::ReferenceProjection for GitRemovalFence {
    fn root_identity(&self) -> unica_source_contract::read::FileIdentity {
        self.binding.retained_root().identity()
    }

    fn fingerprint(&self) -> [u8; 32] {
        self.snapshot_id
    }

    fn validate(
        &self,
        phase: unica_workspace::apply::ReferenceProjectionPhase<'_>,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
        checkpoint: &mut dyn FnMut() -> Result<(), ApplyStagingError>,
    ) -> Result<(), ApplyStagingError> {
        checkpoint()?;
        if matches!(
            phase,
            unica_workspace::apply::ReferenceProjectionPhase::Preview
        ) {
            return Ok(());
        }
        if !self.conflicts.is_empty() {
            return Err(ApplyStagingError::new(
                ApplyStagingErrorKind::ConcurrentRevision,
                "a file changed by the removal differs from the Git snapshot",
            ));
        }
        let current = GitSourceSnapshot::capture(&self.binding, cancellation, deadline);
        checkpoint()?;
        let current = current.map_err(unavailable)?;
        if current.as_ref().map(GitSourceSnapshot::id) != Some(self.snapshot_id) {
            return Err(ApplyStagingError::new(
                ApplyStagingErrorKind::ConcurrentRevision,
                "the Git index changed after preview",
            ));
        }
        Ok(())
    }
}
