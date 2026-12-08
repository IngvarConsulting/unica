//! Read and change the native boundary movement property of an existing Sequence.
// module: private

use crate::descriptor_comment::{descriptor_properties, direct};
use crate::info_projection::{
    direct_meta_info_property, direct_text_content, strict_text_leaf_is_valid,
};
use roxmltree::{Document, Node};
use unica_metadata::property_input::SequenceBoundaryMode;

const KIND: &str = "Sequence";
const PROPERTY: &str = SequenceBoundaryMode::PROPERTY;

pub(crate) fn observed(node: Node<'_, '_>) -> Result<SequenceBoundaryMode, String> {
    if strict_text_leaf_is_valid(node) && !node.children().any(|child| child.is_pi()) {
        if let Some(mode) = SequenceBoundaryMode::parse(&direct_text_content(node)) {
            return Ok(mode);
        }
    }
    Err(format!(
        "{KIND}.{PROPERTY} must be a plain DontMove or Move value"
    ))
}

fn property<'a, 'input>(properties: Node<'a, 'input>) -> Result<Node<'a, 'input>, String> {
    direct_meta_info_property(properties, KIND, PROPERTY)
        .map_err(|error| error.message)?
        .ok_or_else(|| format!("{KIND} has no {PROPERTY} property"))
}

pub(crate) fn patch(
    source: &str,
    name: &str,
    mode: SequenceBoundaryMode,
) -> Result<String, String> {
    let descriptor = Document::parse(source).map_err(|error| error.to_string())?;
    let properties = descriptor_properties(&descriptor, KIND)?;
    let owner = direct(properties, "Name")?;
    if !strict_text_leaf_is_valid(owner)
        || owner.children().any(|child| child.is_pi())
        || direct_text_content(owner) != name
    {
        return Err(format!("{KIND} Name does not match the addressed owner"));
    }
    let field = property(properties)?;
    if observed(field)? == mode {
        return Ok(source.to_string());
    }

    // The existing token splice preserves raw markup around a proved scalar.
    let edits = crate::edit::boolean_text_edits(source, field, mode.as_str())
        .ok_or_else(|| format!("{PROPERTY} has no editable text"))?;
    let mut updated = source.to_string();
    for (range, value) in edits.into_iter().rev() {
        updated.replace_range(range, value);
    }
    let postimage = Document::parse(&updated).map_err(|error| error.to_string())?;
    let actual = observed(property(descriptor_properties(&postimage, KIND)?)?)?;
    if actual != mode {
        return Err(format!(
            "{PROPERTY} postimage does not contain the requested mode"
        ));
    }
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn descriptor(field: &str) -> String {
        format!(
            "<m:MetaDataObject xmlns:m=\"http://v8.1c.ru/8.3/MDClasses\" version=\"2.20\">\r\n\
             <m:Sequence uuid=\"16770000-0000-4000-8000-000000000001\"><m:InternalInfo/>\n\
             <m:Properties><m:Name>Ledger</m:Name>{field}\r\n\
             <m:Documents><m:Item>Document.Order</m:Item></m:Documents></m:Properties>\r\n\
             <m:ChildObjects><m:Dimension><m:Properties><m:Name>Company</m:Name></m:Properties>\
             </m:Dimension></m:ChildObjects></m:Sequence></m:MetaDataObject>"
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

    /// rule: INV.SOURCE.OBSERVED-BYTES
    #[test]
    fn sequence_boundary_edit_preserves_markup_and_sibling_bytes() {
        let original = descriptor(&format!(
            "<m:{PROPERTY}>D&#111;nt<!-- note -->Move</m:{PROPERTY}>"
        ));
        assert_eq!(
            observe(&format!("\u{feff}{original}"))["properties"][1]["value"]["value"],
            "DontMove"
        );
        assert_eq!(
            patch(&original, "Ledger", SequenceBoundaryMode::DontMove).unwrap(),
            original
        );
        let updated = patch(&original, "Ledger", SequenceBoundaryMode::Move).unwrap();
        assert_eq!(
            updated,
            descriptor(&format!("<m:{PROPERTY}>Move<!-- note --></m:{PROPERTY}>"))
        );
        assert_eq!(observe(&updated)["properties"][1]["value"]["value"], "Move");
        assert!(patch(&original, "Other", SequenceBoundaryMode::Move).is_err());
    }

    /// rule: INV.SOURCE.INCOMPLETE-METADATA-READ
    #[test]
    fn sequence_boundary_observation_distinguishes_absent_and_damaged() {
        let absent = descriptor("");
        assert_eq!(observe(&absent)["properties"].as_array().unwrap().len(), 1);
        assert!(observe(&absent).get("unreadable").is_none());
        assert!(patch(&absent, "Ledger", SequenceBoundaryMode::Move)
            .unwrap_err()
            .contains("has no"));
        for field in [
            format!("<m:{PROPERTY}/>"),
            format!("<m:{PROPERTY}>move</m:{PROPERTY}>"),
            format!("<m:{PROPERTY}> Move </m:{PROPERTY}>"),
            format!("<m:{PROPERTY} xmlns:m=\"urn:test\">Move</m:{PROPERTY}>"),
            format!("<m:{PROPERTY} bad=\"true\">Move</m:{PROPERTY}>"),
            format!("<m:{PROPERTY}><value>Move</value></m:{PROPERTY}>"),
            format!("<m:{PROPERTY}>Move<?test private?></m:{PROPERTY}>"),
            format!("<m:{PROPERTY}>Move</m:{PROPERTY}><m:{PROPERTY}>DontMove</m:{PROPERTY}>"),
        ] {
            let source = descriptor(&field);
            let facts = observe(&source);
            assert_eq!(facts["properties"].as_array().unwrap().len(), 1);
            assert_eq!(
                facts["unreadable"][0]["field"],
                format!("properties.{PROPERTY}")
            );
            assert!(patch(&source, "Ledger", SequenceBoundaryMode::Move).is_err());
        }
    }
}
