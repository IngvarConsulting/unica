//! Bounded registration sorting for the root Configuration view. The root
//! publishes counts, while the owner proof still needs exact set semantics.
//! Each registration carries its position in `ChildObjects`, so a branch is
//! listed in the Designer's order although the index is sorted by key.

use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::rc::Rc;
use std::sync::{Arc, Mutex, Weak};
use unica_address::address::NodeKind;
use unica_execution_contract::view_error::ViewError;
use unica_metadata::subsystem_topology::{SubsystemMembershipIndex, SubsystemTopology};
use unica_metadata_designer::subsystem_topology::read_registered_subsystem_topology;
use unica_metadata_designer::support::SupportState;
use unica_refusal::RefusalDetail;
use unica_source_contract::read::{FileStamp, ReadFile, RetainedSourceRead, SourceDirectory};
use xml::name::OwnedName;
use xml::reader::{ParserConfig, XmlEvent};

// resource-limit: view.registration-run-bytes
// class: step
// unit: bytes
// scope: request
// value: 1048576
// resource: Объём одной отсортированной порции регистраций при потоковом чтении большого Configuration.xml.
// status: unproven
// origin: #1130
// problem: неизвестно
// on-reach: порция сбрасывается, чтение продолжается следующей
const REGISTRATION_RUN_BYTES: usize = 1024 * 1024;
const DATA_CORE_NS: &str = "http://v8.1c.ru/8.1/data/core";
const MD_NS: &str = "http://v8.1c.ru/8.3/MDClasses";

/// Kind, name and the position in `ChildObjects`; a repeated key keeps the
/// first position.
type Registration = (String, String, u64);

fn same_key(left: &Registration, right: &Registration) -> bool {
    left.0 == right.0 && left.1 == right.1
}

fn scratch_error(error: io::Error) -> ViewError {
    ViewError::detailed(
        RefusalDetail::BackendBroken,
        format!("temporary Configuration registration sort failed: {error}"),
    )
}

fn scratch_incomplete() -> ViewError {
    ViewError::detailed(
        RefusalDetail::BackendBroken,
        "temporary Configuration registration index is incomplete",
    )
}

fn source_io_error(error: io::Error) -> ViewError {
    ViewError::detailed(
        RefusalDetail::SourceUnreadable,
        format!("Configuration.xml read failed: {error}"),
    )
}

/// Binary-counter external sort: at most one anonymous run per level and
/// hence O(log N) open scratch handles. A run is owned by its File, with no
/// persistent path on Unix and delete-on-close semantics on Windows.
pub(super) struct RegistrationSorter {
    batch: Vec<Registration>,
    batch_bytes: usize,
    levels: Vec<Option<File>>,
    position: u64,
}

impl RegistrationSorter {
    pub(super) fn new() -> Self {
        Self {
            batch: Vec::new(),
            batch_bytes: 0,
            levels: Vec::new(),
            position: 0,
        }
    }

    pub(super) fn push(
        &mut self,
        kind: String,
        name: String,
        checkpoint: &dyn Fn() -> Result<(), ViewError>,
    ) -> Result<(), ViewError> {
        checkpoint()?;
        let charge = kind
            .len()
            .checked_add(name.len())
            .and_then(|length| length.checked_add(16))
            .ok_or_else(|| {
                ViewError::detailed(
                    RefusalDetail::SourceUnreadable,
                    "registration size overflow",
                )
            })?;
        if !self.batch.is_empty()
            && self.batch_bytes.saturating_add(charge) > REGISTRATION_RUN_BYTES
        {
            self.flush(checkpoint)?;
        }
        self.batch_bytes = self.batch_bytes.checked_add(charge).ok_or_else(|| {
            ViewError::detailed(
                RefusalDetail::SourceUnreadable,
                "registration batch size overflow",
            )
        })?;
        self.batch.push((kind, name, self.position));
        self.position = self.position.checked_add(1).ok_or_else(|| {
            ViewError::detailed(
                RefusalDetail::SourceUnreadable,
                "registration position overflow",
            )
        })?;
        Ok(())
    }

    fn flush(&mut self, checkpoint: &dyn Fn() -> Result<(), ViewError>) -> Result<(), ViewError> {
        if self.batch.is_empty() {
            return Ok(());
        }
        checkpoint()?;
        self.batch.sort_unstable();
        self.batch.dedup_by(|next, kept| same_key(next, kept));
        let file = tempfile::tempfile().map_err(scratch_error)?;
        let mut writer = BufWriter::new(file);
        for item in &self.batch {
            checkpoint()?;
            write_registration(&mut writer, item).map_err(scratch_error)?;
        }
        let mut file = writer
            .into_inner()
            .map_err(|error| scratch_error(error.into_error()))?;
        file.seek(SeekFrom::Start(0)).map_err(scratch_error)?;
        self.batch.clear();
        self.batch_bytes = 0;
        self.insert_run(file, checkpoint)
    }

    fn insert_run(
        &mut self,
        mut run: File,
        checkpoint: &dyn Fn() -> Result<(), ViewError>,
    ) -> Result<(), ViewError> {
        let mut level = 0;
        loop {
            checkpoint()?;
            if level == self.levels.len() {
                self.levels.push(Some(run));
                return Ok(());
            }
            match self.levels[level].take() {
                None => {
                    self.levels[level] = Some(run);
                    return Ok(());
                }
                Some(previous) => {
                    run = merge_runs(previous, run, checkpoint)?;
                    level += 1;
                }
            }
        }
    }

    pub(super) fn for_each_unique(
        mut self,
        checkpoint: &dyn Fn() -> Result<(), ViewError>,
        mut visit: impl FnMut(&str, &str) -> Result<(), ViewError>,
    ) -> Result<(), ViewError> {
        // The common small corpus never needs a scratch file.
        if self.levels.is_empty() {
            self.batch.sort_unstable();
            self.batch.dedup_by(|next, kept| same_key(next, kept));
            for (kind, name, _) in self.batch {
                checkpoint()?;
                visit(&kind, &name)?;
            }
            return Ok(());
        }
        self.flush(checkpoint)?;
        let mut combined = None;
        for run in self.levels.into_iter().flatten() {
            checkpoint()?;
            combined = Some(match combined {
                Some(previous) => merge_runs(previous, run, checkpoint)?,
                None => run,
            });
        }
        let Some(run) = combined else {
            return Ok(());
        };
        let mut reader = BufReader::new(run);
        while let Some((kind, name, _)) = read_registration(&mut reader).map_err(scratch_error)? {
            checkpoint()?;
            visit(&kind, &name)?;
        }
        Ok(())
    }

    fn into_sorted_file(
        mut self,
        checkpoint: &dyn Fn() -> Result<(), ViewError>,
    ) -> Result<File, ViewError> {
        self.flush(checkpoint)?;
        let mut combined = None;
        for run in self.levels.into_iter().flatten() {
            checkpoint()?;
            combined = Some(match combined {
                Some(previous) => merge_runs(previous, run, checkpoint)?,
                None => run,
            });
        }
        match combined {
            Some(file) => Ok(file),
            None => tempfile::tempfile().map_err(scratch_error),
        }
    }
}

impl Default for RegistrationSorter {
    fn default() -> Self {
        Self::new()
    }
}

/// Revision-scoped, anonymous disk index for root registration membership.
/// The data run is sorted and unique; a second file stores fixed-width offsets
/// so a named read requires logarithmically many seeks without keeping every
/// registration key in process memory. Both files disappear on drop.
pub struct RegistrationIndex {
    inner: Mutex<RegistrationIndexFiles>,
    count: u64,
}

/// Разобранные артефакты корня одного набора исходников: индекс регистраций
/// `Configuration.xml`, полезная нагрузка корня и состояние поддержки. Актор
/// держит один такой кеш на набор между вызовами. Запись годна, пока штамп
/// её файлов (физическая идентичность, длина, время изменения содержимого и
/// метаданных) совпадает с текущим. Штамп снимается до чтения, поэтому
/// файл, изменённый во время разбора, при следующем обращении не совпадёт
/// со штампом записи и будет разобран заново. Запись сохраняется, только
/// если штамп устоялся (обе метки времени известны и старше окна); иначе
/// файл разбирается при каждом обращении. Обхода дерева нет. Отравленная
/// блокировка сбрасывает запись, а не отказывает дальше.
pub struct RegistrationCache {
    pub(crate) git_references: Arc<super::git_removal::GitReferences>,
    /// Which modules of the set spell a name, built in the background.
    names: Arc<crate::infrastructure::name_index::SourceNameIndex>,
    registrations: Mutex<Option<(FileStamp, Arc<RegistrationIndex>)>>,
    configuration: Mutex<Option<(ConfigurationStamps, Arc<Value>)>>,
    support: Mutex<Option<RetainedSupportState>>,
    subsystems: Mutex<Option<RetainedSubsystemTopology>>,
    completion_memberships: Mutex<Option<RetainedCompletionMemberships>>,
    /// Объединённый состав планов обмена со стампами файлов, из которых он
    /// собран; отсутствующий файл записан `None`.
    exchange_membership: Mutex<Option<RetainedExchangeMembership>>,
    settle_window: std::time::Duration,
    /// Proven owner descriptors by source-root-relative path, each under the
    /// stamp it had before it was read.
    owner_evidence: Mutex<
        RetainedByDescriptor<unica_source_designer::owner::PlatformXmlSourceSetOwnerEvidence>,
    >,
    /// Top-level object synonyms (with the limits of a damaged one) by
    /// descriptor path, each under the stamp it had before it was read.
    object_synonyms: Mutex<RetainedByDescriptor<ObjectSynonym>>,
    /// Child resource diagnostics of an object by its descriptor path, under
    /// the revision of its form, template and command directories. Unlike
    /// the other records, the revision walks those directories: their files
    /// are stamped, not read.
    child_resources: Mutex<RetainedChildResources>,
    /// The background proof of all top-level descriptors has been started.
    /// Test builds start it marked, so tests that watch which files a call
    /// opens see only that call; the test of the warm-up clears the mark.
    owner_warmup: std::sync::atomic::AtomicBool,
    #[cfg(any(test, feature = "test-support"))]
    registration_builds: std::sync::atomic::AtomicUsize,
    #[cfg(any(test, feature = "test-support"))]
    after_parse: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

/// Child resource diagnostics by descriptor path, each under the revision
/// of the object's child directories.
type RetainedChildResources = std::collections::HashMap<
    std::path::PathBuf,
    (
        crate::infrastructure::v13_read_port::ChildResourceRevision,
        Arc<Vec<unica_metadata::MetaDiagnostic>>,
    ),
>;

/// Records retained per descriptor path, each under the stamp the
/// descriptor had before it was read.
type RetainedByDescriptor<T> = std::collections::HashMap<std::path::PathBuf, (FileStamp, Arc<T>)>;

/// The synonym of a top-level object as its descriptor states it: absent or
/// empty is `Ok(None)`, an unreadable property is `Err` with its reason.
pub(crate) type ObjectSynonym = Result<Option<String>, String>;

/// Timestamp granularity window: a stamp younger than this is never cached.
// resource-limit: view.registration-settle-window-ms
// class: retention
// unit: ms
// scope: cache
// value: 2000
// resource: Окно гранулярности отметки времени: файл моложе окна не кешируется в индексе регистраций и перечитывается индексом имён при следующем обходе.
// status: unproven
// origin: b054c6196 (#1457, #1481)
// problem: Отметка времени моложе окна не доказывает неизменность файла (комментарий в v13_large_configuration.rs).
// on-reach: Запись не кешируется, корень разбирается заново при следующем вызове.
pub(crate) const SETTLE_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);

impl Default for RegistrationCache {
    fn default() -> Self {
        Self {
            git_references: Default::default(),
            names: Arc::default(),
            registrations: Mutex::new(None),
            configuration: Mutex::new(None),
            support: Mutex::new(None),
            subsystems: Mutex::new(None),
            completion_memberships: Mutex::new(None),
            exchange_membership: Mutex::new(None),
            settle_window: SETTLE_WINDOW,
            owner_evidence: Mutex::new(std::collections::HashMap::new()),
            object_synonyms: Mutex::new(std::collections::HashMap::new()),
            child_resources: Mutex::new(std::collections::HashMap::new()),
            owner_warmup: std::sync::atomic::AtomicBool::new(cfg!(any(
                test,
                feature = "test-support"
            ))),
            #[cfg(any(test, feature = "test-support"))]
            registration_builds: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(any(test, feature = "test-support"))]
            after_parse: Mutex::new(None),
        }
    }
}

/// The registered subsystem topology with the stamp of every file it was
/// built from: `Configuration.xml` and each subsystem descriptor.
type RetainedSubsystemTopology = (Vec<(std::path::PathBuf, FileStamp)>, Arc<SubsystemTopology>);

/// Derived lazily from the exact retained topology, with the same invalidation.
type RetainedCompletionMemberships = (Weak<SubsystemTopology>, Arc<SubsystemMembershipIndex>);

/// Стамп регистраций в `Configuration.xml`, затем стампы описаний и составов планов.
pub(crate) struct ExchangeMembershipStamps {
    pub(crate) configuration: FileStamp,
    pub(crate) plans: Vec<(std::path::PathBuf, Option<FileStamp>)>,
}

impl ExchangeMembershipStamps {
    fn still_matches(&self, root: &SourceDirectory) -> bool {
        root.relative_file_stamp(std::path::Path::new("Configuration.xml"))
            .is_ok_and(|current| current == Some(self.configuration))
            && self.plans.iter().all(|(path, stamp)| {
                root.relative_file_stamp(path)
                    .is_ok_and(|current| current == *stamp)
            })
    }
}

type RetainedExchangeMembership = (
    ExchangeMembershipStamps,
    Arc<crate::infrastructure::v13_read::ExchangeMembership>,
);

/// Reads descriptors for the topology builder and keeps the stamp each file
/// had when its bytes were read.
struct StampedTopologyRead {
    root: Arc<SourceDirectory>,
    stamps: Arc<Mutex<Vec<(std::path::PathBuf, FileStamp)>>>,
}

impl RetainedSourceRead for StampedTopologyRead {
    fn read_regular_file(
        &mut self,
        relative: &std::path::Path,
        checkpoint: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<Vec<u8>> {
        checkpoint()?;
        let mut file = self.root.open_relative_regular_nofollow(relative)?;
        let stamp = file.stamp()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        slot_vec(&self.stamps).push((relative.to_path_buf(), stamp));
        Ok(bytes)
    }

    fn complete(self: Box<Self>, checkpoint: &mut dyn FnMut() -> io::Result<()>) -> io::Result<()> {
        checkpoint()
    }
}

fn slot_vec<T>(mutex: &Mutex<Vec<T>>) -> std::sync::MutexGuard<'_, Vec<T>> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A support state with the stamp of its marker (`None` when absent).
pub(crate) type RetainedSupportState = (Option<FileStamp>, Option<Arc<SupportState>>);

/// Stamps of every file the configuration-root payload is built from.
pub(crate) type ConfigurationStamps = [Option<FileStamp>; 5];

/// Files the configuration-root payload reads, in stamp order.
pub(crate) const CONFIGURATION_PAYLOAD_FILES: [&str; 5] = [
    "Configuration.xml",
    "Ext/ParentConfigurations.bin",
    "Ext/HomePageWorkArea.xml",
    "Ext/CommandInterface.xml",
    "Ext/ClientApplicationInterface.xml",
];

fn unreadable(error: io::Error) -> ViewError {
    ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string())
}

/// Locks one cache slot; a poisoned slot is emptied and reused.
fn slot<T>(mutex: &Mutex<Option<T>>) -> std::sync::MutexGuard<'_, Option<T>> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            *guard = None;
            mutex.clear_poison();
            guard
        }
    }
}

impl RegistrationCache {
    pub fn open_reference_index(&self, binding: &unica_workspace::actor::ProviderRootBinding) {
        if binding.source_format() != unica_source_contract::SourceFormat::PlatformXml {
            return;
        }
        if super::git_source_snapshot::GitSourceSnapshot::has_worktree(binding.source_root())
            .is_ok_and(|present| present)
        {
            self.git_references.start(binding);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn with_settle_window_for_test(window: std::time::Duration) -> Self {
        Self {
            settle_window: window,
            ..Self::default()
        }
    }

    /// Runs once after the next parse, before its stamp is checked again.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn after_next_parse_for_test(&self, hook: impl FnOnce() + Send + 'static) {
        *slot(&self.after_parse) = Some(Box::new(hook));
    }

    fn parsed(&self) {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(hook) = slot(&self.after_parse).take() {
            hook();
        }
    }

    /// The set's name index, kept with its other retained artifacts.
    pub(crate) fn names(&self) -> &Arc<crate::infrastructure::name_index::SourceNameIndex> {
        &self.names
    }

    pub(crate) fn retained_object_synonym(
        &self,
        relative: &std::path::Path,
        stamp: &FileStamp,
    ) -> Option<Arc<ObjectSynonym>> {
        let synonyms = self.object_synonyms.lock().ok()?;
        synonyms
            .get(relative)
            .filter(|(cached, _)| cached == stamp)
            .map(|(_, fact)| Arc::clone(fact))
    }

    pub(crate) fn retain_object_synonym(
        &self,
        relative: std::path::PathBuf,
        stamp: FileStamp,
        fact: Arc<ObjectSynonym>,
    ) {
        if self.retains(&stamp) {
            if let Ok(mut synonyms) = self.object_synonyms.lock() {
                synonyms.insert(relative, (stamp, fact));
            }
        }
    }

    /// Lets a test build start the descriptor warm-up of this cache.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn allow_owner_warmup_for_test(&self) {
        self.owner_warmup
            .store(false, std::sync::atomic::Ordering::Release);
    }

    /// True for the one caller that starts the descriptor warm-up.
    pub(crate) fn claim_owner_warmup(&self) -> bool {
        !self
            .owner_warmup
            .swap(true, std::sync::atomic::Ordering::AcqRel)
    }

    pub(crate) fn retained_owner_evidence(
        &self,
        relative: &std::path::Path,
        stamp: &FileStamp,
    ) -> Option<Arc<unica_source_designer::owner::PlatformXmlSourceSetOwnerEvidence>> {
        let owners = self.owner_evidence.lock().ok()?;
        owners
            .get(relative)
            .filter(|(cached, _)| cached == stamp)
            .map(|(_, evidence)| Arc::clone(evidence))
    }

    pub(crate) fn retain_owner_evidence(
        &self,
        relative: std::path::PathBuf,
        stamp: FileStamp,
        evidence: Arc<unica_source_designer::owner::PlatformXmlSourceSetOwnerEvidence>,
    ) {
        if self.retains(&stamp) {
            if let Ok(mut owners) = self.owner_evidence.lock() {
                owners.insert(relative, (stamp, evidence));
            }
        }
    }

    pub(crate) fn retained_child_resources(
        &self,
        descriptor: &std::path::Path,
        revision: &crate::infrastructure::v13_read_port::ChildResourceRevision,
    ) -> Option<Arc<Vec<unica_metadata::MetaDiagnostic>>> {
        let retained = self.child_resources.lock().ok()?;
        retained
            .get(descriptor)
            .filter(|(cached, _)| cached == revision)
            .map(|(_, diagnostics)| Arc::clone(diagnostics))
    }

    /// Kept only when every file of the revision has a settled stamp.
    pub(crate) fn retain_child_resources(
        &self,
        descriptor: std::path::PathBuf,
        revision: crate::infrastructure::v13_read_port::ChildResourceRevision,
        diagnostics: Arc<Vec<unica_metadata::MetaDiagnostic>>,
    ) {
        if revision.file_stamps().all(|stamp| self.retains(stamp)) {
            if let Ok(mut retained) = self.child_resources.lock() {
                retained.insert(descriptor, (revision, diagnostics));
            }
        }
    }

    fn retains(&self, stamp: &FileStamp) -> bool {
        stamp.settled(std::time::SystemTime::now(), self.settle_window)
    }

    /// The registration index of `Configuration.xml` under `root`, parsed
    /// again unless a settled, unchanged stamp proves the retained one.
    pub fn registrations(
        &self,
        root: &SourceDirectory,
        checkpoint: &dyn Fn() -> Result<(), ViewError>,
    ) -> Result<Arc<RegistrationIndex>, ViewError> {
        checkpoint()?;
        let file = root
            .open_relative_regular_nofollow(std::path::Path::new("Configuration.xml"))
            .map_err(unreadable)?;
        let stamp = file.stamp().map_err(unreadable)?;
        // A retained index whose scratch files were poisoned by a panicking
        // reader counts as absent and is rebuilt.
        if let Some((cached, index)) = slot(&self.registrations).as_ref() {
            if *cached == stamp && !index.inner.is_poisoned() {
                return Ok(Arc::clone(index));
            }
        }
        #[cfg(any(test, feature = "test-support"))]
        self.registration_builds
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let built = Arc::new(read_configuration_registration_index(file, checkpoint)?);
        self.parsed();
        checkpoint()?;
        *slot(&self.registrations) = self.retains(&stamp).then(|| (stamp, Arc::clone(&built)));
        Ok(built)
    }

    /// The configuration-root payload, rebuilt unless settled, unchanged
    /// stamps of all its files prove the retained one. The stamps are taken
    /// before `build` reads the files, so a file changed meanwhile mismatches
    /// on the next use.
    pub(crate) fn configuration_payload(
        &self,
        root: &SourceDirectory,
        build: impl FnOnce() -> Result<Value, ViewError>,
    ) -> Result<Arc<Value>, ViewError> {
        let stamps = configuration_stamps(root)?;
        if let Some((cached, payload)) = slot(&self.configuration).as_ref() {
            if *cached == stamps {
                return Ok(Arc::clone(payload));
            }
        }
        let built = Arc::new(build()?);
        self.parsed();
        let settled = stamps.iter().flatten().all(|stamp| self.retains(stamp));
        *slot(&self.configuration) = settled.then(|| (stamps, Arc::clone(&built)));
        Ok(built)
    }

    /// Стамп прочитанных регистраций, подтверждённый тем же удержанным разбором.
    pub(crate) fn configuration_stamp_for_payload(
        &self,
        payload: &Arc<Value>,
    ) -> Option<FileStamp> {
        let retained = slot(&self.configuration);
        let (stamps, cached) = retained.as_ref()?;
        if !Arc::ptr_eq(cached, payload) {
            return None;
        }
        stamps[0]
    }

    pub(crate) fn configuration_stamp_for_index(
        &self,
        index: &Arc<RegistrationIndex>,
    ) -> Option<FileStamp> {
        let retained = slot(&self.registrations);
        let (stamp, cached) = retained.as_ref()?;
        Arc::ptr_eq(cached, index).then_some(*stamp)
    }

    /// The parsed support state of `Ext/ParentConfigurations.bin` (`None`
    /// when absent) with the stamp it was read under.
    pub(crate) fn support_state(
        &self,
        root: &SourceDirectory,
        checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
        parse: impl FnOnce(
            ReadFile,
            &mut dyn FnMut() -> Result<(), ViewError>,
        ) -> Result<SupportState, ViewError>,
    ) -> Result<RetainedSupportState, ViewError> {
        checkpoint()?;
        let file = match root
            .open_relative_regular_nofollow(std::path::Path::new("Ext/ParentConfigurations.bin"))
        {
            Ok(file) => Some(file),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(unreadable(error)),
        };
        let stamp = file
            .as_ref()
            .map(|file| file.stamp())
            .transpose()
            .map_err(unreadable)?;
        if let Some((cached, state)) = slot(&self.support).as_ref() {
            if *cached == stamp {
                return Ok((stamp, state.clone()));
            }
        }
        let (state, retain) = match file {
            None => (None, true),
            Some(file) => {
                let state = Arc::new(parse(file, checkpoint)?);
                self.parsed();
                let settled = stamp.as_ref().is_some_and(|stamp| self.retains(stamp));
                (Some(state), settled)
            }
        };
        checkpoint()?;
        *slot(&self.support) = retain.then(|| (stamp, state.clone()));
        Ok((stamp, state))
    }

    /// The registered subsystem topology under `root`, built again unless
    /// every file it was built from keeps its settled stamp. One topology
    /// answers every object of the source state instead of a pass over all
    /// subsystems per call.
    pub(crate) fn subsystem_topology(
        &self,
        root: &Arc<SourceDirectory>,
        checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
    ) -> Result<Arc<SubsystemTopology>, ViewError> {
        checkpoint()?;
        if let Some((stamps, topology)) = slot(&self.subsystems).as_ref() {
            let unchanged = stamps.iter().all(|(path, stamp)| {
                root.relative_file_stamp(path)
                    .is_ok_and(|current| current.as_ref() == Some(stamp))
            });
            if unchanged {
                return Ok(Arc::clone(topology));
            }
        }
        let stamps = Arc::new(Mutex::new(Vec::new()));
        let reader = StampedTopologyRead {
            root: Arc::clone(root),
            stamps: Arc::clone(&stamps),
        };
        // Отмена и срок остаются своими кодами, а не «не читается».
        let mut interrupted = None;
        let mut io_checkpoint = || {
            checkpoint().map_err(|error| {
                let message = error.to_string();
                interrupted = Some(error);
                io::Error::other(message)
            })
        };
        let built = read_registered_subsystem_topology(Box::new(reader), &mut io_checkpoint);
        if let Some(error) = interrupted {
            return Err(error);
        }
        let topology = Arc::new(built.map_err(|error| {
            ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string())
        })?);
        self.parsed();
        let stamps = std::mem::take(&mut *slot_vec(&stamps));
        let settled = stamps.iter().all(|(_, stamp)| self.retains(stamp));
        *slot(&self.subsystems) = settled.then(|| (stamps, Arc::clone(&topology)));
        checkpoint()?;
        Ok(topology)
    }

    pub(crate) fn completion_memberships(
        &self,
        root: &Arc<SourceDirectory>,
        checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
    ) -> Result<Arc<SubsystemMembershipIndex>, ViewError> {
        let topology = self.subsystem_topology(root, checkpoint)?;
        let topology_key = Arc::downgrade(&topology);
        let mut retained = slot(&self.completion_memberships);
        if let Some((key, index)) = retained.as_ref() {
            if key.ptr_eq(&topology_key) {
                return Ok(Arc::clone(index));
            }
        }
        let index = Arc::new(SubsystemMembershipIndex::from_topology(&topology));
        checkpoint()?;
        *retained = Some((topology_key, Arc::clone(&index)));
        Ok(index)
    }

    /// Сохранённый состав планов обмена, если ни один файл, из которых он
    /// собран, не изменился и не появился.
    pub(crate) fn retained_exchange_membership(
        &self,
        root: &SourceDirectory,
        configuration: FileStamp,
    ) -> Option<Arc<crate::infrastructure::v13_read::ExchangeMembership>> {
        let retained = slot(&self.exchange_membership);
        let (stamps, membership) = retained.as_ref()?;
        (stamps.configuration == configuration && stamps.still_matches(root))
            .then(|| Arc::clone(membership))
    }

    /// Сохраняет состав, если стампы всех его файлов устоялись: файл моложе
    /// окна мог измениться, не изменив стампа.
    pub(crate) fn retain_exchange_membership(
        &self,
        root: &SourceDirectory,
        stamps: ExchangeMembershipStamps,
        membership: Arc<crate::infrastructure::v13_read::ExchangeMembership>,
    ) {
        if self.retains(&stamps.configuration)
            && stamps
                .plans
                .iter()
                .all(|(_, stamp)| stamp.as_ref().is_none_or(|stamp| self.retains(stamp)))
            && stamps.still_matches(root)
        {
            *slot(&self.exchange_membership) = Some((stamps, membership));
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn registration_builds_for_test(&self) -> usize {
        self.registration_builds
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Stamps of the configuration-root payload files under `root`.
pub(crate) fn configuration_stamps(
    root: &SourceDirectory,
) -> Result<ConfigurationStamps, ViewError> {
    let mut stamps = [None; CONFIGURATION_PAYLOAD_FILES.len()];
    for (stamp, relative) in stamps.iter_mut().zip(CONFIGURATION_PAYLOAD_FILES) {
        *stamp = root
            .relative_file_stamp(std::path::Path::new(relative))
            .map_err(unreadable)?;
    }
    Ok(stamps)
}

struct RegistrationIndexFiles {
    data: File,
    offsets: File,
}

impl RegistrationIndex {
    fn from_sorter(
        sorter: RegistrationSorter,
        checkpoint: &dyn Fn() -> Result<(), ViewError>,
    ) -> Result<Self, ViewError> {
        let mut data = sorter.into_sorted_file(checkpoint)?;
        let mut offsets = BufWriter::new(tempfile::tempfile().map_err(scratch_error)?);
        let mut count = 0_u64;
        loop {
            checkpoint()?;
            let position = data.stream_position().map_err(scratch_error)?;
            if read_registration(&mut data)
                .map_err(scratch_error)?
                .is_none()
            {
                break;
            }
            offsets
                .write_all(&position.to_le_bytes())
                .map_err(scratch_error)?;
            count = count.checked_add(1).ok_or_else(|| {
                ViewError::detailed(
                    RefusalDetail::SourceUnreadable,
                    "registration count overflow",
                )
            })?;
        }
        let mut offsets = offsets
            .into_inner()
            .map_err(|error| scratch_error(error.into_error()))?;
        data.seek(SeekFrom::Start(0)).map_err(scratch_error)?;
        offsets.seek(SeekFrom::Start(0)).map_err(scratch_error)?;
        Ok(Self {
            inner: Mutex::new(RegistrationIndexFiles { data, offsets }),
            count,
        })
    }

    pub fn contains(
        &self,
        kind: &str,
        name: &str,
        checkpoint: &dyn Fn() -> Result<(), ViewError>,
    ) -> Result<bool, ViewError> {
        let mut files = self.inner.lock().map_err(|_| {
            ViewError::detailed(
                RefusalDetail::CachePoisoned,
                "registration index is poisoned",
            )
        })?;
        let mut low = 0_u64;
        let mut high = self.count;
        while low < high {
            checkpoint()?;
            let middle = low + (high - low) / 2;
            files
                .offsets
                .seek(SeekFrom::Start(middle.checked_mul(8).ok_or_else(|| {
                    ViewError::detailed(RefusalDetail::BackendBroken, "index offset overflow")
                })?))
                .map_err(scratch_error)?;
            let mut offset = [0_u8; 8];
            files
                .offsets
                .read_exact(&mut offset)
                .map_err(scratch_error)?;
            files
                .data
                .seek(SeekFrom::Start(u64::from_le_bytes(offset)))
                .map_err(scratch_error)?;
            let candidate = read_registration(&mut files.data)
                .map_err(scratch_error)?
                .ok_or_else(scratch_incomplete)?;
            match (candidate.0.as_str(), candidate.1.as_str()).cmp(&(kind, name)) {
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Equal => return Ok(true),
                std::cmp::Ordering::Greater => high = middle,
            }
        }
        Ok(false)
    }

    /// Return the complete duplicate-free branch in `ChildObjects` order. The
    /// collection response itself holds these names, so only output-sized
    /// memory is used.
    pub fn names_for_kind(
        &self,
        kind: &str,
        checkpoint: &dyn Fn() -> Result<(), ViewError>,
    ) -> Result<Vec<String>, ViewError> {
        let mut files = self.inner.lock().map_err(|_| {
            ViewError::detailed(
                RefusalDetail::CachePoisoned,
                "registration index is poisoned",
            )
        })?;
        let mut low = 0_u64;
        let mut high = self.count;
        while low < high {
            checkpoint()?;
            let middle = low + (high - low) / 2;
            files
                .offsets
                .seek(SeekFrom::Start(middle.checked_mul(8).ok_or_else(|| {
                    ViewError::detailed(RefusalDetail::BackendBroken, "index offset overflow")
                })?))
                .map_err(scratch_error)?;
            let mut offset = [0_u8; 8];
            files
                .offsets
                .read_exact(&mut offset)
                .map_err(scratch_error)?;
            files
                .data
                .seek(SeekFrom::Start(u64::from_le_bytes(offset)))
                .map_err(scratch_error)?;
            let candidate = read_registration(&mut files.data)
                .map_err(scratch_error)?
                .ok_or_else(scratch_incomplete)?;
            if candidate.0.as_str() < kind {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        if low == self.count {
            return Ok(Vec::new());
        }
        files
            .offsets
            .seek(SeekFrom::Start(low.checked_mul(8).ok_or_else(|| {
                ViewError::detailed(RefusalDetail::BackendBroken, "index offset overflow")
            })?))
            .map_err(scratch_error)?;
        let mut offset = [0_u8; 8];
        files
            .offsets
            .read_exact(&mut offset)
            .map_err(scratch_error)?;
        files
            .data
            .seek(SeekFrom::Start(u64::from_le_bytes(offset)))
            .map_err(scratch_error)?;
        let mut names = Vec::new();
        while let Some((candidate_kind, name, position)) =
            read_registration(&mut files.data).map_err(scratch_error)?
        {
            checkpoint()?;
            if candidate_kind != kind {
                break;
            }
            names.push((position, name));
        }
        drop(files);
        names.sort_unstable_by_key(|(position, _)| *position);
        Ok(names.into_iter().map(|(_, name)| name).collect())
    }
}

fn merge_runs(
    left: File,
    right: File,
    checkpoint: &dyn Fn() -> Result<(), ViewError>,
) -> Result<File, ViewError> {
    let mut left = BufReader::new(left);
    let mut right = BufReader::new(right);
    let mut first = read_registration(&mut left).map_err(scratch_error)?;
    let mut second = read_registration(&mut right).map_err(scratch_error)?;
    let mut writer = BufWriter::new(tempfile::tempfile().map_err(scratch_error)?);
    let mut last = None;
    while first.is_some() || second.is_some() {
        checkpoint()?;
        let next = match (&first, &second) {
            (Some(a), Some(b)) if a <= b => {
                let value = first.take().expect("left item is present");
                first = read_registration(&mut left).map_err(scratch_error)?;
                value
            }
            (Some(_), Some(_)) | (None, Some(_)) => {
                let value = second.take().expect("right item is present");
                second = read_registration(&mut right).map_err(scratch_error)?;
                value
            }
            (Some(_), None) => {
                let value = first.take().expect("left item is present");
                first = read_registration(&mut left).map_err(scratch_error)?;
                value
            }
            (None, None) => break,
        };
        // Equal keys meet in position order, so the first one is kept.
        if !last.as_ref().is_some_and(|kept| same_key(kept, &next)) {
            write_registration(&mut writer, &next).map_err(scratch_error)?;
            last = Some(next);
        }
    }
    let mut merged = writer
        .into_inner()
        .map_err(|error| scratch_error(error.into_error()))?;
    merged.seek(SeekFrom::Start(0)).map_err(scratch_error)?;
    Ok(merged)
}

fn write_registration(writer: &mut impl Write, item: &Registration) -> io::Result<()> {
    for value in [&item.0, &item.1] {
        let length = u64::try_from(value.len()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "registration field is too long")
        })?;
        writer.write_all(&length.to_le_bytes())?;
        writer.write_all(value.as_bytes())?;
    }
    writer.write_all(&item.2.to_le_bytes())
}

fn read_registration(reader: &mut impl Read) -> io::Result<Option<Registration>> {
    let mut first = [0_u8; 8];
    if reader.read(&mut first[..1])? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut first[1..])?;
    let kind = read_field(reader, first)?;
    let mut second = [0_u8; 8];
    reader.read_exact(&mut second)?;
    let name = read_field(reader, second)?;
    let mut position = [0_u8; 8];
    reader.read_exact(&mut position)?;
    Ok(Some((kind, name, u64::from_le_bytes(position))))
}

fn read_field(reader: &mut impl Read, encoded_length: [u8; 8]) -> io::Result<String> {
    let length = usize::try_from(u64::from_le_bytes(encoded_length)).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidData, "registration field is too long")
    })?;
    let mut bytes = vec![0_u8; length];
    reader.read_exact(&mut bytes)?;
    String::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "scratch text is not UTF-8"))
}

pub(crate) struct StreamedConfigurationRoot {
    pub(crate) registered_reference_targets: std::collections::BTreeSet<String>,
    pub(crate) payload: Value,
    pub(crate) counts: BTreeMap<String, usize>,
}

pub(super) fn configuration_registration_kind(tag: &str) -> Option<NodeKind> {
    if tag == unica_source_designer::layout::ORDINARY_INTERFACE_XML_TAG {
        return Some(NodeKind::OrdinaryInterface);
    }
    NodeKind::parse(tag)
        .ok()
        .filter(|kind| kind.is_metadata_kind())
}

/// Reads the whole root owner through the retained descriptor. The XML parser
/// validates the tail before any answer is published; root facts and a bounded
/// run of registration keys are held in memory. An individual XML token still
/// occupies parser memory until its event is emitted. The caller
/// confirms the admitted revision after projecting the returned root.
pub(super) fn read_configuration_root(
    file: impl Read + Seek,
    support: Value,
    home_page: Value,
    interface: Value,
    panels: Value,
    checkpoint: &dyn Fn() -> Result<(), ViewError>,
) -> Result<StreamedConfigurationRoot, ViewError> {
    let state = parse_configuration_owner(file, checkpoint, RootCapture::Properties)?;
    project_configuration_state(state, support, home_page, interface, panels, checkpoint)
}

/// Completion only needs the properties at the head of the descriptor.
pub(super) fn read_configuration_script_variant(
    file: impl Read + Seek,
    checkpoint: &dyn Fn() -> Result<(), ViewError>,
) -> Result<Option<unica_source_contract::ScriptVariant>, ViewError> {
    use unica_source_contract::ScriptVariant;
    let state = parse_configuration_owner(file, checkpoint, RootCapture::ScriptVariant)?;
    Ok(
        match state
            .properties
            .get("ScriptVariant")
            .map(|value| value.trim())
        {
            Some("Russian") => Some(ScriptVariant::Russian),
            Some("English") => Some(ScriptVariant::English),
            _ => None,
        },
    )
}

pub(super) fn read_configuration_relations(
    file: impl Read + Seek,
    checkpoint: &dyn Fn() -> Result<(), ViewError>,
) -> Result<StreamedConfigurationRoot, ViewError> {
    let state = parse_configuration_owner(file, checkpoint, RootCapture::References)?;
    project_configuration_state(
        state,
        Value::Null,
        Value::Null,
        Value::Null,
        Value::Null,
        checkpoint,
    )
}

fn project_configuration_state(
    state: RootState,
    support: Value,
    home_page: Value,
    interface: Value,
    panels: Value,
    checkpoint: &dyn Fn() -> Result<(), ViewError>,
) -> Result<StreamedConfigurationRoot, ViewError> {
    let RootState {
        properties,
        purpose,
        version,
        total_objects,
        registrations,
        mut property_limits,
        ..
    } = state;
    property_limits.extend(purpose.mobile_list_limits);
    property_limits.extend(purpose.reference_list_limits);
    let mut counts = BTreeMap::<String, usize>::new();
    let mut registered_reference_targets = std::collections::BTreeSet::new();
    registrations.for_each_unique(checkpoint, |kind, name| {
        let Some(kind) = configuration_registration_kind(kind) else {
            return Ok(());
        };
        checkpoint()?;
        for logical in purpose.reference_targets.values() {
            if logical.split_once('.') == Some((kind.as_str(), name)) {
                registered_reference_targets.insert(logical.clone());
            }
        }
        let count = counts.entry(kind.as_str().to_string()).or_default();
        *count = count.checked_add(1).ok_or_else(|| {
            ViewError::detailed(
                RefusalDetail::SourceUnreadable,
                "Configuration branch count overflow",
            )
        })?;
        Ok(())
    })?;
    let property = |name: &str| properties.get(name).cloned();
    let optional = |name: &str| property(name).filter(|value| !value.is_empty());
    // The parts of a composite property by their camel-case names, in the
    // order the platform writes them, as the bounded reader keeps them; a
    // set whose line lacks the property has `null`.
    let parts = |name: &str| {
        let mut parts = properties
            .iter()
            .filter_map(|(key, value)| Some((key.strip_prefix(name)?.strip_prefix('.')?, value)))
            .collect::<Vec<_>>();
        let order = |part: &str| {
            unica_metadata::descriptor_operations::DescriptorProperty::ActionOnExtendedConfigurationObjectsMissing
                .parts()
                .iter()
                .position(|names| names[0] == part)
                .unwrap_or(usize::MAX)
        };
        parts.sort_by_key(|(part, _)| order(part));
        let parts = parts
            .into_iter()
            .filter_map(|(part, value)| {
                let mut chars = part.chars();
                let first = chars.next()?.to_lowercase().collect::<String>();
                Some((format!("{first}{}", chars.as_str()), json!(value)))
            })
            .collect::<serde_json::Map<_, _>>();
        (!parts.is_empty()).then_some(Value::Object(parts))
    };
    let mut payload = json!({
        "format": version,
        "name": property("Name").unwrap_or_default(),
        "synonym": optional("Synonym"),
        "caption": optional("Caption"),
        "shortCaption": optional("ShortCaption"),
        "version": optional("Version"),
        "vendor": optional("Vendor"),
        "extensionPurpose": optional("ConfigurationExtensionPurpose"),
        "support": support,
        "properties": {
            "usePurposes": purpose.use_purposes,
            "defaultRoles": purpose.default_roles,
            "additionalFullTextSearchDictionaries": purpose.additional_full_text_search_dictionaries,
            "standaloneConfigurationRestrictionRoles": purpose.standalone_configuration_restriction_roles,
            "includeHelpInContents": purpose.include_help_in_contents,
            "compatibilityMode": optional("CompatibilityMode"),
            "defaultRunMode": optional("DefaultRunMode"),
            "scriptVariant": optional("ScriptVariant"),
            "defaultLanguage": optional("DefaultLanguage"),
            "dataLockControlMode": optional("DataLockControlMode"),
            "modalityUseMode": optional("ModalityUseMode"),
            "interfaceCompatibilityMode": optional("InterfaceCompatibilityMode"),
            "extensionCompatibilityMode": optional("ConfigurationExtensionCompatibilityMode"),
            "objectAutonumerationMode": optional("ObjectAutonumerationMode"),
            "synchronousCallUseMode": optional("SynchronousPlatformExtensionAndAddInCallUseMode"),
            "databaseTablespacesUseMode": optional("DatabaseTablespacesUseMode"),
            "mainWindowMode": optional("MainClientApplicationWindowMode"),
            "mainWindowInterfaceVariant": optional("MainClientApplicationWindowInterfaceVariant"),
            "clientApplicationTheme": optional("ClientApplicationTheme"),
            "windowsOpenVariant": optional("ClientApplicationWindowsOpenVariant"),
            "version85InterfaceMigrationMode": optional("Version85InterfaceMigrationMode"),
            "actionOnConfigurationObjectMissing": optional("ActionOnConfigurationObjectMissing"),
            "defaultExtensionPropertyCheckAction": optional("DefaultExtensionPropertyCheckAction"),
            "typeReductionByConfigurationExtensionMode":
                optional("TypeReductionByConfigurationExtensionMode"),
            "actionOnExtendedConfigurationObjectsMissing":
                parts("ActionOnExtendedConfigurationObjectsMissing"),
            "comment": optional("Comment"),
            "namePrefix": optional("NamePrefix"),
            "updateCatalogAddress": optional("UpdateCatalogAddress"),
            "forms": unica_metadata::configuration::root_form_slots(|name| {
                properties.get(name).map(String::as_str)
            }),
        },
        "totalObjects": total_objects,
        "homePage": home_page,
        "interface": interface,
        "panels": panels,
    });
    if !purpose.reference_targets.is_empty() {
        payload["properties"]["referenceTargets"] = json!(purpose.reference_targets);
    }
    if !purpose.reference_limits.is_empty() {
        payload["properties"]["referenceLimits"] = json!(purpose.reference_limits);
    }
    payload["properties"]["mobileApplicationURLs"] = json!(purpose.mobile_application_urls);
    payload["properties"]["allowedIncomingShareRequestTypes"] =
        json!(purpose.allowed_incoming_share_request_types);
    payload["properties"]["usedMobileApplicationFunctionalities"] =
        json!(purpose.used_mobile_application_functionalities);
    payload["properties"]["mobileApplicationPermissionMessages"] =
        json!(purpose.mobile_application_permission_messages);
    if !property_limits.is_empty() {
        payload["propertyLimits"] = json!(property_limits);
    }
    for (tag, key) in unica_metadata::descriptor_operations::CONFIGURATION_LOCALIZED_PROPERTIES {
        if !matches!(*key, "synonym" | "caption" | "shortCaption") {
            if let Some(value) = optional(tag) {
                payload["properties"][key] = json!(value);
            }
        }
    }
    Ok(StreamedConfigurationRoot {
        payload,
        counts,
        registered_reference_targets,
    })
}

/// Name search needs only the subsystem roots, once per source. Reuse the
/// streaming parser without sorting every metadata registration on disk.
pub(super) fn read_subsystem_roots(
    file: impl Read + Seek,
    checkpoint: &dyn Fn() -> Result<(), ViewError>,
) -> Result<HashSet<String>, ViewError> {
    let state = parse_configuration_owner(file, checkpoint, RootCapture::Subsystems)?;
    Ok(state
        .subsystem_roots
        .expect("requested subsystem registrations"))
}

pub(crate) fn read_configuration_registration_index(
    file: impl Read + Seek,
    checkpoint: &dyn Fn() -> Result<(), ViewError>,
) -> Result<RegistrationIndex, ViewError> {
    let state = parse_configuration_owner(file, checkpoint, RootCapture::Registrations)?;
    RegistrationIndex::from_sorter(state.registrations, checkpoint)
}

/// One parser policy for complete registration reads and the lexical root
/// header observation; no default token-size ceiling becomes a write limit.
fn configuration_parser_config() -> ParserConfig {
    let mut config = ParserConfig::new()
        .coalesce_characters(false)
        .ignore_comments(false);
    config.allow_multiple_root_elements = false;
    // The parser's own defaults are size ceilings. A large source document
    // must not acquire a new rejection merely because one XML token crosses
    // such a ceiling. The parser still retains an individual token in memory;
    // the remaining single-token limitation is tracked separately.
    config.max_data_length = usize::MAX;
    config.max_attribute_length = usize::MAX;
    config.max_name_length = usize::MAX;
    config.max_attributes = usize::MAX;
    config.override_encoding = Some(xml::Encoding::Utf8);
    // The established parser receives an already-validated UTF-8 `&str` and
    // treats an XML declaration's encoding as syntax, not as an instruction to
    // reinterpret those bytes. Keep the same behavior for streamed bytes.
    config.ignore_invalid_encoding_declarations = true;
    config
}

/// Observe only the opening root after the caller has proved the complete
/// Configuration owner. XML events identify the header; roxmltree supplies
/// its raw attribute span, so entity-equivalent versions stay distinguishable.
/// The existing streamed owner proof still validates the complete tail.
pub(crate) fn read_configuration_root_version_literal(
    mut file: impl Read + Seek,
    checkpoint: &dyn Fn() -> Result<(), ViewError>,
) -> Result<Option<String>, ViewError> {
    skip_leading_boms(&mut file, checkpoint)?;
    let failure = Rc::new(RefCell::new(None));
    let checked = CheckedRead {
        file,
        checkpoint,
        failure: Rc::clone(&failure),
    };
    let capture = RootHeaderRead {
        inner: BufReader::new(checked),
        bytes: Vec::new(),
    };
    let mut parser = configuration_parser_config().create_reader(capture);
    loop {
        checkpoint()?;
        let event = parser.next().map_err(|error| {
            failure.borrow_mut().take().unwrap_or_else(|| {
                source_unreadable(&format!("Configuration header parse error: {error}"))
            })
        })?;
        match event {
            XmlEvent::StartElement { name, .. } => {
                if name.namespace.as_deref() != Some(MD_NS) || name.local_name != "MetaDataObject" {
                    return Err(source_unreadable("Configuration owner has the wrong root"));
                }
                let qualified = name.prefix.as_ref().map_or_else(
                    || name.local_name.clone(),
                    |prefix| format!("{prefix}:{}", name.local_name),
                );
                let header = std::str::from_utf8(&parser.source().bytes)
                    .map_err(|error| source_unreadable(&error.to_string()))?;
                let complete = format!("{header}</{qualified}>");
                let document = roxmltree::Document::parse(&complete)
                    .map_err(|error| source_unreadable(&error.to_string()))?;
                return Ok(unica_source_designer::roots::root_version_literal(
                    &complete,
                    document.root_element(),
                ));
            }
            XmlEvent::Doctype { .. } => {
                return Err(source_unreadable(
                    "Configuration.xml has an unsupported DOCTYPE",
                ));
            }
            XmlEvent::EndDocument => {
                return Err(source_unreadable("Configuration.xml has no root"))
            }
            _ => {}
        }
    }
}

// Capture above BufReader: parser character reads retain only the consumed
// header, while buffering and cancellation still operate on ordinary chunks.
struct RootHeaderRead<R> {
    inner: R,
    bytes: Vec<u8>,
}
impl<R: Read> Read for RootHeaderRead<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.bytes.try_reserve(count).map_err(io::Error::other)?;
        self.bytes.extend_from_slice(&buffer[..count]);
        Ok(count)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RootCapture {
    Subsystems,
    Registrations,
    References,
    Properties,
    ScriptVariant,
}

fn parse_configuration_owner(
    mut file: impl Read + Seek,
    checkpoint: &dyn Fn() -> Result<(), ViewError>,
    capture: RootCapture,
) -> Result<RootState, ViewError> {
    skip_leading_boms(&mut file, checkpoint)?;
    let checkpoint_failure = Rc::new(RefCell::new(None));
    let checked = CheckedRead {
        file,
        checkpoint,
        failure: Rc::clone(&checkpoint_failure),
    };
    let mut parser = configuration_parser_config().create_reader(BufReader::new(checked));
    let mut state = RootState::new();
    if capture == RootCapture::Subsystems {
        state.subsystem_roots = Some(HashSet::new());
    }
    // Retain the structured configuration properties, using the same
    // namespace-aware codec as the ordinary root. The rest remains streamed.
    let mut purpose_xml = xml::writer::EmitterConfig::new()
        .write_document_declaration(false)
        .create_writer(Vec::new());
    purpose_xml
        .write(xml::writer::XmlEvent::start_element("Properties").default_ns(MD_NS))
        .map_err(|error| source_unreadable(&error.to_string()))?;
    let mut purpose_depth = 0_usize;
    loop {
        checkpoint()?;
        let event = match parser.next() {
            Ok(event) => event,
            Err(error) => {
                if let Some(reason) = checkpoint_failure.borrow_mut().take() {
                    return Err(reason);
                }
                return Err(ViewError::detailed(
                    RefusalDetail::SourceUnreadable,
                    format!("Configuration XML parse error: {error}"),
                ));
            }
        };
        if capture == RootCapture::ScriptVariant && state.ignored_depth == 0 {
            let parent = state.stack.last().map(|frame| &frame.role);
            let duplicate = matches!(parent, Some(FrameRole::Properties))
                && matches!(&event, XmlEvent::StartElement { name, .. }
                    if name.namespace.as_deref() == Some(MD_NS) && name.local_name == "ScriptVariant")
                && state.properties.contains_key("ScriptVariant");
            let non_scalar = matches!(parent, Some(FrameRole::Property(name)) if name == "ScriptVariant")
                && matches!(
                    event,
                    XmlEvent::StartElement { .. }
                        | XmlEvent::Comment(_)
                        | XmlEvent::ProcessingInstruction { .. }
                );
            if duplicate || non_scalar {
                return Err(source_unreadable(
                    "Configuration.ScriptVariant is not a single scalar",
                ));
            }
        }
        let starts_purpose = matches!(capture, RootCapture::References | RootCapture::Properties)
            && matches!(&event, XmlEvent::StartElement { name, .. }
            if state.ignored_depth == 0
                && matches!(state.stack.last().map(|frame| &frame.role), Some(FrameRole::Properties))
                && (unica_metadata::descriptor_operations::CONFIGURATION_REFERENCES.iter().any(|field| field.names()[0] == name.local_name)
                    || capture == RootCapture::Properties && name.namespace.as_deref() == Some(MD_NS)
                && matches!(name.local_name.as_str(), "UsePurposes" | "DefaultRoles" | "UsedMobileApplicationFunctionalities" | "IncludeHelpInContents"
                    | "MobileApplicationURLs" | "AllowedIncomingShareRequestTypes"
                    | "AdditionalFullTextSearchDictionaries" | "StandaloneConfigurationRestrictionRoles")));
        if purpose_depth != 0 || starts_purpose {
            if let Some(writer_event) = event.as_writer_event() {
                purpose_xml
                    .write(writer_event)
                    .map_err(|error| source_unreadable(&error.to_string()))?;
            }
            match &event {
                XmlEvent::StartElement { .. } => purpose_depth += 1,
                XmlEvent::EndElement { .. } => purpose_depth -= 1,
                _ => {}
            }
        }
        match event {
            XmlEvent::StartDocument { .. } => {}
            XmlEvent::StartElement {
                name, attributes, ..
            } => {
                state.start(name, attributes, checkpoint)?;
            }
            XmlEvent::EndElement { .. } => {
                let properties_complete = capture == RootCapture::ScriptVariant
                    && state.ignored_depth == 0
                    && matches!(
                        state.stack.last().map(|frame| &frame.role),
                        Some(FrameRole::Properties)
                    );
                state.end(checkpoint)?;
                if properties_complete && state.root_children == 1 {
                    return Ok(state);
                }
            }
            XmlEvent::Characters(text) | XmlEvent::CData(text) | XmlEvent::Whitespace(text) => {
                state.text(text);
            }
            XmlEvent::Doctype { .. } => {
                return Err(source_unreadable(
                    "Configuration.xml has an unsupported DOCTYPE",
                ));
            }
            XmlEvent::EndDocument => break,
            XmlEvent::ProcessingInstruction { .. } | XmlEvent::Comment(_) => {
                state.text_boundary();
            }
        }
    }
    if !state.saw_root
        || state.root_children != 1
        || !state.saw_configuration
        || !state.saw_properties
    {
        return Err(source_unreadable(
            "Configuration.xml has no single Configuration/Properties owner",
        ));
    }
    purpose_xml
        .write(xml::writer::XmlEvent::end_element())
        .map_err(|error| source_unreadable(&error.to_string()))?;
    let mut purpose_xml = String::from_utf8(purpose_xml.into_inner())
        .map_err(|error| source_unreadable(&error.to_string()))?;
    if matches!(capture, RootCapture::References | RootCapture::Properties) {
        // The first XML reader normalized literal line endings. A remaining CR
        // came from a character reference; preserve it across the second parse.
        if purpose_xml.contains('\r') {
            purpose_xml = purpose_xml.replace('\r', "&#13;");
        }
        state.purpose =
            unica_metadata_designer::configuration::read_cf_purpose_properties_xml(&purpose_xml)
                .map_err(|error| source_unreadable(&error))?;
    }
    Ok(state)
}

fn source_unreadable(message: &str) -> ViewError {
    ViewError::detailed(RefusalDetail::SourceUnreadable, message)
}

fn skip_leading_boms(
    file: &mut (impl Read + Seek),
    checkpoint: &dyn Fn() -> Result<(), ViewError>,
) -> Result<(), ViewError> {
    loop {
        checkpoint()?;
        let start = file.stream_position().map_err(source_io_error)?;
        let mut bom = [0_u8; 3];
        match file.read_exact(&mut bom) {
            Ok(()) if bom == [0xef, 0xbb, 0xbf] => continue,
            Ok(()) => {
                file.seek(SeekFrom::Start(start)).map_err(source_io_error)?;
                return Ok(());
            }
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                file.seek(SeekFrom::Start(start)).map_err(source_io_error)?;
                return Ok(());
            }
            Err(error) => return Err(source_io_error(error)),
        }
    }
}

struct CheckedRead<'a, R> {
    file: R,
    checkpoint: &'a dyn Fn() -> Result<(), ViewError>,
    failure: Rc<RefCell<Option<ViewError>>>,
}

impl<R: Read> Read for CheckedRead<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if let Err(error) = (self.checkpoint)() {
            *self.failure.borrow_mut() = Some(error);
            return Err(io::Error::other("logical read checkpoint failed"));
        }
        let length = buffer.len().min(64 * 1024);
        self.file.read(&mut buffer[..length])
    }
}

#[derive(Default)]
struct RootState {
    stack: Vec<Frame>,
    // Unknown subtrees carry no facts. Keep only their nesting count in our
    // state instead of one application frame per XML element.
    ignored_depth: usize,
    saw_root: bool,
    root_children: usize,
    saw_configuration: bool,
    saw_properties: bool,
    saw_first_child_objects: bool,
    version: String,
    properties: BTreeMap<String, String>,
    property_limits: Vec<String>,
    purpose: unica_metadata::configuration::CfPurposeProperties,
    total_objects: usize,
    registrations: RegistrationSorter,
    subsystem_roots: Option<HashSet<String>>,
}

impl RootState {
    fn new() -> Self {
        Self {
            registrations: RegistrationSorter::new(),
            ..Self::default()
        }
    }

    fn start(
        &mut self,
        name: OwnedName,
        attributes: Vec<xml::attribute::OwnedAttribute>,
        checkpoint: &dyn Fn() -> Result<(), ViewError>,
    ) -> Result<(), ViewError> {
        checkpoint()?;
        if self.ignored_depth != 0 {
            self.ignored_depth = self.ignored_depth.checked_add(1).ok_or_else(|| {
                ViewError::detailed(RefusalDetail::SourceUnreadable, "XML depth overflow")
            })?;
            return Ok(());
        }
        self.text_boundary();
        let md = name.namespace.as_deref() == Some(MD_NS);
        let mut role = FrameRole::Other;
        match self.stack.last_mut().map(|frame| &mut frame.role) {
            None => {
                if !md || name.local_name != "MetaDataObject" {
                    return Err(source_unreadable(
                        "source-set owner root must be MDClasses MetaDataObject",
                    ));
                }
                self.saw_root = true;
                self.version = attributes
                    .iter()
                    .find(|attribute| {
                        attribute.name.local_name == "version" && attribute.name.namespace.is_none()
                    })
                    .map(|attribute| attribute.value.clone())
                    .unwrap_or_default();
                role = FrameRole::Root;
            }
            Some(FrameRole::Root) => {
                self.root_children = self.root_children.checked_add(1).ok_or_else(|| {
                    ViewError::detailed(
                        RefusalDetail::SourceUnreadable,
                        "root artifact count overflow",
                    )
                })?;
                if md && name.local_name == "Configuration" {
                    self.saw_configuration = true;
                    role = FrameRole::Configuration;
                }
            }
            Some(FrameRole::Configuration)
                if md && name.local_name == "Properties" && !self.saw_properties =>
            {
                self.saw_properties = true;
                role = FrameRole::Properties;
            }
            Some(FrameRole::Configuration) if md && name.local_name == "ChildObjects" => {
                let primary = !self.saw_first_child_objects;
                self.saw_first_child_objects = true;
                role = FrameRole::ChildObjects { primary };
            }
            Some(FrameRole::Properties) if md => {
                if let Some(property) = localized_root_property(&name.local_name) {
                    role = FrameRole::Synonym {
                        property,
                        values: Vec::new(),
                        malformed: !attributes.is_empty() || self.properties.contains_key(property),
                    };
                } else if is_root_property(&name.local_name)
                    && !self.properties.contains_key(&name.local_name)
                {
                    role = FrameRole::Property(name.local_name);
                } else if COMPOSITE_ROOT_PROPERTIES.contains(&name.local_name.as_str()) {
                    // The first such property counts, like a scalar one, even
                    // when it has no parts.
                    if !self.properties.contains_key(&name.local_name) {
                        self.properties
                            .insert(name.local_name.clone(), String::new());
                        role = FrameRole::Parts(name.local_name);
                    }
                }
            }
            // A part is read under `Property.Part`.
            Some(FrameRole::Parts(property)) => {
                let key = format!("{property}.{}", name.local_name);
                if !self.properties.contains_key(&key) {
                    role = FrameRole::Property(key);
                }
            }
            Some(FrameRole::ChildObjects { primary }) => {
                if *primary {
                    self.total_objects = self.total_objects.checked_add(1).ok_or_else(|| {
                        ViewError::detailed(
                            RefusalDetail::SourceUnreadable,
                            "Configuration object count overflow",
                        )
                    })?;
                }
                if md {
                    role = FrameRole::Registration {
                        kind: name.local_name,
                        fallback_name: None,
                        properties_seen: false,
                    };
                }
            }
            Some(FrameRole::Registration {
                properties_seen, ..
            }) if md && name.local_name == "Properties" && !*properties_seen => {
                *properties_seen = true;
                role = FrameRole::RegistrationProperties { name_seen: false };
            }
            Some(FrameRole::RegistrationProperties { name_seen })
                if md && name.local_name == "Name" && !*name_seen =>
            {
                *name_seen = true;
                role = FrameRole::RegistrationName;
            }
            Some(FrameRole::Synonym { .. })
                if name.namespace.as_deref() == Some(DATA_CORE_NS) && name.local_name == "item" =>
            {
                role = FrameRole::SynonymItem {
                    lang: None,
                    content: None,
                    malformed: !attributes.is_empty(),
                };
            }
            Some(FrameRole::SynonymItem { .. })
                if name.namespace.as_deref() == Some(DATA_CORE_NS)
                    && attributes.is_empty()
                    && name.local_name == "lang" =>
            {
                role = FrameRole::SynonymLang
            }
            Some(FrameRole::SynonymItem { .. })
                if name.namespace.as_deref() == Some(DATA_CORE_NS)
                    && attributes.is_empty()
                    && name.local_name == "content" =>
            {
                role = FrameRole::SynonymContent
            }
            _ => {}
        }
        if matches!(role, FrameRole::Other) {
            if let Some(parent) = self.stack.last_mut() {
                match &mut parent.role {
                    FrameRole::Synonym { malformed, .. }
                    | FrameRole::SynonymItem { malformed, .. } => *malformed = true,
                    FrameRole::SynonymLang | FrameRole::SynonymContent => {
                        if let Some(Frame {
                            role: FrameRole::SynonymItem { malformed, .. },
                            ..
                        }) = self.stack.iter_mut().rev().nth(1)
                        {
                            *malformed = true;
                        }
                    }
                    _ => {}
                }
            }
        }
        if matches!(role, FrameRole::Other) {
            self.ignored_depth = 1;
            return Ok(());
        }
        self.stack.push(Frame {
            role,
            first_text: None,
            first_text_closed: false,
        });
        Ok(())
    }

    fn text(&mut self, text: String) {
        if self.ignored_depth != 0 || text.is_empty() {
            return;
        }
        if let Some(frame) = self.stack.last_mut() {
            if !text.trim().is_empty() {
                match &mut frame.role {
                    FrameRole::Synonym { malformed, .. }
                    | FrameRole::SynonymItem { malformed, .. } => *malformed = true,
                    _ => {}
                }
            }
            if !frame.first_text_closed
                && matches!(
                    &frame.role,
                    FrameRole::Property(_)
                        | FrameRole::Registration { .. }
                        | FrameRole::RegistrationName
                        | FrameRole::SynonymLang
                        | FrameRole::SynonymContent
                )
            {
                frame
                    .first_text
                    .get_or_insert_with(String::new)
                    .push_str(&text);
            }
        }
    }

    fn text_boundary(&mut self) {
        if self.ignored_depth == 0 {
            if let Some(frame) = self.stack.last_mut() {
                if !matches!(
                    frame.role,
                    FrameRole::SynonymLang | FrameRole::SynonymContent
                ) {
                    frame.first_text_closed = true;
                }
            }
        }
    }

    /// Fold a completed XML frame into its parent or the configuration result.
    fn end(&mut self, checkpoint: &dyn Fn() -> Result<(), ViewError>) -> Result<(), ViewError> {
        checkpoint()?;
        if self.ignored_depth != 0 {
            self.ignored_depth -= 1;
            return Ok(());
        }
        let Some(frame) = self.stack.pop() else {
            return Err(source_unreadable(
                "Configuration XML has an unmatched closing tag",
            ));
        };
        match frame.role {
            FrameRole::Property(name) => {
                self.properties
                    .entry(name)
                    .or_insert_with(|| frame.first_text.unwrap_or_default());
            }
            FrameRole::Synonym {
                property,
                values,
                malformed,
            } => {
                match (!malformed)
                    .then(|| unica_metadata::format_nstr(&values))
                    .flatten()
                {
                    Some(value) => {
                        self.properties.insert(property.to_string(), value);
                    }
                    None => {
                        self.properties.insert(property.to_string(), String::new());
                        self.property_limits.push(format!(
                            "Configuration properties.{property} is unreadable as NStr"
                        ));
                    }
                }
            }
            FrameRole::SynonymItem {
                lang,
                content,
                malformed,
            } => {
                if let Some(Frame {
                    role:
                        FrameRole::Synonym {
                            values,
                            malformed: parent,
                            ..
                        },
                    ..
                }) = self.stack.last_mut()
                {
                    match (lang, content, malformed) {
                        (Some(lang), Some(content), false) => {
                            values.push(unica_metadata::LocalizedItem::new(lang, content))
                        }
                        _ => *parent = true,
                    }
                }
            }
            FrameRole::SynonymLang | FrameRole::SynonymContent => {
                if let Some(Frame {
                    role:
                        FrameRole::SynonymItem {
                            lang,
                            content,
                            malformed,
                        },
                    ..
                }) = self.stack.last_mut()
                {
                    let field = if matches!(frame.role, FrameRole::SynonymLang) {
                        lang
                    } else {
                        content
                    };
                    *malformed |= field
                        .replace(frame.first_text.unwrap_or_default())
                        .is_some();
                }
            }
            FrameRole::RegistrationName if self.stack.len() >= 2 => {
                let parent_index = self.stack.len() - 2;
                if let FrameRole::Registration { fallback_name, .. } =
                    &mut self.stack[parent_index].role
                {
                    let value = frame.first_text.unwrap_or_default();
                    if fallback_name.is_none() && !value.trim().is_empty() {
                        *fallback_name = Some(value.trim().to_string());
                    }
                }
            }
            FrameRole::Registration {
                kind,
                fallback_name,
                ..
            } => {
                let name = frame
                    .first_text
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .or(fallback_name);
                if let Some(name) = name {
                    if let Some(roots) = &mut self.subsystem_roots {
                        if kind == NodeKind::Subsystem.as_str() {
                            roots.insert(name);
                        }
                    } else {
                        self.registrations.push(kind, name, checkpoint)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

struct Frame {
    role: FrameRole,
    first_text: Option<String>,
    first_text_closed: bool,
}

enum FrameRole {
    Other,
    Root,
    Configuration,
    Properties,
    Property(String),
    /// A root property of named parts.
    Parts(String),
    ChildObjects {
        primary: bool,
    },
    Registration {
        kind: String,
        fallback_name: Option<String>,
        properties_seen: bool,
    },
    RegistrationProperties {
        name_seen: bool,
    },
    RegistrationName,
    Synonym {
        property: &'static str,
        values: Vec<unica_metadata::LocalizedItem>,
        malformed: bool,
    },
    SynonymItem {
        lang: Option<String>,
        content: Option<String>,
        malformed: bool,
    },
    SynonymLang,
    SynonymContent,
}

fn localized_root_property(name: &str) -> Option<&'static str> {
    unica_metadata::descriptor_operations::CONFIGURATION_LOCALIZED_PROPERTIES
        .iter()
        .find_map(|(tag, _)| (*tag == name).then_some(*tag))
}

/// The root properties of named parts the view reads, from 8.5.4.
const COMPOSITE_ROOT_PROPERTIES: &[&str] = &["ActionOnExtendedConfigurationObjectsMissing"];

fn is_root_property(name: &str) -> bool {
    matches!(
        name,
        "Name"
            | "Version"
            | "Vendor"
            | "ConfigurationExtensionPurpose"
            | "CompatibilityMode"
            | "DefaultRunMode"
            | "ScriptVariant"
            | "DefaultLanguage"
            | "DataLockControlMode"
            | "ModalityUseMode"
            | "InterfaceCompatibilityMode"
            | "ConfigurationExtensionCompatibilityMode"
            | "ObjectAutonumerationMode"
            | "SynchronousPlatformExtensionAndAddInCallUseMode"
            | "DatabaseTablespacesUseMode"
            | "MainClientApplicationWindowMode"
            | "MainClientApplicationWindowInterfaceVariant"
            | "ClientApplicationTheme"
            | "ClientApplicationWindowsOpenVariant"
            | "Version85InterfaceMigrationMode"
            | "ActionOnConfigurationObjectMissing"
            | "DefaultExtensionPropertyCheckAction"
            | "TypeReductionByConfigurationExtensionMode"
            | "Comment"
            | "NamePrefix"
            | "UpdateCatalogAddress"
    ) || unica_metadata::configuration::ROOT_FORM_SLOTS.contains(&name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use unica_refusal::RefusalCode;

    #[test]
    fn temporary_index_failures_are_distinct_from_unreadable_source_xml() {
        let scratch = scratch_error(io::Error::other("temporary storage unavailable"));
        assert_eq!(scratch.detail(), Some(RefusalDetail::BackendBroken));
        assert_eq!(scratch.code(), RefusalCode::TaskBackendFailed);
        assert_eq!(
            scratch_incomplete().detail(),
            Some(RefusalDetail::BackendBroken)
        );

        let source = source_io_error(io::Error::other("Configuration.xml unreadable"));
        assert_eq!(source.detail(), Some(RefusalDetail::SourceUnreadable));
        assert_eq!(source.code(), RefusalCode::ProviderUnavailable);
    }

    fn parsed(
        bytes: &[u8],
        checkpoint: &dyn Fn() -> Result<(), ViewError>,
    ) -> Result<StreamedConfigurationRoot, ViewError> {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        read_configuration_root(
            file,
            json!({"state": "not_supported"}),
            Value::Null,
            Value::Null,
            Value::Null,
            checkpoint,
        )
    }

    #[test]
    fn streaming_xml_rejects_strict_parser_false_positive_classes() {
        let base = r#"<?xml version="1.0" encoding="UTF-8"?><MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration><Properties><Name>Demo</Name></Properties><ChildObjects/></Configuration></MetaDataObject>"#;
        let cases = [
            ("ordinary", base.to_string()),
            (
                "non-UTF-8 declaration over UTF-8 bytes",
                base.replace("encoding=\"UTF-8\"", "encoding=\"ISO-8859-1\""),
            ),
            ("prologue comment", base.replacen("<MetaDataObject", "<!--<Fake/>--><?note value?><MetaDataObject", 1)),
            ("duplicate expanded attribute", base.replacen("version=\"2.20\"", "xmlns:a=\"urn:x\" xmlns:b=\"urn:x\" a:value=\"1\" b:value=\"2\" version=\"2.20\"", 1)),
            ("literal angle in attribute", base.replacen("version=\"2.20\"", "version=\"<\"", 1)),
            ("reserved namespace", base.replacen("version=\"2.20\"", "xmlns:xml=\"urn:wrong\" version=\"2.20\"", 1)),
            ("unknown entity", base.replacen("<Name>Demo</Name>", "<Name>&missing;</Name>", 1)),
            ("malformed tail", base.replace("</MetaDataObject>", "<Broken></MetaDataObject>")),
        ];
        for (case, source) in cases {
            let strict = roxmltree::Document::parse(source.trim_start_matches('\u{feff}')).is_ok();
            let streamed = parsed(source.as_bytes(), &|| Ok(())).is_ok();
            assert_eq!(
                streamed, strict,
                "strict/streaming XML grammar differs for {case}"
            );
        }
    }

    #[test]
    fn streaming_xml_rejects_invalid_utf8_inside_an_ignored_subtree() {
        let mut source = format!(
            "<MetaDataObject xmlns=\"{MD_NS}\"><Configuration><Properties><Name>Demo</Name></Properties><Ignored>"
        )
        .into_bytes();
        source.push(0xff);
        source.extend_from_slice(b"</Ignored><ChildObjects/></Configuration></MetaDataObject>");
        assert!(parsed(&source, &|| Ok(())).is_err());
    }

    #[test]
    fn streamed_mobile_lists_preserve_urls_when_a_share_type_is_incomplete() {
        let source = format!(
            r#"<MetaDataObject xmlns="{MD_NS}" xmlns:d="http://v8.1c.ru/8.1/data/core"
                      xmlns:s="http://www.w3.org/2001/XMLSchema-instance"
                      xmlns:t="http://www.w3.org/2001/XMLSchema"
                      xmlns:m="http://v8.1c.ru/8.2/managed-application/core" version="2.20">
                <Configuration>
                    <Properties>
                        <Name>Demo</Name>
                        <MobileApplicationURLs>
                            <d:Value s:type="t:string">https://one.example</d:Value>
                            <d:Value s:type="t:string">https://two.example</d:Value>
                        </MobileApplicationURLs>
                        <AllowedIncomingShareRequestTypes>
                            <d:Value s:type="m:AllowedIncomingShareRequestType"><m:mime>text/plain</m:mime></d:Value>
                        </AllowedIncomingShareRequestTypes>
                    </Properties>
                    <ChildObjects/>
                </Configuration>
            </MetaDataObject>"#
        );
        let result = parsed(source.as_bytes(), &|| Ok(())).unwrap();
        assert_eq!(result.payload["name"], "Demo");
        assert_eq!(
            result.payload["properties"]["mobileApplicationURLs"],
            json!(["https://one.example", "https://two.example"])
        );
        assert!(result.payload["properties"]["allowedIncomingShareRequestTypes"].is_null());
        assert!(result.payload["propertyLimits"][0]
            .as_str()
            .unwrap()
            .contains("AllowedIncomingShareRequestTypes"));
    }

    #[test]
    fn streamed_reference_lists_preserve_order_and_localize_malformed_values() {
        let source = format!(
            r#"<MetaDataObject xmlns="{MD_NS}" xmlns:r="http://v8.1c.ru/8.3/xcf/readable"
                      xmlns:s="http://www.w3.org/2001/XMLSchema-instance" version="2.20">
                <Configuration>
                    <Properties>
                        <Name>Demo</Name>
                        <AdditionalFullTextSearchDictionaries>
                            <r:Item s:type="r:MDObjectRef">Constant.Second</r:Item>
                            <r:Item s:type="r:MDObjectRef">CommonTemplate.First</r:Item>
                        </AdditionalFullTextSearchDictionaries>
                        <StandaloneConfigurationRestrictionRoles>
                            <r:Item s:type="r:WrongType">Role.Reader</r:Item>
                        </StandaloneConfigurationRestrictionRoles>
                    </Properties>
                    <ChildObjects/>
                </Configuration>
            </MetaDataObject>"#
        );

        let result = parsed(source.as_bytes(), &|| Ok(())).unwrap();
        assert_eq!(result.payload["name"], "Demo");
        assert_eq!(
            result.payload["properties"]["additionalFullTextSearchDictionaries"],
            json!(["Constant.Second", "CommonTemplate.First"])
        );
        assert!(result.payload["properties"]["standaloneConfigurationRestrictionRoles"].is_null());
        assert!(result.payload["propertyLimits"][0]
            .as_str()
            .unwrap()
            .contains("StandaloneConfigurationRestrictionRoles"));
    }

    #[test]
    fn configuration_name_text_matches_roxmltree_across_split_events() {
        for (case, name_body) in [
            ("plain", "First"),
            ("text then CDATA", "First<![CDATA[Second]]>"),
            ("CDATA then text", "<![CDATA[First]]>Second"),
            ("adjacent CDATA", "<![CDATA[First]]><![CDATA[Second]]>"),
            ("comment boundary", "First<!-- ignored -->Second"),
            ("leading comment", "<!-- ignored -->Second"),
            (
                "CDATA comment boundary",
                "<![CDATA[First]]><!-- ignored -->Second",
            ),
            ("PI boundary", "First<?note ignored?>Second"),
            ("entity", "First&amp;Second"),
        ] {
            let source = format!(
                "<MetaDataObject xmlns=\"{MD_NS}\" version=\"2.20\"><Configuration><Properties><Name>{name_body}</Name></Properties><ChildObjects/></Configuration></MetaDataObject>"
            );
            let document = roxmltree::Document::parse(&source).unwrap();
            let expected = document
                .descendants()
                .find(|node| node.is_element() && node.tag_name().name() == "Name")
                .and_then(|node| node.text())
                .unwrap_or("");
            let actual = parsed(source.as_bytes(), &|| Ok(())).unwrap();
            assert_eq!(actual.payload["name"], expected, "text parity for {case}");
        }
    }

    #[test]
    fn streaming_xml_cancellation_stops_during_large_comment() {
        let source = format!(
            "<MetaDataObject xmlns=\"{MD_NS}\" version=\"2.20\"><Configuration><Properties><Name>Demo</Name></Properties><ChildObjects/></Configuration><!--{}--></MetaDataObject>",
            "x".repeat(8 * 1024 * 1024),
        );
        let checks = Cell::new(0);
        let result = parsed(source.as_bytes(), &|| {
            checks.set(checks.get() + 1);
            if checks.get() > 100 {
                Err(ViewError::new(
                    RefusalCode::Cancelled,
                    "test cancelled the XML read",
                ))
            } else {
                Ok(())
            }
        });
        assert_eq!(
            result.err().expect("large XML should be cancelled").code(),
            RefusalCode::Cancelled
        );
        assert!(checks.get() > 100);
    }

    #[test]
    fn irrelevant_xml_frames_do_not_retain_long_text() {
        let long_text = " ".repeat(1024 * 1024);
        for role in [
            FrameRole::Root,
            FrameRole::Configuration,
            FrameRole::ChildObjects { primary: true },
            FrameRole::RegistrationProperties { name_seen: false },
        ] {
            let mut state = RootState::new();
            state.stack.push(Frame {
                role,
                first_text: None,
                first_text_closed: false,
            });
            state.text(long_text.clone());
            assert!(state.stack[0].first_text.is_none());
        }
        let mut state = RootState::new();
        state.stack.push(Frame {
            role: FrameRole::Property("Name".to_string()),
            first_text: None,
            first_text_closed: false,
        });
        state.text("Real name".to_string());
        assert_eq!(state.stack[0].first_text.as_deref(), Some("Real name"));
    }

    #[test]
    fn external_registration_sort_deduplicates_across_multiple_runs() {
        let mut sorter = RegistrationSorter::new();
        for index in (0..80_000).rev() {
            let name = format!("Object{index:06}");
            sorter
                .push("WebSocketClient".to_string(), name.clone(), &|| Ok(()))
                .unwrap();
            if index % 1000 == 0 {
                sorter
                    .push("WebSocketClient".to_string(), name, &|| Ok(()))
                    .unwrap();
            }
        }
        assert!(
            !sorter.levels.is_empty(),
            "fixture must cross the in-memory run size"
        );
        let mut count = 0;
        let mut previous = String::new();
        sorter
            .for_each_unique(&|| Ok(()), |kind, name| {
                assert_eq!(kind, "WebSocketClient");
                assert!(
                    previous.as_str() < name,
                    "sorted registration order changed"
                );
                previous = name.to_string();
                count += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(count, 80_000);
    }

    #[test]
    fn registration_index_lists_unique_names_for_kind_in_child_objects_order() {
        let mut sorter = RegistrationSorter::new();
        for (kind, name) in [
            ("Catalog", "Zulu"),
            ("CommonModule", "Beta"),
            ("Catalog", "Alpha"),
            ("Catalog", "Alpha"),
            ("Document", "Order"),
        ] {
            sorter
                .push(kind.to_string(), name.to_string(), &|| Ok(()))
                .unwrap();
        }
        let index = RegistrationIndex::from_sorter(sorter, &|| Ok(())).unwrap();
        assert_eq!(
            index.names_for_kind("Catalog", &|| Ok(())).unwrap(),
            ["Zulu", "Alpha"]
        );
        assert_eq!(
            index.names_for_kind("CommonModule", &|| Ok(())).unwrap(),
            ["Beta"]
        );
        assert!(index
            .names_for_kind("Empty", &|| Ok(()))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn registration_index_keeps_child_objects_order_across_scratch_runs() {
        let mut sorter = RegistrationSorter::new();
        for index in (0..80_000).rev() {
            let name = format!("Object{index:06}");
            sorter
                .push("Catalog".to_string(), name, &|| Ok(()))
                .unwrap();
        }
        // A late repeat keeps the first place of its name.
        sorter
            .push(
                "Catalog".to_string(),
                "Object079999".to_string(),
                &|| Ok(()),
            )
            .unwrap();
        assert!(
            !sorter.levels.is_empty(),
            "fixture must cross the in-memory run size"
        );
        let index = RegistrationIndex::from_sorter(sorter, &|| Ok(())).unwrap();
        assert!(index
            .contains("Catalog", "Object000000", &|| Ok(()))
            .unwrap());
        let names = index.names_for_kind("Catalog", &|| Ok(())).unwrap();
        assert_eq!(names.len(), 80_000);
        assert_eq!(names.first().map(String::as_str), Some("Object079999"));
        assert_eq!(names.last().map(String::as_str), Some("Object000000"));
        assert!(names.windows(2).all(|pair| pair[0] > pair[1]));
    }

    fn configuration_xml(name: &str) -> String {
        format!(
            r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration><Properties><Name>Store</Name></Properties><ChildObjects><CommonModule>{name}</CommonModule></ChildObjects></Configuration></MetaDataObject>"#
        )
    }

    struct ArtifactRoot {
        _directory: tempfile::TempDir,
        path: std::path::PathBuf,
        root: unica_source_contract::read::SourceDirectory,
    }

    fn artifact_root(name: &str) -> ArtifactRoot {
        let directory = tempfile::tempdir().unwrap();
        let path = std::fs::canonicalize(directory.path()).unwrap();
        std::fs::write(path.join("Configuration.xml"), configuration_xml(name)).unwrap();
        let root = unica_workspace::read::open_source_directory(&path).unwrap();
        ArtifactRoot {
            _directory: directory,
            path,
            root,
        }
    }

    /// Rewrites `path` in place and restores its previous modification time,
    /// as a tool that preserves timestamps would.
    fn rewrite_keeping_mtime(path: &std::path::Path, bytes: &[u8]) {
        let modified = std::fs::metadata(path).unwrap().modified().unwrap();
        // Время изменения файла идёт шагом часов ядра: NTFS ~15,6 мс, Linux
        // 1–10 мс. Запись в тот же шаг оставила бы отпечаток прежним. В работе такой
        // отпечаток не кешируется окном оседания; тест окно обнуляет, поэтому
        // пишет заведомо в следующий шаг.
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(path, bytes).unwrap();
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    }

    fn settled_cache() -> RegistrationCache {
        RegistrationCache::with_settle_window_for_test(std::time::Duration::ZERO)
    }

    fn holds(index: &RegistrationIndex, name: &str) -> bool {
        index.contains("CommonModule", name, &|| Ok(())).unwrap()
    }

    fn subsystem_xml(name: &str, module: &str) -> String {
        format!(
            r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:xr="http://v8.1c.ru/8.3/xcf/readable" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" version="2.20"><Subsystem><Properties><Name>{name}</Name><IncludeInCommandInterface>false</IncludeInCommandInterface><Content><xr:Item xsi:type="xr:MDObjectRef">CommonModule.{module}</xr:Item></Content></Properties><ChildObjects/></Subsystem></MetaDataObject>"#
        )
    }

    /// One topology answers every object of a source state: it is reused
    /// while every file it was built from keeps its stamp, and built again
    /// once a subsystem descriptor changes.
    /// rule: INV.SOURCE.RELATIONS-ANSWER-IN-ONE-BRANCH
    #[test]
    fn retained_subsystem_topology_is_reused_until_a_descriptor_changes() {
        let directory = tempfile::tempdir().unwrap();
        let path = std::fs::canonicalize(directory.path()).unwrap();
        std::fs::write(
            path.join("Configuration.xml"),
            r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration><Properties><Name>Store</Name></Properties><ChildObjects><Subsystem>Library</Subsystem></ChildObjects></Configuration></MetaDataObject>"#,
        )
        .unwrap();
        std::fs::create_dir(path.join("Subsystems")).unwrap();
        let descriptor = path.join("Subsystems/Library.xml");
        std::fs::write(&descriptor, subsystem_xml("Library", "First")).unwrap();
        let root = Arc::new(unica_workspace::read::open_source_directory(&path).unwrap());
        let cache = settled_cache();
        let module = |name: &str| {
            unica_address::source_target::MetadataAddress::parse_logical(&format!(
                "CommonModule.{name}"
            ))
            .unwrap()
        };

        let first = cache.subsystem_topology(&root, &mut || Ok(())).unwrap();
        let same = cache.subsystem_topology(&root, &mut || Ok(())).unwrap();
        assert!(Arc::ptr_eq(&first, &same));
        assert_eq!(first.memberships_of(&module("First"), None).len(), 1);
        let first_index = cache.completion_memberships(&root, &mut || Ok(())).unwrap();
        let same_index = cache.completion_memberships(&root, &mut || Ok(())).unwrap();
        assert!(Arc::ptr_eq(&first_index, &same_index));
        let first_membership = first_index.membership(&module("First"), None);
        assert!(first_membership.same_subsystem(&first_membership));

        rewrite_keeping_mtime(&descriptor, subsystem_xml("Library", "Other").as_bytes());
        let rebuilt = cache.subsystem_topology(&root, &mut || Ok(())).unwrap();
        assert!(!Arc::ptr_eq(&first, &rebuilt));
        assert!(rebuilt.memberships_of(&module("First"), None).is_empty());
        assert_eq!(rebuilt.memberships_of(&module("Other"), None).len(), 1);
        let new_index = cache.completion_memberships(&root, &mut || Ok(())).unwrap();
        assert!(!Arc::ptr_eq(&first_index, &new_index));
        assert!(!first_membership.same_subsystem(&new_index.membership(&module("First"), None)));
        assert!(first_membership.same_subsystem(&new_index.membership(&module("Other"), None)));
    }

    /// rule: INV.SOURCE.CONFIGURATION-ROOT-CACHE-REUSE
    #[test]
    fn retained_registrations_are_reused_until_their_file_changes() {
        let fixture = artifact_root("First");
        let cache = settled_cache();

        let first = cache.registrations(&fixture.root, &|| Ok(())).unwrap();
        let same = cache.registrations(&fixture.root, &|| Ok(())).unwrap();
        assert!(Arc::ptr_eq(&first, &same));
        assert_eq!(cache.registration_builds_for_test(), 1);
        assert!(holds(&first, "First"));

        // Same length, same inode, modification time restored: only the
        // change time tells the rewrite apart.
        let configuration = fixture.path.join("Configuration.xml");
        rewrite_keeping_mtime(&configuration, configuration_xml("Other").as_bytes());
        let rewritten = cache.registrations(&fixture.root, &|| Ok(())).unwrap();
        assert!(holds(&rewritten, "Other") && !holds(&rewritten, "First"));

        // A rename over the file with its time restored is observed too.
        let replacement = fixture.path.join("Replacement.xml");
        std::fs::write(&replacement, configuration_xml("Moved")).unwrap();
        let modified = std::fs::metadata(&configuration)
            .unwrap()
            .modified()
            .unwrap();
        std::fs::File::options()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        std::fs::rename(&replacement, &configuration).unwrap();
        let renamed = cache.registrations(&fixture.root, &|| Ok(())).unwrap();
        assert!(holds(&renamed, "Moved"));
        assert_eq!(cache.registration_builds_for_test(), 3);
        let old = Arc::downgrade(&first);
        drop((first, same, rewritten));
        assert!(
            old.upgrade().is_none(),
            "a replaced index must not be retained"
        );
    }

    /// rule: INV.SOURCE.CONFIGURATION-ROOT-CACHE-REUSE
    #[test]
    fn a_stamp_inside_the_racy_window_is_never_retained() {
        let fixture = artifact_root("First");
        let cache = RegistrationCache::default();
        cache.registrations(&fixture.root, &|| Ok(())).unwrap();
        cache.registrations(&fixture.root, &|| Ok(())).unwrap();
        assert_eq!(
            cache.registration_builds_for_test(),
            2,
            "a file younger than the window is parsed on every call"
        );

        let now = std::time::SystemTime::now();
        let window = std::time::Duration::from_secs(2);
        let old = now - std::time::Duration::from_secs(10);
        let young = now - std::time::Duration::from_secs(1);
        let future = now + std::time::Duration::from_secs(10);
        let stamp = |modified, changed| {
            unica_source_contract::read::FileStamp::for_test(7, 9, modified, changed)
        };
        assert!(stamp(Some(old), Some(old)).settled(now, window));
        for (modified, changed) in [
            (None, Some(old)),
            (Some(old), None),
            (Some(young), Some(old)),
            (Some(old), Some(young)),
            (Some(future), Some(old)),
            (Some(old), Some(future)),
        ] {
            assert!(!stamp(modified, changed).settled(now, window));
        }
    }

    /// rule: INV.SOURCE.CONFIGURATION-ROOT-CACHE-REUSE
    #[test]
    fn stamps_differ_by_every_identity_field() {
        use unica_source_contract::read::FileStamp;
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        // SystemTime на Windows хранится в FILETIME с шагом 100 нс: сдвиг
        // меньше шага там неразличим, микросекунда видна на всех системах.
        let later = time + std::time::Duration::from_micros(1);
        let base = FileStamp::for_test(7, 9, Some(time), Some(time));
        assert_eq!(base, FileStamp::for_test(7, 9, Some(time), Some(time)));
        for other in [
            FileStamp::for_test(8, 9, Some(time), Some(time)),
            FileStamp::for_test(7, 10, Some(time), Some(time)),
            FileStamp::for_test(7, 9, Some(later), Some(time)),
            FileStamp::for_test(7, 9, Some(time), Some(later)),
        ] {
            assert_ne!(base, other);
        }
    }

    /// rule: INV.SOURCE.CONFIGURATION-ROOT-CACHE-REUSE
    #[test]
    fn a_file_changed_during_its_parse_is_not_retained() {
        let fixture = artifact_root("First");
        let cache = settled_cache();
        let configuration = fixture.path.join("Configuration.xml");
        let during = configuration.clone();
        cache.after_next_parse_for_test(move || {
            rewrite_keeping_mtime(&during, configuration_xml("Later").as_bytes());
        });
        let torn = cache.registrations(&fixture.root, &|| Ok(())).unwrap();
        assert!(holds(&torn, "First"), "the parse saw the file it opened");
        let next = cache.registrations(&fixture.root, &|| Ok(())).unwrap();
        assert!(
            holds(&next, "Later"),
            "the changed file must be parsed again"
        );
        assert_eq!(cache.registration_builds_for_test(), 2);

        let payload_root = fixture.path.join("Ext/HomePageWorkArea.xml");
        std::fs::create_dir_all(payload_root.parent().unwrap()).unwrap();
        std::fs::write(&payload_root, b"<HomePage/>").unwrap();
        let builds = std::cell::Cell::new(0);
        let build = || {
            builds.set(builds.get() + 1);
            Ok(json!({"build": builds.get()}))
        };
        let during = payload_root.clone();
        cache.after_next_parse_for_test(move || {
            rewrite_keeping_mtime(&during, b"<HomePage>");
        });
        cache.configuration_payload(&fixture.root, build).unwrap();
        cache.configuration_payload(&fixture.root, build).unwrap();
        assert_eq!(builds.get(), 2, "a payload whose file moved is rebuilt");

        let marker = fixture.path.join("Ext/ParentConfigurations.bin");
        std::fs::write(&marker, b"one").unwrap();
        let parsed_state = {
            let mut parser = unica_metadata_designer::support::SupportStateStreamParser::default();
            parser
                .feed(
                    &std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(
                        "../../tests/fixtures/formats/platform_xml/2.20/support-edit-bin-only/src/Ext/ParentConfigurations.bin",
                    ))
                    .unwrap(),
                )
                .unwrap();
            parser.finish().unwrap()
        };
        let parses = std::cell::Cell::new(0);
        let support = |cache: &RegistrationCache| {
            cache
                .support_state(&fixture.root, &mut || Ok(()), |_file, _checkpoint| {
                    parses.set(parses.get() + 1);
                    Ok(parsed_state.clone())
                })
                .unwrap()
        };
        let during = marker.clone();
        cache.after_next_parse_for_test(move || rewrite_keeping_mtime(&during, b"two"));
        support(&cache);
        support(&cache);
        assert_eq!(
            parses.get(),
            2,
            "a marker that moved while parsed is read again"
        );
    }

    /// rule: INV.SOURCE.CONFIGURATION-ROOT-CACHE-REUSE
    #[test]
    fn every_payload_file_invalidates_the_retained_root() {
        let fixture = artifact_root("First");
        std::fs::create_dir_all(fixture.path.join("Ext")).unwrap();
        for relative in &CONFIGURATION_PAYLOAD_FILES[1..] {
            std::fs::write(fixture.path.join(relative), b"one").unwrap();
        }
        let cache = settled_cache();
        let builds = std::cell::Cell::new(0);
        let build = || {
            builds.set(builds.get() + 1);
            Ok(json!({"build": builds.get()}))
        };
        cache.configuration_payload(&fixture.root, build).unwrap();
        cache.configuration_payload(&fixture.root, build).unwrap();
        assert_eq!(builds.get(), 1);
        for (index, relative) in CONFIGURATION_PAYLOAD_FILES.iter().enumerate() {
            let path = fixture.path.join(relative);
            let bytes = std::fs::read(&path).unwrap();
            let mut changed = bytes.clone();
            changed[0] ^= 1;
            rewrite_keeping_mtime(&path, &changed);
            let payload = cache.configuration_payload(&fixture.root, build).unwrap();
            assert_eq!(
                payload["build"],
                index + 2,
                "{relative} must invalidate the root"
            );
            cache.configuration_payload(&fixture.root, build).unwrap();
            assert_eq!(
                builds.get(),
                index + 2,
                "{relative}: rebuilt once, then retained"
            );
        }
        assert_eq!(
            CONFIGURATION_PAYLOAD_FILES,
            [
                "Configuration.xml",
                "Ext/ParentConfigurations.bin",
                "Ext/HomePageWorkArea.xml",
                "Ext/CommandInterface.xml",
                "Ext/ClientApplicationInterface.xml",
            ]
        );
    }

    /// rule: INV.SOURCE.CONFIGURATION-ROOT-CACHE-REUSE
    #[test]
    fn a_poisoned_retained_index_is_rebuilt() {
        let fixture = artifact_root("First");
        let cache = settled_cache();
        let poisoned = cache.registrations(&fixture.root, &|| Ok(())).unwrap();
        let holder = Arc::clone(&poisoned);
        std::thread::spawn(move || {
            let _files = holder.inner.lock().unwrap();
            panic!("poison the retained index");
        })
        .join()
        .unwrap_err();
        assert!(poisoned
            .contains("CommonModule", "First", &|| Ok(()))
            .is_err());

        let rebuilt = cache.registrations(&fixture.root, &|| Ok(())).unwrap();
        assert!(!Arc::ptr_eq(&poisoned, &rebuilt));
        assert!(holds(&rebuilt, "First"));
        assert_eq!(cache.registration_builds_for_test(), 2);
        let retained = cache.registrations(&fixture.root, &|| Ok(())).unwrap();
        assert!(Arc::ptr_eq(&rebuilt, &retained));
    }

    /// rule: INV.SOURCE.CONFIGURATION-ROOT-CACHE-REUSE
    #[test]
    fn a_poisoned_slot_is_emptied_and_reused() {
        let fixture = artifact_root("First");
        let cache = Arc::new(settled_cache());
        cache.registrations(&fixture.root, &|| Ok(())).unwrap();
        let poisoning = Arc::clone(&cache);
        std::thread::spawn(move || {
            let _held = poisoning.registrations.lock().unwrap();
            panic!("poison the registration slot");
        })
        .join()
        .unwrap_err();
        assert!(cache.registrations.is_poisoned());

        let rebuilt = cache.registrations(&fixture.root, &|| Ok(())).unwrap();
        assert!(holds(&rebuilt, "First"));
        let retained = cache.registrations(&fixture.root, &|| Ok(())).unwrap();
        assert!(Arc::ptr_eq(&rebuilt, &retained));
        assert_eq!(cache.registration_builds_for_test(), 2);
        assert!(!cache.registrations.is_poisoned());
    }

    #[test]
    fn unknown_xml_subtree_uses_one_state_counter_and_cannot_supply_parent_text() {
        let mut state = RootState::new();
        let named = |name: &str| OwnedName {
            local_name: name.to_string(),
            namespace: Some(MD_NS.to_string()),
            prefix: None,
        };
        for name in ["MetaDataObject", "Configuration", "Properties", "Comment"] {
            state.start(named(name), Vec::new(), &|| Ok(())).unwrap();
        }
        for _ in 0..10_000 {
            state
                .start(named("Ignored"), Vec::new(), &|| Ok(()))
                .unwrap();
        }
        assert_eq!(state.stack.len(), 4);
        assert_eq!(state.ignored_depth, 10_000);
        state.text("not direct text".to_string());
        for _ in 0..10_000 {
            state.end(&|| Ok(())).unwrap();
        }
        for _ in 0..4 {
            state.end(&|| Ok(())).unwrap();
        }
        assert_eq!(
            state.properties.get("Comment").map(String::as_str),
            Some("")
        );
    }
}

#[cfg(test)]
mod root_version_tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn parent_version_keeps_literal_spelling_and_ignores_prolog_lookalikes() {
        for version in ["2.20", "2.21", "2.&#50;0", "2.20 "] {
            let header=format!("<?xml version='1.0'?><!-- version='wrong' --><cfg:MetaDataObject xmlns:cfg='{MD_NS}' note='>' version='{version}'>");
            assert_eq!(
                read_configuration_root_version_literal(Cursor::new(header.into_bytes()), &|| Ok(
                    ()
                ))
                .unwrap(),
                Some(version.to_string())
            );
        }
        let header = format!("<MetaDataObject xmlns='{MD_NS}'>");
        assert_eq!(
            read_configuration_root_version_literal(Cursor::new(header.into_bytes()), &|| Ok(()))
                .unwrap(),
            None
        );
    }

    struct HeaderOnly(Cursor<Vec<u8>>);
    impl Read for HeaderOnly {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            if self.0.position() == self.0.get_ref().len() as u64 {
                return Err(io::Error::other(
                    "the full owner body was already proved; do not parse it again",
                ));
            }
            self.0.read(bytes)
        }
    }
    impl Seek for HeaderOnly {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.0.seek(position)
        }
    }

    #[test]
    fn lexical_version_probe_stops_before_parsing_the_owner_body() {
        let header=format!("\u{feff}<?xml version='1.0'?><!-- Юникод & raw comment --><m:MetaDataObject xmlns:m='{MD_NS}' version='2.20'>");
        let source = HeaderOnly(Cursor::new(header.into_bytes()));
        assert_eq!(
            read_configuration_root_version_literal(source, &|| Ok(())).unwrap(),
            Some("2.20".into())
        );
    }

    #[test]
    fn lexical_version_probe_preserves_checkpoint_refusal() {
        let source =
            Cursor::new(format!("<MetaDataObject xmlns='{MD_NS}' version='2.20'>").into_bytes());
        let error = read_configuration_root_version_literal(source, &|| {
            Err(ViewError::new(
                unica_refusal::RefusalCode::Cancelled,
                "cancelled header observation",
            ))
        })
        .unwrap_err();
        assert_eq!(error.code(), unica_refusal::RefusalCode::Cancelled);
    }
}
