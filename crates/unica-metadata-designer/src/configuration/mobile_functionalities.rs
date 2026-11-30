use super::{boolean, children, raw_scalar, scalar, CF_CAI_NS, CF_MD_NS, CF_V8_NS};
use roxmltree::{Document, Node};
use std::collections::BTreeMap;
use unica_metadata::configuration::{
    mobile_functionalities_in, mobile_functionality_default, CfMobileFunctionality,
};
use unica_source_contract::format_identity::PlatformLine;
use unica_source_designer::format_profile::platform_line_for_export_format;
use unica_xml_format::names::element_has_name;

const PROPERTY: &str = "UsedMobileApplicationFunctionalities";

type Flags<'a, 'input> = BTreeMap<String, (bool, Node<'a, 'input>)>;

pub(super) fn read(section: Node<'_, '_>) -> Result<Vec<CfMobileFunctionality>, String> {
    let mut rows = Vec::new();
    visit_flags(section, |flag, _| {
        rows.push(flag);
        Ok(())
    })?;
    Ok(rows)
}

fn visit_flags<'a, 'input>(
    section: Node<'a, 'input>,
    mut visit: impl FnMut(CfMobileFunctionality, Node<'a, 'input>) -> Result<(), String>,
) -> Result<(), String> {
    let mut reading_messages = false;
    for item in children(section, &["functionality", "permissionMessage"], CF_CAI_NS)? {
        if item.tag_name().name() == "permissionMessage" {
            validate_permission_message(item)?;
            reading_messages = true;
            continue;
        }
        if reading_messages {
            return Err("mobile functionality follows a permission message".into());
        }
        if item
            .children()
            .any(|child| child.is_text() && !child.text().unwrap_or_default().trim().is_empty())
        {
            return Err("mobile functionality has unexpected scalar text".to_string());
        }
        let mut functionality = None;
        let mut use_flag = None;
        for child in item.children().filter(|child| child.is_element()) {
            if child.tag_name().namespace() != Some(CF_CAI_NS) {
                return Err("mobile functionality has a foreign member".to_string());
            }
            match child.tag_name().name() {
                "functionality" if functionality.is_none() => functionality = Some(scalar(child)?),
                "use" if use_flag.is_none() => use_flag = Some((boolean(child)?, child)),
                _ => {
                    return Err(
                        "mobile functionality has an unexpected or duplicate member".to_string()
                    );
                }
            }
        }
        let functionality = functionality
            .filter(|value| !value.is_empty())
            .ok_or("mobile functionality has no name")?;
        let (enabled, use_node) = use_flag.ok_or("mobile functionality has no use flag")?;
        visit(
            CfMobileFunctionality {
                functionality,
                r#use: enabled,
            },
            use_node,
        )?;
    }
    Ok(())
}

fn pair<'a, 'input>(
    node: roxmltree::Node<'a, 'input>,
    names: [&str; 2],
    namespace: &str,
) -> Result<[roxmltree::Node<'a, 'input>; 2], String> {
    let elements = children(node, &names, namespace)?;
    match elements.as_slice() {
        [first, second] if [first.tag_name().name(), second.tag_name().name()] == names => {
            Ok([*first, *second])
        }
        _ => Err(format!(
            "{} must contain {} and {}",
            node.tag_name().name(),
            names[0],
            names[1]
        )),
    }
}

fn validate_permission_message(item: roxmltree::Node<'_, '_>) -> Result<(), String> {
    let [permission, description] = pair(item, ["permission", "description"], CF_CAI_NS)?;
    // RequiredMobileApplicationPermissionMessages in the supported XDTO profiles.
    if !matches!(
        raw_scalar(permission)?.as_str(),
        "Biometrics"
            | "Location"
            | "BackgroundLocation"
            | "BluetoothPrinters"
            | "Contacts"
            | "Calendars"
            | "NumberDialing"
            | "CallProcessing"
            | "CallLog"
            | "AutoSendSMS"
            | "ReceiveSMS"
            | "SMSLog"
            | "Camera"
            | "Microphone"
            | "MusicLibrary"
            | "PictureAndVideoLibraries"
            | "AudioPlaybackAndVibration"
            | "PermissionGroupPhone"
            | "PermissionGroupCallLog"
            | "PermissionGroupSMS"
            | "PostNotifications"
    ) {
        return Err("mobile permission message has an invalid permission".into());
    }
    for translation in children(description, &["item"], CF_V8_NS)? {
        let [lang, content] = pair(translation, ["lang", "content"], CF_V8_NS)?;
        if !unica_xml_format::names::xml_nmtoken_is_valid(
            raw_scalar(lang)?.trim_matches([' ', '\t', '\r', '\n']),
        ) {
            return Err("mobile permission message has an invalid language".into());
        }
        raw_scalar(content)?;
    }
    Ok(())
}

pub(crate) fn set_enabled(source: &str, wanted: &[String]) -> Result<String, String> {
    let document = Document::parse(source).map_err(|error| error.to_string())?;
    let root = document.root_element();
    let configuration = sole_element(root, "Configuration")?
        .ok_or("the configuration root has no Configuration element")?;
    let properties = sole_element(configuration, "Properties")?
        .ok_or("the configuration root has no Properties element")?;
    let line = root
        .attribute("version")
        .and_then(platform_line_for_export_format)
        .and_then(PlatformLine::parse)
        .ok_or("unsupported export format for mobile functionalities")?;
    let names = mobile_functionalities_in(Some(line));
    if let Some(name) = wanted.iter().find(|name| !names.contains(&name.as_str())) {
        return Err(format!(
            "unsupported mobile functionality {name} in this export format"
        ));
    }
    let section = sole_element(properties, PROPERTY)?;
    let mut flags = Flags::new();
    if let Some(node) = section {
        visit_flags(node, |flag, use_node| {
            let name = flag.functionality;
            if !names.contains(&name.as_str()) {
                return Err(format!("unknown mobile functionality {name}"));
            }
            if flags.insert(name.clone(), (flag.r#use, use_node)).is_some() {
                return Err(format!("duplicate mobile functionality {name}"));
            }
            Ok(())
        })?;
    }
    let mut edits = Vec::new();
    let mut insertions = Vec::new();
    for name in names {
        let target = wanted.iter().any(|value| value == name);
        match flags.get(name) {
            Some((current, node)) if *current != target => {
                let replacement = if target { "true" } else { "false" };
                let changed = crate::edit::boolean_text_edits(source, *node, replacement)
                    .ok_or("cannot locate the mobile functionality's boolean text")?;
                edits.extend(
                    changed
                        .into_iter()
                        .map(|(range, value)| (range, value.to_string())),
                );
            }
            None if target != mobile_functionality_default(name) => insertions.push((name, target)),
            _ => {}
        }
    }
    if !insertions.is_empty() {
        edits.push(insertion_edit(source, properties, section, &insertions)?);
    }
    edits.sort_unstable_by_key(|(range, _)| std::cmp::Reverse(range.start));
    let mut updated = source.to_string();
    for (range, replacement) in edits {
        updated.replace_range(range, &replacement);
    }
    Ok(updated)
}

fn sole_element<'a, 'input>(
    parent: Node<'a, 'input>,
    name: &str,
) -> Result<Option<Node<'a, 'input>>, String> {
    let mut found = parent
        .children()
        .filter(|node| element_has_name(*node, name, Some(CF_MD_NS)));
    let first = found.next();
    if found.next().is_some() {
        return Err(format!("duplicate Configuration element {name}"));
    }
    Ok(first)
}

fn insertion_edit(
    source: &str,
    properties: Node<'_, '_>,
    section: Option<Node<'_, '_>>,
    flags: &[(&str, bool)],
) -> Result<(std::ops::Range<usize>, String), String> {
    let rows = flags.iter().map(|(name, value)| {
        format!(r#"<app:functionality xmlns:app="{CF_CAI_NS}"><app:functionality>{name}</app:functionality><app:use>{value}</app:use></app:functionality>"#)
    }).collect::<String>();

    if let Some(section) = section {
        let range = section.range();
        let xml = &source[range.clone()];
        if let Some(first_message) = section
            .children()
            .find(|node| element_has_name(*node, "permissionMessage", Some(CF_CAI_NS)))
        {
            let at = first_message.range().start;
            return Ok((at..at, rows));
        }
        if let Some(end) = xml.rfind("</") {
            let at = range.start + end;
            return Ok((at..at, rows));
        }
        let name = qualified_name(source, section);
        return Ok((range.end - 2..range.end, format!(">{rows}</{name}>")));
    }

    let qualified_properties = qualified_name(source, properties);
    let prefix = qualified_properties
        .split_once(':')
        .map_or(String::new(), |(prefix, _)| format!("{prefix}:"));
    let next_property = properties
        .children()
        .find(|node| element_has_name(*node, "DefaultLanguage", Some(CF_MD_NS)));
    let at = sole_element(properties, "RequiredMobileApplicationPermissions")?
        .map(|node| node.range().end)
        .or_else(|| next_property.map(|node| node.range().start))
        .or_else(|| {
            let range = properties.range();
            source[range.clone()]
                .rfind("</")
                .map(|end| range.start + end)
        })
        .ok_or("the configuration Properties element is empty")?;
    Ok((
        at..at,
        format!("<{prefix}{PROPERTY}>{rows}</{prefix}{PROPERTY}>"),
    ))
}

fn qualified_name<'s>(source: &'s str, node: Node<'_, '_>) -> &'s str {
    source[node.range().start + 1..]
        .split(|ch: char| ch.is_whitespace() || ch == '>' || ch == '/')
        .next()
        .expect("parsed element")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const MESSAGES: &str = r#"<mobile:permissionMessage><mobile:permission>Camera</mobile:permission><mobile:description><v8:item><v8:lang>ru</v8:lang><v8:content>Камера</v8:content></v8:item><v8:item><v8:lang>en</v8:lang><v8:content>Camera</v8:content></v8:item></mobile:description></mobile:permissionMessage>
<!-- Не менять порядок и пробелы описаний. -->
<mobile:permissionMessage><mobile:permission>Location</mobile:permission><mobile:description><v8:item><v8:lang>ru</v8:lang><v8:content>Где я?</v8:content></v8:item><v8:item><v8:lang>en</v8:lang><v8:content>Position &amp; map</v8:content></v8:item></mobile:description></mobile:permissionMessage>"#;
    const LEGACY: &str = r#"<md:RequiredMobileApplicationPermissions><mobile:permission/></md:RequiredMobileApplicationPermissions>"#;
    const CAMERA: &str = "<mobile:functionality><mobile:functionality>Camera</mobile:functionality><mobile:use>tr<!--keep-->ue</mobile:use></mobile:functionality>";

    fn descriptor(mobile: &str, version: &str) -> String {
        format!(
            r#"<md:MetaDataObject version="{version}" xmlns:md="{CF_MD_NS}" xmlns:mobile="{CF_CAI_NS}" xmlns:v8="http://v8.1c.ru/8.1/data/core"><md:Configuration><md:Properties><md:Name>Probe</md:Name>{LEGACY}{mobile}<md:DefaultLanguage/></md:Properties></md:Configuration></md:MetaDataObject>"#
        )
    }

    fn read_rows(source: &str) -> Result<Value, String> {
        let doc = Document::parse(source).unwrap();
        let root = doc.root_element();
        let properties = sole_element(
            sole_element(root, "Configuration").unwrap().unwrap(),
            "Properties",
        )
        .unwrap()
        .unwrap();
        let props = super::super::read_cf_purpose_properties(properties)?;
        Ok(serde_json::to_value(props.used_mobile_application_functionalities).unwrap())
    }

    fn rows(flags: &[(&str, bool)]) -> Value {
        Value::Array(
            flags
                .iter()
                .map(|(name, value)| json!({"functionality":name,"use":value}))
                .collect(),
        )
    }

    #[test]
    fn complete_flag_value_can_disable_platform_defaults_without_removing_messages() {
        let source = descriptor(
            &format!(
                r#"<md:{PROPERTY} xmlns:app="urn:foreign">{CAMERA}{MESSAGES}</md:{PROPERTY}>"#
            ),
            "2.20",
        );
        assert_eq!(read_rows(&source).unwrap(), rows(&[("Camera", true)]));
        let changed = set_enabled(&source, &["Location".into()]).unwrap();
        assert_eq!(
            read_rows(&changed).unwrap(),
            rows(&[
                ("Camera", false),
                ("Biometrics", false),
                ("Location", true),
                ("OSBackup", false)
            ])
        );
        assert_eq!(
            set_enabled(&changed, &["Location".into()]).unwrap(),
            changed
        );
        let cleared = set_enabled(&changed, &[]).unwrap();
        assert_eq!(
            read_rows(&cleared).unwrap(),
            rows(&[
                ("Camera", false),
                ("Biometrics", false),
                ("Location", false),
                ("OSBackup", false)
            ])
        );
        for output in [&changed, &cleared] {
            assert_eq!(output.matches(MESSAGES).count(), 1);
            assert_eq!(output.matches(LEGACY).count(), 1);
            assert_eq!(output.matches("<!--keep-->").count(), 1);
            assert!(output.contains(r#"xmlns:app="urn:foreign""#));
        }
        assert_eq!(set_enabled(&cleared, &[]).unwrap(), cleared);
    }

    #[test]
    fn a_boolean_split_across_text_and_cdata_keeps_a_readable_idempotent_flag() {
        let leaf = "&#32;tr<![CDATA[u]]><?keep flag?><![CDATA[e]]><!--end-->&#9;";
        let contents = CAMERA.replace("tr<!--keep-->ue", leaf);
        let source = descriptor(
            &format!("<md:{PROPERTY}>{contents}{MESSAGES}</md:{PROPERTY}>"),
            "2.20",
        );
        assert_eq!(read_rows(&source).unwrap(), rows(&[("Camera", true)]));
        let enabled_defaults = ["Biometrics".into(), "OSBackup".into()];
        let changed = set_enabled(&source, &enabled_defaults).unwrap();
        assert_eq!(
            changed,
            source.replace(
                leaf,
                "&#32;false<![CDATA[]]><?keep flag?><![CDATA[]]><!--end-->&#9;"
            )
        );
        assert_eq!(read_rows(&changed).unwrap(), rows(&[("Camera", false)]));
        assert_eq!(set_enabled(&changed, &enabled_defaults).unwrap(), changed);
    }

    #[test]
    fn absent_and_empty_flags_follow_native_defaults() {
        for (content, observed) in [
            (String::new(), Value::Null),
            (format!(r#"<md:{PROPERTY} mode="preserve"/>"#), json!([])),
        ] {
            let source = descriptor(&content, "2.20");
            let defaults = vec!["Biometrics".into(), "OSBackup".into()];
            assert_eq!(read_rows(&source).unwrap(), observed);
            assert_eq!(set_enabled(&source, &defaults).unwrap(), source);
            let cleared = set_enabled(&source, &[]).unwrap();
            assert_eq!(
                read_rows(&cleared).unwrap(),
                rows(&[("Biometrics", false), ("OSBackup", false)])
            );
            assert!(cleared.contains(LEGACY));
            if !content.is_empty() {
                assert!(cleared.contains(r#"mode="preserve""#));
            }
        }
    }

    #[test]
    fn accepted_flags_follow_the_export_line() {
        let wanted = ["TextToSpeech".into()];
        assert!(set_enabled(&descriptor("", "2.17"), &wanted).is_err());
        assert_eq!(
            read_rows(&set_enabled(&descriptor("", "2.18"), &wanted).unwrap()).unwrap(),
            rows(&[
                ("Biometrics", false),
                ("OSBackup", false),
                ("TextToSpeech", true)
            ])
        );
        assert!(set_enabled(&descriptor("", "2.20"), &["UnknownCapability".into()]).is_err());
    }

    #[test]
    fn a_noop_cannot_hide_invalid_permission_messages_or_foreign_flag_members() {
        let xml = descriptor(
            &format!("<md:{PROPERTY}>{CAMERA}{MESSAGES}</md:{PROPERTY}>"),
            "2.20",
        );
        let noop = ["Biometrics".into(), "Camera".into(), "OSBackup".into()];
        assert_eq!(set_enabled(&xml, &noop).unwrap(), xml);
        for (before, after) in [
            ("<mobile:use>", r#"<mobile:use xmlns:mobile="urn:foreign">"#),
            (
                "<mobile:permissionMessage>",
                r#"<mobile:permissionMessage xmlns:mobile="urn:foreign">"#,
            ),
            ("<mobile:permission>Camera", "<mobile:permission>Unknown"),
            ("<v8:lang>en</v8:lang>", "<v8:lang>en us</v8:lang>"),
            (
                "<mobile:functionality>",
                "<mobile:functionality>unexpected text",
            ),
        ] {
            let malformed = xml.replacen(before, after, 1);
            let reason = read_rows(&malformed).unwrap_err();
            assert_eq!(
                set_enabled(&malformed, &noop).unwrap_err(),
                reason,
                "{before}"
            );
        }
    }

    #[test]
    fn reading_existing_unknown_and_repeated_codes_preserves_rows_while_editing_refuses() {
        let duplicate = format!("{CAMERA}{CAMERA}");
        let unknown = CAMERA.replace("Camera", "UnrecognizedFlag");
        for (body, expected, reason) in [
            (
                duplicate,
                rows(&[("Camera", true), ("Camera", true)]),
                "duplicate mobile functionality Camera",
            ),
            (
                unknown,
                rows(&[("UnrecognizedFlag", true)]),
                "unknown mobile functionality UnrecognizedFlag",
            ),
        ] {
            let source = descriptor(&format!("<md:{PROPERTY}>{body}</md:{PROPERTY}>"), "2.20");
            assert_eq!(read_rows(&source).unwrap(), expected);
            assert_eq!(set_enabled(&source, &[]).unwrap_err(), reason);
        }
    }
}
