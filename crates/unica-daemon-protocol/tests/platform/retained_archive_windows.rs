#![cfg(windows)]

use super::*;
use crate::identity::{CoreIdentity, DaemonStateDirectory};
use crate::retained_archive::{closure, publish, Index};
use std::time::Duration;
use unica_execution::receipt_store::ReceiptLedgerStore;

struct OriginFixture<'a> {
    provider: &'a StateDirectory,
    name: String,
    id: FileIdentity,
}

impl Drop for OriginFixture<'_> {
    fn drop(&mut self) {
        if let Err(error) = state_fs::restore_in_place_history_fixture(
            self.provider,
            OsStr::new(&self.name),
            self.id,
        ) {
            if std::thread::panicking() {
                eprintln!("restore isolated archive origin: {error}");
            } else {
                panic!("restore isolated archive origin: {error}");
            }
        }
    }
}

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[test]
fn a_closed_windows_origin_resumes_from_its_durable_intent_without_reopening() {
    let temporary = tempfile::tempdir().unwrap();
    let directory = StateDirectory::open(&temporary.path().canonicalize().unwrap()).unwrap();
    let provider = closure::directory(&directory, OsStr::new("provider")).unwrap();
    let vault = closure::directory(&directory, OsStr::new("vault")).unwrap();
    let core: CoreIdentity = "7".repeat(64).parse().unwrap();
    let old = DaemonStateDirectory::open(provider.path(), &core).unwrap();
    drop(old.try_spawn_lock().unwrap().unwrap());
    for (directory, lock) in [
        (".receipt-authority", ".receipt-authority.lock"),
        ("tasks", ".task-store-v5.lock"),
        ("task-lifecycle-links", ".task-lifecycle-link-v5.lock"),
    ] {
        drop(old.create_private_subdirectory(directory).unwrap());
        let directory =
            state_fs::open_state_directory_nofollow(&old.path().join(directory)).unwrap();
        drop(state_fs::open_state_ownership_lock(&directory, OsStr::new(lock)).unwrap());
    }
    drop(old.create_private_subdirectory("receipts").unwrap());
    let source = StateDirectory::open(old.path()).unwrap();
    let receipts = source
        .retain_directory_child(OsStr::new("receipts"))
        .unwrap();
    let store = ReceiptLedgerStore::open_retained_directory(receipts).unwrap();
    store.generation().unwrap();
    drop(store);
    let origin = Origin {
        core: core.clone(),
        provider: provider.identity().stable_bytes(),
        source: source.identity().stable_bytes(),
        generation: Uuid::new_v4(),
    };
    let restore = OriginFixture {
        provider: &provider,
        name: format!("daemon-p5-{core}"),
        id: source.identity(),
    };
    drop((source, old));
    let cutoff = Instant::now() + Duration::from_secs(15);
    let intent = format!("origin-{core}.json");
    let identity = publish_json(&vault, &intent, &origin, PublishMode::CreateNew).unwrap();
    sync_intent(&vault, &intent, identity).unwrap();
    let manifest = prepare_archive(
        &provider,
        &vault,
        origin.clone(),
        identity,
        cutoff,
        |origin, source| Manifest::inspect(source, origin, cutoff),
    )
    .unwrap();
    let archive = vault.path().join(generation_name(&origin));
    let prepared_intent = archive.join(INTENT);
    let saved = std::fs::read(&prepared_intent).unwrap();
    assert_eq!(
        state_fs::observe_in_place_history_origin(&provider, OsStr::new(&restore.name)).unwrap(),
        (restore.id, true)
    );
    let index = vault.path().join("index-v1.json");
    assert!(!index.exists());
    assert!(DaemonStateDirectory::open(provider.path(), &core).is_err());

    // A replaced intent never unlocks the old namespace or publishes.
    std::fs::write(&prepared_intent, b"{}").unwrap();
    assert!(publish(
        &provider,
        &vault,
        &core,
        cutoff,
        |_| panic!("legacy source was reopened"),
        None
    )
    .is_err());
    assert!(!index.exists());
    assert!(DaemonStateDirectory::open(provider.path(), &core).is_err());

    std::fs::write(&prepared_intent, &saved).unwrap();
    publish(
        &provider,
        &vault,
        &core,
        cutoff,
        |_| panic!("legacy source was reopened"),
        None,
    )
    .unwrap();
    let (published, _, _) = load::<Index>(&vault, "index-v1.json", cutoff).unwrap();
    assert_eq!(published.archives.len(), 1);
    assert_eq!(published.archives[0].origin, origin);
    assert_eq!(published.archives[0].digest, manifest.digest().unwrap());
    assert!(DaemonStateDirectory::open(provider.path(), &core).is_err());
}
