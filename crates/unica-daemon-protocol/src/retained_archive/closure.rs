//! Physical closure of a settled legacy namespace. The semantic census checks
//! the receipt, Task and handoff codecs; this pass binds their exact bytes.
use super::{check_time, invalid};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::time::Instant;
use unica_execution::receipt_ledger::{ArtifactSha256, ReceiptKeyDigest};
use unica_execution_contract::invocation::TaskId;
use unica_workspace::state_fs::{self, PublishMode, Stage, StateDirectory, StateFile};
use uuid::Uuid;

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Closure {
    // An explicit directory row also attests an empty store.
    entries: BTreeMap<String, Option<ArtifactSha256>>,
}

impl Closure {
    pub(super) fn scan(source: &StateDirectory, cutoff: Instant) -> io::Result<Self> {
        let mut entries = BTreeMap::new();
        visit(source, None, "", &mut entries, cutoff)?;
        Ok(Self { entries })
    }

    pub(super) fn copy_to(
        &self,
        source: &StateDirectory,
        copy: &StateDirectory,
        cutoff: Instant,
    ) -> io::Result<()> {
        let mut observed = BTreeMap::new();
        visit(source, Some(copy), "", &mut observed, cutoff)?;
        if observed != self.entries || Self::scan(copy, cutoff)? != *self {
            return Err(invalid("sealed history bytes changed while copying"));
        }
        Ok(())
    }
}

enum Entry {
    Directory,
    File,
    Lock,
}

fn classify(directory: &str, name: &str) -> io::Result<Entry> {
    use Entry::*;
    match (directory, name) {
        ("", ".receipt-authority" | "receipts" | "tasks" | "task-lifecycle-links"
            | "capacity-observation" | "project-health") | ("receipts", "active") => Ok(Directory),
        ("", ".daemon-spawn.lock") | (".receipt-authority", ".receipt-authority.lock")
        | ("tasks", ".task-store-v5.lock") | ("receipts", ".receipt-ledger.lock")
        | ("task-lifecycle-links", ".task-lifecycle-link-v5.lock")
        | ("capacity-observation", ".capacity-writer.lock") => Ok(Lock),
        ("receipts", "generation") | ("task-lifecycle-links", "task-lifecycle-links-v1.json")
        | ("capacity-observation", "snapshot-v1.json") => Ok(File),
        ("tasks", _) if name.strip_suffix(".json").is_some_and(|id| id.parse::<TaskId>().is_ok()) => Ok(File),
        ("receipts/active", _) if name.strip_suffix(".json").is_some_and(|id|
            id.parse::<ReceiptKeyDigest>().is_ok() ||
            id.strip_prefix("receipt-batch.").is_some_and(|uuid| uuid.parse::<TaskId>().is_ok())
        ) => Ok(File),
        _ => Err(invalid("unknown or unsettled entry in the legacy closure")),
    }
}

fn visit(
    source: &StateDirectory,
    copy: Option<&StateDirectory>,
    relative: &str,
    entries: &mut BTreeMap<String, Option<ArtifactSha256>>,
    cutoff: Instant,
) -> io::Result<()> {
    source.verify_owner_only()?;
    source.validate_named_identity()?;
    source.visit_immediate_names(|entry| -> io::Result<()> {
        check_time(cutoff)?;
        let name = entry.to_str().ok_or_else(|| invalid("non UTF-8 legacy name"))?;
        let kind = classify(relative, name)?;
        let path = if relative.is_empty() { name.to_owned() } else { format!("{relative}/{name}") };
        let digest = match kind {
            Entry::Directory => {
                let directory = source.retain_directory_child(&entry)?;
                let target = copy.map(|parent| state_fs::create_owner_only_directory(parent, &entry)).transpose()?;
                visit(&directory, target.as_ref(), &path, entries, cutoff)?;
                None
            }
            Entry::File | Entry::Lock => {
                let file = source.retain_regular_child(&entry)?;
                if matches!(kind, Entry::Lock) && file.open_retained_handle()?.metadata()?.len() != 0 {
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
        state_fs::flush_directory(copy)?;
    }
    check_time(cutoff)
}

fn copy_file(file: &StateFile, copy: Option<&StateDirectory>, name: &OsStr, cutoff: Instant) -> io::Result<ArtifactSha256> {
    let mut input = file.open_named_identity_for_read()?;
    input.verify_owner_only()?;
    if input.hard_link_count()? != 1 {
        return Err(invalid("multiply linked legacy record"));
    }
    let before = input.stamp()?;
    let mut stage = copy.map(|dir| Stage::create(dir, OsStr::new(&format!(".stage.{}", Uuid::new_v4())))).transpose()?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 8192];
    loop {
        check_time(cutoff)?;
        let read = input.read(&mut buffer)?;
        if read == 0 { break; }
        digest.update(&buffer[..read]);
        if let Some(stage) = &mut stage { stage.write_all(&buffer[..read])?; }
    }
    file.validate_named_identity()?;
    if input.stamp()? != before {
        return Err(invalid("legacy record changed while being read"));
    }
    if let Some(stage) = stage {
        stage.seal()?.publish(name, PublishMode::CreateNew).map_err(io::Error::other)?;
    }
    Ok(ArtifactSha256::from_sha256(digest.finalize().into()))
}
