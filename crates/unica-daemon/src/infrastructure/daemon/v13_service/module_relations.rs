//! Cross-source navigation only for an explicit module or method question.
use super::*;
use crate::infrastructure::v13_read::module_relations;

impl CanonicalV13ReadService {
    pub(super) fn module_relations(
        &self,
        invocation: &ActorBoundExecution,
        cancellation: &CancellationToken,
        at: QualifiedAddress,
        request: ViewRequest,
    ) -> DomainResult {
        let reject = |code, message: &str| error_result(Some(at.to_string()), code, message);
        let unavailable = |message: &str| {
            error_result_detailed(Some(at.to_string()), RefusalDetail::ProviderAbsent, message)
        };
        let Some(map) = invocation.relation_sources() else {
            return reject(
                RefusalCode::InvalidState,
                "Relations requires an admitted project",
            );
        };
        if at.segments().len() < 2 || at.line_range().is_some() {
            return reject(
                RefusalCode::BadValue,
                "Relations requires a module or method",
            );
        }
        let owner = at.prefix(at.segments().len() - 1);
        let sources = match invocation.read_sources() {
            Ok(sources) => sources,
            Err(_) => return unavailable("relation sources are unavailable"),
        };
        let Some(selected) = sources
            .iter()
            .find(|s| s.source_set_name() == at.source_set())
        else {
            return unavailable("module source is unavailable");
        };
        let Ok(authority) = selected.logical_view_read_authority(cancellation) else {
            return unavailable("module is unavailable");
        };
        let answer = if request.cursor().is_some() {
            ViewService::with_shared_cursors(authority, Arc::clone(&self.cursors))
                .view_saved_collection(request, &owner)
        } else {
            let mut readers = vec![authority];
            for other in sources
                .iter()
                .filter(|s| s.source_set_name() != at.source_set())
            {
                if let Ok(reader) = other.logical_view_read_authority(cancellation) {
                    readers.push(reader);
                }
            }
            let edges = match module_relations::collect(&owner, &readers, map) {
                Ok(edges) => edges,
                Err(err) => return view_error_result(Some(at.to_string()), err),
            };
            ViewService::with_shared_cursors(readers.swap_remove(0), Arc::clone(&self.cursors))
                .view_relations(request, &owner, edges.revision, edges.complete, edges.items)
        };
        enforce_view_result_limit(answer, &at.to_string())
    }
}

use module_relations::control::Control;

impl CanonicalV13ReadService {
    pub(super) fn control_snapshot(
        &self,
        invocation: &ActorBoundExecution,
        cancellation: &CancellationToken,
        method: &QualifiedAddress,
        parent: Option<&str>,
    ) -> Result<Control, Box<DomainResult>> {
        let reject = || {
            Box::new(error_result(
                Some(method.to_string()),
                RefusalCode::InvalidState,
                "control inputs unavailable",
            ))
        };
        let map = invocation.relation_sources().ok_or_else(reject)?;
        let capabilities = match parent {
            None => invocation.read_sources().map_err(|_| reject())?,
            Some(name) => invocation
                .control_read_sources(method.source_set(), name)
                .map_err(|_| reject())?,
        };
        let readers = capabilities
            .iter()
            .filter_map(|s| s.logical_view_read_authority(cancellation).ok())
            .collect::<Vec<_>>();
        module_relations::control::read(method, &readers, map)
            .map_err(|e| Box::new(view_error_result(Some(method.to_string()), e)))
    }
}
