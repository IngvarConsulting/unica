//! Trusted provider bindings and the captured executable build identity.
use super::{bundled_tools, plugin_runtime, source_roots, source_workspace, workspace};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use unica_analysis_services::backend::ServiceEnvironment;
use unica_artifact_delivery::engine::{BundledTool, BundledToolError, MissingEngine};
use unica_code_intelligence::source_locations::SearchSourceBindings;
use unica_daemon_protocol::identity::{verify_executable_build, CoreIdentity};
use unica_execution_contract::adapter_outcome::AdapterOutcome;
use unica_source_contract::workspace::{ResolvedSourceRoot, WorkspaceContext};
use unica_workspace::policies::WorkspacePolicies;

struct CapturedServiceEnvironment {
    build: CoreIdentity,
}
impl ServiceEnvironment for CapturedServiceEnvironment {
    fn core_identity(&self) -> &str {
        self.build.as_str()
    }
    fn verify_executable_build(&self, executable: &Path) -> Result<(), String> {
        verify_executable_build(executable, &self.build)
    }
    fn find_plugin_root(&self, cwd: &Path) -> Option<PathBuf> {
        plugin_runtime::find_plugin_root(cwd)
    }
    fn workspace_policies(&self) -> WorkspacePolicies {
        source_workspace::policies()
    }
}
pub(crate) fn service_environment() -> Arc<dyn ServiceEnvironment> {
    Arc::new(CapturedServiceEnvironment {
        build: CoreIdentity::production(),
    })
}
pub(crate) fn service_manager() -> unica_analysis_services::WorkspaceServiceManager<'static> {
    unica_analysis_services::WorkspaceServiceManager::new(service_environment())
}
pub(crate) struct AnalysisEnvironment;
static ANALYSIS_ENVIRONMENT: AnalysisEnvironment = AnalysisEnvironment;
pub(crate) fn environment() -> &'static AnalysisEnvironment {
    &ANALYSIS_ENVIRONMENT
}
impl unica_adapter_bsl_analyzer::environment::BslEnvironment for AnalysisEnvironment {
    fn graph_model(
        &self,
        context: &WorkspaceContext,
        source_root: &Path,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<Option<unica_analysis_services::backend::BslDiagnosticModel>, String> {
        super::analyzer_source_graph::resolve_graph(context, source_root, checkpoint)
    }
    fn diagnostic_model(
        &self,
        context: &WorkspaceContext,
        source_root: &Path,
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<Option<unica_analysis_services::backend::BslDiagnosticModel>, String> {
        super::analyzer_source_graph::resolve(context, source_root, checkpoint)
    }
    fn find_plugin_root(&self, cwd: &Path) -> Option<PathBuf> {
        plugin_runtime::find_plugin_root(cwd)
    }
    fn resolve_bundled_tool(
        &self,
        root: &Path,
        tool: &str,
        allow_download: bool,
    ) -> Result<BundledTool, BundledToolError> {
        bundled_tools::resolve_bundled_tool(root, tool, allow_download)
    }
    fn missing_engine(&self, root: &Path, tool: &str) -> Option<MissingEngine> {
        bundled_tools::missing_engine(root, tool)
    }
    fn bundled_tool_version(&self, root: &Path, tool: &str) -> Result<String, String> {
        bundled_tools::bundled_tool_version(root, tool)
    }
    fn resolve_source_root(
        &self,
        context: &WorkspaceContext,
        explicit: Option<&str>,
    ) -> Result<ResolvedSourceRoot, String> {
        source_roots::resolve_source_root(context, explicit)
    }
    fn discover_workspace(&self, cwd: Option<PathBuf>) -> Result<WorkspaceContext, String> {
        workspace::discover_workspace(cwd)
    }
    fn service_environment(&self) -> Arc<dyn ServiceEnvironment> {
        service_environment()
    }
    fn dry_run_outcome(
        &self,
        tool_name: &str,
        label: &str,
        mutating: bool,
        bundled_tool: BundledTool,
        command: Vec<String>,
    ) -> AdapterOutcome {
        super::internal_adapters::dry_run_outcome(tool_name, label, mutating, bundled_tool, command)
    }
    fn cli_args(&self, args: &Map<String, Value>, redact: bool) -> Result<Vec<String>, String> {
        super::internal_adapters::cli_args(args, redact)
    }
}

pub fn project_declaration_revision(
    workspace: &Path,
    checkpoint: &mut dyn FnMut() -> Result<(), String>,
) -> Result<Option<[u8; 32]>, String> {
    use sha2::{Digest, Sha256};
    use unica_source_contract::read::{SelectionRegularObservation, SourceSelectionReadPass};
    let mut pass = unica_workspace::selection_evidence::open_source_selection_read_pass(workspace)?;
    match pass.observe_regular_unbounded(Path::new("v8project.yaml"), checkpoint)? {
        SelectionRegularObservation::Exact(bytes) => {
            Ok(Some(Sha256::digest(bytes.as_ref()).into()))
        }
        SelectionRegularObservation::Absent => Ok(None),
        _ => Err("the project declaration is not a retained regular file".into()),
    }
}

pub fn refresh_diagnostic_sessions(context: &WorkspaceContext) {
    service_manager().refresh_diagnostic_sessions(context);
}

pub(crate) fn source_bindings() -> SearchSourceBindings {
    SearchSourceBindings {
        resolver: super::platform_xml_source_targets::locate_platform_xml_source_path,
        engine_absent: provider_engine_absent,
    }
}
fn provider_engine_absent(cwd: &Path, tool: &str) -> bool {
    match plugin_runtime::find_plugin_root(cwd) {
        None => true,
        Some(plugin_root) => bundled_tools::engine_absence(&plugin_root, tool).is_some(),
    }
}
static BSL_CLIENT: unica_adapter_bsl_analyzer::provider::WorkspaceBslToolClient =
    unica_adapter_bsl_analyzer::provider::WorkspaceBslToolClient {
        environment: service_environment,
    };
static BSL_DIAGNOSTIC_BACKEND:
    unica_adapter_bsl_analyzer::diagnostics::WorkspaceBslDiagnosticBackend =
    unica_adapter_bsl_analyzer::diagnostics::WorkspaceBslDiagnosticBackend {
        environment: &ANALYSIS_ENVIRONMENT,
    };
pub fn bsl_provider() -> unica_adapter_bsl_analyzer::provider::BslAnalyzerProvider<'static> {
    unica_adapter_bsl_analyzer::provider::BslAnalyzerProvider::new(&BSL_CLIENT, source_bindings())
}
/// The analyzer behind the symbol port for one source set.
pub fn bsl_symbols(
    context: unica_code_intelligence::model::CodeIntelligenceContext,
) -> unica_adapter_bsl_analyzer::symbols::BslAnalyzerSymbols<'static> {
    unica_adapter_bsl_analyzer::symbols::BslAnalyzerSymbols::new(&BSL_CLIENT, context)
}

/// Members of the platform's global context from the help of the
/// installation at `root`, for completion in the editor.
pub fn platform_members(
    root: &Path,
) -> Result<Vec<unica_code_intelligence::completion::PlatformMember>, String> {
    use unica_documentation_sources::platform_help::provider::{
        global_context_members, GlobalContextMemberKind,
    };
    Ok(global_context_members(root)?
        .into_iter()
        .map(
            |member| unica_code_intelligence::completion::PlatformMember {
                method: member.kind == GlobalContextMemberKind::Method,
                name: member.name_ru,
                english_name: member.name_en,
                description: member.description,
                parameters: member.parameters,
            },
        )
        .collect())
}

/// The editor uses the same syntax help as documentation, with the typed
/// catalog cached per installed platform build.
pub fn platform_completion(
    root: &Path,
) -> Result<unica_code_intelligence::completion::PlatformCompletion, String> {
    use unica_bsl_types::{load_or_build, Containers};
    use unica_documentation_sources::platform_help::{
        corpus::PlatformHelpPages, installation::discover,
    };

    let catalog = (|| {
        let russian = discover(root, "ru").ok()?;
        let english = discover(root, "en").ok()?;
        let containers = Containers {
            russian: russian.syntax_context.containers.into_iter().next()?,
            english: english.syntax_context.containers.into_iter().next()?,
        };
        let state = unica_bootstrap::provider_state_root().ok()?;
        load_or_build(&russian.version, &containers, &state, &PlatformHelpPages).ok()
    })();
    use unica_code_intelligence::completion::{PlatformCompletion, PlatformMember};
    let globals = match catalog
        .as_ref()
        .and_then(|catalog| catalog.type_by_id("objects/Global context"))
    {
        Some(global) => global
            .methods
            .iter()
            .map(|method| PlatformMember {
                method: true,
                name: method.ru.clone(),
                english_name: Some(method.en.clone()),
                description: method.description.clone(),
                parameters: method
                    .variants
                    .first()
                    .into_iter()
                    .flat_map(|variant| &variant.params)
                    .map(|parameter| parameter.ru.clone())
                    .collect(),
            })
            .chain(global.properties.iter().map(|property| PlatformMember {
                method: false,
                name: property.ru.clone(),
                english_name: Some(property.en.clone()),
                description: property.description.clone(),
                parameters: Vec::new(),
            }))
            .collect(),
        None => platform_members(root)?,
    };
    Ok(PlatformCompletion { globals, catalog })
}

/// The host of long analysis work: one shared piece of work per engine,
/// target and capability set, owned by the daemon for its lifetime.
pub mod provider_host {
    pub use unica_analysis_services::provider_host::{
        LongWorkFailure, ProviderHostKey, ProviderHostOwner,
    };
}

/// The engine of candidate lines for the literal text search.
pub fn candidate_lines() -> &'static dyn unica_code_intelligence::candidate_lines::CandidateLines {
    static LINES: std::sync::OnceLock<unica_adapter_lexical::lines::GitCandidateLines> =
        std::sync::OnceLock::new();
    LINES.get_or_init(|| {
        unica_adapter_lexical::lines::GitCandidateLines::new(
            unica_process::runner::system_process_runner(),
        )
    })
}
pub(crate) fn lexical_provider() -> unica_adapter_lexical::GitGrepProvider<'static> {
    unica_adapter_lexical::GitGrepProvider::new(source_bindings())
}
pub(crate) fn diagnostic_provider(
) -> unica_adapter_bsl_analyzer::diagnostics::BslAnalyzerDiagnosticProvider<'static> {
    unica_adapter_bsl_analyzer::diagnostics::BslAnalyzerDiagnosticProvider::new(
        &BSL_DIAGNOSTIC_BACKEND,
        crate::infrastructure::diagnostics::findings_module_path,
    )
}
pub fn run_workspace_service(args: &[String]) -> Result<(), String> {
    unica_analysis_services::run_workspace_service_from_args(
        args,
        Arc::new(
            unica_adapter_bsl_analyzer::session::BslWorkspaceBackend::new(Arc::new(
                AnalysisEnvironment,
            )),
        ),
        service_environment(),
    )
}

/// Diagnostics providers behind the `diagnostics` port that record or fail
/// the analysis deadline.
#[cfg(any(test, feature = "test-support"))]
pub mod diagnostics_probe {
    pub use unica_adapter_bsl_analyzer::adapter::AnalyzerRunFailureKind;
    pub use unica_adapter_bsl_analyzer::diagnostics::analyze_timeout_probe::{
        failing_provider, recording_provider, RecordingAnalyzeBackend,
    };

    /// The real provider over a resident answering its `file` questions with
    /// `replies` in order, for the module the product proves.
    pub fn resident_provider(
        replies: Vec<String>,
    ) -> (
        std::sync::Arc<dyn unica_diagnostics::model::DiagnosticProvider>,
        &'static RecordingAnalyzeBackend,
    ) {
        unica_adapter_bsl_analyzer::diagnostics::analyze_timeout_probe::resident_provider(
            crate::infrastructure::diagnostics::findings_module_path,
            replies,
        )
    }
}
