//! Admission, installation and local discovery of pinned dependencies.

use super::protocol::InvocationRequest;
use super::v13_infobase_exports::{
    missing_runner_rejection, resolve_bundled_runner, runner_rejection, runner_start_rejection,
    RunnerAbsence, RUNNER_OUTPUT_LIMIT,
};
use crate::application::v13::dependencies::{
    install_action, parse_request, Component, FrameworkPin, InstallRequestError,
    RequestedDependency,
};
use crate::application::v13::tool_catalog::PINNED_RUNNER;
use crate::domain::engine::MissingEngineRefusal;
use crate::infrastructure::{bundled_tools, engine_delivery, plugin_runtime, workspace};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::io;
use std::path::{Component as PathComponent, Path, PathBuf};
use unica_artifact_delivery::desk::{CanonicalDeliveryProgress, DeliveryDesk};
use unica_execution_contract::invocation::{DomainResult, SafeIdentityHash};
use unica_process::runner::{ProcessCommand, ProcessOutput, ProcessRunner, SystemProcessRunner};
use unica_refusal::RefusalCode;
use unica_source_contract::workspace::WorkspaceContext;
use unica_work_control::cancellation::CancellationToken;
use unica_workspace::paths::{
    host_path_relative_to, normalize_path_identity, strip_windows_extended_length_prefix,
};
use unica_workspace::read::{open_source_directory, SourceDirectory};
use unica_workspace::state_fs::StateDirectory;

pub(super) struct PreparedDependenciesInstall {
    context: WorkspaceContext,
    identity: SafeIdentityHash,
    directory: PathBuf,
    components: Vec<RequestedDependency>,
}

impl PreparedDependenciesInstall {
    pub(super) fn prepare(request: &InvocationRequest) -> Result<Self, Box<DomainResult>> {
        let components =
            parse_request(request.arguments()).map_err(|error| Box::new(request_refusal(error)))?;
        let context = workspace::discover_workspace(Some(PathBuf::from(request.workspace_hint())))
            .map_err(|_| Box::new(refuse(RefusalCode::InvalidState, "workspace unavailable")))?;
        let (identity, directory) = location(&context).ok_or_else(|| {
            Box::new(refuse(
                RefusalCode::InvalidState,
                "dependency cache unavailable",
            ))
        })?;
        Ok(Self {
            context,
            identity,
            directory,
            components,
        })
    }

    pub(super) fn workspace_identity_hash(&self) -> &SafeIdentityHash {
        &self.identity
    }

    pub(super) fn execute(
        &self,
        desk: &DeliveryDesk,
        cancellation: CancellationToken,
    ) -> DomainResult {
        let mut receipts = Vec::new();
        for &RequestedDependency { component, pin } in &self.components {
            if cancellation.is_cancelled() {
                return with_receipts(
                    refuse(RefusalCode::Cancelled, "dependency installation cancelled"),
                    receipts,
                );
            }
            let result = match pin {
                Some(pin) => self.install_framework(desk, component, &pin, &cancellation),
                None => install_engine(desk, &self.context.cwd, component, &cancellation),
            };
            match result {
                Ok(receipt) => receipts.push(receipt),
                Err(error) => return with_receipts(*error, receipts),
            }
        }
        let result = DomainResult::success("pinned dependencies are ready");
        with_receipts(result, receipts)
    }

    fn install_framework(
        &self,
        desk: &DeliveryDesk,
        component: Component,
        pin: &FrameworkPin,
        cancellation: &CancellationToken,
    ) -> Result<Value, Box<DomainResult>> {
        let cached = read_receipt(&self.directory, component, pin, cancellation);
        if cancellation.is_cancelled() {
            return Err(Box::new(refuse(
                RefusalCode::Cancelled,
                "dependency installation cancelled",
            )));
        }
        match cached {
            CachedFramework::Verified(relative) => {
                return Ok(artifact_result(
                    component,
                    pin,
                    self.directory.join(relative),
                    true,
                ));
            }
            CachedFramework::Invalid => {
                return Err(Box::new(refuse(
                    RefusalCode::InvalidState,
                    "the cached dependency could not be verified",
                )));
            }
            CachedFramework::Missing => {}
        }
        if !PINNED_RUNNER.pinned_dependency_download {
            return Err(Box::new(refuse(
                RefusalCode::UnsupportedOperation,
                "this Unica package does not include pinned dependency download",
            )));
        }
        let cwd = &self.context.cwd;
        let runner = match resolve_bundled_runner(cwd) {
            Err(RunnerAbsence::Missing(_)) => {
                install_engine(desk, cwd, Component::Runner, cancellation)?;
                resolve_bundled_runner(cwd)
            }
            found => found,
        }
        .map_err(|absence| Box::new(missing_runner_rejection(None, absence)))?;
        let cache = StateDirectory::open_or_create(&self.directory).map_err(|_| {
            Box::new(refuse(
                RefusalCode::InvalidState,
                "dependency cache unavailable",
            ))
        })?;
        let changed_cache = |_| {
            Box::new(refuse(
                RefusalCode::InvalidState,
                "dependency cache changed during installation",
            ))
        };
        cache.validate_named_identity().map_err(changed_cache)?;
        let cmd = ProcessCommand {
            program: runner.tool.program.clone(),
            args: vec![
                "--workdir".into(),
                cache.path().display().to_string(),
                "--json-message".into(),
                "tools".into(),
                "download".into(),
                component.name().into(),
                "--cache-only".into(),
                "--tag".into(),
                pin.tag.into(),
                "--sha256".into(),
                pin.asset_sha256.into(),
            ],
            cwd: self.context.workspace_root.clone(),
            env: vec![],
            env_remove: vec![],
            capture_limits: Some((RUNNER_OUTPUT_LIMIT, RUNNER_OUTPUT_LIMIT)),
            timeout: None,
            cancellation: cancellation.clone(),
        };
        // Downloads use their own cache. They never prepare or lock an infobase.
        let output = SystemProcessRunner
            .run_staged(&cmd)
            .map_err(|error| Box::new(runner_start_rejection(None, &error, &cmd.program)))?;
        let (relative, reused) = read_runner_result(&output, component, cache.path(), pin)?;
        cache.validate_named_identity().map_err(changed_cache)?;
        let verified = verify_artifact(&cache.as_source(), &relative, pin, cancellation);
        if cancellation.is_cancelled() {
            return Err(Box::new(refuse(
                RefusalCode::Cancelled,
                "dependency installation cancelled",
            )));
        }
        if !verified {
            return Err(Box::new(refuse(
                RefusalCode::InvalidResult,
                "the installed dependency failed verification",
            )));
        }
        let bytes = serde_json::to_vec(&relative).map_err(|_| {
            Box::new(refuse(
                RefusalCode::InvalidResult,
                "the installed dependency path could not be encoded",
            ))
        })?;
        let stage = format!(".receipt-{}", uuid::Uuid::new_v4());
        cache
            .replace_regular_child_atomically(
                OsStr::new(&stage),
                OsStr::new(&receipt_name(component, pin)),
                &bytes,
            )
            .map_err(|_| {
                Box::new(refuse(
                    RefusalCode::ProviderFailed,
                    "could not retain the dependency receipt",
                ))
            })?;
        Ok(artifact_result(
            component,
            pin,
            cache.path().join(relative),
            reused,
        ))
    }
}

fn location(context: &WorkspaceContext) -> Option<(SafeIdentityHash, PathBuf)> {
    let root = normalize_path_identity(&context.workspace_root).ok()?;
    let mut digest = Sha256::new();
    digest.update(b"unica-dependencies-v1\0");
    digest.update(root.as_os_str().as_encoded_bytes());
    let identity = SafeIdentityHash::from_sha256(digest.finalize().into());
    let cache = unica_bootstrap::provider_state_root().ok()?;
    let cache = normalize_path_identity(&cache).ok()?;
    let directory = cache.join("dependencies");
    Some((identity, directory))
}

/// Derive both discovery surfaces from the same retained facts. Merely
/// inspecting a project never runs the download command or the 1C platform.
pub(super) fn add_workspace_dependencies(
    context: &WorkspaceContext,
    result: &mut DomainResult,
    cancellation: &CancellationToken,
) {
    let directory = location(context).map(|(_, path)| path);
    let plugin = plugin_runtime::find_plugin_root(&context.cwd);
    let runner_available = PINNED_RUNNER.pinned_dependency_download
        && plugin.as_deref().is_some_and(|root| {
            bundled_tools::declared_tool_at_version(root, "v8-runner", PINNED_RUNNER.version)
                .is_some_and(|tool| tool.available())
        });
    let mut entries = Vec::new();
    for component in Component::ALL {
        let (version, state) = if let Some(pin) = component.framework() {
            let state = match directory
                .as_ref()
                .map(|path| read_receipt(path, component, &pin, cancellation))
            {
                Some(CachedFramework::Verified(_)) => "installed",
                Some(CachedFramework::Missing) if runner_available => "missing",
                _ => "unavailable",
            };
            (Some(pin.tag.to_owned()), state)
        } else if let Some(root) = plugin.as_deref() {
            let name = component.name();
            let pin = bundled_tools::bundled_tool_version(root, name).ok();
            let state = pin.as_deref().map_or("unavailable", |version| {
                engine_state(root, name, version, cancellation)
            });
            (pin, state)
        } else {
            (None, "unavailable")
        };
        let mut entry =
            json!({"component": component.name(), "pinnedVersion": version, "state": state});
        if state == "missing" {
            let action = install_action(component);
            entry["can"] = action.clone();
            result.next.push(action);
        }
        entries.push(entry);
    }
    if let Some(Value::Object(data)) = result.data.as_mut() {
        data.insert("dependencies".into(), Value::Array(entries));
    }
}

fn engine_state(root: &Path, name: &str, pin: &str, stop: &CancellationToken) -> &'static str {
    // Locate the manifest-selected file first and hash it once through the retained root.
    // The dry-run fallback carries warnings and cannot prove an installed engine.
    let located = bundled_tools::resolve_bundled_tool_with_root(root, name, false)
        .ok()
        .filter(|(tool, _)| tool.warnings.is_empty() && tool.missing.is_none());
    if let Some((tool, install_root)) = located {
        let proof = bundled_tools::bundled_tool_sha256(root, name).and_then(|expected| {
            installed_engine_hash(&install_root, &tool.program, stop)
                .map(|actual| (expected, actual))
        });
        match proof {
            Some((expected, actual)) if actual.eq_ignore_ascii_case(&expected) => {
                #[cfg(unix)]
                if !bundled_tools::can_execute_bundled_tool(&tool.program) {
                    return "unavailable";
                }
                return "installed";
            }
            None => return "unavailable",
            Some(_) => {}
        }
    }
    if !stop.is_cancelled() && bundled_tools::can_deliver_engine(root, name, pin) {
        "missing"
    } else {
        "unavailable"
    }
}

pub(super) fn with_engine_install_action(
    mut result: DomainResult,
    plugin_root: &Path,
    engine: &str,
) -> DomainResult {
    let Some(component) = Component::named(engine) else {
        return result;
    };
    let missing = result.data.as_ref().is_some_and(|data| {
        data["tool"] == engine && matches!(data["stage"].as_str(), Some("delivery" | "checksum"))
    });
    if missing
        && engine_delivery::order_for(plugin_root, engine)
            .is_some_and(|order| order.prepare().is_ok())
    {
        result.next.push(install_action(component));
    }
    result
}

fn install_engine(
    desk: &DeliveryDesk,
    cwd: &Path,
    component: Component,
    cancellation: &CancellationToken,
) -> Result<Value, Box<DomainResult>> {
    let name = component.name();
    let plugin = plugin_runtime::find_plugin_root(cwd)
        .ok_or_else(|| Box::new(bundled_tools::plugin_root_missing(name).refusal(None)))?;
    let existing = bundled_tools::resolve_bundled_tool_with_root(&plugin, name, true);
    let reused = existing.is_ok();
    let (tool, root) = match existing {
        Ok(tool) => tool,
        Err(_) => {
            let order = engine_delivery::order_for(&plugin, name).ok_or_else(|| {
                let reason = bundled_tools::engine_absence(&plugin, name)
                    .unwrap_or_else(|| bundled_tools::plugin_root_missing(name));
                Box::new(reason.refusal(None))
            })?;
            let progress = CanonicalDeliveryProgress::default();
            let state = order.deliver_to_completion(desk, cancellation, &progress);
            if cancellation.is_cancelled() {
                return Err(Box::new(refuse(
                    RefusalCode::Cancelled,
                    "dependency installation cancelled",
                )));
            }
            if let Some(result) =
                engine_delivery::canonical_engine_delivery_result(state, &progress, &plugin, name)
            {
                return Err(Box::new(result));
            }
            bundled_tools::resolve_bundled_tool_with_root(&plugin, name, true).map_err(|_| {
                Box::new(refuse(
                    RefusalCode::ProviderFailed,
                    "installed engine did not pass manifest verification",
                ))
            })?
        }
    };
    let version = bundled_tools::bundled_tool_version(&plugin, name).map_err(|_| {
        Box::new(refuse(
            RefusalCode::InvalidResult,
            "the engine manifest has no version",
        ))
    })?;
    let path = tool.program;
    let sha256 = installed_engine_hash(&root, &path, cancellation).ok_or_else(|| {
        Box::new(refuse(
            RefusalCode::InvalidResult,
            "the installed engine could not be read",
        ))
    })?;
    Ok(
        json!({"component": name, "version": version, "path": path, "sha256": sha256, "reused": reused}),
    )
}

// The configured installation root may sit under a host alias such as macOS
// /var. Resolve that root only; every component of the binary path below it
// is opened relative to the retained directory without following links.
fn installed_engine_hash(
    root: &Path,
    path: &Path,
    cancellation: &CancellationToken,
) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let owner = open_source_directory(&normalize_path_identity(root).ok()?).ok()?;
    hash_file(&owner, relative, cancellation)
}

fn receipt_name(component: Component, pin: &FrameworkPin) -> String {
    format!("{}-{}-{}.json", component.name(), pin.tag, pin.asset_sha256)
}

enum CachedFramework {
    Missing,
    Verified(PathBuf),
    Invalid,
}

fn read_receipt(
    directory: &Path,
    component: Component,
    pin: &FrameworkPin,
    cancellation: &CancellationToken,
) -> CachedFramework {
    let owner = match open_source_directory(directory) {
        Ok(owner) => owner,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return CachedFramework::Missing,
        Err(_) => return CachedFramework::Invalid,
    };
    let bytes = match owner.read_relative_regular_bounded(
        Path::new(&receipt_name(component, pin)),
        RUNNER_OUTPUT_LIMIT,
    ) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return CachedFramework::Missing,
        Err(_) => return CachedFramework::Invalid,
    };
    let Ok(relative) = serde_json::from_slice::<PathBuf>(&bytes) else {
        return CachedFramework::Invalid;
    };
    if verify_artifact(&owner, &relative, pin, cancellation) {
        return CachedFramework::Verified(relative);
    }
    CachedFramework::Invalid
}

fn verify_artifact(
    owner: &SourceDirectory,
    relative: &Path,
    pin: &FrameworkPin,
    cancellation: &CancellationToken,
) -> bool {
    is_artifact_path(relative, pin.suffix)
        && hash_file(owner, relative, cancellation).as_deref() == Some(pin.artifact_sha256)
        && owner.validate_named_identity().is_ok()
}

fn is_artifact_path(path: &Path, suffix: &str) -> bool {
    path.components()
        .all(|part| matches!(part, PathComponent::Normal(_)))
        && path
            .extension()
            .is_some_and(|actual| actual.eq_ignore_ascii_case(suffix))
}

fn hash_file(
    owner: &SourceDirectory,
    relative: &Path,
    cancellation: &CancellationToken,
) -> Option<String> {
    let mut hasher = Sha256::new();
    owner
        .visit_relative_regular_chunks(
            relative,
            &mut || {
                if cancellation.is_cancelled() {
                    Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "installation cancelled",
                    ))
                } else {
                    Ok(())
                }
            },
            &mut |chunk: &[u8]| {
                hasher.update(chunk);
                Ok(())
            },
        )
        .ok()?;
    Some(format!("{:x}", hasher.finalize()))
}

fn read_runner_result(
    output: &ProcessOutput,
    component: Component,
    directory: &Path,
    pin: &FrameworkPin,
) -> Result<(PathBuf, bool), Box<DomainResult>> {
    let invalid = || {
        Box::new(refuse(
            RefusalCode::InvalidResult,
            "the runner returned an invalid dependency receipt",
        ))
    };
    if output.cancelled {
        return Err(Box::new(refuse(
            RefusalCode::Cancelled,
            "dependency installation cancelled",
        )));
    }
    if output.stdout_truncated || output.stdout_had_invalid_utf8 {
        return Err(invalid());
    }
    let wire: Value = serde_json::from_str(&output.stdout).map_err(|_| invalid())?;
    if wire["ok"] == false {
        let error = &wire["error"];
        let mut result = runner_rejection(
            None,
            error["code"].as_str().unwrap_or("unknown"),
            None,
            format!(
                "the pinned {} dependency could not be installed",
                component.name()
            ),
        );
        if wire["command"] == "tools download" {
            result
                .diagnostics
                .extend(download_failure_diagnostic(error));
        }
        return Err(Box::new(result));
    }
    if !output.status_success || wire["ok"] != true || wire["command"] != "tools download" {
        return Err(invalid());
    }
    let data = &wire["data"];
    if data["mode"] != "cache-only"
        || data["tool"] != component.name()
        || data["tag"] != pin.tag
        || data["asset"]["name"] != pin.asset
        || data["asset"]["sha256"] != pin.asset_sha256
        || data["artifact"]["sha256"] != pin.artifact_sha256
    {
        return Err(invalid());
    }
    let path = Path::new(data["artifact"]["path"].as_str().ok_or_else(invalid)?);
    let path = strip_windows_extended_length_prefix(path);
    let directory = strip_windows_extended_length_prefix(directory);
    let relative = host_path_relative_to(&path, &directory)
        .filter(|path| is_artifact_path(path, pin.suffix))
        .ok_or_else(invalid)?;
    let reused = data["reused"].as_bool().ok_or_else(invalid)?;
    Ok((relative, reused))
}

fn artifact_result(component: Component, pin: &FrameworkPin, path: PathBuf, reused: bool) -> Value {
    json!({
        "component": component.name(),
        "version": pin.tag,
        "asset": pin.asset,
        "assetSha256": pin.asset_sha256,
        "sha256": pin.artifact_sha256,
        "path": path,
        "reused": reused
    })
}

fn download_failure_diagnostic(error: &Value) -> Option<Value> {
    let (code, message) = match error["download_reason"].as_str()? {
        "release_not_found" | "asset_not_found" => (
            "dependency_release_not_found",
            "The provider could not find the pinned release or its artifact",
        ),
        "download_unavailable" => (
            "dependency_download_unavailable",
            "The provider could not download the pinned artifact",
        ),
        "checksum_mismatch" => (
            "dependency_checksum_mismatch",
            "The downloaded artifact did not match the confirmed checksum",
        ),
        _ => return None,
    };
    Some(json!({"code": code, "at": "components", "message": message}))
}

fn request_refusal(error: InstallRequestError) -> DomainResult {
    let at = Some("version".to_owned());
    match error {
        InstallRequestError::BadComponents(message) => refuse(RefusalCode::BadValue, message),
        InstallRequestError::BadVersion => {
            DomainResult::canonical_rejection(at, RefusalCode::BadValue, "version must be a string")
        }
        InstallRequestError::UnsupportedVersionSelection => DomainResult::canonical_rejection(
            at,
            RefusalCode::UnsupportedOperation,
            "version can only select a release of the single component yaxunit",
        ),
        InstallRequestError::PinUnavailable => {
            let mut result = DomainResult::canonical_rejection(
                at,
                RefusalCode::UnsupportedOperation,
                "this Unica package has no confirmed pin for the requested YAxUnit version",
            );
            result.diagnostics.push(json!({
                "code": "dependency_pin_unavailable",
                "at": "version",
                "message": "Only release versions confirmed by this Unica package can be installed",
            }));
            result
        }
    }
}

fn refuse(code: RefusalCode, message: impl Into<String>) -> DomainResult {
    DomainResult::canonical_rejection(None, code, message)
}

fn with_receipts(mut result: DomainResult, receipts: Vec<Value>) -> DomainResult {
    if let Some(Value::Object(data)) = result.data.as_mut() {
        data.insert("components".into(), Value::Array(receipts));
    } else {
        result.data = Some(json!({"components": receipts}));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use unica_execution::invocation_store::ToolIdentity;

    /// rule: CTR.WIRE.DEPENDENCY-INSTALL
    #[test]
    fn unsupported_dependency_versions_are_refused_before_cache_access() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("absent-workspace");
        for (arguments, code, cause) in [
            (
                json!({"components":["yaxunit"],"version":"latest"}),
                "unsupported_operation",
                Some("dependency_pin_unavailable"),
            ),
            (
                json!({"components":["vanessa"],"version":"1.2.043.1"}),
                "unsupported_operation",
                None,
            ),
            (
                json!({"components":["yaxunit","v8-runner"],"version":"25.04"}),
                "unsupported_operation",
                None,
            ),
            (
                json!({"components":["yaxunit"],"version":25}),
                "bad_value",
                None,
            ),
        ] {
            let request = InvocationRequest::new(
                ToolIdentity::DependenciesInstall,
                arguments,
                workspace.to_string_lossy(),
                0,
            )
            .unwrap();
            let refusal = PreparedDependenciesInstall::prepare(&request)
                .err()
                .expect("the selector must be rejected during admission");
            assert_eq!(refusal.at.as_deref(), Some("version"), "{refusal:?}");
            assert_eq!(refusal.diagnostics[0]["code"], code);
            assert_eq!(
                refusal
                    .diagnostics
                    .get(1)
                    .and_then(|entry| entry["code"].as_str()),
                cause
            );
            if cause.is_some() {
                assert_eq!(refusal.diagnostics[1]["at"], "version");
            }
            assert!(refusal.data.is_none());
        }
        assert!(!workspace.exists());
    }

    fn successful_output(wire: &Value) -> ProcessOutput {
        ProcessOutput {
            status_success: true,
            status: "exit code: 0".into(),
            stdout: wire.to_string(),
            stderr: String::new(),
            timed_out: false,
            cancelled: false,
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_had_invalid_utf8: false,
            stderr_had_invalid_utf8: false,
        }
    }

    /// rule: CTR.WIRE.DEPENDENCY-INSTALL
    #[test]
    fn pinned_download_accepts_only_known_reported_failure_reasons() {
        let directory = Path::new("unused-cache");
        let pin = Component::Yaxunit.framework().unwrap();
        for (command, reason, expected) in [
            (
                "tools download",
                Some("release_not_found"),
                Some("dependency_release_not_found"),
            ),
            (
                "tools download",
                Some("asset_not_found"),
                Some("dependency_release_not_found"),
            ),
            (
                "tools download",
                Some("download_unavailable"),
                Some("dependency_download_unavailable"),
            ),
            (
                "tools download",
                Some("checksum_mismatch"),
                Some("dependency_checksum_mismatch"),
            ),
            ("tools download", Some("unknown_reason"), None),
            ("tools download", None, None),
            ("convert", Some("checksum_mismatch"), None),
        ] {
            let mut wire = json!({
                "ok": false,
                "command": command,
                "error": {"code": "runtime_failure", "message": "synthetic provider text"}
            });
            if let Some(reason) = reason {
                wire["error"]["download_reason"] = json!(reason);
            }
            let mut output = successful_output(&wire);
            output.status_success = false;
            let result = read_runner_result(&output, Component::Yaxunit, directory, &pin)
                .expect_err("the provider refused the download");
            assert_eq!(result.diagnostics[0]["code"], "provider_failed");
            assert_eq!(
                result
                    .diagnostics
                    .get(1)
                    .and_then(|entry| entry["code"].as_str()),
                expected
            );
            if expected.is_some() {
                assert_eq!(result.diagnostics[1]["at"], "components");
            }
            assert!(!result.summary.contains("synthetic provider text"));
        }
    }

    #[test]
    fn engine_hash_accepts_an_alias_above_the_installation_root() {
        use unica_workspace::test_support::{
            create_directory_link_fixture_for_test, create_file_link_fixture_for_test,
            FileLinkFixtureOutcome,
        };

        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().join("real");
        let alias = temp.path().join("alias");
        let root = alias.join("cache");
        std::fs::create_dir_all(real.join("cache/bin")).unwrap();
        if create_directory_link_fixture_for_test(&real, &alias).unwrap()
            != FileLinkFixtureOutcome::Created
        {
            unica_process::test_support::skip_without_host_capability(
                unica_process::test_support::HostCapability::Symlink,
                "simulating a host directory alias requires symlink support",
            );
            return;
        }
        let program = root.join("bin/engine");
        std::fs::write(&program, b"engine").unwrap();
        let cancellation = CancellationToken::new();
        assert_eq!(
            installed_engine_hash(&root, &program, &cancellation),
            Some(format!("{:x}", Sha256::digest(b"engine")))
        );
        let linked = root.join("bin/linked");
        assert_eq!(
            create_file_link_fixture_for_test(&program, &linked).unwrap(),
            FileLinkFixtureOutcome::Created
        );
        assert_eq!(installed_engine_hash(&root, &linked, &cancellation), None);
    }

    /// rule: CTR.WIRE.DEPENDENCY-INSTALL
    #[test]
    fn cached_artifact_requires_its_exact_pin_and_verified_bytes() {
        let cache = tempfile::tempdir().unwrap();
        let directory = normalize_path_identity(cache.path()).unwrap();
        let payload = b"fixture extension";
        let pin = FrameworkPin {
            tag: "25.12",
            asset: "YAxUnit-25.12.cfe",
            asset_sha256: "62a4a7e64b905cef897394b77b63048cd47137349231bf45a15a6782261800a9",
            artifact_sha256: "62a4a7e64b905cef897394b77b63048cd47137349231bf45a15a6782261800a9",
            suffix: "cfe",
        };
        let path = directory.join(pin.asset);
        std::fs::write(&path, payload).unwrap();
        let wire = json!({
            "ok": true,
            "command": "tools download",
            "data": {
                "mode": "cache-only",
                "tool": "yaxunit",
                "tag": pin.tag,
                "asset": {"id": 1, "name": pin.asset, "sha256": pin.asset_sha256},
                "artifact": {"path": path, "sha256": pin.artifact_sha256},
                "reused": false
            }
        });
        let (relative, reused) = read_runner_result(
            &successful_output(&wire),
            Component::Yaxunit,
            &directory,
            &pin,
        )
        .unwrap();
        let cancellation = CancellationToken::new();
        let owner = open_source_directory(&directory).unwrap();
        assert!(!reused);
        assert!(verify_artifact(&owner, &relative, &pin, &cancellation));
        std::fs::write(
            directory.join(receipt_name(Component::Yaxunit, &pin)),
            serde_json::to_vec(&relative).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            read_receipt(&directory, Component::Yaxunit, &pin, &cancellation),
            CachedFramework::Verified(_)
        ));
        std::fs::write(&path, b"changed extension").unwrap();
        assert!(matches!(
            read_receipt(&directory, Component::Yaxunit, &pin, &cancellation),
            CachedFramework::Invalid
        ));
        std::fs::write(&path, payload).unwrap();

        for (location, value) in [
            ("/data/tool", json!("vanessa")),
            ("/data/mode", json!("download")),
            ("/data/asset/sha256", json!("wrong asset hash")),
            ("/data/artifact/sha256", json!("wrong artifact hash")),
            (
                "/data/artifact/path",
                json!(directory.join("../YAxUnit.cfe")),
            ),
            ("/data/artifact/path", json!("relative.cfe")),
        ] {
            let mut changed = wire.clone();
            *changed.pointer_mut(location).unwrap() = value;
            assert!(
                read_runner_result(
                    &successful_output(&changed),
                    Component::Yaxunit,
                    &directory,
                    &pin,
                )
                .is_err(),
                "{location}"
            );
        }
    }
}
