//! Copy a registered object through the same guarded proposal as its registration.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use unica_address::address::NodeKind;
use unica_source_designer::registration::{
    cf_edit_child_name_key, copied_object_registration_image,
};

pub(super) fn stage<R: MetadataPlanningRead>(
    reader: &R,
    staged: &mut ApplyProposal<'_>,
    authority: &dyn ApplySourceAuthority,
    kind: NodeKind,
    from: &MetadataAddress,
    name: &str,
    op_index: usize,
) -> Result<ProvisionalApplyEffect, ApplyPlanError> {
    let at = format!("ops[{op_index}].args.values.from");
    let to = format!("ops[{op_index}].args.values.name");
    let invalid = |message: String| {
        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(&at)
    };
    let occupied = || {
        ApplyPlanError::new(
            ApplyPlanErrorKind::InvalidState,
            format!(
                "the name or path for {}.{name} is already occupied",
                kind.as_str()
            ),
        )
        .at_path(&to)
    };
    let Some((_, source_name)) = from
        .as_str()
        .split_once('.')
        .filter(|(tag, _)| *tag == kind.as_str())
    else {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::BadValue,
            "the source must have the same kind as the destination collection",
        )
        .at_path(&at));
    };
    if authority.source_kind() != SourceSetKind::Configuration {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::BadValue,
            "object.copy requires a main configuration",
        )
        .at_path(&at));
    }

    let owner_path = Path::new("Configuration.xml");
    let owner_bytes = staged
        .read(owner_path)
        .map_err(|e| ApplyPlanError::staging(e, &at))?
        .ok_or_else(|| invalid("the configuration descriptor is missing".to_string()))?;
    let owner = unica_source_designer::owner::prove_already_read_source_set_owner(
        owner_path,
        &owner_bytes,
        SourceSetKind::Configuration,
    )
    .map_err(|error| invalid(error.message))?;
    if owner.is_configuration_extension() {
        return Err(invalid(
            "object.copy requires an ordinary configuration descriptor".to_owned(),
        ));
    }
    if !owner.registers(kind.as_str(), source_name) {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::NotFound,
            format!("the configuration does not register {from}"),
        )
        .at_path(&at));
    }
    let name_key = cf_edit_child_name_key(name);
    if owner.registrations().any(|(tag, registered)| {
        tag == kind.as_str() && cf_edit_child_name_key(registered) == name_key
    }) {
        return Err(occupied());
    }
    let layout = unica_source_designer::layout::metadata_kind(kind.as_str())
        .ok_or_else(|| invalid(format!("missing layout for {}", kind.as_str())))?;
    let collection_dir = Path::new(layout.directory);
    let name_xml_key = format!("{name_key}.xml");
    let conflicts = |candidate: &std::ffi::OsStr| {
        candidate.to_str().is_some_and(|component| {
            let key = cf_edit_child_name_key(component);
            key == name_key || key == name_xml_key
        })
    };
    if staged
        .child_names(collection_dir)
        .map_err(|e| ApplyPlanError::staging(e, &to))?
        .iter()
        .any(|child| conflicts(child))
    {
        return Err(occupied());
    }
    let owner_postimage =
        copied_object_registration_image(&owner_bytes, kind.as_str(), source_name, name, op_index)?
            .ok_or_else(occupied)?;

    let source_dir = collection_dir.join(source_name);
    let descriptor = source_dir.with_extension("xml");
    let mut inputs: BTreeSet<PathBuf> = staged
        .enumerate_tree(&source_dir)
        .map_err(|e| ApplyPlanError::staging(e, &at))?
        .into_iter()
        .collect();
    for change in staged.planned_changes() {
        let relative = &change.relative_path;
        if let Ok(tail) = relative.strip_prefix(collection_dir) {
            if tail.iter().next().is_some_and(conflicts)
                && matches!(change.current, StagedFileState::Bytes(_))
            {
                return Err(occupied());
            }
        }
        if relative.starts_with(&source_dir) {
            match change.current {
                StagedFileState::Bytes(_) => {
                    inputs.insert(change.relative_path);
                }
                StagedFileState::Absent => {
                    inputs.remove(relative);
                }
            }
        }
    }
    inputs.insert(descriptor);
    let mut files = BTreeMap::new();
    for path in inputs {
        let bytes = staged
            .read_guarded_bounded(&path, usize::MAX)
            .map_err(|e| ApplyPlanError::staging(e, &at))?
            .ok_or_else(|| {
                invalid(format!(
                    "missing {} file: {}",
                    kind.as_str().to_ascii_lowercase(),
                    path.portable()
                ))
            })?;
        if path.extension().is_some_and(|ext| ext == "xml") {
            reader.check_copy_xml_profile(&path, &bytes, &at)?;
        }
        files.insert(path, bytes);
    }
    // A former copy may have been renamed with all its UUIDs intact.
    // The token retains this plan's output, including its one fresh seed.
    let seed = reader.fresh_uuid();
    let copies =
        crate::document_copy::copy_files(kind, source_name, name, files, &seed).map_err(invalid)?;
    let mut touched = Vec::with_capacity(copies.len() + 1);
    for (path, bytes) in copies {
        staged
            .create(&path, bytes)
            .map_err(|e| ApplyPlanError::staging(e, &to))?;
        touched.push(path);
    }
    staged
        .replace(owner_path, &owner_bytes, owner_postimage)
        .map_err(|e| ApplyPlanError::staging(e, &to))?;
    touched.push(owner_path.to_path_buf());
    Ok(ProvisionalApplyEffect::spanning(
        touched,
        DomainEvent::new(
            DomainEventKind::MetadataChanged,
            format!("{}.{name}", kind.as_str()),
        ),
        op_index,
    ))
}
