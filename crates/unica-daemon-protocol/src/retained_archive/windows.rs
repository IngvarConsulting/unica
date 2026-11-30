//! Windows keeps the old directory in place. Its ACL excludes the released
//! daemon and collector after the complete archive and its intent are durable.
use super::{
    check_time, generation_name, invalid, load, prior, publish_json, sync_intent, write_archive,
    Manifest, Origin,
};
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::io;
use std::time::Instant;
use unica_execution::receipt_ledger::ArtifactSha256;
use unica_workspace::state_fs::{self, FileIdentity, PublishMode, StateDirectory, StateHandle};
use uuid::Uuid;

const INTENT: &str = "windows-seal-v1.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreparedSeal {
    origin: Origin,
    manifest: [u8; 16],
    digest: ArtifactSha256,
}

fn busy() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "previous daemon still owns its history",
    )
}

/// These are the objects old Windows participants actually lock. Do not
/// create a missing one or retain its parent after admission: the exclusive
/// root open must conflict with every other process holding the old directory.
fn lock_origin(source: &StateDirectory) -> io::Result<Vec<StateHandle>> {
    let locks = [
        (None, ".daemon-spawn.lock"),
        (Some(".receipt-authority"), ".receipt-authority.lock"),
        (Some("receipts"), ".receipt-ledger.lock"),
        (Some("tasks"), ".task-store-v5.lock"),
        (Some("task-lifecycle-links"), ".task-lifecycle-link-v5.lock"),
    ];
    locks
        .into_iter()
        .map(|(subdirectory, name)| {
            let directory = match subdirectory {
                Some(name) => source.retain_directory_child(OsStr::new(name))?,
                None => source.clone(),
            };
            directory.verify_owner_only()?;
            let file = state_fs::open_existing_history_lock(
                &directory.open_retained_handle()?,
                OsStr::new(name),
            )?;
            state_fs::verify_state_owner_only(&file)?;
            file.try_lock_exclusive().map_err(|error| {
                if state_fs::is_file_lock_contended(&error) {
                    busy()
                } else {
                    error
                }
            })?;
            let named = directory.retain_regular_child(OsStr::new(name))?;
            if named.identity() != state_fs::state_file_identity(&file)? {
                return Err(invalid("legacy lock file identity changed"));
            }
            Ok(file)
        })
        .collect()
}

fn open_generation(vault: &StateDirectory, origin: &Origin) -> io::Result<Option<StateDirectory>> {
    match vault.retain_directory_child(OsStr::new(&generation_name(origin))) {
        Ok(generation) => {
            generation.verify_owner_only()?;
            Ok(Some(generation))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn verify_prepared(
    generation: &StateDirectory,
    origin: &Origin,
    seal: &PreparedSeal,
    cutoff: Instant,
) -> io::Result<Manifest> {
    let (manifest, identity, digest) = load::<Manifest>(generation, "manifest.json", cutoff)?;
    if &seal.origin != origin
        || manifest.origin != *origin
        || identity.stable_bytes() != seal.manifest
        || digest != seal.digest
        || manifest.digest()? != digest
    {
        return Err(invalid(
            "prepared Windows archive does not match the seal intent",
        ));
    }
    let raw = generation.retain_directory_child(OsStr::new("raw"))?;
    if Manifest::inspect(&raw, origin, cutoff, None)? != manifest {
        return Err(invalid("prepared Windows archive bytes changed"));
    }
    Ok(manifest)
}

fn has_only_archive_files(generation: &StateDirectory) -> io::Result<bool> {
    let mut names = std::collections::BTreeSet::from([
        std::ffi::OsString::from("raw"),
        std::ffi::OsString::from("manifest.json"),
        std::ffi::OsString::from(INTENT),
    ]);
    let mut unknown = false;
    generation.visit_immediate_names(|name| -> io::Result<()> {
        unknown |= !names.remove(&name);
        Ok(())
    })?;
    Ok(!unknown && names.is_empty())
}

fn prepare_generation(
    vault: &StateDirectory,
    source: &StateDirectory,
    origin: Origin,
    intent_identity: FileIdentity,
    mut manifest: Manifest,
    cutoff: Instant,
) -> io::Result<Manifest> {
    if let Some(previous) = open_generation(vault, &origin)? {
        let mut can_remove = false;
        if let Some((seal, id)) = prior::<PreparedSeal>(&previous, INTENT, cutoff)? {
            // A Busy gate or a process exit can leave a complete copy behind.
            // It is usable only if it matches the freshly admitted live source.
            if seal.origin != origin {
                return Err(invalid("prepared archive belongs to a different origin"));
            }
            if seal.digest == manifest.digest()? {
                let prepared = verify_prepared(&previous, &origin, &seal, cutoff)?;
                if prepared != manifest {
                    return Err(invalid(
                        "prepared Windows census does not match the live origin",
                    ));
                }
                sync_intent(&previous, INTENT, id)?;
                return Ok(manifest);
            }
            // The older generation is disposable only if its entire closure
            // still matches the successful preparation.
            can_remove = verify_prepared(&previous, &origin, &seal, cutoff).is_ok()
                && has_only_archive_files(&previous).unwrap_or(false);
        }

        // The previous uncommitted generation can contain a partial copy or
        // an older census. Give the current closure a new immutable directory.
        manifest.origin.generation = Uuid::new_v4();
        let owner_intent = format!("origin-{}.json", origin.core);
        let id = publish_json(
            vault,
            &owner_intent,
            &manifest.origin,
            PublishMode::Replace {
                expected: intent_identity,
            },
        )?;
        sync_intent(vault, &owner_intent, id)?;
        if can_remove {
            let name = generation_name(&origin);
            if let Err(error) =
                vault.remove_retained_directory_tree_child(OsStr::new(&name), &previous)
            {
                eprintln!("unica daemon: obsolete Windows archive stage preserved ({error})");
            }
        }
    }

    let (generation, identity, digest) = write_archive(
        vault,
        source,
        &manifest,
        cutoff,
        Some(&manifest.origin.core),
    )?;
    let seal = PreparedSeal {
        origin: manifest.origin.clone(),
        manifest: identity.stable_bytes(),
        digest,
    };
    let id = publish_json(&generation, INTENT, &seal, PublishMode::CreateNew)?;
    sync_intent(&generation, INTENT, id)?;
    Ok(manifest)
}

pub(super) fn prepare_archive(
    provider: &StateDirectory,
    vault: &StateDirectory,
    origin: Origin,
    intent_identity: FileIdentity,
    cutoff: Instant,
    admit: impl FnOnce(&Origin, &StateDirectory) -> io::Result<Manifest>,
) -> io::Result<Manifest> {
    let live = format!("daemon-p5-{}", origin.core);
    let live = OsStr::new(&live);
    let (identity, fenced) =
        state_fs::observe_in_place_history_origin(provider, live).map_err(|error| {
            if state_fs::is_file_sharing_violation(&error) {
                busy()
            } else {
                error
            }
        })?;
    if identity != origin.fence_request().source_identity {
        return Err(invalid("legacy Windows directory identity changed"));
    }
    if fenced {
        let generation = open_generation(vault, &origin)?
            .ok_or_else(|| invalid("fenced Windows origin lost its staged archive"))?;
        let (seal, id) = prior::<PreparedSeal>(&generation, INTENT, cutoff)?
            .ok_or_else(|| invalid("fenced Windows origin has no seal intent"))?;
        let manifest = verify_prepared(&generation, &origin, &seal, cutoff)?;
        sync_intent(&generation, INTENT, id)?;
        check_time(cutoff)?;
        state_fs::resume_in_place_history_seal(provider, live, identity)?;
        return Ok(manifest);
    }

    let source = provider.retain_directory_child(live).map_err(|error| {
        if state_fs::is_file_sharing_violation(&error) {
            busy()
        } else {
            error
        }
    })?;
    if source.identity() != identity {
        return Err(invalid("legacy Windows directory identity changed"));
    }
    let _locks = lock_origin(&source)?;
    let manifest = admit(&origin, &source)?;
    let manifest = prepare_generation(vault, &source, origin, intent_identity, manifest, cutoff)?;
    source.validate_named_identity()?;
    // Only the independent lock-file handles survive. An already opened
    // legacy source DELETE/LIST handle prevents the following exclusive open.
    drop(source);
    check_time(cutoff)?;
    state_fs::seal_in_place_history_origin(provider, live, identity).map_err(|error| {
        if state_fs::is_file_sharing_violation(&error) {
            busy()
        } else {
            error
        }
    })?;
    Ok(manifest)
}

pub(super) fn verify_committed_seal(
    provider: &StateDirectory,
    vault: &StateDirectory,
    origin: &Origin,
    digest: &ArtifactSha256,
    cutoff: Instant,
) -> io::Result<FileIdentity> {
    state_fs::verify_in_place_history_parent(provider)?;
    let live = format!("daemon-p5-{}", origin.core);
    if origin.provider != provider.identity().stable_bytes() {
        return Err(invalid("Windows archive belongs to a different provider"));
    }
    let (identity, fenced) =
        state_fs::observe_in_place_history_origin(provider, OsStr::new(&live))?;
    if !fenced || identity != origin.fence_request().source_identity {
        return Err(invalid("legacy Windows directory is not sealed"));
    }
    let generation = open_generation(vault, origin)?
        .ok_or_else(|| invalid("sealed Windows archive generation is absent"))?;
    let (seal, _) = prior::<PreparedSeal>(&generation, INTENT, cutoff)?
        .ok_or_else(|| invalid("sealed Windows archive lost its intent"))?;
    let manifest = generation.retain_regular_child(OsStr::new("manifest.json"))?;
    if seal.origin != *origin
        || seal.digest != *digest
        || seal.manifest != manifest.identity().stable_bytes()
    {
        return Err(invalid("Windows archive is not bound to its seal intent"));
    }
    generation.validate_named_identity()?;
    Ok(identity)
}

#[cfg(test)]
#[path = "../../tests/platform/retained_archive_windows.rs"]
mod tests;
