//! CodeLength and the standard Code field of a Catalog's text input.

use crate::decode::{MetadataPlanKind, MetadataPlanOperation};
use crate::validation_context::READABLE_NS;
use crate::xml_model::MD_CLASSES_NS;
use roxmltree::{Document, Node};
use std::collections::BTreeMap;
use std::path::Path;
use unica_address::source_target::MetadataAddress;
use unica_metadata::{MetaEditOperation, MetaPropertyKey, MetadataFieldKind, MetadataFieldPath};
use unica_source_contract::proposal::{ApplyPlanError, ApplyPlanErrorKind, ApplyProposal};
use unica_xml_format::read::{child_element_in_namespace, direct_text, parse_metadata_image};

pub(crate) fn disabled_code_input_field(properties: Node<'_, '_>, name: &str) -> Option<String> {
    let mut lengths = properties
        .children()
        .filter(|node| node.has_tag_name((MD_CLASSES_NS, "CodeLength")));
    let length = lengths.next()?;
    let zero = lengths.next().is_none()
        && length.attributes().len() == 0
        && !length.children().any(|node| node.is_element())
        && direct_text(length).trim().parse::<u64>() == Ok(0);

    if !zero {
        return None;
    }
    input_fields(properties).map(direct_text).find(|value| {
        MetadataFieldPath::parse(value.trim()).is_ok_and(|field| {
            field.kind == MetadataFieldKind::StandardAttribute
                && field.name == "Code"
                && catalog_name(&field.owner) == Some(name)
        })
    })
}

fn input_fields<'a, 'input>(
    properties: Node<'a, 'input>,
) -> impl Iterator<Item = Node<'a, 'input>> + use<'a, 'input> {
    child_element_in_namespace(properties, "InputByString", MD_CLASSES_NS)
        .into_iter()
        .flat_map(|input| input.children())
        .filter(|node| {
            node.has_tag_name((READABLE_NS, "Field"))
                && !node.children().any(|child| child.is_element())
        })
}

fn catalog_properties<'a, 'input>(document: &'a Document<'input>) -> Option<Node<'a, 'input>> {
    let object = child_element_in_namespace(document.root_element(), "Catalog", MD_CLASSES_NS)?;
    child_element_in_namespace(object, "Properties", MD_CLASSES_NS)
}

fn catalog_name(target: &MetadataAddress) -> Option<&str> {
    let mut segments = target.segments();
    match (segments.next(), segments.next(), segments.next()) {
        (Some("Catalog"), Some(name), None) => Some(name),
        _ => None,
    }
}

/// A batch can edit both the length and the input fields in either order.
/// Check the final image only for catalogs whose CodeLength the request edits.
pub fn validate_final<'a>(
    staged: &mut ApplyProposal<'_>,
    source_set: &str,
    operations: impl IntoIterator<Item = (usize, &'a MetadataPlanOperation)>,
) -> Result<(), ApplyPlanError> {
    let mut targets = BTreeMap::new();
    for (index, operation) in operations {
        match &operation.kind {
            MetadataPlanKind::Edit {
                target,
                operation: MetaEditOperation::SetProperties { values },
                ..
            } if values
                .entries()
                .iter()
                .any(|(key, _)| *key == MetaPropertyKey::CodeLength) =>
            {
                if let Some(name) = catalog_name(target) {
                    targets.insert(name, index);
                }
            }
            MetadataPlanKind::CatalogRename { old_name, new_name } => {
                if let Some(index) = targets.remove(old_name.as_str()) {
                    targets.insert(new_name.as_str(), index);
                }
            }
            MetadataPlanKind::Remove { target, .. } => {
                if let Some(name) = catalog_name(target) {
                    targets.remove(name);
                }
            }
            _ => {}
        }
    }

    for (name, index) in targets {
        let path = format!("ops[{index}].args.values.CodeLength");
        let relative = Path::new("Catalogs").join(format!("{name}.xml"));
        let Some(bytes) = staged
            .read(&relative)
            .map_err(|error| ApplyPlanError::staging(error, &path))?
        else {
            continue;
        };
        let (_, document) = parse_metadata_image(&bytes).map_err(|_| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidSource,
                "Catalog descriptor is not valid XML",
            )
            .at_path(&path)
        })?;
        let Some(field) =
            catalog_properties(&document).and_then(|props| disabled_code_input_field(props, name))
        else {
            continue;
        };

        let published = field.trim() == field
            && staged.original_image(&relative).is_some_and(|original| {
                parse_metadata_image(original).is_ok_and(|(_, original)| {
                    catalog_properties(&original).is_some_and(|props| {
                        input_fields(props).any(|node| node.text() == Some(field.as_str()))
                    })
                })
            });
        let message = "Catalog CodeLength=0 requires removing StandardAttribute.Code from InputByString with relation.remove";
        if !published {
            return Err(ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidState,
                format!("{message} in the same apply batch"),
            )
            .at_path(path));
        }

        return Err(ApplyPlanError::new(ApplyPlanErrorKind::InvalidState, message)
            .at_path(path)
            .with_next(serde_json::json!({
                "tool": "unica.apply",
                "args": {
                    "at": format!("{source_set}:Catalog.{name}"),
                    "ops": [{"op": "relation.remove", "args": {"values": {
                        "relation": "inputByString", "targets": [{"fieldPath": field}],
                    }}}],
                },
                "reason": "Preview removal of the standard Code field, then retry setting CodeLength to 0.",
            })));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validation::{
        meta_validate_source, MetaValidationOptions, MetaValidationReferenceInputs,
    };
    use unica_metadata::MetadataKind;

    #[test]
    fn catalog_code_validation_needs_an_explicit_zero_and_its_own_standard_field() {
        let name = "Sales";
        let (descriptor, _) =
            crate::template_catalog::minimal_metadata_xml_for_tests(MetadataKind::Catalog, name)
                .unwrap();
        let (_, document) = parse_metadata_image(descriptor.as_bytes()).unwrap();
        let properties = catalog_properties(&document).unwrap();
        let old_length = child_element_in_namespace(properties, "CodeLength", MD_CLASSES_NS)
            .unwrap()
            .range();
        let old_input = child_element_in_namespace(properties, "InputByString", MD_CLASSES_NS)
            .unwrap()
            .range();
        let options = MetaValidationOptions { max_errors: 30 };
        let inputs = MetaValidationReferenceInputs {
            config_dir: None,
            language_codes: Vec::new(),
            proof_subject: None,
        };
        let reference = |value| format!("<xr:Field>{value}</xr:Field>");
        let code = reference("Catalog.Sales.StandardAttribute.Code");
        for (length, field, conflict) in [
            ("<CodeLength>0</CodeLength>", code.clone(), true),
            (
                "<CodeLength>0</CodeLength>",
                reference("Справочник.Sales.StandardAttribute.Code"),
                true,
            ),
            ("<CodeLength>12</CodeLength>", code.clone(), false),
            ("", code.clone(), false),
            ("<CodeLength xsi:nil=\"true\"/>", code.clone(), false),
            ("<CodeLength>unknown</CodeLength>", code.clone(), false),
            (
                "<CodeLength>0</CodeLength>",
                reference("Catalog.Sales.StandardAttribute.Description"),
                false,
            ),
            (
                "<CodeLength>0</CodeLength>",
                reference("Catalog.Sales.Attribute.Code"),
                false,
            ),
            (
                "<CodeLength>0</CodeLength>",
                reference("Catalog.Other.StandardAttribute.Code"),
                false,
            ),
            (
                "<CodeLength>0</CodeLength>",
                format!("<Other>{code}</Other>"),
                false,
            ),
            (
                "<CodeLength>0</CodeLength>",
                "<Field>Catalog.Sales.StandardAttribute.Code</Field>".to_owned(),
                false,
            ),
        ] {
            let mut xml = descriptor.clone();
            xml.replace_range(
                old_input.clone(),
                &format!("<InputByString>{field}</InputByString>"),
            );
            xml.replace_range(old_length.clone(), length);
            let run = meta_validate_source(xml.as_bytes(), &options, &inputs).unwrap();

            assert_eq!(
                run.errors.iter().any(|error| error
                    .contains("InputByString includes StandardAttribute.Code when CodeLength=0")),
                conflict,
                "{length} {field}: {:?}",
                run.errors,
            );
        }
    }
}
