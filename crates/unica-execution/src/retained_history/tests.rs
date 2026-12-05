use super::*;
use crate::invocation::normalized_arguments_hash;
use crate::invocation_store::EpochMillisClock;
use crate::invocation_store_v5::{
    InvocationStoreV5, NewV5InvocationRecord, V5StartWorkingOutcome, V5TaskIdentity,
    V5TerminalPublication,
};
use crate::lifecycle_link_store::TaskLifecycleLinkStoreV5;
use crate::receipt_ledger::{
    receipt_key_digest, request_scope_hash, AttemptPhase, ClosedTerminalStatus,
    OriginalCutoffDescriptor, ReceiptLedgerPort, ReceiptTaskProjection, RequestIdentity,
    TaskCancellationReceipt, TaskLinkReference, V5ToolIdentity,
};
use crate::receipt_store::ReceiptLedgerStore;
use crate::task_store::FileInvocationStoreV5;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use unica_execution_contract::invocation::{DomainResult, InvocationId, NormalizedArgumentsHash};
use unica_work_control::provider_deadline::ProviderDeadline;
use unica_workspace::state_fs::create_state_directory_child;

const CREATED: u64 = 1_000;
const WORKING: u64 = 2_000;
const TERMINAL: u64 = 3_000;
const TTL: u64 = 20_000;
const POLL: u64 = 100;
const TASK: &str = "92929292-9292-4292-8292-929292929292";
const INVOCATION: &str = "79797979-7979-4797-8797-797979797979";

struct TestClock;

impl EpochMillisClock for TestClock {
    fn now_epoch_millis(&self) -> u64 {
        WORKING
    }
}

fn deadline() -> ProviderDeadline {
    ProviderDeadline::new(Instant::now() + Duration::from_secs(10))
}

struct Fixture {
    _temp: tempfile::TempDir,
    root: StateDirectory,
    key: ReceiptKey,
    actor: SafeIdentityHash,
    namespace: String,
    manifest_digest: ArtifactSha256,
    terminal: crate::receipt_ledger::V5CanonicalTerminal,
    witness: Option<V5ArchivedTaskWitness>,
}

impl Fixture {
    fn new(
        origin: u8,
        summary: &str,
        tool: V5ToolIdentity,
        arguments: &serde_json::Map<String, serde_json::Value>,
    ) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let parent = StateDirectory::open(&temp.path().canonicalize().unwrap()).unwrap();
        let archive = OsStr::new("archive");
        drop(
            create_state_directory_child(&parent.open_retained_handle().unwrap(), archive).unwrap(),
        );
        let root = parent.retain_directory_child(archive).unwrap();
        let root_handle = root.open_retained_handle().unwrap();
        for name in ["receipts", "tasks", "task-lifecycle-links"] {
            drop(create_state_directory_child(&root_handle, OsStr::new(name)).unwrap());
        }
        drop(ReceiptLedgerStore::open(root.path().join("receipts")).unwrap());
        let core = CoreIdentityDigest::from_sha256([origin; 32]);
        let namespace = format!("daemon-p5-{}", core.as_str());
        let key = ReceiptKey::new(
            InvocationId::from_str(INVOCATION).unwrap(),
            TaskId::from_str(TASK).unwrap(),
            RequestIdentity::new(
                core,
                tool,
                normalized_arguments_hash(arguments),
                request_scope_hash("original workspace").unwrap(),
            ),
        );
        let result = Box::new(DomainResult::success(summary));
        let terminal =
            canonical_v5_terminal_from_shared(Arc::new(ReceiptTerminalOutcome::Completed {
                result,
            }))
            .unwrap();
        Self {
            _temp: temp,
            root,
            key,
            actor: SafeIdentityHash::from_sha256([7; 32]),
            namespace,
            manifest_digest: ArtifactSha256::from_str(&format!("{origin:02x}").repeat(32)).unwrap(),
            terminal,
            witness: None,
        }
    }

    fn materialized(origin: u8, summary: &str) -> Self {
        let arguments = serde_json::json!({
            "op": "make",
            "args": { "output": "qa.cf" },
            "dryRun": false,
        });
        let mut fixture = Self::new(
            origin,
            summary,
            V5ToolIdentity::Run,
            arguments.as_object().unwrap(),
        );
        let key = &fixture.key;
        let task_id = key.reserved_task_id();
        let invocation = key.invocation_id();
        let digest = receipt_key_digest(key);
        let (store, _) = FileInvocationStoreV5::open_retained_directory_inspect_only(
            fixture
                .root
                .retain_directory_child(OsStr::new("tasks"))
                .unwrap(),
            Arc::new(TestClock),
            deadline(),
        )
        .unwrap();
        let identity = V5TaskIdentity::new(task_id, invocation, digest.clone());
        let stored = store
            .create_exact(
                NewV5InvocationRecord::new(
                    identity.clone(),
                    key.tool(),
                    key.normalized_arguments_hash().clone(),
                    fixture.actor.clone(),
                    POLL,
                    TTL,
                )
                .with_initial_epoch_ms(CREATED),
                deadline(),
            )
            .unwrap();
        let link = TaskLinkReference::new(digest, task_id, invocation, fixture.actor.clone());
        let links = TaskLifecycleLinkStoreV5::open(
            fixture.root.path().join("task-lifecycle-links"),
            deadline(),
        )
        .unwrap();
        let reservation = links
            .reserve_task_link(key.clone(), link, deadline())
            .unwrap();
        let queued =
            ReceiptTaskProjection::new(task_id, invocation, CREATED, CREATED, TTL, POLL, 1)
                .unwrap();
        let bound = links
            .materialize_task_bound(
                &reservation,
                queued,
                1,
                CREATED,
                AttemptPhase::NotBegun,
                deadline(),
            )
            .unwrap();
        let V5StartWorkingOutcome::Started(working) = store
            .start_working_if_not_cancel_requested(&identity, stored.version, deadline())
            .unwrap()
        else {
            panic!("fixture did not start its stored Task");
        };
        let bound = links
            .mark_task_bound_begun(&bound, working.version, WORKING, deadline())
            .unwrap();
        let terminal = store
            .publish_terminal_exact(
                &identity,
                working.version,
                V5TerminalPublication::Completed {
                    terminal_epoch_ms: TERMINAL,
                    terminal_digest: fixture.terminal.digest().clone(),
                    result: Box::new(DomainResult::success(summary)),
                },
                deadline(),
            )
            .unwrap();
        let result = ReceiptTaskProjection::new(
            task_id,
            invocation,
            CREATED,
            TERMINAL,
            TTL,
            POLL,
            terminal.version,
        )
        .unwrap();
        links
            .publish_task_terminal_bound(
                &bound,
                result,
                terminal.version,
                ClosedTerminalStatus::Completed,
                fixture.terminal.digest().clone(),
                TERMINAL,
                deadline(),
            )
            .unwrap();
        drop(links);
        drop(store);
        fixture.record_witness();
        fixture
    }

    fn receipt_backed(origin: u8, summary: &str) -> Self {
        let mut fixture = Self::new(
            origin,
            summary,
            V5ToolIdentity::View,
            &serde_json::Map::new(),
        );
        fixture.store_receipt_backed(&fixture.key);
        fixture.record_witness();
        fixture
    }

    fn store_receipt_backed(&self, key: &ReceiptKey) {
        let ledger = ReceiptLedgerStore::open(self.root.path().join("receipts")).unwrap();
        let cutoff = OriginalCutoffDescriptor::new(CREATED, 7_000).unwrap();
        let reserved = ledger
            .reserve(
                key.clone(),
                cutoff,
                Instant::now() + Duration::from_secs(10),
            )
            .unwrap()
            .into_reservation()
            .unwrap();
        let promised = ledger
            .promise_task_unbound(
                key,
                reserved.record_version(),
                CREATED,
                TTL,
                POLL,
                Instant::now() + Duration::from_secs(10),
            )
            .unwrap();
        let bound = ledger
            .bind_promised_task_actor(
                key,
                promised.record_version(),
                self.actor.clone(),
                Instant::now() + Duration::from_secs(10),
            )
            .unwrap();
        ledger
            .publish_receipt_backed_task_terminal(
                key,
                TaskCancellationReceipt::PromisedActorBound(bound),
                TERMINAL,
                self.terminal.clone(),
                Instant::now() + Duration::from_secs(10),
            )
            .unwrap();
    }

    fn record_witness(&mut self) {
        self.witness = Some(
            self.inspect_origin()
                .unwrap()
                .into_iter()
                .find(|entry| entry.key == self.key)
                .unwrap()
                .witness,
        );
    }

    fn inspect_origin(&self) -> Result<Vec<V5ArchivedTaskEntry>, V5ArchiveReadError> {
        inspect_v5_archive_origin(
            &self.root,
            self.key.core_identity_digest(),
            Instant::now() + Duration::from_secs(10),
        )
    }

    fn archive(&self) -> SealedV5Archive<'_> {
        SealedV5Archive {
            root: &self.root,
            identity: V5ArchiveIdentity {
                origin_core: self.key.core_identity_digest(),
                namespace: &self.namespace,
                manifest_digest: &self.manifest_digest,
                codec: V5_RETAINED_TASK_CODEC,
            },
        }
    }

    fn handle(&self) -> V5LegacyTaskHandle<'_> {
        V5LegacyTaskHandle {
            archive: self.archive().identity,
            key: &self.key,
            witness: self.witness.as_ref().unwrap(),
        }
    }

    fn request(&self) -> V5ArchiveReadRequest<'_> {
        V5ArchiveReadRequest {
            task_id: self.key.reserved_task_id(),
            request_scope: self.key.request_scope_hash(),
            now_epoch_ms: TERMINAL + 1,
            cutoff: Instant::now() + Duration::from_secs(10),
        }
    }

    fn task_path(&self) -> PathBuf {
        self.root.path().join("tasks").join(format!("{TASK}.json"))
    }
}

fn directory_bytes(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn capture(dir: &Path, root: &Path, result: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(root).unwrap().into();
            if path.is_dir() {
                result.insert(relative, None);
                capture(&path, root, result);
            } else {
                result.insert(relative, Some(fs::read(&path).unwrap()));
            }
        }
    }
    let mut result = BTreeMap::new();
    capture(root, root, &mut result);
    result
}

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[test]
fn reads_the_original_run_result_at_its_scope_without_changing_archived_bytes() {
    let fixture = Fixture::materialized(10, "original result");
    assert_eq!(fixture.key.tool(), V5ToolIdentity::Run);
    let before = directory_bytes(fixture.root.path());
    let request_scope = request_scope_hash("original workspace").unwrap();
    let request = V5ArchiveReadRequest {
        request_scope: &request_scope,
        ..fixture.request()
    };
    let result = read_sealed_v5_task(&fixture.archive(), &fixture.handle(), request).unwrap();
    let V5DaemonTaskSnapshot::Completed {
        task_id,
        invocation_id,
        receipt_key_digest: key_digest,
        terminal_digest,
        result,
        ..
    } = result
    else {
        panic!("expected the original completed Task");
    };
    assert_eq!(task_id.to_string(), TASK);
    assert_eq!(invocation_id.to_string(), INVOCATION);
    assert_eq!(key_digest, receipt_key_digest(&fixture.key));
    assert_eq!(&terminal_digest, fixture.terminal.digest());
    assert_eq!(result.summary, "original result");
    assert_eq!(directory_bytes(fixture.root.path()), before);
}

#[test]
fn refuses_a_replaced_payload_even_when_the_stored_digest_remains() {
    let fixture = Fixture::materialized(11, "original result");
    let path = fixture.task_path();
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["task"]["result"]["summary"] = serde_json::json!("replaced payload");
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(matches!(
        read_sealed_v5_task(&fixture.archive(), &fixture.handle(), fixture.request()),
        Err(V5ArchiveReadError::InvalidHistory)
    ));
}

#[test]
fn an_unknown_task_schema_is_neither_repaired_nor_read_as_v5() {
    let fixture = Fixture::materialized(17, "unreadable history");
    let path = fixture.task_path();
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["schemaVersion"] = serde_json::json!(999);
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    let before = directory_bytes(fixture.root.path());
    assert!(matches!(
        read_sealed_v5_task(&fixture.archive(), &fixture.handle(), fixture.request()),
        Err(V5ArchiveReadError::InvalidHistory)
    ));
    assert_eq!(directory_bytes(fixture.root.path()), before);
}

#[test]
fn refuses_unsupported_codec_wrong_scope_and_stale_manifest() {
    let fixture = Fixture::materialized(12, "private");
    let mut archive = fixture.archive();
    archive.identity.codec = "unknown archive codec";
    assert!(matches!(
        read_sealed_v5_task(&archive, &fixture.handle(), fixture.request()),
        Err(V5ArchiveReadError::UnsupportedCodec)
    ));

    let scope = request_scope_hash("different workspace").unwrap();
    let mut request = fixture.request();
    request.request_scope = &scope;
    assert!(matches!(
        read_sealed_v5_task(&fixture.archive(), &fixture.handle(), request),
        Err(V5ArchiveReadError::ScopeMismatch)
    ));

    let mut archive = fixture.archive();
    let digest = ArtifactSha256::from_str(&"99".repeat(32)).unwrap();
    archive.identity.manifest_digest = &digest;
    assert!(matches!(
        read_sealed_v5_task(&archive, &fixture.handle(), fixture.request()),
        Err(V5ArchiveReadError::IdentityMismatch)
    ));
}

#[test]
fn rejects_a_replaced_historical_run_actor_despite_the_original_request_scope() {
    let fixture = Fixture::materialized(22, "original result");
    let before = directory_bytes(fixture.root.path());
    let mut handle = fixture.handle();
    let mut witness = handle.witness.clone();
    witness.source_actor = Some(SafeIdentityHash::from_sha256([44; 32]));
    handle.witness = &witness;
    assert!(matches!(
        read_sealed_v5_task(&fixture.archive(), &handle, fixture.request()),
        Err(V5ArchiveReadError::InvalidHistory)
    ));
    assert_eq!(directory_bytes(fixture.root.path()), before);
}

#[test]
fn the_same_task_id_in_two_origins_does_not_authorize_cross_archive_reading() {
    let original = Fixture::materialized(13, "archive A");
    let other = Fixture::materialized(14, "archive B");
    assert_eq!(
        original.key.reserved_task_id(),
        other.key.reserved_task_id()
    );
    assert!(matches!(
        read_sealed_v5_task(&other.archive(), &original.handle(), original.request()),
        Err(V5ArchiveReadError::IdentityMismatch)
    ));

    let mut archive = other.archive();
    archive.identity = original.archive().identity;
    assert!(matches!(
        read_sealed_v5_task(&archive, &original.handle(), original.request()),
        Err(V5ArchiveReadError::InvalidHistory)
    ));
}

#[test]
fn a_receipt_backed_terminal_requires_the_original_actor_from_sealed_history() {
    let fixture = Fixture::receipt_backed(15, "receipt-backed result");
    let before = directory_bytes(fixture.root.path());
    let mut handle = fixture.handle();
    assert!(handle.witness.source_actor.is_none());
    assert!(matches!(
        read_sealed_v5_task(&fixture.archive(), &handle, fixture.request()),
        Err(V5ArchiveReadError::UnsupportedAuthority)
    ));
    // The sealing fixture retains the original preimage of actor binding.
    let mut witness = handle.witness.clone();
    witness.source_actor = Some(fixture.actor.clone());
    handle.witness = &witness;
    let snapshot = read_sealed_v5_task(&fixture.archive(), &handle, fixture.request()).unwrap();
    assert_eq!(
        snapshot.completed_result().unwrap().summary,
        "receipt-backed result"
    );
    assert_eq!(directory_bytes(fixture.root.path()), before);
}

#[test]
fn unreadable_receipt_blocks_sealing_until_its_original_expiry() {
    let fixture = Fixture::receipt_backed(23, "retained in the original ledger");
    let handle = fixture.handle();
    let mut request = fixture.request();
    request.now_epoch_ms = TERMINAL + TTL;
    assert!(handle
        .witness
        .promises_unreadable_payload_at(request.now_epoch_ms - 1));
    assert!(!handle
        .witness
        .promises_unreadable_payload_at(request.now_epoch_ms));
    assert!(matches!(
        read_sealed_v5_task(&fixture.archive(), &handle, request),
        Err(V5ArchiveReadError::Expired)
    ));

    let mut ledger = ReceiptLedgerStore::open(fixture.root.path().join("receipts")).unwrap();
    let live = ledger
        .resolve_task(
            fixture.key.reserved_task_id(),
            fixture.request().cutoff.into(),
        )
        .unwrap();
    let result = receipt_state_task_snapshot(live).unwrap();
    assert_eq!(result.task_id(), fixture.key.reserved_task_id());
    assert_eq!(
        result.completed_result().unwrap().summary,
        "retained in the original ledger"
    );
}

/// rule: INV.RUNTIME.TIMERS-PRESERVE-WORK
#[test]
fn expired_observation_leaves_the_stored_result_available_to_the_next_reader() {
    let fixture = Fixture::materialized(16, "retained after observer timeout");
    let before = directory_bytes(fixture.root.path());
    let mut request = fixture.request();
    request.cutoff = Instant::now();
    assert_eq!(
        inspect_v5_archive_origin(
            &fixture.root,
            fixture.key.core_identity_digest(),
            request.cutoff
        ),
        Err(V5ArchiveReadError::DeadlineExceeded),
    );
    assert!(matches!(
        read_sealed_v5_task(&fixture.archive(), &fixture.handle(), request),
        Err(V5ArchiveReadError::DeadlineExceeded),
    ));

    let entries = fixture.inspect_origin().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].key, fixture.key);
    let observed =
        read_sealed_v5_task(&fixture.archive(), &fixture.handle(), fixture.request()).unwrap();
    assert_eq!(
        observed.completed_result().unwrap().summary,
        "retained after observer timeout"
    );
    assert_eq!(directory_bytes(fixture.root.path()), before);
}

#[test]
fn observing_an_expired_task_does_not_retire_it() {
    let fixture = Fixture::materialized(16, "retained but expired");
    let before = directory_bytes(fixture.root.path());
    let mut request = fixture.request();
    request.now_epoch_ms = TERMINAL + TTL;
    assert!(matches!(
        read_sealed_v5_task(&fixture.archive(), &fixture.handle(), request),
        Err(V5ArchiveReadError::Expired)
    ));
    assert_eq!(directory_bytes(fixture.root.path()), before);
}

#[test]
fn a_terminal_link_without_its_exact_record_does_not_reconstruct_a_result() {
    let fixture = Fixture::materialized(19, "missing committed result bytes");
    fs::remove_file(fixture.task_path()).unwrap();
    let before = directory_bytes(fixture.root.path());
    assert!(matches!(
        read_sealed_v5_task(&fixture.archive(), &fixture.handle(), fixture.request()),
        Err(V5ArchiveReadError::IncompleteHistory)
    ));
    assert_eq!(directory_bytes(fixture.root.path()), before);
}

#[test]
fn a_durable_retirement_fence_does_not_reexpose_the_task_payload() {
    let mut fixture = Fixture::materialized(18, "retired payload");
    let links = TaskLifecycleLinkStoreV5::open(
        fixture.root.path().join("task-lifecycle-links"),
        deadline(),
    )
    .unwrap();
    let terminal = links
        .read_by_task_id(fixture.key.reserved_task_id(), deadline())
        .unwrap();
    let TaskLifecycleLinkRecord::TaskTerminalBound(terminal) = terminal else {
        panic!("expected the terminal fixture link");
    };
    links
        .begin_task_retirement(&terminal, 64, 64, deadline())
        .unwrap();
    drop(links);
    fixture.record_witness();
    let before = directory_bytes(fixture.root.path());
    assert!(fixture.task_path().is_file());
    assert!(matches!(
        read_sealed_v5_task(&fixture.archive(), &fixture.handle(), fixture.request()),
        Err(V5ArchiveReadError::Expired)
    ));
    assert_eq!(directory_bytes(fixture.root.path()), before);
}

#[test]
fn one_origin_inspection_returns_distinct_complete_keys_from_both_stores() {
    let fixture = Fixture::materialized(20, "indexed result");
    let second = ReceiptKey::new(
        InvocationId::new(),
        TaskId::new(),
        fixture.key.request_identity(),
    );
    fixture.store_receipt_backed(&second);
    let before = directory_bytes(fixture.root.path());
    let entries = fixture.inspect_origin().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().any(|entry| {
        entry.key == fixture.key && Some(&entry.witness) == fixture.witness.as_ref()
    }));
    assert!(entries.iter().any(|entry| {
        entry.key == second
            && entry.witness.source_actor.is_none()
            && matches!(
                entry.witness.storage,
                V5ArchivedTaskStorage::ReceiptLedger { .. }
            )
    }));
    assert_eq!(fixture.inspect_origin().unwrap(), entries);
    assert_eq!(directory_bytes(fixture.root.path()), before);
}

#[test]
fn a_begun_mutation_prevents_sealing_even_with_another_proven_terminal() {
    let fixture = Fixture::materialized(21, "indexed result");
    let mutation = ReceiptKey::new(
        InvocationId::new(),
        TaskId::new(),
        RequestIdentity::new(
            fixture.key.core_identity_digest().clone(),
            V5ToolIdentity::Run,
            NormalizedArgumentsHash::from_sha256([20; 32]),
            fixture.key.request_scope_hash().clone(),
        ),
    );
    let ledger = ReceiptLedgerStore::open(fixture.root.path().join("receipts")).unwrap();
    let cutoff = Instant::now() + Duration::from_secs(10);
    let reservation = ledger
        .reserve(
            mutation.clone(),
            OriginalCutoffDescriptor::new(CREATED, 7_000).unwrap(),
            cutoff,
        )
        .unwrap()
        .into_reservation()
        .unwrap();
    let bound = ledger
        .bind_reserved_actor(
            &mutation,
            reservation.record_version(),
            fixture.actor.clone(),
            cutoff,
        )
        .unwrap();
    ledger
        .mark_reserved_begun(&mutation, bound.record_version(), cutoff)
        .unwrap();
    drop(ledger);
    let before = directory_bytes(fixture.root.path());
    assert_eq!(
        fixture.inspect_origin(),
        Err(V5ArchiveReadError::IncompleteHistory)
    );
    assert_eq!(directory_bytes(fixture.root.path()), before);
}
