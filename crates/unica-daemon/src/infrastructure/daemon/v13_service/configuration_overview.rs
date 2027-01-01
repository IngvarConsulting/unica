//! Обзор по запросу. Курсор продолжает снимок без повторного чтения графа.
use super::*;
use crate::application::ports::ApplicationPorts;
use std::path::Path;
use unica_code_intelligence::model::{
    CodeIntelligenceReadData, CodeIntelligenceReadRequest, GraphOverview, ProviderCapability,
};
use unica_workspace::paths::{normalize_path_identity, path_starts_with_host_root};

fn inventory(data: &Value) -> Option<(u64, Vec<Value>)> {
    let mut items = Vec::new();
    let mut registered = 0u64;
    for branch in data["branches"].as_array()? {
        let at = branch["at"].as_str()?;
        let address = QualifiedAddress::parse(at).ok()?;
        let [segment] = address.segments() else {
            continue;
        };
        if !segment.kind().is_metadata_kind() || segment.name().is_some() {
            continue;
        }
        let count = branch["count"].as_u64()?;
        if count == 0 {
            continue;
        }
        registered = registered.checked_add(count)?;
        let kind = segment.kind().as_str();
        let title = segment
            .kind()
            .declaration()
            .russian
            .first()
            .copied()
            .unwrap_or(kind);
        items.push(json!({"at":at,"kind":kind,"title":title,"registered":count}));
    }
    Some((registered, items))
}

impl CanonicalV13ReadService {
    pub(super) fn configuration_overview(
        &self,
        invocation: &ActorBoundExecution,
        cancellation: &CancellationToken,
        request: ViewRequest,
        address: &QualifiedAddress,
    ) -> DomainResult {
        let owner = address.prefix(1);
        let at = address.to_string();
        let fail = |code, msg: &str| error_result(Some(at.clone()), code, msg);
        let unreadable = |msg: &str| {
            error_result_detailed(Some(at.clone()), RefusalDetail::SourceUnreadable, msg)
        };
        let Ok(sources) = invocation.read_sources() else {
            return unreadable("overview sources unavailable");
        };
        let Some(source) = sources
            .into_iter()
            .find(|s| s.source_set_name() == address.source_set())
        else {
            return unreadable("overview source unavailable");
        };
        if source.source_kind() != SourceSetKind::Configuration {
            return fail(
                RefusalCode::BadValue,
                "Overview requires a configuration source set",
            );
        }
        let Ok(authority) = source.logical_view_read_authority(cancellation) else {
            return unreadable("configuration unavailable");
        };
        let service = ViewService::with_shared_cursors(authority, Arc::clone(&self.cursors));
        if request.cursor().is_some() {
            return enforce_view_result_limit(service.view_saved_collection(request, &owner), &at);
        }
        let root = source.retained_root();
        let stamp = || {
            root.relative_file_stamp(Path::new("Configuration.xml"))
                .ok()
                .flatten()
        };
        let before = stamp();
        let mut configuration =
            service.view(ViewRequest::new(&owner.to_string()).expect("configuration owner"));
        if !configuration.ok {
            configuration.at = Some(at);
            return configuration;
        }
        let Some((registered, items)) = configuration.data.as_ref().and_then(inventory) else {
            return fail(
                RefusalCode::InvalidResult,
                "invalid configuration inventory",
            );
        };
        let graph = match self.overview_graph(
            invocation,
            address,
            root.path(),
            source.deadline(),
            cancellation,
        ) {
            Ok(graph) => graph,
            Err(refusal) => return *refusal,
        };
        if cancellation.is_cancelled() {
            return fail(RefusalCode::Cancelled, "overview cancelled");
        }
        if let Err(error) = invocation
            .source_selection_evidence()
            .validate(source.deadline(), cancellation)
        {
            use unica_workspace::selection_evidence::SourceSelectionEvidenceErrorKind;
            let code = match error.kind() {
                SourceSelectionEvidenceErrorKind::Cancelled => RefusalCode::Cancelled,
                SourceSelectionEvidenceErrorKind::Deadline => RefusalCode::DeadlineExceeded,
                SourceSelectionEvidenceErrorKind::Changed => RefusalCode::SourceSelectionChanged,
                SourceSelectionEvidenceErrorKind::Provider => {
                    return unreadable("cannot confirm overview source selection");
                }
            };
            return fail(code, "cannot confirm overview source selection");
        }
        if before.is_none() || stamp() != before || root.validate_named_identity().is_err() {
            return fail(
                RefusalCode::ConcurrentChange,
                "configuration changed while reading overview",
            );
        }
        let props = json!({
            "metadata": {
                "sourceSet": address.source_set(),
                "registeredObjects": registered,
                "nonEmptyKinds": items.len()
            },
            "graph": graph
        });
        let mut hash = Sha256::new();
        serde_json::to_writer(&mut hash, &(&props, &items)).expect("overview serializes");
        let rev = format!("sha256:{:x}", hash.finalize());
        enforce_view_result_limit(
            service.view_versioned_collection(request, &owner, rev, props, items),
            &at,
        )
    }

    fn overview_graph(
        &self,
        invocation: &ActorBoundExecution,
        address: &QualifiedAddress,
        root: &Path,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<Value, Box<DomainResult>> {
        let fail = |code, msg: &str| Box::new(error_result(Some(address.to_string()), code, msg));
        let detailed = |detail, msg: &str| {
            Box::new(error_result_detailed(
                Some(address.to_string()),
                detail,
                msg,
            ))
        };
        let workspace = invocation.workspace_context();
        let set = address.source_set();
        #[cfg(not(test))]
        let need_engine = true;
        #[cfg(test)]
        let need_engine =
            crate::infrastructure::application_ports::CODE_INTELLIGENCE_PROVIDER_OVERRIDE
                .with(|slot| slot.borrow().is_none());
        if need_engine {
            require_engine(
                &workspace.cwd,
                BSL_ANALYZER_ENGINE,
                Some(address.to_string()),
            )?;
        }
        let context =
            super::super::v13_call_graph::graph_context(self.ports.as_ref(), workspace, set)
                .map_err(|_| {
                    detailed(RefusalDetail::SourceUnreadable, "graph source unavailable")
                })?;
        let evidence = invocation.source_selection_evidence();
        let unproven = || json!({"state":"unavailable","reason":"unprovenScope"});
        let Ok(selected) = normalize_path_identity(root) else {
            return Ok(unproven());
        };
        if context.source_root.source_set.as_deref() != Some(set)
            || normalize_path_identity(&context.source_root.path)
                .ok()
                .as_ref()
                != Some(&selected)
        {
            return Ok(unproven());
        }
        let mut matches = 0;
        for path in evidence.source_set_paths() {
            let Ok(other) = normalize_path_identity(&evidence.workspace_path().join(path)) else {
                return Ok(unproven());
            };
            if other == selected {
                matches += 1
            } else if path_starts_with_host_root(&other, &selected) {
                return Ok(unproven());
            }
        }
        if matches != 1 {
            return Ok(unproven());
        }
        let operational = crate::infrastructure::operational_config::load_operational_config(
            &workspace.workspace_root,
        )
        .map_err(|_| {
            fail(
                RefusalCode::InvalidState,
                "operational configuration unavailable",
            )
        })?;
        let registry = self
            .ports
            .code_intelligence_registry()
            .map_err(|_| detailed(RefusalDetail::ProviderAbsent, "graph registry unavailable"))?;
        let Some(provider) = registry.provider_for(ProviderCapability::GraphOverview) else {
            return Ok(json!({"state":"unavailable","reason":"unsupportedOverview"}));
        };
        let budget = operational.code_intelligence().provider_read_timeout();
        let budget = deadline.remaining().map_or(budget, |left| budget.min(left));
        if budget.is_zero() {
            return Err(fail(
                RefusalCode::DeadlineExceeded,
                "overview deadline elapsed",
            ));
        }
        let start = std::time::Instant::now();
        let answer = unica_code_intelligence::coordinator::execute_provider_read(
            provider,
            CodeIntelligenceReadRequest::GraphOverview,
            context,
            budget,
            cancellation,
        );
        if cancellation.is_cancelled() {
            return Err(fail(RefusalCode::Cancelled, "overview cancelled"));
        }
        if start.elapsed() >= budget {
            return Err(fail(
                RefusalCode::DeadlineExceeded,
                "graph overview deadline elapsed",
            ));
        }
        if need_engine && !answer.as_ref().is_ok_and(|o| o.ok) {
            if let Some(reason) = engine_failure_refusal(
                &workspace.cwd,
                BSL_ANALYZER_ENGINE,
                Some(address.to_string()),
                cancellation,
            ) {
                return Err(Box::new(reason));
            }
        }
        let Ok(outcome) = answer else {
            return Ok(
                json!({"state":"unavailable","reason":"graphUnavailable","sourceSets":[set]}),
            );
        };
        let Some(CodeIntelligenceReadData::GraphOverview(graph)) =
            outcome.data.filter(|_| outcome.ok)
        else {
            return Err(fail(RefusalCode::InvalidResult, "invalid graph overview"));
        };
        let mut data = json!(graph);
        data["sourceSets"] = json!([set]);
        if matches!(graph, GraphOverview::Unavailable) {
            data["reason"] = json!("graphUnavailable")
        }
        Ok(data)
    }
}

#[test]
fn overview_counts_registrations_only() {
    let data = json!({"branches":[{"at":"main:Module","count":4},{"at":"main:Role","count":0},{"at":"main:Configuration.Relation","count":2}]});
    assert_eq!(inventory(&data), Some((0, vec![])));
    assert!(inventory(&json!({"branches":[{"at":"main:Catalog"}]})).is_none());
}
