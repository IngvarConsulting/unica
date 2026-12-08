//! The proof for changing the number prefix of a registered Task.
// module: private
use crate::dialect::root_version;
use crate::info_projection::{
    direct_meta_info_property, direct_text_content, observe_meta_info_property,
    strict_text_leaf_is_valid,
};
use crate::validation::{exact_mdclasses_children, exact_metadata_artifact, MetadataAdmission};
use std::path::Path;
use unica_address::source_target::MetadataAddress;
use unica_metadata::{MetaEditOperation, MetadataKind};
use unica_metadata::{MetaInfoPropertyValue, MetaPropertyKey, TASK_NUMBER_AUTO_PREFIX_MODES};
use unica_source_contract::proposal::{ApplyPlanError, ApplyPlanErrorKind, ApplyProposal};
use unica_source_contract::SourceSetKind;
use unica_source_designer::owner::prove_already_read_source_set_owner;

pub(crate) fn affects(operation: &MetaEditOperation) -> bool {
    matches!(operation, MetaEditOperation::SetProperties { values }
        if values.entries().iter().any(|(key, _)| *key == MetaPropertyKey::TaskNumberAutoPrefix))
}

pub(crate) fn validate(
    staged: &mut ApplyProposal<'_>,
    source_kind: SourceSetKind,
    target: &MetadataAddress,
    bytes: &[u8],
    index: usize,
    error_kind: ApplyPlanErrorKind,
) -> Result<(), ApplyPlanError> {
    let at = format!("ops[{index}].args.values.TaskNumberAutoPrefix");
    let invalid = |message: String| ApplyPlanError::new(error_kind, message).at_path(&at);
    let mut parts = target.segments();
    let (Some("Task"), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(invalid("TaskNumberAutoPrefix requires a named Task".into()));
    };
    if source_kind != SourceSetKind::Configuration {
        return Err(invalid(
            "TaskNumberAutoPrefix requires an ordinary configuration".into(),
        ));
    }

    let configuration = Path::new("Configuration.xml");
    let root = staged
        .read(configuration)
        .map_err(|error| ApplyPlanError::staging(error, &at))?
        .ok_or_else(|| invalid("configuration descriptor was not found".into()))?;
    let root = prove_already_read_source_set_owner(configuration, &root, source_kind)
        .map_err(|error| invalid(error.message))?;
    if root.is_configuration_extension() || !root_version::is_writable(root.version()) {
        return Err(invalid(
            "TaskNumberAutoPrefix requires an ordinary writable configuration descriptor".into(),
        ));
    }
    if !root.registers("Task", name) {
        return Err(invalid(format!(
            "the configuration does not register Task.{name}"
        )));
    }
    validate_descriptor(bytes, name, root.version()).map_err(invalid)
}

pub(crate) fn validate_descriptor(
    bytes: &[u8],
    name: &str,
    version: Option<&str>,
) -> Result<(), String> {
    let (text, document) = unica_xml_format::read::parse_metadata_image(bytes)?;
    let object = exact_metadata_artifact(&document, MetadataAdmission::Writable)?;
    if object.tag_name().name() != "Task"
        || unica_source_designer::roots::root_version_literal(text, document.root_element())
            .as_deref()
            != version
    {
        return Err("Task descriptor does not match the selected kind or export format".into());
    }
    // A changed legacy inline registration would be normalized during publication planning.
    if !crate::edit::inline_standalone_child_names_from(object).is_empty() {
        return Err(
            "re-export inline form or template registrations before changing TaskNumberAutoPrefix"
                .into(),
        );
    }
    let properties = exact_mdclasses_children(object, "Properties", "Task descriptor")?;
    let [properties] = properties.as_slice() else {
        return Err("Task descriptor must have one direct Properties element".into());
    };
    let names = exact_mdclasses_children(*properties, "Name", "Task descriptor")?;
    let [identity] = names.as_slice() else {
        return Err("Task descriptor must have one direct Name".into());
    };
    if properties.attributes().len() != 0
        || !is_exact_scalar(*identity)
        || direct_text_content(*identity) != name
        || !exact_mdclasses_children(
            *properties,
            "ExtendedConfigurationObject",
            "Task descriptor",
        )?
        .is_empty()
    {
        return Err("Task descriptor does not prove its selected configuration identity".into());
    }
    let number_type = direct_meta_info_property(*properties, "Task", "NumberType")
        .map_err(|error| error.message)?;
    if !number_type
        .is_some_and(|node| is_exact_scalar(node) && direct_text_content(node) == "String")
    {
        return Err("TaskNumberAutoPrefix requires NumberType=String".into());
    }
    let mode = observe_meta_info_property(*properties, MetadataKind::Task, "TaskNumberAutoPrefix")
        .map_err(|error| error.message)?;
    if !matches!(mode, Some(MetaInfoPropertyValue::String(value)) if TASK_NUMBER_AUTO_PREFIX_MODES.contains(&value.as_str()))
    {
        return Err(
            "Task must have one existing TaskNumberAutoPrefix with a recognized mode".into(),
        );
    }
    Ok(())
}

fn is_exact_scalar(node: roxmltree::Node<'_, '_>) -> bool {
    strict_text_leaf_is_valid(node) && !node.children().any(|child| child.is_pi())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(number_type: &str, prefix: &str) -> String {
        format!(
            r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Task><Properties><Name>Work</Name>{number_type}{prefix}</Properties></Task></MetaDataObject>"#
        )
    }

    /// rule: INV.SOURCE.METADATA-NODE-PROPERTIES
    #[test]
    fn editable_task_requires_exact_number_and_mode_declarations() {
        let string = "<NumberType>String</NumberType>";
        let disabled = "<TaskNumberAutoPrefix>DontUse</TaskNumberAutoPrefix>";
        let enabled = "<m:TaskNumberAutoPrefix xmlns:m=\"http://v8.1c.ru/8.3/MDClasses\"><![CDATA[BusinessProcessNumber]]></m:TaskNumberAutoPrefix>";
        for (number_type, prefix) in [(string, disabled), (string, enabled)] {
            let xml = task(number_type, prefix);
            validate_descriptor(xml.as_bytes(), "Work", Some("2.20")).unwrap();
            assert!(validate_descriptor(xml.as_bytes(), "Other", Some("2.20")).is_err());
            assert!(validate_descriptor(xml.as_bytes(), "Work", Some("2.21")).is_err());
        }
        for (number_type, invalid_prefix) in [
            ("<NumberType>Number</NumberType>", disabled),
            ("<NumberType>Str<?probe value?>ing</NumberType>", disabled),
            (
                string,
                "<TaskNumberAutoPrefix>Dont<?probe value?>Use</TaskNumberAutoPrefix>",
            ),
            ("", disabled),
            (
                "<NumberType xmlns=\"urn:foreign\">String</NumberType>",
                disabled,
            ),
            (string, ""),
            (string, "<TaskNumberAutoPrefix/>"),
            (
                string,
                "<TaskNumberAutoPrefix> DontUse </TaskNumberAutoPrefix>",
            ),
            (
                string,
                "<TaskNumberAutoPrefix xmlns=\"urn:foreign\">DontUse</TaskNumberAutoPrefix>",
            ),
            (
                string,
                "<TaskNumberAutoPrefix><Mode>DontUse</Mode></TaskNumberAutoPrefix>",
            ),
        ] {
            let xml = task(number_type, invalid_prefix);
            assert!(
                validate_descriptor(xml.as_bytes(), "Work", Some("2.20")).is_err(),
                "{xml}"
            );
        }
        let bad_name = task(string, disabled)
            .replace("<Name>Work</Name>", "<Name>Wo<?probe identity?>rk</Name>");
        assert!(validate_descriptor(bad_name.as_bytes(), "Work", Some("2.20")).is_err());
        let inline_form = task(string, disabled).replace("</Task>", "<ChildObjects><Form><Properties><Name>Editor</Name></Properties></Form></ChildObjects></Task>");
        assert!(validate_descriptor(inline_form.as_bytes(), "Work", Some("2.20")).is_err());
        for prefix in [
            format!("{disabled}{enabled}"),
            format!("<Nested>{enabled}</Nested>"),
        ] {
            let xml = task(string, &prefix);
            assert!(
                validate_descriptor(xml.as_bytes(), "Work", Some("2.20")).is_err(),
                "{xml}"
            );
        }
    }
}
