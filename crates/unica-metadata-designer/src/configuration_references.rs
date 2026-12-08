// module: public

use roxmltree::Node;
use unica_address::address::{NodeKind, QualifiedAddress};
use unica_metadata::descriptor_operations::DescriptorProperty;
use unica_source_designer::layout::ORDINARY_INTERFACE_XML_TAG;
use unica_source_designer::owner::MD_CLASSES_NS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigurationReferenceError {
    Malformed,
    UnsupportedKind,
}

pub fn xml_kind(kind: NodeKind) -> &'static str {
    if kind == NodeKind::OrdinaryInterface {
        ORDINARY_INTERFACE_XML_TAG
    } else {
        kind.as_str()
    }
}

fn property_node<'a, 'input>(
    properties: Node<'a, 'input>,
    property: DescriptorProperty,
) -> Result<Option<Node<'a, 'input>>, ConfigurationReferenceError> {
    let mut matches = properties
        .children()
        .filter(|node| node.is_element() && node.tag_name().name() == property.names()[0]);
    let first = matches.next();
    if matches.next().is_some()
        || first.is_some_and(|node| node.tag_name().namespace() != Some(MD_CLASSES_NS))
    {
        return Err(ConfigurationReferenceError::Malformed);
    }
    Ok(first)
}

fn decode_node(
    node: Node<'_, '_>,
    property: DescriptorProperty,
) -> Result<Option<String>, ConfigurationReferenceError> {
    if node.children().any(|child| child.is_element()) || node.attributes().len() != 0 {
        return Err(ConfigurationReferenceError::Malformed);
    }
    let text = unica_xml_format::read::direct_text(node);
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let (tag, name) = text
        .split_once('.')
        .ok_or(ConfigurationReferenceError::Malformed)?;
    if !unica_xml_format::names::xml_ncname_is_valid(tag) {
        return Err(ConfigurationReferenceError::Malformed);
    }
    let kind = property.reference_kinds()[0];
    let logical = format!("{}.{name}", kind.as_str());
    let address = QualifiedAddress::parse(&format!("source:{logical}"))
        .map_err(|_| ConfigurationReferenceError::Malformed)?;
    if !matches!(address.segments(), [segment] if segment.name() == Some(name)) {
        return Err(ConfigurationReferenceError::Malformed);
    }
    if tag != xml_kind(kind) {
        return Err(ConfigurationReferenceError::UnsupportedKind);
    }
    Ok(Some(logical))
}

pub fn read(
    properties: Node<'_, '_>,
    property: DescriptorProperty,
) -> Result<Option<String>, ConfigurationReferenceError> {
    match property_node(properties, property)? {
        Some(node) => decode_node(node, property),
        None => Ok(None),
    }
}

// These properties precede the storage slots in native Designer XML 2.17–2.22.
const BEFORE_SETTINGS_STORAGE_SLOTS: &[&str] = &[
    "Name",
    "Synonym",
    "Comment",
    "NamePrefix",
    "ConfigurationExtensionCompatibilityMode",
    "DefaultRunMode",
    "UsePurposes",
    "ScriptVariant",
    "DefaultRoles",
    "Vendor",
    "Version",
    "UpdateCatalogAddress",
    "IncludeHelpInContents",
    "UseManagedFormInOrdinaryApplication",
    "UseOrdinaryFormInManagedApplication",
    "AdditionalFullTextSearchDictionaries",
];

const SETTINGS_STORAGE_SLOTS: &[&str] = &[
    "CommonSettingsStorage",
    "ReportsUserSettingsStorage",
    "ReportsVariantsStorage",
    "FormDataSettingsStorage",
    "DynamicListsUserSettingsStorage",
    "URLExternalDataStorage",
];

fn storage_slot_successor<'a, 'input>(
    properties: Node<'a, 'input>,
    slot: usize,
) -> Option<Node<'a, 'input>> {
    let is_platform_property = |node: &Node<'_, '_>| {
        node.is_element() && node.tag_name().namespace() == Some(MD_CLASSES_NS)
    };
    let previous = properties
        .last_child()?
        .prev_siblings()
        .filter(is_platform_property)
        .find(|node| {
            let name = node.tag_name().name();
            BEFORE_SETTINGS_STORAGE_SLOTS.contains(&name)
                || SETTINGS_STORAGE_SLOTS[..slot].contains(&name)
        })?;
    previous.next_siblings().skip(1).find(is_platform_property)
}

/// Root properties that have a dedicated reference check for removal.
pub(crate) fn removal_slots(kind: NodeKind) -> &'static [&'static str] {
    match kind {
        NodeKind::Role => &["DefaultRoles"],
        NodeKind::CommonForm => unica_metadata::configuration::ROOT_FORM_SLOTS,
        NodeKind::SettingsStorage => SETTINGS_STORAGE_SLOTS,
        NodeKind::Language => &["DefaultLanguage"],
        _ => &[],
    }
}

pub(crate) fn blocking_removal_slots(
    properties: Node<'_, '_>,
    kind: NodeKind,
    qualified: &str,
    uuid: &str,
) -> Result<Vec<&'static str>, String> {
    let mut blocking = Vec::new();
    let folded = qualified.to_lowercase();
    let matches = |text: &str| text.to_lowercase() == folded || text.eq_ignore_ascii_case(uuid);
    for &name in removal_slots(kind) {
        let mut nodes = properties
            .children()
            .filter(|node| node.is_element() && node.tag_name().name() == name);
        let Some(node) = nodes.next() else {
            if kind == NodeKind::Language {
                return Err("Configuration.DefaultLanguage is missing".to_string());
            }
            continue;
        };
        if nodes.next().is_some() || node.tag_name().namespace() != Some(MD_CLASSES_NS) {
            return Err(format!(
                "Configuration.{name} is not a single platform property"
            ));
        }
        if kind == NodeKind::Role {
            let roles =
                crate::configuration_reference_lists::read_named(properties, name, &[kind])?;
            if roles.iter().flatten().any(|role| matches(role)) {
                blocking.push(name);
            }
            continue;
        }
        if node.children().any(|child| child.is_element()) {
            return Err(format!("Configuration.{name} is not a scalar reference"));
        }
        let value = unica_xml_format::read::direct_text(node);
        let value = value.trim();
        if matches(value) {
            blocking.push(name);
        } else if kind == NodeKind::Language {
            let configuration = properties
                .parent_element()
                .ok_or("Configuration.Properties has no owner")?;
            let (_, target) = qualified
                .split_once('.')
                .ok_or("expected a named Language")?;
            crate::language_code::additional_language_registration(configuration, target)?;
        }
    }
    Ok(blocking)
}

pub(crate) fn replace(
    source: &str,
    property: DescriptorProperty,
    target: Option<&QualifiedAddress>,
) -> Result<String, String> {
    let document = roxmltree::Document::parse(source).map_err(|error| error.to_string())?;
    let properties = crate::configuration_reference_lists::properties(&document)?;
    let tag = property.names()[0];
    let invalid = |error| format!("{tag} has an invalid metadata reference: {error:?}");
    let existing = property_node(properties, property).map_err(invalid)?;
    let target_value = target.map(QualifiedAddress::logical_path);
    if read(properties, property).map_err(invalid)? == target_value {
        return Ok(source.to_string());
    }
    let reference = target.map(|target| {
        let owner = &target.segments()[0];
        let kind = xml_kind(owner.kind());
        let name = owner.name().expect("named target");
        format!("{kind}.{name}")
    });
    replace_scalar(source, properties, property, existing, reference.as_deref())
}

pub(crate) fn set_script_variant(source: &str, value: &str) -> Result<String, String> {
    let document = roxmltree::Document::parse(source).map_err(|error| error.to_string())?;
    let properties = crate::configuration_reference_lists::properties(&document)?;
    let property = DescriptorProperty::ScriptVariant;
    let invalid = || "Configuration.ScriptVariant is not a single platform scalar".to_string();
    let existing = property_node(properties, property).map_err(|_| invalid())?;
    if let Some(node) = existing {
        if node.children().any(|child| child.is_element()) || node.attributes().len() != 0 {
            return Err(invalid());
        }
        if unica_xml_format::read::direct_text(node).trim() == value {
            return Ok(source.to_string());
        }
    }
    replace_scalar(source, properties, property, existing, Some(value))
}

fn replace_scalar(
    source: &str,
    properties: Node<'_, '_>,
    property: DescriptorProperty,
    existing: Option<Node<'_, '_>>,
    value: Option<&str>,
) -> Result<String, String> {
    let tag = property.names()[0];
    let (range, place) = match existing {
        Some(node) => (node.range(), node),
        None => {
            let storage_slot = SETTINGS_STORAGE_SLOTS.iter().position(|&slot| slot == tag);
            let successor = if let Some(slot) = storage_slot {
                storage_slot_successor(properties, slot)
            } else {
                let anchors: &[&str] = match property {
                    DescriptorProperty::DefaultReportAppearanceTemplate => {
                        &["DefaultDynamicListSettingsForm", "DefaultSearchForm"]
                    }
                    DescriptorProperty::DefaultInterface => &[
                        "Caption",
                        "ShortCaption",
                        "DefaultStyle",
                        "DefaultLanguage",
                        "BriefInformation",
                    ],
                    DescriptorProperty::DefaultStyle => &["DefaultLanguage", "BriefInformation"],
                    DescriptorProperty::DefaultLanguage => &[
                        "BriefInformation",
                        "DetailedInformation",
                        "DataLockControlMode",
                    ],
                    DescriptorProperty::ScriptVariant => {
                        &["DefaultRoles", "Vendor", "Version", "DefaultLanguage"]
                    }
                    _ => return Err(format!("no platform position for {tag}")),
                };
                anchors.iter().find_map(|anchor| {
                    unica_xml_format::read::child_element_in_namespace(
                        properties,
                        anchor,
                        MD_CLASSES_NS,
                    )
                })
            };
            let place =
                successor.ok_or_else(|| format!("no following platform property for {tag}"))?;
            (place.range().start..place.range().start, place)
        }
    };
    let spelling = source[place.range().start + 1..place.range().end]
        .split(|ch: char| ch.is_whitespace() || matches!(ch, '>' | '/'))
        .next()
        .expect("parsed XML element");
    let prefix = spelling.split_once(':').map(|(prefix, _)| prefix);
    let mut element = prefix.map_or_else(|| tag.to_string(), |prefix| format!("{prefix}:{tag}"));
    let closing = element.clone();
    if properties.lookup_namespace_uri(prefix) != Some(MD_CLASSES_NS) {
        match prefix {
            Some(prefix) => element.push_str(&format!(" xmlns:{prefix}=\"{MD_CLASSES_NS}\"")),
            None => element.push_str(&format!(" xmlns=\"{MD_CLASSES_NS}\"")),
        }
    }
    let mut replacement = if let Some(value) = value {
        let value = unica_xml_format::text::escape_xml_text(value);
        format!("<{element}>{value}</{closing}>")
    } else {
        format!("<{element}/>")
    };
    if existing.is_none() {
        let indent = &source[source[..range.start].rfind('\n').map_or(0, |i| i + 1)..range.start];
        if indent.chars().all(|ch| matches!(ch, '\t' | ' ')) {
            replacement.push_str(if source.contains("\r\n") {
                "\r\n"
            } else {
                "\n"
            });
            replacement.push_str(indent);
        }
    }
    let mut updated = source.to_string();
    updated.replace_range(range, &replacement);
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_variant_rewrites_only_its_platform_element() {
        let xml = format!(
            r#"<m:MetaDataObject xmlns:m="{MD_CLASSES_NS}" xmlns:f="urn:foreign"><m:Configuration><m:Properties><m:ScriptVariant>Russian</m:ScriptVariant>
		<m:Vendor>Поставщик</m:Vendor></m:Properties></m:Configuration></m:MetaDataObject>"#
        );
        assert_eq!(set_script_variant(&xml, "Russian").unwrap(), xml);
        assert_eq!(
            set_script_variant(&xml, "English").unwrap(),
            xml.replace(">Russian<", ">English<")
        );
        for invalid in [
            xml.replace("m:ScriptVariant", "f:ScriptVariant"),
            xml.replace("</m:ScriptVariant>", "</m:ScriptVariant><m:ScriptVariant/>"),
        ] {
            assert!(set_script_variant(&invalid, "English").is_err());
        }
    }

    #[test]
    fn removal_finds_all_form_slots_by_name_or_uuid_but_ignores_unrelated_text() {
        let id = "ab000000-0000-4000-8000-000000000001";
        let xml = format!(
            r#"<Properties xmlns="{MD_CLASSES_NS}">
            <DefaultReportForm>CommonForm.отчёт</DefaultReportForm>
            <AuxiliaryReportForm>{}</AuxiliaryReportForm>
            <DefaultConstantsForm>CommonForm.ОтчётКопия</DefaultConstantsForm>
            <Comment>CommonForm.Отчёт</Comment>
            <ChildObjects><CommonForm>Отчёт</CommonForm></ChildObjects>
        </Properties>"#,
            id.to_ascii_uppercase()
        );
        let document = roxmltree::Document::parse(&xml).unwrap();
        assert_eq!(
            blocking_removal_slots(
                document.root_element(),
                NodeKind::CommonForm,
                "CommonForm.Отчёт",
                id
            )
            .unwrap(),
            ["DefaultReportForm", "AuxiliaryReportForm"],
        );
    }

    #[test]
    fn removing_an_additional_language_requires_another_registered_default() {
        let xml = format!(
            r#"<Configuration xmlns="{MD_CLASSES_NS}">
            <Properties><DefaultLanguage>Language.English</DefaultLanguage></Properties>
            <ChildObjects><Language>Русский</Language></ChildObjects></Configuration>"#
        );
        let document = roxmltree::Document::parse(&xml).unwrap();
        let properties = document.root_element().first_element_child().unwrap();
        assert_eq!(
            blocking_removal_slots(
                properties,
                NodeKind::Language,
                "Language.Русский",
                "cc000000-0000-4000-8000-000000000001"
            )
            .unwrap_err(),
            "DefaultLanguage is not registered"
        );
    }

    #[test]
    fn malformed_or_duplicate_storage_properties_cannot_authorize_removal() {
        for slot in [
            "<ReportsVariantsStorage/><ReportsVariantsStorage/>",
            "<ReportsVariantsStorage><Nested>SettingsStorage.One</Nested></ReportsVariantsStorage>",
            "<ReportsVariantsStorage xmlns='urn:wrong'>SettingsStorage.One</ReportsVariantsStorage>",
        ] {
            let xml = format!("<Properties xmlns='{MD_CLASSES_NS}'>{slot}</Properties>");
            let document = roxmltree::Document::parse(&xml).unwrap();
            assert!(blocking_removal_slots(document.root_element(), NodeKind::SettingsStorage, "SettingsStorage.One", "cc000000-0000-4000-8000-000000000001")
                .unwrap_err().contains("ReportsVariantsStorage"));
        }
    }

    #[test]
    fn ordinary_interface_assignment_and_clear_only_replace_the_platform_property() {
        let source = format!(
            "<m:MetaDataObject xmlns:m=\"{MD_CLASSES_NS}\"><m:Configuration><m:Properties>\r\n\t<m:DefaultInterface/>\r\n\t<m:DefaultLanguage/>\r\n</m:Properties></m:Configuration></m:MetaDataObject>"
        );
        let target = QualifiedAddress::parse("main:OrdinaryInterface.Probe").unwrap();
        let field = DescriptorProperty::DefaultInterface;
        let assigned = replace(&source, field, Some(&target)).unwrap();
        assert_eq!(
            assigned,
            source.replace(
                "<m:DefaultInterface/>",
                "<m:DefaultInterface>Interface.Probe</m:DefaultInterface>"
            )
        );
        assert_eq!(replace(&assigned, field, None).unwrap(), source);
    }

    #[test]
    fn missing_reference_uses_the_next_native_property_when_its_usual_neighbor_is_absent() {
        for (field, address, xml_target, anchor) in [
            (
                DescriptorProperty::DefaultReportAppearanceTemplate,
                "main:CommonTemplate.Probe",
                "CommonTemplate.Probe",
                "DefaultSearchForm",
            ),
            (
                DescriptorProperty::DefaultStyle,
                "main:Style.Probe",
                "Style.Probe",
                "BriefInformation",
            ),
            (
                DescriptorProperty::DefaultInterface,
                "main:OrdinaryInterface.Probe",
                "Interface.Probe",
                "BriefInformation",
            ),
        ] {
            let source = format!(
                "<m:MetaDataObject xmlns:m=\"{MD_CLASSES_NS}\"><m:Configuration><m:Properties>\r\n\t<m:Name>Probe</m:Name>\r\n\t<!-- neighbor -->\r\n\t<m:{anchor}/>\r\n\t<m:DetailedInformation/>\r\n</m:Properties></m:Configuration></m:MetaDataObject>"
            );
            assert_eq!(replace(&source, field, None).unwrap(), source);
            let target = QualifiedAddress::parse(address).unwrap();
            let tag = field.names()[0];
            let expected = source.replace(
                &format!("<m:{anchor}/>"),
                &format!("<m:{tag}>{xml_target}</m:{tag}>\r\n\t<m:{anchor}/>"),
            );
            assert_eq!(replace(&source, field, Some(&target)).unwrap(), expected);
            assert_eq!(replace(&expected, field, Some(&target)).unwrap(), expected);
        }
    }

    #[test]
    fn single_reference_distinguishes_empty_malformed_and_unsupported_values() {
        let field = DescriptorProperty::DefaultInterface;
        for (element, expected) in [
            ("", Ok(None)),
            ("<DefaultInterface/>", Ok(None)),
            (
                "<DefaultInterface>.Probe</DefaultInterface>",
                Err(ConfigurationReferenceError::Malformed),
            ),
            (
                "<DefaultInterface>Bad Tag.Probe</DefaultInterface>",
                Err(ConfigurationReferenceError::Malformed),
            ),
            (
                "<DefaultInterface>Interface.Probe</DefaultInterface>",
                Ok(Some("OrdinaryInterface.Probe".into())),
            ),
            (
                "<DefaultInterface><Broken/></DefaultInterface>",
                Err(ConfigurationReferenceError::Malformed),
            ),
            (
                "<DefaultInterface>Style.Probe</DefaultInterface>",
                Err(ConfigurationReferenceError::UnsupportedKind),
            ),
        ] {
            let source = format!("<Properties xmlns=\"{MD_CLASSES_NS}\">{element}</Properties>");
            let document = roxmltree::Document::parse(&source).unwrap();
            assert_eq!(read(document.root_element(), field), expected);
        }
    }
}
