use super::*;
use unica_source_contract::proposal::{ApplyPlanErrorKind, ApplyStagingErrorKind};

const REFERENCE_SEARCH_COMPLETED: &str = "Reference search completed";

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
    ) -> Result<Self, &'static str> {
        if arguments
            .keys()
            .any(|key| !matches!(key.as_str(), "at" | "corpus" | "cursor" | "limit"))
        {
            return Err("references accepts only at, corpus, cursor and limit");
        }
        let at = arguments
            .get("at")
            .and_then(Value::as_str)
            .and_then(|at| QualifiedAddress::parse(at).ok())
            .filter(|at| matches!(at.segments(), [owner] if owner.name().is_some()))
            .ok_or("references requires the qualified address of a top-level metadata object")?;
        let limit = match arguments.get("limit") {
            None => 20,
            Some(value) => bounded_usize(value)
                .filter(|limit| (1..=50).contains(limit))
                .ok_or("search limit must be an integer from 1 through 50")?,
        };
        let cursor = match arguments.get("cursor") {
            None => None,
            Some(Value::String(cursor)) => Some(cursor.as_str()),
            Some(_) => return Err("search cursor must be a string"),
        };
        Ok(Self { at, cursor, limit })
    }
}

fn reference_search_metadata<'a>(
    source_sets: impl Iterator<Item = &'a str>,
    selected: &str,
) -> Value {
    let mut omitted_source_sets = Vec::new();
    let mut unaddressable_omissions = false;
    let mut previous = None;
    let mut source_sets = source_sets.peekable();
    while let Some(name) = source_sets.next() {
        // The retained map is sorted. Duplicate names cannot identify a
        // particular set, even when one occurrence names the searched set.
        let unique = previous != Some(name) && source_sets.peek().copied() != Some(name);
        previous = Some(name);
        if !unique {
            unaddressable_omissions = true;
        } else if name != selected {
            if QualifiedAddress::parse(&format!("{name}:Configuration"))
                .is_ok_and(|address| address.source_set() == name)
            {
                omitted_source_sets.push(name);
            } else {
                unaddressable_omissions = true;
            }
        }
    }

    let (summary, coverage) = if omitted_source_sets.is_empty() && !unaddressable_omissions {
        (REFERENCE_SEARCH_COMPLETED, json!({"complete": true}))
    } else {
        let summary = if unaddressable_omissions {
            "Reference search completed with partial source coverage. Some omitted source sets cannot be named by a logical address"
        } else {
            "Reference search completed with partial source coverage"
        };
        (
            summary,
            json!({"complete": false, "omittedSourceSets": omitted_source_sets}),
        )
    };
    json!({"summary": summary, "sourceCoverage": coverage})
}

impl CanonicalV13ReadService {
    pub(super) fn execute_reference_search(
        &self,
        invocation: &ActorBoundExecution,
        cancellation: &CancellationToken,
    ) -> DomainResult {
        let question = match ReferenceQuestion::parse(invocation.arguments()) {
            Ok(question) => question,
            Err(message) => return error_result(None, RefusalCode::BadValue, message),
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
        let render = |items: Vec<Value>, cursor, metadata: &Value| {
            let mut result = DomainResult::success(
                metadata["summary"]
                    .as_str()
                    .unwrap_or(REFERENCE_SEARCH_COMPLETED),
            );
            result.at = Some(at.clone());
            result.data = Some(serde_json::json!({
                "mode": "references",
                "matches": items,
                "sourceCoverage": metadata["sourceCoverage"],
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
            return render(items, next, stored.snapshot.node());
        }
        let items = match invocation.search_object_references(&question.at, cancellation) {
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
        let metadata = reference_search_metadata(
            invocation.project_source_set_names(),
            question.at.source_set(),
        );
        let first = items.iter().take(question.limit).cloned().collect();
        let cursor = if items.len() > question.limit {
            binding.snapshot_id = uuid::Uuid::new_v4().to_string();
            match self
                .cursors
                .insert_snapshot(binding, metadata.clone(), items, question.limit)
            {
                Ok(cursor) => Some(cursor),
                Err(error) => return error.into_result(Some(at)),
            }
        } else {
            None
        };
        render(first, cursor, &metadata)
    }
}
