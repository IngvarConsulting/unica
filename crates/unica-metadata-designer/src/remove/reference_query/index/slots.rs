//! Non-qualified reference spellings of the Designer XML reader.
use super::super::common_attribute::local_name_in;
use super::super::descriptor::OwnedRemovalReferences;
use super::super::descriptor::{has_xsi_type, parse_uuid, platform_ancestry};
use super::super::scalar_text;
use super::super::style_reference::{self, StyleReference};
use super::Target;
use crate::configuration::{CF_HP_NS, CF_MD_NS, CF_XR_NS};
use roxmltree::Node;
use std::collections::HashSet;

const LF: &str = "http://v8.1c.ru/8.3/xcf/logform";
const UI: &str = "http://v8.1c.ru/8.1/data/ui";
const DCS: &str = "http://v8.1c.ru/8.1/data-composition-system/schema";

fn record_id(value: &str, targets: &mut HashSet<Target>) {
    if let Some(id) = parse_uuid(value.trim()) {
        targets.insert(Target::Id(id));
    }
}

pub(super) fn xml_targets(node: Node<'_, '_>, targets: &mut HashSet<Target>) {
    if let Some(id) = OwnedRemovalReferences::declared_id(node) {
        targets.insert(Target::Id(id));
    }
    style_reference::read(node, |palette, value| {
        let kind = if palette { "PaletteColor" } else { "StyleItem" };
        targets.insert(match value {
            StyleReference::Id(id) => Target::Id(id),
            StyleReference::Name(name) => Target::Name(kind, name.to_lowercase()),
        });
    });
    let parent = node.parent_element();
    let child_of = |ns, tag| parent.is_some_and(|p| p.has_tag_name((ns, tag)));
    let root = node.document().root_element();
    let ns = node.tag_name().namespace();
    let typed = matches!(ns, Some(LF | CF_XR_NS | CF_MD_NS | CF_HP_NS))
        && has_xsi_type(node, CF_XR_NS, "MDObjectRef");
    let option_content = node.has_tag_name((CF_XR_NS, "Object"))
        && child_of(CF_MD_NS, "Content")
        && parent.and_then(|p| p.parent_element()).is_some_and(|p| {
            p.has_tag_name((CF_MD_NS, "Properties"))
                && p.parent_element()
                    .is_some_and(|owner| owner.has_tag_name((CF_MD_NS, "FunctionalOption")))
        })
        && root.has_tag_name((CF_MD_NS, "MetaDataObject"));
    let option_item = node.has_tag_name((LF, "Item"))
        && child_of(LF, "FunctionalOptions")
        && root.has_tag_name((LF, "Form"));
    let exchange_item = node.has_tag_name((CF_HP_NS, "Metadata"))
        && child_of(CF_HP_NS, "Item")
        && parent
            .and_then(|p| p.parent_element())
            .is_some_and(|p| p.has_tag_name((CF_HP_NS, "ExchangePlanContent")))
        && root.has_tag_name((CF_HP_NS, "ExchangePlanContent"));
    if typed || option_content || option_item || exchange_item {
        if let Some(value) = scalar_text(node) {
            record_id(&value, targets);
        }
    }
    if node.has_tag_name((DCS, "functionalOptionsParameter")) && child_of(DCS, "parameter") {
        if let Some(value) = scalar_text(node) {
            targets.insert(Target::Name(
                "FunctionalOptionsParameter",
                value.trim().to_lowercase(),
            ));
        }
    }
    let command = node.has_tag_name((LF, "CommandName"))
        || node.has_tag_name((LF, "Command")) && child_of(LF, "Item");
    let picture = node.has_tag_name((CF_XR_NS, "Ref"))
        && parent.is_some_and(|p| {
            matches!(
                p.tag_name().namespace(),
                Some(CF_MD_NS | LF | CF_HP_NS | CF_XR_NS)
            )
        });
    if (command || picture) && platform_ancestry(node) {
        if let Some(value) = scalar_text(node) {
            if let Some(id) = value.trim().strip_prefix("0:") {
                record_id(id, targets);
            }
        }
    }
    if node.has_tag_name((CF_HP_NS, "Command"))
        && ["CommandsVisibility", "CommandsPlacement", "CommandsOrder"]
            .iter()
            .any(|tag| child_of(CF_HP_NS, tag))
        && parent.and_then(|p| p.parent_element()) == Some(root)
        && root.has_tag_name((CF_HP_NS, "CommandInterface"))
    {
        if let Some(id) = node
            .attribute("name")
            .and_then(|v| v.trim().strip_prefix("0:"))
        {
            record_id(id, targets);
        }
    }
    if let Some(value) = node
        .attribute("ref")
        .filter(|_| has_xsi_type(node, UI, "Picture") && platform_ancestry(node))
    {
        if let Some(id) = value.strip_prefix("0:") {
            record_id(id, targets);
        } else if let Some(name) = local_name_in(node, value, UI) {
            targets.insert(Target::Name("CommonPicture", name.to_lowercase()));
        }
    }
}
