// module: private
//! The existing, scalar VariantsStorage slot of a Report descriptor.

use roxmltree::{Document, Node};
use unica_address::source_target::MetadataAddress;
use unica_metadata::property_input::report_variants_storage_reference;
use unica_xml_format::read::direct_text;

fn owner_properties<'a, 'input>(
    doc: &'a Document<'input>,
    kind: &str,
    name: &str,
) -> Result<Node<'a, 'input>, String> {
    let properties = crate::descriptor_comment::descriptor_properties(doc, kind)?;
    let observed_name = crate::descriptor_comment::direct(properties, "Name")?;
    if observed_name.attributes().len() != 0
        || observed_name
            .children()
            .any(|node| node.is_element() || node.is_pi())
        || direct_text(observed_name) != name
    {
        return Err(format!("descriptor does not identify `{kind}.{name}`"));
    }
    Ok(properties)
}

pub(crate) fn validate_storage_identity(bytes: &[u8], name: &str) -> Result<(), String> {
    let (_, doc) = unica_xml_format::read::parse_metadata_image(bytes)?;
    owner_properties(&doc, "SettingsStorage", name).map(|_| ())
}

fn field<'a, 'input>(doc: &'a Document<'input>, name: &str) -> Result<Node<'a, 'input>, String> {
    let properties = owner_properties(doc, "Report", name)?;
    let field = crate::descriptor_comment::direct(properties, "VariantsStorage")?;
    if field.attributes().len() != 0
        || field
            .children()
            .any(|node| node.is_element() || node.is_pi())
    {
        return Err("Report.VariantsStorage must be one plain metadata reference".into());
    }
    Ok(field)
}

fn value(field: Node<'_, '_>) -> Result<Option<MetadataAddress>, String> {
    let text = direct_text(field);
    let value = text.trim();
    if value.is_empty() {
        return Ok(None);
    }
    report_variants_storage_reference(value)
        .map(Some)
        .ok_or_else(|| {
            "Report.VariantsStorage contains an invalid SettingsStorage reference".into()
        })
}

pub(crate) fn read(bytes: &[u8], report: &str) -> Result<Option<MetadataAddress>, String> {
    let (_, doc) = unica_xml_format::read::parse_metadata_image(bytes)?;
    value(field(&doc, report)?)
}

pub(crate) fn replace(
    source: &str,
    report: &str,
    target: &MetadataAddress,
) -> Result<String, String> {
    let doc = Document::parse(source).map_err(|error| error.to_string())?;
    let field = field(&doc, report)?;
    if value(field)?.as_ref() == Some(target) {
        return Ok(source.to_string());
    }
    let range = field.range();
    let fragment = &source[range.clone()];
    let opening_end = crate::predefined::opening_tag_end(fragment)?;
    let opening = &fragment[..opening_end];
    let spelling = opening[1..]
        .split(|c: char| c.is_whitespace() || c == '/')
        .next()
        .expect("a parsed XML element has a name");
    let opening = opening.strip_suffix('/').unwrap_or(opening);
    let changed = format!("{opening}>{}</{spelling}>", target.as_str());
    let mut output = source.to_string();
    output.replace_range(range, &changed);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MD: &str = unica_source_designer::owner::MD_CLASSES_NS;

    fn descriptor(slot: &str) -> String {
        format!("<MetaDataObject xmlns=\"{MD}\"><Report><Properties><Name>Probe</Name>{slot}<SettingsStorage>SettingsStorage.Settings</SettingsStorage></Properties></Report></MetaDataObject>")
    }

    /// rule: INV.SOURCE.OBSERVED-BYTES
    #[test]
    fn variants_storage_replaces_only_the_existing_scalar() {
        let target = report_variants_storage_reference("SettingsStorage.Новое").unwrap();
        let empty = descriptor(&format!("<m:VariantsStorage xmlns:m=\"{MD}\"/>"));
        let expected = descriptor(&format!(
            "<m:VariantsStorage xmlns:m=\"{MD}\">SettingsStorage.Новое</m:VariantsStorage>"
        ));
        assert_eq!(replace(&empty, "Probe", &target).unwrap(), expected);
        let same =
            descriptor("<VariantsStorage>SettingsStorage.<!--keep-->&#1053;овое</VariantsStorage>");
        assert_eq!(replace(&same, "Probe", &target).unwrap(), same);
        assert_eq!(
            read(same.as_bytes(), "Probe").unwrap(),
            Some(target.clone())
        );

        for slot in [
            "",
            "<VariantsStorage/><VariantsStorage/>",
            "<VariantsStorage xmlns=\"urn:foreign\"/>",
            "<VariantsStorage nil=\"true\"/>",
            "<VariantsStorage><child/></VariantsStorage>",
            "<VariantsStorage>Catalog.Новое</VariantsStorage>",
        ] {
            assert!(
                replace(&descriptor(slot), "Probe", &target).is_err(),
                "{slot}"
            );
        }
    }
}
