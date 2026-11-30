//! Read-only observation of a terminal Task in a sealed protocol-v5 archive.
//!
//! Discovery, manifest verification and retirement of the original namespace
//! belong to the archive owner. This module verifies the selected invocation
//! against its retained v5 records and never opens the execution runtime.

use crate::invocation_store_v5::{V5StoredInvocationRecord, V5StoredTask};
use crate::lifecycle_link_store::{
    TaskLifecycleLinkCatalogEntry, TaskLifecycleLinkRecord, TaskLifecycleLinkStoreV5,
};
use crate::receipt_ledger::{
    canonical_v5_terminal_from_shared, receipt_key_digest, ArtifactSha256, CoreIdentityDigest,
    ReceiptKey, ReceiptState, ReceiptTerminalOutcome, RequestScopeHash, TerminalDigest,
};
use crate::receipt_runtime::response::V5DaemonTaskSnapshot;
use crate::receipt_runtime::{
    receipt_state_task_snapshot, task_retirement_pending_matches_record, task_store_snapshot,
    task_terminal_bound_matches_record,
};
use crate::receipt_store::{ArchivedLedgerReceipt, ArchivedLedgerState, ReceiptLedgerStore};
use crate::task_store::FileInvocationStoreV5;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::sync::Arc;
use std::time::Instant;
use unica_execution_contract::invocation::{InvocationId, SafeIdentityHash, TaskId};
use unica_work_control::provider_deadline::ProviderDeadline;
use unica_workspace::state_fs::StateDirectory;

pub const V5_RETAINED_TASK_CODEC: &str = "v5-task-history-1";

/// The identity of the verified archive and its source namespace. The digest
/// identifies the exact committed manifest generation, not the current core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct V5ArchiveIdentity<'a> {
    pub origin_core: &'a CoreIdentityDigest,
    pub namespace: &'a str,
    pub manifest_digest: &'a ArtifactSha256,
    pub codec: &'a str,
}

/// An archive already verified by its publisher/selector. Before handing over
/// this retained root, the caller verifies the manifest and exact bytes it
/// names, the committed read route, and the fence of the origin writer.
pub struct SealedV5Archive<'a> {
    pub root: &'a StateDirectory,
    pub identity: V5ArchiveIdentity<'a>,
}

/// A selected, verified manifest entry, never interpreted as an I/O path.
pub struct V5LegacyTaskHandle<'a> {
    pub archive: V5ArchiveIdentity<'a>,
    pub key: &'a ReceiptKey,
    pub witness: &'a V5ArchivedTaskWitness,
}

/// A task and its original authority for the published lookup index.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5ArchivedTaskEntry {
    pub key: ReceiptKey,
    pub witness: V5ArchivedTaskWitness,
}

/// Proof from the old canonical stores, retained as part of the seal. Neither
/// a caller-supplied hash nor the current workspace may attest an old actor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct V5ArchivedTaskWitness {
    pub terminal_digest: TerminalDigest,
    /// Proven from the original durable history when sealing the archive.
    /// A receipt-backed terminal drops this binding. Without separate retained
    /// evidence of that original binding, its payload cannot be exposed.
    pub source_actor: Option<SafeIdentityHash>,
    pub storage: V5ArchivedTaskStorage,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum V5ArchivedTaskStorage {
    TaskStore {
        file_sha256: ArtifactSha256,
        expires_at_epoch_ms: u64,
    },
    ReceiptLedger {
        file_name: String,
        file_sha256: ArtifactSha256,
        expires_at_epoch_ms: u64,
    },
    Acknowledged,
    Retired,
}

impl V5ArchivedTaskWitness {
    /// Requires preserving the original namespace while a live result lacks
    /// archived proof of the historical actor.
    pub fn promises_unreadable_payload_at(&self, now_epoch_ms: u64) -> bool {
        self.source_actor.is_none() && self.storage.has_live_payload_at(now_epoch_ms)
    }
}

impl V5ArchivedTaskStorage {
    fn has_live_payload_at(&self, now_epoch_ms: u64) -> bool {
        match self {
            Self::TaskStore {
                expires_at_epoch_ms,
                ..
            }
            | Self::ReceiptLedger {
                expires_at_epoch_ms,
                ..
            } => now_epoch_ms < *expires_at_epoch_ms,
            Self::Acknowledged | Self::Retired => false,
        }
    }
}

pub struct V5ArchiveReadRequest<'a> {
    pub task_id: TaskId,
    /// The authenticated observer's independently resolved scope.
    pub request_scope: &'a RequestScopeHash,
    pub now_epoch_ms: u64,
    pub cutoff: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum V5ArchiveReadError {
    NotFound,
    Expired,
    UnsupportedCodec,
    UnsupportedAuthority,
    ScopeMismatch,
    IdentityMismatch,
    IncompleteHistory,
    InvalidHistory,
    DeadlineExceeded,
}

/// Resolve one terminal using the archive selected for a prior TaskId.
/// Unsettled handoffs and unknown authorities fail closed. No outcome is
/// inferred from a missing row, elapsed directory time, or another archive.
pub fn read_sealed_v5_task(
    archive: &SealedV5Archive<'_>,
    handle: &V5LegacyTaskHandle<'_>,
    request: V5ArchiveReadRequest<'_>,
) -> Result<V5DaemonTaskSnapshot, V5ArchiveReadError> {
    let deadline = ProviderDeadline::new(request.cutoff);
    if deadline.is_elapsed() {
        return Err(V5ArchiveReadError::DeadlineExceeded);
    }
    if archive.identity.codec != V5_RETAINED_TASK_CODEC
        || handle.archive.codec != V5_RETAINED_TASK_CODEC
    {
        return Err(V5ArchiveReadError::UnsupportedCodec);
    }
    if archive.identity != handle.archive
        || handle.key.core_identity_digest() != archive.identity.origin_core
        || archive.identity.namespace
            != format!("daemon-p5-{}", archive.identity.origin_core.as_str())
        || handle.key.reserved_task_id() != request.task_id
    {
        return Err(V5ArchiveReadError::IdentityMismatch);
    }
    if handle.key.request_scope_hash() != request.request_scope {
        return Err(V5ArchiveReadError::ScopeMismatch);
    }
    use V5ArchiveReadError::{Expired, InvalidHistory, NotFound};
    use V5ArchivedTaskStorage::{Acknowledged, ReceiptLedger, Retired, TaskStore};
    let storage = &handle.witness.storage;
    if storage == &Acknowledged {
        return Err(NotFound);
    }

    let root = archive.root;
    root.validate_named_identity().map_err(|_| InvalidHistory)?;
    root.verify_owner_only().map_err(|_| InvalidHistory)?;
    if deadline.is_elapsed() {
        return Err(V5ArchiveReadError::DeadlineExceeded);
    }
    // The sealed receipt witness establishes expiry without reading its body.
    if matches!(storage, ReceiptLedger { .. }) && !storage.has_live_payload_at(request.now_epoch_ms)
    {
        return Err(Expired);
    }

    // A result request has no original invocation arguments. Its scope is
    // checked above. The actor is historical evidence for the selected frame.
    let source_actor = handle
        .witness
        .source_actor
        .as_ref()
        .ok_or(V5ArchiveReadError::UnsupportedAuthority)?;

    let result = (|| match storage {
        Acknowledged => Err(NotFound),
        Retired => Err(Expired),
        TaskStore {
            file_sha256,
            expires_at_epoch_ms,
        } => {
            let tasks = root
                .retain_directory_child(OsStr::new("tasks"))
                .map_err(|_| InvalidHistory)?;
            let (record, observed_sha256) =
                FileInvocationStoreV5::read_archived_record(&tasks, request.task_id, deadline)
                    .map_err(|_| InvalidHistory)?
                    .ok_or(V5ArchiveReadError::IncompleteHistory)?;
            if &observed_sha256 != file_sha256
                || record.invocation_id != handle.key.invocation_id()
                || record.receipt_key_digest != receipt_key_digest(handle.key)
                || record.tool != handle.key.tool()
                || &record.normalized_arguments_hash != handle.key.normalized_arguments_hash()
                || &record.workspace_identity_hash != source_actor
                || verify_materialized_terminal(&record, &handle.witness.terminal_digest)?
                    != *expires_at_epoch_ms
            {
                return Err(InvalidHistory);
            }
            if !storage.has_live_payload_at(request.now_epoch_ms) {
                return Err(Expired);
            }
            Ok(task_store_snapshot(&record))
        }
        ReceiptLedger {
            file_name,
            file_sha256,
            expires_at_epoch_ms,
        } => {
            let receipts = root
                .retain_directory_child(OsStr::new("receipts"))
                .map_err(|_| InvalidHistory)?;
            let state = ReceiptLedgerStore::read_selected_archived_receipt(
                &receipts,
                handle.key,
                file_name,
                file_sha256,
                request.cutoff,
            )
            .map_err(|_| InvalidHistory)?;
            let ReceiptState::TaskTerminalReceiptBacked(receipt) = &state else {
                return Err(InvalidHistory);
            };
            if receipt.terminal().digest() != &handle.witness.terminal_digest
                || receipt.expires_at_epoch_ms() != *expires_at_epoch_ms
            {
                return Err(InvalidHistory);
            }
            receipt_state_task_snapshot(state).map_err(|_| InvalidHistory)
        }
    })();
    root.validate_named_identity().map_err(|_| InvalidHistory)?;
    if deadline.is_elapsed() {
        return Err(V5ArchiveReadError::DeadlineExceeded);
    }
    result
}

/// Inspect one origin under the archive owner's writer fence. This is the
/// only stage that visits the catalogs. An unsettled Task or begun invocation
/// prevents a terminal seal; a published lookup reads its selected frame only.
pub fn inspect_v5_archive_origin(
    source: &StateDirectory,
    origin: &CoreIdentityDigest,
    cutoff: Instant,
) -> Result<Vec<V5ArchivedTaskEntry>, V5ArchiveReadError> {
    let deadline = ProviderDeadline::new(cutoff);
    if deadline.is_elapsed() {
        return Err(V5ArchiveReadError::DeadlineExceeded);
    }
    let result = inspect_origin(source, origin, cutoff, deadline);
    if deadline.is_elapsed() {
        return Err(V5ArchiveReadError::DeadlineExceeded);
    }
    result
}

fn inspect_origin(
    source: &StateDirectory,
    origin: &CoreIdentityDigest,
    cutoff: Instant,
    deadline: ProviderDeadline,
) -> Result<Vec<V5ArchivedTaskEntry>, V5ArchiveReadError> {
    use TaskLifecycleLinkCatalogEntry::Record;
    use TaskLifecycleLinkRecord::{TaskBound, TaskRetirementPending, TaskTerminalBound};
    use V5ArchiveReadError::{IncompleteHistory, InvalidHistory};

    source.verify_owner_only().map_err(|_| InvalidHistory)?;
    let receipts = source
        .retain_directory_child(OsStr::new("receipts"))
        .map_err(|_| InvalidHistory)?;
    let link_root = source
        .retain_directory_child(OsStr::new("task-lifecycle-links"))
        .map_err(|_| InvalidHistory)?;
    let tasks = source
        .retain_directory_child(OsStr::new("tasks"))
        .map_err(|_| InvalidHistory)?;
    let receipt_entries = ReceiptLedgerStore::read_archived_receipts(&receipts, cutoff)
        .map_err(|_| InvalidHistory)?;
    let links = TaskLifecycleLinkStoreV5::read_archived_entries(&link_root, deadline)
        .map_err(|_| InvalidHistory)?;
    let mut task_files =
        FileInvocationStoreV5::archived_task_ids(&tasks, deadline).map_err(|_| InvalidHistory)?;
    let mut seen_tasks = HashSet::new();
    let mut seen_invocations = HashSet::new();
    let mut index = Vec::new();
    for ArchivedLedgerReceipt { key, state } in receipt_entries {
        see_source_key(&key, origin, &mut seen_tasks, &mut seen_invocations)?;
        let witness = match state {
            ArchivedLedgerState::NoTask => continue,
            ArchivedLedgerState::Unsettled => return Err(IncompleteHistory),
            ArchivedLedgerState::Acknowledged(terminal_digest) => V5ArchivedTaskWitness {
                terminal_digest,
                source_actor: None,
                storage: V5ArchivedTaskStorage::Acknowledged,
            },
            ArchivedLedgerState::Terminal {
                terminal_digest,
                expires_at_epoch_ms,
                file_name,
                file_sha256,
            } => V5ArchivedTaskWitness {
                terminal_digest,
                source_actor: None,
                storage: V5ArchivedTaskStorage::ReceiptLedger {
                    file_name,
                    file_sha256,
                    expires_at_epoch_ms,
                },
            },
        };
        index.push(V5ArchivedTaskEntry { key, witness });
    }
    for link in links {
        let Record(link) = link else {
            return Err(IncompleteHistory);
        };
        let key = link.key().clone();
        see_source_key(&key, origin, &mut seen_tasks, &mut seen_invocations)?;
        let task_id = key.reserved_task_id();
        let record_is_present = task_files.remove(&task_id);
        let witness = match link {
            TaskBound(_) => return Err(IncompleteHistory),
            TaskTerminalBound(bound) => {
                if !record_is_present {
                    return Err(IncompleteHistory);
                }
                let (record, file_sha256) =
                    FileInvocationStoreV5::read_archived_record(&tasks, task_id, deadline)
                        .map_err(|_| InvalidHistory)?
                        .ok_or(IncompleteHistory)?;
                if !task_terminal_bound_matches_record(&bound, &record)
                    .map_err(|_| InvalidHistory)?
                    || verify_materialized_terminal(&record, bound.terminal_digest())?
                        != bound.expires_at_epoch_ms()
                {
                    return Err(InvalidHistory);
                }
                V5ArchivedTaskWitness {
                    terminal_digest: bound.terminal_digest().clone(),
                    source_actor: Some(bound.link().workspace_identity_hash().clone()),
                    storage: V5ArchivedTaskStorage::TaskStore {
                        file_sha256,
                        expires_at_epoch_ms: bound.expires_at_epoch_ms(),
                    },
                }
            }
            TaskRetirementPending(pending) => {
                if record_is_present {
                    let (record, _) =
                        FileInvocationStoreV5::read_archived_record(&tasks, task_id, deadline)
                            .map_err(|_| InvalidHistory)?
                            .ok_or(IncompleteHistory)?;
                    if !task_retirement_pending_matches_record(&pending, &record)
                        .map_err(|_| InvalidHistory)?
                        || verify_materialized_terminal(&record, pending.terminal_digest())?
                            != pending.expires_at_epoch_ms()
                    {
                        return Err(InvalidHistory);
                    }
                }
                V5ArchivedTaskWitness {
                    terminal_digest: pending.terminal_digest().clone(),
                    source_actor: Some(pending.link().workspace_identity_hash().clone()),
                    storage: V5ArchivedTaskStorage::Retired,
                }
            }
        };
        index.push(V5ArchivedTaskEntry { key, witness });
    }
    if !task_files.is_empty() {
        return Err(IncompleteHistory);
    }
    for directory in [source, &receipts, &link_root, &tasks] {
        directory
            .validate_named_identity()
            .map_err(|_| InvalidHistory)?;
    }
    index.sort_by_cached_key(|entry| entry.key.reserved_task_id().to_string());
    Ok(index)
}

fn see_source_key(
    key: &ReceiptKey,
    origin: &CoreIdentityDigest,
    seen_tasks: &mut HashSet<TaskId>,
    seen_invocations: &mut HashSet<InvocationId>,
) -> Result<(), V5ArchiveReadError> {
    if key.core_identity_digest() != origin {
        return Err(V5ArchiveReadError::IdentityMismatch);
    }
    if !seen_tasks.insert(key.reserved_task_id()) || !seen_invocations.insert(key.invocation_id()) {
        return Err(V5ArchiveReadError::InvalidHistory);
    }
    Ok(())
}

fn verify_materialized_terminal(
    record: &V5StoredInvocationRecord,
    expected_digest: &TerminalDigest,
) -> Result<u64, V5ArchiveReadError> {
    use V5ArchiveReadError::{IncompleteHistory, InvalidHistory};

    if record.task.terminal_digest() != Some(expected_digest) {
        return Err(InvalidHistory);
    }
    let (epoch, outcome) = match &record.task {
        V5StoredTask::Completed {
            result,
            terminal_epoch_ms,
            ..
        } => (
            *terminal_epoch_ms,
            ReceiptTerminalOutcome::Completed {
                result: result.clone(),
            },
        ),
        V5StoredTask::Failed {
            reason,
            terminal_epoch_ms,
            ..
        } => (
            *terminal_epoch_ms,
            ReceiptTerminalOutcome::Failed { reason: *reason },
        ),
        V5StoredTask::Cancelled {
            terminal_epoch_ms, ..
        } => (*terminal_epoch_ms, ReceiptTerminalOutcome::Cancelled),
        V5StoredTask::Queued | V5StoredTask::Working => return Err(IncompleteHistory),
    };
    let terminal =
        canonical_v5_terminal_from_shared(Arc::new(outcome)).map_err(|_| InvalidHistory)?;
    if terminal.digest() != expected_digest {
        return Err(InvalidHistory);
    }
    epoch.checked_add(record.ttl_ms).ok_or(InvalidHistory)
}

#[cfg(test)]
mod tests;
