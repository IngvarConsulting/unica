//! The operation addresses and contracts for a declared Designer source root.

use crate::apply_operations::MetadataOperation;
use crate::contracts::IDENTIFIER_PATTERN;
use serde_json::json;
use unica_address::address::{AddressSegment, NodeKind};
use unica_operation_contract::{object, text, OperationContract};
use unica_source_contract::format_identity::INITIAL_DESIGNER_FORMAT;
use unica_source_contract::SourceSetKind;

pub const fn anchor(kind: SourceSetKind) -> NodeKind {
    match kind {
        SourceSetKind::Configuration | SourceSetKind::Extension => NodeKind::Configuration,
        SourceSetKind::ExternalProcessor => NodeKind::ExternalDataProcessor,
        SourceSetKind::ExternalReport => NodeKind::ExternalReport,
    }
}

pub fn is_anchor(segments: &[AddressSegment], kind: SourceSetKind) -> bool {
    matches!(segments, [root] if root.name().is_none() && root.kind() == anchor(kind))
}

pub fn destination_kind(
    operation: MetadataOperation,
    segments: &[AddressSegment],
) -> Option<SourceSetKind> {
    match operation {
        MetadataOperation::ConfigurationCreate
            if is_anchor(segments, SourceSetKind::Configuration) =>
        {
            Some(SourceSetKind::Configuration)
        }
        MetadataOperation::ExtensionCreate if is_anchor(segments, SourceSetKind::Extension) => {
            Some(SourceSetKind::Extension)
        }
        MetadataOperation::ExternalCreate
            if is_anchor(segments, SourceSetKind::ExternalProcessor) =>
        {
            Some(SourceSetKind::ExternalProcessor)
        }
        MetadataOperation::ExternalCreate if is_anchor(segments, SourceSetKind::ExternalReport) => {
            Some(SourceSetKind::ExternalReport)
        }
        _ => None,
    }
}

pub const EXTENSION_PURPOSES: &[&str] = &["Patch", "Customization", "AddOn"];

pub(crate) fn contract(operation: MetadataOperation) -> OperationContract {
    let name = || json!({"type":"string", "pattern":IDENTIFIER_PATTERN});
    let (target, help, values, example) = match operation {
        MetadataOperation::ExtensionCreate => (
            "The Configuration root of an empty declared Designer extension set.",
            "skills/cfe-init/SKILL.md",
            object(
                &[
                    ("name", name()),
                    (
                        "parent",
                        json!({"type":"string", "pattern":"^[^:]+:Configuration$", "description":"Qualified Configuration address of an existing 2.20 configuration set."}),
                    ),
                    (
                        "namePrefix",
                        json!({"type":"string", "pattern":IDENTIFIER_PATTERN, "description":"Defaults to the extension name followed by an underscore."}),
                    ),
                    (
                        "purpose",
                        json!({"type":"string", "enum":EXTENSION_PURPOSES, "description":"Defaults to Customization."}),
                    ),
                ],
                &["name", "parent"],
            ),
            json!({"name":"Addon", "parent":"main:Configuration"}),
        ),
        _ => {
            let (target, help, example) = if operation == MetadataOperation::ConfigurationCreate {
                (
                    "The Configuration root of an empty declared Designer configuration set.",
                    "skills/cf-init/SKILL.md",
                    "Project",
                )
            } else {
                ("The ExternalDataProcessor or ExternalReport branch of an empty declared Designer set of that kind.", "skills/epf-init/SKILL.md", "Tool")
            };
            (
                target,
                help,
                object(
                    &[
                        ("name", name()),
                        (
                            "formatVersion",
                            json!({"type":"string", "enum":[INITIAL_DESIGNER_FORMAT]}),
                        ),
                    ],
                    &["name", "formatVersion"],
                ),
                json!({"name":example, "formatVersion":INITIAL_DESIGNER_FORMAT}),
            )
        }
    };
    OperationContract {
        schema: object(&[("at", text(true)), ("values", values)], &["values"]),
        target,
        effect: "Create the first Designer source files in the declared set as one apply plan.",
        notes: "Prepare the project declaration and an empty destination directory before apply. Apply only writes the new source files.",
        example_args: json!({"values":example}),
        help,
        format_validators: &[],
    }
}
