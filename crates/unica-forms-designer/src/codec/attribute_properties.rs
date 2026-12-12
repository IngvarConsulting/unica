//! Read form data declarations without supplying inferred runtime defaults.
use super::{
    form_child, form_format_type, form_info_optional, form_localized_properties,
    FORM_LOGFORM_NS as FORM, FORM_V8_NS as CORE,
};
use roxmltree::Node;
use std::collections::HashSet;
use unica_forms::facts::{
    FormInfoAdditionalColumns, FormInfoColumn, FormInfoDataProperties, FormInfoValueList,
};
use unica_xml_format::{names::xml_ncname_is_valid, read::direct_text};

const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";
const CFG: &str = "http://v8.1c.ru/8.1/data/enterprise/current-config";

fn damage(limits: &mut Vec<String>, property: &str) {
    let message =
        format!("{property} is unreadable: malformed or unsupported form data declaration");
    if !limits.contains(&message) {
        limits.push(message);
    }
}

fn property<'a, 'input>(
    node: Node<'a, 'input>,
    name: &str,
    limits: &mut Vec<String>,
) -> Option<Node<'a, 'input>> {
    let mut matches = node
        .children()
        .filter(|child| child.is_element() && child.tag_name().name() == name);
    let first = matches.next()?;
    if matches.next().is_some() || !first.has_tag_name((FORM, name)) {
        damage(limits, name);
        return None;
    }
    Some(first)
}

fn xml_trim(value: &str) -> &str {
    value.trim_matches([' ', '\t', '\r', '\n'])
}

fn leaf(node: Node<'_, '_>) -> Option<String> {
    (node.attributes().len() == 0 && !node.children().any(|child| child.is_element()))
        .then(|| xml_trim(&direct_text(node)).to_owned())
        .filter(|text| !text.is_empty())
}

fn scalar(owner: Node<'_, '_>, name: &str, limits: &mut Vec<String>) -> Option<String> {
    let node = property(owner, name, limits)?;
    leaf(node).or_else(|| {
        damage(limits, name);
        None
    })
}

fn references(
    owner: Node<'_, '_>,
    name: &str,
    entry_name: &str,
    valid: impl Fn(&str) -> bool,
    limits: &mut Vec<String>,
) -> Option<Vec<String>> {
    let node = property(owner, name, limits)?;
    if node.attributes().len() != 0 || !direct_text(node).trim().is_empty() {
        damage(limits, name);
        return None;
    }
    let mut entries = Vec::new();
    let mut damaged = false;
    for entry in node.children().filter(Node::is_element) {
        match leaf(entry).filter(|text| entry.has_tag_name((FORM, entry_name)) && valid(text)) {
            Some(text) => entries.push(text),
            None => damaged = true,
        }
    }
    if damaged {
        damage(limits, name);
    }
    (!damaged || !entries.is_empty()).then_some(entries)
}

pub(super) fn read_common(owner: Node<'_, '_>) -> FormInfoDataProperties {
    let mut property_limits = Vec::new();
    let fill_check = scalar(owner, "FillCheck", &mut property_limits).and_then(|text| {
        if text == "ShowError" {
            Some(text)
        } else {
            damage(&mut property_limits, "FillCheck");
            None
        }
    });
    let functional_options = references(
        owner,
        "FunctionalOptions",
        "Item",
        |text| {
            text.strip_prefix("FunctionalOption.")
                .is_some_and(unica_metadata::identifier::is_1c_identifier)
        },
        &mut property_limits,
    );
    FormInfoDataProperties {
        fill_check,
        functional_options,
        property_limits,
    }
}

pub(super) fn read_saved_data(owner: Node<'_, '_>, limits: &mut Vec<String>) -> Option<bool> {
    match scalar(owner, "SavedData", limits)?.as_str() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => {
            damage(limits, "SavedData");
            None
        }
    }
}

pub(super) fn read_fields(
    owner: Node<'_, '_>,
    name: &str,
    limits: &mut Vec<String>,
) -> Option<Vec<String>> {
    // Form field references also admit platform encodings such as 1/0:UUID
    // and the query-field prefix ~. Preserve the XML-decoded field token.
    references(
        owner,
        name,
        "Field",
        |text| !text.contains(char::is_whitespace),
        limits,
    )
}

fn core_qname(node: Node<'_, '_>, value: &str, local: &str) -> bool {
    let value = xml_trim(value);
    let (prefix, name) = value
        .split_once(':')
        .map_or((None, value), |(prefix, name)| (Some(prefix), name));
    name == local && node.lookup_namespace_uri(prefix) == Some(CORE)
}

fn single_type_member<'a, 'input>(
    attribute: Node<'a, 'input>,
    limits: &mut Vec<String>,
) -> Option<(Node<'a, 'input>, String)> {
    let type_node = property(attribute, "Type", limits)?;
    if type_node.attributes().len() != 0 || !xml_trim(&direct_text(type_node)).is_empty() {
        return None;
    }
    let mut members = type_node.children().filter(Node::is_element);
    let member = members.next()?;
    if members.next().is_some() || !member.has_tag_name((CORE, "Type")) {
        return None;
    }
    Some((member, leaf(member)?))
}

pub(super) fn is_value_list(
    attribute: Node<'_, '_>,
    displayed_as_value_list: bool,
    limits: &mut Vec<String>,
) -> bool {
    let declared = attribute
        .children()
        .filter(|node| node.has_tag_name("Type"))
        .flat_map(|node| node.children())
        .filter(|node| node.has_tag_name("Type"))
        .any(|node| core_qname(node, &direct_text(node), "ValueListType"));
    if !declared && !displayed_as_value_list {
        return false;
    }
    if single_type_member(attribute, limits)
        .is_some_and(|(node, value)| core_qname(node, &value, "ValueListType"))
    {
        return true;
    }
    // A compound type may include ValueList as an alternative. A declaration
    // shown as a single ValueList, or carrying its Settings, must be readable.
    if displayed_as_value_list
        || attribute
            .children()
            .any(|node| node.has_tag_name("Settings"))
    {
        damage(limits, "Type");
    }
    false
}

pub(super) fn read_main(attribute: Node<'_, '_>, limits: &mut Vec<String>) -> Option<bool> {
    if !attribute
        .children()
        .any(|node| node.has_tag_name("MainAttribute"))
    {
        return Some(false);
    }
    match scalar(attribute, "MainAttribute", limits)?.as_str() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => {
            damage(limits, "MainAttribute");
            None
        }
    }
}

fn readable_content(node: Node<'_, '_>) -> bool {
    node.attribute((XSI, "nil"))
        .is_none_or(|value| matches!(xml_trim(value), "false" | "0"))
        && xml_trim(&direct_text(node)).is_empty()
}

pub(super) fn declarations<'a, 'input>(
    root: Node<'a, 'input>,
    limits: &mut Vec<String>,
) -> Vec<Node<'a, 'input>> {
    if !readable_content(root) {
        damage(limits, "Attributes");
        return Vec::new();
    }
    let Some(section) = property(root, "Attributes", limits) else {
        return Vec::new();
    };
    if !readable_content(section) {
        damage(limits, "Attributes");
        return Vec::new();
    }
    let declarations = section
        .children()
        .filter(|node| node.has_tag_name("Attribute"))
        .collect();
    unique_named(
        declarations,
        |node| node.attribute("name").unwrap_or_default(),
        "Attribute",
        limits,
    )
    .into_iter()
    .filter(|node| {
        let valid = node.has_tag_name((FORM, "Attribute"))
            && readable_content(*node)
            && node.attribute("name").is_some_and(|name| !name.is_empty());
        if !valid {
            damage(limits, "Attribute");
        }
        valid
    })
    .collect()
}

fn report_duplicate_types(owner: Node<'_, '_>, limits: &mut Vec<String>) -> bool {
    let mut declarations = owner
        .children()
        .filter(|node| node.has_tag_name("Type"))
        .peekable();
    let Some(first) = declarations.next() else {
        return false;
    };
    if declarations.peek().is_none() {
        return false;
    }

    limits.push("Type is unreadable because the source contains multiple Type declarations".into());
    for (index, node) in std::iter::once(first).chain(declarations).enumerate() {
        let supported_container = node.has_tag_name((FORM, "Type"))
            && node.attributes().len() == 0
            && xml_trim(&direct_text(node)).is_empty()
            && node.descendants().filter(Node::is_text).all(|text| {
                let value = text.text().unwrap_or_default();
                value.trim() == xml_trim(value)
            });
        let description = supported_container
            .then(|| {
                crate::column_type::read_type_description(node)
                    .ok()
                    .flatten()
            })
            .flatten();
        let ordinal = index + 1;
        limits.push(match description {
            Some(description) => format!("Type declaration {ordinal} reports {description}"),
            None => format!("Type declaration {ordinal} could not be read"),
        });
    }
    true
}

pub(super) fn read_type(attribute: Node<'_, '_>, limits: &mut Vec<String>) -> Option<String> {
    if report_duplicate_types(attribute, limits) {
        return None;
    }
    let ty = form_child(attribute, "Type")?;
    if let Some((member, value)) = single_type_member(attribute, limits) {
        // The display formatter trims Unicode whitespace. Recognize its
        // collection spellings, but only XML whitespace may surround a QName.
        let displayed_token = value.trim();
        for kind in ["ValueTable", "ValueTree"] {
            if core_qname(member, displayed_token, kind) {
                if displayed_token == value {
                    return Some(kind.to_owned());
                }
                damage(limits, "Type");
                return None;
            }
        }
    }
    let display = form_info_optional(form_format_type(ty))?;
    if matches!(display.as_str(), "ValueTable" | "ValueTree") {
        damage(limits, "Type");
        return None;
    }
    Some(display)
}

fn is_form_object(attribute: Node<'_, '_>) -> bool {
    let Some((member, value)) = single_type_member(attribute, &mut Vec::new()) else {
        return false;
    };
    let (prefix, local) = value
        .split_once(':')
        .map_or((None, value.as_str()), |(prefix, name)| {
            (Some(prefix), name)
        });
    if member.lookup_namespace_uri(prefix) != Some(CFG) {
        return false;
    }
    local == "ReportObject"
        || local.split_once('.').is_some_and(|(family, name)| {
            family.ends_with("Object")
                && unica_metadata::type_contract::valid_cfg_prefixes().contains(&family)
                && !name.contains('.')
                && xml_ncname_is_valid(name)
        })
}

pub(super) fn read_value_list(
    attribute: Node<'_, '_>,
    limits: &mut Vec<String>,
) -> Option<FormInfoValueList> {
    let settings = property(attribute, "Settings", limits)?;
    if settings.attributes().len() == 1
        && settings
            .attribute((XSI, "type"))
            .is_some_and(|value| core_qname(settings, value, "TypeDescription"))
    {
        if let Ok(value_type) = crate::column_type::read_type_description(settings) {
            return Some(FormInfoValueList { value_type });
        }
    }
    damage(limits, "Settings");
    None
}

pub(super) fn read_column(column: Node<'_, '_>, table: Option<&str>) -> FormInfoColumn {
    let mut data_properties = read_common(column);
    let type_name = if report_duplicate_types(column, &mut data_properties.property_limits) {
        None
    } else if table.is_some() {
        property(column, "Type", &mut data_properties.property_limits).and_then(|node| {
            if node.attributes().len() == 0 {
                if let Ok(value) = crate::column_type::read_type_description(node) {
                    return value;
                }
            }
            damage(&mut data_properties.property_limits, "Type");
            None
        })
    } else {
        form_child(column, "Type")
            .map(form_format_type)
            .and_then(form_info_optional)
    };
    FormInfoColumn {
        localized: form_localized_properties(column, &[("Title", "title")]),
        parent_type: if table.is_some() {
            None
        } else {
            crate::column_type::observed_parent_type(column)
        },
        name: column.attribute("name").unwrap_or_default().to_owned(),
        completion_type: crate::column_type::completion_attribute_type(column),
        type_name,
        table: table.map(str::to_owned),
        data_properties,
    }
}

/// Drop all occurrences of an ambiguous identity while leaving other nodes reachable.
fn unique_named<T>(
    observations: Vec<T>,
    name: impl Fn(&T) -> &str,
    property: &str,
    limits: &mut Vec<String>,
) -> Vec<T> {
    let mut seen = HashSet::new();
    let duplicates: HashSet<_> = observations
        .iter()
        .map(|value| name(value).to_lowercase())
        .filter(|name| !seen.insert(name.clone()))
        .collect();
    if duplicates.is_empty() {
        return observations;
    }
    damage(limits, property);
    observations
        .into_iter()
        .filter(|value| !duplicates.contains(&name(value).to_lowercase()))
        .collect()
}

pub(super) fn read_additional_columns(
    attribute: Node<'_, '_>,
    is_unique_main: bool,
    limits: &mut Vec<String>,
) -> Vec<FormInfoAdditionalColumns> {
    let columns = match super::form_columns(attribute) {
        Ok(Some(columns)) => columns,
        Ok(None) => return Vec::new(),
        Err(_) => {
            damage(limits, "Columns");
            return Vec::new();
        }
    };
    if columns
        .attributes()
        .any(|attr| attr.namespace() != Some(XSI) || attr.name() != "nil")
        || !direct_text(columns).trim().is_empty()
    {
        damage(limits, "Columns");
        return Vec::new();
    }
    let owner = attribute.attribute("name").unwrap_or_default();
    let mut declarations = columns
        .children()
        .filter(|child| child.has_tag_name("AdditionalColumns"))
        .peekable();
    if declarations.peek().is_some() && !(is_unique_main && is_form_object(attribute)) {
        damage(limits, "AdditionalColumns");
        return Vec::new();
    }
    let mut named_groups = Vec::new();
    for group in declarations {
        let Some((table, name)) = group.attribute("table").and_then(|table| {
            let (attribute, name) = table.split_once('.')?;
            (!name.contains('.')
                && xml_ncname_is_valid(name)
                && attribute.to_lowercase() == owner.to_lowercase())
            .then_some((table, name))
        }) else {
            damage(limits, "AdditionalColumns");
            continue;
        };
        named_groups.push((name, table, group));
    }
    let mut groups = Vec::new();
    for (name, table, group) in unique_named(
        named_groups,
        |(name, _, _)| name,
        "AdditionalColumns",
        limits,
    ) {
        if !group.has_tag_name((FORM, "AdditionalColumns"))
            || group.attributes().len() != 1
            || !direct_text(group).trim().is_empty()
        {
            damage(limits, "AdditionalColumns");
            continue;
        }
        let mut property_limits = Vec::new();
        let mut named_columns = Vec::new();
        for column in group.children().filter(Node::is_element) {
            if let Some(name) = column.attribute("name").filter(|name| {
                column.has_tag_name("Column") && !name.contains('.') && xml_ncname_is_valid(name)
            }) {
                named_columns.push((name, column));
            } else {
                damage(&mut property_limits, "Column");
            }
        }
        let columns = unique_named(
            named_columns,
            |(name, _)| name,
            "Column",
            &mut property_limits,
        )
        .into_iter()
        .filter_map(|(_, column)| {
            if !column.has_tag_name((FORM, "Column"))
                || column
                    .attributes()
                    .any(|attr| attr.namespace().is_some() || !matches!(attr.name(), "name" | "id"))
                || !xml_trim(&direct_text(column)).is_empty()
            {
                damage(&mut property_limits, "Column");
                return None;
            }
            Some(read_column(column, Some(table)))
        })
        .collect();
        groups.push(FormInfoAdditionalColumns {
            known_empty_columns: super::empty_branches::additional_columns(attribute, group),
            name: name.to_owned(),
            table: table.to_owned(),
            columns,
            property_limits,
        });
    }
    groups
}
