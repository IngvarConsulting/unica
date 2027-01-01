//! Validate explicit bindings of new scheduled jobs and event subscriptions.
use super::{
    creatable_layout, expand_staged_event_source, MetadataPlanKind, MetadataPlanOperation,
};
use std::collections::HashSet;
use std::path::Path;
use unica_metadata::MetadataKind;
use unica_source_contract::proposal::{ApplyPlanError, ApplyPlanErrorKind, ApplyProposal};
use unica_source_contract::SourceSetKind;
use unica_source_designer::owner::{
    prove_already_read_metadata_owner, prove_already_read_source_set_owner, MD_CLASSES_NS,
};
use unica_xml_format::read::{child_direct_text, child_element_in_namespace, parse_metadata_image};

/// Validate after every operation family has contributed its post-images.
/// Existing descriptors and borrowed subscriptions keep their own edit rules.
pub fn validate_final_executable_creates<'a>(
    staged: &mut ApplyProposal<'_>,
    source_set: &str,
    source_kind: SourceSetKind,
    operations: impl IntoIterator<Item = (usize, &'a MetadataPlanOperation)>,
) -> Result<(), ApplyPlanError> {
    for (index, operation) in operations {
        let MetadataPlanKind::Create {
            kind: creatable,
            name,
            ..
        } = &operation.kind
        else {
            continue;
        };
        let Some(kind @ (MetadataKind::ScheduledJob | MetadataKind::EventSubscription)) =
            creatable.typed()
        else {
            continue;
        };
        let relative =
            Path::new(creatable_layout(*creatable).directory).join(format!("{name}.xml"));
        let path = match kind {
            MetadataKind::ScheduledJob => format!("ops[{index}].args.values.method"),
            _ => format!("ops[{index}].args.values"),
        };
        let refuse =
            |message| ApplyPlanError::new(ApplyPlanErrorKind::BadValue, message).at_path(&path);
        let Some(descriptor) = staged
            .read(&relative)
            .map_err(|error| ApplyPlanError::staging(error, path.clone()))?
        else {
            // An object removed within the same call has no binding to publish.
            continue;
        };
        let (_, document) = parse_metadata_image(&descriptor).map_err(refuse)?;
        let properties =
            child_element_in_namespace(document.root_element(), kind.as_str(), MD_CLASSES_NS)
                .and_then(|node| child_element_in_namespace(node, "Properties", MD_CLASSES_NS))
                .ok_or_else(|| refuse(format!("{kind:?} Properties are unavailable")))?;

        match kind {
            MetadataKind::ScheduledJob => {
                validate_scheduled_job(staged, source_set, source_kind, properties, &path)?
            }
            MetadataKind::EventSubscription => {
                validate_subscription(staged, source_set, source_kind, properties, &path)?
            }
            _ => unreachable!("only executable creations are checked here"),
        }
    }
    Ok(())
}

fn validate_scheduled_job(
    staged: &mut ApplyProposal<'_>,
    source_set: &str,
    source_kind: SourceSetKind,
    properties: roxmltree::Node<'_, '_>,
    path: &str,
) -> Result<(), ApplyPlanError> {
    let refuse = |message| ApplyPlanError::new(ApplyPlanErrorKind::BadValue, message).at_path(path);
    let method = child_direct_text(properties, "MethodName")
        .ok_or_else(|| refuse("ScheduledJob creation requires values.method".to_string()))?;
    let target = common_module_target(source_set, &method, "values.method").map_err(refuse)?;
    let (module_name, procedure_name) = method_names(&target);
    let (_, module) = read_common_module(staged, source_set, source_kind, module_name, path)?;
    let content = std::str::from_utf8(&module)
        .map_err(|error| refuse(format!("ScheduledJob method module is not UTF-8: {error}")))?;
    crate::validation::meta_validate_method_signature(
        content,
        "ScheduledJob",
        "MethodName",
        module_name,
        procedure_name,
    )
    .map_err(refuse)
}

fn validate_subscription(
    staged: &mut ApplyProposal<'_>,
    source_set: &str,
    source_kind: SourceSetKind,
    properties: roxmltree::Node<'_, '_>,
    path: &str,
) -> Result<(), ApplyPlanError> {
    let refuse = |message| ApplyPlanError::new(ApplyPlanErrorKind::BadValue, message).at_path(path);
    let source_node = child_element_in_namespace(properties, "Source", MD_CLASSES_NS)
        .ok_or_else(|| refuse("EventSubscription Source is missing".to_string()))?;
    let sources = crate::xml_model::parse_meta_event_subscription_source(source_node)
        .map_err(refuse)?
        .sources;
    let event = child_direct_text(properties, "Event").unwrap_or_default();
    let handler = child_direct_text(properties, "Handler").unwrap_or_default();
    let missing = [
        ("Source", sources.is_empty()),
        ("Event", event.is_empty()),
        ("Handler", handler.is_empty()),
    ]
    .into_iter()
    .filter_map(|(name, missing)| missing.then_some(name))
    .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(refuse(format!(
            "EventSubscription creation requires Event and Handler via props.set and a nonempty Source via relation.add or relation.replace in the same apply call (missing: {})",
            missing.join(", ")
        )));
    }

    let registration = read_binding_file(
        staged,
        Path::new("Configuration.xml"),
        path,
        &format!("{source_set}:Configuration"),
    )?;
    let mut classes = Vec::new();
    let mut visiting = HashSet::new();
    for (index, source) in sources.iter().enumerate() {
        expand_staged_event_source(
            staged,
            source_kind,
            source,
            &mut classes,
            &mut visiting,
            Some(&registration),
        )
        .map_err(|message| refuse(format!("EventSubscription Source[{index}]: {message}")))?;
    }
    let target = common_module_target(source_set, &handler, "Handler").map_err(refuse)?;
    let (module_name, procedure_name) = method_names(&target);
    let (descriptor, module) =
        read_common_module(staged, source_set, source_kind, module_name, path)?;
    let facts = crate::validation::event_subscription_handler_facts(
        &descriptor,
        Some(&module),
        module_name,
        procedure_name,
    )
    .map_err(refuse)?;
    unica_metadata::validate_event_subscription_binding(&classes, &event, facts).map_err(
        |error| {
            let (field, message) = crate::validation::event_binding_error_message(error);
            refuse(format!("{field}: {message}"))
        },
    )?;
    Ok(())
}

fn common_module_target(
    source_set: &str,
    value: &str,
    property: &str,
) -> Result<unica_address::address::QualifiedAddress, String> {
    unica_metadata::subscription_handler_address(source_set, value)
        .ok_or_else(|| format!("{property} must identify a CommonModule method in this source set"))
}

fn method_names(address: &unica_address::address::QualifiedAddress) -> (&str, &str) {
    (
        address.segments()[0].name().expect("proved module name"),
        address.segments()[1].name().expect("proved procedure name"),
    )
}

fn read_common_module(
    staged: &mut ApplyProposal<'_>,
    source_set: &str,
    source_kind: SourceSetKind,
    module_name: &str,
    path: &str,
) -> Result<(Vec<u8>, Vec<u8>), ApplyPlanError> {
    let configuration = Path::new("Configuration.xml");
    let root = format!("{source_set}:Configuration");
    let source = read_binding_file(staged, configuration, path, &root)?;
    let owner =
        prove_already_read_source_set_owner(configuration, &source, source_kind).map_err(|_| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidSource,
                format!("invalid descriptor for {root}"),
            )
            .at_path(path)
        })?;
    if !owner.registers_once("CommonModule", module_name) {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::BadValue,
            format!("CommonModule `{module_name}` must be registered once in this source set"),
        )
        .at_path(path));
    }

    let base = Path::new("CommonModules").join(module_name);
    let relative = base.with_extension("xml");
    let address = format!("{source_set}:CommonModule.{module_name}");
    let descriptor = read_binding_file(staged, &relative, path, &address)?;
    let evidence = prove_already_read_metadata_owner(&relative, &descriptor).map_err(|_| {
        ApplyPlanError::new(
            ApplyPlanErrorKind::InvalidSource,
            format!("invalid descriptor for {address}"),
        )
        .at_path(path)
    })?;
    if evidence.artifact_kind() != "CommonModule" || evidence.artifact_name() != Some(module_name) {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::BadValue,
            format!("descriptor does not identify CommonModule `{module_name}`"),
        )
        .at_path(path));
    }

    let module = read_binding_file(staged, &base.join("Ext/Module.bsl"), path, &address)?;
    Ok((descriptor, module))
}

fn read_binding_file(
    staged: &mut ApplyProposal<'_>,
    relative: &Path,
    path: &str,
    address: &str,
) -> Result<Vec<u8>, ApplyPlanError> {
    staged
        .read(relative)
        .map_err(|error| ApplyPlanError::staging(error, path.to_string()))?
        .ok_or_else(|| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::BadValue,
                format!("binding requires the missing source of {address}"),
            )
            .at_path(path)
        })
}
