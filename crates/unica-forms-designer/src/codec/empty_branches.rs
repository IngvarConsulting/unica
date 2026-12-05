//! Доказательства пустых коллекций управляемой формы в XML Конфигуратора.
use roxmltree::{Node, NodeId};
use std::collections::{HashMap, HashSet};
use unica_address::address::NodeKind;
use unica_xml_format::{names::xml_ncname_is_valid, read::direct_text};

use super::{form_skip_elements, FORM_LOGFORM_NS as FORM};

const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";
const CORE: &str = "http://v8.1c.ru/8.1/data/core";
const XML_WHITESPACE: [char; 4] = [' ', '\t', '\r', '\n'];

pub(super) fn form(root: Node<'_, '_>) -> Option<Vec<NodeKind>> {
    if !valid_form_root(root) {
        return None;
    }
    Some(
        [
            (NodeKind::Item, empty_items(root)),
            (NodeKind::Attribute, empty(root, "Attributes", false)),
            (NodeKind::Parameter, empty(root, "Parameters", false)),
            (NodeKind::Command, empty(root, "Commands", false)),
        ]
        .into_iter()
        .filter_map(|(kind, proven)| proven.then_some(kind))
        .collect(),
    )
}

pub(super) struct Owners(HashSet<NodeId>);

impl Owners {
    pub(super) fn from_form(root: Node<'_, '_>) -> Self {
        let mut owners = Self(HashSet::new());
        if valid_form_root(root) {
            owners.collect_items(root);
            if let Ok(Some(attributes)) = readable_collection(root, "Attributes") {
                for attr in unique_children(attributes.children().filter(Node::is_element)) {
                    if attr.has_tag_name((FORM, "Attribute")) && valid_owner(attr) {
                        owners.0.insert(attr.id());
                    }
                }
            }
        }
        owners
    }

    fn collect_items(&mut self, owner: Node<'_, '_>) {
        let (Ok(bar), Ok(child_items)) = (
            single(owner, "AutoCommandBar"),
            readable_collection(owner, "ChildItems"),
        ) else {
            return;
        };
        let children = bar
            .into_iter()
            .chain(child_items.into_iter().flat_map(|items| {
                items.children().filter(|child| {
                    child.is_element() && !form_skip_elements().contains(&child.tag_name().name())
                })
            }));
        for item in unique_children(children) {
            if valid_owner(item) && item_container(item.tag_name().name()) {
                self.0.insert(item.id());
                self.collect_items(item);
            }
        }
    }

    pub(super) fn item(&self, node: Node<'_, '_>) -> Vec<NodeKind> {
        if self.0.contains(&node.id()) && empty_items(node) {
            vec![NodeKind::Item]
        } else {
            Vec::new()
        }
    }

    pub(super) fn attribute(&self, node: Node<'_, '_>) -> Vec<NodeKind> {
        if self.0.contains(&node.id()) && is_value_collection(node) && empty(node, "Columns", false)
        {
            vec![NodeKind::Column]
        } else {
            Vec::new()
        }
    }
}

fn item_container(tag: &str) -> bool {
    matches!(
        tag,
        "UsualGroup"
            | "Pages"
            | "Page"
            | "Table"
            | "ColumnGroup"
            | "CommandBar"
            | "AutoCommandBar"
            | "ButtonGroup"
            | "Popup"
    )
}

fn unique_children<'a, 'i: 'a>(
    nodes: impl Iterator<Item = Node<'a, 'i>>,
) -> impl Iterator<Item = Node<'a, 'i>> {
    let mut names = HashMap::new();
    for node in nodes {
        if let Some(name) = node
            .attribute("name")
            .filter(|name| xml_ncname_is_valid(name))
        {
            names
                .entry(name)
                .and_modify(|entry| *entry = None)
                .or_insert(Some(node));
        }
    }
    names.into_values().flatten()
}

fn is_value_collection(attr: Node<'_, '_>) -> bool {
    let Ok(Some(ty)) = single(attr, "Type") else {
        return false;
    };
    let mut members = ty.children().filter(Node::is_element);
    let Some(member) = members.next() else {
        return false;
    };
    if ty.attributes().len() != 0
        || !direct_text(ty).trim_matches(XML_WHITESPACE).is_empty()
        || members.next().is_some()
        || !member.has_tag_name((CORE, "Type"))
        || member.attributes().len() != 0
        || member.children().any(|child| child.is_element())
    {
        return false;
    }
    let text = direct_text(member);
    let value = text.trim_matches(XML_WHITESPACE);
    let (prefix, local) = value
        .split_once(':')
        .map_or((None, value), |(prefix, local)| (Some(prefix), local));
    matches!(local, "ValueTable" | "ValueTree")
        && prefix.is_none_or(xml_ncname_is_valid)
        && member.lookup_namespace_uri(prefix) == Some(CORE)
}

fn empty_items(owner: Node<'_, '_>) -> bool {
    empty(owner, "AutoCommandBar", false) && empty(owner, "ChildItems", true)
}

fn empty(owner: Node<'_, '_>, name: &str, skip_companions: bool) -> bool {
    match readable_collection(owner, name) {
        Ok(None) => true,
        Ok(Some(collection)) => collection.children().filter(Node::is_element).all(|child| {
            skip_companions
                && child.tag_name().namespace() == Some(FORM)
                && non_nil(child)
                && form_skip_elements().contains(&child.tag_name().name())
        }),
        Err(()) => false,
    }
}

fn readable_collection<'a, 'i>(
    owner: Node<'a, 'i>,
    name: &str,
) -> Result<Option<Node<'a, 'i>>, ()> {
    match single(owner, name)? {
        Some(collection)
            if !valid_owner(collection)
                || !collection
                    .attributes()
                    .all(|attr| attr.namespace() == Some(XSI) && attr.name() == "nil") =>
        {
            Err(())
        }
        other => Ok(other),
    }
}

fn single<'a, 'i>(owner: Node<'a, 'i>, name: &str) -> Result<Option<Node<'a, 'i>>, ()> {
    let mut nodes = owner
        .children()
        .filter(|child| child.is_element() && child.tag_name().name() == name);
    match nodes.next() {
        None => Ok(None),
        Some(node) if node.has_tag_name((FORM, name)) && nodes.next().is_none() => Ok(Some(node)),
        Some(_) => Err(()),
    }
}

fn non_nil(node: Node<'_, '_>) -> bool {
    node.attribute((XSI, "nil"))
        .is_none_or(|value| matches!(value.trim_matches(XML_WHITESPACE), "0" | "false"))
}

fn valid_owner(node: Node<'_, '_>) -> bool {
    node.tag_name().namespace() == Some(FORM)
        && non_nil(node)
        && direct_text(node).trim_matches(XML_WHITESPACE).is_empty()
}

fn valid_form_root(node: Node<'_, '_>) -> bool {
    node.parent_element().is_none()
        && node.has_tag_name((FORM, "Form"))
        && valid_owner(node)
        && matches!(single(node, "BaseForm"), Ok(None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use roxmltree::Document;

    fn parse(body: &str) -> Document<'_> {
        Document::parse(body).unwrap()
    }

    #[test]
    fn empty_branches_keep_unreadable_collections_distinct() {
        let full = parse(
            r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform"
                     xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns:x="urn:other">
                <AutoCommandBar/>
                <ChildItems xsi:nil="false"><ExtendedTooltip name="Hint"/></ChildItems>
                <Attributes/><x:Attributes/>
                <Parameters xsi:nil="true"/>
                <Commands>unexpected text</Commands>
            </Form>"#,
        );
        assert_eq!(form(full.root_element()), Some(vec![NodeKind::Item]));
    }

    #[test]
    fn empty_branches_require_an_unambiguous_owner_and_collection_kind() {
        let document = parse(
            r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform"
                     xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:x="urn:other">
                <ChildItems>
                    <UsualGroup name="Empty"/>
                    <InputField name="Leaf"/>
                    <UsualGroup name="Same"/>
                    <UsualGroup name="Same"/>
                </ChildItems>
                <Attributes>
                    <Attribute name="Rows"><Type><v8:Type>v8:ValueTable</v8:Type></Type></Attribute>
                    <Attribute name="Fake"><Type><v8:Type>x:ValueTable</v8:Type></Type></Attribute>
                    <Attribute name="Space"><Type><v8:Type>&#160;v8:ValueTable</v8:Type></Type></Attribute>
                    <Attribute name="Tree"><Type><Type xmlns="http://v8.1c.ru/8.1/data/core">ValueTree</Type></Type></Attribute>
                </Attributes>
            </Form>"#,
        );
        let owners = Owners::from_form(document.root_element());
        let owner = |name| {
            document
                .descendants()
                .find(|node| node.attribute("name") == Some(name))
                .unwrap()
        };
        assert_eq!(owners.item(owner("Empty")), vec![NodeKind::Item]);
        assert!(!owners.item(owner("Leaf")).contains(&NodeKind::Item));
        assert!(owners.item(owner("Same")).is_empty());
        assert_eq!(owners.attribute(owner("Rows")), vec![NodeKind::Column]);
        assert!(owners.attribute(owner("Fake")).is_empty());
        assert!(owners.attribute(owner("Space")).is_empty());
        assert_eq!(owners.attribute(owner("Tree")), vec![NodeKind::Column]);
    }

    #[test]
    fn empty_branches_require_readable_ancestors() {
        let nil_form = parse(
            r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform"
                     xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:nil="true">
                <ChildItems><UsualGroup name="Inner"/></ChildItems>
                <Commands><Command name="Run"/></Commands>
            </Form>"#,
        );
        assert!(form(nil_form.root_element()).is_none());
        let owners = Owners::from_form(nil_form.root_element());
        let owner = |name| {
            nil_form
                .descendants()
                .find(|node| node.attribute("name") == Some(name))
                .unwrap()
        };
        assert!(owners.item(owner("Inner")).is_empty());

        let mixed_root = parse(r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform">broken</Form>"#);
        assert!(form(mixed_root.root_element()).is_none());

        let mixed_wrapper = parse(
            r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform">
            <ChildItems>broken<UsualGroup name="Inner"/></ChildItems></Form>"#,
        );
        let group = mixed_wrapper
            .descendants()
            .find(|node| node.has_tag_name("UsualGroup"))
            .unwrap();
        assert!(Owners::from_form(mixed_wrapper.root_element())
            .item(group)
            .is_empty());

        let foreign_wrapper = parse(
            r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform" xmlns:x="urn:other">
                <x:ChildItems><UsualGroup name="Outer"><ChildItems>
                    <UsualGroup name="Inner"/>
                </ChildItems></UsualGroup></x:ChildItems>
            </Form>"#,
        );
        let inner = foreign_wrapper
            .descendants()
            .find(|node| node.attribute("name") == Some("Inner"))
            .unwrap();
        assert!(Owners::from_form(foreign_wrapper.root_element())
            .item(inner)
            .is_empty());
    }
}
