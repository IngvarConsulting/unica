use super::info_projection::MD_CLASSES_NAMESPACE;
use unica_address::source_target::MetadataAddress;
use unica_metadata::{
    MetaDiagnostic, MetaDiagnosticCode, MetaMemberReadProfile, MetaMemberValueKind,
    MetaObservedProperty,
};

/// Optional facts fail independently. Their failure never removes the member.
pub fn observe(
    node: roxmltree::Node<'_, '_>,
    profile: MetaMemberReadProfile,
    field: &str,
    target: &MetadataAddress,
    diagnostics: &mut Vec<MetaDiagnostic>,
) -> (Vec<MetaObservedProperty>, Vec<String>) {
    let Some(context) = profile
        .context_for_field(field)
        .filter(|context| context.xml_tag() == node.tag_name().name())
    else {
        return (Vec::new(), Vec::new());
    };
    let containers = node
        .children()
        .filter(|child| child.is_element() && child.tag_name().name() == "Properties")
        .collect::<Vec<_>>();
    let properties = match containers.as_slice() {
        [properties]
            if properties.tag_name().namespace() == Some(MD_CLASSES_NAMESPACE)
                && properties.attributes().len() == 0 =>
        {
            Some(*properties)
        }
        _ => None,
    };
    let accounting = profile == MetaMemberReadProfile::AccountingRegisterMembers;
    let properties = properties.filter(|properties| {
        !accounting
            || crate::info_projection::direct_meta_info_property(
                *properties,
                "accounting register member",
                "Name",
            )
            .ok()
            .flatten()
            .is_some_and(|name| {
                crate::info_projection::strict_text_leaf_is_valid(name)
                    && unica_metadata::identifier::is_1c_identifier(
                        &crate::info_projection::direct_text_content(name),
                    )
            })
    });
    let mut observed = Vec::new();
    let mut limits = Vec::new();
    for spec in profile.properties(context) {
        let nodes = properties
            .into_iter()
            .flat_map(|properties| properties.children())
            .filter(|child| child.is_element() && child.tag_name().name() == spec.name)
            .collect::<Vec<_>>();
        if properties.is_some() && nodes.is_empty() {
            if accounting {
                limits.push(format!("{field}.properties.{} is absent", spec.name));
            }
            continue;
        }
        let value = match nodes.as_slice() {
            [value]
                if value.tag_name().namespace() == Some(MD_CLASSES_NAMESPACE)
                    && value.attributes().len() == 0 =>
            {
                match spec.value_kind() {
                    MetaMemberValueKind::LocalizedString => {
                        crate::info_projection::strict_localized_meta_info_property_value(*value)
                    }
                    _ if !value.children().any(|child| child.is_element()) => {
                        let text = crate::info_projection::direct_text_content(*value);
                        // Information register dimension flags are also read
                        // as element fields; both readers share that reading.
                        let text = if context
                            == unica_metadata::MetaMemberReadContext::InformationRegisterDimension
                            && matches!(spec.value_kind(), MetaMemberValueKind::Boolean)
                        {
                            text.trim_matches(crate::info::dimension_boolean_xml_space)
                        } else {
                            text.as_str()
                        };
                        spec.parse_text(text)
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(value) = value {
            observed.push(MetaObservedProperty {
                name: spec.name.into(),
                value,
            });
        } else {
            let property_field = format!("{field}.properties.{}", spec.name);
            let message =
                format!("{property_field} is malformed, duplicated, or has a foreign namespace");
            limits.push(message.clone());
            diagnostics.push(
                MetaDiagnostic::error(MetaDiagnosticCode::ValidationFailed, message)
                    .with_metadata_path(target.clone())
                    .with_field(property_field),
            );
        }
    }
    (observed, limits)
}

#[cfg(test)]
mod tests;
