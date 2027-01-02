#[cfg(feature = "receipt-ledger-test-support")]
use crate::receipt_ledger::RequestIdentity;
use crate::receipt_ledger::{
    receipt_key_digest, AcknowledgedTombstoneReceipt, ArtifactSha256, AttemptPhase,
    CancelReservedReceipt, CancelResolution, CommittedDirectPublication,
    DirectTerminalUnackedReceipt, HandoffTerminalStage, OriginalCutoffDescriptor,
    ProvenTaskLinkCapacity, ProvisionalTaskStatus, ReceiptKey, ReceiptKeyDigest,
    ReceiptLedgerError, ReceiptLedgerPort, ReceiptRecordHeader, ReceiptState,
    ReceiptTaskProjection, ReceiptTerminalOutcome, ReceiptVersion, ReserveOutcome, ReservedPhase,
    ReservedReceipt, StagedCapacityFallbackCase, StagedTaskPublicationCase,
    StagedTerminalTransferCertificate, TaskBoundReceipt, TaskCancellationReceipt,
    TaskHandoffActorBoundReceipt, TaskLinkDigest, TaskLinkReference, TaskPromisedActorBoundReceipt,
    TaskPromisedUnboundReceipt, TaskReceiptOwnedActorBoundReceipt, TaskTerminalBoundReceipt,
    TaskTerminalReceiptBackedReceipt, TerminalDigest, V5CanonicalTerminal,
    ACKNOWLEDGED_TOMBSTONE_TTL_MS, DIRECT_TERMINAL_RETENTION_MS, LEGACY_CANCEL_RESERVATION_TTL_MS,
    MAX_ACKNOWLEDGED_TOMBSTONE_BYTES, MAX_RECEIPT_ENTITLEMENT_BYTES,
    MAX_TASK_LIFECYCLE_LINK_RECORD_BYTES,
};
use crate::receipt_ledger::{
    ReceiptLedgerCatalogSnapshot, ReceiptLedgerCatalogSnapshotAuthority,
    ReceiptLedgerCatalogSnapshotParts,
};
use crate::receipt_ledger_actor::observation;
use crate::terminal_codec::{
    prepare_committed_direct_wire, prepare_direct_terminal, restore_canonical_terminal,
    validate_persisted_direct_record_bytes, DirectReceiptWriteSlot,
};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use unica_execution_contract::invocation::{InvocationId, SafeIdentityHash, TaskId};
use unica_execution_contract::result_size::MAX_TASK_RECORD_ENVELOPE_BYTES;
use unica_work_control::operation_deadline::OperationDeadline;
use unica_workspace::state_fs::StateHandle as File;
use unica_workspace::state_fs::{
    create_state_directory_child, create_state_file_child, open_state_directory_child,
    open_state_directory_nofollow, open_state_ownership_lock, open_state_regular_child,
    remove_state_regular_child, rename_state_regular_child_no_replace, replace_state_regular_child,
    state_file_identity, sync_state_directory, verify_state_owner_only, FileIdentity,
    StateDirectory, StateFile,
};
use uuid::Uuid;

const ACTIVE_DIRECTORY_NAME: &str = "active";
const GENERATION_FILE_NAME: &str = "generation";
const LEDGER_LOCK_FILE_NAME: &str = ".receipt-ledger.lock";
// resource-limit: receipt.generation-file-bytes
// class: format
// unit: bytes
// scope: file
// value: 32
// resource: Размер файла поколения хранилища квитанций.
// status: unproven
// origin: коммит 0fd93ff31 (feat(v13): retain receipt ledger namespace)
// problem: неизвестно
// on-reach: файл не разбирается как поколение, открытие хранилища отказывает
const MAX_GENERATION_FILE_BYTES: usize = 32;
const RECEIPT_RECORD_SCHEMA_VERSION: u32 = 1;
const PERSISTENT_CANCEL_RECORD_SCHEMA_VERSION: u32 = 2;
// resource-limit: receipt.cancel-reserved-record-bytes
// class: format
// unit: bytes
// scope: record
// value: 1024
// resource: Размер сериализованной записи квитанции с зарезервированной отменой.
// status: unproven
// origin: коммит 7da8a60a3 (feat(v13): persist pre-submit cancellation lifecycle)
// problem: неизвестно
// on-reach: ошибка RecordTooLarge до изменения каталога
const MAX_CANCEL_RESERVED_RECORD_BYTES: u64 = 1_024;
// resource-limit: receipt.completed-task-handoff-witness-bytes
// class: format
// unit: bytes
// scope: record
// value: 2048
// resource: Размер сериализованного свидетельства передачи завершённого задания.
// status: unproven
// origin: коммит 5512d4998 (fix(d0): preserve deadlines and startup proofs)
// problem: неизвестно
// on-reach: ошибка RecordTooLarge до изменения каталога
const MAX_COMPLETED_TASK_HANDOFF_WITNESS_BYTES: u64 = 2_048;
const RECEIPT_BATCH_SCHEMA_VERSION: u32 = 1;
// resource-limit: receipt.mutation-batch-rows
// class: format
// unit: count
// scope: operation
// value: 32
// resource: Число строк одной пакетной мутации журнала квитанций.
// status: unproven
// origin: коммит 943853409 (feat(d0): sustain receipt horizon and bounded retention)
// problem: неизвестно
// on-reach: пакет отвергается ошибкой ReceiptRowPresentUnsupported
const MAX_RECEIPT_MUTATION_BATCH_ROWS: usize = 32;
// resource-limit: receipt.batch-envelope-rows
// class: step
// unit: count
// scope: file
// value: 256
// resource: Число строк в одном файле-пакете журнала квитанций.
// status: unproven
// origin: коммит 943853409 (feat(d0): sustain receipt horizon and bounded retention)
// problem: неизвестно
// on-reach: запись делится на пакеты по 256 строк; уплотнение следов пропускается, если не помещается; файл с большим числом строк считается повреждённым
const MAX_RECEIPT_BATCH_ENVELOPE_ROWS: usize = 256;
// resource-limit: receipt.batch-bytes
// class: format
// unit: bytes
// scope: file
// value: 1048576
// resource: Размер одного файла-пакета журнала квитанций.
// status: unproven
// origin: коммит 943853409 (feat(d0): sustain receipt horizon and bounded retention)
// problem: неизвестно
// on-reach: ошибка RecordTooLarge; при чтении больший файл не принимается
const MAX_RECEIPT_BATCH_BYTES: u64 = 1_048_576;

#[derive(Clone)]
struct ReceiptBatchRow {
    record: StoredActiveReceiptV1,
    encoded: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredReceiptBatchV1 {
    schema_version: u32,
    rows: Vec<StoredReceiptBatchRowV1>,
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredReceiptBatchRowV1 {
    mutation_sequence: u64,
    record_version: ReceiptVersion,
    persisted_hex: String,
}

struct DecodedReceiptBatchV1 {
    rows: Vec<ReceiptBatchRow>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReceiptBatchBacking {
    name: String,
    identity: FileIdentity,
    encoded_len: usize,
    encoded_digest: [u8; 32],
}

impl ReceiptBatchBacking {
    fn from_encoded(name: String, identity: FileIdentity, encoded: &[u8]) -> Self {
        Self {
            name,
            identity,
            encoded_len: encoded.len(),
            encoded_digest: Sha256::digest(encoded).into(),
        }
    }

    fn verifies_encoded(&self, encoded: &[u8]) -> bool {
        encoded.len() == self.encoded_len
            && <[u8; 32]>::from(Sha256::digest(encoded)) == self.encoded_digest
    }
}

fn receipt_batch_fingerprint(retained: &mut File) -> Result<(usize, [u8; 32]), ReceiptLedgerError> {
    // Retain the existing single-frame codec boundary while aggregate catalog
    // bytes are streamed. A changed file cannot extend this read beyond that frame.
    let mut frame = Read::by_ref(retained).take(MAX_RECEIPT_BATCH_BYTES + 1);
    let mut buffer = [0_u8; 8_192];
    let mut digest = Sha256::new();
    let mut encoded_len = 0_usize;
    loop {
        let read = match frame.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(storage_error("read retained receipt batch", error)),
        };
        encoded_len = encoded_len
            .checked_add(read)
            .ok_or(ReceiptLedgerError::Corrupt(
                "receipt batch length overflowed",
            ))?;
        digest.update(&buffer[..read]);
    }
    Ok((encoded_len, digest.finalize().into()))
}

// A row-directory sync fault armed by the runtime hooks (process-wide, the
// daemon thread differs from the observer) or by a unit test (this thread
// only, so parallel tests never consume each other's fault). Production arms
// neither; both slots are read on every row sync so the store behaves the
// same whatever the build.
static ARMED_RECEIPT_ROW_DIRECTORY_SYNC_FAULT: AtomicBool = AtomicBool::new(false);
thread_local! {
    static ARMED_RECEIPT_ROW_DIRECTORY_SYNC_FAULT_ON_THIS_THREAD: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
}

#[cfg(test)]
thread_local! {
    static TEST_AFTER_GENERATION_REPLACE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const {
        std::cell::RefCell::new(None)
    };
    static TEST_AFTER_RECEIPT_ROW_RENAME: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const {
        std::cell::RefCell::new(None)
    };
    static TEST_AFTER_INITIAL_GENERATION_CREATE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const {
        std::cell::RefCell::new(None)
    };
    static TEST_RECOVERY_CLEANUP_SYNCS: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
    static TEST_AFTER_RESERVE_CATALOG_LOCK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const {
        std::cell::RefCell::new(None)
    };
    static TEST_AFTER_EXPIRED_DELETION_WITNESS_REMOVE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const {
        std::cell::RefCell::new(None)
    };
}

/// Arms one row-directory sync failure for whichever store syncs next in
/// this process. Only the runtime hooks arm it.
pub fn arm_receipt_row_directory_sync_fault() {
    ARMED_RECEIPT_ROW_DIRECTORY_SYNC_FAULT.store(true, Ordering::Release);
}

#[cfg(test)]
fn inject_receipt_row_directory_sync_failure_for_test() {
    ARMED_RECEIPT_ROW_DIRECTORY_SYNC_FAULT_ON_THIS_THREAD.with(|slot| slot.set(true));
}

#[cfg(test)]
fn set_after_generation_replace_hook_for_test(hook: impl FnOnce() + 'static) {
    TEST_AFTER_GENERATION_REPLACE.with(|slot| slot.replace(Some(Box::new(hook))));
}

#[cfg(test)]
fn run_after_generation_replace_hook_for_test() {
    if let Some(hook) = TEST_AFTER_GENERATION_REPLACE.with(|slot| slot.borrow_mut().take()) {
        hook();
    }
}

#[cfg(test)]
fn set_after_receipt_row_rename_hook_for_test(hook: impl FnOnce() + 'static) {
    TEST_AFTER_RECEIPT_ROW_RENAME.with(|slot| slot.replace(Some(Box::new(hook))));
}

#[cfg(test)]
fn run_after_receipt_row_rename_hook_for_test() {
    if let Some(hook) = TEST_AFTER_RECEIPT_ROW_RENAME.with(|slot| slot.borrow_mut().take()) {
        hook();
    }
}

#[cfg(test)]
fn set_after_initial_generation_create_hook_for_test(hook: impl FnOnce() + 'static) {
    TEST_AFTER_INITIAL_GENERATION_CREATE.with(|slot| slot.replace(Some(Box::new(hook))));
}

#[cfg(test)]
fn run_after_initial_generation_create_hook_for_test() {
    if let Some(hook) = TEST_AFTER_INITIAL_GENERATION_CREATE.with(|slot| slot.borrow_mut().take()) {
        hook();
    }
}

#[cfg(test)]
fn reset_recovery_cleanup_syncs_for_test() {
    TEST_RECOVERY_CLEANUP_SYNCS.with(|slot| slot.set(0));
}

#[cfg(test)]
fn recovery_cleanup_syncs_for_test() -> usize {
    TEST_RECOVERY_CLEANUP_SYNCS.with(std::cell::Cell::get)
}

fn sync_recovery_cleanup_directory(directory: &File) -> io::Result<()> {
    #[cfg(test)]
    TEST_RECOVERY_CLEANUP_SYNCS.with(|slot| slot.set(slot.get().saturating_add(1)));
    sync_state_directory(directory)
}

#[cfg(test)]
fn set_after_reserve_catalog_lock_hook_for_test(hook: impl FnOnce() + 'static) {
    TEST_AFTER_RESERVE_CATALOG_LOCK.with(|slot| slot.replace(Some(Box::new(hook))));
}

#[cfg(test)]
fn run_after_reserve_catalog_lock_hook_for_test() {
    if let Some(hook) = TEST_AFTER_RESERVE_CATALOG_LOCK.with(|slot| slot.borrow_mut().take()) {
        hook();
    }
}

#[cfg(test)]
fn set_after_active_entry_remove_hook_for_test(hook: impl FnOnce() + 'static) {
    TEST_AFTER_EXPIRED_DELETION_WITNESS_REMOVE.with(|slot| slot.replace(Some(Box::new(hook))));
}

#[cfg(test)]
fn run_after_active_entry_remove_hook_for_test() {
    if let Some(hook) =
        TEST_AFTER_EXPIRED_DELETION_WITNESS_REMOVE.with(|slot| slot.borrow_mut().take())
    {
        hook();
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredActiveReceiptV1 {
    schema_version: u32,
    mutation_sequence: u64,
    record_version: ReceiptVersion,
    key: ReceiptKey,
    key_digest: ReceiptKeyDigest,
    lifecycle: StoredActiveLifecycleV1,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredAcknowledgedTombstoneV1 {
    #[serde(rename = "k")]
    key: ReceiptKey,
    #[serde(rename = "d")]
    terminal_digest: TerminalDigest,
    #[serde(rename = "a")]
    ack_epoch_ms: u64,
    #[serde(rename = "v", default, skip_serializing_if = "Option::is_none")]
    record_version: Option<ReceiptVersion>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(
    tag = "state",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum StoredActiveLifecycleV1 {
    CancelReserved {
        cancel_reserved_at_epoch_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_at_epoch_ms: Option<u64>,
        cancel_requested: bool,
    },
    ExpiredDeletion {
        observed_at_epoch_ms: u64,
        prior_record_version: ReceiptVersion,
        prior_mutation_sequence: u64,
        prior_cancel_reserved_at_epoch_ms: u64,
        prior_expires_at_epoch_ms: u64,
    },
    ExpiredTombstoneDeletion {
        observed_at_epoch_ms: u64,
        prior_acknowledged_at_epoch_ms: u64,
        prior_terminal_digest: TerminalDigest,
    },
    ExpiredDirectDeletion {
        observed_at_epoch_ms: u64,
        prior_record_version: ReceiptVersion,
        prior_mutation_sequence: u64,
        prior_terminal_epoch_ms: u64,
        prior_terminal_digest: TerminalDigest,
    },
    ExpiredTaskReceiptDeletion {
        observed_at_epoch_ms: u64,
        prior_record_version: ReceiptVersion,
        prior_mutation_sequence: u64,
        prior_terminal_epoch_ms: u64,
        prior_ttl_ms: u64,
        prior_terminal_digest: TerminalDigest,
    },
    CompletedTaskHandoffDeletion {
        prior_record_version: ReceiptVersion,
        prior_mutation_sequence: u64,
        prior_created_at_epoch_ms: u64,
        prior_task_version: u64,
        workspace_identity_hash: SafeIdentityHash,
        task_link_digest: TaskLinkDigest,
        task_bound_lifecycle_link_version: u64,
        task_bound_mutation_sequence: u64,
        task_record_version: u64,
        bind_epoch_ms: u64,
        phase: AttemptPhase,
        #[serde(default)]
        terminal_staged: bool,
    },
    ReservedUnbound {
        reserved_at_epoch_ms: u64,
        original_cutoff: OriginalCutoffDescriptor,
        cancel_requested: bool,
    },
    ReservedActorBound {
        reserved_at_epoch_ms: u64,
        original_cutoff: OriginalCutoffDescriptor,
        bound_workspace_identity: SafeIdentityHash,
        cancel_requested: bool,
    },
    ReservedBegun {
        reserved_at_epoch_ms: u64,
        original_cutoff: OriginalCutoffDescriptor,
        bound_workspace_identity: SafeIdentityHash,
        cancel_requested: bool,
    },
    TaskPromisedUnbound {
        original_cutoff: OriginalCutoffDescriptor,
        task_id: TaskId,
        invocation_id: InvocationId,
        created_at_epoch_ms: u64,
        updated_at_epoch_ms: u64,
        ttl_ms: u64,
        poll_interval_ms: u64,
        task_version: u64,
        cancel_requested: bool,
    },
    TaskPromisedActorBound {
        original_cutoff: OriginalCutoffDescriptor,
        task_id: TaskId,
        invocation_id: InvocationId,
        created_at_epoch_ms: u64,
        updated_at_epoch_ms: u64,
        ttl_ms: u64,
        poll_interval_ms: u64,
        task_version: u64,
        workspace_identity_hash: SafeIdentityHash,
        task_link_digest: TaskLinkDigest,
        cancel_requested: bool,
    },
    TaskHandoffActorBound {
        original_cutoff: OriginalCutoffDescriptor,
        task_id: TaskId,
        invocation_id: InvocationId,
        created_at_epoch_ms: u64,
        updated_at_epoch_ms: u64,
        ttl_ms: u64,
        poll_interval_ms: u64,
        task_version: u64,
        workspace_identity_hash: SafeIdentityHash,
        task_link_digest: TaskLinkDigest,
        phase: AttemptPhase,
        cancel_requested: bool,
        #[serde(default)]
        terminal_stage: StoredHandoffTerminalStageV1,
    },
    TaskReceiptOwnedActorBound {
        original_cutoff: OriginalCutoffDescriptor,
        task_id: TaskId,
        invocation_id: InvocationId,
        created_at_epoch_ms: u64,
        updated_at_epoch_ms: u64,
        ttl_ms: u64,
        poll_interval_ms: u64,
        task_version: u64,
        workspace_identity_hash: SafeIdentityHash,
        task_link_digest: TaskLinkDigest,
        proven_link_capacity: StoredProvenTaskLinkCapacityV1,
        cancel_requested: bool,
    },
    DirectTerminalUnacked {
        original_cutoff: OriginalCutoffDescriptor,
        terminal_epoch_ms: u64,
        terminal_digest: crate::receipt_ledger::TerminalDigest,
        terminal: Arc<ReceiptTerminalOutcome>,
    },
    TaskTerminalReceiptBacked {
        task_id: TaskId,
        invocation_id: InvocationId,
        created_at_epoch_ms: u64,
        updated_at_epoch_ms: u64,
        ttl_ms: u64,
        poll_interval_ms: u64,
        task_version: u64,
        terminal_epoch_ms: u64,
        terminal_digest: TerminalDigest,
        terminal: Arc<ReceiptTerminalOutcome>,
        cancel_requested: bool,
    },
    AcknowledgementCommit {
        terminal_digest: TerminalDigest,
        acknowledged_at_epoch_ms: u64,
        prior_record_version: ReceiptVersion,
        prior_mutation_sequence: u64,
    },
    AcknowledgedTombstone {
        terminal_digest: TerminalDigest,
        acknowledged_at_epoch_ms: u64,
    },
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(
    tag = "state",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum StoredHandoffTerminalStageV1 {
    #[default]
    NoTerminal,
    Staged {
        terminal_epoch_ms: u64,
        terminal_digest: TerminalDigest,
        terminal: Arc<ReceiptTerminalOutcome>,
    },
}

pub fn canonical_staged_transfer_certificate(
    key: &ReceiptKey,
    key_digest: &ReceiptKeyDigest,
    link: &TaskLinkReference,
    terminal_epoch_ms: u64,
    terminal: &V5CanonicalTerminal,
) -> Result<StagedTerminalTransferCertificate, ReceiptLedgerError> {
    let task_record_max_bytes = MAX_RECEIPT_ENTITLEMENT_BYTES;
    let response_frame_max_bytes = MAX_RECEIPT_ENTITLEMENT_BYTES;
    StagedTerminalTransferCertificate::new(
        key.core_identity_digest().clone(),
        key_digest.clone(),
        key.reserved_task_id(),
        key.invocation_id(),
        link.digest().clone(),
        terminal.digest().clone(),
        terminal_epoch_ms,
        MAX_RECEIPT_ENTITLEMENT_BYTES,
        MAX_TASK_LIFECYCLE_LINK_RECORD_BYTES,
        [
            StagedTaskPublicationCase::Absent {
                final_task_record_max_bytes: task_record_max_bytes,
                task_response_frame_max_bytes: response_frame_max_bytes,
            },
            StagedTaskPublicationCase::ExactProvisional {
                status: ProvisionalTaskStatus::Queued,
                version: u64::MAX,
                cancel_requested: false,
                final_task_record_max_bytes: task_record_max_bytes,
                task_response_frame_max_bytes: response_frame_max_bytes,
            },
            StagedTaskPublicationCase::ExactProvisional {
                status: ProvisionalTaskStatus::Queued,
                version: u64::MAX,
                cancel_requested: true,
                final_task_record_max_bytes: task_record_max_bytes,
                task_response_frame_max_bytes: response_frame_max_bytes,
            },
            StagedTaskPublicationCase::ExactProvisional {
                status: ProvisionalTaskStatus::Working,
                version: u64::MAX,
                cancel_requested: false,
                final_task_record_max_bytes: task_record_max_bytes,
                task_response_frame_max_bytes: response_frame_max_bytes,
            },
            StagedTaskPublicationCase::ExactProvisional {
                status: ProvisionalTaskStatus::Working,
                version: u64::MAX,
                cancel_requested: true,
                final_task_record_max_bytes: task_record_max_bytes,
                task_response_frame_max_bytes: response_frame_max_bytes,
            },
        ],
        [StagedCapacityFallbackCase::LinkCapacity {
            receipt_backed_record_max_bytes: MAX_RECEIPT_ENTITLEMENT_BYTES,
            task_response_frame_max_bytes: MAX_RECEIPT_ENTITLEMENT_BYTES,
        }],
    )
    .map_err(|_| ReceiptLedgerError::Corrupt("invalid staged terminal transfer certificate"))
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(
    tag = "dimension",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum StoredProvenTaskLinkCapacityV1 {
    Count {
        observed_live_links: u64,
        maximum_live_links: u64,
    },
    Bytes {
        required_link_bytes: u64,
        available_link_bytes: u64,
    },
}

impl From<&ProvenTaskLinkCapacity> for StoredProvenTaskLinkCapacityV1 {
    fn from(value: &ProvenTaskLinkCapacity) -> Self {
        match value {
            ProvenTaskLinkCapacity::Count {
                observed_live_links,
                maximum_live_links,
            } => Self::Count {
                observed_live_links: *observed_live_links,
                maximum_live_links: *maximum_live_links,
            },
            ProvenTaskLinkCapacity::Bytes {
                required_link_bytes,
                available_link_bytes,
            } => Self::Bytes {
                required_link_bytes: *required_link_bytes,
                available_link_bytes: *available_link_bytes,
            },
        }
    }
}

impl From<&StoredProvenTaskLinkCapacityV1> for ProvenTaskLinkCapacity {
    fn from(value: &StoredProvenTaskLinkCapacityV1) -> Self {
        match value {
            StoredProvenTaskLinkCapacityV1::Count {
                observed_live_links,
                maximum_live_links,
            } => Self::Count {
                observed_live_links: *observed_live_links,
                maximum_live_links: *maximum_live_links,
            },
            StoredProvenTaskLinkCapacityV1::Bytes {
                required_link_bytes,
                available_link_bytes,
            } => Self::Bytes {
                required_link_bytes: *required_link_bytes,
                available_link_bytes: *available_link_bytes,
            },
        }
    }
}

#[derive(Debug, Clone)]
struct CatalogEntry {
    record: StoredActiveReceiptV1,
    encoded_bytes: u64,
}

/// One shared stand-in for a committed result body the catalog does not hold.
/// The body stays on disk and is read with its record; memory held for results
/// does not grow with their number or size (#1119).
fn result_body_on_disk() -> Arc<ReceiptTerminalOutcome> {
    static ON_DISK: std::sync::OnceLock<Arc<ReceiptTerminalOutcome>> = std::sync::OnceLock::new();
    Arc::clone(ON_DISK.get_or_init(|| Arc::new(ReceiptTerminalOutcome::Cancelled)))
}

fn is_result_body_on_disk(terminal: &Arc<ReceiptTerminalOutcome>) -> bool {
    Arc::ptr_eq(terminal, &result_body_on_disk())
}

impl StoredActiveReceiptV1 {
    fn result_body_mut(&mut self) -> Option<&mut Arc<ReceiptTerminalOutcome>> {
        match &mut self.lifecycle {
            StoredActiveLifecycleV1::DirectTerminalUnacked { terminal, .. }
            | StoredActiveLifecycleV1::TaskTerminalReceiptBacked { terminal, .. }
            | StoredActiveLifecycleV1::TaskHandoffActorBound {
                terminal_stage: StoredHandoffTerminalStageV1::Staged { terminal, .. },
                ..
            } => Some(terminal),
            _ => None,
        }
    }

    /// The same record with its result body left on disk. The terminal digest
    /// stays and identifies the body.
    fn without_result_body(mut self) -> Self {
        if let Some(terminal) = self.result_body_mut() {
            *terminal = result_body_on_disk();
        }
        self
    }

    /// Equality of two copies of a record whichever of them holds the body:
    /// the terminal digest identifies it.
    fn same_record(&self, other: &Self) -> bool {
        self.clone().without_result_body() == other.clone().without_result_body()
    }

    fn result_body_is_on_disk(&self) -> bool {
        let mut record = self.clone();
        record
            .result_body_mut()
            .is_some_and(|terminal| is_result_body_on_disk(terminal))
    }
}

/// Catalog and disk copies of a record agree when everything but the body
/// agrees: the terminal digest identifies the body exactly.
impl PartialEq for CatalogEntry {
    fn eq(&self, other: &Self) -> bool {
        self.encoded_bytes == other.encoded_bytes
            && self.record.clone().without_result_body()
                == other.record.clone().without_result_body()
    }
}

/// Restores a committed result only from a record that carries its body: a
/// catalog entry holds the digest alone, and its body is read from disk.
fn restore_held_terminal(
    terminal: &Arc<ReceiptTerminalOutcome>,
    digest: &TerminalDigest,
) -> Result<V5CanonicalTerminal, ReceiptLedgerError> {
    if is_result_body_on_disk(terminal) {
        return Err(ReceiptLedgerError::Corrupt(
            "receipt result body must be read with its record from disk",
        ));
    }
    restore_canonical_terminal(Arc::clone(terminal), digest)
}

impl CatalogEntry {
    fn without_result_body(self) -> Self {
        Self {
            record: self.record.without_result_body(),
            encoded_bytes: self.encoded_bytes,
        }
    }

    /// The catalog entry of a record just committed, with the result body its
    /// caller still holds: the catalog itself keeps only the digest.
    fn with_result_body(mut self, terminal: &V5CanonicalTerminal) -> Self {
        if let Some(body) = self.record.result_body_mut() {
            *body = terminal.outcome_shared();
        }
        self
    }

    /// A just-committed catalog entry with its result body restored from the
    /// committed bytes, already compared with the disk copy by the caller.
    fn with_body_from_bytes(self, committed: &[u8]) -> Result<Self, ReceiptLedgerError> {
        if !self.record.result_body_is_on_disk() {
            return Ok(self);
        }
        let record: StoredActiveReceiptV1 = serde_json::from_slice(committed)
            .map_err(|_| ReceiptLedgerError::Corrupt("committed receipt row does not decode"))?;
        let entry = Self {
            record,
            encoded_bytes: u64::try_from(committed.len())
                .map_err(|_| ReceiptLedgerError::RecordTooLarge)?,
        };
        if entry != self {
            return Err(ReceiptLedgerError::Corrupt(
                "committed receipt row differs from its catalog entry",
            ));
        }
        Ok(entry)
    }

    fn direct_terminal_digest(&self) -> Option<&TerminalDigest> {
        match &self.record.lifecycle {
            StoredActiveLifecycleV1::DirectTerminalUnacked {
                terminal_digest, ..
            } => Some(terminal_digest),
            _ => None,
        }
    }

    fn record_header(&self) -> ReceiptRecordHeader {
        ReceiptRecordHeader::new(
            self.record.key.clone(),
            self.record.key_digest.clone(),
            self.record.record_version,
            self.record.mutation_sequence,
            self.encoded_bytes,
        )
    }

    fn reserved_result_bytes(&self) -> u64 {
        match &self.record.lifecycle {
            StoredActiveLifecycleV1::CancelReserved { .. }
            | StoredActiveLifecycleV1::ExpiredDeletion { .. }
            | StoredActiveLifecycleV1::ExpiredTombstoneDeletion { .. }
            | StoredActiveLifecycleV1::ExpiredDirectDeletion { .. }
            | StoredActiveLifecycleV1::ExpiredTaskReceiptDeletion { .. }
            | StoredActiveLifecycleV1::CompletedTaskHandoffDeletion { .. }
            | StoredActiveLifecycleV1::AcknowledgementCommit { .. }
            | StoredActiveLifecycleV1::AcknowledgedTombstone { .. } => 0,
            StoredActiveLifecycleV1::ReservedUnbound { .. }
            | StoredActiveLifecycleV1::ReservedActorBound { .. }
            | StoredActiveLifecycleV1::ReservedBegun { .. }
            | StoredActiveLifecycleV1::TaskPromisedUnbound { .. }
            | StoredActiveLifecycleV1::TaskPromisedActorBound { .. }
            | StoredActiveLifecycleV1::TaskHandoffActorBound { .. }
            | StoredActiveLifecycleV1::TaskReceiptOwnedActorBound { .. }
            | StoredActiveLifecycleV1::DirectTerminalUnacked { .. }
            | StoredActiveLifecycleV1::TaskTerminalReceiptBacked { .. } => {
                MAX_RECEIPT_ENTITLEMENT_BYTES
                    .checked_sub(self.encoded_bytes)
                    .expect("validated receipt record fits its exact byte entitlement")
            }
        }
    }

    fn is_tombstone(&self) -> bool {
        matches!(
            &self.record.lifecycle,
            StoredActiveLifecycleV1::AcknowledgedTombstone { .. }
        )
    }

    fn live_actual_bytes(&self) -> u64 {
        if self.is_tombstone() {
            0
        } else {
            self.encoded_bytes
        }
    }

    fn tombstone_bytes(&self) -> u64 {
        if self.is_tombstone() {
            self.encoded_bytes
        } else {
            0
        }
    }

    fn state(&self) -> Result<ReceiptState, ReceiptLedgerError> {
        match &self.record.lifecycle {
            StoredActiveLifecycleV1::CancelReserved {
                cancel_reserved_at_epoch_ms,
                cancel_requested,
                ..
            } => {
                let receipt = CancelReservedReceipt::new(
                    self.record.key.clone(),
                    self.record.record_version,
                    self.record.mutation_sequence,
                    self.encoded_bytes,
                    *cancel_reserved_at_epoch_ms,
                )?;
                if !cancel_requested {
                    return Err(ReceiptLedgerError::Corrupt(
                        "CancelReserved row contradicts its fixed cancellation reservation",
                    ));
                }
                Ok(ReceiptState::CancelReserved(receipt))
            }
            StoredActiveLifecycleV1::ExpiredDeletion { .. }
            | StoredActiveLifecycleV1::ExpiredTombstoneDeletion { .. }
            | StoredActiveLifecycleV1::ExpiredDirectDeletion { .. }
            | StoredActiveLifecycleV1::ExpiredTaskReceiptDeletion { .. }
            | StoredActiveLifecycleV1::CompletedTaskHandoffDeletion { .. } => Err(
                ReceiptLedgerError::Corrupt("expired deletion witness is not a live receipt state"),
            ),
            StoredActiveLifecycleV1::ReservedUnbound {
                reserved_at_epoch_ms,
                original_cutoff,
                cancel_requested,
            } => Ok(ReceiptState::Reserved(ReservedReceipt::new(
                self.record_header(),
                *reserved_at_epoch_ms,
                *original_cutoff,
                ReservedPhase::Unbound,
                *cancel_requested,
                self.reserved_result_bytes(),
            ))),
            StoredActiveLifecycleV1::ReservedActorBound {
                reserved_at_epoch_ms,
                original_cutoff,
                bound_workspace_identity,
                cancel_requested,
            } => Ok(ReceiptState::Reserved(ReservedReceipt::new(
                self.record_header(),
                *reserved_at_epoch_ms,
                *original_cutoff,
                ReservedPhase::ActorBound {
                    bound_workspace_identity: bound_workspace_identity.clone(),
                },
                *cancel_requested,
                self.reserved_result_bytes(),
            ))),
            StoredActiveLifecycleV1::ReservedBegun {
                reserved_at_epoch_ms,
                original_cutoff,
                bound_workspace_identity,
                cancel_requested,
            } => Ok(ReceiptState::Reserved(ReservedReceipt::new(
                self.record_header(),
                *reserved_at_epoch_ms,
                *original_cutoff,
                ReservedPhase::Begun {
                    bound_workspace_identity: bound_workspace_identity.clone(),
                },
                *cancel_requested,
                self.reserved_result_bytes(),
            ))),
            StoredActiveLifecycleV1::TaskPromisedUnbound {
                task_id,
                invocation_id,
                created_at_epoch_ms,
                updated_at_epoch_ms,
                ttl_ms,
                poll_interval_ms,
                task_version,
                cancel_requested,
                ..
            } => Ok(ReceiptState::TaskPromisedUnbound(
                TaskPromisedUnboundReceipt::new(
                    self.record_header(),
                    ReceiptTaskProjection::new(
                        *task_id,
                        *invocation_id,
                        *created_at_epoch_ms,
                        *updated_at_epoch_ms,
                        *ttl_ms,
                        *poll_interval_ms,
                        *task_version,
                    )?,
                    *cancel_requested,
                    self.reserved_result_bytes(),
                )?,
            )),
            StoredActiveLifecycleV1::TaskPromisedActorBound {
                task_id,
                invocation_id,
                created_at_epoch_ms,
                updated_at_epoch_ms,
                ttl_ms,
                poll_interval_ms,
                task_version,
                workspace_identity_hash,
                task_link_digest,
                cancel_requested,
                ..
            } => {
                let task = ReceiptTaskProjection::new(
                    *task_id,
                    *invocation_id,
                    *created_at_epoch_ms,
                    *updated_at_epoch_ms,
                    *ttl_ms,
                    *poll_interval_ms,
                    *task_version,
                )?;
                let link = TaskLinkReference::new(
                    self.record.key_digest.clone(),
                    *task_id,
                    *invocation_id,
                    workspace_identity_hash.clone(),
                );
                if link.digest() != task_link_digest {
                    return Err(ReceiptLedgerError::Corrupt(
                        "promised Task link digest contradicts its actor identity",
                    ));
                }
                Ok(ReceiptState::TaskPromisedActorBound(
                    TaskPromisedActorBoundReceipt::new(
                        self.record_header(),
                        task,
                        link,
                        *cancel_requested,
                        self.reserved_result_bytes(),
                    )?,
                ))
            }
            StoredActiveLifecycleV1::TaskHandoffActorBound {
                task_id,
                invocation_id,
                created_at_epoch_ms,
                updated_at_epoch_ms,
                ttl_ms,
                poll_interval_ms,
                task_version,
                workspace_identity_hash,
                task_link_digest,
                phase,
                cancel_requested,
                terminal_stage,
                ..
            } => {
                let task = ReceiptTaskProjection::new(
                    *task_id,
                    *invocation_id,
                    *created_at_epoch_ms,
                    *updated_at_epoch_ms,
                    *ttl_ms,
                    *poll_interval_ms,
                    *task_version,
                )?;
                let link = TaskLinkReference::new(
                    self.record.key_digest.clone(),
                    *task_id,
                    *invocation_id,
                    workspace_identity_hash.clone(),
                );
                if link.digest() != task_link_digest {
                    return Err(ReceiptLedgerError::Corrupt(
                        "Task handoff link digest contradicts its actor identity",
                    ));
                }
                let terminal_stage = match terminal_stage {
                    StoredHandoffTerminalStageV1::NoTerminal => HandoffTerminalStage::NoTerminal,
                    StoredHandoffTerminalStageV1::Staged {
                        terminal_epoch_ms,
                        terminal_digest,
                        terminal,
                    } => {
                        let terminal = restore_held_terminal(terminal, terminal_digest)?;
                        let certificate = canonical_staged_transfer_certificate(
                            &self.record.key,
                            &self.record.key_digest,
                            &link,
                            *terminal_epoch_ms,
                            &terminal,
                        )?;
                        HandoffTerminalStage::Staged {
                            terminal_epoch_ms: *terminal_epoch_ms,
                            terminal,
                            certificate: Box::new(certificate),
                        }
                    }
                };
                Ok(ReceiptState::TaskHandoffActorBound(
                    TaskHandoffActorBoundReceipt::new(
                        self.record_header(),
                        task,
                        link,
                        *phase,
                        *cancel_requested,
                        self.reserved_result_bytes(),
                        terminal_stage,
                    )?,
                ))
            }
            StoredActiveLifecycleV1::TaskReceiptOwnedActorBound {
                task_id,
                invocation_id,
                created_at_epoch_ms,
                updated_at_epoch_ms,
                ttl_ms,
                poll_interval_ms,
                task_version,
                workspace_identity_hash,
                task_link_digest,
                proven_link_capacity,
                cancel_requested,
                ..
            } => {
                let task = ReceiptTaskProjection::new(
                    *task_id,
                    *invocation_id,
                    *created_at_epoch_ms,
                    *updated_at_epoch_ms,
                    *ttl_ms,
                    *poll_interval_ms,
                    *task_version,
                )?;
                let link = TaskLinkReference::new(
                    self.record.key_digest.clone(),
                    *task_id,
                    *invocation_id,
                    workspace_identity_hash.clone(),
                );
                if link.digest() != task_link_digest {
                    return Err(ReceiptLedgerError::Corrupt(
                        "receipt-owned Task link digest contradicts its actor identity",
                    ));
                }
                Ok(ReceiptState::TaskReceiptOwnedActorBound(
                    TaskReceiptOwnedActorBoundReceipt::new(
                        self.record_header(),
                        task,
                        link,
                        *cancel_requested,
                        self.reserved_result_bytes(),
                        proven_link_capacity.into(),
                    )?,
                ))
            }
            StoredActiveLifecycleV1::DirectTerminalUnacked {
                original_cutoff,
                terminal_epoch_ms,
                terminal_digest,
                terminal,
                ..
            } => {
                let terminal = restore_held_terminal(terminal, terminal_digest)?;
                Ok(ReceiptState::DirectTerminalUnacked(
                    DirectTerminalUnackedReceipt::new(
                        self.record_header(),
                        *original_cutoff,
                        *terminal_epoch_ms,
                        terminal,
                        self.reserved_result_bytes(),
                    ),
                ))
            }
            StoredActiveLifecycleV1::TaskTerminalReceiptBacked {
                task_id,
                invocation_id,
                created_at_epoch_ms,
                updated_at_epoch_ms,
                ttl_ms,
                poll_interval_ms,
                task_version,
                terminal_epoch_ms,
                terminal_digest,
                terminal,
                cancel_requested,
            } => {
                let terminal = restore_held_terminal(terminal, terminal_digest)?;
                let task = ReceiptTaskProjection::new(
                    *task_id,
                    *invocation_id,
                    *created_at_epoch_ms,
                    *updated_at_epoch_ms,
                    *ttl_ms,
                    *poll_interval_ms,
                    *task_version,
                )?;
                Ok(ReceiptState::TaskTerminalReceiptBacked(
                    TaskTerminalReceiptBackedReceipt::new(
                        self.record_header(),
                        task,
                        *terminal_epoch_ms,
                        terminal,
                        *cancel_requested,
                        self.reserved_result_bytes(),
                    )?,
                ))
            }
            StoredActiveLifecycleV1::AcknowledgementCommit { .. } => {
                Err(ReceiptLedgerError::Corrupt(
                    "acknowledgement commit witness is not a live receipt state",
                ))
            }
            StoredActiveLifecycleV1::AcknowledgedTombstone {
                terminal_digest,
                acknowledged_at_epoch_ms,
            } => Ok(ReceiptState::AcknowledgedTombstone(
                AcknowledgedTombstoneReceipt::new(
                    self.record.key.clone(),
                    self.record.key_digest.clone(),
                    terminal_digest.clone(),
                    *acknowledged_at_epoch_ms,
                    self.encoded_bytes,
                )
                .map_err(|_| {
                    ReceiptLedgerError::Corrupt("acknowledged tombstone expiry exceeds u64")
                })?,
            )),
        }
    }

    fn reservation(&self) -> Result<ReservedReceipt, ReceiptLedgerError> {
        match self.state()? {
            ReceiptState::Reserved(reservation) => Ok(reservation),
            ReceiptState::CancelReserved(_)
            | ReceiptState::DirectTerminalUnacked(_)
            | ReceiptState::TaskTerminalReceiptBacked(_)
            | ReceiptState::AcknowledgedTombstone(_) => {
                Err(ReceiptLedgerError::ReceiptRowPresentUnsupported)
            }
            _ => unreachable!("active receipt codec does not expose this state as a reservation"),
        }
    }

    fn is_expired_deletion(&self) -> bool {
        matches!(
            &self.record.lifecycle,
            StoredActiveLifecycleV1::ExpiredDeletion { .. }
                | StoredActiveLifecycleV1::ExpiredTombstoneDeletion { .. }
                | StoredActiveLifecycleV1::ExpiredDirectDeletion { .. }
                | StoredActiveLifecycleV1::CompletedTaskHandoffDeletion { .. }
        )
    }

    fn is_acknowledgement_commit(&self) -> bool {
        matches!(
            &self.record.lifecycle,
            StoredActiveLifecycleV1::AcknowledgementCommit { .. }
        )
    }
}

fn exact_reserved_state(
    expected_key: &ReceiptKey,
    reservation: ReservedReceipt,
) -> Result<ReceiptState, ReceiptLedgerError> {
    if reservation.key() != expected_key {
        return Err(ReceiptLedgerError::ReceiptDigestCollision);
    }
    Ok(ReceiptState::Reserved(reservation))
}

#[derive(Clone, Default)]
struct ReceiptCatalog {
    records: HashMap<ReceiptKeyDigest, CatalogEntry>,
    batch_backing: HashMap<ReceiptKeyDigest, ReceiptBatchBacking>,
    invocation_index: HashMap<InvocationId, ReceiptKeyDigest>,
    reserved_task_index: HashMap<TaskId, ReceiptKeyDigest>,
    actual_bytes: u64,
    reserved_result_bytes: u64,
    tombstone_bytes: u64,
    live_records: usize,
    tombstone_records: usize,
    tombstone_compaction_backing: Option<ReceiptBatchBacking>,
    unavailable: bool,
}

impl ReceiptCatalog {
    fn live_count(&self) -> usize {
        self.live_records
    }

    fn tombstone_count(&self) -> usize {
        self.tombstone_records
    }
}

struct GenerationState {
    capability: StateFile,
    file: File,
}

type RecoveryStagingEntry = (OsString, FileIdentity);

struct StandaloneReceiptCopy {
    digest: ReceiptKeyDigest,
    identity: FileIdentity,
    encoded_digest: [u8; 32],
}

struct RecoveredCatalog {
    catalog: ReceiptCatalog,
    maximum_mutation_sequence: u64,
    staging: Vec<RecoveryStagingEntry>,
    standalone_copies: Vec<StandaloneReceiptCopy>,
    expired_deletions: Vec<RecoveryStagingEntry>,
    expired_deletion_mutation_sequence: Option<u64>,
    acknowledgement_recovery: Option<AcknowledgementRecovery>,
}

pub(crate) struct ArchivedLedgerReceipt {
    pub(crate) key: ReceiptKey,
    pub(crate) state: ArchivedLedgerState,
}

pub(crate) enum ArchivedLedgerState {
    NoTask,
    Unsettled,
    Acknowledged(TerminalDigest),
    Terminal {
        terminal_digest: TerminalDigest,
        expires_at_epoch_ms: u64,
        file_name: String,
        file_sha256: ArtifactSha256,
    },
}

struct AcknowledgementRecovery {
    compact_record: StoredActiveReceiptV1,
    compact_encoded: Vec<u8>,
    mutation_sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingReceiptObservation {
    receipt_key_digest: ReceiptKeyDigest,
    generation_before: u64,
    generation_after: u64,
}

impl MissingReceiptObservation {
    pub fn receipt_key_digest(&self) -> &ReceiptKeyDigest {
        &self.receipt_key_digest
    }

    pub const fn generation_before(&self) -> u64 {
        self.generation_before
    }

    pub const fn generation_after(&self) -> u64 {
        self.generation_after
    }
}

/// Opaque proof that the retained ledger authority and its generation stayed
/// stable across a complete read observation.
///
/// Only `ReceiptLedgerStore` can construct this value. Feature-only production
/// reachability owners may consume its read-only generation evidence, but they
/// cannot forge a successful validation step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StableReceiptLedgerObservation {
    generation_before: u64,
    generation_after: u64,
}

impl StableReceiptLedgerObservation {
    pub const fn generation_before(&self) -> u64 {
        self.generation_before
    }

    pub const fn generation_after(&self) -> u64 {
        self.generation_after
    }
}

#[cfg(feature = "receipt-ledger-test-support")]
pub struct ReceiptBackedTaskTerminalSeed {
    key: ReceiptKey,
    original_cutoff: OriginalCutoffDescriptor,
    task: ReceiptTaskProjection,
    terminal_epoch_ms: u64,
    terminal: V5CanonicalTerminal,
    cancel_requested: bool,
}

#[cfg(feature = "receipt-ledger-test-support")]
impl ReceiptBackedTaskTerminalSeed {
    pub fn new(
        key: ReceiptKey,
        original_cutoff: OriginalCutoffDescriptor,
        task: ReceiptTaskProjection,
        terminal_epoch_ms: u64,
        terminal: V5CanonicalTerminal,
        cancel_requested: bool,
    ) -> Self {
        Self {
            key,
            original_cutoff,
            task,
            terminal_epoch_ms,
            terminal,
            cancel_requested,
        }
    }
}

/// Retained receipt namespace authority.
///
/// The ownership lock lives inside the replaceable `receipts/` directory, so
/// every operation validates the complete named receipts/active/generation
/// chain before and after reading. Future mutating operations must preserve
/// that two-sided validation and classify a lost post-write name binding as an
/// uncertain commit; they must never report a successful mutation through the
/// displaced descriptor.
pub struct ReceiptLedgerStore {
    receipts: StateDirectory,
    receipts_file: File,
    active: StateDirectory,
    active_file: File,
    generation: Mutex<GenerationState>,
    generation_highwater: AtomicU64,
    writer: Mutex<ReceiptCatalog>,
    _ownership_lock: File,
}

impl ReceiptLedgerStore {
    #[cfg(any(test, feature = "test-support"))]
    pub fn ownership_file_identity_for_test(&self) -> unica_workspace::state_fs::FileIdentity {
        state_file_identity(&self._ownership_lock).expect("retained receipt owner identity")
    }

    pub fn open(receipts_path: impl AsRef<Path>) -> Result<Self, ReceiptLedgerError> {
        Self::open_with_recovery_deadline(receipts_path, None)
    }

    #[cfg(test)]
    pub fn open_before(
        receipts_path: impl AsRef<Path>,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<Self, ReceiptLedgerError> {
        let deadline = deadline.into();
        Self::open_with_recovery_deadline(receipts_path, deadline.as_instant())
    }

    fn open_with_recovery_deadline(
        receipts_path: impl AsRef<Path>,
        deadline: Option<Instant>,
    ) -> Result<Self, ReceiptLedgerError> {
        check_optional_deadline(deadline)?;
        let receipts_path = receipts_path.as_ref();
        let receipts_file = open_or_create_owner_only_directory(receipts_path)?;
        check_optional_deadline(deadline)?;
        let receipts = StateDirectory::open(receipts_path)
            .map_err(|error| storage_error("retain named receipts directory", error))?;
        if state_file_identity(&receipts_file)
            .map_err(|error| storage_error("identify receipts directory", error))?
            != receipts.identity()
        {
            return Err(ReceiptLedgerError::Corrupt(
                "receipts directory changed while retaining its named identity",
            ));
        }
        Self::open_retained_directory_with_file(receipts, receipts_file, deadline)
    }

    pub fn open_retained_directory(receipts: StateDirectory) -> Result<Self, ReceiptLedgerError> {
        Self::open_retained_directory_with_recovery_deadline(receipts, None)
    }

    #[cfg(any(test, feature = "receipt-ledger-test-support"))]
    pub fn open_retained_directory_before(
        receipts: StateDirectory,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<Self, ReceiptLedgerError> {
        let deadline = deadline.into();
        Self::open_retained_directory_with_recovery_deadline(receipts, deadline.as_instant())
    }

    fn open_retained_directory_with_recovery_deadline(
        receipts: StateDirectory,
        deadline: Option<Instant>,
    ) -> Result<Self, ReceiptLedgerError> {
        check_optional_deadline(deadline)?;
        let receipts_file = receipts
            .open_retained_handle()
            .map_err(|error| storage_error("clone retained receipts directory", error))?;
        Self::open_retained_directory_with_file(receipts, receipts_file, deadline)
    }

    fn open_retained_directory_with_file(
        receipts: StateDirectory,
        receipts_file: File,
        deadline: Option<Instant>,
    ) -> Result<Self, ReceiptLedgerError> {
        check_optional_deadline(deadline)?;
        receipts
            .validate_named_identity()
            .map_err(|error| storage_error("validate named receipts directory", error))?;
        verify_state_owner_only(&receipts_file)
            .map_err(|error| storage_error("verify receipts directory ownership", error))?;
        let ownership_lock =
            open_state_ownership_lock(&receipts_file, OsStr::new(LEDGER_LOCK_FILE_NAME))
                .map_err(|error| storage_error("open receipt ledger ownership object", error))?;
        verify_state_owner_only(&ownership_lock)
            .map_err(|error| storage_error("verify receipt ledger ownership object", error))?;
        match ownership_lock.try_lock_exclusive() {
            Ok(()) => {}
            Err(error) if lock_is_contended(&error) => {
                return Err(ReceiptLedgerError::AlreadyOwned)
            }
            Err(error) => {
                return Err(storage_error(
                    "acquire receipt ledger ownership lock",
                    error,
                ))
            }
        }

        let generation_staging = Self::inspect_generation_staging_before_initialization(
            &receipts,
            &receipts_file,
            deadline,
        )?;
        let existing_active =
            match open_state_directory_child(&receipts_file, OsStr::new(ACTIVE_DIRECTORY_NAME)) {
                Ok(active_file) => {
                    verify_state_owner_only(&active_file).map_err(|error| {
                        storage_error("verify existing receipt active directory ownership", error)
                    })?;
                    let active = receipts
                        .retain_directory_child(OsStr::new(ACTIVE_DIRECTORY_NAME))
                        .map_err(|error| {
                            storage_error("retain existing receipt active directory", error)
                        })?;
                    if state_file_identity(&active_file).map_err(|error| {
                        storage_error("identify existing receipt active directory", error)
                    })? != active.identity()
                    {
                        return Err(ReceiptLedgerError::Corrupt(
                            "receipt active directory changed during recovery preflight",
                        ));
                    }
                    Some((active, active_file))
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(storage_error(
                        "open existing receipt active directory no-follow",
                        error,
                    ))
                }
            };
        let mut recovered = if let Some((active, active_file)) = &existing_active {
            Self::recover_existing_catalog(
                &receipts,
                &receipts_file,
                active,
                active_file,
                deadline,
            )?
        } else {
            RecoveredCatalog {
                catalog: ReceiptCatalog::default(),
                maximum_mutation_sequence: 0,
                staging: Vec::new(),
                standalone_copies: Vec::new(),
                expired_deletions: Vec::new(),
                expired_deletion_mutation_sequence: None,
                acknowledgement_recovery: None,
            }
        };
        check_optional_deadline(deadline)?;
        let (generation_file, persisted_generation) = open_or_initialize_generation(
            &receipts_file,
            recovered.maximum_mutation_sequence,
            deadline,
        )?;
        let generation = receipts
            .retain_regular_child(OsStr::new(GENERATION_FILE_NAME))
            .map_err(|error| storage_error("retain named generation record", error))?;
        if state_file_identity(&generation_file)
            .map_err(|error| storage_error("identify generation record", error))?
            != generation.identity()
        {
            return Err(ReceiptLedgerError::Corrupt(
                "generation record changed while retaining its named identity",
            ));
        }
        if existing_active.is_none() && persisted_generation != 0 {
            return Err(ReceiptLedgerError::Corrupt(
                "nonzero receipt generation is missing its active directory",
            ));
        }
        if recovered.expired_deletion_mutation_sequence.is_some()
            && recovered.acknowledgement_recovery.is_some()
        {
            return Err(ReceiptLedgerError::Corrupt(
                "receipt recovery contains more than one pending mutation witness",
            ));
        }
        let pending_witness_sequence = recovered.expired_deletion_mutation_sequence.or_else(|| {
            recovered
                .acknowledgement_recovery
                .as_ref()
                .map(|recovery| recovery.mutation_sequence)
        });
        if let Some(witness_sequence) = pending_witness_sequence {
            let is_current_or_next = witness_sequence == persisted_generation
                || persisted_generation.checked_add(1) == Some(witness_sequence);
            if !is_current_or_next || witness_sequence != recovered.maximum_mutation_sequence {
                return Err(ReceiptLedgerError::Corrupt(
                    "pending receipt mutation witness is not the next persisted mutation",
                ));
            }
        }
        let (active, active_file) = match existing_active {
            Some(existing) => existing,
            None => {
                let active_file =
                    open_or_create_owner_only_child(&receipts_file, ACTIVE_DIRECTORY_NAME)?;
                let active = receipts
                    .retain_directory_child(OsStr::new(ACTIVE_DIRECTORY_NAME))
                    .map_err(|error| {
                        storage_error("retain initialized receipt active directory", error)
                    })?;
                (active, active_file)
            }
        };
        if state_file_identity(&active_file)
            .map_err(|error| storage_error("identify receipt active directory", error))?
            != active.identity()
        {
            return Err(ReceiptLedgerError::Corrupt(
                "receipt active directory changed while retaining its named identity",
            ));
        }
        let store = Self {
            receipts,
            receipts_file,
            active,
            active_file,
            generation: Mutex::new(GenerationState {
                capability: generation,
                file: generation_file,
            }),
            generation_highwater: AtomicU64::new(persisted_generation),
            writer: Mutex::new(ReceiptCatalog::default()),
            _ownership_lock: ownership_lock,
        };
        store.verify_named_authority()?;
        check_optional_deadline(deadline)?;
        let confirmed_generation = store.generation()?;
        if confirmed_generation != persisted_generation {
            return Err(ReceiptLedgerError::Corrupt(
                "receipt generation changed during recovery",
            ));
        }
        check_optional_deadline(deadline)?;
        store.remove_standalone_copies(
            &recovered.catalog,
            &recovered.standalone_copies,
            deadline,
        )?;
        store.remove_active_staging(recovered.staging, deadline)?;
        store.remove_generation_staging(generation_staging, deadline)?;
        if persisted_generation < recovered.maximum_mutation_sequence {
            check_optional_deadline(deadline)?;
            store.publish_generation(recovered.maximum_mutation_sequence, None, deadline)?;
        }
        if let Some(recovery) = recovered.acknowledgement_recovery.take() {
            store.publish_replacement_record(
                &recovery.compact_record,
                &recovery.compact_encoded,
                deadline,
                || {},
            )?;
            match store.read_active_record_bytes(&recovery.compact_record.key_digest) {
                Ok(Some(committed)) if committed == recovery.compact_encoded => {}
                Ok(Some(_)) | Ok(None) | Err(_) => {
                    return Err(ReceiptLedgerError::CommitUncertain {
                        receipt_key_digest: recovery.compact_record.key_digest,
                    })
                }
            }
        }
        // An ExpiredDeletion row is the durable commit witness for logical
        // removal.  Its mutation sequence must become authoritative before the
        // witness is unlinked, otherwise a crash could resurrect the previous
        // generation without any evidence that the receipt was deleted.
        store.remove_active_staging(recovered.expired_deletions, deadline)?;
        check_optional_deadline(deadline)?;
        *store
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))? =
            recovered.catalog;
        check_optional_deadline(deadline)?;
        Ok(store)
    }

    pub fn generation(&self) -> Result<u64, ReceiptLedgerError> {
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        latch_catalog_result(&mut catalog, self.generation_under_writer_lock())
    }

    pub fn rotate_generation_for_test(
        &self,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<u64, ReceiptLedgerError> {
        let deadline = deadline.into();
        check_deadline(deadline)?;
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        let generation = latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let next = generation
            .checked_add(1)
            .ok_or(ReceiptLedgerError::Corrupt(
                "receipt generation exhausted u64",
            ))?;
        latch_catalog_result(
            &mut catalog,
            self.publish_generation(next, None, deadline.as_instant()),
        )?;
        Ok(next)
    }

    fn generation_under_writer_lock(&self) -> Result<u64, ReceiptLedgerError> {
        self.verify_named_authority()?;
        let mut generation = self
            .generation
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("generation reader lock was poisoned"))?;
        verify_state_owner_only(&generation.file)
            .map_err(|error| storage_error("verify generation record ownership", error))?;
        generation
            .file
            .seek(SeekFrom::Start(0))
            .map_err(|error| storage_error("rewind generation record", error))?;
        let mut bytes = Vec::new();
        Read::by_ref(&mut generation.file)
            .take((MAX_GENERATION_FILE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|error| storage_error("read generation record", error))?;
        let value = parse_generation(&bytes)?;
        drop(generation);
        self.verify_named_authority()?;
        Ok(value.max(self.generation_highwater.load(Ordering::Acquire)))
    }

    pub fn observe_stable_generation(
        &self,
    ) -> Result<StableReceiptLedgerObservation, ReceiptLedgerError> {
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        let generation_before =
            latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let generation_after =
            latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        if generation_after != generation_before {
            return latch_catalog_error(
                &mut catalog,
                ReceiptLedgerError::ConcurrentGenerationChange {
                    generation_before,
                    generation_after,
                },
            );
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        Ok(StableReceiptLedgerObservation {
            generation_before,
            generation_after,
        })
    }

    /// Returns the complete set of active receipt keys under the same stable
    /// writer/generation fence used by startup inspection. Tombstones are not
    /// recovery work and are intentionally excluded.
    pub fn recovery_keys(
        &self,
        deadline: Option<Instant>,
    ) -> Result<Vec<ReceiptKey>, ReceiptLedgerError> {
        check_optional_deadline(deadline)?;
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        let generation_before =
            latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mut keys = catalog
            .records
            .iter()
            .filter(|(_, entry)| !entry.is_tombstone())
            .map(|(digest, entry)| (digest.clone(), entry.record.key.clone()))
            .collect::<Vec<_>>();
        if keys.len() != catalog.live_count() {
            return latch_catalog_error(
                &mut catalog,
                ReceiptLedgerError::Corrupt(
                    "receipt startup catalog count contradicts its active keys",
                ),
            );
        }
        keys.sort_unstable_by(|(left, _), (right, _)| left.as_str().cmp(right.as_str()));
        let keys = keys.into_iter().map(|(_, key)| key).collect::<Vec<_>>();
        check_optional_deadline(deadline)?;
        let generation_after =
            latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        if generation_after != generation_before {
            return latch_catalog_error(
                &mut catalog,
                ReceiptLedgerError::ConcurrentGenerationChange {
                    generation_before,
                    generation_after,
                },
            );
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        Ok(keys)
    }

    pub fn snapshot_catalog(
        &self,
        authority: ReceiptLedgerCatalogSnapshotAuthority,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<ReceiptLedgerCatalogSnapshot, ReceiptLedgerError> {
        let deadline = deadline.into();
        check_deadline(deadline)?;
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        let observed = self.inspect_catalog_with_generation_under_stable_fence(
            &mut catalog,
            deadline.as_instant(),
            |catalog, generation| {
                let mut records = catalog.records.iter().collect::<Vec<_>>();
                records.sort_unstable_by(|(left, _), (right, _)| left.as_str().cmp(right.as_str()));
                let keys = records
                    .iter()
                    .filter(|(_, entry)| !entry.is_tombstone())
                    .map(|(_, entry)| entry.record.key.clone())
                    .collect::<Vec<_>>();
                let tombstones = records
                    .iter()
                    .filter(|(_, entry)| entry.is_tombstone())
                    .map(|(_, entry)| match entry.state()? {
                        ReceiptState::AcknowledgedTombstone(receipt) => Ok(receipt),
                        _ => Err(ReceiptLedgerError::Corrupt(
                            "tombstone catalog entry decoded as a live receipt",
                        )),
                    })
                    .collect::<Result<Vec<_>, _>>()?;

                let mut invocation_index = Vec::with_capacity(catalog.invocation_index.len());
                for (invocation_id, key_digest) in &catalog.invocation_index {
                    let entry =
                        catalog
                            .records
                            .get(key_digest)
                            .ok_or(ReceiptLedgerError::Corrupt(
                                "receipt invocation index points outside the catalog",
                            ))?;
                    if entry.record.key.invocation_id() != *invocation_id {
                        return Err(ReceiptLedgerError::Corrupt(
                            "receipt invocation index contradicts its catalog key",
                        ));
                    }
                    invocation_index.push((key_digest.clone(), entry.record.key.clone()));
                }
                invocation_index
                    .sort_unstable_by(|(left, _), (right, _)| left.as_str().cmp(right.as_str()));
                let invocation_index = invocation_index
                    .into_iter()
                    .map(|(_, key)| key)
                    .collect::<Vec<_>>();

                let mut reserved_task_index = Vec::with_capacity(catalog.reserved_task_index.len());
                for (reserved_task_id, key_digest) in &catalog.reserved_task_index {
                    let entry =
                        catalog
                            .records
                            .get(key_digest)
                            .ok_or(ReceiptLedgerError::Corrupt(
                                "receipt reserved-task index points outside the catalog",
                            ))?;
                    if entry.record.key.reserved_task_id() != *reserved_task_id {
                        return Err(ReceiptLedgerError::Corrupt(
                            "receipt reserved-task index contradicts its catalog key",
                        ));
                    }
                    reserved_task_index.push((key_digest.clone(), entry.record.key.clone()));
                }
                reserved_task_index
                    .sort_unstable_by(|(left, _), (right, _)| left.as_str().cmp(right.as_str()));
                let reserved_task_index = reserved_task_index
                    .into_iter()
                    .map(|(_, key)| key)
                    .collect::<Vec<_>>();

                Ok((
                    generation,
                    keys,
                    tombstones,
                    invocation_index,
                    reserved_task_index,
                    u64::try_from(catalog.live_count()).map_err(|_| {
                        ReceiptLedgerError::Corrupt("receipt catalog count does not fit telemetry")
                    })?,
                    catalog.actual_bytes,
                    catalog.reserved_result_bytes,
                    catalog.tombstone_bytes,
                ))
            },
        )?;
        let (
            generation,
            keys,
            tombstones,
            invocation_index,
            reserved_task_index,
            live_count,
            actual_bytes,
            reserved_result_bytes,
            tombstone_bytes,
        ) = match observed {
            Ok(observed) => observed,
            Err(error) => return latch_catalog_error(&mut catalog, error),
        };
        let snapshot = authority.seal(ReceiptLedgerCatalogSnapshotParts::new(
            generation,
            keys,
            tombstones,
            invocation_index,
            reserved_task_index,
            live_count,
            actual_bytes,
            reserved_result_bytes,
            tombstone_bytes,
        ));
        latch_catalog_result(&mut catalog, snapshot)
    }

    pub fn request_cancel_or_reserve(
        &self,
        key: ReceiptKey,
        cancel_reserved_at_epoch_ms: u64,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<CancelResolution, ReceiptLedgerError> {
        let deadline = deadline.into();
        check_deadline(deadline)?;
        let key_digest = receipt_key_digest(&key);
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        check_deadline(deadline)?;
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;

        if let Some(existing) = catalog.records.get(&key_digest) {
            if existing.record.key != key {
                return self.reject_before_mutation(
                    &mut catalog,
                    deadline,
                    ReceiptLedgerError::ReceiptDigestCollision,
                );
            }
            let persisted = self
                .read_entry_under_writer_lock(&mut catalog, &key_digest, deadline.as_instant())?
                .ok_or(ReceiptLedgerError::Corrupt(
                    "catalogued receipt row is missing",
                ))?;
            let state = match persisted.state() {
                Ok(state) => state,
                Err(error) => return latch_catalog_error(&mut catalog, error),
            };
            match state {
                ReceiptState::CancelReserved(receipt) => {
                    return Ok(CancelResolution::ExistingExact(receipt));
                }
                ReceiptState::AcknowledgedTombstone(receipt)
                    if cancel_reserved_at_epoch_ms >= receipt.expires_at_epoch_ms() =>
                {
                    self.reclaim_expired_tombstone_under_writer_lock(
                        &mut catalog,
                        &key_digest,
                        cancel_reserved_at_epoch_ms,
                        deadline,
                    )?;
                }
                ReceiptState::DirectTerminalUnacked(receipt)
                    if receipt
                        .terminal_epoch_ms()
                        .checked_add(DIRECT_TERMINAL_RETENTION_MS)
                        .is_some_and(|expires_at_epoch_ms| {
                            cancel_reserved_at_epoch_ms >= expires_at_epoch_ms
                        }) =>
                {
                    self.reclaim_expired_direct_terminal_under_writer_lock(
                        &mut catalog,
                        &key_digest,
                        cancel_reserved_at_epoch_ms,
                        deadline,
                    )?;
                }
                ReceiptState::Reserved(receipt) if receipt.cancel_requested() => {
                    return Ok(CancelResolution::ExistingWinner(Box::new(
                        ReceiptState::Reserved(receipt),
                    )));
                }
                ReceiptState::Reserved(_) => {
                    let cancelled = self.commit_reserved_cancel_under_writer_lock(
                        &mut catalog,
                        persisted,
                        deadline,
                    )?;
                    return Ok(CancelResolution::ExistingWinner(Box::new(
                        ReceiptState::Reserved(cancelled),
                    )));
                }
                winner => return Ok(CancelResolution::ExistingWinner(Box::new(winner))),
            }
        }

        self.prepare_new_admission_under_writer_lock(
            &mut catalog,
            &key,
            cancel_reserved_at_epoch_ms,
            deadline,
        )?;
        let generation = latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mutation_sequence = match generation.checked_add(1) {
            Some(sequence) => sequence,
            None => {
                return self.reject_before_mutation(
                    &mut catalog,
                    deadline,
                    ReceiptLedgerError::Corrupt("receipt generation exhausted u64"),
                )
            }
        };
        let record = build_cancel_reserved_record(
            key,
            key_digest.clone(),
            cancel_reserved_at_epoch_ms,
            mutation_sequence,
        );
        let (record, encoded) =
            match serialize_reserved_record(record, MAX_CANCEL_RESERVED_RECORD_BYTES) {
                Ok(serialized) => serialized,
                Err(error) => return self.reject_before_mutation(&mut catalog, deadline, error),
            };
        let encoded_bytes = match u64::try_from(encoded.len()) {
            Ok(encoded_bytes) => encoded_bytes,
            Err(_) => {
                return self.reject_before_mutation(
                    &mut catalog,
                    deadline,
                    ReceiptLedgerError::RecordTooLarge,
                )
            }
        };
        let entry = CatalogEntry {
            record: record.clone(),
            encoded_bytes,
        };
        if let Err(error) = validate_catalog_insert(&catalog, &entry, false) {
            return self.reject_before_mutation(&mut catalog, deadline, error);
        }
        if let Err(error) = self.publish_new_record(&record, &encoded, deadline, || {
            commit_catalog_insert(&mut catalog, entry);
        }) {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(&key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        match self.read_active_record_bytes(&key_digest) {
            Ok(Some(committed)) if committed.as_slice() == encoded.as_slice() => {}
            Ok(Some(_)) | Ok(None) | Err(_) => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest.clone(),
                });
            }
        }
        if check_deadline(deadline).is_err() || self.verify_named_authority().is_err() {
            catalog.unavailable = true;
            return Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: key_digest.clone(),
            });
        }
        let committed = match catalog.records.get(&key_digest).cloned() {
            Some(committed) if committed.record.same_record(&record) => committed,
            Some(_) | None => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                });
            }
        };
        match committed.state() {
            Ok(ReceiptState::CancelReserved(receipt)) => {
                Ok(CancelResolution::NewlyReserved(receipt))
            }
            Ok(_) | Err(_) => {
                catalog.unavailable = true;
                Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                })
            }
        }
    }

    pub fn reserve_batch(
        &self,
        requests: Vec<(ReceiptKey, OriginalCutoffDescriptor)>,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<Vec<ReserveOutcome>, ReceiptLedgerError> {
        let deadline = deadline.into();
        if requests.is_empty() || requests.len() > MAX_RECEIPT_MUTATION_BATCH_ROWS {
            return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported);
        }
        check_deadline(deadline)?;
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        let mut generation =
            latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mut unique_digests = HashSet::with_capacity(requests.len());
        let mut unique_invocations = HashSet::with_capacity(requests.len());
        let mut unique_tasks = HashSet::with_capacity(requests.len());
        let mut rows = Vec::with_capacity(requests.len());
        let mut entries = Vec::with_capacity(requests.len());
        for (key, cutoff) in &requests {
            let digest = receipt_key_digest(key);
            if catalog.records.contains_key(&digest)
                || catalog.invocation_index.contains_key(&key.invocation_id())
                || catalog
                    .reserved_task_index
                    .contains_key(&key.reserved_task_id())
                || !unique_digests.insert(digest.clone())
                || !unique_invocations.insert(key.invocation_id())
                || !unique_tasks.insert(key.reserved_task_id())
            {
                return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported);
            }
            generation = generation
                .checked_add(1)
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt generation exhausted u64",
                ))?;
            let record = build_reserved_record(
                key.clone(),
                digest,
                *cutoff,
                generation,
                ReceiptVersion::initial(),
                false,
            );
            let (record, encoded) =
                serialize_reserved_record(record, MAX_TASK_RECORD_ENVELOPE_BYTES as u64)?;
            let entry = CatalogEntry {
                record: record.clone(),
                encoded_bytes: encoded.len() as u64,
            };
            entries.push(entry);
            rows.push(ReceiptBatchRow { record, encoded });
        }
        validate_catalog_insert_batch(&catalog, &entries)?;
        self.publish_record_batch(&mut catalog, &rows, generation, deadline, move |catalog| {
            for entry in entries {
                commit_catalog_insert(catalog, entry);
            }
        })?;
        requests
            .iter()
            .map(|(key, _)| {
                let entry = catalog
                    .records
                    .get(&receipt_key_digest(key))
                    .cloned()
                    .ok_or(ReceiptLedgerError::ReceiptNotFound)?;
                Ok(ReserveOutcome::Created(entry.reservation()?))
            })
            .collect()
    }

    pub fn bind_reserved_actor_batch(
        &self,
        requests: Vec<(ReceiptKey, ReceiptVersion, SafeIdentityHash)>,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<Vec<ReservedReceipt>, ReceiptLedgerError> {
        let deadline = deadline.into();
        self.transition_reserved_batch(requests, false, deadline)
    }

    pub fn mark_reserved_begun_batch(
        &self,
        requests: Vec<(ReceiptKey, ReceiptVersion, SafeIdentityHash)>,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<Vec<ReservedReceipt>, ReceiptLedgerError> {
        let deadline = deadline.into();
        self.transition_reserved_batch(requests, true, deadline)
    }

    fn transition_reserved_batch(
        &self,
        requests: Vec<(ReceiptKey, ReceiptVersion, SafeIdentityHash)>,
        begun: bool,
        deadline: OperationDeadline,
    ) -> Result<Vec<ReservedReceipt>, ReceiptLedgerError> {
        if requests.is_empty() || requests.len() > MAX_RECEIPT_MUTATION_BATCH_ROWS {
            return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported);
        }
        check_deadline(deadline)?;
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        let mut generation =
            latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mut unique_digests = HashSet::with_capacity(requests.len());
        let mut rows = Vec::with_capacity(requests.len());
        let mut replacements = Vec::with_capacity(requests.len());
        for (key, expected_version, workspace_identity) in &requests {
            let digest = receipt_key_digest(key);
            if !unique_digests.insert(digest.clone()) {
                return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported);
            }
            let expected = catalog
                .records
                .get(&digest)
                .cloned()
                .ok_or(ReceiptLedgerError::ReceiptNotFound)?;
            if expected.record.key != *key || expected.record.record_version != *expected_version {
                return Err(ReceiptLedgerError::ReceiptVersionMismatch {
                    expected: *expected_version,
                    actual: expected.record.record_version,
                });
            }
            if expected.record.result_body_is_on_disk() {
                return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported);
            }
            let reserved = expected.reservation()?;
            let next_phase = if begun {
                match reserved.phase() {
                    ReservedPhase::ActorBound {
                        bound_workspace_identity,
                    } if bound_workspace_identity == workspace_identity => ReservedPhase::Begun {
                        bound_workspace_identity: workspace_identity.clone(),
                    },
                    _ => return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported),
                }
            } else if matches!(reserved.phase(), ReservedPhase::Unbound) {
                ReservedPhase::ActorBound {
                    bound_workspace_identity: workspace_identity.clone(),
                }
            } else {
                return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported);
            };
            generation = generation
                .checked_add(1)
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt generation exhausted u64",
                ))?;
            let next_version =
                expected_version
                    .checked_next()
                    .ok_or(ReceiptLedgerError::Corrupt(
                        "receipt record version exhausted u64",
                    ))?;
            let record =
                build_reserved_phase_record(&expected, next_phase, generation, next_version)?;
            let (record, encoded) =
                serialize_reserved_record(record, MAX_TASK_RECORD_ENVELOPE_BYTES as u64)?;
            let replacement = CatalogEntry {
                record: record.clone(),
                encoded_bytes: encoded.len() as u64,
            };
            replacements.push((expected, replacement));
            rows.push(ReceiptBatchRow { record, encoded });
        }
        validate_catalog_replace_batch(&catalog, &replacements)?;
        self.publish_record_batch(&mut catalog, &rows, generation, deadline, move |catalog| {
            for (_, replacement) in replacements {
                commit_catalog_replace(catalog, replacement);
            }
        })?;
        requests
            .iter()
            .map(|(key, _, _)| {
                catalog
                    .records
                    .get(&receipt_key_digest(key))
                    .ok_or(ReceiptLedgerError::ReceiptNotFound)?
                    .reservation()
            })
            .collect()
    }

    pub fn publish_direct_terminal_batch(
        &self,
        requests: Vec<(ReceiptKey, ReceiptVersion, u64, V5CanonicalTerminal)>,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<Vec<CommittedDirectPublication>, ReceiptLedgerError> {
        let deadline = deadline.into();
        if requests.is_empty() || requests.len() > MAX_RECEIPT_MUTATION_BATCH_ROWS {
            return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported);
        }
        check_deadline(deadline)?;
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        let mut generation =
            latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mut unique_digests = HashSet::with_capacity(requests.len());
        let mut rows = Vec::with_capacity(requests.len());
        let mut replacements = Vec::with_capacity(requests.len());
        let mut publications = Vec::with_capacity(requests.len());
        for (key, expected_version, terminal_epoch_ms, terminal) in &requests {
            let digest = receipt_key_digest(key);
            if !unique_digests.insert(digest.clone()) {
                return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported);
            }
            let expected = catalog
                .records
                .get(&digest)
                .cloned()
                .ok_or(ReceiptLedgerError::ReceiptNotFound)?;
            if expected.record.key != *key || expected.record.record_version != *expected_version {
                return Err(ReceiptLedgerError::ReceiptVersionMismatch {
                    expected: *expected_version,
                    actual: expected.record.record_version,
                });
            }
            if expected.record.result_body_is_on_disk() {
                return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported);
            }
            let reserved = expected.reservation()?;
            let next_version =
                expected_version
                    .checked_next()
                    .ok_or(ReceiptLedgerError::Corrupt(
                        "receipt record version exhausted u64",
                    ))?;
            let generation_before = generation;
            generation = generation
                .checked_add(1)
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt generation exhausted u64",
                ))?;
            let prepared = prepare_direct_terminal(
                DirectReceiptWriteSlot::new(
                    key,
                    *expected_version,
                    next_version,
                    generation_before,
                    generation,
                    *reserved.original_cutoff(),
                )?,
                terminal.clone(),
                *terminal_epoch_ms,
            )?;
            let (prepared_record, wire_frame) = prepared.into_parts();
            let binding = prepared_record.binding();
            let record = StoredActiveReceiptV1 {
                schema_version: RECEIPT_RECORD_SCHEMA_VERSION,
                mutation_sequence: binding.mutation_sequence(),
                record_version: binding.committed_version(),
                key: binding.key().clone(),
                key_digest: binding.key_digest().clone(),
                lifecycle: StoredActiveLifecycleV1::DirectTerminalUnacked {
                    original_cutoff: binding.original_cutoff(),
                    terminal_epoch_ms: binding.terminal_epoch_ms(),
                    terminal_digest: binding.terminal_digest().clone(),
                    terminal: prepared_record.terminal().outcome_shared(),
                },
            };
            let encoded = prepared_record.bytes().to_vec();
            let replacement = CatalogEntry {
                record: record.clone(),
                encoded_bytes: prepared_record.encoded_bytes(),
            };
            replacements.push((expected, replacement));
            let receipt = DirectTerminalUnackedReceipt::new(
                ReceiptRecordHeader::new(
                    binding.key().clone(),
                    binding.key_digest().clone(),
                    binding.committed_version(),
                    binding.mutation_sequence(),
                    prepared_record.encoded_bytes(),
                ),
                binding.original_cutoff(),
                binding.terminal_epoch_ms(),
                prepared_record.terminal().clone(),
                prepared_record.reserved_result_bytes(),
            );
            publications.push(CommittedDirectPublication::with_prepared_record(
                receipt,
                wire_frame,
                prepared_record,
            ));
            rows.push(ReceiptBatchRow { record, encoded });
        }
        validate_catalog_replace_batch(&catalog, &replacements)?;
        self.checkpoint_standalone_reservations(&mut catalog, &replacements, deadline)?;
        self.publish_record_batch(&mut catalog, &rows, generation, deadline, move |catalog| {
            for (_, replacement) in replacements {
                commit_catalog_replace(catalog, replacement);
            }
        })?;
        Ok(publications)
    }

    pub fn acknowledge_direct_batch(
        &self,
        requests: Vec<(ReceiptKey, TerminalDigest, u64)>,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<Vec<AcknowledgedTombstoneReceipt>, ReceiptLedgerError> {
        let deadline = deadline.into();
        if requests.is_empty() || requests.len() > MAX_RECEIPT_MUTATION_BATCH_ROWS {
            return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported);
        }
        check_deadline(deadline)?;
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        let mut generation =
            latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mut unique_digests = HashSet::with_capacity(requests.len());
        let mut rows = Vec::with_capacity(requests.len());
        let mut replacements = Vec::with_capacity(requests.len());
        let mut acknowledgements = Vec::with_capacity(requests.len());
        for (key, terminal_digest, acknowledged_at_epoch_ms) in &requests {
            let digest = receipt_key_digest(key);
            if !unique_digests.insert(digest.clone()) {
                return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported);
            }
            let expected = catalog
                .records
                .get(&digest)
                .cloned()
                .ok_or(ReceiptLedgerError::ReceiptNotFound)?;
            // The digest in the catalog identifies the body; no body is read.
            let Some(committed_digest) = expected.direct_terminal_digest() else {
                return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported);
            };
            if committed_digest != terminal_digest {
                return Err(ReceiptLedgerError::TerminalMismatch);
            }
            generation = generation
                .checked_add(1)
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt generation exhausted u64",
                ))?;
            let record = StoredActiveReceiptV1 {
                schema_version: RECEIPT_RECORD_SCHEMA_VERSION,
                mutation_sequence: generation,
                record_version: expected.record.record_version.checked_next().ok_or(
                    ReceiptLedgerError::Corrupt("receipt record version exhausted u64"),
                )?,
                key: key.clone(),
                key_digest: digest,
                lifecycle: StoredActiveLifecycleV1::AcknowledgedTombstone {
                    terminal_digest: terminal_digest.clone(),
                    acknowledged_at_epoch_ms: *acknowledged_at_epoch_ms,
                },
            };
            let (record, encoded) =
                serialize_reserved_record(record, MAX_ACKNOWLEDGED_TOMBSTONE_BYTES)?;
            let replacement = CatalogEntry {
                record: record.clone(),
                encoded_bytes: encoded.len() as u64,
            };
            replacements.push((expected, replacement));
            acknowledgements.push(AcknowledgedTombstoneReceipt::new(
                key.clone(),
                receipt_key_digest(key),
                terminal_digest.clone(),
                *acknowledged_at_epoch_ms,
                encoded.len() as u64,
            )?);
            rows.push(ReceiptBatchRow { record, encoded });
        }
        if let Some(backing) = catalog.tombstone_compaction_backing.clone() {
            let batch =
                latch_catalog_result(&mut catalog, self.read_verified_receipt_batch(&backing))?;
            let mut compacted = batch
                .rows
                .into_iter()
                .map(|row| row.record)
                .filter(|record| {
                    let digest = &record.key_digest;
                    catalog.batch_backing.get(digest) == Some(&backing)
                        && catalog
                            .records
                            .get(digest)
                            .is_some_and(|entry| entry.is_tombstone() && entry.record == *record)
                })
                .collect::<Vec<_>>();
            compacted.sort_unstable_by(|left, right| {
                left.key_digest.as_str().cmp(right.key_digest.as_str())
            });
            if rows.len().saturating_add(compacted.len()) <= MAX_RECEIPT_BATCH_ENVELOPE_ROWS {
                for record in compacted {
                    let (record, encoded) =
                        serialize_reserved_record(record, MAX_ACKNOWLEDGED_TOMBSTONE_BYTES)?;
                    rows.push(ReceiptBatchRow { record, encoded });
                }
            }
        }
        validate_catalog_replace_batch(&catalog, &replacements)?;
        self.publish_record_batch(&mut catalog, &rows, generation, deadline, move |catalog| {
            for (_, replacement) in replacements {
                commit_catalog_replace(catalog, replacement);
            }
        })?;
        Ok(acknowledgements)
    }

    pub fn publish_cancelled_direct_batch(
        &self,
        requests: Vec<(ReceiptKey, OriginalCutoffDescriptor)>,
        terminal_epoch_ms: u64,
        terminal: V5CanonicalTerminal,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<Vec<DirectTerminalUnackedReceipt>, ReceiptLedgerError> {
        let deadline = deadline.into();
        observation::mark(
            "receipt.cancel_batch",
            "build_enter",
            deadline.remaining_at(Instant::now()),
        );
        if requests.is_empty() || requests.len() > 32 {
            return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported);
        }
        if !matches!(terminal.outcome(), ReceiptTerminalOutcome::Cancelled) {
            return Err(ReceiptLedgerError::TerminalMismatch);
        }
        check_deadline(deadline)?;
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        let mut unique_invocations = HashSet::with_capacity(requests.len());
        let mut unique_tasks = HashSet::with_capacity(requests.len());
        let mut unique_digests = HashSet::with_capacity(requests.len());
        for (key, _) in &requests {
            if !unique_invocations.insert(key.invocation_id())
                || !unique_tasks.insert(key.reserved_task_id())
                || !unique_digests.insert(receipt_key_digest(key))
            {
                return Err(ReceiptLedgerError::InvocationIdentityMismatch);
            }
        }

        let mut generation =
            latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mut shadow = catalog.clone();
        for (key, cutoff) in &requests {
            generation = generation
                .checked_add(1)
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt generation exhausted u64",
                ))?;
            let record = build_cancel_reserved_record(
                key.clone(),
                receipt_key_digest(key),
                cutoff.accepted_epoch_ms(),
                generation,
            );
            let (record, encoded) =
                serialize_reserved_record(record, MAX_CANCEL_RESERVED_RECORD_BYTES)?;
            let entry = CatalogEntry {
                record: record.clone(),
                encoded_bytes: u64::try_from(encoded.len())
                    .map_err(|_| ReceiptLedgerError::RecordTooLarge)?,
            };
            validate_catalog_insert(&shadow, &entry, false)?;
            commit_catalog_insert(&mut shadow, entry);
            let _ = encoded;
        }

        for (key, cutoff) in &requests {
            let digest = receipt_key_digest(key);
            let expected = shadow
                .records
                .get(&digest)
                .cloned()
                .ok_or(ReceiptLedgerError::ReceiptNotFound)?;
            generation = generation
                .checked_add(1)
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt generation exhausted u64",
                ))?;
            let record = build_reserved_record(
                key.clone(),
                digest,
                *cutoff,
                generation,
                expected.record.record_version.checked_next().ok_or(
                    ReceiptLedgerError::Corrupt("receipt record version exhausted u64"),
                )?,
                true,
            );
            let (record, encoded) =
                serialize_reserved_record(record, MAX_TASK_RECORD_ENVELOPE_BYTES as u64)?;
            let replacement = CatalogEntry {
                record: record.clone(),
                encoded_bytes: u64::try_from(encoded.len())
                    .map_err(|_| ReceiptLedgerError::RecordTooLarge)?,
            };
            validate_catalog_replace(&shadow, &expected, &replacement)?;
            commit_catalog_replace(&mut shadow, replacement);
            let _ = encoded;
        }

        let mut rows = Vec::with_capacity(requests.len());
        for (key, cutoff) in &requests {
            let digest = receipt_key_digest(key);
            let expected = shadow
                .records
                .get(&digest)
                .cloned()
                .ok_or(ReceiptLedgerError::ReceiptNotFound)?;
            let expected_version = expected.record.record_version;
            let committed_version =
                expected_version
                    .checked_next()
                    .ok_or(ReceiptLedgerError::Corrupt(
                        "receipt record version exhausted u64",
                    ))?;
            let generation_before = generation;
            generation = generation
                .checked_add(1)
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt generation exhausted u64",
                ))?;
            let prepared = prepare_direct_terminal(
                DirectReceiptWriteSlot::new(
                    key,
                    expected_version,
                    committed_version,
                    generation_before,
                    generation,
                    *cutoff,
                )?,
                terminal.clone(),
                terminal_epoch_ms,
            )?;
            let prepared_record = prepared.record();
            let binding = prepared_record.binding();
            let record = StoredActiveReceiptV1 {
                schema_version: RECEIPT_RECORD_SCHEMA_VERSION,
                mutation_sequence: binding.mutation_sequence(),
                record_version: binding.committed_version(),
                key: binding.key().clone(),
                key_digest: binding.key_digest().clone(),
                lifecycle: StoredActiveLifecycleV1::DirectTerminalUnacked {
                    original_cutoff: binding.original_cutoff(),
                    terminal_epoch_ms: binding.terminal_epoch_ms(),
                    terminal_digest: binding.terminal_digest().clone(),
                    terminal: prepared_record.terminal().outcome_shared(),
                },
            };
            let encoded = prepared_record.bytes().to_vec();
            let replacement = CatalogEntry {
                record: record.clone(),
                encoded_bytes: prepared_record.encoded_bytes(),
            };
            validate_catalog_replace(&shadow, &expected, &replacement)?;
            commit_catalog_replace(&mut shadow, replacement);
            rows.push(ReceiptBatchRow {
                record,
                encoded,
                // The three lifecycle transitions above form one coordinated
                // cancel-before-submit transaction.  No intermediate state is
                // externally observable, so only the final winner is made
                // durable.  Mutation sequences and record versions still
                // account for every logical transition.
            });
        }
        observation::mark(
            "receipt.cancel_batch",
            "build_complete",
            deadline.remaining_at(Instant::now()),
        );
        self.publish_record_batch(&mut catalog, &rows, generation, deadline, move |catalog| {
            *catalog = shadow;
        })?;
        requests
            .iter()
            .map(|(key, _)| {
                let digest = receipt_key_digest(key);
                let entry = catalog
                    .records
                    .get(&digest)
                    .cloned()
                    .ok_or(ReceiptLedgerError::ReceiptNotFound)?;
                match entry.with_result_body(&terminal).state()? {
                    ReceiptState::DirectTerminalUnacked(receipt) => Ok(receipt),
                    _ => Err(ReceiptLedgerError::ReceiptRowPresentUnsupported),
                }
            })
            .collect()
    }

    fn commit_reserved_cancel_under_writer_lock(
        &self,
        catalog: &mut ReceiptCatalog,
        persisted: CatalogEntry,
        deadline: OperationDeadline,
    ) -> Result<ReservedReceipt, ReceiptLedgerError> {
        let key_digest = persisted.record.key_digest.clone();
        let expected_version = persisted.record.record_version;
        let next_record_version =
            expected_version
                .checked_next()
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt record version exhausted u64",
                ))?;
        let generation = latch_catalog_result(catalog, self.generation_under_writer_lock())?;
        let mutation_sequence = generation
            .checked_add(1)
            .ok_or(ReceiptLedgerError::Corrupt(
                "receipt generation exhausted u64",
            ))?;
        let record =
            build_reserved_cancel_record(&persisted, mutation_sequence, next_record_version)?;
        let (record, encoded) =
            serialize_reserved_record(record, MAX_TASK_RECORD_ENVELOPE_BYTES as u64)?;
        let replacement = CatalogEntry {
            record: record.clone(),
            encoded_bytes: u64::try_from(encoded.len())
                .map_err(|_| ReceiptLedgerError::RecordTooLarge)?,
        };
        validate_catalog_replace(catalog, &persisted, &replacement)?;
        if let Err(error) =
            self.publish_replacement_record(&record, &encoded, deadline.as_instant(), || {
                commit_catalog_replace(catalog, replacement);
            })
        {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(&key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        match self.read_active_record_bytes(&key_digest) {
            Ok(Some(committed)) if committed == encoded => {}
            Ok(Some(_)) | Ok(None) | Err(_) => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                });
            }
        }
        let committed =
            catalog
                .records
                .get(&key_digest)
                .ok_or(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest.clone(),
                })?;
        committed.reservation()
    }

    fn prepare_new_admission_under_writer_lock(
        &self,
        catalog: &mut ReceiptCatalog,
        key: &ReceiptKey,
        observed_at_epoch_ms: u64,
        deadline: OperationDeadline,
    ) -> Result<(), ReceiptLedgerError> {
        let mut reclaim = Vec::with_capacity(2);
        if let Some(digest) = catalog.invocation_index.get(&key.invocation_id()).cloned() {
            let expired = match catalog_entry_is_expired_identity_reclaimable(
                catalog,
                &digest,
                observed_at_epoch_ms,
            ) {
                Ok(expired) => expired,
                Err(error) => return latch_catalog_error(catalog, error),
            };
            if !expired {
                return self.reject_before_mutation(
                    catalog,
                    deadline,
                    ReceiptLedgerError::InvocationIdentityMismatch,
                );
            }
            reclaim.push(digest);
        }
        if let Some(digest) = catalog
            .reserved_task_index
            .get(&key.reserved_task_id())
            .cloned()
        {
            let expired = match catalog_entry_is_expired_identity_reclaimable(
                catalog,
                &digest,
                observed_at_epoch_ms,
            ) {
                Ok(expired) => expired,
                Err(error) => return latch_catalog_error(catalog, error),
            };
            if !expired {
                return self.reject_before_mutation(
                    catalog,
                    deadline,
                    ReceiptLedgerError::ReservedTaskIdentityMismatch,
                );
            }
            reclaim.push(digest);
        }
        reclaim.sort_unstable_by(|left, right| left.as_str().cmp(right.as_str()));
        reclaim.dedup();

        for digest in reclaim {
            match catalog
                .records
                .get(&digest)
                .map(|entry| &entry.record.lifecycle)
            {
                Some(StoredActiveLifecycleV1::AcknowledgedTombstone { .. }) => {
                    self.reclaim_expired_tombstone_under_writer_lock(
                        catalog,
                        &digest,
                        observed_at_epoch_ms,
                        deadline,
                    )?;
                }
                Some(StoredActiveLifecycleV1::DirectTerminalUnacked { .. }) => {
                    self.reclaim_expired_direct_terminal_under_writer_lock(
                        catalog,
                        &digest,
                        observed_at_epoch_ms,
                        deadline,
                    )?;
                }
                Some(_) => {
                    return latch_catalog_error(
                        catalog,
                        ReceiptLedgerError::Corrupt(
                            "identity reclamation candidate changed lifecycle",
                        ),
                    )
                }
                None => {
                    return latch_catalog_error(
                        catalog,
                        ReceiptLedgerError::Corrupt("identity reclamation candidate disappeared"),
                    )
                }
            }
        }
        Ok(())
    }

    pub fn reserve(
        &self,
        key: ReceiptKey,
        original_cutoff: OriginalCutoffDescriptor,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<ReserveOutcome, ReceiptLedgerError> {
        let deadline = deadline.into();
        check_deadline(deadline)?;
        let key_digest = receipt_key_digest(&key);
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        #[cfg(test)]
        run_after_reserve_catalog_lock_hook_for_test();
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        check_deadline(deadline)?;
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;

        if let Some(existing) = catalog.records.get(&key_digest) {
            if existing.record.key != key {
                return self.reject_before_mutation(
                    &mut catalog,
                    deadline,
                    ReceiptLedgerError::ReceiptDigestCollision,
                );
            }
            let persisted = self
                .read_entry_under_writer_lock(&mut catalog, &key_digest, deadline.as_instant())?
                .ok_or(ReceiptLedgerError::Corrupt(
                    "catalogued receipt row is missing",
                ))?;
            let state = match persisted.state() {
                Ok(state) => state,
                Err(error) => return latch_catalog_error(&mut catalog, error),
            };
            match state {
                ReceiptState::CancelReserved(_) => {
                    return self.convert_cancel_reserved_to_submit(
                        &mut catalog,
                        persisted,
                        key,
                        original_cutoff,
                        deadline,
                    )
                }
                ReceiptState::AcknowledgedTombstone(receipt)
                    if original_cutoff.accepted_epoch_ms() >= receipt.expires_at_epoch_ms() =>
                {
                    self.reclaim_expired_tombstone_under_writer_lock(
                        &mut catalog,
                        &key_digest,
                        original_cutoff.accepted_epoch_ms(),
                        deadline,
                    )?;
                }
                ReceiptState::DirectTerminalUnacked(receipt)
                    if receipt
                        .terminal_epoch_ms()
                        .checked_add(DIRECT_TERMINAL_RETENTION_MS)
                        .is_some_and(|expires_at_epoch_ms| {
                            original_cutoff.accepted_epoch_ms() >= expires_at_epoch_ms
                        }) =>
                {
                    self.reclaim_expired_direct_terminal_under_writer_lock(
                        &mut catalog,
                        &key_digest,
                        original_cutoff.accepted_epoch_ms(),
                        deadline,
                    )?;
                }
                state => return Ok(ReserveOutcome::ExistingExact(state)),
            }
        }

        self.prepare_new_admission_under_writer_lock(
            &mut catalog,
            &key,
            original_cutoff.accepted_epoch_ms(),
            deadline,
        )?;

        let generation = latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mutation_sequence = match generation.checked_add(1) {
            Some(sequence) => sequence,
            None => {
                return self.reject_before_mutation(
                    &mut catalog,
                    deadline,
                    ReceiptLedgerError::Corrupt("receipt generation exhausted u64"),
                )
            }
        };
        let record = build_reserved_record(
            key,
            key_digest.clone(),
            original_cutoff,
            mutation_sequence,
            ReceiptVersion::initial(),
            false,
        );
        let (record, encoded) =
            match serialize_reserved_record(record, MAX_TASK_RECORD_ENVELOPE_BYTES as u64) {
                Ok(serialized) => serialized,
                Err(error) => return self.reject_before_mutation(&mut catalog, deadline, error),
            };
        let encoded_bytes = match u64::try_from(encoded.len()) {
            Ok(encoded_bytes) => encoded_bytes,
            Err(_) => {
                return self.reject_before_mutation(
                    &mut catalog,
                    deadline,
                    ReceiptLedgerError::RecordTooLarge,
                )
            }
        };
        let next_actual_bytes = match catalog.actual_bytes.checked_add(encoded_bytes) {
            Some(next_actual_bytes) => next_actual_bytes,
            None => {
                return self.reject_before_mutation(
                    &mut catalog,
                    deadline,
                    ReceiptLedgerError::CapacityExceeded,
                )
            }
        };
        let derived_reserved_result_bytes =
            match MAX_RECEIPT_ENTITLEMENT_BYTES.checked_sub(encoded_bytes) {
                Some(bytes) => bytes,
                None => {
                    return self.reject_before_mutation(
                        &mut catalog,
                        deadline,
                        ReceiptLedgerError::RecordTooLarge,
                    )
                }
            };
        let next_reserved_bytes = match catalog
            .reserved_result_bytes
            .checked_add(derived_reserved_result_bytes)
        {
            Some(next_reserved_bytes) => next_reserved_bytes,
            None => {
                return self.reject_before_mutation(
                    &mut catalog,
                    deadline,
                    ReceiptLedgerError::CapacityExceeded,
                )
            }
        };
        if next_actual_bytes.checked_add(next_reserved_bytes).is_none() {
            return self.reject_before_mutation(
                &mut catalog,
                deadline,
                ReceiptLedgerError::CapacityExceeded,
            );
        }

        let entry = CatalogEntry {
            record: record.clone(),
            encoded_bytes,
        };
        if let Err(error) = validate_catalog_insert(&catalog, &entry, false) {
            return self.reject_before_mutation(&mut catalog, deadline, error);
        }
        if let Err(error) = self.publish_new_record(&record, &encoded, deadline, || {
            commit_catalog_insert(&mut catalog, entry);
        }) {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(&key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        match self.read_active_record_bytes(&key_digest) {
            Ok(Some(committed)) if committed.as_slice() == encoded.as_slice() => {}
            Ok(Some(_)) | Ok(None) | Err(_) => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                });
            }
        }
        if check_deadline(deadline).is_err() || self.verify_named_authority().is_err() {
            catalog.unavailable = true;
            return Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: key_digest.clone(),
            });
        }
        let committed = match catalog.records.get(&key_digest) {
            Some(committed) if committed.record.same_record(&record) => committed,
            Some(_) | None => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                });
            }
        };
        Ok(ReserveOutcome::Created(committed.reservation()?))
    }

    pub fn bind_reserved_actor(
        &self,
        key: &ReceiptKey,
        expected_version: ReceiptVersion,
        bound_workspace_identity: SafeIdentityHash,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<ReservedReceipt, ReceiptLedgerError> {
        let deadline = deadline.into();
        self.transition_reserved_phase(
            key,
            expected_version,
            ReservedPhaseTransition::BindActor(bound_workspace_identity),
            deadline,
        )
    }

    pub fn mark_reserved_begun(
        &self,
        key: &ReceiptKey,
        expected_version: ReceiptVersion,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<ReservedReceipt, ReceiptLedgerError> {
        let deadline = deadline.into();
        self.transition_reserved_phase(
            key,
            expected_version,
            ReservedPhaseTransition::MarkBegun,
            deadline,
        )
    }

    pub fn promise_task_unbound(
        &self,
        key: &ReceiptKey,
        expected_version: ReceiptVersion,
        created_at_epoch_ms: u64,
        ttl_ms: u64,
        poll_interval_ms: u64,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<TaskPromisedUnboundReceipt, ReceiptLedgerError> {
        let deadline = deadline.into();
        check_deadline(deadline)?;
        let task = ReceiptTaskProjection::new(
            key.reserved_task_id(),
            key.invocation_id(),
            created_at_epoch_ms,
            created_at_epoch_ms,
            ttl_ms,
            poll_interval_ms,
            1,
        )?;
        let key_digest = receipt_key_digest(key);
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        let expected = catalog
            .records
            .get(&key_digest)
            .cloned()
            .ok_or(ReceiptLedgerError::ReceiptNotFound)?;
        if &expected.record.key != key {
            return latch_catalog_error(&mut catalog, ReceiptLedgerError::ReceiptDigestCollision);
        }
        let persisted = self
            .read_entry_under_writer_lock(&mut catalog, &key_digest, deadline.as_instant())?
            .ok_or(ReceiptLedgerError::Corrupt(
                "catalogued receipt row is missing",
            ))?;
        if persisted != expected {
            return latch_catalog_error(
                &mut catalog,
                ReceiptLedgerError::Corrupt("catalogued receipt row changed on disk"),
            );
        }
        if persisted.record.record_version != expected_version {
            return Err(ReceiptLedgerError::ReceiptVersionMismatch {
                expected: expected_version,
                actual: persisted.record.record_version,
            });
        }
        let reserved = persisted.reservation()?;
        if !matches!(reserved.phase(), ReservedPhase::Unbound) {
            return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported);
        }
        let next_record_version =
            expected_version
                .checked_next()
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt record version exhausted u64",
                ))?;
        let generation = latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mutation_sequence = generation
            .checked_add(1)
            .ok_or(ReceiptLedgerError::Corrupt(
                "receipt generation exhausted u64",
            ))?;
        let record = StoredActiveReceiptV1 {
            schema_version: RECEIPT_RECORD_SCHEMA_VERSION,
            mutation_sequence,
            record_version: next_record_version,
            key: key.clone(),
            key_digest: key_digest.clone(),
            lifecycle: StoredActiveLifecycleV1::TaskPromisedUnbound {
                original_cutoff: *reserved.original_cutoff(),
                task_id: task.task_id(),
                invocation_id: task.invocation_id(),
                created_at_epoch_ms: task.created_at_epoch_ms(),
                updated_at_epoch_ms: task.updated_at_epoch_ms(),
                ttl_ms: task.ttl_ms(),
                poll_interval_ms: task.poll_interval_ms(),
                task_version: task.version(),
                cancel_requested: reserved.cancel_requested(),
            },
        };
        let (record, encoded) =
            serialize_reserved_record(record, MAX_TASK_RECORD_ENVELOPE_BYTES as u64)?;
        let replacement = CatalogEntry {
            record: record.clone(),
            encoded_bytes: u64::try_from(encoded.len())
                .map_err(|_| ReceiptLedgerError::RecordTooLarge)?,
        };
        validate_catalog_replace(&catalog, &expected, &replacement)?;
        if let Err(error) =
            self.publish_replacement_record(&record, &encoded, deadline.as_instant(), || {
                commit_catalog_replace(&mut catalog, replacement);
            })
        {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(&key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        match self.read_active_record_bytes(&key_digest) {
            Ok(Some(committed)) if committed == encoded => {}
            Ok(Some(_)) | Ok(None) | Err(_) => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                });
            }
        }
        let committed =
            catalog
                .records
                .get(&key_digest)
                .ok_or(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest.clone(),
                })?;
        match committed.state()? {
            ReceiptState::TaskPromisedUnbound(receipt) => Ok(receipt),
            _ => Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: key_digest,
            }),
        }
    }

    pub fn bind_promised_task_actor(
        &self,
        key: &ReceiptKey,
        expected_version: ReceiptVersion,
        workspace_identity_hash: SafeIdentityHash,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<TaskPromisedActorBoundReceipt, ReceiptLedgerError> {
        let deadline = deadline.into();
        check_deadline(deadline)?;
        let key_digest = receipt_key_digest(key);
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        let expected = catalog
            .records
            .get(&key_digest)
            .cloned()
            .ok_or(ReceiptLedgerError::ReceiptNotFound)?;
        if &expected.record.key != key {
            return latch_catalog_error(&mut catalog, ReceiptLedgerError::ReceiptDigestCollision);
        }
        let persisted = self
            .read_entry_under_writer_lock(&mut catalog, &key_digest, deadline.as_instant())?
            .ok_or(ReceiptLedgerError::Corrupt(
                "catalogued receipt row is missing",
            ))?;
        if persisted != expected {
            return latch_catalog_error(
                &mut catalog,
                ReceiptLedgerError::Corrupt("catalogued receipt row changed on disk"),
            );
        }
        if persisted.record.record_version != expected_version {
            return Err(ReceiptLedgerError::ReceiptVersionMismatch {
                expected: expected_version,
                actual: persisted.record.record_version,
            });
        }
        let original_cutoff = match &persisted.record.lifecycle {
            StoredActiveLifecycleV1::TaskPromisedUnbound {
                original_cutoff, ..
            } => *original_cutoff,
            _ => return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported),
        };
        let promised = match persisted.state()? {
            ReceiptState::TaskPromisedUnbound(promised) => promised,
            _ => return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported),
        };
        let link = TaskLinkReference::new(
            key_digest.clone(),
            promised.task().task_id(),
            promised.task().invocation_id(),
            workspace_identity_hash.clone(),
        );
        let next_record_version =
            expected_version
                .checked_next()
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt record version exhausted u64",
                ))?;
        let generation = latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mutation_sequence = generation
            .checked_add(1)
            .ok_or(ReceiptLedgerError::Corrupt(
                "receipt generation exhausted u64",
            ))?;
        let task = promised.task();
        let record = StoredActiveReceiptV1 {
            schema_version: RECEIPT_RECORD_SCHEMA_VERSION,
            mutation_sequence,
            record_version: next_record_version,
            key: key.clone(),
            key_digest: key_digest.clone(),
            lifecycle: StoredActiveLifecycleV1::TaskPromisedActorBound {
                original_cutoff,
                task_id: task.task_id(),
                invocation_id: task.invocation_id(),
                created_at_epoch_ms: task.created_at_epoch_ms(),
                updated_at_epoch_ms: task.updated_at_epoch_ms(),
                ttl_ms: task.ttl_ms(),
                poll_interval_ms: task.poll_interval_ms(),
                task_version: task.version(),
                workspace_identity_hash,
                task_link_digest: link.digest().clone(),
                cancel_requested: promised.cancel_requested(),
            },
        };
        let (record, encoded) =
            serialize_reserved_record(record, MAX_TASK_RECORD_ENVELOPE_BYTES as u64)?;
        let replacement = CatalogEntry {
            record: record.clone(),
            encoded_bytes: u64::try_from(encoded.len())
                .map_err(|_| ReceiptLedgerError::RecordTooLarge)?,
        };
        validate_catalog_replace(&catalog, &expected, &replacement)?;
        if let Err(error) =
            self.publish_replacement_record(&record, &encoded, deadline.as_instant(), || {
                commit_catalog_replace(&mut catalog, replacement);
            })
        {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(&key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        match self.read_active_record_bytes(&key_digest) {
            Ok(Some(committed)) if committed == encoded => {}
            Ok(Some(_)) | Ok(None) | Err(_) => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                });
            }
        }
        let committed =
            catalog
                .records
                .get(&key_digest)
                .ok_or(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest.clone(),
                })?;
        match committed.state()? {
            ReceiptState::TaskPromisedActorBound(receipt) => Ok(receipt),
            _ => Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: key_digest,
            }),
        }
    }

    pub fn begin_bound_task_handoff(
        &self,
        key: &ReceiptKey,
        expected_version: ReceiptVersion,
        created_at_epoch_ms: u64,
        ttl_ms: u64,
        poll_interval_ms: u64,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<TaskHandoffActorBoundReceipt, ReceiptLedgerError> {
        let deadline = deadline.into();
        check_deadline(deadline)?;
        let task = ReceiptTaskProjection::new(
            key.reserved_task_id(),
            key.invocation_id(),
            created_at_epoch_ms,
            created_at_epoch_ms,
            ttl_ms,
            poll_interval_ms,
            1,
        )?;
        let key_digest = receipt_key_digest(key);
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        let expected = catalog
            .records
            .get(&key_digest)
            .cloned()
            .ok_or(ReceiptLedgerError::ReceiptNotFound)?;
        if &expected.record.key != key {
            return latch_catalog_error(&mut catalog, ReceiptLedgerError::ReceiptDigestCollision);
        }
        let persisted = self
            .read_entry_under_writer_lock(&mut catalog, &key_digest, deadline.as_instant())?
            .ok_or(ReceiptLedgerError::Corrupt(
                "catalogued receipt row is missing",
            ))?;
        if persisted != expected {
            return latch_catalog_error(
                &mut catalog,
                ReceiptLedgerError::Corrupt("catalogued receipt row changed on disk"),
            );
        }
        if persisted.record.record_version != expected_version {
            return Err(ReceiptLedgerError::ReceiptVersionMismatch {
                expected: expected_version,
                actual: persisted.record.record_version,
            });
        }
        let (original_cutoff, workspace_identity_hash, phase, cancel_requested) =
            match &persisted.record.lifecycle {
                StoredActiveLifecycleV1::ReservedActorBound {
                    original_cutoff,
                    bound_workspace_identity,
                    cancel_requested,
                    ..
                } => (
                    *original_cutoff,
                    bound_workspace_identity.clone(),
                    AttemptPhase::NotBegun,
                    *cancel_requested,
                ),
                StoredActiveLifecycleV1::ReservedBegun {
                    original_cutoff,
                    bound_workspace_identity,
                    cancel_requested,
                    ..
                } => (
                    *original_cutoff,
                    bound_workspace_identity.clone(),
                    AttemptPhase::Begun,
                    *cancel_requested,
                ),
                StoredActiveLifecycleV1::TaskPromisedActorBound {
                    original_cutoff,
                    workspace_identity_hash,
                    cancel_requested,
                    ..
                } => (
                    *original_cutoff,
                    workspace_identity_hash.clone(),
                    AttemptPhase::NotBegun,
                    *cancel_requested,
                ),
                _ => return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported),
            };
        let link = TaskLinkReference::new(
            key_digest.clone(),
            task.task_id(),
            task.invocation_id(),
            workspace_identity_hash.clone(),
        );
        let next_record_version =
            expected_version
                .checked_next()
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt record version exhausted u64",
                ))?;
        let generation = latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mutation_sequence = generation
            .checked_add(1)
            .ok_or(ReceiptLedgerError::Corrupt(
                "receipt generation exhausted u64",
            ))?;
        let record = StoredActiveReceiptV1 {
            schema_version: RECEIPT_RECORD_SCHEMA_VERSION,
            mutation_sequence,
            record_version: next_record_version,
            key: key.clone(),
            key_digest: key_digest.clone(),
            lifecycle: StoredActiveLifecycleV1::TaskHandoffActorBound {
                original_cutoff,
                task_id: task.task_id(),
                invocation_id: task.invocation_id(),
                created_at_epoch_ms: task.created_at_epoch_ms(),
                updated_at_epoch_ms: task.updated_at_epoch_ms(),
                ttl_ms: task.ttl_ms(),
                poll_interval_ms: task.poll_interval_ms(),
                task_version: task.version(),
                workspace_identity_hash,
                task_link_digest: link.digest().clone(),
                phase,
                cancel_requested,
                terminal_stage: StoredHandoffTerminalStageV1::NoTerminal,
            },
        };
        let (record, encoded) =
            serialize_reserved_record(record, MAX_TASK_RECORD_ENVELOPE_BYTES as u64)?;
        let replacement = CatalogEntry {
            record: record.clone(),
            encoded_bytes: u64::try_from(encoded.len())
                .map_err(|_| ReceiptLedgerError::RecordTooLarge)?,
        };
        validate_catalog_replace(&catalog, &expected, &replacement)?;
        if let Err(error) =
            self.publish_replacement_record(&record, &encoded, deadline.as_instant(), || {
                commit_catalog_replace(&mut catalog, replacement);
            })
        {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(&key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        match self.read_active_record_bytes(&key_digest) {
            Ok(Some(committed)) if committed == encoded => {}
            Ok(Some(_)) | Ok(None) | Err(_) => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                });
            }
        }
        let committed =
            catalog
                .records
                .get(&key_digest)
                .ok_or(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest.clone(),
                })?;
        match committed.state()? {
            ReceiptState::TaskHandoffActorBound(receipt) => Ok(receipt),
            _ => Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: key_digest,
            }),
        }
    }

    pub fn complete_bound_task_handoff(
        &self,
        key: &ReceiptKey,
        expected_version: ReceiptVersion,
        confirmed_task_bound: TaskBoundReceipt,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<TaskBoundReceipt, ReceiptLedgerError> {
        let deadline = deadline.into();
        check_deadline(deadline)?;
        let key_digest = receipt_key_digest(key);
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        check_deadline(deadline)?;
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;

        let expected = match catalog.records.get(&key_digest).cloned() {
            Some(expected) => expected,
            None => {
                let error = if catalog.invocation_index.contains_key(&key.invocation_id()) {
                    ReceiptLedgerError::InvocationIdentityMismatch
                } else if catalog
                    .reserved_task_index
                    .contains_key(&key.reserved_task_id())
                {
                    ReceiptLedgerError::ReservedTaskIdentityMismatch
                } else {
                    ReceiptLedgerError::ReceiptNotFound
                };
                return self.reject_before_mutation(&mut catalog, deadline, error);
            }
        };
        if &expected.record.key != key {
            return self.reject_before_mutation(
                &mut catalog,
                deadline,
                ReceiptLedgerError::ReceiptDigestCollision,
            );
        }
        let persisted = self
            .read_entry_under_writer_lock(&mut catalog, &key_digest, deadline.as_instant())?
            .ok_or(ReceiptLedgerError::Corrupt(
                "catalogued receipt row is missing",
            ))?;
        if persisted != expected {
            return latch_catalog_error(
                &mut catalog,
                ReceiptLedgerError::Corrupt("catalogued receipt row changed on disk"),
            );
        }
        if persisted.record.record_version != expected_version {
            return Err(ReceiptLedgerError::ReceiptVersionMismatch {
                expected: expected_version,
                actual: persisted.record.record_version,
            });
        }
        let (expected_link, expected_task, expected_phase, expected_cancel_requested) =
            match persisted.state() {
                Ok(ReceiptState::TaskPromisedActorBound(promised)) => (
                    promised.link().clone(),
                    promised.task().clone(),
                    AttemptPhase::NotBegun,
                    promised.cancel_requested(),
                ),
                Ok(ReceiptState::TaskHandoffActorBound(handoff)) => {
                    // A staged predecessor already owns a certified terminal. Completing it
                    // here would retire the receipt through the unstaged witness and drop
                    // that evidence, so refuse and leave it to complete_staged_task_handoff.
                    if matches!(
                        handoff.terminal_stage(),
                        HandoffTerminalStage::Staged { .. }
                    ) {
                        return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported);
                    }
                    (
                        handoff.link().clone(),
                        handoff.task().clone(),
                        handoff.phase(),
                        handoff.cancel_requested(),
                    )
                }
                Ok(_) => return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported),
                Err(error) => return latch_catalog_error(&mut catalog, error),
            };
        let confirmed_task = confirmed_task_bound.task();
        let task_matches = confirmed_task.task_id() == expected_task.task_id()
            && confirmed_task.invocation_id() == expected_task.invocation_id()
            && confirmed_task.created_at_epoch_ms() == expected_task.created_at_epoch_ms()
            && confirmed_task.ttl_ms() == expected_task.ttl_ms()
            && confirmed_task.poll_interval_ms() == expected_task.poll_interval_ms()
            && if expected_cancel_requested {
                (expected_phase == AttemptPhase::Begun && confirmed_task == &expected_task)
                    || (expected_task
                        .version()
                        .checked_add(1)
                        .is_some_and(|version| confirmed_task.version() == version)
                        && confirmed_task.updated_at_epoch_ms()
                            >= expected_task.updated_at_epoch_ms())
            } else {
                confirmed_task == &expected_task
            };
        if confirmed_task_bound.key() != key
            || confirmed_task_bound.key_digest() != &key_digest
            || confirmed_task_bound.link() != &expected_link
            || !task_matches
            || confirmed_task_bound.phase() != expected_phase
        {
            return self.reject_before_mutation(
                &mut catalog,
                deadline,
                ReceiptLedgerError::TaskBoundMismatch,
            );
        }

        let generation = latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mutation_sequence = generation
            .checked_add(1)
            .ok_or(ReceiptLedgerError::Corrupt(
                "receipt generation exhausted u64",
            ))?;
        let record = match build_completed_task_handoff_deletion_record(
            &persisted,
            &confirmed_task_bound,
            mutation_sequence,
        ) {
            Ok(record) => record,
            Err(error) => return latch_catalog_error(&mut catalog, error),
        };
        let (record, encoded) =
            match serialize_reserved_record(record, MAX_COMPLETED_TASK_HANDOFF_WITNESS_BYTES) {
                Ok(serialized) => serialized,
                Err(error) => return self.reject_before_mutation(&mut catalog, deadline, error),
            };
        if let Err(error) = validate_catalog_remove(&catalog, &persisted) {
            return latch_catalog_error(&mut catalog, error);
        }
        if let Err(error) =
            self.publish_replacement_record(&record, &encoded, deadline.as_instant(), || {
                commit_catalog_remove(&mut catalog, &persisted);
            })
        {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(&key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        if let Err(error) = self.remove_expired_deletion_witness(&key_digest, &encoded, deadline) {
            catalog.unavailable = true;
            return Err(error);
        }
        if check_deadline(deadline).is_err() || self.verify_named_authority().is_err() {
            catalog.unavailable = true;
            return Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: key_digest,
            });
        }
        Ok(confirmed_task_bound)
    }

    pub fn complete_staged_task_handoff(
        &self,
        key: &ReceiptKey,
        expected_version: ReceiptVersion,
        confirmed_terminal_bound: TaskTerminalBoundReceipt,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<TaskTerminalBoundReceipt, ReceiptLedgerError> {
        let deadline = deadline.into();
        check_deadline(deadline)?;
        let key_digest = receipt_key_digest(key);
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        let expected = catalog
            .records
            .get(&key_digest)
            .cloned()
            .ok_or(ReceiptLedgerError::ReceiptNotFound)?;
        if &expected.record.key != key {
            return latch_catalog_error(&mut catalog, ReceiptLedgerError::ReceiptDigestCollision);
        }
        let persisted = self
            .read_entry_under_writer_lock(&mut catalog, &key_digest, deadline.as_instant())?
            .ok_or(ReceiptLedgerError::Corrupt(
                "catalogued receipt row is missing",
            ))?;
        if persisted != expected {
            return latch_catalog_error(
                &mut catalog,
                ReceiptLedgerError::Corrupt("catalogued receipt row changed on disk"),
            );
        }
        if persisted.record.record_version != expected_version {
            return Err(ReceiptLedgerError::ReceiptVersionMismatch {
                expected: expected_version,
                actual: persisted.record.record_version,
            });
        }
        let handoff = match persisted.state() {
            Ok(ReceiptState::TaskHandoffActorBound(handoff)) => handoff,
            Ok(_) => return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported),
            Err(error) => return latch_catalog_error(&mut catalog, error),
        };
        let (terminal_epoch_ms, terminal_digest) = match handoff.terminal_stage() {
            HandoffTerminalStage::Staged {
                terminal_epoch_ms,
                terminal,
                ..
            } => (*terminal_epoch_ms, terminal.digest()),
            HandoffTerminalStage::NoTerminal => {
                return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported)
            }
        };
        let confirmed_task = confirmed_terminal_bound.task();
        if confirmed_terminal_bound.key() != key
            || confirmed_terminal_bound.key_digest() != &key_digest
            || confirmed_terminal_bound.link() != handoff.link()
            || confirmed_task.task_id() != handoff.task().task_id()
            || confirmed_task.invocation_id() != handoff.task().invocation_id()
            || confirmed_task.created_at_epoch_ms() != handoff.task().created_at_epoch_ms()
            || confirmed_task.ttl_ms() != handoff.task().ttl_ms()
            || confirmed_task.poll_interval_ms() != handoff.task().poll_interval_ms()
            || confirmed_terminal_bound.terminal_epoch_ms() != terminal_epoch_ms
            || confirmed_terminal_bound.terminal_digest() != terminal_digest
        {
            return self.reject_before_mutation(
                &mut catalog,
                deadline,
                ReceiptLedgerError::TaskBoundMismatch,
            );
        }

        let generation = latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mutation_sequence = generation
            .checked_add(1)
            .ok_or(ReceiptLedgerError::Corrupt(
                "receipt generation exhausted u64",
            ))?;
        let record = match build_completed_staged_task_handoff_deletion_record(
            &persisted,
            &confirmed_terminal_bound,
            mutation_sequence,
        ) {
            Ok(record) => record,
            Err(error) => return latch_catalog_error(&mut catalog, error),
        };
        let (record, encoded) =
            match serialize_reserved_record(record, MAX_COMPLETED_TASK_HANDOFF_WITNESS_BYTES) {
                Ok(serialized) => serialized,
                Err(error) => return self.reject_before_mutation(&mut catalog, deadline, error),
            };
        if let Err(error) = validate_catalog_remove(&catalog, &persisted) {
            return latch_catalog_error(&mut catalog, error);
        }
        if let Err(error) =
            self.publish_replacement_record(&record, &encoded, deadline.as_instant(), || {
                commit_catalog_remove(&mut catalog, &persisted);
            })
        {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(&key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        if let Err(error) = self.remove_expired_deletion_witness(&key_digest, &encoded, deadline) {
            catalog.unavailable = true;
            return Err(error);
        }
        if check_deadline(deadline).is_err() || self.verify_named_authority().is_err() {
            catalog.unavailable = true;
            return Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: key_digest,
            });
        }
        Ok(confirmed_terminal_bound)
    }

    pub fn stage_bound_task_handoff_terminal(
        &self,
        key: &ReceiptKey,
        expected_version: ReceiptVersion,
        terminal_epoch_ms: u64,
        terminal: V5CanonicalTerminal,
        certificate: StagedTerminalTransferCertificate,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<TaskHandoffActorBoundReceipt, ReceiptLedgerError> {
        let deadline = deadline.into();
        check_deadline(deadline)?;
        let key_digest = receipt_key_digest(key);
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        let expected = catalog
            .records
            .get(&key_digest)
            .cloned()
            .ok_or(ReceiptLedgerError::ReceiptNotFound)?;
        if &expected.record.key != key {
            return latch_catalog_error(&mut catalog, ReceiptLedgerError::ReceiptDigestCollision);
        }
        let persisted = self
            .read_entry_under_writer_lock(&mut catalog, &key_digest, deadline.as_instant())?
            .ok_or(ReceiptLedgerError::Corrupt(
                "catalogued receipt row is missing",
            ))?;
        if persisted != expected {
            return latch_catalog_error(
                &mut catalog,
                ReceiptLedgerError::Corrupt("catalogued receipt row changed on disk"),
            );
        }
        let handoff = match persisted.state() {
            Ok(ReceiptState::TaskHandoffActorBound(handoff)) => handoff,
            Ok(_) => return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported),
            Err(error) => return latch_catalog_error(&mut catalog, error),
        };
        if let HandoffTerminalStage::Staged {
            terminal_epoch_ms: actual_epoch,
            terminal: actual_terminal,
            certificate: actual_certificate,
        } = handoff.terminal_stage()
        {
            if *actual_epoch == terminal_epoch_ms
                && actual_terminal == &terminal
                && actual_certificate.as_ref() == &certificate
            {
                return Ok(handoff);
            }
            return Err(ReceiptLedgerError::TerminalMismatch);
        }
        if handoff.record_version() != expected_version {
            return Err(ReceiptLedgerError::ReceiptVersionMismatch {
                expected: expected_version,
                actual: handoff.record_version(),
            });
        }
        if !certificate.matches_staged_terminal(
            key,
            &key_digest,
            handoff.link(),
            terminal_epoch_ms,
            &terminal,
        ) {
            return Err(ReceiptLedgerError::TerminalMismatch);
        }

        let next_record_version =
            expected_version
                .checked_next()
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt record version exhausted u64",
                ))?;
        let generation = latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mutation_sequence = generation
            .checked_add(1)
            .ok_or(ReceiptLedgerError::Corrupt(
                "receipt generation exhausted u64",
            ))?;
        let mut lifecycle = persisted.record.lifecycle.clone();
        let StoredActiveLifecycleV1::TaskHandoffActorBound { terminal_stage, .. } = &mut lifecycle
        else {
            return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported);
        };
        *terminal_stage = StoredHandoffTerminalStageV1::Staged {
            terminal_epoch_ms,
            terminal_digest: terminal.digest().clone(),
            terminal: terminal.outcome_shared(),
        };
        let record = StoredActiveReceiptV1 {
            schema_version: RECEIPT_RECORD_SCHEMA_VERSION,
            mutation_sequence,
            record_version: next_record_version,
            key: key.clone(),
            key_digest: key_digest.clone(),
            lifecycle,
        };
        let (record, encoded) = serialize_reserved_record(record, MAX_RECEIPT_ENTITLEMENT_BYTES)?;
        let replacement = CatalogEntry {
            record: record.clone(),
            encoded_bytes: u64::try_from(encoded.len())
                .map_err(|_| ReceiptLedgerError::RecordTooLarge)?,
        };
        validate_catalog_replace(&catalog, &expected, &replacement)?;
        if let Err(error) =
            self.publish_replacement_record(&record, &encoded, deadline.as_instant(), || {
                commit_catalog_replace(&mut catalog, replacement);
            })
        {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(&key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        match self.read_active_record_bytes(&key_digest) {
            Ok(Some(committed)) if committed == encoded => {}
            Ok(Some(_)) | Ok(None) | Err(_) => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                });
            }
        }
        match catalog
            .records
            .get(&key_digest)
            .cloned()
            .map(|entry| entry.with_result_body(&terminal))
            .and_then(|entry| entry.state().ok())
        {
            Some(ReceiptState::TaskHandoffActorBound(committed))
                if matches!(
                    committed.terminal_stage(),
                    HandoffTerminalStage::Staged { .. }
                ) =>
            {
                Ok(committed)
            }
            _ => {
                catalog.unavailable = true;
                Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                })
            }
        }
    }

    pub fn retain_begun_task_after_link_capacity(
        &self,
        key: &ReceiptKey,
        expected_version: ReceiptVersion,
        proven_link_capacity: ProvenTaskLinkCapacity,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<TaskReceiptOwnedActorBoundReceipt, ReceiptLedgerError> {
        let deadline = deadline.into();
        check_deadline(deadline)?;
        let key_digest = receipt_key_digest(key);
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        let expected = self
            .read_entry_under_writer_lock(&mut catalog, &key_digest, deadline.as_instant())?
            .ok_or(ReceiptLedgerError::ReceiptNotFound)?;
        if expected.record.key != *key {
            return latch_catalog_error(&mut catalog, ReceiptLedgerError::ReceiptDigestCollision);
        }
        if expected.record.record_version != expected_version {
            return Err(ReceiptLedgerError::ReceiptVersionMismatch {
                expected: expected_version,
                actual: expected.record.record_version,
            });
        }
        let (
            original_cutoff,
            task_id,
            invocation_id,
            created_at_epoch_ms,
            updated_at_epoch_ms,
            ttl_ms,
            poll_interval_ms,
            task_version,
            workspace_identity_hash,
            task_link_digest,
            cancel_requested,
        ) = match &expected.record.lifecycle {
            StoredActiveLifecycleV1::TaskHandoffActorBound {
                original_cutoff,
                task_id,
                invocation_id,
                created_at_epoch_ms,
                updated_at_epoch_ms,
                ttl_ms,
                poll_interval_ms,
                task_version,
                workspace_identity_hash,
                task_link_digest,
                phase: AttemptPhase::Begun,
                cancel_requested,
                ..
            } => (
                *original_cutoff,
                *task_id,
                *invocation_id,
                *created_at_epoch_ms,
                *updated_at_epoch_ms,
                *ttl_ms,
                *poll_interval_ms,
                *task_version,
                workspace_identity_hash.clone(),
                task_link_digest.clone(),
                *cancel_requested,
            ),
            _ => return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported),
        };
        let record_version = expected_version
            .checked_next()
            .ok_or(ReceiptLedgerError::Corrupt(
                "receipt record version exhausted u64",
            ))?;
        let mutation_sequence =
            latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?
                .checked_add(1)
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt generation exhausted u64",
                ))?;
        let record = StoredActiveReceiptV1 {
            schema_version: RECEIPT_RECORD_SCHEMA_VERSION,
            mutation_sequence,
            record_version,
            key: key.clone(),
            key_digest: key_digest.clone(),
            lifecycle: StoredActiveLifecycleV1::TaskReceiptOwnedActorBound {
                original_cutoff,
                task_id,
                invocation_id,
                created_at_epoch_ms,
                updated_at_epoch_ms,
                ttl_ms,
                poll_interval_ms,
                task_version,
                workspace_identity_hash,
                task_link_digest,
                proven_link_capacity: (&proven_link_capacity).into(),
                cancel_requested,
            },
        };
        let (record, encoded) =
            serialize_reserved_record(record, MAX_TASK_RECORD_ENVELOPE_BYTES as u64)?;
        let replacement = CatalogEntry {
            record: record.clone(),
            encoded_bytes: u64::try_from(encoded.len())
                .map_err(|_| ReceiptLedgerError::RecordTooLarge)?,
        };
        validate_catalog_replace(&catalog, &expected, &replacement)?;
        if let Err(error) =
            self.publish_replacement_record(&record, &encoded, deadline.as_instant(), || {
                commit_catalog_replace(&mut catalog, replacement);
            })
        {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(&key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        match self.read_active_record_bytes(&key_digest) {
            Ok(Some(committed)) if committed == encoded => {}
            Ok(Some(_)) | Ok(None) | Err(_) => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                });
            }
        }
        match catalog
            .records
            .get(&key_digest)
            .cloned()
            .and_then(|entry| entry.state().ok())
        {
            Some(ReceiptState::TaskReceiptOwnedActorBound(receipt)) => Ok(receipt),
            _ => {
                catalog.unavailable = true;
                Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                })
            }
        }
    }

    pub fn request_task_cancel(
        &self,
        key: &ReceiptKey,
        expected_state: TaskCancellationReceipt,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<TaskCancellationReceipt, ReceiptLedgerError> {
        let deadline = deadline.into();
        check_deadline(deadline)?;
        if expected_state.key() != key {
            return Err(ReceiptLedgerError::TaskCancellationMismatch);
        }
        let key_digest = receipt_key_digest(key);
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        let expected_entry = catalog
            .records
            .get(&key_digest)
            .cloned()
            .ok_or(ReceiptLedgerError::ReceiptNotFound)?;
        if &expected_entry.record.key != key {
            return latch_catalog_error(&mut catalog, ReceiptLedgerError::ReceiptDigestCollision);
        }
        let persisted = self
            .read_entry_under_writer_lock(&mut catalog, &key_digest, deadline.as_instant())?
            .ok_or(ReceiptLedgerError::Corrupt(
                "catalogued receipt row is missing",
            ))?;
        if persisted != expected_entry {
            return latch_catalog_error(
                &mut catalog,
                ReceiptLedgerError::Corrupt("catalogued receipt row changed on disk"),
            );
        }
        let actual_state = match persisted.state() {
            Ok(ReceiptState::TaskPromisedUnbound(receipt)) => {
                TaskCancellationReceipt::PromisedUnbound(receipt)
            }
            Ok(ReceiptState::TaskPromisedActorBound(receipt)) => {
                TaskCancellationReceipt::PromisedActorBound(receipt)
            }
            Ok(ReceiptState::TaskHandoffActorBound(receipt)) => {
                TaskCancellationReceipt::HandoffActorBound(receipt)
            }
            Ok(_) => return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported),
            Err(error) => return latch_catalog_error(&mut catalog, error),
        };
        if actual_state == expected_state && actual_state.cancel_requested() {
            return Ok(actual_state);
        }
        if actual_state.is_exact_cancel_successor_of(&expected_state) {
            return Ok(actual_state);
        }
        if actual_state != expected_state {
            return Err(ReceiptLedgerError::TaskCancellationMismatch);
        }

        let next_record_version =
            actual_state
                .record_version()
                .checked_next()
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt record version exhausted u64",
                ))?;
        let generation = latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mutation_sequence = generation
            .checked_add(1)
            .ok_or(ReceiptLedgerError::Corrupt(
                "receipt generation exhausted u64",
            ))?;
        let mut lifecycle = persisted.record.lifecycle.clone();
        match &mut lifecycle {
            StoredActiveLifecycleV1::TaskPromisedUnbound {
                cancel_requested, ..
            }
            | StoredActiveLifecycleV1::TaskPromisedActorBound {
                cancel_requested, ..
            }
            | StoredActiveLifecycleV1::TaskHandoffActorBound {
                cancel_requested, ..
            }
            | StoredActiveLifecycleV1::TaskReceiptOwnedActorBound {
                cancel_requested, ..
            } => *cancel_requested = true,
            _ => return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported),
        }
        let record = StoredActiveReceiptV1 {
            schema_version: RECEIPT_RECORD_SCHEMA_VERSION,
            mutation_sequence,
            record_version: next_record_version,
            key: key.clone(),
            key_digest: key_digest.clone(),
            lifecycle,
        };
        let (record, encoded) =
            serialize_reserved_record(record, MAX_TASK_RECORD_ENVELOPE_BYTES as u64)?;
        let replacement = CatalogEntry {
            record: record.clone(),
            encoded_bytes: u64::try_from(encoded.len())
                .map_err(|_| ReceiptLedgerError::RecordTooLarge)?,
        };
        validate_catalog_replace(&catalog, &expected_entry, &replacement)?;
        if let Err(error) =
            self.publish_replacement_record(&record, &encoded, deadline.as_instant(), || {
                commit_catalog_replace(&mut catalog, replacement);
            })
        {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(&key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        match self.read_active_record_bytes(&key_digest) {
            Ok(Some(committed)) if committed == encoded => {}
            Ok(Some(_)) | Ok(None) | Err(_) => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                });
            }
        }
        let committed = catalog
            .records
            .get(&key_digest)
            .cloned()
            .ok_or(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: key_digest.clone(),
            })?
            .with_body_from_bytes(&encoded)?;
        let committed_state = match committed.state() {
            Ok(ReceiptState::TaskPromisedUnbound(receipt)) => {
                TaskCancellationReceipt::PromisedUnbound(receipt)
            }
            Ok(ReceiptState::TaskPromisedActorBound(receipt)) => {
                TaskCancellationReceipt::PromisedActorBound(receipt)
            }
            Ok(ReceiptState::TaskHandoffActorBound(receipt)) => {
                TaskCancellationReceipt::HandoffActorBound(receipt)
            }
            Ok(_) => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                });
            }
            Err(error) => return latch_catalog_error(&mut catalog, error),
        };
        if !committed_state.is_exact_cancel_successor_of(&expected_state) {
            catalog.unavailable = true;
            return Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: key_digest,
            });
        }
        Ok(committed_state)
    }

    fn transition_reserved_phase(
        &self,
        key: &ReceiptKey,
        expected_version: ReceiptVersion,
        transition: ReservedPhaseTransition,
        deadline: OperationDeadline,
    ) -> Result<ReservedReceipt, ReceiptLedgerError> {
        check_deadline(deadline)?;
        let key_digest = receipt_key_digest(key);
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        let expected = catalog
            .records
            .get(&key_digest)
            .cloned()
            .ok_or(ReceiptLedgerError::ReceiptNotFound)?;
        if &expected.record.key != key {
            return latch_catalog_error(&mut catalog, ReceiptLedgerError::ReceiptDigestCollision);
        }
        let persisted = self
            .read_entry_under_writer_lock(&mut catalog, &key_digest, deadline.as_instant())?
            .ok_or(ReceiptLedgerError::Corrupt(
                "catalogued receipt row is missing",
            ))?;
        if persisted != expected {
            return latch_catalog_error(
                &mut catalog,
                ReceiptLedgerError::Corrupt("catalogued receipt row changed on disk"),
            );
        }
        if persisted.record.record_version != expected_version {
            return Err(ReceiptLedgerError::ReceiptVersionMismatch {
                expected: expected_version,
                actual: persisted.record.record_version,
            });
        }
        let reserved = persisted.reservation()?;
        if reserved.cancel_requested() {
            return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported);
        }
        let next_phase = match (transition, reserved.phase()) {
            (ReservedPhaseTransition::BindActor(identity), ReservedPhase::Unbound) => {
                ReservedPhase::ActorBound {
                    bound_workspace_identity: identity,
                }
            }
            (
                ReservedPhaseTransition::MarkBegun,
                ReservedPhase::ActorBound {
                    bound_workspace_identity,
                },
            ) => ReservedPhase::Begun {
                bound_workspace_identity: bound_workspace_identity.clone(),
            },
            _ => return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported),
        };
        let next_record_version =
            expected_version
                .checked_next()
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt record version exhausted u64",
                ))?;
        let generation = latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mutation_sequence = generation
            .checked_add(1)
            .ok_or(ReceiptLedgerError::Corrupt(
                "receipt generation exhausted u64",
            ))?;
        let record = build_reserved_phase_record(
            &persisted,
            next_phase,
            mutation_sequence,
            next_record_version,
        )?;
        let (record, encoded) =
            serialize_reserved_record(record, MAX_TASK_RECORD_ENVELOPE_BYTES as u64)?;
        let replacement = CatalogEntry {
            record: record.clone(),
            encoded_bytes: u64::try_from(encoded.len())
                .map_err(|_| ReceiptLedgerError::RecordTooLarge)?,
        };
        validate_catalog_replace(&catalog, &expected, &replacement)?;
        if let Err(error) =
            self.publish_replacement_record(&record, &encoded, deadline.as_instant(), || {
                commit_catalog_replace(&mut catalog, replacement);
            })
        {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(&key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        match self.read_active_record_bytes(&key_digest) {
            Ok(Some(committed)) if committed == encoded => {}
            Ok(Some(_)) | Ok(None) | Err(_) => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                });
            }
        }
        let committed =
            catalog
                .records
                .get(&key_digest)
                .ok_or(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                })?;
        committed.reservation()
    }

    fn convert_cancel_reserved_to_submit(
        &self,
        catalog: &mut ReceiptCatalog,
        expected: CatalogEntry,
        key: ReceiptKey,
        original_cutoff: OriginalCutoffDescriptor,
        deadline: OperationDeadline,
    ) -> Result<ReserveOutcome, ReceiptLedgerError> {
        let key_digest = expected.record.key_digest.clone();
        let cancel_requested = match &expected.record.lifecycle {
            StoredActiveLifecycleV1::CancelReserved { .. } => true,
            _ => {
                return latch_catalog_error(
                    catalog,
                    ReceiptLedgerError::Corrupt(
                        "cancel conversion requires a CancelReserved predecessor",
                    ),
                )
            }
        };
        let next_record_version = match expected.record.record_version.checked_next() {
            Some(version) => version,
            None => {
                return latch_catalog_error(
                    catalog,
                    ReceiptLedgerError::Corrupt("receipt record version exhausted u64"),
                )
            }
        };
        let generation = latch_catalog_result(catalog, self.generation_under_writer_lock())?;
        let mutation_sequence = match generation.checked_add(1) {
            Some(sequence) => sequence,
            None => {
                return latch_catalog_error(
                    catalog,
                    ReceiptLedgerError::Corrupt("receipt generation exhausted u64"),
                )
            }
        };
        let record = build_reserved_record(
            key,
            key_digest.clone(),
            original_cutoff,
            mutation_sequence,
            next_record_version,
            cancel_requested,
        );
        let (record, encoded) =
            match serialize_reserved_record(record, MAX_TASK_RECORD_ENVELOPE_BYTES as u64) {
                Ok(serialized) => serialized,
                Err(error) => return self.reject_before_mutation(catalog, deadline, error),
            };
        let encoded_bytes = match u64::try_from(encoded.len()) {
            Ok(encoded_bytes) => encoded_bytes,
            Err(_) => {
                return self.reject_before_mutation(
                    catalog,
                    deadline,
                    ReceiptLedgerError::RecordTooLarge,
                )
            }
        };
        let replacement = CatalogEntry {
            record: record.clone(),
            encoded_bytes,
        };
        if let Err(error) = validate_catalog_replace(catalog, &expected, &replacement) {
            if error.requires_reopen() {
                return latch_catalog_error(catalog, error);
            }
            return self.reject_before_mutation(catalog, deadline, error);
        }
        if let Err(error) =
            self.publish_replacement_record(&record, &encoded, deadline.as_instant(), || {
                commit_catalog_replace(catalog, replacement);
            })
        {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(&key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        match self.read_active_record_bytes(&key_digest) {
            Ok(Some(committed)) if committed.as_slice() == encoded.as_slice() => {}
            Ok(Some(_)) | Ok(None) | Err(_) => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                });
            }
        }
        if check_deadline(deadline).is_err() || self.verify_named_authority().is_err() {
            catalog.unavailable = true;
            return Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: key_digest.clone(),
            });
        }
        let committed = match catalog.records.get(&key_digest).cloned() {
            Some(committed) if committed.record.same_record(&record) => committed,
            Some(_) | None => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                });
            }
        };
        match committed.reservation() {
            Ok(reservation) => Ok(ReserveOutcome::Created(reservation)),
            Err(_) => {
                catalog.unavailable = true;
                Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                })
            }
        }
    }

    pub fn publish_receipt_backed_task_terminal(
        &self,
        key: &ReceiptKey,
        expected_state: TaskCancellationReceipt,
        terminal_epoch_ms: u64,
        terminal: V5CanonicalTerminal,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<TaskTerminalReceiptBackedReceipt, ReceiptLedgerError> {
        let deadline = deadline.into();
        check_deadline(deadline)?;
        if expected_state.key() != key {
            return Err(ReceiptLedgerError::TaskBoundMismatch);
        }
        if let TaskCancellationReceipt::HandoffActorBound(receipt) = &expected_state {
            match receipt.terminal_stage() {
                HandoffTerminalStage::NoTerminal if receipt.phase() == AttemptPhase::Begun => {
                    return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported)
                }
                HandoffTerminalStage::Staged {
                    terminal_epoch_ms: staged_epoch_ms,
                    terminal: staged_terminal,
                    ..
                } if *staged_epoch_ms != terminal_epoch_ms || staged_terminal != &terminal => {
                    return Err(ReceiptLedgerError::TerminalMismatch)
                }
                HandoffTerminalStage::NoTerminal | HandoffTerminalStage::Staged { .. } => {}
            }
        }
        let expected_task = expected_state.task();
        let task_version =
            expected_task
                .version()
                .checked_add(1)
                .ok_or(ReceiptLedgerError::Corrupt(
                    "Task projection version exhausted u64",
                ))?;
        let terminal_task = ReceiptTaskProjection::new(
            expected_task.task_id(),
            expected_task.invocation_id(),
            expected_task.created_at_epoch_ms(),
            terminal_epoch_ms,
            expected_task.ttl_ms(),
            expected_task.poll_interval_ms(),
            task_version,
        )?;
        let key_digest = receipt_key_digest(key);
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        let expected = self
            .read_entry_under_writer_lock(&mut catalog, &key_digest, deadline.as_instant())?
            .ok_or(ReceiptLedgerError::ReceiptNotFound)?;
        if expected.record.key != *key {
            return latch_catalog_error(&mut catalog, ReceiptLedgerError::ReceiptDigestCollision);
        }
        match expected.state() {
            Ok(ReceiptState::TaskTerminalReceiptBacked(receipt))
                if receipt.task() == &terminal_task
                    && receipt.terminal_epoch_ms() == terminal_epoch_ms
                    && receipt.terminal() == &terminal
                    && receipt.cancel_requested() == expected_state.cancel_requested() =>
            {
                return Ok(receipt)
            }
            Ok(actual) if actual == expected_state.clone().into_receipt_state() => {}
            Ok(_) => {
                return Err(ReceiptLedgerError::ReceiptVersionMismatch {
                    expected: expected_state.record_version(),
                    actual: expected.record.record_version,
                })
            }
            Err(error) => return latch_catalog_error(&mut catalog, error),
        }
        if expected.record.record_version != expected_state.record_version() {
            return Err(ReceiptLedgerError::ReceiptVersionMismatch {
                expected: expected_state.record_version(),
                actual: expected.record.record_version,
            });
        }
        let record_version =
            expected
                .record
                .record_version
                .checked_next()
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt record version exhausted u64",
                ))?;
        let generation = latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mutation_sequence = generation
            .checked_add(1)
            .ok_or(ReceiptLedgerError::Corrupt(
                "receipt generation exhausted u64",
            ))?;
        let record = StoredActiveReceiptV1 {
            schema_version: RECEIPT_RECORD_SCHEMA_VERSION,
            mutation_sequence,
            record_version,
            key: key.clone(),
            key_digest: key_digest.clone(),
            lifecycle: StoredActiveLifecycleV1::TaskTerminalReceiptBacked {
                task_id: terminal_task.task_id(),
                invocation_id: terminal_task.invocation_id(),
                created_at_epoch_ms: terminal_task.created_at_epoch_ms(),
                updated_at_epoch_ms: terminal_task.updated_at_epoch_ms(),
                ttl_ms: terminal_task.ttl_ms(),
                poll_interval_ms: terminal_task.poll_interval_ms(),
                task_version: terminal_task.version(),
                terminal_epoch_ms,
                terminal_digest: terminal.digest().clone(),
                terminal: terminal.outcome_shared(),
                cancel_requested: expected_state.cancel_requested(),
            },
        };
        let (record, encoded) = serialize_reserved_record(record, MAX_RECEIPT_ENTITLEMENT_BYTES)?;
        let replacement = CatalogEntry {
            record: record.clone(),
            encoded_bytes: u64::try_from(encoded.len())
                .map_err(|_| ReceiptLedgerError::RecordTooLarge)?,
        };
        if let Err(error) = validate_catalog_replace(&catalog, &expected, &replacement) {
            if error.requires_reopen() {
                return latch_catalog_error(&mut catalog, error);
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_replacement_record(&record, &encoded, deadline.as_instant(), || {
                commit_catalog_replace(&mut catalog, replacement);
            })
        {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(&key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        match self.read_active_record_bytes(&key_digest) {
            Ok(Some(committed)) if committed == encoded => {}
            Ok(Some(_)) | Ok(None) | Err(_) => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                });
            }
        }
        let committed = catalog.records.get(&key_digest).cloned().ok_or(
            ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: key_digest,
            },
        )?;
        match committed.clone().with_result_body(&terminal).state() {
            Ok(ReceiptState::TaskTerminalReceiptBacked(receipt)) => Ok(receipt),
            Ok(_) | Err(_) => {
                catalog.unavailable = true;
                Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: committed.record.key_digest,
                })
            }
        }
    }

    #[cfg(feature = "receipt-ledger-test-support")]
    pub fn seed_task_terminal_receipt_backed_for_test(
        &self,
        seed: ReceiptBackedTaskTerminalSeed,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<TaskTerminalReceiptBackedReceipt, ReceiptLedgerError> {
        let deadline = deadline.into();
        let ReceiptBackedTaskTerminalSeed {
            key,
            original_cutoff,
            task,
            terminal_epoch_ms,
            terminal,
            cancel_requested,
        } = seed;
        let reservation = match self.reserve(key.clone(), original_cutoff, deadline)? {
            ReserveOutcome::Created(reservation) => reservation,
            ReserveOutcome::ExistingExact(_) => {
                return Err(ReceiptLedgerError::Corrupt(
                    "test fixture receipt already exists",
                ))
            }
        };
        if task.task_id() != key.reserved_task_id()
            || task.invocation_id() != key.invocation_id()
            || task.updated_at_epoch_ms() != terminal_epoch_ms
        {
            return Err(ReceiptLedgerError::Corrupt(
                "test fixture Task projection contradicts its receipt identity",
            ));
        }

        let key_digest = receipt_key_digest(&key);
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        check_deadline(deadline)?;
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        let expected = self
            .read_entry_under_writer_lock(&mut catalog, &key_digest, deadline.as_instant())?
            .ok_or(ReceiptLedgerError::Corrupt(
                "test fixture reservation disappeared",
            ))?;
        if expected.record.record_version != reservation.record_version()
            || !matches!(expected.state()?, ReceiptState::Reserved(_))
        {
            return latch_catalog_error(
                &mut catalog,
                ReceiptLedgerError::Corrupt("test fixture terminal requires its exact reservation"),
            );
        }
        let record_version =
            expected
                .record
                .record_version
                .checked_next()
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt record version exhausted u64",
                ))?;
        let generation = latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mutation_sequence = generation
            .checked_add(1)
            .ok_or(ReceiptLedgerError::Corrupt(
                "receipt generation exhausted u64",
            ))?;
        let record = StoredActiveReceiptV1 {
            schema_version: RECEIPT_RECORD_SCHEMA_VERSION,
            mutation_sequence,
            record_version,
            key,
            key_digest: key_digest.clone(),
            lifecycle: StoredActiveLifecycleV1::TaskTerminalReceiptBacked {
                task_id: task.task_id(),
                invocation_id: task.invocation_id(),
                created_at_epoch_ms: task.created_at_epoch_ms(),
                updated_at_epoch_ms: task.updated_at_epoch_ms(),
                ttl_ms: task.ttl_ms(),
                poll_interval_ms: task.poll_interval_ms(),
                task_version: task.version(),
                terminal_epoch_ms,
                terminal_digest: terminal.digest().clone(),
                terminal: terminal.outcome_shared(),
                cancel_requested,
            },
        };
        let (record, encoded) = serialize_reserved_record(record, MAX_RECEIPT_ENTITLEMENT_BYTES)?;
        let replacement = CatalogEntry {
            record: record.clone(),
            encoded_bytes: u64::try_from(encoded.len())
                .map_err(|_| ReceiptLedgerError::RecordTooLarge)?,
        };
        if let Err(error) = validate_catalog_replace(&catalog, &expected, &replacement) {
            if error.requires_reopen() {
                return latch_catalog_error(&mut catalog, error);
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_replacement_record(&record, &encoded, deadline.as_instant(), || {
                commit_catalog_replace(&mut catalog, replacement);
            })
        {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(&key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        match self.read_active_record_bytes(&key_digest) {
            Ok(Some(committed)) if committed == encoded => {}
            Ok(Some(_)) | Ok(None) | Err(_) => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                });
            }
        }
        let committed = catalog
            .records
            .get(&key_digest)
            .cloned()
            .ok_or(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: key_digest,
            })?
            .with_result_body(&terminal);
        match committed.state()? {
            ReceiptState::TaskTerminalReceiptBacked(receipt) => Ok(receipt),
            _ => Err(ReceiptLedgerError::Corrupt(
                "test fixture terminal committed an unexpected state",
            )),
        }
    }

    #[cfg(feature = "receipt-ledger-test-support")]
    pub fn inject_identity_index_collision_for_test(
        &self,
        collide_on_invocation_id: bool,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<(), ReceiptLedgerError> {
        let deadline = deadline.into();
        check_deadline(deadline)?;
        let catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        let mut record = catalog
            .records
            .values()
            .find(|entry| !entry.is_tombstone())
            .map(|entry| entry.record.clone())
            .ok_or(ReceiptLedgerError::ReceiptNotFound)?;
        let colliding_key = ReceiptKey::new(
            if collide_on_invocation_id {
                record.key.invocation_id()
            } else {
                InvocationId::new()
            },
            if collide_on_invocation_id {
                TaskId::new()
            } else {
                record.key.reserved_task_id()
            },
            RequestIdentity::new(
                record.key.core_identity_digest().clone(),
                record.key.tool(),
                record.key.normalized_arguments_hash().clone(),
                record.key.request_scope_hash().clone(),
            ),
        );
        record.key_digest = receipt_key_digest(&colliding_key);
        record.key = colliding_key;
        let (record, encoded) = serialize_reserved_record(record, MAX_RECEIPT_ENTITLEMENT_BYTES)?;
        self.publish_new_record(&record, &encoded, deadline, || {})
    }

    #[cfg(feature = "receipt-ledger-test-support")]
    pub fn seed_tombstones_for_test(
        &self,
        keys: Vec<ReceiptKey>,
        acknowledged_at_epoch_ms: u64,
        terminal_digest: TerminalDigest,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<Vec<AcknowledgedTombstoneReceipt>, ReceiptLedgerError> {
        let deadline = deadline.into();
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        if catalog.tombstone_count().checked_add(keys.len()).is_none() {
            return Err(ReceiptLedgerError::TombstoneCapacityExceeded);
        }
        let mut generation =
            latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mut rows = Vec::with_capacity(keys.len());
        let mut entries = Vec::with_capacity(keys.len());
        let mut receipts = Vec::with_capacity(keys.len());
        for key in keys {
            check_deadline(deadline)?;
            let key_digest = receipt_key_digest(&key);
            generation = generation
                .checked_add(1)
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt generation exhausted u64",
                ))?;
            let record = StoredActiveReceiptV1 {
                schema_version: RECEIPT_RECORD_SCHEMA_VERSION,
                mutation_sequence: generation,
                record_version: ReceiptVersion::new(3).ok_or(ReceiptLedgerError::Corrupt(
                    "tombstone fixture version must be nonzero",
                ))?,
                key,
                key_digest,
                lifecycle: StoredActiveLifecycleV1::AcknowledgedTombstone {
                    terminal_digest: terminal_digest.clone(),
                    acknowledged_at_epoch_ms,
                },
            };
            let (record, encoded) =
                serialize_reserved_record(record, MAX_ACKNOWLEDGED_TOMBSTONE_BYTES)?;
            let entry = CatalogEntry {
                record: record.clone(),
                encoded_bytes: u64::try_from(encoded.len())
                    .map_err(|_| ReceiptLedgerError::RecordTooLarge)?,
            };
            entries.push(entry);
            receipts.push(AcknowledgedTombstoneReceipt::new(
                record.key.clone(),
                record.key_digest.clone(),
                terminal_digest.clone(),
                acknowledged_at_epoch_ms,
                u64::try_from(encoded.len()).map_err(|_| ReceiptLedgerError::RecordTooLarge)?,
            )?);
            rows.push(ReceiptBatchRow { record, encoded });
        }

        validate_catalog_insert_batch(&catalog, &entries)?;
        // The fixture uses production batch envelopes with continuation between
        // segments. This measures real durable recovery and retention without
        // one directory fsync per seeded row.
        for (row_chunk, entry_chunk) in rows
            .chunks(MAX_RECEIPT_BATCH_ENVELOPE_ROWS)
            .zip(entries.chunks(MAX_RECEIPT_BATCH_ENVELOPE_ROWS))
        {
            let final_generation = row_chunk
                .last()
                .map(|row| row.record.mutation_sequence)
                .ok_or(ReceiptLedgerError::Corrupt(
                    "tombstone fixture produced an empty batch",
                ))?;
            let committed = entry_chunk.to_vec();
            self.publish_record_batch(
                &mut catalog,
                row_chunk,
                final_generation,
                deadline,
                move |catalog| {
                    for entry in committed {
                        commit_catalog_insert(catalog, entry);
                    }
                },
            )?;
        }
        Ok(receipts)
    }

    pub fn publish_direct_terminal_publication(
        &self,
        key: &ReceiptKey,
        expected_version: ReceiptVersion,
        terminal_epoch_ms: u64,
        terminal: V5CanonicalTerminal,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<CommittedDirectPublication, ReceiptLedgerError> {
        let deadline = deadline.into();
        check_deadline(deadline)?;
        let key_digest = receipt_key_digest(key);
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        let classified = self.inspect_catalog_under_stable_fence(
            &mut catalog,
            deadline.as_instant(),
            |catalog| {
                if let Some(existing) = catalog.records.get(&key_digest) {
                    if &existing.record.key != key {
                        return Err(ReceiptLedgerError::ReceiptDigestCollision);
                    }
                    return Ok(existing.clone());
                }
                if catalog.invocation_index.contains_key(&key.invocation_id()) {
                    return Err(ReceiptLedgerError::InvocationIdentityMismatch);
                }
                if catalog
                    .reserved_task_index
                    .contains_key(&key.reserved_task_id())
                {
                    return Err(ReceiptLedgerError::ReservedTaskIdentityMismatch);
                }
                Err(ReceiptLedgerError::ReceiptNotFound)
            },
        )?;
        let expected = match classified {
            Ok(existing) => existing,
            Err(error) if error.requires_reopen() => {
                return latch_catalog_error(&mut catalog, error)
            }
            Err(error) => return Err(error),
        };
        let persisted = match self.read_entry_under_writer_lock(
            &mut catalog,
            &key_digest,
            deadline.as_instant(),
        )? {
            Some(persisted) if persisted == expected => persisted,
            Some(_) => {
                return latch_catalog_error(
                    &mut catalog,
                    ReceiptLedgerError::Corrupt("catalogued receipt row changed on disk"),
                )
            }
            None => {
                return latch_catalog_error(
                    &mut catalog,
                    ReceiptLedgerError::Corrupt("catalogued receipt row is missing"),
                )
            }
        };

        let persisted_state = match persisted.state() {
            Ok(state) => state,
            Err(error) => return latch_catalog_error(&mut catalog, error),
        };
        let original_cutoff = match persisted_state {
            ReceiptState::DirectTerminalUnacked(committed)
                if committed.terminal_epoch_ms() == terminal_epoch_ms
                    && committed.terminal() == &terminal =>
            {
                let wire_frame = match prepare_committed_direct_wire(&committed) {
                    Ok(wire_frame) => wire_frame,
                    Err(error) if error.requires_reopen() => {
                        return latch_catalog_error(&mut catalog, error)
                    }
                    Err(error) => return Err(error),
                };
                return Ok(CommittedDirectPublication::new(committed, wire_frame));
            }
            ReceiptState::DirectTerminalUnacked(_) => {
                return Err(ReceiptLedgerError::TerminalMismatch)
            }
            ReceiptState::CancelReserved(_) => {
                return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported)
            }
            ReceiptState::Reserved(reserved) => *reserved.original_cutoff(),
            ReceiptState::TaskTerminalReceiptBacked(_)
            | ReceiptState::AcknowledgedTombstone(_)
            | ReceiptState::TaskPromisedUnbound(_)
            | ReceiptState::TaskPromisedActorBound(_)
            | ReceiptState::TaskHandoffActorBound(_)
            | ReceiptState::TaskReceiptOwnedActorBound(_)
            | ReceiptState::TaskBound(_)
            | ReceiptState::TaskTerminalBound(_)
            | ReceiptState::TaskRetirementPending(_) => {
                return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported)
            }
        };
        if persisted.record.record_version != expected_version {
            return Err(ReceiptLedgerError::ReceiptVersionMismatch {
                expected: expected_version,
                actual: persisted.record.record_version,
            });
        }

        let next_record_version = match expected_version.checked_next() {
            Some(version) => version,
            None => {
                return latch_catalog_error(
                    &mut catalog,
                    ReceiptLedgerError::Corrupt("receipt record version exhausted u64"),
                )
            }
        };
        let generation = latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mutation_sequence = match generation.checked_add(1) {
            Some(sequence) => sequence,
            None => {
                return latch_catalog_error(
                    &mut catalog,
                    ReceiptLedgerError::Corrupt("receipt generation exhausted u64"),
                )
            }
        };
        let write_slot = match DirectReceiptWriteSlot::new(
            key,
            expected_version,
            next_record_version,
            generation,
            mutation_sequence,
            original_cutoff,
        ) {
            Ok(write_slot) => write_slot,
            Err(error) => return latch_catalog_error(&mut catalog, error),
        };
        if write_slot.generation_before() != generation {
            return latch_catalog_error(
                &mut catalog,
                ReceiptLedgerError::Corrupt("direct write slot changed its generation fence"),
            );
        }
        let prepared = match prepare_direct_terminal(write_slot, terminal, terminal_epoch_ms) {
            Ok(prepared) => prepared,
            Err(error) if error.requires_reopen() => {
                return latch_catalog_error(&mut catalog, error)
            }
            Err(error) => return Err(error),
        };
        if prepared.record().binding() != prepared.wire_frame().binding()
            || prepared.record().binding().key() != key
            || prepared.record().binding().key_digest() != &key_digest
            || prepared.record().binding().expected_version() != expected_version
            || prepared.record().binding().committed_version() != next_record_version
            || prepared.record().binding().mutation_sequence() != mutation_sequence
            || prepared.record().binding().original_cutoff() != original_cutoff
            || prepared.record().binding().terminal_epoch_ms() != terminal_epoch_ms
            || prepared.record().binding().terminal_digest()
                != prepared.record().terminal().digest()
            || u64::try_from(prepared.record().bytes().len())
                != Ok(prepared.record().encoded_bytes())
            || prepared
                .record()
                .encoded_bytes()
                .checked_add(prepared.record().reserved_result_bytes())
                != Some(MAX_RECEIPT_ENTITLEMENT_BYTES)
        {
            return latch_catalog_error(
                &mut catalog,
                ReceiptLedgerError::Corrupt(
                    "prepared Direct publication does not match its ledger write slot",
                ),
            );
        }
        let (prepared_record, wire_frame) = prepared.into_parts();
        let binding = prepared_record.binding();
        let encoded = prepared_record.bytes();
        let encoded_bytes = prepared_record.encoded_bytes();
        let reserved_result_bytes = prepared_record.reserved_result_bytes();
        let committed_terminal = prepared_record.terminal().clone();
        let committed_key = binding.key().clone();
        let committed_key_digest = binding.key_digest().clone();
        let record = StoredActiveReceiptV1 {
            schema_version: RECEIPT_RECORD_SCHEMA_VERSION,
            mutation_sequence: binding.mutation_sequence(),
            record_version: binding.committed_version(),
            key: committed_key.clone(),
            key_digest: committed_key_digest.clone(),
            lifecycle: StoredActiveLifecycleV1::DirectTerminalUnacked {
                original_cutoff: binding.original_cutoff(),
                terminal_epoch_ms: binding.terminal_epoch_ms(),
                terminal_digest: binding.terminal_digest().clone(),
                terminal: committed_terminal.outcome_shared(),
            },
        };
        let replacement = CatalogEntry {
            record: record.clone(),
            encoded_bytes,
        };
        if let Err(error) = validate_catalog_replace(&catalog, &expected, &replacement) {
            if error.requires_reopen() {
                return latch_catalog_error(&mut catalog, error);
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_replacement_record(&record, encoded, deadline.as_instant(), || {
                commit_catalog_replace(&mut catalog, replacement);
            })
        {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(&key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        match self.read_active_record_bytes(&key_digest) {
            Ok(Some(committed)) if committed.as_slice() == encoded => {}
            Ok(Some(_)) | Ok(None) | Err(_) => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                });
            }
        }
        if check_deadline(deadline).is_err() || self.verify_named_authority().is_err() {
            catalog.unavailable = true;
            return Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: key_digest,
            });
        }
        let receipt = DirectTerminalUnackedReceipt::new(
            ReceiptRecordHeader::new(
                committed_key,
                committed_key_digest,
                next_record_version,
                mutation_sequence,
                encoded_bytes,
            ),
            original_cutoff,
            terminal_epoch_ms,
            committed_terminal,
            reserved_result_bytes,
        );
        Ok(CommittedDirectPublication::with_prepared_record(
            receipt,
            wire_frame,
            prepared_record,
        ))
    }

    #[cfg(test)]
    pub fn publish_direct_terminal(
        &self,
        key: &ReceiptKey,
        expected_version: ReceiptVersion,
        terminal_epoch_ms: u64,
        terminal: V5CanonicalTerminal,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<DirectTerminalUnackedReceipt, ReceiptLedgerError> {
        let deadline = deadline.into();
        self.publish_direct_terminal_publication(
            key,
            expected_version,
            terminal_epoch_ms,
            terminal,
            deadline,
        )
        .map(|publication| publication.into_parts().0)
    }

    pub fn acknowledge_direct(
        &self,
        key: &ReceiptKey,
        terminal_digest: &TerminalDigest,
        acknowledged_at_epoch_ms: u64,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<AcknowledgedTombstoneReceipt, ReceiptLedgerError> {
        let deadline = deadline.into();
        check_deadline(deadline)?;
        acknowledged_at_epoch_ms
            .checked_add(ACKNOWLEDGED_TOMBSTONE_TTL_MS)
            .ok_or(ReceiptLedgerError::TimestampOverflow)?;
        let key_digest = receipt_key_digest(key);
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        let classified = self.inspect_catalog_under_stable_fence(
            &mut catalog,
            deadline.as_instant(),
            |catalog| {
                if let Some(existing) = catalog.records.get(&key_digest) {
                    if &existing.record.key != key {
                        return Err(ReceiptLedgerError::ReceiptDigestCollision);
                    }
                    return Ok(existing.clone());
                }
                if catalog.invocation_index.contains_key(&key.invocation_id()) {
                    return Err(ReceiptLedgerError::InvocationIdentityMismatch);
                }
                if catalog
                    .reserved_task_index
                    .contains_key(&key.reserved_task_id())
                {
                    return Err(ReceiptLedgerError::ReservedTaskIdentityMismatch);
                }
                Err(ReceiptLedgerError::ReceiptNotFound)
            },
        )?;
        let expected = match classified {
            Ok(existing) => existing,
            Err(error) if error.requires_reopen() => {
                return latch_catalog_error(&mut catalog, error)
            }
            Err(error) => return Err(error),
        };
        let persisted = match self.read_entry_under_writer_lock(
            &mut catalog,
            &key_digest,
            deadline.as_instant(),
        )? {
            Some(persisted) if persisted == expected => persisted,
            Some(_) => {
                return latch_catalog_error(
                    &mut catalog,
                    ReceiptLedgerError::Corrupt("catalogued receipt row changed on disk"),
                )
            }
            None => {
                return latch_catalog_error(
                    &mut catalog,
                    ReceiptLedgerError::Corrupt("catalogued receipt row is missing"),
                )
            }
        };
        match persisted.state() {
            Ok(ReceiptState::AcknowledgedTombstone(tombstone)) => {
                if tombstone.terminal_digest() != terminal_digest {
                    return self.reject_before_mutation(
                        &mut catalog,
                        deadline,
                        ReceiptLedgerError::TerminalMismatch,
                    );
                }
                if acknowledged_at_epoch_ms >= tombstone.expires_at_epoch_ms() {
                    self.reclaim_expired_tombstone_under_writer_lock(
                        &mut catalog,
                        &key_digest,
                        acknowledged_at_epoch_ms,
                        deadline,
                    )?;
                    return Err(ReceiptLedgerError::ReceiptNotFound);
                }
                return Ok(tombstone);
            }
            Ok(ReceiptState::DirectTerminalUnacked(receipt)) => {
                if receipt
                    .terminal_epoch_ms()
                    .checked_add(DIRECT_TERMINAL_RETENTION_MS)
                    .is_some_and(|expires_at_epoch_ms| {
                        acknowledged_at_epoch_ms >= expires_at_epoch_ms
                    })
                {
                    self.reclaim_expired_direct_terminal_under_writer_lock(
                        &mut catalog,
                        &key_digest,
                        acknowledged_at_epoch_ms,
                        deadline,
                    )?;
                    return Err(ReceiptLedgerError::ReceiptNotFound);
                }
                if receipt.terminal().digest() != terminal_digest {
                    return self.reject_before_mutation(
                        &mut catalog,
                        deadline,
                        ReceiptLedgerError::TerminalMismatch,
                    );
                }
            }
            Ok(_) => {
                return self.reject_before_mutation(
                    &mut catalog,
                    deadline,
                    ReceiptLedgerError::ReceiptRowPresentUnsupported,
                )
            }
            Err(error) => return latch_catalog_error(&mut catalog, error),
        }
        if let Err(error) =
            self.materialize_batch_backed_record(&mut catalog, &key_digest, deadline)
        {
            return latch_catalog_error(&mut catalog, error);
        }

        let record = StoredActiveReceiptV1 {
            schema_version: RECEIPT_RECORD_SCHEMA_VERSION,
            mutation_sequence: 0,
            record_version: persisted.record.record_version.checked_next().ok_or(
                ReceiptLedgerError::Corrupt("receipt record version exhausted u64"),
            )?,
            key: key.clone(),
            key_digest: key_digest.clone(),
            lifecycle: StoredActiveLifecycleV1::AcknowledgedTombstone {
                terminal_digest: terminal_digest.clone(),
                acknowledged_at_epoch_ms,
            },
        };
        let (record, encoded) =
            serialize_reserved_record(record, MAX_ACKNOWLEDGED_TOMBSTONE_BYTES)?;
        let encoded_bytes =
            u64::try_from(encoded.len()).map_err(|_| ReceiptLedgerError::RecordTooLarge)?;
        let replacement = CatalogEntry {
            record: record.clone(),
            encoded_bytes,
        };
        if let Err(error) = validate_catalog_replace(&catalog, &persisted, &replacement) {
            return self.reject_before_mutation(&mut catalog, deadline, error);
        }
        let generation = latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let mutation_sequence = generation
            .checked_add(1)
            .ok_or(ReceiptLedgerError::Corrupt(
                "receipt generation exhausted u64",
            ))?;
        let witness = build_acknowledgement_commit_record(
            &persisted,
            terminal_digest.clone(),
            acknowledged_at_epoch_ms,
            mutation_sequence,
        )?;
        let (witness, witness_encoded) =
            serialize_reserved_record(witness, MAX_CANCEL_RESERVED_RECORD_BYTES)?;
        if let Err(error) = self.publish_replacement_record(
            &witness,
            &witness_encoded,
            deadline.as_instant(),
            || {},
        ) {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(&key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        if let Err(error) =
            self.publish_replacement_record(&record, &encoded, deadline.as_instant(), || {
                commit_catalog_replace(&mut catalog, replacement);
            })
        {
            catalog.unavailable = true;
            return Err(after_row_error(Some(&key_digest), error));
        }
        match self.read_active_record_bytes(&key_digest) {
            Ok(Some(committed)) if committed == encoded => {}
            Ok(Some(_)) | Ok(None) | Err(_) => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: key_digest,
                });
            }
        }
        if check_deadline(deadline).is_err() || self.verify_named_authority().is_err() {
            catalog.unavailable = true;
            return Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: key_digest,
            });
        }
        AcknowledgedTombstoneReceipt::new(
            key.clone(),
            receipt_key_digest(key),
            terminal_digest.clone(),
            acknowledged_at_epoch_ms,
            encoded_bytes,
        )
    }

    pub fn reclaim_expired_tombstones(
        &self,
        observed_at_epoch_ms: u64,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<usize, ReceiptLedgerError> {
        let deadline = deadline.into();
        check_deadline(deadline)?;
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        self.reclaim_expired_tombstones_under_writer_lock(
            &mut catalog,
            observed_at_epoch_ms,
            deadline,
        )
    }

    fn reclaim_expired_tombstones_under_writer_lock(
        &self,
        catalog: &mut ReceiptCatalog,
        observed_at_epoch_ms: u64,
        deadline: OperationDeadline,
    ) -> Result<usize, ReceiptLedgerError> {
        let mut expired = catalog
            .records
            .iter()
            .filter(|(_, entry)| {
                entry_is_expired_tombstone(entry, observed_at_epoch_ms)
                    || entry_is_expired_direct_terminal(entry, observed_at_epoch_ms)
                    || entry_is_expired_task_receipt_terminal(entry, observed_at_epoch_ms)
            })
            .map(|(digest, _)| digest.clone())
            .collect::<Vec<_>>();
        expired.sort_unstable_by(|left, right| left.as_str().cmp(right.as_str()));
        let total_expired = expired.len();
        let expired_tombstones = expired
            .iter()
            .filter(|digest| {
                catalog
                    .records
                    .get(*digest)
                    .is_some_and(|entry| entry.is_tombstone())
            })
            .cloned()
            .collect::<HashSet<_>>();
        let mut backing_groups: HashMap<
            String,
            (ReceiptBatchBacking, Vec<ReceiptKeyDigest>, bool),
        > = HashMap::new();
        for (digest, backing) in &catalog.batch_backing {
            let group = backing_groups
                .entry(backing.name.clone())
                .or_insert_with(|| (backing.clone(), Vec::new(), true));
            group.1.push(digest.clone());
            group.2 &= expired_tombstones.contains(digest)
                && catalog
                    .records
                    .get(digest)
                    .is_some_and(CatalogEntry::is_tombstone);
        }
        let mut bulk_groups = backing_groups
            .into_values()
            .filter(|(_, digests, all_expired_tombstones)| {
                *all_expired_tombstones && !digests.is_empty()
            })
            .collect::<Vec<_>>();
        bulk_groups.sort_unstable_by(|left, right| left.0.name.cmp(&right.0.name));
        let mut bulk_reclaimed = HashSet::new();
        for (backing, mut digests, _) in bulk_groups {
            check_deadline(deadline)?;
            digests.sort_unstable_by(|left, right| left.as_str().cmp(right.as_str()));
            let expected = digests
                .iter()
                .map(|digest| {
                    catalog
                        .records
                        .get(digest)
                        .cloned()
                        .ok_or(ReceiptLedgerError::Corrupt(
                            "expired receipt batch entry disappeared",
                        ))
                })
                .collect::<Result<Vec<_>, _>>()?;
            for entry in &expected {
                validate_catalog_remove(catalog, entry)?;
            }
            let generation = self.generation_under_writer_lock()?;
            let final_generation = generation
                .checked_add(u64::try_from(expected.len()).map_err(|_| {
                    ReceiptLedgerError::Corrupt("expired receipt batch size exceeds u64")
                })?)
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt generation exhausted u64",
                ))?;
            self.publish_generation(final_generation, digests.first(), deadline.as_instant())?;
            self.retire_receipt_batch_backings(std::slice::from_ref(&backing), deadline)?;
            for entry in &expected {
                commit_catalog_remove(catalog, entry);
                catalog.batch_backing.remove(&entry.record.key_digest);
                bulk_reclaimed.insert(entry.record.key_digest.clone());
            }
            if catalog.tombstone_compaction_backing.as_ref() == Some(&backing) {
                catalog.tombstone_compaction_backing = None;
            }
        }
        expired.retain(|digest| !bulk_reclaimed.contains(digest));
        for digest in &expired {
            match catalog
                .records
                .get(digest)
                .map(|entry| &entry.record.lifecycle)
            {
                Some(StoredActiveLifecycleV1::AcknowledgedTombstone { .. }) => {
                    self.reclaim_expired_tombstone_under_writer_lock(
                        catalog,
                        digest,
                        observed_at_epoch_ms,
                        deadline,
                    )?;
                }
                Some(StoredActiveLifecycleV1::DirectTerminalUnacked { .. }) => {
                    self.reclaim_expired_direct_terminal_under_writer_lock(
                        catalog,
                        digest,
                        observed_at_epoch_ms,
                        deadline,
                    )?;
                }
                Some(StoredActiveLifecycleV1::TaskTerminalReceiptBacked { .. }) => {
                    self.reclaim_expired_task_receipt_terminal_under_writer_lock(
                        catalog,
                        digest,
                        observed_at_epoch_ms,
                        deadline,
                    )?;
                }
                Some(_) => {
                    return latch_catalog_error(
                        catalog,
                        ReceiptLedgerError::Corrupt(
                            "expired retention candidate changed lifecycle",
                        ),
                    )
                }
                None => {
                    return latch_catalog_error(
                        catalog,
                        ReceiptLedgerError::Corrupt("expired retention candidate disappeared"),
                    )
                }
            }
        }
        Ok(total_expired)
    }

    fn reclaim_expired_tombstone_under_writer_lock(
        &self,
        catalog: &mut ReceiptCatalog,
        key_digest: &ReceiptKeyDigest,
        observed_at_epoch_ms: u64,
        deadline: OperationDeadline,
    ) -> Result<(), ReceiptLedgerError> {
        check_deadline(deadline)?;
        let expected =
            catalog
                .records
                .get(key_digest)
                .cloned()
                .ok_or(ReceiptLedgerError::Corrupt(
                    "expired tombstone disappeared while the writer lock was held",
                ))?;
        let persisted = self
            .read_entry_under_writer_lock(catalog, key_digest, deadline.as_instant())?
            .ok_or(ReceiptLedgerError::Corrupt(
                "catalogued expired tombstone row is missing",
            ))?;
        if persisted != expected {
            return latch_catalog_error(
                catalog,
                ReceiptLedgerError::Corrupt("catalogued expired tombstone changed on disk"),
            );
        }
        let expires_at_epoch_ms = match persisted.state() {
            Ok(ReceiptState::AcknowledgedTombstone(receipt)) => receipt.expires_at_epoch_ms(),
            Ok(_) => {
                return latch_catalog_error(
                    catalog,
                    ReceiptLedgerError::Corrupt(
                        "expired tombstone candidate changed lifecycle under writer lock",
                    ),
                )
            }
            Err(error) => return latch_catalog_error(catalog, error),
        };
        if observed_at_epoch_ms < expires_at_epoch_ms {
            return latch_catalog_error(
                catalog,
                ReceiptLedgerError::Corrupt("selected acknowledged tombstone is not expired"),
            );
        }
        let generation = latch_catalog_result(catalog, self.generation_under_writer_lock())?;
        let mutation_sequence = generation
            .checked_add(1)
            .ok_or(ReceiptLedgerError::Corrupt(
                "receipt generation exhausted u64",
            ))?;
        let record = build_expired_tombstone_deletion_record(
            &persisted,
            observed_at_epoch_ms,
            mutation_sequence,
        )?;
        let (record, encoded) =
            serialize_reserved_record(record, MAX_CANCEL_RESERVED_RECORD_BYTES)?;
        if let Err(error) = validate_catalog_remove(catalog, &persisted) {
            return latch_catalog_error(catalog, error);
        }
        if let Err(error) =
            self.publish_replacement_record(&record, &encoded, deadline.as_instant(), || {
                commit_catalog_remove(catalog, &persisted);
            })
        {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        if let Err(error) = self.remove_expired_deletion_witness(key_digest, &encoded, deadline) {
            catalog.unavailable = true;
            return Err(error);
        }
        if check_deadline(deadline).is_err() || self.verify_named_authority().is_err() {
            catalog.unavailable = true;
            return Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: key_digest.clone(),
            });
        }
        Ok(())
    }

    fn reclaim_expired_direct_terminal_under_writer_lock(
        &self,
        catalog: &mut ReceiptCatalog,
        key_digest: &ReceiptKeyDigest,
        observed_at_epoch_ms: u64,
        deadline: OperationDeadline,
    ) -> Result<(), ReceiptLedgerError> {
        check_deadline(deadline)?;
        let expected =
            catalog
                .records
                .get(key_digest)
                .cloned()
                .ok_or(ReceiptLedgerError::Corrupt(
                    "expired Direct receipt disappeared while the writer lock was held",
                ))?;
        let persisted = self
            .read_entry_under_writer_lock(catalog, key_digest, deadline.as_instant())?
            .ok_or(ReceiptLedgerError::Corrupt(
                "catalogued expired Direct receipt row is missing",
            ))?;
        if persisted != expected {
            return latch_catalog_error(
                catalog,
                ReceiptLedgerError::Corrupt("catalogued expired Direct receipt changed on disk"),
            );
        }
        let expires_at_epoch_ms = match persisted.state() {
            Ok(ReceiptState::DirectTerminalUnacked(receipt)) => receipt
                .terminal_epoch_ms()
                .checked_add(DIRECT_TERMINAL_RETENTION_MS)
                .ok_or(ReceiptLedgerError::Corrupt(
                    "Direct terminal expiry exceeds u64",
                ))?,
            Ok(_) => {
                return latch_catalog_error(
                    catalog,
                    ReceiptLedgerError::Corrupt(
                        "expired Direct candidate changed lifecycle under writer lock",
                    ),
                )
            }
            Err(error) => return latch_catalog_error(catalog, error),
        };
        if observed_at_epoch_ms < expires_at_epoch_ms {
            return latch_catalog_error(
                catalog,
                ReceiptLedgerError::Corrupt("selected Direct terminal is not expired"),
            );
        }
        if let Err(error) = self.materialize_batch_backed_record(catalog, key_digest, deadline) {
            return latch_catalog_error(catalog, error);
        }

        let generation = latch_catalog_result(catalog, self.generation_under_writer_lock())?;
        let mutation_sequence = generation
            .checked_add(1)
            .ok_or(ReceiptLedgerError::Corrupt(
                "receipt generation exhausted u64",
            ))?;
        let record = build_expired_direct_deletion_record(
            &persisted,
            observed_at_epoch_ms,
            mutation_sequence,
        )?;
        let (record, encoded) =
            serialize_reserved_record(record, MAX_CANCEL_RESERVED_RECORD_BYTES)?;
        if let Err(error) = validate_catalog_remove(catalog, &persisted) {
            return latch_catalog_error(catalog, error);
        }
        if let Err(error) =
            self.publish_replacement_record(&record, &encoded, deadline.as_instant(), || {
                commit_catalog_remove(catalog, &persisted);
            })
        {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        if let Err(error) = self.remove_expired_deletion_witness(key_digest, &encoded, deadline) {
            catalog.unavailable = true;
            return Err(error);
        }
        if check_deadline(deadline).is_err() || self.verify_named_authority().is_err() {
            catalog.unavailable = true;
            return Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: key_digest.clone(),
            });
        }
        Ok(())
    }

    fn reclaim_expired_task_receipt_terminal_under_writer_lock(
        &self,
        catalog: &mut ReceiptCatalog,
        key_digest: &ReceiptKeyDigest,
        observed_at_epoch_ms: u64,
        deadline: OperationDeadline,
    ) -> Result<(), ReceiptLedgerError> {
        check_deadline(deadline)?;
        let expected =
            catalog
                .records
                .get(key_digest)
                .cloned()
                .ok_or(ReceiptLedgerError::Corrupt(
                    "expired receipt-backed Task disappeared while the writer lock was held",
                ))?;
        let persisted = self
            .read_entry_under_writer_lock(catalog, key_digest, deadline.as_instant())?
            .ok_or(ReceiptLedgerError::Corrupt(
                "catalogued expired receipt-backed Task row is missing",
            ))?;
        if persisted != expected {
            return latch_catalog_error(
                catalog,
                ReceiptLedgerError::Corrupt(
                    "catalogued expired receipt-backed Task changed on disk",
                ),
            );
        }
        let expires_at_epoch_ms = match persisted.state() {
            Ok(ReceiptState::TaskTerminalReceiptBacked(receipt)) => receipt.expires_at_epoch_ms(),
            Ok(_) => {
                return latch_catalog_error(
                    catalog,
                    ReceiptLedgerError::Corrupt(
                        "expired receipt-backed Task candidate changed lifecycle under writer lock",
                    ),
                )
            }
            Err(error) => return latch_catalog_error(catalog, error),
        };
        if observed_at_epoch_ms < expires_at_epoch_ms {
            return latch_catalog_error(
                catalog,
                ReceiptLedgerError::Corrupt("selected receipt-backed Task terminal is not expired"),
            );
        }

        let generation = latch_catalog_result(catalog, self.generation_under_writer_lock())?;
        let mutation_sequence = generation
            .checked_add(1)
            .ok_or(ReceiptLedgerError::Corrupt(
                "receipt generation exhausted u64",
            ))?;
        let record = build_expired_task_receipt_deletion_record(
            &persisted,
            observed_at_epoch_ms,
            mutation_sequence,
        )?;
        let (record, encoded) =
            serialize_reserved_record(record, MAX_CANCEL_RESERVED_RECORD_BYTES)?;
        if let Err(error) = validate_catalog_remove(catalog, &persisted) {
            return latch_catalog_error(catalog, error);
        }
        if let Err(error) =
            self.publish_replacement_record(&record, &encoded, deadline.as_instant(), || {
                commit_catalog_remove(catalog, &persisted);
            })
        {
            if !matches!(error, ReceiptLedgerError::DeadlineExceeded) {
                catalog.unavailable = true;
            }
            return Err(error);
        }
        if let Err(error) =
            self.publish_generation(mutation_sequence, Some(key_digest), deadline.as_instant())
        {
            catalog.unavailable = true;
            return Err(error);
        }
        if let Err(error) = self.remove_expired_deletion_witness(key_digest, &encoded, deadline) {
            catalog.unavailable = true;
            return Err(error);
        }
        if check_deadline(deadline).is_err() || self.verify_named_authority().is_err() {
            catalog.unavailable = true;
            return Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: key_digest.clone(),
            });
        }
        Ok(())
    }

    fn reject_before_mutation<T>(
        &self,
        catalog: &mut ReceiptCatalog,
        deadline: OperationDeadline,
        error: ReceiptLedgerError,
    ) -> Result<T, ReceiptLedgerError> {
        check_deadline(deadline)?;
        latch_catalog_result(catalog, self.verify_named_authority())?;
        Err(error)
    }

    pub fn read_reserved(
        &self,
        receipt_key_digest: &ReceiptKeyDigest,
    ) -> Result<Option<ReservedReceipt>, ReceiptLedgerError> {
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        self.read_entry_under_writer_lock(&mut catalog, receipt_key_digest, None)?
            .map(|entry| entry.reservation())
            .transpose()
    }

    fn recover_exact(
        &self,
        key: &ReceiptKey,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<ReceiptState, ReceiptLedgerError> {
        self.recover_exact_inner(key, None, deadline.into())
    }

    fn recover_exact_at(
        &self,
        key: &ReceiptKey,
        observed_at_epoch_ms: u64,
        deadline: impl Into<OperationDeadline>,
    ) -> Result<ReceiptState, ReceiptLedgerError> {
        self.recover_exact_inner(key, Some(observed_at_epoch_ms), deadline.into())
    }

    fn recover_exact_inner(
        &self,
        key: &ReceiptKey,
        observed_at_epoch_ms: Option<u64>,
        deadline: OperationDeadline,
    ) -> Result<ReceiptState, ReceiptLedgerError> {
        check_deadline(deadline)?;
        let key_digest = receipt_key_digest(key);
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        let identity_mismatch = self.inspect_catalog_under_stable_fence(
            &mut catalog,
            deadline.as_instant(),
            |catalog| {
                if catalog
                    .invocation_index
                    .get(&key.invocation_id())
                    .is_some_and(|existing| existing != &key_digest)
                {
                    Some(ReceiptLedgerError::InvocationIdentityMismatch)
                } else if catalog
                    .reserved_task_index
                    .get(&key.reserved_task_id())
                    .is_some_and(|existing| existing != &key_digest)
                {
                    Some(ReceiptLedgerError::ReservedTaskIdentityMismatch)
                } else {
                    None
                }
            },
        )?;
        if let Some(error) = identity_mismatch {
            return Err(error);
        }
        let recovered =
            self.read_entry_under_writer_lock(&mut catalog, &key_digest, deadline.as_instant())?;
        let result = match recovered {
            Some(entry) if &entry.record.key != key => {
                return latch_catalog_error(
                    &mut catalog,
                    ReceiptLedgerError::ReceiptDigestCollision,
                )
            }
            Some(entry) => match entry.state() {
                Ok(ReceiptState::AcknowledgedTombstone(receipt))
                    if observed_at_epoch_ms
                        .is_some_and(|observed| observed >= receipt.expires_at_epoch_ms()) =>
                {
                    self.reclaim_expired_tombstone_under_writer_lock(
                        &mut catalog,
                        &key_digest,
                        observed_at_epoch_ms.expect("expiry guard requires an epoch"),
                        deadline,
                    )?;
                    return Err(ReceiptLedgerError::ReceiptNotFound);
                }
                Ok(ReceiptState::DirectTerminalUnacked(receipt))
                    if observed_at_epoch_ms.is_some_and(|observed| {
                        receipt
                            .terminal_epoch_ms()
                            .checked_add(DIRECT_TERMINAL_RETENTION_MS)
                            .is_some_and(|expires_at_epoch_ms| observed >= expires_at_epoch_ms)
                    }) =>
                {
                    self.reclaim_expired_direct_terminal_under_writer_lock(
                        &mut catalog,
                        &key_digest,
                        observed_at_epoch_ms.expect("expiry guard requires an epoch"),
                        deadline,
                    )?;
                    return Err(ReceiptLedgerError::ReceiptNotFound);
                }
                Ok(state) => Ok(state),
                Err(error) => return latch_catalog_error(&mut catalog, error),
            },
            None => Err(ReceiptLedgerError::ReceiptNotFound),
        };
        check_deadline(deadline)?;
        result
    }

    fn resolve_task_exact(
        &self,
        task_id: TaskId,
        deadline: OperationDeadline,
    ) -> Result<ReceiptState, ReceiptLedgerError> {
        check_deadline(deadline)?;
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        let key_digest = self.inspect_catalog_under_stable_fence(
            &mut catalog,
            deadline.as_instant(),
            |catalog| catalog.reserved_task_index.get(&task_id).cloned(),
        )?;
        let key_digest = key_digest.ok_or(ReceiptLedgerError::ReceiptNotFound)?;
        let entry = self
            .read_entry_under_writer_lock(&mut catalog, &key_digest, deadline.as_instant())?
            .ok_or(ReceiptLedgerError::ReceiptNotFound)?;
        if entry.record.key.reserved_task_id() != task_id {
            return latch_catalog_error(
                &mut catalog,
                ReceiptLedgerError::Corrupt(
                    "reserved Task index points to a different Task identity",
                ),
            );
        }
        let state = match entry.state() {
            Ok(state) => state,
            Err(error) => return latch_catalog_error(&mut catalog, error),
        };
        if !matches!(
            state,
            ReceiptState::DirectTerminalUnacked(_)
                | ReceiptState::TaskPromisedUnbound(_)
                | ReceiptState::TaskPromisedActorBound(_)
                | ReceiptState::TaskHandoffActorBound(_)
                | ReceiptState::TaskReceiptOwnedActorBound(_)
                | ReceiptState::TaskTerminalReceiptBacked(_)
                | ReceiptState::TaskBound(_)
                | ReceiptState::TaskTerminalBound(_)
                | ReceiptState::TaskRetirementPending(_)
        ) {
            return Err(ReceiptLedgerError::ReceiptNotFound);
        }
        check_deadline(deadline)?;
        Ok(state)
    }

    fn inspect_catalog_under_stable_fence<T>(
        &self,
        catalog: &mut ReceiptCatalog,
        deadline: Option<Instant>,
        inspect: impl FnOnce(&ReceiptCatalog) -> T,
    ) -> Result<T, ReceiptLedgerError> {
        self.inspect_catalog_with_generation_under_stable_fence(
            catalog,
            deadline,
            |catalog, _generation| inspect(catalog),
        )
    }

    fn inspect_catalog_with_generation_under_stable_fence<T>(
        &self,
        catalog: &mut ReceiptCatalog,
        deadline: Option<Instant>,
        inspect: impl FnOnce(&ReceiptCatalog, u64) -> T,
    ) -> Result<T, ReceiptLedgerError> {
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        check_optional_deadline(deadline)?;
        latch_catalog_result(catalog, self.verify_named_authority())?;
        check_optional_deadline(deadline)?;
        let generation_before = latch_catalog_result(catalog, self.generation_under_writer_lock())?;
        check_optional_deadline(deadline)?;
        let inspected = inspect(catalog, generation_before);
        check_optional_deadline(deadline)?;
        let generation_after = latch_catalog_result(catalog, self.generation_under_writer_lock())?;
        if generation_after != generation_before {
            return latch_catalog_error(
                catalog,
                ReceiptLedgerError::ConcurrentGenerationChange {
                    generation_before,
                    generation_after,
                },
            );
        }
        check_optional_deadline(deadline)?;
        latch_catalog_result(catalog, self.verify_named_authority())?;
        check_optional_deadline(deadline)?;
        Ok(inspected)
    }

    fn read_entry_under_writer_lock(
        &self,
        catalog: &mut ReceiptCatalog,
        receipt_key_digest: &ReceiptKeyDigest,
        deadline: Option<Instant>,
    ) -> Result<Option<CatalogEntry>, ReceiptLedgerError> {
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        check_optional_deadline(deadline)?;
        latch_catalog_result(catalog, self.verify_named_authority())?;
        check_optional_deadline(deadline)?;
        let generation_before = latch_catalog_result(catalog, self.generation_under_writer_lock())?;
        check_optional_deadline(deadline)?;
        let entry = if let Some(backing) = catalog.batch_backing.get(receipt_key_digest) {
            let catalogued = catalog.records.get(receipt_key_digest).cloned();
            if catalogued
                .as_ref()
                .is_some_and(|entry| entry.record.result_body_is_on_disk())
            {
                // The catalog holds the digest alone; the body comes from the
                // same verified batch frame the row was published in.
                match self.read_verified_receipt_batch(backing) {
                    Ok(batch) => batch
                        .rows
                        .into_iter()
                        .find(|row| row.record.key_digest == *receipt_key_digest)
                        .map(|row| CatalogEntry {
                            encoded_bytes: row.encoded.len() as u64,
                            record: row.record,
                        }),
                    Err(error) => return latch_catalog_error(catalog, error),
                }
            } else {
                if let Err(error) = self.verify_receipt_batch_backing(backing) {
                    return latch_catalog_error(catalog, error);
                }
                catalogued
            }
        } else {
            match self.read_active_record(receipt_key_digest) {
                Ok(entry) => entry,
                Err(error) => return latch_catalog_error(catalog, error),
            }
        };
        check_optional_deadline(deadline)?;
        let generation_after = latch_catalog_result(catalog, self.generation_under_writer_lock())?;
        if generation_after != generation_before {
            return latch_catalog_error(
                catalog,
                ReceiptLedgerError::ConcurrentGenerationChange {
                    generation_before,
                    generation_after,
                },
            );
        }
        check_optional_deadline(deadline)?;
        latch_catalog_result(catalog, self.verify_named_authority())?;
        check_optional_deadline(deadline)?;
        let result = match (catalog.records.get(receipt_key_digest), entry) {
            (None, None) => Ok(None),
            (None, Some(_)) => Err(ReceiptLedgerError::Corrupt(
                "receipt row is present outside the recovered catalog",
            )),
            (Some(_), None) => Err(ReceiptLedgerError::Corrupt(
                "catalogued receipt row is missing",
            )),
            (Some(expected), Some(actual)) if expected == &actual => Ok(Some(actual)),
            (Some(_), Some(_)) => Err(ReceiptLedgerError::Corrupt(
                "catalogued receipt row changed on disk",
            )),
        };
        if result.is_err() {
            catalog.unavailable = true;
        }
        result
    }

    /// Inspect the effective ledger records once without invoking
    /// startup recovery, which may publish or remove durable records.
    pub(crate) fn read_archived_receipts(
        receipts: &StateDirectory,
        deadline: Instant,
    ) -> Result<Vec<ArchivedLedgerReceipt>, ReceiptLedgerError> {
        let deadline = Some(deadline);
        check_optional_deadline(deadline)?;
        let receipts_file = receipts
            .open_retained_handle()
            .map_err(|error| storage_error("clone archived receipts directory", error))?;
        let active = receipts
            .retain_directory_child(OsStr::new(ACTIVE_DIRECTORY_NAME))
            .map_err(|error| storage_error("retain archived receipt active directory", error))?;
        let active_file = active
            .open_retained_handle()
            .map_err(|error| storage_error("clone archived receipt active directory", error))?;
        verify_recovery_authority(receipts, &receipts_file, &active, &active_file)?;

        let generation = receipts
            .retain_regular_child(OsStr::new(GENERATION_FILE_NAME))
            .map_err(|error| storage_error("retain archived receipt generation", error))?;
        let mut generation_file =
            open_state_regular_child(&receipts_file, OsStr::new(GENERATION_FILE_NAME))
                .map_err(|error| storage_error("open archived receipt generation", error))?;
        verify_state_owner_only(&generation_file).map_err(|error| {
            storage_error("verify archived receipt generation ownership", error)
        })?;
        if state_file_identity(&generation_file)
            .map_err(|error| storage_error("identify archived receipt generation", error))?
            != generation.identity()
        {
            return Err(ReceiptLedgerError::Corrupt(
                "archived receipt generation changed identity",
            ));
        }
        let before = read_generation_value(&mut generation_file)?;
        let recovered = Self::recover_existing_catalog(
            receipts,
            &receipts_file,
            &active,
            &active_file,
            deadline,
        )?;
        if recovered.maximum_mutation_sequence > before
            || recovered.expired_deletion_mutation_sequence.is_some()
            || recovered.acknowledgement_recovery.is_some()
        {
            return Err(ReceiptLedgerError::Corrupt(
                "archived receipt ledger is not settled",
            ));
        }
        let catalog = &recovered.catalog;
        let mut archived = Vec::with_capacity(catalog.records.len());
        for (digest, entry) in &catalog.records {
            check_optional_deadline(deadline)?;
            let key = &entry.record.key;
            let state = match &entry.record.lifecycle {
                StoredActiveLifecycleV1::AcknowledgedTombstone {
                    terminal_digest, ..
                } => ArchivedLedgerState::Acknowledged(terminal_digest.clone()),
                StoredActiveLifecycleV1::TaskTerminalReceiptBacked { .. } => {
                    let backing = catalog.batch_backing.get(digest);
                    let file_name = backing
                        .map_or_else(|| format!("{digest}.json"), |backing| backing.name.clone());
                    let (actual, file_sha256) =
                        read_archived_member(&active_file, &file_name, key)?;
                    if entry != &actual
                        || backing.is_some_and(|backing| {
                            file_sha256 != ArtifactSha256::from_sha256(backing.encoded_digest)
                        })
                    {
                        return Err(ReceiptLedgerError::Corrupt(
                            "archived receipt row changed after catalog inspection",
                        ));
                    }
                    let ReceiptState::TaskTerminalReceiptBacked(terminal) = actual.state()? else {
                        return Err(ReceiptLedgerError::Corrupt(
                            "archived receipt row is not a Task terminal",
                        ));
                    };
                    ArchivedLedgerState::Terminal {
                        terminal_digest: terminal.terminal().digest().clone(),
                        expires_at_epoch_ms: terminal.expires_at_epoch_ms(),
                        file_name,
                        file_sha256,
                    }
                }
                StoredActiveLifecycleV1::CancelReserved { .. }
                | StoredActiveLifecycleV1::ReservedUnbound { .. }
                | StoredActiveLifecycleV1::ReservedActorBound { .. }
                | StoredActiveLifecycleV1::DirectTerminalUnacked { .. } => {
                    ArchivedLedgerState::NoTask
                }
                StoredActiveLifecycleV1::ReservedBegun { .. }
                | StoredActiveLifecycleV1::TaskPromisedUnbound { .. }
                | StoredActiveLifecycleV1::TaskPromisedActorBound { .. }
                | StoredActiveLifecycleV1::TaskHandoffActorBound { .. }
                | StoredActiveLifecycleV1::TaskReceiptOwnedActorBound { .. } => {
                    ArchivedLedgerState::Unsettled
                }
                StoredActiveLifecycleV1::ExpiredDeletion { .. }
                | StoredActiveLifecycleV1::ExpiredTombstoneDeletion { .. }
                | StoredActiveLifecycleV1::ExpiredDirectDeletion { .. }
                | StoredActiveLifecycleV1::ExpiredTaskReceiptDeletion { .. }
                | StoredActiveLifecycleV1::CompletedTaskHandoffDeletion { .. }
                | StoredActiveLifecycleV1::AcknowledgementCommit { .. } => {
                    return Err(ReceiptLedgerError::Corrupt(
                        "archive recovery witness remained a live receipt row",
                    ));
                }
            };
            archived.push(ArchivedLedgerReceipt {
                key: key.clone(),
                state,
            });
        }
        let after = read_generation_value(&mut generation_file)?;
        generation
            .validate_named_identity()
            .map_err(|error| storage_error("validate named archived receipt generation", error))?;
        if before != after {
            return Err(ReceiptLedgerError::Corrupt(
                "archived receipt generation changed",
            ));
        }
        verify_recovery_authority(receipts, &receipts_file, &active, &active_file)?;
        check_optional_deadline(deadline)?;
        Ok(archived)
    }

    /// Resolve a manifest-selected member using only its exact durable frame.
    pub(crate) fn read_selected_archived_receipt(
        receipts: &StateDirectory,
        key: &ReceiptKey,
        file_name: &str,
        expected_sha256: &ArtifactSha256,
        deadline: Instant,
    ) -> Result<ReceiptState, ReceiptLedgerError> {
        let deadline = Some(deadline);
        check_optional_deadline(deadline)?;
        let receipts_file = receipts
            .open_retained_handle()
            .map_err(|error| storage_error("clone archived receipts directory", error))?;
        let active = receipts
            .retain_directory_child(OsStr::new(ACTIVE_DIRECTORY_NAME))
            .map_err(|error| storage_error("retain archived receipt active directory", error))?;
        let active_file = active
            .open_retained_handle()
            .map_err(|error| storage_error("clone archived receipt active directory", error))?;
        verify_recovery_authority(receipts, &receipts_file, &active, &active_file)?;
        let record = read_archived_member(&active_file, file_name, key);
        check_optional_deadline(deadline)?;
        let (record, sha256) = record?;
        if &sha256 != expected_sha256 {
            return Err(ReceiptLedgerError::Corrupt(
                "selected archived receipt bytes changed",
            ));
        }
        let state = record.state()?;
        verify_recovery_authority(receipts, &receipts_file, &active, &active_file)?;
        check_optional_deadline(deadline)?;
        Ok(state)
    }

    fn recover_existing_catalog(
        receipts: &StateDirectory,
        receipts_file: &File,
        active: &StateDirectory,
        active_file: &File,
        deadline: Option<Instant>,
    ) -> Result<RecoveredCatalog, ReceiptLedgerError> {
        check_optional_deadline(deadline)?;
        verify_recovery_authority(receipts, receipts_file, active, active_file)?;
        let mut names = Vec::new();
        active
            .visit_immediate_names(|name| {
                recovery_checkpoint(deadline)?;
                names.push(name);
                Ok::<_, io::Error>(())
            })
            .map_err(|error| recovery_error("enumerate receipt active directory", error))?;
        names.sort_by(|left, right| {
            let left_batch = left
                .to_str()
                .is_some_and(|name| name.starts_with("receipt-batch."));
            let right_batch = right
                .to_str()
                .is_some_and(|name| name.starts_with("receipt-batch."));
            right_batch.cmp(&left_batch).then_with(|| left.cmp(right))
        });
        let mut catalog = ReceiptCatalog::default();
        let mut maximum_mutation_sequence = 0;
        let mut mutation_sequences = HashSet::new();
        let mut recovered_invocations = HashMap::new();
        let mut recovered_tasks = HashMap::new();
        let mut temporary_entries = Vec::new();
        let mut standalone_copies = Vec::new();
        let mut expired_deletions = Vec::new();
        let mut expired_deletion_mutation_sequence = None;
        let mut acknowledgement_recovery = None;
        for name in names {
            check_optional_deadline(deadline)?;
            let Some(name_text) = name.to_str() else {
                return Err(ReceiptLedgerError::Corrupt(
                    "receipt active entry name is not UTF-8",
                ));
            };
            if parse_receipt_temporary_name(name_text)? || parse_cleanup_quarantine_name(name_text)?
            {
                let temporary = open_state_regular_child(active_file, &name)
                    .map_err(|error| storage_error("open abandoned receipt staging file", error))?;
                verify_state_owner_only(&temporary).map_err(|error| {
                    storage_error("verify abandoned receipt staging ownership", error)
                })?;
                let identity = state_file_identity(&temporary).map_err(|error| {
                    storage_error("identify abandoned receipt staging file", error)
                })?;
                drop(temporary);
                temporary_entries.push((name, identity));
                continue;
            }
            if parse_receipt_batch_name(name_text)?.is_some() {
                let mut retained = open_state_regular_child(active_file, &name)
                    .map_err(|error| storage_error("open receipt batch during recovery", error))?;
                verify_state_owner_only(&retained).map_err(|error| {
                    storage_error("verify recovered receipt batch ownership", error)
                })?;
                let identity = state_file_identity(&retained)
                    .map_err(|error| storage_error("identify recovered receipt batch", error))?;
                let mut encoded = Vec::new();
                Read::by_ref(&mut retained)
                    .take(MAX_RECEIPT_BATCH_BYTES + 1)
                    .read_to_end(&mut encoded)
                    .map_err(|error| storage_error("read recovered receipt batch", error))?;
                let batch = decode_receipt_batch(&encoded)?;
                let is_partial_tombstone_batch = batch.rows.len() < MAX_RECEIPT_BATCH_ENVELOPE_ROWS
                    && batch.rows.iter().all(|row| {
                        matches!(
                            &row.record.lifecycle,
                            StoredActiveLifecycleV1::AcknowledgedTombstone { .. }
                        )
                    });
                let backing =
                    ReceiptBatchBacking::from_encoded(name_text.to_owned(), identity, &encoded);
                for row in batch.rows {
                    let entry = CatalogEntry {
                        record: row.record,
                        encoded_bytes: row.encoded.len() as u64,
                    };
                    let digest = entry.record.key_digest.clone();
                    let sequence_is_new = mutation_sequences.insert(entry.record.mutation_sequence);
                    maximum_mutation_sequence =
                        maximum_mutation_sequence.max(entry.record.mutation_sequence);
                    if let Some(previous) = catalog.records.get(&digest).cloned() {
                        if previous == entry {
                            catalog.batch_backing.insert(digest, backing.clone());
                            continue;
                        }
                        if !sequence_is_new {
                            return Err(ReceiptLedgerError::Corrupt(
                                "receipt recovery contains a duplicate mutation sequence",
                            ));
                        }
                        if previous.record.key != entry.record.key
                            || previous.record.record_version == entry.record.record_version
                            || previous.record.mutation_sequence == entry.record.mutation_sequence
                        {
                            return Err(ReceiptLedgerError::Corrupt(
                                "receipt batch history has an ambiguous exact successor",
                            ));
                        }
                        if entry.record.record_version > previous.record.record_version
                            && entry.record.mutation_sequence > previous.record.mutation_sequence
                        {
                            validate_catalog_replace(&catalog, &previous, &entry)?;
                            commit_catalog_replace(&mut catalog, entry);
                            catalog.batch_backing.insert(digest, backing.clone());
                        }
                    } else {
                        if !sequence_is_new {
                            return Err(ReceiptLedgerError::Corrupt(
                                "receipt recovery contains a duplicate mutation sequence",
                            ));
                        }
                        insert_catalog_entry(&mut catalog, entry, true)?;
                        catalog.batch_backing.insert(digest, backing.clone());
                    }
                }
                if is_partial_tombstone_batch {
                    catalog.tombstone_compaction_backing = Some(backing);
                }
                continue;
            }
            let digest = parse_receipt_record_name(name_text)?;
            let mut retained = open_state_regular_child(active_file, &name)
                .map_err(|error| storage_error("open receipt row during recovery", error))?;
            verify_state_owner_only(&retained)
                .map_err(|error| storage_error("verify recovered receipt row ownership", error))?;
            let identity = state_file_identity(&retained)
                .map_err(|error| storage_error("identify recovered receipt row", error))?;
            let entry = read_active_record_from_retained(&mut retained, &digest)?;
            check_optional_deadline(deadline)?;
            if let Some(previous) = catalog.records.get(&digest).cloned() {
                if catalog.batch_backing.contains_key(&digest) && previous == entry {
                    let bytes = read_active_record_bytes_from_retained(&mut retained)?;
                    standalone_copies.push(StandaloneReceiptCopy {
                        digest,
                        identity,
                        encoded_digest: Sha256::digest(&bytes).into(),
                    });
                    continue;
                }
                let compact_tombstone_successor = matches!(
                    (&previous.record.lifecycle, &entry.record.lifecycle),
                    (
                        StoredActiveLifecycleV1::DirectTerminalUnacked {
                            terminal_digest: previous_digest,
                            terminal_epoch_ms,
                            ..
                        },
                        StoredActiveLifecycleV1::AcknowledgedTombstone {
                            terminal_digest,
                            acknowledged_at_epoch_ms,
                        }
                    ) if terminal_digest == previous_digest
                        && acknowledged_at_epoch_ms >= terminal_epoch_ms
                );
                if !catalog.batch_backing.contains_key(&digest)
                    || previous.record.key != entry.record.key
                    || (!compact_tombstone_successor
                        && entry.record.mutation_sequence <= previous.record.mutation_sequence)
                    || (!compact_tombstone_successor
                        && entry.record.record_version <= previous.record.record_version)
                {
                    return Err(ReceiptLedgerError::Corrupt(
                        "standalone receipt row does not exactly supersede its batch-backed row",
                    ));
                }
                if !entry.is_tombstone() {
                    if !mutation_sequences.insert(entry.record.mutation_sequence) {
                        return Err(ReceiptLedgerError::Corrupt(
                            "receipt recovery contains a duplicate mutation sequence",
                        ));
                    }
                    maximum_mutation_sequence =
                        maximum_mutation_sequence.max(entry.record.mutation_sequence);
                }
                validate_catalog_replace(&catalog, &previous, &entry)?;
                commit_catalog_replace(&mut catalog, entry);
                catalog.batch_backing.remove(&digest);
                continue;
            }
            if recovered_invocations
                .insert(
                    entry.record.key.invocation_id(),
                    entry.record.key_digest.clone(),
                )
                .is_some()
            {
                return Err(ReceiptLedgerError::Corrupt(
                    "receipt catalog contains a duplicate invocation id",
                ));
            }
            if recovered_tasks
                .insert(
                    entry.record.key.reserved_task_id(),
                    entry.record.key_digest.clone(),
                )
                .is_some()
            {
                return Err(ReceiptLedgerError::Corrupt(
                    "receipt catalog contains a duplicate reserved task id",
                ));
            }
            if !entry.is_tombstone() {
                if !mutation_sequences.insert(entry.record.mutation_sequence) {
                    return Err(ReceiptLedgerError::Corrupt(
                        "receipt recovery contains a duplicate mutation sequence",
                    ));
                }
                maximum_mutation_sequence =
                    maximum_mutation_sequence.max(entry.record.mutation_sequence);
            }
            if entry.is_expired_deletion() {
                if expired_deletion_mutation_sequence
                    .replace(entry.record.mutation_sequence)
                    .is_some()
                {
                    return Err(ReceiptLedgerError::Corrupt(
                        "receipt recovery contains more than one expiry deletion witness",
                    ));
                }
                drop(retained);
                expired_deletions.push((name, identity));
                continue;
            }
            if entry.is_acknowledgement_commit() {
                if acknowledgement_recovery.is_some() {
                    return Err(ReceiptLedgerError::Corrupt(
                        "receipt recovery contains more than one acknowledgement witness",
                    ));
                }
                let compact_record = build_acknowledged_tombstone_record_from_witness(&entry)?;
                let (compact_record, compact_encoded) =
                    serialize_reserved_record(compact_record, MAX_ACKNOWLEDGED_TOMBSTONE_BYTES)?;
                let compact_entry = CatalogEntry {
                    record: compact_record.clone(),
                    encoded_bytes: u64::try_from(compact_encoded.len())
                        .map_err(|_| ReceiptLedgerError::RecordTooLarge)?,
                };
                insert_catalog_entry(&mut catalog, compact_entry, true)?;
                acknowledgement_recovery = Some(AcknowledgementRecovery {
                    compact_record,
                    compact_encoded,
                    mutation_sequence: entry.record.mutation_sequence,
                });
                continue;
            }
            insert_catalog_entry(&mut catalog, entry, true)?;
        }
        check_optional_deadline(deadline)?;
        verify_recovery_authority(receipts, receipts_file, active, active_file)?;
        check_optional_deadline(deadline)?;
        Ok(RecoveredCatalog {
            catalog,
            maximum_mutation_sequence,
            staging: temporary_entries,
            standalone_copies,
            expired_deletions,
            expired_deletion_mutation_sequence,
            acknowledgement_recovery,
        })
    }

    fn remove_active_staging(
        &self,
        temporary_entries: Vec<RecoveryStagingEntry>,
        deadline: Option<Instant>,
    ) -> Result<(), ReceiptLedgerError> {
        check_optional_deadline(deadline)?;
        let mut cleanup_started = false;
        for (name, identity) in temporary_entries {
            if let Err(error) = check_optional_deadline(deadline) {
                if cleanup_started {
                    sync_recovery_cleanup_directory(&self.active_file).map_err(|sync_error| {
                        storage_error("sync partial abandoned receipt cleanup", sync_error)
                    })?;
                }
                return Err(error);
            }
            cleanup_started = true;
            let removal = self.remove_verified_recovery_staging(&self.active_file, &name, identity);
            if let Err(error) = removal {
                sync_recovery_cleanup_directory(&self.active_file).map_err(|sync_error| {
                    storage_error("sync failed abandoned receipt cleanup", sync_error)
                })?;
                return Err(error);
            }
            #[cfg(test)]
            run_after_active_entry_remove_hook_for_test();
            if let Err(error) = check_optional_deadline(deadline) {
                sync_recovery_cleanup_directory(&self.active_file).map_err(|sync_error| {
                    storage_error("sync partial abandoned receipt cleanup", sync_error)
                })?;
                return Err(error);
            }
        }
        if cleanup_started {
            sync_recovery_cleanup_directory(&self.active_file)
                .map_err(|error| storage_error("sync abandoned receipt cleanup", error))?;
            check_optional_deadline(deadline)?;
        }
        self.verify_named_authority()?;
        check_optional_deadline(deadline)
    }

    fn inspect_generation_staging_before_initialization(
        receipts: &StateDirectory,
        receipts_file: &File,
        deadline: Option<Instant>,
    ) -> Result<Vec<RecoveryStagingEntry>, ReceiptLedgerError> {
        check_optional_deadline(deadline)?;
        verify_receipts_authority(receipts, receipts_file)?;
        let mut names = Vec::new();
        receipts
            .visit_immediate_names(|name| {
                recovery_checkpoint(deadline)?;
                names.push(name);
                Ok::<_, io::Error>(())
            })
            .map_err(|error| recovery_error("enumerate receipt root directory", error))?;
        let mut staging = Vec::new();
        for name in names {
            check_optional_deadline(deadline)?;
            let Some(name_text) = name.to_str() else {
                return Err(ReceiptLedgerError::Corrupt(
                    "receipt root entry name is not UTF-8",
                ));
            };
            if matches!(
                name_text,
                ACTIVE_DIRECTORY_NAME | GENERATION_FILE_NAME | LEDGER_LOCK_FILE_NAME
            ) {
                continue;
            }
            if !parse_generation_temporary_name(name_text)?
                && !parse_cleanup_quarantine_name(name_text)?
            {
                return Err(ReceiptLedgerError::Corrupt(
                    "receipt root entry has an unsupported name",
                ));
            }
            let file = open_state_regular_child(receipts_file, &name)
                .map_err(|error| storage_error("open abandoned generation staging", error))?;
            verify_state_owner_only(&file).map_err(|error| {
                storage_error("verify abandoned generation staging ownership", error)
            })?;
            let identity = state_file_identity(&file)
                .map_err(|error| storage_error("identify abandoned generation staging", error))?;
            drop(file);
            staging.push((name, identity));
            check_optional_deadline(deadline)?;
        }
        verify_receipts_authority(receipts, receipts_file)?;
        check_optional_deadline(deadline)?;
        Ok(staging)
    }

    fn remove_generation_staging(
        &self,
        staging: Vec<RecoveryStagingEntry>,
        deadline: Option<Instant>,
    ) -> Result<(), ReceiptLedgerError> {
        check_optional_deadline(deadline)?;
        let mut cleanup_started = false;
        for (name, identity) in staging {
            if let Err(error) = check_optional_deadline(deadline) {
                if cleanup_started {
                    sync_recovery_cleanup_directory(&self.receipts_file).map_err(|sync_error| {
                        storage_error("sync partial generation staging cleanup", sync_error)
                    })?;
                }
                return Err(error);
            }
            cleanup_started = true;
            let removal =
                self.remove_verified_recovery_staging(&self.receipts_file, &name, identity);
            if let Err(error) = removal {
                sync_recovery_cleanup_directory(&self.receipts_file).map_err(|sync_error| {
                    storage_error("sync failed generation staging cleanup", sync_error)
                })?;
                return Err(error);
            }
            if let Err(error) = check_optional_deadline(deadline) {
                sync_recovery_cleanup_directory(&self.receipts_file).map_err(|sync_error| {
                    storage_error("sync partial generation staging cleanup", sync_error)
                })?;
                return Err(error);
            }
        }
        if cleanup_started {
            sync_recovery_cleanup_directory(&self.receipts_file)
                .map_err(|error| storage_error("sync generation staging cleanup", error))?;
            check_optional_deadline(deadline)?;
        }
        self.verify_named_authority()?;
        check_optional_deadline(deadline)
    }

    fn read_active_record(
        &self,
        receipt_key_digest: &ReceiptKeyDigest,
    ) -> Result<Option<CatalogEntry>, ReceiptLedgerError> {
        read_active_record_from(&self.active_file, receipt_key_digest)
    }

    fn open_retained_receipt_batch(
        &self,
        backing: &ReceiptBatchBacking,
    ) -> Result<File, ReceiptLedgerError> {
        let file = open_state_regular_child(&self.active_file, OsStr::new(&backing.name))
            .map_err(|error| storage_error("open retained receipt batch", error))?;
        verify_state_owner_only(&file)
            .map_err(|error| storage_error("verify retained receipt batch ownership", error))?;
        if state_file_identity(&file)
            .map_err(|error| storage_error("identify retained receipt batch", error))?
            != backing.identity
        {
            return Err(ReceiptLedgerError::Corrupt(
                "receipt batch identity changed after publication",
            ));
        }
        Ok(file)
    }

    fn verify_receipt_batch_backing(
        &self,
        backing: &ReceiptBatchBacking,
    ) -> Result<(), ReceiptLedgerError> {
        let mut file = self.open_retained_receipt_batch(backing)?;
        if receipt_batch_fingerprint(&mut file)? != (backing.encoded_len, backing.encoded_digest) {
            return Err(ReceiptLedgerError::Corrupt(
                "receipt batch bytes changed after publication",
            ));
        }
        Ok(())
    }

    fn read_verified_receipt_batch(
        &self,
        backing: &ReceiptBatchBacking,
    ) -> Result<DecodedReceiptBatchV1, ReceiptLedgerError> {
        let mut file = self.open_retained_receipt_batch(backing)?;
        let mut encoded = Vec::new();
        Read::by_ref(&mut file)
            .take(MAX_RECEIPT_BATCH_BYTES + 1)
            .read_to_end(&mut encoded)
            .map_err(|error| storage_error("read retained receipt batch", error))?;
        if !backing.verifies_encoded(&encoded) {
            return Err(ReceiptLedgerError::Corrupt(
                "receipt batch bytes changed after publication",
            ));
        }
        // Integrity and strict decoding use the same frame from one retained handle.
        decode_receipt_batch(&encoded)
    }

    fn remove_verified_recovery_staging(
        &self,
        directory: &File,
        name: &OsStr,
        expected_identity: FileIdentity,
    ) -> Result<(), ReceiptLedgerError> {
        self.verify_named_authority()?;
        let retained = open_state_regular_child(directory, name)
            .map_err(|error| storage_error("reopen validated receipt recovery entry", error))?;
        verify_state_owner_only(&retained)
            .map_err(|error| storage_error("verify receipt recovery entry ownership", error))?;
        if state_file_identity(&retained)
            .map_err(|error| storage_error("identify receipt recovery entry", error))?
            != expected_identity
        {
            return Err(ReceiptLedgerError::Corrupt(
                "receipt recovery entry changed identity before cleanup",
            ));
        }
        self.verify_named_authority()?;
        remove_state_regular_child(directory, name, expected_identity, &retained)
            .map_err(|error| storage_error("remove validated receipt recovery entry", error))
    }

    // Preserve the old logical rows in a durable batch before publishing their
    // terminal successors. Recovery can normalize equal copies after any crash;
    // it never needs to accept an unproven standalone predecessor.
    fn checkpoint_standalone_reservations(
        &self,
        catalog: &mut ReceiptCatalog,
        replacements: &[(CatalogEntry, CatalogEntry)],
        deadline: OperationDeadline,
    ) -> Result<(), ReceiptLedgerError> {
        let mut rows = Vec::new();
        let mut copies = Vec::new();
        for (expected, _) in replacements {
            let digest = &expected.record.key_digest;
            if catalog.batch_backing.contains_key(digest) {
                continue;
            }
            let name = format!("{}.json", digest.as_str());
            let mut retained = open_state_regular_child(&self.active_file, OsStr::new(&name))
                .map_err(|error| storage_error("open standalone reservation checkpoint", error))?;
            verify_state_owner_only(&retained)
                .map_err(|error| storage_error("verify standalone reservation ownership", error))?;
            let identity = state_file_identity(&retained)
                .map_err(|error| storage_error("identify standalone reservation", error))?;
            let actual = read_active_record_from_retained(&mut retained, digest)?;
            if actual != *expected {
                return latch_catalog_error(
                    catalog,
                    ReceiptLedgerError::Corrupt("standalone reservation changed before checkpoint"),
                );
            }
            let encoded = read_active_record_bytes_from_retained(&mut retained)?;
            copies.push(StandaloneReceiptCopy {
                digest: digest.clone(),
                identity,
                encoded_digest: Sha256::digest(&encoded).into(),
            });
            rows.push(ReceiptBatchRow {
                record: actual.record,
                encoded,
            });
        }
        if rows.is_empty() {
            return Ok(());
        }
        let generation = self.generation_under_writer_lock()?;
        self.publish_record_batch(catalog, &rows, generation, deadline, |_| {})?;
        if self
            .remove_standalone_copies(catalog, &copies, deadline.as_instant())
            .is_err()
        {
            catalog.unavailable = true;
            return Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: rows[0].record.key_digest.clone(),
            });
        }
        Ok(())
    }

    fn remove_standalone_copies(
        &self,
        catalog: &ReceiptCatalog,
        copies: &[StandaloneReceiptCopy],
        deadline: Option<Instant>,
    ) -> Result<(), ReceiptLedgerError> {
        if copies.is_empty() {
            return Ok(());
        }
        let removal = (|| {
            for copy in copies {
                check_optional_deadline(deadline)?;
                self.verify_named_authority()?;
                let backing =
                    catalog
                        .batch_backing
                        .get(&copy.digest)
                        .ok_or(ReceiptLedgerError::Corrupt(
                            "standalone copy has no selected batch",
                        ))?;
                let batch = self.read_verified_receipt_batch(backing)?;
                let row = batch
                    .rows
                    .iter()
                    .find(|row| row.record.key_digest == copy.digest)
                    .ok_or(ReceiptLedgerError::Corrupt(
                        "standalone copy is absent from selected batch",
                    ))?;
                let name = format!("{}.json", copy.digest.as_str());
                let mut retained =
                    open_state_regular_child(&self.active_file, OsStr::new(&name))
                        .map_err(|error| storage_error("reopen standalone receipt copy", error))?;
                verify_state_owner_only(&retained).map_err(|error| {
                    storage_error("verify standalone receipt copy ownership", error)
                })?;
                let identity = state_file_identity(&retained)
                    .map_err(|error| storage_error("identify standalone receipt copy", error))?;
                let encoded = read_active_record_bytes_from_retained(&mut retained)?;
                if identity != copy.identity
                    || <[u8; 32]>::from(Sha256::digest(&encoded)) != copy.encoded_digest
                    || encoded != row.encoded
                {
                    return Err(ReceiptLedgerError::Corrupt(
                        "standalone receipt copy changed before cleanup",
                    ));
                }
                check_optional_deadline(deadline)?;
                self.verify_named_authority()?;
                remove_state_regular_child(
                    &self.active_file,
                    OsStr::new(&name),
                    identity,
                    &retained,
                )
                .map_err(|error| storage_error("remove exact standalone receipt copy", error))?;
            }
            Ok(())
        })();
        // A partial cleanup must be durable even when the next verification fails.
        sync_receipt_row_directory(&self.active_file)
            .map_err(|error| storage_error("sync standalone receipt copy cleanup", error))?;
        removal?;
        self.verify_named_authority()?;
        check_optional_deadline(deadline)
    }

    fn materialize_batch_backed_record(
        &self,
        catalog: &mut ReceiptCatalog,
        receipt_key_digest: &ReceiptKeyDigest,
        deadline: OperationDeadline,
    ) -> Result<(), ReceiptLedgerError> {
        let Some(backing) = catalog.batch_backing.get(receipt_key_digest).cloned() else {
            return Ok(());
        };
        let entry =
            catalog
                .records
                .get(receipt_key_digest)
                .cloned()
                .ok_or(ReceiptLedgerError::Corrupt(
                    "batch backing has no catalogued receipt row",
                ))?;
        let batch = self.read_verified_receipt_batch(&backing)?;
        let row = batch
            .rows
            .into_iter()
            .find(|row| row.record.key_digest == *receipt_key_digest)
            .ok_or(ReceiptLedgerError::Corrupt(
                "batch backing does not contain its catalogued receipt row",
            ))?;
        if !row.record.same_record(&entry.record) || row.encoded.len() as u64 != entry.encoded_bytes
        {
            return Err(ReceiptLedgerError::Corrupt(
                "batch-backed receipt row changed record or encoded size",
            ));
        }
        self.publish_new_record(&entry.record, &row.encoded, deadline, || {})?;
        match self.read_active_record_bytes(receipt_key_digest) {
            Ok(Some(committed)) if committed == row.encoded => {}
            Ok(Some(_)) | Ok(None) | Err(_) => {
                catalog.unavailable = true;
                return Err(ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: receipt_key_digest.clone(),
                });
            }
        }
        catalog.batch_backing.remove(receipt_key_digest);
        Ok(())
    }

    fn read_active_record_bytes(
        &self,
        receipt_key_digest: &ReceiptKeyDigest,
    ) -> Result<Option<Vec<u8>>, ReceiptLedgerError> {
        read_active_record_bytes_from(&self.active_file, receipt_key_digest)
    }

    fn remove_expired_deletion_witness(
        &self,
        receipt_key_digest: &ReceiptKeyDigest,
        expected_bytes: &[u8],
        deadline: OperationDeadline,
    ) -> Result<(), ReceiptLedgerError> {
        let uncertain = || ReceiptLedgerError::CommitUncertain {
            receipt_key_digest: receipt_key_digest.clone(),
        };
        if check_deadline(deadline).is_err() || self.verify_named_authority().is_err() {
            return Err(uncertain());
        }
        let name = format!("{}.json", receipt_key_digest.as_str());
        let name = OsStr::new(&name);
        let mut witness =
            open_state_regular_child(&self.active_file, name).map_err(|_| uncertain())?;
        verify_state_owner_only(&witness).map_err(|_| uncertain())?;
        let identity = state_file_identity(&witness).map_err(|_| uncertain())?;
        let actual_bytes =
            read_active_record_bytes_from_retained(&mut witness).map_err(|_| uncertain())?;
        if actual_bytes != expected_bytes {
            return Err(uncertain());
        }
        if check_deadline(deadline).is_err() || self.verify_named_authority().is_err() {
            return Err(uncertain());
        }
        remove_state_regular_child(&self.active_file, name, identity, &witness)
            .map_err(|_| uncertain())?;
        drop(witness);
        #[cfg(test)]
        run_after_active_entry_remove_hook_for_test();
        if sync_receipt_row_directory(&self.active_file).is_err()
            || check_deadline(deadline).is_err()
            || self.verify_named_authority().is_err()
        {
            return Err(uncertain());
        }
        Ok(())
    }

    fn publish_record_batch(
        &self,
        catalog: &mut ReceiptCatalog,
        rows: &[ReceiptBatchRow],
        final_generation: u64,
        deadline: OperationDeadline,
        commit: impl FnOnce(&mut ReceiptCatalog),
    ) -> Result<(), ReceiptLedgerError> {
        if rows.is_empty() || rows.len() > MAX_RECEIPT_BATCH_ENVELOPE_ROWS {
            return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported);
        }
        let mut superseded_backings = Vec::new();
        for row in rows {
            if let Some(backing) = catalog.batch_backing.get(&row.record.key_digest) {
                if !superseded_backings.contains(backing) {
                    superseded_backings.push(backing.clone());
                }
            }
        }
        check_deadline(deadline)?;
        self.verify_named_authority()?;
        for row in rows {
            catalog_entry_from_batch_record(row.record.clone(), &row.encoded)?;
        }
        observation::mark(
            "receipt.batch.encode",
            "enter",
            deadline.remaining_at(Instant::now()),
        );
        let encoded = encode_receipt_batch_envelope(rows)?;
        observation::mark(
            "receipt.batch.encode",
            "complete",
            deadline.remaining_at(Instant::now()),
        );
        let batch_id = Uuid::new_v4();
        let temporary_name = format!(".receipt.{batch_id}.tmp");
        let final_name = format!("receipt-batch.{batch_id}.json");
        let mut file = create_state_file_child(&self.active_file, OsStr::new(&temporary_name))
            .map_err(|error| storage_error("create receipt batch staging file", error))?;
        let identity =
            state_file_identity(&file).map_err(|_| ReceiptLedgerError::StoreUnavailable)?;
        observation::mark(
            "receipt.batch.stage_write_sync",
            "enter",
            deadline.remaining_at(Instant::now()),
        );
        if let Err(error) = file.write_all(&encoded).and_then(|()| file.sync_all()) {
            observation::io_failure("receipt.batch.stage_write_sync", &error);
            let _ = cleanup_staged_file(
                &self.active_file,
                OsStr::new(&temporary_name),
                identity,
                &file,
            );
            return Err(storage_error("persist receipt batch staging file", error));
        }
        observation::mark(
            "receipt.batch.stage_write_sync",
            "complete",
            deadline.remaining_at(Instant::now()),
        );
        if check_deadline(deadline).is_err() {
            let _ = cleanup_staged_file(
                &self.active_file,
                OsStr::new(&temporary_name),
                identity,
                &file,
            );
            return Err(ReceiptLedgerError::DeadlineExceeded);
        }
        observation::mark(
            "receipt.batch.rename",
            "enter",
            deadline.remaining_at(Instant::now()),
        );
        if let Err(error) = rename_state_regular_child_no_replace(
            &self.active_file,
            OsStr::new(&temporary_name),
            identity,
            &file,
            &self.active_file,
            OsStr::new(&final_name),
        ) {
            observation::io_failure("receipt.batch.rename", &error);
            let _ = cleanup_staged_file(
                &self.active_file,
                OsStr::new(&temporary_name),
                identity,
                &file,
            );
            return Err(storage_error("publish receipt batch", error));
        }
        observation::mark(
            "receipt.batch.rename",
            "complete",
            deadline.remaining_at(Instant::now()),
        );
        let first_digest = rows[0].record.key_digest.clone();
        observation::mark(
            "receipt.batch.parent_sync",
            "enter",
            deadline.remaining_at(Instant::now()),
        );
        if sync_receipt_row_directory(&self.active_file)
            .inspect_err(|error| observation::io_failure("receipt.batch.parent_sync", error))
            .is_err()
            || check_deadline(deadline).is_err()
        {
            catalog.unavailable = true;
            return Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: first_digest,
            });
        }
        observation::mark(
            "receipt.batch.parent_sync",
            "complete",
            deadline.remaining_at(Instant::now()),
        );
        let backing = ReceiptBatchBacking::from_encoded(final_name, identity, &encoded);
        commit(catalog);
        for row in rows {
            catalog
                .batch_backing
                .insert(row.record.key_digest.clone(), backing.clone());
        }
        if rows.iter().all(|row| {
            matches!(
                &row.record.lifecycle,
                StoredActiveLifecycleV1::AcknowledgedTombstone { .. }
            )
        }) {
            catalog.tombstone_compaction_backing =
                (rows.len() < MAX_RECEIPT_BATCH_ENVELOPE_ROWS).then_some(backing.clone());
        }
        self.generation_highwater
            .fetch_max(final_generation, Ordering::AcqRel);
        observation::mark(
            "receipt.batch.readback",
            "enter",
            deadline.remaining_at(Instant::now()),
        );
        if self
            .verify_receipt_batch_backing(&backing)
            .inspect_err(|_| {
                observation::failure(
                    "receipt.batch.readback",
                    "ReceiptBackingVerificationFailed",
                    deadline.remaining_at(Instant::now()),
                )
            })
            .is_err()
        {
            catalog.unavailable = true;
            return Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: first_digest,
            });
        }
        observation::mark(
            "receipt.batch.readback",
            "complete",
            deadline.remaining_at(Instant::now()),
        );
        if check_deadline(deadline).is_err() || self.verify_named_authority().is_err() {
            catalog.unavailable = true;
            return Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: first_digest,
            });
        }
        let obsolete_backings = superseded_backings
            .into_iter()
            .filter(|superseded| {
                !catalog
                    .batch_backing
                    .values()
                    .any(|current| current == superseded)
            })
            .collect::<Vec<_>>();
        if self
            .retire_receipt_batch_backings(&obsolete_backings, deadline)
            .is_err()
        {
            catalog.unavailable = true;
            return Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: first_digest,
            });
        }
        Ok(())
    }

    fn retire_receipt_batch_backings(
        &self,
        backings: &[ReceiptBatchBacking],
        deadline: OperationDeadline,
    ) -> Result<(), ReceiptLedgerError> {
        if backings.is_empty() {
            return Ok(());
        }
        for backing in backings {
            check_deadline(deadline)?;
            if parse_receipt_batch_name(&backing.name)?.is_none() {
                return Err(ReceiptLedgerError::Corrupt(
                    "receipt batch backing has a non-batch retained name",
                ));
            }
            let name = OsStr::new(&backing.name);
            let mut retained = open_state_regular_child(&self.active_file, name)
                .map_err(|error| storage_error("open superseded receipt batch", error))?;
            verify_state_owner_only(&retained).map_err(|error| {
                storage_error("verify superseded receipt batch ownership", error)
            })?;
            let identity = state_file_identity(&retained)
                .map_err(|error| storage_error("identify superseded receipt batch", error))?;
            if identity != backing.identity {
                return Err(ReceiptLedgerError::Corrupt(
                    "superseded receipt batch identity changed before retirement",
                ));
            }
            if receipt_batch_fingerprint(&mut retained)?
                != (backing.encoded_len, backing.encoded_digest)
            {
                return Err(ReceiptLedgerError::Corrupt(
                    "superseded receipt batch bytes changed before retirement",
                ));
            }
            remove_state_regular_child(&self.active_file, name, backing.identity, &retained)
                .map_err(|error| storage_error("remove superseded receipt batch", error))?;
        }
        sync_receipt_row_directory(&self.active_file)
            .map_err(|error| storage_error("sync retired receipt batches", error))?;
        check_deadline(deadline)?;
        self.verify_named_authority()
    }

    fn publish_new_record(
        &self,
        record: &StoredActiveReceiptV1,
        encoded: &[u8],
        deadline: OperationDeadline,
        on_visible: impl FnOnce(),
    ) -> Result<(), ReceiptLedgerError> {
        check_deadline(deadline)?;
        self.verify_named_authority()?;
        let temporary_name = format!(".receipt.{}.tmp", Uuid::new_v4());
        let temporary_name = OsStr::new(&temporary_name);
        let mut file = create_state_file_child(&self.active_file, temporary_name)
            .map_err(|error| storage_error("create owner-only receipt staging file", error))?;
        let temporary_identity = state_file_identity(&file).map_err(|_| {
            // The file already exists but cannot be bound to an identity for
            // safe cleanup. Reopen owns the only admissible recovery path.
            ReceiptLedgerError::StoreUnavailable
        })?;
        if let Err(error) = file.write_all(encoded).and_then(|()| file.sync_all()) {
            if cleanup_staged_file(&self.active_file, temporary_name, temporary_identity, &file)
                .is_err()
            {
                return Err(ReceiptLedgerError::StoreUnavailable);
            }
            return Err(storage_error("persist receipt staging file", error));
        }
        if check_deadline(deadline).is_err() {
            if cleanup_staged_file(&self.active_file, temporary_name, temporary_identity, &file)
                .is_err()
            {
                return Err(ReceiptLedgerError::StoreUnavailable);
            }
            return Err(ReceiptLedgerError::DeadlineExceeded);
        }
        let target_name = format!("{}.json", record.key_digest.as_str());
        if let Err(error) = rename_state_regular_child_no_replace(
            &self.active_file,
            temporary_name,
            temporary_identity,
            &file,
            &self.active_file,
            OsStr::new(&target_name),
        ) {
            if cleanup_staged_file(&self.active_file, temporary_name, temporary_identity, &file)
                .is_err()
            {
                return Err(ReceiptLedgerError::StoreUnavailable);
            }
            return Err(storage_error("atomically publish receipt row", error));
        }
        on_visible();
        #[cfg(test)]
        run_after_receipt_row_rename_hook_for_test();
        if sync_receipt_row_directory(&self.active_file).is_err() {
            return Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: record.key_digest.clone(),
            });
        }
        if check_deadline(deadline).is_err() {
            return Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: record.key_digest.clone(),
            });
        }
        Ok(())
    }

    fn publish_replacement_record(
        &self,
        record: &StoredActiveReceiptV1,
        encoded: &[u8],
        deadline: Option<Instant>,
        on_visible: impl FnOnce(),
    ) -> Result<(), ReceiptLedgerError> {
        check_optional_deadline(deadline)?;
        self.verify_named_authority()?;
        let temporary_name = format!(".receipt.{}.tmp", Uuid::new_v4());
        let temporary_name = OsStr::new(&temporary_name);
        let mut file = create_state_file_child(&self.active_file, temporary_name)
            .map_err(|error| storage_error("create owner-only receipt staging file", error))?;
        let temporary_identity =
            state_file_identity(&file).map_err(|_| ReceiptLedgerError::StoreUnavailable)?;
        if let Err(error) = file.write_all(encoded).and_then(|()| file.sync_all()) {
            if cleanup_staged_file(&self.active_file, temporary_name, temporary_identity, &file)
                .is_err()
            {
                return Err(ReceiptLedgerError::StoreUnavailable);
            }
            return Err(storage_error(
                "persist receipt replacement staging file",
                error,
            ));
        }
        if check_optional_deadline(deadline).is_err() {
            if cleanup_staged_file(&self.active_file, temporary_name, temporary_identity, &file)
                .is_err()
            {
                return Err(ReceiptLedgerError::StoreUnavailable);
            }
            return Err(ReceiptLedgerError::DeadlineExceeded);
        }
        let target_name = format!("{}.json", record.key_digest.as_str());
        if let Err(error) = replace_state_regular_child(
            &self.active_file,
            temporary_name,
            temporary_identity,
            &file,
            OsStr::new(&target_name),
        ) {
            if cleanup_staged_file(&self.active_file, temporary_name, temporary_identity, &file)
                .is_err()
            {
                return Err(ReceiptLedgerError::StoreUnavailable);
            }
            return Err(storage_error("atomically replace receipt row", error));
        }
        on_visible();
        #[cfg(test)]
        run_after_receipt_row_rename_hook_for_test();
        if sync_receipt_row_directory(&self.active_file).is_err()
            || check_optional_deadline(deadline).is_err()
        {
            return Err(ReceiptLedgerError::CommitUncertain {
                receipt_key_digest: record.key_digest.clone(),
            });
        }
        Ok(())
    }

    fn publish_generation(
        &self,
        next_generation: u64,
        receipt_key_digest: Option<&ReceiptKeyDigest>,
        deadline: Option<Instant>,
    ) -> Result<(), ReceiptLedgerError> {
        if deadline.is_some_and(|deadline| check_deadline(deadline).is_err()) {
            return Err(generation_deadline_error(receipt_key_digest));
        }
        self.verify_named_authority()
            .map_err(|error| after_row_error(receipt_key_digest, error))?;
        let temporary_name = format!(".generation.{}.tmp", Uuid::new_v4());
        let temporary_name = OsStr::new(&temporary_name);
        let mut file =
            create_state_file_child(&self.receipts_file, temporary_name).map_err(|error| {
                after_row_error(
                    receipt_key_digest,
                    storage_error("create receipt generation staging file", error),
                )
            })?;
        let temporary_identity = state_file_identity(&file).map_err(|_| {
            after_row_error(receipt_key_digest, ReceiptLedgerError::StoreUnavailable)
        })?;
        let encoded = format!("{next_generation}\n");
        if let Err(error) = file
            .write_all(encoded.as_bytes())
            .and_then(|()| file.sync_all())
        {
            if cleanup_staged_file(
                &self.receipts_file,
                temporary_name,
                temporary_identity,
                &file,
            )
            .is_err()
            {
                return Err(after_row_error(
                    receipt_key_digest,
                    ReceiptLedgerError::StoreUnavailable,
                ));
            }
            return Err(after_row_error(
                receipt_key_digest,
                storage_error("persist receipt generation staging file", error),
            ));
        }
        if deadline.is_some_and(|deadline| check_deadline(deadline).is_err()) {
            if cleanup_staged_file(
                &self.receipts_file,
                temporary_name,
                temporary_identity,
                &file,
            )
            .is_err()
            {
                return Err(after_row_error(
                    receipt_key_digest,
                    ReceiptLedgerError::StoreUnavailable,
                ));
            }
            return Err(generation_deadline_error(receipt_key_digest));
        }
        if let Err(error) = replace_state_regular_child(
            &self.receipts_file,
            temporary_name,
            temporary_identity,
            &file,
            OsStr::new(GENERATION_FILE_NAME),
        ) {
            if cleanup_staged_file(
                &self.receipts_file,
                temporary_name,
                temporary_identity,
                &file,
            )
            .is_err()
            {
                return Err(after_row_error(
                    receipt_key_digest,
                    ReceiptLedgerError::StoreUnavailable,
                ));
            }
            return Err(after_row_error(
                receipt_key_digest,
                storage_error("replace receipt generation record", error),
            ));
        }
        #[cfg(test)]
        run_after_generation_replace_hook_for_test();
        if sync_state_directory(&self.receipts_file).is_err() {
            return Err(commit_or_storage_error(
                receipt_key_digest,
                "receipt generation commit could not be confirmed",
            ));
        }
        let capability = self
            .receipts
            .retain_regular_child(OsStr::new(GENERATION_FILE_NAME))
            .map_err(|error| {
                after_row_error(
                    receipt_key_digest,
                    storage_error("retain replaced generation record", error),
                )
            })?;
        if capability.identity() != temporary_identity
            || state_file_identity(&file).map_err(|error| {
                after_row_error(
                    receipt_key_digest,
                    storage_error("identify replaced generation record", error),
                )
            })? != temporary_identity
        {
            return Err(commit_or_storage_error(
                receipt_key_digest,
                "receipt generation identity changed after replacement",
            ));
        }
        *self.generation.lock().map_err(|_| {
            after_row_error(
                receipt_key_digest,
                ReceiptLedgerError::Corrupt("generation writer lock was poisoned"),
            )
        })? = GenerationState { capability, file };
        self.verify_named_authority().map_err(|error| {
            if let Some(digest) = receipt_key_digest {
                ReceiptLedgerError::CommitUncertain {
                    receipt_key_digest: digest.clone(),
                }
            } else {
                error
            }
        })?;
        if deadline.is_some_and(|deadline| check_deadline(deadline).is_err()) {
            return Err(generation_deadline_error(receipt_key_digest));
        }
        self.generation_highwater
            .fetch_max(next_generation, Ordering::AcqRel);
        Ok(())
    }

    pub fn inspect_exact(
        &self,
        receipt_key_digest: &ReceiptKeyDigest,
    ) -> Result<MissingReceiptObservation, ReceiptLedgerError> {
        self.inspect_exact_after_row_lookup(receipt_key_digest, || {})
    }

    fn inspect_exact_after_row_lookup(
        &self,
        receipt_key_digest: &ReceiptKeyDigest,
        after_row_lookup: impl FnOnce(),
    ) -> Result<MissingReceiptObservation, ReceiptLedgerError> {
        let mut catalog = self
            .writer
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("receipt catalog lock was poisoned"))?;
        if catalog.unavailable {
            return Err(ReceiptLedgerError::StoreUnavailable);
        }
        let catalogued = catalog.records.contains_key(receipt_key_digest);
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        let generation_before =
            latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        let record_name = format!("{}.json", receipt_key_digest.as_str());
        let row_present =
            match open_state_regular_child(&self.active_file, OsStr::new(&record_name)) {
                Ok(record) => {
                    if let Err(error) = verify_state_owner_only(&record) {
                        return latch_catalog_error(
                            &mut catalog,
                            storage_error("verify receipt row ownership", error),
                        );
                    }
                    true
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => false,
                Err(error) => {
                    return latch_catalog_error(
                        &mut catalog,
                        storage_error("inspect exact receipt row", error),
                    )
                }
            };
        after_row_lookup();
        let generation_after =
            latch_catalog_result(&mut catalog, self.generation_under_writer_lock())?;
        if generation_after != generation_before {
            return latch_catalog_error(
                &mut catalog,
                ReceiptLedgerError::ConcurrentGenerationChange {
                    generation_before,
                    generation_after,
                },
            );
        }
        latch_catalog_result(&mut catalog, self.verify_named_authority())?;
        match (catalogued, row_present) {
            (true, false) => {
                return latch_catalog_error(
                    &mut catalog,
                    ReceiptLedgerError::Corrupt("catalogued receipt row is missing"),
                )
            }
            (false, true) => {
                return latch_catalog_error(
                    &mut catalog,
                    ReceiptLedgerError::Corrupt(
                        "receipt row is present outside the recovered catalog",
                    ),
                )
            }
            (true, true) => return Err(ReceiptLedgerError::ReceiptRowPresentUnsupported),
            (false, false) => {}
        }
        Ok(MissingReceiptObservation {
            receipt_key_digest: receipt_key_digest.clone(),
            generation_before,
            generation_after,
        })
    }

    fn verify_named_authority(&self) -> Result<(), ReceiptLedgerError> {
        self.receipts
            .validate_named_identity()
            .map_err(|error| storage_error("validate named receipts directory", error))?;
        self.active
            .validate_named_identity()
            .map_err(|error| storage_error("validate named receipt active directory", error))?;
        verify_state_owner_only(&self.receipts_file)
            .map_err(|error| storage_error("verify receipts directory ownership", error))?;
        verify_state_owner_only(&self.active_file)
            .map_err(|error| storage_error("verify receipt active directory ownership", error))?;
        let generation = self
            .generation
            .lock()
            .map_err(|_| ReceiptLedgerError::Corrupt("generation reader lock was poisoned"))?;
        generation
            .capability
            .validate_named_identity()
            .map_err(|error| storage_error("validate named generation record", error))?;
        verify_state_owner_only(&generation.file)
            .map_err(|error| storage_error("verify generation record ownership", error))
    }
}

fn verify_receipts_authority(
    receipts: &StateDirectory,
    receipts_file: &File,
) -> Result<(), ReceiptLedgerError> {
    receipts
        .validate_named_identity()
        .map_err(|error| storage_error("validate named receipts directory", error))?;
    verify_state_owner_only(receipts_file)
        .map_err(|error| storage_error("verify receipts directory ownership", error))
}

fn verify_recovery_authority(
    receipts: &StateDirectory,
    receipts_file: &File,
    active: &StateDirectory,
    active_file: &File,
) -> Result<(), ReceiptLedgerError> {
    verify_receipts_authority(receipts, receipts_file)?;
    active
        .validate_named_identity()
        .map_err(|error| storage_error("validate named receipt active directory", error))?;
    verify_state_owner_only(active_file)
        .map_err(|error| storage_error("verify receipt active directory ownership", error))
}

fn read_active_record_from(
    active_file: &File,
    receipt_key_digest: &ReceiptKeyDigest,
) -> Result<Option<CatalogEntry>, ReceiptLedgerError> {
    let record_name = format!("{}.json", receipt_key_digest.as_str());
    let mut file = match open_state_regular_child(active_file, OsStr::new(&record_name)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(storage_error("open active receipt row", error)),
    };
    verify_state_owner_only(&file)
        .map_err(|error| storage_error("verify active receipt row ownership", error))?;
    read_active_record_from_retained(&mut file, receipt_key_digest).map(Some)
}

fn read_active_record_from_retained(
    file: &mut File,
    receipt_key_digest: &ReceiptKeyDigest,
) -> Result<CatalogEntry, ReceiptLedgerError> {
    let bytes = read_active_record_bytes_from_retained(file)?;
    decode_active_receipt(&bytes, receipt_key_digest)
}

fn read_archived_member(
    active: &File,
    name: &str,
    key: &ReceiptKey,
) -> Result<(CatalogEntry, ArtifactSha256), ReceiptLedgerError> {
    let digest = receipt_key_digest(key);
    let batch = parse_receipt_batch_name(name)?.is_some();
    if !batch && name != format!("{digest}.json") {
        return Err(ReceiptLedgerError::Corrupt(
            "invalid archived receipt member name",
        ));
    }
    let mut file = open_state_regular_child(active, OsStr::new(name))
        .map_err(|error| storage_error("open archived receipt member", error))?;
    verify_state_owner_only(&file)
        .map_err(|error| storage_error("verify archived receipt member ownership", error))?;
    let (entry, bytes) = if batch {
        let mut encoded = Vec::new();
        Read::by_ref(&mut file)
            .take(MAX_RECEIPT_BATCH_BYTES + 1)
            .read_to_end(&mut encoded)
            .map_err(|error| storage_error("read archived receipt batch", error))?;
        let row = decode_receipt_batch(&encoded)?
            .rows
            .into_iter()
            .find(|row| row.record.key_digest == digest)
            .ok_or(ReceiptLedgerError::Corrupt(
                "selected archived batch row is missing",
            ))?;
        let entry = CatalogEntry {
            record: row.record,
            encoded_bytes: row.encoded.len() as u64,
        };
        (entry, encoded)
    } else {
        let encoded = read_active_record_bytes_from_retained(&mut file)?;
        let entry = decode_active_receipt(&encoded, &digest)?;
        (entry, encoded)
    };
    if &entry.record.key != key {
        return Err(ReceiptLedgerError::ReceiptDigestCollision);
    }
    Ok((
        entry,
        ArtifactSha256::from_sha256(Sha256::digest(&bytes).into()),
    ))
}

fn decode_active_receipt(
    bytes: &[u8],
    receipt_key_digest: &ReceiptKeyDigest,
) -> Result<CatalogEntry, ReceiptLedgerError> {
    let record: StoredActiveReceiptV1 = match serde_json::from_slice(bytes) {
        Ok(record) => record,
        Err(_) => {
            let tombstone: StoredAcknowledgedTombstoneV1 =
                serde_json::from_slice(bytes).map_err(|_| {
                    ReceiptLedgerError::Corrupt("receipt row is not a strict supported JSON record")
                })?;
            let record_version = tombstone
                .record_version
                .unwrap_or(ReceiptVersion::new(3).expect("tombstone marker version is nonzero"));
            StoredActiveReceiptV1 {
                schema_version: RECEIPT_RECORD_SCHEMA_VERSION,
                mutation_sequence: 0,
                record_version,
                key_digest: crate::receipt_ledger::receipt_key_digest(&tombstone.key),
                key: tombstone.key,
                lifecycle: StoredActiveLifecycleV1::AcknowledgedTombstone {
                    terminal_digest: tombstone.terminal_digest,
                    acknowledged_at_epoch_ms: tombstone.ack_epoch_ms,
                },
            }
        }
    };
    validate_active_record(&record, bytes, receipt_key_digest)?;
    if matches!(
        &record.lifecycle,
        StoredActiveLifecycleV1::CancelReserved { .. }
            | StoredActiveLifecycleV1::ExpiredDeletion { .. }
            | StoredActiveLifecycleV1::ExpiredTombstoneDeletion { .. }
            | StoredActiveLifecycleV1::ExpiredDirectDeletion { .. }
            | StoredActiveLifecycleV1::CompletedTaskHandoffDeletion { .. }
            | StoredActiveLifecycleV1::ReservedUnbound { .. }
            | StoredActiveLifecycleV1::ReservedActorBound { .. }
            | StoredActiveLifecycleV1::ReservedBegun { .. }
            | StoredActiveLifecycleV1::TaskPromisedUnbound { .. }
            | StoredActiveLifecycleV1::TaskPromisedActorBound { .. }
            | StoredActiveLifecycleV1::TaskHandoffActorBound { .. }
            | StoredActiveLifecycleV1::TaskReceiptOwnedActorBound { .. }
            | StoredActiveLifecycleV1::TaskTerminalReceiptBacked { .. }
            | StoredActiveLifecycleV1::AcknowledgementCommit { .. }
            | StoredActiveLifecycleV1::AcknowledgedTombstone { .. }
    ) {
        validate_persisted_reserved_record_bytes(&record, bytes)?;
    }
    Ok(CatalogEntry {
        record,
        encoded_bytes: u64::try_from(bytes.len()).map_err(|_| {
            ReceiptLedgerError::Corrupt("persisted receipt row byte count exceeds u64")
        })?,
    })
}

fn catalog_entry_from_batch_record(
    record: StoredActiveReceiptV1,
    bytes: &[u8],
) -> Result<CatalogEntry, ReceiptLedgerError> {
    let digest = record.key_digest.clone();
    validate_active_record(&record, bytes, &digest)?;
    if !matches!(
        &record.lifecycle,
        StoredActiveLifecycleV1::DirectTerminalUnacked { .. }
    ) {
        validate_persisted_reserved_record_bytes(&record, bytes)?;
    }
    Ok(CatalogEntry {
        record,
        encoded_bytes: u64::try_from(bytes.len()).map_err(|_| {
            ReceiptLedgerError::Corrupt("persisted receipt batch row byte count exceeds u64")
        })?,
    })
}

fn encode_receipt_batch_envelope(rows: &[ReceiptBatchRow]) -> Result<Vec<u8>, ReceiptLedgerError> {
    if rows.is_empty() || rows.len() > MAX_RECEIPT_BATCH_ENVELOPE_ROWS {
        return Err(ReceiptLedgerError::Corrupt(
            "receipt batch has an unsupported row count",
        ));
    }
    let mut encoded = Vec::new();
    encoded.extend_from_slice(b"{\"schemaVersion\":1,\"rows\":[");
    for (index, row) in rows.iter().enumerate() {
        if index != 0 {
            encoded.push(b',');
        }
        encoded.extend_from_slice(b"{\"mutationSequence\":");
        encoded.extend_from_slice(row.record.mutation_sequence.to_string().as_bytes());
        encoded.extend_from_slice(b",\"recordVersion\":");
        encoded.extend_from_slice(row.record.record_version.get().to_string().as_bytes());
        encoded.extend_from_slice(b",\"persistedHex\":\"");
        append_lower_hex(&mut encoded, &row.encoded);
        encoded.extend_from_slice(b"\"}");
        if encoded.len() as u64 > MAX_RECEIPT_BATCH_BYTES {
            return Err(ReceiptLedgerError::RecordTooLarge);
        }
    }
    encoded.extend_from_slice(b"]}");
    if encoded.len() as u64 > MAX_RECEIPT_BATCH_BYTES {
        return Err(ReceiptLedgerError::RecordTooLarge);
    }
    Ok(encoded)
}

fn append_lower_hex(target: &mut Vec<u8>, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    target.reserve(bytes.len().saturating_mul(2));
    for byte in bytes {
        target.push(HEX[(byte >> 4) as usize]);
        target.push(HEX[(byte & 0x0f) as usize]);
    }
}

fn decode_lower_hex(encoded: &str) -> Result<Vec<u8>, ReceiptLedgerError> {
    if !encoded.len().is_multiple_of(2) {
        return Err(ReceiptLedgerError::Corrupt(
            "receipt batch row is not canonical lowercase hex",
        ));
    }
    let mut decoded = Vec::with_capacity(encoded.len() / 2);
    for pair in encoded.as_bytes().as_chunks::<2>().0 {
        let high = lower_hex_nibble(pair[0]).ok_or(ReceiptLedgerError::Corrupt(
            "receipt batch row is not canonical lowercase hex",
        ))?;
        let low = lower_hex_nibble(pair[1]).ok_or(ReceiptLedgerError::Corrupt(
            "receipt batch row is not canonical lowercase hex",
        ))?;
        decoded.push((high << 4) | low);
    }
    Ok(decoded)
}

const fn lower_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

fn read_active_record_bytes_from(
    active_file: &File,
    receipt_key_digest: &ReceiptKeyDigest,
) -> Result<Option<Vec<u8>>, ReceiptLedgerError> {
    let record_name = format!("{}.json", receipt_key_digest.as_str());
    let mut file = match open_state_regular_child(active_file, OsStr::new(&record_name)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(storage_error("open active receipt row", error)),
    };
    verify_state_owner_only(&file)
        .map_err(|error| storage_error("verify active receipt row ownership", error))?;
    read_active_record_bytes_from_retained(&mut file).map(Some)
}

fn read_active_record_bytes_from_retained(file: &mut File) -> Result<Vec<u8>, ReceiptLedgerError> {
    file.seek(SeekFrom::Start(0))
        .map_err(|error| storage_error("rewind active receipt row", error))?;
    let mut bytes = Vec::new();
    Read::by_ref(file)
        .take(MAX_RECEIPT_ENTITLEMENT_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| storage_error("read active receipt row", error))?;
    if u64::try_from(bytes.len()).map_or(true, |length| length > MAX_RECEIPT_ENTITLEMENT_BYTES) {
        return Err(ReceiptLedgerError::Corrupt(
            "persisted receipt row exceeds its byte limit",
        ));
    }
    Ok(bytes)
}

fn open_or_create_owner_only_directory(path: &Path) -> Result<File, ReceiptLedgerError> {
    if !path.is_absolute() {
        return Err(ReceiptLedgerError::Storage {
            operation: "open receipts directory",
            message: "receipt ledger path must be absolute".to_string(),
        });
    }
    let parent_path = path.parent().ok_or_else(|| ReceiptLedgerError::Storage {
        operation: "open receipts directory",
        message: "receipt ledger path has no parent".to_string(),
    })?;
    let name = path
        .file_name()
        .ok_or_else(|| ReceiptLedgerError::Storage {
            operation: "open receipts directory",
            message: "receipt ledger path has no final component".to_string(),
        })?;
    if !matches!(path.components().next_back(), Some(Component::Normal(_))) {
        return Err(ReceiptLedgerError::Storage {
            operation: "open receipts directory",
            message: "receipt ledger path must end in one normal component".to_string(),
        });
    }
    let parent = open_state_directory_nofollow(parent_path)
        .map_err(|error| storage_error("open receipt ledger parent", error))?;
    let directory = match open_state_directory_child(&parent, name) {
        Ok(directory) => directory,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match create_state_directory_child(&parent, name) {
                Ok(directory) => {
                    sync_state_directory(&parent).map_err(|error| {
                        storage_error("sync receipt ledger directory creation", error)
                    })?;
                    directory
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    open_state_directory_child(&parent, name)
                        .map_err(|error| storage_error("open raced receipts directory", error))?
                }
                Err(error) => {
                    return Err(storage_error("create owner-only receipts directory", error))
                }
            }
        }
        Err(error) => return Err(storage_error("open receipts directory no-follow", error)),
    };
    verify_state_owner_only(&directory)
        .map_err(|error| storage_error("verify receipts directory ownership", error))?;
    Ok(directory)
}

fn open_or_create_owner_only_child(
    parent: &File,
    name: &'static str,
) -> Result<File, ReceiptLedgerError> {
    let name = OsStr::new(name);
    let directory = match open_state_directory_child(parent, name) {
        Ok(directory) => directory,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match create_state_directory_child(parent, name) {
                Ok(directory) => {
                    sync_state_directory(parent)
                        .map_err(|error| storage_error("sync receipt subdirectory", error))?;
                    directory
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    open_state_directory_child(parent, name)
                        .map_err(|error| storage_error("open raced receipt subdirectory", error))?
                }
                Err(error) => {
                    return Err(storage_error(
                        "create owner-only receipt subdirectory",
                        error,
                    ))
                }
            }
        }
        Err(error) => return Err(storage_error("open receipt subdirectory no-follow", error)),
    };
    verify_state_owner_only(&directory)
        .map_err(|error| storage_error("verify receipt subdirectory ownership", error))?;
    Ok(directory)
}

fn open_or_initialize_generation(
    receipts: &File,
    initial_generation: u64,
    deadline: Option<Instant>,
) -> Result<(File, u64), ReceiptLedgerError> {
    check_optional_deadline(deadline)?;
    let name = OsStr::new(GENERATION_FILE_NAME);
    let generation = match open_state_regular_child(receipts, name) {
        Ok(generation) => generation,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            check_optional_deadline(deadline)?;
            let temporary_name = format!(".generation.{}.tmp", Uuid::new_v4());
            let temporary_name = OsStr::new(&temporary_name);
            let mut generation = create_state_file_child(receipts, temporary_name)
                .map_err(|error| storage_error("create initial generation staging", error))?;
            let temporary_identity = state_file_identity(&generation)
                .map_err(|error| storage_error("identify initial generation staging", error))?;
            #[cfg(test)]
            run_after_initial_generation_create_hook_for_test();
            let encoded = format!("{initial_generation}\n");
            if let Err(error) = generation
                .write_all(encoded.as_bytes())
                .and_then(|()| generation.sync_all())
            {
                cleanup_staged_file(receipts, temporary_name, temporary_identity, &generation)?;
                return Err(storage_error("persist initial generation staging", error));
            }
            if check_optional_deadline(deadline).is_err() {
                cleanup_staged_file(receipts, temporary_name, temporary_identity, &generation)?;
                return Err(ReceiptLedgerError::DeadlineExceeded);
            }
            if let Err(error) = rename_state_regular_child_no_replace(
                receipts,
                temporary_name,
                temporary_identity,
                &generation,
                receipts,
                name,
            ) {
                cleanup_staged_file(receipts, temporary_name, temporary_identity, &generation)?;
                return Err(storage_error(
                    "atomically publish initial generation",
                    error,
                ));
            }
            sync_state_directory(receipts)
                .map_err(|error| storage_error("sync initial generation", error))?;
            check_optional_deadline(deadline)?;
            generation
        }
        Err(error) => return Err(storage_error("open generation record no-follow", error)),
    };
    let mut generation = generation;
    verify_state_owner_only(&generation)
        .map_err(|error| storage_error("verify generation record ownership", error))?;
    let persisted_generation = read_generation_value(&mut generation)?;
    check_optional_deadline(deadline)?;
    Ok((generation, persisted_generation))
}

fn read_generation_value(generation: &mut File) -> Result<u64, ReceiptLedgerError> {
    generation
        .seek(SeekFrom::Start(0))
        .map_err(|error| storage_error("rewind generation record during recovery", error))?;
    let mut bytes = Vec::new();
    Read::by_ref(generation)
        .take((MAX_GENERATION_FILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| storage_error("read generation record during recovery", error))?;
    parse_generation(&bytes)
}

fn parse_generation(bytes: &[u8]) -> Result<u64, ReceiptLedgerError> {
    if bytes.is_empty() || bytes.len() > MAX_GENERATION_FILE_BYTES || !bytes.ends_with(b"\n") {
        return Err(ReceiptLedgerError::Corrupt(
            "generation record is not one bounded newline-terminated decimal",
        ));
    }
    let number = &bytes[..bytes.len() - 1];
    let text = std::str::from_utf8(number)
        .map_err(|_| ReceiptLedgerError::Corrupt("generation record is not UTF-8"))?;
    if text.is_empty()
        || !text.bytes().all(|byte| byte.is_ascii_digit())
        || (text.len() > 1 && text.starts_with('0'))
    {
        return Err(ReceiptLedgerError::Corrupt(
            "generation record is not canonical unsigned decimal",
        ));
    }
    text.parse()
        .map_err(|_| ReceiptLedgerError::Corrupt("generation record exceeds u64"))
}

fn check_deadline(deadline: impl Into<OperationDeadline>) -> Result<(), ReceiptLedgerError> {
    let deadline = deadline.into();
    if deadline.is_elapsed_at(Instant::now()) {
        observation::failure(
            "receipt.check_deadline",
            "DeadlineExceeded",
            Some(Duration::ZERO),
        );
        Err(ReceiptLedgerError::DeadlineExceeded)
    } else {
        Ok(())
    }
}

fn check_optional_deadline(deadline: Option<Instant>) -> Result<(), ReceiptLedgerError> {
    check_deadline(OperationDeadline::from(deadline))
}

fn recovery_checkpoint(deadline: Option<Instant>) -> io::Result<()> {
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "receipt recovery deadline expired",
        ))
    } else {
        Ok(())
    }
}

fn recovery_error(operation: &'static str, error: io::Error) -> ReceiptLedgerError {
    if error.kind() == io::ErrorKind::TimedOut {
        ReceiptLedgerError::DeadlineExceeded
    } else {
        storage_error(operation, error)
    }
}

fn sync_receipt_row_directory(directory: &File) -> io::Result<()> {
    let armed_on_this_thread =
        ARMED_RECEIPT_ROW_DIRECTORY_SYNC_FAULT_ON_THIS_THREAD.with(|slot| slot.replace(false));
    if armed_on_this_thread || ARMED_RECEIPT_ROW_DIRECTORY_SYNC_FAULT.swap(false, Ordering::AcqRel)
    {
        return Err(io::Error::other(
            "injected receipt row directory sync failure",
        ));
    }
    sync_state_directory(directory)
}

fn after_row_error(
    receipt_key_digest: Option<&ReceiptKeyDigest>,
    fallback: ReceiptLedgerError,
) -> ReceiptLedgerError {
    receipt_key_digest.map_or(fallback, |receipt_key_digest| {
        ReceiptLedgerError::CommitUncertain {
            receipt_key_digest: receipt_key_digest.clone(),
        }
    })
}

fn commit_or_storage_error(
    receipt_key_digest: Option<&ReceiptKeyDigest>,
    message: &'static str,
) -> ReceiptLedgerError {
    after_row_error(
        receipt_key_digest,
        ReceiptLedgerError::Storage {
            operation: "publish receipt generation",
            message: message.to_owned(),
        },
    )
}

fn generation_deadline_error(receipt_key_digest: Option<&ReceiptKeyDigest>) -> ReceiptLedgerError {
    after_row_error(receipt_key_digest, ReceiptLedgerError::DeadlineExceeded)
}

fn storage_error(operation: &'static str, error: io::Error) -> ReceiptLedgerError {
    observation::io_failure(operation, &error);
    ReceiptLedgerError::Storage {
        operation,
        message: error.to_string(),
    }
}

fn lock_is_contended(error: &io::Error) -> bool {
    let expected = fs2::lock_contended_error();
    error.kind() == io::ErrorKind::WouldBlock
        || error
            .raw_os_error()
            .zip(expected.raw_os_error())
            .is_some_and(|(actual, expected)| actual == expected)
}

mod catalog;
mod encoding;
mod port;
mod records;
mod validation;

use catalog::*;
use encoding::*;
use records::*;
use validation::*;

#[cfg(test)]
mod tests;
