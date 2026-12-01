//! Shared external-owner observations over the actor's retained source directory.

use std::path::{Path, PathBuf};
use unica_execution_contract::view_error::ViewError;
use unica_refusal::RefusalDetail;
use unica_source_contract::proposal::{ApplyPlanError, ApplyPlanErrorKind, ApplyProposal};
use unica_source_contract::{read::SourceDirectory, SourceSetKind};
use unica_source_designer::external_artifact::{
    ExternalArtifactBinding, ExternalArtifactInventory,
};

pub fn read_inventory(
    root: &SourceDirectory,
    source_kind: SourceSetKind,
    checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
) -> Result<ExternalArtifactInventory, ViewError> {
    read_inventory_with_limit(root, source_kind, None, checkpoint)
}

pub fn read_inventory_with_limit(
    root: &SourceDirectory,
    source_kind: SourceSetKind,
    descriptor_byte_limit: Option<usize>,
    checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
) -> Result<ExternalArtifactInventory, ViewError> {
    checkpoint()?;
    let names = root
        .read_immediate_names_with_limit(None, || {
            checkpoint().map_err(|error| {
                std::io::Error::new(std::io::ErrorKind::Interrupted, error.to_string())
            })
        })
        .map_err(|error| {
            checkpoint().err().unwrap_or_else(|| {
                ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string())
            })
        })?;
    let mut inventory = ExternalArtifactInventory::default();
    for name in names {
        checkpoint()?;
        let relative = PathBuf::from(&name);
        if relative
            .extension()
            .is_none_or(|extension| !extension.eq_ignore_ascii_case("xml"))
        {
            continue;
        }
        let mut bytes = Vec::new();
        let mut interrupted = None;
        let visited = root.visit_relative_regular_chunks(
            &relative,
            || {
                checkpoint().map_err(|error| {
                    interrupted = Some(error);
                    std::io::Error::other("external descriptor read interrupted")
                })
            },
            |chunk| {
                if descriptor_byte_limit
                    .is_some_and(|limit| chunk.len() > limit.saturating_sub(bytes.len()))
                {
                    return Err(std::io::Error::other(
                        "external descriptor exceeds the byte limit",
                    ));
                }
                bytes
                    .try_reserve(chunk.len())
                    .map_err(std::io::Error::other)?;
                bytes.extend_from_slice(chunk);
                Ok(())
            },
        );
        if let Some(error) = interrupted {
            return Err(error);
        }
        visited.map_err(|error| {
            ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string())
        })?;
        checkpoint()?;
        add_descriptor(&mut inventory, source_kind, &relative, &bytes)
            .map_err(|message| ViewError::detailed(RefusalDetail::SourceUnreadable, message))?;
    }
    checkpoint()?;
    Ok(inventory)
}

/// Retain every candidate that proves uniqueness and the source-set profile.
/// The original overlay still owns the planned write to the selected owner.
pub(crate) fn staged_inventory(
    staged: &mut ApplyProposal<'_>,
    source_kind: SourceSetKind,
    at: &str,
) -> Result<ExternalArtifactInventory, ApplyPlanError> {
    let invalid =
        |message| ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(at);
    let staging = |error| ApplyPlanError::staging(error, at);
    let mut inventory = ExternalArtifactInventory::default();
    for relative in staged
        .child_names(Path::new(""))
        .map_err(staging)?
        .into_iter()
        .map(PathBuf::from)
    {
        if relative
            .extension()
            .is_none_or(|extension| !extension.eq_ignore_ascii_case("xml"))
        {
            continue;
        }
        let bytes = staged
            .read_guarded_bounded(&relative, usize::MAX)
            .map_err(staging)?
            .ok_or_else(|| {
                invalid(format!(
                    "external descriptor {} disappeared while planning",
                    relative.display()
                ))
            })?;
        add_descriptor(&mut inventory, source_kind, &relative, &bytes).map_err(invalid)?;
    }
    Ok(inventory)
}

fn add_descriptor(
    inventory: &mut ExternalArtifactInventory,
    source_kind: SourceSetKind,
    relative: &Path,
    bytes: &[u8],
) -> Result<(), String> {
    if let Some(binding) = ExternalArtifactBinding::from_descriptor(source_kind, relative, bytes)? {
        inventory.insert(binding)?;
    }
    Ok(())
}
