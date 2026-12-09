//! Имена реквизитов и табличных частей объекта из его дескриптора: то, что
//! код модуля объекта видит как свои члены.

use roxmltree::Node;
use unica_metadata::read_codec::ObjectMemberNames;

/// Реквизиты и табличные части с их реквизитами из `ChildObjects` первого
/// объекта дескриптора. Член без имени пропускается.
pub(crate) fn read(descriptor: &[u8]) -> Result<ObjectMemberNames, String> {
    let (_, document) = unica_xml_format::read::parse_metadata_image(descriptor)?;
    let object = document
        .root_element()
        .children()
        .find(Node::is_element)
        .ok_or_else(|| "metadata descriptor has no object".to_owned())?;
    let mut members = ObjectMemberNames::default();
    for attribute in children(object, "Attribute") {
        let Some(name) = name(attribute) else {
            continue;
        };
        if let Some(ty) = attribute_type(attribute) {
            members.attribute_types.insert(name.clone(), ty);
        }
        members.attributes.push(name);
    }
    Ok(ObjectMemberNames {
        tabular_sections: children(object, "TabularSection")
            .into_iter()
            .filter_map(|section| {
                Some((
                    name(section)?,
                    children(section, "Attribute")
                        .into_iter()
                        .filter_map(name)
                        .collect(),
                ))
            })
            .collect(),
        ..members
    })
}

fn attribute_type(attribute: Node<'_, '_>) -> Option<String> {
    use unica_metadata::ObservedMetadataTypeVariant as Variant;
    let properties = attribute
        .children()
        .find(|child| child.has_tag_name("Properties"))?;
    let ty = crate::info_projection::parse_observed_metadata_type_node(properties).ok()?;
    let variants = ty
        .variants
        .iter()
        .map(|variant| {
            Some(match variant {
                Variant::String { .. } => "String".to_owned(),
                Variant::Number { .. } => "Number".to_owned(),
                Variant::Boolean => "Boolean".to_owned(),
                Variant::Date { .. } => "Date".to_owned(),
                Variant::BinaryData { .. } => "BinaryData".to_owned(),
                Variant::ValueStorage => "ValueStorage".to_owned(),
                Variant::FixedStructure => "FixedStructure".to_owned(),
                Variant::Uuid => "UUID".to_owned(),
                Variant::Reference { metadata_path }
                | Variant::Object { metadata_path }
                | Variant::RecordSet { metadata_path } => {
                    let (kind, name) = metadata_path.as_str().split_once('.')?;
                    let suffix = match variant {
                        Variant::Reference { .. } => "Ref",
                        Variant::Object { .. } => "Object",
                        _ => "RecordSet",
                    };
                    format!("{kind}{suffix}.{name}")
                }
                Variant::DefinedType { metadata_path }
                | Variant::CharacteristicTypes { metadata_path } => {
                    metadata_path.as_str().to_owned()
                }
                Variant::ReferenceFamily { type_name, .. } => type_name.clone(),
                Variant::TypeId { .. } => return None,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(variants.join(", "))
}

/// Columns of the primary table behind an automatic dynamic list. A tabular
/// section and its columns belong to another table.
pub(crate) fn dynamic_list_fields(
    descriptor: &[u8],
    target: &unica_address::source_target::MetadataAddress,
) -> Result<Vec<(String, Option<String>)>, String> {
    use crate::validation::{
        exact_child_name, exact_mdclasses_children, exact_metadata_artifact,
        optional_mdclasses_child, MetadataAdmission,
    };

    let (_, doc) = unica_xml_format::read::parse_metadata_image(descriptor)?;
    let object = exact_metadata_artifact(&doc, MetadataAdmission::Read)?;
    let kind = object.tag_name().name();
    let props = exact_mdclasses_children(object, "Properties", kind)?;
    let [props] = props.as_slice() else {
        return Err(format!("{kind}: expected one Properties element"));
    };
    let name = exact_child_name(*props, kind)?;
    if format!("{kind}.{name}") != target.as_str() {
        return Err(format!("dynamic list table does not match {target:?}"));
    }
    let mut fields = Vec::new();
    if let Some(list) = optional_mdclasses_child(object, "ChildObjects", kind)? {
        for child_kind in ["Attribute", "Dimension", "Resource"] {
            for child in exact_mdclasses_children(list, child_kind, kind)? {
                let props = exact_mdclasses_children(child, "Properties", child_kind)?;
                let [props] = props.as_slice() else {
                    return Err(format!("{child_kind}: expected one Properties element"));
                };
                fields.push((exact_child_name(*props, child_kind)?, None));
            }
        }
    }
    let property = |key| optional_mdclasses_child(*props, key, kind);
    let value = |key| property(key).map(|node| node.and_then(|n| n.text()));
    let enabled_length = |key| {
        value(key).map(|text| {
            text.and_then(|length| length.parse::<u32>().ok())
                .is_some_and(|n| n > 0)
        })
    };
    let has_owners = || {
        property("Owners").map(|node| {
            node.is_some_and(|owners| owners.children().any(|child| child.is_element()))
        })
    };
    for &standard in crate::template_catalog::metadata_standard_attribute_names(kind) {
        // Catalog and document fields supported by this projection. Conditional
        // fields depend on the configuration of this particular source table.
        let russian = match (kind, standard) {
            ("Catalog" | "Document", "Ref") => "Ссылка",
            ("Catalog" | "Document", "DeletionMark") => "ПометкаУдаления",
            ("Catalog", "Code") if enabled_length("CodeLength")? => "Код",
            ("Catalog", "Description") if enabled_length("DescriptionLength")? => "Наименование",
            ("Catalog", "Parent") if value("Hierarchical")? == Some("true") => "Родитель",
            ("Catalog", "IsFolder")
                if value("Hierarchical")? == Some("true")
                    && value("HierarchyType")? == Some("HierarchyFoldersAndItems") =>
            {
                "ЭтоГруппа"
            }
            ("Catalog", "Owner") if has_owners()? => "Владелец",
            ("Catalog", "Predefined") => "Предопределенный",
            ("Catalog", "PredefinedDataName") => "ИмяПредопределенныхДанных",
            ("Document", "Date") => "Дата",
            ("Document", "Posted") => "Проведен",
            ("Document", "Number") if enabled_length("NumberLength")? => "Номер",
            _ => continue,
        };
        fields.push((russian.to_owned(), Some(standard.to_owned())));
    }
    let mut names = std::collections::HashSet::new();
    for (name, alias) in &fields {
        for spelling in std::iter::once(name).chain(alias) {
            if !names.insert(spelling.to_lowercase()) {
                return Err(format!("ambiguous dynamic list field {spelling}"));
            }
        }
    }
    Ok(fields)
}

/// The `kind` elements in a node's `ChildObjects`.
fn children<'a, 'input>(node: Node<'a, 'input>, kind: &'static str) -> Vec<Node<'a, 'input>> {
    node.children()
        .find(|child| child.has_tag_name("ChildObjects"))
        .into_iter()
        .flat_map(|list| list.children().filter(|child| child.has_tag_name(kind)))
        .collect()
}

/// The `Properties/Name` of a child object.
fn name(node: Node<'_, '_>) -> Option<String> {
    node.children()
        .find(|child| child.has_tag_name("Properties"))?
        .children()
        .find(|child| child.has_tag_name("Name"))?
        .text()
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_object_descriptor_gives_its_attributes_and_sections_with_columns() {
        let descriptor = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Catalog uuid="1"><Properties><Name>Items</Name></Properties><ChildObjects><Attribute uuid="2"><Properties><Name>Article</Name></Properties></Attribute><TabularSection uuid="3"><Properties><Name>Barcodes</Name></Properties><ChildObjects><Attribute uuid="4"><Properties><Name>Barcode</Name></Properties></Attribute></ChildObjects></TabularSection></ChildObjects></Catalog></MetaDataObject>"#;
        assert_eq!(
            read(descriptor.as_bytes()),
            Ok(ObjectMemberNames {
                attribute_types: Default::default(),
                attributes: vec!["Article".to_owned()],
                tabular_sections: vec![("Barcodes".to_owned(), vec!["Barcode".to_owned()])],
            })
        );
    }

    #[test]
    fn dynamic_list_uses_the_registered_catalog_and_its_enabled_columns() {
        let xml = br#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20">
          <Catalog><Properties><Name>Prices</Name><CodeLength>0</CodeLength>
          <DescriptionLength>80</DescriptionLength><Hierarchical>false</Hierarchical>
          </Properties><ChildObjects><Attribute><Properties><Name>Price</Name></Properties></Attribute>
          <TabularSection><Properties><Name>Rows</Name></Properties><ChildObjects><Attribute>
          <Properties><Name>PriceDetail</Name></Properties></Attribute></ChildObjects></TabularSection>
          </ChildObjects></Catalog></MetaDataObject>"#;
        let target =
            |path| unica_address::source_target::MetadataAddress::parse_logical(path).unwrap();
        let fields = dynamic_list_fields(xml, &target("Catalog.Prices")).unwrap();
        assert!(fields.contains(&("Price".into(), None)));
        assert!(fields.contains(&("Наименование".into(), Some("Description".into()))));
        for absent in ["Код", "Родитель", "Rows", "PriceDetail"] {
            assert!(fields.iter().all(|(name, _)| name != absent), "{absent}");
        }
        assert!(dynamic_list_fields(xml, &target("Catalog.Other")).is_err());
        assert!(dynamic_list_fields(xml, &target("Document.Prices")).is_err());
    }

    #[test]
    fn dynamic_list_rejects_ambiguous_source_columns() {
        let target =
            unica_address::source_target::MetadataAddress::parse_logical("Catalog.Prices").unwrap();
        let field =
            |name| format!("<Attribute><Properties><Name>{name}</Name></Properties></Attribute>");
        let first = field("Price");
        for (properties, children) in [
            (
                "",
                format!(
                    "<ChildObjects>{first}</ChildObjects><ChildObjects>{}</ChildObjects>",
                    field("Amount")
                ),
            ),
            (
                "",
                format!("<ChildObjects>{first}{}</ChildObjects>", field("PRICE")),
            ),
            ("", format!("<ChildObjects>{}</ChildObjects>", field("Ref"))),
            (
                "<CodeLength>0</CodeLength><CodeLength>10</CodeLength>",
                String::new(),
            ),
            ("<Owners/><Owners/>", String::new()),
        ] {
            let xml = format!(
                r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Catalog><Properties><Name>Prices</Name>{properties}</Properties>{children}</Catalog></MetaDataObject>"#
            );
            assert!(
                dynamic_list_fields(xml.as_bytes(), &target).is_err(),
                "{xml}"
            );
        }
    }

    #[test]
    fn a_descriptor_that_is_no_xml_or_has_no_object_is_refused() {
        assert!(read(b"not xml").is_err());
        assert!(read(br#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses"/>"#).is_err());
    }
}
