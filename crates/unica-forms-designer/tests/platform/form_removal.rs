use crate::codec::form_edit_apply_definition;
use serde_json::json;
use std::path::Path;

fn removal_error(extra: &str, names: &[&str]) -> String {
    let mut xml = format!(
        r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform" version="2.20">
<AutoCommandBar name="FormCommandBar" id="-1"/>
<ChildItems><UsualGroup name="Parent" id="1"><ChildItems>
<InputField name="Table.Group" id="2"><ContextMenu name="Menu" id="3"/><ExtendedTooltip name="Tip" id="4"/></InputField>
</ChildItems></UsualGroup>{extra}</ChildItems><Attributes/><Commands/></Form>"#
    );
    let requests = names
        .iter()
        .map(|name| json!({"name":name}))
        .collect::<Vec<_>>();
    form_edit_apply_definition(
        &mut xml,
        &json!({"removeElements":requests}),
        Path::new("Form.xml"),
        0,
        Some("ru"),
        None,
    )
    .err()
    .expect("removal must fail")
}

/// rule: INV.SOURCE.FORM-ELEMENT-REMOVAL-TARGET
#[test]
fn removal_rejects_overlapping_requests_in_either_order() {
    for names in [["Parent", "Table.Group"], ["Table.Group", "Parent"]] {
        let error = removal_error("", &names);
        assert!(
            error.contains("FORM_EDIT_REMOVE_ELEMENT_OVERLAP"),
            "{error}"
        );
    }
}

/// rule: INV.SOURCE.FORM-ELEMENT-REMOVAL-TARGET
#[test]
fn removal_protects_companions_even_when_address_resolution_is_bypassed() {
    for name in ["Menu", "Tip"] {
        let error = removal_error("", &[name]);
        assert!(
            error.contains("FORM_EDIT_REMOVE_ELEMENT_PROTECTED"),
            "{error}"
        );
    }
}

/// rule: INV.SOURCE.FORM-ELEMENT-REMOVAL-REFERENCES
#[test]
fn references_preserve_dots_in_the_removed_child_name() {
    for reference in [
        "<DataPath>Items.Table.Group.CurrentData.Value</DataPath>",
        "<CommandName>Form.Item.Table.Group.StandardCommand.Add</CommandName>",
        "<AdditionSource><Item>Table.Group</Item></AdditionSource>",
    ] {
        let error = removal_error(
            &format!(r#"<Button name="Keep" id="5">{reference}</Button>"#),
            &["Parent"],
        );
        assert!(
            error.contains("FORM_EDIT_REMOVE_SURVIVING_REFERENCE") && error.contains("Table.Group"),
            "{error}"
        );
    }
}
