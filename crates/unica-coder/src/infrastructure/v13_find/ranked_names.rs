//! A single version of accepted XML facts per source. A complete traversal
//! can be replayed only while every dependency remains covered.
use super::*;
use crate::infrastructure::v13_large_configuration::RetainedByDescriptor;
use unica_source_contract::read::FileStamp;

type Descriptors = RetainedByDescriptor<DescriptorNames>;
use unica_workspace::project_history::{NamePublication, NamePublications};

#[derive(Default)]
pub(crate) struct Catalog {
    entries: Descriptors,
    samples: HashMap<PathBuf, Arc<Sample>>,
    observations: Option<Arc<Batch>>,
}
impl std::ops::Deref for Catalog {
    type Target = Descriptors;
    fn deref(&self) -> &Self::Target {
        &self.entries
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_PORTABLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
#[cfg(test)]
thread_local! {
    pub(super) static PARSES: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

pub(super) fn portable() -> bool {
    #[cfg(test)]
    {
        TEST_PORTABLE.get() || std::env::var_os("UNICA_TEST_PORTABLE_NAME_SEARCH").is_some()
    }
    #[cfg(not(test))]
    {
        false
    }
}
type Revision = Option<Arc<NamePublication>>;
fn same(a: &Revision, b: &Revision) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}
fn named_file(
    root: &SourceDirectory,
    parents: &mut HashMap<PathBuf, SourceDirectory>,
    local: &Path,
) -> Option<SourceFile> {
    let mut path = PathBuf::new();
    let mut dir = root.clone();
    for part in local.parent()?.components() {
        if !matches!(part, std::path::Component::Normal(_)) {
            return None;
        }
        path.push(part);
        if let Some(parent) = parents.get(&path) {
            dir = parent.clone()
        } else {
            dir = dir.retain_directory_child(part.as_os_str()).ok()?;
            parents.insert(path.clone(), dir.clone());
        }
    }
    dir.retain_regular_child(local.file_name()?).ok()
}
fn published_files(
    root: &SourceDirectory,
    prior: &Revision,
    now: &Revision,
) -> Option<Vec<FileIdentity>> {
    if same(prior, now) {
        return Some(vec![]);
    }
    let mut parents = HashMap::new();
    now.as_ref()?
        .paths_since(prior.as_ref()?)?
        .iter()
        .map(|p| {
            Some(named_file(root, &mut parents, p.strip_prefix(root.path()).ok()?)?.identity())
        })
        .collect()
}

pub(crate) struct DescriptorNames {
    role: Option<(u8, String, String)>,
    pub(super) index: Option<Box<crate::application::v13::find::NameKeys>>,
    pub(super) name: Option<String>,
    pub(super) synonym: Option<String>,
    pub(super) fields: Vec<Field>,
    pub(super) body_unreadable: bool,
}

#[derive(PartialEq)]
pub(super) struct Field {
    pub(super) name: String,
    pub(super) section: Option<Arc<str>>,
    pub(super) kind: &'static str,
}

pub(super) enum DescriptorKind<'a> {
    Configuration,
    Owner(&'a str, &'a str),
    Child(&'a str, &'a str),
    External(&'a str),
}

impl DescriptorKind<'_> {
    fn accepts(&self, head: &[u8], name: Option<&str>) -> bool {
        match self {
            Self::Configuration => true,
            Self::External(tag) => name.is_some_and(|name| declares_owner(head, tag, name)),
            Self::Owner(tag, stem) | Self::Child(tag, stem) => declares_owner(head, tag, stem),
        }
    }
}

/// Reuse the initial listing during owner descent. A later request can
/// rely on missing families only while all directory observations hold.
pub(super) struct OwnerScan {
    stamp: FileStamp,
    present: [bool; NESTED_FAMILIES.len()],
}

impl OwnerScan {
    pub(super) fn capture(
        owner: &SourceDirectory,
        cache: &RegistrationCache,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<Option<Self>, FindBuildError> {
        // A failed speculative observation must not replace the ordinary
        // descent's classification or change the order of its diagnostics.
        find_checkpoint(deadline, cancellation)?;
        let Some(stamp) = owner.directory_stamp().ok().filter(|s| cache.retains(s)) else {
            return Ok(None);
        };
        let present = present_families(owner, deadline, cancellation)?;
        Ok(Some(Self { stamp, present }))
    }

    pub(super) fn matching_families(
        &self,
        stamp: FileStamp,
    ) -> Option<[bool; NESTED_FAMILIES.len()]> {
        (stamp == self.stamp).then_some(self.present)
    }
}

struct DirectoryObservation {
    path: PathBuf,
    identity: FileIdentity,
    stamp: FileStamp,
}

pub(super) struct NameWalk {
    reused: Vec<Signal>,
    old: Option<Arc<Batch>>,
    stage: Batch,
    fast: bool,
    links: Vec<(Signal, Vec<WeakObservation>)>,
    formerly: Option<HashMap<PathBuf, Vec<WeakObservation>>>,
    dirty: Option<HashMap<PathBuf, Vec<std::ffi::OsString>>>,
    listed: HashMap<PathBuf, Vec<std::ffi::OsString>>,
    family: HashMap<PathBuf, [bool; NESTED_FAMILIES.len()]>,
    root: SourceDirectory,
    directories: Vec<DirectoryObservation>,
    cache: Option<Arc<RegistrationCache>>,
    previous: Arc<Catalog>,
    publications: Option<NamePublications>,
    changed_files: Option<Vec<FileIdentity>>,
    retained: Descriptors,
    samples: HashMap<PathBuf, Arc<Sample>>,
}

#[cfg(test)]
impl Catalog {
    pub(crate) fn match_stamp_for_test(&mut self, path: &Path, stamp: FileStamp) {
        self.entries.get_mut(path).expect("retained descriptor").0 = stamp;
    }
    pub(crate) fn guarded_for_test(&self, path: &Path) -> bool {
        self.observations
            .as_ref()
            .and_then(|b| b.files.get(path))
            .is_some_and(|e| e.signal.check())
    }
    pub(crate) fn ready_for_test(&self) -> bool {
        self.observations.as_ref().is_some_and(|b| b.ready())
    }
}
impl NameWalk {
    pub(super) fn begin(
        source: &LayoutFindSource<'_>,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<Self, FindBuildError> {
        let previous = source
            .cache
            .as_ref()
            .and_then(|c| c.search_descriptors.lock().ok().map(|map| Arc::clone(&map)))
            .unwrap_or_default();
        let old = previous.observations.clone().filter(|b| b.matches(source));
        let generation = source.publications.as_ref().map(NamePublications::snapshot);
        let changed_files = old
            .as_ref()
            .and_then(|b| published_files(source.root, &b.generation, &generation));
        let mut walk = Self {
            reused: Vec::new(),
            old,
            links: Vec::new(),
            formerly: None,
            dirty: None,
            fast: false,
            listed: HashMap::new(),
            family: HashMap::new(),
            stage: Batch {
                root: source.root.identity(),
                source: source.name.to_owned(),
                kind: source.kind,
                generation,
                complete: AtomicBool::new(source.cache.is_some()),
                files: HashMap::new(),
                dirs: HashMap::new(),
                probes: Vec::new(),
                seen: Vec::new(),
                offers: Vec::new(),
            },
            root: source.root.clone(),
            directories: Vec::new(),
            cache: source.cache.clone(),
            previous,
            publications: source.publications.clone(),
            changed_files,
            retained: Descriptors::default(),
            samples: HashMap::new(),
        };
        walk.observe(source.root, deadline, cancellation)?;
        Ok(walk)
    }

    fn unchanged(&self) -> bool {
        same(
            &self.stage.generation,
            &self.publications.as_ref().map(NamePublications::snapshot),
        )
    }
    fn confirms_publication(
        &self,
        deadline: ProviderDeadline,
        cancel: &CancellationToken,
    ) -> Result<bool, FindBuildError> {
        let now = self.publications.as_ref().map(NamePublications::snapshot);
        if same(&self.stage.generation, &now) {
            return Ok(true);
        }
        let scope = published_files(&self.root, &self.stage.generation, &now);
        let batch = if self.fast {
            self.old.as_ref().unwrap().as_ref()
        } else {
            &self.stage
        };
        let entries = if self.fast {
            &self.previous.entries
        } else {
            &self.retained
        };
        let mut parents = HashMap::new();
        for (path, (stamp, facts)) in entries {
            find_checkpoint(deadline, cancel)?;
            let Some(proof) = batch.files.get(path) else {
                continue;
            };
            if scope.as_ref().is_some_and(|s| !s.contains(&proof.id)) {
                continue;
            }
            let Some(file) = named_file(&self.root, &mut parents, path) else {
                return Ok(false);
            };
            if file.identity() != proof.id
                || file.stamp().ok() != Some(*stamp)
                || !proof.signal.check()
            {
                return Ok(false);
            }
            let Ok(head) = read_descriptor_head_prefix(&file, path) else {
                return Ok(false);
            };
            let (name, synonym) = descriptor_identity(&head);
            let Some((role, tag, stem)) = &facts.role else {
                return Ok(false);
            };
            let kind = match role {
                1 => DescriptorKind::Owner(tag, stem),
                2 => DescriptorKind::Child(tag, stem),
                3 => DescriptorKind::External(tag),
                4 => DescriptorKind::Configuration,
                _ => return Ok(false),
            };
            if !kind.accepts(&head, name.as_deref())
                || name != facts.name
                || synonym != facts.synonym
            {
                return Ok(false);
            }
            if *role == 1 {
                let bytes = if head.len() < DESCRIPTOR_HEAD_BYTES {
                    head
                } else {
                    let Ok(bytes) =
                        file.read_bounded(super::super::debug_sources::MAX_DESCRIPTOR_BYTES)
                    else {
                        return Ok(false);
                    };
                    if !bytes.starts_with(&head) {
                        return Ok(false);
                    }
                    bytes
                };
                if fields_for(path, &bytes, tag).as_ref() != Some(&facts.fields) {
                    return Ok(false);
                }
            }
            if file.validate_named_identity_relative().is_err()
                || file.stamp().ok() != Some(*stamp)
                || !proof.signal.check()
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn can_resume(&self, id: FileIdentity) -> bool {
        self.changed_files
            .as_ref()
            .is_some_and(|files| !files.contains(&id))
    }
    fn observe(
        &mut self,
        directory: &SourceDirectory,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<FileStamp, FindBuildError> {
        self.watch_dir(directory, deadline, cancellation)?;
        let path = directory
            .path()
            .strip_prefix(self.root.path())
            .map_err(|_| unsafe_layout_entry())?;
        let stamp = directory.directory_stamp().map_err(child_read_error)?;
        self.directories.push(DirectoryObservation {
            path: path.to_owned(),
            identity: directory.identity(),
            stamp,
        });
        Ok(stamp)
    }

    /// On replay, verify each relative binding and the root. When a proof
    /// fails, walk from the verified root in depth-first order. Check all
    /// bindings even after a membership change, as replacement takes priority.
    pub(super) fn confirm(
        &mut self,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<bool, FindBuildError> {
        if self.fast {
            let b = self.old.as_ref().unwrap();
            let mut ok = b.probes.len() + 1 == b.seen.len();
            if ok {
                for (query, name, key) in &b.probes {
                    find_checkpoint(deadline, cancellation)?;
                    if query(name) != Some(*key) {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                ok = self.root.directory_stamp().map_err(child_read_error)? == b.seen[0].stamp;
                self.root
                    .validate_named_identity()
                    .map_err(|_| unsafe_layout_entry())?;
                ok &= b.ready() && self.unchanged();
            }
            if ok {
                return Ok(false);
            }
        }
        let mut changed = if self.fast || !self.reused.is_empty() {
            !self.confirms_publication(deadline, cancellation)?
        } else {
            false
        };
        let seen_dirs = if self.fast {
            &self.old.as_ref().unwrap().seen
        } else {
            &self.directories
        };
        let accelerated = !self.stage.dirs.is_empty() || self.fast;
        // A failed replay must classify all bindings, including earlier siblings.
        // On a live pass re-observe only a lost directory dependency. Never
        // install a new file proof over bytes read under a previous guard.
        for final_check in [false, true] {
            if final_check
                && (!accelerated
                    || (!self.fast
                        && self.stage.probes.len() + 1 == seen_dirs.len()
                        && self.stage.dirs.len() == seen_dirs.len()
                        && self.stage.dirs.values().all(|e| e.signal.check())))
            {
                break;
            }
            if final_check {
                self.stage.probes.clear()
            }
            let mut stack = vec![(Path::new(""), self.root.clone())];
            for seen in seen_dirs {
                find_checkpoint(deadline, cancellation)?;
                if let Some(name) = seen.path.file_name() {
                    let parent = seen.path.parent().ok_or_else(unsafe_layout_entry)?;
                    while stack.last().is_some_and(|(path, _)| *path != parent) {
                        stack.pop();
                    }
                    let (_, base) = stack.last().ok_or_else(unsafe_layout_entry)?;
                    let fresh = base
                        .retain_directory_child(name)
                        .map_err(|_| unsafe_layout_entry())?;
                    stack.push((&seen.path, fresh));
                }
                let (_, dir) = stack.last().ok_or_else(unsafe_layout_entry)?;
                if dir.identity() != seen.identity {
                    return Err(unsafe_layout_entry());
                }
                changed |= dir.directory_stamp().map_err(child_read_error)? != seen.stamp;
                if self.fast || !accelerated {
                    continue;
                }
                let path = dir.path();
                let lost = self.stage.dirs.get(path).is_some_and(|e| !e.signal.check());
                #[cfg(test)]
                let lost = lost || (PROBE_ALL.get() && self.family.contains_key(path));
                if lost {
                    let replacement = dir.observation();
                    let membership = if let Some(names) = self.listed.get(path) {
                        immediate_names(dir, None, deadline, cancellation, None)
                            .map(|now| now == *names)
                    } else if let Some(present) = self.family.get(path) {
                        confirm_families(dir, present, deadline, cancellation)
                    } else {
                        Ok(true)
                    }; // A command directory contributes its binding only.
                    let same = match membership {
                        Ok(same) => same,
                        Err(err) => {
                            // A failed listing can be caused by a replaced ancestor.
                            // Preserve cancellation and the original error for an intact chain.
                            find_checkpoint(deadline, cancellation)?;
                            dir.validate_named_identity()
                                .map_err(|_| unsafe_layout_entry())?;
                            return Err(err);
                        }
                    };
                    changed |=
                        !same || dir.directory_stamp().map_err(child_read_error)? != seen.stamp;
                    if let Some((signal, query)) =
                        replacement.filter(|(s, _)| !changed && s.check())
                    {
                        self.stage.dirs.insert(
                            path.to_owned(),
                            Evidence {
                                id: dir.identity(),
                                signal,
                                query: Some(query),
                            },
                        );
                    } else {
                        self.stage.disable()
                    }
                }
                if let Some(name) = seen.path.file_name() {
                    let parent = path
                        .parent()
                        .and_then(|p| self.stage.dirs.get(p))
                        .and_then(|e| e.query.clone());
                    if let (Some(q), Some(k)) = (parent, dir.binding_key()) {
                        self.stage.probes.push((q, name.to_owned(), k))
                    } else {
                        self.stage.disable()
                    }
                }
            }
        }
        self.root
            .validate_named_identity()
            .map_err(|_| unsafe_layout_entry())?;
        if self.fast {
            let b = self.old.as_ref().unwrap();
            // A publication alone cannot turn a verified answer into an error.
            // All file guards and the physical bindings must still be valid.
            changed |= !b.ready();
        }
        if !self.fast && !self.reused.is_empty() {
            for proof in &self.reused {
                find_checkpoint(deadline, cancellation)?;
                if !proof.check() {
                    changed = true;
                    self.stage.disable();
                    break;
                }
            }
        }
        if !self.fast && !changed && self.cache.is_some() {
            self.links = self.stage.links(self.root.path(), deadline, cancellation)?;
        }
        Ok(changed)
    }

    #[cfg(test)]
    pub(crate) fn stage_test_edge(&mut self, signal: Signal) {
        self.links.push((signal, Vec::new()))
    }

    /// A concurrent walk may already have published a more recent snapshot.
    /// Replacing the complete map also drops removed or unreadable descriptors.
    pub(super) fn publish(mut self) {
        if self.fast {
            return;
        }
        if !self.unchanged() {
            return;
        }
        self.stage.seen = self.directories;
        if !self.stage.ready() || self.stage.probes.len() + 1 != self.stage.seen.len() {
            self.stage.disable();
            self.stage.offers = Vec::new();
            self.stage.probes = Vec::new();
            self.stage.seen = Vec::new();
        }
        let next = Arc::new(Catalog {
            entries: self.retained,
            samples: self.samples,
            observations: (!self.stage.dirs.is_empty() || !self.stage.files.is_empty())
                .then(|| Arc::new(self.stage)),
        });
        if let Some(cache) = self.cache {
            if let Ok(mut slot) = cache.search_descriptors.lock() {
                if Arc::ptr_eq(&slot, &self.previous) {
                    for (parent, edges) in self.links {
                        parent.children(edges)
                    }
                    *slot = next;
                }
            }
        }
    }
}

impl DirectoryBuild {
    pub(super) fn observe_directory(
        &mut self,
        directory: &SourceDirectory,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<Option<FileStamp>, FindBuildError> {
        self.walks
            .last_mut()
            .map(|walk| walk.observe(directory, deadline, cancellation))
            .transpose()
    }

    /// Keep the original depth-first confirmation order. A leaf still
    /// needs its own fresh, relative open and stamp check at confirmation.
    pub(super) fn observe_leaf(
        &mut self,
        collection: &str,
        name: &str,
        identity: FileIdentity,
        scan: &OwnerScan,
    ) -> bool {
        if scan.present.iter().any(|&exists| exists) {
            return false;
        }
        let Some(walk) = self.walks.last_mut() else {
            return false;
        };
        walk.family
            .insert(walk.root.path().join(collection).join(name), scan.present);
        walk.directories.push(DirectoryObservation {
            path: Path::new(collection).join(name),
            identity,
            stamp: scan.stamp,
        });
        true
    }

    pub(super) fn verify_file(&self, file: &SourceFile) -> Result<(), FindBuildError> {
        if self.ranker.is_some() {
            file.validate_named_identity_relative()
        } else {
            file.validate_named_identity()
        }
        .map_err(|_| unsafe_layout_entry())
    }
}

impl WorkspaceFindDirectoryBuilder {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn descriptor_names(
        &self,
        file: &SourceFile,
        relative: &Path,
        kind: DescriptorKind<'_>,
        source: &LayoutFindSource<'_>,
        build: &mut DirectoryBuild,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<Option<Arc<DescriptorNames>>, FindBuildError> {
        find_checkpoint(deadline, cancellation)?;
        // A stamp from a Windows directory listing is not authoritative. Use
        // the retained file itself. Unsettled files must be read every time.
        let stamp = source
            .cache
            .as_ref()
            .filter(|_| build.ranker.is_some())
            .and_then(|cache| {
                let stamp = file.stamp().ok()?;
                cache.retains(&stamp).then_some(stamp)
            });
        let ranked = build.ranker.is_some();
        let candidate = stamp.and_then(|stamp| {
            let (_, old) = build
                .walks
                .last()?
                .previous
                .get(relative)
                .filter(|(prior, _)| *prior == stamp)?;
            let (role, tag, stem) = old.role.as_ref()?;
            (Sample::role(&kind) == (*role, tag.as_str(), stem.as_str())).then(|| Arc::clone(old))
        });
        if let Some(w) = build.walks.last_mut() {
            let reusable = w.watch_xml(file, relative, stamp.is_some());
            if reusable {
                if let (Some(stamp), Some(facts)) = (stamp, &candidate) {
                    w.reused.push(w.stage.files[relative].signal.clone());
                    w.retained
                        .insert(relative.to_owned(), (stamp, Arc::clone(facts)));
                    return Ok(Some(Arc::clone(facts)));
                }
            }
        }
        let Some(head) =
            self.read_descriptor_head(file, relative, source, build, deadline, cancellation)?
        else {
            return Ok(None);
        };
        let data = candidate
            .as_ref()
            .and_then(|_| build.walks.last()?.previous.samples.get(relative).cloned());
        let original = data.as_ref().and_then(|s| s.unpack());
        let candidate = candidate.as_ref().filter(|_| {
            original
                .as_ref()
                .is_some_and(|data| data[..data.len().min(DESCRIPTOR_HEAD_BYTES)] == head[..])
        });
        let (name, synonym) = if let Some(old) = &candidate {
            (old.name.clone(), old.synonym.clone())
        } else {
            #[cfg(test)]
            PARSES.with(|p| {
                let (heads, bodies) = p.get();
                p.set((heads + 1, bodies))
            });
            let pair = descriptor_identity(&head);
            if !kind.accepts(&head, pair.0.as_deref()) {
                // A rejected descriptor is a dependency too.
                if let Some(w) = build.walks.last() {
                    w.incomplete()
                }
                return Ok(None);
            }
            pair
        };
        let mut facts = DescriptorNames {
            role: None,
            index: None,
            name,
            synonym,
            fields: Vec::new(),
            body_unreadable: false,
        };
        let before = build.omissions.total;
        let owner = matches!(kind, DescriptorKind::Owner(_, _)) && (ranked || build.live.is_some());
        let bytes = if owner && head.len() >= DESCRIPTOR_HEAD_BYTES {
            let result = file.read_bounded(super::super::debug_sources::MAX_DESCRIPTOR_BYTES);
            if ranked {
                find_checkpoint(deadline, cancellation)?;
                build.verify_file(file)?;
            }
            match result {
                Ok(data) => {
                    if ranked && !data.starts_with(&head) {
                        return Err(FindBuildError::new(
                            RefusalCode::ConcurrentChange,
                            "descriptor changed between prefix and body reads",
                        ));
                    }
                    data
                }
                Err(_) => {
                    build.record_omission(source.name, "descriptor_unreadable");
                    facts.body_unreadable = true;
                    return Ok(Some(Arc::new(facts)));
                }
            }
        } else {
            head
        };
        if owner && (!ranked || bytes.len() < DESCRIPTOR_HEAD_BYTES) {
            build.verify_file(file)?;
        }
        if let (Some(stamp), Some(old)) = (stamp, candidate) {
            if original.as_deref() == Some(bytes.as_slice()) && file.stamp().ok() == Some(stamp) {
                find_checkpoint(deadline, cancellation)?;
                let walk = build.walks.last_mut().expect("ranked walk");
                if !walk
                    .stage
                    .files
                    .get(relative)
                    .is_some_and(|e| e.signal.check())
                {
                    walk.samples
                        .insert(relative.to_owned(), data.as_ref().unwrap().clone());
                }
                walk.retained
                    .insert(relative.to_owned(), (stamp, Arc::clone(old)));
                return Ok(Some(Arc::clone(old)));
            }
        }
        drop(original);
        if let DescriptorKind::Owner(tag, _) = kind {
            if owner {
                #[cfg(test)]
                PARSES.with(|p| {
                    let (heads, bodies) = p.get();
                    p.set((heads, bodies + 1))
                });
                if let Some(fields) = fields_for(relative, &bytes, tag) {
                    facts.fields = fields
                } else {
                    build.record_omission(source.name, "descriptor_unreadable")
                }
            }
        }
        if let (Some(stamp), Some(walk)) = (stamp, build.walks.last_mut()) {
            if file.stamp().ok() != Some(stamp) {
                walk.incomplete();
            } else if before == build.omissions.total {
                if let DescriptorKind::Owner(_, stem) | DescriptorKind::Child(_, stem) = kind {
                    facts.prepare_index(relative, stem, deadline, cancellation)?;
                }
                let guarded = walk
                    .stage
                    .files
                    .get(relative)
                    .is_some_and(|e| e.signal.check());
                if !guarded {
                    let Some(sample) = Sample::take(&kind, bytes) else {
                        walk.incomplete();
                        return Ok(Some(Arc::new(facts)));
                    };
                    walk.samples.insert(relative.to_owned(), Arc::new(sample));
                }
                let (r, t, s) = Sample::role(&kind);
                facts.role = Some((r, t.to_owned(), s.to_owned()));
                let facts = Arc::new(facts);
                walk.retained
                    .insert(relative.to_owned(), (stamp, Arc::clone(&facts)));
                return Ok(Some(facts));
            }
        }
        Ok(Some(Arc::new(facts)))
    }
}

fn fields_for(relative: &Path, bytes: &[u8], tag: &str) -> Option<Vec<Field>> {
    use unica_source_designer::owner::MD_CLASSES_NS;
    let (_, doc) =
        unica_source_designer::owner::parse_platform_xml_document(relative, bytes).ok()?;
    let mut fields = Vec::new();
    if let Some(owner) = doc
        .root_element()
        .children()
        .find(|node| node.has_tag_name((MD_CLASSES_NS, tag)))
    {
        collect_fields(&mut fields, None, owner);
    }
    Some(fields)
}
fn collect_fields(
    fields: &mut Vec<Field>,
    parent: Option<Arc<str>>,
    owner: roxmltree::Node<'_, '_>,
) {
    use unica_source_designer::owner::{metadata_artifact_property, MD_CLASSES_NS};
    let children = owner
        .children()
        .filter(|n| n.has_tag_name((MD_CLASSES_NS, "ChildObjects")))
        .flat_map(|n| n.children())
        .filter(|n| n.is_element() && n.tag_name().namespace() == Some(MD_CLASSES_NS));
    for child in children {
        let kind = match child.tag_name().name() {
            "Attribute" => "Attribute",
            "Dimension" => "Dimension",
            "TabularSection" if parent.is_none() => "TabularSection",
            _ => continue,
        };
        let Some(name) = metadata_artifact_property(child, "Name") else {
            continue;
        };
        let section =
            (kind == "TabularSection").then(|| Arc::<str>::from(format!(".TabularSection.{name}")));
        fields.push(Field {
            name,
            kind,
            section: parent.clone(),
        });
        if section.is_some() {
            collect_fields(fields, section, child);
        }
    }
}

/// A successful typed open already proves the entry's kind without
/// following links. On failure retain the ordinary classification and
/// error handling (including malformed entries and command directories).
pub(super) fn ranked_child(
    directory: &SourceDirectory,
    name: &OsStr,
    deadline: ProviderDeadline,
    cancellation: &CancellationToken,
) -> Result<SourceEntry, FindBuildError> {
    find_checkpoint(deadline, cancellation)?;
    if Path::new(name).extension() == Some(OsStr::new("xml")) {
        if let Ok(file) = directory.retain_regular_child(name) {
            return Ok(SourceEntry::RegularFile(file));
        }
    } else if let Ok(child) = directory.retain_directory_child(name) {
        return Ok(SourceEntry::Directory(child));
    }
    retain_enumerated_child(directory, name, deadline, cancellation)
}

// A fallback mask asks the caller to try three names. It is not evidence.
// On loss of the original observation confirm the actual children directly.
fn confirm_families(
    dir: &SourceDirectory,
    previous: &[bool; NESTED_FAMILIES.len()],
    deadline: ProviderDeadline,
    cancel: &CancellationToken,
) -> Result<bool, FindBuildError> {
    let mut same = true;
    for ((name, _), was) in NESTED_FAMILIES.into_iter().zip(previous) {
        let exists = match retain_optional_child(dir, OsStr::new(name), deadline, cancel)? {
            Some(SourceEntry::Directory(_)) => true,
            Some(_) => return Err(unsafe_layout_entry()),
            None => false,
        };
        same &= exists == *was;
    }
    Ok(same)
}
#[cfg(test)]
thread_local! {
    pub(super) static PROBE_ALL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
/// One scan avoids repeatedly trying to open absent families. When
/// enumeration or name comparison is unavailable, probe all three names.
pub(super) fn present_families(
    owner: &SourceDirectory,
    deadline: ProviderDeadline,
    cancellation: &CancellationToken,
) -> Result<[bool; NESTED_FAMILIES.len()], FindBuildError> {
    #[cfg(test)]
    if PROBE_ALL.get() {
        return Ok([true; NESTED_FAMILIES.len()]);
    }
    let mut present = [false; NESTED_FAMILIES.len()];
    let Ok(comparator) = owner.child_name_comparator() else {
        return Ok([true; NESTED_FAMILIES.len()]);
    };
    let scan = owner.visit_immediate_names::<io::Error>(|entry| {
        find_checkpoint(deadline, cancellation)
            .map_err(|error| io::Error::other(error.to_string()))?;
        for (index, (name, _)) in NESTED_FAMILIES.iter().enumerate() {
            if !present[index] {
                present[index] = comparator.names_equivalent(&entry, OsStr::new(name))?;
            }
        }
        Ok(())
    });
    find_checkpoint(deadline, cancellation)?;
    if scan.is_err() {
        present.fill(true);
    }
    Ok(present)
}

// Share the uncompressed byte budget across actors and outstanding snapshots.
// An entry that cannot reserve space stays on the ordinary read path.
use std::sync::atomic::{AtomicUsize as Counter, Ordering::Relaxed as Rlx};
// resource-limit: find.descriptor-samples
// class: retention
// unit: bytes
// scope: process
// value: 134217728
// resource: Исходный объём образцов XML для повторной сверки при отсутствии непрерывного наблюдения.
// status: unproven
// origin: #2841
// problem: При одновременных проходах по нескольким наборам остаются образцы нескольких поколений.
// on-reach: Текущий результат выдаётся без сохранения записи. При следующем обращении XML читается заново.
const CAP: usize = 128 * 1024 * 1024;
static USED: Counter = Counter::new(0);
#[cfg(test)]
thread_local! {
    static TEST_USED: std::cell::Cell<&'static Counter> = const { std::cell::Cell::new(&USED) };
}
#[cfg(test)]
pub(super) fn separate_budget(value: &'static Counter) {
    TEST_USED.set(value)
}
fn budget() -> &'static Counter {
    #[cfg(test)]
    {
        TEST_USED.get()
    }
    #[cfg(not(test))]
    {
        &USED
    }
}
struct Sample {
    #[cfg(test)]
    used: &'static Counter,
    bytes: Box<[u8]>,
    len: usize,
}

thread_local! {
    static CODEC: std::cell::RefCell<flate2::Compress> =
        std::cell::RefCell::new(flate2::Compress::new(flate2::Compression::fast(), false));
}
impl Sample {
    fn store(data: Vec<u8>) -> Box<[u8]> {
        if data.len() >= 8192 {
            let mut out = Vec::with_capacity(data.len() * 3 / 4);
            let ok = CODEC.with(|codec| {
                let mut c = codec.borrow_mut();
                c.reset();
                matches!(
                    c.compress_vec(&data, &mut out, flate2::FlushCompress::Finish),
                    Ok(flate2::Status::StreamEnd)
                ) && c.total_in() == data.len() as u64
            });
            if ok && out.len() < data.len() {
                return out.into_boxed_slice();
            }
        }
        data.into_boxed_slice()
    }
    fn unpack(&self) -> Option<std::borrow::Cow<'_, [u8]>> {
        if self.len == self.bytes.len() {
            return Some(std::borrow::Cow::Borrowed(&self.bytes));
        }
        if self.len > CAP {
            return None;
        }
        let mut out = Vec::with_capacity(self.len + 1);
        let mut c = flate2::Decompress::new(false);
        if !matches!(
            c.decompress_vec(&self.bytes, &mut out, flate2::FlushDecompress::Finish),
            Ok(flate2::Status::StreamEnd)
        ) || out.len() != self.len
            || c.total_in() != self.bytes.len() as u64
        {
            return None;
        }
        Some(std::borrow::Cow::Owned(out))
    }
    fn role<'a>(kind: &DescriptorKind<'a>) -> (u8, &'a str, &'a str) {
        match *kind {
            DescriptorKind::Owner(tag, stem) => (1, tag, stem),
            DescriptorKind::Child(tag, stem) => (2, tag, stem),
            DescriptorKind::External(tag) => (3, tag, ""),
            DescriptorKind::Configuration => (4, "", ""),
        }
    }
    fn take(_kind: &DescriptorKind<'_>, bytes: Vec<u8>) -> Option<Self> {
        let len = bytes.len();
        budget()
            .try_update(Rlx, Rlx, |v| v.checked_add(len).filter(|v| *v <= CAP))
            .ok()?;
        let bytes = Self::store(bytes);
        Some(Self {
            bytes,
            len,
            #[cfg(test)]
            used: budget(),
        })
    }
}
impl Drop for Sample {
    fn drop(&mut self) {
        let size = self.len;
        drop(std::mem::take(&mut self.bytes));
        #[cfg(test)]
        self.used.fetch_sub(size, Rlx);
        #[cfg(not(test))]
        USED.fetch_sub(size, Rlx);
    }
}
#[cfg(test)]
pub(super) fn test_bytes() -> usize {
    budget().load(Rlx)
}
#[cfg(test)]
#[test]
fn sample_budget_reservations_are_atomic() {
    use std::sync::Barrier;
    static PRIVATE: Counter = Counter::new(0);
    separate_budget(&PRIVATE);
    assert_eq!(PRIVATE.load(Rlx), 0);
    let prior = Sample::take(&DescriptorKind::Configuration, vec![1; CAP - 1024]).unwrap();
    let gate = Barrier::new(2);
    std::thread::scope(|scope| {
        let run = || {
            separate_budget(&PRIVATE);
            gate.wait();
            let block = Sample::take(&DescriptorKind::Configuration, vec![2; 1024]);
            gate.wait();
            block
        };
        let a = scope.spawn(run);
        let b = run();
        let other = a.join().unwrap();
        assert_ne!(other.is_some(), b.is_some());
        assert_eq!(PRIVATE.load(Rlx), CAP);
    });
    assert_eq!(PRIVATE.load(Rlx), CAP - 1024);
    drop(prior);
    assert_eq!(PRIVATE.load(Rlx), 0);
}
use std::sync::atomic::{AtomicBool, Ordering};
use unica_source_contract::read::{BindingQuery, DirectoryBinding};
use unica_source_contract::read::{ObservationHandle as Signal, WeakObservation};
struct Evidence {
    id: FileIdentity,
    signal: Signal,
    query: Option<BindingQuery>,
}
enum Offer {
    Document(FindDocument),
    Indexed(String, String, Arc<DescriptorNames>, Option<usize>, String),
}
pub(crate) struct Batch {
    root: FileIdentity,
    source: String,
    kind: SourceSetKind,
    generation: Revision,
    complete: AtomicBool,
    files: HashMap<PathBuf, Evidence>,
    dirs: HashMap<PathBuf, Evidence>,
    probes: Vec<(BindingQuery, std::ffi::OsString, DirectoryBinding)>,
    seen: Vec<DirectoryObservation>,
    offers: Vec<Offer>,
}
impl Batch {
    fn links(
        &self,
        base: &Path,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<Vec<(Signal, Vec<WeakObservation>)>, FindBuildError> {
        // Direct children only. Links are weak, affect eviction only and never grant trust.
        let mut edges: HashMap<&Path, Vec<WeakObservation>> = HashMap::new();
        for path in self.dirs.keys() {
            find_checkpoint(deadline, cancellation)?;
            edges.insert(path.as_path(), Vec::new());
        }
        for (path, e) in &self.dirs {
            find_checkpoint(deadline, cancellation)?;
            if path == base {
                continue;
            }
            if let Some(list) = path.parent().and_then(|p| edges.get_mut(p)) {
                list.push(Arc::downgrade(&e.signal))
            }
        }
        for (path, e) in &self.files {
            find_checkpoint(deadline, cancellation)?;
            if let Some(list) = base.join(path).parent().and_then(|p| edges.get_mut(p)) {
                list.push(Arc::downgrade(&e.signal))
            }
        }
        let mut links = Vec::with_capacity(edges.len());
        for (path, list) in edges {
            find_checkpoint(deadline, cancellation)?;
            links.push((self.dirs[path].signal.clone(), list));
        }
        Ok(links)
    }
    fn matches(&self, s: &LayoutFindSource<'_>) -> bool {
        self.root == s.root.identity() && self.source == s.name && self.kind == s.kind
    }
    fn ready(&self) -> bool {
        self.complete.load(Ordering::Acquire)
            && self
                .files
                .values()
                .chain(self.dirs.values())
                .all(|x| x.signal.check())
    }
    fn disable(&self) {
        self.complete.store(false, Ordering::Release)
    }
}
impl NameWalk {
    pub(super) fn listed(&mut self, dir: &SourceDirectory, entries: &[std::ffi::OsString]) {
        self.listed.insert(dir.path().to_owned(), entries.to_vec());
    }
    pub(super) fn family_list(&mut self, path: &Path, present: [bool; NESTED_FAMILIES.len()]) {
        self.family.insert(path.to_owned(), present);
    }
    pub(super) fn watch_dir(
        &mut self,
        dir: &SourceDirectory,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<(), FindBuildError> {
        if self.cache.is_none() {
            return Ok(());
        }
        let path = dir.path();
        if self.stage.dirs.contains_key(path) {
            return Ok(());
        }
        let id = dir.identity();
        let mut pair = None;
        if let Some(b) = &self.old {
            if let Some(g) = b.dirs.get(path).filter(|g| g.id == id) {
                if g.signal.check() {
                    pair = g.query.clone().map(|q| (g.signal.clone(), q))
                } else {
                    if self.dirty.is_none() {
                        let mut dirty: HashMap<PathBuf, Vec<std::ffi::OsString>> = HashMap::new();
                        for (child, e) in &b.dirs {
                            find_checkpoint(deadline, cancellation)?;
                            if !e.signal.check() {
                                if let (Some(k), Some(n)) = (child.parent(), child.file_name()) {
                                    dirty.entry(k.to_owned()).or_default().push(n.to_owned());
                                }
                            }
                        }
                        self.dirty = Some(dirty);
                    }
                    if let Some(names) = self.dirty.as_mut().and_then(|m| m.remove(path)) {
                        for n in names {
                            find_checkpoint(deadline, cancellation)?;
                            let _ = dir.check_directory_child(&n);
                        }
                    }
                }
            }
        }
        let installing = pair.is_none();
        if let Some((signal, query)) = pair.or_else(|| dir.observation()) {
            if let Some(b) = self
                .old
                .as_ref()
                .filter(|b| installing && b.dirs.get(path).is_some_and(|e| e.id == id))
            {
                if self.formerly.is_none() {
                    let mut groups: HashMap<PathBuf, Vec<WeakObservation>> = HashMap::new();
                    for (p, e) in &b.dirs {
                        find_checkpoint(deadline, cancellation)?;
                        if let Some(parent) = p.parent().filter(|_| p != self.root.path()) {
                            groups
                                .entry(parent.to_owned())
                                .or_default()
                                .push(Arc::downgrade(&e.signal))
                        }
                    }
                    for (p, e) in &b.files {
                        find_checkpoint(deadline, cancellation)?;
                        if let Some(parent) = self.root.path().join(p).parent() {
                            groups
                                .entry(parent.to_owned())
                                .or_default()
                                .push(Arc::downgrade(&e.signal))
                        }
                    }
                    self.formerly = Some(groups);
                }
                if let Some(edges) = self.formerly.as_mut().and_then(|g| g.remove(path)) {
                    signal.children(edges)
                }
            }
            self.stage.dirs.insert(
                path.to_owned(),
                Evidence {
                    id,
                    signal,
                    query: Some(query),
                },
            );
        } else {
            self.stage.disable()
        }
        Ok(())
    }
    pub(super) fn watch_xml(&mut self, file: &SourceFile, path: &Path, stable: bool) -> bool {
        if self.cache.is_none() {
            return false;
        }
        if !stable {
            self.stage.disable()
        }
        let id = file.identity();
        let old = self
            .old
            .as_ref()
            .and_then(|b| b.files.get(path))
            .filter(|g| g.id == id && g.signal.check())
            .map(|g| g.signal.clone());
        let reusable = old.is_some() && self.can_resume(id);
        if let Some(signal) = old.or_else(|| file.observation()) {
            self.stage.files.insert(
                path.to_owned(),
                Evidence {
                    id,
                    signal,
                    query: None,
                },
            );
        } else {
            self.stage.disable()
        }
        reusable
    }
    pub(super) fn replay(
        build: &mut DirectoryBuild,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<bool, FindBuildError> {
        let Some(walk) = build.walks.last_mut() else {
            return Ok(false);
        };
        let Some(batch) = walk
            .old
            .as_ref()
            .filter(|b| same(&b.generation, &walk.stage.generation) && b.ready())
        else {
            return Ok(false);
        };
        let ranker = build.ranker.as_mut().expect("ranked");
        walk.fast = true;
        for row in &batch.offers {
            find_checkpoint(deadline, cancellation)?;
            build.attempted_entries = build.attempted_entries.saturating_add(1);
            let count = match row {
                Offer::Document(doc) => {
                    let n = doc.estimated_identity_bytes();
                    ranker.offer(doc.clone());
                    n
                }
                Offer::Indexed(at, kind, facts, field, address) => {
                    let entry = match field {
                        Some(i) => facts.indexed_field(*i),
                        None => facts.indexed_owner(),
                    }
                    .expect("frozen keys");
                    let n = entry.estimated_identity_bytes(at, kind);
                    ranker.offer_folded(at, kind, entry, address);
                    n
                }
            };
            build.attempted_fact_bytes = build.attempted_fact_bytes.saturating_add(count);
        }
        Ok(true)
    }
    pub(super) fn remember_index(
        &mut self,
        at: &str,
        kind: &str,
        facts: &Arc<DescriptorNames>,
        ordinal: Option<usize>,
    ) {
        if !self.stage.complete.load(Rlx) {
            return;
        }
        self.stage.offers.push(Offer::Indexed(
            at.to_owned(),
            kind.to_owned(),
            facts.clone(),
            ordinal,
            at.trim().to_lowercase(),
        ));
    }
    pub(super) fn remember_doc(&mut self, d: &FindDocument) {
        if !self.stage.complete.load(Rlx) {
            return;
        }
        self.stage.offers.push(Offer::Document(d.clone()));
    }
    pub(super) fn incomplete(&self) {
        self.stage.disable()
    }
}
#[test]
fn compressed_and_raw_samples_round_trip() {
    let mut x = 1u32;
    for size in [8191usize, 8192, 8193, 1000000] {
        for random in [true, false] {
            let data: Vec<u8> = (0..size)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    if random {
                        x as u8
                    } else {
                        42
                    }
                })
                .collect();
            let mut sample = Sample::take(&DescriptorKind::Configuration, data.clone()).unwrap();
            assert_eq!(sample.unpack().unwrap().as_ref(), data.as_slice());
            if !random && size >= 8192 {
                assert!(sample.bytes.len() < size);
                let len = sample.bytes.len();
                let saved = std::mem::replace(&mut sample.bytes, vec![0; len].into_boxed_slice());
                assert!(sample.unpack().is_none());
                sample.bytes = saved;
            }
        }
    }
}

impl DirectoryBuild {
    pub(super) fn again(&self, dir: &SourceDirectory, name: &OsStr) -> Option<SourceFile> {
        if self.ranker.is_none() || Path::new(name).extension() != Some(OsStr::new("xml")) {
            return None;
        }
        let walk = self.walks.last()?;
        let old = walk.old.as_ref()?;
        if old.dirs.get(dir.path())?.id != dir.identity() {
            return None;
        }
        let path = dir.path().strip_prefix(walk.root.path()).ok()?.join(name);
        let g = old.files.get(&path)?;
        if !walk.can_resume(g.id) || !g.signal.check() {
            return None;
        }
        let (stamp, facts) = walk.previous.get(&path)?;
        facts.role.as_ref()?;
        let f = dir.resume_observed_file(name, g.id, g.signal.clone())?;
        if f.stamp().ok().as_ref() != Some(stamp) {
            return None;
        }
        Some(f)
    }
}
