//! The operation addresses and contracts for a declared Designer source root.

use crate::apply_operations::MetadataOperation;
use crate::contracts::IDENTIFIER_PATTERN;
use serde_json::json;
use unica_address::address::{AddressSegment, NodeKind};
use unica_operation_contract::{object, text, OperationContract};
use unica_source_contract::format_identity::INITIAL_DESIGNER_FORMAT;
use unica_source_contract::SourceSetKind;

#[derive(Debug, Clone, Copy)]
pub enum ExternalSourceKind {
    Processor,
    Report,
}

impl ExternalSourceKind {
    pub const fn source_set(self) -> SourceSetKind {
        match self {
            Self::Processor => SourceSetKind::ExternalProcessor,
            Self::Report => SourceSetKind::ExternalReport,
        }
    }
}

/// An identifier used as an XML basename must also be usable on Windows.
pub fn validate_descriptor_basename(name: &str) -> Result<(), String> {
    let upper = name.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "AUX" | "NUL" | "PRN")
        || matches!(
            upper.as_bytes(),
            [b'C', b'O', b'M', b'1'..=b'9'] | [b'L', b'P', b'T', b'1'..=b'9']
        )
    {
        return Err(format!("{name}.xml is a reserved device filename"));
    }
    Ok(())
}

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
        MetadataOperation::ExtensionCreate | MetadataOperation::ExtensionImport
            if is_anchor(segments, SourceSetKind::Extension) =>
        {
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
    let format = || json!({"type":"string", "enum":[INITIAL_DESIGNER_FORMAT]});
    let (target, help, values, example) = match operation {
        MetadataOperation::ExtensionImport => (
            "The Configuration root of an empty declared Designer extension set.",
            "skills/cfe-init/SKILL.md",
            object(
                &[
                    ("input", json!({"type":"string", "minLength":1, "description":"Project-relative path to a regular .cfe file using / separators."})),
                    ("parent", json!({"type":"string", "pattern":"^[^:]+:Configuration$", "description":"Qualified Configuration address of an existing Designer configuration set."})),
                ],
                &["input", "parent"],
            ),
            json!({"input":"imports/Delivery.cfe", "parent":"main:Configuration"}),
        ),
        MetadataOperation::ExtensionCreate => (
            "The Configuration root of an empty declared Designer extension set.",
            "skills/cfe-init/SKILL.md",
            object(
                &[
                    ("name", name()),
                    (
                        "parent",
                        json!({"type":"string", "pattern":"^[^:]+:Configuration$", "description":"Qualified Configuration address of an existing Designer configuration set in a writable export format. The extension uses that format."}),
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
        MetadataOperation::ExternalCreate => (
            "The ExternalDataProcessor or ExternalReport branch of an empty declared Designer set of that kind.",
            "skills/epf-init/SKILL.md",
            object(
                &[("name", name()), ("formatVersion", format())],
                &["name", "formatVersion"],
            ),
            json!({"name":"Tool", "formatVersion":INITIAL_DESIGNER_FORMAT}),
        ),
        _ => (
            "The Configuration root of an empty declared Designer configuration set.",
            "skills/cf-init/SKILL.md",
            object(
                &[("name", name()), ("formatVersion", format())],
                &["name", "formatVersion"],
            ),
            json!({"name":"Project", "formatVersion":INITIAL_DESIGNER_FORMAT}),
        ),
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
