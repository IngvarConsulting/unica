use super::*;
use unica_source_contract::proposal::{ApplyPlanErrorKind, ApplyStagingErrorKind};

pub(in crate::infrastructure::daemon) fn is_reference_search(
    arguments: &Map<String, Value>,
) -> bool {
    arguments.get("corpus").and_then(Value::as_str) == Some("references")
}

pub(in crate::infrastructure::daemon) struct ReferenceQuestion<'a> {
    at: QualifiedAddress,
    cursor: Option<&'a str>,
    limit: usize,
}

impl<'a> ReferenceQuestion<'a> {
    pub(in crate::infrastructure::daemon) fn parse(
        arguments: &'a Map<String, Value>,
    ) -> Result<Self, DomainResult> {
        let bad = |message| error_result(None, RefusalCode::BadValue, message);
        if arguments
            .keys()
            .any(|key| !matches!(key.as_str(), "at" | "corpus" | "cursor" | "limit"))
        {
            return Err(bad("references accepts only at, corpus, cursor and limit"));
        }
        let at = arguments
            .get("at")
            .and_then(Value::as_str)
            .and_then(|at| QualifiedAddress::parse(at).ok())
            .filter(|at| matches!(at.segments(), [owner] if owner.name().is_some()))
            .ok_or_else(|| {
                bad("references requires the qualified address of a top-level metadata object")
            })?;
        let limit = match arguments.get("limit") {
            None => 20,
            Some(value) => bounded_usize(value)
                .filter(|limit| (1..=50).contains(limit))
                .ok_or_else(|| bad("search limit must be an integer from 1 through 50"))?,
        };
        let cursor = match arguments.get("cursor") {
            None => None,
            Some(Value::String(cursor)) => Some(cursor.as_str()),
            Some(_) => return Err(bad("search cursor must be a string")),
        };
        Ok(Self { at, cursor, limit })
    }
}

impl CanonicalV13ReadService {
    pub(super) fn execute_reference_search(
        &self,
        invocation: &ActorBoundExecution,
        cancellation: &CancellationToken,
    ) -> DomainResult {
        let question = match ReferenceQuestion::parse(invocation.arguments()) {
            Ok(question) => question,
            Err(result) => return result,
        };
        let at = question.at.to_string();
        let mut binding = ViewCursorBinding {
            canonical_at: at.clone(),
            projection: "search.references".into(),
            source_set_identity: format!(
                "{}:{}",
                invocation.workspace_identity_hash().as_str(),
                question.at.source_set()
            ),
            snapshot_id: String::new(),
            page_limit: question.limit,
        };
        let render = |items: Vec<Value>, cursor| {
            let mut result = DomainResult::success("Reference search completed");
            result.at = Some(at.clone());
            result.data = Some(serde_json::json!({
                "mode": "references",
                "matches": items,
                "sourceCoverage": {"complete": true},
            }));
            result.cursor = cursor;
            result
        };
        if let Some(cursor) = question.cursor {
            let stored = match self.cursors.read(cursor, &binding.question()) {
                Ok(stored) => stored,
                Err(error) => return error.into_result(Some(at)),
            };
            let items = match stored.snapshot.read_items(stored.offset, question.limit) {
                Ok(items) => items,
                Err(error) => return error.into_result(Some(at)),
            };
            let next_offset = stored.offset + items.len();
            let next = if next_offset < stored.snapshot.len() {
                match self.cursors.insert_next(&stored, next_offset, cursor) {
                    Ok(next) => Some(next),
                    Err(error) => return error.into_result(Some(at)),
                }
            } else {
                None
            };
            return render(items, next);
        }
        let sources = match invocation.read_sources() {
            Ok(sources) => sources,
            Err(message) => {
                return error_result_detailed(Some(at), RefusalDetail::BackendBroken, message);
            }
        };
        let Some(source) = sources
            .iter()
            .find(|source| source.source_set_name() == question.at.source_set())
        else {
            return error_result(
                Some(at),
                RefusalCode::NotFound,
                "reference source set was not admitted",
            );
        };
        let items = match source.search_object_references(&question.at, cancellation) {
            Ok(items) => items,
            Err(error) => {
                let code = match error.kind() {
                    ApplyPlanErrorKind::BadValue => RefusalCode::BadValue,
                    ApplyPlanErrorKind::NotFound => RefusalCode::NotFound,
                    ApplyPlanErrorKind::Staging(ApplyStagingErrorKind::Cancelled) => {
                        RefusalCode::Cancelled
                    }
                    ApplyPlanErrorKind::Staging(ApplyStagingErrorKind::Deadline) => {
                        RefusalCode::DeadlineExceeded
                    }
                    ApplyPlanErrorKind::ProviderUnavailable => {
                        return error_result_detailed(
                            Some(at),
                            RefusalDetail::SourceUnreadable,
                            error.to_string(),
                        )
                    }
                    _ => RefusalCode::InvalidState,
                };
                return error_result(Some(at), code, error.to_string());
            }
        };
        if cancellation.is_cancelled() {
            return error_result(
                Some(at),
                RefusalCode::Cancelled,
                "reference search cancelled",
            );
        }
        let first = items.iter().take(question.limit).cloned().collect();
        let cursor = if items.len() > question.limit {
            binding.snapshot_id = uuid::Uuid::new_v4().to_string();
            match self
                .cursors
                .insert_snapshot(binding, Value::Null, items, question.limit)
            {
                Ok(cursor) => Some(cursor),
                Err(error) => return error.into_result(Some(at)),
            }
        } else {
            None
        };
        render(first, cursor)
    }
}
