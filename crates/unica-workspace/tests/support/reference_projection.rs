use super::test_support::{staged, staged_with_authority};
use super::*;
use crate::platform::filesystem::file_identity;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::time::Duration;

#[derive(Debug)]
struct Query {
    root: PathBuf,
    root_id: FileIdentity,
    target_hits: BTreeSet<PathBuf>,
    original_ids: BTreeMap<PathBuf, FileIdentity>,
}

fn entry_identity(path: &Path, kind: ReferenceProjectionKind) -> FileIdentity {
    match kind {
        ReferenceProjectionKind::File => file_identity(&fs::File::open(path).unwrap()).unwrap(),
        ReferenceProjectionKind::Directory => {
            RetainedDirectoryCapability::open(path).unwrap().identity()
        }
    }
}

impl Query {
    fn capture(
        root: &Path,
        target_hits: &[&str],
        originals: &[(&str, ReferenceProjectionKind)],
    ) -> Arc<Self> {
        let root = fs::canonicalize(root).unwrap();
        Arc::new(Self {
            root_id: entry_identity(&root, ReferenceProjectionKind::Directory),
            target_hits: target_hits.iter().map(PathBuf::from).collect(),
            original_ids: originals
                .iter()
                .map(|(path, kind)| (PathBuf::from(path), entry_identity(&root.join(path), *kind)))
                .collect(),
            root,
        })
    }
}

impl ReferenceProjection for Query {
    fn root_identity(&self) -> FileIdentity {
        self.root_id
    }

    fn fingerprint(&self) -> [u8; 32] {
        let mut hash = sha2::Sha256::new();
        for target in &self.target_hits {
            hash.update(target.as_os_str().as_encoded_bytes());
        }
        hash.finalize().into()
    }

    fn validate(
        &self,
        phase: ReferenceProjectionPhase<'_>,
        _: unica_work_control::provider_deadline::ProviderDeadline,
        _: &unica_work_control::cancellation::CancellationToken,
        checkpoint: &mut dyn FnMut() -> Result<(), ApplyStagingError>,
    ) -> Result<(), ApplyStagingError> {
        let mut expected = self.target_hits.clone();
        let mut journal = BTreeSet::new();
        if let ReferenceProjectionPhase::AfterPublication {
            changes,
            recoveries,
        } = phase
        {
            for recovery in recoveries {
                assert_eq!(
                    self.original_ids[&recovery.original_path],
                    recovery.identity
                );
                assert_eq!(
                    entry_identity(&self.root.join(&recovery.path), recovery.kind),
                    recovery.identity
                );
                assert!(journal.insert(recovery.path.clone()));
            }
            for change in changes {
                assert_eq!(change.before, self.original_ids.get(&change.path).copied());
                let path = self.root.join(&change.path);
                if let Some(id) = change.after {
                    assert_eq!(entry_identity(&path, change.kind), id);
                } else {
                    assert!(!path.exists());
                }
                if change.before.is_some() {
                    assert!(recoveries
                        .iter()
                        .any(|recovery| recovery.original_path == change.path));
                    expected.retain(|target| !target.starts_with(&change.path));
                }
            }
            if self.original_ids.contains_key(Path::new("Catalogs/A")) {
                let reported = changes
                    .iter()
                    .map(|change| change.path.clone())
                    .collect::<BTreeSet<_>>();
                let intended = [
                    "Catalogs/A",
                    "Catalogs/A.xml",
                    "Owner.bsl",
                    "New",
                    "New/File.bsl",
                ]
                .into_iter()
                .map(PathBuf::from)
                .collect::<BTreeSet<_>>();
                assert_eq!(reported, intended);
            }
        }
        let mut hits = BTreeSet::new();
        let mut directories = vec![PathBuf::new()];
        while let Some(parent) = directories.pop() {
            for entry in fs::read_dir(self.root.join(&parent)).unwrap() {
                checkpoint()?;
                let entry = entry.unwrap();
                let relative = parent.join(entry.file_name());
                if journal.contains(&relative) {
                    continue;
                }
                if entry.file_type().unwrap().is_dir() {
                    directories.push(relative);
                } else if fs::read(entry.path()).unwrap() == b"ref" {
                    hits.insert(relative);
                }
            }
        }
        if hits != expected {
            return Err(ApplyStagingError::new(
                ApplyStagingErrorKind::ConcurrentRevision,
                "reference query result changed",
            ));
        }
        Ok(())
    }
}

#[test]
fn query_change_prevents_preview_and_invalidates_an_existing_plan() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let foreign = root.join("Foreign.bsl");
    fs::write(&foreign, b"none").unwrap();
    let query = Query::capture(root, &[], &[]);
    let mut state = staged(root);
    state.bind_reference_projection(query.clone()).unwrap();
    fs::write(&foreign, b"ref").unwrap();
    assert_eq!(
        state.finalize().unwrap_err().kind(),
        ApplyStagingErrorKind::ConcurrentRevision
    );
    fs::write(&foreign, b"another").unwrap();
    let mut state = staged(root);
    state.bind_reference_projection(query).unwrap();
    let tx = state.finalize().unwrap();
    fs::write(&foreign, b"ref").unwrap();
    assert_eq!(
        tx.validate_retained_for_apply_typed().unwrap_err().kind(),
        RetainedApplyValidationErrorKind::ConcurrentRevision
    );
}

#[test]
fn late_foreign_reference_rolls_back_including_a_name_with_the_journal_prefix() {
    for name in ["Foreign.bsl", ".unica-apply-foreign.bsl"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::write(root.join("Owner.bsl"), b"ref").unwrap();
        fs::write(root.join(name), b"none").unwrap();
        let query = Query::capture(
            root,
            &["Owner.bsl"],
            &[("Owner.bsl", ReferenceProjectionKind::File)],
        );
        let authority = crate::actor::apply_writer_authority_for_test();
        let mut state = staged_with_authority(root, authority.clone());
        state.bind_reference_projection(query).unwrap();
        state.replace("Owner.bsl", b"ref", b"new".to_vec()).unwrap();
        let tx = state.finalize().unwrap();
        let result = tx.commit_retained_apply_with(
            authority,
            || Ok(()),
            || {
                fs::write(root.join(name), b"ref").unwrap();
                Ok(())
            },
        );
        assert!(result.unwrap_err().contains("reference query"));
        assert_eq!(fs::read(root.join("Owner.bsl")).unwrap(), b"ref");
        assert_eq!(fs::read(root.join(name)).unwrap(), b"ref");
        assert_eq!(fs::read_dir(root).unwrap().count(), 2);
    }
}

#[test]
fn own_file_and_directory_journal_entries_are_proved_while_known_nonmatches_can_change() {
    use ReferenceProjectionKind::{Directory, File};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir_all(root.join("Catalogs/A")).unwrap();
    fs::write(root.join("Catalogs/A.xml"), b"<A/>").unwrap();
    fs::write(root.join("Catalogs/A/Data.bsl"), b"ref").unwrap();
    fs::write(root.join("Catalogs/B.xml"), b"<B/>").unwrap();
    fs::write(root.join("Owner.bsl"), b"ref").unwrap();
    fs::write(root.join("Foreign.bsl"), b"first").unwrap();
    let query = Query::capture(
        root,
        &["Owner.bsl", "Catalogs/A/Data.bsl"],
        &[
            ("Catalogs/A", Directory),
            ("Catalogs/A.xml", File),
            ("Owner.bsl", File),
        ],
    );
    let authority = crate::actor::apply_writer_authority_for_test();
    let mut state = staged_with_authority(root, authority.clone()).forbid_generated_subtree();
    state.bind_reference_projection(query).unwrap();
    state
        .replace("Owner.bsl", b"ref", b"no longer used".to_vec())
        .unwrap();
    state.create("New/File.bsl", b"created".to_vec()).unwrap();
    state.remove("Catalogs/A.xml", b"<A/>").unwrap();
    state.remove("Catalogs/A/Data.bsl", b"ref").unwrap();
    state
        .remove_owned_directories(
            Path::new("Catalogs/A"),
            Path::new("Catalogs/A.xml"),
            Path::new("Catalogs"),
        )
        .unwrap();
    let tx = state.finalize().unwrap();
    fs::write(root.join("Foreign.bsl"), b"second").unwrap();
    tx.commit_retained_apply_with(
        authority,
        || Ok(()),
        || {
            fs::write(root.join("Foreign.bsl"), b"third").unwrap();
            Ok(())
        },
    )
    .unwrap();
    assert!(!root.join("Catalogs/A").exists());
    assert_eq!(fs::read(root.join("New/File.bsl")).unwrap(), b"created");
    assert_eq!(fs::read(root.join("Foreign.bsl")).unwrap(), b"third");
}

#[test]
fn query_binds_root_fingerprint_and_execution_context_without_write_targets() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let other = tempfile::tempdir().unwrap();
    let mut state = staged(root);
    assert_eq!(
        state
            .bind_reference_projection(Query::capture(other.path(), &[], &[]))
            .unwrap_err()
            .kind(),
        ApplyStagingErrorKind::ContainmentIdentity
    );
    fn fingerprint(state: &ApplyStagedState) -> [u8; 32] {
        let mut hash = sha2::Sha256::new();
        state.fingerprint_inputs(&mut hash).unwrap();
        hash.finalize().into()
    }
    let initial = fingerprint(&state);
    state
        .bind_reference_projection(Query::capture(root, &[], &[]))
        .unwrap();
    assert_ne!(fingerprint(&state), initial);
    let mut tx = state.finalize().unwrap();
    let deadline = ProviderDeadline::from_budget(Duration::from_secs(5));
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    tx.rebind_retained_apply_execution_context(deadline, &cancelled);
    assert_eq!(
        tx.validate_retained_for_apply_typed().unwrap_err().kind(),
        RetainedApplyValidationErrorKind::Cancelled
    );
    let token = CancellationToken::new();
    tx.rebind_retained_apply_execution_context(
        ProviderDeadline::from_budget(Duration::ZERO),
        &token,
    );
    assert_eq!(
        tx.validate_retained_for_apply_typed().unwrap_err().kind(),
        RetainedApplyValidationErrorKind::Deadline
    );
    tx.rebind_retained_apply_execution_context(deadline, &token);
    tx.validate_retained_for_apply_typed().unwrap();
}

#[test]
fn late_edits_preserve_foreign_bytes_and_the_recovered_preimage() {
    #[derive(Debug)]
    struct UnchangedProjection(FileIdentity);

    impl ReferenceProjection for UnchangedProjection {
        fn root_identity(&self) -> FileIdentity {
            self.0
        }
        fn fingerprint(&self) -> [u8; 32] {
            [1; 32]
        }
        fn validate(
            &self,
            _: ReferenceProjectionPhase<'_>,
            _: unica_work_control::provider_deadline::ProviderDeadline,
            _: &unica_work_control::cancellation::CancellationToken,
            _: &mut dyn FnMut() -> Result<(), ApplyStagingError>,
        ) -> Result<(), ApplyStagingError> {
            Ok(())
        }
    }

    for replace in [false, true] {
        use ReferenceProjectionKind::File;

        let dir = tempfile::tempdir().unwrap();
        let canonical_root = fs::canonicalize(dir.path()).unwrap();
        let root = canonical_root.as_path();
        fs::write(root.join("Owner.bsl"), b"ref").unwrap();
        fs::write(root.join("Object.xml"), b"<A/>").unwrap();
        let query = Arc::new(UnchangedProjection(entry_identity(
            root,
            ReferenceProjectionKind::Directory,
        )));
        let authority = crate::actor::apply_writer_authority_for_test();
        let mut state = staged_with_authority(root, authority.clone());
        state.bind_reference_projection(query).unwrap();
        state
            .replace("Owner.bsl", b"ref", b"cleared".to_vec())
            .unwrap();
        state.remove("Object.xml", b"<A/>").unwrap();
        let tx = state.finalize().unwrap();

        let result = tx.commit_retained_apply_with(
            authority,
            || Ok(()),
            || {
                let owner = root.join("Owner.bsl");
                let id = entry_identity(&owner, File);
                if replace {
                    let temporary = root.join("foreign.tmp");
                    fs::write(&temporary, b"foreign").unwrap();
                    fs::rename(temporary, &owner).unwrap();
                } else {
                    fs::write(&owner, b"foreign").unwrap();
                }
                assert_eq!(entry_identity(&owner, File) != id, replace);
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(fs::read(root.join("Owner.bsl")).unwrap(), b"foreign");
        assert_eq!(fs::read(root.join("Object.xml")).unwrap(), b"<A/>");
        assert!(fs::read_dir(root)
            .unwrap()
            .any(|entry| { fs::read(entry.unwrap().path()).is_ok_and(|bytes| bytes == b"ref") }));
    }
}
