#[cfg(any(test, feature = "test-support"))]
use crate::infrastructure::event_sources::PropertyEventSource;
use crate::infrastructure::event_sources::{
    resolve_event_source, resolve_event_source_for_form_evidence, LogicalEventSource,
};
use crate::infrastructure::event_views::{
    project_property_event_implementation,
    resolve_property_event_source as refine_property_event_source,
};
use crate::infrastructure::external_artifact_inventory::{
    has_literal_managed_form_format, is_managed_form_descriptor, staged_write_owner,
};
use unica_bindings::events::{
    project_platform_event_implementation, property_call_type, require_plannable_state,
    require_postcondition, EventProjectionError, EventProjectionErrorKind,
};
use unica_bsl::event_text::emit_event_module_with_variant;
use unica_bsl::profile::PlatformProfile;
use unica_bsl::projection::EventState;
use unica_forms_designer::codec::parse_form_event_evidence_xml;
use unica_forms_designer::event_patch::patch_form_event;
use unica_metadata::event_input::EventImplementArgs;

use std::path::{Path, PathBuf};
use unica_address::source_target::MetadataAddress;
use unica_source_contract::events::{DomainEvent, DomainEventKind};
use unica_source_contract::proposal::{
    ApplyPlanError, ApplyPlanErrorKind, ApplyProposal, ApplySourceAuthority, ApplyStagingError,
    PlannedApplyEffects,
};
use unica_source_contract::SourceSetKind;
use unica_source_designer::event_owner::{prove_observed_owner_plan, prove_owner_plan};
use unica_source_designer::external_artifact::ExternalArtifactBinding;
use unica_source_designer::owner::{owner_evidence_plan, EventOwnerEvidencePlan};

fn invalid_source(message: impl Into<String>) -> ApplyPlanError {
    ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
}

fn effect(kind: DomainEventKind, artifact: impl Into<String>) -> DomainEvent {
    DomainEvent::new(kind, artifact)
}

pub(crate) fn plan_event_implement_batch(
    staged: &mut ApplyProposal<'_>,
    authority: &unica_workspace::actor::EventApplyAuthority<'_>,
    operations: &[EventImplementArgs],
    first_index: usize,
) -> Result<PlannedApplyEffects, ApplyPlanError> {
    let source_authority: &dyn ApplySourceAuthority = authority;
    if !source_authority.owns_staged_state(staged) {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::InvalidState,
            "event planning authority does not own the staged source",
        ));
    }
    let profile =
        crate::domain::source_capabilities::bsl_profile_for_source(authority.source_profile())
            .ok_or_else(|| {
                provider_unavailable("event planning requires an exact Platform XML profile")
            })?;
    plan_events_in_source(
        staged,
        authority.source_set_name(),
        authority.source_kind(),
        profile,
        operations,
        first_index,
        authority
            .source_kind()
            .is_external()
            .then_some(source_authority),
    )
}

fn plan_events_in_source(
    staged: &mut ApplyProposal<'_>,
    source_set: &str,
    source_set_kind: SourceSetKind,
    profile: PlatformProfile,
    operations: &[EventImplementArgs],
    first_index: usize,
    external_authority: Option<&dyn ApplySourceAuthority>,
) -> Result<PlannedApplyEffects, ApplyPlanError> {
    let mut effects = PlannedApplyEffects::default();
    for (offset, operation) in operations.iter().enumerate() {
        plan_one_event(
            staged,
            &mut effects,
            source_set,
            source_set_kind,
            profile,
            operation,
            external_authority,
        )
        .map_err(|error| {
            if error.path().is_some() {
                error
            } else {
                error.at_path(format!("ops[{}].args", first_index + offset))
            }
        })?;
    }
    Ok(effects)
}

fn plan_one_event(
    staged: &mut ApplyProposal<'_>,
    effects: &mut PlannedApplyEffects,
    source_set: &str,
    source_set_kind: SourceSetKind,
    profile: PlatformProfile,
    args: &EventImplementArgs,
    external_authority: Option<&dyn ApplySourceAuthority>,
) -> Result<(), ApplyPlanError> {
    if profile.module_prefix_capability(&args.at).is_some() {
        let source = resolve_event_source(source_set, source_set_kind, profile, &args.at)
            .map_err(|error| provider_unavailable(error.to_string()))?;
        let LogicalEventSource::Platform(source) = source else {
            return Err(provider_unavailable(
                "event source did not retain a Platform module",
            ));
        };
        if args.call_type.is_some() {
            return Err(ApplyPlanError::new(
                ApplyPlanErrorKind::BadValue,
                "Platform events do not accept callType",
            ));
        }
        let owner_plan = owner_evidence_plan(
            source_set_kind,
            &source.module_target,
            &source.descriptor_requirements,
        )
        .map_err(|error| provider_unavailable(error.to_string()))?;
        let external_owner = prove_event_owner(
            staged,
            external_authority,
            &source.module_target,
            owner_plan,
            &args.at.to_string(),
        )?;
        let module_relative =
            event_payload_path(staged, external_owner.as_ref(), &source.module_relative)?;
        let module_before = staged.read(&module_relative).map_err(staging)?;
        let module_text = optional_utf8_module(module_before.as_deref())?;
        let capability = profile
            .module_capability(&source.module_at)
            .ok_or_else(|| provider_unavailable("Platform module capability disappeared"))?;
        let script_variant =
            unica_source_designer::language::staged_script_variant(staged, source_set_kind, "at")?;
        let shape = project_platform_event_implementation(
            &source.event_at,
            &source.module_at,
            profile,
            capability,
            module_text.as_deref(),
            script_variant,
        )
        .map_err(projection_error)?;
        require_plannable_state(&shape)?;
        let module_after = {
            let method = &shape;
            emit_event_module_with_variant(
                module_before.as_deref(),
                &method.handler,
                &method.signature,
                method.method_kind,
                method.directive,
                &method.region,
                script_variant,
            )
        }?;
        let post_text = utf8_module(&module_after)?;
        let post = project_platform_event_implementation(
            &source.event_at,
            &source.module_at,
            profile,
            capability,
            Some(post_text),
            script_variant,
        )
        .map_err(|error| postcondition(error.to_string()))?;
        require_postcondition(&shape, &post, None)?;
        stage_postimage(
            staged,
            &module_relative,
            module_before.as_deref(),
            module_after,
        )?;
        effects.append_at(
            effect(DomainEventKind::ModuleChanged, source.module_at.to_string()),
            vec![module_relative],
        );
        return Ok(());
    }

    let unresolved =
        resolve_event_source_for_form_evidence(source_set, source_set_kind, profile, &args.at)
            .map_err(|error| provider_unavailable(error.to_string()))?;
    let external_owner = prove_event_owner(
        staged,
        external_authority,
        &unresolved.form_target,
        unresolved.owner_evidence,
        &args.at.to_string(),
    )?;
    let form_relative = event_payload_path(
        staged,
        external_owner.as_ref(),
        &unresolved.form_xml_relative,
    )?;
    let module_relative =
        event_payload_path(staged, external_owner.as_ref(), &unresolved.module_relative)?;
    let form_before = staged
        .read(&form_relative)
        .map_err(staging)?
        .ok_or_else(|| ApplyPlanError::new(ApplyPlanErrorKind::NotFound, "Form.xml is absent"))?;
    if let Some(authority) = external_authority {
        let wrapper = unresolved
            .descriptor_requirements
            .last()
            .ok_or_else(|| invalid_source("external form has no descriptor"))?;
        let wrapper = event_payload_path(staged, external_owner.as_ref(), wrapper)?;
        if !staged
            .read(&wrapper)
            .map_err(staging)?
            .is_some_and(|bytes| is_managed_form_descriptor(&bytes))
        {
            return Err(invalid_source(
                "external event requires a managed form descriptor",
            ));
        }
        let format = authority.expected_format();
        if !has_literal_managed_form_format(&form_relative, &form_before, format) {
            return Err(invalid_source(format!(
                "external managed form must use literal XML format {format}"
            )));
        }
    }
    let form_text = utf8_source(&form_before, "Form.xml")?;
    let source =
        refine_property_event_source(source_set, source_set_kind, profile, &args.at, form_text)
            .map_err(projection_error)?;
    let module_before = staged.read(&module_relative).map_err(staging)?;
    let module_text = optional_utf8_module(module_before.as_deref())?;
    let script_variant =
        unica_source_designer::language::staged_script_variant(staged, source_set_kind, "at")?;
    let shape = project_property_event_implementation(
        &source,
        form_text,
        module_text.as_deref(),
        script_variant,
    )
    .map_err(projection_error)?;
    require_plannable_state(&shape)?;
    let evidence =
        parse_form_event_evidence_xml(form_text, Some(profile.line())).map_err(invalid_source)?;
    let effective_call_type = property_call_type(
        &shape,
        &evidence.context.definition,
        evidence.context.direct_part_writable,
        args.call_type,
    )?;
    let form_after = if shape.projection.state == EventState::Available {
        {
            let source = &source;
            let method = &shape;
            patch_form_event(
                &form_before,
                &source.owner_chain,
                &source.item_path,
                &method.projection.event_id,
                &method.handler,
                effective_call_type,
            )
        }?
    } else {
        form_before.clone()
    };
    let module_after = {
        let method = &shape;
        emit_event_module_with_variant(
            module_before.as_deref(),
            &method.handler,
            &method.signature,
            method.method_kind,
            method.directive,
            &method.region,
            script_variant,
        )
    }?;
    let form_after_text = utf8_source(&form_after, "patched Form.xml")?;
    let module_after_text = utf8_module(&module_after)?;
    let post = project_property_event_implementation(
        &source,
        form_after_text,
        Some(module_after_text),
        script_variant,
    )
    .map_err(|error| postcondition(error.to_string()))?;
    require_postcondition(&shape, &post, effective_call_type)?;

    if form_after != form_before {
        staged
            .replace(&form_relative, &form_before, form_after)
            .map_err(staging)?;
    }
    stage_postimage(
        staged,
        &module_relative,
        module_before.as_deref(),
        module_after,
    )?;
    if shape.projection.state == EventState::Available {
        effects.append_at(
            effect(DomainEventKind::FormChanged, source.form_at.to_string()),
            vec![form_relative],
        );
    }
    effects.append_at(
        effect(DomainEventKind::ModuleChanged, source.module_at.to_string()),
        vec![module_relative],
    );
    Ok(())
}

fn prove_event_owner(
    staged: &mut ApplyProposal<'_>,
    authority: Option<&dyn ApplySourceAuthority>,
    target: &MetadataAddress,
    plan: EventOwnerEvidencePlan,
    at: &str,
) -> Result<Option<ExternalArtifactBinding>, ApplyPlanError> {
    let Some(authority) = authority else {
        prove_owner_plan(staged, &plan)?;
        return Ok(None);
    };
    let owner = staged_write_owner(staged, authority, target, at)?;
    let plan = owner.physical_owner_plan(plan).map_err(invalid_source)?;
    prove_observed_owner_plan(
        &plan,
        Some(authority.expected_format()),
        |relative| staged.read(relative).map_err(staging),
        |error| error,
    )?;
    Ok(Some(owner))
}

fn event_payload_path(
    staged: &mut ApplyProposal<'_>,
    owner: Option<&ExternalArtifactBinding>,
    relative: &Path,
) -> Result<PathBuf, ApplyPlanError> {
    let Some(owner) = owner else {
        return Ok(relative.to_path_buf());
    };
    let physical = owner.physical_path(relative).map_err(invalid_source)?;
    staged.retained_relative_path(&physical).map_err(staging)
}

fn stage_postimage(
    staged: &mut ApplyProposal<'_>,
    relative: &std::path::Path,
    before: Option<&[u8]>,
    after: Vec<u8>,
) -> Result<(), ApplyPlanError> {
    match before {
        Some(before) => staged.replace(relative, before, after).map_err(staging),
        None => staged.create(relative, after).map_err(staging),
    }
}

fn optional_utf8_module(bytes: Option<&[u8]>) -> Result<Option<String>, ApplyPlanError> {
    bytes
        .map(utf8_module)
        .transpose()
        .map(|value| value.map(str::to_string))
}

fn utf8_module(bytes: &[u8]) -> Result<&str, ApplyPlanError> {
    utf8_source(bytes, "BSL module")
}

fn utf8_source<'a>(bytes: &'a [u8], label: &str) -> Result<&'a str, ApplyPlanError> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    std::str::from_utf8(bytes).map_err(|_| invalid_source(format!("{label} is not valid UTF-8")))
}

fn staging(error: ApplyStagingError) -> ApplyPlanError {
    ApplyPlanError::new(ApplyPlanErrorKind::Staging(error.kind()), error.to_string())
}

fn provider_unavailable(message: impl Into<String>) -> ApplyPlanError {
    ApplyPlanError::new(ApplyPlanErrorKind::ProviderUnavailable, message)
}

fn postcondition(message: impl Into<String>) -> ApplyPlanError {
    ApplyPlanError::new(ApplyPlanErrorKind::Postcondition, message)
}

fn projection_error(error: EventProjectionError) -> ApplyPlanError {
    match error.kind() {
        EventProjectionErrorKind::ProviderUnavailable => provider_unavailable(error.to_string()),
        EventProjectionErrorKind::InvalidSource => invalid_source(error.to_string()),
        EventProjectionErrorKind::NotFound => {
            ApplyPlanError::new(ApplyPlanErrorKind::NotFound, error.to_string())
        }
        EventProjectionErrorKind::Conflict => {
            ApplyPlanError::new(ApplyPlanErrorKind::Conflict, error.to_string())
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn plan_event_implement_batch_owned_for_test(
    mut staged: unica_workspace::apply::ApplyStagedState,
    source_set: &str,
    source_set_kind: SourceSetKind,
    profile: PlatformProfile,
    operations: &[EventImplementArgs],
) -> Result<
    (
        unica_workspace::apply::ApplyStagedState,
        PlannedApplyEffects,
    ),
    ApplyPlanError,
> {
    let effects = plan_events_in_source(
        &mut staged.proposal(),
        source_set,
        source_set_kind,
        profile,
        operations,
        0,
        None,
    )?;
    Ok((staged, effects))
}

#[cfg(test)]
#[path = "../../../tests/platform/event_implementation.rs"]
pub(super) mod medium_tests;
