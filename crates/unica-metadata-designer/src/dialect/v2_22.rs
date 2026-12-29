//! The metadata dialect of Designer export format 2.22 (platform 8.5.4).
use super::{ExtensionBootstrap, MetadataDialect};

const MISSING: &str =
    "<ActionOnConfigurationObjectMissing>Auto</ActionOnConfigurationObjectMissing>";

/// Format 2.22 (8.5.4): the 2.21 tables; the line adds its mode and the
/// analytics schema of a report.
pub(crate) static DIALECT: MetadataDialect = MetadataDialect {
    version: "2.22",
    platform_line: "8.5.4",
    kind_declares_child_objects: super::v2_20::kind_declares_child_objects,
    member_choice_name: super::v2_20::member_choice_name,
    boolean_properties: super::v2_20::boolean_properties,
    line_compatibility_modes: &["Version8_5_1", "Version8_5_4"],
    added_child_properties: super::v2_21::added_child_properties,
    added_object_properties,
    adopted_properties,
    extension_bootstrap: ExtensionBootstrap {
        after_purpose: Some(MISSING),
        after_keep_mapping: concat!(
            "\n\t\t\t<DefaultExtensionPropertyCheckAction>Error</DefaultExtensionPropertyCheckAction>",
            "\n\t\t\t<TypeReductionByConfigurationExtensionMode>TransformValues</TypeReductionByConfigurationExtensionMode>",
            "\n\t\t\t<ActionOnExtendedConfigurationObjectsMissing>",
            "\n\t\t\t\t<xr:AdoptedObject>Error</xr:AdoptedObject>",
            "\n\t\t\t\t<xr:NotifiedObject>Error</xr:NotifiedObject>",
            "\n\t\t\t\t<xr:CheckedObject>Error</xr:CheckedObject>",
            "\n\t\t\t\t<xr:ExtendedObject>Error</xr:ExtendedObject>",
            "\n\t\t\t</ActionOnExtendedConfigurationObjectsMissing>",
        ),
        after_version: super::v2_21::EXTENSION_CAPTIONS,
    },
};

/// The 8.5.4 export of a borrowing extension writes after
/// `ExtendedConfigurationObject` of every borrowed object and member what it
/// does when the configuration object is missing, `Auto` by default; a
/// borrowed form, common form and common template also name what they do on
/// an extension change error, `Warning`, after their own properties
/// (`tests/fixtures/formats/platform_xml/2.22/cfe_borrow/`,
/// `tests/fixtures/formats/platform_xml/2.22/cfe_borrow_kinds/`).
pub(crate) fn adopted_properties(node: super::AdoptedNode) -> &'static [&'static str] {
    const CHANGE_ERROR: &str =
        "<ActionOnConfigurationExtensionChangeError>Warning</ActionOnConfigurationExtensionChangeError>";
    match node {
        super::AdoptedNode::Object => &[MISSING],
        super::AdoptedNode::Form => &[MISSING, CHANGE_ERROR],
        super::AdoptedNode::Content => &[CHANGE_ERROR],
    }
}

/// The all_kinds corpus of 2.22 names the main analytics system schema of a
/// report, empty by default, right after its main data composition schema,
/// besides the auxiliary variant form of 2.21.
pub(crate) fn added_object_properties(kind: &str) -> &'static [(&'static str, &'static str)] {
    match kind {
        "CommonForm" => &[(
            "UsePurposes",
            "<UseInInterfaceCompatibilityMode>Any</UseInInterfaceCompatibilityMode>",
        )],
        "Report" => &[
            ("MainDataCompositionSchema", "<MainAnalyticsSystemSchema/>"),
            ("DefaultVariantForm", "<AuxiliaryVariantForm/>"),
        ],
        _ => &[],
    }
}
