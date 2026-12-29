use super::super::protocol::InvocationRequest;
use crate::domain::apply::{ApplyRequest, SourceCreation};
use crate::infrastructure::analysis_composition::provider_host::{
    LongWorkFailure, ProviderHostKey, ProviderHostOwner,
};
use unica_execution::invocation::InvocationResponseDeadline;
use unica_execution::receipt_runtime::ports::ExecutionClass;
use unica_source_contract::{ProjectSourceSet, SourceFormat, SourceProfile, SourceSetKind};
use unica_work_control::shared_work::{SharedWorkLease, SharedWorkProducer};

use unica_execution::runtime_jobs::RuntimeResourceOwner;
use unica_source_contract::read::SourceDirectory;
type RuntimeJobService = unica_execution::runtime_jobs::RuntimeJobService<
    unica_coder::infrastructure::daemon_adapters::runtime::RuntimeJobRequest,
>;
use crate::infrastructure::source_workspace::{WorkspaceActor, WorkspaceActorRegistry};
use crate::infrastructure::v13_large_configuration::RegistrationCache;
use std::io::BufRead;
use std::sync::Arc;
use unica_address::address::QualifiedAddress;
use unica_execution_contract::invocation::{DomainResult, InvocationFailure, SafeIdentityHash};
use unica_refusal::{RefusalCode, RefusalDetail};
use unica_work_control::cancellation::CancellationToken;
use unica_work_control::provider_deadline::ProviderDeadline;
use unica_workspace::actor::{
    ApplyAdmission, ApplyAdmissionError, IndexWorkIdentity, ProviderRootBinding,
};
use unica_workspace::selection_evidence::SourceSelectionEvidenceErrorKind;

mod ordered_search_names;
pub(in crate::infrastructure::daemon) mod text_search;
pub(in crate::infrastructure::daemon) mod workspace_admission;
use self::text_search::SearchHitOwners;
use self::workspace_admission::{admit_workspace_actor, DiscoveredActorSource};

// Regex anchors and Unicode columns require a complete line. Keep that
// indivisible unit bounded; neither file nor corpus size is a memory budget.
// resource-limit: search.canonical-line-bytes
// class: format
// unit: bytes
// scope: line
// value: 8388608
// resource: Длина одной строки BSL, которую канонический текстовый поиск держит в памяти целиком.
// status: unproven
// origin: cd7331929 (#1106)
// problem: Якоря regex и столбцы Unicode требуют полной строки; неделимую единицу держат ограниченной, размер файла и корпуса бюджетом памяти не считается (комментарий в invocation_service.rs).
// on-reach: Неполнота: файл помечается uncovered с деталью, его остальные строки читаются. Если такую строку-кандидат встречает первая страница через Git, страница читается заново своим обходом, чтобы назвать файл.
const CANONICAL_SEARCH_MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
// resource-limit: search.canonical-directory-depth
// class: format
// unit: depth
// scope: traversal
// value: 32
// resource: Глубина вложенных каталогов, которые обходит канонический текстовый поиск.
// status: unproven
// origin: b6650bc18
// problem: неизвестно
// on-reach: Обход без Git отказывает provider_unavailable «exceeded its retained depth limit», страницы нет; в рабочем дереве Git глубину ограничивает только Git.
const CANONICAL_SEARCH_MAX_DEPTH: usize = 32;
// resource-limit: search.canonical-uncovered-details
// class: format
// unit: count
// scope: request
// value: 32
// resource: Число образцов непокрытых файлов в деталях канонического поиска.
// status: unproven
// origin: cd7331929 (#1106)
// problem: неизвестно
// on-reach: тихо: сверх 32 детали не добавляются; полное число сохраняется счётчиком uncovered.
const CANONICAL_SEARCH_MAX_UNCOVERED_DETAILS: usize = 32;

fn read_search_line_bounded(
    reader: &mut impl BufRead,
    line: &mut Vec<u8>,
    max_bytes: usize,
    mut checkpoint: impl FnMut() -> std::io::Result<()>,
) -> std::io::Result<bool> {
    line.clear();
    loop {
        checkpoint()?;
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(!line.is_empty());
        }
        let count = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |index| index + 1);
        if count > max_bytes.saturating_sub(line.len()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::FileTooLarge,
                format!("source line exceeds the {max_bytes}-byte search limit"),
            ));
        }
        line.extend_from_slice(&available[..count]);
        reader.consume(count);
        if line.last() == Some(&b'\n') {
            return Ok(true);
        }
    }
}

#[derive(Clone)]
pub(crate) struct ActorBoundInvocation {
    tool: unica_execution::invocation_store::ToolIdentity,
    arguments: serde_json::Map<String, serde_json::Value>,
    response_deadline: InvocationResponseDeadline,
    response_budget_bytes: Option<usize>,
    actor: Arc<WorkspaceActor>,
    source_creation_receipt: Option<unica_workspace::actor::SavedSourceCreationReceipt>,
    provider_root: ProviderRootBinding,
    #[allow(dead_code)] // consumed only by the injected Task 14 service before Task 22
    read_sources: Arc<[ActorReadSourceBinding]>,
    declared_source_names: Vec<String>,
    parent_source_names: Vec<String>,
    relation_sources: Option<Arc<unica_source_contract::ProjectSourceMap>>,
    parent_source_selection:
        Arc<unica_workspace::selection_evidence::RetainedSourceSelectionEvidence>,
    workspace_identity_hash: SafeIdentityHash,
    deliveries: Arc<unica_artifact_delivery::desk::DeliveryDesk>,
    provider_hosts: Arc<ProviderHostOwner>,
    runtime_resources: Arc<RuntimeResourceOwner>,
    runtime_service: Option<Arc<RuntimeJobService>>,
}

#[allow(dead_code)]
#[derive(Clone)]
struct ActorReadSourceBinding {
    binding: ProviderRootBinding,
}

#[allow(dead_code)]
pub(in crate::infrastructure::daemon) struct ActorReadSourceCapability {
    binding: ProviderRootBinding,
    identity: String,
    read_identity: String,
    deadline: ProviderDeadline,
    registration_cache: Arc<RegistrationCache>,
}

#[allow(dead_code)]
impl ActorReadSourceCapability {
    pub(in crate::infrastructure::daemon) fn source_set_name(&self) -> &str {
        self.binding.source_set_name()
    }

    pub(in crate::infrastructure::daemon) const fn source_kind(&self) -> SourceSetKind {
        self.binding.source_kind()
    }

    const fn source_format(&self) -> SourceFormat {
        self.binding.source_format()
    }

    const fn source_profile(&self) -> SourceProfile {
        self.binding.source_profile()
    }

    pub(in crate::infrastructure::daemon) const fn deadline(&self) -> ProviderDeadline {
        self.deadline
    }

    pub(in crate::infrastructure::daemon) fn logical_view_read_authority<'a>(
        &self,
        cancellation: &'a CancellationToken,
    ) -> Result<crate::infrastructure::v13_read::LogicalViewReadAuthority<'a>, String> {
        let source_profile = self.binding.source_profile();
        let platform_profile =
            crate::domain::source_capabilities::bsl_profile_for_source(source_profile).ok_or_else(
                || "actor-bound logical source has no supported platform profile".to_string(),
            )?;
        let read = crate::infrastructure::v13_read_port::ProviderReadAuthority::new_local_snapshot(
            self.binding.source_set_name(),
            self.identity.clone(),
            self.binding.source_kind(),
            self.binding.retained_root(),
            self.read_identity.clone(),
        );
        Ok(
            crate::infrastructure::v13_read::LogicalViewReadAuthority::with_read_authority_and_registration_cache(
                cancellation,
                read,
                platform_profile,
                self.deadline,
                Arc::clone(&self.registration_cache),
            ),
        )
    }

    pub(in crate::infrastructure::daemon) fn retained_root(&self) -> Arc<SourceDirectory> {
        self.binding.retained_root()
    }

    pub(in crate::infrastructure::daemon) fn revision_identity(&self) -> String {
        self.read_identity.clone()
    }

    // The owner proofs of one text-search traversal of this source set.
    pub(in crate::infrastructure::daemon) fn search_hit_owners(&self) -> SearchHitOwners<'_> {
        SearchHitOwners::new(
            self.binding.retained_root(),
            self.binding.source_kind(),
            &self.registration_cache,
        )
    }
}

#[cfg(test)]
pub(super) fn actor_read_source_capability_for_test(
    binding: ProviderRootBinding,
    identity: String,
    deadline: ProviderDeadline,
) -> ActorReadSourceCapability {
    ActorReadSourceCapability {
        binding,
        identity,
        read_identity: uuid::Uuid::new_v4().to_string(),
        deadline,
        registration_cache: Arc::new(RegistrationCache::default()),
    }
}

#[cfg(test)]
pub(super) fn actor_read_source_metadata_for_test(
    capability: &ActorReadSourceCapability,
) -> (SourceSetKind, SourceFormat, SourceProfile) {
    (
        capability.source_kind(),
        capability.source_format(),
        capability.source_profile(),
    )
}

struct ActorLogicalReadSourceLease {
    binding: ProviderRootBinding,
    read_identity: String,
    registration_cache: Arc<RegistrationCache>,
}

struct ActorLogicalReadLease {
    deadline: ProviderDeadline,
    sources: Vec<ActorLogicalReadSourceLease>,
    parent_sources: std::sync::Mutex<Vec<ActorLogicalReadSourceLease>>,
    graph_layouts: std::sync::Mutex<Vec<ProviderRootBinding>>,
    route: ActorLogicalReadRoute,
}

pub(in crate::infrastructure::daemon) struct ActorLayoutSource {
    name: String,
    kind: SourceSetKind,
    root: Arc<SourceDirectory>,
    deadline: ProviderDeadline,
}

impl ActorLayoutSource {
    pub(in crate::infrastructure::daemon) fn name(&self) -> &str {
        &self.name
    }

    pub(in crate::infrastructure::daemon) const fn kind(&self) -> SourceSetKind {
        self.kind
    }

    pub(in crate::infrastructure::daemon) fn root(&self) -> &SourceDirectory {
        &self.root
    }

    pub(in crate::infrastructure::daemon) const fn deadline(&self) -> ProviderDeadline {
        self.deadline
    }
}

struct ActorLayoutReadLease {
    deadline: ProviderDeadline,
    bindings: Vec<ProviderRootBinding>,
}

enum ActorLogicalReadRoute {
    Admitted,
    SourceSetCandidate,
    Rejected(Box<DomainResult>),
}

impl ActorBoundInvocation {
    fn draft_rejection(&self) -> Option<DomainResult> {
        if self.tool != unica_execution::invocation_store::ToolIdentity::View
            || (!self.arguments.contains_key("drafts") && !self.arguments.contains_key("edit"))
        {
            return None;
        }
        let at = self
            .arguments
            .get("at")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let drafts =
            match crate::infrastructure::daemon::v13_service::module_relations::parse_drafts(
                &self.arguments,
            ) {
                Ok(drafts) => drafts,
                Err(message) => {
                    return Some(DomainResult::canonical_rejection(
                        at,
                        RefusalCode::BadValue,
                        message,
                    ))
                }
            };
        for draft in drafts.values() {
            match self
                .read_sources
                .iter()
                .find(|source| source.binding.source_set_name() == draft.at.source_set())
            {
                None => {
                    return Some(DomainResult::canonical_rejection_detailed(
                        at,
                        RefusalDetail::ProviderAbsent,
                        "draft source was not admitted",
                    ))
                }
                Some(source)
                    if !matches!(
                        source.binding.source_kind(),
                        SourceSetKind::Configuration | SourceSetKind::Extension
                    ) =>
                {
                    return Some(DomainResult::canonical_rejection(
                        at,
                        RefusalCode::BadValue,
                        "expected a configuration or extension module",
                    ))
                }
                _ => {}
            }
        }
        None
    }

    pub(crate) fn tool(&self) -> unica_execution::invocation_store::ToolIdentity {
        self.tool
    }

    pub(crate) fn arguments(&self) -> &serde_json::Map<String, serde_json::Value> {
        &self.arguments
    }

    pub(crate) fn workspace_identity_hash(&self) -> &SafeIdentityHash {
        &self.workspace_identity_hash
    }

    /// Names of the source sets the actor admitted, in admission order: the
    /// same order execution reads them in, before any source is leased.
    pub(in crate::infrastructure::daemon) fn admitted_source_set_names(&self) -> Vec<&str> {
        self.read_sources
            .iter()
            .map(|source| source.binding.source_set_name())
            .collect()
    }

    pub(super) fn response_deadline(&self) -> &InvocationResponseDeadline {
        &self.response_deadline
    }

    /// The handoff moment of the call's window, for tests that observe it at
    /// the executor; the deadline itself stays private to `server`.
    #[cfg(test)]
    pub(in crate::infrastructure::daemon) fn handoff_at_for_test(&self) -> std::time::Instant {
        self.response_deadline.now() + self.response_deadline.remaining_handoff_budget()
    }

    #[cfg(test)]
    pub(super) fn actor_for_test(&self) -> &Arc<WorkspaceActor> {
        &self.actor
    }

    #[cfg(test)]
    pub(super) fn provider_root_for_test(&self) -> &ProviderRootBinding {
        &self.provider_root
    }

    #[cfg(test)]
    pub(super) fn read_source_binding_for_test(
        &self,
        source_set_name: &str,
    ) -> Option<&ProviderRootBinding> {
        self.read_sources
            .iter()
            .find(|source| source.binding.source_set_name() == source_set_name)
            .map(|source| &source.binding)
    }

    pub(super) fn begin_execution(
        self,
        cancellation: &CancellationToken,
    ) -> Result<ActorBoundExecution, ExecutionBoundaryError> {
        // Логическое чтение идёт до конечного исхода: срок ему не задан,
        // остановить его может только явная отмена (#1251).
        let logical_deadline = ProviderDeadline::no_deadline();
        if cancellation.is_cancelled() {
            return Err("source operation was cancelled before admission".into());
        }
        let revision = match self.tool {
            unica_execution::invocation_store::ToolIdentity::Diff
                if self.arguments.contains_key("executionToken") =>
            {
                ActorExecutionRevision::UnpublishedApply(std::sync::atomic::AtomicBool::new(false))
            }
            unica_execution::invocation_store::ToolIdentity::Apply => {
                ActorExecutionRevision::UnpublishedApply(std::sync::atomic::AtomicBool::new(false))
            }
            // Поиск по именам ходит в тот же справочник адресов и путей, что
            // и разрешение локатора, и потому просит тот же допуск: раскладку
            // без аренды ревизии. Свод выбирает режим, потому что режимы у
            // сводов разные по природе: текст читается из текущих файлов,
            // справочник имён использует раскладку, и ни один не собирает ревизию.
            unica_execution::invocation_store::ToolIdentity::Search
                if self
                    .arguments
                    .get("corpus")
                    .and_then(serde_json::Value::as_str)
                    == Some("names") =>
            {
                ActorExecutionRevision::LayoutRead(ActorLayoutReadLease {
                    deadline: logical_deadline,
                    bindings: self
                        .read_sources
                        .iter()
                        .map(|source| source.binding.clone())
                        .collect(),
                })
            }
            // Мост в раскладку двусторонний, и стороны просят разного
            // допуска. Путь пришёл снаружи — искать его надо по всем наборам,
            // и хватает справочника раскладки. Адрес известен — предмет один,
            // а диапазон строк у него берётся чтением исходника, значит нужен
            // тот же допуск, что у `view`.
            unica_execution::invocation_store::ToolIdentity::Resolve
                if !self.arguments.contains_key("at") =>
            {
                ActorExecutionRevision::LayoutRead(ActorLayoutReadLease {
                    deadline: logical_deadline,
                    bindings: self
                        .read_sources
                        .iter()
                        .map(|source| source.binding.clone())
                        .collect(),
                })
            }
            // `Docs` в этом перечне нет: справка отвечает до допуска и
            // аренды исходников не просит — свод, который читал бы рабочее
            // пространство, до actor-owned читателя отвечает отказом.
            unica_execution::invocation_store::ToolIdentity::View
            | unica_execution::invocation_store::ToolIdentity::Resolve
            | unica_execution::invocation_store::ToolIdentity::Search
            | unica_execution::invocation_store::ToolIdentity::Check
            | unica_execution::invocation_store::ToolIdentity::Diff => {
                let (selected, route) = match self.tool {
                    unica_execution::invocation_store::ToolIdentity::View
                    | unica_execution::invocation_store::ToolIdentity::Resolve => {
                        match self.arguments.get("at").and_then(serde_json::Value::as_str) {
                            Some(at) if self.tool == unica_execution::invocation_store::ToolIdentity::View && crate::infrastructure::daemon::v13_service::candidate::is_candidate_address(at) => (Vec::new(), ActorLogicalReadRoute::SourceSetCandidate),
                            Some(at) => match QualifiedAddress::parse(at) {
                                Ok(address) if self.relation_sources.is_some() && !valid_relations_owner(&address) => (
                                    Vec::new(),
                                    ActorLogicalReadRoute::Rejected(Box::new(invalid_view_address_result(at,"Relations requires a module or named method"))),
                                ),
                                Ok(address) => match self
                                .read_sources
                                .iter()
                                .find(|source| {
                                    source.binding.source_set_name() == address.source_set()
                                })
                            {
                                Some(source) if self.relation_sources.is_some() && !matches!(source.binding.source_kind(),SourceSetKind::Configuration | SourceSetKind::Extension) => (
                                    Vec::new(),
                                    ActorLogicalReadRoute::Rejected(Box::new(invalid_view_address_result(at,"Relations requires a configuration or extension"))),
                                ),
                                Some(_) if self.relation_sources.is_some() && !self.arguments.contains_key("cursor") => (
                                    self.read_sources.iter().filter(|s| matches!(s.binding.source_kind(), SourceSetKind::Configuration | SourceSetKind::Extension)).collect(),
                                    ActorLogicalReadRoute::Admitted,
                                ),
                                Some(source) => (vec![source], ActorLogicalReadRoute::Admitted),
                                    None => (
                                        Vec::new(),
                                        ActorLogicalReadRoute::Rejected(Box::new(
                                            DomainResult::canonical_rejection(
                                                Some(at.to_string()),
                                                RefusalCode::ProviderUnavailable,
                                                "view source set was not admitted by the workspace actor",
                                            ),
                                        )),
                                    ),
                                },
                                Err(error) => (
                                    Vec::new(),
                                    ActorLogicalReadRoute::Rejected(Box::new(
                                        invalid_view_address_result(at, error.to_string()),
                                    )),
                                ),
                            },
                            None => (
                                Vec::new(),
                                ActorLogicalReadRoute::Rejected(Box::new(
                                    DomainResult::canonical_rejection(
                                        None,
                                        RefusalCode::BadValue,
                                        "view requires string argument `at`",
                                    ),
                                )),
                            ),
                        }
                    }
                    _ => (
                        self.read_sources.iter().collect(),
                        ActorLogicalReadRoute::Admitted,
                    ),
                };
                let (selected, route) = match self.draft_rejection() {
                    Some(result) => (
                        Vec::new(),
                        ActorLogicalReadRoute::Rejected(Box::new(result)),
                    ),
                    None => (selected, route),
                };
                if matches!(route, ActorLogicalReadRoute::Admitted) && selected.is_empty() {
                    return Err("logical read admission selected no actor-owned source sets".into());
                }
                let sources = selected
                    .into_iter()
                    .map(|source| {
                        Ok(ActorLogicalReadSourceLease {
                            binding: source.binding.clone(),
                            read_identity: uuid::Uuid::new_v4().to_string(),
                            registration_cache: self.actor.source_artifacts(&source.binding)?,
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                ActorExecutionRevision::LogicalRead(ActorLogicalReadLease {
                    deadline: logical_deadline,
                    sources,
                    parent_sources: std::sync::Mutex::new(Vec::new()),
                    graph_layouts: std::sync::Mutex::new(Vec::new()),
                    route,
                })
            }
            _ => ActorExecutionRevision::LayoutRead(ActorLayoutReadLease {
                deadline: logical_deadline,
                bindings: self
                    .read_sources
                    .iter()
                    .map(|source| source.binding.clone())
                    .collect(),
            }),
        };
        Ok(ActorBoundExecution {
            invocation: self,
            revision,
            _foreground: crate::infrastructure::name_index::ForegroundCall::begin(),
        })
    }
}

fn logical_read_deadline_result() -> DomainResult {
    DomainResult::canonical_rejection(
        None,
        RefusalCode::DeadlineExceeded,
        "Logical source read exceeded its operation deadline; retry the call.",
    )
}

fn valid_relations_owner(at: &QualifiedAddress) -> bool {
    let [owner @ .., last] = at.segments() else {
        return false;
    };
    if at.line_range().is_some() || last.name().is_some() {
        return false;
    }
    let length = match owner.last() {
        Some(segment)
            if segment.kind() == unica_address::address::NodeKind::Method
                && segment.name().is_some() =>
        {
            owner.len() - 1
        }
        _ => owner.len(),
    };
    length > 0 && unica_address::module_routes::module_route(&at.prefix(length)).is_some()
}

fn invalid_view_address_result(at: &str, detail: impl std::fmt::Display) -> DomainResult {
    let mut result = DomainResult::canonical_rejection(
        Some(at.to_string()),
        RefusalCode::BadValue,
        format!("invalid logical address; expected <sourceSet>:<Kind>[.<Name>...]: {detail}"),
    );
    result.next.push(serde_json::Value::Object(
        [
            (
                "tool".to_string(),
                serde_json::Value::String("unica.view".to_string()),
            ),
            (
                "args".to_string(),
                serde_json::Value::Object(serde_json::Map::new()),
            ),
            (
                "reason".to_string(),
                serde_json::Value::String(
                    "discover source sets and canonical logical addresses".to_string(),
                ),
            ),
        ]
        .into_iter()
        .collect(),
    ));
    result
}

pub(crate) struct ActorBoundExecution {
    invocation: ActorBoundInvocation,
    revision: ActorExecutionRevision,
    /// Background builds of derived indexes wait while a call executes.
    _foreground: crate::infrastructure::name_index::ForegroundCall,
}

enum ActorExecutionRevision {
    LogicalRead(ActorLogicalReadLease),
    /// `find` reads the physical layout of the admitted roots and answers a
    /// directory of addresses and paths. A directory is not a snapshot, so it
    /// takes no revision lease: any drift is caught by the `view` or `apply`
    /// fence that follows it.
    LayoutRead(ActorLayoutReadLease),
    UnpublishedApply(std::sync::atomic::AtomicBool),
}

impl ActorBoundExecution {
    pub(in crate::infrastructure::daemon) fn control_response_bytes(&self) -> usize {
        self.invocation
            .response_budget_bytes
            .unwrap_or(unica_bootstrap::DEFAULT_RESPONSE_BUDGET)
    }

    /// How long the caller still waits for a direct answer.
    pub(in crate::infrastructure::daemon) fn remaining_response_budget(
        &self,
    ) -> std::time::Duration {
        self.invocation.response_deadline.remaining_handoff_budget()
    }

    // The hidden V13 profile installs real consumers in Tasks 10-21. Until the
    // Task 22 cutover, only injected canonical services exercise this narrow
    // capability surface.
    #[allow(dead_code)]
    pub(crate) fn tool(&self) -> unica_execution::invocation_store::ToolIdentity {
        self.invocation.tool()
    }

    #[allow(dead_code)]
    pub(crate) fn arguments(&self) -> &serde_json::Map<String, serde_json::Value> {
        self.invocation.arguments()
    }

    #[allow(dead_code)]
    pub(crate) fn workspace_identity_hash(&self) -> &SafeIdentityHash {
        self.invocation.workspace_identity_hash()
    }

    pub(in crate::infrastructure::daemon) fn admitted_source_set_names(&self) -> Vec<&str> {
        self.invocation
            .read_sources
            .iter()
            .map(|source| source.binding.source_set_name())
            .collect()
    }

    pub(in crate::infrastructure::daemon) fn workspace_context(
        &self,
    ) -> &unica_source_contract::workspace::WorkspaceContext {
        self.invocation.actor.context()
    }

    pub(in crate::infrastructure::daemon) fn relation_sources(
        &self,
    ) -> Option<&unica_source_contract::ProjectSourceMap> {
        self.invocation.relation_sources.as_deref()
    }

    pub(in crate::infrastructure::daemon) fn source_is_declared(&self, name: &str) -> bool {
        self.invocation
            .declared_source_names
            .iter()
            .any(|declared| declared == name)
    }

    pub(in crate::infrastructure::daemon) fn can_create_source(
        &self,
        name: &str,
        cancellation: &CancellationToken,
    ) -> Result<bool, unica_workspace::selection_evidence::SourceSelectionEvidenceError> {
        let ActorExecutionRevision::LogicalRead(lease) = &self.revision else {
            return Ok(false);
        };
        let Some(source) = lease
            .sources
            .iter()
            .find(|source| source.binding.source_set_name() == name)
        else {
            return Ok(false);
        };
        self.invocation.parent_source_selection.can_create_source(
            &source.binding,
            lease.deadline,
            cancellation,
        )
    }

    pub(in crate::infrastructure::daemon) fn can_update_extension_source(
        &self,
        name: &str,
    ) -> bool {
        let ActorExecutionRevision::LogicalRead(lease) = &self.revision else {
            return false;
        };
        let Some(source) = lease
            .sources
            .iter()
            .find(|source| source.binding.source_set_name() == name)
        else {
            return false;
        };
        self.invocation
            .parent_source_selection
            .can_update_extension_source(&source.binding)
            .unwrap_or(false)
    }

    fn original_body_line_targets(&self) -> Vec<QualifiedAddress> {
        let names = self.admitted_source_set_names();
        let mut arguments = self.arguments().clone();
        // The canonical Apply preparation parses a preview before creating a
        // saved plan; use that same parser and address resolution here.
        arguments.insert("dryRun".into(), serde_json::Value::Bool(true));
        let Ok(request) = ApplyRequest::parse(&arguments, &names) else {
            return Vec::new();
        };
        std::iter::once(request.at())
            .chain(request.ops().iter().map(|op| op.at()))
            .filter(|at| at.line_range().is_some())
            .cloned()
            .collect()
    }

    /// Only a refusal of the original ranged Apply call may inspect its
    /// admitted source. It cannot acquire mutation admission or publish edits.
    pub(in crate::infrastructure::daemon) fn apply_range_refusal_source(
        &self,
        at: &QualifiedAddress,
    ) -> Result<ActorReadSourceCapability, String> {
        let ActorExecutionRevision::UnpublishedApply(confirmed) = &self.revision else {
            return Err("range-refusal reads require an unpublished apply invocation".into());
        };
        if confirmed.load(std::sync::atomic::Ordering::Acquire)
            || at.line_range().is_none()
            || !self.original_body_line_targets().contains(at)
        {
            return Err(
                "range-refusal read must name an original read-only Body range before mutation"
                    .into(),
            );
        }
        let binding = &self
            .invocation
            .read_sources
            .iter()
            .find(|source| source.binding.source_set_name() == at.source_set())
            .ok_or_else(|| "range-refusal source was not admitted".to_string())?
            .binding;
        let source = ActorLogicalReadSourceLease {
            binding: binding.clone(),
            read_identity: uuid::Uuid::new_v4().to_string(),
            registration_cache: self.invocation.actor.source_artifacts(binding)?,
        };
        self.issue_read_source(&source, ProviderDeadline::no_deadline())
    }

    /// Reuse the normal ChangeControl view on the same actor. Its source
    /// selection is narrowed to the two bindings already admitted for Apply.
    pub(in crate::infrastructure::daemon) fn control_view(
        &self,
        method: &QualifiedAddress,
        binding: &ProviderRootBinding,
        admission: &ApplyAdmission,
        cancellation: &CancellationToken,
    ) -> Result<Self, ExecutionBoundaryError> {
        let ActorExecutionRevision::UnpublishedApply(confirmed) = &self.revision else {
            return Err("expected a control preview".into());
        };
        let dependencies = admission.read_dependency_sets();
        let [(parent, SourceSetKind::Configuration)] = dependencies.as_slice() else {
            return Err("expected one admitted control configuration".into());
        };
        if confirmed.load(std::sync::atomic::Ordering::Acquire)
            || self.relation_sources().is_none()
            || binding.source_kind() != SourceSetKind::Extension
            || binding.source_set_name() != method.source_set()
        {
            return Err("expected an admitted extension method".into());
        }
        let sources = self
            .invocation
            .read_sources
            .iter()
            .filter(|s| [method.source_set(), *parent].contains(&s.binding.source_set_name()))
            .cloned()
            .collect::<Vec<_>>();
        if sources.len() != 2 {
            return Err("control sources unavailable".into());
        }
        let view = ActorBoundInvocation {
            tool: unica_execution::invocation_store::ToolIdentity::View,
            arguments: serde_json::Map::from_iter([(
                "at".into(),
                serde_json::Value::String(format!("{method}.ChangeControl")),
            )]),
            read_sources: sources.into(),
            ..self.invocation.clone()
        };
        view.begin_execution(cancellation)
    }

    pub(in crate::infrastructure::daemon) fn apply_source_artifacts(
        &self,
        binding: &ProviderRootBinding,
    ) -> Result<Arc<RegistrationCache>, String> {
        self.invocation.actor.source_artifacts(binding)
    }

    pub(in crate::infrastructure::daemon) fn admit_apply(
        &self,
        request: &ApplyRequest,
        creation: Option<&SourceCreation>,
        cancellation: &CancellationToken,
    ) -> Result<(ProviderRootBinding, ApplyAdmission), ApplyAdmissionError> {
        if !matches!(self.revision, ActorExecutionRevision::UnpublishedApply(_)) {
            return Err(ApplyAdmissionError::Other(
                "apply admission belongs to a non-apply invocation".to_string(),
            ));
        }
        if !self.original_body_line_targets().is_empty()
            || std::iter::once(request.at())
                .chain(request.ops().iter().map(|op| op.at()))
                .any(|at| at.line_range().is_some())
        {
            return Err(ApplyAdmissionError::Other(
                "Body line ranges cannot acquire apply admission".into(),
            ));
        }
        let binding = self
            .invocation
            .read_sources
            .iter()
            .find(|source| source.binding.source_set_name() == request.at().source_set())
            .map(|source| source.binding.clone())
            .ok_or_else(|| {
                ApplyAdmissionError::Other(
                    "apply source set was not admitted by the workspace actor".to_string(),
                )
            })?;
        self.invocation.actor.validate_binding(&binding)?;
        let deadline = ProviderDeadline::no_deadline();
        #[cfg(test)]
        test_control::record_apply_deadline(deadline);
        if let Some(creation) = creation {
            if binding.source_kind() != creation.kind() {
                return Err(ApplyAdmissionError::InvalidState(
                    "the declared source-set kind does not match the creation target".into(),
                ));
            }
            let mut parents = Vec::new();
            if let Some(parent) = creation.parent() {
                let selected = self.invocation.read_sources.iter().find(|source| {
                    source.binding.source_set_name() == parent.source_set()
                        && source.binding.source_kind() == SourceSetKind::Configuration
                        && !self.source_is_declared(parent.source_set())
                }).ok_or_else(|| ApplyAdmissionError::InvalidState("source creation requires an admitted configuration parent with sources".into()))?;
                parents.push(selected.binding.clone());
            }
            let admission = self.invocation.actor.admit_source_create(
                &binding,
                &parents,
                request.if_rev(),
                request.dry_run(),
                deadline,
                cancellation,
            )?;
            return Ok((binding, admission));
        }
        let dependencies = request
            .ops()
            .iter()
            .filter(|operation| operation.name() == "object.borrow")
            .map(|operation| {
                let from = operation
                    .args()
                    .get("from")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| {
                        ApplyAdmissionError::Other("borrow parent address is missing".to_string())
                    })?;
                let parent = unica_address::address::QualifiedAddress::parse(from)
                    .map_err(|error| ApplyAdmissionError::Other(error.to_string()))?;
                self.invocation
                    .read_sources
                    .iter()
                    .find(|source| source.binding.source_set_name() == parent.source_set())
                    .map(|source| source.binding.clone())
                    .ok_or_else(|| {
                        ApplyAdmissionError::Other(
                            "borrow parent source was not admitted by the workspace actor"
                                .to_string(),
                        )
                    })
            })
            .collect::<Result<Vec<_>, ApplyAdmissionError>>()?;
        let mut dependencies = dependencies;
        for op in request
            .ops()
            .iter()
            .filter(|op| op.name() == "code.replace")
        {
            if let Some(control) = op.args().get("control") {
                let parent = if let Some(from) = control.get("from") {
                    from.as_str()
                        .and_then(|s| QualifiedAddress::parse(s).ok())
                        .map(|a| a.source_set().to_owned())
                } else {
                    self.relation_sources()
                        .and_then(|map| {
                            crate::infrastructure::v13_read::module_relations::control::parent_set(
                                map,
                                binding.source_set_name(),
                            )
                        })
                        .map(str::to_owned)
                }
                .ok_or_else(|| {
                    ApplyAdmissionError::InvalidState("missing control target".into())
                })?;
                let dependency = self
                    .invocation
                    .read_sources
                    .iter()
                    .find(|s| {
                        s.binding.source_set_name() == parent
                            && s.binding.source_kind() == SourceSetKind::Configuration
                    })
                    .ok_or_else(|| {
                        ApplyAdmissionError::InvalidState("missing control configuration".into())
                    })?;
                if binding.source_kind() != SourceSetKind::Extension {
                    return Err(ApplyAdmissionError::InvalidState(
                        "control requires an extension".into(),
                    ));
                }
                dependencies.push(dependency.binding.clone());
            }
        }
        // A root edit of a compatibility mode reads the sets the mode is
        // compared with: an extension its configuration, a configuration its
        // extensions; the answer warns when an extension is above it.
        const MODE_KEYS: &[&str] = &[
            "CompatibilityMode",
            "compatibilityMode",
            "ConfigurationExtensionCompatibilityMode",
            "configurationExtensionCompatibilityMode",
        ];
        let compares_modes = request.ops().iter().any(|operation| {
            operation.name()
                == unica_metadata::apply_operations::MetadataOperation::ExtensionUpdate.name()
                || (operation.name() == "props.set"
                    && matches!(
                        operation.at().segments(),
                        [root] if root.kind() == unica_address::address::NodeKind::Configuration
                    )
                    && operation
                        .args()
                        .get("values")
                        .and_then(serde_json::Value::as_object)
                        .is_some_and(|values| {
                            values.keys().any(|key| MODE_KEYS.contains(&key.as_str()))
                        }))
        });
        let compared = match binding.source_kind() {
            unica_source_contract::SourceSetKind::Extension => {
                Some(unica_source_contract::SourceSetKind::Configuration)
            }
            unica_source_contract::SourceSetKind::Configuration => {
                Some(unica_source_contract::SourceSetKind::Extension)
            }
            _ => None,
        };
        if let (true, Some(compared)) = (compares_modes, compared) {
            for source in self.invocation.read_sources.iter() {
                let name = source.binding.source_set_name();
                // Only a set the admission takes: a peer it would refuse
                // leaves the edit without that comparison, never refused.
                if source.binding.source_kind() == compared
                    && source.binding.source_format() == SourceFormat::PlatformXml
                    && source.binding.source_profile().is_writable_platform_xml()
                    && name != binding.source_set_name()
                    && dependencies.iter().all(|dependency: &ProviderRootBinding| {
                        dependency.source_set_name() != name
                    })
                {
                    dependencies.push(source.binding.clone());
                }
            }
        }
        let admission = self.invocation.actor.admit_apply_with_dependencies(
            &binding,
            &dependencies,
            request.if_rev(),
            request.dry_run(),
            deadline,
            cancellation,
        )?;
        Ok((binding, admission))
    }

    pub(in crate::infrastructure::daemon) fn preview_prepared_apply(
        &self,
        prepared: &unica_workspace::actor::PreparedApplyBatch,
    ) -> Result<
        unica_workspace::actor::ApplyPublicationResult,
        unica_workspace::actor::ApplyPublicationError,
    > {
        let result = self.invocation.actor.preview_prepared_apply(prepared)?;
        if let ActorExecutionRevision::UnpublishedApply(confirmed) = &self.revision {
            confirmed.store(true, std::sync::atomic::Ordering::Release);
        }
        Ok(result)
    }

    pub(in crate::infrastructure::daemon) fn save_prepared_apply(
        &self,
        prepared: unica_workspace::actor::PreparedApplyBatch,
        preview: DomainResult,
    ) -> Result<String, unica_workspace::actor::SavedApplyPlanError> {
        self.invocation.actor.save_prepared_apply(prepared, preview)
    }

    pub(in crate::infrastructure::daemon) fn read_saved_apply_diff(
        &self,
        token: &str,
        limit: usize,
        cursor: Option<&str>,
        cancellation: &CancellationToken,
    ) -> Result<serde_json::Value, unica_workspace::actor::SavedApplyExecutionError> {
        let result = self.invocation.actor.read_saved_apply_diff(
            token,
            limit,
            cursor,
            cancellation,
            crate::infrastructure::source_diff::layout,
        )?;
        if let ActorExecutionRevision::UnpublishedApply(confirmed) = &self.revision {
            confirmed.store(true, std::sync::atomic::Ordering::Release);
        }
        Ok(result)
    }

    pub(in crate::infrastructure::daemon) fn execute_saved_apply(
        &self,
        token: &str,
        cancellation: &CancellationToken,
        deadline: unica_work_control::operation_deadline::OperationDeadline,
        finish: impl FnOnce(
            DomainResult,
            Result<
                unica_workspace::actor::ApplyPublicationResult,
                unica_workspace::actor::ApplyPublicationError,
            >,
        ) -> DomainResult,
    ) -> Result<DomainResult, unica_workspace::actor::SavedApplyExecutionError> {
        let ActorExecutionRevision::UnpublishedApply(confirmed) = &self.revision else {
            return Err(
                unica_workspace::actor::SavedApplyExecutionError::StateUnavailable(
                    "saved apply execution belongs to a non-apply invocation",
                ),
            );
        };
        // Adapt the caller's cutoff; this boundary must not start a new budget.
        let deadline = match deadline {
            unica_work_control::operation_deadline::OperationDeadline::NoDeadline => {
                ProviderDeadline::no_deadline()
            }
            unica_work_control::operation_deadline::OperationDeadline::Finite(deadline) => {
                ProviderDeadline::new(deadline)
            }
        };
        #[cfg(test)]
        test_control::record_apply_deadline(deadline);
        if let Some(receipt) = &self.invocation.source_creation_receipt {
            let result = receipt.replay(deadline, cancellation)?;
            confirmed.store(true, std::sync::atomic::Ordering::Release);
            return Ok(result);
        }
        let result =
            self.invocation
                .actor
                .execute_saved_apply(token, deadline, cancellation, finish)?;
        confirmed.store(true, std::sync::atomic::Ordering::Release);
        Ok(result)
    }

    #[cfg(test)]
    pub(in crate::infrastructure::daemon) fn publish_prepared_apply(
        &self,
        prepared: unica_workspace::actor::PreparedApplyBatch,
    ) -> Result<
        unica_workspace::actor::ApplyPublicationResult,
        unica_workspace::actor::ApplyPublicationError,
    > {
        let ActorExecutionRevision::UnpublishedApply(confirmed) = &self.revision else {
            return Err(unica_workspace::actor::ApplyPublicationError::new(
                unica_workspace::actor::ApplyPublicationErrorKind::Invariant,
                "prepared apply publication belongs to a non-apply invocation",
            ));
        };
        let published = self.invocation.actor.publish_prepared_apply(prepared)?;
        confirmed.store(true, std::sync::atomic::Ordering::Release);
        Ok(published)
    }

    fn reference_source(
        &self,
        name: &str,
    ) -> Option<(&ActorLogicalReadSourceLease, ProviderDeadline)> {
        let ActorExecutionRevision::LogicalRead(lease) = &self.revision else {
            return None;
        };
        lease
            .sources
            .iter()
            .find(|source| source.binding.source_set_name() == name)
            .map(|source| (source, lease.deadline))
    }

    pub(in crate::infrastructure::daemon) fn open_reference_index(&self, at: &QualifiedAddress) {
        if !self.source_is_declared(at.source_set()) {
            return;
        }
        if let Some((source, _)) = self.reference_source(at.source_set()) {
            if self
                .invocation
                .actor
                .validate_binding(&source.binding)
                .is_ok()
            {
                source
                    .registration_cache
                    .open_reference_index(&source.binding);
            }
        }
    }

    pub(in crate::infrastructure::daemon) fn search_object_references(
        &self,
        at: &QualifiedAddress,
        cancellation: &CancellationToken,
    ) -> Result<Vec<serde_json::Value>, unica_source_contract::proposal::ApplyPlanError> {
        use unica_source_contract::proposal::{ApplyPlanError, ApplyPlanErrorKind};
        let (source, deadline) = self.reference_source(at.source_set()).ok_or_else(|| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::NotFound,
                "reference source set was not admitted",
            )
        })?;
        self.invocation
            .actor
            .validate_binding(&source.binding)
            .map_err(|message| {
                ApplyPlanError::new(ApplyPlanErrorKind::ProviderUnavailable, message)
            })?;
        unica_coder::infrastructure::reference_search::search(
            &source.binding,
            &source.registration_cache,
            at,
            cancellation,
            deadline,
        )
    }

    #[allow(dead_code)]
    pub(in crate::infrastructure::daemon) fn read_sources(
        &self,
    ) -> Result<Vec<ActorReadSourceCapability>, String> {
        let ActorExecutionRevision::LogicalRead(lease) = &self.revision else {
            return Err("logical read sources are unavailable to a legacy invocation".to_string());
        };
        let parents = lease
            .parent_sources
            .lock()
            .map_err(|_| "parent read leases are poisoned")?;
        lease
            .sources
            .iter()
            .chain(parents.iter())
            .map(|source| self.issue_read_source(source, lease.deadline))
            .collect()
    }

    /// Lazy parent reads use actor-issued leases and join the final read publication.
    /// Failure to admit any declared candidate makes the whole parent lookup incomplete.
    pub(in crate::infrastructure::daemon) fn admit_borrowing_parent_sources(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<(), String> {
        let ActorExecutionRevision::LogicalRead(lease) = &self.revision else {
            return Err("parent lookup requires a logical read".into());
        };
        self.invocation
            .parent_source_selection
            .validate(lease.deadline, cancellation)
            .map_err(|error| error.to_string())?;
        let mut parents = lease
            .parent_sources
            .lock()
            .map_err(|_| "parent read leases are poisoned")?;
        let mut fences = Vec::new();
        for name in &self.invocation.parent_source_names {
            let source = self
                .invocation
                .read_sources
                .iter()
                .find(|source| source.binding.source_set_name() == name)
                .ok_or_else(|| "a declared parent source is unavailable".to_string())?;
            self.invocation.actor.validate_binding(&source.binding)?;
            if !lease
                .sources
                .iter()
                .any(|selected| selected.binding.source_set_name() == name)
            {
                let existing = parents.iter().find(|parent| {
                    parent.binding.source_set_name() == source.binding.source_set_name()
                });
                fences.push(ActorLogicalReadSourceLease {
                    binding: source.binding.clone(),
                    read_identity: existing.map_or_else(
                        || uuid::Uuid::new_v4().to_string(),
                        |parent| parent.read_identity.clone(),
                    ),
                    registration_cache: self.invocation.actor.source_artifacts(&source.binding)?,
                });
            }
        }
        *parents = fences;
        Ok(())
    }

    /// The retained no-follow root of every admitted source set with its name
    /// and kind: what a check compares a set with, outside its revision.
    pub(in crate::infrastructure::daemon) fn admitted_roots(
        &self,
    ) -> Vec<(String, SourceSetKind, Arc<SourceDirectory>)> {
        self.invocation
            .read_sources
            .iter()
            .map(|source| {
                (
                    source.binding.source_set_name().to_string(),
                    source.binding.source_kind(),
                    source.binding.retained_root(),
                )
            })
            .collect()
    }

    pub(in crate::infrastructure::daemon) fn source_selection_evidence(
        &self,
    ) -> &unica_workspace::selection_evidence::RetainedSourceSelectionEvidence {
        &self.invocation.parent_source_selection
    }

    /// Admitted roots for the `find` directory: the retained no-follow root of
    /// every admitted source set with its name and kind, without a revision
    /// lease.
    pub(in crate::infrastructure::daemon) fn layout_sources(
        &self,
    ) -> Result<Vec<ActorLayoutSource>, String> {
        let ActorExecutionRevision::LayoutRead(lease) = &self.revision else {
            return Err("layout sources are unavailable to this invocation".to_string());
        };
        self.checked_layout_sources(&lease.bindings, lease.deadline)
    }

    pub(in crate::infrastructure::daemon) fn graph_roots_match(
        &self,
        roots: &std::collections::BTreeMap<String, [u8; 16]>,
    ) -> bool {
        roots.iter().all(|(name, identity)| {
            self.invocation.read_sources.iter().any(|source| {
                source.binding.source_set_name() == name
                    && source.binding.retained_root().identity().stable_bytes() == *identity
            })
        })
    }

    /// Граф называет наборы после начала view. Используем сохранённую карту
    /// вызова и проверяем корни прочитанных раскладок также при выдаче ответа.
    pub(in crate::infrastructure::daemon) fn graph_layout_sources(
        &self,
        names: &std::collections::BTreeSet<&str>,
    ) -> Result<Vec<ActorLayoutSource>, String> {
        let ActorExecutionRevision::LogicalRead(lease) = &self.revision else {
            return Err("graph layouts require a logical read".into());
        };
        let bindings: Vec<_> = self
            .invocation
            .read_sources
            .iter()
            .filter(|source| names.contains(source.binding.source_set_name()))
            .map(|source| source.binding.clone())
            .collect();
        let sources = self.checked_layout_sources(&bindings, lease.deadline)?;
        lease
            .graph_layouts
            .lock()
            .map_err(|_| "graph layout bindings are poisoned")?
            .extend(bindings);
        Ok(sources)
    }

    fn checked_layout_sources(
        &self,
        bindings: &[ProviderRootBinding],
        deadline: ProviderDeadline,
    ) -> Result<Vec<ActorLayoutSource>, String> {
        bindings
            .iter()
            .map(|binding| {
                self.invocation.actor.validate_binding(binding)?;
                Ok(ActorLayoutSource {
                    name: binding.source_set_name().to_string(),
                    kind: binding.source_kind(),
                    root: binding.retained_root(),
                    deadline,
                })
            })
            .collect()
    }

    /// Повышает до типизированного читателя только кандидата раскладки,
    /// выбранного resolve(path). Владельцем удерживаемого корня и артефактов
    /// остаётся актор.
    pub(in crate::infrastructure::daemon) fn layout_read_source(
        &self,
        name: &str,
    ) -> Result<ActorReadSourceCapability, String> {
        let ActorExecutionRevision::LayoutRead(lease) = &self.revision else {
            return Err("typed layout reads require a layout invocation".into());
        };
        let binding = lease
            .bindings
            .iter()
            .find(|binding| binding.source_set_name() == name)
            .ok_or_else(|| "the selected layout source was not admitted".to_string())?;
        let source = ActorLogicalReadSourceLease {
            binding: binding.clone(),
            read_identity: uuid::Uuid::new_v4().to_string(),
            registration_cache: self.invocation.actor.source_artifacts(binding)?,
        };
        self.issue_read_source(&source, lease.deadline)
    }

    fn issue_read_source(
        &self,
        source: &ActorLogicalReadSourceLease,
        read_deadline: ProviderDeadline,
    ) -> Result<ActorReadSourceCapability, String> {
        self.invocation.actor.validate_binding(&source.binding)?;
        Ok(ActorReadSourceCapability {
            binding: source.binding.clone(),
            identity: format!(
                "{}:{}",
                self.invocation.workspace_identity_hash.as_str(),
                source.binding.source_set_name()
            ),
            read_identity: source.read_identity.clone(),
            deadline: read_deadline,
            registration_cache: Arc::clone(&source.registration_cache),
        })
    }

    pub(crate) fn rejected_logical_read_result(&self) -> Option<DomainResult> {
        let ActorExecutionRevision::LogicalRead(lease) = &self.revision else {
            return None;
        };
        match &lease.route {
            ActorLogicalReadRoute::Admitted | ActorLogicalReadRoute::SourceSetCandidate => None,
            ActorLogicalReadRoute::Rejected(result) => Some(result.as_ref().clone()),
        }
    }

    /// Daemon-owned exact delivery capability. Canonical work may wait here
    /// only after request admission has become an Invocation or durable Task.
    #[allow(dead_code)]
    pub(crate) fn delivery_work(&self) -> &unica_artifact_delivery::desk::DeliveryDesk {
        &self.invocation.deliveries
    }

    #[allow(dead_code)]
    pub(crate) fn join_index_work<W>(
        &self,
        provider: &str,
        profile: &str,
        generation: &str,
        work: W,
    ) -> Result<
        (
            IndexWorkIdentity,
            SharedWorkLease<IndexWorkIdentity, (), unica_workspace::actor::IndexWorkFailure>,
        ),
        String,
    >
    where
        W: FnOnce(SharedWorkProducer) -> Result<(), unica_workspace::actor::IndexWorkFailure>
            + Send
            + 'static,
    {
        self.invocation.actor.join_index_work(
            &self.invocation.provider_root,
            generation,
            provider,
            profile,
            work,
        )
    }

    #[allow(dead_code)]
    pub(crate) fn join_provider_host<W>(
        &self,
        key: ProviderHostKey,
        work: W,
    ) -> SharedWorkLease<ProviderHostKey, (), LongWorkFailure>
    where
        W: FnOnce(SharedWorkProducer) -> Result<(), LongWorkFailure> + Send + 'static,
    {
        self.invocation.provider_hosts.join_or_start(key, work)
    }

    #[allow(dead_code)]
    pub(crate) fn join_runtime_resource<W>(
        &self,
        lease_id: &str,
        work: W,
    ) -> Result<
        SharedWorkLease<
            unica_execution::runtime_jobs::RuntimeWorkKey,
            (),
            unica_execution::runtime_jobs::RuntimeWorkFailure,
        >,
        String,
    >
    where
        W: FnOnce(
                SharedWorkProducer,
            ) -> Result<(), unica_execution::runtime_jobs::RuntimeWorkFailure>
            + Send
            + 'static,
    {
        let service = self.invocation.runtime_service.as_ref().ok_or_else(|| {
            "runtime resource capability is not admitted for this daemon invocation".to_string()
        })?;
        service.join_shared_work(lease_id, &self.invocation.runtime_resources, work)
    }

    #[allow(dead_code)]
    pub(crate) fn read_relative_file(
        &self,
        relative: &std::path::Path,
        max_bytes: usize,
    ) -> Result<Vec<u8>, String> {
        self.invocation.actor.read_relative_file(
            &self.invocation.provider_root,
            relative,
            max_bytes,
        )
    }

    #[cfg(test)]
    pub(super) fn actor_for_test(&self) -> &Arc<WorkspaceActor> {
        self.invocation.actor_for_test()
    }

    #[cfg(test)]
    pub(super) fn provider_root_for_test(&self) -> &ProviderRootBinding {
        self.invocation.provider_root_for_test()
    }

    pub(super) fn publish(
        self,
        staged: Result<DomainResult, InvocationFailure>,
        cancellation: &CancellationToken,
    ) -> Result<Result<DomainResult, InvocationFailure>, ExecutionBoundaryError> {
        let range_refusal_targets =
            if matches!(self.revision, ActorExecutionRevision::UnpublishedApply(_)) {
                self.original_body_line_targets()
            } else {
                Vec::new()
            };
        match self.revision {
            // A layout directory publishes no revision state: `find` neither
            // captures a lease nor confirms one, so its result stands as read.
            ActorExecutionRevision::LayoutRead(lease) => {
                if staged.is_err() {
                    return Ok(staged);
                }
                for binding in &lease.bindings {
                    self.invocation
                        .actor
                        .validate_binding(binding)
                        .map_err(ExecutionBoundaryError::binding_changed)?;
                }
                if matches!(
                    self.invocation.tool,
                    unica_execution::invocation_store::ToolIdentity::Search
                        | unica_execution::invocation_store::ToolIdentity::Resolve
                ) {
                    if cancellation.is_cancelled() {
                        return Ok(Ok(DomainResult::canonical_rejection(
                            None,
                            RefusalCode::Cancelled,
                            "Source layout read was cancelled before publication.",
                        )));
                    }
                    if lease.deadline.is_elapsed() {
                        return Ok(Ok(logical_read_deadline_result()));
                    }
                }
                Ok(staged)
            }
            ActorExecutionRevision::LogicalRead(lease) => {
                if let ActorLogicalReadRoute::Rejected(expected) = lease.route {
                    let is_closed_typed_rejection = staged.as_ref() == Ok(expected.as_ref());
                    return is_closed_typed_rejection.then_some(staged).ok_or_else(|| {
                        "logical view input rejection produced an unexpected terminal result".into()
                    });
                }
                if staged.is_err() {
                    return Ok(staged);
                }
                let parent_sources = lease
                    .parent_sources
                    .into_inner()
                    .map_err(|_| "parent read leases are poisoned")?;
                if !parent_sources.is_empty()
                    || (self.invocation.relation_sources.is_some()
                        && !self.invocation.arguments.contains_key("cursor"))
                {
                    if let Err(error) = self
                        .invocation
                        .parent_source_selection
                        .validate(lease.deadline, cancellation)
                    {
                        // A changed selection and a cancellation are the
                        // caller's typed refusals, as at apply publication;
                        // only a provider failure is internal (#1338).
                        return match error.kind() {
                            SourceSelectionEvidenceErrorKind::Deadline => {
                                Ok(Ok(logical_read_deadline_result()))
                            }
                            SourceSelectionEvidenceErrorKind::Changed => {
                                Ok(Ok(DomainResult::canonical_rejection(
                                    None,
                                    RefusalCode::SourceSelectionChanged,
                                    "The project source selection changed while the read ran; repeat the call.",
                                )))
                            }
                            SourceSelectionEvidenceErrorKind::Cancelled => {
                                Ok(Ok(DomainResult::canonical_rejection(
                                    None,
                                    RefusalCode::Cancelled,
                                    "Logical source read was cancelled before publishing its result.",
                                )))
                            }
                            SourceSelectionEvidenceErrorKind::Provider => {
                                Err(error.to_string().into())
                            }
                        };
                    }
                }
                let graph_layouts = lease
                    .graph_layouts
                    .into_inner()
                    .map_err(|_| "graph layout bindings are poisoned")?;
                for binding in lease
                    .sources
                    .into_iter()
                    .chain(parent_sources)
                    .map(|source| source.binding)
                    .chain(graph_layouts)
                {
                    self.invocation
                        .actor
                        .validate_binding(&binding)
                        .map_err(ExecutionBoundaryError::binding_changed)?;
                }
                if cancellation.is_cancelled() {
                    return Ok(Ok(DomainResult::canonical_rejection(
                        None,
                        RefusalCode::Cancelled,
                        "Logical source read was cancelled before publishing its result.",
                    )));
                }
                if lease.deadline.is_elapsed() {
                    return Ok(Ok(logical_read_deadline_result()));
                }
                Ok(staged)
            }
            ActorExecutionRevision::UnpublishedApply(confirmed) => {
                if confirmed.load(std::sync::atomic::Ordering::Acquire) {
                    return Ok(staged);
                }
                // A range refusal may have read its original source to name
                // a containing method. Fence that advisory at publication,
                // just as a logical read, without admitting any mutation.
                if !range_refusal_targets.is_empty() {
                    for source_set in range_refusal_targets
                        .iter()
                        .map(QualifiedAddress::source_set)
                        .collect::<std::collections::BTreeSet<_>>()
                    {
                        let binding = self
                            .invocation
                            .read_sources
                            .iter()
                            .find(|source| source.binding.source_set_name() == source_set)
                            .ok_or_else(|| {
                                ExecutionBoundaryError::Internal(
                                    "range-refusal source was not admitted".into(),
                                )
                            })?;
                        self.invocation
                            .actor
                            .validate_binding(&binding.binding)
                            .map_err(ExecutionBoundaryError::binding_changed)?;
                    }
                    if cancellation.is_cancelled() {
                        return Ok(Ok(DomainResult::canonical_rejection(None, RefusalCode::Cancelled, "Body range refusal was cancelled before publishing its source advisory.")));
                    }
                }
                // `dryRun` и `ifRev` отклоняются до привязки к актору
                // (`validate_hidden_v13_request`), поэтому отдельного
                // закрытого предпросмотра здесь не бывает: любой успех,
                // изменение или ревизия требуют публикации актором.
                let requires_actor_publication = match &staged {
                    Ok(result) => result.ok || !result.changed.is_empty() || result.rev.is_some(),
                    Err(_) => false,
                };
                if requires_actor_publication {
                    return Err(
                        "unpublished Apply result requires real actor apply publication".into(),
                    );
                }
                Ok(staged)
            }
        }
    }
}

/// Why an actor-bound execution could not begin or publish its result.
///
/// Only a binding that no longer belongs to this workspace actor — another
/// actor, a replaced or moved root — is a changed workspace the caller may
/// repeat the call for. Every other boundary error is an internal invariant
/// failure; a plain message is one by default (#1338).
pub(crate) enum ExecutionBoundaryError {
    BindingChanged(String),
    Internal(String),
}

impl ExecutionBoundaryError {
    pub(crate) fn binding_changed(message: String) -> Self {
        Self::BindingChanged(message)
    }
}

impl From<String> for ExecutionBoundaryError {
    fn from(message: String) -> Self {
        Self::Internal(message)
    }
}

impl From<&str> for ExecutionBoundaryError {
    fn from(message: &str) -> Self {
        Self::Internal(message.to_string())
    }
}

// Written by hand: the actor capability audit forbids generated impls in
// this module.
impl std::fmt::Debug for ExecutionBoundaryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BindingChanged(message) => formatter
                .debug_tuple("BindingChanged")
                .field(message)
                .finish(),
            Self::Internal(message) => formatter.debug_tuple("Internal").field(message).finish(),
        }
    }
}

impl std::fmt::Display for ExecutionBoundaryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BindingChanged(message) | Self::Internal(message) => formatter.write_str(message),
        }
    }
}

pub(crate) trait CanonicalInvocationService: Send + Sync {
    fn prepare(
        &self,
        invocation: &ActorBoundInvocation,
    ) -> Result<ExecutionClass, Box<DomainResult>>;

    fn execute(
        &self,
        invocation: &ActorBoundExecution,
        cancellation: CancellationToken,
    ) -> Result<DomainResult, InvocationFailure>;

    /// Share candidate addresses with workspace bootstrap before the first source set is declared.
    fn candidate_registry(
        &self,
    ) -> Option<Arc<crate::infrastructure::daemon::v13_service::candidate::CandidateRegistry>> {
        None
    }

    /// The store that keeps this service's check snapshots. The workspace
    /// verdict saves its pages there too, so one retention budget covers
    /// every saved check result of the process.
    fn check_snapshots(&self) -> Option<Arc<unica_navigation::result_store::ViewCursorStore>> {
        None
    }
}
#[cfg(test)]
pub(super) fn bind_workspace_invocation(
    request: &InvocationRequest,
    actors: &WorkspaceActorRegistry,
    deliveries: Arc<unica_artifact_delivery::desk::DeliveryDesk>,
    provider_hosts: Arc<ProviderHostOwner>,
    runtime_resources: Arc<RuntimeResourceOwner>,
    runtime_service: Option<Arc<RuntimeJobService>>,
    response_deadline: InvocationResponseDeadline,
) -> Result<ActorBoundInvocation, WorkspaceAdmissionError> {
    bind_workspace_invocation_cancellable(
        request,
        actors,
        ActorInvocationResources::new(
            deliveries,
            provider_hosts,
            runtime_resources,
            runtime_service,
        ),
        response_deadline,
        &CancellationToken::new(),
    )
}

/// Admission has no deadline: it may outlive the handoff moment and continue
/// into the Task the daemon promised there. Only an explicit cancel of that
/// Task stops it, at the next admission checkpoint (#1251).
pub(super) fn bind_workspace_invocation_cancellable(
    request: &InvocationRequest,
    actors: &WorkspaceActorRegistry,
    resources: ActorInvocationResources,
    response_deadline: InvocationResponseDeadline,
    cancellation: &CancellationToken,
) -> Result<ActorBoundInvocation, WorkspaceAdmissionError> {
    bind_workspace_invocation_controlled(
        request,
        actors,
        resources,
        response_deadline,
        cancellation,
        |_| {},
    )
}

/// The daemon-wide resources an admitted invocation may join.
pub(super) struct ActorInvocationResources {
    deliveries: Arc<unica_artifact_delivery::desk::DeliveryDesk>,
    provider_hosts: Arc<ProviderHostOwner>,
    runtime_resources: Arc<RuntimeResourceOwner>,
    runtime_service: Option<Arc<RuntimeJobService>>,
}

impl ActorInvocationResources {
    pub(super) fn new(
        deliveries: Arc<unica_artifact_delivery::desk::DeliveryDesk>,
        provider_hosts: Arc<ProviderHostOwner>,
        runtime_resources: Arc<RuntimeResourceOwner>,
        runtime_service: Option<Arc<RuntimeJobService>>,
    ) -> Self {
        Self {
            deliveries,
            provider_hosts,
            runtime_resources,
            runtime_service,
        }
    }
}

#[cfg(test)]
pub(super) struct ActorInvocationResourcesForTest(ActorInvocationResources);

#[cfg(test)]
impl ActorInvocationResourcesForTest {
    pub(super) fn new(
        deliveries: Arc<unica_artifact_delivery::desk::DeliveryDesk>,
        provider_hosts: Arc<ProviderHostOwner>,
        runtime_resources: Arc<RuntimeResourceOwner>,
        runtime_service: Option<Arc<RuntimeJobService>>,
    ) -> Self {
        Self(ActorInvocationResources {
            deliveries,
            provider_hosts,
            runtime_resources,
            runtime_service,
        })
    }
}

#[cfg(test)]
pub(super) fn bind_workspace_invocation_with_source_override_for_test(
    request: &InvocationRequest,
    actors: &WorkspaceActorRegistry,
    resources: ActorInvocationResourcesForTest,
    response_deadline: InvocationResponseDeadline,
    source_kind: SourceSetKind,
    source_format: SourceFormat,
    source_profile: SourceProfile,
) -> Result<ActorBoundInvocation, WorkspaceAdmissionError> {
    bind_workspace_invocation_controlled(
        request,
        actors,
        resources.0,
        response_deadline,
        &CancellationToken::new(),
        |sources| {
            sources[0].kind = source_kind;
            sources[0].source_format = source_format;
            sources[0].source_profile = source_profile;
        },
    )
}

fn bind_workspace_invocation_controlled(
    request: &InvocationRequest,
    actors: &WorkspaceActorRegistry,
    resources: ActorInvocationResources,
    response_deadline: InvocationResponseDeadline,
    cancellation: &CancellationToken,
    after_actor_admission: impl FnOnce(&mut [DiscoveredActorSource]),
) -> Result<ActorBoundInvocation, WorkspaceAdmissionError> {
    // Срока у допуска нет: обход идёт до конца или до явной отмены.
    let relations = request.tool() == unica_execution::invocation_store::ToolIdentity::View
        && request
            .arguments()
            .get("at")
            .and_then(serde_json::Value::as_str)
            .and_then(|at| QualifiedAddress::parse(at).ok())
            .is_some_and(|at| {
                at.segments().last().is_some_and(|s| {
                    matches!(
                        s.kind(),
                        unica_address::address::NodeKind::Relations
                            | unica_address::address::NodeKind::ChangeControl
                    )
                })
            });
    let control_apply = request.tool() == unica_execution::invocation_store::ToolIdentity::Apply
        && request
            .arguments()
            .get("ops")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|ops| {
                ops.iter()
                    .any(|op| op["op"] == "code.replace" && op["args"].get("control").is_some())
            });
    let admitted = admit_workspace_actor(
        std::path::Path::new(request.workspace_hint()),
        actors,
        &mut |_workspace_root| {
            #[cfg(test)]
            test_control::pause_admission(_workspace_root);
            cancellation.is_cancelled()
        },
        |declared, source| {
            relations
                || (source.kind == SourceSetKind::Configuration
                    && view_extension_target(request, declared).is_some())
        },
        after_actor_admission,
    )?;
    let parent_source_names = admitted
        .source_admission
        .map()
        .source_sets
        .iter()
        .filter(|source| source.kind == SourceSetKind::Configuration)
        .map(|source| source.name.clone())
        .collect::<Vec<_>>();
    let source_map = admitted.source_admission.map();
    let declared_source_names = source_map
        .source_sets
        .iter()
        .filter(|source| {
            source_map.config_path.is_some()
                && source.source_format == SourceFormat::PlatformXml
                && source.source_state == unica_source_contract::SourceSetState::Declared
        })
        .map(|source| source.name.clone())
        .collect();
    let read_sources = admitted
        .bindings
        .into_iter()
        .map(|binding| ActorReadSourceBinding { binding })
        .collect::<Vec<_>>();
    let provider_root = read_sources
        .iter()
        .find(|source| source.binding.source_set_name() == "main")
        .or_else(|| read_sources.first())
        .map(|source| source.binding.clone())
        .ok_or_else(|| WorkspaceAdmissionError::Unadmitted {
            workspace_root: admitted.workspace_root.clone(),
            cause: UnadmittedCause::ActorBindingFailed {
                stage: "no admitted source set could serve as the provider root",
            },
        })?;
    let source_creation_receipt = (request.tool()
        == unica_execution::invocation_store::ToolIdentity::Apply
        && request.arguments().len() == 1)
        .then(|| {
            request
                .arguments()
                .get("executionToken")
                .and_then(serde_json::Value::as_str)
        })
        .flatten()
        .and_then(|token| actors.source_creation_receipt(&admitted.actor, token));
    Ok(ActorBoundInvocation {
        tool: request.tool(),
        arguments: request.arguments().clone(),
        response_deadline,
        response_budget_bytes: request.response_budget_bytes,
        actor: admitted.actor,
        source_creation_receipt,
        provider_root,
        read_sources: Arc::from(read_sources),
        declared_source_names,
        parent_source_names,
        relation_sources: (relations || control_apply).then(|| Arc::new(source_map.clone())),
        parent_source_selection: Arc::new(admitted.source_admission.into_evidence()),
        workspace_identity_hash: admitted.identity,
        deliveries: resources.deliveries,
        provider_hosts: resources.provider_hosts,
        runtime_resources: resources.runtime_resources,
        runtime_service: resources.runtime_service,
    })
}

/// The extension `view` reads, when the call is a `view` of a declared extension.
fn view_extension_target(
    request: &InvocationRequest,
    declared_sources: &[ProjectSourceSet],
) -> Option<QualifiedAddress> {
    if request.tool() != unica_execution::invocation_store::ToolIdentity::View {
        return None;
    }
    request
        .arguments()
        .get("at")
        .and_then(serde_json::Value::as_str)
        .and_then(|at| QualifiedAddress::parse(at).ok())
        .filter(|at| {
            declared_sources.iter().any(|source| {
                source.name == at.source_set() && source.kind == SourceSetKind::Extension
            })
        })
}

/// The scope under which a workspace is admitted. The actor of a workspace
/// is the same only for the same inputs (`actor-identity`).
pub(in crate::infrastructure::daemon) const WORKSPACE_ACTOR_SCOPE: &str = "canonical-v0.13";

pub(in crate::infrastructure::daemon) fn closed_daemon_source_relative_path(
    path: &str,
) -> Result<std::path::PathBuf, String> {
    let mut relative = std::path::PathBuf::new();
    for component in std::path::Path::new(path).components() {
        match component {
            std::path::Component::Normal(name) => relative.push(name),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {
                return Err("source-map route is not workspace-relative".to_string());
            }
        }
    }
    Ok(relative)
}

/// Почему допуск наборов не состоялся.
///
/// Причина известна ровно в точке отказа: снаружи её пришлось бы
/// восстанавливать вторым обходом рабочего пространства, а он увидит уже
/// другое дерево. Слова для провода выбирает `server`, не эта служба — здесь
/// называется причина, а не ответ.
#[derive(Debug)]
pub(super) enum WorkspaceAdmissionError {
    /// Реестр акторов отравлен и до перезапуска не допустит ничего.
    RegistryFailed,
    /// Корень рабочего пространства не определён — искать наборы негде.
    WorkspaceUndiscoverable { reason: String },
    /// Корень известен, а допущенного набора PlatformXml в нём нет.
    Unadmitted {
        workspace_root: std::path::PathBuf,
        cause: UnadmittedCause,
    },
}

/// Отчего в известном корне не оказалось допущенного набора PlatformXml.
#[derive(Debug)]
pub(super) enum UnadmittedCause {
    /// Рабочая область не заведена: ни `v8project.yaml`, ни автоопределяемых
    /// корней 1С.
    Uninitialized,
    /// `v8project.yaml` на месте, но прочитать его нельзя.
    ProjectConfigInvalid(String),
    /// Обход наборов не завершился, и не по сроку.
    SourceDiscoveryFailed(String),
    /// Явная отмена задачи остановила обход до связывания актора.
    AdmissionCancelled,
    /// Наборы объявлены, но ни один не в формате выгрузки конфигуратора.
    NoPlatformXmlSourceSet(Vec<ProjectSourceSet>),
    /// Набор PlatformXml объявлен, но его корень не читается.
    SourceRootUnreadable {
        source_set: String,
        path: String,
        reason: &'static str,
    },
    /// Наборы отобраны, но актор их не связал.
    ActorBindingFailed { stage: &'static str },
    /// Повторное открытие имени корня временно не подтвердило его идентичность.
    ActorRootUnavailable,
}

/// Test control of the workspace admission walk: a test can hold the walk at
/// its first checkpoint for one workspace root and release it later.
#[cfg(test)]
pub(crate) mod test_control {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};
    use std::time::Duration;

    #[derive(Default)]
    struct Gate {
        state: Mutex<(usize, bool)>,
        changed: Condvar,
    }

    fn gates() -> &'static Mutex<HashMap<PathBuf, Arc<Gate>>> {
        static GATES: OnceLock<Mutex<HashMap<PathBuf, Arc<Gate>>>> = OnceLock::new();
        GATES.get_or_init(Mutex::default)
    }

    pub(crate) struct AdmissionPause {
        workspace: PathBuf,
        gate: Arc<Gate>,
    }

    impl AdmissionPause {
        pub(crate) fn install(workspace: PathBuf) -> Self {
            let gate = Arc::new(Gate::default());
            assert!(gates()
                .lock()
                .unwrap()
                .insert(workspace.clone(), Arc::clone(&gate))
                .is_none());
            Self { workspace, gate }
        }

        pub(crate) fn wait_until_entered(&self) {
            let (state, _) = self
                .gate
                .changed
                .wait_timeout_while(
                    self.gate.state.lock().unwrap(),
                    Duration::from_secs(10),
                    |(entries, _)| *entries == 0,
                )
                .unwrap();
            assert!(state.0 >= 1, "workspace admission reached its walk");
        }

        /// How many admission checkpoints this workspace's walk has reached.
        pub(crate) fn entries(&self) -> usize {
            self.gate.state.lock().unwrap().0
        }

        pub(crate) fn release(&self) {
            self.gate
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .1 = true;
            self.gate.changed.notify_all();
        }
    }

    impl Drop for AdmissionPause {
        fn drop(&mut self) {
            self.release();
            gates()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&self.workspace);
        }
    }

    thread_local! {
        static APPLY_DEADLINES: std::cell::RefCell<Vec<(super::ProviderDeadline, Option<Duration>)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    /// The cutoff and remaining time handed to the actor at admission or saved execution.
    pub(super) fn record_apply_deadline(deadline: super::ProviderDeadline) {
        APPLY_DEADLINES.with(|deadlines| {
            deadlines
                .borrow_mut()
                .push((deadline, deadline.remaining()));
        });
    }

    pub(crate) fn take_apply_deadlines() -> Vec<Option<Duration>> {
        APPLY_DEADLINES.with(|deadlines| {
            std::mem::take(&mut *deadlines.borrow_mut())
                .into_iter()
                .map(|(_, remaining)| remaining)
                .collect()
        })
    }

    pub(crate) fn take_apply_deadline_values() -> Vec<super::ProviderDeadline> {
        APPLY_DEADLINES.with(|deadlines| {
            std::mem::take(&mut *deadlines.borrow_mut())
                .into_iter()
                .map(|(deadline, _)| deadline)
                .collect()
        })
    }

    pub(super) fn pause_admission(workspace: &Path) {
        let gate = gates().lock().unwrap().get(workspace).cloned();
        if let Some(gate) = gate {
            let mut state = gate.state.lock().unwrap();
            state.0 += 1;
            gate.changed.notify_all();
            while !state.1 {
                state = gate.changed.wait(state).unwrap();
            }
        }
    }
}

#[cfg(test)]
mod registration_cache_tests {
    use super::*;
    use crate::application::v13::view::{ViewRequest, ViewService};
    use crate::infrastructure::v13_large_configuration::RegistrationIndex;
    use unica_execution::clock::TokioClock;
    use unica_execution::invocation_store::ToolIdentity;
    use unica_navigation::result_store::ViewCursorStore;

    fn registrations(source: &ActorReadSourceCapability) -> Arc<RegistrationIndex> {
        source
            .registration_cache
            .registrations(&source.retained_root(), &|| Ok(()))
            .unwrap()
    }

    /// Parses of `Configuration.xml` and of the support marker one
    /// `view <set>:Configuration` performs through a fresh capability.
    fn root_view_parses(source: &ActorReadSourceCapability) -> (bool, usize, usize) {
        let cancellation = CancellationToken::new();
        let authority = source.logical_view_read_authority(&cancellation).unwrap();
        let service = ViewService::new(authority, ViewCursorStore::default());
        let at = format!("{}:Configuration", source.source_set_name());
        let result = service.view(ViewRequest::new(&at).unwrap());
        let authority = service.authority_for_test();
        (
            result.ok,
            authority.configuration_payload_read_count(),
            authority.support_state_read_count(),
        )
    }

    /// rule: INV.SOURCE.CONFIGURATION-ROOT-CACHE-REUSE
    #[test]
    fn medium_logical_read_retains_root_artifacts_across_calls_and_isolates_sources() {
        let workspace = tempfile::tempdir().unwrap();
        let xml = |name: &str| {
            format!(
                r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration><Properties><Name>Store</Name></Properties><ChildObjects><Catalog>{name}</Catalog></ChildObjects></Configuration></MetaDataObject>"#
            )
        };
        for name in ["parent", "ext"] {
            std::fs::create_dir(workspace.path().join(name)).unwrap();
            std::fs::write(
                workspace.path().join(name).join("Configuration.xml"),
                xml("First"),
            )
            .unwrap();
        }
        std::fs::write(workspace.path().join("v8project.yaml"),
            "format: DESIGNER\nsource-set:\n  - name: parent\n    type: CONFIGURATION\n    path: parent\n  - name: ext\n    type: EXTENSION\n    path: ext\n").unwrap();
        let request = InvocationRequest::new(
            ToolIdentity::View,
            serde_json::json!({"at": "ext:Configuration"}),
            std::fs::canonicalize(workspace.path())
                .unwrap()
                .to_string_lossy(),
            7_000,
        )
        .unwrap();
        let actors = crate::infrastructure::source_workspace::actor_registry();
        let bind = || {
            bind_workspace_invocation(
                &request,
                &actors,
                Arc::default(),
                Arc::default(),
                Arc::default(),
                None,
                InvocationResponseDeadline::capture(Arc::new(TokioClock)),
            )
            .unwrap()
        };
        // Let the stamps leave the timestamp-granularity window, as files
        // of a real workspace have, so the actor may retain what it parsed.
        std::thread::sleep(std::time::Duration::from_millis(2_100));
        let cancellation = CancellationToken::new();
        let execution = bind().begin_execution(&cancellation).unwrap();
        let first = execution.read_sources().unwrap().remove(0);
        let index = registrations(&first);
        assert_eq!(root_view_parses(&first), (true, 1, 0));

        // Sources stay isolated: the parent set has its own retained artifacts.
        execution
            .admit_borrowing_parent_sources(&cancellation)
            .unwrap();
        let parent = execution
            .read_sources()
            .unwrap()
            .into_iter()
            .find(|source| source.source_set_name() == "parent")
            .unwrap();
        assert!(!Arc::ptr_eq(
            &first.registration_cache,
            &parent.registration_cache
        ));

        // A later call reuses what the actor retained while no file changed.
        let next = bind()
            .begin_execution(&cancellation)
            .unwrap()
            .read_sources()
            .unwrap()
            .remove(0);
        assert!(Arc::ptr_eq(
            &first.registration_cache,
            &next.registration_cache
        ));
        assert_ne!(first.read_identity, next.read_identity);
        assert!(Arc::ptr_eq(&index, &registrations(&next)));
        assert_eq!(first.registration_cache.registration_builds_for_test(), 1);
        assert_eq!(root_view_parses(&next), (true, 0, 0));

        // A changed support marker is read again by the next call.
        let marker = workspace.path().join("ext/Ext/ParentConfigurations.bin");
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::copy(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(
                "../../tests/fixtures/formats/platform_xml/2.20/support-edit-bin-only/src/Ext/ParentConfigurations.bin",
            ),
            &marker,
        )
        .unwrap();
        // Let the stamps leave the timestamp-granularity window, as files
        // of a real workspace have, so the actor may retain what it parsed.
        std::thread::sleep(std::time::Duration::from_millis(2_100));
        let after_marker = bind()
            .begin_execution(&cancellation)
            .unwrap()
            .read_sources()
            .unwrap()
            .remove(0);
        assert_eq!(root_view_parses(&after_marker), (true, 1, 1));

        // A changed Configuration.xml is never served from the old index.
        std::fs::write(workspace.path().join("ext/Configuration.xml"), xml("Later")).unwrap();
        let after_edit = bind()
            .begin_execution(&cancellation)
            .unwrap()
            .read_sources()
            .unwrap()
            .remove(0);
        let fresh = registrations(&after_edit);
        assert_eq!(first.registration_cache.registration_builds_for_test(), 2);
        assert!(fresh.contains("Catalog", "Later", &|| Ok(())).unwrap());
        assert!(!fresh.contains("Catalog", "First", &|| Ok(())).unwrap());
        assert_eq!(root_view_parses(&after_edit), (true, 1, 0));
    }
}

#[cfg(test)]
mod search_line_tests {
    use super::read_search_line_bounded;
    use std::io::{BufReader, Cursor, ErrorKind};

    #[test]
    fn overlong_line_refuses_before_retaining_unbounded_bytes() {
        let mut reader = BufReader::with_capacity(3, Cursor::new(b"abcdefghij\n"));
        let mut line = Vec::new();
        let error = read_search_line_bounded(&mut reader, &mut line, 8, || Ok(()))
            .expect_err("a line beyond the search limit must not be matched in fragments");
        assert_eq!(error.kind(), ErrorKind::FileTooLarge);
        assert!(error.to_string().contains("source line exceeds"));
        assert!(line.len() <= 8);
    }
}

#[cfg(test)]
mod body_range_refusal_tests {
    use super::*;
    use crate::infrastructure::daemon::protocol::InvocationRequest;
    use serde_json::json;
    use unica_execution::clock::TokioClock;
    use unica_execution::invocation_store::ToolIdentity;

    fn workspace() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/acceptance/workspace-resolve");
        for name in [
            "v8project.yaml",
            "src/Configuration.xml",
            "src/CommonModules/Probe.xml",
            "src/CommonModules/Probe/Ext/Module.bsl",
        ] {
            let to = root.path().join(name);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(fixture.join(name), to).unwrap();
        }
        root
    }

    fn prepared(
        root: &std::path::Path,
        tool: ToolIdentity,
        args: serde_json::Value,
    ) -> ActorBoundExecution {
        let request = InvocationRequest::new(
            tool,
            args,
            std::fs::canonicalize(root).unwrap().to_string_lossy(),
            7000,
        )
        .unwrap();
        bind_workspace_invocation(
            &request,
            &crate::infrastructure::source_workspace::actor_registry(),
            Arc::default(),
            Arc::default(),
            Arc::default(),
            None,
            InvocationResponseDeadline::capture(Arc::new(TokioClock)),
        )
        .unwrap()
        .begin_execution(&CancellationToken::new())
        .unwrap()
    }

    fn args(top: &str, target: Option<&str>) -> serde_json::Value {
        let mut args = json!({"text":"Возврат;"});
        if let Some(target) = target {
            args["at"] = json!(target);
        }
        json!({"at":top,"ops":[{"op":"code.replace","args":args}]})
    }

    /// rule: INV.APP.ACTOR-AUTHENTICATED-SOURCE-CAPABILITIES
    #[test]
    fn body_range_refusal_capability_is_closed_to_the_original_unpublished_call() {
        let root = workspace();
        let ranged = QualifiedAddress::parse("main:CommonModule.Probe.Body#L4").unwrap();
        let whole = "main:CommonModule.Probe.Body";
        for arguments in [
            args(&ranged.to_string(), Some(whole)),
            args("main:CommonModule.Probe", Some(&ranged.to_string())),
        ] {
            let execution = prepared(root.path(), ToolIdentity::Apply, arguments);
            assert!(matches!(
                execution.revision,
                ActorExecutionRevision::UnpublishedApply(_)
            ));
            let source = execution.apply_range_refusal_source(&ranged).unwrap();
            assert_eq!(source.source_set_name(), "main");
            assert!(source.deadline().remaining().is_none());
            let cancellation = CancellationToken::new();
            let authority = source.logical_view_read_authority(&cancellation).unwrap();
            assert_eq!(
                authority
                    .narrowest_body_for_lines(&ranged, 4, 4)
                    .unwrap()
                    .to_string(),
                "main:CommonModule.Probe.Method.Ping.Body"
            );
            assert!(execution
                .apply_range_refusal_source(
                    &QualifiedAddress::parse("main:CommonModule.Probe.Body#L5").unwrap()
                )
                .is_err());
            assert!(execution
                .apply_range_refusal_source(
                    &QualifiedAddress::parse("foreign:CommonModule.Probe.Body#L4").unwrap()
                )
                .is_err());
            assert!(execution
                .apply_range_refusal_source(&ranged.without_line_range())
                .is_err());
            let request = ApplyRequest::parse(&json!({"at":whole,"ops":[{"op":"code.replace","args":{"text":"Возврат;"}}],"dryRun":true}).as_object().unwrap().clone(), &["main"]).unwrap();
            test_control::take_apply_deadlines();
            assert!(
                execution
                    .admit_apply(&request, None, &cancellation)
                    .is_err(),
                "an op override cannot turn the original ranged call into mutation admission"
            );
            assert!(test_control::take_apply_deadlines().is_empty());
            let ActorExecutionRevision::UnpublishedApply(confirmed) = &execution.revision else {
                unreachable!();
            };
            confirmed.store(true, std::sync::atomic::Ordering::Release);
            assert!(execution.apply_range_refusal_source(&ranged).is_err());
        }
        let ordinary = prepared(root.path(), ToolIdentity::Apply, args(whole, None));
        assert!(
            ordinary.apply_range_refusal_source(&ranged).is_err(),
            "an ordinary apply cannot fabricate a ranged sibling target"
        );
        let mut parsed = args(whole, Some(&ranged.to_string()))
            .as_object()
            .unwrap()
            .clone();
        parsed.insert("dryRun".into(), json!(true));
        let parsed = ApplyRequest::parse(&parsed, &["main"]).unwrap();
        assert!(
            ordinary
                .admit_apply(&parsed, None, &CancellationToken::new())
                .is_err(),
            "a ranged parsed operation cannot acquire mutation admission"
        );
        assert!(test_control::take_apply_deadlines().is_empty());
        let read = prepared(
            root.path(),
            ToolIdentity::View,
            json!({"at":ranged.to_string()}),
        );
        assert!(read.apply_range_refusal_source(&ranged).is_err());
    }

    /// rule: INV.APP.ACTOR-AUTHENTICATED-SOURCE-CAPABILITIES
    #[test]
    fn body_range_refusal_capability_rejects_foreign_actor_and_preserves_profile() {
        use unica_source_contract::{SourceFormat, SourceProfile, SourceSetKind};

        use unica_workspace::actor::WorkspaceSourceSetInput;

        let root = workspace();
        let other = workspace();
        let ranged = QualifiedAddress::parse("main:CommonModule.Probe.Body#L4").unwrap();
        let mut execution = prepared(
            root.path(),
            ToolIdentity::Apply,
            args(&ranged.to_string(), None),
        );
        let foreign = prepared(
            other.path(),
            ToolIdentity::Apply,
            args(&ranged.to_string(), None),
        );
        execution.invocation.read_sources = vec![ActorReadSourceBinding {
            binding: foreign.invocation.read_sources[0].binding.clone(),
        }]
        .into();
        assert!(execution.apply_range_refusal_source(&ranged).is_err());
        let mut execution = prepared(
            root.path(),
            ToolIdentity::Apply,
            args(&ranged.to_string(), None),
        );
        let source = root.path().join("src");
        let actor = crate::infrastructure::source_workspace::actor_registry()
            .get_or_create(
                execution.workspace_context(),
                [WorkspaceSourceSetInput::new(
                    "main",
                    &source,
                    SourceSetKind::Configuration,
                    SourceFormat::PlatformXml,
                    SourceProfile::TestPlatform8_3_28Format2_20,
                )],
                "canonical-v0.13",
            )
            .unwrap();
        execution.invocation.read_sources = vec![ActorReadSourceBinding {
            binding: actor.bind_provider_root("main", &source).unwrap(),
        }]
        .into();
        execution.invocation.actor = actor;
        let capability = execution.apply_range_refusal_source(&ranged).unwrap();
        assert!(
            capability
                .logical_view_read_authority(&CancellationToken::new())
                .is_err(),
            "an unsupported bound profile stays unsupported"
        );
    }

    /// rule: INV.APP.ACTOR-AUTHENTICATED-SOURCE-CAPABILITIES
    #[test]
    fn body_range_refusal_read_preserves_cancellation_and_rejects_replaced_root() {
        use unica_workspace::test_support::{
            attempt_retained_directory_replacement_for_test, RetainedDirectoryReplacementOutcome,
        };
        let root = workspace();
        let ranged = QualifiedAddress::parse("main:CommonModule.Probe.Body#L4").unwrap();
        let execution = prepared(
            root.path(),
            ToolIdentity::Apply,
            args(&ranged.to_string(), None),
        );
        let capability = execution.apply_range_refusal_source(&ranged).unwrap();
        let cancellation = CancellationToken::new();
        let authority = capability
            .logical_view_read_authority(&cancellation)
            .unwrap();
        cancellation.cancel();
        assert_eq!(
            authority
                .narrowest_body_for_lines(&ranged, 4, 4)
                .unwrap_err()
                .code(),
            RefusalCode::Cancelled
        );
        let cancellation = CancellationToken::new();
        let authority = capability
            .logical_view_read_authority(&cancellation)
            .unwrap();
        let source = root.path().join("src");
        match attempt_retained_directory_replacement_for_test(&source, &root.path().join("old-src"))
            .unwrap()
        {
            RetainedDirectoryReplacementOutcome::Replaced => {
                assert!(execution.apply_range_refusal_source(&ranged).is_err());
                assert!(authority.narrowest_body_for_lines(&ranged, 4, 4).is_err());
            }
            _ => { /* This platform prevents replacement while the root is retained. */ }
        }
    }

    /// rule: INV.APP.ACTOR-AUTHENTICATED-SOURCE-CAPABILITIES
    #[test]
    fn body_range_refusal_publication_rechecks_cancellation_after_advisory_read() {
        let root = workspace();
        let ranged = QualifiedAddress::parse("main:CommonModule.Probe.Body#L4").unwrap();
        let execution = prepared(
            root.path(),
            ToolIdentity::Apply,
            args(&ranged.to_string(), None),
        );
        let cancellation = CancellationToken::new();
        let source = execution.apply_range_refusal_source(&ranged).unwrap();
        let authority = source.logical_view_read_authority(&cancellation).unwrap();
        let body = authority.narrowest_body_for_lines(&ranged, 4, 4).unwrap();
        drop(authority);
        drop(source);
        let mut refusal = DomainResult::canonical_rejection(
            Some(ranged.to_string()),
            RefusalCode::BadValue,
            "Body ranges are read-only",
        );
        refusal.next.push(json!({"tool":"unica.view","args":{"at":body.prefix(body.segments().len()-1).to_string()}}));
        cancellation.cancel();
        let result = execution
            .publish(Ok(refusal), &cancellation)
            .unwrap()
            .unwrap();
        assert_eq!(result.diagnostics[0]["code"], "cancelled", "an advisory obtained before cancellation cannot bypass the publication fence: {result:?}");
        assert!(result.next.is_empty());
    }

    /// rule: INV.APP.ACTOR-AUTHENTICATED-SOURCE-CAPABILITIES
    #[test]
    fn body_range_refusal_publication_rechecks_root_after_advisory_read() {
        use unica_workspace::test_support::{
            attempt_retained_directory_replacement_for_test, RetainedDirectoryReplacementOutcome,
        };
        let root = workspace();
        let ranged = QualifiedAddress::parse("main:CommonModule.Probe.Body#L4").unwrap();
        let execution = prepared(
            root.path(),
            ToolIdentity::Apply,
            args(&ranged.to_string(), None),
        );
        let cancellation = CancellationToken::new();
        let source = execution.apply_range_refusal_source(&ranged).unwrap();
        let authority = source.logical_view_read_authority(&cancellation).unwrap();
        let body = authority.narrowest_body_for_lines(&ranged, 4, 4).unwrap();
        drop(authority);
        drop(source);
        let mut refusal = DomainResult::canonical_rejection(
            Some(ranged.to_string()),
            RefusalCode::BadValue,
            "Body ranges are read-only",
        );
        refusal.next.push(json!({"tool":"unica.view","args":{"at":body.prefix(body.segments().len()-1).to_string()}}));
        if matches!(
            attempt_retained_directory_replacement_for_test(
                &root.path().join("src"),
                &root.path().join("old-src")
            )
            .unwrap(),
            RetainedDirectoryReplacementOutcome::Replaced
        ) {
            assert!(
                matches!(
                    execution.publish(Ok(refusal), &cancellation),
                    Err(super::ExecutionBoundaryError::BindingChanged(_))
                ),
                "a retained-source advisory must not publish after its named root was replaced"
            );
        } else {
            unica_process::test_support::skip_without_host_capability(
                unica_process::test_support::HostCapability::RenameUnderOpenHandle,
                "the platform keeps a retained source root from being replaced",
            );
        }
    }
}
