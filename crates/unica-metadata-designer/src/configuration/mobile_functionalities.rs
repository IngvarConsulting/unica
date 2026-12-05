use super::{boolean, children, raw_scalar, scalar, CF_CAI_NS, CF_MD_NS, CF_V8_NS};
use roxmltree::{Document, Node};
use std::collections::{BTreeMap, BTreeSet};
use unica_metadata::configuration::{
    mobile_functionalities_in, mobile_functionality_default, CfMobileFunctionality,
    CfPurposeProperties, MobilePermissionMessage, MOBILE_PERMISSION_CODES,
};
use unica_metadata::LocalizedItem;
use unica_source_contract::format_identity::PlatformLine;
use unica_source_designer::format_profile::platform_line_for_export_format;
use unica_xml_format::names::element_has_name;

const PROPERTY: &str = "UsedMobileApplicationFunctionalities";

#[derive(Default)]
struct MobileSection<'a, 'input> {
    flags: Vec<(CfMobileFunctionality, Node<'a, 'input>)>,
    messages: Vec<PermissionDescription<'a, 'input>>,
}

struct PermissionDescription<'a, 'input> {
    permission: String,
    node: Node<'a, 'input>,
    nstr: Option<String>,
}

impl MobileSection<'_, '_> {
    fn descriptions(&self) -> Result<Vec<MobilePermissionMessage>, String> {
        let mut seen = BTreeSet::new();
        let mut messages = Vec::new();
        for row in &self.messages {
            if !seen.insert(&row.permission) {
                return Err(format!(
                    "duplicate mobile permission message {}",
                    row.permission
                ));
            }
            let description = row.nstr.as_ref().ok_or_else(|| {
                format!(
                    "mobile permission message {} cannot be represented as NStr",
                    row.permission
                )
            })?;
            if !description.is_empty() {
                messages.push(MobilePermissionMessage {
                    permission: row.permission.clone(),
                    description: description.clone(),
                });
            }
        }
        Ok(messages)
    }
}

pub(super) fn read(section: Node<'_, '_>, purpose: &mut CfPurposeProperties) -> Result<(), String> {
    let section = parse(section)?;
    match section.descriptions() {
        Ok(messages) => purpose.mobile_application_permission_messages = Some(messages),
        Err(error) => purpose.mobile_list_limits.push(format!(
            "source_unreadable: mobileApplicationPermissionMessages: {error}"
        )),
    }
    purpose.used_mobile_application_functionalities =
        Some(section.flags.into_iter().map(|(flag, _)| flag).collect());
    Ok(())
}

fn parse<'a, 'input>(section: Node<'a, 'input>) -> Result<MobileSection<'a, 'input>, String> {
    let mut result = MobileSection::default();
    for item in children(section, &["functionality", "permissionMessage"], CF_CAI_NS)? {
        if item.tag_name().name() == "permissionMessage" {
            result.messages.push(permission_message(item)?);
            continue;
        }
        if !result.messages.is_empty() {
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
        result.flags.push((
            CfMobileFunctionality {
                functionality,
                r#use: enabled,
            },
            use_node,
        ));
    }
    Ok(result)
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

fn permission_message<'a, 'input>(
    item: Node<'a, 'input>,
) -> Result<PermissionDescription<'a, 'input>, String> {
    let [permission, description] = pair(item, ["permission", "description"], CF_CAI_NS)?;
    let permission = raw_scalar(permission)?;
    if !MOBILE_PERMISSION_CODES.contains(&permission.as_str()) {
        return Err("mobile permission message has an invalid permission".into());
    }
    let mut translations = Vec::new();
    let mut plain = description.attributes().len() == 0;
    for translation in children(description, &["item"], CF_V8_NS)? {
        let [lang, content] = pair(translation, ["lang", "content"], CF_V8_NS)?;
        plain &= [translation, lang, content]
            .iter()
            .all(|node| node.attributes().len() == 0);
        let raw_language = raw_scalar(lang)?;
        let language = raw_language.trim_matches([' ', '\t', '\r', '\n']);
        if !unica_xml_format::names::xml_nmtoken_is_valid(language) {
            return Err("mobile permission message has an invalid language".into());
        }
        translations.push(LocalizedItem::new(language, raw_scalar(content)?));
    }
    Ok(PermissionDescription {
        permission,
        node: description,
        nstr: if plain {
            unica_metadata::format_nstr(&translations)
        } else {
            None
        },
    })
}

pub(crate) fn set_enabled(source: &str, wanted: &[String]) -> Result<String, String> {
    let document = Document::parse(source).map_err(|error| error.to_string())?;
    let root = document.root_element();
    let properties = configuration_properties(root)?;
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
    let mut flags = BTreeMap::new();
    if let Some(node) = section {
        for (flag, use_node) in parse(node)?.flags {
            let name = flag.functionality;
            if !names.contains(&name.as_str()) {
                return Err(format!("unknown mobile functionality {name}"));
            }
            if flags.insert(name.clone(), (flag.r#use, use_node)).is_some() {
                return Err(format!("duplicate mobile functionality {name}"));
            }
        }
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
        let rows = insertions.iter().map(|(name, value)| {
            format!(r#"<app:functionality xmlns:app="{CF_CAI_NS}"><app:functionality>{name}</app:functionality><app:use>{value}</app:use></app:functionality>"#)
        }).collect::<String>();
        let before = section.and_then(|node| {
            node.children()
                .find(|child| element_has_name(*child, "permissionMessage", Some(CF_CAI_NS)))
        });
        edits.push(insertion_edit(source, properties, section, before, rows)?);
    }
    Ok(apply_edits(source, edits))
}

pub(crate) fn set_messages(
    source: &str,
    wanted: &[MobilePermissionMessage<Vec<LocalizedItem>>],
) -> Result<String, String> {
    let document = Document::parse(source).map_err(|error| error.to_string())?;
    let properties = configuration_properties(document.root_element())?;
    let section = sole_element(properties, PROPERTY)?;
    let parsed = section.map(parse).transpose()?.unwrap_or_default();
    parsed.descriptions()?;
    let mut edits = Vec::new();
    let mut new_rows = String::new();
    for message in wanted {
        if let Some(existing) = parsed
            .messages
            .iter()
            .find(|row| row.permission == message.permission)
        {
            let translations = message
                .description
                .iter()
                .map(|item| (item.language.clone(), item.content.clone()))
                .collect::<Vec<_>>();
            let replacement = unica_xml_format::localized::replace_language_values(
                source,
                existing.node,
                "\t\t\t\t",
                &translations,
            );
            let range = existing.node.range();
            if source[range.clone()] != replacement {
                edits.push((range, replacement));
            }
        } else if !message.description.is_empty() {
            let permission = &message.permission;
            new_rows.push_str(&format!(r#"<app:permissionMessage xmlns:app="{CF_CAI_NS}" xmlns:v8="{CF_V8_NS}"><app:permission>{permission}</app:permission><app:description>"#));
            for item in &message.description {
                let lang = &item.language;
                let content =
                    unica_xml_format::text::escape_xml(&item.content).replace('\r', "&#13;");
                new_rows.push_str(&format!("<v8:item><v8:lang>{lang}</v8:lang><v8:content>{content}</v8:content></v8:item>"));
            }
            new_rows.push_str("</app:description></app:permissionMessage>");
        }
    }
    if !new_rows.is_empty() {
        edits.push(insertion_edit(source, properties, section, None, new_rows)?);
    }
    Ok(apply_edits(source, edits))
}

fn apply_edits(source: &str, mut edits: Vec<(std::ops::Range<usize>, String)>) -> String {
    edits.sort_unstable_by_key(|(range, _)| std::cmp::Reverse(range.start));
    let mut updated = source.to_string();
    for (range, replacement) in edits {
        updated.replace_range(range, &replacement);
    }
    updated
}

fn configuration_properties<'a, 'input>(
    root: Node<'a, 'input>,
) -> Result<Node<'a, 'input>, String> {
    let configuration = sole_element(root, "Configuration")?
        .ok_or("the configuration root has no Configuration element")?;
    sole_element(configuration, "Properties")?
        .ok_or_else(|| "the configuration root has no Properties element".to_owned())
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
    before: Option<Node<'_, '_>>,
    rows: String,
) -> Result<(std::ops::Range<usize>, String), String> {
    if let Some(next) = before {
        let at = next.range().start;
        return Ok((at..at, rows));
    }
    if let Some(section) = section {
        let range = section.range();
        let xml = &source[range.clone()];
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
    let next_property = properties.children().find(|node| {
        node.tag_name().namespace() == Some(CF_MD_NS)
            && matches!(
                node.tag_name().name(),
                "StandaloneConfigurationRestrictionRoles"
                    | "MobileApplicationURLs"
                    | "AllowedIncomingShareRequestTypes"
                    | "MainClientApplicationWindowMode"
                    | "DefaultLanguage"
            )
    });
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

    fn message(permission: &str, nstr: &str) -> MobilePermissionMessage<Vec<LocalizedItem>> {
        MobilePermissionMessage {
            permission: permission.to_owned(),
            description: unica_metadata::parse_nstr(nstr).unwrap(),
        }
    }

    fn read_messages(source: &str) -> Result<Vec<MobilePermissionMessage>, String> {
        let doc = Document::parse(source).unwrap();
        let props = configuration_properties(doc.root_element())?;
        parse(sole_element(props, PROPERTY)?.unwrap())?.descriptions()
    }

    /// rule: INV.SOURCE.LOCALIZED-STRING-NSTR
    #[test]
    fn mobile_permission_messages_change_one_language_and_keep_other_permissions_verbatim() {
        let original = descriptor(
            &format!("<md:{PROPERTY}>{CAMERA}{MESSAGES}</md:{PROPERTY}>"),
            "2.20",
        );
        let changed = set_messages(
            &original,
            &[message("Camera", "ru = 'Камера'; en = 'It''s <ok>'")],
        )
        .unwrap();
        assert_eq!(
            changed,
            original.replace(">Camera</v8:content>", ">It's &lt;ok&gt;</v8:content>")
        );
        let russian = message("Camera", "ru = 'Камера'");
        let only_ru = set_messages(&changed, std::slice::from_ref(&russian)).unwrap();
        assert_eq!(
            only_ru,
            original.replacen(
                "<v8:item><v8:lang>en</v8:lang><v8:content>Camera</v8:content></v8:item>",
                "",
                1
            )
        );
        assert_eq!(set_messages(&only_ru, &[russian]).unwrap(), only_ru);
        assert_eq!(
            read_messages(&only_ru).unwrap()[0].description,
            "ru = 'Камера'"
        );
        assert_eq!(read_rows(&only_ru).unwrap(), rows(&[("Camera", true)]));
    }

    /// rule: INV.SOURCE.LOCALIZED-STRING-NSTR
    #[test]
    fn mobile_permission_messages_append_after_flags_and_distinguish_empty_content_and_clear() {
        for existing in [
            "".to_owned(),
            format!("<md:{PROPERTY}/>"),
            format!("<md:{PROPERTY} xmlns:app=\"urn:foreign\">{CAMERA}</md:{PROPERTY}>"),
        ] {
            let original = descriptor(&existing, "2.22");
            let cleared = message("Camera", "");
            assert_eq!(
                set_messages(&original, std::slice::from_ref(&cleared)).unwrap(),
                original
            );
            let empty_english = message("Camera", "en = ''");
            let added = set_messages(&original, std::slice::from_ref(&empty_english)).unwrap();
            assert_eq!(
                read_messages(&added).unwrap(),
                vec![MobilePermissionMessage {
                    permission: "Camera".into(),
                    description: "en = ''".into()
                }]
            );
            assert_eq!(set_messages(&added, &[empty_english]).unwrap(), added);
            assert!(added.contains(LEGACY));
            let empty = set_messages(&added, std::slice::from_ref(&cleared)).unwrap();
            assert!(read_messages(&empty).unwrap().is_empty());
            assert_eq!(set_messages(&empty, &[cleared]).unwrap(), empty);
            if existing.contains(CAMERA) {
                assert!(added.contains(CAMERA));
            }
        }
    }

    /// rule: INV.SOURCE.METADATA-OBJECT-FACTS
    #[test]
    fn ambiguous_mobile_permission_messages_keep_existing_flags_readable_and_refuse_edits() {
        let original = descriptor(
            &format!("<md:{PROPERTY}>{CAMERA}{MESSAGES}</md:{PROPERTY}>"),
            "2.20",
        );
        for ambiguous in [
            original.replacen(
                ">Location</mobile:permission>",
                ">Camera</mobile:permission>",
                1,
            ),
            original.replacen(">en</v8:lang>", ">RU</v8:lang>", 1),
            original.replacen(">en</v8:lang>", ">en.extra</v8:lang>", 1),
        ] {
            assert_eq!(read_rows(&ambiguous).unwrap(), rows(&[("Camera", true)]));
            let reason = read_messages(&ambiguous).unwrap_err();
            assert_eq!(
                set_messages(&ambiguous, &[message("Camera", "ru = 'Фото'")]).unwrap_err(),
                reason
            );
        }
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
