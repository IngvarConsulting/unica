//! Доказательства пустых коллекций управляемой формы в XML Конфигуратора.
use roxmltree::Node;
use unica_address::address::NodeKind;
use unica_xml_format::read::direct_text;

use super::{form_skip_elements, FORM_LOGFORM_NS as FORM};

const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";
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

/// Called for a validated declaration whose resolved type is ValueTable or ValueTree.
pub(super) fn columns(attribute: Node<'_, '_>) -> bool {
    attribute.parent_element().is_some_and(valid_collection) && empty(attribute, "Columns", false)
}

/// The decoder already established a unique main attribute and group identity.
pub(super) fn additional_columns(attribute: Node<'_, '_>, group: Node<'_, '_>) -> bool {
    attribute.parent_element().is_some_and(valid_collection)
        && group.parent_element().is_some_and(valid_collection)
        && valid_owner(group)
        && !group.children().any(|child| child.is_element())
}

fn empty_items(owner: Node<'_, '_>) -> bool {
    empty(owner, "AutoCommandBar", false)
        && empty(owner, "ContextMenu", false)
        && empty(owner, "ChildItems", true)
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
        Some(collection) if !valid_collection(collection) => Err(()),
        other => Ok(other),
    }
}

fn valid_collection(collection: Node<'_, '_>) -> bool {
    valid_owner(collection)
        && collection
            .attributes()
            .all(|attr| attr.namespace() == Some(XSI) && attr.name() == "nil")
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

    /// rule: CTR.SOURCE.EMPTY-BRANCHES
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

    /// rule: CTR.SOURCE.EMPTY-BRANCHES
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
        let root = document.root_element();
        let mut limits = Vec::new();
        let attributes = super::super::form_info_attributes(root, &mut limits);
        let empty = |name: &str| {
            attributes
                .iter()
                .find(|a| a.name == name)
                .unwrap()
                .known_empty_columns
        };
        assert!(empty("Rows"));
        assert!(!empty("Fake"));
        assert!(!empty("Space"));
        assert!(empty("Tree"));
        assert!(!form(root).unwrap().contains(&NodeKind::Item));
    }

    /// rule: CTR.SOURCE.EMPTY-BRANCHES
    #[test]
    fn empty_branches_require_readable_ancestors() {
        for xml in [
            r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:nil="true"/>"#,
            r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform">broken</Form>"#,
            r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform"><BaseForm/></Form>"#,
        ] {
            assert!(form(parse(xml).root_element()).is_none());
        }
        for body in [
            "<ChildItems>broken</ChildItems>",
            "<x:ChildItems/>",
            "<ChildItems/><ChildItems/>",
            "<ChildItems hidden='true'/>",
            "<ContextMenu><ChildItems/></ContextMenu>",
        ] {
            let xml = format!(r#"<Form xmlns="{FORM}" xmlns:x="urn:other">{body}</Form>"#);
            assert!(!form(parse(&xml).root_element())
                .unwrap()
                .contains(&NodeKind::Item));
        }
    }
}
