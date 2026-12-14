//! Only raw snapshot contents are reusable. Ownership, recipe, comparison
//! generation and provider checks still run under the snapshot lock.
use super::*;
use merge::MergeSnapshot;
use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use storage::OwnedSnapshot;
use unica_workspace::state_fs::{FileIdentity, ReadLease, UntilRemoval};

// resource-limit: run.fetch-read-leases
// class: retention
// unit: count
// scope: process
// value: 65536
// resource: Дескрипторы подтверждения снимков, включая незавершённые обходы.
// status: unproven
// origin: #3697
// problem: Удержание всех файлов нескольких снимков без ограничения числа дескрипторов.
// on-reach: Вытеснить старое подтверждение или выполнить полную сверку без сохранения.
// evidence: incomplete_observation_releases_the_tree_and_rechecks_all_files
const MAX_READ_LEASES: usize = 65_536;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static RECENT: Mutex<VecDeque<Verified>> = Mutex::new(VecDeque::new());

struct Verified {
    path: PathBuf,
    receipt: MergeSnapshot,
    owner: FileIdentity,
    proof: UntilRemoval<Proof>,
    _slot: OwnerSlot,
}

// Keep the owner charged until eviction even if its notification has already
// discarded the tree. This also bounds the number of stale cache entries.
struct OwnerSlot;

impl Drop for OwnerSlot {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(super) struct Proof(Vec<ReadLease>);

impl Drop for Proof {
    fn drop(&mut self) {
        let count = self.0.len();
        self.0.clear();
        LIVE.fetch_sub(count, Ordering::Relaxed);
    }
}

fn reserve(live: &AtomicUsize) -> bool {
    live.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
        (n < MAX_READ_LEASES).then_some(n + 1)
    })
    .is_ok()
}

impl Proof {
    fn observe(&mut self, open: impl FnOnce() -> Option<ReadLease>) -> bool {
        if !reserve(&LIVE) {
            // Close outside the mutex. Other workspaces can be scanning too.
            let oldest = RECENT
                .lock()
                .ok()
                .and_then(|mut entries| entries.pop_front());
            drop(oldest);
            if !reserve(&LIVE) {
                return false;
            }
        }
        if let Some(lease) = open() {
            self.0.push(lease);
            true
        } else {
            LIVE.fetch_sub(1, Ordering::Relaxed);
            false
        }
    }

    fn current(&mut self) -> bool {
        !self.0.is_empty() && self.0.iter_mut().all(ReadLease::renew)
    }
}

fn take(path: &Path) -> Option<Verified> {
    let mut entries = RECENT.lock().ok()?;
    let i = entries.iter().position(|entry| entry.path == path)?;
    entries.remove(i)
}

pub(super) fn forget(path: &Path) {
    drop(take(path));
}

/// Keep a live observation outside of this process's cache, as in a different daemon.
#[cfg(test)]
pub(super) fn detach(path: &Path) -> Option<impl Sized> {
    take(path)
}

fn cache(entry: Verified) {
    if let Ok(mut entries) = RECENT.lock() {
        entries.push_back(entry);
    }
}

pub(super) fn remember(owned: &OwnedSnapshot, receipt: &MergeSnapshot, proof: Proof) {
    if owned.directory().identity().stable_bytes() != receipt.stage_identity || !reserve(&LIVE) {
        return;
    }
    let slot = OwnerSlot;
    if let Some(proof) = UntilRemoval::new(owned.owner(), proof) {
        cache(Verified {
            path: owned.directory().path().to_owned(),
            receipt: receipt.clone(),
            owner: owned.owner().identity(),
            proof,
            _slot: slot,
        });
    }
}

pub(super) fn verify(
    owned: &OwnedSnapshot,
    receipt: &MergeSnapshot,
    cancellation: &CancellationToken,
) -> io::Result<bool> {
    let directory = owned.directory();
    if let Some(entry) = take(directory.path()) {
        if entry.receipt == *receipt
            && entry.owner == owned.owner().identity()
            && entry.proof.check(Proof::current)
        {
            directory.validate_named_identity()?;
            checkpoint(cancellation)?;
            cache(entry);
            return Ok(true);
        }
    }
    let (actual, proof) = scan(directory, cancellation)?;
    if actual != receipt.fingerprint {
        return Ok(false);
    }
    if let Some(proof) = proof {
        remember(owned, receipt, proof);
    }
    Ok(true)
}

fn checkpoint(cancellation: &CancellationToken) -> io::Result<()> {
    if cancellation.is_cancelled() {
        return Err(io::Error::other("snapshot verification was cancelled"));
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    pub(super) static SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static RELISTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct Observation {
    proof: Option<Proof>,
    budget: usize,
    retry: bool,
}

impl Observation {
    fn observe(&mut self, open: impl FnOnce() -> Option<ReadLease>) -> Option<usize> {
        let proof = self.proof.as_mut()?;
        if proof.0.len() < self.budget && proof.observe(open) {
            return Some(proof.0.len() - 1);
        }
        // An unsupported first request already uses the ordinary full scan.
        // Never discard evidence of a break when a later request fails.
        self.retry = !proof.0.is_empty();
        self.proof = None;
        None
    }
}

pub(super) fn scan(
    directory: &StateDirectory,
    cancellation: &CancellationToken,
) -> io::Result<(String, Option<Proof>)> {
    scan_with_budget(directory, cancellation, MAX_READ_LEASES)
}

fn scan_with_budget(
    directory: &StateDirectory,
    cancellation: &CancellationToken,
    budget: usize,
) -> io::Result<(String, Option<Proof>)> {
    let mut observation = Observation {
        proof: Some(Proof::default()),
        budget,
        retry: false,
    };
    let mut digest = fingerprint(directory, cancellation, &mut observation)?;
    if observation.retry || observation.proof.as_mut().is_some_and(|p| !p.current()) {
        // A change during collection can also invalidate names already read.
        observation.proof = None;
        digest = fingerprint(directory, cancellation, &mut observation)?;
    }
    Ok((digest, observation.proof))
}

fn fingerprint(
    directory: &StateDirectory,
    cancellation: &CancellationToken,
    observation: &mut Observation,
) -> io::Result<String> {
    #[cfg(test)]
    SCANS.set(SCANS.get() + 1);
    let mut files = Vec::new();
    collect(
        directory,
        Path::new(""),
        cancellation,
        observation,
        &mut files,
    )?;
    // Every edge was checked relative to its retained parent after reading
    // the child. Only the root needs a walk back to the workspace.
    directory.validate_named_identity()?;
    files.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    let mut hash = Sha256::new();
    for (path, digest) in files {
        hash.update(path.as_bytes());
        hash.update([0]);
        hash.update(digest);
    }
    checkpoint(cancellation)?;
    Ok(format!("sha256:{:x}", hash.finalize()))
}

fn collect(
    directory: &StateDirectory,
    prefix: &Path,
    cancellation: &CancellationToken,
    observation: &mut Observation,
    files: &mut Vec<(String, [u8; 32])>,
) -> io::Result<()> {
    checkpoint(cancellation)?;
    let index = observation.observe(|| ReadLease::directory(directory));
    let mut children = BTreeMap::new();
    directory.visit_immediate_names(|name| -> io::Result<()> {
        checkpoint(cancellation)?;
        if name.to_str().is_none() {
            return Err(io::Error::other("snapshot contains a non-Unicode name"));
        }
        let path = prefix.join(&name);
        let identity = match directory.retain_regular_child(&name) {
            Ok(file) => {
                observation.observe(|| ReadLease::file(&file));
                let mut hash = Sha256::new();
                let mut stream = file.open_retained_handle()?;
                io::copy(&mut stream, &mut hash)?;
                file.validate_named_identity_relative()?;
                files.push((path_text(&path), hash.finalize().into()));
                Child::File(file.identity())
            }
            Err(_) => {
                let child = directory.retain_directory_child(&name)?;
                collect(&child, &path, cancellation, observation, files)?;
                if directory.retain_directory_child(&name)?.identity() != child.identity() {
                    return Err(io::Error::other("snapshot directory changed while reading"));
                }
                Child::Directory(child.identity())
            }
        };
        if observation.proof.is_some() && children.insert(name, identity).is_some() {
            return Err(changed());
        }
        Ok(())
    })?;
    if let (Some(index), Some(proof)) = (index, &mut observation.proof) {
        // On NTFS even the first open of a freshly populated subdirectory
        // can invalidate the parent listing. Reacquire before rechecking
        // every name and identity. The children's own leases stay in force.
        if !proof.0[index].renew() {
            drop(proof.0.swap_remove(index));
            LIVE.fetch_sub(1, Ordering::Relaxed);
            if !proof.observe(|| ReadLease::directory(directory)) {
                observation.retry = true;
                observation.proof = None;
            } else {
                recheck_names(directory, children, cancellation)?;
            }
        }
    }
    Ok(())
}

enum Child {
    File(FileIdentity),
    Directory(FileIdentity),
}

fn changed() -> io::Error {
    io::Error::other("snapshot contents changed during verification")
}

fn recheck_names(
    directory: &StateDirectory,
    mut children: BTreeMap<OsString, Child>,
    cancellation: &CancellationToken,
) -> io::Result<()> {
    #[cfg(test)]
    RELISTS.set(RELISTS.get() + 1);
    directory.visit_immediate_names(|name| -> io::Result<()> {
        checkpoint(cancellation)?;
        match children.remove(&name).ok_or_else(changed)? {
            Child::File(id) if directory.retain_regular_child(&name)?.identity() == id => Ok(()),
            Child::Directory(id) if directory.retain_directory_child(&name)?.identity() == id => {
                Ok(())
            }
            _ => Err(changed()),
        }
    })?;
    if !children.is_empty() {
        return Err(changed());
    }
    Ok(())
}

/// rule: INV.RUNTIME.RESOURCE-LIMIT-EVIDENCE
#[test]
fn exhausted_budget_does_not_reserve_another_handle() {
    let live = AtomicUsize::new(MAX_READ_LEASES - 1);
    assert!(reserve(&live));
    assert!(!reserve(&live));
    assert_eq!(live.load(Ordering::Relaxed), MAX_READ_LEASES);
}

/// rule: INV.RUNTIME.RESOURCE-LIMIT-EVIDENCE
#[test]
fn incomplete_observation_releases_the_tree_and_rechecks_all_files() {
    let temp = tempfile::tempdir().unwrap();
    let path = normalize_path_identity(temp.path()).unwrap();
    let raw = path.join("stage");
    std::fs::create_dir_all(raw.join("Ext")).unwrap();
    let file = raw.join("Ext/Module.bsl");
    std::fs::write(&file, "before").unwrap();
    let root = StateDirectory::open(&path).unwrap();
    let stage = root.retain_directory_child(OsStr::new("stage")).unwrap();
    let token = CancellationToken::new();
    let supported = ReadLease::directory(&stage).is_some();
    SCANS.set(0);
    // The budget covers both directories but cannot cover the file.
    let (expected, proof) = scan_with_budget(&stage, &token, 2).unwrap();
    assert!(proof.is_none());
    assert_eq!(SCANS.get(), if supported { 2 } else { 1 });
    std::fs::write(&file, "edited").unwrap();
    let (changed, proof) = scan_with_budget(&stage, &token, 2).unwrap();
    assert!(proof.is_none());
    assert_ne!(expected, changed);
    drop(stage);
    std::fs::rename(&raw, path.join("retired")).unwrap();
}

/// rule: INV.RUNTIME.FETCH-LEAVES-THE-WORKING-COPY
#[test]
fn rechecking_names_refuses_a_replaced_directory_and_missing_or_extra_names() {
    let temp = tempfile::tempdir().unwrap();
    let path = normalize_path_identity(temp.path()).unwrap();
    let root = StateDirectory::open(&path).unwrap();
    let name = OsStr::new("CommonModules");
    let first = root.create_directory_child(name).unwrap();
    let expected = || BTreeMap::from([(name.to_owned(), Child::Directory(first.identity()))]);
    let token = CancellationToken::new();
    recheck_names(&root, expected(), &token).unwrap();
    assert!(recheck_names(&root, BTreeMap::new(), &token).is_err());
    std::fs::rename(first.path(), path.join("displaced")).unwrap();
    let displaced = root
        .retain_directory_child(OsStr::new("displaced"))
        .unwrap();
    let mut both = expected();
    both.insert("displaced".into(), Child::Directory(displaced.identity()));
    assert!(recheck_names(&root, both, &token).is_err());
    let _new = root.create_directory_child(name).unwrap();
    let mut both = expected();
    both.insert("displaced".into(), Child::Directory(displaced.identity()));
    assert!(recheck_names(&root, both, &token).is_err());
}
