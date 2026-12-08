use std::path::Path;

use crate::owner::{
    prove_already_read_metadata_owner, prove_already_read_source_set_owner,
    EventOwnerDescriptorProof, EventOwnerEvidencePlan, PlatformXmlSourceSetOwnerEvidence,
};
use unica_source_contract::portable_path::PortablePathExt;
use unica_source_contract::proposal::{ApplyPlanError, ApplyPlanErrorKind, ApplyProposal};
use unica_source_contract::SourceSetKind;
pub fn prove_owner_plan(
    staged: &mut ApplyProposal<'_>,
    plan: &EventOwnerEvidencePlan,
) -> Result<(), ApplyPlanError> {
    prove_observed_owner_plan(
        plan,
        None,
        |relative| {
            staged.read(relative).map_err(|error| {
                ApplyPlanError::new(ApplyPlanErrorKind::Staging(error.kind()), error.to_string())
            })
        },
        |error| error,
    )
}

/// The same descriptor checks serve staged edits and read-only Can discovery.
pub fn prove_observed_owner_plan<E>(
    plan: &EventOwnerEvidencePlan,
    expected_format: Option<&str>,
    mut read: impl FnMut(&Path) -> Result<Option<Vec<u8>>, E>,
    mut invalid: impl FnMut(ApplyPlanError) -> E,
) -> Result<(), E> {
    let mut evidence = Vec::<PlatformXmlSourceSetOwnerEvidence>::new();
    for (index, step) in plan.descriptors.iter().enumerate() {
        if let Some(parent) = step.registered_by {
            let parent = evidence
                .get(parent)
                .ok_or_else(|| {
                    ApplyPlanError::new(
                        ApplyPlanErrorKind::ProviderUnavailable,
                        "owner evidence plan references an unavailable parent",
                    )
                })
                .map_err(&mut invalid)?;
            let name = step
                .expected_name
                .as_deref()
                .ok_or_else(|| {
                    ApplyPlanError::new(
                        ApplyPlanErrorKind::ProviderUnavailable,
                        "metadata owner expectation has no exact name",
                    )
                })
                .map_err(&mut invalid)?;
            let registered = if matches!(
                plan.source_set_kind,
                SourceSetKind::ExternalProcessor | SourceSetKind::ExternalReport
            ) {
                parent.registers_once(&step.expected_kind, name)
            } else {
                parent.registers(&step.expected_kind, name)
            };
            if !registered {
                return Err(invalid(ApplyPlanError::new(
                    ApplyPlanErrorKind::NotFound,
                    format!(
                        "owner `{}` is not registered by descriptor {}",
                        step.expected_kind,
                        index.saturating_sub(1)
                    ),
                )));
            }
        }
        let bytes = read(&step.relative)?
            .ok_or_else(|| {
                ApplyPlanError::new(
                    ApplyPlanErrorKind::ProviderUnavailable,
                    format!(
                        "proved owner descriptor `{}` is absent",
                        step.relative.portable()
                    ),
                )
            })
            .map_err(&mut invalid)?;
        let actual = match step.proof {
            EventOwnerDescriptorProof::SourceSet => {
                prove_already_read_source_set_owner(&step.relative, &bytes, plan.source_set_kind)
            }
            EventOwnerDescriptorProof::Metadata if plan.source_set_kind.is_external() => {
                crate::owner::prove_external_member_owner(&step.relative, &bytes)
            }
            EventOwnerDescriptorProof::Metadata => {
                prove_already_read_metadata_owner(&step.relative, &bytes)
            }
        }
        .map_err(|error| {
            ApplyPlanError::new(ApplyPlanErrorKind::ProviderUnavailable, error.message)
        })
        .map_err(&mut invalid)?;
        if actual.artifact_kind() != step.expected_kind
            || step
                .expected_name
                .as_deref()
                .is_some_and(|name| actual.artifact_name() != Some(name))
            || expected_format.map_or_else(
                || !crate::format_profile::is_writable_root_version(actual.version()),
                |format| actual.version() != Some(format),
            )
            || (step.proof == EventOwnerDescriptorProof::SourceSet
                && matches!(
                    plan.source_set_kind,
                    SourceSetKind::Configuration | SourceSetKind::Extension
                )
                && actual.is_configuration_extension()
                    != (plan.source_set_kind == SourceSetKind::Extension))
        {
            return Err(invalid(ApplyPlanError::new(
                ApplyPlanErrorKind::ProviderUnavailable,
                format!(
                    "owner descriptor `{}` has inconsistent identity or format",
                    step.relative.portable()
                ),
            )));
        }
        evidence.push(actual);
    }
    Ok(())
}
