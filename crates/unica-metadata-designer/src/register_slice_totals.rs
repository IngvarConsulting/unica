//! Slice totals on periodic InformationRegisters in the confirmed Designer dialect.
// module: private
use crate::descriptor_comment::{descriptor_properties, direct};
use crate::info_projection::{direct_text_content, strict_text_leaf_is_valid};
use roxmltree::{Document, Node};
use unica_metadata::property_input::{
    RegisterSliceTotals, ENABLE_TOTALS_SLICE_FIRST, ENABLE_TOTALS_SLICE_LAST,
};
use unica_source_contract::SourceProfile;

pub(crate) fn supports_version(version: Option<&str>) -> bool {
    version.and_then(SourceProfile::platform_xml_for_export_format)
        == Some(SourceProfile::platform_xml_8_3_27_format_2_20())
}

fn text(node: Node<'_, '_>) -> Option<String> {
    (strict_text_leaf_is_valid(node) && !node.children().any(|child| child.is_pi()))
        .then(|| direct_text_content(node))
}

fn available_value(node: Node<'_, '_>) -> Option<bool> {
    match text(node)?.as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn properties<'a, 'input>(
    source: &str,
    doc: &'a Document<'input>,
    name: &str,
) -> Result<Node<'a, 'input>, String> {
    let version = unica_source_designer::roots::root_version_literal(source, doc.root_element());
    if !supports_version(version.as_deref()) {
        return Err("slice totals require the confirmed Designer export profile".into());
    }
    let properties = descriptor_properties(doc, "InformationRegister")?;
    // A changed owner may trigger the legacy inline registration normalizer;
    // this operation must keep unrelated resource registration bytes.
    if properties
        .parent()
        .into_iter()
        .flat_map(|owner| owner.children())
        .filter(|node| node.is_element() && node.tag_name().name() == "ChildObjects")
        .flat_map(|children| children.children())
        .any(|child| {
            child.is_element()
                && matches!(child.tag_name().name(), "Form" | "Template")
                && child.children().any(|node| node.is_element())
        })
    {
        return Err(
            "re-export inline form or template registrations before changing slice totals".into(),
        );
    }
    if text(direct(properties, "Name")?).as_deref() != Some(name) {
        return Err("InformationRegister Name does not match the addressed owner".into());
    }
    let period = text(direct(properties, "InformationRegisterPeriodicity")?);
    let recording = text(direct(properties, "WriteMode")?);
    match (period.as_deref(), recording.as_deref()) {
        (
            Some("Second" | "Day" | "Month" | "Quarter" | "Year"),
            Some("Independent" | "RecorderSubordinate"),
        )
        | (Some("RecorderPosition"), Some("RecorderSubordinate")) => Ok(properties),
        _ => Err(
            "slice totals require a periodic InformationRegister with a supported recording mode"
                .into(),
        ),
    }
}

pub(crate) fn observe(source: &[u8], name: &str) -> RegisterSliceTotals {
    let result = (|| {
        let source = std::str::from_utf8(source)
            .ok()?
            .trim_start_matches('\u{feff}');
        let doc = Document::parse(source).ok()?;
        let props = properties(source, &doc, name).ok()?;
        let value = |key| direct(props, key).ok().and_then(available_value);
        Some(RegisterSliceTotals {
            first: value(ENABLE_TOTALS_SLICE_FIRST),
            last: value(ENABLE_TOTALS_SLICE_LAST),
        })
    })();
    result.unwrap_or_default()
}

fn value_leaf<'a, 'input>(
    props: Node<'a, 'input>,
    field: &str,
) -> Result<(Node<'a, 'input>, bool), String> {
    let leaf = direct(props, field)?;
    let value = available_value(leaf).ok_or_else(|| {
        format!("InformationRegister {field} requires an existing explicit boolean")
    })?;
    Ok((leaf, value))
}

pub(crate) fn patch(
    source: &str,
    name: &str,
    changes: RegisterSliceTotals,
) -> Result<String, String> {
    let doc = Document::parse(source).map_err(|error| error.to_string())?;
    let props = properties(source, &doc, name)?;
    let mut edits = Vec::new();
    for (field, value) in changes.fields() {
        let Some(value) = value else {
            continue;
        };
        let (leaf, previous) = value_leaf(props, field)?;
        if previous != value {
            let new_text = if value { "true" } else { "false" };
            edits.extend(
                crate::edit::boolean_text_edits(source, leaf, new_text).ok_or_else(|| {
                    format!("InformationRegister {field} has no writable boolean text")
                })?,
            );
        }
    }
    let mut image = source.to_string();
    edits.sort_unstable_by_key(|(range, _)| std::cmp::Reverse(range.start));
    for (range, text) in edits {
        image.replace_range(range, text);
    }
    Ok(image)
}

pub(crate) fn check_postimage(
    source: &[u8],
    name: &str,
    selected: RegisterSliceTotals,
) -> Result<(), String> {
    let source = std::str::from_utf8(source)
        .map_err(|error| error.to_string())?
        .trim_start_matches('\u{feff}');
    let doc = Document::parse(source).map_err(|error| error.to_string())?;
    let props = properties(source, &doc, name)?;
    for (field, value) in selected.fields() {
        if value.is_some() {
            value_leaf(props, field)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(period: &str, mode: &str, first: &str, last: &str) -> String {
        format!(
            "<m:MetaDataObject xmlns:m=\"http://v8.1c.ru/8.3/MDClasses\" version=\"2.20\">\r\n\
                 <m:InformationRegister><m:Properties><m:Name>Prices</m:Name>\r\n\
                 <m:InformationRegisterPeriodicity>{period}</m:InformationRegisterPeriodicity>\r\n\
                 <m:WriteMode>{mode}</m:WriteMode>{first}{last}\r\n\
                 </m:Properties><m:ChildObjects/></m:InformationRegister></m:MetaDataObject>"
        )
    }

    const FIRST: &str = "<m:EnableTotalsSliceFirst>false</m:EnableTotalsSliceFirst>";
    const LAST: &str = "<m:EnableTotalsSliceLast>true</m:EnableTotalsSliceLast>";

    /// rule: INV.SOURCE.METADATA-MUTATION-VALIDITY
    #[test]
    fn register_slice_totals_require_a_confirmed_period_and_recording_mode() {
        let changes = RegisterSliceTotals {
            first: Some(true),
            last: None,
        };
        for (period, mode, admitted) in [
            ("Month", "Independent", true),
            ("Second", "RecorderSubordinate", true),
            ("RecorderPosition", "RecorderSubordinate", true),
            ("RecorderPosition", "Independent", false),
            ("Nonperiodical", "Independent", false),
            ("Unknown", "Independent", false),
            ("Day", "Unknown", false),
        ] {
            let raw = descriptor(period, mode, FIRST, LAST);
            let expected = admitted.then_some(false);
            assert_eq!(
                observe(raw.as_bytes(), "Prices").first,
                expected,
                "{period} {mode}"
            );
            assert_eq!(
                patch(&raw, "Prices", changes).is_ok(),
                admitted,
                "{period} {mode}"
            );
            assert_eq!(
                check_postimage(raw.as_bytes(), "Prices", changes).is_ok(),
                admitted
            );
        }
        let raw = descriptor("Month", "Independent", FIRST, LAST).replace("2.20", "2.21");
        assert_eq!(
            observe(raw.as_bytes(), "Prices"),
            RegisterSliceTotals::default()
        );
        assert!(patch(&raw, "Prices", changes).is_err());
    }

    /// rule: INV.SOURCE.OBSERVED-BYTES
    #[test]
    fn register_slice_totals_preserve_the_other_flag_and_require_exact_selected_leaves() {
        let expected = FIRST.replace("false", "true");
        let single = RegisterSliceTotals {
            first: Some(true),
            last: None,
        };
        let both = RegisterSliceTotals {
            last: Some(false),
            ..single
        };
        for last in ["", "<m:EnableTotalsSliceLast>unknown</m:EnableTotalsSliceLast>",
            "<m:EnableTotalsSliceLast xmlns:m=\"urn:foreign\">true</m:EnableTotalsSliceLast>",
            "<m:EnableTotalsSliceLast nil=\"true\"/>",
            "<m:EnableTotalsSliceLast>true</m:EnableTotalsSliceLast><m:EnableTotalsSliceLast>false</m:EnableTotalsSliceLast>",
        ] {
            let raw = descriptor("Day", "Independent", FIRST, last);
            assert_eq!(observe(raw.as_bytes(), "Prices"), RegisterSliceTotals {first: Some(false), last: None});
            assert_eq!(patch(&raw, "Prices", single).unwrap(), descriptor("Day", "Independent", &expected, last));
            assert!(patch(&raw, "Prices", both).is_err());
        }
        let raw = descriptor(
            "Month",
            "Independent",
            &FIRST.replace("false", "f<!--keep-->a&#108;se"),
            LAST,
        );
        assert_eq!(
            patch(
                &raw,
                "Prices",
                RegisterSliceTotals {
                    first: Some(false),
                    last: Some(true)
                }
            )
            .unwrap(),
            raw
        );
        let expected = descriptor(
            "Month",
            "Independent",
            &FIRST.replace("false", "true<!--keep-->"),
            LAST,
        );
        assert_eq!(patch(&raw, "Prices", single).unwrap(), expected);
    }
}
