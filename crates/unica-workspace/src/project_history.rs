//! Saved files of one admitted actor. Readers pin immutable trees and never
//! re-enter the lane used by writers. The daemon owns the event subscription.
use crate::platform::filesystem::{
    file_stamp, strip_windows_extended_length_prefix, RetainedChildCapability as Child,
    RetainedDirectoryCapability as Directory, RetainedRegularFileCapability as Regular,
};
use imbl::{ordmap::DiffItem, OrdMap};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

type Files = OrdMap<String, String>;
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Position {
    pub epoch: String,
    pub number: u64,
}

#[derive(Clone)]
pub struct Tree {
    pub position: Position,
    files: Files,
    // Retain at most one tree's worth of edits, never full copies per edit.
    past: imbl::Vector<(u64, Files, usize)>,
    edits: usize,
}
impl Tree {
    fn new(files: Files) -> Self {
        Self {
            position: Position {
                epoch: uuid::Uuid::new_v4().to_string(),
                number: 1,
            },
            files,
            past: Default::default(),
            edits: 0,
        }
    }
    fn publish(&mut self, files: Files) {
        if self.files.ptr_eq(&files) {
            return;
        }
        let count = self.files.diff(&files).count();
        if count == 0 {
            return;
        }
        let Some(next) = self.position.number.checked_add(1) else {
            *self = Self::new(files);
            return;
        };
        let budget = self.files.len().max(files.len());
        self.past.push_back((
            self.position.number,
            std::mem::replace(&mut self.files, files),
            count,
        ));
        self.position.number = next;
        self.edits += count;
        while self.edits > budget {
            self.edits -= self.past.pop_front().unwrap().2;
        }
    }
    pub fn len(&self) -> usize {
        self.files.len()
    }
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
    pub fn entries(&self) -> impl Iterator<Item = (&str, &str)> {
        self.files.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
    #[cfg(test)]
    pub(crate) fn hash(&self, path: &str) -> Option<&str> {
        self.files.get(path).map(String::as_str)
    }
    pub fn changes_since<'a>(
        &'a self,
        base: &Position,
    ) -> Option<impl Iterator<Item = (&'a str, Option<&'a str>)>> {
        if base.epoch != self.position.epoch {
            return None;
        }
        let previous = if base.number == self.position.number {
            &self.files
        } else {
            let first = self.past.front()?.0;
            &self
                .past
                .get(usize::try_from(base.number.checked_sub(first)?).ok()?)?
                .1
        };
        Some(previous.diff(&self.files).map(|change| match change {
            DiffItem::Add(k, v) | DiffItem::Update { new: (k, v), .. } => {
                (k.as_str(), Some(v.as_str()))
            }
            DiffItem::Remove(k, _) => (k.as_str(), None),
        }))
    }
}

#[derive(Clone, Default)]
pub struct Cut {
    bindings: BTreeMap<String, (String, &'static str)>,
    trees: BTreeMap<String, Tree>,
}
impl Cut {
    /// Only previously admitted names are eligible for disk fallback.
    pub fn unavailable(bindings: impl IntoIterator<Item = (String, String, &'static str)>) -> Self {
        Self {
            bindings: bindings
                .into_iter()
                .map(|(name, root, scope)| (name, (root, scope)))
                .collect(),
            trees: BTreeMap::new(),
        }
    }
    pub fn tree(&self, name: &str) -> Option<&Tree> {
        self.trees.get(name)
    }
    pub fn resolve(
        &self,
        name: &str,
        root: &str,
        scope: &str,
    ) -> Result<Option<&Tree>, &'static str> {
        let (expected, kind) = self.bindings.get(name).ok_or("unknown source set")?;
        if expected != root || *kind != scope {
            return Err("source request differs from admitted profile");
        }
        Ok(self.tree(name))
    }
}

#[derive(Default)]
struct Pending {
    rename: Option<bool>,
    moved_from: BTreeSet<PathBuf>,
    reset: bool,
    paths: BTreeSet<PathBuf>,
    generation: u64,
}
pub struct ProjectHistory {
    roots: BTreeMap<String, Arc<Directory>>,
    workspace: PathBuf,
    pending: Mutex<Pending>,
    current: Mutex<Cut>,
    observer: OnceLock<Option<std::thread::JoinHandle<()>>>,
    stopped: std::sync::atomic::AtomicBool,
    profile: OnceLock<String>,
    wake: OnceLock<std::sync::mpsc::SyncSender<()>>,
    excluded: OnceLock<Vec<PathBuf>>,
}
impl ProjectHistory {
    pub(crate) fn new(
        workspace: PathBuf,
        roots: impl Iterator<Item = (String, Arc<Directory>)>,
    ) -> Self {
        Self {
            workspace,
            roots: roots.collect(),
            pending: Mutex::new(Pending {
                reset: true,
                ..Default::default()
            }),
            current: Default::default(),
            observer: OnceLock::new(),
            stopped: Default::default(),
            profile: OnceLock::new(),
            wake: OnceLock::new(),
            excluded: OnceLock::new(),
        }
    }
    pub fn roots(&self) -> impl Iterator<Item = &Path> {
        self.roots.values().map(|d| d.path())
    }
    pub(crate) fn available(&self) -> bool {
        !self.stopped.load(std::sync::atomic::Ordering::Acquire)
            && self
                .observer
                .get()
                .is_none_or(|h| h.as_ref().is_some_and(|worker| !worker.is_finished()))
    }
    pub fn stop_observing(&self) {
        self.stopped
            .store(true, std::sync::atomic::Ordering::Release);
        self.lost();
    }
    pub(crate) fn is_outdated(&self, expected: Option<&str>) -> bool {
        expected
            .zip(self.profile.get())
            .is_some_and(|(new, old)| new != old)
    }
    pub fn observe(&self, subscribe: impl FnOnce() -> Option<std::thread::JoinHandle<()>>) {
        self.observer.get_or_init(subscribe);
    }
    pub(crate) fn matches(&self, profile: &str) -> bool {
        self.profile.get().is_some_and(|p| p == profile)
    }
    pub fn start(
        &self,
        profile: String,
        wake: std::sync::mpsc::SyncSender<()>,
        excluded: Vec<PathBuf>,
    ) {
        let _ = self.profile.set(profile);
        let _ = self.excluded.set(excluded);
        let _ = self.wake.set(wake);
        self.lost();
    }
    fn wake(&self) {
        if let Some(w) = self.wake.get() {
            let _ = w.try_send(());
        }
    }
    pub fn changed(&self, paths: &[PathBuf]) {
        self.enqueue(paths, None);
    }
    /// Windows can deliver the two ends of a move separately. Hold both
    /// roots back until the pair is complete, or restore the whole group.
    pub fn rename_half(&self, paths: &[PathBuf], from: bool) {
        self.enqueue(paths, Some(from));
    }
    fn enqueue(&self, paths: &[PathBuf], rename: Option<bool>) {
        if let Ok(mut pending) = self.pending.lock() {
            let mut relevant = false;
            for path in paths {
                let path = strip_windows_extended_length_prefix(path);
                if self.roots().any(|root| path.starts_with(root)) {
                    if rename == Some(true) {
                        pending.moved_from.insert(path.clone());
                    }
                    relevant = true;
                    pending.paths.insert(path);
                }
            }
            if relevant || rename.is_some() {
                pending.generation += 1;
            }
            if let Some(from) = rename {
                match pending.rename.take() {
                    Some(last) if last == from => {
                        pending.reset = true;
                        pending.generation += 1;
                    }
                    Some(_) => (),
                    None => {
                        pending.rename = Some(from);
                        return;
                    }
                }
            }
            if pending.paths.is_empty() && !pending.reset {
                return;
            }
        }
        self.wake();
    }
    pub fn lost(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.reset = true;
            pending.generation += 1;
            pending.paths.clear();
            pending.moved_from.clear();
            pending.rename = None;
        }
        self.wake();
    }
    /// Called by the daemon worker, including the first population after watch().
    pub fn initialize(&self) {
        if !self.available() {
            return;
        }
        if let Ok(mut current) = self.current.lock() {
            let _ = self.refresh(&mut current, true);
        }
    }
    fn scope(&self, dir: &Directory) -> &'static str {
        if dir.path() == self.workspace {
            "ProjectRootPush"
        } else {
            "Push"
        }
    }
    pub fn unavailable(&self) -> Cut {
        Cut::unavailable(self.roots.iter().map(|(name, dir)| {
            (
                name.clone(),
                dir.path().to_string_lossy().replace('\\', "/"),
                self.scope(dir),
            )
        }))
    }
    pub fn capture(&self) -> Cut {
        if !self.available() {
            return self.unavailable();
        }
        let Ok(mut current) = self.current.try_lock() else {
            return self.unavailable();
        };
        self.refresh(&mut current, false)
            .unwrap_or_else(|| self.unavailable())
    }
    fn refresh(&self, current: &mut Cut, background: bool) -> Option<Cut> {
        self.refresh_with(current, background, || {})
    }

    #[cfg(test)]
    pub(crate) fn capture_during(&self, after_drain: impl FnOnce()) -> Option<Cut> {
        self.refresh_with(&mut self.current.lock().unwrap(), false, after_drain)
    }

    fn refresh_with(
        &self,
        current: &mut Cut,
        background: bool,
        after_drain: impl FnOnce(),
    ) -> Option<Cut> {
        let (reset, paths, moved_from, generation) = {
            let mut pending = self.pending.lock().ok()?;
            if pending.rename.is_some() {
                if !background {
                    pending.reset = true;
                    pending.generation += 1;
                    self.wake();
                } else if pending.reset {
                    pending.rename = None;
                }
                if pending.rename.is_some() {
                    return None;
                }
            }
            if pending.reset && !background {
                // A previous scan may have failed without a new file event.
                // Coalesce retries in the bounded worker queue, never in the worker itself.
                self.wake();
                return None;
            }
            let reset = std::mem::take(&mut pending.reset);
            (
                reset,
                std::mem::take(&mut pending.paths),
                std::mem::take(&mut pending.moved_from),
                pending.generation,
            )
        };
        after_drain();
        if reset {
            current.trees.clear();
        }
        let mut next = if current.trees.is_empty() {
            self.unavailable()
        } else {
            current.clone()
        };
        for (name, dir) in &self.roots {
            if dir.validate_named_identity().is_err() {
                self.stop_observing();
                current.trees.clear();
                return None;
            }
            let scope = self.scope(dir);
            let mut scan = Scan {
                root: dir,
                scope,
                excluded: self.excluded.get().map(Vec::as_slice).unwrap_or(&[]),
            };
            let result = if let Some(tree) = next.trees.get_mut(name) {
                let mut files = tree.files.clone();
                let result = paths
                    .iter()
                    // An event for the whole directory supersedes older child
                    // events, including those using a stale spelling after a move.
                    .filter(|p| {
                        !p.ancestors()
                            .skip(1)
                            .take_while(|a| a.starts_with(dir.path()))
                            .any(|a| paths.contains(a))
                    })
                    .filter_map(|p| {
                        p.strip_prefix(dir.path())
                            .ok()
                            .map(|rel| (rel, moved_from.contains(p)))
                    })
                    .try_for_each(|(p, old)| scan.update(p, &mut files, old));
                if result.is_ok() {
                    tree.publish(files);
                }
                result
            } else if background {
                let mut files = Files::new();
                scan.folder(dir, Path::new(""), &mut files).map(|()| {
                    next.trees.insert(name.clone(), Tree::new(files));
                })
            } else {
                return None;
            };
            if result.is_err() {
                current.trees.clear();
                self.pending.lock().ok()?.reset = true;
                return None;
            }
        }
        let mut pending = self.pending.lock().ok()?;
        if pending.generation != generation {
            // The filesystem might already show one side of a later move.
            // Replay the drained paths together with the new batch.
            if !pending.reset {
                pending.paths.extend(paths);
                pending.moved_from.extend(moved_from);
                pending.reset = reset;
            }
            return None;
        }
        *current = next.clone();
        Some(next)
    }
}
#[derive(Default)]
pub(crate) struct Publications(Mutex<Vec<Weak<ProjectHistory>>>, NamePublications);

#[derive(Clone, Default)]
pub struct NamePublications(Arc<Mutex<Arc<NamePublication>>>);
#[derive(Default)]
pub struct NamePublication {
    previous: Weak<()>,
    id: Arc<()>,
    paths: Option<Vec<PathBuf>>,
}
// Retain the last small change only. An unknown or larger publication
// invalidates the whole set, just like missing a generation.
// resource-limit: find.publication-paths
// class: retention
// unit: count
// scope: cache
// value: 64
// resource: Пути последнего сохранения для точечной проверки имён.
// status: unproven
// origin: #2841
// problem: При массовой записи удержание полного перечня дублирует данные публикации.
// on-reach: При превышении заново проверить весь набор.
const PUBLICATION_PATH_LIMIT: usize = 64;
// resource-limit: find.publication-path-length
// class: retention
// unit: bytes
// scope: record
// value: 4096
// resource: Длина одного пути в сохранённом перечне изменений.
// status: unproven
// origin: #2841
// problem: Копирование длинных путей увеличивает память последнего поколения.
// on-reach: При превышении заново проверить весь набор.
const PUBLICATION_PATH_BYTES: usize = 4096;
impl NamePublications {
    pub fn snapshot(&self) -> Arc<NamePublication> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn notify_for_test(&self, paths: Option<&[PathBuf]>) {
        self.advance(paths)
    }
    fn advance(&self, paths: Option<&[PathBuf]>) {
        let paths = paths
            .filter(|p| {
                !p.is_empty()
                    && p.len() <= PUBLICATION_PATH_LIMIT
                    && p.iter()
                        .all(|n| n.is_absolute() && n.as_os_str().len() <= PUBLICATION_PATH_BYTES)
            })
            .map(<[PathBuf]>::to_vec);
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Arc::new(NamePublication {
            previous: Arc::downgrade(&slot.id),
            id: Arc::new(()),
            paths,
        });
    }
}
impl NamePublication {
    pub fn paths_since(&self, prior: &Self) -> Option<&[PathBuf]> {
        self.previous
            .ptr_eq(&Arc::downgrade(&prior.id))
            .then_some(self.paths.as_deref())
            .flatten()
    }
}
impl Publications {
    pub(crate) fn for_names(&self) -> NamePublications {
        self.1.clone()
    }
    pub(crate) fn subscribe(&self, model: &Arc<ProjectHistory>) {
        let mut list = self.0.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|w| w.strong_count() > 0);
        list.push(Arc::downgrade(model));
    }
    pub(crate) fn published(&self, paths: Option<&[PathBuf]>) {
        self.1.advance(paths);
        let list = self.0.lock().unwrap_or_else(|e| e.into_inner());
        for model in list.iter().filter_map(Weak::upgrade) {
            if let Some(paths) = paths {
                model.changed(paths)
            } else {
                model.lost()
            }
        }
    }
}

struct Scan<'a> {
    root: &'a Directory,
    scope: &'static str,
    excluded: &'a [PathBuf],
}
fn invalid() -> io::Error {
    io::Error::from(ErrorKind::InvalidData)
}
impl Scan<'_> {
    fn ignored_dir(&self, name: &str, at_root: bool) -> io::Result<bool> {
        if matches!(
            name,
            ".git"
                | ".gradle"
                | ".build"
                | ".yaxunit"
                | ".local"
                | "build"
                | "target"
                | "temp"
                | "tmp"
        ) {
            return Ok(true);
        }
        if at_root && self.scope == "ProjectRootPush" {
            for reserved in [".git", ".build"] {
                if name.eq_ignore_ascii_case(reserved) {
                    return self
                        .root
                        .child_names_equivalent(name.as_ref(), reserved.as_ref());
                }
            }
        }
        Ok(false)
    }
    fn folder(&mut self, dir: &Directory, relative: &Path, files: &mut Files) -> io::Result<()> {
        dir.visit_immediate_names(|name| {
            let path = relative.join(&name);
            self.child(dir, &path, files, false)
        })
    }
    fn child(
        &mut self,
        dir: &Directory,
        relative: &Path,
        files: &mut Files,
        allow_absent: bool,
    ) -> io::Result<()> {
        let os = relative.file_name().ok_or_else(invalid)?;
        let name = os.to_str().ok_or_else(invalid)?;
        if name.contains('\\') {
            return Err(invalid());
        }
        if self
            .excluded
            .iter()
            .any(|p| self.root.path().join(relative).starts_with(p))
        {
            return Ok(());
        }
        let child = match dir.retain_immediate_child_nofollow(os) {
            Err(e) if allow_absent && e.kind() == ErrorKind::NotFound => return Ok(()),
            result => result?,
        };
        match child {
            Child::Directory(child)
                if !self.ignored_dir(name, relative.components().count() == 1)? =>
            {
                self.folder(&child, relative, files)
            }
            Child::Directory(_) => Ok(()),
            Child::RegularFile(file) => {
                if [".git", ".gitignore", ".gitattributes"]
                    .iter()
                    .any(|file| crate::platform::filesystem::matches_control_file(name, file))
                    || name == "ConfigDumpInfo.xml"
                    || name.starts_with("ConfigDumpInfo.xml.candidate-")
                    || name.starts_with(".v8-runner-dump-start-")
                    || (self.scope == "ProjectRootPush"
                        && relative.components().count() == 1
                        && !name.eq_ignore_ascii_case("Configuration.xml"))
                {
                    return Ok(());
                }
                files.insert(
                    relative.to_str().ok_or_else(invalid)?.replace('\\', "/"),
                    raw_blob(&file)?,
                );
                Ok(())
            }
            _ => Err(invalid()),
        }
    }
    fn update(&mut self, path: &Path, files: &mut Files, moved_from: bool) -> io::Result<()> {
        if path.as_os_str().is_empty() {
            files.clear();
            return self.folder(self.root, Path::new(""), files);
        }
        if path
            .components()
            .any(|p| !matches!(p, Component::Normal(_)))
        {
            return Err(invalid());
        }
        let key = path.to_str().ok_or_else(invalid)?.replace('\\', "/");
        let prefix = format!("{key}/");
        files.remove(&key);
        let children = files
            .range(prefix.clone()..)
            .take_while(|(k, _)| k.starts_with(&prefix))
            .map(|(k, _)| k.clone())
            .collect::<Vec<_>>();
        for child in children {
            files.remove(&child);
        }
        let mut dir = self.root.clone();
        for name in path.parent().ok_or_else(invalid)?.iter() {
            if self.ignored_dir(
                name.to_str().ok_or_else(invalid)?,
                dir.path() == self.root.path(),
            )? {
                return Ok(());
            }
            match dir.retain_directory_child(name) {
                Ok(nested) => dir = nested,
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        // On a case-insensitive volume opening the old spelling can still
        // succeed. Only inspect the old parent, without hashing its siblings.
        if moved_from {
            let old = path.file_name().ok_or_else(invalid)?;
            let mut present = false;
            dir.visit_immediate_names::<io::Error>(|name| {
                present |= name == old;
                Ok(())
            })?;
            if !present {
                return Ok(());
            }
        }
        self.child(&dir, path, files, true)
    }
}
fn raw_blob(file: &Regular) -> io::Result<String> {
    let mut input = file.try_clone_file()?;
    let stamp = file_stamp(&input)?;
    let len = input.metadata()?.len();
    let mut hash = Sha1::new();
    hash.update(format!("blob {len}\0"));
    if io::copy(&mut input, &mut hash)? != len || file_stamp(&input)? != stamp {
        return Err(invalid());
    }
    file.validate_named_identity_relative()?;
    Ok(format!("{:x}", hash.finalize()))
}

#[cfg(test)]
mod name_publication_tests {
    use super::*;
    #[test]
    fn invalidates_without_subscribers_and_drops_uncertain_scope() {
        let p = Publications::default();
        let a = p.for_names();
        let b = p.for_names();
        let old = a.snapshot();
        let dir = std::env::temp_dir();
        p.published(Some(std::slice::from_ref(&dir)));
        let next = b.snapshot();
        assert_eq!(next.paths_since(&old), Some(std::slice::from_ref(&dir)));
        p.published(Some(std::slice::from_ref(&dir)));
        assert!(a.snapshot().paths_since(&old).is_none());
        let mut before = a.snapshot();
        let long = [dir.join("x".repeat(PUBLICATION_PATH_BYTES + 1))];
        let big = vec![dir; PUBLICATION_PATH_LIMIT + 1];
        for inputs in [
            None,
            Some([].as_slice()),
            Some(big.as_slice()),
            Some(long.as_slice()),
        ] {
            p.published(inputs);
            let after = b.snapshot();
            assert!(!Arc::ptr_eq(&before, &after));
            assert!(after.paths_since(&before).is_none());
            before = after;
        }
    }
}
