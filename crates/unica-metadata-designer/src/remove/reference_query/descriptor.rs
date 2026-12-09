//! UUID references in the Designer's compositions and typed properties.
use super::common_attribute::local_name_in;
use crate::configuration::{CF_HP_NS, CF_MD_NS, CF_XR_NS};
use roxmltree::Node;
use std::collections::BTreeMap;
use unica_source_designer::owner::metadata_artifact_property;
use uuid::Uuid;

const LF_NS: &str = "http://v8.1c.ru/8.3/xcf/logform";
const UI_NS: &str = "http://v8.1c.ru/8.1/data/ui";
const XSI_NS: &str = "http://www.w3.org/2001/XMLSchema-instance";

#[derive(Debug, PartialEq, Eq)]
enum OwnedKind {
    Object,
    FunctionalOption,
    FunctionalOptionsParameter(String),
    StyleItem(String),
    PaletteColor(String),
    Member,
    Command,
    Picture,
    Form(String),
}

#[derive(Default)]
pub struct OwnedRemovalReferences {
    ids: BTreeMap<Uuid, OwnedKind>,
    /// Common commands and pictures have named slots as well as composite IDs.
    interface_object: Option<String>,
}

impl OwnedRemovalReferences {
    pub(super) fn ids(&self) -> impl Iterator<Item = Uuid> + '_ {
        self.ids.keys().copied()
    }

    pub(crate) fn read(
        kind: &str,
        name: &str,
        descriptor: &[u8],
        mut read_form: impl FnMut(&str) -> Result<Vec<u8>, String>,
    ) -> Result<Self, String> {
        let mut result = Self::default();
        let qualified = format!("{kind}.{name}");
        let (_, doc) = unica_xml_format::read::parse_metadata_image(descriptor)?;
        let identity = crate::validation_context::inspect_metadata_document_identity(&doc, &[kind])
            .map_err(|error| format!("the descriptor does not identify {qualified}: {error}"))?;
        if identity.object_name != name {
            return Err(format!("the descriptor does not identify {qualified}"));
        }
        let root_kind = match kind {
            "FunctionalOption" => OwnedKind::FunctionalOption,
            "FunctionalOptionsParameter" => OwnedKind::FunctionalOptionsParameter(name.to_owned()),
            "CommonCommand" => OwnedKind::Command,
            "CommonPicture" => OwnedKind::Picture,
            "StyleItem" => OwnedKind::StyleItem(name.to_owned()),
            "PaletteColor" => OwnedKind::PaletteColor(name.to_owned()),
            _ => OwnedKind::Object,
        };
        if matches!(root_kind, OwnedKind::Command | OwnedKind::Picture) {
            result.interface_object = Some(qualified.clone());
        }
        result.insert(Some(identity.object_uuid), root_kind, &qualified)?;
        let root = doc
            .root_element()
            .children()
            .find(|node| node.has_tag_name((CF_MD_NS, kind)))
            .ok_or_else(|| format!("the descriptor does not identify {qualified}"))?;
        for child in root
            .children()
            .filter(|n| n.has_tag_name((CF_MD_NS, "ChildObjects")))
            .flat_map(|children| children.children())
            .filter(|n| n.is_element() && n.tag_name().namespace() == Some(CF_MD_NS))
        {
            let member = child.tag_name().name();
            let child_kind = match (kind, member) {
                ("FilterCriterion", "Form") => {
                    let form = child
                        .text()
                        .map(str::trim)
                        .filter(|value| unica_metadata::identifier::is_1c_identifier(value))
                        .ok_or_else(|| format!("{qualified} has an invalid form registration"))?;
                    let qualified_form = format!("{qualified}.Form.{form}");
                    let proof = crate::validation_context::inspect_form_metadata_image_identity(
                        &read_form(form)?,
                    )
                    .map_err(|error| {
                        format!("the descriptor does not identify {qualified_form}: {error}")
                    })?;
                    if proof.object_type != "Form" || proof.object_name != form {
                        return Err(format!("the descriptor does not identify {qualified_form}"));
                    }
                    result.insert(
                        Some(proof.object_uuid),
                        OwnedKind::Form(qualified_form.clone()),
                        &qualified_form,
                    )?;
                    continue;
                }
                ("FilterCriterion", "Command") => OwnedKind::Command,
                ("Queue", "Dimension" | "Attribute")
                | ("Sequence", "Dimension")
                | ("IntegrationService", "IntegrationServiceChannel") => OwnedKind::Member,
                _ => continue,
            };
            let child_name = metadata_artifact_property(child, "Name")
                .filter(|value| unica_metadata::identifier::is_1c_identifier(value))
                .ok_or_else(|| format!("{qualified} has an invalid {member} name"))?;
            result.insert(
                child.attribute("uuid").and_then(parse_uuid),
                child_kind,
                &format!("{qualified}.{member}.{child_name}"),
            )?;
        }
        Ok(result)
    }

    fn insert(
        &mut self,
        raw: Option<Uuid>,
        kind: OwnedKind,
        qualified: &str,
    ) -> Result<(), String> {
        let id = raw
            .filter(|id| !id.is_nil())
            .ok_or_else(|| format!("{qualified} has no valid descriptor UUID"))?;
        if self.ids.insert(id, kind).is_some() {
            return Err(format!("{qualified} has a repeated metadata UUID"));
        }
        Ok(())
    }

    fn lookup(&self, text: &str) -> Option<&OwnedKind> {
        parse_uuid(text.trim()).and_then(|id| self.ids.get(&id))
    }

    fn command(&self, text: &str) -> bool {
        self.interface_reference(text, "CommonCommand.", OwnedKind::Command)
    }

    fn interface_reference(&self, text: &str, prefix: &str, kind: OwnedKind) -> bool {
        let value = text.trim();
        self.interface_object
            .as_ref()
            .is_some_and(|name| name.starts_with(prefix) && self.names_interface_object(value))
            || value.strip_prefix("0:").and_then(|id| self.lookup(id)) == Some(&kind)
    }

    fn names_interface_object(&self, value: &str) -> bool {
        self.interface_object
            .as_ref()
            .is_some_and(|name| name == value || value.to_lowercase() == name.to_lowercase())
    }

    pub(crate) fn has_interface_slots(&self) -> bool {
        self.interface_object.is_some()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub(super) fn option_parameter(&self) -> Option<&str> {
        self.ids.values().find_map(|value| match value {
            OwnedKind::FunctionalOptionsParameter(name) => Some(name.as_str()),
            _ => None,
        })
    }

    /// A second descriptor or inline ChildObjects declaration owns the same ID.

    pub(super) fn declared_id(node: Node<'_, '_>) -> Option<Uuid> {
        let id = parse_uuid(node.attribute("uuid")?.trim())?;
        declares_metadata_id(node).then_some(id)
    }
}

fn declares_metadata_id(mut node: Node<'_, '_>) -> bool {
    loop {
        if node.tag_name().namespace() != Some(CF_MD_NS)
            || !node.children().any(|n| {
                n.has_tag_name((CF_MD_NS, "Properties"))
                    && n.children()
                        .any(|name| name.has_tag_name((CF_MD_NS, "Name")))
            })
        {
            return false;
        }
        let Some(parent) = node.parent_element() else {
            return false;
        };
        if parent == node.document().root_element() {
            return parent.has_tag_name((CF_MD_NS, "MetaDataObject"));
        }
        if !parent.has_tag_name((CF_MD_NS, "ChildObjects")) {
            return false;
        }
        let Some(owner) = parent.parent_element() else {
            return false;
        };
        node = owner;
    }
}

impl OwnedRemovalReferences {
    /// Look for arbitrary-case UUID literals, including those following `0:`.
    /// Character references and CDATA take the ordinary parsed path in the caller.

    /// Classify only platform slots that accept an object, command or form UUID.
    pub(super) fn blocks(&self, node: Node<'_, '_>) -> bool {
        self.blocks_slot(node) && (!self.has_interface_slots() || platform_ancestry(node))
    }

    fn blocks_slot(&self, node: Node<'_, '_>) -> bool {
        if self.is_empty() || !node.is_element() {
            return false;
        }
        let parent = node;
        const SCHEMA: &str = "http://v8.1c.ru/8.1/data-composition-system/schema";
        if parent.has_tag_name((SCHEMA, "functionalOptionsParameter"))
            && parent
                .parent_element()
                .is_some_and(|p| p.has_tag_name((SCHEMA, "parameter")))
        {
            return self.option_parameter().is_some_and(|name| {
                super::scalar_text(parent)
                    .is_some_and(|value| unica_metadata::metadata_name_eq(name, value.trim()))
            });
        }
        if self
            .ids
            .first_key_value()
            .is_some_and(|(id, kind)| match kind {
                OwnedKind::StyleItem(name) => {
                    super::style_reference::blocks(node, name, *id, false)
                }
                OwnedKind::PaletteColor(name) => {
                    super::style_reference::blocks(node, name, *id, true)
                }
                _ => false,
            })
        {
            return true;
        }
        if matches!(
            parent.tag_name().namespace(),
            Some(LF_NS | CF_XR_NS | CF_MD_NS | CF_HP_NS)
        ) && has_xsi_type(parent, CF_XR_NS, "MDObjectRef")
        {
            return super::scalar_text(parent).is_some_and(|v| {
                let named = self.names_interface_object(v.trim());
                // Subsystem membership is removed separately, even when its
                // descriptor also holds a picture that blocks the removal.
                (named || self.lookup(&v).is_some()) && !self.lists(parent, &v, named)
            });
        }
        if parent.has_tag_name((CF_XR_NS, "Ref"))
            && parent.parent_element().is_some_and(|container| {
                matches!(
                    container.tag_name().namespace(),
                    Some(CF_MD_NS | LF_NS | CF_HP_NS | CF_XR_NS)
                )
            })
        {
            return super::scalar_text(parent).is_some_and(|v| {
                self.interface_reference(&v, "CommonPicture.", OwnedKind::Picture)
            });
        }
        // Serialized UI pictures in data composition store their reference as
        // a composite ID or as a QName in the UI namespace.
        if let Some(reference) = node.attribute("ref").filter(|_| {
            node.tag_name()
                .namespace()
                .is_some_and(|ns| ns.starts_with("http://v8.1c.ru/"))
                && has_xsi_type(node, UI_NS, "Picture")
        }) {
            return reference.strip_prefix("0:").and_then(|id| self.lookup(id))
                == Some(&OwnedKind::Picture)
                || self
                    .interface_object
                    .as_deref()
                    .and_then(|name| name.strip_prefix("CommonPicture."))
                    .zip(local_name_in(node, reference, UI_NS))
                    .is_some_and(|(name, local)| local.to_lowercase() == name.to_lowercase());
        }
        if parent.has_tag_name((LF_NS, "Item"))
            && parent
                .parent_element()
                .is_some_and(|p| p.has_tag_name((LF_NS, "FunctionalOptions")))
            && parent
                .document()
                .root_element()
                .has_tag_name((LF_NS, "Form"))
        {
            return super::scalar_text(parent)
                .is_some_and(|v| self.lookup(&v) == Some(&OwnedKind::FunctionalOption));
        }
        if parent.tag_name().namespace() == Some(LF_NS)
            && (parent.tag_name().name() == "CommandName"
                || (parent.tag_name().name() == "Command"
                    && parent
                        .parent_element()
                        .is_some_and(|n| n.has_tag_name((LF_NS, "Item")))))
        {
            return super::scalar_text(parent).is_some_and(|v| self.command(&v));
        }
        parent.tag_name().namespace() == Some(CF_MD_NS)
            && parent
                .parent_element()
                .is_some_and(|p| p.has_tag_name((CF_MD_NS, "Properties")))
            && unica_metadata::configuration::FORM_SLOTS
                .iter()
                .any(|(_, slot)| *slot == parent.tag_name().name())
            && super::scalar_text(parent)
                .is_some_and(|v| matches!(self.lookup(&v), Some(OwnedKind::Form(_))))
    }

    /// The caller already identified the file and the surrounding composition rule.
    pub(super) fn lists(&self, entry: Node<'_, '_>, key: &str, named: bool) -> bool {
        if self.is_empty() {
            return named;
        }
        if self.has_interface_slots() && !platform_ancestry(entry) {
            return false;
        }
        let named = if self.has_interface_slots() {
            self.names_interface_object(key.trim())
        } else {
            named
        };
        let root = entry.document().root_element();
        if root.has_tag_name((CF_HP_NS, "Style")) {
            return entry.has_tag_name((CF_HP_NS, "Item"))
                && entry.parent_element() == Some(root)
                && entry.attribute("name") == Some(key)
                && matches!(self.ids.first_key_value(),
                    Some((_,OwnedKind::StyleItem(name))) if key.strip_prefix("StyleItem.") == Some(name.as_str()));
        }
        let child_of = |ns, tag| {
            entry
                .parent_element()
                .is_some_and(|p| p.has_tag_name((ns, tag)))
        };
        if root.has_tag_name((CF_MD_NS, "MetaDataObject")) {
            let properties = entry.parent_element().and_then(|n| n.parent_element());
            let owner = properties
                .filter(|n| n.has_tag_name((CF_MD_NS, "Properties")))
                .and_then(|n| n.parent_element());
            return child_of(CF_MD_NS, "Content")
                && ((entry.has_tag_name((CF_XR_NS, "Item"))
                    && has_xsi_type(entry, CF_XR_NS, "MDObjectRef")
                    && owner.is_some_and(|n| n.has_tag_name((CF_MD_NS, "Subsystem"))))
                    || (entry.has_tag_name((CF_XR_NS, "Object"))
                        && owner.is_some_and(|n| n.has_tag_name((CF_MD_NS, "FunctionalOption")))))
                && (named || self.lookup(key).is_some());
        }
        const RIGHTS_NS: &str = "http://v8.1c.ru/8.2/roles";
        if root.has_tag_name((RIGHTS_NS, "Rights")) {
            return named
                && entry.has_tag_name((RIGHTS_NS, "object"))
                && entry.children().any(|n| {
                    n.has_tag_name((RIGHTS_NS, "name"))
                        && super::scalar_text(n).as_deref() == Some(key)
                });
        }
        if root.has_tag_name((CF_HP_NS, "ExchangePlanContent"))
            && entry.has_tag_name((CF_HP_NS, "Item"))
            && child_of(CF_HP_NS, "ExchangePlanContent")
        {
            return entry
                .children()
                .filter(|n| n.has_tag_name((CF_HP_NS, "Metadata")))
                .filter_map(super::scalar_text)
                .any(|v| v == key && (named || self.lookup(&v).is_some()));
        }
        if root.has_tag_name((CF_HP_NS, "HomePageWorkArea"))
            && entry.has_tag_name((CF_HP_NS, "Item"))
        {
            return ["Column", "LeftColumn", "RightColumn"]
                .iter()
                .any(|col| child_of(CF_HP_NS, col))
                && entry
                    .children()
                    .filter(|n| n.has_tag_name((CF_HP_NS, "Form")))
                    .filter_map(super::scalar_text)
                    .any(|v| {
                        v == key && (named || matches!(self.lookup(&v), Some(OwnedKind::Form(_))))
                    });
        }
        root.has_tag_name((CF_HP_NS, "CommandInterface"))
            && entry.has_tag_name((CF_HP_NS, "Command"))
            && ["CommandsVisibility", "CommandsPlacement", "CommandsOrder"]
                .iter()
                .any(|tag| child_of(CF_HP_NS, tag))
            && entry.attribute("name") == Some(key)
            && entry
                .parent_element()
                .and_then(|container| container.parent_element())
                == Some(root)
            && ((!self.has_interface_slots() && named) || self.command(key))
    }
}

pub(super) fn platform_ancestry(node: Node<'_, '_>) -> bool {
    node.ancestors().filter(Node::is_element).all(|element| {
        element
            .tag_name()
            .namespace()
            .is_some_and(|ns| ns.starts_with("http://v8.1c.ru/"))
    })
}

pub(super) fn parse_uuid(raw: &str) -> Option<Uuid> {
    if raw.len() == 36 {
        Uuid::try_parse(raw).ok()
    } else {
        None
    }
}

pub(super) fn has_xsi_type(node: Node<'_, '_>, namespace: &str, local: &str) -> bool {
    node.attribute((XSI_NS, "type"))
        .and_then(|qname| local_name_in(node, qname, namespace))
        == Some(local)
}
