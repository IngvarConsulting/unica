//! Имена реквизитов и табличных частей объекта из его дескриптора: то, что
//! код модуля объекта видит как свои члены.

use crate::template_catalog::metadata_standard_attribute_names;
use crate::validation::{
    exact_child_name, exact_mdclasses_children, exact_metadata_artifact, optional_mdclasses_child,
    MetadataAdmission,
};
use roxmltree::Node;
use std::collections::HashSet;
use unica_metadata::metadata_name_eq;
use unica_metadata::read_codec::{MetadataTableField, ObjectMemberNames};

/// Реквизиты и табличные части с их реквизитами из дескриптора объекта.
/// Член без имени пропускается.
pub(crate) fn read(descriptor: &[u8]) -> Result<ObjectMemberNames, String> {
    let (_, document) = unica_xml_format::read::parse_metadata_image(descriptor)?;
    let object = exact_metadata_artifact(&document, MetadataAdmission::Read)?;
    let mut members = ObjectMemberNames::default();
    let Some(list) = optional_mdclasses_child(object, "ChildObjects", object.tag_name().name())?
    else {
        return Ok(members);
    };
    let mut names = HashSet::new();
    for attribute in exact_mdclasses_children(list, "Attribute", "object")? {
        if let Some(name) = member_name(attribute, &mut names)? {
            if let Some(ty) = attribute_type(attribute) {
                members.attribute_types.insert(name.clone(), ty);
            }
            members.attributes.push(name);
        }
    }
    for section in exact_mdclasses_children(list, "TabularSection", "object")? {
        let Some(name) = member_name(section, &mut names)? else {
            continue;
        };
        let mut fields = Vec::new();
        if let Some(columns) = optional_mdclasses_child(section, "ChildObjects", "TabularSection")?
        {
            let mut column_names = HashSet::new();
            for column in exact_mdclasses_children(columns, "Attribute", "TabularSection")? {
                if let Some(column_name) = member_name(column, &mut column_names)? {
                    if let Some(ty) = attribute_type(column) {
                        members
                            .tabular_column_types
                            .insert((name.clone(), column_name.clone()), ty);
                    }
                    fields.push(column_name);
                }
            }
        }
        members.tabular_sections.push((name, fields));
    }
    Ok(members)
}

fn member_name(node: Node<'_, '_>, names: &mut HashSet<String>) -> Result<Option<String>, String> {
    let kind = node.tag_name().name();
    let Some(props) = optional_mdclasses_child(node, "Properties", kind)? else {
        return Ok(None);
    };
    let Some(name) = optional_mdclasses_child(props, "Name", kind)? else {
        return Ok(None);
    };
    let name = unica_xml_format::read::direct_text(name).trim().to_owned();
    if name.is_empty() {
        return Ok(None);
    }
    if !names.insert(name.to_lowercase()) {
        return Err(format!("ambiguous {kind} member {name}"));
    }
    Ok(Some(name))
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

fn standard_attribute_russian_name(kind: &str, standard: &str) -> Option<&'static str> {
    Some(match (kind, standard) {
        ("Catalog" | "Document", "Ref") => "Ссылка",
        ("Catalog" | "Document", "DeletionMark") => "ПометкаУдаления",
        ("Catalog", "Code") => "Код",
        ("Catalog", "Description") => "Наименование",
        ("Catalog", "Parent") => "Родитель",
        ("Catalog", "IsFolder") => "ЭтоГруппа",
        ("Catalog", "Owner") => "Владелец",
        ("Catalog", "Predefined") => "Предопределенный",
        ("Catalog", "PredefinedDataName") => "ИмяПредопределенныхДанных",
        ("Document", "Date") => "Дата",
        ("Document", "Posted") => "Проведен",
        ("Document", "Number") => "Номер",
        _ => return None,
    })
}

/// The supported Catalog header reservations apply independently of list visibility.
pub(crate) fn catalog_reserved_standard_attribute_named(name: &str) -> Option<&'static str> {
    const KIND: &str = "Catalog";
    const BILINGUAL: &[&str] = &[
        "Ref", "DeletionMark", "Code", "Description", "Parent", "IsFolder", "Owner",
    ];
    metadata_standard_attribute_names(KIND)
        .iter()
        .copied()
        .find(|standard| {
            // The Designer also reports this canonical name as a duplicate XDTO property.
            if *standard == "PredefinedDataName" {
                return name == *standard;
            }
            BILINGUAL.contains(standard)
                && (metadata_name_eq(name, standard)
                    || standard_attribute_russian_name(KIND, standard)
                        .is_some_and(|alias| metadata_name_eq(name, alias)))
        })
}

/// Columns of the primary table behind an automatic dynamic list. A tabular
/// section and its columns belong to another table.
pub(crate) fn dynamic_list_fields(
    descriptor: &[u8],
    target: &unica_address::source_target::MetadataAddress,
) -> Result<Vec<MetadataTableField>, String> {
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
                fields.push(MetadataTableField {
                    name: exact_child_name(*props, child_kind)?,
                    alias: None,
                    type_name: attribute_type(child),
                });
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
    for &standard in metadata_standard_attribute_names(kind) {
        // Catalog and document fields supported by this projection. Conditional
        // fields depend on the configuration of this particular source table.
        let Some(russian) = standard_attribute_russian_name(kind, standard) else {
            continue;
        };
        let visible = match (kind, standard) {
            ("Catalog", "Code") => enabled_length("CodeLength")?,
            ("Catalog", "Description") => enabled_length("DescriptionLength")?,
            ("Catalog", "Parent") => value("Hierarchical")? == Some("true"),
            ("Catalog", "IsFolder") => {
                value("Hierarchical")? == Some("true")
                    && value("HierarchyType")? == Some("HierarchyFoldersAndItems")
            }
            ("Catalog", "Owner") => has_owners()?,
            ("Document", "Number") => enabled_length("NumberLength")?,
            _ => true,
        };
        if visible {
            fields.push(MetadataTableField {
                name: russian.to_owned(),
                alias: Some(standard.to_owned()),
                type_name: None,
            });
        }
    }
    let mut names = std::collections::HashSet::new();
    for field in &fields {
        for spelling in std::iter::once(&field.name).chain(&field.alias) {
            if !names.insert(spelling.to_lowercase()) {
                return Err(format!("ambiguous dynamic list field {spelling}"));
            }
        }
    }
    Ok(fields)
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
                tabular_column_types: Default::default(),
                attributes: vec!["Article".to_owned()],
                tabular_sections: vec![("Barcodes".to_owned(), vec!["Barcode".to_owned()])],
            })
        );
    }

    #[test]
    fn tabular_section_fields_require_a_unique_mdclasses_declaration() {
        let section = "<TabularSection><Properties><Name>Rows</Name></Properties><ChildObjects><Attribute><Properties><Name>Amount</Name></Properties></Attribute></ChildObjects></TabularSection>";
        let wrap = |children: &str| {
            format!(
                r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:f="urn:foreign" version="2.20"><Document><Properties><Name>Order</Name></Properties>{children}</Document></MetaDataObject>"#
            )
        };
        let members =
            read(wrap(&format!("<ChildObjects>{section}</ChildObjects>")).as_bytes()).unwrap();
        assert_eq!(
            members.tabular_sections,
            [("Rows".to_owned(), vec!["Amount".to_owned()])]
        );

        let outer = format!("<ChildObjects>{section}</ChildObjects>");
        for invalid in [
            format!("{outer}{outer}"),
            outer.replace("TabularSection>", "f:TabularSection>"),
            outer.replace("Attribute>", "f:Attribute>"),
            outer.replace("<Name>Amount</Name>", "<f:Name>Amount</f:Name>"),
            outer.replace("</TabularSection>", "<ChildObjects/></TabularSection>"),
            outer.replace("</Attribute>", "<Properties><Name>Other</Name></Properties></Attribute>"),
            outer.replace("</Attribute>", "</Attribute><Attribute><Properties><Name>amount</Name></Properties></Attribute>"),
            outer.replace("</TabularSection>", "</TabularSection><Attribute><Properties><Name>ROWS</Name></Properties></Attribute>"),
        ] {
            assert!(read(wrap(&invalid).as_bytes()).is_err(), "{invalid}");
        }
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
        assert!(fields
            .iter()
            .any(|field| field.name == "Price" && field.alias.is_none()));
        assert!(fields
            .iter()
            .any(|field| field.name == "Наименование"
                && field.alias.as_deref() == Some("Description")));
        for absent in ["Код", "Родитель", "Rows", "PriceDetail"] {
            assert!(fields.iter().all(|field| field.name != absent), "{absent}");
        }
        assert!(dynamic_list_fields(xml, &target("Catalog.Other")).is_err());
        assert!(dynamic_list_fields(xml, &target("Document.Prices")).is_err());
    }

    /// rule: INV.SOURCE.METADATA-MUTATION-VALIDITY
    #[test]
    fn catalog_addition_reserves_standard_names_before_allocating_ids() {
        use unica_metadata::{
            MetaCollection, MetaDiagnosticCode, MetaEditOperation, MetaElementInput,
        };

        let before = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20">
<Catalog><Properties><Name>Prices</Name><DescriptionLength>0</DescriptionLength></Properties><ChildObjects/></Catalog>
</MetaDataObject>"#;
        let extension = include_str!("../../../tests/fixtures/acceptance/workspace-format/src-ext/Catalogs/ПР_НастройкиВалют.xml");
        for (name, standard) in [
            ("dEsCrIpTiOn", "Description"),
            ("наИМенование", "Description"),
            ("PredefinedDataName", "PredefinedDataName"),
        ] {
            let edit = MetaEditOperation::add(
                MetaCollection::Attributes,
                None,
                vec![MetaElementInput {
                    name: name.into(),
                    ..MetaElementInput::default()
                }],
            )
            .unwrap();
            let mut xml = before.to_string();
            let failure = crate::edit::apply_typed_operations_with_uuid(
                &mut xml,
                std::slice::from_ref(&edit),
                unica_source_contract::SourceSetKind::Configuration,
                "ru",
                &mut || panic!("a reserved name must be refused before allocating a UUID"),
            )
            .unwrap_err();
            assert_eq!(
                failure.diagnostics[0].code,
                MetaDiagnosticCode::AlreadyExists
            );
            assert!(failure.diagnostics[0].message.contains(standard));
            assert_eq!(xml, before);

            let mut xml = extension.to_string();
            let counts = crate::edit::apply_typed_operations_with_uuid(
                &mut xml,
                &[edit],
                unica_source_contract::SourceSetKind::Extension,
                "ru",
                &mut || "11111111-1111-4111-8111-111111111111".into(),
            )
            .unwrap();
            assert_eq!(counts.added, 1);
            assert!(xml.contains(&format!("<Name>{name}</Name>")));
        }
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
