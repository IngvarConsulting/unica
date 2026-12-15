use super::super::scalar_text;
use crate::configuration::{CF_MD_NS, CF_XR_NS};
use roxmltree::{Document, Node};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use unica_metadata::metadata_name_eq;
use uuid::Uuid;

const LF: &str = "http://v8.1c.ru/8.3/xcf/logform";
const CORE: &str = "http://v8.1c.ru/8.1/data/core";
const CFG: &str = "http://v8.1c.ru/8.1/data/enterprise/current-config";

/// AutoUse and per-owner overrides determine whether a common attribute is a field.
pub(crate) struct CommonAttributeScope {
    name: String,
    auto_use: bool,
    named: BTreeMap<String, bool>,
    by_id: BTreeMap<Uuid, bool>,
}

fn one<'a, 'i>(node: Node<'a, 'i>, ns: &str, tag: &str) -> Result<Node<'a, 'i>, String> {
    let mut matches = node.children().filter(|node| node.has_tag_name((ns, tag)));
    matches
        .next()
        .filter(|_| matches.next().is_none())
        .ok_or_else(|| format!("CommonAttribute requires one {tag}"))
}

impl CommonAttributeScope {
    pub(super) fn has_fields(&self) -> bool {
        self.auto_use
            || self.named.values().any(|enabled| *enabled)
            || self.by_id.values().any(|enabled| *enabled)
    }
    pub(super) fn read(name: &str, bytes: &[u8]) -> Result<Self, String> {
        let (_, doc) = unica_xml_format::read::parse_metadata_image(bytes)?;
        let attr = one(doc.root_element(), CF_MD_NS, "CommonAttribute")?;
        let props = one(attr, CF_MD_NS, "Properties")?;
        let auto_use = match scalar_text(one(props, CF_MD_NS, "AutoUse")?).as_deref() {
            Some("Use") => true,
            Some("DontUse") => false,
            _ => return Err("CommonAttribute.AutoUse has an unknown value".into()),
        };
        let mut scope = Self {
            name: name.to_owned(),
            auto_use,
            named: BTreeMap::new(),
            by_id: BTreeMap::new(),
        };
        for item in one(props, CF_MD_NS, "Content")?
            .children()
            .filter(|n| n.is_element())
        {
            if !item.has_tag_name((CF_XR_NS, "Item")) {
                return Err("CommonAttribute.Content has an unknown entry".into());
            }
            let owner = scalar_text(one(item, CF_XR_NS, "Metadata")?)
                .ok_or("empty common attribute content metadata")?;
            let enabled = match scalar_text(one(item, CF_XR_NS, "Use")?).as_deref() {
                Some("Use") => true,
                Some("DontUse") => false,
                Some("Auto") => auto_use,
                _ => return Err("CommonAttribute.Content has an unknown usage".into()),
            };
            let repeated = if let Ok(id) = Uuid::try_parse(owner.trim()) {
                scope.by_id.insert(id, enabled)
            } else {
                let (kind, value) = owner
                    .trim()
                    .split_once('.')
                    .ok_or("invalid common attribute content owner")?;
                if unica_source_designer::layout::metadata_kind(kind).is_none()
                    || !unica_metadata::identifier::is_1c_identifier(value)
                {
                    return Err("invalid common attribute content owner".into());
                }
                scope.named.insert(owner.trim().to_lowercase(), enabled)
            };
            if repeated.is_some() {
                return Err("CommonAttribute.Content contains a repeated owner".into());
            }
        }
        Ok(scope)
    }

    pub(crate) fn applies_to(
        &self,
        owner: &str,
        via: &[String],
        read: &mut dyn FnMut(&Path) -> Result<Vec<u8>, String>,
    ) -> Result<bool, String> {
        let mut owners = BTreeSet::from([owner.to_owned()]);
        for member in via {
            let mut next = BTreeSet::new();
            for owner in owners {
                // Every reference object exposes its own reference as Ref.
                if metadata_name_eq(member, "Ref") || metadata_name_eq(member, "Ссылка") {
                    next.insert(owner);
                    continue;
                }
                let (bytes, _) = owner_image(read, &owner)?;
                let (_, doc) = unica_xml_format::read::parse_metadata_image(&bytes)?;
                let artifact = doc
                    .root_element()
                    .first_element_child()
                    .ok_or("missing metadata owner")?;
                let field = artifact
                    .children()
                    .filter(|n| n.has_tag_name((CF_MD_NS, "ChildObjects")))
                    .flat_map(|n| n.children())
                    .filter(|n| n.has_tag_name((CF_MD_NS, "Attribute")))
                    .filter_map(|n| {
                        n.children()
                            .find(|n| n.has_tag_name((CF_MD_NS, "Properties")))
                    })
                    .find(|p| {
                        p.children().any(|n| {
                            n.has_tag_name((CF_MD_NS, "Name"))
                                && scalar_text(n)
                                    .is_some_and(|name| metadata_name_eq(&name, member))
                        })
                    });
                let Some(props) = field else {
                    return Err(format!(
                        "cannot resolve the data path through {owner}.{member}"
                    ));
                };
                let ty = one(props, CF_MD_NS, "Type")?;
                for qname in ty.children().filter(|n| n.is_element()) {
                    if let Some(owner) = field_owner(qname, props) {
                        next.insert(owner);
                    } else if (!qname.has_tag_name((CORE, "Type"))
                        && !qname.tag_name().name().ends_with("Qualifiers"))
                        || config_type(qname)
                    {
                        return Err(format!("cannot resolve the data type of {owner}.{member}"));
                    }
                }
            }
            owners = next;
        }
        for owner in owners {
            if self.owner_enabled(&owner, read)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn owner_enabled(
        &self,
        owner: &str,
        read: &mut dyn FnMut(&Path) -> Result<Vec<u8>, String>,
    ) -> Result<bool, String> {
        let named = self.named.get(&owner.to_lowercase()).copied();
        let by_id = if self.by_id.is_empty() {
            None
        } else {
            let (_, id) = owner_image(read, owner)?;
            self.by_id.get(&id).copied()
        };
        if named.is_some() && by_id.is_some() {
            return Err(format!(
                "CommonAttribute.Content repeats {owner} by name and UUID"
            ));
        }
        Ok(named.or(by_id).unwrap_or(self.auto_use))
    }

    pub(super) fn form_field_references(
        &self,
        doc: &Document<'_>,
        found: &mut Vec<FieldReference>,
    ) {
        let root = doc.root_element();
        if !root.has_tag_name((LF, "Form")) || !self.has_fields() {
            return;
        }
        let Some(attributes) = root.children().find(|n| n.has_tag_name((LF, "Attributes"))) else {
            return;
        };
        for slot in root.descendants().filter(|n| {
            n.tag_name().namespace() == Some(LF)
                && matches!(
                    n.tag_name().name(),
                    "DataPath"
                        | "TitleDataPath"
                        | "FooterDataPath"
                        | "HeaderDataPath"
                        | "MultipleValueDataPath"
                        | "MultipleValuePresentDataPath"
                        | "RowPictureDataPath"
                        | "MultipleValuePictureDataPath"
                )
        }) {
            let Some(path) = scalar_text(slot) else {
                continue;
            };
            let path = path.trim().trim_start_matches('~');
            let resolved;
            let path = if let Some(items) = path.strip_prefix("Items.") {
                let Some((table, field)) = items.split_once(".CurrentData.") else {
                    continue;
                };
                let Some(binding) = root
                    .descendants()
                    .find(|n| n.has_tag_name((LF, "Table")) && n.attribute("name") == Some(table))
                    .and_then(|n| n.children().find(|n| n.has_tag_name((LF, "DataPath"))))
                    .and_then(scalar_text)
                else {
                    continue;
                };
                resolved = format!("{}.{}", binding.trim().trim_start_matches('~'), field);
                &resolved
            } else {
                path
            };
            let Some((attribute, field)) = path.split_once('.') else {
                continue;
            };
            let segments: Vec<_> = field.split('.').collect();
            if !segments
                .iter()
                .any(|part| metadata_name_eq(part, &self.name))
            {
                continue;
            }
            for mut attribute_node in attributes.children().filter(|n| {
                n.has_tag_name((LF, "Attribute"))
                    && n.attribute("name")
                        .is_some_and(|name| metadata_name_eq(name, attribute))
            }) {
                let mut fields = &segments[..];
                while let Some((column, rest)) = fields.split_first() {
                    let Some(declaration) = attribute_node
                        .children()
                        .filter(|n| n.has_tag_name((LF, "Columns")))
                        .flat_map(|n| n.children())
                        .find(|n| {
                            n.has_tag_name((LF, "Column"))
                                && n.attribute("name")
                                    .is_some_and(|name| metadata_name_eq(name, column))
                        })
                    else {
                        break;
                    };
                    attribute_node = declaration;
                    fields = rest;
                }
                if !fields.iter().any(|s| metadata_name_eq(s, &self.name)) {
                    continue;
                }
                for ty in attribute_node
                    .children()
                    .filter(|n| n.has_tag_name((LF, "Type")))
                    .flat_map(|n| {
                        n.children().filter(|n| {
                            n.has_tag_name((CORE, "Type")) || n.has_tag_name((CORE, "TypeSet"))
                        })
                    })
                {
                    let Some(owner) = field_owner(ty, attribute_node) else {
                        if config_type(ty)
                            && !scalar_text(ty).is_some_and(|value| {
                                local_name_in(ty, &value, CFG) == Some("DynamicList")
                            })
                        {
                            let entry = FieldReference::Unresolved(format!(
                                "cannot resolve {} through {}",
                                slot.tag_name().name(),
                                scalar_text(ty).unwrap_or_default()
                            ));
                            if !found.contains(&entry) {
                                found.push(entry);
                            }
                        }
                        continue;
                    };
                    for (idx, _) in fields
                        .iter()
                        .enumerate()
                        .filter(|(_, part)| metadata_name_eq(part, &self.name))
                    {
                        let entry = FieldReference::Resolved {
                            property: slot.tag_name().name().to_owned(),
                            owner: owner.clone(),
                            via: fields[..idx].iter().map(|p| p.to_string()).collect(),
                        };
                        if !found.contains(&entry) {
                            found.push(entry);
                        }
                    }
                }
            }
        }
    }
}

fn owner_image(
    read: &mut dyn FnMut(&Path) -> Result<Vec<u8>, String>,
    owner: &str,
) -> Result<(Vec<u8>, Uuid), String> {
    let (kind, name) = owner.split_once('.').ok_or("invalid field owner")?;
    let layout = unica_source_designer::layout::metadata_kind(kind).ok_or("unknown field owner")?;
    let path = Path::new(layout.directory).join(format!("{name}.xml"));
    let bytes = read(&path)?;
    let (_, doc) = unica_xml_format::read::parse_metadata_image(&bytes)?;
    let identity = crate::validation_context::inspect_metadata_document_identity(&doc, &[kind])
        .map_err(|err| err.to_string())?;
    if !metadata_name_eq(name, &identity.object_name) {
        return Err(format!("the descriptor does not identify {owner}"));
    }
    Ok((bytes, identity.object_uuid))
}

fn config_type(node: Node<'_, '_>) -> bool {
    scalar_text(node).is_some_and(|value| local_name_in(node, &value, CFG).is_some())
}

fn field_owner(ty: Node<'_, '_>, attribute: Node<'_, '_>) -> Option<String> {
    let qname = scalar_text(ty)?;
    let local = local_name_in(ty, &qname, CFG)?;
    if local == "DynamicList" {
        let settings = attribute
            .children()
            .find(|n| n.has_tag_name((LF, "Settings")))?;
        if settings.children().any(|n| {
            n.has_tag_name((LF, "ManualQuery")) && scalar_text(n).as_deref() == Some("true")
        }) {
            return None;
        }
        let table = settings
            .children()
            .find(|n| n.has_tag_name((LF, "MainTable")))?;
        let name = scalar_text(table)?;
        let (kind, object) = name.trim().split_once('.')?;
        return (unica_source_designer::layout::metadata_kind(kind).is_some()
            && unica_metadata::identifier::is_1c_identifier(object))
        .then(|| name.trim().to_string());
    }
    let (generated, name) = local.split_once('.')?;
    if !unica_metadata::identifier::is_1c_identifier(name) {
        return None;
    }
    unica_source_designer::layout::METADATA_KINDS
        .iter()
        .find(|layout| {
            unica_address::kinds::declared(layout.tag)
                .and_then(|(_, declaration)| declaration.generated_types)
                .is_some_and(|types| {
                    types.iter().any(|(spelling, role)| {
                        *spelling == generated
                            && matches!(
                                *role,
                                "Object" | "Ref" | "Record" | "RecordManager" | "RecordKey"
                            )
                    })
                })
        })
        .map(|layout| format!("{}.{name}", layout.tag))
}

#[derive(PartialEq, Eq)]
pub(super) enum FieldReference {
    Unresolved(String),
    Resolved {
        property: String,
        owner: String,
        via: Vec<String>,
    },
}

pub(super) fn local_name_in<'a>(
    node: Node<'_, '_>,
    qname: &'a str,
    namespace: &str,
) -> Option<&'a str> {
    let qname = qname.trim();
    let (prefix, local) = qname
        .split_once(':')
        .map_or((None, qname), |(p, l)| (Some(p), l));
    (node.lookup_namespace_uri(prefix) == Some(namespace)).then_some(local)
}
