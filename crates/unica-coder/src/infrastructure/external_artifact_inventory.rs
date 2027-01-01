//! Shared external-owner observations over the actor's retained source directory.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use unica_execution_contract::view_error::ViewError;
use unica_refusal::RefusalDetail;
use unica_source_contract::portable_path::PortablePathExt;
use unica_source_contract::proposal::{ApplyPlanError, ApplyPlanErrorKind, ApplyProposal};
use unica_source_contract::{
    read::{SourceDirectory, SourceEntry, SourceNameComparator},
    SourceSetKind,
};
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
    read_observed_inventory(
        root,
        source_kind,
        descriptor_byte_limit,
        checkpoint,
        &mut |_, _| {},
        &mut |_| {},
    )
}

pub(crate) fn read_inventory_for_write(
    root: &SourceDirectory,
    source_kind: SourceSetKind,
    checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
) -> Result<(ExternalArtifactInventory, Option<SourceNameComparator>), ViewError> {
    let comparator = root.child_name_comparator().ok();
    let mut writable_inputs = comparator.is_some();
    let inventory = read_observed_inventory(
        root,
        source_kind,
        None,
        checkpoint,
        &mut |relative, is_xml| {
            let name = relative.as_os_str();
            // The staged namespace omits only the generated directory. Other
            // immediate members may not be reparse points or special entries.
            let generated = comparator.as_ref().and_then(|comparator| {
                comparator
                    .names_equivalent(name, OsStr::new(unica_workspace::paths::GENERATED_DIR_NAME))
                    .ok()
            });
            writable_inputs &= match generated {
                Some(true) => true,
                Some(false) if is_xml => matches!(
                    root.open_relative_regular_nofollow(relative)
                        .and_then(|file| file.hard_link_count()),
                    Ok(1)
                ),
                Some(false) => matches!(
                    root.retain_immediate_child_nofollow(name),
                    Ok(SourceEntry::RegularFile(_) | SourceEntry::Directory(_))
                ),
                None => false,
            };
        },
        &mut |_| {},
    )?;
    Ok((inventory, comparator.filter(|_| writable_inputs)))
}

pub(super) fn read_observed_inventory(
    root: &SourceDirectory,
    source_kind: SourceSetKind,
    descriptor_byte_limit: Option<usize>,
    checkpoint: &mut dyn FnMut() -> Result<(), ViewError>,
    observe_entry: &mut dyn FnMut(&Path, bool),
    observe_descriptor: &mut dyn FnMut(&[u8]),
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
        let is_xml = relative
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("xml"));
        observe_entry(&relative, is_xml);
        if !is_xml {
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
        observe_descriptor(&bytes);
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
                    relative.portable()
                ))
            })?;
        add_descriptor(&mut inventory, source_kind, &relative, &bytes).map_err(invalid)?;
    }
    Ok(inventory)
}

/// Select a single external payload from the preimages retained by a write plan.
pub(crate) fn staged_write_owner(
    staged: &mut ApplyProposal<'_>,
    authority: &dyn unica_source_contract::proposal::ApplySourceAuthority,
    target: &unica_address::source_target::MetadataAddress,
    at: &str,
) -> Result<ExternalArtifactBinding, ApplyPlanError> {
    let invalid =
        |message| ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(at);
    let inventory = staged_inventory(staged, authority.source_kind(), at)?;
    let format = authority.expected_format();
    if let Some(binding) = inventory
        .iter()
        .find(|binding| binding.version() != Some(format))
    {
        return Err(invalid(format!(
            "external write requires literal XML format {format}; {} has version {}",
            binding.descriptor().portable(),
            binding.version().unwrap_or("1.0")
        )));
    }
    let (_, name, _) =
        unica_source_designer::layout::external_owner_parts(target, authority.source_kind())
            .map_err(invalid)?;
    let root = authority.source_reader();
    let comparator = root
        .child_name_comparator()
        .map_err(|error| invalid(error.to_string()))?;
    let owner = inventory
        .owner_with_exclusive_payload(name, |left, right| comparator.names_equivalent(left, right))
        .map_err(invalid)?
        .ok_or_else(|| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::NotFound,
                format!("external owner `{target}` was not found"),
            )
            .at_path(at)
        })?;
    if comparator
        .names_equivalent(
            owner.payload().as_os_str(),
            OsStr::new(unica_workspace::paths::GENERATED_DIR_NAME),
        )
        .map_err(|error| invalid(error.to_string()))?
    {
        return Err(invalid(
            "external owner uses the generated directory".to_string(),
        ));
    }
    if shared_payload_directory(&root, &inventory, owner)
        .map_err(|error| invalid(error.to_string()))?
    {
        return Err(invalid(format!(
            "external owner `{name}` shares its physical payload directory with another owner"
        )));
    }
    Ok(owner.clone())
}

pub(crate) fn shared_payload_directory(
    root: &SourceDirectory,
    inventory: &ExternalArtifactInventory,
    owner: &ExternalArtifactBinding,
) -> std::io::Result<bool> {
    // Name comparison does not observe short DOS names on NTFS.
    let directory = |binding: &ExternalArtifactBinding| match root
        .retain_immediate_child_nofollow(binding.payload().as_os_str())
    {
        Ok(SourceEntry::Directory(directory)) => Ok(Some(directory)),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    };
    let Some(physical) = directory(owner)? else {
        return Ok(false);
    };
    for other in inventory
        .iter()
        .filter(|other| other.name() != owner.name())
    {
        if directory(other)?.is_some_and(|other| other.identity() == physical.identity()) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn is_managed_form_descriptor(bytes: &[u8]) -> bool {
    crate::infrastructure::family_codecs::metadata_read_codec()
        .form_profile(bytes)
        .is_ok_and(|profile| {
            profile == unica_metadata::validation_subject::MetadataChildProfile::Form
        })
}

pub(crate) fn has_literal_managed_form_format(path: &Path, bytes: &[u8], format: &str) -> bool {
    use unica_source_designer::owner::{parse_platform_xml_document, MANAGED_FORM_ROOT};
    let Ok((text, document)) = parse_platform_xml_document(path, bytes) else {
        return false;
    };
    let root = document.root_element();
    root.has_tag_name((MANAGED_FORM_ROOT.namespace, MANAGED_FORM_ROOT.local_name))
        && unica_source_designer::roots::root_version_literal(text, root).as_deref() == Some(format)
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
