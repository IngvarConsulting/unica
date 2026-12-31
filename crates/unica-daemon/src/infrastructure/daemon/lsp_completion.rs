//! Дополнение редактора на стороне продукта: метаданные набора, тексты
//! общих модулей с буферами сессии и глобальный контекст платформы из той же
//! справки, что у `unica.docs`.

use crate::infrastructure::v13_large_configuration::RegistrationIndex;
use crate::infrastructure::v13_read::LogicalViewReadAuthority;
use crate::infrastructure::v13_read_port::ProviderReadAuthority;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use unica_address::address::QualifiedAddress;
use unica_address::source_target::MetadataAddress;
use unica_code_intelligence::completion::{
    CompletionSources, FormRowField, FormTableRow, ModuleOwner, ObjectMembers, PlatformCompletion,
    PlatformMember, XdtoType, XdtoTypeLookup,
};
use unica_execution_contract::view_error::ViewError;
use unica_work_control::cancellation::CancellationToken;

/// Сколько неудачная загрузка глобального контекста ждёт следующей попытки:
/// установку могут ещё дописывать.
// resource-limit: lsp.platform-context-retry
// class: retry
// unit: ms
// scope: daemon
// value: 60000
// resource: Ожидание перед новой загрузкой глобального контекста платформы после неудачной.
// status: unproven
// origin: #2578
// problem: неизвестно
// on-reach: до следующей попытки списки дополнения без членов платформы помечены неполными
// issue: #2578
const PLATFORM_CONTEXT_RETRY_DELAY: Duration = Duration::from_secs(60);

/// Глобальный контекст каждой установки платформы, загруженный один раз в
/// фоне: холодный индекс синтакс-помощника строится много дольше запроса.
#[derive(Default)]
pub(super) struct PlatformContexts {
    loaded: Mutex<HashMap<PathBuf, PlatformContext>>,
}

#[derive(Clone)]
enum PlatformContext {
    Loading,
    Ready(Arc<PlatformCompletion>),
    Unavailable(Instant),
}

impl PlatformContexts {
    /// Члены установки `root` или `None`, пока они неизвестны. Первый вопрос
    /// начинает загрузку; неудачная повторяется после задержки.
    pub(super) fn members(self: &Arc<Self>, root: &Path) -> Option<Arc<PlatformCompletion>> {
        let mut loaded = lock(&self.loaded);
        match loaded.get(root) {
            Some(PlatformContext::Ready(members)) => return Some(Arc::clone(members)),
            Some(PlatformContext::Loading) => return None,
            // Help that failed to load has nothing to wait for until the
            // retry: the list is whole without it, so the editor does not ask
            // again on every keystroke.
            Some(PlatformContext::Unavailable(at))
                if at.elapsed() < PLATFORM_CONTEXT_RETRY_DELAY =>
            {
                return Some(Arc::default())
            }
            Some(PlatformContext::Unavailable(_)) | None => {}
        }
        loaded.insert(root.to_path_buf(), PlatformContext::Loading);
        drop(loaded);
        let (contexts, owned) = (Arc::clone(self), root.to_path_buf());
        let spawned = std::thread::Builder::new()
            .name("unica-lsp-global-context".into())
            .spawn(move || {
                // A panic in the help index must not leave the root loading
                // for the life of the daemon.
                let context = match std::panic::catch_unwind(|| {
                    crate::infrastructure::analysis_composition::platform_completion(&owned)
                }) {
                    Ok(Ok(members)) => PlatformContext::Ready(Arc::new(members)),
                    Ok(Err(_)) | Err(_) => PlatformContext::Unavailable(Instant::now()),
                };
                lock(&contexts.loaded).insert(owned, context);
            });
        if spawned.is_err() {
            lock(&self.loaded).remove(root);
        }
        None
    }

    #[cfg(test)]
    pub(super) fn ready_for_test(&self, root: PathBuf, platform: PlatformCompletion) {
        lock(&self.loaded).insert(root, PlatformContext::Ready(Arc::new(platform)));
    }

    #[cfg(test)]
    pub(super) fn loading_for_test(&self, root: PathBuf) {
        lock(&self.loaded).insert(root, PlatformContext::Loading);
    }
}

use crate::infrastructure::v13_read_port::{
    CompletionApiLookup, CompletionModuleApi, CompletionModuleApiCache, CompletionModuleApiReader,
};
use unica_code_intelligence::completion::{
    module_recommendation, ApiBoundary, CommonModuleApi, CompletionRecommendation, ExportedMethod,
    PlatformNamePreference,
};
use unica_metadata::subsystem_topology::{SubsystemCompletionMembership, SubsystemMembershipIndex};

type DependencyDescriptor<'a> = dyn Fn(&str, &str) -> Result<Option<Vec<u8>>, ViewError> + 'a;

type DependencyOwner<'a> =
    dyn Fn(&str, &str) -> Result<Option<(ProviderReadAuthority, MetadataAddress)>, ViewError> + 'a;

pub(super) struct DependencyModules<'a> {
    pub(super) text: &'a dyn Fn(&str) -> Result<Option<String>, ViewError>,
    pub(super) names: &'a dyn Fn(&str) -> Result<Vec<String>, ViewError>,
    pub(super) owner: &'a DependencyOwner<'a>,
    pub(super) descriptor: &'a DependencyDescriptor<'a>,
    pub(super) api: &'a dyn Fn(&str, bool) -> Result<CompletionApiLookup, ViewError>,
}

/// What completion of one module knows beyond its text, read as the session
/// sees the source set: its buffers stand for their files.
pub(super) struct SessionSources<'a> {
    pub(super) source_set: &'a str,
    pub(super) is_external: bool,
    pub(super) locale: Option<unica_lsp_contract::protocol::V5LspLocale>,
    /// The module being edited.
    pub(super) module: &'a str,
    /// Read on the first question about metadata names.
    pub(super) registrations: OnceCell<Option<Arc<RegistrationIndex>>>,
    pub(super) descriptors: ProviderReadAuthority,
    pub(super) api_cache: &'a CompletionModuleApiCache,
    pub(super) warm_names: RefCell<Vec<String>>,
    pub(super) memberships: OnceCell<Result<Arc<SubsystemMembershipIndex>, ViewError>>,
    pub(super) caller_membership: OnceCell<Result<SubsystemCompletionMembership, ViewError>>,
    pub(super) view: LogicalViewReadAuthority<'a>,
    pub(super) dependencies: DependencyModules<'a>,
    pub(super) platform_name_preference: &'a dyn Fn() -> Option<PlatformNamePreference>,
    pub(super) platform: Arc<PlatformCompletion>,
    pub(super) cancellation: &'a CancellationToken,
    /// A source failed to answer: the list lacks what it would have given.
    pub(super) missed: Cell<bool>,
}

impl SessionSources<'_> {
    /// Whether some source failed to answer this request.
    pub(super) fn missed(&self) -> bool {
        self.missed.get()
    }

    fn checkpoint(&self) -> Result<(), ViewError> {
        if self.cancellation.is_cancelled() {
            Err(ViewError::new(
                unica_refusal::RefusalCode::Cancelled,
                "completion was cancelled",
            ))
        } else {
            Ok(())
        }
    }

    fn api_boundary(&self, target: &MetadataAddress) -> Result<ApiBoundary, ViewError> {
        let document = QualifiedAddress::parse(self.module).ok();
        let caller = document
            .as_ref()
            .and_then(|address| address.segments().first())
            .filter(|segment| segment.name().is_some())
            .and_then(|segment| {
                MetadataAddress::parse_logical(&format!(
                    "{}.{}",
                    segment.kind().as_str(),
                    segment.name()?
                ))
                .ok()
            });
        let Some(caller) = caller else {
            return Ok(ApiBoundary::Outside);
        };
        if caller == *target {
            return Ok(ApiBoundary::SameSubsystem);
        }
        let topology = self
            .memberships
            .get_or_init(|| {
                self.descriptors
                    .completion_memberships(&mut || self.checkpoint())
            })
            .as_ref()
            .map_err(Clone::clone)?;
        let caller = self
            .caller_membership
            .get_or_init(|| self.descriptors.completion_membership(topology, &caller))
            .as_ref()
            .map_err(Clone::clone)?;
        let candidate = self.descriptors.completion_membership(topology, target)?;
        if caller.same_subsystem(&candidate) {
            Ok(ApiBoundary::SameSubsystem)
        } else if caller.same_library(&candidate) {
            Ok(ApiBoundary::SameLibrary)
        } else {
            Ok(ApiBoundary::Outside)
        }
    }

    fn resolved_common_module_api(
        &self,
        reader: &CompletionModuleApiReader<'_>,
        name: &str,
        cached_only: bool,
    ) -> Option<(Arc<CompletionModuleApi>, ApiBoundary)> {
        let owner = MetadataAddress::parse_logical(&format!("CommonModule.{name}")).ok()?;
        let target = MetadataAddress::parse_logical(&format!("CommonModule.{name}.Module")).ok()?;
        let checkpoint = || self.checkpoint();
        let local = if cached_only {
            reader.cached(self.api_cache, &target, &checkpoint)
        } else {
            reader
                .load(self.api_cache, &target, &checkpoint)
                .map(|api| api.map_or(CompletionApiLookup::Missing, CompletionApiLookup::Ready))
        };
        match local {
            Ok(CompletionApiLookup::Ready(api)) => {
                let boundary = self.api_boundary(&owner).unwrap_or_else(|_| {
                    self.missed.set(true);
                    ApiBoundary::Unknown
                });
                Some((api, boundary))
            }
            Ok(CompletionApiLookup::Missing) => match (self.dependencies.api)(name, cached_only) {
                Ok(CompletionApiLookup::Ready(api)) => Some((api, ApiBoundary::Outside)),
                Ok(CompletionApiLookup::Missing) => None,
                other => self.incomplete_module_api(name, other),
            },
            other => self.incomplete_module_api(name, other),
        }
    }

    fn incomplete_module_api(
        &self,
        name: &str,
        result: Result<CompletionApiLookup, ViewError>,
    ) -> Option<(Arc<CompletionModuleApi>, ApiBoundary)> {
        self.missed.set(true);
        if matches!(result, Ok(CompletionApiLookup::Pending)) {
            self.warm_names.borrow_mut().push(name.to_owned());
        }
        None
    }

    /// The caller supplies the canonical spelling returned by metadata_names.
    fn read_registered<T: Default>(
        &self,
        kind: &str,
        name: &str,
        read: impl FnOnce(&ProviderReadAuthority, &MetadataAddress) -> Result<T, ViewError>,
    ) -> T {
        let result = (|| {
            if let Some(index) = self.registrations() {
                if index.contains(kind, name, &|| self.checkpoint())? {
                    let target = MetadataAddress::parse_logical(&format!("{kind}.{name}"))
                        .map_err(|e| {
                            ViewError::detailed(
                                unica_refusal::RefusalDetail::SourceUnreadable,
                                e.to_string(),
                            )
                        })?;
                    return read(&self.descriptors, &target);
                }
            } else if !self.is_external {
                return Ok(T::default());
            }
            match (self.dependencies.owner)(kind, name)? {
                Some((source, target)) => read(&source, &target),
                None => Ok(T::default()),
            }
        })();
        result.unwrap_or_else(|_| {
            self.missed.set(true);
            T::default()
        })
    }

    fn registrations(&self) -> Option<&Arc<RegistrationIndex>> {
        if self.is_external {
            return None;
        }
        self.registrations
            .get_or_init(|| {
                let read = self
                    .descriptors
                    .artifacts()
                    .registrations(self.descriptors.retained_root(), &|| self.checkpoint());
                self.missed.set(self.missed.get() || read.is_err());
                read.ok()
            })
            .as_ref()
    }
}

pub(super) fn display_language(
    locale: Option<unica_lsp_contract::protocol::V5LspLocale>,
) -> Option<unica_source_contract::ScriptVariant> {
    use unica_lsp_contract::protocol::V5LspLocale;
    use unica_source_contract::ScriptVariant;
    locale.map(|locale| match locale {
        V5LspLocale::Ru => ScriptVariant::Russian,
        V5LspLocale::En => ScriptVariant::English,
    })
}

impl CompletionSources for SessionSources<'_> {
    fn display_language(&self) -> Option<unica_source_contract::ScriptVariant> {
        display_language(self.locale)
    }
    fn platform_name_preference(&self) -> Option<PlatformNamePreference> {
        (self.platform_name_preference)()
    }

    fn platform_members(&self) -> &[PlatformMember] {
        &self.platform.globals
    }

    fn platform_catalog(&self) -> Option<&unica_code_intelligence::completion::PlatformCatalog> {
        self.platform.catalog.as_ref()
    }

    fn metadata_names(&self, kind: &str) -> Vec<String> {
        let mut names = self
            .registrations()
            .and_then(|index| {
                let local = index.names_for_kind(kind, &|| self.checkpoint());
                self.missed.set(self.missed.get() || local.is_err());
                local.ok()
            })
            .unwrap_or_default();
        match (self.dependencies.names)(kind) {
            Ok(dependencies) => {
                let mut seen: std::collections::HashSet<_> =
                    names.iter().map(|name| name.to_lowercase()).collect();
                names.extend(
                    dependencies
                        .into_iter()
                        .filter(|name| seen.insert(name.to_lowercase())),
                );
            }
            Err(_) => self.missed.set(true),
        }
        names
    }

    fn predefined_names(&self, kind: &str, name: &str) -> Vec<String> {
        self.read_registered(kind, name, |source, owner| {
            source.completion_predefined_names(owner, &mut || self.checkpoint())
        })
    }

    fn common_attribute_names(&self, kind: &str, name: &str) -> Vec<String> {
        // The caller has already resolved this owner before requesting its fields.
        let Ok(target) = MetadataAddress::parse_logical(&format!("{kind}.{name}")) else {
            return Vec::new();
        };
        let mut included = Vec::new();
        for attribute in self.metadata_names("CommonAttribute") {
            if self.checkpoint().is_err() {
                self.missed.set(true);
                break;
            }
            if self.read_registered("CommonAttribute", &attribute, |source, registered| {
                let descriptor = source.metadata_descriptor(registered)?;
                crate::infrastructure::family_codecs::metadata_read_codec()
                    .common_attribute_applies(&descriptor, registered, &target)
                    .map_err(|message| {
                        ViewError::detailed(unica_refusal::RefusalDetail::SourceUnreadable, message)
                    })
            }) {
                included.push(attribute);
            }
        }
        included
    }

    fn manager_module_text(&self, kind: &str, name: &str) -> Option<String> {
        let address =
            QualifiedAddress::parse(&format!("{}:{kind}.{name}.Module.Manager", self.source_set))
                .ok()?;
        match self.view.editor_module_text(&address) {
            Ok(text) => Some(text),
            Err(error) => {
                if error.code() != unica_refusal::RefusalCode::NotFound {
                    self.missed.set(true);
                }
                None
            }
        }
    }

    fn common_module_text(&self, name: &str) -> Option<String> {
        let module =
            QualifiedAddress::parse(&format!("{}:CommonModule.{name}", self.source_set)).ok()?;
        let text = match self.view.editor_module_text(&module) {
            Ok(text) => return Some(text),
            Err(error) if error.code() == unica_refusal::RefusalCode::NotFound => {
                (self.dependencies.text)(name)
            }
            Err(error) => Err(error),
        };
        self.missed.set(self.missed.get() || text.is_err());
        text.ok().flatten()
    }

    fn caller_manager_owner(&self) -> Option<ModuleOwner> {
        if self.caller_role()? != unica_address::module_routes::ModuleRole::Manager {
            return None;
        }
        let address = QualifiedAddress::parse(self.module).ok()?;
        let owner = address.segments().first()?;
        Some(ModuleOwner {
            kind: owner.kind().as_str().to_owned(),
            name: owner.name()?.to_owned(),
            form: false,
        })
    }

    fn caller_role(&self) -> Option<unica_address::module_routes::ModuleRole> {
        let at = QualifiedAddress::parse(self.module).ok()?;
        Some(unica_address::module_routes::module_route(&at)?.role())
    }

    fn caller_owner_kind(&self) -> Option<unica_address::address::NodeKind> {
        let at = QualifiedAddress::parse(self.module).ok()?;
        Some(unica_address::module_routes::module_route(&at)?.owner_kind())
    }

    fn common_module_api(&self, name: &str) -> Option<CommonModuleApi> {
        let reader = self
            .descriptors
            .completion_module_api_reader(&|| self.checkpoint())
            .ok()?;
        let (api, boundary) = self.resolved_common_module_api(&reader, name, false)?;
        Some(CommonModuleApi {
            boundary,
            methods: api
                .methods
                .iter()
                .map(|method| ExportedMethod {
                    compilation: method.compilation,
                    name: method.name.clone(),
                    signature: method.signature.clone(),
                    area: method.area,
                })
                .collect(),
        })
    }

    fn common_module_recommendations(
        &self,
        names: &[String],
        scope_size: usize,
    ) -> Vec<Option<CompletionRecommendation>> {
        let Ok(mut reader) = self
            .descriptors
            .completion_module_api_reader(&|| self.checkpoint())
        else {
            self.missed.set(true);
            return vec![None; names.len()];
        };
        // resource-limit: lsp.completion-inline-module-apis
        // class: step
        // unit: count
        // scope: request
        // value: 32
        // resource: Число модулей, чей холодный индекс строится прямо в запросе.
        // status: unproven
        // origin: #2236
        // problem: Широкий запрос может не уложиться в срок LSP.
        // on-reach: Подтверждённые сводки используются, остальные греются в фоне.
        // issue: #2236
        const INLINE_MODULE_APIS: usize = 32;
        let cached_only = scope_size > INLINE_MODULE_APIS;
        if names.len() > INLINE_MODULE_APIS
            && reader
                .prepare_registration_batch(&|| self.checkpoint())
                .is_err()
        {
            self.missed.set(true);
            return vec![None; names.len()];
        }
        names
            .iter()
            .map(|name| {
                if self.cancelled() {
                    return None;
                }
                let (api, boundary) =
                    self.resolved_common_module_api(&reader, name, cached_only)?;
                module_recommendation(boundary, &api.areas)
            })
            .collect()
    }

    fn form_table_row(&self, table: &str) -> Option<FormTableRow> {
        use unica_coder::infrastructure::v13_read::FormRowSource;
        if !self.module.ends_with(".Module.Form") {
            return None;
        }
        let module = QualifiedAddress::parse(self.module).ok()?;
        let read = || -> Result<Option<FormTableRow>, ViewError> {
            let Some(source) = self.view.completion_row_source(&module, table)? else {
                return Ok(None);
            };
            let type_name = match &source {
                FormRowSource::DynamicList(_) => "FormDataStructure",
                FormRowSource::Tree(_) => "FormDataTreeItem",
                FormRowSource::Collection(_)
                | FormRowSource::RecordSet(_)
                | FormRowSource::TabularSection { .. } => "FormDataCollectionItem",
            };
            let fields = match source {
                FormRowSource::Tree(fields) | FormRowSource::Collection(fields) => fields
                    .into_iter()
                    .map(|(name, type_name)| FormRowField {
                        name,
                        alias: None,
                        type_name,
                    })
                    .collect(),
                FormRowSource::TabularSection { owner, name } => {
                    let Some((kind, object)) = owner.as_str().split_once('.') else {
                        return Ok(None);
                    };
                    let Some(members) = self.object_members(kind, object) else {
                        return Ok(None);
                    };
                    let mut matching = members
                        .tabular_sections
                        .into_iter()
                        .filter(|(section, _)| section.to_lowercase() == name.to_lowercase());
                    let Some((section, fields)) = matching.next() else {
                        return Ok(None);
                    };
                    if matching.next().is_some() {
                        return Ok(None);
                    }
                    fields
                        .into_iter()
                        .map(|name| {
                            let type_name = members
                                .tabular_column_types
                                .get(&(section.clone(), name.clone()))
                                .cloned();
                            FormRowField {
                                name,
                                alias: None,
                                type_name,
                            }
                        })
                        .collect()
                }
                FormRowSource::DynamicList(target) | FormRowSource::RecordSet(target) => {
                    let Some((kind, name)) = target.as_str().split_once('.') else {
                        return Ok(None);
                    };
                    let Some(index) = self.registrations() else {
                        return Ok(None);
                    };
                    let descriptor = if index.contains(kind, name, &|| self.checkpoint())? {
                        self.descriptors.metadata_descriptor(&target)?
                    } else if let Some(bytes) = (self.dependencies.descriptor)(kind, name)? {
                        bytes
                    } else {
                        return Ok(None);
                    };
                    crate::infrastructure::family_codecs::metadata_read_codec()
                        .dynamic_list_fields(&descriptor, &target)
                        .map_err(|message| {
                            ViewError::detailed(
                                unica_refusal::RefusalDetail::SourceUnreadable,
                                message,
                            )
                        })?
                        .into_iter()
                        .map(|field| FormRowField {
                            name: field.name,
                            alias: field.alias,
                            type_name: field.type_name,
                        })
                        .collect()
                }
            };
            Ok(Some(FormTableRow { type_name, fields }))
        };
        read().unwrap_or_else(|_| {
            self.missed.set(true);
            None
        })
    }

    fn xdto_type(&self, lookup: XdtoTypeLookup<'_>) -> Option<XdtoType> {
        let names = self.metadata_names("XDTOPackage");
        let (package, namespace, local) = match lookup {
            XdtoTypeLookup::Expanded(key) => {
                (None, Some(key.namespace.as_str()), key.local.as_str())
            }
            XdtoTypeLookup::Package { package, local } => (Some(package), None, local),
        };
        let mut matching = names
            .iter()
            .filter(|name| {
                package.is_none_or(|package| {
                    name.eq_ignore_ascii_case(package)
                        || name.to_lowercase() == package.to_lowercase()
                })
            })
            .filter_map(|name| {
                self.read_registered("XDTOPackage", name, |source, target| {
                    source.xdto_completion_type(target, namespace, local, &mut || self.checkpoint())
                })
            });
        let ty = matching.next()?;
        matching.next().is_none().then_some(ty)
    }

    fn object_members(&self, kind: &str, name: &str) -> Option<ObjectMembers> {
        let target = MetadataAddress::parse_logical(&format!("{kind}.{name}")).ok()?;
        let registered = self
            .registrations()?
            .contains(kind, name, &|| self.checkpoint());
        let descriptor = match registered {
            Ok(true) => self.descriptors.metadata_descriptor(&target).map(Some),
            Ok(false) => (self.dependencies.descriptor)(kind, name),
            Err(error) => Err(error),
        };
        let members = descriptor.ok().flatten().and_then(|bytes| {
            let evidence = unica_source_designer::owner::prove_already_read_metadata_owner(
                Path::new(target.as_str()),
                &bytes,
            )
            .ok()?;
            if evidence.artifact_kind() != kind
                || evidence.artifact_name()?.to_lowercase() != name.to_lowercase()
            {
                return None;
            }
            object_members(&bytes)
        });
        self.missed.set(self.missed.get() || members.is_none());
        members
    }

    fn caller_common_module(&self) -> Option<String> {
        caller_common_module_name(self.module)
    }

    fn common_module_properties(
        &self,
        name: &str,
    ) -> Option<unica_bsl::projection::CommonModuleProperties> {
        let descriptor = (|| {
            let checkpoint = || self.checkpoint();
            if !self.is_external {
                let Some(index) = self.registrations() else {
                    return Ok(None);
                };
                let declared = if index.contains("CommonModule", name, &checkpoint)? {
                    Some(name.to_owned())
                } else {
                    let wanted = name.to_lowercase();
                    index
                        .names_for_kind("CommonModule", &checkpoint)?
                        .into_iter()
                        .find(|declared| declared.to_lowercase() == wanted)
                };
                if let Some(declared) = declared {
                    let target =
                        MetadataAddress::parse_logical(&format!("CommonModule.{declared}"))
                            .map_err(|e| {
                                ViewError::detailed(
                                    unica_refusal::RefusalDetail::SourceUnreadable,
                                    e.to_string(),
                                )
                            })?;
                    return self.descriptors.metadata_descriptor(&target).map(Some);
                }
            }
            (self.dependencies.descriptor)("CommonModule", name)
        })();
        match descriptor {
            Ok(Some(bytes)) => read_common_module_flags(name, &bytes, &self.missed),
            Ok(None) => None,
            Err(_) => {
                self.missed.set(true);
                None
            }
        }
    }
    fn form_attributes(&self) -> Option<unica_code_intelligence::completion::FormAttributes> {
        if !self.module.ends_with(".Module.Form") {
            return None;
        }
        let module = QualifiedAddress::parse(self.module).ok()?;
        let form = module.prefix(module.segments().len() - 1);
        match self.view.completion_form_attributes(&module) {
            Ok(attributes) => Some(unica_code_intelligence::completion::FormAttributes {
                owner: form.logical_path(),
                attributes,
            }),
            Err(_) => {
                self.missed.set(true);
                None
            }
        }
    }
    fn module_owner(&self) -> Option<ModuleOwner> {
        module_owner(self.module)
    }

    fn cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }
}

fn caller_common_module_name(module: &str) -> Option<String> {
    let address = QualifiedAddress::parse(module).ok()?;
    let [owner] = address.segments() else {
        return None;
    };
    if owner.kind().as_str() != "CommonModule" {
        return None;
    }
    owner.name().map(str::to_owned)
}

fn read_common_module_flags(
    name: &str,
    bytes: &[u8],
    missed: &Cell<bool>,
) -> Option<unica_bsl::projection::CommonModuleProperties> {
    use unica_metadata::MetaInfoPropertyValue;
    let read = || {
        let owner =
            unica_source_designer::owner::prove_already_read_metadata_owner(Path::new(name), bytes)
                .ok()?;
        if owner.artifact_kind() != "CommonModule"
            || owner.artifact_name()?.to_lowercase() != name.to_lowercase()
        {
            return None;
        }
        let text = std::str::from_utf8(bytes).ok()?;
        let source = crate::infrastructure::family_codecs::metadata_read_codec()
            .common_module_properties(text)
            .ok()?;
        let boolean = |key| match source.info(key) {
            Ok(Some(MetaInfoPropertyValue::Boolean(value))) => Some(value),
            Ok(None) => None,
            _ => {
                missed.set(true);
                None
            }
        };
        let return_values_reuse = match source.info("ReturnValuesReuse") {
            Ok(Some(MetaInfoPropertyValue::String(value))) => Some(value),
            Ok(None) => None,
            _ => {
                missed.set(true);
                None
            }
        };
        Some(unica_bsl::projection::CommonModuleProperties {
            global: boolean("Global"),
            client_managed_application: boolean("ClientManagedApplication"),
            server: boolean("Server"),
            external_connection: boolean("ExternalConnection"),
            client_ordinary_application: boolean("ClientOrdinaryApplication"),
            server_call: boolean("ServerCall"),
            privileged: boolean("Privileged"),
            return_values_reuse,
        })
    };
    let flags = read();
    if flags.is_none() {
        missed.set(true);
    }
    flags
}
/// The object whose object module or form module `module` is: the object
/// module and the forms of an object reach its members.
pub(super) fn module_owner(module: &str) -> Option<ModuleOwner> {
    let form = module.ends_with(".Module.Form") && module.contains(".Form.");
    if !(module.ends_with(".Module.Object") || form) {
        return None;
    }
    let at = QualifiedAddress::parse(module).ok()?;
    let owner = at.segments().first()?;
    Some(ModuleOwner {
        kind: owner.kind().as_str().to_owned(),
        name: owner.name()?.to_owned(),
        form,
    })
}

/// Attributes and tabular sections, with their columns, of an object's
/// descriptor, as the metadata family reads them.
pub(super) fn object_members(descriptor: &[u8]) -> Option<ObjectMembers> {
    let names = crate::infrastructure::family_codecs::metadata_read_codec()
        .object_member_names(descriptor)
        .ok()?;
    Some(ObjectMembers {
        attribute_types: names.attribute_types,
        tabular_column_types: names.tabular_column_types,
        attributes: names.attributes,
        tabular_sections: names.tabular_sections,
    })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
#[path = "lsp_completion/tests.rs"]
mod tests;
