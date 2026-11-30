//! Copy one registered document through the same guarded proposal as its registration.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use unica_source_designer::registration::{
    cf_edit_child_name_key, copied_document_registration_image,
};

pub(super) fn stage<R: MetadataPlanningRead>(
    reader: &R,
    staged: &mut ApplyProposal<'_>,
    authority: &dyn ApplySourceAuthority,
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
            format!("the name or path for Document.{name} is already occupied"),
        )
        .at_path(&to)
    };
    let Some(source_name) = from.as_str().strip_prefix("Document.") else {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::BadValue,
            "the source must be a document",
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
    if !owner.registers("Document", source_name) {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::NotFound,
            format!("the configuration does not register {from}"),
        )
        .at_path(&at));
    }
    let name_key = cf_edit_child_name_key(name);
    if owner.registrations().any(|(kind, registered)| {
        kind == "Document" && cf_edit_child_name_key(registered) == name_key
    }) {
        return Err(occupied());
    }
    let document_dir = Path::new("Documents");
    let name_xml_key = format!("{name_key}.xml");
    let conflicts = |candidate: &std::ffi::OsStr| {
        candidate.to_str().is_some_and(|component| {
            let key = cf_edit_child_name_key(component);
            key == name_key || key == name_xml_key
        })
    };
    if staged
        .child_names(document_dir)
        .map_err(|e| ApplyPlanError::staging(e, &to))?
        .iter()
        .any(|child| conflicts(child))
    {
        return Err(occupied());
    }

    let source_dir = document_dir.join(source_name);
    let descriptor = source_dir.with_extension("xml");
    let mut inputs: BTreeSet<PathBuf> = staged
        .enumerate_tree(&source_dir)
        .map_err(|e| ApplyPlanError::staging(e, &at))?
        .into_iter()
        .collect();
    for change in staged.planned_changes() {
        let relative = &change.relative_path;
        if let Ok(tail) = relative.strip_prefix(document_dir) {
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
            .ok_or_else(|| invalid(format!("missing document file: {}", path.portable())))?;
        if path.extension().is_some_and(|ext| ext == "xml") {
            reader.check_copy_xml_profile(&path, &bytes, &at)?;
        }
        files.insert(path, bytes);
    }
    // A former copy may have been renamed with all its UUIDs intact.
    // The token retains this plan's output, including its one fresh seed.
    let seed = reader.fresh_uuid();
    let copies =
        crate::document_copy::copy_files(source_name, name, files, &seed).map_err(invalid)?;
    let owner_postimage =
        copied_document_registration_image(&owner_bytes, name, op_index)?.ok_or_else(occupied)?;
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
        DomainEvent::new(DomainEventKind::MetadataChanged, format!("Document.{name}")),
        op_index,
    ))
}
