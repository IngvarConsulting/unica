// module: private
//! Explicit distribution flags in the local ExchangePlan descriptor.

use roxmltree::Node;
use unica_metadata::{
    MetaDiagnostic, MetaDiagnosticCode, MetaInfoPropertyValueKind, MetaPropertyChanges,
    MetaPropertyKey,
};

use crate::info_projection::{
    direct_meta_info_property, direct_text_content, meta_info_property_value_is_valid,
};

const MD: &str = "http://v8.1c.ru/8.3/MDClasses";
const DISTRIBUTED: &str = "DistributedInfoBase";
const INCLUDE_EXTENSIONS: &str = "IncludeConfigurationExtensions";

pub(crate) fn edited_field(changes: &MetaPropertyChanges) -> Option<&'static str> {
    let mut field = None;
    for (key, _) in changes.entries() {
        match key {
            MetaPropertyKey::IncludeConfigurationExtensions => return Some(INCLUDE_EXTENSIONS),
            MetaPropertyKey::DistributedInfoBase => field = Some(DISTRIBUTED),
            _ => {}
        }
    }
    field
}

#[derive(Clone, Copy)]
pub(crate) struct ExchangePlanFlags {
    distributed: bool,
    include_extensions: Option<bool>,
}

impl ExchangePlanFlags {
    pub(crate) fn read(object: Node<'_, '_>, edited: &str) -> Result<Self, MetaDiagnostic> {
        let root = object.document().root_element();
        if !root.has_tag_name((MD, "MetaDataObject"))
            || root.children().filter(Node::is_element).count() != 1
            || !object.has_tag_name((MD, "ExchangePlan"))
        {
            return Err(invalid(
                edited,
                "distribution flags require one ExchangePlan owner",
            ));
        }
        let mut containers = object
            .children()
            .filter(|node| node.has_tag_name("Properties"));
        let Some(properties) = containers
            .next()
            .filter(|node| node.has_tag_name((MD, "Properties")))
        else {
            return Err(invalid(edited, "ExchangePlan has no supported Properties"));
        };
        if containers.next().is_some() {
            return Err(invalid(
                edited,
                "ExchangePlan has multiple Properties containers",
            ));
        }
        let read_flag = |field, required| {
            flag(properties, field, required).map_err(|message| invalid(edited, message))
        };
        let distributed = read_flag(DISTRIBUTED, true)?.expect("required boolean flag");
        let include_extensions = read_flag(INCLUDE_EXTENSIONS, edited == INCLUDE_EXTENSIONS)?;
        Ok(Self {
            distributed,
            include_extensions,
        })
    }

    pub(crate) fn current(self, key: MetaPropertyKey) -> Option<bool> {
        match key {
            MetaPropertyKey::DistributedInfoBase => Some(self.distributed),
            MetaPropertyKey::IncludeConfigurationExtensions => self.include_extensions,
            _ => None,
        }
    }
}

pub(crate) fn validate_final(bytes: &[u8], edited: &str) -> Result<(), MetaDiagnostic> {
    let (_, document) = unica_xml_format::read::parse_metadata_image(bytes)
        .map_err(|message| invalid(edited, message))?;
    let object = crate::edit::meta_edit_object_node(&document)
        .map_err(|message| invalid(edited, message))?;
    let flags = ExchangePlanFlags::read(object, edited)?;
    if flags.include_extensions == Some(true) && !flags.distributed {
        return Err(invalid(
            edited,
            "IncludeConfigurationExtensions can be true only when DistributedInfoBase is true",
        ));
    }
    Ok(())
}

fn flag(properties: Node<'_, '_>, field: &str, required: bool) -> Result<Option<bool>, String> {
    let node = direct_meta_info_property(properties, "ExchangePlan", field)
        .map_err(|error| error.message)?;
    let Some(node) = node else {
        return if required {
            Err(format!("ExchangePlan property `{field}` is absent"))
        } else {
            Ok(None)
        };
    };
    if !meta_info_property_value_is_valid(node, MetaInfoPropertyValueKind::Boolean) {
        return Err(format!(
            "ExchangePlan property `{field}` must be an explicit boolean"
        ));
    }
    Ok(Some(direct_text_content(node) == "true"))
}

fn invalid(field: &str, message: impl Into<String>) -> MetaDiagnostic {
    MetaDiagnostic::error(MetaDiagnosticCode::InvalidArguments, message)
        .with_field(format!("values.{field}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::apply_typed_properties;
    use unica_metadata::{MetaPropertyInput, MetaPropertyValue, MetadataKind};

    fn descriptor(distributed: bool, include: &str) -> String {
        format!(
            r#"<m:MetaDataObject xmlns:m="{MD}"><m:ExchangePlan uuid="11223344-5566-7788-99aa-bbccddeeff00"><m:Properties><m:Name>Probe</m:Name><m:DistributedInfoBase>{distributed}</m:DistributedInfoBase>{include}<m:Comment>Other property</m:Comment></m:Properties></m:ExchangePlan></m:MetaDataObject>"#,
        )
    }

    fn edits(values: &[(&str, bool)]) -> MetaPropertyChanges {
        MetaPropertyChanges::convert(
            MetadataKind::ExchangePlan,
            values
                .iter()
                .map(|(field, value)| {
                    MetaPropertyInput::new(*field, MetaPropertyValue::Boolean(*value))
                })
                .collect(),
        )
        .unwrap()
    }

    /// rule: INV.SOURCE.OBJECT-INTEGRITY-AT-PUBLICATION
    #[test]
    fn exchange_plan_final_image_accepts_only_compatible_flags() {
        for (distributed, include, allowed) in [
            (false, false, true),
            (true, false, true),
            (true, true, true),
            (false, true, false),
        ] {
            let source = descriptor(
                distributed,
                &format!("<m:{INCLUDE_EXTENSIONS}>{include}</m:{INCLUDE_EXTENSIONS}>"),
            );
            assert_eq!(
                validate_final(source.as_bytes(), INCLUDE_EXTENSIONS).is_ok(),
                allowed
            );
        }
    }

    /// rule: INV.SOURCE.METADATA-NODE-PROPERTIES
    #[test]
    fn distribution_only_preserves_the_legacy_absence_of_the_extensions_flag() {
        let mut source = descriptor(false, "");
        apply_typed_properties(&mut source, &edits(&[(DISTRIBUTED, true)]), "").unwrap();
        assert_eq!(source, descriptor(true, ""));
        validate_final(source.as_bytes(), DISTRIBUTED).unwrap();

        let previous = source.clone();
        let error = apply_typed_properties(
            &mut source,
            &edits(&[(DISTRIBUTED, false), (INCLUDE_EXTENSIONS, false)]),
            "",
        )
        .unwrap_err();
        assert_eq!(
            error.field.as_deref(),
            Some("values.IncludeConfigurationExtensions")
        );
        assert_eq!(source, previous);
    }

    /// rule: INV.SOURCE.OBSERVED-BYTES
    #[test]
    fn flag_edits_preserve_prefix_and_neighbors_and_refuse_ambiguous_leaves() {
        let original = descriptor(true, "<m:IncludeConfigurationExtensions><![CDATA[false]]></m:IncludeConfigurationExtensions>");
        let mut source = original.clone();
        apply_typed_properties(&mut source, &edits(&[(INCLUDE_EXTENSIONS, false)]), "").unwrap();
        assert_eq!(source, original);
        apply_typed_properties(&mut source, &edits(&[(INCLUDE_EXTENSIONS, true)]), "").unwrap();
        assert_eq!(
            source,
            descriptor(
                true,
                "<m:IncludeConfigurationExtensions>true</m:IncludeConfigurationExtensions>"
            ),
        );
        for malformed in [
            "<m:IncludeConfigurationExtensions>false</m:IncludeConfigurationExtensions><m:IncludeConfigurationExtensions>false</m:IncludeConfigurationExtensions>",
            "<IncludeConfigurationExtensions xmlns='urn:other'>false</IncludeConfigurationExtensions>",
            "<m:IncludeConfigurationExtensions>1</m:IncludeConfigurationExtensions>",
            "<m:IncludeConfigurationExtensions/>",
        ] {
            let original = descriptor(true, malformed);
            let mut source = original.clone();
            assert!(apply_typed_properties(&mut source, &edits(&[(INCLUDE_EXTENSIONS, false)]), "").is_err(), "{source}");
            assert_eq!(source, original);
        }
    }
}
