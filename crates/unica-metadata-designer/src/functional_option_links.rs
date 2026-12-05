//! Outgoing declarations read from a functional option or parameter descriptor.
// module: private
use crate::info_projection::{
    direct_meta_info_property, direct_text_content, qname_resolves_to, strict_text_leaf_is_valid,
};
use roxmltree::{Document, Node};
use unica_address::address::{NodeKind, QualifiedAddress};
use unica_address::source_target::{MetadataAddress, TargetKind};
use unica_metadata::identifier::is_1c_identifier;
use unica_metadata::read_codec::{FunctionalLinkFacts, FunctionalLinkKind, ReadFinding};

const METADATA: &str = "http://v8.1c.ru/8.3/MDClasses";
const READABLE: &str = "http://v8.1c.ru/8.3/xcf/readable";
const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";

pub(crate) fn read(
    descriptor: &[u8],
    target: &MetadataAddress,
    source_set: &str,
) -> Result<FunctionalLinkFacts, String> {
    let mut segments = target.segments();
    let (Some(kind), Some(name), None) = (segments.next(), segments.next(), segments.next()) else {
        return Err("expected one functional option or parameter owner".into());
    };
    let link_kind =
        FunctionalLinkKind::from_owner(kind).ok_or("not a functional declaration owner")?;
    let text = std::str::from_utf8(descriptor).map_err(|error| error.to_string())?;
    let document =
        Document::parse(text.trim_start_matches('\u{feff}')).map_err(|error| error.to_string())?;
    let root = document.root_element();
    let mut owners = root.children().filter(Node::is_element);
    let owner = owners
        .next()
        .filter(|owner| owner.has_tag_name((METADATA, kind)));
    let (true, Some(owner), None) = (
        root.has_tag_name((METADATA, "MetaDataObject")),
        owner,
        owners.next(),
    ) else {
        return Err(format!(
            "expected one {kind} descriptor in the metadata namespace"
        ));
    };
    let property =
        |parent, key| direct_meta_info_property(parent, kind, key).map_err(|error| error.message);
    let properties = property(owner, "Properties")?.ok_or("missing Properties")?;
    let identity = property(properties, "Name")?.ok_or("missing Name")?;
    if !strict_text_leaf_is_valid(identity) || direct_text_content(identity) != name {
        return Err(format!("{kind} Name does not match its address"));
    }

    let field = link_kind.xml_property();
    let field_path = format!("relations.{}", link_kind.payload_key());
    let mut unreadable = Vec::new();
    let mut damaged = |suffix: &str, message: String| {
        unreadable.push(ReadFinding {
            field: format!("{field_path}{suffix}"),
            message,
        });
    };
    let Some(container) = (match property(properties, field) {
        Ok(node) => node,
        Err(error) => {
            damaged("", error);
            None
        }
    }) else {
        return Ok(FunctionalLinkFacts {
            targets: None,
            unreadable,
        });
    };
    if container.attributes().len() != 0
        || container
            .children()
            .any(|node| node.is_text() && node.text().is_some_and(|text| !text.trim().is_empty()))
    {
        damaged(
            "",
            format!("{field} has unexpected attributes or mixed text"),
        );
        return Ok(FunctionalLinkFacts {
            targets: None,
            unreadable,
        });
    }

    let mut targets = Vec::new();
    let mut entries = 0;
    for (index, node) in container.children().filter(Node::is_element).enumerate() {
        entries += 1;
        match reference(link_kind, node, source_set) {
            Ok(target) => targets.push(target),
            Err(message) => damaged(&format!("[{index}]"), message.into()),
        }
    }
    if entries == 0 && link_kind == FunctionalLinkKind::Use {
        damaged(
            "",
            "Use is empty; a functional-options parameter requires at least one declared use"
                .into(),
        );
    }
    let targets = (!targets.is_empty() || unreadable.is_empty()).then_some(targets);
    Ok(FunctionalLinkFacts {
        targets,
        unreadable,
    })
}

fn reference(
    kind: FunctionalLinkKind,
    node: Node<'_, '_>,
    source_set: &str,
) -> Result<QualifiedAddress, &'static str> {
    match kind {
        FunctionalLinkKind::Content
            if node.has_tag_name((READABLE, "Object")) && strict_text_leaf_is_valid(node) => {}
        FunctionalLinkKind::Use
            if node.has_tag_name((READABLE, "Item"))
                && node.attributes().len() == 1
                && node.attribute((XSI, "type")).is_some_and(|value| {
                    qname_resolves_to(node, value, READABLE, "MDObjectRef")
                })
                && !node.children().any(|child| child.is_element()) => {}
        FunctionalLinkKind::Content => {
            return Err("expected a readable Object containing a metadata address")
        }
        FunctionalLinkKind::Use => {
            return Err("expected a readable Item with MDObjectRef type and a metadata address")
        }
    }
    let raw = direct_text_content(node);
    let target = QualifiedAddress::parse(&format!("{source_set}:{raw}"))
        .map_err(|_| "unsupported functional declaration target")?;
    if target.logical_path() != raw
        || !target
            .segments()
            .iter()
            .all(|part| part.name().is_some_and(is_1c_identifier))
    {
        return Err("expected a named metadata object or member");
    }
    let register_dimension = matches!(target.segments(), [owner, member]
        if matches!(owner.kind(), NodeKind::InformationRegister | NodeKind::AccumulationRegister | NodeKind::AccountingRegister | NodeKind::CalculationRegister)
            && member.kind() == NodeKind::Dimension);
    let supported = match kind {
        FunctionalLinkKind::Content => {
            register_dimension
                || MetadataAddress::parse_logical(&raw)
                    .is_ok_and(|at| at.target_kind() == TargetKind::MetadataObject)
        }
        FunctionalLinkKind::Use => {
            register_dimension
                || matches!(target.segments(), [owner] if owner.kind() == NodeKind::Catalog)
        }
    };
    supported
        .then_some(target)
        .ok_or("unsupported functional declaration target form")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observe(kind: &str, list: &str) -> FunctionalLinkFacts {
        let owner = MetadataAddress::parse_logical(&format!("{kind}.Probe")).unwrap();
        let xml = format!(
            r#"<MetaDataObject xmlns="{METADATA}" xmlns:r="{READABLE}" xmlns:xsi="{XSI}" xmlns:other="urn:foreign"><{kind}><Properties><Name>Probe</Name>{list}</Properties></{kind}></MetaDataObject>"#
        );
        read(xml.as_bytes(), &owner, "main").unwrap()
    }

    /// rule: INV.SOURCE.INCOMPLETE-METADATA-READ
    #[test]
    fn functional_lists_distinguish_empty_missing_and_damaged() {
        assert_eq!(
            observe("FunctionalOption", "<Content/>").targets,
            Some(Vec::new())
        );
        for (kind, list, expected_field) in [
            ("FunctionalOption", "", None),
            (
                "FunctionalOption",
                "<Content/><Content/>",
                Some("relations.functionalOptionContent"),
            ),
            (
                "FunctionalOption",
                "<other:Content/>",
                Some("relations.functionalOptionContent"),
            ),
            ("FunctionalOptionsParameter", "", None),
            (
                "FunctionalOptionsParameter",
                "<Use/>",
                Some("relations.functionalParameterUse"),
            ),
            (
                "FunctionalOptionsParameter",
                "<Use>bad</Use>",
                Some("relations.functionalParameterUse"),
            ),
        ] {
            let facts = observe(kind, list);
            assert_eq!(facts.targets, None, "{kind} {list}");
            assert_eq!(
                facts
                    .unreadable
                    .first()
                    .map(|finding| finding.field.as_str()),
                expected_field
            );
        }
    }

    /// rule: INV.SOURCE.RELATIONS-ANSWER-IN-ONE-BRANCH
    #[test]
    fn functional_lists_keep_exact_member_addresses_and_the_order_of_readable_entries() {
        let content = observe(
            "FunctionalOption",
            r"
<Content>
  <r:Object>InformationRegister.Store.Command.List</r:Object>
  <r:Object>Catalog.Stock</r:Object>
  <r:Object>InformationRegister.Store.Command.List</r:Object>
  <r:Object>Catalog.Stock.ObjectModule</r:Object>
  <other:Object>Catalog.Bad</other:Object>
</Content>",
        );
        assert_eq!(
            content
                .targets
                .unwrap()
                .iter()
                .map(QualifiedAddress::logical_path)
                .collect::<Vec<_>>(),
            [
                "InformationRegister.Store.Command.List",
                "Catalog.Stock",
                "InformationRegister.Store.Command.List"
            ]
        );
        assert_eq!(content.unreadable.len(), 2);

        let usage = observe(
            "FunctionalOptionsParameter",
            r#"
<Use>
  <r:Item xsi:type="r:MDObjectRef">InformationRegister.Store.Dimension.Warehouse</r:Item>
  <r:Item xsi:type="other:MDObjectRef">Catalog.Bad</r:Item>
  <r:Item xsi:type="r:MDObjectRef">Catalog.Stock</r:Item>
  <r:Object>Catalog.Bad</r:Object>
  <r:Item xsi:type="r:MDObjectRef" other:type="extra">Catalog.Bad</r:Item>
  <r:Item xsi:type="r:MDObjectRef">InformationRegister.Store.Command.List</r:Item>
</Use>"#,
        );
        assert_eq!(
            usage
                .targets
                .unwrap()
                .iter()
                .map(QualifiedAddress::logical_path)
                .collect::<Vec<_>>(),
            [
                "InformationRegister.Store.Dimension.Warehouse",
                "Catalog.Stock"
            ]
        );
        assert_eq!(
            usage
                .unreadable
                .iter()
                .map(|finding| finding.field.as_str())
                .collect::<Vec<_>>(),
            [
                "relations.functionalParameterUse[1]",
                "relations.functionalParameterUse[3]",
                "relations.functionalParameterUse[4]",
                "relations.functionalParameterUse[5]"
            ]
        );
    }
}
