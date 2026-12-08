//! Converts a retained CFE in a private runner project. Publication is owned
//! by the existing apply transaction, including the empty-set transition.

use super::v13_infobase_exports::{resolve_bundled_runner, RUNNER_OUTPUT_LIMIT};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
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
use unica_workspace::read::open_directory_reader;

const DESCRIPTOR: &str = "Configuration.xml";
const INPUT: &str = "ops[0].args.values.input";
const PARENT: &str = "ops[0].args.values.parent";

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
    let baseline = crate::infrastructure::native_operations::apply_families::extension_update::extension_source_stamp(&prepared.files)?;
    admission.set_extension_baseline(prepared.details.uuid, baseline)?;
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
    let platform = isolated_platform_settings(context, admission, profile)?;
    let files = convert_extension_package(context, admission, input, platform, cancellation)?;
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
        let mut raw = Vec::new();
        if admission
            .copy_apply_workspace_file(Path::new(path), &mut raw)?
            .is_none()
        {
            continue;
        }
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
    admission: &mut ApplyAdmission,
    input_path: &Path,
    platform: Map<String, Value>,
    cancellation: &CancellationToken,
) -> Result<BTreeMap<PathBuf, Vec<u8>>, ApplyPlanError> {
    let unavailable = || {
        ApplyPlanError::new(
            ApplyPlanErrorKind::ProviderUnavailable,
            "could not prepare isolated CFE conversion",
        )
    };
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
        match admission
            .copy_apply_workspace_file(input_path, &mut copy)
            .map_err(|error| error.at_path(INPUT))?
        {
            None => {
                return Err(ApplyPlanError::new(
                    ApplyPlanErrorKind::NotFound,
                    "CFE input was not found",
                )
                .at_path(INPUT))
            }
            Some(0) => {
                return Err(ApplyPlanError::new(
                    ApplyPlanErrorKind::InvalidSource,
                    "CFE input is empty",
                )
                .at_path(INPUT))
            }
            Some(_) => (),
        }
    }
    let runner = resolve_bundled_runner(&context.cwd).map_err(|_| {
        ApplyPlanError::new(
            ApplyPlanErrorKind::ProviderUnavailable,
            "CFE conversion requires the bundled v8-runner",
        )
    })?;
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
        timeout: None,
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
    let collected = read_export_tree(&output, cancellation);
    check_cancelled(cancellation)?;
    collected.map_err(|_| invalid_export())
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

fn read_export_tree(
    root: &Path,
    cancellation: &CancellationToken,
) -> io::Result<BTreeMap<PathBuf, Vec<u8>>> {
    let checkpoint = || {
        if cancellation.is_cancelled() {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        Ok(())
    };
    let anchor = open_directory_reader(root)?;
    let names = anchor.read_names_with_limit(None, checkpoint)?.into_iter();
    let mut stack = vec![(PathBuf::new(), anchor, names)];
    let mut files = BTreeMap::new();
    let mut buffer = [0_u8; 64 * 1024];
    while let Some((parent, directory, names)) = stack.last_mut() {
        if let Some(name) = names.next() {
            checkpoint()?;
            let relative = parent.join(&name);
            if let Some(child) = directory
                .open_directory_candidate(&name)
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?
            {
                let children = child.read_names_with_limit(None, checkpoint)?.into_iter();
                stack.push((relative, child, children));
            } else {
                let mut file = directory.open_regular_child(&name)?;
                if file.hard_link_count()? != 1 {
                    return Err(io::Error::from(io::ErrorKind::InvalidData));
                }
                let mut bytes = Vec::new();
                loop {
                    checkpoint()?;
                    let count = match file.read(&mut buffer) {
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        result => result?,
                    };
                    if count == 0 {
                        break;
                    }
                    bytes.try_reserve(count).map_err(io::Error::other)?;
                    bytes.extend_from_slice(&buffer[..count]);
                }
                if files.insert(relative, bytes).is_some() {
                    return Err(io::Error::from(io::ErrorKind::InvalidData));
                }
            }
        } else {
            stack.pop();
        }
    }
    Ok(files)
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
