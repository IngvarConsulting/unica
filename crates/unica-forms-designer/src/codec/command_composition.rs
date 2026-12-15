use super::xml_trim;
use crate::root::FORM_LOGFORM_NS as FORM;
use roxmltree::Node;
use std::collections::BTreeMap;
use unica_forms::facts::command_composition::{
    FormCommandCollection, FormCommandComposition, FormCommandOverride, FormCommandOverrideKind,
    FormCommandPanel, FormCommandPanelName, FormCommandRoleVisibility, FormCommandRow,
    FormCommandVisibility, FormExcludedCommand, FormMobileCommand, FormMobileCommandValue,
};

const XR: &str = "http://v8.1c.ru/8.3/xcf/readable";
const XS: &str = "http://www.w3.org/2001/XMLSchema";
const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";

type Read<T> = Result<T, &'static str>;

fn children<'a, 'i>(node: Node<'a, 'i>) -> impl Iterator<Item = Node<'a, 'i>> {
    node.children().filter(Node::is_element)
}

fn text(node: Node<'_, '_>, allowed_attr: Option<(Option<&str>, &str)>) -> Read<String> {
    if node
        .attributes()
        .any(|attr| Some((attr.namespace(), attr.name())) != allowed_attr)
        || children(node).next().is_some()
    {
        return Err("unexpected attributes or elements in a scalar");
    }
    Ok(node
        .children()
        .filter(Node::is_text)
        .filter_map(|text| text.text())
        .collect())
}

fn command_name(node: Node<'_, '_>) -> Read<String> {
    let value = text(node, None)?;
    if value.trim().is_empty() {
        return Err("empty command name");
    }
    Ok(value)
}

fn boolean(value: &str) -> Read<bool> {
    match xml_trim(value) {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err("invalid boolean"),
    }
}

fn integer(node: Node<'_, '_>) -> Read<i32> {
    xml_trim(&text(node, None)?)
        .parse()
        .map_err(|_| "invalid integer")
}

fn nil_or_invalid(node: Node<'_, '_>) -> bool {
    node.attribute((XSI, "nil"))
        .is_some_and(|value| boolean(value) != Ok(false))
}

fn read_container(node: Node<'_, '_>, limits: &mut Vec<String>) -> bool {
    if nil_or_invalid(node) {
        limits.push("nil or invalid xsi:nil in a container; children were not read".into());
        return false;
    }
    if node
        .attributes()
        .any(|attr| attr.namespace() != Some(XSI) || attr.name() != "nil")
    {
        limits.push("unsupported attributes".into());
    }
    if node
        .children()
        .any(|child| child.is_text() && child.text().is_some_and(|s| !xml_trim(s).is_empty()))
    {
        limits.push("unexpected text in the container".into());
    }
    true
}

fn unexpected_fields(
    node: Node<'_, '_>,
    namespace: &str,
    names: &[&str],
    limits: &mut Vec<String>,
) {
    for child in children(node) {
        if child.tag_name().namespace() != Some(namespace)
            || !names.contains(&child.tag_name().name())
        {
            limits.push(format!("unsupported field {}", child.tag_name().name()));
        }
    }
}

fn field<T>(
    parent: Node<'_, '_>,
    tag: (&str, &str),
    required: bool,
    limits: &mut Vec<String>,
    read: impl FnOnce(Node<'_, '_>) -> Read<T>,
) -> Option<T> {
    let mut matches = children(parent).filter(|node| node.has_tag_name(tag));
    let name = tag.1;
    match (matches.next(), matches.next()) {
        (Some(node), None) => read(node)
            .map_err(|error| limits.push(format!("{name}: {error}")))
            .ok(),
        (_, Some(_)) => {
            limits.push(format!("{name}: repeated field"));
            None
        }
        (None, None) => {
            if required {
                limits.push(format!("{name}: required field is absent"));
            }
            None
        }
    }
}

fn flag(node: Node<'_, '_>) -> Read<bool> {
    boolean(&text(node, None)?)
}

fn visibility(node: Node<'_, '_>, row_limits: &mut Vec<String>) -> Read<FormCommandVisibility> {
    let mut limits = Vec::new();
    if !read_container(node, &mut limits) {
        return Err("nil or invalid xsi:nil; role flags were not read");
    }
    unexpected_fields(node, XR, &["Common", "Value"], &mut limits);
    let common = field(node, (XR, "Common"), false, &mut limits, flag);
    let roles = children(node)
        .filter(|child| child.has_tag_name((XR, "Value")))
        .enumerate()
        .filter_map(|(index, value)| {
            let role = value
                .attribute("name")
                .filter(|name| !name.trim().is_empty());
            let parsed = role.ok_or("role name is absent").and_then(|role| {
                Ok(FormCommandRoleVisibility {
                    role: role.to_owned(),
                    value: boolean(&text(value, Some((None, "name")))?)?,
                })
            });
            parsed
                .map_err(|error| limits.push(format!("Value[{}]: {error}", index + 1)))
                .ok()
        })
        .collect();
    row_limits.extend(limits.into_iter().map(|limit| format!("Visible/{limit}")));
    Ok(FormCommandVisibility { common, roles })
}

fn command_override(node: Node<'_, '_>, limits: &mut Vec<String>) -> FormCommandOverride {
    if !read_container(node, limits) {
        return FormCommandOverride::default();
    }
    unexpected_fields(
        node,
        FORM,
        &[
            "Command",
            "Type",
            "Index",
            "CommandGroup",
            "Attribute",
            "DefaultVisible",
            "Visible",
        ],
        limits,
    );
    // Accumulate visibility limits separately so the field reader can report duplicates.
    let mut visibility_limits = Vec::new();
    let visible = field(node, (FORM, "Visible"), false, limits, |visible| {
        visibility(visible, &mut visibility_limits)
    });
    limits.extend(visibility_limits);
    FormCommandOverride {
        command: field(node, (FORM, "Command"), true, limits, command_name),
        kind: field(node, (FORM, "Type"), false, limits, |node| {
            match xml_trim(&text(node, None)?) {
                "Auto" => Ok(FormCommandOverrideKind::Auto),
                "Added" => Ok(FormCommandOverrideKind::Added),
                _ => Err("unsupported command override type"),
            }
        }),
        index: field(node, (FORM, "Index"), false, limits, integer),
        command_group: field(node, (FORM, "CommandGroup"), false, limits, |n| {
            text(n, None)
        }),
        attribute: field(node, (FORM, "Attribute"), false, limits, |n| text(n, None)),
        default_visible: field(node, (FORM, "DefaultVisible"), false, limits, flag),
        visible,
    }
}

fn excluded_command(node: Node<'_, '_>, limits: &mut Vec<String>) -> FormExcludedCommand {
    FormExcludedCommand {
        command: command_name(node)
            .map_err(|error| limits.push(format!("ExcludedCommand: {error}")))
            .ok(),
    }
}

// XDTO uses xs:decimal; the public checkState profile contains signed i32 values.
fn check_state(node: Node<'_, '_>) -> Read<i32> {
    const UNSUPPORTED: &str = "unsupported decimal outside the signed integer profile";
    let raw = text(node, None)?;
    let value = xml_trim(&raw);
    let (signed_whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    let whole = signed_whole
        .strip_prefix(['-', '+'])
        .unwrap_or(signed_whole);
    if (whole.is_empty() && fraction.is_empty())
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err("invalid decimal");
    }
    if fraction.bytes().any(|b| b != b'0') {
        return Err(UNSUPPORTED);
    }
    if whole.is_empty() {
        return Ok(0);
    }
    signed_whole.parse().map_err(|_| UNSUPPORTED)
}

fn mobile_command(node: Node<'_, '_>, limits: &mut Vec<String>) -> FormMobileCommand {
    if !read_container(node, limits) {
        return FormMobileCommand::default();
    }
    unexpected_fields(node, XR, &["Presentation", "CheckState", "Value"], limits);
    FormMobileCommand {
        presentation: field(node, (XR, "Presentation"), false, limits, |n| text(n, None)),
        check_state: field(node, (XR, "CheckState"), false, limits, check_state),
        value: field(node, (XR, "Value"), true, limits, |node| {
            let raw = xml_trim(node.attribute((XSI, "type")).ok_or("xsi:type is absent")?);
            let (prefix, name) = raw
                .split_once(':')
                .map_or((None, raw), |(p, n)| (Some(p), n));
            if name != "string" || node.lookup_namespace_uri(prefix) != Some(XS) {
                return Err("unsupported xsi:type for a mobile command");
            }
            text(node, Some((Some(XSI), "type"))).map(FormMobileCommandValue::String)
        }),
    }
}

fn rows<T>(
    container: Node<'_, '_>,
    tag: (&str, &str),
    read: fn(Node<'_, '_>, &mut Vec<String>) -> T,
) -> FormCommandCollection<FormCommandRow<T>> {
    let mut limits = Vec::new();
    if !read_container(container, &mut limits) {
        return FormCommandCollection {
            items: Vec::new(),
            limits,
        };
    }
    let mut items = Vec::new();
    for (index, child) in children(container).enumerate() {
        let ordinal = index + 1;
        if !child.has_tag_name(tag) {
            limits.push(format!(
                "entry {ordinal}: unsupported element {}",
                child.tag_name().name()
            ));
            continue;
        }
        let mut row_limits = Vec::new();
        items.push(FormCommandRow {
            ordinal,
            facts: read(child, &mut row_limits),
            limits: row_limits,
        });
    }
    FormCommandCollection { items, limits }
}

fn panels(container: Node<'_, '_>) -> FormCommandCollection<FormCommandPanel> {
    let mut limits = Vec::new();
    if !read_container(container, &mut limits) {
        return FormCommandCollection {
            items: Vec::new(),
            limits,
        };
    }
    let mut items = Vec::new();
    for child in children(container) {
        let name = child.tag_name().name();
        let panel = match name {
            "NavigationPanel" => FormCommandPanelName::NavigationPanel,
            "CommandBar" => FormCommandPanelName::CommandBar,
            _ => {
                limits.push(format!("unsupported panel {name}"));
                continue;
            }
        };
        if child.tag_name().namespace() != Some(FORM) {
            limits.push(format!("{name}: unsupported namespace"));
            continue;
        }
        let mut same_panel = children(container).filter(|node| node.has_tag_name((FORM, name)));
        let first = same_panel.next();
        if same_panel.next().is_some() {
            if first == Some(child) {
                limits.push(format!("{name}: repeated panel"));
            }
            continue;
        }
        items.push(FormCommandPanel {
            name: panel,
            content: rows(child, (FORM, "Item"), command_override),
        });
    }
    FormCommandCollection { items, limits }
}

fn setting<T>(
    root: Node<'_, '_>,
    name: &str,
    read: impl FnOnce(Node<'_, '_>) -> FormCommandCollection<T>,
) -> Option<FormCommandCollection<T>> {
    let mut containers = children(root).filter(|child| child.tag_name().name() == name);
    let node = containers.next()?;
    if containers.next().is_some() || node.tag_name().namespace() != Some(FORM) {
        return Some(FormCommandCollection {
            items: Vec::new(),
            limits: vec![format!("{name}: repeated setting or unsupported namespace")],
        });
    }
    Some(read(node))
}

fn local_commands(root: Node<'_, '_>) -> Vec<String> {
    let mut candidates = children(root).filter(|node| node.has_tag_name("Commands"));
    let Some(commands) = candidates.next() else {
        return Vec::new();
    };
    let mut limits = Vec::new();
    if candidates.next().is_some()
        || !commands.has_tag_name((FORM, "Commands"))
        || !read_container(commands, &mut limits)
        || !limits.is_empty()
    {
        return Vec::new();
    }
    let mut names = BTreeMap::new();
    for command in children(commands).filter(|node| node.has_tag_name("Command")) {
        let Some(name) = command.attribute("name") else {
            continue;
        };
        let valid = command.has_tag_name((FORM, "Command"))
            && !nil_or_invalid(command)
            && unica_xml_format::names::xml_ncname_is_valid(name);
        names
            .entry(name.to_lowercase())
            .and_modify(|candidate| *candidate = None)
            .or_insert(valid.then_some(name));
    }
    names.into_values().flatten().map(str::to_owned).collect()
}

pub(super) fn read(root: Node<'_, '_>) -> FormCommandComposition {
    if nil_or_invalid(root) {
        return FormCommandComposition {
            limits: vec!["nil or invalid xsi:nil on Form; command settings were not read".into()],
            ..Default::default()
        };
    }
    let command_interface = setting(root, "CommandInterface", panels);
    let command_set = setting(root, "CommandSet", |node| {
        rows(node, (FORM, "ExcludedCommand"), excluded_command)
    });
    let local_commands = if command_interface.is_some() || command_set.is_some() {
        local_commands(root)
    } else {
        Vec::new()
    };
    FormCommandComposition {
        limits: Vec::new(),
        local_commands,
        command_interface,
        command_set,
        mobile_device_command_bar_content: setting(root, "MobileDeviceCommandBarContent", |node| {
            rows(node, (XR, "Item"), mobile_command)
        }),
    }
}
