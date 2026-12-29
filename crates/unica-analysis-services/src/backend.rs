//! Typed provider bindings; service lanes and source leases stay with the service owner.
use std::path::Path;

use std::thread;

use unica_process::mcp_session::PersistentMcpSession;
use unica_process::transport_failure::PrivateFailureSnapshot;
use unica_source_contract::workspace::WorkspaceContext;
use unica_work_control::cancellation::CancellationToken;

use unica_workspace::policies::WorkspacePolicies;

pub trait ServiceEnvironment: Send + Sync {
    fn core_identity(&self) -> &str;
    fn verify_executable_build(&self, executable: &Path) -> Result<(), String>;
    fn find_plugin_root(&self, workspace: &Path) -> Option<std::path::PathBuf>;
    fn workspace_policies(&self) -> WorkspacePolicies;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BslDiagnosticModel {
    /// Общая точка отсчёта файловых идентификаторов составного графа.
    pub graph_source_dir: Option<std::path::PathBuf>,
    pub configuration_name: String,
    pub configuration: std::path::PathBuf,
    pub configuration_identity: unica_source_contract::read::FileIdentity,
    pub extensions: Vec<BslDiagnosticExtension>,
    pub external: Option<BslDiagnosticExternal>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BslDiagnosticExternal {
    pub name: String,
    pub root: std::path::PathBuf,
    pub identity: unica_source_contract::read::FileIdentity,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BslDiagnosticExtension {
    pub name: String,
    pub root: std::path::PathBuf,
    pub identity: unica_source_contract::read::FileIdentity,
    pub depends_on: Vec<String>,
}

pub trait BslBackend: Send + Sync + 'static {
    fn graph_model(
        &self,
        _context: &WorkspaceContext,
        _source_root: &Path,
        _checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<Option<BslDiagnosticModel>, String> {
        Ok(None)
    }

    fn prepare_graph_request(
        &self,
        _model: &BslDiagnosticModel,
        _selected: &Path,
        _args: &mut serde_json::Value,
    ) -> Result<(), String> {
        Ok(())
    }

    fn bind_graph(
        &self,
        _model: Option<&BslDiagnosticModel>,
        _selected: &Path,
        text: String,
        _checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<String, String> {
        Ok(text)
    }

    fn diagnostic_model(
        &self,
        _context: &WorkspaceContext,
        _source_root: &Path,
        _checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<Option<BslDiagnosticModel>, String> {
        Ok(None)
    }

    fn start_diagnostics(
        &self,
        context: &WorkspaceContext,
        source_root: &Path,
        _model: &BslDiagnosticModel,
        cancellation: &CancellationToken,
    ) -> Result<PersistentMcpSession, String> {
        self.start(context, source_root, cancellation)
    }
    fn start(
        &self,
        context: &WorkspaceContext,
        source_root: &Path,
        cancellation: &CancellationToken,
    ) -> Result<PersistentMcpSession, String>;
    fn report_failure(&self, snapshot: PrivateFailureSnapshot);
}

pub trait BackgroundTaskTracker: Send + Sync {
    fn track(&self, handle: thread::JoinHandle<()>);
}
