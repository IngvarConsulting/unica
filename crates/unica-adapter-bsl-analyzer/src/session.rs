use crate::environment::BslEnvironment;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;
use unica_analysis_services::{backend::BslDiagnosticModel, persistent_provider_working_directory};
use unica_process::mcp_session::PersistentMcpSession;
use unica_source_contract::workspace::WorkspaceContext;
use unica_work_control::cancellation::{cancelled_error, CancellationToken};
use unica_workspace::{paths::normalize_path_identity, state_fs::short_private_runtime_dir};
const PROVIDER_STATE_KEY_DOMAIN: &[u8] = b"unica-provider-state-v1\0";
/// Keep the analyzer's Unix socket names within the platform path budget.
pub fn configure_bsl_analyzer_runtime_dir(command: &mut Command) -> Result<(), String> {
    if let Some(runtime_dir) = short_private_runtime_dir().map_err(|error| {
        format!("failed to prepare short runtime directory for bsl-analyzer: {error}")
    })? {
        command.env("XDG_RUNTIME_DIR", &runtime_dir);
    }
    Ok(())
}

pub fn bsl_analyzer_command(
    program: &Path,
    context: &WorkspaceContext,
    source_root: &Path,
) -> Result<Command, String> {
    bsl_analyzer_command_for_model(program, context, source_root, None)
}

fn bsl_analyzer_command_for_model(
    program: &Path,
    context: &WorkspaceContext,
    source_root: &Path,
    model: Option<&BslDiagnosticModel>,
) -> Result<Command, String> {
    let source_root = normalize_path_identity(source_root)?;
    let cache_dir = bsl_analyzer_cache_dir_for_model(context, &source_root, model)?;
    let mut command = Command::new(program);
    command
        .arg("mcp")
        .arg("serve")
        .arg("--profile")
        .arg("workspace")
        .arg("--source-dir")
        .arg(&source_root)
        .arg("--cache-dir")
        .arg(cache_dir)
        .arg("--mode")
        .arg("stdio")
        // bsl-analyzer 0.4 serves `references` only when the launch names it;
        // symbol lookups walk references through this session.
        .arg("--enable-tool")
        .arg("references")
        // Workspace profile otherwise promotes stdio to a persistent broker.
        // The helper must own the analyzer it retires after invalidation.
        .env("BSL_MCP_BROKER", "0")
        .current_dir(persistent_provider_working_directory(
            &context.workspace_root,
            &source_root,
        )?);
    if let Some(model) = model {
        command.args(diagnostic_arguments(model)?);
    }
    configure_bsl_analyzer_runtime_dir(&mut command)?;
    Ok(command)
}

pub(crate) fn diagnostic_arguments(model: &BslDiagnosticModel) -> Result<Vec<String>, String> {
    let path_arg = |path: &Path, identity| {
        let directory = unica_workspace::read::open_source_directory(path)
            .map_err(|_| "a diagnostic source root can no longer be retained".to_string())?;
        if directory.identity() != identity || directory.validate_named_identity().is_err() {
            return Err("a diagnostic source root changed before analyzer launch".to_string());
        }
        path.to_str()
            .map(str::to_owned)
            .ok_or_else(|| "a diagnostic source root is not UTF-8".to_string())
    };
    let mut args = Vec::new();
    if let Some((configuration, identity)) = &model.configuration {
        args.extend([
            "--configuration-root".to_owned(),
            path_arg(configuration, *identity)?,
        ]);
    }
    if let Some(external) = &model.external {
        let path = path_arg(&external.root, external.identity)?;
        args.extend([
            "--no-extensions".to_owned(),
            "--external".to_owned(),
            format!("{}={path}", external.name),
            "--external-depends-on".to_owned(),
            format!("{}=", external.name),
        ]);
        return Ok(args);
    }
    args.push("--no-externals".to_owned());
    for extension in &model.extensions {
        args.push("--extension".to_owned());
        args.push(format!(
            "{}={}",
            extension.name,
            path_arg(&extension.root, extension.identity)?
        ));
    }
    for extension in &model.extensions {
        for dependency in &extension.depends_on {
            args.push("--extension-depends-on".to_owned());
            args.push(format!("{}={dependency}", extension.name));
        }
    }
    Ok(args)
}

pub fn provider_state_key(workspace_root: &Path, source_root: &Path) -> Result<String, String> {
    let mut digest = Sha256::new();
    digest.update(PROVIDER_STATE_KEY_DOMAIN);
    digest.update(unica_workspace::paths::stable_path_identity_bytes(
        workspace_root,
    )?);
    digest.update([0]);
    digest.update(unica_workspace::paths::stable_path_identity_bytes(
        source_root,
    )?);
    Ok(format!("source-{:x}", digest.finalize()))
}

pub fn bsl_analyzer_cache_dir(
    context: &WorkspaceContext,
    source_root: &Path,
) -> Result<PathBuf, String> {
    bsl_analyzer_cache_dir_for_model(context, source_root, None)
}

fn bsl_analyzer_cache_dir_for_model(
    context: &WorkspaceContext,
    source_root: &Path,
    model: Option<&BslDiagnosticModel>,
) -> Result<PathBuf, String> {
    let workspace_root = normalize_path_identity(&context.workspace_root)?;
    let source_root = normalize_path_identity(source_root)?;
    let cache_root = normalize_path_identity(&context.cache_root)?;
    let legacy_key = provider_state_key(&workspace_root, &source_root)?;
    let key = match model {
        Some(model) => {
            let mut digest = Sha256::new();
            if model.configuration.is_some() {
                digest.update(b"unica-diagnostic-source-model-v1\0");
            } else {
                digest.update(b"unica-standalone-external-diagnostic-model-v1\0");
            }
            digest.update(legacy_key.as_bytes());
            if let Some((_, identity)) = &model.configuration {
                digest.update(identity.stable_bytes());
            }
            if let Some(external) = &model.external {
                digest.update(external.identity.stable_bytes());
            }
            for extension in &model.extensions {
                digest.update(extension.identity.stable_bytes());
            }
            for argument in diagnostic_arguments(model)? {
                digest.update((argument.len() as u64).to_le_bytes());
                digest.update(argument.as_bytes());
            }
            format!("diagnostics-{:x}", digest.finalize())
        }
        None => legacy_key,
    };
    let inside_indexed_source = |path: &Path| {
        use unica_workspace::paths::path_starts_with_host_root;
        path_starts_with_host_root(path, &source_root)
            || model.is_some_and(|model| {
                model
                    .configuration
                    .as_ref()
                    .is_some_and(|(root, _)| path_starts_with_host_root(path, root))
                    || model
                        .extensions
                        .iter()
                        .any(|set| path_starts_with_host_root(path, &set.root))
            })
    };
    let preferred = cache_root
        .join("providers")
        .join("bsl-analyzer")
        .join("owned-stdio")
        .join(&key);
    let preferred = normalize_path_identity(&preferred)?;
    if !inside_indexed_source(&preferred) {
        return Ok(preferred);
    }

    // The default cache root lives below the workspace. For sourceDir = "."
    // that would put analyzer databases back inside the indexed source tree,
    // recreating the defect this path is meant to prevent. Preserve the same
    // stable provider key, but place this exceptional case under the private
    // runtime root already used by the analyzer transport.
    let external_root = short_private_runtime_dir()
        .map_err(|error| {
            format!("failed to prepare external bsl-analyzer cache directory: {error}")
        })?
        .unwrap_or_else(|| std::env::temp_dir().join("unica-bsl"));
    let external = external_root
        .join("cache")
        .join("providers")
        .join("bsl-analyzer")
        .join("owned-stdio")
        .join(key);
    let external = normalize_path_identity(&external)?;
    if inside_indexed_source(&external) {
        return Err(
            "failed to place bsl-analyzer cache outside the indexed source tree".to_string(),
        );
    }
    Ok(external)
}

fn start_bsl_transport(
    context: &WorkspaceContext,
    source_root: &Path,
    cancellation: &CancellationToken,
    environment: &dyn BslEnvironment,
    model: Option<&BslDiagnosticModel>,
) -> Result<PersistentMcpSession, String> {
    if cancellation.is_cancelled() {
        return Err(cancelled_error("persistent MCP start stopped"));
    }
    let plugin_root = environment.find_plugin_root(&context.cwd).ok_or_else(|| {
        "could not locate Unica plugin root for workspace bsl-analyzer service".to_string()
    })?;
    let program = environment
        .resolve_bundled_tool(&plugin_root, "bsl-analyzer", true)?
        .program;
    let command = bsl_analyzer_command_for_model(&program, context, source_root, model)?;
    PersistentMcpSession::start_with_command(command, cancellation)
}

pub struct BslWorkspaceBackend {
    environment: std::sync::Arc<dyn BslEnvironment>,
}
impl BslWorkspaceBackend {
    pub fn new(environment: std::sync::Arc<dyn BslEnvironment>) -> Self {
        Self { environment }
    }
}
impl unica_analysis_services::backend::BslBackend for BslWorkspaceBackend {
    fn start(
        &self,
        context: &WorkspaceContext,
        source_root: &Path,
        cancel: &CancellationToken,
    ) -> Result<PersistentMcpSession, String> {
        start_bsl_transport(
            context,
            source_root,
            cancel,
            self.environment.as_ref(),
            None,
        )
    }

    fn diagnostic_model(
        &self,
        context: &WorkspaceContext,
        source_root: &Path,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<Option<BslDiagnosticModel>, String> {
        self.environment
            .diagnostic_model(context, source_root, false, checkpoint)
    }

    fn start_diagnostics(
        &self,
        context: &WorkspaceContext,
        source_root: &Path,
        model: &BslDiagnosticModel,
        cancellation: &CancellationToken,
    ) -> Result<PersistentMcpSession, String> {
        start_bsl_transport(
            context,
            source_root,
            cancellation,
            self.environment.as_ref(),
            Some(model),
        )
    }

    fn report_failure(&self, snapshot: unica_process::transport_failure::PrivateFailureSnapshot) {
        let stderr = std::io::stderr();
        let _ = crate::private_failure::write_record_to(&mut stderr.lock(), snapshot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unica_analysis_services::backend::BslDiagnosticExternal;

    #[test]
    fn replacing_external_root_rejects_old_launch_and_uses_a_new_cache() {
        let parent = normalize_path_identity(&std::env::temp_dir()).unwrap();
        let temp = tempfile::tempdir_in(parent).unwrap();
        let workspace = temp.path();
        let context = WorkspaceContext {
            workspace_root: workspace.into(),
            cwd: workspace.into(),
            cache_root: workspace.join("cache"),
            workspace_epoch: 0,
        };
        let base = workspace.join("base");
        let source = workspace.join("external");
        std::fs::create_dir(&base).unwrap();
        std::fs::create_dir(&source).unwrap();
        let identity = |p: &Path| {
            unica_workspace::read::open_source_directory(p)
                .unwrap()
                .identity()
        };
        let model = || BslDiagnosticModel {
            configuration: Some((base.clone(), identity(&base))),
            extensions: Vec::new(),
            external: Some(BslDiagnosticExternal {
                name: "Поставки".into(),
                root: source.clone(),
                identity: identity(&source),
            }),
        };
        let before = model();
        let cache = |model: &BslDiagnosticModel| {
            bsl_analyzer_cache_dir_for_model(&context, &source, Some(model)).unwrap()
        };
        let key = cache(&before);
        let mut standalone = before.clone();
        standalone.configuration = None;
        let available = diagnostic_arguments(&standalone).unwrap();
        assert_eq!(available, diagnostic_arguments(&before).unwrap()[2..]);
        let standalone_key = cache(&standalone);
        assert_ne!(key, standalone_key);

        std::fs::rename(&source, workspace.join("previous")).unwrap();
        std::fs::create_dir(&source).unwrap();
        assert!(diagnostic_arguments(&before).is_err());
        assert!(diagnostic_arguments(&standalone).is_err());
        assert_ne!(key, cache(&model()));
        standalone.external.as_mut().unwrap().identity = identity(&source);
        assert_ne!(standalone_key, cache(&standalone));
    }
}
