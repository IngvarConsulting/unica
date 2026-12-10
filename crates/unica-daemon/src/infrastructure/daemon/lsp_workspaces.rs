//! Продуктовая сторона службы LSP: папка редактора допускается тем же
//! допуском, что `workspace_hint` вызова MCP, модуль читается той же
//! авторизацией чтения, а символы отвечает та же служба символов.

use super::lsp_completion::{DependencyModules, PlatformContexts, SessionSources};
use super::server::admit_editor_folder;
use super::v13_service::{CanonicalV13ReadService, SymbolOperation, SymbolOutcome, SymbolRequest};
use crate::domain::source_capabilities::bsl_profile_for_source;
use crate::infrastructure::source_workspace::{WorkspaceActor, WorkspaceActorRegistry};
use crate::infrastructure::v13_large_configuration::RegistrationCache;
use crate::infrastructure::v13_read::LogicalViewReadAuthority;
use crate::infrastructure::v13_read_port::{
    CompletionApiLookup, CompletionModuleApiCache, CompletionModuleApiReader, ProviderReadAuthority,
};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Instant;
use unica_address::address::QualifiedAddress;
use unica_address::source_target::MetadataAddress;
#[cfg(test)]
use unica_code_intelligence::completion::PlatformMember;
use unica_code_intelligence::completion::{
    CompletionMethod, PlatformCompletion, PlatformNamePreference,
};
use unica_code_intelligence::symbols::{DefinitionModule, SymbolRequestContext};
use unica_diagnostics::model::DiagnosticProviderRegistry;
use unica_editor_analysis::{
    AdmittedWorkspace, LspAnalysis, LspAnalysisProgress, LspDiagnosticGap, LspDiagnostics,
    LspFinding, LspModuleReads, LspSymbolAnswer, LspSymbolOperation, LspSymbolRequest, LspSymbols,
    LspWorkspaces, ModuleSourceRead, SourceSetLayout,
};
use unica_editor_analysis::{
    LspCompletion, LspCompletionAnswer, LspCompletionRequest, ModuleDocument,
};
use unica_execution_contract::invocation::SafeIdentityHash;
use unica_execution_contract::view_error::ViewError;
use unica_lsp_contract::protocol::{V5LspFailure, V5LspLocale};
use unica_refusal::RefusalCode;
use unica_source_contract::{ScriptVariant, SourceSetKind};
use unica_work_control::cancellation::CancellationToken;
use unica_work_control::provider_deadline::ProviderDeadline;
use unica_workspace::actor::ProviderRootBinding;

type Installation = dyn Fn(&unica_source_contract::workspace::WorkspaceContext) -> Option<std::path::PathBuf>
    + Send
    + Sync;

pub(super) struct ProductLspWorkspaces {
    actors: Arc<WorkspaceActorRegistry>,
    service: Arc<CanonicalV13ReadService>,
    platform: Arc<PlatformContexts>,
    /// The platform installation whose global context a workspace sees.
    installation: Arc<Installation>,
    /// The working copy of each admitted folder: its editor sessions keep
    /// the held live Designer agent of the working copy.
    roots: std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, std::path::PathBuf>>,
}

impl ProductLspWorkspaces {
    pub(super) fn new(
        actors: Arc<WorkspaceActorRegistry>,
        service: Arc<CanonicalV13ReadService>,
    ) -> Self {
        Self {
            actors,
            service,
            platform: Arc::default(),
            installation: Arc::new(
                crate::infrastructure::application_ports::platform_installation_root,
            ),
            roots: Default::default(),
        }
    }

    fn root_of(&self, folder: &Path) -> Option<std::path::PathBuf> {
        self.roots
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(folder)
            .cloned()
    }

    /// A fixed installation, whose global context the test has loaded.
    #[cfg(test)]
    pub(super) fn with_platform_for_test(
        mut self,
        root: std::path::PathBuf,
        members: Vec<PlatformMember>,
    ) -> Self {
        self.platform.ready_for_test(
            root.clone(),
            PlatformCompletion {
                globals: members,
                catalog: None,
            },
        );
        self.installation = Arc::new(move |_| Some(root.clone()));
        self
    }

    /// A fixed installation whose global context is still loading.
    #[cfg(test)]
    pub(super) fn with_platform_loading_for_test(mut self, root: std::path::PathBuf) -> Self {
        self.platform.loading_for_test(root.clone());
        self.installation = Arc::new(move |_| Some(root.clone()));
        self
    }
}

impl LspWorkspaces for ProductLspWorkspaces {
    /// An editor session does not start the live Designer agent; while the
    /// working copy has one, Unica does not let go of its held agent for
    /// idleness.
    fn session_opened(&self, folder: &Path) {
        if let Some(root) = self.root_of(folder) {
            super::live_agent::live_agents().editor_session_opened(&root);
        }
    }

    /// With the last editor session of the working copy, Unica lets go of its
    /// held live Designer agent, apart from the editor's close.
    fn session_closed(&self, folder: &Path) {
        let Some(root) = self
            .root_of(folder)
            .and_then(|root| super::live_agent::live_agents().editor_session_closed(&root))
        else {
            return;
        };
        let _ = std::thread::Builder::new()
            .name("unica-live-agent-release".to_string())
            .spawn(move || {
                super::live_agent::live_agents()
                    .release(&super::runner::PinnedRunner::default(), &root);
            });
    }

    fn declaration_file(&self, folder: &Path) -> std::path::PathBuf {
        self.root_of(folder)
            .unwrap_or_else(|| folder.to_path_buf())
            .join("v8project.yaml")
    }

    fn declaration_revision(
        &self,
        folder: &Path,
        deadline: Instant,
    ) -> Result<Option<[u8; 32]>, V5LspFailure> {
        let root = self
            .root_of(folder)
            .ok_or(V5LspFailure::WorkspaceUnavailable)?;
        unica_coder::infrastructure::analysis_composition::project_declaration_revision(
            &root,
            &mut || {
                if Instant::now() >= deadline {
                    Err("project declaration check expired".into())
                } else {
                    Ok(())
                }
            },
        )
        .map_err(|_| V5LspFailure::WorkspaceUnavailable)
    }

    fn refresh_diagnostic_sessions(&self, folder: &Path) {
        let Some(root) = self.root_of(folder) else {
            return;
        };
        let _ = std::thread::Builder::new()
            .name("unica-refresh-diagnostic-model".into())
            .spawn(move || {
                if let Ok(context) =
                    unica_coder::infrastructure::workspace::discover_workspace(Some(root))
                {
                    unica_coder::infrastructure::analysis_composition::refresh_diagnostic_sessions(
                        &context,
                    );
                }
            });
    }

    fn admit(&self, folder: &Path, deadline: Instant) -> Option<AdmittedWorkspace> {
        let admitted = admit_editor_folder(folder, &self.actors, deadline)?;
        let declaration_revision = admitted.declaration_revision();
        let (actor, bindings, identity) = (admitted.actor, admitted.bindings, admitted.identity);
        self.roots
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(folder.to_path_buf(), actor.context().workspace_root.clone());
        let source_sets = bindings
            .iter()
            .map(|binding| {
                Some(SourceSetLayout {
                    name: binding.source_set_name().to_owned(),
                    kind: binding.source_kind(),
                    root: binding.source_root().to_path_buf(),
                    profile: bsl_profile_for_source(binding.source_profile())?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let source_roots_revision = {
            use sha2::{Digest, Sha256};
            let mut digest = Sha256::new();
            for binding in &bindings {
                digest.update(binding.retained_root().identity().stable_bytes());
            }
            digest.finalize().into()
        };
        let space = Arc::new(ProductSpace {
            actor: Arc::downgrade(&actor),
            bindings,
            identity,
        });
        // The global context loads from the session's start, not with its
        // first completion: a cold help index takes longer than a request.
        let installation = (self.installation)(actor.context());
        if let Some(root) = &installation {
            let _ = self.platform.members(root);
        }
        Some(AdmittedWorkspace {
            reads: Box::new(ProductModuleReads(Arc::clone(&space))),
            completion: Arc::new(ProductCompletion {
                space: Arc::clone(&space),
                platform: Arc::clone(&self.platform),
                installation,
                api_cache: Arc::default(),
                api_warming: Arc::default(),
            }),
            diagnostics: Arc::new(ProductDiagnostics {
                space: Arc::clone(&space),
                registry: Arc::new(super::lsp_diagnostics::registry_for(Arc::clone(
                    &self.service,
                ))),
            }),
            symbols: Arc::new(ProductSymbols {
                space,
                service: Arc::clone(&self.service),
            }),
            source_sets,
            actor,
            declaration_revision,
            source_roots_revision,
        })
    }
}

/// An admitted workspace as the session holds it: its actor only weakly.
struct ProductSpace {
    actor: Weak<WorkspaceActor>,
    bindings: Vec<ProviderRootBinding>,
    identity: SafeIdentityHash,
}

impl ProductSpace {
    /// The live actor, the binding of `source_set` it still holds, and the
    /// set's registration cache.
    fn bound(
        &self,
        source_set: &str,
    ) -> Result<
        (
            Arc<WorkspaceActor>,
            &ProviderRootBinding,
            Arc<RegistrationCache>,
        ),
        V5LspFailure,
    > {
        let binding = self
            .bindings
            .iter()
            .find(|binding| binding.source_set_name() == source_set)
            .ok_or(V5LspFailure::DocumentUnknown)?;
        let actor = self
            .actor
            .upgrade()
            .ok_or(V5LspFailure::WorkspaceUnavailable)?;
        actor
            .validate_binding(binding)
            .map_err(|_| V5LspFailure::WorkspaceUnavailable)?;
        let artifacts = actor
            .source_artifacts(binding)
            .map_err(|_| V5LspFailure::WorkspaceUnavailable)?;
        Ok((actor, binding, artifacts))
    }

    /// The saved sources of `binding`: no buffer of any session.
    fn saved_read(&self, binding: &ProviderRootBinding) -> ProviderReadAuthority {
        ProviderReadAuthority::new_local_snapshot(
            binding.source_set_name(),
            format!("{}:{}", self.identity.as_str(), binding.source_set_name()),
            binding.source_kind(),
            binding.retained_root(),
            uuid::Uuid::new_v4().to_string(),
        )
    }

    fn metadata_owner_in_levels(
        &self,
        levels: &[Vec<String>],
        kind: &str,
        name: &str,
        cancellation: &CancellationToken,
    ) -> Result<Option<(ProviderReadAuthority, MetadataAddress)>, ViewError> {
        let wanted = name.to_lowercase();
        let checkpoint = || completion_dependency_checkpoint(cancellation);
        for level in levels {
            let mut found = None;
            for dependency in level {
                checkpoint()?;
                let (_, binding, artifacts) = self
                    .bound(dependency)
                    .map_err(|_| completion_dependency_unavailable())?;
                if binding.source_kind().is_external() {
                    continue;
                }
                let source = self.saved_read(binding).with_artifacts(artifacts);
                let index = source
                    .artifacts()
                    .registrations(source.retained_root(), &checkpoint)?;
                let names = index.names_for_kind(kind, &checkpoint)?;
                let mut matches = names.iter().filter(|n| n.to_lowercase() == wanted);
                if let Some(declared) = matches.next() {
                    if found.is_some() || matches.next().is_some() {
                        return Err(ViewError::new(
                            RefusalCode::InvalidState,
                            "ambiguous metadata object in dependencies",
                        ));
                    }
                    let target = MetadataAddress::parse_logical(&format!("{kind}.{declared}"))
                        .map_err(|_| completion_dependency_unavailable())?;
                    found = Some((source, target));
                }
            }
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }

    fn dependency_levels(&self, source_set: &str) -> Result<Vec<Vec<String>>, ViewError> {
        let actor = self
            .actor
            .upgrade()
            .ok_or_else(completion_dependency_unavailable)?;
        let path = unica_workspace::paths::normalize_path_identity(&actor.context().workspace_root)
            .map_err(|_| completion_dependency_unavailable())?;
        let owner = unica_workspace::read::open_source_directory(&path)
            .map_err(|_| completion_dependency_unavailable())?;
        let yaml =
            match owner.read_relative_regular_bounded(Path::new("v8project.yaml"), 1024 * 1024) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
                Err(_) => return Err(completion_dependency_unavailable()),
            };
        let project: CompletionProject =
            serde_yaml::from_slice(&yaml).map_err(|_| completion_dependency_unavailable())?;
        let graph: HashMap<_, _> = match project.source_sets {
            Some(CompletionSourceSets::List(sets)) => {
                let mut graph = HashMap::new();
                for set in sets {
                    if graph
                        .insert(set.name.unwrap_or_else(|| "main".into()), set.depends_on)
                        .is_some()
                    {
                        return Err(completion_dependency_unavailable());
                    }
                }
                graph
            }
            Some(CompletionSourceSets::Map(sets)) => sets
                .into_iter()
                .map(|(name, set)| (name, set.depends_on))
                .collect(),
            None => return Ok(Vec::new()),
        };
        let mut visited = HashSet::from([source_set.to_owned()]);
        let mut pending = graph.get(source_set).cloned().unwrap_or_default();
        let mut levels = Vec::new();
        while !pending.is_empty() {
            let mut next = Vec::new();
            let mut level = Vec::new();
            for dependency in pending {
                if visited.insert(dependency.clone()) {
                    next.extend_from_slice(
                        graph
                            .get(&dependency)
                            .ok_or_else(completion_dependency_unavailable)?,
                    );
                    level.push(dependency);
                }
            }
            if !level.is_empty() {
                levels.push(level);
            }
            pending = next;
        }
        Ok(levels)
    }

    fn registered_module_in(
        &self,
        session: &str,
        source_set: &str,
        module: DefinitionModule<'_>,
        context: &SymbolRequestContext<'_>,
    ) -> Result<Option<(QualifiedAddress, String)>, ViewError> {
        use unica_code_intelligence::name_index::name_key;

        let checkpoint = || {
            completion_dependency_checkpoint(context.cancellation)?;
            if context.deadline.is_elapsed() {
                return Err(ViewError::new(
                    RefusalCode::DeadlineExceeded,
                    "module lookup deadline elapsed",
                ));
            }
            Ok(())
        };
        checkpoint()?;
        let (actor, binding, artifacts) = self
            .bound(source_set)
            .map_err(|_| completion_dependency_unavailable())?;
        if binding.source_kind().is_external() {
            return Ok(None);
        }
        let source = self.saved_read(binding);
        let registrations = artifacts.registrations(source.retained_root(), &checkpoint)?;
        let (kind, name) = match module {
            DefinitionModule::Common { name, .. } => ("CommonModule", name),
            DefinitionModule::Manager { kind, object } => (kind, object),
        };
        let declared = if registrations.contains(kind, name, &checkpoint)? {
            name.to_owned()
        } else {
            let key = name_key(name);
            let Some(declared) = registrations
                .names_for_kind(kind, &checkpoint)?
                .into_iter()
                .find(|declared| name_key(declared) == key)
            else {
                return Ok(None);
            };
            declared
        };
        let profile = bsl_profile_for_source(binding.source_profile())
            .ok_or_else(completion_dependency_unavailable)?;
        let documents = actor
            .documents()
            .session_documents(session, source_set)
            .map_err(|_| completion_dependency_unavailable())?;
        let view = LogicalViewReadAuthority::with_read_authority_and_registration_cache(
            context.cancellation,
            source.with_documents(documents),
            profile,
            context.deadline,
            artifacts,
        );
        let address = match module {
            DefinitionModule::Common { .. } => format!("{source_set}:CommonModule.{declared}"),
            DefinitionModule::Manager { .. } => {
                format!("{source_set}:{kind}.{declared}.Module.Manager")
            }
        };
        let module =
            QualifiedAddress::parse(&address).map_err(|_| completion_dependency_unavailable())?;
        if profile.module_capability(&module).is_none() {
            return Ok(None);
        }
        let text = view.editor_module_text(&module)?;
        Ok(Some((module, text)))
    }

    fn dependency_module(
        &self,
        session: &str,
        levels: &[Vec<String>],
        name: &str,
        context: &SymbolRequestContext<'_>,
    ) -> Result<Option<(QualifiedAddress, String)>, ViewError> {
        for level in levels {
            let mut found = None;
            for dependency in level {
                if let Some(module) = self.registered_module_in(
                    session,
                    dependency,
                    DefinitionModule::Common {
                        name,
                        local_address: None,
                    },
                    context,
                )? {
                    if found.replace(module).is_some() {
                        return Err(ViewError::new(
                            RefusalCode::InvalidState,
                            "ambiguous common module in dependencies",
                        ));
                    }
                }
            }
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }
}

struct ProductModuleReads(Arc<ProductSpace>);

impl LspModuleReads for ProductModuleReads {
    fn saved(&self, source_set: &str) -> Result<Box<dyn ModuleSourceRead>, V5LspFailure> {
        let (_, binding, artifacts) = self.0.bound(source_set)?;
        Ok(Box::new(
            self.0.saved_read(binding).with_artifacts(artifacts),
        ))
    }

    fn read(
        &self,
        session: &str,
        source_set: &str,
    ) -> Result<Box<dyn ModuleSourceRead>, V5LspFailure> {
        let (actor, binding, artifacts) = self.0.bound(source_set)?;
        let documents = actor
            .documents()
            .session_documents(session, source_set)
            .map_err(|_| V5LspFailure::Unavailable)?;
        Ok(Box::new(
            self.0
                .saved_read(binding)
                .with_artifacts(artifacts)
                .with_documents(documents),
        ))
    }

    fn read_missing_document(
        &self,
        source_set: &str,
        module: &ModuleDocument,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<String, V5LspFailure> {
        let (_, binding, artifacts) = self.0.bound(source_set)?;
        let profile = bsl_profile_for_source(binding.source_profile())
            .ok_or(V5LspFailure::WorkspaceUnavailable)?;
        let module =
            QualifiedAddress::parse(module.module()).map_err(|_| V5LspFailure::DocumentUnknown)?;
        LogicalViewReadAuthority::read_missing_editor_module(
            cancellation,
            self.0.saved_read(binding).with_artifacts(artifacts),
            profile,
            deadline,
            &module,
        )
        .map_err(|error| match error.code() {
            RefusalCode::NotFound => V5LspFailure::DocumentUnknown,
            RefusalCode::DeadlineExceeded => V5LspFailure::DeadlineExceeded,
            _ => V5LspFailure::Unavailable,
        })
    }
}

/// Completion over the session's view of a source set and the global
/// context of the project's platform installation.
#[derive(Clone)]
struct ProductCompletion {
    space: Arc<ProductSpace>,
    api_cache: Arc<CompletionModuleApiCache>,
    api_warming: Arc<AtomicBool>,
    platform: Arc<PlatformContexts>,
    /// `None`: the project has no installation, so nothing is to wait for.
    installation: Option<std::path::PathBuf>,
}

impl ProductCompletion {
    /// The members of the global context, or `None` while they load.
    fn platform(&self) -> Option<Arc<PlatformCompletion>> {
        match &self.installation {
            None => Some(Arc::default()),
            Some(root) => self.platform.members(root),
        }
    }

    fn platform_name_preference<'a>(
        &self,
        source_set: &str,
        locale: Option<V5LspLocale>,
        levels: impl FnOnce() -> Result<&'a [Vec<String>], ViewError>,
        cancellation: &CancellationToken,
    ) -> Result<Option<PlatformNamePreference>, ViewError> {
        let (_, binding, artifacts) = self
            .space
            .bound(source_set)
            .map_err(|_| completion_dependency_unavailable())?;
        let checkpoint = || completion_dependency_checkpoint(cancellation);
        let read = |binding, artifacts| {
            self.space
                .saved_read(binding)
                .with_artifacts(artifacts)
                .completion_script_variant(&checkpoint)
                .map(|variant| variant.map(PlatformNamePreference::ScriptVariant))
        };

        if !binding.source_kind().is_external() {
            return read(binding, artifacts);
        }

        for level in levels()? {
            let mut configuration = None;
            for dependency in level {
                checkpoint()?;
                let (_, candidate, artifacts) = self
                    .space
                    .bound(dependency)
                    .map_err(|_| completion_dependency_unavailable())?;
                if candidate.source_kind() == SourceSetKind::Configuration {
                    if configuration.is_some() {
                        return Ok(None);
                    }
                    configuration = Some((candidate, artifacts));
                }
            }
            if let Some((configuration, artifacts)) = configuration {
                return read(configuration, artifacts);
            }
        }

        Ok(locale.map(|locale| {
            PlatformNamePreference::ClientLocale(match locale {
                V5LspLocale::Ru => ScriptVariant::Russian,
                V5LspLocale::En => ScriptVariant::English,
            })
        }))
    }

    fn completion_api_authority(
        &self,
        session: &str,
        source_set: &str,
    ) -> Result<ProviderReadAuthority, ViewError> {
        let (actor, binding, artifacts) = self
            .space
            .bound(source_set)
            .map_err(|_| completion_dependency_unavailable())?;
        let documents = actor
            .documents()
            .session_documents(session, source_set)
            .map_err(|_| completion_dependency_unavailable())?;
        Ok(self
            .space
            .saved_read(binding)
            .with_artifacts(artifacts)
            .with_documents(documents))
    }

    fn dependency_module_api(
        &self,
        levels: &[Vec<Result<CompletionModuleApiReader<'_>, ViewError>>],
        name: &str,
        cancellation: &CancellationToken,
        cached_only: bool,
    ) -> Result<CompletionApiLookup, ViewError> {
        let target = MetadataAddress::parse_logical(&format!("CommonModule.{name}.Module"))
            .map_err(|_| completion_dependency_unavailable())?;
        let checkpoint = || completion_dependency_checkpoint(cancellation);
        for level in levels {
            let mut found = None;
            let mut pending = false;
            for reader in level {
                checkpoint()?;
                let reader = reader.as_ref().map_err(Clone::clone)?;
                let candidate = if cached_only {
                    reader.cached(&self.api_cache, &target, &checkpoint)?
                } else {
                    reader
                        .load(&self.api_cache, &target, &checkpoint)?
                        .map_or(CompletionApiLookup::Missing, CompletionApiLookup::Ready)
                };
                match candidate {
                    CompletionApiLookup::Missing => {}
                    CompletionApiLookup::Pending => pending = true,
                    CompletionApiLookup::Ready(api) if found.is_none() => found = Some(api),
                    CompletionApiLookup::Ready(_) => {
                        return Err(ViewError::new(
                            RefusalCode::InvalidState,
                            "ambiguous common module in dependencies",
                        ))
                    }
                }
            }
            if pending {
                return Ok(CompletionApiLookup::Pending);
            }
            if let Some(api) = found {
                return Ok(CompletionApiLookup::Ready(api));
            }
        }
        Ok(CompletionApiLookup::Missing)
    }

    fn warm_module_apis(&self, session: &str, source_set: &str, names: Vec<String>) {
        if names.is_empty() || self.api_warming.swap(true, Ordering::AcqRel) {
            return;
        }
        let (worker, session, source_set) =
            (self.clone(), session.to_owned(), source_set.to_owned());
        let spawned = std::thread::Builder::new()
            .name("unica-lsp-module-apis".into())
            .spawn(move || {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    worker.load_module_apis(&session, &source_set, &names);
                }));
                worker.api_warming.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            self.api_warming.store(false, Ordering::Release);
        }
    }

    fn load_module_apis(&self, session: &str, source_set: &str, names: &[String]) {
        let levels = self.space.dependency_levels(source_set).unwrap_or_default();
        let targets: Vec<_> = names
            .iter()
            .filter_map(|name| {
                MetadataAddress::parse_logical(&format!("CommonModule.{name}.Module")).ok()
            })
            .collect();
        let checkpoint = || {
            self.space
                .actor
                .upgrade()
                .map(|_| ())
                .ok_or_else(completion_dependency_unavailable)
        };
        for set in std::iter::once(source_set).chain(levels.iter().flatten().map(String::as_str)) {
            let Ok(read) = self.completion_api_authority(session, set) else {
                continue;
            };
            let Ok(reader) = read.completion_module_api_reader(&checkpoint) else {
                continue;
            };
            for target in &targets {
                if checkpoint().is_err() {
                    return;
                }
                let _ = reader.load(&self.api_cache, target, &checkpoint);
            }
        }
    }

    fn dependency_metadata_names(
        &self,
        levels: &[Vec<String>],
        kind: &str,
        cancellation: &CancellationToken,
    ) -> Result<Vec<String>, ViewError> {
        let mut names = Vec::new();
        let checkpoint = || completion_dependency_checkpoint(cancellation);
        for dependency in levels.iter().flatten() {
            checkpoint()?;
            let (_, binding, artifacts) = self
                .space
                .bound(dependency)
                .map_err(|_| completion_dependency_unavailable())?;
            if binding.source_kind().is_external() {
                continue;
            }
            let descriptors = self.space.saved_read(binding).with_artifacts(artifacts);
            let index = descriptors
                .artifacts()
                .registrations(descriptors.retained_root(), &checkpoint)?;
            names.extend(index.names_for_kind(kind, &checkpoint)?);
        }
        Ok(names)
    }

    fn sources<'a>(
        &'a self,
        session: &str,
        source_set: &'a str,
        module: &'a str,
        platform: Arc<PlatformCompletion>,
        cancellation: &'a CancellationToken,
        dependencies: DependencyModules<'a>,
    ) -> Result<SessionSources<'a>, V5LspFailure> {
        let (actor, binding, artifacts) = self.space.bound(source_set)?;
        let profile = bsl_profile_for_source(binding.source_profile())
            .ok_or(V5LspFailure::WorkspaceUnavailable)?;
        let documents = actor
            .documents()
            .session_documents(session, source_set)
            .map_err(|_| V5LspFailure::Unavailable)?;
        let descriptors = self
            .space
            .saved_read(binding)
            .with_artifacts(Arc::clone(&artifacts))
            .with_documents(documents.clone());
        let view = LogicalViewReadAuthority::with_read_authority_and_registration_cache(
            cancellation,
            self.space.saved_read(binding).with_documents(documents),
            profile,
            ProviderDeadline::no_deadline(),
            artifacts,
        );
        Ok(SessionSources {
            source_set,
            is_external: binding.source_kind().is_external(),
            locale: None,
            module,
            registrations: std::cell::OnceCell::new(),
            memberships: std::cell::OnceCell::new(),
            caller_membership: std::cell::OnceCell::new(),
            api_cache: &self.api_cache,
            warm_names: std::cell::RefCell::default(),
            descriptors,
            view,
            dependencies,
            platform_name_preference: &|| None,
            platform,
            cancellation,
            missed: std::cell::Cell::new(false),
        })
    }

    fn with_completion_sources<T>(
        &self,
        request: LspCompletionRequest<'_>,
        platform: Arc<PlatformCompletion>,
        cancellation: &CancellationToken,
        answer: impl FnOnce(&SessionSources<'_>) -> T,
    ) -> Result<(T, bool), V5LspFailure> {
        let levels = std::cell::OnceCell::new();
        let dependency_levels =
            || levels.get_or_init(|| self.space.dependency_levels(request.source_set));
        let dependency_module = |name: &str| {
            self.space
                .dependency_module(
                    request.session,
                    dependency_levels().as_ref().map_err(Clone::clone)?,
                    name,
                    &SymbolRequestContext {
                        cancellation,
                        deadline: ProviderDeadline::no_deadline(),
                    },
                )
                .map(|module| module.map(|(_, text)| text))
        };
        let dependency_names = |kind: &str| {
            self.dependency_metadata_names(
                dependency_levels().as_ref().map_err(Clone::clone)?,
                kind,
                cancellation,
            )
        };
        let dependency_owner = |kind: &str, name: &str| {
            self.space.metadata_owner_in_levels(
                dependency_levels().as_ref().map_err(Clone::clone)?,
                kind,
                name,
                cancellation,
            )
        };
        let dependency_descriptor = |kind: &str, name: &str| {
            dependency_owner(kind, name)?
                .map(|(source, target)| source.metadata_descriptor(&target))
                .transpose()
        };
        let api_authorities = std::cell::OnceCell::new();
        let api_readers = std::cell::OnceCell::new();
        let dependency_module_api = |name: &str, cached_only: bool| {
            let levels = dependency_levels().as_ref().map_err(Clone::clone)?;
            let authorities = api_authorities.get_or_init(|| {
                levels
                    .iter()
                    .map(|level| {
                        level
                            .iter()
                            .map(|set| self.completion_api_authority(request.session, set))
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>()
            });
            let readers = api_readers.get_or_init(|| {
                authorities
                    .iter()
                    .map(|level| {
                        level
                            .iter()
                            .map(|read| {
                                read.as_ref()
                                    .map_err(Clone::clone)?
                                    .completion_module_api_reader(&|| {
                                        completion_dependency_checkpoint(cancellation)
                                    })
                            })
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>()
            });
            self.dependency_module_api(readers, name, cancellation, cached_only)
        };
        let preference = std::cell::OnceCell::new();
        let platform_name_preference = || {
            *preference.get_or_init(|| {
                self.platform_name_preference(
                    request.source_set,
                    request.locale,
                    || {
                        dependency_levels()
                            .as_ref()
                            .map(Vec::as_slice)
                            .map_err(Clone::clone)
                    },
                    cancellation,
                )
                .ok()
                .flatten()
            })
        };
        let mut sources = self.sources(
            request.session,
            request.source_set,
            request.module.module(),
            platform,
            cancellation,
            DependencyModules {
                text: &dependency_module,
                names: &dependency_names,
                descriptor: &dependency_descriptor,
                owner: &dependency_owner,
                api: &dependency_module_api,
            },
        )?;
        sources.platform_name_preference = &platform_name_preference;
        sources.locale = request.locale;
        let value = answer(&sources);
        if !cancellation.is_cancelled() {
            self.warm_module_apis(
                request.session,
                request.source_set,
                sources.warm_names.take(),
            );
        }
        Ok((value, sources.missed()))
    }
}

fn completion_dependency_unavailable() -> ViewError {
    ViewError::new(
        RefusalCode::InvalidState,
        "completion dependency is unavailable",
    )
}

fn completion_dependency_checkpoint(cancellation: &CancellationToken) -> Result<(), ViewError> {
    if cancellation.is_cancelled() {
        Err(ViewError::new(
            RefusalCode::Cancelled,
            "completion was cancelled",
        ))
    } else {
        Ok(())
    }
}

#[derive(serde::Deserialize)]
struct CompletionProject {
    #[serde(default, rename = "source-set")]
    source_sets: Option<CompletionSourceSets>,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum CompletionSourceSets {
    List(Vec<CompletionSourceSet>),
    Map(HashMap<String, CompletionSourceSet>),
}

#[derive(serde::Deserialize)]
struct CompletionSourceSet {
    name: Option<String>,
    #[serde(default, rename = "dependsOn")]
    depends_on: Vec<String>,
}

impl LspCompletion for ProductCompletion {
    fn hover(
        &self,
        request: LspCompletionRequest<'_>,
        cancellation: &CancellationToken,
    ) -> Result<Option<unica_editor_analysis::HoverDocumentation>, V5LspFailure> {
        use unica_code_intelligence::completion::{
            hover_subject, method_hover_documentation, platform_hover_documentation,
            CompletionSources, HoverSubject,
        };
        let platform = self.platform().unwrap_or_default();
        let (hover, _) = self.with_completion_sources(
            request,
            Arc::clone(&platform),
            cancellation,
            |sources| {
                let (subject, range) = hover_subject(request.text, request.offset, sources)?;
                let current_owner = || {
                    request
                        .module
                        .module()
                        .split_once(':')
                        .map_or(request.module.module(), |(_, module)| module)
                        .to_owned()
                };
                let owner_note = |owner: String| format!("`{owner}`");
                let (heading, note, description, compilation) = match subject {
                    HoverSubject::Method {
                        doc,
                        owner,
                        compilation,
                    } => (
                        doc.detail?,
                        Some(owner_note(owner.unwrap_or_else(current_owner))),
                        doc.description,
                        compilation,
                    ),
                    HoverSubject::Keyword {
                        syntax,
                        description,
                    } => (syntax.to_owned(), None, Some(description.to_owned()), None),
                    HoverSubject::Candidate(item) => {
                        let mut detail = item.detail;
                        let mut description = None;
                        let mut owner = None;
                        let mut compilation = None;
                        if let Some(method) = &item.method {
                            if method.platform_owner.is_some() {
                                let (platform_owner, resolved) = platform_hover_documentation(
                                    &platform,
                                    method,
                                    sources.display_language(),
                                )?;
                                owner = Some(platform_owner);
                                detail = resolved.detail.or(detail);
                                description = resolved.description;
                            } else {
                                owner = Some(
                                    method
                                        .common_module
                                        .as_ref()
                                        .map_or_else(current_owner, |name| {
                                            format!("CommonModule.{name}")
                                        }),
                                );
                                let common = method
                                    .common_module
                                    .as_deref()
                                    .and_then(|name| sources.common_module_text(name));
                                if method.common_module.is_some() && common.is_none() {
                                    return None;
                                }
                                if let Some((resolved, context)) = method_hover_documentation(
                                    request.text,
                                    request.offset,
                                    common.as_deref(),
                                    method,
                                    sources,
                                ) {
                                    detail = resolved.detail.or(detail);
                                    description = resolved.description;
                                    compilation = Some(context);
                                }
                            }
                        }
                        let (heading, note) = if item.method.is_some() {
                            (detail.unwrap_or(item.label), owner.map(owner_note))
                        } else {
                            (item.label, detail)
                        };
                        (heading, note, description, compilation)
                    }
                };
                let mut markdown = format!("```bsl\n{heading}\n```");
                if let Some(note) = note {
                    markdown.push_str("\n\n");
                    markdown.push_str(&note);
                }
                if let Some(description) = description.filter(|doc| !doc.is_empty()) {
                    markdown.push_str("\n\n");
                    markdown.push_str(&description);
                }
                if let Some(compilation) = compilation {
                    markdown.push_str("\n\n");
                    markdown.push_str(&compilation);
                }
                Some(unica_editor_analysis::HoverDocumentation { markdown, range })
            },
        )?;
        Ok(hover)
    }

    fn resolve_platform(
        &self,
        owner: &str,
        label: &str,
        applied_owner: Option<&str>,
        locale: Option<V5LspLocale>,
    ) -> Option<unica_editor_analysis::ResolvedDocumentation> {
        let platform = self.platform()?;
        let docs = unica_code_intelligence::completion::platform_documentation(
            platform.catalog.as_ref(),
            &platform.globals,
            owner,
            label,
            applied_owner,
            super::lsp_completion::display_language(locale),
        )?;
        Some(unica_editor_analysis::ResolvedDocumentation {
            detail: docs.detail,
            documentation: docs.description,
        })
    }

    fn semantic_tokens(
        &self,
        request: LspCompletionRequest<'_>,
        cancellation: &CancellationToken,
    ) -> Result<Vec<unica_editor_analysis::SemanticToken>, V5LspFailure> {
        use unica_code_intelligence::completion::{semantic_tokens, CompletionSources, TokenClass};
        use unica_lsp_contract::protocol::SemanticTokenType;
        let (tokens, missed) =
            self.with_completion_sources(request, Arc::default(), cancellation, |sources| {
                let mut namespaces = sources.metadata_names("CommonModule");
                for kind in unica_address::source_target::metadata_manager_kinds() {
                    if let Some(aliases) =
                        unica_address::source_target::metadata_collection_names(kind)
                    {
                        namespaces.extend(aliases.iter().map(|name| (*name).to_owned()));
                    }
                }
                let namespaces = namespaces
                    .into_iter()
                    .map(|name| name.to_lowercase())
                    .collect();
                semantic_tokens(request.text, &namespaces)
                    .into_iter()
                    .take_while(|_| !cancellation.is_cancelled())
                    .map(|token| unica_editor_analysis::SemanticToken {
                        range: token.range,
                        declaration: token.declaration,
                        kind: match token.class {
                            TokenClass::Namespace => SemanticTokenType::Namespace,
                            TokenClass::Type => SemanticTokenType::Type,
                            TokenClass::Parameter => SemanticTokenType::Parameter,
                            TokenClass::Variable => SemanticTokenType::Variable,
                            TokenClass::Property => SemanticTokenType::Property,
                            TokenClass::Method => SemanticTokenType::Method,
                            TokenClass::Directive | TokenClass::Keyword => {
                                SemanticTokenType::Keyword
                            }
                            TokenClass::Annotation => SemanticTokenType::Modifier,
                            TokenClass::Comment => SemanticTokenType::Comment,
                            TokenClass::String => SemanticTokenType::String,
                            TokenClass::Number => SemanticTokenType::Number,
                        },
                    })
                    .collect()
            })?;
        if missed && !cancellation.is_cancelled() {
            return Err(V5LspFailure::Incomplete);
        }
        Ok(tokens)
    }

    fn complete(
        &self,
        request: LspCompletionRequest<'_>,
        filter_prefix: Option<&str>,
        cancellation: &CancellationToken,
    ) -> Result<LspCompletionAnswer, V5LspFailure> {
        let platform = self.platform();
        let (completion, missed) = self.with_completion_sources(
            request,
            platform.clone().unwrap_or_default(),
            cancellation,
            |sources| {
                unica_code_intelligence::completion::completion_with_filter(
                    request.text,
                    request.offset,
                    sources,
                    filter_prefix,
                )
            },
        )?;
        Ok(LspCompletionAnswer {
            complete: platform.is_some() && !missed,
            completion,
        })
    }

    fn signature_help(
        &self,
        request: LspCompletionRequest<'_>,
        cancellation: &CancellationToken,
    ) -> Result<Option<unica_lsp_contract::protocol::V5LspSignature>, V5LspFailure> {
        let (signature, _) = self.with_completion_sources(
            request,
            self.platform().unwrap_or_default(),
            cancellation,
            |sources| {
                unica_code_intelligence::completion::signature_help(
                    request.text,
                    request.offset,
                    sources,
                )
            },
        )?;
        Ok(
            signature.map(|signature| unica_lsp_contract::protocol::V5LspSignature {
                signatures: signature
                    .signatures
                    .into_iter()
                    .map(
                        |variant| unica_lsp_contract::protocol::V5LspSignatureInformation {
                            label: variant.label,
                            parameters: variant
                                .parameters
                                .into_iter()
                                .map(|parameter| {
                                    unica_lsp_contract::protocol::V5LspSignatureParameter {
                                        label: parameter.label,
                                        documentation: parameter.documentation,
                                    }
                                })
                                .collect(),
                        },
                    )
                    .collect(),
                active_signature: signature.active_signature,
                active_parameter: signature.active_parameter,
            }),
        )
    }

    fn describe(
        &self,
        session: &str,
        source_set: &str,
        module: &ModuleDocument,
        method: &CompletionMethod,
        locale: Option<V5LspLocale>,
        cancellation: &CancellationToken,
    ) -> Option<unica_editor_analysis::ResolvedDocumentation> {
        use unica_code_intelligence::completion::CompletionSources;
        let dependency_module = |name: &str| {
            self.space
                .dependency_module(
                    session,
                    &self.space.dependency_levels(source_set)?,
                    name,
                    &SymbolRequestContext {
                        cancellation,
                        deadline: ProviderDeadline::no_deadline(),
                    },
                )
                .map(|module| module.map(|(_, text)| text))
        };
        let sources = self
            .sources(
                session,
                source_set,
                module.module(),
                Arc::default(),
                cancellation,
                DependencyModules {
                    text: &dependency_module,
                    names: &|_| Ok(Vec::new()),
                    descriptor: &|_, _| Ok(None),
                    owner: &|_, _| Ok(None),
                    api: &|_, _| Ok(CompletionApiLookup::Missing),
                },
            )
            .ok()?;
        let text = match &method.common_module {
            Some(common) => sources.common_module_text(common)?,
            None => sources
                .view
                .editor_module_text(&QualifiedAddress::parse(module.module()).ok()?)
                .ok()?,
        };
        let docs = unica_code_intelligence::completion::method_documentation(
            &text,
            method,
            super::lsp_completion::display_language(locale),
        )?;
        Some(unica_editor_analysis::ResolvedDocumentation {
            detail: docs.detail,
            documentation: docs.description,
        })
    }
}

type Registry = dyn Fn() -> Result<DiagnosticProviderRegistry, String> + Send + Sync;

/// The checks and the analysis provider `check` uses, in Unica's words.
struct ProductDiagnostics {
    space: Arc<ProductSpace>,
    registry: Arc<Registry>,
}

impl LspDiagnostics for ProductDiagnostics {
    fn own_findings(&self, text: &str) -> Vec<LspFinding> {
        super::lsp_diagnostics::own_findings(text)
    }

    fn analyse(
        &self,
        source_set: &str,
        module: &ModuleDocument,
        saved: &str,
        cancellation: &CancellationToken,
    ) -> LspAnalysis {
        let unavailable = || LspAnalysis {
            findings: Vec::new(),
            gaps: vec![LspDiagnosticGap::AnalysisUnavailable],
        };
        let Ok((actor, binding, artifacts)) = self.space.bound(source_set) else {
            return unavailable();
        };
        let (Some(profile), Ok(body), Ok(module)) = (
            bsl_profile_for_source(binding.source_profile()),
            QualifiedAddress::parse(&module.document()),
            QualifiedAddress::parse(module.module()),
        ) else {
            return unavailable();
        };
        let authority = |artifacts| {
            LogicalViewReadAuthority::with_read_authority_and_registration_cache(
                cancellation,
                self.space.saved_read(binding),
                profile,
                ProviderDeadline::no_deadline(),
                artifacts,
            )
        };
        let analysed = super::lsp_diagnostics::analyse(
            self.registry.as_ref(),
            &authority(Arc::clone(&artifacts)),
            actor.context(),
            &body,
            cancellation,
        );
        // The analyzer reads the file when it runs: findings of a file saved
        // anew meanwhile stand on another text's lines.
        match authority(artifacts).editor_module_text(&module) {
            Ok(text) if text.trim_start_matches('\u{feff}') == saved => analysed,
            Err(error) if error.code() != RefusalCode::ConcurrentChange => unavailable(),
            _ => LspAnalysis {
                findings: Vec::new(),
                gaps: vec![LspDiagnosticGap::AnalysisNotReady],
            },
        }
    }

    fn prepare(
        &self,
        source_set: &str,
        progress: &dyn Fn(LspAnalysisProgress),
        cancellation: &CancellationToken,
    ) {
        let Ok((actor, binding, artifacts)) = self.space.bound(source_set) else {
            return;
        };
        let Some(profile) = bsl_profile_for_source(binding.source_profile()) else {
            return;
        };
        let authority = LogicalViewReadAuthority::with_read_authority_and_registration_cache(
            cancellation,
            self.space.saved_read(binding),
            profile,
            ProviderDeadline::no_deadline(),
            artifacts,
        );
        super::lsp_diagnostics::prepare(
            self.registry.as_ref(),
            &authority,
            actor.context(),
            source_set,
            progress,
            cancellation,
        );
    }
}

/// The symbol service MCP's symbols use, over the saved sources; the
/// session's buffer is given beside them.
struct ProductSymbols {
    space: Arc<ProductSpace>,
    service: Arc<CanonicalV13ReadService>,
}

impl LspSymbols for ProductSymbols {
    fn ask(
        &self,
        request: LspSymbolRequest<'_>,
        context: &SymbolRequestContext<'_>,
    ) -> Result<LspSymbolAnswer, V5LspFailure> {
        let (actor, binding, artifacts) = self.space.bound(request.source_set)?;
        let profile = bsl_profile_for_source(binding.source_profile())
            .ok_or(V5LspFailure::WorkspaceUnavailable)?;
        let module = QualifiedAddress::parse(request.module.module())
            .map_err(|_| V5LspFailure::DocumentUnknown)?;
        let authority = LogicalViewReadAuthority::with_read_authority_and_registration_cache(
            context.cancellation,
            self.space.saved_read(binding),
            profile,
            context.deadline,
            artifacts,
        );
        let operation = match request.operation {
            LspSymbolOperation::Definition => SymbolOperation::Definition,
            LspSymbolOperation::Hover => SymbolOperation::Hover,
            LspSymbolOperation::References => SymbolOperation::References {
                buffers: request.buffers,
                include_declaration: request.include_declaration,
            },
        };
        let read_module = |caller: &str, module: DefinitionModule<'_>| {
            use unica_code_intelligence::symbols::Incompleteness;

            let find = || {
                let caller = QualifiedAddress::parse(caller)
                    .map_err(|_| completion_dependency_unavailable())?;
                let source_set = caller.source_set();
                let local = self.space.registered_module_in(
                    request.session,
                    source_set,
                    module,
                    context,
                )?;
                let DefinitionModule::Common {
                    name,
                    local_address: None,
                } = module
                else {
                    return Ok(local);
                };
                if local.is_some() {
                    return Ok(local);
                }
                let levels = self.space.dependency_levels(source_set)?;
                self.space
                    .dependency_module(request.session, &levels, name, context)
            };
            find()
                .map(|module| module.map(|(at, text)| (at.to_string(), text)))
                .map_err(|_| Incompleteness::OtherModules)
        };
        let find_metadata = |kind: &str, name: &str| {
            let find = || {
                let local = [vec![request.source_set.to_owned()]];
                let target = match self.space.metadata_owner_in_levels(
                    &local,
                    kind,
                    name,
                    context.cancellation,
                )? {
                    Some(target) => Some(target),
                    None => self.space.metadata_owner_in_levels(
                        &self.space.dependency_levels(request.source_set)?,
                        kind,
                        name,
                        context.cancellation,
                    )?,
                };
                Ok::<_, ViewError>(target.map(|(source, address)| {
                    format!(
                        "{}:{}",
                        ModuleSourceRead::source_set(&source),
                        address.as_str()
                    )
                }))
            };
            find().map_err(|_| unica_code_intelligence::symbols::Incompleteness::OtherModules)
        };
        let (_, outcome) = self
            .service
            .symbols_with(
                &authority,
                actor.context(),
                SymbolRequest {
                    module,
                    buffer: request.buffer,
                    position: request.position,
                    operation,
                    read_module: Some(&read_module),
                    find_metadata: Some(&find_metadata),
                },
                context,
                true,
            )
            .map_err(|error| match error.code() {
                RefusalCode::NotFound => V5LspFailure::DocumentUnknown,
                _ => V5LspFailure::Unavailable,
            })?;
        Ok(match outcome {
            SymbolOutcome::Places(places) => LspSymbolAnswer::Places(places),
            SymbolOutcome::Info(info) => LspSymbolAnswer::Info(info),
        })
    }
}

#[cfg(test)]
mod tests;
