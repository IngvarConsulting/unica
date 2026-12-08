use super::*;
use crate::identity::DaemonStateDirectory;
use std::cell::Cell;
use unica_workspace::state_fs::open_or_create_state_directory_nofollow;

struct Fixture {
    _temp: tempfile::TempDir,
    parent: StateDirectory,
    origin: CoreIdentity,
    generation: Uuid,
    source: StateDirectory,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let path = std::fs::canonicalize(temp.path()).unwrap().join("provider");
        open_or_create_state_directory_nofollow(&path).unwrap();
        let parent = StateDirectory::open(&path).unwrap();
        let origin = "1".repeat(64).parse().unwrap();
        let state = DaemonStateDirectory::open(&path, &origin).unwrap();
        for name in STORE_DIRECTORIES {
            state.create_private_subdirectory(name).unwrap();
        }
        let source = StateDirectory::open(state.path()).unwrap();
        std::fs::write(source.path().join("tasks/result"), b"completed once").unwrap();
        Self {
            _temp: temp,
            parent,
            origin,
            generation: Uuid::new_v4(),
            source,
        }
    }

    fn request(&self) -> LegacyFenceRequest<'_> {
        LegacyFenceRequest {
            origin: &self.origin,
            generation: self.generation,
            source_identity: self.source.identity(),
        }
    }
}

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[test]
fn a_refused_admission_or_an_unsupported_host_leaves_the_namespace_intact() {
    let fixture = Fixture::new();
    let called = Cell::new(false);
    let result = seal_or_resume(&fixture.parent, &fixture.request(), |_, _| {
        called.set(true);
        Err(io::Error::other(
            "protected mutation has no confirmed outcome",
        ))
    });
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    assert!(called.get() && matches!(result, Err(FenceError::Admission(_))));
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    assert!(
        !called.get()
            && matches!(result, Err(FenceError::Io(error)) if error.kind() == io::ErrorKind::Unsupported)
    );
    fixture.source.validate_named_identity().unwrap();
    assert_eq!(std::fs::read_dir(fixture.parent.path()).unwrap().count(), 1);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod posix {
    use super::*;
    use crate::state_collection::{collect_stale_daemon_states, STALE_DAEMON_STATE_IDLE};
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    fn inspect(
        request: &LegacyFenceRequest<'_>,
        source: &SourceDirectory,
    ) -> io::Result<ArtifactSha256> {
        use sha2::{Digest, Sha256};
        assert_eq!(source.identity(), request.source_identity);
        let bytes = source.read_relative_regular_bounded(Path::new("tasks/result"), 64)?;
        assert_eq!(bytes, b"completed once");
        Ok(ArtifactSha256::from_sha256(Sha256::digest(bytes).into()))
    }

    /// rule: INV.PKG.RETAINED-HISTORY-READER
    #[test]
    fn an_existing_store_or_spawn_owner_refuses_before_closure_inspection() {
        let fixture = Fixture::new();
        for name in std::iter::once("").chain(STORE_DIRECTORIES) {
            let owned = StateDirectory::open(&fixture.source.path().join(name)).unwrap();
            let owner = owned.open_retained_handle().unwrap();
            owner.try_lock_exclusive().unwrap();
            let result = seal_or_resume(
                &fixture.parent,
                &fixture.request(),
                |_, _| -> io::Result<ArtifactSha256> {
                    panic!("admitted despite the owner of {name}")
                },
            );
            assert!(matches!(result, Err(FenceError::Busy)));
        }
        // A startup recovery can release the stable authority while its
        // timed-out receipt actor still owns the actual v5 store.
        let receipts = fixture
            .source
            .retain_directory_child(OsStr::new("receipts"))
            .unwrap();
        let old_store =
            unica_execution::receipt_store::ReceiptLedgerStore::open_retained_directory(receipts)
                .unwrap();
        old_store.generation().unwrap();
        assert!(matches!(
            seal_or_resume(&fixture.parent, &fixture.request(), inspect),
            Err(FenceError::Busy)
        ));
        fixture.source.validate_named_identity().unwrap();
        assert_eq!(std::fs::read_dir(fixture.parent.path()).unwrap().count(), 1);
        drop(old_store);
        seal_or_resume(&fixture.parent, &fixture.request(), inspect).unwrap();
    }

    /// rule: INV.PKG.RETAINED-HISTORY-READER
    #[test]
    fn a_durable_refusal_survives_old_collection_and_resumes_only_the_same_history() {
        let fixture = Fixture::new();
        let request = fixture.request();
        let preopened = DaemonStateDirectory::open(fixture.parent.path(), &fixture.origin).unwrap();
        let waiting_fd = state_fs::open_state_directory_child(
            &fixture.parent.open_retained_handle().unwrap(),
            OsStr::new(&request.live_name()),
        )
        .unwrap();
        let sealed = seal_or_resume(&fixture.parent, &request, |binding, source| {
            // Same lock targets and distinct opens as real legacy contenders.
            for name in std::iter::once("").chain(STORE_DIRECTORIES) {
                let child = StateDirectory::open(&source.path().join(name))?;
                let lock = child.open_retained_handle()?;
                assert!(state_fs::is_file_lock_contended(
                    &lock.try_lock_exclusive().unwrap_err()
                ));
            }
            inspect(binding, source)
        })
        .unwrap();
        let digest = sealed.closure_digest.clone();
        assert_eq!(sealed.source.identity(), fixture.source.identity());
        assert_eq!(inspect(&request, &sealed.source()).unwrap(), digest);
        drop(sealed);
        // A waiter can acquire the displaced inode after release. Its actual
        // legacy endpoint read still rejects the name before it can start a daemon.
        waiting_fd.try_lock_exclusive().unwrap();
        assert!(preopened.read_v5_endpoint_record().is_err());
        drop(waiting_fd);
        assert!(DaemonStateDirectory::open(fixture.parent.path(), &fixture.origin).is_err());
        let other = "2".repeat(64).parse().unwrap();
        let disposable: CoreIdentity = "3".repeat(64).parse().unwrap();
        DaemonStateDirectory::open(fixture.parent.path(), &disposable).unwrap();
        let removed = collect_stale_daemon_states(
            fixture.parent.path(),
            &other,
            STALE_DAEMON_STATE_IDLE,
            SystemTime::now() + STALE_DAEMON_STATE_IDLE + Duration::from_secs(1),
            |_| Ok(false),
        )
        .unwrap();
        assert_eq!(removed, vec![format!("daemon-p5-{disposable}")]);
        let different = seal_or_resume(&fixture.parent, &request, |_, _| {
            Ok::<_, io::Error>(ArtifactSha256::from_sha256([0; 32]))
        });
        assert!(matches!(different, Err(FenceError::IdentityMismatch)));
        let resumed = seal_or_resume(&fixture.parent, &request, inspect).unwrap();
        assert_eq!(resumed.closure_digest, digest);
        assert_eq!(resumed.source.identity(), fixture.source.identity());
        assert!(fixture.source.path().is_file());
    }

    /// rule: INV.PKG.RETAINED-HISTORY-READER
    #[test]
    fn a_restart_with_a_prepared_marker_rechecks_the_origin_before_exchange() {
        let fixture = Fixture::new();
        let request = fixture.request();
        let digest = inspect(&request, &fixture.source.as_source()).unwrap();
        let bytes = request.marker_bytes(&fixture.parent, &digest);
        let stage_name = request.displaced_name();
        let stage =
            prepare_marker::<io::Error>(&fixture.parent, OsStr::new(&stage_name), &bytes).unwrap();
        let stage_id = stage.identity();
        drop(stage);
        fixture.source.validate_named_identity().unwrap();
        let result = seal_or_resume(&fixture.parent, &request, |_, _| {
            Ok::<_, io::Error>(ArtifactSha256::from_sha256([0xff; 32]))
        });
        assert!(matches!(result, Err(FenceError::IdentityMismatch)));
        fixture.source.validate_named_identity().unwrap();
        assert_eq!(
            fixture
                .parent
                .retain_regular_child(OsStr::new(&stage_name))
                .unwrap()
                .identity(),
            stage_id
        );
        let sealed = seal_or_resume(&fixture.parent, &request, inspect).unwrap();
        assert_eq!(sealed.source.identity(), request.source_identity);
        assert_eq!(
            fixture
                .parent
                .retain_regular_child(OsStr::new(&request.live_name()))
                .unwrap()
                .identity(),
            stage_id
        );
    }

    /// rule: INV.PKG.RETAINED-HISTORY-READER
    #[test]
    fn a_restart_immediately_after_the_exchange_keeps_the_old_name_closed() {
        let fixture = Fixture::new();
        let request = fixture.request();
        let digest = inspect(&request, &fixture.source.as_source()).unwrap();
        let prepared = request.displaced_name();
        let live = request.live_name();
        {
            let locks = LegacyLocks::acquire::<io::Error>(
                &fixture.parent,
                OsStr::new(&live),
                &fixture.source,
            )
            .unwrap();
            let marker = prepare_marker::<io::Error>(
                &fixture.parent,
                OsStr::new(&prepared),
                &request.marker_bytes(&fixture.parent, &digest),
            )
            .unwrap();
            state_fs::exchange_state_directory_and_file(
                &fixture.parent,
                OsStr::new(&live),
                request.source_identity,
                OsStr::new(&prepared),
                marker.identity(),
            )
            .unwrap();
            // End this invocation at the interval before the parent sync or any
            // receipt was returned. Recovery reopens the names from fresh handles.
            drop(locks);
        }
        let reopened_parent = StateDirectory::open(fixture.parent.path()).unwrap();
        let resumed = seal_or_resume(&reopened_parent, &request, inspect).unwrap();
        assert_eq!(resumed.closure_digest(), &digest);
        assert_eq!(resumed.origin(), &fixture.origin);
        assert_eq!(resumed.generation(), request.generation);
        assert_eq!(
            resumed.source().path(),
            fixture.parent.path().join(prepared)
        );
        assert!(DaemonStateDirectory::open(reopened_parent.path(), &fixture.origin).is_err());
    }

    /// rule: INV.PKG.RETAINED-HISTORY-READER
    #[test]
    fn a_failed_parent_sync_withholds_the_source_on_first_exchange_and_on_resume() {
        let fixture = Fixture::new();
        let request = fixture.request();
        let live = request.live_name();
        let displaced = request.displaced_name();
        let mut first_marker = None;
        for _ in 0..2 {
            state_fs::test_support::fail_next_directory_exchange_sync();
            let result = seal_or_resume(&fixture.parent, &request, inspect);
            assert!(
                matches!(result, Err(FenceError::Io(error)) if error.kind() == io::ErrorKind::Other)
            );
            let refusal = fixture
                .parent
                .retain_regular_child(OsStr::new(&live))
                .unwrap();
            assert_eq!(
                *first_marker.get_or_insert(refusal.identity()),
                refusal.identity()
            );
            assert_eq!(
                fixture
                    .parent
                    .retain_directory_child(OsStr::new(&displaced))
                    .unwrap()
                    .identity(),
                request.source_identity
            );
        }
        let sealed = seal_or_resume(&fixture.parent, &request, inspect).unwrap();
        let digest = sealed.closure_digest().clone();
        drop(sealed);
        // Cold verification also works once the publisher has removed its
        // displaced copy after durably committing the separate vault.
        std::fs::rename(
            fixture.parent.path().join(displaced),
            fixture._temp.path().join("copied"),
        )
        .unwrap();
        assert_eq!(
            Some(verify_committed_marker(&fixture.parent, &request, &digest).unwrap()),
            first_marker
        );
        assert!(verify_committed_marker(
            &fixture.parent,
            &request,
            &ArtifactSha256::from_sha256([0; 32])
        )
        .is_err());
    }

    /// rule: INV.PKG.RETAINED-HISTORY-READER
    #[test]
    fn an_interrupted_private_marker_write_recovers_without_accumulating_stages() {
        let fixture = Fixture::new();
        let request = fixture.request();
        let stage_name = format!(".stage{}", request.displaced_name());
        let directory = fixture.parent.open_retained_handle().unwrap();
        let mut stage =
            state_fs::create_state_file_child(&directory, OsStr::new(&stage_name)).unwrap();
        stage.write_all(b"unrecognized content").unwrap();
        assert!(seal_or_resume(&fixture.parent, &request, inspect).is_err());
        assert_eq!(
            std::fs::read(fixture.parent.path().join(&stage_name)).unwrap(),
            b"unrecognized content"
        );
        stage.set_len(0).unwrap();
        use std::io::{Seek, SeekFrom};
        stage.seek(SeekFrom::Start(0)).unwrap();
        stage.write_all(b"Unica sealed").unwrap();
        drop(stage);
        seal_or_resume(&fixture.parent, &request, inspect).unwrap();
        assert!(!fixture.parent.path().join(stage_name).exists());
        assert_eq!(std::fs::read_dir(fixture.parent.path()).unwrap().count(), 2);
    }
}
