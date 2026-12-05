//! The native IntegrationService address is one exact string in its descriptor.
// module: private

use crate::descriptor_comment::{descriptor_properties, direct, replace_text_leaf};
use crate::info_projection::{
    direct_meta_info_property, direct_text_content, strict_text_leaf_is_valid,
};
use roxmltree::{Document, Node};
use unica_metadata::descriptor_operations::EXTERNAL_INTEGRATION_SERVICE_ADDRESS as ADDRESS;

const KIND: &str = "IntegrationService";

pub(crate) fn address_field<'a, 'input>(
    properties: Node<'a, 'input>,
) -> Result<Option<Node<'a, 'input>>, String> {
    let field =
        direct_meta_info_property(properties, KIND, ADDRESS).map_err(|error| error.message)?;
    if field.is_some_and(|node| !is_plain_text(node)) {
        return Err(format!("{KIND} requires one plain-text {ADDRESS}"));
    }
    Ok(field)
}

fn is_plain_text(node: Node<'_, '_>) -> bool {
    strict_text_leaf_is_valid(node) && !node.children().any(|child| child.is_pi())
}

/// The caller proves the registered owner and writable dialect before replacing the field.
pub(crate) fn patch_address(
    source: &str,
    expected_name: &str,
    value: &str,
) -> Result<String, String> {
    let document = Document::parse(source).map_err(|error| error.to_string())?;
    let properties = descriptor_properties(&document, KIND)?;
    let name = direct(properties, "Name")?;
    if !is_plain_text(name) || direct_text_content(name) != expected_name {
        return Err(format!("{KIND} Name does not match the addressed owner"));
    }
    let field =
        address_field(properties)?.ok_or_else(|| format!("{KIND} has no {ADDRESS} property"))?;
    if direct_text_content(field) == value {
        return Ok(source.to_string());
    }

    let updated = replace_text_leaf(source, field, value)?;
    let document = Document::parse(&updated).map_err(|error| error.to_string())?;
    let properties = descriptor_properties(&document, KIND)?;
    if address_field(properties)?
        .map(direct_text_content)
        .as_deref()
        != Some(value)
    {
        return Err(format!(
            "{ADDRESS} postimage does not contain the requested value"
        ));
    }
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn descriptor(address: &str) -> String {
        format!(
            "<md:MetaDataObject xmlns:md=\"http://v8.1c.ru/8.3/MDClasses\">\r\n\
             <md:IntegrationService uuid=\"16780000-0000-4000-8000-000000000001\">\r\n\
             <md:InternalInfo/>\n<md:Properties><md:Name>Probe</md:Name>{address}\r\n\
             </md:Properties><md:ChildObjects><md:IntegrationServiceChannel/></md:ChildObjects>\r\n\
             </md:IntegrationService></md:MetaDataObject>"
        )
    }

    fn observe(source: &str) -> serde_json::Value {
        let mut payload = json!({"properties":[{"key":"Comment","value":"independent"}]});
        crate::identity_root_facts::enrich_identity_root_facts(
            source.as_bytes(),
            KIND,
            &mut payload,
        )
        .unwrap();
        payload
    }

    /// rule: INV.SOURCE.INCOMPLETE-METADATA-READ
    #[test]
    fn external_address_distinguishes_empty_absent_and_damaged() {
        let empty = format!("<md:{ADDRESS}/>");
        let empty_payload = observe(&format!("\u{feff}{}", descriptor(&empty)));
        assert_eq!(empty_payload["properties"][1]["key"], ADDRESS);
        assert_eq!(empty_payload["properties"][1]["value"]["value"], "");
        assert_eq!(
            observe(&descriptor(""))["properties"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(observe(&descriptor("")).get("unreadable").is_none());
        assert!(patch_address(&descriptor(""), "Probe", "new")
            .unwrap_err()
            .contains("has no"));

        for field in [
            format!("{empty}{empty}"),
            format!("<md:{ADDRESS} xmlns:md=\"urn:foreign\"/>"),
            format!("<md:{ADDRESS} invalid=\"true\"/>"),
            format!("<md:{ADDRESS}><nested/></md:{ADDRESS}>"),
            format!("<md:{ADDRESS}><?invalid value?></md:{ADDRESS}>"),
        ] {
            let source = descriptor(&field);
            let damaged = observe(&source);
            assert_eq!(damaged["properties"].as_array().unwrap().len(), 1);
            assert_eq!(
                damaged["unreadable"][0]["field"],
                format!("properties.{ADDRESS}")
            );
            assert!(patch_address(&source, "Probe", "new").is_err());
        }
    }

    /// rule: INV.SOURCE.METADATA-MUTATION-VALIDITY
    #[test]
    fn external_address_patch_preserves_siblings_and_equivalent_spelling() {
        let old_field = format!(
            "<a:{ADDRESS} xmlns:a=\"http://v8.1c.ru/8.3/MDClasses\"> \
             &amp;<![CDATA[<ю>]]>&#13;</a:{ADDRESS}>"
        );
        let source = descriptor(&old_field);
        assert_eq!(patch_address(&source, "Probe", " &<ю>\r").unwrap(), source);
        assert!(patch_address(&source, "Other", "new").is_err());
        let value = " https://example.invalid/?name=\"Ё\"&next=<x>\t\n\r ";
        let opening = format!("<a:{ADDRESS} xmlns:a=\"http://v8.1c.ru/8.3/MDClasses\"");
        let expected = descriptor(&format!("{opening}> https://example.invalid/?name=&quot;Ё&quot;&amp;next=&lt;x&gt;&#9;&#10;&#13; </a:{ADDRESS}>"));
        let patched = patch_address(&source, "Probe", value).unwrap();
        assert_eq!(patched, expected);
        let read = observe(&patched);
        assert_eq!(read["properties"][1]["value"]["value"], value);
        assert_eq!(
            patch_address(&patched, "Probe", "").unwrap(),
            descriptor(&format!("{opening}/>"))
        );
    }
}
