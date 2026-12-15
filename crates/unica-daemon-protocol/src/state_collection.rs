//! Removal of the state directories that other builds' daemons left behind.
//!
//! Each build keys its own daemon directory (`daemon-p5-<identity>`), so the
//! shared state root keeps one directory per build ever started. A directory
//! is removed only when idle, unowned, and known to have no retained history.

mod vacancy;

use self::vacancy::{vacant_inventory, CapacitySnapshotCheck, Location};
use super::identity::{CoreIdentity, DaemonStateDirectory};
use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::str::FromStr;
use std::time::{Duration, SystemTime};
use unica_execution::receipt_runtime::authority::ReceiptAuthorityLock;
use unica_workspace::state_fs::{
    open_state_directory_nofollow, rename_released_state_directory_if, rename_state_no_replace,
    state_file_identity, state_ownership_locks_pin_their_directory, StateDirectory,
};

/// How long a directory must stay untouched before it is a candidate.
// resource-limit: daemon.stale-state-idle
// class: retention
// unit: ms
// scope: daemon
// value: 604800000
// literal: pub const STALE_DAEMON_STATE_IDLE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
// count: 1
// expr: Duration::from_secs(7 * 24 * 60 * 60)
// resource: Срок простоя, после которого демон проверяет каталог чужой сборки для уборки. Тот же срок действует для файлов продолжения корневой проверки.
// status: unproven
// origin: неизвестно
// problem: неизвестно
// on-reach: тихо: удаляется только проверенный свободный каталог; устаревший файл продолжения удаляется, и следующая корневая проверка проекта идёт с начала
pub const STALE_DAEMON_STATE_IDLE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

const STATE_PREFIX: &str = "daemon-p5-";
const TRASH_PREFIX: &str = ".trash-daemon-";

/// Remove the idle, unowned state directories of other builds and the trash
/// an interrupted collection left. Returns the names removed.
///
/// Only protocol-v5 directories are candidates: the locks of a retired
/// protocol are not this code's, so it cannot prove their daemon is gone.
pub fn collect_stale_daemon_states(
    state_root: &Path,
    own: &CoreIdentity,
    idle: Duration,
    now: SystemTime,
    capacity: CapacitySnapshotCheck,
) -> Result<Vec<String>, String> {
    let names = std::fs::read_dir(state_root)
        .map_err(|error| format!("list daemon provider state root: {error}"))?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect::<Vec<_>>();
    let mut removed = Vec::new();
    for name in names {
        if is_collector_trash(&name) {
            if collect_trash(state_root, &name, capacity) {
                removed.push(name);
            }
            continue;
        }
        let Some(identity) = foreign_identity(&name, own) else {
            continue;
        };
        // Measured before locking: taking the locks may itself create entries.
        if !is_idle(&state_root.join(&name), idle, now) {
            continue;
        }
        let trash = match retire(state_root, &identity, &name, capacity) {
            Ok(Some(trash)) => trash,
            Ok(None) => continue,
            Err(_) => {
                eprintln!("unica daemon GC: preserved a state whose ownership or contents could not be verified");
                continue;
            }
        };
        if collect_trash(state_root, &trash, capacity) {
            removed.push(name);
        }
    }
    Ok(removed)
}

fn is_collector_trash(name: &str) -> bool {
    name.strip_prefix(TRASH_PREFIX).is_some_and(|suffix| {
        uuid::Uuid::parse_str(suffix).is_ok_and(|id| {
            id.get_variant() == uuid::Variant::RFC4122
                && id.get_version_num() == 4
                && id.to_string() == suffix
        })
    })
}

fn collect_trash(root: &Path, name: &str, capacity: CapacitySnapshotCheck) -> bool {
    match remove_vacant_trash(root, name, capacity) {
        Ok(removed) => removed,
        Err(error) => {
            // Another collector may have inspected the same entry first.
            if error.kind() != io::ErrorKind::NotFound {
                eprintln!(
                    "unica daemon GC: preserved unverified trash ({})",
                    error.kind()
                );
            }
            false
        }
    }
}

/// The root is opened only for the removal: on Windows a listing handle on
/// the destination parent can refuse the preceding rename.
fn remove_vacant_trash(
    state_root: &Path,
    name: &str,
    capacity: CapacitySnapshotCheck,
) -> io::Result<bool> {
    // Previous collectors moved *populated* directories under this prefix.
    // A trash name alone is not evidence that the interrupted move was safe.
    let root = StateDirectory::open(state_root)?;
    let child = root.retain_directory_child(OsStr::new(name))?;
    let Some(inventory) =
        vacant_inventory(&child.open_retained_handle()?, capacity, Location::Trash)?
    else {
        return Ok(false);
    };
    root.remove_inspected_child(OsStr::new(name), &child, inventory)?;
    Ok(true)
}

fn foreign_identity(name: &str, own: &CoreIdentity) -> Option<CoreIdentity> {
    let identity = CoreIdentity::from_str(name.strip_prefix(STATE_PREFIX)?).ok()?;
    (&identity != own).then_some(identity)
}

/// A real directory, not a link, whose newest own or direct-child change is
/// older than `idle`.
fn is_idle(path: &Path, idle: Duration, now: SystemTime) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return false;
    }
    let Ok(mut newest) = metadata.modified() else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(path) else {
        return false;
    };
    for entry in entries {
        let Some(modified) = entry
            .ok()
            .and_then(|entry| std::fs::symlink_metadata(entry.path()).ok())
            .and_then(|metadata| metadata.modified().ok())
        else {
            return false;
        };
        newest = newest.max(modified);
    }
    now.duration_since(newest).is_ok_and(|age| age >= idle)
}

/// Move a provably unowned directory out of its name into trash. `None` when
/// a daemon of that build is alive or starting, or the move was refused.
fn retire(
    state_root: &Path,
    identity: &CoreIdentity,
    name: &str,
    capacity: CapacitySnapshotCheck,
) -> Result<Option<String>, String> {
    let Some(state) = DaemonStateDirectory::open_existing(state_root, identity)? else {
        return Ok(None);
    };
    // The order matches a starting frontend: spawn lock first, then the
    // authority a live daemon holds for its whole lifetime.
    let Some(spawn) = state.try_spawn_lock()? else {
        return Ok(None);
    };
    let Some(authority) = ReceiptAuthorityLock::try_acquire(&state)? else {
        return Ok(None);
    };
    let trash = format!("{TRASH_PREFIX}{}", uuid::Uuid::new_v4());
    let directory = state.directory_handle();
    if !state_ownership_locks_pin_their_directory() {
        if vacant_inventory(directory, capacity, Location::Namespace)
            .map_err(|e| e.to_string())?
            .is_none()
        {
            return Ok(None);
        }
        // Both locks move with the directory, so the proof remains current until the rename.
        let moved = rename_state_no_replace(&state_root.join(name), &state_root.join(&trash));
        drop((authority, spawn, state));
        return Ok(moved.ok().map(|()| trash));
    }

    // Here the locks themselves prevent renaming. After releasing them, reclaim
    // the same physical directory exclusively and inspect it under that claim:
    // a writer may have started and finished in the interval.
    let expected = state_file_identity(directory).map_err(|e| e.to_string())?;
    let parent = open_state_directory_nofollow(state_root).map_err(|e| e.to_string())?;
    drop((authority, spawn, state));
    let moved = rename_released_state_directory_if(
        &parent,
        OsStr::new(name),
        expected,
        OsStr::new(&trash),
        |dir| {
            vacant_inventory(dir, capacity, Location::Namespace)
                .map(|inventory| inventory.is_some())
        },
    )
    .map_err(|e| e.to_string())?;
    Ok(moved.then_some(trash))
}

#[cfg(test)]
mod tests {
    use super::*;
    use unica_workspace::state_fs::{
        create_state_directory_child, create_state_file_child, StateHandle,
    };
    use unica_workspace::test_support::{
        create_directory_link_fixture_for_test, FileLinkFixtureOutcome,
    };

    fn identity(digit: char) -> CoreIdentity {
        CoreIdentity::from_str(&digit.to_string().repeat(64)).unwrap()
    }

    fn state_name(identity: &CoreIdentity) -> String {
        format!("{STATE_PREFIX}{}", identity.as_str())
    }

    fn root() -> (tempfile::TempDir, std::path::PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let path = std::fs::canonicalize(directory.path()).unwrap();
        (directory, path)
    }

    fn no_capacity_snapshot(_: &StateHandle) -> io::Result<bool> {
        Ok(false)
    }

    fn collect(root: &Path, own: &CoreIdentity, idle: Duration) -> Vec<String> {
        let mut removed =
            collect_stale_daemon_states(root, own, idle, SystemTime::now(), no_capacity_snapshot)
                .unwrap();
        removed.sort();
        removed
    }

    /// Удаляется только простаивающий каталог чужой сборки, у которого ни одна
    /// из двух блокировок не занята: живой демон держит полномочие квитанций,
    /// запускающий его frontend — блокировку запуска.
    /// rule: INV.RUNTIME.DAEMON-STATE-COLLECTION
    #[test]
    fn only_an_idle_unowned_state_of_another_build_is_removed() {
        let (_guard, root) = root();
        let own = identity('0');
        let dead = identity('a');
        let alive = identity('b');
        let starting = identity('c');
        for state in [&own, &dead, &alive, &starting] {
            DaemonStateDirectory::open(&root, state).unwrap();
        }
        let alive_state = DaemonStateDirectory::open(&root, &alive).unwrap();
        let _authority =
            ReceiptAuthorityLock::acquire(&alive_state, Duration::from_millis(50)).unwrap();
        let starting_state = DaemonStateDirectory::open(&root, &starting).unwrap();
        let _spawn = starting_state
            .acquire_spawn_lock(Duration::from_millis(50))
            .unwrap();
        let retired_protocol = root.join(format!("daemon-p3-{}", "d".repeat(64)));
        std::fs::create_dir(&retired_protocol).unwrap();
        let unrelated = root.join("provider-index");
        std::fs::create_dir(&unrelated).unwrap();
        let trash_name = format!("{TRASH_PREFIX}{}", uuid::Uuid::new_v4());
        let interrupted = root.join(&trash_name);
        let foreign_trash = root.join(format!("{TRASH_PREFIX}not-an-issued-name"));
        std::fs::create_dir(&foreign_trash).unwrap();
        let wrong_variant = format!("{TRASH_PREFIX}aaaaaaaa-aaaa-4aaa-0aaa-aaaaaaaaaaaa");
        {
            let root_handle = open_state_directory_nofollow(&root).unwrap();
            create_state_directory_child(&root_handle, OsStr::new(&wrong_variant)).unwrap();
            let trash =
                create_state_directory_child(&root_handle, interrupted.file_name().unwrap())
                    .unwrap();
            create_state_directory_child(&trash, OsStr::new("receipts")).unwrap();
        }
        // Recent activity keeps even an unowned directory.
        assert_eq!(
            collect(&root, &own, Duration::from_secs(3600)),
            vec![trash_name]
        );
        assert!(root.join(state_name(&dead)).is_dir());

        assert_eq!(
            collect(&root, &own, Duration::ZERO),
            vec![state_name(&dead)]
        );
        for kept in [&own, &alive, &starting] {
            assert!(root.join(state_name(kept)).is_dir(), "{}", state_name(kept));
        }
        assert!(retired_protocol.is_dir() && unrelated.is_dir());
        assert!(!interrupted.exists());
        assert!(foreign_trash.is_dir());
        assert!(root.join(wrong_variant).is_dir());
        let leftovers = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| is_collector_trash(name))
            .collect::<Vec<_>>();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    /// rule: INV.RUNTIME.DAEMON-STATE-COLLECTION
    #[test]
    fn history_and_legacy_trash_survive_an_idle_unowned_neighbor() {
        let (_guard, root) = root();
        let own = identity('0');
        let empty = identity('a');
        DaemonStateDirectory::open(&root, &empty).unwrap();
        let records = [
            ('b', "tasks/task.json"),
            ('c', "receipts/active/receipt-batch.json"),
            ('d', "task-lifecycle-links/task-lifecycle-links-v1.json"),
            ('e', "unknown-schema/record"),
            ('f', "receipts/generation"),
        ];
        fn seed(root: &StateHandle, record: &str, bytes: &[u8]) {
            use std::io::Write;
            let path = Path::new(record);
            let mut directory = root.try_clone().unwrap();
            for part in path.parent().unwrap().iter() {
                directory = create_state_directory_child(&directory, part).unwrap();
            }
            create_state_file_child(&directory, path.file_name().unwrap())
                .unwrap()
                .write_all(bytes)
                .unwrap();
        }
        for (digit, record) in records {
            let state = DaemonStateDirectory::open(&root, &identity(digit)).unwrap();
            seed(state.directory_handle(), record, b"retained bytes");
        }
        let legacy_name = format!("{TRASH_PREFIX}{}", uuid::Uuid::new_v4());
        let old_receipt = root.join(&legacy_name).join("receipts/active/receipt.json");
        {
            let root_handle = open_state_directory_nofollow(&root).unwrap();
            let legacy =
                create_state_directory_child(&root_handle, OsStr::new(&legacy_name)).unwrap();
            seed(&legacy, "receipts/active/receipt.json", b"legacy receipt");
        }
        let now = SystemTime::now() + Duration::from_secs(8 * 24 * 60 * 60);
        let removed = collect_stale_daemon_states(
            &root,
            &own,
            STALE_DAEMON_STATE_IDLE,
            now,
            no_capacity_snapshot,
        )
        .unwrap();
        assert_eq!(removed, vec![state_name(&empty)]);
        assert_eq!(std::fs::read(&old_receipt).unwrap(), b"legacy receipt");
        for (digit, record) in records {
            assert_eq!(
                std::fs::read(root.join(state_name(&identity(digit))).join(record)).unwrap(),
                b"retained bytes"
            );
        }
    }

    /// rule: INV.RUNTIME.DAEMON-STATE-COLLECTION
    #[test]
    fn interrupted_removal_resumes_only_for_the_observed_unused_object_in_trash() {
        use std::io::Write;
        let (_guard, root) = root();
        for case in [
            "original",
            "used",
            "successor",
            "duplicate",
            "legacy",
            "live-name",
        ] {
            let name = if case == "live-name" {
                state_name(&identity('b'))
            } else {
                format!("{TRASH_PREFIX}{}", uuid::Uuid::new_v4())
            };
            let root_handle = open_state_directory_nofollow(&root).unwrap();
            let trash = create_state_directory_child(&root_handle, OsStr::new(&name)).unwrap();
            let receipts = create_state_directory_child(&trash, OsStr::new("receipts")).unwrap();
            let mut generation =
                create_state_file_child(&receipts, OsStr::new("generation")).unwrap();
            let bytes = if case == "used" { b"1\n" } else { b"0\n" };
            generation.write_all(bytes).unwrap();
            let id = state_file_identity(&generation).unwrap();
            let nonce = uuid::Uuid::new_v4();
            let stage = if case == "legacy" {
                format!(".cleanup-{}", nonce.simple())
            } else {
                format!(
                    ".unica-gc-{}-{nonce}-generation",
                    uuid::Uuid::from_bytes(id.stable_bytes()).simple()
                )
            };
            drop(generation);
            let directory = root.join(&name).join("receipts");
            std::fs::rename(directory.join("generation"), directory.join(&stage)).unwrap();
            if case == "successor" {
                std::fs::rename(directory.join(&stage), root.join("kept-generation")).unwrap();
                create_state_file_child(&receipts, OsStr::new(&stage))
                    .unwrap()
                    .write_all(bytes)
                    .unwrap();
            } else if case == "duplicate" {
                create_state_file_child(&receipts, OsStr::new("generation"))
                    .unwrap()
                    .write_all(bytes)
                    .unwrap();
            }
            drop((receipts, trash, root_handle));
            let removed = collect(&root, &identity('0'), Duration::ZERO);
            if case == "original" {
                assert_eq!(removed, [name], "{case}");
            } else {
                assert!(removed.is_empty(), "{case}: {removed:?}");
                assert_eq!(
                    std::fs::read(directory.join(&stage)).unwrap(),
                    bytes,
                    "{case}"
                );
            }
        }
    }

    /// rule: INV.RUNTIME.DAEMON-STATE-COLLECTION
    #[test]
    fn detached_receipt_ledger_owner_keeps_an_unused_state_until_its_release() {
        use unica_execution::receipt_store::ReceiptLedgerStore;

        let (_guard, root) = root();
        let foreign = identity('e');
        let state = DaemonStateDirectory::open(&root, &foreign).unwrap();
        let receipts = state
            .create_private_retained_subdirectory("receipts")
            .unwrap();
        let owner = ReceiptLedgerStore::open_retained_directory(receipts).unwrap();
        drop(state);

        // The timed-out startup no longer owns the spawn/authority locks.
        // Its worker can still own the physical store with zero receipts.
        assert!(collect(&root, &identity('0'), Duration::ZERO).is_empty());
        assert!(root.join(state_name(&foreign)).join("receipts").is_dir());
        drop(owner);
        assert_eq!(
            collect(&root, &identity('0'), Duration::ZERO),
            [state_name(&foreign)]
        );
    }

    /// rule: INV.RUNTIME.DAEMON-STATE-COLLECTION
    #[test]
    fn unreadable_or_used_store_metadata_preserves_only_the_affected_state() {
        use std::io::Write;
        let (_guard, root) = root();
        for (digit, generation) in [('a', b"0\n"), ('b', b"1\n")] {
            let state = DaemonStateDirectory::open(&root, &identity(digit)).unwrap();
            let receipts =
                create_state_directory_child(state.directory_handle(), OsStr::new("receipts"))
                    .unwrap();
            create_state_file_child(&receipts, OsStr::new("generation"))
                .unwrap()
                .write_all(generation)
                .unwrap();
        }
        let blocked = DaemonStateDirectory::open(&root, &identity('c')).unwrap();
        let capacity = create_state_directory_child(
            blocked.directory_handle(),
            OsStr::new("capacity-observation"),
        )
        .unwrap();
        let input = OsStr::new("snapshot-v1.json");
        create_state_file_child(&capacity, input)
            .unwrap()
            .write_all(b"unknown schema")
            .unwrap();
        let file_path = blocked.path().join("capacity-observation/snapshot-v1.json");
        drop((capacity, blocked));
        let removed = collect_stale_daemon_states(
            &root,
            &identity('0'),
            Duration::ZERO,
            SystemTime::now(),
            |_| {
                Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unsupported capacity schema",
                ))
            },
        )
        .unwrap();
        assert_eq!(removed, [state_name(&identity('a'))]);
        assert_eq!(
            std::fs::read(
                root.join(state_name(&identity('b')))
                    .join("receipts/generation")
            )
            .unwrap(),
            b"1\n"
        );
        assert_eq!(std::fs::read(file_path).unwrap(), b"unknown schema");
    }

    /// Ссылка с именем каталога состояния — не каталог: уборка её не открывает
    /// и не удаляет то, на что она указывает.
    /// rule: INV.RUNTIME.DAEMON-STATE-COLLECTION
    #[test]
    fn a_link_named_like_a_state_is_neither_followed_nor_removed() {
        let (_guard, root) = root();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("keep"), b"data").unwrap();
        let link = root.join(state_name(&identity('e')));
        // Only an explicit privilege refusal skips; any other link error fails.
        if create_directory_link_fixture_for_test(outside.path(), &link).unwrap()
            != FileLinkFixtureOutcome::Created
        {
            unica_process::test_support::skip_without_host_capability(
                unica_process::test_support::HostCapability::Symlink,
                "creating a directory link needs the symlink privilege",
            );
            return;
        }

        assert!(collect(&root, &identity('0'), Duration::ZERO).is_empty());
        assert!(outside.path().join("keep").is_file());
        assert!(std::fs::symlink_metadata(&link).is_ok());
    }

    /// Каталог, исчезнувший между листингом и открытием, не воссоздаётся.
    /// rule: INV.RUNTIME.DAEMON-STATE-COLLECTION
    #[test]
    fn inspecting_a_vanished_state_does_not_recreate_it() {
        let (_guard, root) = root();
        assert!(DaemonStateDirectory::open_existing(&root, &identity('f'))
            .unwrap()
            .is_none());
        assert!(!root.join(state_name(&identity('f'))).exists());
    }
}
