use super::*;
use std::fs;

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[cfg(windows)]
#[test]
fn an_unknown_task_on_a_host_without_archival_keeps_its_refusal_and_budget() {
    use crate::client_v5::V5TaskExchangeError;
    use crate::identity::CoreIdentity;
    use crate::protocol_v5::V5DaemonErrorCode;
    use crate::retained_archive::task_result;
    use std::time::{Duration, Instant};
    use unica_execution_contract::invocation::TaskId;
    let location = Location::new();
    let now = Instant::now();
    let lookup = |until| {
        task_result(
            location.provider.path(),
            crate::retained_archive::RetainedRequest {
                own: &CoreIdentity::abi_v5(),
                instance: uuid::Uuid::new_v4(),
                task: TaskId::new(),
                workspace_hint: "workspace",
                wait_until: until,
                cutoff: until,
            },
        )
    };
    assert!(matches!(
        lookup(now + Duration::from_secs(1)),
        Err(V5TaskExchangeError::Protocol(
            V5DaemonErrorCode::TaskNotFound
        ))
    ));
    assert!(matches!(
        lookup(now),
        Err(V5TaskExchangeError::Transport(_))
    ));
    assert!(!location.vault_parent.exists());
    location.assert_origin_untouched();
}

struct Location {
    _temp: tempfile::TempDir,
    home: PathBuf,
    provider: StateDirectory,
    vault_parent: PathBuf,
}

impl Location {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let state = home.join("provider");
        fs::create_dir(&state).unwrap();
        fs::write(state.join("original"), b"original").unwrap();
        Self {
            _temp: temp,
            provider: StateDirectory::open(&state).unwrap(),
            vault_parent: home.join(".unica/retained-history-v5"),
            home,
        }
    }

    fn open(&self, create: bool) -> io::Result<StateDirectory> {
        open_vault(
            &self.provider,
            &self.vault_parent,
            &[self.provider.path()],
            create,
        )
    }

    fn assert_origin_untouched(&self) {
        assert_eq!(fs::read_dir(self.provider.path()).unwrap().count(), 1);
        assert_eq!(
            fs::read(self.provider.path().join("original")).unwrap(),
            b"original"
        );
    }
}

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[test]
fn retained_vault_missing_read_does_not_create_state() {
    let location = Location::new();
    assert_eq!(
        location.open(false).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert!(!location.home.join(".unica").exists());
    location.assert_origin_untouched();
}

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[test]
fn retained_vault_rejects_both_directions_of_overlap_before_creating_anything() {
    let location = Location::new();
    let future_cache = location.vault_parent.join("not-installed");
    let outer_cache = location.home.join(".unica");
    let nested_vault = location.provider.path().join("history");
    for create in [false, true] {
        for (vault, protected) in [
            (location.vault_parent.as_path(), future_cache.as_path()),
            (&location.vault_parent, &outer_cache),
            (location.provider.path(), location.provider.path()),
            (&nested_vault, location.provider.path()),
            (&location.home, location.provider.path()),
        ] {
            assert_eq!(
                open_vault(&location.provider, vault, &[protected], create)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::PermissionDenied
            );
        }
    }
    assert!(!outer_cache.exists());
    location.assert_origin_untouched();
}

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[cfg(unix)]
#[test]
fn retained_vault_is_private_and_binds_to_the_physical_provider() {
    let location = Location::new();
    let first = location.open(true).unwrap();
    // Simulate a restart just after mkdir and before its parent was synced.
    // Reading never issues a barrier; a publisher must confirm every link.
    for path in [
        &location.home,
        &location.home.join(".unica"),
        &location.vault_parent,
    ] {
        let parent = StateDirectory::open(path).unwrap();
        crate::retained_archive::FAIL_SYNC.with(|fault| fault.set(Some(parent.identity())));
        assert_eq!(location.open(false).unwrap().identity(), first.identity());
        let error = location.open(true).unwrap_err();
        crate::retained_archive::FAIL_SYNC.with(|fault| fault.set(None));
        assert_eq!(error.kind(), io::ErrorKind::Other);
    }
    assert_eq!(location.open(true).unwrap().identity(), first.identity());
    let other_path = location.home.join("second-provider");
    fs::create_dir(&other_path).unwrap();
    let other = StateDirectory::open(&other_path).unwrap();
    assert_eq!(
        open_vault(&other, &location.vault_parent, &[other.path()], false)
            .unwrap_err()
            .kind(),
        io::ErrorKind::NotFound
    );
    let second = open_vault(&other, &location.vault_parent, &[other.path()], true).unwrap();
    assert_ne!(first.identity(), second.identity());
    assert_eq!(location.open(false).unwrap().identity(), first.identity());
    first.verify_owner_only().unwrap();
    second.verify_owner_only().unwrap();
    for directory in [&location.vault_parent, &location.home.join(".unica")] {
        StateDirectory::open(directory)
            .unwrap()
            .verify_owner_only()
            .unwrap();
    }
    assert_eq!(fs::read_dir(first.path()).unwrap().count(), 0);
    location.assert_origin_untouched();
}

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[cfg(unix)]
#[test]
fn retained_vault_refuses_links_and_public_permissions_without_adopting_or_repairing_them() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let location = Location::new();
    let foreign = location.home.join("foreign");
    fs::create_dir(&foreign).unwrap();
    let unica = location.home.join(".unica");
    symlink(&foreign, &unica).unwrap();
    assert!(location.open(false).is_err());
    assert!(location.open(true).is_err());
    assert_eq!(fs::read_dir(&foreign).unwrap().count(), 0);
    fs::remove_file(&unica).unwrap();
    fs::create_dir(&unica).unwrap();
    fs::set_permissions(&unica, fs::Permissions::from_mode(0o775)).unwrap();
    assert_eq!(
        location.open(true).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(fs::read_dir(&unica).unwrap().count(), 0);
    fs::set_permissions(&unica, fs::Permissions::from_mode(0o755)).unwrap();
    symlink(&foreign, &location.vault_parent).unwrap();
    assert!(location.open(true).is_err());
    assert_eq!(fs::read_dir(&foreign).unwrap().count(), 0);
    fs::remove_file(&location.vault_parent).unwrap();
    let archive = location.open(true).unwrap();
    archive.verify_owner_only().unwrap();
    StateDirectory::open(&location.vault_parent)
        .unwrap()
        .verify_owner_only()
        .unwrap();
    assert_eq!(
        fs::metadata(&unica).unwrap().permissions().mode() & 0o777,
        0o755
    );
    location.assert_origin_untouched();
}

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[cfg(unix)]
#[test]
fn retained_vault_detects_overlap_via_an_existing_cache_alias_and_missing_descendants() {
    let location = Location::new();
    let alias = location.home.join("other-name");
    std::os::unix::fs::symlink(&location.home, &alias).unwrap();
    let cache = alias.join(".unica/retained-history-v5/artifacts");
    assert_eq!(
        open_vault(&location.provider, &location.vault_parent, &[&cache], true)
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(!location.home.join(".unica").exists());
    location.assert_origin_untouched();
}
