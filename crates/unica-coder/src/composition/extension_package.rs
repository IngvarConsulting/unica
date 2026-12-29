use serde::Serialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use unica_source_contract::{
    proposal::{ApplyPlanError, ApplyPlanErrorKind},
    SourceProfile, SourceSetKind,
};
use unica_source_designer::owner::{
    metadata_artifact_property, parse_platform_xml_document, prove_already_read_source_set_owner,
    MD_CLASSES_NS,
};
const DESCRIPTOR: &str = "Configuration.xml";
const INPUT: &str = "ops[0].args.values.input";
const PARENT: &str = "ops[0].args.values.parent";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionImportDetails {
    pub name: String,
    pub uuid: uuid::Uuid,
    pub version: Option<String>,
    pub format_version: &'static str,
}

pub struct PreparedExtensionPackage {
    pub(super) files: BTreeMap<PathBuf, Vec<u8>>,
    pub(super) details: ExtensionImportDetails,
}

pub fn parent_unavailable() -> ApplyPlanError {
    ApplyPlanError::new(
        ApplyPlanErrorKind::InvalidSource,
        "extension import requires a parent configuration in a writable Designer XML format",
    )
    .at_path(PARENT)
}

pub fn invalid_export() -> ApplyPlanError {
    ApplyPlanError::new(
        ApplyPlanErrorKind::InvalidSource,
        "CFE conversion did not produce a valid Designer extension source tree",
    )
    .at_path(INPUT)
}

pub(super) fn validate_export(
    files: &BTreeMap<PathBuf, Vec<u8>>,
    expected: SourceProfile,
) -> Result<ExtensionImportDetails, ApplyPlanError> {
    let descriptor = Path::new(DESCRIPTOR);
    let raw = files.get(descriptor).ok_or_else(invalid_export)?;
    let owner = prove_already_read_source_set_owner(descriptor, raw, SourceSetKind::Extension)
        .map_err(|_| invalid_export())?;
    let format_version = expected
        .serialization_format()
        .ok_or_else(parent_unavailable)?;
    if owner.version() != Some(format_version) {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::InvalidSource,
            "the converted CFE format must match the admitted Designer XML format",
        )
        .at_path(INPUT));
    }
    if !owner.is_configuration_extension() {
        return Err(invalid_export());
    }
    let name = owner.artifact_name().ok_or_else(invalid_export)?.to_owned();
    let uuid = owner
        .artifact_uuid()
        .and_then(|id| uuid::Uuid::parse_str(id).ok())
        .filter(|id| !id.is_nil())
        .ok_or_else(invalid_export)?;
    let (_, doc) = parse_platform_xml_document(descriptor, raw).map_err(|_| invalid_export())?;
    let artifact = doc
        .root_element()
        .children()
        .find(|node| node.is_element())
        .ok_or_else(invalid_export)?;
    let version = metadata_artifact_property(artifact, "Version");
    for (kind, name) in owner.registrations() {
        if let Some(layout) = unica_source_designer::layout::metadata_kind(kind) {
            let relative =
                unica_source_designer::module_layout::metadata_descriptor(layout.directory, name);
            if !files.contains_key(&relative) {
                return Err(invalid_export());
            }
        }
    }
    for (path, raw) in files {
        if let Some(picture) = unica_source_designer::layout::common_picture_resource_owner(path) {
            if !owner.registers("CommonPicture", picture) {
                return Err(invalid_export());
            }
        }
        if path == descriptor
            || !path
                .extension()
                .and_then(std::ffi::OsStr::to_str)
                .is_some_and(|ext| ext.eq_ignore_ascii_case("xml"))
        {
            continue;
        }
        let (_, doc) = parse_platform_xml_document(path, raw).map_err(|_| invalid_export())?;
        let root = doc.root_element();
        if root.has_tag_name((MD_CLASSES_NS, "MetaDataObject"))
            && root.attribute("version") != Some(format_version)
        {
            return Err(invalid_export());
        }
    }
    Ok(ExtensionImportDetails {
        name,
        uuid,
        version,
        format_version,
    })
}

impl PreparedExtensionPackage {
    pub fn from_export(
        files: BTreeMap<PathBuf, Vec<u8>>,
        profile: SourceProfile,
    ) -> Result<Self, ApplyPlanError> {
        let details = validate_export(&files, profile)?;
        Ok(Self { files, details })
    }
    pub fn into_parts(self) -> (BTreeMap<PathBuf, Vec<u8>>, ExtensionImportDetails) {
        (self.files, self.details)
    }
}
