//! Physical closure of a settled legacy namespace. The semantic census checks
//! the receipt, Task and handoff codecs; this pass binds their exact bytes.
use super::{check_time, invalid};
use crate::identity::{
    canonical_startup_failure, CoreIdentity, ENDPOINT_FILE_NAME, MAX_STARTUP_FAILURE_RECORD_BYTES,
    STARTUP_FAILURE_FILE_NAME,
};
use crate::protocol_v5::{validate_retained_v5_endpoint, MAX_V5_ENDPOINT_RECORD_BYTES};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::time::Instant;
use unica_execution::receipt_ledger::{ArtifactSha256, ReceiptKeyDigest};
use unica_execution_contract::invocation::TaskId;
use unica_workspace::state_fs::{self, PublishMode, Stage, StateDirectory, StateFile};

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Closure {
    // An explicit directory row also attests an empty store.
    entries: BTreeMap<String, Option<ArtifactSha256>>,
}

impl Closure {
    pub(super) fn scan(
        source: &StateDirectory,
        cutoff: Instant,
        released_endpoint: Option<&CoreIdentity>,
    ) -> io::Result<Self> {
        let mut entries = BTreeMap::new();
        visit(source, None, "", &mut entries, cutoff, released_endpoint)?;
        Ok(Self { entries })
    }

    pub(super) fn copy_to(
        &self,
        source: &StateDirectory,
        copy: &StateDirectory,
        cutoff: Instant,
        released_endpoint: Option<&CoreIdentity>,
    ) -> io::Result<()> {
        let mut observed = BTreeMap::new();
        visit(
            source,
            Some(copy),
            "",
            &mut observed,
            cutoff,
            released_endpoint,
        )?;
        // Startup diagnostics and endpoint credentials stay in the original namespace.
        for name in [STARTUP_FAILURE_FILE_NAME, ENDPOINT_FILE_NAME] {
            match copy.retain_regular_child(OsStr::new(name)) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                _ => return Err(invalid("unexpected runtime metadata in the archive copy")),
            }
        }
        if observed != self.entries {
            return Err(invalid("sealed history bytes changed while copying"));
        }
        Ok(())
    }

    // The selected frame is hashed by its codec. The ledger generation and
    // the shared handoff catalog are additional witnesses for its authority.
    pub(super) fn verify_related(&self, raw: &StateDirectory, cutoff: Instant) -> io::Result<()> {
        for (directory, name) in [
            ("receipts", "generation"),
            ("task-lifecycle-links", "task-lifecycle-links-v1.json"),
        ] {
            let parent = raw.retain_directory_child(OsStr::new(directory))?;
            parent.verify_owner_only()?;
            let expected = self.entries.get(&format!("{directory}/{name}"));
            match (parent.retain_regular_child(OsStr::new(name)), expected) {
                (Err(error), None) if error.kind() == io::ErrorKind::NotFound => {}
                (Ok(file), Some(Some(digest)))
                    if &copy_file(&file, None, OsStr::new(name), cutoff)? == digest => {}
                _ => {
                    return Err(invalid(
                        "archived ledger generation or handoff catalog has changed",
                    ))
                }
            }
            parent.validate_named_identity()?;
        }
        Ok(())
    }
}

pub(super) fn directory(parent: &StateDirectory, name: &OsStr) -> io::Result<StateDirectory> {
    let child = match parent.retain_directory_child(name) {
        Ok(existing) => existing,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            state_fs::create_history_directory(parent, name)?
        }
        Err(error) => return Err(error),
    };
    child.verify_owner_only()?;
    state_fs::flush_history_directory(parent)?;
    Ok(child)
}

enum Entry {
    Directory,
    File,
    Lock,
}

// The daemon that owns capacity observation supplies the existing v1 codec.
// An unknown auxiliary record must not be fenced along with settled Tasks.
pub(super) fn check_capacity_schema(
    source: &StateDirectory,
    capacity: super::CapacityCheck,
) -> io::Result<()> {
    let check = || {
        let directory = source.retain_directory_child(OsStr::new("capacity-observation"))?;
        let file = directory.retain_regular_child(OsStr::new("snapshot-v1.json"))?;
        if !capacity(&file.open_retained_handle()?)? {
            return Err(invalid(
                "unsupported capacity observation in legacy history",
            ));
        }
        file.validate_named_identity()
    };
    match check() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn classify(directory: &str, name: &str) -> io::Result<Entry> {
    use Entry::*;
    match (directory, name) {
        (
            "",
            ".receipt-authority"
            | "receipts"
            | "tasks"
            | "task-lifecycle-links"
            | "capacity-observation"
            | "project-health",
        )
        | ("receipts", "active") => Ok(Directory),
        ("", ".daemon-spawn.lock")
        | (".receipt-authority", ".receipt-authority.lock")
        | ("tasks", ".task-store-v5.lock")
        | ("receipts", ".receipt-ledger.lock")
        | ("task-lifecycle-links", ".task-lifecycle-link-v5.lock")
        | ("capacity-observation", ".capacity-writer.lock") => Ok(Lock),
        ("receipts", "generation")
        | ("task-lifecycle-links", "task-lifecycle-links-v1.json")
        | ("capacity-observation", "snapshot-v1.json") => Ok(File),
        ("tasks", _)
            if name
                .strip_suffix(".json")
                .is_some_and(|id| id.parse::<TaskId>().is_ok()) =>
        {
            Ok(File)
        }
        ("receipts/active", _)
            if name.strip_suffix(".json").is_some_and(|id| {
                id.parse::<ReceiptKeyDigest>().is_ok()
                    || id
                        .strip_prefix("receipt-batch.")
                        .is_some_and(|uuid| uuid.parse::<TaskId>().is_ok())
            }) =>
        {
            Ok(File)
        }
        _ => Err(invalid("unknown or unsettled entry in the legacy closure")),
    }
}

fn visit(
    source: &StateDirectory,
    copy: Option<&StateDirectory>,
    relative: &str,
    entries: &mut BTreeMap<String, Option<ArtifactSha256>>,
    cutoff: Instant,
    released_endpoint: Option<&CoreIdentity>,
) -> io::Result<()> {
    source.verify_owner_only()?;
    source.validate_named_identity()?;
    source.visit_immediate_names(|entry| -> io::Result<()> {
        check_time(cutoff)?;
        let name = entry
            .to_str()
            .ok_or_else(|| invalid("non UTF-8 legacy name"))?;
        if relative.is_empty() && name == STARTUP_FAILURE_FILE_NAME {
            let record = source.retain_regular_child(&entry)?;
            let reader = record.open_named_identity_for_read()?;
            reader.verify_owner_only()?;
            let before = reader.stamp()?;
            if reader.hard_link_count()? != 1
                || !canonical_startup_failure(
                    &record.read_bounded(MAX_STARTUP_FAILURE_RECORD_BYTES)?,
                )
                || reader.stamp()? != before
            {
                return Err(invalid("unrecognized legacy startup diagnostic"));
            }
            return record.validate_named_identity();
        }
        if relative.is_empty() && name == ENDPOINT_FILE_NAME {
            let origin =
                released_endpoint.ok_or_else(|| invalid("unexpected v5 endpoint in history"))?;
            let endpoint = source.retain_regular_child(&entry)?;
            return verify_abandoned_endpoint(&endpoint, origin);
        }
        let kind = classify(relative, name)?;
        let path = if relative.is_empty() {
            name.to_owned()
        } else {
            format!("{relative}/{name}")
        };
        let digest = match kind {
            Entry::Directory => {
                let directory = source.retain_directory_child(&entry)?;
                let target = copy
                    .map(|parent| self::directory(parent, &entry))
                    .transpose()?;
                visit(&directory, target.as_ref(), &path, entries, cutoff, None)?;
                None
            }
            Entry::File | Entry::Lock => {
                let file = source.retain_regular_child(&entry)?;
                if matches!(kind, Entry::Lock)
                    && file.open_retained_handle()?.metadata()?.len() != 0
                {
                    return Err(invalid("unknown legacy ownership record"));
                }
                Some(copy_file(&file, copy, &entry, cutoff)?)
            }
        };
        if entries.insert(path, digest).is_some() {
            return Err(invalid("duplicate entry in the legacy closure"));
        }
        Ok(())
    })?;
    source.validate_named_identity()?;
    if let Some(copy) = copy {
        state_fs::flush_history_directory(copy)?;
    }
    check_time(cutoff)
}

// The caller holds the origin's actual ownership locks. A valid leftover
// publication is runtime metadata, never proof of task ownership.
fn verify_abandoned_endpoint(file: &StateFile, origin: &CoreIdentity) -> io::Result<()> {
    let mut reader = file.open_named_identity_for_read()?;
    reader.verify_owner_only()?;
    let before = reader.stamp()?;
    let mut bytes = Vec::new();
    if reader.hard_link_count()? != 1 {
        return Err(invalid("linked legacy endpoint record"));
    }
    reader
        .by_ref()
        .take((MAX_V5_ENDPOINT_RECORD_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if validate_retained_v5_endpoint(&bytes, origin).is_err() || reader.stamp()? != before {
        return Err(invalid("unrecognized abandoned v5 endpoint"));
    }
    file.validate_named_identity()
}

fn copy_file(
    file: &StateFile,
    copy: Option<&StateDirectory>,
    name: &OsStr,
    cutoff: Instant,
) -> io::Result<ArtifactSha256> {
    let mut input = file.open_named_identity_for_read()?;
    input.verify_owner_only()?;
    if input.hard_link_count()? != 1 {
        return Err(invalid("multiply linked legacy record"));
    }
    let before = input.stamp()?;
    let mut stage = None;
    let mut existing = None;
    if let Some(dir) = copy {
        let mut stage_name = std::ffi::OsString::from(".stage.");
        stage_name.push(name);
        remove_matching_prefix(dir, &stage_name, file, cutoff)?;
        match dir.retain_regular_child(name) {
            Ok(written) => existing = Some(written),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                stage = Some(Stage::create_history(dir, &stage_name)?)
            }
            Err(error) => return Err(error),
        }
    }
    let mut digest = Sha256::new();
    let mut buffer = [0; 8192];
    // Windows ownership locks exclude reads even on a different handle in
    // this process. The verified stamp already proves the empty bytes.
    if input.metadata()?.len() != 0 {
        loop {
            check_time(cutoff)?;
            let read = input.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            digest.update(&buffer[..read]);
            if let Some(stage) = &mut stage {
                stage.write_all(&buffer[..read])?;
            }
        }
    }
    file.validate_named_identity()?;
    if input.stamp()? != before {
        return Err(invalid("legacy record changed while being read"));
    }
    if let Some(stage) = stage {
        stage
            .seal()?
            .publish(name, PublishMode::CreateNew)
            .map_err(io::Error::other)?;
    }
    let digest = ArtifactSha256::from_sha256(digest.finalize().into());
    if let Some(written) = existing {
        if copy_file(&written, None, name, cutoff)? != digest {
            return Err(invalid(
                "an existing archive copy differs from its fenced source",
            ));
        }
    }
    Ok(digest)
}

// A crash may leave a prefix under the reserved staging name. Check it
// against the same retained, fenced file before discarding just that inode.
fn remove_matching_prefix(
    dir: &StateDirectory,
    name: &OsStr,
    original: &StateFile,
    cutoff: Instant,
) -> io::Result<()> {
    let partial = match dir.retain_regular_child(name) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut input = partial.open_named_identity_for_read()?;
    input.verify_owner_only()?;
    if input.hard_link_count()? != 1 {
        return Err(invalid("linked archive copy stage"));
    }
    let stamp = input.stamp()?;
    let mut source = original.open_named_identity_for_read()?;
    let mut bytes = [0; 8192];
    let mut witness = [0; 8192];
    loop {
        check_time(cutoff)?;
        let n = input.read(&mut bytes)?;
        if n == 0 {
            break;
        }
        source.read_exact(&mut witness[..n])?;
        if bytes[..n] != witness[..n] {
            return Err(invalid("unknown bytes in an interrupted archive stage"));
        }
    }
    if input.stamp()? != stamp {
        return Err(invalid("interrupted archive stage changed"));
    }
    partial.remove_named_identity()?;
    state_fs::flush_history_directory(dir)
}
