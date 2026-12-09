//! Observed candidates shared by metadata search and removal planning.
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use unica_metadata_designer::remove::reference_query::ReferenceIndex;
use unica_source_contract::proposal::{ApplyStagingError, ApplyStagingErrorKind};
use unica_workspace::actor::ProviderRootBinding;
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

pub(crate) struct IndexHistory {
    directory: StateDirectory,
    name: String,
}

impl IndexHistory {
    pub(crate) fn open(source_root: &Path, version: &str) -> Option<Self> {
        let path = unica_bootstrap::provider_state_root().ok()?;
        let path = state_fs::state_root_with_resolved_ancestors(&path).ok()?;
        if path.starts_with(source_root) {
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
        let path_key = unica_workspace::paths::stable_path_identity_bytes(source_root).ok()?;
        let name = format!(
            "{version}-{}-{:x}.index",
            env!("CARGO_PKG_VERSION"),
            Sha256::digest(path_key)
        );
        Some(Self { directory, name })
    }

    pub(crate) fn read(&self) -> Option<ReferenceIndex> {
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

    pub(crate) fn save(&self, index: &ReferenceIndex) {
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
                let history = IndexHistory::open(binding.source_root(), "v3");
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
