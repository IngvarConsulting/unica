#![cfg(any(target_os = "linux", target_os = "macos"))]
use super::*;
use std::time::Duration;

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
    let unknown = capacity
        .create_regular_child_atomically(
            OsStr::new(".stage.probe"),
            OsStr::new("snapshot-v1.json"),
            br#"{"schemaVersion":99}"#,
        )
        .unwrap();
    publish_json(
        &vault,
        &format!("origin-{core}.json"),
        &origin,
        PublishMode::CreateNew,
    )
    .unwrap();
    assert!(publish(&provider, &vault, &core, cutoff, |_| Ok(false)).is_err());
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
    copied
        .create_regular_child_atomically(OsStr::new(".stage.probe"), temporary, b"foreign")
        .unwrap();
    assert!(publish(&provider, &vault, &core, cutoff, |_| Ok(false)).is_err());
    let wrong = copied.retain_regular_child(temporary).unwrap();
    assert_eq!(wrong.read_bounded(7).unwrap(), b"foreign");
    assert!(state.path().is_file(), "the original name remains fenced");
    assert!(!vault.path().join("index-v1.json").exists());
    wrong.remove_named_identity().unwrap();
    copied
        .create_regular_child_atomically(
            OsStr::new(".stage.probe"),
            temporary,
            &original_bytes[..1],
        )
        .unwrap();
    publish(&provider, &vault, &core, cutoff, |_| Ok(false)).unwrap();
    let (index, id, _) = load::<Index>(&vault, "index-v1.json", cutoff).unwrap();
    assert_eq!(index.archives.len(), 1);
    assert_eq!(index.archives[0].origin, origin);
    assert!(index.routes.is_empty());
    let (manifest, _, digest) = load::<Manifest>(&generation, "manifest.json", cutoff).unwrap();
    assert_eq!(manifest.digest().unwrap(), digest);
    assert_eq!(manifest.raw, Closure::scan(&raw, cutoff).unwrap());
    assert!(
        legacy_fence::verify_committed_marker(&provider, &origin.fence_request(), &digest).is_ok()
    );
    publish(&provider, &vault, &core, cutoff, |_| Ok(false)).unwrap();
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
