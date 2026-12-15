//! Prepares a replacement CFE for the chosen source set and seals its baseline.

use super::apply_handler::{LoadPackage, PlannedUpdate};
use super::extension_package::{validate_export, ExtensionImportDetails};
use crate::domain::apply::{ApplyRequest, ExtensionUpdate};
use crate::infrastructure::native_operations::apply_families::extension_update as sources;
use serde::Serialize;
use std::path::Path;
use unica_metadata::metadata_name_eq;
use unica_source_contract::compatibility::{CompatibilityMode, MINIMUM_EDITABLE_MODE};
use unica_source_contract::portable_path::PortablePathExt;
use unica_source_contract::proposal::{
    ApplyPlanError, ApplyPlanErrorKind, ReadOnlyMode, StagedChangeKind,
};
use unica_source_contract::SourceSetKind;
use unica_source_designer::extension_mode::{
    extension_compatibility_mode, refuse_edit_below_minimum_mode,
};
use unica_workspace::actor::{ApplyAdmission, ExtensionBaselineStamp, ProviderRootBinding};

pub const INPUT: &str = "ops[0].args.values.input";
const BASELINE: &str = "ops[0].args.values.baseline";
const CONFIGURATION: &str = "Configuration.xml";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionUpdateDetails {
    name: String,
    uuid: uuid::Uuid,
    previous_version: Option<String>,
    version: Option<String>,
    format_version: &'static str,
    previous_compatibility_mode: Option<String>,
    package_compatibility_mode: Option<String>,
    compatibility_mode: Option<String>,
    added: usize,
    replaced: usize,
    removed: usize,
}

pub fn plan(
    request: &ApplyRequest,
    update: &ExtensionUpdate,
    binding: &ProviderRootBinding,
    admission: &mut ApplyAdmission,
    mode_change_confirmed: &dyn Fn(&ReadOnlyMode, Option<CompatibilityMode>, bool) -> bool,
    prepare_package: &LoadPackage<'_>,
) -> PlannedUpdate {
    let package_inputs = std::iter::once((update.input.as_path(), INPUT))
        .chain(update.baseline.as_deref().map(|path| (path, BASELINE)))
        .collect::<Vec<(&Path, &str)>>();
    admission.require_extension_update_scope(&package_inputs)?;
    let profile = binding.source_profile();
    let (staged, current_tree) = sources::read_extension_update_tree(request, binding, admission)?;
    let current = validate_export(&current_tree, profile)
        .map_err(|error| error.at_path(request.at().to_string()))?;
    let explicit_baseline = if let Some(baseline) = &update.baseline {
        let baseline = prepare_package(admission, baseline, profile)
            .map_err(|error| error.at_path(BASELINE))?;
        sources::require_extension_package_tree(&baseline.files, BASELINE)?;
        require_same_extension(&current, &baseline.details, BASELINE)?;
        Some(baseline.files)
    } else {
        None
    };
    require_update_baseline(&current_tree, explicit_baseline, || {
        admission.read_extension_baseline(current.uuid)
    })?;
    let mut replacement = prepare_package(admission, &update.input, profile)?;
    sources::require_extension_package_tree(&replacement.files, INPUT)?;
    require_same_extension(&current, &replacement.details, INPUT)?;
    let descriptor = Path::new(CONFIGURATION);
    let current_root = current_tree.get(descriptor).map(Vec::as_slice);
    let previous_mode = current_root.and_then(extension_compatibility_mode);
    let approved_current_mode = require_mode_approval(
        current_root,
        &request.at().to_string(),
        false,
        &|mode, package| mode_change_confirmed(mode, previous_mode, package),
    )?;
    let package_root = replacement
        .files
        .get_mut(descriptor)
        .expect("prepare_package admitted an extension descriptor");
    let package_mode = extension_compatibility_mode(package_root);
    let compatibility_mode =
        if require_mode_approval(Some(package_root), INPUT, true, &|mode, package| {
            (approved_current_mode && previous_mode == Some(mode.mode))
                || mode_change_confirmed(mode, previous_mode, package)
        })
        .map_err(|error| with_installed_mode(error, previous_mode))?
        {
            let minimum = CompatibilityMode::Version(MINIMUM_EDITABLE_MODE);
            *package_root = stage_raised_package_mode(package_root, minimum)?;
            Some(minimum)
        } else {
            package_mode
        };
    admission.require_extension_update_scope(&package_inputs)?;
    let (staged, effects) = sources::stage_extension_update(
        staged,
        &current_tree,
        &replacement.files,
        binding,
        admission,
    )?;
    let mut details = ExtensionUpdateDetails {
        name: replacement.details.name,
        uuid: replacement.details.uuid,
        previous_version: current.version,
        version: replacement.details.version,
        format_version: replacement.details.format_version,
        previous_compatibility_mode: previous_mode.map(|mode| mode.to_string()),
        package_compatibility_mode: package_mode.map(|mode| mode.to_string()),
        compatibility_mode: compatibility_mode.map(|mode| mode.to_string()),
        added: 0,
        replaced: 0,
        removed: 0,
    };
    for change in staged.planned_changes() {
        match change.kind {
            StagedChangeKind::Create => details.added += 1,
            StagedChangeKind::Replace => details.replaced += 1,
            StagedChangeKind::Remove => details.removed += 1,
        }
    }
    admission.set_extension_baseline(
        details.uuid,
        sources::extension_source_stamp(&replacement.files)?,
    )?;
    Ok((staged, effects, details))
}

fn require_update_baseline(
    current_tree: &sources::ExtensionTree,
    explicit: Option<sources::ExtensionTree>,
    saved: impl FnOnce() -> Result<Option<ExtensionBaselineStamp>, ApplyPlanError>,
) -> Result<(), ApplyPlanError> {
    if let Some(baseline) = explicit {
        return sources::require_baseline(current_tree, &baseline).map_err(|mismatch| {
            let (kind, path) = match mismatch {
                sources::BaselineMismatch::Missing(path) => ("missing file", path),
                sources::BaselineMismatch::Changed(path) => ("changed file", path),
                sources::BaselineMismatch::Extra(path) => ("additional file", path),
            };
            with_baseline_diagnostic(
                ApplyPlanError::new(
                    ApplyPlanErrorKind::Conflict,
                    format!(
                        "the installed extension differs from the baseline: {kind} {}",
                        path.portable()
                    ),
                )
                .at_path(BASELINE),
                "extension_source_conflict",
            )
        });
    }
    let expected = saved()
        .map_err(|error| error.at_path(BASELINE))?
        .ok_or_else(|| {
            with_baseline_diagnostic(
                ApplyPlanError::new(
                    ApplyPlanErrorKind::InvalidState,
                    "no confirmed baseline is available; provide the installed CFE as baseline",
                )
                .at_path(BASELINE),
                "baseline_required",
            )
        })?;
    if !sources::extension_source_matches_stamp(current_tree, expected)? {
        return Err(with_baseline_diagnostic(
            ApplyPlanError::new(
                ApplyPlanErrorKind::Conflict,
                "the installed extension has changed since its confirmed publication",
            )
            .at_path(BASELINE),
            "extension_source_conflict",
        ));
    }

    Ok(())
}

fn with_baseline_diagnostic(error: ApplyPlanError, code: &str) -> ApplyPlanError {
    let cause = serde_json::json!({"code": code, "at": BASELINE, "message": error.to_string()});
    let mut diagnostics = error.diagnostics().to_vec();
    diagnostics.insert(0, cause);
    error.with_diagnostics(diagnostics)
}

fn with_installed_mode(error: ApplyPlanError, mode: Option<CompatibilityMode>) -> ApplyPlanError {
    let mut diagnostics = error.diagnostics().to_vec();
    if let Some(diagnostic) = diagnostics.first_mut() {
        diagnostic["installedMode"] = serde_json::json!(mode.map(|mode| mode.to_string()));
    }
    error.with_diagnostics(diagnostics)
}

pub fn installed_mode_in_refusal(error: &ApplyPlanError) -> Option<CompatibilityMode> {
    error
        .diagnostics()
        .first()?
        .get("installedMode")?
        .as_str()
        .and_then(CompatibilityMode::parse)
}

fn require_mode_approval(
    descriptor: Option<&[u8]>,
    at: &str,
    package: bool,
    confirmed: &dyn Fn(&ReadOnlyMode, bool) -> bool,
) -> Result<bool, ApplyPlanError> {
    match refuse_edit_below_minimum_mode(descriptor, SourceSetKind::Extension, None, at) {
        Ok(()) => Ok(false),
        Err(error)
            if error
                .read_only_mode()
                .is_some_and(|mode| confirmed(mode, package)) =>
        {
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

fn stage_raised_package_mode(
    descriptor: &[u8],
    mode: CompatibilityMode,
) -> Result<Vec<u8>, ApplyPlanError> {
    use unica_source_designer::owner::{parse_platform_xml_document, MD_CLASSES_NS};

    let invalid = || {
        ApplyPlanError::new(
            ApplyPlanErrorKind::InvalidSource,
            "the approved compatibility mode cannot be written to the CFE descriptor",
        )
        .at_path(INPUT)
    };
    let (text, xml) =
        parse_platform_xml_document(Path::new(CONFIGURATION), descriptor).map_err(|_| invalid())?;
    let element = |node: roxmltree::Node<'_, '_>, name: &str| {
        node.is_element()
            && node.tag_name().namespace() == Some(MD_CLASSES_NS)
            && node.tag_name().name() == name
    };
    let property = unica_source_designer::extension_mode::compatibility_mode_property(
        SourceSetKind::Extension,
    )
    .expect("extensions have a compatibility mode property");
    let configuration = xml
        .root_element()
        .first_element_child()
        .ok_or_else(invalid)?;
    let properties = configuration
        .children()
        .find(|node| element(*node, "Properties"))
        .ok_or_else(invalid)?;
    let mut matches = properties
        .children()
        .filter(|node| element(*node, property));
    let property = matches
        .next()
        .filter(|_| matches.next().is_none())
        .ok_or_else(invalid)?;
    let mut content = property.children();
    let value = content
        .next()
        .filter(|node| node.is_text() && content.next().is_none())
        .ok_or_else(invalid)?;
    let range = value.range();
    let original = &text[range.clone()];
    let trimmed = original.trim();
    if CompatibilityMode::parse(trimmed).is_none() {
        return Err(invalid());
    }
    let offset = descriptor.len() - text.len();
    let start = offset + range.start + (original.len() - original.trim_start().len());
    let end = start + trimmed.len();
    let mut updated = descriptor[..start].to_vec();
    updated.extend_from_slice(mode.to_string().as_bytes());
    updated.extend_from_slice(&descriptor[end..]);
    if extension_compatibility_mode(&updated) != Some(mode) {
        return Err(invalid());
    }
    Ok(updated)
}

fn require_same_extension(
    current: &ExtensionImportDetails,
    package: &ExtensionImportDetails,
    path: &str,
) -> Result<(), ApplyPlanError> {
    if current.uuid != package.uuid || !metadata_name_eq(&current.name, &package.name) {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::Conflict,
            "CFE name and UUID must match the selected extension",
        )
        .at_path(path));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_baseline_matches_without_reading_saved_stamp() {
        let current = sources::ExtensionTree::from([("Module.bsl".into(), b"original".to_vec())]);
        require_update_baseline(&current, Some(current.clone()), || {
            panic!("unused saved stamp")
        })
        .unwrap();
    }

    #[test]
    fn missing_saved_baseline_requests_the_installed_package() {
        let error =
            require_update_baseline(&sources::ExtensionTree::new(), None, || Ok(None)).unwrap_err();
        assert_eq!(error.path(), Some(BASELINE));
        assert_eq!(error.diagnostics()[0]["code"], "baseline_required");
    }

    #[test]
    fn changed_installed_tree_conflicts_with_either_baseline() {
        let baseline = sources::ExtensionTree::from([("Module.bsl".into(), b"original".to_vec())]);
        let stamp = sources::extension_source_stamp(&baseline).unwrap();
        let current = sources::ExtensionTree::from([("Module.bsl".into(), b"edited".to_vec())]);
        for result in [
            require_update_baseline(&current, Some(baseline), || panic!("unused saved stamp")),
            require_update_baseline(&current, None, || Ok(Some(stamp))),
        ] {
            let error = result.unwrap_err();
            assert_eq!(error.path(), Some(BASELINE));
            assert_eq!(error.diagnostics()[0]["code"], "extension_source_conflict");
        }
    }

    fn descriptor(mode: &str) -> Vec<u8> {
        format!(concat!(
            "\u{feff}<md:MetaDataObject xmlns:md=\"http://v8.1c.ru/8.3/MDClasses\" version=\"2.20\">\r\n",
            "<md:Configuration><md:Properties><md:Name>Delivery</md:Name>\r\n",
            "<!-- Version8_2_13 in a comment is not the selected property -->\r\n",
            "<md:ConfigurationExtensionCompatibilityMode> {} </md:ConfigurationExtensionCompatibilityMode>\r\n",
            "<md:Comment>Version8_2_13</md:Comment></md:Properties></md:Configuration></md:MetaDataObject>"
        ), mode).into_bytes()
    }

    /// rule: INV.SOURCE.WRITABLE-PROFILE
    #[test]
    fn extension_update_changes_only_the_approved_package_mode() {
        let original = descriptor("Version8_2_13");
        let needed = require_mode_approval(Some(&original), INPUT, true, &|_, _| false)
            .expect_err("a CFE with an older mode must ask");
        assert_eq!(needed.path(), Some(INPUT));
        assert_eq!(
            needed.read_only_mode().unwrap().mode,
            CompatibilityMode::Version([8, 2, 13])
        );
        assert!(
            require_mode_approval(Some(&original), INPUT, true, &|old, package| {
                package && old.mode == CompatibilityMode::Version([8, 2, 13])
            })
            .unwrap()
        );
        let minimum = CompatibilityMode::Version(MINIMUM_EDITABLE_MODE);
        let transformed = stage_raised_package_mode(&original, minimum).unwrap();
        assert_eq!(transformed, descriptor("Version8_3_8"));
        assert_eq!(original, descriptor("Version8_2_13"));
        assert!(!require_mode_approval(
            Some(&descriptor("Version8_3_10")),
            INPUT,
            true,
            &|_, _| panic!("the package already has a writable mode"),
        )
        .unwrap());
    }
}
