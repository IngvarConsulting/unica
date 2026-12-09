//! Observed candidates shared by metadata search and removal planning.
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use unica_metadata_designer::remove::reference_query::{ReferenceIndex, ReferenceQuery};
use unica_source_contract::proposal::{ApplyStagingError, ApplyStagingErrorKind, SourceProposal};
use unica_source_contract::read::FileIdentity;
use unica_source_designer::layout::MetadataLayout;
use unica_workspace::actor::ProviderRootBinding;
use unica_workspace::apply::{ApplyStagedState, ReferenceProjection, ReferenceProjectionPhase};
use unica_workspace::read::{ObservedSourceIndex, ObservedSourceTree, UnobservedInput};
use unica_workspace::state_fs::{self, StateDirectory};

// resource-limit: reference-index.history-bytes
// class: retention
// unit: bytes
// scope: source-set
// value: 134217728
// resource: Дисковый снимок разобранных ссылок одного набора исходников.
// status: unproven
// origin: #2168
// problem: произвольный кеш не должен требовать неограниченной памяти
// on-reach: заново извлекаем ссылки из подтверждённых входов
const MAX_HISTORY_BYTES: usize = 128 * 1024 * 1024;

struct IndexHistory {
    directory: StateDirectory,
    name: String,
}

impl IndexHistory {
    fn open(binding: &ProviderRootBinding) -> Option<Self> {
        let path = unica_bootstrap::provider_state_root().ok()?;
        let path = state_fs::state_root_with_resolved_ancestors(&path).ok()?;
        if path.starts_with(binding.source_root()) {
            return None;
        }
        let parent = StateDirectory::open_or_create(&path).ok()?;
        let label = OsStr::new("source-reference-index");
        let directory = parent
            .retain_directory_child(label)
            .or_else(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    let _ = state_fs::create_state_directory_child(
                        &parent.open_retained_handle()?,
                        label,
                    );
                    parent.retain_directory_child(label)
                } else {
                    Err(error)
                }
            })
            .ok()?;
        directory.verify_owner_only().ok()?;
        let path_key =
            unica_workspace::paths::stable_path_identity_bytes(binding.source_root()).ok()?;
        let name = format!(
            "v3-{}-{:x}.index",
            env!("CARGO_PKG_VERSION"),
            Sha256::digest(path_key)
        );
        Some(Self { directory, name })
    }

    fn read(&self) -> Option<ReferenceIndex> {
        let file = self
            .directory
            .retain_regular_child(OsStr::new(&self.name))
            .ok()?;
        if file.hard_link_count().ok()? != 1 {
            return None;
        }
        state_fs::verify_state_owner_only(&file.open_retained_handle().ok()?).ok()?;
        let bytes = file.read_bounded(MAX_HISTORY_BYTES).ok()?;
        let (checksum, payload) = bytes.split_at_checked(32)?;
        if &Sha256::digest(payload)[..] != checksum {
            return None;
        }
        Some(ReferenceIndex::from_history(payload))
    }

    fn save(&self, index: &ReferenceIndex) {
        let Ok(bytes) = index.snapshot() else {
            return;
        };
        if bytes.len() > MAX_HISTORY_BYTES - 32 || self.directory.verify_owner_only().is_err() {
            return;
        }
        let Ok(parent) = self.directory.open_retained_handle() else {
            return;
        };
        let name = format!(".stage-{}", uuid::Uuid::new_v4());
        let name = OsStr::new(&name);
        let Ok(mut stage) = state_fs::create_state_file_child(&parent, name) else {
            return;
        };
        let Ok(identity) = state_fs::state_file_identity(&stage) else {
            return;
        };
        let written = stage
            .write_all(&Sha256::digest(&bytes))
            .and_then(|()| stage.write_all(&bytes))
            .and_then(|()| stage.sync_all());
        if written
            .and_then(|()| {
                state_fs::replace_state_regular_child(
                    &parent,
                    name,
                    identity,
                    &stage,
                    OsStr::new(&self.name),
                )
            })
            .is_err()
        {
            let _ = state_fs::remove_state_regular_child(&parent, name, identity, &stage);
        }
    }
}

#[cfg(test)]
#[test]
fn index_history_reopens_without_admitting_unverified_edges() {
    if !ObservedSourceTree::is_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let parent = StateDirectory::open(tmp.path()).unwrap();
    let label = OsStr::new("reference-cache");
    state_fs::create_state_directory_child(&parent.open_retained_handle().unwrap(), label).unwrap();
    let directory = parent.retain_directory_child(label).unwrap();
    let history = IndexHistory {
        directory,
        name: "fixture.json".to_owned(),
    };
    let path = Path::new("CommonModules/Calls/Ext/Module.bsl");
    let bytes = b"Catalogs.Item.EmptyRef();";
    let mut before = ReferenceIndex::default();
    before.replace(path, bytes);
    history.save(&before);
    let mut after = history.read().expect("published history must be reusable");
    assert!(after
        .candidates_for("Catalog", "Item", &[])
        .unwrap()
        .is_empty());
    after.replace(path, bytes);
    assert_eq!(
        after.candidates_for("Catalog", "Item", &[]).unwrap(),
        [path].into()
    );
}

#[derive(Default)]
struct ObservedReferenceIndex(ReferenceIndex);

fn is_reference_input(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("xml") || e.eq_ignore_ascii_case("bsl"))
}

impl ObservedSourceIndex for ObservedReferenceIndex {
    fn includes(&self, path: &Path) -> bool {
        is_reference_input(path)
    }
    fn remove(&mut self, path: &Path) {
        self.0.remove(path);
    }
    fn replace(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.0.replace(path, bytes);
        Ok(())
    }
}

struct Cache {
    tree: ObservedSourceTree,
    index: ObservedReferenceIndex,
    history: Option<IndexHistory>,
    initial_verification: bool,
}

#[derive(Default)]
pub(crate) struct SourceReferenceIndex {
    cache: Mutex<Option<Cache>>,
    progress: Mutex<Option<(usize, usize)>>,
    warming_started: AtomicBool,
}

fn provider(error: impl fmt::Display) -> ApplyStagingError {
    ApplyStagingError::new(
        ApplyStagingErrorKind::UnsupportedProvider,
        error.to_string(),
    )
}

pub(crate) struct ReferenceCandidates {
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) unobserved: Vec<UnobservedInput>,
}

impl SourceReferenceIndex {
    fn with_current<T>(
        &self,
        binding: &ProviderRootBinding,
        checkpoint: &mut dyn FnMut() -> Result<(), ApplyStagingError>,
        progress: Option<&dyn Fn(usize, usize)>,
        consume: impl FnOnce(&Cache, Vec<UnobservedInput>) -> Result<Option<T>, ApplyStagingError>,
    ) -> Result<Option<T>, ApplyStagingError> {
        let mut last = None;
        let mut slot = loop {
            match self.cache.try_lock() {
                Ok(slot) => break slot,
                Err(std::sync::TryLockError::Poisoned(_)) => {
                    return Err(provider("reference index unavailable"));
                }
                Err(std::sync::TryLockError::WouldBlock) => {
                    checkpoint()?;
                    if let Some(report) = progress {
                        let counts = *self
                            .progress
                            .lock()
                            .map_err(|_| provider("reference index progress unavailable"))?;
                        if counts != last {
                            if let Some((done, total)) = counts {
                                report(done, total);
                            }
                            last = counts;
                        }
                    }
                    std::thread::sleep(crate::infrastructure::name_index::NAME_INDEX_YIELD_POLL);
                }
            }
        };
        let cache = match slot.as_mut() {
            Some(cache) => cache,
            None => {
                // resource-limit: reference-index.observed-entries
                // class: retention
                // unit: count
                // scope: source-set
                // value: 262144
                // resource: Число одновременно наблюдаемых файлов и каталогов источников.
                // status: unproven
                // origin: #2168
                // problem: непокрытые пути читаются при поиске
                // on-reach: оставшиеся входы читаются напрямую
                const OBSERVED_ENTRIES: usize = 262144;
                let tree = match binding.observe_source_tree(OBSERVED_ENTRIES) {
                    Ok(tree) => tree,
                    Err(_) => return Ok(None),
                };
                let history = IndexHistory::open(binding);
                let previous = history
                    .as_ref()
                    .and_then(IndexHistory::read)
                    .unwrap_or_default();
                slot.insert(Cache {
                    tree,
                    index: ObservedReferenceIndex(previous),
                    history,
                    initial_verification: true,
                })
            }
        };
        let mut stopped = None;
        let report = |done, total| {
            if let Ok(mut state) = self.progress.lock() {
                *state = Some((done, total));
            }
            if let Some(emit) = progress {
                emit(done, total);
            }
        };
        if let Ok(mut state) = self.progress.lock() {
            *state = None;
        }
        let observed = cache.tree.synchronize(&mut cache.index, Some(&report), || {
            checkpoint().map_err(|error| {
                stopped = Some(error);
                io::Error::new(io::ErrorKind::Interrupted, "reference observation stopped")
            })
        });
        let unobserved = match observed {
            Ok(inputs) => inputs,
            Err(_) => {
                // Discard the partial index. Planning can use guarded reads;
                // an already issued indexed token must acquire a fresh proof.
                *slot = None;
                return match stopped {
                    Some(error) => Err(error),
                    None => Ok(None),
                };
            }
        };
        if std::mem::take(&mut cache.initial_verification) {
            cache.index.0.finish_verifying_history();
            if let Some(history) = &cache.history {
                history.save(&cache.index.0);
            }
        }
        consume(cache, unobserved)
    }

    pub(crate) fn start(self: &Arc<Self>, binding: &ProviderRootBinding) {
        if !ObservedSourceTree::is_available()
            || binding.source_format() != unica_source_contract::SourceFormat::PlatformXml
            || self.warming_started.swap(true, Ordering::AcqRel)
        {
            return;
        }
        let binding = binding.clone();
        let index = Arc::downgrade(self);
        let started = std::thread::Builder::new()
            .name("unica-source-references".to_owned())
            .spawn(move || {
                let Some(index) = index.upgrade() else {
                    return;
                };
                let result = index.with_current(
                    &binding,
                    &mut || {
                        if Arc::strong_count(&index) <= 1 {
                            return Err(ApplyStagingError::new(
                                ApplyStagingErrorKind::Cancelled,
                                "source closed",
                            ));
                        }
                        Ok(())
                    },
                    None,
                    |_, _| Ok(Some(())),
                );
                if !matches!(result, Ok(Some(()))) {
                    index.warming_started.store(false, Ordering::Release);
                }
            });
        if started.is_err() {
            self.warming_started.store(false, Ordering::Release);
        }
    }

    pub(crate) fn candidates(
        &self,
        binding: &ProviderRootBinding,
        kind: &str,
        name: &str,
        ids: &[uuid::Uuid],
        checkpoint: &mut dyn FnMut() -> Result<(), ApplyStagingError>,
        progress: &dyn Fn(usize, usize),
    ) -> Result<Option<ReferenceCandidates>, ApplyStagingError> {
        if !ObservedSourceTree::is_available() || !ReferenceIndex::supports_kind(kind) {
            return Ok(None);
        }
        let select = |cache: &Cache, unobserved| {
            Ok(cache
                .index
                .0
                .candidates_for(kind, name, ids)
                .map(|paths| ReferenceCandidates {
                    paths: paths.into_iter().map(Path::to_owned).collect(),
                    unobserved,
                }))
        };
        if let Some(selection) = self.with_current(binding, checkpoint, Some(progress), select)? {
            return Ok(Some(selection));
        }
        self.with_current(binding, checkpoint, Some(progress), select)
    }
}

struct RemovalTarget {
    layout: &'static MetadataLayout,
    name: String,
    ids: Vec<uuid::Uuid>,
}

struct Selection {
    paths: BTreeSet<PathBuf>,
    digests: BTreeMap<PathBuf, Option<[u8; 32]>>,
    subsystem_parents: BTreeMap<PathBuf, Option<[u8; 32]>>,
}

impl SourceReferenceIndex {
    fn removal_selection(
        &self,
        binding: &ProviderRootBinding,
        target: &RemovalTarget,
        checkpoint: &mut dyn FnMut() -> Result<(), ApplyStagingError>,
        phase: ReferenceProjectionPhase<'_>,
        expected: Option<&Selection>,
        progress: Option<&dyn Fn(usize, usize)>,
    ) -> Result<Option<Selection>, ApplyStagingError> {
        self.with_current(binding, checkpoint, progress, |cache, unobserved| {
            let candidates =
                cache
                    .index
                    .0
                    .candidates_for(target.layout.tag, &target.name, &target.ids);
            let Some(candidates) = candidates else {
                return Ok(None);
            };
            let parent_digest = |path: &Path| match binding
                .retained_root()
                .read_relative_regular_bounded(path, usize::MAX)
            {
                Ok(bytes) => Ok(Some(Sha256::digest(&bytes).into())),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(provider(error)),
            };
            if let Some(expected) = expected {
                let changed_by_transaction = |path: &Path| match phase {
                    ReferenceProjectionPhase::BeforePublication => false,
                    ReferenceProjectionPhase::AfterPublication { changes, .. } => {
                        changes.iter().any(|change| {
                            change.path == path
                                || change.after.is_none() && path.starts_with(&change.path)
                        })
                    }
                };
                if expected.digests.iter().any(|(path, digest)| {
                    !changed_by_transaction(path) && cache.index.0.observed_digest(path) != *digest
                }) {
                    return Err(ApplyStagingError::new(
                        ApplyStagingErrorKind::ConcurrentRevision,
                        "metadata reference input contents changed",
                    ));
                }
                for (path, digest) in &expected.subsystem_parents {
                    if !changed_by_transaction(path) && parent_digest(path)? != *digest {
                        return Err(ApplyStagingError::new(
                            ApplyStagingErrorKind::ConcurrentRevision,
                            "subsystem ancestry changed",
                        ));
                    }
                }
            }
            let mut recoveries = Vec::new();
            if let ReferenceProjectionPhase::AfterPublication {
                recoveries: published,
                ..
            } = phase
            {
                for item in published {
                    let expected = (
                        item.identity,
                        item.kind == unica_workspace::apply::ReferenceProjectionKind::Directory,
                    );
                    if cache.tree.named_entry(&item.path).map_err(provider)? != expected {
                        return Err(ApplyStagingError::new(
                            ApplyStagingErrorKind::ConcurrentRevision,
                            "recovery path changed identity",
                        ));
                    }
                    recoveries.push(&item.path);
                }
            }
            let payload = Path::new(target.layout.directory).join(&target.name);
            let descriptor = payload.with_extension("xml");
            let outside_owner = |path: &Path| {
                path != Path::new("Configuration.xml")
                    && path != descriptor
                    && !path.starts_with(&payload)
                    && !recoveries.iter().any(|p| path.starts_with(p))
            };
            let paths = candidates
                .into_iter()
                .filter(|p| outside_owner(p))
                .map(Path::to_owned)
                .collect::<BTreeSet<_>>();
            let digests = paths
                .iter()
                .cloned()
                .chain(std::iter::once(PathBuf::from("Configuration.xml")))
                .map(|path| {
                    let digest = cache.index.0.observed_digest(&path);
                    (path, digest)
                })
                .collect();
            if unobserved.iter().any(|input| match input {
                UnobservedInput::File(path) => is_reference_input(path) && outside_owner(path),
                UnobservedInput::Directory(path) => outside_owner(path),
            }) {
                return Ok(None);
            }
            let parents = paths
                .iter()
                .filter_map(|path| {
                    unica_metadata_designer::remove::subsystem_parent_descriptors(path)
                })
                .flatten()
                .collect::<BTreeSet<_>>();
            let subsystem_parents = parents
                .into_iter()
                .map(|path| parent_digest(&path).map(|digest| (path, digest)))
                .collect::<Result<_, _>>()?;
            Ok(Some(Selection {
                paths,
                digests,
                subsystem_parents,
            }))
        })
    }

    pub(crate) fn bind_removal(
        self: &Arc<Self>,
        binding: &ProviderRootBinding,
        staged: &mut ApplyStagedState,
        layout: &'static MetadataLayout,
        name: &str,
        progress: Option<&dyn Fn(usize, usize)>,
    ) -> Result<Option<Vec<PathBuf>>, ApplyStagingError> {
        if !ObservedSourceTree::is_available() || !ReferenceIndex::supports_kind(layout.tag) {
            return Ok(None);
        }
        let payload = Path::new(layout.directory).join(name);
        let Some(bytes) = staged.read(&payload.with_extension("xml"))? else {
            return Ok(None);
        };
        let Ok(query) = ReferenceQuery::new(layout, name, &bytes, |form| {
            staged
                .read(&payload.join("Forms").join(form).with_extension("xml"))
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("missing descriptor for form {form}"))
        }) else {
            return Ok(None);
        };
        let Some(ids) = query.index_ids() else {
            return Ok(None);
        };
        let target = RemovalTarget {
            layout,
            name: name.to_owned(),
            ids,
        };
        let select = || {
            self.removal_selection(
                binding,
                &target,
                &mut || SourceProposal::checkpoint(staged, "metadata references"),
                ReferenceProjectionPhase::BeforePublication,
                None,
                progress,
            )
        };
        let Some(mut selection) = (match select()? {
            Some(selection) => Some(selection),
            None => select()?,
        }) else {
            return Ok(None);
        };
        selection.paths.insert(PathBuf::from("Configuration.xml"));
        let mut hash = Sha256::new();
        hash.update(b"metadata-reference-projection-v1");
        hash.update((layout.tag.len() as u64).to_be_bytes());
        hash.update(layout.tag.as_bytes());
        hash.update((name.len() as u64).to_be_bytes());
        hash.update(name.as_bytes());
        for path in &selection.paths {
            let encoded =
                unica_workspace::paths::stable_path_identity_bytes(path).map_err(provider)?;
            hash.update((encoded.len() as u64).to_be_bytes());
            hash.update(encoded);
        }
        let candidates = selection.paths.iter().cloned().collect();
        staged.bind_reference_projection(Arc::new(RemovalProjection {
            index: self.clone(),
            binding: binding.clone(),
            target,
            selection,
            fingerprint: hash.finalize().into(),
        }))?;
        Ok(Some(candidates))
    }
}

struct RemovalProjection {
    index: Arc<SourceReferenceIndex>,
    binding: ProviderRootBinding,
    target: RemovalTarget,
    selection: Selection,
    fingerprint: [u8; 32],
}

impl fmt::Debug for RemovalProjection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemovalProjection")
            .field("name", &self.target.name)
            .finish_non_exhaustive()
    }
}

impl ReferenceProjection for RemovalProjection {
    fn root_identity(&self) -> FileIdentity {
        self.binding.retained_root().identity()
    }
    fn fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }
    fn validate(
        &self,
        phase: ReferenceProjectionPhase<'_>,
        checkpoint: &mut dyn FnMut() -> Result<(), ApplyStagingError>,
    ) -> Result<(), ApplyStagingError> {
        let stale = || {
            ApplyStagingError::new(
                ApplyStagingErrorKind::ConcurrentRevision,
                "metadata reference inputs changed",
            )
        };
        let current = self
            .index
            .removal_selection(
                &self.binding,
                &self.target,
                checkpoint,
                phase,
                Some(&self.selection),
                None,
            )?
            .ok_or_else(stale)?;
        if !current.paths.is_subset(&self.selection.paths) {
            return Err(stale());
        }
        Ok(())
    }
}
