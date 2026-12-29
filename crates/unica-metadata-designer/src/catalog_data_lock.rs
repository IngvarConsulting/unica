//! Write and validate the catalog's standard Code in DataLockFields.

use crate::edit::{meta_edit_remove_xml_node_range, typed_diagnostic};
use crate::info_projection::{unique_direct_md_child, MD_CLASSES_NAMESPACE, READABLE_NAMESPACE};
use roxmltree::{Document, Node};
use unica_metadata::{
    metadata_name_eq, MetaDiagnostic, MetaDiagnosticCode, MetaRelationTarget, MetadataFieldKind,
    RelationEditMode,
};
use unica_xml_format::read::{direct_text, parse_metadata_image};

fn catalog_properties<'a, 'input>(document: &'a Document<'input>) -> Option<Node<'a, 'input>> {
    let root = document.root_element();
    if !root.has_tag_name((MD_CLASSES_NAMESPACE, "MetaDataObject")) {
        return None;
    }
    let catalog = unique_direct_md_child(root, "Catalog")?;
    unique_direct_md_child(catalog, "Properties")
}

fn is_code_field(node: Node<'_, '_>, code: &str) -> bool {
    if !node.has_tag_name((READABLE_NAMESPACE, "Field"))
        || node.attributes().len() != 0
        || node.children().any(|child| child.is_element())
    {
        return false;
    }
    let text = direct_text(node);
    let normalized = crate::xml_model::meta_info_normalize_cfg_prefix(text.trim());
    metadata_name_eq(normalized.strip_prefix("cfg:").unwrap_or(&normalized), code)
}

pub(crate) fn edit(
    xml: &mut String,
    mode: RelationEditMode,
    targets: &[MetaRelationTarget],
) -> Result<(), MetaDiagnostic> {
    let invalid = |message| {
        typed_diagnostic(
            MetaDiagnosticCode::InvalidArguments,
            message,
            Some("targets"),
        )
    };
    let [MetaRelationTarget::Field(target)] = targets else {
        return Err(invalid(
            "dataLockFields requires one catalog StandardAttribute.Code",
        ));
    };
    let (source, document) = parse_metadata_image(xml.as_bytes()).map_err(|message| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            message,
            Some("relation"),
        )
    })?;
    let properties = catalog_properties(&document)
        .ok_or_else(|| invalid("dataLockFields requires a local catalog descriptor"))?;
    let name = unique_direct_md_child(properties, "Name")
        .and_then(|node| node.text())
        .map(str::trim)
        .ok_or_else(|| invalid("catalog name is unavailable"))?;
    let owner = format!("Catalog.{name}");
    if target.owner.as_str() != owner
        || target.kind != MetadataFieldKind::StandardAttribute
        || target.name != "Code"
    {
        return Err(invalid(
            "dataLockFields requires this catalog's StandardAttribute.Code",
        ));
    }
    let code = format!("{owner}.StandardAttribute.Code");
    let fields = unique_direct_md_child(properties, "DataLockFields")
        .ok_or_else(|| invalid("the catalog has no DataLockFields property"))?;

    let offset = xml.len() - source.len();
    let entries = fields
        .children()
        .filter(|node| node.is_element())
        .collect::<Vec<_>>();
    let matching = entries
        .iter()
        .filter(|node| is_code_field(**node, &code))
        .collect::<Vec<_>>();
    match mode {
        RelationEditMode::Add => {
            if !matching.is_empty() {
                return Err(typed_diagnostic(
                    MetaDiagnosticCode::AlreadyExists,
                    "data lock field already exists",
                    Some("targets[0]"),
                ));
            }
            let (at, removed, addition) =
                append_code(source, fields, entries.last().copied(), &code);
            xml.replace_range(offset + at..offset + at + removed, &addition);
        }
        RelationEditMode::Remove => {
            if matching.is_empty() {
                return Err(typed_diagnostic(
                    MetaDiagnosticCode::TargetNotFound,
                    "data lock field was not found",
                    Some("targets[0]"),
                ));
            }
            let ranges = matching.iter().map(|node| node.range()).collect::<Vec<_>>();
            for range in ranges.into_iter().rev() {
                meta_edit_remove_xml_node_range(xml, offset + range.start..offset + range.end);
            }
        }
        RelationEditMode::Replace => {
            return Err(invalid("dataLockFields does not support replace"))
        }
    }
    Ok(())
}

fn append_code(
    source: &str,
    fields: Node<'_, '_>,
    last: Option<Node<'_, '_>>,
    code: &str,
) -> (usize, usize, String) {
    use unica_xml_format::text::{escape_xml, form_edit_line_indent_at};

    let context = crate::predefined::FragmentXmlContext::for_node(fields);
    let (prefix, declare) = context.generated_prefix(READABLE_NAMESPACE, "xr");
    let declaration = if declare {
        format!(" xmlns:{prefix}=\"{READABLE_NAMESPACE}\"")
    } else {
        String::new()
    };
    let item = format!(
        "<{prefix}:Field{declaration}>{}</{prefix}:Field>",
        escape_xml(code)
    );
    if let Some(last) = last {
        let indent = form_edit_line_indent_at(source, last.range().start);
        return (last.range().end, 0, format!("\n{indent}{item}"));
    }

    let range = fields.range();
    let fragment = &source[range.clone()];
    if let Some(closing) = fragment.rfind("</") {
        return (range.start + closing, 0, item);
    }
    let tag = fragment[1..]
        .split(|c: char| c.is_whitespace() || c == '/')
        .next()
        .expect("a parsed self-closing property has a tag");
    let indent = form_edit_line_indent_at(source, range.start);
    (
        range.end - 2,
        2,
        format!(">\n{indent}\t{item}\n{indent}</{tag}>"),
    )
}

/// Validate only a changed list/length combination, after all families stage
/// their edits. An old unavailable field does not block unrelated operations.
pub(crate) fn validate_final(before: Option<&[u8]>, after: &[u8]) -> Result<(), &'static str> {
    let state = |bytes: &[u8]| {
        let (_, document) = parse_metadata_image(bytes).ok()?;
        let properties = catalog_properties(&document)?;
        let name = unique_direct_md_child(properties, "Name")?.text()?.trim();
        let code = format!("Catalog.{name}.StandardAttribute.Code");
        let has_code = unique_direct_md_child(properties, "DataLockFields")
            .is_some_and(|fields| fields.children().any(|node| is_code_field(node, &code)));
        let inherited = unique_direct_md_child(properties, "ExtendedConfigurationObject")
            .and_then(|node| node.text())
            .is_some_and(|id| uuid::Uuid::parse_str(id.trim()).is_ok());
        let length = unique_direct_md_child(properties, "CodeLength")
            .filter(|node| {
                !inherited
                    && node.attributes().len() == 0
                    && !node.children().any(|child| child.is_element())
            })
            .and_then(|node| direct_text(node).trim().parse::<u32>().ok());
        Some((has_code, length))
    };
    let Some((true, length)) = state(after) else {
        return Ok(());
    };
    if length.is_some_and(|length| length > 0) || before.and_then(state) == Some((true, length)) {
        return Ok(());
    }
    Err(
        "DataLockFields requires an enabled local StandardAttribute.Code. Use a positive CodeLength or remove Code from the list.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use unica_metadata::MetadataFieldPath;

    fn catalog(length: u32, code_field: &str) -> String {
        format!(
            r#"<MetaDataObject xmlns="{MD_CLASSES_NAMESPACE}" xmlns:readable="{READABLE_NAMESPACE}">
<Catalog><Properties><Name>Codes</Name><CodeLength>{length}</CodeLength>
<DataLockFields>
    <readable:Field>Catalog.Codes.Attribute.Key</readable:Field>
{code_field}</DataLockFields>
</Properties></Catalog></MetaDataObject>"#
        )
    }

    #[test]
    fn legacy_code_spellings_are_one_field_and_removal_preserves_its_neighbors() {
        let target = MetaRelationTarget::Field(
            MetadataFieldPath::parse("Catalog.Codes.StandardAttribute.Code").unwrap(),
        );
        for prefix in ["cfg:", "d12p:"] {
            let code = format!("    <readable:Field>{prefix}Catalog.Codes.StandardAttribute.Code</readable:Field>\n");
            let original = catalog(9, &code);
            let mut xml = original.clone();
            let duplicate = edit(
                &mut xml,
                RelationEditMode::Add,
                std::slice::from_ref(&target),
            )
            .expect_err("the existing spelling already selects Code");
            assert_eq!(duplicate.code, MetaDiagnosticCode::AlreadyExists);
            assert_eq!(xml, original);

            edit(
                &mut xml,
                RelationEditMode::Remove,
                std::slice::from_ref(&target),
            )
            .unwrap();
            assert_eq!(xml, catalog(9, ""));
        }
    }

    /// rule: INV.SOURCE.METADATA-MUTATION-VALIDITY
    #[test]
    fn only_a_changed_catalog_lock_conflict_refuses_the_final_image() {
        let code = "    <readable:Field>Catalog.Codes.StandardAttribute.Code</readable:Field>\n";
        let enabled = catalog(9, code);
        let disabled = catalog(0, "");
        let conflict = catalog(0, code);

        assert!(validate_final(Some(enabled.as_bytes()), conflict.as_bytes()).is_err());
        assert!(validate_final(Some(disabled.as_bytes()), conflict.as_bytes()).is_err());
        assert!(validate_final(Some(conflict.as_bytes()), enabled.as_bytes()).is_ok());
        assert!(validate_final(Some(enabled.as_bytes()), disabled.as_bytes()).is_ok());

        let comment = conflict.replace("<Properties>", "<Properties><!--other edit-->");
        assert!(validate_final(Some(conflict.as_bytes()), comment.as_bytes()).is_ok());
    }
}
