use super::form_localized_value;
use crate::root::FORM_LOGFORM_NS as FORM;
use roxmltree::Node;
use std::collections::{BTreeMap, HashMap, HashSet};
use unica_forms::facts::companions::{
    FormAdditionLocation, FormAdditionSource, FormAdditionSourceKind, FormCompanion,
    FormCompanionKind, FormCompanionProperties, FormCompanions, FormContextButtonType,
};
use unica_metadata::identifier::is_1c_identifier;
use unica_xml_format::read::direct_text;

// resource-limit: form.context-menu-group-depth
// class: format
// unit: count
// scope: record
// value: 32
// resource: Depth of explicit button groups inside one read-only context menu.
// status: unproven
// origin: #1585
// problem: A deeply nested XML menu can exhaust the stack during decoding and projection.
// on-reach: Expose the containing group and name the withheld children in its limits.
const MAX_GROUP_DEPTH: usize = 32;
const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";

fn children<'a, 'i>(node: Node<'a, 'i>) -> impl Iterator<Item = Node<'a, 'i>> {
    node.children().filter(Node::is_element)
}

fn xml_trim(value: &str) -> &str {
    value.trim_matches([' ', '\t', '\r', '\n'])
}

fn kind(node: Node<'_, '_>) -> Option<FormCompanionKind> {
    use FormCompanionKind::*;
    Some(match node.tag_name().name() {
        "ContextMenu" => ContextMenu,
        "Button" => Button,
        "ButtonGroup" => ButtonGroup,
        "SearchStringAddition" => SearchStringAddition,
        "SearchControlAddition" => SearchControlAddition,
        "ViewStatusAddition" => ViewStatusAddition,
        _ => return None,
    })
}

fn is_addition(node: Node<'_, '_>) -> bool {
    matches!(
        kind(node),
        Some(
            FormCompanionKind::SearchStringAddition
                | FormCompanionKind::SearchControlAddition
                | FormCompanionKind::ViewStatusAddition
        )
    )
}

fn property<'a, 'i>(
    owner: Node<'a, 'i>,
    name: &str,
    limits: &mut Vec<String>,
) -> Option<Node<'a, 'i>> {
    let mut matching = children(owner).filter(|node| node.tag_name().name() == name);
    let first = matching.next()?;
    if matching.next().is_some() || !first.has_tag_name((FORM, name)) {
        limits.push(format!(
            "{name} is unreadable: duplicate property or unsupported namespace"
        ));
        return None;
    }
    Some(first)
}

fn scalar(owner: Node<'_, '_>, name: &str, limits: &mut Vec<String>) -> Option<String> {
    let node = property(owner, name, limits)?;
    let text = direct_text(node);
    if node.attributes().len() != 0 || children(node).next().is_some() || xml_trim(&text).is_empty()
    {
        limits.push(format!(
            "{name} is unreadable: expected a nonempty text value"
        ));
        return None;
    }
    Some(text)
}

fn localized(owner: Node<'_, '_>, name: &str, limits: &mut Vec<String>) -> Option<String> {
    let node = property(owner, name, limits)?;
    form_localized_value(node)
        .map_err(|error| limits.push(format!("{name} is unreadable: {error}")))
        .ok()
        .flatten()
}

fn source(
    owner: Node<'_, '_>,
    expected: FormAdditionSourceKind,
    limits: &mut Vec<String>,
) -> Option<FormAdditionSource> {
    let limit_count = limits.len();
    let Some(node) = property(owner, "AdditionSource", limits) else {
        if limits.len() == limit_count {
            limits.push("AdditionSource is unreadable: required property is absent".into());
        }
        return None;
    };
    if node.attributes().len() != 0
        || !xml_trim(&direct_text(node)).is_empty()
        || children(node).any(|child| {
            child.tag_name().namespace() != Some(FORM)
                || !matches!(child.tag_name().name(), "Item" | "Type")
        })
    {
        limits.push("AdditionSource is unreadable: unsupported source structure".into());
        return None;
    }
    let mut source_limits = Vec::new();
    let item = scalar(node, "Item", &mut source_limits);
    let kind = scalar(node, "Type", &mut source_limits);
    limits.extend(
        source_limits
            .into_iter()
            .map(|limit| format!("AdditionSource.{limit}")),
    );
    let expected_text = match expected {
        FormAdditionSourceKind::SearchStringRepresentation => "SearchStringRepresentation",
        FormAdditionSourceKind::SearchControl => "SearchControl",
        FormAdditionSourceKind::ViewStatusRepresentation => "ViewStatusRepresentation",
    };
    match (item, kind) {
        (Some(item), Some(kind)) if is_1c_identifier(&item) && xml_trim(&kind) == expected_text => {
            Some(FormAdditionSource {
                item,
                kind: expected,
            })
        }
        _ => {
            limits.push("AdditionSource is unreadable: expected a form item and the source type for this addition".into());
            None
        }
    }
}

fn read_properties(node: Node<'_, '_>, kind: FormCompanionKind) -> FormCompanionProperties {
    use FormCompanionKind::*;
    let mut props = FormCompanionProperties::default();
    let limits = &mut props.limits;
    let supported: &[&str] = match kind {
        ContextMenu => &["ChildItems", "Title", "ToolTip"],
        Button => &["Type", "CommandName", "Title", "ToolTip"],
        ButtonGroup => &["ChildItems", "EnableContentChange", "Title", "ToolTip"],
        _ => &["AdditionSource", "HorizontalLocation", "Title", "ToolTip"],
    };
    for child in children(node) {
        let name = child.tag_name().name();
        let empty_companion = child.tag_name().namespace() == Some(FORM)
            && matches!(name, "ContextMenu" | "ExtendedTooltip")
            && children(child).next().is_none()
            && xml_trim(&direct_text(child)).is_empty();
        if !empty_companion && !supported.contains(&name) {
            limits.push(format!("unsupported {name} within this form companion"));
        }
    }
    props.title = localized(node, "Title", limits);
    props.tooltip = localized(node, "ToolTip", limits);
    match kind {
        Button => {
            props.button_type =
                scalar(node, "Type", limits).and_then(|value| match xml_trim(&value) {
                    "CommandBarButton" => Some(FormContextButtonType::CommandBarButton),
                    "CommandBarHyperlink" => Some(FormContextButtonType::CommandBarHyperlink),
                    _ => {
                        limits.push(
                            "Type is unreadable: unsupported context menu button type".into(),
                        );
                        None
                    }
                });
            props.command_name = scalar(node, "CommandName", limits);
        }
        ButtonGroup => {
            props.enable_content_change =
                scalar(node, "EnableContentChange", limits).and_then(|value| {
                    match xml_trim(&value) {
                        "true" | "1" => Some(true),
                        "false" | "0" => Some(false),
                        _ => {
                            limits
                                .push("EnableContentChange is unreadable: invalid boolean".into());
                            None
                        }
                    }
                });
        }
        SearchStringAddition | SearchControlAddition | ViewStatusAddition => {
            let expected = match kind {
                SearchStringAddition => FormAdditionSourceKind::SearchStringRepresentation,
                ViewStatusAddition => FormAdditionSourceKind::ViewStatusRepresentation,
                _ => FormAdditionSourceKind::SearchControl,
            };
            props.addition_source = source(node, expected, limits);
            props.horizontal_location =
                scalar(node, "HorizontalLocation", limits).and_then(|value| {
                    match xml_trim(&value) {
                        "Auto" => Some(FormAdditionLocation::Auto),
                        "Left" => Some(FormAdditionLocation::Left),
                        "Center" => Some(FormAdditionLocation::Center),
                        "Right" => Some(FormAdditionLocation::Right),
                        _ => {
                            limits.push(
                                "HorizontalLocation is unreadable: unsupported location".into(),
                            );
                            None
                        }
                    }
                });
        }
        ContextMenu => {}
    }
    props
}

fn menu_children(node: Node<'_, '_>, depth: usize) -> FormCompanions {
    let mut result = FormCompanions::default();
    let Some(container) = property(node, "ChildItems", &mut result.limits) else {
        return result;
    };
    if container.attributes().len() != 0 || !xml_trim(&direct_text(container)).is_empty() {
        result
            .limits
            .push("ChildItems is unreadable: unsupported menu content container".into());
    } else if depth == MAX_GROUP_DEPTH && children(container).next().is_some() {
        result.limits.push(format!(
            "context menu depth exceeds {MAX_GROUP_DEPTH} button groups"
        ));
    } else {
        result = read_rows(children(container).collect(), depth + 1, true);
    }
    result
}

fn invalid_nil(node: Node<'_, '_>) -> bool {
    node.attribute((XSI, "nil"))
        .is_some_and(|value| !matches!(xml_trim(value), "0" | "false"))
}

fn read_row(
    node: Node<'_, '_>,
    kind: FormCompanionKind,
    name: &str,
    depth: usize,
) -> Option<FormCompanion> {
    let mut descendants = FormCompanions::default();
    let mut props = if invalid_nil(node) {
        FormCompanionProperties {
            limits: vec!["companion content is unreadable: nil or invalid xsi:nil".into()],
            ..Default::default()
        }
    } else {
        if matches!(
            kind,
            FormCompanionKind::ContextMenu | FormCompanionKind::ButtonGroup
        ) {
            descendants = menu_children(node, depth);
        }
        read_properties(node, kind)
    };
    if node.attributes().any(|attr| {
        !matches!(
            (attr.namespace(), attr.name()),
            (None, "name" | "id") | (Some(XSI), "nil")
        )
    }) || !xml_trim(&direct_text(node)).is_empty()
    {
        props
            .limits
            .push("unsupported attributes or text in the form companion".into());
    }
    if kind == FormCompanionKind::ContextMenu && descendants.is_empty() && props.limits.is_empty() {
        return None;
    }
    Some(FormCompanion {
        name: name.into(),
        tag: kind,
        props,
        children: descendants,
    })
}

fn read_rows(nodes: Vec<Node<'_, '_>>, depth: usize, menu: bool) -> FormCompanions {
    let mut counts = HashMap::new();
    for node in &nodes {
        if let Some(name) = node.attribute("name") {
            *counts.entry(name).or_insert(0) += 1;
        }
    }
    let mut duplicate = HashSet::new();
    let mut result = FormCompanions::default();
    for node in nodes {
        let tag = node.tag_name();
        let node_kind = kind(node);
        let valid = if menu {
            matches!(
                node_kind,
                Some(FormCompanionKind::Button | FormCompanionKind::ButtonGroup)
            )
        } else {
            node_kind == Some(FormCompanionKind::ContextMenu) || is_addition(node)
        };
        let Some(kind) = node_kind.filter(|_| valid && tag.namespace() == Some(FORM)) else {
            result
                .limits
                .push(format!("unsupported companion element {}", tag.name()));
            continue;
        };
        let Some(name) = node.attribute("name").filter(|name| is_1c_identifier(name)) else {
            // A vacant default ContextMenu has no facts even when it has no name.
            if kind != FormCompanionKind::ContextMenu || read_row(node, kind, "", depth).is_some() {
                result.limits.push(format!(
                    "{} is unreadable: invalid or missing name",
                    tag.name()
                ));
            }
            continue;
        };
        if counts.get(name).copied().unwrap_or(0) > 1 {
            if duplicate.insert(name) {
                result
                    .limits
                    .push(format!("ambiguous companion name {name}"));
            }
            continue;
        }
        result.items.extend(read_row(node, kind, name, depth));
    }
    result
}

fn valid_child_items(node: Node<'_, '_>) -> bool {
    node.has_tag_name((FORM, "ChildItems"))
        && node.attributes().len() == 0
        && xml_trim(&direct_text(node)).is_empty()
        && node.parent_element().is_some_and(|parent| {
            children(parent)
                .filter(|child| child.tag_name().name() == "ChildItems")
                .take(2)
                .count()
                == 1
        })
}

fn valid_owner(owner: Node<'_, '_>) -> bool {
    owner.ancestors().filter(Node::is_element).all(|node| {
        node.tag_name().namespace() == Some(FORM)
            && !invalid_nil(node)
            && xml_trim(&direct_text(node)).is_empty()
            && (node.tag_name().name() != "ChildItems" || valid_child_items(node))
    })
}

pub(super) fn command_names(root: Node<'_, '_>) -> BTreeMap<String, Option<String>> {
    let Some(commands) = property(root, "Commands", &mut Vec::new()).filter(|node| {
        node.attributes().len() == 0
            && xml_trim(&direct_text(*node)).is_empty()
            && valid_owner(root)
    }) else {
        return BTreeMap::new();
    };
    let mut names = BTreeMap::new();
    let mut seen = HashSet::new();
    for command in children(commands).filter(|node| node.tag_name().name() == "Command") {
        let Some(name) = command
            .attribute("name")
            .filter(|name| is_1c_identifier(name))
        else {
            continue;
        };
        let key = name.to_lowercase();
        if !seen.insert(key.clone()) {
            names.insert(key, None);
        } else if command.has_tag_name((FORM, "Command")) && !invalid_nil(command) {
            names.insert(key, Some(name.to_owned()));
        }
    }
    names
}

pub(super) fn read(owner: Node<'_, '_>) -> Option<FormCompanions> {
    let mut nodes = Vec::new();
    let mut limits = Vec::new();
    let menus = children(owner)
        .filter(|node| node.tag_name().name() == "ContextMenu")
        .count();
    if menus > 1 {
        limits.push("ContextMenu is unreadable: duplicate menu".into());
    }
    for child in children(owner) {
        if (child.tag_name().name() == "ContextMenu" && menus == 1) || is_addition(child) {
            nodes.push(child);
        }
        if child.tag_name().name() == "ChildItems" {
            let mut additions = children(child).filter(|node| is_addition(*node)).peekable();
            if additions.peek().is_some() {
                if valid_child_items(child) {
                    nodes.extend(additions);
                } else {
                    limits.push(
                        "ChildItems companions are unreadable: duplicate or unsupported container"
                            .into(),
                    );
                }
            }
        }
    }
    let mut result = read_rows(nodes, 0, false);
    result.limits.extend(limits);
    if result.is_empty() {
        return None;
    }
    // The regular Item tree is independent. Withhold only the companion facts
    // when their owning element or containing XML cannot carry them.
    if !valid_owner(owner) {
        return Some(FormCompanions {
            items: Vec::new(),
            limits: vec![
                "companions are unreadable: nil, duplicate or unsupported owner or containing element".into(),
            ],
        });
    }
    Some(result)
}
