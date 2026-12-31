//! Local type replacement for an existing ValueTable data column.
use roxmltree::{Document, Node};

use crate::root::FORM_LOGFORM_NS as FORM;
const CORE: &str = "http://v8.1c.ru/8.1/data/core";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ColumnTypeError {
    Missing(String),
    Invalid(String),
}

fn invalid(message: impl Into<String>) -> ColumnTypeError {
    ColumnTypeError::Invalid(message.into())
}

fn child<'a, 'input>(
    parent: Node<'a, 'input>,
    name: &str,
) -> Result<Node<'a, 'input>, ColumnTypeError> {
    let mut found = parent
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == name);
    let node = found.next().ok_or_else(|| {
        invalid(format!(
            "{name} is absent from the existing form declaration"
        ))
    })?;
    if found.next().is_some() || node.tag_name().namespace() != Some(FORM) {
        return Err(invalid(format!(
            "{name} is duplicated or has an invalid namespace"
        )));
    }
    Ok(node)
}

fn named<'a, 'input>(
    parent: Node<'a, 'input>,
    kind: &str,
    name: &str,
) -> Result<Node<'a, 'input>, ColumnTypeError> {
    let mut found = parent.children().filter(|n| {
        n.is_element() && n.tag_name().name() == kind && n.attribute("name") == Some(name)
    });
    let node = found
        .next()
        .ok_or_else(|| ColumnTypeError::Missing(format!("{kind} `{name}` was not found")))?;
    if found.next().is_some() || node.tag_name().namespace() != Some(FORM) {
        return Err(invalid(format!(
            "{kind} `{name}` is duplicated or has an invalid namespace"
        )));
    }
    Ok(node)
}

fn container<'a, 'input>(
    parent: Node<'a, 'input>,
    name: &str,
) -> Result<Node<'a, 'input>, ColumnTypeError> {
    if !parent
        .children()
        .any(|node| node.is_element() && node.tag_name().name() == name)
    {
        return Err(ColumnTypeError::Missing(format!(
            "{name} contains no declared target"
        )));
    }
    child(parent, name)
}

fn with_namespaces(body: &str, parent: Option<Node<'_, '_>>) -> String {
    let mut opening = String::from("<Type");
    if parent.and_then(|node| node.lookup_namespace_uri(None)) != Some(FORM) {
        opening.push_str(&format!(" xmlns=\"{FORM}\""));
    }
    for (prefix, uri) in crate::codec::form_edit_emitter_namespaces() {
        if body.contains(&format!("{prefix}:"))
            && parent.and_then(|node| node.lookup_namespace_uri(Some(prefix))) != Some(uri)
        {
            opening.push_str(&format!(" xmlns:{prefix}=\"{uri}\""));
        }
    }
    opening.push('>');
    body.replacen("<Type>", &opening, 1)
}

fn emit_body(type_name: &str) -> Result<String, ColumnTypeError> {
    if type_name.trim().is_empty() {
        return Err(invalid("form member type must not be empty"));
    }
    let mut lines = Vec::new();
    crate::codec::emit_form_type(&mut lines, type_name, "").map_err(invalid)?;
    Ok(lines.join("\n"))
}

fn emit(type_name: &str) -> Result<String, ColumnTypeError> {
    Ok(with_namespaces(&emit_body(type_name)?, None))
}

pub(crate) fn validate_type(type_name: &str) -> Result<(), ColumnTypeError> {
    emit(type_name).map(|_| ())
}

fn canonical_qname(node: Node<'_, '_>, value: &str) -> Result<String, ColumnTypeError> {
    let (prefix, local) = value
        .split_once(':')
        .filter(|(prefix, local)| {
            unica_xml_format::names::xml_ncname_is_valid(prefix)
                && unica_xml_format::names::xml_ncname_is_valid(local)
        })
        .ok_or_else(|| invalid("existing column type contains an invalid QName"))?;
    let uri = node
        .lookup_namespace_uri(Some(prefix))
        .ok_or_else(|| invalid("existing column type contains an unbound QName"))?;
    let canonical = crate::codec::form_edit_emitter_namespaces()
        .into_iter()
        .find(|(_, candidate)| *candidate == uri)
        .map(|(prefix, _)| prefix)
        .ok_or_else(|| invalid("existing column type uses an unsupported QName namespace"))?;
    Ok(format!("{canonical}:{local}"))
}

/// Canonical spelling is only for comparing facts. It is never written back
/// over the old declaration merely to normalize its prefixes or whitespace.
fn canonical_node(node: Node<'_, '_>) -> Result<String, ColumnTypeError> {
    if node.tag_name().namespace() != Some(CORE) || node.attributes().len() != 0 {
        return Err(invalid(
            "existing column type has foreign nodes or unsupported attributes",
        ));
    }
    let name = node.tag_name().name();
    let elements: Vec<_> = node.children().filter(Node::is_element).collect();
    let text = unica_xml_format::read::direct_text(node);
    let content = if elements.is_empty() {
        let value = text.trim();
        let value = if matches!(name, "Type" | "TypeSet") {
            canonical_qname(node, value)?
        } else if matches!(name, "Digits" | "FractionDigits" | "Length") {
            value
                .parse::<u32>()
                .map_err(|_| invalid("existing column type has a malformed numeric qualifier"))?
                .to_string()
        } else {
            value.to_string()
        };
        unica_xml_format::text::escape_xml(&value)
    } else {
        if !text.trim().is_empty() {
            return Err(invalid("existing column type has mixed content"));
        }
        elements
            .into_iter()
            .map(canonical_node)
            .collect::<Result<Vec<_>, _>>()?
            .join("")
    };
    Ok(format!("<v8:{name}>{content}</v8:{name}>"))
}

fn canonical_type(node: Node<'_, '_>) -> Result<(String, Vec<String>), ColumnTypeError> {
    if !node.has_tag_name((FORM, "Type"))
        || node.attributes().len() != 0
        || !unica_xml_format::read::direct_text(node).trim().is_empty()
    {
        return Err(invalid("existing column Type has an invalid shape"));
    }
    canonical_type_contents(node)
}

fn canonical_type_contents(node: Node<'_, '_>) -> Result<(String, Vec<String>), ColumnTypeError> {
    let mut last_rank = 0;
    let mut children = Vec::new();
    for item in node.children().filter(Node::is_element) {
        let rank = match item.tag_name().name() {
            "Type" => 0,
            "TypeSet" => 1,
            "TypeId" => 2,
            "NumberQualifiers" => 3,
            "StringQualifiers" => 4,
            "DateQualifiers" => 5,
            _ => {
                return Err(invalid(
                    "existing column type contains an unsupported member",
                ))
            }
        };
        if rank < last_rank {
            return Err(invalid("existing column type has invalid member order"));
        }
        last_rank = rank;
        children.push(canonical_node(item)?);
    }
    if children.is_empty() {
        return Err(invalid("existing column type is empty"));
    }
    let normalized = with_namespaces(&format!("<Type>{}</Type>", children.join("")), None);
    children.sort();
    Ok((normalized, children))
}

/// Type identities used for completion. Storage qualifiers do not change BSL types.
pub(crate) fn completion_attribute_type(attribute: Node<'_, '_>) -> Option<String> {
    let ty = child(attribute, "Type").ok()?;
    if ty.attributes().len() != 0 || !unica_xml_format::read::direct_text(ty).trim().is_empty() {
        return None;
    }
    let mut names = Vec::new();
    for member in ty.children().filter(Node::is_element) {
        if member.tag_name().namespace() != Some(CORE) {
            return None;
        }
        match member.tag_name().name() {
            "NumberQualifiers" | "StringQualifiers" | "DateQualifiers" => continue,
            "Type" | "TypeSet" => {}
            _ => return None,
        }
        if member.attributes().len() != 0 || member.children().any(|child| child.is_element()) {
            return None;
        }
        let qname =
            canonical_qname(member, member.text()?.trim_matches([' ', '\t', '\r', '\n'])).ok()?;
        if member.tag_name().name() == "TypeSet" && !qname.starts_with("cfg:DefinedType.") {
            return None;
        }
        let name = match qname.as_str() {
            "xs:string" => "String",
            "xs:decimal" => "Number",
            "xs:boolean" => "Boolean",
            "xs:dateTime" => "Date",
            "cfg:ValueTree" | "cfg:ValueTable" => return None,
            value => crate::codec::form_type_display_name(value),
        };
        names.push(name.to_owned());
    }
    (!names.is_empty()).then(|| names.join(" | "))
}

fn supported_shape(node: Node<'_, '_>) -> Result<Vec<String>, ColumnTypeError> {
    let (normalized, shape) = canonical_type(node)?;
    let normalized_doc =
        Document::parse(&normalized).map_err(|error| invalid(error.to_string()))?;
    let type_name = crate::codec::form_format_type(normalized_doc.root_element());
    let emitted = emit(&type_name)?;
    let emitted_doc = Document::parse(&emitted).map_err(|error| invalid(error.to_string()))?;
    let (_, emitted_shape) = canonical_type(emitted_doc.root_element())?;
    // An unqualified string reads as "string". Its writer spells out length 0
    // and Variable. Compare all explicit qualifiers, but keep the expanded
    // shape for no-op detection so an unchanged string retains its source bytes.
    let implicit_string = !shape
        .iter()
        .any(|item| item.starts_with("<v8:StringQualifiers>"));
    let comparable = emitted_shape
        .iter()
        .filter(|item| !implicit_string || !item.starts_with("<v8:StringQualifiers>"));
    if !shape.iter().eq(comparable) {
        return Err(invalid("existing form member type cannot be rewritten without losing unsupported content or qualifiers"));
    }
    Ok(emitted_shape)
}

/// Read a TypeDescription from a checked container (including ValueList Settings).
/// Unlike the column writer, reading accepts an explicit empty description.
pub(crate) fn read_type_description(node: Node<'_, '_>) -> Result<Option<String>, ColumnTypeError> {
    if !unica_xml_format::read::direct_text(node).trim().is_empty() {
        return Err(invalid("TypeDescription has mixed content"));
    }
    if !node.children().any(|child| child.is_element()) {
        return Ok(None);
    }
    let (normalized, shape) = canonical_type_contents(node)?;
    let document = Document::parse(&normalized).map_err(|error| invalid(error.to_string()))?;
    let type_name = crate::codec::form_format_type(document.root_element());
    let emitted = emit(&type_name)?;
    let emitted = Document::parse(&emitted).map_err(|error| invalid(error.to_string()))?;
    let (_, mut emitted_shape) = canonical_type(emitted.root_element())?;
    // TypeDescription permits omitted qualifiers. The writer's defaults do
    // not make a source description malformed when its qualifier is implicit.
    for qualifier in [
        "<v8:NumberQualifiers>",
        "<v8:StringQualifiers>",
        "<v8:DateQualifiers>",
    ] {
        if !shape.iter().any(|entry| entry.starts_with(qualifier)) {
            emitted_shape.retain(|entry| !entry.starts_with(qualifier));
        }
    }
    if shape != emitted_shape {
        return Err(invalid(
            "TypeDescription has invalid or unsupported type members or qualifiers",
        ));
    }
    Ok(Some(type_name))
}

/// Share the strict parent-type evidence with read and staged operation admission.
pub(crate) fn observed_parent_type(column: Node<'_, '_>) -> Option<String> {
    let columns = column.parent_element()?;
    let attribute = columns.parent_element()?;
    let attributes = attribute.parent_element()?;
    let root = attributes.parent_element()?;
    if !root.has_tag_name((FORM, "Form"))
        || child(root, "Attributes").ok()? != attributes
        || named(attributes, "Attribute", attribute.attribute("name")?).ok()? != attribute
        || child(attribute, "Columns").ok()? != columns
        || named(columns, "Column", column.attribute("name")?).ok()? != column
    {
        return None;
    }
    // ValueTable is recognised by QName URI, as column.add recognises it:
    // equivalent spellings of one source publish the same parent fact.
    if let Some(value_table) = crate::column_add::observed_value_table_type(attribute) {
        return Some(value_table);
    }
    let type_node = child(attribute, "Type").ok()?;
    supported_shape(type_node).ok()?;
    let (normalized, _) = canonical_type(type_node).ok()?;
    let document = Document::parse(&normalized).ok()?;
    Some(crate::codec::form_format_type(document.root_element()))
}

#[cfg(test)]
fn apply(
    xml: &mut String,
    attribute: &str,
    column: &str,
    type_name: &str,
) -> Result<(), ColumnTypeError> {
    apply_to_member(xml, attribute, Some(column), type_name)
}

pub(crate) fn apply_to_member(
    xml: &mut String,
    attribute: &str,
    column: Option<&str>,
    type_name: &str,
) -> Result<(), ColumnTypeError> {
    let body = emit_body(type_name)?;
    let replacement = with_namespaces(&body, None);
    let replacement_doc =
        Document::parse(&replacement).map_err(|error| invalid(error.to_string()))?;
    let new_shape = supported_shape(replacement_doc.root_element())?;
    let source = xml.trim_start_matches('\u{feff}');
    let offset = xml.len() - source.len();
    let doc = Document::parse(source).map_err(|_| invalid("form is not valid XML"))?;
    let root = doc.root_element();
    if !root.has_tag_name((FORM, "Form")) {
        return Err(invalid("expected a managed form"));
    }
    let attributes = container(root, "Attributes")?;
    let attribute_node = named(attributes, "Attribute", attribute)?;
    let attribute_type = child(attribute_node, "Type")?;
    let old_type = if let Some(column) = column {
        if supported_shape(attribute_type)? != ["<v8:Type>v8:ValueTable</v8:Type>"] {
            return Err(invalid(
                "column type changes require a ValueTable attribute",
            ));
        }
        let columns = crate::codec::form_columns(attribute_node)
            .map_err(|issue| invalid(issue.write_refusal()))?
            .ok_or_else(|| {
                ColumnTypeError::Missing("Columns contains no declared target".into())
            })?;
        child(named(columns, "Column", column)?, "Type")?
    } else {
        attribute_type
    };
    let old_shape = supported_shape(old_type)?;
    if old_shape == new_shape {
        return Ok(());
    }
    if column.is_none()
        && attribute_node.children().any(|child| {
            child.has_tag_name((FORM, "Columns")) && child.children().any(|node| node.is_element())
        })
    {
        return Err(invalid(
            "cannot change the type of an attribute with data columns",
        ));
    }
    let range = old_type.range();
    let eol = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let indent = crate::codec::form_edit_whitespace_indent_at(source, range.start);
    let replacement =
        with_namespaces(&body, old_type.parent_element()).replace('\n', &format!("{eol}{indent}"));
    drop(doc);
    xml.replace_range(range.start + offset..range.end + offset, &replacement);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const OLD: &str = "<Type><v8:TypeSet>cfg:DefinedType.Existing</v8:TypeSet></Type>";

    fn form(value_type: &str) -> String {
        format!("\u{feff}<Form xmlns=\"{FORM}\" xmlns:v8=\"{CORE}\" xmlns:cfg=\"http://v8.1c.ru/8.1/data/enterprise/current-config\"><ChildItems><InputField name=\"Bound\" id=\"7\"><DataPath>Rows.Value</DataPath></InputField></ChildItems>\r\n<Attributes><Attribute name=\"Rows\" id=\"1\"><Type><v8:Type>v8:ValueTable</v8:Type></Type><Columns><Column name=\"Value\" id=\"2\">{value_type}<Title>untouched</Title></Column><Column name=\"Other\" id=\"3\">{OLD}</Column></Columns></Attribute></Attributes></Form>")
    }

    #[test]
    fn read_column_parent_evidence_uses_strict_type_namespace_and_shape() {
        for (replacement, expected) in [
            ("v8:ValueTable", Some("ValueTable")),
            ("v8:ValueTree", Some("ValueTree")),
            ("xs:boolean", None),
        ] {
            let xml = form(OLD).replace("v8:ValueTable", replacement).replace(
                "<Form ",
                "<Form xmlns:xs=\"http://www.w3.org/2001/XMLSchema\" ",
            );
            let attributes = crate::codec::parse_form_attributes_xml(&xml).unwrap();
            if let Some(expected) = expected {
                assert_eq!(
                    attributes[0].columns[0].parent_type.as_deref(),
                    Some(expected)
                );
            } else {
                assert!(attributes[0].columns.is_empty());
            }
        }
        let ambiguous = form(OLD).replace("</Attributes>", "</Attributes><Attributes/>");
        assert!(crate::codec::parse_form_attributes_xml(&ambiguous)
            .unwrap()
            .is_empty());
        for xml in [
            form(OLD).replace(CORE, "urn:foreign"),
            form(OLD).replace("<Columns>", "<Columns xmlns=\"urn:foreign\">"),
            form(OLD).replace("</Columns>", "</Columns><Columns/>"),
            form(OLD).replacen(
                "<v8:Type>v8:ValueTable</v8:Type>",
                "<v8:Type>v8:ValueTable</v8:Type><v8:Unknown/>",
                1,
            ),
        ] {
            let attributes = crate::codec::parse_form_attributes_xml(&xml).unwrap();
            // An unproven ValueTable either hides its columns or gives them no
            // parent evidence; props.set never sees a ValueTable parent.
            assert!(attributes[0]
                .columns
                .iter()
                .all(|column| column.parent_type.is_none()));
        }
    }

    #[test]
    fn changes_attribute_to_document_ref_without_touching_its_id_or_binding() {
        let old = emit("string(10)").unwrap();
        let before = format!(
            r#"<Form xmlns="{FORM}"><ChildItems><InputField name="Field" id="7"><DataPath>Probe</DataPath></InputField></ChildItems><Attributes><Attribute name="Probe" id="3">{old}<SavedData>true</SavedData></Attribute><Attribute name="Other" id="4">{old}</Attribute></Attributes></Form>"#
        );
        let mut after = before.clone();
        apply_to_member(&mut after, "Probe", None, "DocumentRef").unwrap();
        let new = emit("DocumentRef")
            .unwrap()
            .replace(&format!(" xmlns=\"{FORM}\""), "");
        assert!(new.contains("<v8:TypeSet>cfg:DocumentRef</v8:TypeSet>"));
        assert_eq!(after, before.replacen(&old, &new, 1));
    }

    // rule: INV.WIRE.V13-CAN-DICTIONARY
    #[test]
    fn implicit_string_allows_setting_length_and_repeating_the_same_type() {
        let old = "<Type><v8:Type>xs:string</v8:Type></Type>";
        for column in [None, Some("Value")] {
            let mut before = form(old).replace(
                "<Form ",
                r#"<Form xmlns:xs="http://www.w3.org/2001/XMLSchema" "#,
            );
            if column.is_none() {
                before = before.replace(
                    "<Attributes>",
                    &format!(r#"<Attributes><Attribute name="Text" id="4">{old}</Attribute>"#),
                );
            }
            let name = if column.is_some() { "Rows" } else { "Text" };
            let mut after = before.clone();
            apply_to_member(&mut after, name, column, "string").unwrap();
            assert_eq!(after, before);
            apply_to_member(&mut after, name, column, "string(40)").unwrap();
            let expected = before.replacen(
                old,
                &emit_body("string(40)").unwrap().replace('\n', "\r\n"),
                1,
            );
            assert_eq!(after, expected);
            apply_to_member(&mut after, name, column, "string(40)").unwrap();
            assert_eq!(after, expected);
        }
    }

    #[test]
    fn implicit_string_does_not_hide_other_members_or_invalid_qualifiers() {
        let member = "<v8:Type>xs:string</v8:Type>";
        let xml = |extra: &str| {
            form(&format!(
                r#"<Type xmlns:xs="http://www.w3.org/2001/XMLSchema">{member}{extra}</Type>"#
            ))
        };
        let original = xml("<v8:Type>xs:boolean</v8:Type>");
        let mut after = original.clone();
        apply(&mut after, "Rows", "Value", "boolean | string(0)").unwrap();
        assert_eq!(after, original);
        for extra in [
            "<v8:StringQualifiers/>",
            "<v8:StringQualifiers><v8:Unknown/></v8:StringQualifiers>",
            "<v8:Type>xs:decimal</v8:Type>",
        ] {
            let original = xml(extra);
            let mut after = original.clone();
            assert!(matches!(
                apply(&mut after, "Rows", "Value", "string(40)"),
                Err(ColumnTypeError::Invalid(_))
            ));
            assert_eq!(after, original);
        }
    }

    #[test]
    fn writes_native_string_qualifiers_at_the_selected_member_depth() {
        let xs = "http://www.w3.org/2001/XMLSchema";
        let value = "<Type><v8:Type>xs:boolean</v8:Type></Type>";
        for (column, depth) in [(None, 3), (Some("Value"), 5)] {
            let indent = "\t".repeat(depth);
            let fragment = format!("\r\n{indent}{value}\r\n");
            let member = if column.is_none() {
                format!("<Attribute name=\"Rows\">{fragment}</Attribute>")
            } else {
                format!("<Attribute name=\"Rows\"><Type><v8:Type>v8:ValueTable</v8:Type></Type><Columns><Column name=\"Value\">{fragment}</Column></Columns></Attribute>")
            };
            let before = format!("<Form xmlns=\"{FORM}\" xmlns:v8=\"{CORE}\" xmlns:xs=\"{xs}\"><Attributes>{member}</Attributes></Form>");
            let mut edited = before.clone();
            apply_to_member(&mut edited, "Rows", column, "String").unwrap();
            let expected = [
                "<Type>",
                "\t<v8:Type>xs:string</v8:Type>",
                "\t<v8:StringQualifiers>",
                "\t\t<v8:Length>0</v8:Length>",
                "\t\t<v8:AllowedLength>Variable</v8:AllowedLength>",
                "\t</v8:StringQualifiers>",
                "</Type>",
            ]
            .join(&format!("\r\n{indent}"));
            assert_eq!(edited, before.replace(value, &expected));
        }
    }

    #[test]
    fn adds_catalog_reference_without_changing_any_other_bytes() {
        let before = form(OLD);
        let mut after = before.clone();
        apply(
            &mut after,
            "Rows",
            "Value",
            "DefinedType.Existing | CatalogRef.Additional",
        )
        .unwrap();
        let replacement = emit_body("DefinedType.Existing | CatalogRef.Additional")
            .unwrap()
            .replace('\n', "\r\n");
        assert_eq!(after, before.replacen(OLD, &replacement, 1));
        let doc = Document::parse(after.trim_start_matches('\u{feff}')).unwrap();
        let type_node = doc
            .descendants()
            .find(|n| n.has_tag_name((FORM, "Column")) && n.attribute("name") == Some("Value"))
            .unwrap()
            .children()
            .find(|n| n.has_tag_name((FORM, "Type")))
            .unwrap();
        assert_eq!(
            crate::codec::form_format_type(type_node),
            "CatalogRef.Additional | DefinedType.Existing"
        );
    }

    #[test]
    fn equivalent_composition_and_alias_prefixes_are_a_byte_noop() {
        let old = "<Type xmlns:c=\"http://v8.1c.ru/8.1/data/enterprise/current-config\" xmlns:b=\"http://v8.1c.ru/8.1/data/core\"><b:Type>c:CatalogRef.B</b:Type><b:Type>c:CatalogRef.A</b:Type><b:TypeSet>c:DefinedType.Existing</b:TypeSet></Type>";
        let before = form(old);
        let mut after = before.clone();
        apply(
            &mut after,
            "Rows",
            "Value",
            "DefinedType.Existing | CatalogRef.A | CatalogRef.B",
        )
        .unwrap();
        assert_eq!(after, before);
    }

    #[test]
    fn changing_a_type_shadows_conflicting_prefixes_only_inside_the_replacement() {
        let before = form("<Type xmlns:c=\"http://v8.1c.ru/8.1/data/enterprise/current-config\"><v8:TypeSet>c:DefinedType.Existing</v8:TypeSet></Type>").replace("xmlns:cfg=\"http://v8.1c.ru/8.1/data/enterprise/current-config\"", "xmlns:cfg=\"urn:foreign\"");
        let mut after = before.clone();
        apply(
            &mut after,
            "Rows",
            "Value",
            "DefinedType.Existing | CatalogRef.Additional",
        )
        .unwrap();
        let doc = Document::parse(after.trim_start_matches('\u{feff}')).unwrap();
        let added = doc
            .descendants()
            .find(|n| {
                n.has_tag_name((CORE, "Type")) && n.text() == Some("cfg:CatalogRef.Additional")
            })
            .unwrap();
        assert_eq!(
            added.lookup_namespace_uri(Some("cfg")),
            Some("http://v8.1c.ru/8.1/data/enterprise/current-config")
        );
        assert!(after.contains("xmlns:cfg=\"urn:foreign\""));
    }

    #[test]
    fn refuses_damaged_or_unsupported_old_types_without_writing() {
        for old in [
            "<Type/>",
            "<Type><v8:TypeSet>missing:DefinedType.Existing</v8:TypeSet></Type>",
            "<Type xmlns:cfg=\"urn:foreign\"><v8:TypeSet>cfg:DefinedType.Existing</v8:TypeSet></Type>",
            "<Type><v8:Unknown>value</v8:Unknown></Type>",
            "<Type><TypeSet>cfg:DefinedType.Existing</TypeSet></Type>",
            "<Type><v8:TypeSet unexpected=\"true\">cfg:DefinedType.Existing</v8:TypeSet></Type>",
            "<Type><v8:TypeSet>cfg:DefinedType.Existing</v8:TypeSet>unexpected</Type>",
            "<Type><v8:TypeSet>cfg:DefinedType.Existing</v8:TypeSet><v8:TypeSet>cfg:DefinedType.Existing</v8:TypeSet></Type>",
            "<Type xmlns:xs=\"http://www.w3.org/2001/XMLSchema\"><v8:Type>xs:string</v8:Type><v8:StringQualifiers><v8:Length>broken</v8:Length><v8:AllowedLength>Variable</v8:AllowedLength></v8:StringQualifiers></Type>",
            "<Type xmlns:xs=\"http://www.w3.org/2001/XMLSchema\"><v8:Type>xs:string</v8:Type><v8:StringQualifiers><v8:Length>10</v8:Length><v8:AllowedLength>Unknown</v8:AllowedLength></v8:StringQualifiers></Type>",
        ] {
            let before=form(old); let mut after=before.clone();
            assert!(matches!(apply(&mut after,"Rows","Value","CatalogRef.Additional"),Err(ColumnTypeError::Invalid(_))),"{old}");
            assert_eq!(after,before);
        }
    }

    #[test]
    fn qualifier_duplicates_and_unknown_children_cannot_be_silently_discarded() {
        let original = emit("decimal(10,2) | string(20)").unwrap();
        for damaged in [
            original.replace(
                "<v8:Digits>10</v8:Digits>",
                "<v8:Digits>10</v8:Digits><v8:Digits>10</v8:Digits>",
            ),
            original.replace(
                "</v8:StringQualifiers>",
                "<v8:FutureQualifier>true</v8:FutureQualifier></v8:StringQualifiers>",
            ),
            original.replace(
                "<v8:AllowedSign>Any</v8:AllowedSign>",
                "<v8:AllowedSign>Unknown</v8:AllowedSign>",
            ),
        ] {
            assert_ne!(damaged, original);
            let before = form(&damaged);
            let mut after = before.clone();
            assert!(matches!(
                apply(&mut after, "Rows", "Value", "CatalogRef.Additional"),
                Err(ColumnTypeError::Invalid(_))
            ));
            assert_eq!(before, after);
        }
        let before = form(&original);
        let mut after = before.clone();
        apply(&mut after, "Rows", "Value", "string(20) | decimal(10,2)").unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn exact_target_is_required_and_duplicate_declarations_are_invalid() {
        let before = form(OLD);
        for (attribute, column) in [("Absent", "Value"), ("Rows", "Absent")] {
            let mut after = before.clone();
            assert!(matches!(
                apply(&mut after, attribute, column, "CatalogRef.Additional"),
                Err(ColumnTypeError::Missing(_))
            ));
            assert_eq!(after, before);
        }
        for source in [
            before.replace("name=\"Other\"", "name=\"Value\""),
            before.replacen(OLD, &OLD.repeat(2), 1),
            before.replace("v8:ValueTable", "v8:ValueTree"),
        ] {
            let mut after = source.clone();
            assert!(matches!(
                apply(&mut after, "Rows", "Value", "CatalogRef.Additional"),
                Err(ColumnTypeError::Invalid(_))
            ));
            assert_eq!(after, source);
        }
    }

    #[test]
    fn new_type_validation_uses_the_existing_form_type_contract() {
        validate_type("DefinedType.Existing | CatalogRef.Additional").unwrap();
        for value in [
            "",
            "CatalogRef.Additional |",
            "CatalogRef.A | CatalogRef.A",
            "string(2000)",
            "Unknown.Type",
        ] {
            assert!(validate_type(value).is_err(), "{value}");
        }
    }

    #[test]
    fn absent_containers_are_missing_targets_but_duplicate_containers_are_invalid() {
        for before in [
            format!("<Form xmlns=\"{FORM}\"/>"),
            format!("<Form xmlns=\"{FORM}\" xmlns:v8=\"{CORE}\"><Attributes><Attribute name=\"Rows\"><Type><v8:Type>v8:ValueTable</v8:Type></Type></Attribute></Attributes></Form>"),
        ] {
            let mut after=before.clone();
            assert!(matches!(apply(&mut after,"Rows","Value","CatalogRef.Additional"),Err(ColumnTypeError::Missing(_))));
            assert_eq!(after,before);
        }
        for before in [
            form(OLD).replace("</Attributes>", "</Attributes><Attributes/>"),
            form(OLD).replace("</Columns>", "</Columns><Columns/>"),
        ] {
            let mut after = before.clone();
            assert!(matches!(
                apply(&mut after, "Rows", "Value", "CatalogRef.Additional"),
                Err(ColumnTypeError::Invalid(_))
            ));
            assert_eq!(after, before);
        }
    }
}
