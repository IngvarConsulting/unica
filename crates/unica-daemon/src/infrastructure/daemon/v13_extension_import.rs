//! Converts a retained CFE in a private runner project. Publication is owned
//! by the existing apply transaction, including the empty-set transition.

use super::v13_infobase_exports::{resolve_bundled_runner, RUNNER_OUTPUT_LIMIT};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use unica_address::address::QualifiedAddress;
use unica_coder::composition::extension_package::{
    invalid_export, parent_unavailable, ExtensionImportDetails, PreparedExtensionPackage,
};
use unica_process::runner::{ProcessCommand, ProcessRunner, SystemProcessRunner};
use unica_source_contract::proposal::{
    ApplyPlanError, ApplyPlanErrorKind, ApplyStagingError, ApplyStagingErrorKind,
    PlannedApplyEffects,
};
use unica_source_contract::workspace::WorkspaceContext;
use unica_source_contract::{SourceProfile, SourceSetKind};
use unica_source_designer::owner::prove_already_read_source_set_owner;
use unica_work_control::cancellation::CancellationToken;
use unica_workspace::actor::ApplyAdmission;
use unica_workspace::apply::ApplyStagedState;
use unica_workspace::paths::{normalize_path_identity, strip_windows_extended_length_prefix};
use unica_workspace::read::open_directory_reader;

const DESCRIPTOR: &str = "Configuration.xml";
const INPUT: &str = "ops[0].args.values.input";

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
    let (files, details) =
        prepare_package(context, admission, input, profile, cancellation)?.into_parts();
    let baseline = crate::infrastructure::native_operations::apply_families::extension_update::extension_source_stamp(&files)?;
    admission.set_extension_baseline(details.uuid, baseline)?;
    let (staged, effects) =
        crate::infrastructure::native_operations::apply_families::stage_created_sources(
            admission,
            files,
            "Configuration".to_owned(),
        )?;
    Ok((staged, effects, details))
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
    PreparedExtensionPackage::from_export(files, profile)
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
    if response.stdout_truncated || response.stdout_had_invalid_utf8 {
        return Err(invalid_export());
    }
    let receipt: Value = serde_json::from_str(&response.stdout).map_err(|_| invalid_export())?;
    if !response.status_success {
        return Err(conversion_refusal(&receipt));
    }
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

// A converter can append command arguments, a structured error or command
// output. Preserve the explanation, never the tail of a redacted value.
fn conversion_message(message: &str) -> String {
    let redacted = unica_redaction::redactor(message);
    let cutoff = [
        redacted.find(['/', '\\', '{', '[', '"', '\r', '\n']),
        redacted.find("<redacted>"),
        redacted.find("--c"),
    ]
    .into_iter()
    .flatten()
    .min();
    let Some(index) = cutoff else {
        return redacted;
    };
    let prefix = &redacted[..index];
    // Drop the entire path token, including a possible drive or URI prefix.
    let prefix = if redacted[index..].starts_with(['/', '\\']) {
        &prefix[..prefix.rfind(char::is_whitespace).unwrap_or(0)]
    } else {
        prefix.trim_end()
    };
    if prefix.is_empty() {
        "<redacted>".to_owned()
    } else {
        format!("{prefix} <redacted>")
    }
}

fn conversion_refusal(receipt: &Value) -> ApplyPlanError {
    let data = &receipt["data"];
    let error = &receipt["error"];
    if receipt["command"] != "convert"
        || receipt["ok"] != false
        || data["ok"] != false
        || error.get("layer").is_some_and(|layer| !layer.is_string())
        || data["direction"] != "PACKAGE_TO_DESIGNER"
    {
        return invalid_export();
    }
    let kind_matches = |expected: &str| error.get("kind").is_none_or(|kind| kind == expected);
    let failure = match (
        error["code"].as_str(),
        data["provider_dispatched"].as_bool(),
    ) {
        (Some("environment_unavailable"), Some(false)) if kind_matches("environment") => {
            let Some(message) = error["message"].as_str().filter(|s| !s.trim().is_empty()) else {
                return invalid_export();
            };
            // Older runners identify the layer in the text, which can include
            // a private path. Classify it before hiding the path and its tail.
            let layer = error["layer"].as_str().or_else(|| {
                super::v13_infobase_exports::map_runner_detail(
                    "environment_unavailable",
                    None,
                    message,
                )
                .map(|layer| layer.as_str())
            });
            ApplyPlanError::provider_environment(conversion_message(message), layer)
        }
        (Some("platform_failure"), Some(true)) if kind_matches("platform") => ApplyPlanError::new(
            ApplyPlanErrorKind::ProviderUnavailable,
            "the 1C platform failed to convert the CFE to Designer XML",
        ),
        _ => return invalid_export(),
    };
    failure.at_path(INPUT)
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

#[cfg(test)]
mod tests {
    use super::super::v13_service::apply_plan_error_result;
    use super::*;

    fn refused() -> Value {
        json!({"command":"convert","ok":false,
          "data":{"ok":false,"direction":"PACKAGE_TO_DESIGNER","provider_dispatched":false},
          "error":{"code":"environment_unavailable","kind":"environment","layer":"platform",
                   "message":"no matching platform, password=private-value"}})
    }

    /// rule: INV.RUNTIME.RUNNER-ENVIRONMENT-LAYER
    /// rule: INV.WIRE.V13-REFUSAL-CHANNEL
    #[test]
    fn conversion_keeps_the_environment_layer_and_protects_private_details() {
        let mut receipt = refused();
        let result = apply_plan_error_result(&conversion_refusal(&receipt));
        assert_eq!(result.diagnostics[0]["code"], "provider_unavailable");
        assert_eq!(result.diagnostics[0]["detailCode"], "provider_absent");
        assert_eq!(
            result.data,
            Some(json!({"layer":"runner_environment","runnerCode":"environment_unavailable"}))
        );
        let message = result.diagnostics[0]["message"].as_str().unwrap();
        assert!(message.contains("check the installed 1C platform"));
        assert!(message.contains("no matching platform"));
        assert!(!message.contains("private-value"));

        receipt["error"]["message"] = json!("failed in /private/project/input.cfe");
        receipt["error"]["layer"] = json!("agent_endpoint");
        let result = apply_plan_error_result(&conversion_refusal(&receipt));
        assert_eq!(result.diagnostics[0]["detailCode"], "endpoint_unreachable");
        assert!(!serde_json::to_string(&result).unwrap().contains("/private"));
    }

    /// rule: INV.RUNTIME.RUNNER-ENVIRONMENT-LAYER
    #[test]
    fn legacy_conversion_uses_the_cause_before_hiding_paths() {
        let mut receipt = refused();
        receipt["error"].as_object_mut().unwrap().remove("layer");
        receipt["error"].as_object_mut().unwrap().remove("kind");
        receipt["error"]["message"] =
            json!("agent rejected the credentials of user 'Admin' (password=private/value)");
        let result = apply_plan_error_result(&conversion_refusal(&receipt));
        assert_eq!(result.diagnostics[0]["detailCode"], "credentials_rejected");
        let text = result.diagnostics[0]["message"].as_str().unwrap();
        assert!(text.contains("rejected the credentials of user"));
        assert!(!text.contains("private"));

        receipt["error"]["message"] = json!("connection to /private/path is unreachable: timeout");
        let result = apply_plan_error_result(&conversion_refusal(&receipt));
        assert_eq!(result.diagnostics[0]["detailCode"], "endpoint_unreachable");
        assert!(!serde_json::to_string(&result).unwrap().contains("/private"));
    }

    /// rule: INV.SAFETY.RUNTIME-SECRET-REDACTION
    #[test]
    fn conversion_never_forwards_private_runner_payloads() {
        for suffix in [
            r#"details={"password":"private-value"}"#,
            r#"Pwd="first;private-value""#,
            "--c private-value",
            "--c=private-value",
            "\nstdout: private-value",
            "\rstderr: private-value",
            r"C:\private-value\input.cfe",
        ] {
            let mut receipt = refused();
            receipt["error"]["message"] =
                json!(format!("utility 'ibcmd' not found in 8.5.4; {suffix}"));
            let result = apply_plan_error_result(&conversion_refusal(&receipt));
            let wire = serde_json::to_string(&result).unwrap();
            assert!(wire.contains("utility 'ibcmd' not found in 8.5.4"));
            assert!(!wire.contains("private-value"), "{suffix}");
        }
    }

    #[test]
    fn failed_platform_dispatch_is_distinct_from_an_invalid_export() {
        let mut receipt = refused();
        receipt["error"]["code"] = json!("platform_failure");
        receipt["error"]["kind"] = json!("platform");
        receipt["error"]["message"] = json!("failed in /private/project/input.cfe");
        assert_eq!(
            conversion_refusal(&receipt).kind(),
            ApplyPlanErrorKind::InvalidSource
        );
        receipt["data"]["provider_dispatched"] = json!(true);
        let failure = conversion_refusal(&receipt);
        assert_eq!(failure.kind(), ApplyPlanErrorKind::ProviderUnavailable);
        assert!(!failure.to_string().contains("/private"));
        assert!(failure.environment_failure().is_none());
    }

    #[test]
    fn inconsistent_conversion_receipts_never_claim_a_missing_platform() {
        for (pointer, value) in [
            ("/command", json!("push")),
            ("/ok", json!(true)),
            ("/data/ok", json!(true)),
            ("/data/direction", json!("DESIGNER_TO_PACKAGE")),
            ("/data/provider_dispatched", json!(true)),
            ("/error/code", json!("unknown")),
            ("/error/kind", json!("platform")),
            ("/error/layer", json!({})),
            ("/error/message", Value::Null),
        ] {
            let mut receipt = refused();
            *receipt.pointer_mut(pointer).unwrap() = value;
            assert_eq!(
                conversion_refusal(&receipt).kind(),
                ApplyPlanErrorKind::InvalidSource,
                "{pointer}"
            );
        }
    }
}
