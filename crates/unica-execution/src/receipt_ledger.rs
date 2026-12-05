use crate::invocation_store_v5::V5SafeFailureReason;
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::num::NonZeroU64;
use std::str::FromStr;
use std::sync::Arc;
use unica_execution_contract::invocation::{
    DomainResult, InvocationId, NormalizedArgumentsHash, SafeIdentityHash, TaskId,
};
use unica_work_control::operation_deadline::OperationDeadline;
use {
    unica_execution_contract::result_size::MAX_CANONICAL_RESULT_BYTES,
    unica_execution_contract::result_size::MAX_TASK_RECORD_ENVELOPE_BYTES,
};

const REQUEST_SCOPE_DOMAIN: &[u8] = b"unica.request-scope.v1\0";
const RECEIPT_KEY_DOMAIN: &[u8] = b"unica.receipt-key.v1\0";
const TASK_LINK_DOMAIN: &[u8] = b"unica.task-link.v1\0";
const TERMINAL_OUTCOME_DOMAIN: &[u8] = b"unica.terminal-outcome.v1\0";

/// An application ceiling for the exact request-scope component.
///
/// The daemon envelope validation refuses a longer workspace hint, so a valid
/// envelope can never rely on a larger scope being truncated before hashing.
// resource-limit: receipt.request-scope-bytes
// class: format
// unit: bytes
// scope: request
// value: 16384
// resource: Длина подсказки рабочего пространства, входящей в область запроса ключа квитанции.
// status: unproven
// origin: коммит 5faaf598c (feat(v13): add receipt identity authorities)
// problem: Конверт с более длинной подсказкой отвергается, чтобы область не усекалась перед хешированием.
// on-reach: запрос отвергается: «v5 invocation workspace hint exceeds the request scope limit»
pub const MAX_REQUEST_SCOPE_BYTES: usize = 16 * 1024;
// resource-limit: receipt.task-lifecycle-link-record-bytes
// class: format
// unit: bytes
// scope: record
// value: 1024
// resource: Размер одной сериализованной записи связи задания с квитанцией.
// status: unproven
// origin: коммит 7f6b8536e (feat(v13): add receipt actor and exact recovery)
// problem: неизвестно
// on-reach: ошибка RecordTooLarge с фактическим и предельным размером; связь не сохраняется
// review: снимается в #1119 вместе с путём переноса данных (правило runtime/task-capacity.md)
pub const MAX_TASK_LIFECYCLE_LINK_RECORD_BYTES: u64 = 1_024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DigestParseError;

impl fmt::Display for DigestParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("expected a normalized lowercase SHA-256 digest")
    }
}

impl std::error::Error for DigestParseError {}

fn is_normalized_sha256(encoded: &str) -> bool {
    encoded.len() == 64
        && encoded
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn encode_sha256(bytes: [u8; 32]) -> String {
    let mut encoded = String::with_capacity(64);
    for byte in bytes {
        use fmt::Write as _;
        write!(&mut encoded, "{byte:02x}").expect("writing to a String cannot fail");
    }
    encoded
}

macro_rules! checked_digest {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }

            fn from_digest_bytes(bytes: [u8; 32]) -> Self {
                Self(encode_sha256(bytes))
            }
        }

        impl FromStr for $name {
            type Err = DigestParseError;

            fn from_str(encoded: &str) -> Result<Self, Self::Err> {
                is_normalized_sha256(encoded)
                    .then(|| Self(encoded.to_owned()))
                    .ok_or(DigestParseError)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                String::deserialize(deserializer)?
                    .parse()
                    .map_err(serde::de::Error::custom)
            }
        }
    };
}

checked_digest!(CoreIdentityDigest);
checked_digest!(RequestScopeHash);
checked_digest!(ReceiptKeyDigest);
checked_digest!(TaskLinkDigest);
checked_digest!(TerminalDigest);
checked_digest!(ArtifactSha256);

impl ArtifactSha256 {
    pub fn from_sha256(bytes: [u8; 32]) -> Self {
        Self::from_digest_bytes(bytes)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReceiptLedgerError {
    AlreadyOwned,
    DeadlineExceeded,
    InvocationIdentityMismatch,
    ReservedTaskIdentityMismatch,
    TaskBoundMismatch,
    TaskCancellationMismatch,
    ReceiptVersionMismatch {
        expected: ReceiptVersion,
        actual: ReceiptVersion,
    },
    ReceiptMutationSequenceMismatch {
        expected: u64,
        actual: u64,
    },
    TerminalMismatch,
    ReceiptDigestCollision,
    ReceiptNotFound,
    CapacityExceeded,
    TombstoneCapacityExceeded,
    RecordTooLarge,
    TaskRecordCorrupt,
    TimestampOverflow,
    StoreUnavailable,
    CommitUncertain {
        receipt_key_digest: ReceiptKeyDigest,
    },
    ConcurrentGenerationChange {
        generation_before: u64,
        generation_after: u64,
    },
    Corrupt(&'static str),
    EmptyBatch,
    ReceiptRowPresentUnsupported,
    Storage {
        operation: &'static str,
        message: String,
    },
}

impl ReceiptLedgerError {
    pub const fn requires_reopen(&self) -> bool {
        matches!(
            self,
            Self::StoreUnavailable
                | Self::CommitUncertain { .. }
                | Self::ConcurrentGenerationChange { .. }
                | Self::ReceiptDigestCollision
                | Self::Corrupt(_)
                | Self::Storage { .. }
        )
    }
}

impl fmt::Display for ReceiptLedgerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyOwned => formatter.write_str("receipt ledger is already owned"),
            Self::DeadlineExceeded => formatter.write_str("receipt ledger deadline expired"),
            Self::InvocationIdentityMismatch => {
                formatter.write_str("invocation id belongs to a different receipt key")
            }
            Self::ReservedTaskIdentityMismatch => {
                formatter.write_str("reserved task id belongs to a different receipt key")
            }
            Self::TaskBoundMismatch => formatter.write_str(
                "confirmed TaskBound does not match the exact receipt handoff",
            ),
            Self::TaskCancellationMismatch => formatter.write_str(
                "Task cancellation request does not match the exact receipt-owned Task state",
            ),
            Self::ReceiptVersionMismatch { expected, actual } => write!(
                formatter,
                "receipt record version mismatch: expected {}, actual {}",
                expected.get(),
                actual.get()
            ),
            Self::ReceiptMutationSequenceMismatch { expected, actual } => write!(
                formatter,
                "receipt mutation sequence mismatch: expected {expected}, actual {actual}"
            ),
            Self::TerminalMismatch => {
                formatter.write_str("receipt already owns a different terminal outcome")
            }
            Self::ReceiptDigestCollision => {
                formatter.write_str("receipt key digest belongs to a different exact key")
            }
            Self::ReceiptNotFound => formatter.write_str("receipt was not found"),
            Self::CapacityExceeded => formatter.write_str("receipt ledger capacity is exhausted"),
            Self::TombstoneCapacityExceeded => {
                formatter.write_str("receipt tombstone capacity is exhausted")
            }
            Self::RecordTooLarge => formatter.write_str("receipt record exceeds its byte limit"),
            Self::TaskRecordCorrupt => formatter.write_str("Task record is corrupt"),
            Self::TimestampOverflow => {
                formatter.write_str("receipt retention timestamp exceeds u64")
            }
            Self::StoreUnavailable => {
                formatter.write_str("receipt ledger requires process-owned recovery")
            }
            Self::CommitUncertain {
                receipt_key_digest,
            } => write!(
                formatter,
                "receipt commit is uncertain for {receipt_key_digest}"
            ),
            Self::ConcurrentGenerationChange {
                generation_before,
                generation_after,
            } => write!(
                formatter,
                "receipt ledger generation changed during exact inspection: {generation_before} -> {generation_after}"
            ),
            Self::Corrupt(message) => write!(formatter, "corrupt receipt ledger: {message}"),
            Self::EmptyBatch => formatter.write_str("receipt batch must not be empty"),
            Self::ReceiptRowPresentUnsupported => {
                formatter.write_str("receipt row exists but record decoding is not implemented")
            }
            Self::Storage { operation, message } => write!(formatter, "{operation}: {message}"),
        }
    }
}

impl std::error::Error for ReceiptLedgerError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptLedgerCatalogSnapshot {
    generation: u64,
    keys: Vec<ReceiptKey>,
    tombstones: Vec<AcknowledgedTombstoneReceipt>,
    invocation_index: Vec<ReceiptKey>,
    reserved_task_index: Vec<ReceiptKey>,
    live_count: u64,
    actual_bytes: u64,
    reserved_result_bytes: u64,
    tombstone_bytes: u64,
}

impl ReceiptLedgerCatalogSnapshot {
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub fn keys(&self) -> &[ReceiptKey] {
        &self.keys
    }

    pub fn tombstones(&self) -> &[AcknowledgedTombstoneReceipt] {
        &self.tombstones
    }

    pub fn invocation_index(&self) -> &[ReceiptKey] {
        &self.invocation_index
    }

    pub fn reserved_task_index(&self) -> &[ReceiptKey] {
        &self.reserved_task_index
    }

    pub const fn live_count(&self) -> u64 {
        self.live_count
    }

    pub const fn actual_bytes(&self) -> u64 {
        self.actual_bytes
    }

    pub const fn reserved_result_bytes(&self) -> u64 {
        self.reserved_result_bytes
    }

    pub const fn tombstone_bytes(&self) -> u64 {
        self.tombstone_bytes
    }
}

/// One-shot construction authority for feature-only catalog telemetry.
///
/// Only the application actor can mint the authority. The concrete store may
/// consume it after observing its complete catalog under the retained writer
/// fence, while callers receive only the validated, read-only snapshot.
pub struct ReceiptLedgerCatalogSnapshotAuthority {
    _private: (),
}

pub struct ReceiptLedgerCatalogSnapshotParts {
    generation: u64,
    keys: Vec<ReceiptKey>,
    tombstones: Vec<AcknowledgedTombstoneReceipt>,
    invocation_index: Vec<ReceiptKey>,
    reserved_task_index: Vec<ReceiptKey>,
    live_count: u64,
    actual_bytes: u64,
    reserved_result_bytes: u64,
    tombstone_bytes: u64,
}

impl ReceiptLedgerCatalogSnapshotParts {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        generation: u64,
        keys: Vec<ReceiptKey>,
        tombstones: Vec<AcknowledgedTombstoneReceipt>,
        invocation_index: Vec<ReceiptKey>,
        reserved_task_index: Vec<ReceiptKey>,
        live_count: u64,
        actual_bytes: u64,
        reserved_result_bytes: u64,
        tombstone_bytes: u64,
    ) -> Self {
        Self {
            generation,
            keys,
            tombstones,
            invocation_index,
            reserved_task_index,
            live_count,
            actual_bytes,
            reserved_result_bytes,
            tombstone_bytes,
        }
    }
}

impl ReceiptLedgerCatalogSnapshotAuthority {
    pub(super) const fn new() -> Self {
        Self { _private: () }
    }

    pub fn seal(
        self,
        parts: ReceiptLedgerCatalogSnapshotParts,
    ) -> Result<ReceiptLedgerCatalogSnapshot, ReceiptLedgerError> {
        let ReceiptLedgerCatalogSnapshotParts {
            generation,
            keys,
            tombstones,
            invocation_index,
            reserved_task_index,
            live_count,
            actual_bytes,
            reserved_result_bytes,
            tombstone_bytes,
        } = parts;
        let observed_count = u64::try_from(keys.len()).map_err(|_| {
            ReceiptLedgerError::Corrupt("receipt catalog count does not fit telemetry")
        })?;
        if live_count != observed_count {
            return Err(ReceiptLedgerError::Corrupt(
                "receipt catalog telemetry count contradicts its keys",
            ));
        }
        let tombstone_count = u64::try_from(tombstones.len()).map_err(|_| {
            ReceiptLedgerError::Corrupt("receipt tombstone count does not fit telemetry")
        })?;
        if tombstones
            .iter()
            .any(|receipt| receipt.encoded_bytes() > MAX_ACKNOWLEDGED_TOMBSTONE_BYTES)
            || tombstones.iter().try_fold(0_u64, |bytes, receipt| {
                bytes.checked_add(receipt.encoded_bytes())
            }) != Some(tombstone_bytes)
        {
            return Err(ReceiptLedgerError::Corrupt(
                "receipt catalog telemetry contradicts its tombstone pool",
            ));
        }
        let indexed_count =
            live_count
                .checked_add(tombstone_count)
                .ok_or(ReceiptLedgerError::Corrupt(
                    "receipt catalog telemetry count overflow",
                ))?;
        if u64::try_from(invocation_index.len()).ok() != Some(indexed_count)
            || u64::try_from(reserved_task_index.len()).ok() != Some(indexed_count)
        {
            return Err(ReceiptLedgerError::Corrupt(
                "receipt catalog telemetry indexes contradict its keys",
            ));
        }
        let mut exact_keys = HashMap::with_capacity(indexed_count as usize);
        let mut invocation_ids = HashSet::with_capacity(indexed_count as usize);
        let mut reserved_task_ids = HashSet::with_capacity(indexed_count as usize);
        for key in keys
            .iter()
            .chain(tombstones.iter().map(|receipt| receipt.key()))
        {
            if exact_keys.insert(receipt_key_digest(key), key).is_some() {
                return Err(ReceiptLedgerError::Corrupt(
                    "receipt catalog telemetry contains a duplicate key digest",
                ));
            }
            if !invocation_ids.insert(key.invocation_id()) {
                return Err(ReceiptLedgerError::Corrupt(
                    "receipt catalog telemetry contains a duplicate invocation id",
                ));
            }
            if !reserved_task_ids.insert(key.reserved_task_id()) {
                return Err(ReceiptLedgerError::Corrupt(
                    "receipt catalog telemetry contains a duplicate reserved task id",
                ));
            }
        }
        if !same_exact_receipt_key_set(&exact_keys, &invocation_index)
            || !same_exact_receipt_key_set(&exact_keys, &reserved_task_index)
        {
            return Err(ReceiptLedgerError::Corrupt(
                "receipt catalog telemetry indexes contradict its keys",
            ));
        }
        if actual_bytes.checked_add(reserved_result_bytes).is_none() {
            return Err(ReceiptLedgerError::Corrupt(
                "receipt catalog telemetry byte accounting overflowed",
            ));
        }
        Ok(ReceiptLedgerCatalogSnapshot {
            generation,
            keys,
            tombstones,
            invocation_index,
            reserved_task_index,
            live_count,
            actual_bytes,
            reserved_result_bytes,
            tombstone_bytes,
        })
    }
}

fn same_exact_receipt_key_set(
    expected: &HashMap<ReceiptKeyDigest, &ReceiptKey>,
    observed: &[ReceiptKey],
) -> bool {
    observed.len() == expected.len()
        && observed.iter().all(|key| {
            expected
                .get(&receipt_key_digest(key))
                .is_some_and(|candidate| *candidate == key)
        })
}

/// Sole-writer boundary owned by the application actor.
///
/// The port deliberately requires only `Send`: the actor moves one concrete
/// writer to its worker thread and never shares it behind a mutex.
pub trait ReceiptLedgerPort: Send + 'static {
    fn snapshot_catalog(
        &mut self,
        _authority: ReceiptLedgerCatalogSnapshotAuthority,
        _deadline: OperationDeadline,
    ) -> Result<ReceiptLedgerCatalogSnapshot, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    fn generation(&mut self, _deadline: OperationDeadline) -> Result<u64, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    fn rotate_generation_for_test(
        &mut self,
        _deadline: OperationDeadline,
    ) -> Result<u64, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    fn publish_cancelled_direct_batch(
        &mut self,
        _requests: Vec<(ReceiptKey, OriginalCutoffDescriptor)>,
        _terminal_epoch_ms: u64,
        _terminal: V5CanonicalTerminal,
        _deadline: OperationDeadline,
    ) -> Result<Vec<DirectTerminalUnackedReceipt>, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    fn reserve_batch(
        &mut self,
        _requests: Vec<(ReceiptKey, OriginalCutoffDescriptor)>,
        _deadline: OperationDeadline,
    ) -> Result<Vec<ReserveOutcome>, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    fn bind_reserved_actor_batch(
        &mut self,
        _requests: Vec<(ReceiptKey, ReceiptVersion, SafeIdentityHash)>,
        _deadline: OperationDeadline,
    ) -> Result<Vec<ReservedReceipt>, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    fn mark_reserved_begun_batch(
        &mut self,
        _requests: Vec<(ReceiptKey, ReceiptVersion, SafeIdentityHash)>,
        _deadline: OperationDeadline,
    ) -> Result<Vec<ReservedReceipt>, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    fn publish_direct_terminal_batch(
        &mut self,
        _requests: Vec<(ReceiptKey, ReceiptVersion, u64, V5CanonicalTerminal)>,
        _deadline: OperationDeadline,
    ) -> Result<Vec<CommittedDirectPublication>, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    fn acknowledge_direct_batch(
        &mut self,
        _requests: Vec<(ReceiptKey, TerminalDigest, u64)>,
        _deadline: OperationDeadline,
    ) -> Result<Vec<AcknowledgedTombstoneReceipt>, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    fn reserve(
        &mut self,
        key: ReceiptKey,
        original_cutoff: OriginalCutoffDescriptor,
        deadline: OperationDeadline,
    ) -> Result<ReserveOutcome, ReceiptLedgerError>;

    fn bind_reserved_actor(
        &mut self,
        _key: &ReceiptKey,
        _expected_version: ReceiptVersion,
        _bound_workspace_identity: SafeIdentityHash,
        _deadline: OperationDeadline,
    ) -> Result<ReservedReceipt, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    fn mark_reserved_begun(
        &mut self,
        _key: &ReceiptKey,
        _expected_version: ReceiptVersion,
        _deadline: OperationDeadline,
    ) -> Result<ReservedReceipt, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    fn promise_task_unbound(
        &mut self,
        _key: &ReceiptKey,
        _expected_version: ReceiptVersion,
        _created_at_epoch_ms: u64,
        _ttl_ms: u64,
        _poll_interval_ms: u64,
        _deadline: OperationDeadline,
    ) -> Result<TaskPromisedUnboundReceipt, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    fn bind_promised_task_actor(
        &mut self,
        _key: &ReceiptKey,
        _expected_version: ReceiptVersion,
        _workspace_identity_hash: SafeIdentityHash,
        _deadline: OperationDeadline,
    ) -> Result<TaskPromisedActorBoundReceipt, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    fn begin_bound_task_handoff(
        &mut self,
        _key: &ReceiptKey,
        _expected_version: ReceiptVersion,
        _created_at_epoch_ms: u64,
        _ttl_ms: u64,
        _poll_interval_ms: u64,
        _deadline: OperationDeadline,
    ) -> Result<TaskHandoffActorBoundReceipt, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    fn stage_bound_task_handoff_terminal(
        &mut self,
        _key: &ReceiptKey,
        _expected_version: ReceiptVersion,
        _terminal_epoch_ms: u64,
        _terminal: V5CanonicalTerminal,
        _certificate: StagedTerminalTransferCertificate,
        _deadline: OperationDeadline,
    ) -> Result<TaskHandoffActorBoundReceipt, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    /// Persists sole receipt ownership when a begun attempt cannot reserve a
    /// lifecycle-link/TaskStore slot. The attempt may finish only into the
    /// receipt-backed terminal family and must never retry TaskStore create.
    fn retain_begun_task_after_link_capacity(
        &mut self,
        _key: &ReceiptKey,
        _expected_version: ReceiptVersion,
        _proven_link_capacity: ProvenTaskLinkCapacity,
        _deadline: OperationDeadline,
    ) -> Result<TaskReceiptOwnedActorBoundReceipt, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    /// Removes the receipt-owned handoff only after the sole lifecycle-link
    /// store returned an exact durable/readback-confirmed `TaskBound` proof.
    fn complete_bound_task_handoff(
        &mut self,
        _key: &ReceiptKey,
        _expected_version: ReceiptVersion,
        _confirmed_task_bound: TaskBoundReceipt,
        _deadline: OperationDeadline,
    ) -> Result<TaskBoundReceipt, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    /// Removes a staged receipt-owned handoff only after the exact terminal
    /// Task and its durable `TaskTerminalBound` lifecycle link are confirmed.
    fn complete_staged_task_handoff(
        &mut self,
        _key: &ReceiptKey,
        _expected_version: ReceiptVersion,
        _confirmed_terminal_bound: TaskTerminalBoundReceipt,
        _deadline: OperationDeadline,
    ) -> Result<TaskTerminalBoundReceipt, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    fn request_task_cancel(
        &mut self,
        _key: &ReceiptKey,
        _expected: TaskCancellationReceipt,
        _deadline: OperationDeadline,
    ) -> Result<TaskCancellationReceipt, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    fn publish_receipt_backed_task_terminal(
        &mut self,
        _key: &ReceiptKey,
        _expected: TaskCancellationReceipt,
        _terminal_epoch_ms: u64,
        _terminal: V5CanonicalTerminal,
        _deadline: OperationDeadline,
    ) -> Result<TaskTerminalReceiptBackedReceipt, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    fn request_cancel_or_reserve(
        &mut self,
        key: ReceiptKey,
        cancel_reserved_at_epoch_ms: u64,
        deadline: OperationDeadline,
    ) -> Result<CancelResolution, ReceiptLedgerError>;

    fn publish_direct_terminal(
        &mut self,
        key: &ReceiptKey,
        expected_version: ReceiptVersion,
        terminal_epoch_ms: u64,
        terminal: V5CanonicalTerminal,
        deadline: OperationDeadline,
    ) -> Result<CommittedDirectPublication, ReceiptLedgerError>;

    fn acknowledge_direct(
        &mut self,
        _key: &ReceiptKey,
        _terminal_digest: &TerminalDigest,
        _acknowledged_at_epoch_ms: u64,
        _deadline: OperationDeadline,
    ) -> Result<AcknowledgedTombstoneReceipt, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    fn reclaim_expired_tombstones(
        &mut self,
        _observed_at_epoch_ms: u64,
        _deadline: OperationDeadline,
    ) -> Result<usize, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }

    fn recover(
        &mut self,
        key: &ReceiptKey,
        deadline: OperationDeadline,
    ) -> Result<ReceiptState, ReceiptLedgerError>;

    fn recover_at(
        &mut self,
        key: &ReceiptKey,
        _observed_at_epoch_ms: u64,
        deadline: OperationDeadline,
    ) -> Result<ReceiptState, ReceiptLedgerError> {
        self.recover(key, deadline)
    }

    fn resolve_task(
        &mut self,
        _task_id: TaskId,
        _deadline: OperationDeadline,
    ) -> Result<ReceiptState, ReceiptLedgerError> {
        Err(ReceiptLedgerError::StoreUnavailable)
    }
}

impl CoreIdentityDigest {
    pub fn from_sha256(bytes: [u8; 32]) -> Self {
        Self::from_digest_bytes(bytes)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum V5ToolIdentity {
    #[serde(rename = "unica.view")]
    View,
    #[serde(rename = "unica.apply")]
    Apply,
    #[serde(rename = "unica.resolve")]
    Resolve,
    #[serde(rename = "unica.search")]
    Search,
    #[serde(rename = "unica.check")]
    Check,
    #[serde(rename = "unica.diff")]
    Diff,
    #[serde(rename = "unica.run")]
    Run,
    #[serde(rename = "unica.docs")]
    Docs,
    #[serde(rename = "unica.dependencies.install")]
    DependenciesInstall,
}

impl V5ToolIdentity {
    pub const ALL: [Self; 9] = [
        Self::View,
        Self::Apply,
        Self::Resolve,
        Self::Search,
        Self::Check,
        Self::Diff,
        Self::Run,
        Self::Docs,
        Self::DependenciesInstall,
    ];

    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::View => "unica.view",
            Self::Apply => "unica.apply",
            Self::Resolve => "unica.resolve",
            Self::Search => "unica.search",
            Self::Check => "unica.check",
            Self::Diff => "unica.diff",
            Self::Run => "unica.run",
            Self::Docs => "unica.docs",
            Self::DependenciesInstall => "unica.dependencies.install",
        }
    }

    pub fn from_wire_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|identity| identity.wire_name() == name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RequestIdentity {
    core_identity_digest: CoreIdentityDigest,
    tool: V5ToolIdentity,
    normalized_arguments_hash: NormalizedArgumentsHash,
    request_scope_hash: RequestScopeHash,
}

impl RequestIdentity {
    pub fn new(
        core_identity_digest: CoreIdentityDigest,
        tool: V5ToolIdentity,
        normalized_arguments_hash: NormalizedArgumentsHash,
        request_scope_hash: RequestScopeHash,
    ) -> Self {
        Self {
            core_identity_digest,
            tool,
            normalized_arguments_hash,
            request_scope_hash,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReceiptKey {
    invocation_id: InvocationId,
    reserved_task_id: TaskId,
    core_identity_digest: CoreIdentityDigest,
    tool: V5ToolIdentity,
    normalized_arguments_hash: NormalizedArgumentsHash,
    request_scope_hash: RequestScopeHash,
}

impl ReceiptKey {
    pub fn new(
        invocation_id: InvocationId,
        reserved_task_id: TaskId,
        request_identity: RequestIdentity,
    ) -> Self {
        let RequestIdentity {
            core_identity_digest,
            tool,
            normalized_arguments_hash,
            request_scope_hash,
        } = request_identity;
        Self {
            invocation_id,
            reserved_task_id,
            core_identity_digest,
            tool,
            normalized_arguments_hash,
            request_scope_hash,
        }
    }

    pub fn invocation_id(&self) -> InvocationId {
        self.invocation_id
    }

    pub fn reserved_task_id(&self) -> TaskId {
        self.reserved_task_id
    }

    pub fn core_identity_digest(&self) -> &CoreIdentityDigest {
        &self.core_identity_digest
    }

    pub fn tool(&self) -> V5ToolIdentity {
        self.tool
    }

    pub fn normalized_arguments_hash(&self) -> &NormalizedArgumentsHash {
        &self.normalized_arguments_hash
    }

    pub fn request_scope_hash(&self) -> &RequestScopeHash {
        &self.request_scope_hash
    }

    pub fn request_identity(&self) -> RequestIdentity {
        RequestIdentity::new(
            self.core_identity_digest.clone(),
            self.tool,
            self.normalized_arguments_hash.clone(),
            self.request_scope_hash.clone(),
        )
    }
}

// resource-limit: receipt.original-response-budget-ms
// class: deadline
// unit: ms
// scope: request
// value: 7000
// resource: Наибольший бюджет прямого ответа вызова, записываемый в квитанцию; от него же срок дочитывания кадра сессии.
// status: unproven
// origin: коммит e6d1a86ed (feat(v13): persist exact receipt reservations)
// problem: неизвестно
// on-reach: frontend урезает бюджет до 7000 мс; квитанция с большим бюджетом отвергается (ResponseBudgetTooLarge); недочитанный за срок кадр закрывает сессию
// decision: закреплено правилом
// decision-source: arch/rules/runtime/daemon-protocol.md
pub const MAX_ORIGINAL_RESPONSE_BUDGET_MS: u64 = 7_000;
// resource-limit: receipt.result-entitlement-bytes
// class: result
// unit: bytes
// scope: record
// derived: true
// resource: Резерв квитанции под запись задания и кадр ответа: канонический результат плюс запас конверта.
// status: unproven
// origin: коммит e6d1a86ed (feat(v13): persist exact receipt reservations)
// problem: неизвестно
// on-reach: терминал больше резерва не переносится в задание; вызов получает result_too_large
// issue: #1119
// decision: закреплено правилом INV.APP.RECEIPT-RESULT-RESERVATION
// decision-source: arch/rules/runtime/receipt-result-reservation.md
// review: #1119 PR9
pub const MAX_RECEIPT_ENTITLEMENT_BYTES: u64 =
    (MAX_CANONICAL_RESULT_BYTES + MAX_TASK_RECORD_ENVELOPE_BYTES) as u64;
// resource-limit: receipt.direct-terminal-retention-ms
// class: retention
// unit: ms
// scope: record
// value: 3600000
// resource: Срок хранения задания, в которое перешла квитанция прямого вызова (ttl_ms его снимка).
// status: unproven
// origin: коммит 4c53c9c23 (feat(v13): preflight direct receipt publication)
// problem: неизвестно
// on-reach: после срока задание истекает и уходит в отставку; его taskId больше не читается
pub const DIRECT_TERMINAL_RETENTION_MS: u64 = 3_600_000;
// Used only to validate historical V1 cancellation records and deletion witnesses.
// resource-limit-excluded: не предел: константа проверки истечения в исторических записях отмены V1 и свидетельствах удаления
pub const LEGACY_CANCEL_RESERVATION_TTL_MS: u64 = 7_125;
// resource-limit: receipt.acknowledged-tombstone-ttl-ms
// class: retention
// unit: ms
// scope: record
// value: 900000
// resource: Срок хранения подтверждённого следа квитанции после ACK.
// status: unproven
// origin: коммит 013b1acde (feat(daemon): add durable direct receipt acknowledgement)
// problem: неизвестно
// on-reach: след с истёкшим сроком удаляется механизмом сроков хранения
pub const ACKNOWLEDGED_TOMBSTONE_TTL_MS: u64 = 900_000;
// resource-limit: receipt.acknowledged-tombstone-record-bytes
// class: format
// unit: bytes
// scope: record
// value: 512
// resource: Размер одной сериализованной записи подтверждённого следа квитанции.
// status: unproven
// origin: коммит 013b1acde (feat(daemon): add durable direct receipt acknowledgement)
// problem: неизвестно
// on-reach: ошибка RecordTooLarge, запись следа не сохраняется
pub const MAX_ACKNOWLEDGED_TOMBSTONE_BYTES: u64 = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OriginalCutoffDescriptor {
    accepted_epoch_ms: u64,
    response_budget_ms: u64,
}

impl OriginalCutoffDescriptor {
    pub fn new(
        accepted_epoch_ms: u64,
        response_budget_ms: u64,
    ) -> Result<Self, OriginalCutoffDescriptorError> {
        if response_budget_ms > MAX_ORIGINAL_RESPONSE_BUDGET_MS {
            return Err(OriginalCutoffDescriptorError::ResponseBudgetTooLarge);
        }
        if accepted_epoch_ms.checked_add(response_budget_ms).is_none() {
            return Err(OriginalCutoffDescriptorError::EpochBudgetOverflow);
        }
        Ok(Self {
            accepted_epoch_ms,
            response_budget_ms,
        })
    }

    pub const fn accepted_epoch_ms(self) -> u64 {
        self.accepted_epoch_ms
    }

    pub const fn response_budget_ms(self) -> u64 {
        self.response_budget_ms
    }
}

impl<'de> Deserialize<'de> for OriginalCutoffDescriptor {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct StrictOriginalCutoffDescriptor {
            accepted_epoch_ms: u64,
            response_budget_ms: u64,
        }

        let decoded = StrictOriginalCutoffDescriptor::deserialize(deserializer)?;
        Self::new(decoded.accepted_epoch_ms, decoded.response_budget_ms)
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OriginalCutoffDescriptorError {
    ResponseBudgetTooLarge,
    EpochBudgetOverflow,
}

impl fmt::Display for OriginalCutoffDescriptorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::ResponseBudgetTooLarge => "original response budget exceeds 7000 ms",
            Self::EpochBudgetOverflow => "original response cutoff epoch exceeds u64",
        })
    }
}

impl std::error::Error for OriginalCutoffDescriptorError {}

/// Per-record CAS version, distinct from the ledger-wide mutation sequence.
///
/// Every newly reserved record starts at one even when another record already
/// advanced the global ledger generation. Future transitions advance only the
/// exact record version they replace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ReceiptVersion(NonZeroU64);

impl ReceiptVersion {
    pub const fn initial() -> Self {
        Self(NonZeroU64::MIN)
    }

    pub const fn new(value: u64) -> Option<Self> {
        match NonZeroU64::new(value) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }

    pub fn checked_next(self) -> Option<Self> {
        self.get().checked_add(1).and_then(Self::new)
    }

    pub fn checked_previous(self) -> Option<Self> {
        self.get().checked_sub(1).and_then(Self::new)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReservedPhase {
    Unbound,
    ActorBound {
        bound_workspace_identity: SafeIdentityHash,
    },
    Begun {
        bound_workspace_identity: SafeIdentityHash,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptPhase {
    NotBegun,
    Begun,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptStateKind {
    CancelReserved,
    ReservedUnbound,
    ReservedActorBound,
    ReservedBegun,
    DirectTerminalUnacked,
    AcknowledgedTombstone,
    TaskPromisedUnbound,
    TaskPromisedActorBound,
    TaskHandoffActorBoundNotBegun,
    TaskHandoffActorBoundBegun,
    TaskReceiptOwnedActorBound,
    TaskTerminalReceiptBacked,
    TaskBoundNotBegun,
    TaskBoundBegun,
    TaskTerminalBound,
    TaskRetirementPending,
}

impl ReceiptStateKind {
    pub const ALL: [Self; 16] = [
        Self::CancelReserved,
        Self::ReservedUnbound,
        Self::ReservedActorBound,
        Self::ReservedBegun,
        Self::DirectTerminalUnacked,
        Self::AcknowledgedTombstone,
        Self::TaskPromisedUnbound,
        Self::TaskPromisedActorBound,
        Self::TaskHandoffActorBoundNotBegun,
        Self::TaskHandoffActorBoundBegun,
        Self::TaskReceiptOwnedActorBound,
        Self::TaskTerminalReceiptBacked,
        Self::TaskBoundNotBegun,
        Self::TaskBoundBegun,
        Self::TaskTerminalBound,
        Self::TaskRetirementPending,
    ];

    pub const fn diagnostic_name(self) -> &'static str {
        match self {
            Self::CancelReserved => "cancel_reserved",
            Self::ReservedUnbound => "reserved_unbound",
            Self::ReservedActorBound => "reserved_actor_bound",
            Self::ReservedBegun => "reserved_begun",
            Self::DirectTerminalUnacked => "direct_terminal_unacked",
            Self::AcknowledgedTombstone => "acknowledged_tombstone",
            Self::TaskPromisedUnbound => "task_promised_unbound",
            Self::TaskPromisedActorBound => "task_promised_actor_bound",
            Self::TaskHandoffActorBoundNotBegun => "task_handoff_actor_bound_not_begun",
            Self::TaskHandoffActorBoundBegun => "task_handoff_actor_bound_begun",
            Self::TaskReceiptOwnedActorBound => "task_receipt_owned_actor_bound",
            Self::TaskTerminalReceiptBacked => "task_terminal_receipt_backed",
            Self::TaskBoundNotBegun => "task_bound_not_begun",
            Self::TaskBoundBegun => "task_bound_begun",
            Self::TaskTerminalBound => "task_terminal_bound",
            Self::TaskRetirementPending => "task_retirement_pending",
        }
    }
}

/// Fields required to recover and CAS-replace every durable receipt body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptRecordHeader {
    key: ReceiptKey,
    key_digest: ReceiptKeyDigest,
    record_version: ReceiptVersion,
    mutation_sequence: u64,
    encoded_bytes: u64,
}

impl ReceiptRecordHeader {
    pub fn new(
        key: ReceiptKey,
        key_digest: ReceiptKeyDigest,
        record_version: ReceiptVersion,
        mutation_sequence: u64,
        encoded_bytes: u64,
    ) -> Self {
        Self {
            key,
            key_digest,
            record_version,
            mutation_sequence,
            encoded_bytes,
        }
    }
}

/// Stable Task projection retained before TaskStore becomes sole owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptTaskProjection {
    task_id: TaskId,
    invocation_id: InvocationId,
    created_at_epoch_ms: u64,
    updated_at_epoch_ms: u64,
    ttl_ms: u64,
    poll_interval_ms: u64,
    version: u64,
}

impl ReceiptTaskProjection {
    pub fn new(
        task_id: TaskId,
        invocation_id: InvocationId,
        created_at_epoch_ms: u64,
        updated_at_epoch_ms: u64,
        ttl_ms: u64,
        poll_interval_ms: u64,
        version: u64,
    ) -> Result<Self, ReceiptLedgerError> {
        if updated_at_epoch_ms < created_at_epoch_ms {
            return Err(ReceiptLedgerError::Corrupt(
                "Task projection timestamp moved backwards",
            ));
        }
        if ttl_ms == 0 || poll_interval_ms == 0 || version == 0 {
            return Err(ReceiptLedgerError::Corrupt(
                "Task projection requires nonzero TTL, poll interval, and version",
            ));
        }
        Ok(Self {
            task_id,
            invocation_id,
            created_at_epoch_ms,
            updated_at_epoch_ms,
            ttl_ms,
            poll_interval_ms,
            version,
        })
    }

    pub const fn task_id(&self) -> TaskId {
        self.task_id
    }

    pub const fn invocation_id(&self) -> InvocationId {
        self.invocation_id
    }

    pub const fn created_at_epoch_ms(&self) -> u64 {
        self.created_at_epoch_ms
    }

    pub const fn updated_at_epoch_ms(&self) -> u64 {
        self.updated_at_epoch_ms
    }

    pub const fn ttl_ms(&self) -> u64 {
        self.ttl_ms
    }

    pub const fn poll_interval_ms(&self) -> u64 {
        self.poll_interval_ms
    }

    pub const fn version(&self) -> u64 {
        self.version
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskLinkReference {
    identity: TaskLinkIdentity,
    digest: TaskLinkDigest,
}

impl TaskLinkReference {
    pub fn new(
        receipt_key_digest: ReceiptKeyDigest,
        task_id: TaskId,
        invocation_id: InvocationId,
        workspace_identity_hash: SafeIdentityHash,
    ) -> Self {
        let identity = TaskLinkIdentity::new(
            receipt_key_digest,
            task_id,
            invocation_id,
            workspace_identity_hash,
        );
        let digest = task_link_digest(&identity);
        Self { identity, digest }
    }

    pub fn digest(&self) -> &TaskLinkDigest {
        &self.digest
    }

    pub fn receipt_key_digest(&self) -> &ReceiptKeyDigest {
        &self.identity.receipt_key_digest
    }

    pub const fn task_id(&self) -> TaskId {
        self.identity.task_id
    }

    pub const fn invocation_id(&self) -> InvocationId {
        self.identity.invocation_id
    }

    pub fn workspace_identity_hash(&self) -> &SafeIdentityHash {
        &self.identity.workspace_identity_hash
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum V5CertificateProtocolIdentity {
    V5,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvisionalTaskStatus {
    Queued,
    Working,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StagedTaskPublicationCase {
    Absent {
        final_task_record_max_bytes: u64,
        task_response_frame_max_bytes: u64,
    },
    ExactProvisional {
        status: ProvisionalTaskStatus,
        version: u64,
        cancel_requested: bool,
        final_task_record_max_bytes: u64,
        task_response_frame_max_bytes: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct StagedTaskPublicationCases([StagedTaskPublicationCase; 5]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StagedTerminalTransferCertificateError {
    InvalidTaskPublicationCases,
    TaskTerminalBoundLinkRecordTooLarge,
}

impl StagedTaskPublicationCases {
    pub fn new(
        cases: [StagedTaskPublicationCase; 5],
    ) -> Result<Self, StagedTerminalTransferCertificateError> {
        match &cases {
            [StagedTaskPublicationCase::Absent { .. }, StagedTaskPublicationCase::ExactProvisional {
                status: ProvisionalTaskStatus::Queued,
                version: queued_version,
                cancel_requested: false,
                ..
            }, StagedTaskPublicationCase::ExactProvisional {
                status: ProvisionalTaskStatus::Queued,
                version: queued_cancel_version,
                cancel_requested: true,
                ..
            }, StagedTaskPublicationCase::ExactProvisional {
                status: ProvisionalTaskStatus::Working,
                version: working_version,
                cancel_requested: false,
                ..
            }, StagedTaskPublicationCase::ExactProvisional {
                status: ProvisionalTaskStatus::Working,
                version: working_cancel_version,
                cancel_requested: true,
                ..
            }] if [
                *queued_version,
                *queued_cancel_version,
                *working_version,
                *working_cancel_version,
            ] == [u64::MAX; 4] =>
            {
                Ok(Self(cases))
            }
            _ => Err(StagedTerminalTransferCertificateError::InvalidTaskPublicationCases),
        }
    }

    pub fn as_slice(&self) -> &[StagedTaskPublicationCase] {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum StagedCapacityFallbackCase {
    LinkCapacity {
        receipt_backed_record_max_bytes: u64,
        task_response_frame_max_bytes: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StagedTerminalTransferCertificate {
    certificate_version: u32,
    protocol_identity: V5CertificateProtocolIdentity,
    core_identity_digest: CoreIdentityDigest,
    receipt_key_digest: ReceiptKeyDigest,
    task_id: TaskId,
    invocation_id: InvocationId,
    task_link_digest: TaskLinkDigest,
    terminal_digest: TerminalDigest,
    terminal_epoch_ms: u64,
    receipt_record_schema_version: u32,
    task_record_schema_version: u32,
    lifecycle_link_record_schema_version: u32,
    terminal_codec_version: u32,
    max_daemon_response_line_bytes: u64,
    max_task_lifecycle_link_record_bytes: u64,
    staged_receipt_record_max_bytes: u64,
    task_terminal_bound_link_record_max_bytes: u64,
    task_publication_cases: StagedTaskPublicationCases,
    capacity_fallback_cases: [StagedCapacityFallbackCase; 1],
}

impl StagedTerminalTransferCertificate {
    const CERTIFICATE_VERSION: u32 = 1;
    const RECEIPT_RECORD_SCHEMA_VERSION: u32 = 1;
    const TASK_RECORD_SCHEMA_VERSION: u32 = 1;
    const LIFECYCLE_LINK_RECORD_SCHEMA_VERSION: u32 = 1;
    const TERMINAL_CODEC_VERSION: u32 = 1;
    const MAX_TASK_LIFECYCLE_LINK_RECORD_BYTES: u64 =
        crate::receipt_ledger::MAX_TASK_LIFECYCLE_LINK_RECORD_BYTES;

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        core_identity_digest: CoreIdentityDigest,
        receipt_key_digest: ReceiptKeyDigest,
        task_id: TaskId,
        invocation_id: InvocationId,
        task_link_digest: TaskLinkDigest,
        terminal_digest: TerminalDigest,
        terminal_epoch_ms: u64,
        staged_receipt_record_max_bytes: u64,
        task_terminal_bound_link_record_max_bytes: u64,
        task_publication_cases: [StagedTaskPublicationCase; 5],
        capacity_fallback_cases: [StagedCapacityFallbackCase; 1],
    ) -> Result<Self, StagedTerminalTransferCertificateError> {
        let task_publication_cases = StagedTaskPublicationCases::new(task_publication_cases)?;
        if task_terminal_bound_link_record_max_bytes > Self::MAX_TASK_LIFECYCLE_LINK_RECORD_BYTES {
            return Err(
                StagedTerminalTransferCertificateError::TaskTerminalBoundLinkRecordTooLarge,
            );
        }

        Ok(Self {
            certificate_version: Self::CERTIFICATE_VERSION,
            protocol_identity: V5CertificateProtocolIdentity::V5,
            core_identity_digest,
            receipt_key_digest,
            task_id,
            invocation_id,
            task_link_digest,
            terminal_digest,
            terminal_epoch_ms,
            receipt_record_schema_version: Self::RECEIPT_RECORD_SCHEMA_VERSION,
            task_record_schema_version: Self::TASK_RECORD_SCHEMA_VERSION,
            lifecycle_link_record_schema_version: Self::LIFECYCLE_LINK_RECORD_SCHEMA_VERSION,
            terminal_codec_version: Self::TERMINAL_CODEC_VERSION,
            max_daemon_response_line_bytes: (MAX_CANONICAL_RESULT_BYTES
                + MAX_TASK_RECORD_ENVELOPE_BYTES)
                as u64,
            max_task_lifecycle_link_record_bytes: Self::MAX_TASK_LIFECYCLE_LINK_RECORD_BYTES,
            staged_receipt_record_max_bytes,
            task_terminal_bound_link_record_max_bytes,
            task_publication_cases,
            capacity_fallback_cases,
        })
    }

    pub fn matches_staged_terminal(
        &self,
        key: &ReceiptKey,
        key_digest: &ReceiptKeyDigest,
        link: &TaskLinkReference,
        terminal_epoch_ms: u64,
        terminal: &V5CanonicalTerminal,
    ) -> bool {
        self.protocol_identity == V5CertificateProtocolIdentity::V5
            && &self.core_identity_digest == key.core_identity_digest()
            && &self.receipt_key_digest == key_digest
            && self.task_id == key.reserved_task_id()
            && self.invocation_id == key.invocation_id()
            && &self.task_link_digest == link.digest()
            && &self.terminal_digest == terminal.digest()
            && self.terminal_epoch_ms == terminal_epoch_ms
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum HandoffTerminalStage {
    NoTerminal,
    Staged {
        terminal_epoch_ms: u64,
        terminal: V5CanonicalTerminal,
        certificate: Box<StagedTerminalTransferCertificate>,
    },
}

/// Closed evidence for either dimension of the Task/link capacity limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProvenTaskLinkCapacity {
    Count {
        observed_live_links: u64,
        maximum_live_links: u64,
    },
    Bytes {
        required_link_bytes: u64,
        available_link_bytes: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClosedTerminalStatus {
    Completed,
    Failed,
    Cancelled,
}

/// Bound-family records are lifecycle-link records, not active receipt rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleLinkRecordHeader {
    key: ReceiptKey,
    key_digest: ReceiptKeyDigest,
    link: TaskLinkReference,
    lifecycle_link_version: u64,
    mutation_sequence: u64,
    encoded_bytes: u64,
}

impl LifecycleLinkRecordHeader {
    pub fn new(
        key: ReceiptKey,
        link: TaskLinkReference,
        lifecycle_link_version: u64,
        mutation_sequence: u64,
        encoded_bytes: u64,
    ) -> Result<Self, ReceiptLedgerError> {
        let key_digest = receipt_key_digest(&key);
        if lifecycle_link_version == 0 || mutation_sequence == 0 || encoded_bytes == 0 {
            return Err(ReceiptLedgerError::Corrupt(
                "lifecycle link requires nonzero version, mutation sequence, and encoded bytes",
            ));
        }
        if encoded_bytes > MAX_TASK_LIFECYCLE_LINK_RECORD_BYTES {
            return Err(ReceiptLedgerError::RecordTooLarge);
        }
        if link.receipt_key_digest() != &key_digest
            || link.task_id() != key.reserved_task_id()
            || link.invocation_id() != key.invocation_id()
            || task_link_digest(&link.identity) != link.digest
        {
            return Err(ReceiptLedgerError::Corrupt(
                "lifecycle link identity contradicts its exact receipt key or digest",
            ));
        }
        Ok(Self {
            key,
            key_digest,
            link,
            lifecycle_link_version,
            mutation_sequence,
            encoded_bytes,
        })
    }

    pub fn key(&self) -> &ReceiptKey {
        &self.key
    }

    pub fn key_digest(&self) -> &ReceiptKeyDigest {
        &self.key_digest
    }

    pub fn link(&self) -> &TaskLinkReference {
        &self.link
    }

    pub const fn lifecycle_link_version(&self) -> u64 {
        self.lifecycle_link_version
    }

    pub const fn mutation_sequence(&self) -> u64 {
        self.mutation_sequence
    }

    pub const fn encoded_bytes(&self) -> u64 {
        self.encoded_bytes
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainedDualIdAccounting {
    invocation_index_bytes: u64,
    reserved_task_index_bytes: u64,
}

impl RetainedDualIdAccounting {
    pub const fn new(
        invocation_index_bytes: u64,
        reserved_task_index_bytes: u64,
    ) -> Result<Self, ReceiptLedgerError> {
        if invocation_index_bytes == 0 || reserved_task_index_bytes == 0 {
            return Err(ReceiptLedgerError::Corrupt(
                "retirement must retain nonzero dual-ID accounting",
            ));
        }
        Ok(Self {
            invocation_index_bytes,
            reserved_task_index_bytes,
        })
    }

    pub const fn invocation_index_bytes(&self) -> u64 {
        self.invocation_index_bytes
    }

    pub const fn reserved_task_index_bytes(&self) -> u64 {
        self.reserved_task_index_bytes
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelReservedReceipt {
    record: ReceiptRecordHeader,
    cancel_reserved_at_epoch_ms: u64,
}

impl CancelReservedReceipt {
    pub fn new(
        key: ReceiptKey,
        record_version: ReceiptVersion,
        mutation_sequence: u64,
        encoded_bytes: u64,
        cancel_reserved_at_epoch_ms: u64,
    ) -> Result<Self, ReceiptLedgerError> {
        let key_digest = receipt_key_digest(&key);

        Ok(Self {
            record: ReceiptRecordHeader::new(
                key,
                key_digest,
                record_version,
                mutation_sequence,
                encoded_bytes,
            ),
            cancel_reserved_at_epoch_ms,
        })
    }

    pub fn key(&self) -> &ReceiptKey {
        &self.record.key
    }

    pub fn key_digest(&self) -> &ReceiptKeyDigest {
        &self.record.key_digest
    }

    pub const fn record_version(&self) -> ReceiptVersion {
        self.record.record_version
    }

    pub const fn mutation_sequence(&self) -> u64 {
        self.record.mutation_sequence
    }

    pub const fn encoded_bytes(&self) -> u64 {
        self.record.encoded_bytes
    }

    pub const fn cancel_reserved_at_epoch_ms(&self) -> u64 {
        self.cancel_reserved_at_epoch_ms
    }

    pub const fn cancel_requested(&self) -> bool {
        true
    }
}

/// Exact readback of the first durable `Reserved::Unbound` transition.
///
/// A duplicate may observe this value but cannot replace its original cutoff,
/// mutation sequence, or fixed result-space entitlement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReservedReceipt {
    record: ReceiptRecordHeader,
    reserved_at_epoch_ms: u64,
    original_cutoff: OriginalCutoffDescriptor,
    phase: ReservedPhase,
    cancel_requested: bool,
    reserved_result_bytes: u64,
}

impl ReservedReceipt {
    pub fn new(
        record: ReceiptRecordHeader,
        reserved_at_epoch_ms: u64,
        original_cutoff: OriginalCutoffDescriptor,
        phase: ReservedPhase,
        cancel_requested: bool,
        reserved_result_bytes: u64,
    ) -> Self {
        Self {
            record,
            reserved_at_epoch_ms,
            original_cutoff,
            phase,
            cancel_requested,
            reserved_result_bytes,
        }
    }

    pub fn key(&self) -> &ReceiptKey {
        &self.record.key
    }

    pub fn key_digest(&self) -> &ReceiptKeyDigest {
        &self.record.key_digest
    }

    pub const fn reserved_at_epoch_ms(&self) -> u64 {
        self.reserved_at_epoch_ms
    }

    pub const fn original_cutoff(&self) -> &OriginalCutoffDescriptor {
        &self.original_cutoff
    }

    pub const fn phase(&self) -> &ReservedPhase {
        &self.phase
    }

    pub const fn cancel_requested(&self) -> bool {
        self.cancel_requested
    }

    pub const fn record_version(&self) -> ReceiptVersion {
        self.record.record_version
    }

    pub const fn mutation_sequence(&self) -> u64 {
        self.record.mutation_sequence
    }

    pub const fn encoded_bytes(&self) -> u64 {
        self.record.encoded_bytes
    }

    pub const fn reserved_result_bytes(&self) -> u64 {
        self.reserved_result_bytes
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DirectTerminalUnackedReceipt {
    record: ReceiptRecordHeader,
    original_cutoff: OriginalCutoffDescriptor,
    terminal_epoch_ms: u64,
    terminal: V5CanonicalTerminal,
    reserved_result_bytes: u64,
}

impl DirectTerminalUnackedReceipt {
    pub fn new(
        record: ReceiptRecordHeader,
        original_cutoff: OriginalCutoffDescriptor,
        terminal_epoch_ms: u64,
        terminal: V5CanonicalTerminal,
        reserved_result_bytes: u64,
    ) -> Self {
        Self {
            record,
            original_cutoff,
            terminal_epoch_ms,
            terminal,
            reserved_result_bytes,
        }
    }

    pub fn key(&self) -> &ReceiptKey {
        &self.record.key
    }

    pub fn key_digest(&self) -> &ReceiptKeyDigest {
        &self.record.key_digest
    }

    pub const fn record_version(&self) -> ReceiptVersion {
        self.record.record_version
    }

    pub const fn mutation_sequence(&self) -> u64 {
        self.record.mutation_sequence
    }

    pub const fn encoded_bytes(&self) -> u64 {
        self.record.encoded_bytes
    }

    pub const fn original_cutoff(&self) -> &OriginalCutoffDescriptor {
        &self.original_cutoff
    }

    pub const fn terminal_epoch_ms(&self) -> u64 {
        self.terminal_epoch_ms
    }

    pub fn terminal(&self) -> &V5CanonicalTerminal {
        &self.terminal
    }

    pub const fn reserved_result_bytes(&self) -> u64 {
        self.reserved_result_bytes
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcknowledgedTombstoneReceipt {
    key: ReceiptKey,
    key_digest: ReceiptKeyDigest,
    terminal_digest: TerminalDigest,
    acknowledged_at_epoch_ms: u64,
    encoded_bytes: u64,
}

impl AcknowledgedTombstoneReceipt {
    pub fn new(
        key: ReceiptKey,
        key_digest: ReceiptKeyDigest,
        terminal_digest: TerminalDigest,
        acknowledged_at_epoch_ms: u64,
        encoded_bytes: u64,
    ) -> Result<Self, ReceiptLedgerError> {
        acknowledged_at_epoch_ms
            .checked_add(ACKNOWLEDGED_TOMBSTONE_TTL_MS)
            .ok_or(ReceiptLedgerError::TimestampOverflow)?;
        Ok(Self {
            key,
            key_digest,
            terminal_digest,
            acknowledged_at_epoch_ms,
            encoded_bytes,
        })
    }

    pub fn key(&self) -> &ReceiptKey {
        &self.key
    }

    pub fn key_digest(&self) -> &ReceiptKeyDigest {
        &self.key_digest
    }

    pub const fn terminal_digest(&self) -> &TerminalDigest {
        &self.terminal_digest
    }

    pub const fn acknowledged_at_epoch_ms(&self) -> u64 {
        self.acknowledged_at_epoch_ms
    }

    pub fn expires_at_epoch_ms(&self) -> u64 {
        self.acknowledged_at_epoch_ms + ACKNOWLEDGED_TOMBSTONE_TTL_MS
    }

    pub const fn encoded_bytes(&self) -> u64 {
        self.encoded_bytes
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskPromisedUnboundReceipt {
    record: ReceiptRecordHeader,
    task: ReceiptTaskProjection,
    cancel_requested: bool,
    reserved_result_bytes: u64,
}

impl TaskPromisedUnboundReceipt {
    pub fn new(
        record: ReceiptRecordHeader,
        task: ReceiptTaskProjection,
        cancel_requested: bool,
        reserved_result_bytes: u64,
    ) -> Result<Self, ReceiptLedgerError> {
        if task.task_id() != record.key.reserved_task_id()
            || task.invocation_id() != record.key.invocation_id()
        {
            return Err(ReceiptLedgerError::Corrupt(
                "promised Task projection contradicts its receipt identity",
            ));
        }
        Ok(Self {
            record,
            task,
            cancel_requested,
            reserved_result_bytes,
        })
    }

    pub fn key(&self) -> &ReceiptKey {
        &self.record.key
    }

    pub fn key_digest(&self) -> &ReceiptKeyDigest {
        &self.record.key_digest
    }

    pub fn task(&self) -> &ReceiptTaskProjection {
        &self.task
    }

    pub const fn cancel_requested(&self) -> bool {
        self.cancel_requested
    }

    pub const fn reserved_result_bytes(&self) -> u64 {
        self.reserved_result_bytes
    }

    pub const fn record_version(&self) -> ReceiptVersion {
        self.record.record_version
    }

    pub const fn mutation_sequence(&self) -> u64 {
        self.record.mutation_sequence
    }

    pub const fn encoded_bytes(&self) -> u64 {
        self.record.encoded_bytes
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskPromisedActorBoundReceipt {
    record: ReceiptRecordHeader,
    task: ReceiptTaskProjection,
    link: TaskLinkReference,
    cancel_requested: bool,
    reserved_result_bytes: u64,
}

impl TaskPromisedActorBoundReceipt {
    pub fn new(
        record: ReceiptRecordHeader,
        task: ReceiptTaskProjection,
        link: TaskLinkReference,
        cancel_requested: bool,
        reserved_result_bytes: u64,
    ) -> Result<Self, ReceiptLedgerError> {
        if task.task_id() != record.key.reserved_task_id()
            || task.invocation_id() != record.key.invocation_id()
            || link.identity.receipt_key_digest != record.key_digest
            || link.identity.task_id != task.task_id()
            || link.identity.invocation_id != task.invocation_id()
            || task_link_digest(&link.identity) != link.digest
        {
            return Err(ReceiptLedgerError::Corrupt(
                "actor-bound promised Task contradicts its receipt or link identity",
            ));
        }
        Ok(Self {
            record,
            task,
            link,
            cancel_requested,
            reserved_result_bytes,
        })
    }

    pub fn key(&self) -> &ReceiptKey {
        &self.record.key
    }

    pub fn key_digest(&self) -> &ReceiptKeyDigest {
        &self.record.key_digest
    }

    pub fn task(&self) -> &ReceiptTaskProjection {
        &self.task
    }

    pub fn link(&self) -> &TaskLinkReference {
        &self.link
    }

    pub fn workspace_identity_hash(&self) -> &SafeIdentityHash {
        self.link.workspace_identity_hash()
    }

    pub const fn cancel_requested(&self) -> bool {
        self.cancel_requested
    }

    pub const fn reserved_result_bytes(&self) -> u64 {
        self.reserved_result_bytes
    }

    pub const fn record_version(&self) -> ReceiptVersion {
        self.record.record_version
    }

    pub const fn mutation_sequence(&self) -> u64 {
        self.record.mutation_sequence
    }

    pub const fn encoded_bytes(&self) -> u64 {
        self.record.encoded_bytes
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskHandoffActorBoundReceipt {
    record: ReceiptRecordHeader,
    task: ReceiptTaskProjection,
    link: TaskLinkReference,
    phase: AttemptPhase,
    cancel_requested: bool,
    reserved_result_bytes: u64,
    terminal_stage: HandoffTerminalStage,
}

impl TaskHandoffActorBoundReceipt {
    pub fn new(
        record: ReceiptRecordHeader,
        task: ReceiptTaskProjection,
        link: TaskLinkReference,
        phase: AttemptPhase,
        cancel_requested: bool,
        reserved_result_bytes: u64,
        terminal_stage: HandoffTerminalStage,
    ) -> Result<Self, ReceiptLedgerError> {
        if task.task_id() != record.key.reserved_task_id()
            || task.invocation_id() != record.key.invocation_id()
            || link.identity.receipt_key_digest != record.key_digest
            || link.identity.task_id != task.task_id()
            || link.identity.invocation_id != task.invocation_id()
            || task_link_digest(&link.identity) != link.digest
        {
            return Err(ReceiptLedgerError::Corrupt(
                "actor-bound Task handoff contradicts its receipt or link identity",
            ));
        }
        if let HandoffTerminalStage::Staged {
            terminal_epoch_ms,
            terminal,
            certificate,
        } = &terminal_stage
        {
            if !certificate.matches_staged_terminal(
                &record.key,
                &record.key_digest,
                &link,
                *terminal_epoch_ms,
                terminal,
            ) {
                return Err(ReceiptLedgerError::Corrupt(
                    "staged handoff terminal contradicts its transfer certificate",
                ));
            }
        }
        Ok(Self {
            record,
            task,
            link,
            phase,
            cancel_requested,
            reserved_result_bytes,
            terminal_stage,
        })
    }

    pub fn key(&self) -> &ReceiptKey {
        &self.record.key
    }

    pub fn key_digest(&self) -> &ReceiptKeyDigest {
        &self.record.key_digest
    }

    pub fn task(&self) -> &ReceiptTaskProjection {
        &self.task
    }

    pub fn link(&self) -> &TaskLinkReference {
        &self.link
    }

    pub fn workspace_identity_hash(&self) -> &SafeIdentityHash {
        self.link.workspace_identity_hash()
    }

    pub const fn phase(&self) -> AttemptPhase {
        self.phase
    }

    pub const fn cancel_requested(&self) -> bool {
        self.cancel_requested
    }

    pub const fn reserved_result_bytes(&self) -> u64 {
        self.reserved_result_bytes
    }

    pub const fn terminal_stage(&self) -> &HandoffTerminalStage {
        &self.terminal_stage
    }

    pub const fn record_version(&self) -> ReceiptVersion {
        self.record.record_version
    }

    pub const fn mutation_sequence(&self) -> u64 {
        self.record.mutation_sequence
    }

    pub const fn encoded_bytes(&self) -> u64 {
        self.record.encoded_bytes
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TaskCancellationReceipt {
    PromisedUnbound(TaskPromisedUnboundReceipt),
    PromisedActorBound(TaskPromisedActorBoundReceipt),
    HandoffActorBound(TaskHandoffActorBoundReceipt),
    ReceiptOwnedActorBound(TaskReceiptOwnedActorBoundReceipt),
}

impl TaskCancellationReceipt {
    pub fn key(&self) -> &ReceiptKey {
        match self {
            Self::PromisedUnbound(receipt) => receipt.key(),
            Self::PromisedActorBound(receipt) => receipt.key(),
            Self::HandoffActorBound(receipt) => receipt.key(),
            Self::ReceiptOwnedActorBound(receipt) => receipt.key(),
        }
    }

    pub fn task(&self) -> &ReceiptTaskProjection {
        match self {
            Self::PromisedUnbound(receipt) => receipt.task(),
            Self::PromisedActorBound(receipt) => receipt.task(),
            Self::HandoffActorBound(receipt) => receipt.task(),
            Self::ReceiptOwnedActorBound(receipt) => receipt.task(),
        }
    }

    pub const fn cancel_requested(&self) -> bool {
        match self {
            Self::PromisedUnbound(receipt) => receipt.cancel_requested(),
            Self::PromisedActorBound(receipt) => receipt.cancel_requested(),
            Self::HandoffActorBound(receipt) => receipt.cancel_requested(),
            Self::ReceiptOwnedActorBound(receipt) => receipt.cancel_requested(),
        }
    }

    pub const fn reserved_result_bytes(&self) -> u64 {
        match self {
            Self::PromisedUnbound(receipt) => receipt.reserved_result_bytes(),
            Self::PromisedActorBound(receipt) => receipt.reserved_result_bytes(),
            Self::HandoffActorBound(receipt) => receipt.reserved_result_bytes(),
            Self::ReceiptOwnedActorBound(receipt) => receipt.reserved_result_bytes(),
        }
    }

    pub const fn record_version(&self) -> ReceiptVersion {
        match self {
            Self::PromisedUnbound(receipt) => receipt.record_version(),
            Self::PromisedActorBound(receipt) => receipt.record_version(),
            Self::HandoffActorBound(receipt) => receipt.record_version(),
            Self::ReceiptOwnedActorBound(receipt) => receipt.record_version(),
        }
    }

    pub const fn mutation_sequence(&self) -> u64 {
        match self {
            Self::PromisedUnbound(receipt) => receipt.mutation_sequence(),
            Self::PromisedActorBound(receipt) => receipt.mutation_sequence(),
            Self::HandoffActorBound(receipt) => receipt.mutation_sequence(),
            Self::ReceiptOwnedActorBound(receipt) => receipt.mutation_sequence(),
        }
    }

    pub const fn encoded_bytes(&self) -> u64 {
        match self {
            Self::PromisedUnbound(receipt) => receipt.encoded_bytes(),
            Self::PromisedActorBound(receipt) => receipt.encoded_bytes(),
            Self::HandoffActorBound(receipt) => receipt.encoded_bytes(),
            Self::ReceiptOwnedActorBound(receipt) => receipt.encoded_bytes(),
        }
    }

    pub fn into_receipt_state(self) -> ReceiptState {
        match self {
            Self::PromisedUnbound(receipt) => ReceiptState::TaskPromisedUnbound(receipt),
            Self::PromisedActorBound(receipt) => ReceiptState::TaskPromisedActorBound(receipt),
            Self::HandoffActorBound(receipt) => ReceiptState::TaskHandoffActorBound(receipt),
            Self::ReceiptOwnedActorBound(receipt) => {
                ReceiptState::TaskReceiptOwnedActorBound(receipt)
            }
        }
    }

    pub fn is_exact_cancel_successor_of(&self, expected: &Self) -> bool {
        if !self.cancel_requested()
            || expected.cancel_requested()
            || expected.record_version().checked_next() != Some(self.record_version())
        {
            return false;
        }
        match (self, expected) {
            (Self::PromisedUnbound(actual), Self::PromisedUnbound(expected)) => {
                actual.key() == expected.key()
                    && actual.key_digest() == expected.key_digest()
                    && actual.task() == expected.task()
                    && actual.encoded_bytes() + actual.reserved_result_bytes()
                        == expected.encoded_bytes() + expected.reserved_result_bytes()
            }
            (Self::PromisedActorBound(actual), Self::PromisedActorBound(expected)) => {
                actual.key() == expected.key()
                    && actual.key_digest() == expected.key_digest()
                    && actual.task() == expected.task()
                    && actual.link() == expected.link()
                    && actual.encoded_bytes() + actual.reserved_result_bytes()
                        == expected.encoded_bytes() + expected.reserved_result_bytes()
            }
            (Self::HandoffActorBound(actual), Self::HandoffActorBound(expected)) => {
                actual.key() == expected.key()
                    && actual.key_digest() == expected.key_digest()
                    && actual.task() == expected.task()
                    && actual.link() == expected.link()
                    && actual.phase() == expected.phase()
                    && actual.terminal_stage() == expected.terminal_stage()
                    && actual.encoded_bytes() + actual.reserved_result_bytes()
                        == expected.encoded_bytes() + expected.reserved_result_bytes()
            }
            (Self::ReceiptOwnedActorBound(actual), Self::ReceiptOwnedActorBound(expected)) => {
                actual.key() == expected.key()
                    && actual.key_digest() == expected.key_digest()
                    && actual.task() == expected.task()
                    && actual.link() == expected.link()
                    && actual.proven_link_capacity() == expected.proven_link_capacity()
                    && actual.encoded_bytes() + actual.reserved_result_bytes()
                        == expected.encoded_bytes() + expected.reserved_result_bytes()
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskReceiptOwnedActorBoundReceipt {
    record: ReceiptRecordHeader,
    task: ReceiptTaskProjection,
    link: TaskLinkReference,
    cancel_requested: bool,
    reserved_result_bytes: u64,
    proven_link_capacity: ProvenTaskLinkCapacity,
}

impl TaskReceiptOwnedActorBoundReceipt {
    pub fn new(
        record: ReceiptRecordHeader,
        task: ReceiptTaskProjection,
        link: TaskLinkReference,
        cancel_requested: bool,
        reserved_result_bytes: u64,
        proven_link_capacity: ProvenTaskLinkCapacity,
    ) -> Result<Self, ReceiptLedgerError> {
        if task.task_id() != record.key.reserved_task_id()
            || task.invocation_id() != record.key.invocation_id()
            || link.identity.receipt_key_digest != record.key_digest
            || link.identity.task_id != task.task_id()
            || link.identity.invocation_id != task.invocation_id()
            || task_link_digest(&link.identity) != link.digest
        {
            return Err(ReceiptLedgerError::Corrupt(
                "receipt-owned actor-bound Task contradicts its receipt or link identity",
            ));
        }
        match proven_link_capacity {
            ProvenTaskLinkCapacity::Count {
                observed_live_links,
                maximum_live_links,
            } if maximum_live_links == 0 || observed_live_links < maximum_live_links => {
                return Err(ReceiptLedgerError::Corrupt(
                    "receipt-owned Task count-capacity evidence is not exhausted",
                ));
            }
            ProvenTaskLinkCapacity::Bytes {
                required_link_bytes,
                available_link_bytes,
            } if required_link_bytes == 0 || required_link_bytes <= available_link_bytes => {
                return Err(ReceiptLedgerError::Corrupt(
                    "receipt-owned Task byte-capacity evidence is not exhausted",
                ));
            }
            _ => {}
        }
        Ok(Self {
            record,
            task,
            link,
            cancel_requested,
            reserved_result_bytes,
            proven_link_capacity,
        })
    }

    pub fn key(&self) -> &ReceiptKey {
        &self.record.key
    }

    pub fn key_digest(&self) -> &ReceiptKeyDigest {
        &self.record.key_digest
    }

    pub fn task(&self) -> &ReceiptTaskProjection {
        &self.task
    }

    pub fn link(&self) -> &TaskLinkReference {
        &self.link
    }

    pub const fn cancel_requested(&self) -> bool {
        self.cancel_requested
    }

    pub const fn reserved_result_bytes(&self) -> u64 {
        self.reserved_result_bytes
    }

    pub const fn proven_link_capacity(&self) -> &ProvenTaskLinkCapacity {
        &self.proven_link_capacity
    }

    pub const fn record_version(&self) -> ReceiptVersion {
        self.record.record_version
    }

    pub const fn mutation_sequence(&self) -> u64 {
        self.record.mutation_sequence
    }

    pub const fn encoded_bytes(&self) -> u64 {
        self.record.encoded_bytes
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskTerminalReceiptBackedReceipt {
    record: ReceiptRecordHeader,
    task: ReceiptTaskProjection,
    terminal_epoch_ms: u64,
    terminal: V5CanonicalTerminal,
    cancel_requested: bool,
    reserved_result_bytes: u64,
}

impl TaskTerminalReceiptBackedReceipt {
    pub fn new(
        record: ReceiptRecordHeader,
        task: ReceiptTaskProjection,
        terminal_epoch_ms: u64,
        terminal: V5CanonicalTerminal,
        cancel_requested: bool,
        reserved_result_bytes: u64,
    ) -> Result<Self, ReceiptLedgerError> {
        if task.task_id() != record.key.reserved_task_id()
            || task.invocation_id() != record.key.invocation_id()
            || task.updated_at_epoch_ms() != terminal_epoch_ms
        {
            return Err(ReceiptLedgerError::Corrupt(
                "receipt-backed Task projection contradicts its receipt identity or terminal epoch",
            ));
        }
        terminal_epoch_ms
            .checked_add(task.ttl_ms())
            .ok_or(ReceiptLedgerError::TimestampOverflow)?;
        Ok(Self {
            record,
            task,
            terminal_epoch_ms,
            terminal,
            cancel_requested,
            reserved_result_bytes,
        })
    }

    pub fn key(&self) -> &ReceiptKey {
        &self.record.key
    }

    pub fn key_digest(&self) -> &ReceiptKeyDigest {
        &self.record.key_digest
    }

    pub fn task(&self) -> &ReceiptTaskProjection {
        &self.task
    }

    pub const fn terminal_epoch_ms(&self) -> u64 {
        self.terminal_epoch_ms
    }

    pub fn terminal(&self) -> &V5CanonicalTerminal {
        &self.terminal
    }

    pub const fn cancel_requested(&self) -> bool {
        self.cancel_requested
    }

    pub fn expires_at_epoch_ms(&self) -> u64 {
        self.terminal_epoch_ms + self.task.ttl_ms()
    }

    pub const fn encoded_bytes(&self) -> u64 {
        self.record.encoded_bytes
    }

    pub const fn record_version(&self) -> ReceiptVersion {
        self.record.record_version
    }

    pub const fn mutation_sequence(&self) -> u64 {
        self.record.mutation_sequence
    }

    pub const fn reserved_result_bytes(&self) -> u64 {
        self.reserved_result_bytes
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskBoundReceipt {
    record: LifecycleLinkRecordHeader,
    task: ReceiptTaskProjection,
    task_record_version: u64,
    bind_epoch_ms: u64,
    phase: AttemptPhase,
}

impl TaskBoundReceipt {
    pub fn new(
        record: LifecycleLinkRecordHeader,
        task: ReceiptTaskProjection,
        task_record_version: u64,
        bind_epoch_ms: u64,
        phase: AttemptPhase,
    ) -> Result<Self, ReceiptLedgerError> {
        if task.task_id() != record.key.reserved_task_id()
            || task.invocation_id() != record.key.invocation_id()
            || task.task_id() != record.link.task_id()
            || task.invocation_id() != record.link.invocation_id()
            || task.version() != task_record_version
            || task_record_version == 0
            || bind_epoch_ms < task.created_at_epoch_ms()
        {
            return Err(ReceiptLedgerError::Corrupt(
                "TaskBound contradicts its exact receipt, link, Task version, or bind epoch",
            ));
        }
        Ok(Self {
            record,
            task,
            task_record_version,
            bind_epoch_ms,
            phase,
        })
    }

    pub fn key(&self) -> &ReceiptKey {
        self.record.key()
    }

    pub fn key_digest(&self) -> &ReceiptKeyDigest {
        self.record.key_digest()
    }

    pub fn link(&self) -> &TaskLinkReference {
        self.record.link()
    }

    pub fn task(&self) -> &ReceiptTaskProjection {
        &self.task
    }

    pub const fn task_record_version(&self) -> u64 {
        self.task_record_version
    }

    pub const fn bind_epoch_ms(&self) -> u64 {
        self.bind_epoch_ms
    }

    pub const fn phase(&self) -> AttemptPhase {
        self.phase
    }

    pub const fn lifecycle_link_version(&self) -> u64 {
        self.record.lifecycle_link_version()
    }

    pub const fn mutation_sequence(&self) -> u64 {
        self.record.mutation_sequence()
    }

    pub const fn encoded_bytes(&self) -> u64 {
        self.record.encoded_bytes()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskTerminalBoundReceipt {
    record: LifecycleLinkRecordHeader,
    task: ReceiptTaskProjection,
    task_record_version: u64,
    terminal_status: ClosedTerminalStatus,
    terminal_digest: TerminalDigest,
    terminal_epoch_ms: u64,
    expires_at_epoch_ms: u64,
}

impl TaskTerminalBoundReceipt {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        record: LifecycleLinkRecordHeader,
        task: ReceiptTaskProjection,
        task_record_version: u64,
        terminal_status: ClosedTerminalStatus,
        terminal_digest: TerminalDigest,
        terminal_epoch_ms: u64,
        expires_at_epoch_ms: u64,
    ) -> Result<Self, ReceiptLedgerError> {
        let expected_expiry = terminal_epoch_ms
            .checked_add(task.ttl_ms())
            .ok_or(ReceiptLedgerError::TimestampOverflow)?;
        if task.task_id() != record.key.reserved_task_id()
            || task.invocation_id() != record.key.invocation_id()
            || task.task_id() != record.link.task_id()
            || task.invocation_id() != record.link.invocation_id()
            || task.version() != task_record_version
            || task_record_version == 0
            || task.updated_at_epoch_ms() != terminal_epoch_ms
            || expires_at_epoch_ms != expected_expiry
        {
            return Err(ReceiptLedgerError::Corrupt(
                "TaskTerminalBound contradicts its exact identity, Task version, or terminal retention",
            ));
        }
        Ok(Self {
            record,
            task,
            task_record_version,
            terminal_status,
            terminal_digest,
            terminal_epoch_ms,
            expires_at_epoch_ms,
        })
    }

    pub fn key(&self) -> &ReceiptKey {
        self.record.key()
    }

    pub fn key_digest(&self) -> &ReceiptKeyDigest {
        self.record.key_digest()
    }

    pub fn link(&self) -> &TaskLinkReference {
        self.record.link()
    }

    pub fn task(&self) -> &ReceiptTaskProjection {
        &self.task
    }

    pub const fn task_record_version(&self) -> u64 {
        self.task_record_version
    }

    pub const fn terminal_status(&self) -> ClosedTerminalStatus {
        self.terminal_status
    }

    pub fn terminal_digest(&self) -> &TerminalDigest {
        &self.terminal_digest
    }

    pub const fn terminal_epoch_ms(&self) -> u64 {
        self.terminal_epoch_ms
    }

    pub const fn expires_at_epoch_ms(&self) -> u64 {
        self.expires_at_epoch_ms
    }

    pub const fn lifecycle_link_version(&self) -> u64 {
        self.record.lifecycle_link_version()
    }

    pub const fn mutation_sequence(&self) -> u64 {
        self.record.mutation_sequence()
    }

    pub const fn encoded_bytes(&self) -> u64 {
        self.record.encoded_bytes()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRetirementPendingReceipt {
    record: LifecycleLinkRecordHeader,
    task: ReceiptTaskProjection,
    expected_terminal_task_version: u64,
    terminal_status: ClosedTerminalStatus,
    terminal_digest: TerminalDigest,
    terminal_epoch_ms: u64,
    expires_at_epoch_ms: u64,
    retained_link_bytes: u64,
    retained_dual_id_accounting: RetainedDualIdAccounting,
}

impl TaskRetirementPendingReceipt {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        record: LifecycleLinkRecordHeader,
        task: ReceiptTaskProjection,
        expected_terminal_task_version: u64,
        terminal_status: ClosedTerminalStatus,
        terminal_digest: TerminalDigest,
        terminal_epoch_ms: u64,
        expires_at_epoch_ms: u64,
        retained_link_bytes: u64,
        retained_dual_id_accounting: RetainedDualIdAccounting,
    ) -> Result<Self, ReceiptLedgerError> {
        let expected_expiry = terminal_epoch_ms
            .checked_add(task.ttl_ms())
            .ok_or(ReceiptLedgerError::TimestampOverflow)?;
        if task.task_id() != record.key.reserved_task_id()
            || task.invocation_id() != record.key.invocation_id()
            || task.task_id() != record.link.task_id()
            || task.invocation_id() != record.link.invocation_id()
            || task.version() != expected_terminal_task_version
            || expected_terminal_task_version == 0
            || task.updated_at_epoch_ms() != terminal_epoch_ms
            || expires_at_epoch_ms != expected_expiry
            || retained_link_bytes == 0
        {
            return Err(ReceiptLedgerError::Corrupt(
                "TaskRetirementPending contradicts its exact terminal Task or retained accounting",
            ));
        }
        Ok(Self {
            record,
            task,
            expected_terminal_task_version,
            terminal_status,
            terminal_digest,
            terminal_epoch_ms,
            expires_at_epoch_ms,
            retained_link_bytes,
            retained_dual_id_accounting,
        })
    }

    pub fn key(&self) -> &ReceiptKey {
        self.record.key()
    }

    pub fn key_digest(&self) -> &ReceiptKeyDigest {
        self.record.key_digest()
    }

    pub fn link(&self) -> &TaskLinkReference {
        self.record.link()
    }

    pub fn task(&self) -> &ReceiptTaskProjection {
        &self.task
    }

    pub const fn expected_terminal_task_version(&self) -> u64 {
        self.expected_terminal_task_version
    }

    pub const fn terminal_status(&self) -> ClosedTerminalStatus {
        self.terminal_status
    }

    pub fn terminal_digest(&self) -> &TerminalDigest {
        &self.terminal_digest
    }

    pub const fn terminal_epoch_ms(&self) -> u64 {
        self.terminal_epoch_ms
    }

    pub const fn expires_at_epoch_ms(&self) -> u64 {
        self.expires_at_epoch_ms
    }

    pub const fn retained_link_bytes(&self) -> u64 {
        self.retained_link_bytes
    }

    pub const fn retained_dual_id_accounting(&self) -> &RetainedDualIdAccounting {
        &self.retained_dual_id_accounting
    }

    pub const fn lifecycle_link_version(&self) -> u64 {
        self.record.lifecycle_link_version()
    }

    pub const fn mutation_sequence(&self) -> u64 {
        self.record.mutation_sequence()
    }

    pub const fn encoded_bytes(&self) -> u64 {
        self.record.encoded_bytes()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ReceiptState {
    CancelReserved(CancelReservedReceipt),
    Reserved(ReservedReceipt),
    DirectTerminalUnacked(DirectTerminalUnackedReceipt),
    AcknowledgedTombstone(AcknowledgedTombstoneReceipt),
    TaskPromisedUnbound(TaskPromisedUnboundReceipt),
    TaskPromisedActorBound(TaskPromisedActorBoundReceipt),
    TaskHandoffActorBound(TaskHandoffActorBoundReceipt),
    TaskReceiptOwnedActorBound(TaskReceiptOwnedActorBoundReceipt),
    TaskTerminalReceiptBacked(TaskTerminalReceiptBackedReceipt),
    TaskBound(TaskBoundReceipt),
    TaskTerminalBound(TaskTerminalBoundReceipt),
    TaskRetirementPending(TaskRetirementPendingReceipt),
}

impl ReceiptState {
    pub const fn kind(&self) -> ReceiptStateKind {
        match self {
            Self::CancelReserved(_) => ReceiptStateKind::CancelReserved,
            Self::Reserved(receipt) => match receipt.phase() {
                ReservedPhase::Unbound => ReceiptStateKind::ReservedUnbound,
                ReservedPhase::ActorBound { .. } => ReceiptStateKind::ReservedActorBound,
                ReservedPhase::Begun { .. } => ReceiptStateKind::ReservedBegun,
            },
            Self::DirectTerminalUnacked(_) => ReceiptStateKind::DirectTerminalUnacked,
            Self::AcknowledgedTombstone(_) => ReceiptStateKind::AcknowledgedTombstone,
            Self::TaskPromisedUnbound(_) => ReceiptStateKind::TaskPromisedUnbound,
            Self::TaskPromisedActorBound(_) => ReceiptStateKind::TaskPromisedActorBound,
            Self::TaskHandoffActorBound(receipt) => match receipt.phase {
                AttemptPhase::NotBegun => ReceiptStateKind::TaskHandoffActorBoundNotBegun,
                AttemptPhase::Begun => ReceiptStateKind::TaskHandoffActorBoundBegun,
            },
            Self::TaskReceiptOwnedActorBound(_) => ReceiptStateKind::TaskReceiptOwnedActorBound,
            Self::TaskTerminalReceiptBacked(_) => ReceiptStateKind::TaskTerminalReceiptBacked,
            Self::TaskBound(receipt) => match receipt.phase {
                AttemptPhase::NotBegun => ReceiptStateKind::TaskBoundNotBegun,
                AttemptPhase::Begun => ReceiptStateKind::TaskBoundBegun,
            },
            Self::TaskTerminalBound(_) => ReceiptStateKind::TaskTerminalBound,
            Self::TaskRetirementPending(_) => ReceiptStateKind::TaskRetirementPending,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ReserveOutcome {
    Created(ReservedReceipt),
    ExistingExact(ReceiptState),
}

/// Closed result of the pre-submit cancellation reservation transition.
///
/// The two reservation variants preserve whether this call performed the
/// durable write. A pre-existing non-reservation winner is returned in full so
/// an unacked direct terminal keeps its canonical payload and exact metadata.
#[derive(Debug, Clone, PartialEq)]
pub enum CancelResolution {
    NewlyReserved(CancelReservedReceipt),
    ExistingExact(CancelReservedReceipt),
    ExistingWinner(Box<ReceiptState>),
}

impl ReserveOutcome {
    pub fn reservation(&self) -> Option<&ReservedReceipt> {
        match self {
            Self::Created(reservation) => Some(reservation),
            Self::ExistingExact(ReceiptState::Reserved(reservation)) => Some(reservation),
            Self::ExistingExact(_) => None,
        }
    }

    pub fn into_reservation(self) -> Result<ReservedReceipt, Box<ReceiptState>> {
        match self {
            Self::Created(reservation) => Ok(reservation),
            Self::ExistingExact(ReceiptState::Reserved(reservation)) => Ok(reservation),
            Self::ExistingExact(state) => Err(Box::new(state)),
        }
    }

    pub fn into_state(self) -> ReceiptState {
        match self {
            Self::Created(reservation) => ReceiptState::Reserved(reservation),
            Self::ExistingExact(state) => state,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskLinkIdentity {
    receipt_key_digest: ReceiptKeyDigest,
    task_id: TaskId,
    invocation_id: InvocationId,
    workspace_identity_hash: SafeIdentityHash,
}

impl TaskLinkIdentity {
    pub fn new(
        receipt_key_digest: ReceiptKeyDigest,
        task_id: TaskId,
        invocation_id: InvocationId,
        workspace_identity_hash: SafeIdentityHash,
    ) -> Self {
        Self {
            receipt_key_digest,
            task_id,
            invocation_id,
            workspace_identity_hash,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ReceiptTerminalOutcome {
    Completed { result: Box<DomainResult> },
    Failed { reason: V5SafeFailureReason },
    Cancelled,
}

impl<'de> Deserialize<'de> for ReceiptTerminalOutcome {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum StrictTerminalOutcome {
            Completed(StrictCompleted),
            Failed(StrictFailed),
            Cancelled(StrictCancelled),
        }

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct StrictCompleted {
            status: CompletedStatus,
            result: Box<DomainResult>,
        }

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct StrictFailed {
            status: FailedStatus,
            reason: V5SafeFailureReason,
        }

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct StrictCancelled {
            status: CancelledStatus,
        }

        #[derive(Deserialize)]
        enum CompletedStatus {
            #[serde(rename = "completed")]
            Completed,
        }

        #[derive(Deserialize)]
        enum FailedStatus {
            #[serde(rename = "failed")]
            Failed,
        }

        #[derive(Deserialize)]
        enum CancelledStatus {
            #[serde(rename = "cancelled")]
            Cancelled,
        }

        match StrictTerminalOutcome::deserialize(deserializer)? {
            StrictTerminalOutcome::Completed(StrictCompleted { status, result }) => {
                let CompletedStatus::Completed = status;
                Ok(Self::Completed { result })
            }
            StrictTerminalOutcome::Failed(StrictFailed { status, reason }) => {
                let FailedStatus::Failed = status;
                Ok(Self::Failed { reason })
            }
            StrictTerminalOutcome::Cancelled(StrictCancelled { status }) => {
                let CancelledStatus::Cancelled = status;
                Ok(Self::Cancelled)
            }
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct V5CanonicalTerminal {
    outcome: Arc<ReceiptTerminalOutcome>,
    payload: Arc<[u8]>,
    digest: TerminalDigest,
}

impl fmt::Debug for V5CanonicalTerminal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let outcome = match self.outcome.as_ref() {
            ReceiptTerminalOutcome::Completed { .. } => "completed",
            ReceiptTerminalOutcome::Failed { .. } => "failed",
            ReceiptTerminalOutcome::Cancelled => "cancelled",
        };
        formatter
            .debug_struct("V5CanonicalTerminal")
            .field("outcome", &outcome)
            .field("payload_bytes", &self.payload.len())
            .field("digest", &self.digest)
            .finish()
    }
}

impl V5CanonicalTerminal {
    pub fn outcome(&self) -> &ReceiptTerminalOutcome {
        &self.outcome
    }

    pub fn payload(&self) -> &[u8] {
        &self.payload
    }

    pub fn digest(&self) -> &TerminalDigest {
        &self.digest
    }

    pub fn outcome_shared(&self) -> Arc<ReceiptTerminalOutcome> {
        Arc::clone(&self.outcome)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptTerminalBinding {
    key: ReceiptKey,
    key_digest: ReceiptKeyDigest,
    expected_version: ReceiptVersion,
    committed_version: ReceiptVersion,
    mutation_sequence: u64,
    original_cutoff: OriginalCutoffDescriptor,
    terminal_epoch_ms: u64,
    terminal_digest: TerminalDigest,
}

impl ReceiptTerminalBinding {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        key: ReceiptKey,
        key_digest: ReceiptKeyDigest,
        expected_version: ReceiptVersion,
        committed_version: ReceiptVersion,
        mutation_sequence: u64,
        original_cutoff: OriginalCutoffDescriptor,
        terminal_epoch_ms: u64,
        terminal_digest: TerminalDigest,
    ) -> Self {
        Self {
            key,
            key_digest,
            expected_version,
            committed_version,
            mutation_sequence,
            original_cutoff,
            terminal_epoch_ms,
            terminal_digest,
        }
    }

    pub fn key(&self) -> &ReceiptKey {
        &self.key
    }

    pub fn key_digest(&self) -> &ReceiptKeyDigest {
        &self.key_digest
    }

    pub const fn expected_version(&self) -> ReceiptVersion {
        self.expected_version
    }

    pub const fn committed_version(&self) -> ReceiptVersion {
        self.committed_version
    }

    pub const fn mutation_sequence(&self) -> u64 {
        self.mutation_sequence
    }

    pub const fn original_cutoff(&self) -> OriginalCutoffDescriptor {
        self.original_cutoff
    }

    pub const fn terminal_epoch_ms(&self) -> u64 {
        self.terminal_epoch_ms
    }

    pub fn terminal_digest(&self) -> &TerminalDigest {
        &self.terminal_digest
    }
}

pub struct PreparedReceiptRecord {
    binding: ReceiptTerminalBinding,
    bytes: Box<[u8]>,
    encoded_bytes: u64,
    reserved_result_bytes: u64,
    sha256: ArtifactSha256,
    terminal: V5CanonicalTerminal,
}

impl fmt::Debug for PreparedReceiptRecord {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PreparedReceiptRecord")
            .field("binding", &self.binding)
            .field("encoded_bytes", &self.encoded_bytes)
            .field("reserved_result_bytes", &self.reserved_result_bytes)
            .field("sha256", &self.sha256)
            .field("terminal", &self.terminal)
            .finish()
    }
}

impl PreparedReceiptRecord {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        binding: ReceiptTerminalBinding,
        bytes: Box<[u8]>,
        encoded_bytes: u64,
        reserved_result_bytes: u64,
        sha256: ArtifactSha256,
        terminal: V5CanonicalTerminal,
    ) -> Self {
        Self {
            binding,
            bytes,
            encoded_bytes,
            reserved_result_bytes,
            sha256,
            terminal,
        }
    }

    pub fn binding(&self) -> &ReceiptTerminalBinding {
        &self.binding
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub const fn encoded_bytes(&self) -> u64 {
        self.encoded_bytes
    }

    pub const fn reserved_result_bytes(&self) -> u64 {
        self.reserved_result_bytes
    }

    pub fn sha256(&self) -> &ArtifactSha256 {
        &self.sha256
    }

    pub fn terminal(&self) -> &V5CanonicalTerminal {
        &self.terminal
    }
}

pub struct PreparedWireFrame {
    binding: ReceiptTerminalBinding,
    jsonl: Box<[u8]>,
    encoded_bytes: u64,
    sha256: ArtifactSha256,
}

impl fmt::Debug for PreparedWireFrame {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PreparedWireFrame")
            .field("binding", &self.binding)
            .field("encoded_bytes", &self.encoded_bytes)
            .field("sha256", &self.sha256)
            .finish()
    }
}

impl PreparedWireFrame {
    pub(crate) fn new(
        binding: ReceiptTerminalBinding,
        jsonl: Box<[u8]>,
        encoded_bytes: u64,
        sha256: ArtifactSha256,
    ) -> Self {
        Self {
            binding,
            jsonl,
            encoded_bytes,
            sha256,
        }
    }

    pub fn binding(&self) -> &ReceiptTerminalBinding {
        &self.binding
    }

    pub fn jsonl(&self) -> &[u8] {
        &self.jsonl
    }

    pub const fn encoded_bytes(&self) -> u64 {
        self.encoded_bytes
    }

    pub fn sha256(&self) -> &ArtifactSha256 {
        &self.sha256
    }

    pub fn into_jsonl(self) -> Box<[u8]> {
        self.jsonl
    }
}

pub struct PreparedReceiptTerminalPublication {
    record: PreparedReceiptRecord,
    wire_frame: PreparedWireFrame,
}

impl fmt::Debug for PreparedReceiptTerminalPublication {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PreparedReceiptTerminalPublication")
            .field("binding", self.record.binding())
            .field("record_encoded_bytes", &self.record.encoded_bytes())
            .field("record_sha256", self.record.sha256())
            .field("wire_encoded_bytes", &self.wire_frame.encoded_bytes())
            .field("wire_sha256", self.wire_frame.sha256())
            .finish()
    }
}

impl PreparedReceiptTerminalPublication {
    pub(crate) fn new(record: PreparedReceiptRecord, wire_frame: PreparedWireFrame) -> Self {
        Self { record, wire_frame }
    }

    pub fn record(&self) -> &PreparedReceiptRecord {
        &self.record
    }

    pub fn wire_frame(&self) -> &PreparedWireFrame {
        &self.wire_frame
    }

    pub fn into_parts(self) -> (PreparedReceiptRecord, PreparedWireFrame) {
        (self.record, self.wire_frame)
    }
}

#[derive(Debug)]
pub struct CommittedDirectPublication {
    receipt: DirectTerminalUnackedReceipt,
    wire_frame: PreparedWireFrame,
    prepared_record: Option<PreparedReceiptRecord>,
}

impl CommittedDirectPublication {
    pub fn new(receipt: DirectTerminalUnackedReceipt, wire_frame: PreparedWireFrame) -> Self {
        Self {
            receipt,
            wire_frame,
            prepared_record: None,
        }
    }

    pub fn with_prepared_record(
        receipt: DirectTerminalUnackedReceipt,
        wire_frame: PreparedWireFrame,
        prepared_record: PreparedReceiptRecord,
    ) -> Self {
        Self {
            receipt,
            wire_frame,
            prepared_record: Some(prepared_record),
        }
    }

    pub fn receipt(&self) -> &DirectTerminalUnackedReceipt {
        &self.receipt
    }

    pub fn wire_frame(&self) -> &PreparedWireFrame {
        &self.wire_frame
    }

    pub fn prepared_record(&self) -> Option<&PreparedReceiptRecord> {
        self.prepared_record.as_ref()
    }

    pub fn into_parts(self) -> (DirectTerminalUnackedReceipt, PreparedWireFrame) {
        (self.receipt, self.wire_frame)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestScopeHashError {
    Empty,
    ControlCharacter,
    TooLong,
}

impl fmt::Display for RequestScopeHashError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Empty => "request scope must not be empty",
            Self::ControlCharacter => "request scope must not contain control characters",
            Self::TooLong => "request scope exceeds the byte limit",
        })
    }
}

impl std::error::Error for RequestScopeHashError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanonicalTerminalError {
    ResultTooLarge,
    Serialization,
}

impl fmt::Display for CanonicalTerminalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::ResultTooLarge => "canonical DomainResult exceeds the byte limit",
            Self::Serialization => "canonical terminal serialization failed",
        })
    }
}

impl std::error::Error for CanonicalTerminalError {}

fn update_framed(digest: &mut Sha256, bytes: &[u8]) {
    let length = u32::try_from(bytes.len()).expect("bounded identity component fits in u32");
    digest.update(length.to_be_bytes());
    digest.update(bytes);
}

fn normalized_arguments_hash_text(hash: &NormalizedArgumentsHash) -> String {
    match serde_json::to_value(hash).expect("normalized digest serialization cannot fail") {
        serde_json::Value::String(encoded) => encoded,
        _ => unreachable!("normalized digest serializes as a string"),
    }
}

pub fn request_scope_hash(workspace_hint: &str) -> Result<RequestScopeHash, RequestScopeHashError> {
    if workspace_hint.is_empty() {
        return Err(RequestScopeHashError::Empty);
    }
    if workspace_hint.chars().any(char::is_control) {
        return Err(RequestScopeHashError::ControlCharacter);
    }
    if workspace_hint.len() > MAX_REQUEST_SCOPE_BYTES {
        return Err(RequestScopeHashError::TooLong);
    }

    let mut digest = Sha256::new();
    digest.update(REQUEST_SCOPE_DOMAIN);
    update_framed(&mut digest, workspace_hint.as_bytes());
    Ok(RequestScopeHash::from_digest_bytes(
        digest.finalize().into(),
    ))
}

pub fn receipt_key_digest(key: &ReceiptKey) -> ReceiptKeyDigest {
    let invocation_id = key.invocation_id.to_string();
    let reserved_task_id = key.reserved_task_id.to_string();
    let normalized_arguments_hash = normalized_arguments_hash_text(&key.normalized_arguments_hash);
    let mut digest = Sha256::new();
    digest.update(RECEIPT_KEY_DOMAIN);
    for component in [
        invocation_id.as_bytes(),
        reserved_task_id.as_bytes(),
        key.core_identity_digest.as_str().as_bytes(),
        key.tool.wire_name().as_bytes(),
        normalized_arguments_hash.as_bytes(),
        key.request_scope_hash.as_str().as_bytes(),
    ] {
        update_framed(&mut digest, component);
    }
    ReceiptKeyDigest::from_digest_bytes(digest.finalize().into())
}

pub fn task_link_digest(identity: &TaskLinkIdentity) -> TaskLinkDigest {
    let task_id = identity.task_id.to_string();
    let invocation_id = identity.invocation_id.to_string();
    let mut digest = Sha256::new();
    digest.update(TASK_LINK_DOMAIN);
    for component in [
        identity.receipt_key_digest.as_str().as_bytes(),
        task_id.as_bytes(),
        invocation_id.as_bytes(),
        identity.workspace_identity_hash.as_str().as_bytes(),
    ] {
        update_framed(&mut digest, component);
    }
    TaskLinkDigest::from_digest_bytes(digest.finalize().into())
}

pub fn canonical_v5_terminal(
    outcome: &ReceiptTerminalOutcome,
    max_supported_body_response_bytes: usize,
) -> Result<V5CanonicalTerminal, CanonicalTerminalError> {
    if let ReceiptTerminalOutcome::Completed { result } = outcome {
        use unica_execution_contract::result_size::CanonicalResultSizeError;
        unica_execution_contract::result_delivery::validate_result_delivery(
            result,
            max_supported_body_response_bytes,
        )
        .map_err(|error| match error {
            CanonicalResultSizeError::TooLarge => CanonicalTerminalError::ResultTooLarge,
            CanonicalResultSizeError::Serialization => CanonicalTerminalError::Serialization,
            CanonicalResultSizeError::Checkpoint(never) => match never {},
        })?;
    }
    canonical_v5_terminal_from_shared(Arc::new(outcome.clone()))
}

/// New control outcomes have no DomainResult and require no Body policy.
///
/// ```compile_fail
/// use unica_execution::receipt_ledger::{canonical_cancelled_terminal, ReceiptTerminalOutcome};
/// use unica_execution_contract::invocation::DomainResult;
/// canonical_cancelled_terminal(ReceiptTerminalOutcome::Completed {
///     result: Box::new(DomainResult::success("a result needs admission")),
/// });
/// ```
pub fn canonical_cancelled_terminal() -> Result<V5CanonicalTerminal, CanonicalTerminalError> {
    canonical_v5_terminal_from_shared(Arc::new(ReceiptTerminalOutcome::Cancelled))
}

/// ```compile_fail
/// use unica_execution::receipt_ledger::{canonical_failed_terminal, ReceiptTerminalOutcome};
/// use unica_execution_contract::invocation::DomainResult;
/// canonical_failed_terminal(ReceiptTerminalOutcome::Completed {
///     result: Box::new(DomainResult::success("a result needs admission")),
/// });
/// ```
pub fn canonical_failed_terminal(
    reason: V5SafeFailureReason,
) -> Result<V5CanonicalTerminal, CanonicalTerminalError> {
    canonical_v5_terminal_from_shared(Arc::new(ReceiptTerminalOutcome::Failed { reason }))
}

/// Результат, который не помещается в доставку, заменяется отказом
/// `result_too_large` с фактическим размером и пределом: вызывающий видит,
/// сколько не поместилось, а не голый код сбоя. Сам результат не сохраняется.
/// Закрытый сбой остаётся только для исхода без результата и для отказа,
/// который сам не поместился бы.
pub fn canonical_oversized_terminal(
    outcome: &ReceiptTerminalOutcome,
    max_supported_body_response_bytes: usize,
) -> Result<V5CanonicalTerminal, CanonicalTerminalError> {
    use unica_execution_contract::result_delivery::MAX_ERROR_DIAGNOSTIC_TEXT_BYTES;
    let ReceiptTerminalOutcome::Completed { result } = outcome else {
        return canonical_failed_terminal(V5SafeFailureReason::ResultTooLarge);
    };
    let result_bytes = serialized_len(result)?;
    let message = if result_bytes > MAX_CANONICAL_RESULT_BYTES {
        format!(
            "result of {result_bytes} bytes exceeds the {MAX_CANONICAL_RESULT_BYTES}-byte result limit; ask for a narrower address or a smaller page"
        )
    } else {
        format!(
            "result of {result_bytes} bytes fits the {MAX_CANONICAL_RESULT_BYTES}-byte result limit, but its delivery with the text recovery blocks does not; ask for a narrower address"
        )
    };
    // Адрес повторяется в отказе, только пока он сам не раздувает отказ.
    let at = result
        .at
        .as_ref()
        .filter(|at| at.len() <= MAX_ERROR_DIAGNOSTIC_TEXT_BYTES)
        .cloned();
    let mut refusal =
        DomainResult::canonical_rejection(at, unica_refusal::RefusalCode::ResultTooLarge, message);
    refusal.data = Some(serde_json::json!({
        "resultBytes": result_bytes,
        "limitBytes": MAX_CANONICAL_RESULT_BYTES,
    }));
    match canonical_v5_terminal(
        &ReceiptTerminalOutcome::Completed {
            result: Box::new(refusal),
        },
        max_supported_body_response_bytes,
    ) {
        Err(CanonicalTerminalError::ResultTooLarge) => {
            canonical_failed_terminal(V5SafeFailureReason::ResultTooLarge)
        }
        terminal => terminal,
    }
}

/// Точная длина канонической сериализации без её удержания в памяти.
fn serialized_len(result: &DomainResult) -> Result<usize, CanonicalTerminalError> {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
            self.0 += buffer.len();
            Ok(buffer.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, result)
        .map_err(|_| CanonicalTerminalError::Serialization)?;
    Ok(counter.0)
}

pub fn canonical_v5_terminal_from_shared(
    outcome: Arc<ReceiptTerminalOutcome>,
) -> Result<V5CanonicalTerminal, CanonicalTerminalError> {
    let payload = match outcome.as_ref() {
        ReceiptTerminalOutcome::Completed { result } => {
            let result =
                serde_json::to_vec(result).map_err(|_| CanonicalTerminalError::Serialization)?;
            if result.len() > MAX_CANONICAL_RESULT_BYTES {
                return Err(CanonicalTerminalError::ResultTooLarge);
            }
            let mut payload = Vec::with_capacity(result.len() + 33);
            payload.extend_from_slice(br#"{"status":"completed","result":"#);
            payload.extend_from_slice(&result);
            payload.push(b'}');
            payload
        }
        ReceiptTerminalOutcome::Failed { reason } => {
            format!(r#"{{"status":"failed","reason":"{}"}}"#, reason.wire_name()).into_bytes()
        }
        ReceiptTerminalOutcome::Cancelled => br#"{"status":"cancelled"}"#.to_vec(),
    };

    let mut digest = Sha256::new();
    digest.update(TERMINAL_OUTCOME_DOMAIN);
    update_framed(&mut digest, &payload);
    Ok(V5CanonicalTerminal {
        outcome,
        payload: payload.into(),
        digest: TerminalDigest::from_digest_bytes(digest.finalize().into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::str::FromStr;
    use unica_execution_contract::invocation::{
        DomainResult, InvocationId, NormalizedArgumentsHash, SafeIdentityHash, TaskId,
    };

    const INVOCATION_ID: &str = "123e4567-e89b-42d3-a456-426614174000";
    const RESERVED_TASK_ID: &str = "123e4567-e89b-42d3-b456-426614174001";

    fn frozen_receipt_key() -> ReceiptKey {
        ReceiptKey::new(
            InvocationId::from_str(INVOCATION_ID).expect("canonical invocation id"),
            TaskId::from_str(RESERVED_TASK_ID).expect("canonical reserved task id"),
            RequestIdentity::new(
                CoreIdentityDigest::from_str(&"00".repeat(32)).expect("core digest"),
                V5ToolIdentity::View,
                NormalizedArgumentsHash::from_sha256([0x11; 32]),
                request_scope_hash("workspace-a").expect("request scope"),
            ),
        )
    }

    #[test]
    fn request_scope_hash_matches_frozen_exact_utf8_vector() {
        let digest = request_scope_hash("workspace-a").expect("valid request scope");

        assert_eq!(
            digest.as_str(),
            "9f7a5a77bb6eb469cd20147a9aeee9d9769a8372f587bd89635d15684ee02b39"
        );
        assert_ne!(
            request_scope_hash(" workspace-a")
                .expect("leading space is exact input")
                .as_str(),
            digest.as_str()
        );
        assert_ne!(
            request_scope_hash("Workspace-a")
                .expect("case is exact input")
                .as_str(),
            digest.as_str()
        );
    }

    #[test]
    fn request_scope_hash_rejects_non_text_and_oversized_scope() {
        assert_eq!(request_scope_hash(""), Err(RequestScopeHashError::Empty));
        assert_eq!(
            request_scope_hash("workspace\nchild"),
            Err(RequestScopeHashError::ControlCharacter)
        );
        assert_eq!(
            request_scope_hash(&"x".repeat(MAX_REQUEST_SCOPE_BYTES + 1)),
            Err(RequestScopeHashError::TooLong)
        );
    }

    #[test]
    fn checked_digest_types_reject_noncanonical_hex() {
        macro_rules! assert_checked_digest {
            ($digest:ty) => {{
                assert!(<$digest>::from_str(&"a".repeat(64)).is_ok());
                assert!(<$digest>::from_str(&"A".repeat(64)).is_err());
                assert!(<$digest>::from_str(&"a".repeat(63)).is_err());
                assert!(serde_json::from_value::<$digest>(json!("g".repeat(64))).is_err());
            }};
        }

        assert_checked_digest!(CoreIdentityDigest);
        assert_checked_digest!(RequestScopeHash);
        assert_checked_digest!(ReceiptKeyDigest);
        assert_checked_digest!(TaskLinkDigest);
        assert_checked_digest!(TerminalDigest);
        assert_checked_digest!(ArtifactSha256);
    }

    #[test]
    fn receipt_key_digest_matches_frozen_six_component_vector() {
        let key = frozen_receipt_key();

        assert_eq!(
            receipt_key_digest(&key).as_str(),
            "9d8f104e7dfb2f4827a24d4b41aefe6c6704bf31bd3df191d84f9893071db549"
        );
    }

    #[test]
    fn receipt_key_serde_is_flat_strict_and_exact() {
        let key = frozen_receipt_key();
        let encoded = serde_json::to_value(&key).expect("receipt key serialization");

        assert_eq!(
            encoded,
            json!({
                "invocationId": INVOCATION_ID,
                "reservedTaskId": RESERVED_TASK_ID,
                "coreIdentityDigest": "00".repeat(32),
                "tool": "unica.view",
                "normalizedArgumentsHash": "11".repeat(32),
                "requestScopeHash": "9f7a5a77bb6eb469cd20147a9aeee9d9769a8372f587bd89635d15684ee02b39"
            })
        );
        assert_eq!(
            serde_json::from_value::<ReceiptKey>(encoded).expect("strict receipt key decode"),
            key
        );
        assert!(serde_json::from_value::<ReceiptKey>(json!({
            "invocationId": INVOCATION_ID,
            "reservedTaskId": RESERVED_TASK_ID,
            "coreIdentityDigest": "00".repeat(32),
            "tool": "unica.view",
            "normalizedArgumentsHash": "11".repeat(32),
            "requestScopeHash": "22".repeat(32),
            "unknown": true
        }))
        .is_err());
    }

    #[test]
    fn every_receipt_key_component_changes_the_digest() {
        let baseline = frozen_receipt_key();
        let baseline_digest = receipt_key_digest(&baseline);
        let alternatives = [
            ReceiptKey::new(
                InvocationId::from_str("123e4567-e89b-42d3-a456-426614174002")
                    .expect("alternate invocation id"),
                baseline.reserved_task_id(),
                baseline.request_identity(),
            ),
            ReceiptKey::new(
                baseline.invocation_id(),
                TaskId::from_str("123e4567-e89b-42d3-b456-426614174003")
                    .expect("alternate reserved task id"),
                baseline.request_identity(),
            ),
            ReceiptKey::new(
                baseline.invocation_id(),
                baseline.reserved_task_id(),
                RequestIdentity::new(
                    CoreIdentityDigest::from_str(&"22".repeat(32)).expect("alternate core"),
                    baseline.tool(),
                    baseline.normalized_arguments_hash().clone(),
                    baseline.request_scope_hash().clone(),
                ),
            ),
            ReceiptKey::new(
                baseline.invocation_id(),
                baseline.reserved_task_id(),
                RequestIdentity::new(
                    baseline.core_identity_digest().clone(),
                    V5ToolIdentity::Resolve,
                    baseline.normalized_arguments_hash().clone(),
                    baseline.request_scope_hash().clone(),
                ),
            ),
            ReceiptKey::new(
                baseline.invocation_id(),
                baseline.reserved_task_id(),
                RequestIdentity::new(
                    baseline.core_identity_digest().clone(),
                    baseline.tool(),
                    NormalizedArgumentsHash::from_sha256([0x33; 32]),
                    baseline.request_scope_hash().clone(),
                ),
            ),
            ReceiptKey::new(
                baseline.invocation_id(),
                baseline.reserved_task_id(),
                RequestIdentity::new(
                    baseline.core_identity_digest().clone(),
                    baseline.tool(),
                    baseline.normalized_arguments_hash().clone(),
                    request_scope_hash("workspace-b").expect("alternate request scope"),
                ),
            ),
        ];

        for alternative in alternatives {
            assert_ne!(receipt_key_digest(&alternative), baseline_digest);
        }
    }

    #[test]
    fn receipt_version_is_nonzero_and_advances_independently() {
        let initial = ReceiptVersion::initial();

        assert_eq!(initial.get(), 1);
        assert_eq!(
            initial.checked_next().expect("second record version").get(),
            2
        );
        assert_eq!(
            serde_json::to_value(initial).expect("serialize record version"),
            json!(1)
        );
        assert_eq!(
            serde_json::from_value::<ReceiptVersion>(json!(1))
                .expect("deserialize nonzero record version"),
            initial
        );
        assert!(serde_json::from_value::<ReceiptVersion>(json!(0)).is_err());
        assert!(ReceiptVersion::new(u64::MAX)
            .expect("maximum nonzero record version")
            .checked_next()
            .is_none());
    }

    #[test]
    fn cancel_reserved_receipt_preserves_exact_header_without_expiry() {
        let key = frozen_receipt_key();
        let version = ReceiptVersion::new(7).expect("nonzero version");
        let receipt = CancelReservedReceipt::new(key.clone(), version, 41, 777, 1_000)
            .expect("cancellation reservation is valid");

        assert_eq!(receipt.key(), &key);
        assert_eq!(receipt.key_digest(), &receipt_key_digest(&key));
        assert_eq!(receipt.record_version(), version);
        assert_eq!(receipt.mutation_sequence(), 41);
        assert_eq!(receipt.encoded_bytes(), 777);
        assert_eq!(receipt.cancel_reserved_at_epoch_ms(), 1_000);
        assert!(receipt.cancel_requested());
    }

    #[test]
    fn cancel_reserved_receipt_accepts_the_full_epoch_range_without_ttl_arithmetic() {
        let receipt = CancelReservedReceipt::new(
            frozen_receipt_key(),
            ReceiptVersion::initial(),
            1,
            512,
            u64::MAX,
        )
        .expect("a cancellation timestamp needs no derived expiry");
        assert_eq!(receipt.cancel_reserved_at_epoch_ms(), u64::MAX);
        assert!(receipt.cancel_requested());
    }

    #[test]
    fn cancel_resolution_preserves_exact_reservation_and_existing_terminal_winners() {
        let key = frozen_receipt_key();
        let not_due =
            CancelReservedReceipt::new(key.clone(), ReceiptVersion::initial(), 1, 512, 1_000)
                .expect("cancellation reservation is valid");
        assert_eq!(
            CancelResolution::ExistingExact(not_due.clone()),
            CancelResolution::ExistingExact(not_due)
        );

        let terminal = canonical_v5_terminal(&ReceiptTerminalOutcome::Cancelled, 73_728)
            .expect("canonical cancelled terminal");
        let winner = ReceiptState::DirectTerminalUnacked(DirectTerminalUnackedReceipt {
            record: ReceiptRecordHeader::new(
                key.clone(),
                receipt_key_digest(&key),
                ReceiptVersion::new(2).expect("nonzero terminal version"),
                2,
                700,
            ),
            original_cutoff: OriginalCutoffDescriptor::new(1_000, 7_000)
                .expect("valid original cutoff"),
            terminal_epoch_ms: 2_000,
            terminal,
            reserved_result_bytes: MAX_RECEIPT_ENTITLEMENT_BYTES - 700,
        });
        match CancelResolution::ExistingWinner(Box::new(winner.clone())) {
            CancelResolution::ExistingWinner(observed) => assert_eq!(*observed, winner),
            other => panic!("terminal winner must remain intact, got {other:?}"),
        }
    }

    #[test]
    fn receipt_state_outer_algebra_is_closed_over_sixteen_observable_kinds() {
        assert_eq!(
            ReceiptStateKind::ALL.map(ReceiptStateKind::diagnostic_name),
            [
                "cancel_reserved",
                "reserved_unbound",
                "reserved_actor_bound",
                "reserved_begun",
                "direct_terminal_unacked",
                "acknowledged_tombstone",
                "task_promised_unbound",
                "task_promised_actor_bound",
                "task_handoff_actor_bound_not_begun",
                "task_handoff_actor_bound_begun",
                "task_receipt_owned_actor_bound",
                "task_terminal_receipt_backed",
                "task_bound_not_begun",
                "task_bound_begun",
                "task_terminal_bound",
                "task_retirement_pending",
            ]
        );

        let key = frozen_receipt_key();
        let state = ReceiptState::Reserved(ReservedReceipt::new(
            ReceiptRecordHeader::new(
                key.clone(),
                receipt_key_digest(&key),
                ReceiptVersion::initial(),
                1,
                512,
            ),
            1_000,
            OriginalCutoffDescriptor::new(1_000, 7_000).expect("valid cutoff"),
            ReservedPhase::Unbound,
            false,
            1_024,
        ));
        assert_eq!(state.kind(), ReceiptStateKind::ReservedUnbound);

        fn exhaust_outer_bodies(state: &ReceiptState) -> ReceiptStateKind {
            match state {
                ReceiptState::CancelReserved(_)
                | ReceiptState::Reserved(_)
                | ReceiptState::DirectTerminalUnacked(_)
                | ReceiptState::AcknowledgedTombstone(_)
                | ReceiptState::TaskPromisedUnbound(_)
                | ReceiptState::TaskPromisedActorBound(_)
                | ReceiptState::TaskHandoffActorBound(_)
                | ReceiptState::TaskReceiptOwnedActorBound(_)
                | ReceiptState::TaskTerminalReceiptBacked(_)
                | ReceiptState::TaskBound(_)
                | ReceiptState::TaskTerminalBound(_)
                | ReceiptState::TaskRetirementPending(_) => state.kind(),
            }
        }

        assert_eq!(
            exhaust_outer_bodies(&state),
            ReceiptStateKind::ReservedUnbound
        );
    }

    #[test]
    fn every_observable_kind_is_derived_from_a_real_durable_state_body() {
        let key = frozen_receipt_key();
        let key_digest = receipt_key_digest(&key);
        let workspace_identity = SafeIdentityHash::from_sha256([0x77; 32]);
        let link_identity = TaskLinkIdentity::new(
            key_digest.clone(),
            key.reserved_task_id(),
            key.invocation_id(),
            workspace_identity.clone(),
        );
        let link = TaskLinkReference {
            digest: task_link_digest(&link_identity),
            identity: link_identity,
        };
        let task = ReceiptTaskProjection {
            task_id: key.reserved_task_id(),
            invocation_id: key.invocation_id(),
            created_at_epoch_ms: 1_000,
            updated_at_epoch_ms: 1_000,
            ttl_ms: 3_600_000,
            poll_interval_ms: 100,
            version: 1,
        };
        let terminal = canonical_v5_terminal(&ReceiptTerminalOutcome::Cancelled, 73_728)
            .expect("canonical cancelled terminal");
        let terminal_digest = terminal.digest().clone();
        let record = || ReceiptRecordHeader {
            key: key.clone(),
            key_digest: key_digest.clone(),
            record_version: ReceiptVersion::initial(),
            mutation_sequence: 1,
            encoded_bytes: 512,
        };
        let link_record = || LifecycleLinkRecordHeader {
            key: key.clone(),
            key_digest: key_digest.clone(),
            link: link.clone(),
            lifecycle_link_version: 1,
            mutation_sequence: 1,
            encoded_bytes: 512,
        };
        let reserved = |phase| {
            ReceiptState::Reserved(ReservedReceipt::new(
                record(),
                1_000,
                OriginalCutoffDescriptor::new(1_000, 7_000).expect("valid cutoff"),
                phase,
                false,
                1_024,
            ))
        };
        let handoff = |phase| {
            ReceiptState::TaskHandoffActorBound(TaskHandoffActorBoundReceipt {
                record: record(),
                task: task.clone(),
                link: link.clone(),
                phase,
                cancel_requested: false,
                reserved_result_bytes: 1_024,
                terminal_stage: HandoffTerminalStage::NoTerminal,
            })
        };
        let bound = |phase| {
            ReceiptState::TaskBound(TaskBoundReceipt {
                record: link_record(),
                task: task.clone(),
                task_record_version: 1,
                bind_epoch_ms: 1_000,
                phase,
            })
        };

        let states = [
            ReceiptState::CancelReserved(CancelReservedReceipt {
                record: record(),
                cancel_reserved_at_epoch_ms: 1_000,
            }),
            reserved(ReservedPhase::Unbound),
            reserved(ReservedPhase::ActorBound {
                bound_workspace_identity: workspace_identity.clone(),
            }),
            reserved(ReservedPhase::Begun {
                bound_workspace_identity: workspace_identity,
            }),
            ReceiptState::DirectTerminalUnacked(DirectTerminalUnackedReceipt {
                record: record(),
                original_cutoff: OriginalCutoffDescriptor::new(1_000, 7_000).expect("valid cutoff"),
                terminal_epoch_ms: 2_000,
                terminal: terminal.clone(),
                reserved_result_bytes: 1_024,
            }),
            ReceiptState::AcknowledgedTombstone(AcknowledgedTombstoneReceipt {
                key: key.clone(),
                key_digest: key_digest.clone(),
                terminal_digest: terminal_digest.clone(),
                acknowledged_at_epoch_ms: 2_100,
                encoded_bytes: 512,
            }),
            ReceiptState::TaskPromisedUnbound(TaskPromisedUnboundReceipt {
                record: record(),
                task: task.clone(),
                cancel_requested: false,
                reserved_result_bytes: 1_024,
            }),
            ReceiptState::TaskPromisedActorBound(TaskPromisedActorBoundReceipt {
                record: record(),
                task: task.clone(),
                link: link.clone(),
                cancel_requested: false,
                reserved_result_bytes: 1_024,
            }),
            handoff(AttemptPhase::NotBegun),
            handoff(AttemptPhase::Begun),
            ReceiptState::TaskReceiptOwnedActorBound(TaskReceiptOwnedActorBoundReceipt {
                record: record(),
                task: task.clone(),
                link: link.clone(),
                cancel_requested: false,
                reserved_result_bytes: 1_024,
                proven_link_capacity: ProvenTaskLinkCapacity::Count {
                    observed_live_links: 4_096,
                    maximum_live_links: 4_096,
                },
            }),
            ReceiptState::TaskTerminalReceiptBacked(TaskTerminalReceiptBackedReceipt {
                record: record(),
                task: task.clone(),
                terminal_epoch_ms: 2_000,
                terminal,
                cancel_requested: true,
                reserved_result_bytes: 1_024,
            }),
            bound(AttemptPhase::NotBegun),
            bound(AttemptPhase::Begun),
            ReceiptState::TaskTerminalBound(TaskTerminalBoundReceipt {
                record: link_record(),
                task: task.clone(),
                task_record_version: 2,
                terminal_status: ClosedTerminalStatus::Cancelled,
                terminal_digest: terminal_digest.clone(),
                terminal_epoch_ms: 2_000,
                expires_at_epoch_ms: 3_602_000,
            }),
            ReceiptState::TaskRetirementPending(TaskRetirementPendingReceipt {
                record: link_record(),
                task,
                expected_terminal_task_version: 2,
                terminal_status: ClosedTerminalStatus::Cancelled,
                terminal_digest,
                terminal_epoch_ms: 2_000,
                expires_at_epoch_ms: 3_602_000,
                retained_link_bytes: 512,
                retained_dual_id_accounting: RetainedDualIdAccounting {
                    invocation_index_bytes: 64,
                    reserved_task_index_bytes: 64,
                },
            }),
        ];

        assert_eq!(states.map(|state| state.kind()), ReceiptStateKind::ALL);
    }

    #[test]
    fn staged_terminal_certificate_carries_the_complete_closed_transfer_bound() {
        let key = frozen_receipt_key();
        let key_digest = receipt_key_digest(&key);
        let workspace_identity = SafeIdentityHash::from_sha256([0x77; 32]);
        let link_identity = TaskLinkIdentity::new(
            key_digest.clone(),
            key.reserved_task_id(),
            key.invocation_id(),
            workspace_identity,
        );
        let link_digest = task_link_digest(&link_identity);
        let terminal = canonical_v5_terminal(&ReceiptTerminalOutcome::Cancelled, 73_728)
            .expect("canonical cancelled terminal");
        let terminal_digest = terminal.digest().clone();
        let task_publication_cases = [
            StagedTaskPublicationCase::Absent {
                final_task_record_max_bytes: 1_000,
                task_response_frame_max_bytes: 2_000,
            },
            StagedTaskPublicationCase::ExactProvisional {
                status: ProvisionalTaskStatus::Queued,
                version: u64::MAX,
                cancel_requested: false,
                final_task_record_max_bytes: 1_001,
                task_response_frame_max_bytes: 2_001,
            },
            StagedTaskPublicationCase::ExactProvisional {
                status: ProvisionalTaskStatus::Queued,
                version: u64::MAX,
                cancel_requested: true,
                final_task_record_max_bytes: 1_002,
                task_response_frame_max_bytes: 2_002,
            },
            StagedTaskPublicationCase::ExactProvisional {
                status: ProvisionalTaskStatus::Working,
                version: u64::MAX,
                cancel_requested: false,
                final_task_record_max_bytes: 1_003,
                task_response_frame_max_bytes: 2_003,
            },
            StagedTaskPublicationCase::ExactProvisional {
                status: ProvisionalTaskStatus::Working,
                version: u64::MAX,
                cancel_requested: true,
                final_task_record_max_bytes: 1_004,
                task_response_frame_max_bytes: 2_004,
            },
        ];
        let capacity_fallback_cases = [StagedCapacityFallbackCase::LinkCapacity {
            receipt_backed_record_max_bytes: 8_400_000,
            task_response_frame_max_bytes: 8_454_144,
        }];
        let certificate = StagedTerminalTransferCertificate::new(
            key.core_identity_digest().clone(),
            key_digest,
            key.reserved_task_id(),
            key.invocation_id(),
            link_digest,
            terminal_digest,
            2_000,
            8_400_000,
            1_024,
            task_publication_cases.clone(),
            capacity_fallback_cases.clone(),
        )
        .expect("exact closed transfer certificate");

        assert_eq!(certificate.task_publication_cases.as_slice().len(), 5);
        assert!(matches!(
            certificate.task_publication_cases.as_slice()[0],
            StagedTaskPublicationCase::Absent { .. }
        ));
        assert!(matches!(
            certificate.capacity_fallback_cases,
            [StagedCapacityFallbackCase::LinkCapacity { .. }]
        ));
        let mut wrong_order = task_publication_cases.clone();
        wrong_order.swap(1, 2);
        assert_eq!(
            StagedTaskPublicationCases::new(wrong_order),
            Err(StagedTerminalTransferCertificateError::InvalidTaskPublicationCases)
        );
        let mut wrong_version = task_publication_cases;
        wrong_version[1] = StagedTaskPublicationCase::ExactProvisional {
            status: ProvisionalTaskStatus::Queued,
            version: 1,
            cancel_requested: false,
            final_task_record_max_bytes: 1_001,
            task_response_frame_max_bytes: 2_001,
        };
        assert_eq!(
            StagedTaskPublicationCases::new(wrong_version),
            Err(StagedTerminalTransferCertificateError::InvalidTaskPublicationCases)
        );
        assert_eq!(
            StagedTerminalTransferCertificate::new(
                key.core_identity_digest().clone(),
                receipt_key_digest(&key),
                key.reserved_task_id(),
                key.invocation_id(),
                task_link_digest(&link_identity),
                terminal.digest().clone(),
                2_000,
                8_400_000,
                1_025,
                [
                    StagedTaskPublicationCase::Absent {
                        final_task_record_max_bytes: 1_000,
                        task_response_frame_max_bytes: 2_000,
                    },
                    StagedTaskPublicationCase::ExactProvisional {
                        status: ProvisionalTaskStatus::Queued,
                        version: u64::MAX,
                        cancel_requested: false,
                        final_task_record_max_bytes: 1_001,
                        task_response_frame_max_bytes: 2_001,
                    },
                    StagedTaskPublicationCase::ExactProvisional {
                        status: ProvisionalTaskStatus::Queued,
                        version: u64::MAX,
                        cancel_requested: true,
                        final_task_record_max_bytes: 1_002,
                        task_response_frame_max_bytes: 2_002,
                    },
                    StagedTaskPublicationCase::ExactProvisional {
                        status: ProvisionalTaskStatus::Working,
                        version: u64::MAX,
                        cancel_requested: false,
                        final_task_record_max_bytes: 1_003,
                        task_response_frame_max_bytes: 2_003,
                    },
                    StagedTaskPublicationCase::ExactProvisional {
                        status: ProvisionalTaskStatus::Working,
                        version: u64::MAX,
                        cancel_requested: true,
                        final_task_record_max_bytes: 1_004,
                        task_response_frame_max_bytes: 2_004,
                    },
                ],
                [StagedCapacityFallbackCase::LinkCapacity {
                    receipt_backed_record_max_bytes: 8_400_000,
                    task_response_frame_max_bytes: 8_454_144,
                }],
            ),
            Err(StagedTerminalTransferCertificateError::TaskTerminalBoundLinkRecordTooLarge)
        );
    }

    #[test]
    fn receipt_backed_completed_terminal_preserves_independent_cancel_request() {
        let key = frozen_receipt_key();
        let receipt = TaskTerminalReceiptBackedReceipt {
            record: ReceiptRecordHeader::new(
                key.clone(),
                receipt_key_digest(&key),
                ReceiptVersion::initial(),
                1,
                512,
            ),
            task: ReceiptTaskProjection {
                task_id: key.reserved_task_id(),
                invocation_id: key.invocation_id(),
                created_at_epoch_ms: 1_000,
                updated_at_epoch_ms: 2_000,
                ttl_ms: 3_600_000,
                poll_interval_ms: 100,
                version: 2,
            },
            terminal_epoch_ms: 2_000,
            terminal: canonical_v5_terminal(
                &ReceiptTerminalOutcome::Completed {
                    result: Box::new(DomainResult::success(
                        "completed despite cancellation request",
                    )),
                },
                73_728,
            )
            .expect("canonical completed terminal"),
            cancel_requested: true,
            reserved_result_bytes: 1_024,
        };

        assert!(matches!(
            receipt.terminal.outcome(),
            ReceiptTerminalOutcome::Completed { .. }
        ));
        assert!(receipt.cancel_requested);
    }

    #[test]
    fn receipt_digest_collision_requires_process_owned_reopen() {
        assert!(ReceiptLedgerError::ReceiptDigestCollision.requires_reopen());
        assert!(!ReceiptLedgerError::ReceiptNotFound.requires_reopen());
    }

    #[test]
    fn original_cutoff_descriptor_is_strict_bounded_and_restart_stable() {
        let cutoff =
            OriginalCutoffDescriptor::new(1_234, 7_000).expect("maximum bounded response cutoff");
        assert_eq!(cutoff.accepted_epoch_ms(), 1_234);
        assert_eq!(cutoff.response_budget_ms(), 7_000);
        assert_eq!(
            serde_json::to_value(cutoff).expect("serialize cutoff descriptor"),
            json!({"acceptedEpochMs": 1_234, "responseBudgetMs": 7_000})
        );
        assert_eq!(
            serde_json::from_value::<OriginalCutoffDescriptor>(json!({
                "acceptedEpochMs": 1_234,
                "responseBudgetMs": 7_000
            }))
            .expect("strict cutoff descriptor"),
            cutoff
        );
        assert!(OriginalCutoffDescriptor::new(1_234, 7_001).is_err());
        assert!(OriginalCutoffDescriptor::new(u64::MAX, 1).is_err());
        assert!(serde_json::from_value::<OriginalCutoffDescriptor>(json!({
            "acceptedEpochMs": 1_234,
            "responseBudgetMs": 7_001
        }))
        .is_err());
        assert!(serde_json::from_value::<OriginalCutoffDescriptor>(json!({
            "acceptedEpochMs": u64::MAX,
            "responseBudgetMs": 1
        }))
        .is_err());
        assert!(serde_json::from_value::<OriginalCutoffDescriptor>(json!({
            "acceptedEpochMs": 1_234,
            "responseBudgetMs": 7_000,
            "deadlineMs": 8_000
        }))
        .is_err());
    }

    #[test]
    fn task_link_digest_matches_frozen_stable_identity_vector() {
        let identity = TaskLinkIdentity::new(
            ReceiptKeyDigest::from_str(&"0".repeat(64)).expect("receipt key digest"),
            TaskId::from_str("11111111-1111-4111-8111-111111111111").expect("canonical task id"),
            InvocationId::from_str("22222222-2222-4222-8222-222222222222")
                .expect("canonical invocation id"),
            SafeIdentityHash::from_sha256([0xaa; 32]),
        );

        assert_eq!(
            task_link_digest(&identity).as_str(),
            "4c73d08219973c72e759a9f85e156fa42c9d8e61a56e704b70d1c7c042b73da0"
        );
    }

    #[test]
    fn canonical_cancelled_terminal_matches_frozen_payload_and_digest() {
        let terminal = canonical_v5_terminal(&ReceiptTerminalOutcome::Cancelled, 73_728)
            .expect("canonical cancelled terminal");

        assert_eq!(terminal.outcome(), &ReceiptTerminalOutcome::Cancelled);
        assert_eq!(terminal.payload(), br#"{"status":"cancelled"}"#);
        assert_eq!(
            terminal.digest().as_str(),
            "f2d0423d2613a0d09397b750542e4542f7653d78ebd5e0448f1326d09145d9ae"
        );
    }

    #[test]
    fn completed_terminal_with_provider_score_survives_receipt_reopen() {
        // A v8std search page can contain this exact score. Parsing it to the
        // adjacent f64 changes the receipt digest and makes a completed docs
        // call fail with store_failed when the ledger reopens its own record.
        let mut result = DomainResult::success("docs page");
        result.data = Some(json!({"hits": [{"providerScore": 916.6563720703125}]}));
        let committed = canonical_v5_terminal(
            &ReceiptTerminalOutcome::Completed {
                result: Box::new(result),
            },
            73_728,
        )
        .expect("canonical docs terminal");
        let reopened: ReceiptTerminalOutcome =
            serde_json::from_slice(committed.payload()).expect("reopen terminal");
        let restored = canonical_v5_terminal(&reopened, 73_728).expect("restore terminal");

        assert_eq!(restored.digest(), committed.digest());
        assert_eq!(restored.payload(), committed.payload());
    }

    #[test]
    fn canonical_terminal_uses_exact_variant_key_order_and_strict_union() {
        let completed = ReceiptTerminalOutcome::Completed {
            result: Box::new(DomainResult::success("done")),
        };
        let completed =
            canonical_v5_terminal(&completed, 73_728).expect("canonical completed terminal");
        assert_eq!(
            completed.payload(),
            br#"{"status":"completed","result":{"ok":true,"summary":"done"}}"#
        );

        let failed = ReceiptTerminalOutcome::Failed {
            reason: V5SafeFailureReason::OutcomeUncertain,
        };
        let failed = canonical_v5_terminal(&failed, 73_728).expect("canonical failed terminal");
        assert_eq!(
            failed.payload(),
            br#"{"status":"failed","reason":"outcome_uncertain"}"#
        );

        assert!(serde_json::from_str::<ReceiptTerminalOutcome>(
            r#"{"status":"cancelled","reason":"interrupted"}"#
        )
        .is_err());
        assert!(serde_json::from_str::<ReceiptTerminalOutcome>(
            r#"{"status":"failed","reason":"foreign"}"#
        )
        .is_err());
    }

    /// rule: INV.APP.DAEMON-RESULT-SIZE
    #[test]
    fn canonical_completed_terminal_rejects_result_over_eight_mib() {
        let oversized = ReceiptTerminalOutcome::Completed {
            result: Box::new(DomainResult::success(
                "x".repeat(MAX_CANONICAL_RESULT_BYTES),
            )),
        };

        assert_eq!(
            canonical_v5_terminal(&oversized, 73_728),
            Err(CanonicalTerminalError::ResultTooLarge)
        );
    }

    /// rule: INV.APP.DAEMON-RESULT-SIZE
    #[test]
    fn oversized_result_becomes_a_size_refusal_that_names_both_sizes() {
        let mut oversized = DomainResult::success("x".repeat(MAX_CANONICAL_RESULT_BYTES));
        oversized.at = Some("main:Catalog.Items".into());
        let actual_bytes = serde_json::to_vec(&oversized).unwrap().len();
        let outcome = ReceiptTerminalOutcome::Completed {
            result: Box::new(oversized),
        };
        let terminal = canonical_oversized_terminal(&outcome, 73_728).unwrap();
        let ReceiptTerminalOutcome::Completed { result } = terminal.outcome() else {
            panic!(
                "a size refusal is a completed result: {:?}",
                terminal.outcome()
            );
        };
        assert!(!result.ok);
        assert_eq!(result.at.as_deref(), Some("main:Catalog.Items"));
        assert_eq!(result.diagnostics[0]["code"], "result_too_large");
        assert_eq!(
            result.data,
            Some(json!({
                "resultBytes": actual_bytes,
                "limitBytes": MAX_CANONICAL_RESULT_BYTES,
            }))
        );
        assert!(result.summary.contains(&actual_bytes.to_string()));
        // The refusal itself is an ordinary deliverable terminal.
        assert!(canonical_v5_terminal(
            &ReceiptTerminalOutcome::Completed {
                result: result.clone()
            },
            73_728
        )
        .is_ok());
    }

    #[test]
    fn undeliverable_recovery_refusal_keeps_a_fitting_result_size_and_drops_a_huge_address() {
        let mut result = DomainResult::success("ambiguous target");
        result.ok = false;
        result.at = Some("x".repeat(4_097));
        result.next = vec![serde_json::json!({
            "tool": "unica.view", "args": {"at": "x".repeat(4_300_000)}
        })];
        let outcome = ReceiptTerminalOutcome::Completed {
            result: Box::new(result),
        };
        let terminal = canonical_oversized_terminal(&outcome, 73_728).unwrap();
        let ReceiptTerminalOutcome::Completed { result } = terminal.outcome() else {
            panic!("a size refusal is a completed result");
        };
        assert_eq!(result.at, None);
        assert!(result.next.is_empty());
        assert!(
            result.data.as_ref().unwrap()["resultBytes"]
                .as_u64()
                .unwrap()
                < MAX_CANONICAL_RESULT_BYTES as u64
        );
        assert!(result.summary.contains("delivery"));
    }

    /// rule: CTR.WIRE.NATIVE-TASK-PROJECTION
    #[test]
    fn recovery_that_cannot_be_delivered_is_rejected_before_terminal_admission() {
        let mut result = DomainResult::success("ambiguous target");
        result.ok = false;
        result.next = vec![serde_json::json!({
            "tool": "unica.view", "args": {"at": "x".repeat(4_300_000)}
        })];
        assert!(serde_json::to_vec(&result).unwrap().len() < MAX_CANONICAL_RESULT_BYTES);
        let outcome = ReceiptTerminalOutcome::Completed {
            result: Box::new(result),
        };
        assert_eq!(
            canonical_v5_terminal(&outcome, 73_728),
            Err(CanonicalTerminalError::ResultTooLarge)
        );
        // Reading an older canonical terminal must not reinterpret its bytes
        // or digest under a newer delivery policy.
        assert!(canonical_v5_terminal_from_shared(Arc::new(outcome)).is_ok());
    }

    #[test]
    fn recovery_admission_reserves_space_for_task_metadata() {
        let mut result = DomainResult::success("ambiguous target");
        result.ok = false;
        result.next = vec![serde_json::json!({
            "tool": "unica.view", "args": {"at": "x".repeat(70_000)}
        })];
        result.data = Some(serde_json::json!({"padding": ""}));
        let diagnostic = serde_json::to_string(&serde_json::json!({
            "summary": result.summary, "diagnostics": []
        }))
        .unwrap();
        let recovery = serde_json::to_string(&serde_json::json!({"next": result.next})).unwrap();
        let quoted_text_bytes = serde_json::to_vec(&diagnostic).unwrap().len()
            + serde_json::to_vec(&recovery).unwrap().len();
        // The bare CallToolResult's 97-byte structure fits, but only 103
        // bytes remain for the Task, less than even its ordinary metadata.
        let payload_budget = MAX_CANONICAL_RESULT_BYTES + MAX_TASK_RECORD_ENVELOPE_BYTES - 200;
        let base = serde_json::to_vec(&result).unwrap().len() + quoted_text_bytes;
        result.data = Some(serde_json::json!({"padding": "x".repeat(payload_budget - base)}));
        assert!(serde_json::to_vec(&result).unwrap().len() < MAX_CANONICAL_RESULT_BYTES);
        let outcome = ReceiptTerminalOutcome::Completed {
            result: Box::new(result),
        };
        assert_eq!(
            canonical_v5_terminal(&outcome, 73_728),
            Err(CanonicalTerminalError::ResultTooLarge)
        );
    }

    #[test]
    fn constructive_control_terminals_preserve_the_sole_encoder_bytes_and_digest() {
        let cancelled: fn() -> Result<V5CanonicalTerminal, CanonicalTerminalError> =
            canonical_cancelled_terminal;
        let failed: fn(V5SafeFailureReason) -> Result<V5CanonicalTerminal, CanonicalTerminalError> =
            canonical_failed_terminal;
        let actual = cancelled().unwrap();
        let expected =
            canonical_v5_terminal_from_shared(Arc::new(ReceiptTerminalOutcome::Cancelled)).unwrap();
        assert_eq!(actual.payload(), expected.payload());
        assert_eq!(actual.digest(), expected.digest());
        for reason in [
            V5SafeFailureReason::Interrupted,
            V5SafeFailureReason::OutcomeUncertain,
            V5SafeFailureReason::ResultTooLarge,
        ] {
            let actual = failed(reason).unwrap();
            let expected =
                canonical_v5_terminal_from_shared(Arc::new(ReceiptTerminalOutcome::Failed {
                    reason,
                }))
                .unwrap();
            assert_eq!(actual.payload(), expected.payload());
            assert_eq!(actual.digest(), expected.digest());
        }
    }
}
