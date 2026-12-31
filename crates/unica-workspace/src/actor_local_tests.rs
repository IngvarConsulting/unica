use super::test_support::*;
use super::*;
use std::sync::mpsc;
use std::thread;

/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
#[test]
fn completed_creation_receipt_crosses_only_its_own_live_source_profile() {
    let (_workspace, _registry, _actor, _receipt) = verified_creation_receipt();
}

fn verified_creation_receipt() -> (
    tempfile::TempDir,
    WorkspaceActorRegistry<()>,
    Arc<WorkspaceActor>,
    SavedSourceCreationReceipt,
) {
    let registry = WorkspaceActorRegistry::<()>::default();
    let original = tempfile::tempdir().unwrap();
    let sibling = tempfile::tempdir().unwrap();
    let source = original.path().join("src");
    let other = original.path().join("other");
    std::fs::create_dir(&source).unwrap();
    std::fs::create_dir(&other).unwrap();
    std::fs::create_dir(sibling.path().join("src")).unwrap();
    let initial_profile = SourceProfile::platform_xml_8_3_27_format_2_20();
    let published_profile = SourceProfile::platform_xml_for_export_format("2.22").unwrap();
    let get = |root: &Path, name, path: &Path, provider, profile| {
        registry
            .get_or_create(
                &context(root),
                [WorkspaceSourceSetInput::new(
                    name,
                    path,
                    SourceSetKind::Extension,
                    SourceFormat::PlatformXml,
                    profile,
                )],
                provider,
            )
            .unwrap()
    };
    let old = get(
        original.path(),
        "Delivery",
        &source,
        "product",
        initial_profile,
    );
    let new = get(
        original.path(),
        "Delivery",
        &source,
        "product",
        published_profile,
    );
    let target = old.source_roots.iter().next().unwrap();
    let scope = || CreatedSourceReceiptScope {
        workspace: RetainedDirectoryCapability::open(old.identity.workspace_root())
            .unwrap()
            .identity(),
        source_root: target.1.identity(),
        source: target.0.clone(),
    };
    let entry = |state, creation_scope| {
        Arc::new(SavedApplyPlan {
            diff_layout: std::sync::OnceLock::new(),
            execution_lane: DeadlineLock::fail_closed("saved apply execution lane is poisoned"),
            state: Mutex::new(state),
            creation_scope,
        })
    };
    let receipt = DomainResult::success("published");
    let insert = |token: &str, state, scope| {
        old.saved_apply_plans
            .lock()
            .unwrap()
            .entries
            .insert(token.to_owned(), entry(state, scope));
    };
    insert(
        "published",
        SavedApplyState::Completed(SavedApplyOutcome {
            result: receipt.clone(),
            authority: FactualOutcomeAuthority::CommittedWorkspaceApply,
        }),
        Some(scope()),
    );
    insert(
        "ordinary",
        SavedApplyState::Completed(SavedApplyOutcome {
            result: receipt,
            authority: FactualOutcomeAuthority::CommittedWorkspaceApply,
        }),
        None,
    );
    insert("running", SavedApplyState::Running, Some(scope()));

    let proof = registry.source_creation_receipt(&new, "published").unwrap();
    let alive = CancellationToken::new();
    let deadline = ProviderDeadline::no_deadline();
    let replay = proof.replay(deadline, &alive).unwrap();
    assert!(replay.ok);
    assert_eq!(replay.summary, "published");
    for unrelated in [
        get(
            sibling.path(),
            "Delivery",
            &sibling.path().join("src"),
            "product",
            published_profile,
        ),
        get(
            original.path(),
            "Delivery",
            &source,
            "other-provider",
            published_profile,
        ),
        get(
            original.path(),
            "Different",
            &source,
            "product",
            published_profile,
        ),
        get(
            original.path(),
            "Delivery",
            &other,
            "product",
            published_profile,
        ),
    ] {
        assert!(registry
            .source_creation_receipt(&unrelated, "published")
            .is_none());
    }
    for absent in ["missing", "ordinary"] {
        assert!(registry.source_creation_receipt(&new, absent).is_none());
    }
    let running = registry.source_creation_receipt(&new, "running").unwrap();
    assert!(matches!(
        running.replay(deadline, &alive),
        Err(SavedApplyExecutionError::Unavailable(_))
    ));
    let lane = running.entry.execution_lane.hold_for_test();
    let (waiting, entered) = mpsc::channel();
    let reader = running.clone();
    let thread = thread::spawn(move || {
        crate::deadline_lock::set_before_wait_hook_for_test(move || waiting.send(()).unwrap());
        reader.replay(
            ProviderDeadline::from_budget(Duration::from_secs(10)),
            &CancellationToken::new(),
        )
    });
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    *running.entry.state.lock().unwrap() = SavedApplyState::Completed(SavedApplyOutcome {
        result: DomainResult::success("completed after replay started"),
        authority: FactualOutcomeAuthority::CommittedWorkspaceApply,
    });
    drop(lane);
    assert_eq!(
        thread.join().unwrap().unwrap().summary,
        "completed after replay started"
    );
    assert_eq!(std::fs::read_dir(&source).unwrap().count(), 0);
    (original, registry, new, proof)
}

/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
#[test]
fn completed_creation_receipt_refuses_a_replaced_destination() {
    use crate::platform::testing::{
        attempt_retained_directory_replacement_for_test, RetainedDirectoryReplacementOutcome,
    };
    use unica_process::test_support::{skip_without_host_capability, HostCapability};

    let (original, registry, new, proof) = verified_creation_receipt();
    let source = original.path().join("src");
    let displaced = original.path().join("displaced");
    if attempt_retained_directory_replacement_for_test(&source, &displaced).unwrap()
        == RetainedDirectoryReplacementOutcome::PreventedByRetainedHandle
    {
        skip_without_host_capability(
            HostCapability::RenameUnderOpenHandle,
            "replaying a receipt after replacement requires renaming the retained destination",
        );
        return;
    }
    std::fs::create_dir(&source).unwrap();
    assert!(
        matches!(proof.replay(ProviderDeadline::no_deadline(), &CancellationToken::new()), Err(SavedApplyExecutionError::Publication(error)) if error.kind() == ApplyPublicationErrorKind::ContainmentIdentity)
    );
    assert!(registry
        .source_creation_receipt(&new, "published")
        .is_none());
}

/// rule: INV.APP.DAEMON-ACTOR-CAPACITY
#[test]
fn replaced_named_root_outweighs_unavailable_root_in_any_iteration_order() {
    for unavailable_first in [false, true] {
        let unavailable = Err(std::io::Error::new(
            ErrorKind::PermissionDenied,
            "injected temporary root validation failure",
        ));
        let matches = if unavailable_first {
            vec![unavailable, Ok(false)]
        } else {
            vec![Ok(false), unavailable]
        };
        assert!(!aggregate_named_root_matches(matches).unwrap());
    }

    let unavailable = aggregate_named_root_matches([
        Ok(true),
        Err(std::io::Error::new(
            ErrorKind::PermissionDenied,
            "injected temporary root validation failure",
        )),
    ])
    .unwrap_err();
    assert_eq!(unavailable.kind(), ErrorKind::PermissionDenied);
}

#[test]
fn index_coordination_has_no_raw_crate_level_constructor_or_owner_escape() {
    let shared_work = include_str!("../../unica-work-control/src/shared_work.rs");
    let actor = include_str!("actor.rs");
    assert!(
        !shared_work.contains("pub(crate) struct IndexWorkKey"),
        "raw IndexWorkKey remains constructible across the crate"
    );
    assert!(
        !shared_work.contains("IndexWorkOwner"),
        "raw IndexWorkOwner remains joinable outside the actor"
    );
    let raw_key_accessor = ["pub(crate) fn index_", "work_key"].concat();
    let raw_owner_accessor = ["pub(crate) fn index_", "work(&self)"].concat();
    assert!(
        !actor.contains(&raw_key_accessor) && !actor.contains(&raw_owner_accessor),
        "WorkspaceActor still exposes a movable key/owner pair"
    );
    assert!(
        actor.contains("pub fn join_index_work"),
        "the actor-owned exact revision join seam is absent"
    );
}

#[test]
fn workspace_actor_allows_reads_to_overlap() {
    let fixture = actor_fixture("concurrent-reads", &["src"]);
    let binding = fixture
        .actor
        .bind_provider_root("src", &fixture.roots[0])
        .unwrap();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (first_release_tx, first_release_rx) = mpsc::channel();
    let (second_release_tx, second_release_rx) = mpsc::channel();

    let first_actor = Arc::clone(&fixture.actor);
    let first_binding = binding.clone();
    let first_entered = entered_tx.clone();
    let first = thread::spawn(move || {
        first_actor.read(&first_binding, |_| {
            first_entered.send("first").unwrap();
            first_release_rx.recv().unwrap();
            Ok(())
        })
    });
    assert_eq!(
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        "first"
    );

    let second_actor = Arc::clone(&fixture.actor);
    let second = thread::spawn(move || {
        second_actor.read(&binding, |_| {
            entered_tx.send("second").unwrap();
            second_release_rx.recv().unwrap();
            Ok(())
        })
    });
    assert_eq!(
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        "second",
        "reads through one actor must not share the exclusive mutation lane"
    );
    first_release_tx.send(()).unwrap();
    second_release_tx.send(()).unwrap();
    first.join().unwrap().unwrap();
    second.join().unwrap().unwrap();
    fixture.cleanup();
}

/// rule: INV.SOURCE.REVISION-READ-PROVENANCE
#[test]
fn retained_binding_rejects_a_root_replaced_by_another_source_set_link() {
    use crate::platform::testing::{
        create_directory_link_fixture_for_test, FileLinkFixtureOutcome,
    };

    let fixture = actor_fixture("root-link-replacement", &["A", "B"]);
    let relative = Path::new("CommonModules/Same/Ext/Module.bsl");
    for (root, contents) in fixture.roots.iter().zip(["root A", "root B"]) {
        std::fs::create_dir_all(root.join(relative).parent().unwrap()).unwrap();
        std::fs::write(root.join(relative), contents).unwrap();
    }
    let binding = fixture
        .actor
        .bind_provider_root("A", &fixture.roots[0])
        .unwrap();
    let displaced = fixture.root.join("A-displaced");
    std::fs::rename(&fixture.roots[0], &displaced).unwrap();
    match create_directory_link_fixture_for_test(&fixture.roots[1], &fixture.roots[0]).unwrap() {
        FileLinkFixtureOutcome::Created => {}
        FileLinkFixtureOutcome::Unsupported
        | FileLinkFixtureOutcome::WindowsPrivilegeUnavailable => {
            let _ = std::fs::rename(&displaced, &fixture.roots[0]);
            fixture.cleanup();
            unica_process::test_support::skip_without_host_capability(
                unica_process::test_support::HostCapability::Symlink,
                "creating a link fixture needs the symlink privilege",
            );
            return;
        }
    }

    let result = fixture.actor.read_relative_file(&binding, relative, 1024);

    assert!(
        result.is_err(),
        "retained binding followed replacement: {result:?}"
    );
    fixture.cleanup();
}

/// rule: INV.SOURCE.REVISION-READ-PROVENANCE
#[test]
fn retained_binding_rejects_a_same_path_directory_replacement() {
    let fixture = actor_fixture("root-directory-replacement", &["A"]);
    let relative = Path::new("Module.bsl");
    std::fs::write(fixture.roots[0].join(relative), "original").unwrap();
    let binding = fixture
        .actor
        .bind_provider_root("A", &fixture.roots[0])
        .unwrap();
    std::fs::rename(&fixture.roots[0], fixture.root.join("A-displaced")).unwrap();
    std::fs::create_dir_all(&fixture.roots[0]).unwrap();
    std::fs::write(fixture.roots[0].join(relative), "replacement").unwrap();

    let result = fixture.actor.read_relative_file(&binding, relative, 1024);

    assert!(
        result.is_err(),
        "retained binding accepted replacement: {result:?}"
    );
    fixture.cleanup();
}

#[test]
fn descriptor_relative_read_never_follows_a_nested_directory_link() {
    use crate::platform::testing::{
        create_directory_link_fixture_for_test, FileLinkFixtureOutcome,
    };

    let fixture = actor_fixture("nested-read-link", &["A", "B"]);
    std::fs::write(fixture.roots[1].join("Secret.bsl"), "root B").unwrap();
    let nested = fixture.roots[0].join("Nested");
    match create_directory_link_fixture_for_test(&fixture.roots[1], &nested).unwrap() {
        FileLinkFixtureOutcome::Created => {}
        FileLinkFixtureOutcome::Unsupported
        | FileLinkFixtureOutcome::WindowsPrivilegeUnavailable => {
            fixture.cleanup();
            unica_process::test_support::skip_without_host_capability(
                unica_process::test_support::HostCapability::Symlink,
                "creating a link fixture needs the symlink privilege",
            );
            return;
        }
    }
    let binding = fixture
        .actor
        .bind_provider_root("A", &fixture.roots[0])
        .unwrap();

    let result = fixture
        .actor
        .read_relative_file(&binding, Path::new("Nested/Secret.bsl"), 1024);

    assert!(result.is_err(), "nested link was followed: {result:?}");
    fixture.cleanup();
}

#[test]
fn path_provider_discards_output_when_root_changes_mid_operation() {
    let fixture = actor_fixture("root-mid-operation-swap", &["A"]);
    let relative = Path::new("Module.bsl");
    std::fs::write(fixture.roots[0].join(relative), "before swap").unwrap();
    let binding = fixture
        .actor
        .bind_provider_root("A", &fixture.roots[0])
        .unwrap();
    let displaced = fixture.root.join("A-displaced");
    let replacement = fixture.roots[0].clone();

    let result = fixture.actor.read(&binding, |root| {
        let output =
            std::fs::read_to_string(root.join(relative)).map_err(|error| error.to_string())?;
        std::fs::rename(root, &displaced).map_err(|error| error.to_string())?;
        std::fs::create_dir_all(&replacement).map_err(|error| error.to_string())?;
        Ok(output)
    });

    assert!(
        result.is_err(),
        "provider published output after swap: {result:?}"
    );
    fixture.cleanup();
}

/// rule: INV.APP.ACTOR-AUTHENTICATED-SOURCE-CAPABILITIES
#[test]
pub(crate) fn duplicate_physical_root_names_are_rejected_as_ambiguous() {
    let root = temp_root("duplicate-physical-root");
    let source = root.join("src");
    std::fs::create_dir_all(&source).unwrap();
    let context = context(&root);

    let result = WorkspaceIdentity::new(
        &context,
        [
            source_input("main", &source),
            source_input("alias", &source),
        ],
        "profile",
    );

    assert!(result.is_err(), "duplicate physical root was accepted");
    let _ = std::fs::remove_dir_all(root);
}

/// rule: INV.APP.ACTOR-AUTHENTICATED-SOURCE-CAPABILITIES
#[test]
pub(crate) fn duplicate_source_set_names_with_distinct_roots_are_rejected() {
    let root = temp_root("duplicate-source-set-name");
    let first_source = root.join("first");
    let second_source = root.join("second");
    std::fs::create_dir_all(&first_source).unwrap();
    std::fs::create_dir_all(&second_source).unwrap();
    let context = context(&root);

    let result = WorkspaceIdentity::new(
        &context,
        [
            source_input("main", &first_source),
            source_input("main", &second_source),
        ],
        "profile",
    );

    assert!(
        result.is_err(),
        "duplicate source-set name with distinct retained roots was accepted"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn workspace_actor_exposes_no_raw_generic_runtime_payload() {
    let immutable_return = ["-> ", "&R"].concat();
    let mutable_return = ["-> ", "&mut R"].concat();
    let source = include_str!("actor.rs");

    assert!(
        !source.lines().any(|line| line.contains(&immutable_return)),
        "workspace actor exposes a raw immutable runtime payload"
    );
    assert!(
        !source.lines().any(|line| line.contains(&mutable_return)),
        "workspace actor exposes a raw mutable runtime payload"
    );
}

/// rule: INV.CACHE.ACTOR-AUTHENTICATED-STATE-SCOPE
#[test]
fn actor_state_scope_digest_is_fallible_and_bounded() {
    fn digest(identity: &WorkspaceIdentity) -> Result<String, String> {
        identity.state_scope_digest()
    }

    let identity = WorkspaceIdentity {
        workspace_root: PathBuf::from("/workspace"),
        source_sets: vec![super::WorkspaceSourceSetIdentity {
            name: "main".to_string(),
            root: PathBuf::from("/workspace/source"),
            kind: SourceSetKind::Configuration,
            source_format: SourceFormat::PlatformXml,
            source_profile: SourceProfile::platform_xml_8_3_27_format_2_20(),
        }],
        provider_profile: "profile".to_string(),
    };
    let digest = digest(&identity).unwrap();

    assert_eq!(digest.len(), 64);
    assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
}

#[test]
fn actor_state_scope_distinguishes_native_non_unicode_paths() {
    // Unix and Windows both have non-Unicode native paths.
    let (first, second) = crate::platform::filesystem::distinct_non_unicode_paths_for_test()
        .expect("non-Unicode paths exist on Unix and Windows");
    let identity = |root| WorkspaceIdentity {
        workspace_root: PathBuf::from("/workspace"),
        source_sets: vec![super::WorkspaceSourceSetIdentity {
            name: "main".to_string(),
            root,
            kind: SourceSetKind::Configuration,
            source_format: SourceFormat::PlatformXml,
            source_profile: SourceProfile::platform_xml_8_3_27_format_2_20(),
        }],
        provider_profile: "profile".to_string(),
    };

    assert_ne!(
        identity(first).state_scope_digest().unwrap(),
        identity(second).state_scope_digest().unwrap(),
        "distinct native non-Unicode roots collapsed to one actor scope"
    );
}

/// rule: INV.APP.ACTOR-AUTHENTICATED-SOURCE-IDENTITY
/// rule: INV.CACHE.ACTOR-AUTHENTICATED-STATE-SCOPE
#[test]
pub(crate) fn same_name_root_changed_kind_rotates_actor_and_state_scope() {
    let root = temp_root("typed-kind-identity");
    let source = root.join("src");
    std::fs::create_dir_all(&source).unwrap();
    let context = context(&root);
    let input = |kind| {
        WorkspaceSourceSetInput::new(
            "main",
            &source,
            kind,
            SourceFormat::PlatformXml,
            SourceProfile::platform_xml_8_3_27_format_2_20(),
        )
    };
    let configuration_identity =
        WorkspaceIdentity::new(&context, [input(SourceSetKind::Configuration)], "provider")
            .unwrap();
    let extension_identity =
        WorkspaceIdentity::new(&context, [input(SourceSetKind::Extension)], "provider").unwrap();
    let registry = registry_for_test();
    let configuration = registry
        .get_or_create(&context, [input(SourceSetKind::Configuration)], "provider")
        .unwrap();
    let extension = registry
        .get_or_create(&context, [input(SourceSetKind::Extension)], "provider")
        .unwrap();

    let actor_was_reused = Arc::ptr_eq(&configuration, &extension);
    let scope_was_reused = configuration_identity.state_scope_digest().unwrap()
        == extension_identity.state_scope_digest().unwrap();
    assert!(
        !actor_was_reused && !scope_was_reused,
        "changed source kind reused actor={actor_was_reused}, state_scope={scope_was_reused}"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// rule: CTR.SOURCE.REVISION-ARTIFACT-PROFILE
/// rule: INV.APP.ACTOR-AUTHENTICATED-SOURCE-IDENTITY
/// rule: INV.CACHE.ACTOR-AUTHENTICATED-STATE-SCOPE
#[test]
pub(crate) fn same_name_root_changed_format_or_platform_profile_rotates_actor() {
    let root = temp_root("typed-format-profile-identity");
    let source = root.join("src");
    std::fs::create_dir_all(&source).unwrap();
    let context = context(&root);
    let input = |source_format, source_profile| {
        WorkspaceSourceSetInput::new(
            "main",
            &source,
            SourceSetKind::Configuration,
            source_format,
            source_profile,
        )
    };
    let cases = [
        (
            "format",
            SourceFormat::Edt,
            SourceProfile::platform_xml_8_3_27_format_2_20(),
        ),
        (
            "platform",
            SourceFormat::PlatformXml,
            SourceProfile::TestPlatform8_3_28Format2_20,
        ),
        (
            "serialization",
            SourceFormat::PlatformXml,
            SourceProfile::TestPlatform8_3_27Format2_21,
        ),
    ];
    let baseline_identity = WorkspaceIdentity::new(
        &context,
        [input(
            SourceFormat::PlatformXml,
            SourceProfile::platform_xml_8_3_27_format_2_20(),
        )],
        "provider",
    )
    .unwrap();
    let registry = registry_for_test();
    let baseline = registry
        .get_or_create(
            &context,
            [input(
                SourceFormat::PlatformXml,
                SourceProfile::platform_xml_8_3_27_format_2_20(),
            )],
            "provider",
        )
        .unwrap();
    let mut aliases = Vec::new();
    for (label, source_format, source_profile) in cases {
        let changed_identity =
            WorkspaceIdentity::new(&context, [input(source_format, source_profile)], "provider")
                .unwrap();
        let changed = registry
            .get_or_create(&context, [input(source_format, source_profile)], "provider")
            .unwrap();
        if Arc::ptr_eq(&baseline, &changed)
            || baseline_identity.state_scope_digest().unwrap()
                == changed_identity.state_scope_digest().unwrap()
        {
            aliases.push(label);
        }
    }

    assert!(
        aliases.is_empty(),
        "planner-significant typed source fields aliased baseline identity: {aliases:?}"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn warm_registry_reuses_the_same_actor_across_sequential_admissions() {
    super::retention_contract_tests::warm_registry_reuses_the_same_actor_across_sequential_admissions();
}

/// rule: INV.RUNTIME.DAEMON-ACTIVE-OWNERS
#[test]
fn warm_actor_expires_after_the_idle_ttl_and_is_rebuilt() {
    super::retention_contract_tests::warm_actor_expires_after_the_idle_ttl_and_is_rebuilt();
}

/// rule: INV.RUNTIME.DAEMON-ACTIVE-OWNERS
#[test]
fn idle_listener_retains_unknown_registry_ownership() {
    for poison_warm in [false, true] {
        let registry = registry_for_test();
        assert!(!registry.has_retained_work());
        let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if poison_warm {
                let _guard = registry.warm.lock().unwrap();
                panic!("poison warm ownership for idle listener test");
            } else {
                let _guard = registry.actors.lock().unwrap();
                panic!("poison weak ownership for idle listener test");
            }
        }));
        assert!(poisoned.is_err());
        assert!(
            registry.has_retained_work(),
            "unknown ownership must not be treated as idle"
        );
    }
}

/// rule: INV.APP.DAEMON-ACTOR-CAPACITY
/// rule: INV.RUNTIME.DAEMON-ACTIVE-OWNERS
#[test]
fn idle_cleanup_retains_unknown_actor_state_without_rejecting_other_profiles() {
    for poison_plans in [true, false] {
        let root = temp_root("retention-poison");
        std::fs::create_dir_all(root.join("src")).unwrap();
        let registry = registry_for_test();
        let started = Instant::now();
        let actor = super::with_actor_retention_time_for_test(started, || {
            registry.get_or_create(
                &context(&root),
                [source_input("main", root.join("src"))],
                "p",
            )
        })
        .unwrap();
        let observed = Arc::downgrade(&actor);
        if poison_plans {
            let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _plans = actor.saved_apply_plans.lock().unwrap();
                panic!("poison saved plans for retention test");
            }));
            assert!(poisoned.is_err());
        } else {
            actor.index_work.poison_registry_for_test();
        }
        drop(actor);
        assert!(
            registry.has_retained_work(),
            "unknown actor state must hold the listener"
        );
        super::with_actor_retention_time_for_test(started + Duration::from_secs(601), || {
            registry.evict_idle_warm_actors().unwrap();
        });
        registry.release_warm_actors().unwrap();
        assert!(
            observed.upgrade().is_some(),
            "unknown promised state was treated as empty"
        );
        let other = root.join("other");
        std::fs::create_dir_all(other.join("src")).unwrap();
        let admitted = registry
            .get_or_create(
                &context(&other),
                [source_input("main", other.join("src"))],
                "p",
            )
            .expect("an unrelated profile must not be refused by a poisoned cleanup query");
        assert_ne!(
            admitted.identity().workspace_root(),
            observed.upgrade().unwrap().identity().workspace_root()
        );
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn warm_actor_whose_named_root_was_replaced_is_rebuilt() {
    super::retention_contract_tests::warm_actor_whose_named_root_was_replaced_is_rebuilt();
}

#[test]
fn a_held_actor_whose_named_root_was_replaced_is_temporarily_unavailable() {
    super::retention_contract_tests::a_held_actor_whose_named_root_was_replaced_is_temporarily_unavailable();
}

#[test]
fn warm_actors_do_not_block_a_distinct_identity() {
    super::retention_contract_tests::warm_actors_do_not_block_a_distinct_identity();
}

/// rule: INV.APP.ACTOR-AUTHENTICATED-SOURCE-IDENTITY
/// rule: INV.CACHE.ACTOR-AUTHENTICATED-STATE-SCOPE
#[test]
pub(crate) fn workspace_actor_registry_keys_exact_identity_and_separates_worktrees_and_source_roots(
) {
    let root = temp_root("identity");
    let shared_git = root.join("repository/.git");
    let worktree_a = root.join("worktrees/a");
    let worktree_b = root.join("worktrees/b");
    std::fs::create_dir_all(&shared_git).unwrap();
    for worktree in [&worktree_a, &worktree_b] {
        std::fs::create_dir_all(worktree.join("src-a")).unwrap();
        std::fs::create_dir_all(worktree.join("src-b")).unwrap();
        std::fs::write(worktree.join("v8project.yaml"), "format: DESIGNER\n").unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", shared_git.display()),
        )
        .unwrap();
    }
    let registry = registry_for_test();
    let context_a = context(&worktree_a);
    let context_b = context(&worktree_b);
    let a = registry
        .get_or_create(
            &context_a,
            [
                source_input("main", worktree_a.join("src-a")),
                source_input("extension", worktree_a.join("src-b")),
            ],
            "bsl-ls:program",
        )
        .unwrap();
    let same_a = registry
        .get_or_create(
            &context_a,
            [
                source_input("extension", worktree_a.join("src-b")),
                source_input("main", worktree_a.join("src-a")),
            ],
            "bsl-ls:program",
        )
        .unwrap();
    let other_worktree = registry
        .get_or_create(
            &context_b,
            [
                source_input("main", worktree_b.join("src-a")),
                source_input("extension", worktree_b.join("src-b")),
            ],
            "bsl-ls:program",
        )
        .unwrap();
    let other_roots = registry
        .get_or_create(
            &context_a,
            [source_input("main", worktree_a.join("src-a"))],
            "bsl-ls:program",
        )
        .unwrap();
    let other_profile = registry
        .get_or_create(
            &context_a,
            [
                source_input("main", worktree_a.join("src-a")),
                source_input("extension", worktree_a.join("src-b")),
            ],
            "bsl-ls:program-and-service",
        )
        .unwrap();
    let remapped_names = registry
        .get_or_create(
            &context_a,
            [
                source_input("main", worktree_a.join("src-b")),
                source_input("extension", worktree_a.join("src-a")),
            ],
            "bsl-ls:program",
        )
        .unwrap();

    assert!(Arc::ptr_eq(&a, &same_a));
    assert!(!Arc::ptr_eq(&a, &other_worktree));
    assert!(!Arc::ptr_eq(&a, &other_roots));
    assert!(!Arc::ptr_eq(&a, &other_profile));
    assert!(!Arc::ptr_eq(&a, &remapped_names));
    assert_eq!(registry.len().unwrap(), 5);
    assert_ne!(
        a.identity().workspace_root(),
        other_worktree.identity().workspace_root()
    );
    let _ = std::fs::remove_dir_all(root);
}

/// rule: INV.CACHE.ACTOR-AUTHENTICATED-STATE-SCOPE
#[test]
fn two_frontends_reuse_the_actor_for_one_canonical_worktree() {
    let root = temp_root("frontend-reuse");
    let source = root.join("src");
    let nested = root.join("frontend/cwd");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&nested).unwrap();
    let mut first_context = context(&root);
    first_context.cwd = root.clone();
    let mut second_context = context(&root.join("frontend/.."));
    second_context.cwd = nested;
    let registry = registry_for_test();

    let first = registry
        .get_or_create(
            &first_context,
            [source_input("main", &source)],
            "legacy-bsl",
        )
        .unwrap();
    let second = registry
        .get_or_create(
            &second_context,
            [source_input("main", root.join("frontend/../src"))],
            "legacy-bsl",
        )
        .unwrap();

    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(registry.len().unwrap(), 1);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn daemon_actor_registry_prunes_dead_entries_and_bounds_sequential_roots() {
    let parent = temp_root("bounded-sequential");
    // The weak map is the admission authority. Idle cleanup releases
    // empty actors, and the next admission prunes their dead entries.
    let registry = idle_registry_for_test(Duration::ZERO);

    for index in 0..12 {
        let root = parent.join(format!("workspace-{index}"));
        let source = root.join("src");
        std::fs::create_dir_all(&source).unwrap();
        let actor = registry
            .get_or_create(
                &context(&root),
                [source_input("main", &source)],
                "canonical-v0.13",
            )
            .unwrap();
        assert_eq!(registry.live_len_for_test().unwrap(), 1);
        drop(actor);
        registry.evict_idle_warm_actors().unwrap();
    }

    registry.prune_dead_for_test().unwrap();
    assert_eq!(registry.entry_len_for_test().unwrap(), 0);
    let _ = std::fs::remove_dir_all(parent);
}

#[test]
fn an_open_editor_buffer_keeps_its_idle_actor() {
    let root = temp_root("open-buffer-retention");
    let source = root.join("src");
    std::fs::create_dir_all(&source).unwrap();
    let registry = idle_registry_for_test(Duration::ZERO);
    let actor = registry
        .get_or_create(&context(&root), [source_input("main", &source)], "p")
        .unwrap();
    let module = std::path::Path::new("CommonModules/Общий/Ext/Module.bsl");
    actor
        .documents()
        .put(
            "editor",
            "main",
            module,
            crate::documents::DocumentText {
                version: 1,
                text: Arc::from("// буфер"),
            },
        )
        .unwrap();
    let weak = Arc::downgrade(&actor);
    drop(actor);
    assert!(registry.has_retained_work());
    registry.evict_idle_warm_actors().unwrap();
    let actor = weak
        .upgrade()
        .expect("an actor holding an open buffer must not be released while idle");
    actor.documents().close_session("editor").unwrap();
    drop(actor);
    registry.evict_idle_warm_actors().unwrap();
    assert!(weak.upgrade().is_none());
    let _ = std::fs::remove_dir_all(root);
}

/// Stores a finished plan the way an executed preview leaves it, at the
/// retention clock's present.
fn save_completed_plan(actor: &WorkspaceActor<(), ()>) -> String {
    let token = uuid::Uuid::new_v4().to_string();
    let mut plans = actor.saved_apply_plans.lock().unwrap();
    plans.last_saved = Some(actor_retention_now());
    plans.entries.insert(
        token.clone(),
        Arc::new(SavedApplyPlan {
            diff_layout: std::sync::OnceLock::new(),
            execution_lane: DeadlineLock::fail_closed("saved apply execution lane is poisoned"),
            state: Mutex::new(SavedApplyState::Completed(SavedApplyOutcome {
                result: DomainResult::success("applied"),
                authority: FactualOutcomeAuthority::Cancellable,
            })),
            creation_scope: None,
        }),
    );
    token
}

/// rule: INV.RUNTIME.DAEMON-ACTIVE-OWNERS
#[test]
fn a_saved_plan_keeps_its_idle_actor_only_for_the_plan_term() {
    let root = temp_root("saved-plan-term");
    let source = root.join("src");
    std::fs::create_dir_all(&source).unwrap();
    let registry = idle_registry_for_test(Duration::ZERO);
    let admit = |at: Instant| {
        super::with_actor_retention_time_for_test(at, || {
            registry
                .get_or_create(&context(&root), [source_input("main", &source)], "p")
                .unwrap()
        })
    };
    let at = |at: Instant, check: &dyn Fn()| super::with_actor_retention_time_for_test(at, check);
    let saved_at = Instant::now();
    let actor = admit(saved_at);
    let token = super::with_actor_retention_time_for_test(saved_at, || save_completed_plan(&actor));
    let weak = Arc::downgrade(&actor);
    drop(actor);

    let last_moment = saved_at + SAVED_APPLY_PLAN_TERM - Duration::from_millis(1);
    at(last_moment, &|| {
        assert!(
            registry.has_retained_work(),
            "a plan within its term holds the listener"
        );
        registry.evict_idle_warm_actors().unwrap();
    });
    assert!(
        weak.upgrade().is_some(),
        "a plan within its term keeps its actor"
    );

    // A later admission of the workspace restarts the term.
    let readmitted_at = saved_at + SAVED_APPLY_PLAN_TERM / 2;
    drop(admit(readmitted_at));
    at(last_moment + SAVED_APPLY_PLAN_TERM / 2, &|| {
        assert!(
            registry.has_retained_work(),
            "the term runs from the latest admission"
        );
    });

    let expired = readmitted_at + SAVED_APPLY_PLAN_TERM;
    at(expired, &|| {
        assert!(
            !registry.has_retained_work(),
            "a plan past its term must not hold the listener"
        );
        registry.evict_idle_warm_actors().unwrap();
    });
    assert!(
        weak.upgrade().is_none(),
        "a plan past its term leaves with its actor"
    );
    let fresh = admit(expired);
    assert!(
        !fresh
            .saved_apply_plans
            .lock()
            .unwrap()
            .entries
            .contains_key(&token),
        "the token of an expired plan must not reach a later actor"
    );
    drop(fresh);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn daemon_actor_registry_admits_live_identities_and_releases_only_unowned_actors() {
    let parent = temp_root("live-admissions");
    let registry = registry_for_test();
    let mut actors = Vec::new();
    let mut observed = Vec::new();
    for index in 0..3 {
        let root = parent.join(format!("workspace-{index}"));
        let source = root.join("src");
        std::fs::create_dir_all(&source).unwrap();
        let actor = registry
            .get_or_create(
                &context(&root),
                [source_input("main", &source)],
                "canonical-v0.13",
            )
            .unwrap();
        observed.push(Arc::downgrade(&actor));
        actors.push(actor);
    }
    registry.release_warm_actors().unwrap();
    assert_eq!(registry.live_len_for_test().unwrap(), 3);
    drop(actors.pop());
    registry.release_warm_actors().unwrap();
    assert!(observed[2].upgrade().is_none());
    assert!(observed[..2].iter().all(|actor| actor.upgrade().is_some()));
    assert_eq!(registry.live_len_for_test().unwrap(), 2);
    drop(actors);
    registry.release_warm_actors().unwrap();
    registry.prune_dead_for_test().unwrap();
    assert!(observed.iter().all(|actor| actor.upgrade().is_none()));
    assert_eq!(registry.entry_len_for_test().unwrap(), 0);
    let _ = std::fs::remove_dir_all(parent);
}

#[test]
fn active_alias_reuses_actor_and_dropped_actor_recreates_a_new_instance() {
    let root = temp_root("weak-alias-recreate");
    let source = root.join("src");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(root.join("nested")).unwrap();
    let registry = idle_registry_for_test(Duration::ZERO);
    let first = registry
        .get_or_create(
            &context(&root),
            [source_input("main", &source)],
            "canonical-v0.13",
        )
        .unwrap();
    let stale_binding = first.bind_provider_root("main", &source).unwrap();
    let alias = registry
        .get_or_create(
            &context(&root.join("nested/..")),
            [source_input("main", root.join("nested/../src"))],
            "canonical-v0.13",
        )
        .unwrap();
    assert!(Arc::ptr_eq(&first, &alias));

    drop(alias);
    drop(first);
    // Once the warm TTL has elapsed the released actor is gone and the
    // next admission builds a fresh instance with its own capability id.
    registry.evict_idle_warm_actors().unwrap();
    let replacement = registry
        .get_or_create(
            &context(&root),
            [source_input("main", &source)],
            "canonical-v0.13",
        )
        .unwrap();
    assert!(replacement.validate_binding(&stale_binding).is_err());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn multiroot_provider_keeps_identical_relative_paths_bound_to_the_requesting_root() {
    let fixture = actor_fixture("multiroot", &["A", "B"]);
    let relative = Path::new("CommonModules/Same/Ext/Module.bsl");
    for (root, contents) in fixture.roots.iter().zip(["root A", "root B"]) {
        std::fs::create_dir_all(root.join(relative).parent().unwrap()).unwrap();
        std::fs::write(root.join(relative), contents).unwrap();
    }
    let binding_a = fixture
        .actor
        .bind_provider_root("A", &fixture.roots[0])
        .unwrap();
    let binding_b = fixture
        .actor
        .bind_provider_root("B", &fixture.roots[1])
        .unwrap();
    assert!(fixture
        .actor
        .bind_provider_root("A", &fixture.roots[1])
        .is_err());

    let from_a = String::from_utf8(
        fixture
            .actor
            .read_relative_file(&binding_a, relative, 1024)
            .unwrap(),
    )
    .unwrap();
    let from_b = String::from_utf8(
        fixture
            .actor
            .read_relative_file(&binding_b, relative, 1024)
            .unwrap(),
    )
    .unwrap();

    assert_eq!(from_a, "root A");
    assert_eq!(from_b, "root B");
    fixture.cleanup();
}

/// rule: INV.CACHE.ACTOR-AUTHENTICATED-STATE-SCOPE
#[test]
pub(crate) fn active_platform_actor_cannot_select_the_legacy_state_scope() {
    let fixture = actor_fixture("active-actor-legacy-bypass", &["src"]);
    let source = &fixture.roots[0];
    let identity = WorkspaceIdentity::new(
        &context(&fixture.root),
        [source_input("src", source)],
        "test-provider",
    )
    .unwrap();

    let bypass =
        super::WorkspaceActor::<(), ()>::with_legacy_runtime(identity, context(&fixture.root), ());

    assert!(
        bypass.is_err(),
        "active Platform actor selected the LegacyPhysical state scope"
    );
    fixture.cleanup();
}

#[test]
pub(crate) fn apply_publication_result_exposes_the_effect_receipt_accessor() {
    let _total_effects_accessor: for<'a> fn(
        &'a super::ApplyPublicationResult,
    ) -> &'a ApplyEffectReceipt = super::ApplyPublicationResult::effects;
}

/// rule: INV.RUNTIME.SOURCE-SET-WRITE-EXCLUSION
#[test]
fn actors_of_one_workspace_root_share_the_lane_a_runtime_writer_takes_before_them() {
    let root = temp_root("source-write-lane-shared");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("ext")).unwrap();
    let other = temp_root("source-write-lane-other");
    std::fs::create_dir_all(other.join("src")).unwrap();
    let registry = WorkspaceActorRegistry::<()>::default();

    // A runtime writer may take the lane before any actor of the root exists.
    let writer = registry.source_write_lane(&root).unwrap();
    let main = registry
        .get_or_create(
            &context(&root),
            [source_input("main", root.join("src"))],
            "p",
        )
        .unwrap();
    let extension = registry
        .get_or_create(
            &context(&root),
            [source_input("ext", root.join("ext"))],
            "p",
        )
        .unwrap();
    let foreign = registry
        .get_or_create(
            &context(&other),
            [source_input("main", other.join("src"))],
            "p",
        )
        .unwrap();

    assert!(Arc::ptr_eq(&writer.lane, &main.mutation_lane));
    assert!(Arc::ptr_eq(&writer.lane, &extension.mutation_lane));
    assert!(!Arc::ptr_eq(&writer.lane, &foreign.mutation_lane));
    assert!(writer.same_lane(&registry.source_write_lane(&root).unwrap()));
    assert!(!writer.same_lane(&registry.source_write_lane(&other).unwrap()));

    drop((main, extension, foreign));
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(other);
}

/// rule: INV.RUNTIME.SOURCE-SET-WRITE-EXCLUSION
#[test]
fn a_runtime_writer_waits_for_an_actor_publication_and_reports_deadline_or_cancellation() {
    let root = temp_root("source-write-lane-wait");
    std::fs::create_dir_all(root.join("src")).unwrap();
    let registry = WorkspaceActorRegistry::<()>::default();
    let actor = registry
        .get_or_create(
            &context(&root),
            [source_input("main", root.join("src"))],
            "p",
        )
        .unwrap();
    let writer = registry.source_write_lane(&root).unwrap();

    let publication = actor.hold_mutation_lane_for_test();
    let ran = std::cell::Cell::new(false);
    let deadline = writer
        .hold(
            ProviderDeadline::from_budget(Duration::from_millis(40)),
            &CancellationToken::new(),
            || ran.set(true),
        )
        .unwrap_err();
    assert!(!deadline.is_cancelled());
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let cancelled = writer
        .hold(ProviderDeadline::no_deadline(), &cancellation, || {
            ran.set(true)
        })
        .unwrap_err();
    assert!(cancelled.is_cancelled());
    assert!(
        !ran.get(),
        "the writer ran while an actor publication held the lane"
    );

    let (released, waiting) = mpsc::channel();
    let waiter = {
        let writer = writer.clone();
        thread::spawn(move || {
            writer
                .hold(
                    ProviderDeadline::no_deadline(),
                    &CancellationToken::new(),
                    || released.send(()).unwrap(),
                )
                .unwrap()
        })
    };
    assert!(waiting.recv_timeout(Duration::from_millis(100)).is_err());
    drop(publication);
    waiting.recv_timeout(Duration::from_secs(10)).unwrap();
    waiter.join().unwrap();

    // While the writer holds the lane, an actor publication cannot start.
    writer
        .hold(
            ProviderDeadline::no_deadline(),
            &CancellationToken::new(),
            || {
                assert!(actor.mutation_lane.is_held_for_test());
            },
        )
        .unwrap();
    drop(actor);
    let _ = std::fs::remove_dir_all(root);
}

/// rule: INV.RUNTIME.SOURCE-SET-WRITE-EXCLUSION
#[test]
fn a_panicking_runtime_writer_releases_the_lane_without_poisoning_the_actor() {
    let root = temp_root("source-write-lane-panic");
    std::fs::create_dir_all(root.join("src")).unwrap();
    let registry = WorkspaceActorRegistry::<()>::default();
    let actor = registry
        .get_or_create(
            &context(&root),
            [source_input("main", root.join("src"))],
            "p",
        )
        .unwrap();
    let writer = registry.source_write_lane(&root).unwrap();

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        writer.hold(
            ProviderDeadline::no_deadline(),
            &CancellationToken::new(),
            || panic!("runner adapter failed"),
        )
    }));
    assert!(panicked.is_err());

    let _publication = actor
        .mutation_lane
        .acquire_before(
            ProviderDeadline::from_budget(Duration::from_secs(5)),
            &CancellationToken::new(),
            "publication after a runtime writer panic",
        )
        .expect("the lane stays usable for actor publications");
    drop(_publication);
    drop(actor);
    let _ = std::fs::remove_dir_all(root);
}

// U36–38, U44, U47. File notifications and publication use a different
// lock from the write lane held by push.
#[test]
fn project_history_keeps_one_cut_and_replays_only_changed_paths() {
    let fixture = actor_fixture("project-history", &["A", "B"]);
    let root = &fixture.roots[0];
    let other = &fixture.roots[1];
    let local = root.join("Local");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::write(root.join(".gitignore"), "Local/").unwrap();
    let old = local.join("Module.bsl");
    std::fs::write(&old, b"").unwrap();
    let model = fixture.actor.project_history();
    model.initialize();
    let _lane = fixture.actor.hold_mutation_lane_for_test();
    let before = model.capture();
    let a = before.tree("A").unwrap();
    assert_eq!(
        a.hash("Local/Module.bsl").unwrap(),
        "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
    );
    assert!(a.hash(".gitignore").is_none());
    let target = other.join("Moved.bsl");
    std::fs::rename(&old, &target).unwrap();
    model.changed(&[old.clone(), target.clone()]);
    let moved = model.capture();
    assert!(before.tree("B").unwrap().hash("Moved.bsl").is_none());
    assert!(moved.tree("A").unwrap().hash("Local/Module.bsl").is_none());
    assert!(moved.tree("B").unwrap().hash("Moved.bsl").is_some());
    assert_eq!(
        moved
            .tree("A")
            .unwrap()
            .changes_since(&a.position)
            .unwrap()
            .next(),
        Some(("Local/Module.bsl", None))
    );
    std::fs::write(&target, b"one").unwrap();
    model.changed(std::slice::from_ref(&target));
    std::fs::write(&target, b"two").unwrap();
    model.changed(std::slice::from_ref(&target));
    let saved = model.capture();
    assert_eq!(
        saved.tree("B").unwrap().hash("Moved.bsl").unwrap(),
        "64c5e5885a4b06010b3a0c20edb7900dd0311025"
    );
    assert_eq!(
        saved.tree("B").unwrap().position,
        model.capture().tree("B").unwrap().position
    );
    model.lost();
    assert!(model.capture().tree("A").is_none());
    model.initialize();
    assert_ne!(
        a.position.epoch,
        model.capture().tree("A").unwrap().position.epoch
    );
}

// U40–41: count actual I/O under retained handles, not just the delta length.
#[test]
fn project_history_does_not_reopen_siblings_for_a_save_or_an_expired_cursor() {
    use crate::platform::filesystem::retained_read_probe::{RetainedRead, RetainedReadProbe};
    for size in [3, 96] {
        let fixture = actor_fixture("history-io", &["A"]);
        let root = &fixture.roots[0];
        let nested = root.join("Subsystem");
        std::fs::create_dir_all(&nested).unwrap();
        for n in 0..size {
            std::fs::write(nested.join(format!("{n}.xml")), b"one").unwrap();
        }
        let history = fixture.actor.project_history();
        let probe = RetainedReadProbe::watch(root);
        history.initialize();
        let initial = history.capture();
        let first = initial.tree("A").unwrap();
        let entries = probe.take();
        assert_eq!(
            entries
                .iter()
                .filter(|e| matches!(e, RetainedRead::Opened(_)))
                .count(),
            size
        );
        assert_eq!(
            entries
                .iter()
                .filter(|e| matches!(e, RetainedRead::Listed(_)))
                .count(),
            2
        );
        for _ in 0..3 {
            let same = history.capture();
            assert!(same
                .tree("A")
                .unwrap()
                .changes_since(&first.position)
                .unwrap()
                .next()
                .is_none());
        }
        assert!(probe.take().is_empty());
        let path = nested.join("1.xml");
        std::fs::write(&path, b"two").unwrap();
        // An event which has not arrived cannot be part of the cut.
        assert_eq!(
            history.capture().tree("A").unwrap().position,
            first.position
        );
        history.changed(&[path.clone(), path.clone()]);
        let next = history.capture();
        let change = next
            .tree("A")
            .unwrap()
            .changes_since(&first.position)
            .unwrap();
        assert_eq!(change.count(), 1);
        assert_eq!(
            probe.take(),
            [RetainedRead::Opened("Subsystem/1.xml".into())]
        );
        let mut expired = first.position.clone();
        expired.number = 0;
        assert!(next.tree("A").unwrap().changes_since(&expired).is_none());
        assert_eq!(next.tree("A").unwrap().entries().count(), size);
        assert!(probe.take().is_empty());
        history.changed(std::slice::from_ref(&nested));
        history.initialize();
        assert_eq!(
            probe
                .take()
                .iter()
                .filter(|e| matches!(e, RetainedRead::Listed(_)))
                .count(),
            1
        );
        assert_eq!(
            history.capture().tree("A").unwrap().position,
            next.tree("A").unwrap().position
        );
    }
}

#[test]
fn project_history_handles_late_atomic_replacement_and_recovers_after_loss() {
    use crate::platform::filesystem::retained_read_probe::{RetainedRead, RetainedReadProbe};
    let fixture = actor_fixture("history-replace", &["A", "B"]);
    let root = &fixture.roots[0];
    let path = root.join("Module.bsl");
    std::fs::write(&path, b"one").unwrap();
    let history = fixture.actor.project_history();
    history.initialize();
    let before = history.capture();
    let first = before.tree("A").unwrap();
    let probe = RetainedReadProbe::watch(root);
    let temp = root.join("Saved.bsl");
    std::fs::write(&temp, b"two").unwrap();
    std::fs::rename(&temp, &path).unwrap();
    // No watcher here. Delivery is controlled independently of the disk.
    assert_eq!(
        history.capture().tree("A").unwrap().position,
        first.position
    );
    assert!(probe.take().is_empty());
    history.changed(&[temp, path.clone()]);
    let after = history.capture();
    let next = after.tree("A").unwrap();
    assert_ne!(first.hash("Module.bsl"), next.hash("Module.bsl"));
    assert_eq!(next.changes_since(&first.position).unwrap().count(), 1);
    assert_eq!(probe.take(), [RetainedRead::Opened("Module.bsl".into())]);
    std::fs::write(&path, b"one").unwrap();
    assert_eq!(history.capture().tree("A").unwrap().position, next.position);
    history.lost();
    let lost = history.capture();
    assert!(lost.tree("A").is_none() && lost.tree("B").is_none());
    history.initialize();
    let restored = history.capture();
    assert_eq!(
        restored.tree("A").unwrap().hash("Module.bsl"),
        first.hash("Module.bsl")
    );
    for name in ["A", "B"] {
        assert_ne!(
            restored.tree(name).unwrap().position.epoch,
            after.tree(name).unwrap().position.epoch
        );
    }
}

#[test]
fn project_history_rejects_foreign_roots_and_excludes_service_files() {
    let fixture = actor_fixture("history-scope", &["src"]);
    let root = &fixture.roots[0];
    for file in [
        "Local/.gitignore",
        "Local/.gitattributes",
        ".git",
        "ConfigDumpInfo.xml",
        "Local/ConfigDumpInfo.xml.candidate-123",
        "Local/.v8-runner-dump-start-1",
        "tmp/Module.bsl",
        "Local/Ext/Module.bsl",
        "custom/Output.xml",
    ] {
        std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
        std::fs::write(root.join(file), b"one").unwrap();
    }
    let model = fixture.actor.project_history();
    let (tx, _rx) = std::sync::mpsc::sync_channel(1);
    model.start("profile".into(), tx, vec![root.join("custom")]);
    model.initialize();
    let cut = model.capture();
    assert_eq!(
        cut.tree("src")
            .unwrap()
            .entries()
            .map(|(k, _)| k)
            .collect::<Vec<_>>(),
        ["Local/Ext/Module.bsl"]
    );
    assert!(cut.resolve("src", "C:/foreign", "Push").is_err());
    assert!(cut.resolve("different", "C:/foreign", "Push").is_err());
}

#[test]
fn project_history_rechecks_a_replaced_root_even_without_a_notification() {
    let fixture = actor_fixture("history-replaced", &["src"]);
    let root = &fixture.roots[0];
    let model = fixture.actor.project_history();
    model.initialize();
    assert!(model.capture().tree("src").is_some());
    std::fs::rename(root, root.with_file_name("displaced")).unwrap();
    std::fs::create_dir_all(root).unwrap();
    assert!(model.capture().tree("src").is_none());
    assert!(
        !model.available(),
        "stale root can still retain this observer"
    );
}

#[test]
fn project_history_a_half_rename_never_publishes_a_half_move() {
    let fixture = actor_fixture("history-rename", &["A", "B"]);
    let old = fixture.roots[0].join("old.bsl");
    let new = fixture.roots[1].join("new.bsl");
    std::fs::write(&old, b"one").unwrap();
    let model = fixture.actor.project_history();
    model.initialize();
    let before = model.capture();
    let count = before.tree("A").unwrap().len();
    std::fs::rename(&old, &new).unwrap();
    model.rename_half(&[old], true);
    model.initialize();
    let during = model.capture();
    assert!(during.tree("A").is_none() && during.tree("B").is_none());
    model.rename_half(&[new], false);
    model.initialize();
    let after = model.capture();
    assert_eq!(after.tree("A").unwrap().len(), count - 1);
    assert!(after.tree("B").unwrap().hash("new.bsl").is_some());
    assert!(before.tree("A").unwrap().hash("old.bsl").is_some());
}

#[test]
fn project_history_replaces_an_expired_profile_and_a_failed_watcher() {
    let fixture = actor_fixture("history-rearm", &["src"]);
    let first = fixture.actor.project_history();
    let (tx, _rx) = std::sync::mpsc::sync_channel(1);
    first.start("a".into(), tx, vec![]);
    first.initialize();
    let next = fixture.actor.project_history_for(Some("b"));
    assert!(!Arc::ptr_eq(&first, &next));
    assert!(next.capture().tree("src").is_none());
    next.observe(|| None);
    let again = fixture.actor.project_history_for(Some("b"));
    assert!(!Arc::ptr_eq(&next, &again));
    again.initialize();
    assert_ne!(
        again.capture().tree("src").unwrap().position.epoch,
        first.capture().tree("src").unwrap().position.epoch
    );
    again.stop_observing();
    assert!(again.capture().tree("src").is_none());
}

#[test]
fn project_history_case_only_rename_has_one_spelling() {
    let fixture = actor_fixture("history-case", &["src"]);
    let old = fixture.roots[0].join("Old.bsl");
    let new = fixture.roots[0].join("old.bsl");
    std::fs::write(&old, b"one").unwrap();
    let model = fixture.actor.project_history();
    model.initialize();
    std::fs::rename(&old, &new).unwrap();
    model.rename_half(&[old], true);
    model.rename_half(&[new], false);
    let cut = model.capture();
    let tree = cut.tree("src").unwrap();
    assert!(tree.hash("Old.bsl").is_none());
    assert!(tree.hash("old.bsl").is_some());
}

#[test]
fn project_history_rename_absorbs_old_events_inside_moved_directory() {
    let fixture = actor_fixture("history-case-dir", &["src"]);
    let old = fixture.roots[0].join("Old");
    let new = fixture.roots[0].join("old");
    std::fs::create_dir_all(&old).unwrap();
    let model = fixture.actor.project_history();
    model.initialize();
    let child = old.join("x.bsl");
    std::fs::write(&child, b"one").unwrap();
    model.changed(&[child]);
    std::fs::rename(&old, &new).unwrap();
    model.rename_half(&[old], true);
    model.rename_half(&[new], false);
    let cut = model.capture();
    let tree = cut.tree("src").unwrap();
    assert!(tree.hash("Old/x.bsl").is_none());
    assert!(tree.hash("old/x.bsl").is_some());
}

#[test]
fn project_history_does_not_split_a_move_arriving_while_refreshing() {
    let f = actor_fixture("mid-refresh", &["A", "B"]);
    let a = f.roots[0].join("source.bsl");
    let b = f.roots[1].join("target.bsl");
    let neighbor = f.roots[0].join("other.bsl");
    std::fs::write(&a, b"first").unwrap();
    let h = f.actor.project_history();
    h.initialize();
    std::fs::write(&a, b"new").unwrap();
    std::fs::write(&neighbor, b"other").unwrap();
    h.changed(&[a.clone(), neighbor]);
    let during = h.capture_during(|| {
        std::fs::rename(&a, &b).unwrap();
        h.rename_half(&[a], true);
        h.rename_half(&[b], false);
    });
    if let Some(cut) = during {
        assert_ne!(
            cut.tree("A").unwrap().hash("source.bsl").is_some(),
            cut.tree("B").unwrap().hash("target.bsl").is_some()
        );
    }
    let after = h.capture();
    assert!(after.tree("A").unwrap().hash("other.bsl").is_some());
    assert!(after.tree("A").unwrap().hash("source.bsl").is_none());
    assert!(after.tree("B").unwrap().hash("target.bsl").is_some());
}

#[test]
fn project_history_unready_cut_still_checks_the_admitted_roots() {
    let f = actor_fixture("cold", &["A"]);
    let root = f.roots[0].to_string_lossy().replace('\\', "/");
    let h = f.actor.project_history();
    let check = |cut: crate::project_history::Cut| {
        assert!(matches!(cut.resolve("A", &root, "Push"), Ok(None)));
        assert!(cut.resolve("B", &root, "Push").is_err());
        assert!(cut.resolve("A", "other", "Push").is_err());
        assert!(cut.resolve("A", &root, "Build").is_err());
    };
    check(h.capture());
    h.initialize();
    h.capture_during(|| check(h.capture()));
    h.lost();
    check(h.capture());
}

#[test]
fn project_history_rebuilds_after_a_failed_scan_on_demand_without_a_new_event() {
    let f = actor_fixture("failed-scan", &["A"]);
    let h = f.actor.project_history();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    h.start("profile".into(), tx, vec![]);
    rx.try_recv().unwrap();
    h.initialize();
    assert!(h.capture().tree("A").is_some());

    // An unresolvable relative name makes the incremental scan fail on all hosts.
    h.changed(&[f.roots[0].join("bad/../Module.bsl")]);
    rx.try_recv().unwrap();
    h.initialize();
    assert!(rx.try_recv().is_err(), "a failure must not spin the worker");
    assert!(h.capture().tree("A").is_none());
    rx.try_recv().expect("one request for a background rebuild");
    h.initialize();
    assert!(h.capture().tree("A").is_some());
    assert!(rx.try_recv().is_err());
}

#[test]
fn project_history_requeues_a_second_event_for_the_same_path_during_refresh() {
    let f = actor_fixture("same-path-refresh", &["A"]);
    let path = f.roots[0].join("Module.bsl");
    let h = f.actor.project_history();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    h.start("profile".into(), tx, vec![]);
    rx.try_recv().unwrap();
    h.initialize();
    let before = h.capture();
    std::fs::write(&path, b"one").unwrap();
    h.changed(std::slice::from_ref(&path));
    rx.try_recv().unwrap();
    let during = h.capture_during(|| {
        std::fs::write(&path, b"two").unwrap();
        h.changed(std::slice::from_ref(&path));
    });
    assert!(during.is_none());
    rx.try_recv().unwrap();
    let after = h.capture();
    let mut delta = after
        .tree("A")
        .unwrap()
        .changes_since(&before.tree("A").unwrap().position)
        .unwrap();
    assert_eq!(
        delta.next(),
        Some((
            "Module.bsl",
            Some("64c5e5885a4b06010b3a0c20edb7900dd0311025")
        ))
    );
    assert_eq!(delta.next(), None);
}
