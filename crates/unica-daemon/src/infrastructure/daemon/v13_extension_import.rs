//! Converts a retained CFE in a private runner project. Publication is owned
//! by the existing apply transaction, including the empty-set transition.

use super::v13_infobase_exports::{resolve_bundled_runner, RUNNER_OUTPUT_LIMIT};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use unica_address::address::QualifiedAddress;
use unica_process::runner::{ProcessCommand, ProcessRunner, SystemProcessRunner};
use unica_source_contract::proposal::{
    ApplyPlanError, ApplyPlanErrorKind, ApplyStagingError, ApplyStagingErrorKind,
    PlannedApplyEffects,
};
use unica_source_contract::workspace::WorkspaceContext;
use unica_source_contract::{SourceProfile, SourceSetKind};
use unica_source_designer::owner::{
    metadata_artifact_property, parse_platform_xml_document, prove_already_read_source_set_owner,
    MD_CLASSES_NS,
};
use unica_work_control::cancellation::CancellationToken;
use unica_workspace::actor::ApplyAdmission;
use unica_workspace::apply::ApplyStagedState;
use unica_workspace::paths::{normalize_path_identity, strip_windows_extended_length_prefix};
use unica_workspace::read::{
    open_directory_reader, open_source_directory, DirectoryReader, SourceDirectory,
};

const DESCRIPTOR: &str = "Configuration.xml";
const INPUT: &str = "ops[0].args.values.input";
const PARENT: &str = "ops[0].args.values.parent";
const PACKAGE_BYTES: usize = 64 * 1024 * 1024;
const SOURCE_BYTES: usize = 128 * 1024 * 1024;
const SOURCE_ENTRIES: usize = 16_384;
const SOURCE_DEPTH: usize = 32;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ExtensionImportDetails {
    pub(super) name: String,
    pub(super) uuid: uuid::Uuid,
    pub(super) version: Option<String>,
    pub(super) format_version: &'static str,
}

pub(super) struct PreparedExtensionPackage {
    pub(super) files: BTreeMap<PathBuf, Vec<u8>>,
    pub(super) details: ExtensionImportDetails,
}

pub(super) fn plan(
    context: &WorkspaceContext,
    admission: &mut ApplyAdmission,
    input: &Path,
    parent: &QualifiedAddress,
    cancellation: &CancellationToken,
) -> Result<
    (
        ApplyStagedState,
        PlannedApplyEffects,
        ExtensionImportDetails,
    ),
    ApplyPlanError,
> {
    let descriptor = Path::new(DESCRIPTOR);
    let base = admission.read_apply_dependency(parent.source_set(), descriptor)?;
    let base = prove_already_read_source_set_owner(descriptor, &base, SourceSetKind::Configuration)
        .map_err(|_| parent_unavailable())?;
    let profile = base
        .version()
        .and_then(SourceProfile::platform_xml_for_export_format)
        .filter(|profile| profile.is_writable_platform_xml() && !base.is_configuration_extension())
        .ok_or_else(parent_unavailable)?;
    let prepared = prepare_package(context, admission, input, profile, cancellation)?;
    let (staged, effects) =
        crate::infrastructure::native_operations::apply_families::stage_created_sources(
            admission,
            prepared.files,
            "Configuration".to_owned(),
        )?;
    Ok((staged, effects, prepared.details))
}

pub(super) fn prepare_package(
    context: &WorkspaceContext,
    admission: &mut ApplyAdmission,
    input: &Path,
    profile: SourceProfile,
    cancellation: &CancellationToken,
) -> Result<PreparedExtensionPackage, ApplyPlanError> {
    let package = admission
        .read_apply_workspace_file(input, PACKAGE_BYTES)
        .map_err(|error| error.at_path(INPUT))?
        .ok_or_else(|| {
            ApplyPlanError::new(ApplyPlanErrorKind::NotFound, "CFE input was not found")
                .at_path(INPUT)
        })?;
    if package.is_empty() {
        return Err(
            ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, "CFE input is empty")
                .at_path(INPUT),
        );
    }
    let platform = isolated_platform_settings(context, admission, profile)?;
    let files = convert_extension_package(context, &package, platform, cancellation)?;
    let details = validate_export(&files, profile)?;
    Ok(PreparedExtensionPackage { files, details })
}

fn parent_unavailable() -> ApplyPlanError {
    ApplyPlanError::new(
        ApplyPlanErrorKind::InvalidSource,
        "extension import requires a parent configuration in a writable Designer XML format",
    )
    .at_path(PARENT)
}

fn invalid_export() -> ApplyPlanError {
    ApplyPlanError::new(
        ApplyPlanErrorKind::InvalidSource,
        "CFE conversion did not produce a valid Designer extension source tree",
    )
    .at_path(INPUT)
}

fn isolated_platform_settings(
    context: &WorkspaceContext,
    admission: &mut ApplyAdmission,
    profile: SourceProfile,
) -> Result<Map<String, Value>, ApplyPlanError> {
    let invalid = || {
        ApplyPlanError::new(
            ApplyPlanErrorKind::InvalidSource,
            "invalid project platform settings for CFE conversion",
        )
    };
    let mut platform = Map::new();
    for path in ["v8project.yaml", "v8project.local.yaml"] {
        let Some(raw) =
            admission.read_apply_workspace_file(Path::new(path), RUNNER_OUTPUT_LIMIT)?
        else {
            continue;
        };
        let document: Value = serde_yaml::from_slice(&raw).map_err(|_| invalid())?;
        if let Some(settings) = document["tools"]["platform"].as_object() {
            for key in ["version", "path", "strict"] {
                let Some(value) = settings.get(key) else {
                    continue;
                };
                let value = if key == "path" && !value.is_null() {
                    let path = value.as_str().ok_or_else(invalid)?;
                    json!(context.workspace_root.join(path))
                } else {
                    value.clone()
                };
                platform.insert(key.into(), value);
            }
        }
    }
    if platform
        .get("version")
        .and_then(Value::as_str)
        .is_none_or(|version| version.eq_ignore_ascii_case("sources"))
    {
        platform.insert("version".into(), json!(profile.platform_line()));
    }
    Ok(platform)
}

/// The runner reads the copy, never the workspace's input file or its project
/// settings. Its own temporary platform work stays in this separate project.
fn convert_extension_package(
    context: &WorkspaceContext,
    package: &[u8],
    platform: Map<String, Value>,
    cancellation: &CancellationToken,
) -> Result<BTreeMap<PathBuf, Vec<u8>>, ApplyPlanError> {
    let unavailable = || {
        ApplyPlanError::new(
            ApplyPlanErrorKind::ProviderUnavailable,
            "could not prepare isolated CFE conversion",
        )
    };
    let runner = resolve_bundled_runner(&context.cwd).map_err(|_| {
        ApplyPlanError::new(
            ApplyPlanErrorKind::ProviderUnavailable,
            "CFE conversion requires the bundled v8-runner",
        )
    })?;
    let scratch = tempfile::Builder::new()
        .prefix("unica-cfe-import-")
        .tempdir()
        .map_err(|_| unavailable())?;
    let root = normalize_path_identity(scratch.path()).map_err(|_| unavailable())?;
    let input = root.join("input.cfe");
    let output = root.join("sources");
    let project = root.join("project");
    std::fs::create_dir(&project).map_err(|_| unavailable())?;
    let config = project.join("v8project.yaml");
    let isolated = json!({
        "format": "DESIGNER",
        "workPath": "work",
        "tools": {"platform": platform},
        "source-set": [{"name": "conversion", "type": "CONFIGURATION", "path": "src/cf"}],
    });
    std::fs::write(
        &config,
        serde_yaml::to_string(&isolated).map_err(|_| unavailable())?,
    )
    .map_err(|_| unavailable())?;
    {
        let mut copy = std::fs::File::create_new(&input).map_err(|_| unavailable())?;
        for bytes in package.chunks(64 * 1024) {
            check_cancelled(cancellation)?;
            copy.write_all(bytes).map_err(|_| unavailable())?;
        }
    }
    let cli = |path: &Path| {
        strip_windows_extended_length_prefix(path)
            .display()
            .to_string()
    };
    let process = ProcessCommand {
        program: runner.tool.program,
        args: vec![
            "--config".into(),
            cli(&config),
            "--json-message".into(),
            "convert".into(),
            cli(&input),
            "--to".into(),
            "xml".into(),
            "--output".into(),
            cli(&output),
        ],
        cwd: project,
        env: vec![],
        env_remove: vec![],
        capture_limits: Some((RUNNER_OUTPUT_LIMIT, RUNNER_OUTPUT_LIMIT)),
        timeout: Some(Duration::from_secs(180)),
        cancellation: cancellation.clone(),
    };
    let response = SystemProcessRunner
        .run_staged(&process)
        .map_err(|_| unavailable())?;
    check_cancelled(cancellation)?;
    if response.cancelled || response.timed_out {
        let kind = if response.cancelled {
            ApplyStagingErrorKind::Cancelled
        } else {
            ApplyStagingErrorKind::Deadline
        };
        return Err(ApplyPlanError::staging(
            ApplyStagingError::new(kind, "isolated CFE conversion did not finish"),
            INPUT,
        ));
    }
    if !response.status_success || response.stdout_truncated || response.stdout_had_invalid_utf8 {
        return Err(invalid_export());
    }
    let receipt: Value = serde_json::from_str(&response.stdout).map_err(|_| invalid_export())?;
    if receipt["ok"] != true
        || receipt["command"] != "convert"
        || receipt["data"]["direction"] != "PACKAGE_TO_DESIGNER"
        || receipt["data"]["provider_dispatched"] != true
    {
        return Err(invalid_export());
    }
    let root = open_source_directory(&output).map_err(|_| invalid_export())?;
    let directory = open_directory_reader(&output).map_err(|_| invalid_export())?;
    let mut collection = ExportCollection {
        root: &root,
        remaining_bytes: SOURCE_BYTES,
        remaining_entries: SOURCE_ENTRIES,
        files: BTreeMap::new(),
        cancellation,
    };
    let collected = collection.read_directory(&directory, Path::new(""));
    check_cancelled(cancellation)?;
    collected.map_err(|_| invalid_export())?;
    root.validate_named_identity()
        .map_err(|_| invalid_export())?;
    Ok(collection.files)
}

fn check_cancelled(cancellation: &CancellationToken) -> Result<(), ApplyPlanError> {
    if cancellation.is_cancelled() {
        return Err(ApplyPlanError::staging(
            ApplyStagingError::new(ApplyStagingErrorKind::Cancelled, "CFE import cancelled"),
            INPUT,
        ));
    }
    Ok(())
}

struct ExportCollection<'a> {
    root: &'a SourceDirectory,
    remaining_bytes: usize,
    remaining_entries: usize,
    files: BTreeMap<PathBuf, Vec<u8>>,
    cancellation: &'a CancellationToken,
}

impl ExportCollection<'_> {
    fn read_directory(&mut self, directory: &DirectoryReader, parent: &Path) -> io::Result<()> {
        let cancellation = self.cancellation;
        let checkpoint = || {
            if cancellation.is_cancelled() {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            Ok(())
        };
        for name in directory.read_names_with_limit(Some(self.remaining_entries), checkpoint)? {
            checkpoint()?;
            let relative = parent.join(&name);
            if self.remaining_entries == 0 || relative.components().count() > SOURCE_DEPTH {
                return Err(io::Error::from(io::ErrorKind::InvalidData));
            }
            self.remaining_entries -= 1;
            if let Some(child) = directory
                .open_directory_candidate(&name)
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?
            {
                self.read_directory(&child, &relative)?;
            } else {
                let bytes = self
                    .root
                    .read_relative_regular_bounded(&relative, self.remaining_bytes)?;
                self.remaining_bytes -= bytes.len();
                self.files.insert(relative, bytes);
            }
        }
        Ok(())
    }
}

fn validate_export(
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
            "the converted CFE format must match the parent Designer XML format",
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
