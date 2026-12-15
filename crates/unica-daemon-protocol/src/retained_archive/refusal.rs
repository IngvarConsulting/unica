//! A private negative result for this publisher instance. Only the publisher
//! under the legacy admission locks can attest which task handles it recognized.
use super::{check_time, invalid, prior, publish_json, Origin, RetainedRequest};
use crate::identity::CoreIdentity;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fmt;
use std::io::{self, Read};
use std::time::Instant;
use unica_execution::receipt_ledger::{request_scope_hash, RequestScopeHash};
use unica_execution::retained_history::{inspect_v5_archive_origin, V5ArchiveReadError};
use unica_execution_contract::invocation::TaskId;
use unica_workspace::state_fs::{self, HistoryNamespaceFence, PublishMode, StateDirectory};
use uuid::Uuid;

#[derive(Clone, Copy)]
pub(super) struct Publisher<'a> {
    pub(super) own: &'a CoreIdentity,
    pub(super) instance: Uuid,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    InvalidHistory,
    UnsupportedAuthority,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHistory => f.write_str("invalid legacy history"),
            Self::UnsupportedAuthority => f.write_str("unverifiable legacy authority"),
        }
    }
}
impl std::error::Error for Reason {}

pub(super) fn unsupported_authority() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, Reason::UnsupportedAuthority)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Handle {
    task: TaskId,
    scope: RequestScopeHash,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "state", deny_unknown_fields)]
enum Census {
    Complete { handles: Vec<Handle> },
    Unreadable,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SourceStamp {
    namespace: [u8; 16],
    endpoint: Option<[u8; 16]>,
    receipts: Option<[u8; 16]>,
    generation: Option<Generation>,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Generation {
    file: [u8; 16],
    length: u64,
    digest: [u8; 32],
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Refusal {
    schema: u32,
    build: CoreIdentity,
    instance: Uuid,
    origin: Origin,
    source: SourceStamp,
    reason: Reason,
    census: Census,
}

fn name(build: &CoreIdentity, origin: &CoreIdentity) -> String {
    format!("refused-v1-{build}-{origin}.json")
}

/// The live name is either the original private directory or its refusal
/// marker alongside the exchanged directory. A restarted owner may have
/// admitted another Task into exactly the same physical directory.
fn source_stamp(provider: &StateDirectory, origin: &Origin) -> io::Result<Option<SourceStamp>> {
    if origin.provider != provider.identity().stable_bytes() {
        return Ok(None);
    }
    let live = format!("daemon-p5-{}", origin.core);
    let live = OsStr::new(&live);
    match provider.retain_directory_child(live) {
        Ok(source) => {
            return inspect_stamp(&source, origin, origin.source);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {}
    }
    if state_fs::history_namespace_fence()? == HistoryNamespaceFence::InPlaceAcl
        && state_fs::observe_in_place_history_origin(provider, live).is_ok_and(|(_, sealed)| sealed)
    {
        // A refusal predates the ACL transition. It cannot stand in for the
        // pending archive publication or attest its task membership.
        return Ok(None);
    }
    let marker = provider.retain_regular_child(live)?;
    state_fs::verify_state_owner_only(&marker.open_retained_handle()?)?;
    if marker.hard_link_count()? != 1 {
        return Err(invalid("linked legacy marker"));
    }
    let displaced = format!(".unica-seal-{}-{}", origin.core, origin.generation);
    let source = provider.retain_directory_child(OsStr::new(&displaced))?;
    marker.validate_named_identity()?;
    inspect_stamp(&source, origin, marker.identity().stable_bytes())
}

fn if_present<T>(value: io::Result<T>) -> io::Result<Option<T>> {
    match value {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn inspect_stamp(
    source: &StateDirectory,
    origin: &Origin,
    namespace: [u8; 16],
) -> io::Result<Option<SourceStamp>> {
    source.verify_owner_only()?;
    if source.identity().stable_bytes() != origin.source {
        return Ok(None);
    }
    let receipts = if_present(source.retain_directory_child(OsStr::new("receipts")))?;
    let generation = if let Some(receipts) = &receipts {
        receipts.verify_owner_only()?;
        let generation = if_present(receipts.retain_regular_child(OsStr::new("generation")))?;
        let observed = generation
            .as_ref()
            .map(|file| -> io::Result<Generation> {
                let mut reader = file.open_named_identity_for_read()?;
                reader.verify_owner_only()?;
                if reader.hard_link_count()? != 1 {
                    return Err(invalid("linked receipt generation"));
                }
                let stamp = reader.stamp()?;
                // The ledger writes a decimal u64 followed by a newline. Even a
                // corrupt larger file costs only that fixed envelope to identify.
                let mut bytes = Vec::new();
                Read::by_ref(&mut reader)
                    .take(u64::from(u64::MAX.ilog10()) + 2)
                    .read_to_end(&mut bytes)?;
                let length = reader.metadata()?.len();
                if reader.stamp()? != stamp {
                    return Err(invalid("receipt generation changed during lookup"));
                }
                file.validate_named_identity()?;
                Ok(Generation {
                    file: file.identity().stable_bytes(),
                    length,
                    digest: Sha256::digest(bytes).into(),
                })
            })
            .transpose()?;
        receipts.validate_named_identity()?;
        observed
    } else {
        None
    };
    // A live or replaced endpoint belongs to another admission interval.
    // Its bearer and contents are never read.
    let endpoint = if_present(source.retain_regular_child(OsStr::new("endpoint.json")))?
        .map(|f| f.identity().stable_bytes());
    source.validate_named_identity()?;
    Ok(Some(SourceStamp {
        namespace,
        endpoint,
        receipts: receipts.map(|d| d.identity().stable_bytes()),
        generation,
    }))
}

pub(super) fn qualify<T>(
    publisher: Option<Publisher<'_>>,
    provider: &StateDirectory,
    vault: &StateDirectory,
    origin: &Origin,
    source: &StateDirectory,
    cutoff: Instant,
    admit: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    let failure = match admit() {
        Err(e) if e.kind() == io::ErrorKind::InvalidData => e,
        result => return result,
    };
    let Some(publisher) = publisher else {
        return Err(failure);
    };
    let Some(stamp) = source_stamp(provider, origin)? else {
        return Err(failure);
    };
    if source.identity().stable_bytes() != origin.source {
        return Err(failure);
    }
    // Invalid capacity or raw closure need not invalidate the canonical
    // Task witnesses. No UUID is inferred from an unrecognized file name.
    let census = match inspect_v5_archive_origin(source, origin.core.digest(), cutoff) {
        Ok(entries) => Census::Complete {
            handles: entries
                .into_iter()
                .map(|e| Handle {
                    task: e.key.reserved_task_id(),
                    scope: e.key.request_scope_hash().clone(),
                })
                .collect(),
        },
        Err(V5ArchiveReadError::DeadlineExceeded) => return Err(failure),
        Err(_) => Census::Unreadable,
    };
    let reason = failure
        .get_ref()
        .and_then(|e| e.downcast_ref::<Reason>())
        .copied()
        .unwrap_or(Reason::InvalidHistory);
    let record = Refusal {
        schema: 1,
        build: publisher.own.clone(),
        instance: publisher.instance,
        origin: origin.clone(),
        source: stamp,
        reason,
        census,
    };
    let name = name(publisher.own, &origin.core);
    let mode = match prior::<Refusal>(vault, &name, cutoff)? {
        Some((_, expected)) => PublishMode::Replace { expected },
        None => PublishMode::CreateNew,
    };
    source.validate_named_identity()?;
    check_time(cutoff)?;
    publish_json(vault, &name, &record, mode)?;
    Err(failure)
}

pub(super) fn observe(
    provider: &StateDirectory,
    vault: &StateDirectory,
    origin: &CoreIdentity,
    request: &RetainedRequest<'_>,
) -> Result<Option<V5ArchiveReadError>, V5ArchiveReadError> {
    use V5ArchiveReadError::InvalidHistory;
    let lookup = |_: io::Error| InvalidHistory;
    let Some((refusal, _)) =
        prior::<Refusal>(vault, &name(request.own, origin), request.cutoff).map_err(lookup)?
    else {
        return Ok(None);
    };
    if refusal.build != *request.own
        || refusal.instance != request.instance
        || refusal.origin.core != *origin
    {
        return Ok(None);
    }
    let intent = format!("origin-{origin}.json");
    let Some((bound, _)) = prior::<Origin>(vault, &intent, request.cutoff).map_err(lookup)? else {
        return Ok(None);
    };
    if refusal.origin != bound
        || source_stamp(provider, &bound).map_err(lookup)? != Some(refusal.source)
    {
        return Ok(None);
    }
    if refusal.schema != 1 {
        return Err(InvalidHistory);
    }
    Ok(Some(classify(
        refusal.census,
        refusal.reason,
        request.task,
        request.workspace_hint,
    )))
}

fn classify(
    census: Census,
    reason: Reason,
    task: TaskId,
    workspace_hint: &str,
) -> V5ArchiveReadError {
    use V5ArchiveReadError::{InvalidHistory, NotFound, ScopeMismatch, UnsupportedAuthority};
    let Census::Complete { handles } = census else {
        // No statement about this particular Task can be made from a census
        // that could not be decoded.
        return InvalidHistory;
    };
    if handles
        .windows(2)
        .any(|pair| pair[0].task.to_string() >= pair[1].task.to_string())
    {
        return InvalidHistory;
    }
    let task = task.to_string();
    let Ok(i) = handles.binary_search_by_key(&task, |e| e.task.to_string()) else {
        return NotFound;
    };
    if !request_scope_hash(workspace_hint).is_ok_and(|scope| scope == handles[i].scope) {
        return ScopeMismatch;
    }
    match reason {
        Reason::InvalidHistory => InvalidHistory,
        Reason::UnsupportedAuthority => UnsupportedAuthority,
    }
}

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[test]
fn only_a_complete_census_can_report_that_a_requested_task_does_not_exist() {
    let task = TaskId::new();
    let complete = Census::Complete { handles: vec![] };
    assert_eq!(
        classify(complete, Reason::InvalidHistory, task, "scope"),
        V5ArchiveReadError::NotFound
    );
    assert_eq!(
        classify(Census::Unreadable, Reason::InvalidHistory, task, "scope"),
        V5ArchiveReadError::InvalidHistory
    );
}
