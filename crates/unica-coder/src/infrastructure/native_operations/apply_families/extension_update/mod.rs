mod tree;

use super::{compatibility_warnings, refuse_targets_outside_writable_profile};
use crate::domain::apply::ApplyRequest;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tree::{BaselineMismatch, ExtensionTreeChange};
use unica_source_contract::events::{DomainEvent, DomainEventKind};
use unica_source_contract::portable_path::PortablePathExt;
use unica_source_contract::proposal::{
    reconcile_effects, ApplyPlanError, ApplyPlanErrorKind, PlannedApplyEffects,
    ProvisionalApplyEffect,
};
use unica_workspace::actor::{ApplyAdmission, ProviderRootBinding};
use unica_workspace::actor::{ExtensionBaselineStamp, ExtensionBaselineVersion};
use unica_workspace::apply::ApplyStagedState;
use unica_workspace::paths::same_host_path;

const CONFIGURATION_SUPPORT_FILE: &str = "Ext/ParentConfigurations.bin";
const BASELINE: &str = "ops[0].args.values.baseline";

pub type ExtensionTree = BTreeMap<PathBuf, Vec<u8>>;

pub fn read_extension_update_tree(
    request: &ApplyRequest,
    binding: &ProviderRootBinding,
    admission: &ApplyAdmission,
) -> Result<(ApplyStagedState, ExtensionTree), ApplyPlanError> {
    let at = request.at().to_string();
    let staging = |error| ApplyPlanError::staging(error, at.clone());
    let mut staged = admission.staged_state().map_err(staging)?;
    refuse_targets_outside_writable_profile(request, binding, &mut staged)?;
    let paths = staged.enumerate_tree(Path::new("")).map_err(staging)?;
    require_extension_paths(paths.iter(), &at)?;
    let mut files = ExtensionTree::new();
    for path in paths {
        let file = staged
            .read_guarded_bounded(&path, usize::MAX)
            .map_err(staging)?;
        let Some(bytes) = file else {
            return Err(ApplyPlanError::new(
                ApplyPlanErrorKind::Conflict,
                "extension source tree changed while preparing the update",
            )
            .at_path(at));
        };
        files.insert(path, bytes);
    }
    Ok((staged, files))
}

pub fn require_extension_package_tree(
    files: &ExtensionTree,
    argument: &str,
) -> Result<(), ApplyPlanError> {
    require_extension_paths(files.keys(), argument)
}

fn require_extension_paths<'a>(
    mut paths: impl Iterator<Item = &'a PathBuf>,
    at: &str,
) -> Result<(), ApplyPlanError> {
    if paths.any(|path| same_host_path(path, Path::new(CONFIGURATION_SUPPORT_FILE))) {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::InvalidSource,
            "an extension source tree cannot contain Ext/ParentConfigurations.bin",
        )
        .at_path(at));
    }
    Ok(())
}

pub fn require_extension_update_baseline(
    installed: &ExtensionTree,
    baseline: &ExtensionTree,
) -> Result<(), ApplyPlanError> {
    tree::require_baseline(installed, baseline).map_err(|mismatch| {
        let (kind, path) = match mismatch {
            BaselineMismatch::Missing(path) => ("missing file", path),
            BaselineMismatch::Changed(path) => ("changed file", path),
            BaselineMismatch::Extra(path) => ("additional file", path),
        };
        ApplyPlanError::new(
            ApplyPlanErrorKind::Conflict,
            format!(
                "the installed extension differs from the baseline: {kind} {}",
                path.portable()
            ),
        )
        .at_path(BASELINE)
    })
}

pub fn extension_source_stamp(
    tree: &ExtensionTree,
) -> Result<ExtensionBaselineStamp, ApplyPlanError> {
    let version = ExtensionBaselineVersion::V2;
    Ok(ExtensionBaselineStamp {
        version,
        digest: extension_tree_digest(tree, version)?,
    })
}

pub fn extension_source_matches_stamp(
    tree: &ExtensionTree,
    stamp: ExtensionBaselineStamp,
) -> Result<bool, ApplyPlanError> {
    Ok(extension_tree_digest(tree, stamp.version)? == stamp.digest)
}

fn extension_tree_digest(
    tree: &ExtensionTree,
    version: ExtensionBaselineVersion,
) -> Result<[u8; 32], ApplyPlanError> {
    tree::stamp(tree, version).map_err(|error| {
        ApplyPlanError::new(
            ApplyPlanErrorKind::InvalidSource,
            format!("extension tree has an invalid path: {}", error.0.portable()),
        )
    })
}

pub fn stage_extension_update(
    mut staged: ApplyStagedState,
    installed: &ExtensionTree,
    replacement: &ExtensionTree,
    binding: &ProviderRootBinding,
    admission: &ApplyAdmission,
) -> Result<(ApplyStagedState, PlannedApplyEffects), ApplyPlanError> {
    let mut paths: Vec<PathBuf> = Vec::new();
    let staging = |error| ApplyPlanError::staging(error, "ops[0]");
    for change in tree::changes(installed, replacement) {
        let path = match change {
            ExtensionTreeChange::Add { path, bytes } => {
                staged.create(path, bytes.to_vec()).map_err(staging)?;
                staged.require_exact_path_spelling(path).map_err(staging)?;
                path
            }
            ExtensionTreeChange::Replace {
                path,
                before,
                bytes,
            } => {
                staged
                    .replace(path, before, bytes.to_vec())
                    .map_err(staging)?;
                path
            }
            ExtensionTreeChange::Remove { path, before } => {
                staged.remove(path, before).map_err(staging)?;
                path
            }
        };
        paths.push(path.to_owned());
    }
    let effect = ProvisionalApplyEffect::spanning(
        paths,
        DomainEvent::new(DomainEventKind::MetadataChanged, "Configuration"),
        0,
    );
    let mut effects = reconcile_effects(staged.planned_changes(), vec![effect]);
    for warning in compatibility_warnings::warnings(&staged, binding, admission)? {
        effects.push_warning(warning);
    }
    Ok((staged, effects))
}
