#![cfg(any(target_os = "linux", target_os = "macos"))]
use super::*;
use std::time::Duration;

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[test]
fn only_the_original_private_regular_startup_diagnostic_is_excluded_from_the_copy() {
    use crate::identity::STARTUP_FAILURE_FILE_NAME;
    let temp = tempfile::tempdir().unwrap();
    let parent = StateDirectory::open(&temp.path().canonicalize().unwrap()).unwrap();
    let provider = closure::directory(&parent, OsStr::new("provider")).unwrap();
    let copy = closure::directory(&parent, OsStr::new("copy")).unwrap();
    let core: CoreIdentity = "3".repeat(64).parse().unwrap();
    let state = crate::identity::DaemonStateDirectory::open(provider.path(), &core).unwrap();
    let source = StateDirectory::open(state.path()).unwrap();
    let cutoff = Instant::now() + Duration::from_secs(10);
    let empty = Closure::scan(&source, cutoff, None).unwrap();
    state
        .publish_startup_failure(7, "private startup message")
        .unwrap();
    assert_eq!(Closure::scan(&source, cutoff, None).unwrap(), empty);
    empty.copy_to(&source, &copy, cutoff, None).unwrap();
    assert!(!copy.path().join(STARTUP_FAILURE_FILE_NAME).exists());
    let name = state.path().join(STARTUP_FAILURE_FILE_NAME);
    let other = parent.path().join("another-file");
    std::fs::hard_link(&name, &other).unwrap();
    assert!(Closure::scan(&source, cutoff, None).is_err());
    std::fs::remove_file(&other).unwrap();
    std::fs::write(&name, b"unknown record").unwrap();
    assert!(Closure::scan(&source, cutoff, None).is_err());
    std::fs::rename(&name, &other).unwrap();
    std::os::unix::fs::symlink(&other, &name).unwrap();
    assert!(Closure::scan(&source, cutoff, None).is_err());
}

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[test]
fn a_live_receipt_without_retained_actor_keeps_its_original_readable_namespace() {
    use std::sync::Arc;
    use unica_execution::invocation::normalized_arguments_hash;
    use unica_execution::receipt_ledger::{
        canonical_v5_terminal_from_shared, OriginalCutoffDescriptor, ReceiptKey, ReceiptLedgerPort,
        ReceiptState, ReceiptTerminalOutcome, RequestIdentity, TaskCancellationReceipt,
        V5ToolIdentity,
    };
    use unica_execution::receipt_store::ReceiptLedgerStore;
    use unica_execution_contract::invocation::{DomainResult, InvocationId, SafeIdentityHash};
    let temp = tempfile::tempdir().unwrap();
    let parent = StateDirectory::open(&temp.path().canonicalize().unwrap()).unwrap();
    let provider = closure::directory(&parent, OsStr::new("provider")).unwrap();
    let vault = closure::directory(&parent, OsStr::new("vault")).unwrap();
    let core: CoreIdentity = "2".repeat(64).parse().unwrap();
    let state = crate::identity::DaemonStateDirectory::open(provider.path(), &core).unwrap();
    for name in [
        ".receipt-authority",
        "receipts",
        "tasks",
        "task-lifecycle-links",
    ] {
        state.create_private_subdirectory(name).unwrap();
    }
    let source = StateDirectory::open(state.path()).unwrap();
    let key = ReceiptKey::new(
        InvocationId::new(),
        TaskId::new(),
        RequestIdentity::new(
            core.digest().clone(),
            V5ToolIdentity::View,
            normalized_arguments_hash(&serde_json::Map::new()),
            request_scope_hash("original workspace").unwrap(),
        ),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    let now = epoch_ms().unwrap();
    let terminal = canonical_v5_terminal_from_shared(Arc::new(ReceiptTerminalOutcome::Completed {
        result: Box::new(DomainResult::success(
            "still available from the original daemon",
        )),
    }))
    .unwrap();
    let receipts = state.path().join("receipts");
    let old = ReceiptLedgerStore::open(receipts.clone()).unwrap();
    let reserved = old
        .reserve(
            key.clone(),
            OriginalCutoffDescriptor::new(now, 7_000).unwrap(),
            deadline,
        )
        .unwrap()
        .into_reservation()
        .unwrap();
    let promised = old
        .promise_task_unbound(&key, reserved.record_version(), now, 20_000, 100, deadline)
        .unwrap();
    let bound = old
        .bind_promised_task_actor(
            &key,
            promised.record_version(),
            SafeIdentityHash::from_sha256([7; 32]),
            deadline,
        )
        .unwrap();
    old.publish_receipt_backed_task_terminal(
        &key,
        TaskCancellationReceipt::PromisedActorBound(bound),
        now,
        terminal.clone(),
        deadline,
    )
    .unwrap();
    drop(old);
    let before = Closure::scan(&source, deadline, None).unwrap();
    let refusal = publish(&provider, &vault, &core, deadline, |_| Ok(false), None).unwrap_err();
    assert_eq!(refusal.kind(), io::ErrorKind::InvalidData);
    source.validate_named_identity().unwrap();
    assert_eq!(Closure::scan(&source, deadline, None).unwrap(), before);
    assert!(!vault.path().join("index-v1.json").exists());
    let mut old = ReceiptLedgerStore::open(receipts).unwrap();
    let ReceiptState::TaskTerminalReceiptBacked(available) = old
        .resolve_task(key.reserved_task_id(), deadline.into())
        .unwrap()
    else {
        panic!("old result is no longer readable")
    };
    assert_eq!(available.terminal(), &terminal);
}

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[test]
fn a_fenced_partial_copy_resumes_without_overwriting_unknown_bytes_or_publishing_early() {
    let temp = tempfile::tempdir().unwrap();
    let parent = StateDirectory::open(&temp.path().canonicalize().unwrap()).unwrap();
    let provider = closure::directory(&parent, OsStr::new("provider")).unwrap();
    let vault = closure::directory(&parent, OsStr::new("vault")).unwrap();
    let core: CoreIdentity = "1".repeat(64).parse().unwrap();
    let state = crate::identity::DaemonStateDirectory::open(provider.path(), &core).unwrap();
    for name in [
        ".receipt-authority",
        "receipts",
        "tasks",
        "task-lifecycle-links",
    ] {
        state.create_private_subdirectory(name).unwrap();
    }
    let source = StateDirectory::open(state.path()).unwrap();
    let receipts = source
        .retain_directory_child(OsStr::new("receipts"))
        .unwrap();
    let store =
        unica_execution::receipt_store::ReceiptLedgerStore::open_retained_directory(receipts)
            .unwrap();
    store.generation().unwrap();
    drop(store);
    let original_bytes = std::fs::read(source.path().join("receipts/generation")).unwrap();
    let origin = Origin {
        core: core.clone(),
        provider: provider.identity().stable_bytes(),
        source: source.identity().stable_bytes(),
        generation: Uuid::new_v4(),
    };
    let cutoff = Instant::now() + Duration::from_secs(10);
    let capacity = closure::directory(&source, OsStr::new("capacity-observation")).unwrap();
    publish_json(
        &capacity,
        "snapshot-v1.json",
        &serde_json::json!({"schemaVersion":99}),
        PublishMode::CreateNew,
    )
    .unwrap();
    let unknown = capacity
        .retain_regular_child(OsStr::new("snapshot-v1.json"))
        .unwrap();
    publish_json(
        &vault,
        &format!("origin-{core}.json"),
        &origin,
        PublishMode::CreateNew,
    )
    .unwrap();
    super::FAIL_SYNC.with(|fault| fault.set(Some(vault.identity())));
    let failure = publish(&provider, &vault, &core, cutoff, |_| Ok(true), None).unwrap_err();
    super::FAIL_SYNC.with(|fault| fault.set(None));
    assert_eq!(failure.kind(), io::ErrorKind::Other);
    source.validate_named_identity().unwrap();
    assert!(!vault.path().join("index-v1.json").exists());
    let refused = publish(&provider, &vault, &core, cutoff, |_| Ok(false), None).unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        refused.to_string(),
        "unsupported capacity observation in legacy history"
    );
    source.validate_named_identity().unwrap();
    assert!(!vault.path().join("index-v1.json").exists());
    unknown.remove_named_identity().unwrap();
    let generation = closure::directory(
        &vault,
        OsStr::new(&format!("archive-{}", origin.generation)),
    )
    .unwrap();
    let raw = closure::directory(&generation, OsStr::new("raw")).unwrap();
    let copied = closure::directory(&raw, OsStr::new("receipts")).unwrap();
    let temporary = OsStr::new(".stage.generation");
    // Leave the same private stage a real interrupted copy would leave.
    let interrupt = |bytes: &[u8]| {
        use std::os::unix::fs::PermissionsExt;
        let mut stage = Stage::create(&copied, temporary).unwrap();
        stage.write_all(bytes).unwrap();
        drop(stage.seal().unwrap());
        let staged = copied.retain_regular_child(temporary).unwrap();
        let reader = staged.open_named_identity_for_read().unwrap();
        reader.verify_owner_only().unwrap();
        assert_eq!(
            reader.metadata().unwrap().permissions().mode() & 0o7777,
            0o600
        );
        staged
    };
    assert!(original_bytes.len() > 1);
    let different = [original_bytes[0] ^ 1];
    let wrong = interrupt(&different);
    let refused = publish(&provider, &vault, &core, cutoff, |_| Ok(false), None).unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        refused.to_string(),
        "unknown bytes in an interrupted archive stage"
    );
    wrong.validate_named_identity().unwrap();
    assert_eq!(wrong.read_bounded(1).unwrap(), different);
    assert!(state.path().is_file(), "the original name remains fenced");
    assert!(!vault.path().join("index-v1.json").exists());
    wrong.remove_named_identity().unwrap();
    let matching = interrupt(&original_bytes[..1]);
    publish(&provider, &vault, &core, cutoff, |_| Ok(false), None).unwrap();
    assert_eq!(
        copied.retain_regular_child(temporary).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert_eq!(matching.hard_link_count().unwrap(), 0);
    let (index, id, _) = load::<Index>(&vault, "index-v1.json", cutoff).unwrap();
    assert_eq!(index.archives.len(), 1);
    assert_eq!(index.archives[0].origin, origin);
    assert!(index.routes.is_empty());
    let (manifest, _, digest) = load::<Manifest>(&generation, "manifest.json", cutoff).unwrap();
    assert_eq!(manifest.digest().unwrap(), digest);
    assert_eq!(manifest.raw, Closure::scan(&raw, cutoff, None).unwrap());
    assert!(
        legacy_fence::verify_committed_marker(&provider, &origin.fence_request(), &digest).is_ok()
    );
    publish(&provider, &vault, &core, cutoff, |_| Ok(false), None).unwrap();
    assert_eq!(
        load::<Index>(&vault, "index-v1.json", cutoff).unwrap().1,
        id
    );
    let record = copied
        .retain_regular_child(OsStr::new("generation"))
        .unwrap();
    let expected = record.read_bounded(32).unwrap();
    assert_eq!(expected, original_bytes);
    manifest.raw.verify_related(&raw, cutoff).unwrap();
    std::fs::write(copied.path().join("generation"), b"").unwrap();
    assert!(manifest.raw.verify_related(&raw, cutoff).is_err());
}
