//! UUID references in the Designer's compositions and typed properties.
use crate::configuration::{CF_HP_NS, CF_MD_NS, CF_XR_NS};
use roxmltree::Node;
use std::collections::BTreeMap;
use unica_source_designer::owner::metadata_artifact_property;
use uuid::Uuid;

const LF_NS: &str = "http://v8.1c.ru/8.3/xcf/logform";
const XSI_NS: &str = "http://www.w3.org/2001/XMLSchema-instance";

#[derive(Debug, PartialEq, Eq)]
enum OwnedKind {
    Object,
    Member,
    Command,
    Form(String),
}

#[derive(Default)]
pub struct OwnedRemovalReferences(BTreeMap<Uuid, OwnedKind>);

impl OwnedRemovalReferences {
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
        result.insert(Some(identity.object_uuid), OwnedKind::Object, &qualified)?;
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
        if self.0.insert(id, kind).is_some() {
            return Err(format!("{qualified} has a repeated metadata UUID"));
        }
        Ok(())
    }

    pub(crate) fn fingerprint(&self, key: &mut sha2::Sha256) {
        use sha2::Digest;
        // BTreeMap fixes UUID order. Form registrations include the identity
        // obtained from the separate form descriptor as well as its address.
        for (id, kind) in &self.0 {
            key.update(id.as_bytes());
            match kind {
                OwnedKind::Object => key.update([0]),
                OwnedKind::Member => key.update([1]),
                OwnedKind::Command => key.update([2]),
                OwnedKind::Form(name) => {
                    key.update([3]);
                    key.update((name.len() as u64).to_be_bytes());
                    key.update(name.as_bytes());
                }
            }
        }
    }

    pub(crate) fn forms(&self) -> impl Iterator<Item = (&str, &Uuid)> {
        self.0.iter().filter_map(|(id, kind)| match kind {
            OwnedKind::Form(name) => Some((name.as_str(), id)),
            _ => None,
        })
    }

    fn lookup(&self, text: &str) -> Option<&OwnedKind> {
        parse_uuid(text.trim()).and_then(|id| self.0.get(&id))
    }

    fn command(&self, text: &str) -> bool {
        text.trim()
            .strip_prefix("0:")
            .and_then(|id| self.lookup(id))
            == Some(&OwnedKind::Command)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// A second descriptor or inline ChildObjects declaration owns the same ID.
    pub(crate) fn duplicate_owner(&self, mut node: Node<'_, '_>) -> bool {
        if self.is_empty()
            || !node.is_element()
            || node
                .attribute("uuid")
                .and_then(|id| self.lookup(id))
                .is_none()
        {
            return false;
        }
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

    /// Look for arbitrary-case UUID literals, including those following `0:`.
    /// Character references and CDATA take the ordinary parsed path in the caller.
    pub(super) fn may_mention_uuid(&self, text: &str) -> bool {
        let raw = text.as_bytes();
        !self.0.is_empty()
            && memchr::memchr_iter(b'-', raw).any(|dash| {
                dash.checked_sub(8)
                    .and_then(|start| raw.get(start..start + 36))
                    .and_then(|value| Uuid::try_parse_ascii(value).ok())
                    .is_some_and(|id| self.0.contains_key(&id))
            })
    }

    /// Classify only platform slots that accept an object, command or form UUID.
    pub(super) fn blocks(&self, node: Node<'_, '_>) -> bool {
        if self.0.is_empty() || !node.is_element() {
            return false;
        }
        let parent = node;
        if matches!(
            parent.tag_name().namespace(),
            Some(LF_NS | CF_XR_NS | CF_MD_NS | CF_HP_NS)
        ) && typed_object_ref(parent)
        {
            return super::scalar_text(parent).is_some_and(|v| self.lookup(&v).is_some());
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
        if self.0.is_empty() {
            return named;
        }
        let root = entry.document().root_element();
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
                    && typed_object_ref(entry)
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
            && (named || self.command(key))
    }
}

fn parse_uuid(raw: &str) -> Option<Uuid> {
    if raw.len() == 36 {
        Uuid::try_parse(raw).ok()
    } else {
        None
    }
}

fn typed_object_ref(node: Node<'_, '_>) -> bool {
    node.attribute((XSI_NS, "type")).is_some_and(|qname| {
        let (prefix, local) = qname
            .trim()
            .split_once(':')
            .map_or((None, qname.trim()), |(p, l)| (Some(p), l));
        local == "MDObjectRef" && node.lookup_namespace_uri(prefix) == Some(CF_XR_NS)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remove::{meta_remove_composition, remove_composition_entries};

    #[test]
    fn a_command_uuid_offers_cleanup_in_a_subsystem_and_blocks_in_a_managed_form() {
        let id = "ae8827ac-0a1f-4eb7-8008-cbd39b72df60";
        let owner = "22d85441-80e3-4d98-9031-19bced60897a";
        let mut ids = OwnedRemovalReferences::default();
        ids.insert(
            parse_uuid(id),
            OwnedKind::Command,
            "FilterCriterion.Test.Command.Select",
        )
        .unwrap();
        ids.insert(parse_uuid(owner), OwnedKind::Object, "FilterCriterion.Test")
            .unwrap();
        let item = format!(
            "<Command name=\"0:{}\"><Visibility/></Command>",
            id.to_uppercase()
        );
        let neighbor = format!("<Command name=\"0:{owner}\"><Visibility/></Command>");
        let other = format!("<f:Command xmlns:f=\"urn:foreign\" name=\"0:{id}\"/>");
        let xml = format!("<CommandInterface xmlns=\"{CF_HP_NS}\"><CommandsVisibility>{item}{neighbor}{other}</CommandsVisibility></CommandInterface>");
        let rules = meta_remove_composition(std::path::Path::new(
            "Subsystems/Navigation/Ext/CommandInterface.xml",
        ))
        .unwrap()
        .0;
        let (cleaned, count) =
            remove_composition_entries(&xml, rules, "FilterCriterion.Test", &ids).unwrap();
        assert_eq!(count, 1);
        assert_eq!(cleaned, xml.replace(&item, ""));
        let xml = format!(
            r#"<Form xmlns="{LF_NS}" xmlns:xsi="{XSI_NS}" xmlns:x="{CF_XR_NS}" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:f="urn:foreign">
            <Button><CommandName>0:{id}</CommandName><Parameter xsi:type="xs:string">{owner}</Parameter></Button>
            <CommandInterface><CommandBar><Item><Command>0:{id}</Command></Item></CommandBar></CommandInterface>
            <Button><Parameter xsi:type="x:MDObjectRef">{owner}</Parameter></Button>
            <Button><Parameter xmlns:x="urn:foreign" xsi:type="x:MDObjectRef">{owner}</Parameter></Button>
            <f:Parameter xsi:type="x:MDObjectRef">{owner}</f:Parameter>
            <Button><CommandName>0:{owner}</CommandName></Button>
        </Form>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        assert!(ids.may_mention_uuid(&xml));
        let blocked: Vec<_> = doc
            .descendants()
            .filter(|n| ids.blocks(*n))
            .map(|n| n.tag_name().name())
            .collect();
        assert_eq!(blocked, ["CommandName", "Command", "Parameter"]);
    }

    #[test]
    fn generated_types_and_russian_module_names_identify_their_owner() {
        use crate::remove::{meta_remove_references, meta_remove_searches};
        let body = |kind| {
            format!(
                r#"<MetaDataObject xmlns="{CF_MD_NS}" version="2.22"><{kind}><Properties><Name>Probe</Name></Properties></{kind}></MetaDataObject>"#
            )
        };
        for (kind, dir, forms, russian_type) in [
            (
                "Queue",
                "Queues",
                &["QueueMessage", "QueueManager"][..],
                "ОчередьСообщение",
            ),
            (
                "Sequence",
                "Sequences",
                &["SequenceManager", "SequenceRecord", "SequenceRecordSet"],
                "ПоследовательностьЗапись",
            ),
            (
                "FilterCriterion",
                "FilterCriteria",
                &["FilterCriterionList", "FilterCriterionManager"],
                "КритерийОтбораСписок",
            ),
            (
                "IntegrationService",
                "IntegrationServices",
                &["IntegrationServiceManager"],
                "СервисИнтеграцииМенеджер",
            ),
        ] {
            let (search, bsl) =
                meta_remove_searches(kind, "Probe", dir, body(kind).as_bytes()).unwrap();
            for generated in forms {
                let form = format!("<Form><Type>cfg:{generated}.Probe</Type></Form>");
                assert_eq!(
                    meta_remove_references(
                        "main",
                        std::path::Path::new("CommonForms/Other/Ext/Form.xml"),
                        &form,
                        &search
                    )
                    .len(),
                    1,
                    "{generated}"
                );
            }
            let text =
                format!("Тип(\"{russian_type}.Probe\");\nТип(\"{russian_type}.ProbeArchive\");");
            assert_eq!(
                meta_remove_references(
                    "main",
                    std::path::Path::new("Ext/SessionModule.bsl"),
                    &text,
                    &bsl
                )
                .len(),
                1,
                "{kind}"
            );
        }
    }
}
