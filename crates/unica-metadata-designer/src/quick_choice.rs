//! The existing Boolean QuickChoice slot of a plan or enumeration.
// module: private

use crate::descriptor_comment::{descriptor_properties, direct};
use crate::info_projection::{
    direct_meta_info_property, direct_text_content, strict_text_leaf_is_valid,
};
use roxmltree::Node;
use std::path::Path;
use unica_address::source_target::MetadataAddress;
use unica_metadata::{
    has_addressed_quick_choice, MetaEditOperation, MetaPropertyKey, MetadataKind,
};
use unica_source_contract::proposal::{
    ApplyPlanError, ApplyPlanErrorKind, ApplyProposal, ApplySourceAuthority,
};
use unica_source_contract::SourceSetKind;
use unica_source_designer::owner::{
    prove_already_read_metadata_owner, prove_already_read_source_set_owner,
};

pub(crate) fn edit_kind(
    target: &MetadataAddress,
    edit: &MetaEditOperation,
) -> Option<MetadataKind> {
    let MetaEditOperation::SetProperties { values } = edit else {
        return None;
    };
    let kind = MetadataKind::parse(target.segments().next()?).ok()?;
    (has_addressed_quick_choice(kind)
        && values
            .entries()
            .iter()
            .any(|(key, _)| *key == MetaPropertyKey::QuickChoice))
    .then_some(kind)
}

pub(crate) fn guard(
    staged: &mut ApplyProposal<'_>,
    authority: &dyn ApplySourceAuthority,
    relative: &Path,
    preimage: &[u8],
    kind: MetadataKind,
    name: &str,
    index: usize,
) -> Result<(), ApplyPlanError> {
    let at = format!("ops[{index}].args.at");
    let invalid = |message: String| {
        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(at.clone())
    };
    let source_kind = authority.source_kind();
    let root_path = Path::new("Configuration.xml");
    let root = staged
        .read(root_path)
        .map_err(|error| ApplyPlanError::staging(error, at.clone()))?
        .ok_or_else(|| invalid("configuration descriptor was not found".into()))?;
    let root = prove_already_read_source_set_owner(root_path, &root, source_kind)
        .map_err(|error| invalid(error.message))?;
    let owner = prove_already_read_metadata_owner(relative, preimage)
        .map_err(|error| invalid(error.message))?;
    if source_kind != SourceSetKind::Configuration
        || root.is_configuration_extension()
        || !crate::dialect::root_version::is_writable(root.version())
        || root.version() != Some(authority.expected_format())
        || root.version() != owner.version()
        || !root.registers(kind.as_str(), name)
        || owner.artifact_kind() != kind.as_str()
        || owner.artifact_name() != Some(name)
    {
        return Err(invalid(
            "QuickChoice requires an existing registered object in the ordinary configuration"
                .into(),
        ));
    }
    validate(preimage, kind, name).map_err(|message| {
        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message)
            .at_path(format!("ops[{index}].args.values.QuickChoice"))
    })
}

pub(crate) fn validate(
    bytes: &[u8],
    kind: MetadataKind,
    expected_name: &str,
) -> Result<(), String> {
    let (_, document) = unica_xml_format::read::parse_metadata_image(bytes)?;
    validate_document(&document, kind, expected_name)
}

pub(crate) fn is_editable(
    bytes: &[u8],
    kind: MetadataKind,
    name: &str,
    configuration_version: Option<&str>,
) -> bool {
    if !has_addressed_quick_choice(kind)
        || !crate::dialect::root_version::is_writable(configuration_version)
    {
        return false;
    }
    let Ok((text, document)) = unica_xml_format::read::parse_metadata_image(bytes) else {
        return false;
    };
    unica_source_designer::roots::root_version_literal(text, document.root_element()).as_deref()
        == configuration_version
        && validate_document(&document, kind, name).is_ok()
}

fn validate_document(
    document: &roxmltree::Document<'_>,
    kind: MetadataKind,
    expected_name: &str,
) -> Result<(), String> {
    let properties = descriptor_properties(document, kind.as_str())?;
    let name = direct(properties, "Name")?;
    if !plain_text(name) || direct_text_content(name) != expected_name {
        return Err("descriptor Name does not match the addressed owner".into());
    }
    if direct_meta_info_property(properties, kind.as_str(), "ExtendedConfigurationObject")
        .map_err(|error| error.message)?
        .is_some()
    {
        return Err(
            "QuickChoice requires the owner descriptor of an ordinary configuration".into(),
        );
    }
    let owner = properties
        .parent_element()
        .expect("proved descriptor owner");
    if !crate::edit::inline_standalone_child_names_from(owner).is_empty() {
        return Err(
            "QuickChoice requires a platform-exported owner with standalone child registrations"
                .into(),
        );
    }
    active_flag(properties, kind).map(|_| ())
}

fn plain_text(node: Node<'_, '_>) -> bool {
    strict_text_leaf_is_valid(node) && !node.children().any(|child| child.is_pi())
}

pub(crate) fn observed_flag(node: Node<'_, '_>) -> Option<bool> {
    if !plain_text(node) {
        return None;
    }
    match direct_text_content(node).as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

pub(crate) fn active_flag<'a, 'input>(
    properties: Node<'a, 'input>,
    kind: MetadataKind,
) -> Result<(Node<'a, 'input>, bool), String> {
    let property = |field| {
        direct_meta_info_property(properties, kind.as_str(), field)
            .map_err(|error| error.message)?
            .ok_or_else(|| format!("{} has no {field} property", kind.as_str()))
    };
    let mode = property("ChoiceMode")?;
    if !plain_text(mode) || direct_text_content(mode) != "BothWays" {
        return Err("QuickChoice requires ChoiceMode=BothWays".into());
    }
    let leaf = property("QuickChoice")?;
    let value = observed_flag(leaf)
        .ok_or_else(|| "QuickChoice must be an existing plain XML boolean".to_string())?;
    Ok((leaf, value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use unica_metadata::descriptor_operations::{PropertiesOperation, PropertiesSite};
    use unica_metadata::property_input::{decode_properties, PropertiesIntent};

    fn descriptor(choice: &str, mode: &str) -> String {
        format!(
            "<m:MetaDataObject xmlns:m=\"http://v8.1c.ru/8.3/MDClasses\" version=\"2.20\">\r\n\
            <m:Enum><m:Properties><m:Name>Probe</m:Name>{choice}{mode}<m:Comment>Keep</m:Comment>\
            </m:Properties><m:ChildObjects/></m:Enum></m:MetaDataObject>"
        )
    }

    fn operation(value: bool) -> MetaEditOperation {
        let intent = decode_properties(
            PropertiesOperation::Set,
            PropertiesSite::Metadata {
                kind: MetadataKind::Enum,
                source_kind: SourceSetKind::Configuration,
            },
            &json!({"values":{"QuickChoice":value}}),
            "args",
        )
        .unwrap();
        let PropertiesIntent::Metadata(values) = intent else {
            panic!("expected a typed property edit")
        };
        MetaEditOperation::SetProperties { values }
    }

    /// rule: INV.SOURCE.OBSERVED-BYTES
    #[test]
    fn addressed_quick_choice_preserves_lexical_noop_and_edits_only_text() {
        let source = descriptor(
            "<m:QuickChoice>f<!--keep-->al&#115;e</m:QuickChoice>",
            "<m:ChoiceMode>BothWays</m:ChoiceMode>",
        );
        let mut updated = source.clone();
        crate::edit::apply_typed_operations_to_image_with_seed(
            &mut updated,
            &[operation(false)],
            "",
            b"probe",
        )
        .unwrap();
        assert_eq!(updated, source);
        crate::edit::apply_typed_operations_to_image_with_seed(
            &mut updated,
            &[operation(true)],
            "",
            b"probe",
        )
        .unwrap();
        assert_eq!(
            updated,
            source.replace("f<!--keep-->al&#115;e", "true<!--keep-->")
        );
    }

    #[test]
    fn addressed_quick_choice_refuses_inactive_and_damaged_leaves() {
        let flag = "<m:QuickChoice>false</m:QuickChoice>";
        let active = "<m:ChoiceMode>BothWays</m:ChoiceMode>";
        for (choice, mode) in [
            ("", active),
            ("<m:QuickChoice>Auto</m:QuickChoice>", active),
            (
                "<m:QuickChoice xmlns:m=\"urn:foreign\">false</m:QuickChoice>",
                active,
            ),
            (
                "<m:QuickChoice>false</m:QuickChoice><m:QuickChoice>true</m:QuickChoice>",
                active,
            ),
            (flag, ""),
            (flag, "<m:ChoiceMode>FromForm</m:ChoiceMode>"),
            (flag, "<m:ChoiceMode>Both<?test x?>Ways</m:ChoiceMode>"),
        ] {
            let source = descriptor(choice, mode);
            assert!(validate(source.as_bytes(), MetadataKind::Enum, "Probe").is_err());
        }
    }

    #[test]
    fn addressed_quick_choice_refuses_inlined_child_registrations() {
        let source = descriptor(
            "<m:QuickChoice>false</m:QuickChoice>",
            "<m:ChoiceMode>BothWays</m:ChoiceMode>",
        );
        let source = source.replace("<m:ChildObjects/>", "<m:ChildObjects><m:Form><m:Properties><m:Name>Picker</m:Name></m:Properties></m:Form></m:ChildObjects>");
        assert!(validate(source.as_bytes(), MetadataKind::Enum, "Probe")
            .unwrap_err()
            .contains("standalone child registrations"));
    }
}
