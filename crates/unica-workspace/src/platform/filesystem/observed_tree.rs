//! Incremental inputs of a content index under an admitted source root.
//! Only an uninterrupted operating-system observation makes a cached negative
//! result usable. A file or subtree without such evidence stays an exact input.
use super::{FileIdentity, RetainedDirectoryCapability};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub trait ObservedSourceIndex {
    fn includes(&self, path: &Path) -> bool;
    fn replace(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()>;
    fn remove(&mut self, path: &Path);
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum UnobservedInput {
    File(PathBuf),
    Directory(PathBuf),
}

pub struct ObservedSourceTree {
    root: Arc<RetainedDirectoryCapability>,
    #[cfg(windows)]
    state: windows::Tree,
}

impl ObservedSourceTree {
    pub const fn is_available() -> bool {
        cfg!(windows)
    }

    pub(crate) fn new(root: Arc<RetainedDirectoryCapability>, capacity: usize) -> io::Result<Self> {
        #[cfg(windows)]
        {
            Ok(Self {
                root,
                state: windows::Tree::new(capacity)?,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (root, capacity);
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    pub fn root_identity(&self) -> FileIdentity {
        self.root.identity()
    }

    pub fn named_entry(&self, relative: &Path) -> io::Result<(FileIdentity, bool)> {
        self.root.validate_named_identity()?;
        if relative.as_os_str().is_empty() {
            return Ok((self.root.identity(), true));
        }
        let mut dir = (*self.root).clone();
        let mut parts = relative.components().peekable();
        while let Some(std::path::Component::Normal(name)) = parts.next() {
            if parts.peek().is_none() {
                return match dir.retain_immediate_child_nofollow(name)? {
                    super::RetainedChildCapability::RegularFile(file) => {
                        Ok((file.identity(), false))
                    }
                    super::RetainedChildCapability::Directory(directory) => {
                        Ok((directory.identity(), true))
                    }
                    _ => Err(io::ErrorKind::InvalidData.into()),
                };
            }
            dir = dir.retain_directory_child(name)?;
        }
        Err(io::ErrorKind::InvalidInput.into())
    }

    /// If this fails, discard this tree and the index it was updating together.
    pub fn synchronize(
        &mut self,
        index: &mut impl ObservedSourceIndex,
        progress: Option<&dyn Fn(usize, usize)>,
        mut checkpoint: impl FnMut() -> io::Result<()>,
    ) -> io::Result<Vec<UnobservedInput>> {
        self.root.validate_named_identity()?;
        checkpoint()?;
        #[cfg(windows)]
        {
            self.state
                .update(&self.root, index, progress, &mut checkpoint)
        }
        #[cfg(not(windows))]
        {
            let _ = (index, progress);
            Err(io::ErrorKind::Unsupported.into())
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::super::windows_change_guard::{ChangeGuardId, WindowsChangeGuard};
    use super::super::{CheckedReadError, RetainedChildCapability as Child};
    use super::*;
    use crate::paths::GENERATED_DIR_NAME;
    use std::collections::{BTreeMap, BTreeSet};
    use std::ffi::{OsStr, OsString};

    struct Entry {
        identity: FileIdentity,
        guard: Option<ChangeGuardId>,
        children: Option<BTreeSet<OsString>>,
    }

    pub(super) struct Tree {
        observer: WindowsChangeGuard,
        entries: BTreeMap<PathBuf, Entry>,
        pending_reads: BTreeSet<PathBuf>,
    }

    impl Tree {
        pub(super) fn new(capacity: usize) -> io::Result<Self> {
            Ok(Self {
                observer: WindowsChangeGuard::new(capacity)?,
                entries: BTreeMap::new(),
                pending_reads: BTreeSet::new(),
            })
        }

        pub(super) fn update(
            &mut self,
            root: &RetainedDirectoryCapability,
            index: &mut impl ObservedSourceIndex,
            progress: Option<&dyn Fn(usize, usize)>,
            checkpoint: &mut impl FnMut() -> io::Result<()>,
        ) -> io::Result<Vec<UnobservedInput>> {
            if self.entries.is_empty() {
                self.capture(
                    PathBuf::new(),
                    Child::Directory(root.clone()),
                    index,
                    checkpoint,
                )?;
            } else {
                let mut changed = self.interrupted(checkpoint)?;
                changed.extend(
                    self.entries
                        .iter()
                        .filter(|(_, entry)| entry.guard.is_none())
                        .map(|(path, _)| path.clone()),
                );
                if changed.is_empty() {
                    root.validate_named_identity()?;
                    return Ok(Vec::new());
                }
                // Parents first. Refresh membership before following a child name.
                for path in changed {
                    if self.entries.contains_key(&path) {
                        let child = Self::open(root, &path)?;
                        self.capture(path, child, index, checkpoint)?;
                    }
                }
            }
            self.read_pending(root, index, progress, checkpoint)?;
            // Descending into a newly discovered directory can end its parent's
            // read lease. Repair those memberships without reopening clean bodies.
            let dirty = self.interrupted(checkpoint)?;
            if !dirty.is_empty() {
                for path in dirty {
                    if self.entries.contains_key(&path) {
                        let child = Self::open(root, &path)?;
                        self.capture(path, child, index, checkpoint)?;
                    }
                }
                self.read_pending(root, index, progress, checkpoint)?;
            } else {
                root.validate_named_identity()?;
                return Ok(self.unobserved());
            }
            // Every interval to be used must include the same instant, after the
            // final read and before the first transfer of this sweep.
            for path in self.interrupted(checkpoint)? {
                self.uncover(&path, index);
            }
            root.validate_named_identity()?;
            Ok(self.unobserved())
        }

        fn unobserved(&self) -> Vec<UnobservedInput> {
            self.entries
                .iter()
                .filter(|(_, v)| v.guard.is_none())
                .map(|(p, e)| {
                    if e.children.is_some() {
                        UnobservedInput::Directory(p.clone())
                    } else {
                        UnobservedInput::File(p.clone())
                    }
                })
                .collect()
        }

        fn interrupted(
            &mut self,
            checkpoint: &mut impl FnMut() -> io::Result<()>,
        ) -> io::Result<BTreeSet<PathBuf>> {
            let mut changed = BTreeSet::new();
            let mut watched = self
                .entries
                .iter()
                .filter_map(|(path, entry)| entry.guard.map(|id| (id, path)));
            loop {
                checkpoint()?;
                let chunk: Vec<_> = watched.by_ref().take(1024).collect();
                if chunk.is_empty() {
                    return Ok(changed);
                }
                let ids: Vec<_> = chunk.iter().map(|(id, _)| *id).collect();
                let broken = self.observer.checkpoint(&ids);
                for (id, path) in chunk {
                    if broken.contains(&id) {
                        changed.insert(path.clone());
                    }
                }
            }
        }

        fn open(root: &RetainedDirectoryCapability, path: &Path) -> io::Result<Child> {
            let mut parent = root.clone();
            let mut names = path.iter().peekable();
            while let Some(name) = names.next() {
                if names.peek().is_none() {
                    return parent.retain_immediate_child_nofollow(name);
                }
                parent = parent.retain_directory_child(name)?;
            }
            Ok(Child::Directory(parent))
        }

        fn read_pending(
            &mut self,
            root: &RetainedDirectoryCapability,
            index: &mut impl ObservedSourceIndex,
            progress: Option<&dyn Fn(usize, usize)>,
            checkpoint: &mut impl FnMut() -> io::Result<()>,
        ) -> io::Result<()> {
            let paths = std::mem::take(&mut self.pending_reads);
            let total = paths.len();
            if total == 0 {
                return Ok(());
            }
            if let Some(report) = progress {
                report(0, total);
            }
            let interval = total.div_ceil(100);
            for (i, path) in paths.into_iter().enumerate() {
                checkpoint()?;
                let Child::RegularFile(file) = Self::open(root, &path)? else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "source changed type during indexing",
                    ));
                };
                if file.identity() != self.entries[&path].identity {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "source changed identity during indexing",
                    ));
                }
                let bytes = file
                    .read_checked(usize::MAX, &mut *checkpoint)
                    .map_err(|error| match error {
                        CheckedReadError::Io(e) | CheckedReadError::Stopped(e) => e,
                    })?;
                index.replace(&path, &bytes)?;
                let done = i + 1;
                if done == total || done.is_multiple_of(interval) {
                    if let Some(report) = progress {
                        report(done, total);
                    }
                }
            }
            Ok(())
        }

        fn erase(&mut self, path: &Path, index: &mut impl ObservedSourceIndex) {
            self.pending_reads.remove(path);
            if let Some(entry) = self.entries.remove(path) {
                if let Some(id) = entry.guard {
                    self.observer.forget(id);
                }
                if let Some(children) = entry.children {
                    for child in children {
                        self.erase(&path.join(child), index);
                    }
                } else {
                    index.remove(path);
                }
            }
        }

        fn uncover(&mut self, path: &Path, index: &mut impl ObservedSourceIndex) {
            let Some(entry) = self.entries.get_mut(path) else {
                return;
            };
            if let Some(id) = entry.guard.take() {
                self.observer.forget(id);
            }
            if let Some(children) = entry.children.as_mut() {
                for child in std::mem::take(children) {
                    self.erase(&path.join(child), index);
                }
            } else {
                index.remove(path);
            }
        }

        fn capture(
            &mut self,
            path: PathBuf,
            child: Child,
            index: &mut impl ObservedSourceIndex,
            checkpoint: &mut impl FnMut() -> io::Result<()>,
        ) -> io::Result<()> {
            checkpoint()?;
            if path.components().count()
                > unica_source_contract::read::SOURCE_TREE_TRAVERSAL_MAX_DEPTH
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "source tree exceeds the supported depth",
                ));
            }
            match child {
                Child::Directory(directory) => {
                    let identity = directory.identity();
                    let guard = self.observer.track(&directory.retained.directory, identity);
                    let entry = Entry {
                        identity,
                        guard,
                        children: Some(BTreeSet::new()),
                    };
                    let previous = self.entries.insert(path.clone(), entry);
                    let mut old_names = BTreeSet::new();
                    if let Some(old) = previous {
                        if let Some(id) = old.guard {
                            self.observer.forget(id);
                        }
                        if let Some(names) = old.children {
                            old_names = names;
                        } else {
                            index.remove(&path);
                        }
                    }
                    let mut names = BTreeSet::new();
                    if guard.is_some() {
                        let comparator = directory.child_name_comparator()?;
                        for name in
                            directory.read_immediate_names_with_limit(None, &mut *checkpoint)?
                        {
                            checkpoint()?;
                            if comparator.names_equivalent(&name, OsStr::new(GENERATED_DIR_NAME))? {
                                continue;
                            }
                            let relative = path.join(&name);
                            let child = directory.retain_immediate_child_nofollow(&name)?;
                            let (id, directory) = match &child {
                                Child::Directory(dir) => (dir.identity(), true),
                                Child::RegularFile(file) if index.includes(&relative) => {
                                    (file.identity(), false)
                                }
                                Child::RegularFile(_) => continue,
                                _ => {
                                    return Err(io::Error::new(
                                        io::ErrorKind::InvalidData,
                                        "unsupported source entry",
                                    ))
                                }
                            };
                            if !self.entries.get(&relative).is_some_and(|e| {
                                e.identity == id && e.children.is_some() == directory
                            }) {
                                self.capture(relative, child, index, checkpoint)?;
                            }
                            names.insert(name);
                        }
                        directory.validate_named_identity()?;
                    }
                    for missing in old_names.difference(&names) {
                        self.erase(&path.join(missing), index);
                    }
                    self.entries
                        .get_mut(&path)
                        .expect("captured directory")
                        .children = Some(names);
                }
                Child::RegularFile(file) => {
                    self.erase(&path, index);
                    let identity = file.identity();
                    let guard = self.observer.track(&file.file, identity);
                    self.entries.insert(
                        path.clone(),
                        Entry {
                            identity,
                            guard,
                            children: None,
                        },
                    );
                    if guard.is_some() {
                        self.pending_reads.insert(path);
                    }
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "unsupported source entry",
                    ))
                }
            }
            Ok(())
        }
    }
}
