//! The two numbering prefix modes of an existing task.
use super::*;

pub(super) const SPEC: MetadataPropertySpec = enum_property(
    "TaskNumberAutoPrefix",
    "TaskNumberAutoPrefix",
    MetaPropertyKey::TaskNumberAutoPrefix,
    &[MetadataKind::Task],
    TASK_NUMBER_AUTO_PREFIX_MODES,
)
.written_in_place(InPlace::Always);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request::{host_visible_operation_schema, parse_edit_operation};
    use serde_json::json;

    #[test]
    fn only_addressed_props_set_declares_task_number_auto_prefix() {
        use unica_address::address::QualifiedAddress;
        use unica_source_contract::SourceSetKind;
        let at = QualifiedAddress::parse("main:Task.Work").unwrap();
        let config = crate::descriptor_operations::PropertiesSite::from_address(
            &at,
            SourceSetKind::Configuration,
        )
        .unwrap();
        let extension = crate::descriptor_operations::PropertiesSite::from_address(
            &at,
            SourceSetKind::Extension,
        )
        .unwrap();
        use crate::descriptor_operations::PropertiesOperation;
        let edit = PropertiesOperation::Set.contract(config).schema;
        let fields = &edit["properties"]["values"]["properties"];
        assert_eq!(
            fields["TaskNumberAutoPrefix"],
            json!({
                "type": "string", "enum": ["DontUse", "BusinessProcessNumber"],
            })
        );
        assert!(fields.get("Comment").is_some());
        let edit = PropertiesOperation::Set.contract(extension).schema;
        let fields = &edit["properties"]["values"]["properties"];
        assert!(fields.get("TaskNumberAutoPrefix").is_none());
        assert!(fields.get("Comment").is_some());
        assert!(!host_visible_operation_schema()
            .to_string()
            .contains("TaskNumberAutoPrefix"));
        let legacy = json!({"op":"setProperties", "values":{"TaskNumberAutoPrefix":"DontUse"}});
        let error = parse_edit_operation(&legacy, MetadataKind::Task).unwrap_err();
        assert_eq!(error.field.as_deref(), Some("values.TaskNumberAutoPrefix"));
    }
}
