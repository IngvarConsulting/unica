//! The explicit, typed form assignments in a Designer Document descriptor.
// module: private

use crate::info_projection::{
    direct_meta_info_property, direct_text_content, strict_text_leaf_is_valid,
};
use roxmltree::Node;
use unica_address::source_target::MetadataAddress;
use unica_metadata::identifier::is_1c_identifier;
use unica_metadata::{
    DocumentFormAssignment, DocumentFormRole, MetaDiagnostic, MetaDiagnosticCode,
};

pub(crate) fn read(
    properties: Option<Node<'_, '_>>,
    owner: &MetadataAddress,
    diagnostics: &mut Vec<MetaDiagnostic>,
) -> Vec<DocumentFormAssignment> {
    DocumentFormRole::ALL
        .into_iter()
        .filter_map(|role| {
            let (property, relation) = role.names();
            let target = match form_assignment(properties, property) {
                Ok(Some(value)) if value.is_empty() => return None,
                Ok(Some(value)) => document_form_address(&value).map(Some).ok_or(()),
                Ok(None) => Ok(None),
                Err(()) => Err(()),
            };
            match target {
                Ok(target) => Some(DocumentFormAssignment { role, target }),
                Err(()) => {
                    diagnostics.push(
                        MetaDiagnostic::error(
                            MetaDiagnosticCode::ValidationFailed,
                            format!("Document.{property} declaration is malformed"),
                        )
                        .with_metadata_path(owner.clone())
                        .with_field(format!("relations.{relation}")),
                    );
                    None
                }
            }
        })
        .collect()
}

fn form_assignment(properties: Option<Node<'_, '_>>, property: &str) -> Result<Option<String>, ()> {
    let Some(properties) = properties else {
        return Ok(None);
    };
    let Some(node) = direct_meta_info_property(properties, "Document", property).map_err(|_| ())?
    else {
        return Ok(None);
    };
    if !strict_text_leaf_is_valid(node) || node.children().any(|child| child.is_pi()) {
        return Err(());
    }
    let text = direct_text_content(node);
    Ok(Some(text.trim_matches([' ', '\t', '\r', '\n']).to_string()))
}

fn document_form_address(value: &str) -> Option<MetadataAddress> {
    let mut segments = value.split('.');
    match (
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    ) {
        (Some("Document"), Some(owner), Some("Form"), Some(form), None)
            if is_1c_identifier(owner) && is_1c_identifier(form) =>
        {
            MetadataAddress::parse_logical(value).ok()
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rule: INV.SOURCE.RELATIONS-ANSWER-IN-ONE-BRANCH
    #[test]
    fn document_form_assignments_distinguish_absent_empty_and_invalid_references() {
        let owner = MetadataAddress::parse_logical("Document.Orders").unwrap();
        let source = r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses">
  <DefaultObjectForm>Document.Other.Form.Picker</DefaultObjectForm>
  <DefaultListForm/>
  <DefaultChoiceForm>Catalog.Items.Form.Picker</DefaultChoiceForm>
  <AuxiliaryObjectForm>other:Document.Other.Form.Picker</AuxiliaryObjectForm>
  <AuxiliaryChoiceForm><Nested>Document.Other.Form.Picker</Nested></AuxiliaryChoiceForm>
</Properties>"#;
        let document = roxmltree::Document::parse(source).unwrap();
        let mut diagnostics = Vec::new();
        let assignments = read(Some(document.root_element()), &owner, &mut diagnostics);
        assert_eq!(
            assignments,
            vec![
                DocumentFormAssignment {
                    role: DocumentFormRole::DefaultObject,
                    target: Some(
                        MetadataAddress::parse_logical("Document.Other.Form.Picker").unwrap()
                    ),
                },
                DocumentFormAssignment {
                    role: DocumentFormRole::AuxiliaryList,
                    target: None
                },
            ]
        );
        assert_eq!(
            diagnostics
                .iter()
                .filter_map(|item| item.field.as_deref())
                .collect::<Vec<_>>(),
            [
                "relations.defaultChoiceForm",
                "relations.auxiliaryObjectForm",
                "relations.auxiliaryChoiceForm",
            ]
        );
    }
}
