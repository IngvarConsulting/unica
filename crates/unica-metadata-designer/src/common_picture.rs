//! Existing CommonPicture availability leaves in the retained Designer descriptor.
// module: private

use crate::descriptor_comment::{descriptor_properties, direct};
use crate::info_projection::{
    direct_meta_info_property, direct_text_content, strict_text_leaf_is_valid,
};
use roxmltree::{Document, Node};
use unica_metadata::property_input::{
    CommonPicturePropertyChanges, AVAILABILITY_FOR_APPEARANCE, AVAILABILITY_FOR_CHOICE,
};

pub(crate) fn availability(node: Node<'_, '_>) -> Option<bool> {
    if !strict_text_leaf_is_valid(node) || node.children().any(|child| child.is_pi()) {
        return None;
    }
    match direct_text_content(node).as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

pub(crate) fn patch(
    source: &str,
    expected_name: &str,
    changes: &CommonPicturePropertyChanges,
) -> Result<String, String> {
    let document = Document::parse(source).map_err(|error| error.to_string())?;
    let properties = descriptor_properties(&document, "CommonPicture")?;
    let name = direct(properties, "Name")?;
    if !strict_text_leaf_is_valid(name)
        || name.children().any(|child| child.is_pi())
        || direct_text_content(name) != expected_name
    {
        return Err("CommonPicture requires one plain Name matching its target".into());
    }

    let mut edits = Vec::new();
    for (field, value) in [
        (AVAILABILITY_FOR_CHOICE, changes.choice),
        (AVAILABILITY_FOR_APPEARANCE, changes.appearance),
    ] {
        let Some(value) = value else { continue };
        let leaf = direct_meta_info_property(properties, "CommonPicture", field)
            .map_err(|error| error.message)?
            .ok_or_else(|| format!("CommonPicture has no {field} property"))?;
        let malformed = || format!("CommonPicture contains a malformed {field}");
        let before = availability(leaf).ok_or_else(malformed)?;
        if before != value {
            let replacement = if value { "true" } else { "false" };
            edits.extend(
                crate::edit::boolean_text_edits(source, leaf, replacement).ok_or_else(malformed)?,
            );
        }
    }

    let mut updated = source.to_string();
    edits.sort_unstable_by_key(|(range, _)| std::cmp::Reverse(range.start));
    for (range, value) in edits {
        updated.replace_range(range, value);
    }
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(choice: &str, appearance: &str) -> String {
        format!(
            "<m:MetaDataObject xmlns:m=\"http://v8.1c.ru/8.3/MDClasses\">\r\n\
             <m:CommonPicture><m:Properties><m:Name>Probe</m:Name><m:Comment>Keep</m:Comment>\r\n\
             {choice}\r\n{appearance}\r\n</m:Properties></m:CommonPicture></m:MetaDataObject>"
        )
    }

    /// rule: INV.SOURCE.OBSERVED-BYTES
    #[test]
    fn availability_edits_keep_split_markup_and_omitted_flags() {
        let choice = "<m:AvailabilityForChoice>f<!--keep-->al&#115;e</m:AvailabilityForChoice>";
        let appearance =
            "<m:AvailabilityForAppearance><![CDATA[true]]></m:AvailabilityForAppearance>";
        let source = descriptor(choice, appearance);
        let unchanged = CommonPicturePropertyChanges {
            choice: Some(false),
            appearance: None,
            comment: None,
        };
        assert_eq!(patch(&source, "Probe", &unchanged).unwrap(), source);
        let switched = CommonPicturePropertyChanges {
            choice: Some(true),
            ..unchanged
        };
        assert_eq!(
            patch(&source, "Probe", &switched).unwrap(),
            descriptor(
                "<m:AvailabilityForChoice>true<!--keep--></m:AvailabilityForChoice>",
                appearance
            )
        );
    }

    /// rule: INV.SOURCE.METADATA-MUTATION-VALIDITY
    #[test]
    fn availability_requires_only_the_supplied_flags_to_be_proved() {
        let good = "<m:AvailabilityForChoice>false</m:AvailabilityForChoice>";
        for appearance in [
            "",
            "<m:AvailabilityForAppearance/>",
            "<m:AvailabilityForAppearance>unknown</m:AvailabilityForAppearance>",
            "<m:AvailabilityForAppearance xmlns:m=\"urn:foreign\">false</m:AvailabilityForAppearance>",
            "<m:AvailabilityForAppearance><m:Nested/>false</m:AvailabilityForAppearance>",
            "<m:AvailabilityForAppearance>fal<?test x?>se</m:AvailabilityForAppearance>",
            "<m:AvailabilityForAppearance>false</m:AvailabilityForAppearance><m:AvailabilityForAppearance>true</m:AvailabilityForAppearance>",
        ] {
            let source = descriptor(good, appearance);
            let only_choice = CommonPicturePropertyChanges { choice: Some(true), appearance: None, comment: None };
            assert_eq!(patch(&source, "Probe", &only_choice).unwrap(), descriptor("<m:AvailabilityForChoice>true</m:AvailabilityForChoice>", appearance));
            let both = CommonPicturePropertyChanges { appearance: Some(true), ..only_choice };
            assert!(patch(&source, "Probe", &both).unwrap_err().contains(AVAILABILITY_FOR_APPEARANCE));
        }
    }
}
