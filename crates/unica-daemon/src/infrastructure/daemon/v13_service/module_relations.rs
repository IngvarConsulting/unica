//! Cross-source navigation only for an explicit module or method question.
use super::*;
use crate::infrastructure::v13_read::module_relations;
use std::collections::BTreeMap;

pub(in crate::infrastructure::daemon) fn parse_drafts(
    arguments: &Map<String, Value>,
) -> Result<BTreeMap<String, module_relations::Draft<'_>>, &'static str> {
    let mut drafts = BTreeMap::new();
    let edit = arguments.contains_key("edit");
    let Some(input) = arguments.get("drafts") else {
        if edit {
            return Err("edit requires a ChangeControl method and drafts");
        }
        return Ok(drafts);
    };
    let Some(at) = arguments
        .get("at")
        .and_then(Value::as_str)
        .and_then(|s| QualifiedAddress::parse(s).ok())
    else {
        return Err("drafts requires a Relations address");
    };
    let control = at
        .segments()
        .last()
        .is_some_and(|s| s.kind() == NodeKind::ChangeControl);
    if !(control
        || at
            .segments()
            .last()
            .is_some_and(|s| s.kind() == NodeKind::Relations))
        || arguments
            .keys()
            .any(|k| !matches!(k.as_str(), "at" | "limit" | "drafts") && !(control && k == "edit"))
    {
        return Err("drafts is only valid on the first Relations or ChangeControl page");
    }
    let entries = input
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or("drafts requires a nonempty array")?;
    for item in entries {
        let (Some(module), Some(if_rev), Some(text)) = (
            item["moduleAt"].as_str(),
            item["ifRev"].as_str(),
            item["text"].as_str(),
        ) else {
            return Err("each draft requires moduleAt, ifRev and text strings");
        };
        if item.as_object().is_none_or(|o| o.len() != 3)
            || if_rev.is_empty()
            || text.starts_with('\u{feff}')
        {
            return Err("use a saved Body revision and the complete draft text without BOM");
        }
        let at = QualifiedAddress::parse(module).map_err(|_| "invalid draft moduleAt")?;
        if at.line_range().is_some()
            || unica_address::module_routes::module_route(&at).is_none()
            || at.to_string() != module
        {
            return Err("moduleAt must address the module itself");
        }
        if drafts
            .insert(
                module.to_string(),
                module_relations::Draft { at, if_rev, text },
            )
            .is_some()
        {
            return Err("duplicate draft moduleAt");
        }
    }
    Ok(drafts)
}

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
            let drafts = match parse_drafts(invocation.arguments()) {
                Ok(drafts) => drafts,
                Err(message) => return reject(RefusalCode::BadValue, message),
            };
            let (rev, props, items) = if at
                .segments()
                .last()
                .is_some_and(|s| s.kind() == NodeKind::ChangeControl)
            {
                let doc = match module_relations::control::document(
                    &owner, None, drafts, &readers, map,
                ) {
                    Ok(doc) => doc,
                    Err(err) => return view_error_result(Some(at.to_string()), err),
                };
                (doc.rev, doc.props, doc.items)
            } else {
                let edges = match module_relations::collect(&owner, drafts, &readers, map) {
                    Ok(edges) => edges,
                    Err(err) => return view_error_result(Some(at.to_string()), err),
                };
                (
                    edges.revision,
                    json!({"sourceCoverage":{"complete":edges.complete}}),
                    edges.items,
                )
            };
            ViewService::with_shared_cursors(readers.swap_remove(0), Arc::clone(&self.cursors))
                .view_versioned_collection(request, &owner, rev, props, items)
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
    ) -> Result<Control, Box<DomainResult>> {
        let reject = || {
            Box::new(error_result(
                Some(method.to_string()),
                RefusalCode::InvalidState,
                "control inputs unavailable",
            ))
        };
        let map = invocation.relation_sources().ok_or_else(reject)?;
        let capabilities = invocation.read_sources().map_err(|_| reject())?;
        let readers = capabilities
            .iter()
            .filter_map(|s| s.logical_view_read_authority(cancellation).ok())
            .collect::<Vec<_>>();
        module_relations::control::read(method, &readers, map)
            .map_err(|e| Box::new(view_error_result(Some(method.to_string()), e)))
    }
}

impl CanonicalV13ReadService {
    pub(super) fn control_document(
        &self,
        invocation: &ActorBoundExecution,
        cancellation: &CancellationToken,
        module: &QualifiedAddress,
        selected: Option<&str>,
        drafts: BTreeMap<String, module_relations::Draft<'_>>,
    ) -> Result<module_relations::control::Document, Box<DomainResult>> {
        let reject = || {
            Box::new(error_result(
                Some(module.to_string()),
                RefusalCode::InvalidState,
                "control inputs unavailable",
            ))
        };
        let map = invocation.relation_sources().ok_or_else(reject)?;
        let capabilities = invocation.read_sources().map_err(|_| reject())?;
        let readers = capabilities
            .iter()
            .filter_map(|s| s.logical_view_read_authority(cancellation).ok())
            .collect::<Vec<_>>();
        module_relations::control::document(module, selected, drafts, &readers, map)
            .map_err(|e| Box::new(view_error_result(Some(module.to_string()), e)))
    }
}
