//! Facts used for linking code across registered Platform XML owners.
use crate::xml_model::MD_CLASSES_NS;
use unica_metadata::MetadataKind;

fn unique_child<'a, 'i>(
    node: roxmltree::Node<'a, 'i>,
    tag: &str,
) -> Option<roxmltree::Node<'a, 'i>> {
    let mut matches = node
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == tag);
    let child = matches.next()?;
    (matches.next().is_none() && child.tag_name().namespace() == Some(MD_CLASSES_NS))
        .then_some(child)
}

fn leaf<'a, 'i>(node: roxmltree::Node<'a, 'i>, tag: &str) -> Option<&'a str> {
    let child = unique_child(node, tag)?;
    (child.attributes().len() == 0 && child.children().count() == 1)
        .then(|| child.text())?
        .map(str::trim)
}

/// Missing, malformed and duplicated mapping flags never authorize name mapping.
pub fn maps_by_name(bytes: &[u8]) -> bool {
    let Ok((_, doc)) = unica_xml_format::read::parse_metadata_image(bytes) else {
        return false;
    };
    unique_child(doc.root_element(), "Configuration")
        .and_then(|obj| unique_child(obj, "Properties"))
        .is_some_and(|props| {
            leaf(props, "KeepMappingToExtendedConfigurationObjectsByIDs") == Some("false")
                && leaf(props, "ConfigurationExtensionPurpose")
                    .is_some_and(|p| matches!(p, "Customization" | "Patch" | "AddOn"))
        })
}

pub struct ModuleOwner {
    pub uuid: uuid::Uuid,
    pub parent: Option<uuid::Uuid>,
    pub adopted: bool,
}

pub fn module_owner(bytes: &[u8], kind: MetadataKind, name: &str) -> Option<ModuleOwner> {
    let (_, doc) = unica_xml_format::read::parse_metadata_image(bytes).ok()?;
    let obj = unique_child(doc.root_element(), kind.as_str())?;
    let uuid = uuid::Uuid::parse_str(obj.attribute("uuid")?)
        .ok()
        .filter(|id| !id.is_nil())?;
    let props = unique_child(obj, "Properties")?;
    if leaf(props, "Name")? != name {
        return None;
    }
    let observe =
        |field| crate::info_projection::observe_meta_borrowing_property(props, kind, field).ok();
    let parent = observe("ExtendedConfigurationObject")?
        .map(|s| uuid::Uuid::parse_str(&s))
        .transpose()
        .ok()?;
    let belonging = observe("ObjectBelonging")?;
    if parent.is_some() && belonging.as_deref() == Some("Own") {
        return None;
    }
    Some(ModuleOwner {
        uuid,
        parent,
        adopted: belonging.as_deref() == Some("Adopted") || parent.is_some(),
    })
}

/// Count every claim before filtering by type. An incompatible second claimant
/// is still a collision. A malformed descriptor cannot prove absence.
pub fn generated_sources(
    bytes: &[u8],
    kind: &str,
    name: &str,
) -> Option<Vec<(uuid::Uuid, Option<unica_metadata::MetaEventSource>)>> {
    const XR: &str = "http://v8.1c.ru/8.3/xcf/readable";
    let (_, doc) = unica_xml_format::read::parse_metadata_image(bytes).ok()?;
    let owner = unique_child(doc.root_element(), kind)?;
    let internal = unique_child(owner, "InternalInfo");
    let named = unique_child(owner, "Properties").and_then(|p| leaf(p, "Name")) == Some(name);
    let mut claims = Vec::new();
    for ty in owner
        .descendants()
        .filter(|node| node.has_tag_name((XR, "GeneratedType")))
    {
        let mut matches = ty.children().filter(|n| n.has_tag_name((XR, "TypeId")));
        let token = matches.next()?;
        if matches.next().is_some() || token.children().count() != 1 {
            return None;
        }
        let id = uuid::Uuid::parse_str(token.text()?.trim()).ok()?;
        if id.is_nil() {
            return None;
        }
        let source = ty
            .attribute("name")
            .and_then(|g| crate::xml_model::parse_event_source_generated("Type", g, g).ok())
            .filter(|s| {
                s.metadata_path()
                    .is_some_and(|path| path.as_str() == format!("{kind}.{name}"))
            })
            .filter(|_| named && internal.is_some() && ty.parent() == internal);
        claims.push((id, source));
    }
    Some(claims)
}

pub fn is_extended(bytes: &[u8], property: &str) -> bool {
    let Ok((_, doc)) = unica_xml_format::read::parse_metadata_image(bytes) else {
        return false;
    };
    let Some(owner) = doc.root_element().children().find(|n| n.is_element()) else {
        return false;
    };
    unique_child(owner, "InternalInfo")
        .and_then(|node| crate::property_states::read_property_states(node).ok())
        .is_some_and(|states| states.get(property) == Some(&"Extended"))
}
