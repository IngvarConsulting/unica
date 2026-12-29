use crate::infrastructure::event_sources::{
    resolve_event_source_for_form_evidence, PropertyEventSource,
};
use unica_address::address::QualifiedAddress;
#[cfg(any(test, feature = "test-support"))]
use unica_bindings::events::EventImplementationOwner;
use unica_bindings::events::{
    form_semantic_inputs, refine_property_owner_chain, EventImplementationShape,
    EventProjectionError,
};
use unica_bsl::profile::PlatformProfile;
use unica_bsl::projection::EventProjection;
#[cfg(any(test, feature = "test-support"))]
use unica_bsl::projection::MethodKind;
use unica_forms_designer::codec::parse_form_event_evidence_xml;
use unica_source_contract::{ScriptVariant, SourceSetKind};

pub(crate) fn project_property_event(
    source: &PropertyEventSource,
    form_xml: &str,
    module_text: Option<&str>,
) -> Result<EventProjection, EventProjectionError> {
    let evidence = parse_form_event_evidence_xml(form_xml, Some(source.platform.line()))
        .map_err(EventProjectionError::invalid_source)?;
    unica_bindings::events::project_property_event(
        &source.event_at,
        &source.form_at,
        &source.owner_chain,
        evidence,
        module_text,
    )
}

pub(crate) fn resolve_property_event_source(
    source_set: &str,
    source_set_kind: SourceSetKind,
    profile: PlatformProfile,
    event_at: &QualifiedAddress,
    form_xml: &str,
) -> Result<PropertyEventSource, EventProjectionError> {
    let mut source =
        resolve_event_source_for_form_evidence(source_set, source_set_kind, profile, event_at)
            .map_err(|error| EventProjectionError::unavailable(error.to_string()))?;
    let mut evidence = parse_form_event_evidence_xml(form_xml, Some(profile.line()))
        .map_err(EventProjectionError::invalid_source)?;
    evidence.context.metadata_owner = source
        .form_at
        .segments()
        .first()
        .map(unica_address::address::AddressSegment::kind);
    let inputs = form_semantic_inputs(&source.form_at.to_string(), &evidence);
    if source.owner_chain.len() == 2
        && source.owner_chain[1].kind
            == unica_forms::event_targets::PropertyEventOwnerKind::UnresolvedItem
    {
        let owner_at = &mut source.owner_chain[1].at;
        let name = owner_at
            .segments()
            .last()
            .and_then(|item| item.name())
            .expect("property event has a named item");
        let (item, path) = unica_forms::facts::find_form_item(&evidence.elements, name)
            .map_err(|_| {
                EventProjectionError::conflict(format!("form item {name:?} is ambiguous"))
            })?
            .ok_or_else(|| {
                EventProjectionError::not_found(format!("form item {name:?} was not found"))
            })?;
        source.item_path = path;
        *owner_at = QualifiedAddress::parse(&format!("{}.Item.{}", source.form_at, item.name))
            .map_err(|e| EventProjectionError::invalid_source(e.to_string()))?;
        let event = event_at
            .segments()
            .last()
            .and_then(|event| event.name())
            .expect("property event has a name");
        source.event_at = QualifiedAddress::parse(&format!("{owner_at}.Event.{event}"))
            .map_err(|e| EventProjectionError::invalid_source(e.to_string()))?;
        // The catalog selects the region using the owning table. Public
        // owner addresses are short even when XML places the item deep.
        let item_owner = source.owner_chain.pop().expect("item owner is present");
        for ancestor in &source.item_path[..source.item_path.len() - 1] {
            let at = format!("{}.Item.{ancestor}", source.form_at);
            if inputs.owners.iter().any(|owner| owner.at() == at) {
                let at = QualifiedAddress::parse(&at)
                    .map_err(|error| EventProjectionError::invalid_source(error.to_string()))?;
                source
                    .owner_chain
                    .push(unica_forms::event_targets::PropertyEventOwner {
                        kind: unica_forms::event_targets::PropertyEventOwnerKind::UnresolvedItem,
                        at,
                    });
            }
        }
        source.owner_chain.push(item_owner);
    }
    refine_property_owner_chain(&mut source.owner_chain, &inputs)?;
    Ok(source)
}

pub(crate) fn project_property_event_implementation(
    source: &PropertyEventSource,
    form_xml: &str,
    module_text: Option<&str>,
    script_variant: ScriptVariant,
) -> Result<EventImplementationShape, EventProjectionError> {
    let evidence = parse_form_event_evidence_xml(form_xml, Some(source.platform.line()))
        .map_err(EventProjectionError::invalid_source)?;
    unica_bindings::events::project_property_event_implementation(
        &source.event_at,
        &source.form_at,
        &source.module_at,
        &source.owner_chain,
        evidence,
        module_text,
        script_variant,
    )
}

#[cfg(test)]
#[path = "../../tests/platform/event_views.rs"]
mod tests;
