use serde_json::{json, Value};
use unica_execution_contract::invocation::DomainResult;
use unica_execution_contract::result_size::MAX_CANONICAL_RESULT_BYTES;
use unica_navigation::result_store::{ViewCursorBinding, ViewCursorStore};
use unica_refusal::RefusalCode;

use super::PREFERRED_PAGE_BYTES;

/// An undeclared directory has no logical address. Bind its pages to the path
/// question, workspace and limit and retain the same classified inventory.
pub fn page_source_directory(
    store: &ViewCursorStore,
    workspace: &str,
    path: &str,
    limit: usize,
    cursor: Option<&str>,
    fresh: Option<(&str, Vec<Value>)>,
) -> DomainResult {
    let binding = ViewCursorBinding {
        canonical_at: path.to_owned(),
        projection: "view.sourceDirectory".into(),
        source_set_identity: workspace.to_owned(),
        snapshot_id: String::new(),
        page_limit: limit,
    };
    let render = |metadata: &Value, objects: &[Value], cursor: Option<String>, stopped_by| {
        let mut result = DomainResult::success("source directory inspected");
        let mut data = metadata.clone();
        data["objects"] = Value::Array(objects.to_vec());
        result.data = Some(data);
        result.page = Some(json!({"stoppedBy":stopped_by}));
        if let Some(cursor) = &cursor {
            result.next.push(json!({
                "tool":"unica.view","args":{"path":path,"limit":limit,"cursor":cursor},
                "reason":"read the next objects from this directory inspection"
            }));
        }
        result.cursor = cursor;
        result
    };
    let probe = ViewCursorStore::token_probe();
    let size = |result: &DomainResult| {
        serde_json::to_vec(result)
            .expect("JSON result serializes")
            .len()
    };
    let page = |metadata: &Value, window: &[Value]| {
        let mut count = 0;
        while count < window.len().min(limit) {
            let continued = count + 1 < window.len();
            let bytes = size(&render(
                metadata,
                &window[..=count],
                continued.then(|| probe.clone()),
                "complete",
            ));
            if count > 0 && bytes > PREFERRED_PAGE_BYTES {
                return (count, "bytes");
            }
            count += 1;
        }
        (
            count,
            if count < window.len() {
                "limit"
            } else {
                "complete"
            },
        )
    };
    if let Some(cursor) = cursor {
        let stored = match store.read(cursor, &binding.question()) {
            Ok(stored) => stored,
            Err(error) => return error.into_result(None),
        };
        let window = match stored.snapshot.read_items(stored.offset, limit + 1) {
            Ok(items) => items,
            Err(error) => return error.into_result(None),
        };
        let metadata = stored.snapshot.node();
        let (count, stopped_by) = page(metadata, &window);
        let next = if count < window.len() {
            match store.insert_next(&stored, stored.offset + count, cursor) {
                Ok(cursor) => Some(cursor),
                Err(error) => return error.into_result(None),
            }
        } else {
            None
        };
        return render(metadata, &window[..count], next, stopped_by);
    }
    let Some((kind, objects)) = fresh else {
        return DomainResult::canonical_rejection(
            None,
            RefusalCode::InvalidState,
            "directory inspection is missing",
        );
    };
    let metadata = json!({"kind":kind,"total":objects.len()});
    // Prove that every indivisible object can be delivered before publishing
    // a cursor to the remainder.
    let last_bytes = size(&render(&metadata, &[], None, "complete"));
    let continued_bytes = size(&render(
        &metadata,
        &[],
        Some(probe.clone()),
        if limit == 1 { "limit" } else { "bytes" },
    ));
    for (index, item) in objects.iter().enumerate() {
        let envelope = if index + 1 < objects.len() {
            continued_bytes
        } else {
            last_bytes
        };
        let result_bytes = envelope
            + serde_json::to_vec(item)
                .expect("JSON object serializes")
                .len();
        if result_bytes > MAX_CANONICAL_RESULT_BYTES {
            let mut refusal = DomainResult::canonical_rejection(
                None, RefusalCode::ResultTooLarge,
                format!("one source object requires a result of {result_bytes} bytes, exceeding the {MAX_CANONICAL_RESULT_BYTES}-byte limit"),
            );
            refusal.data = Some(
                json!({"resultBytes": result_bytes, "limitBytes": MAX_CANONICAL_RESULT_BYTES}),
            );
            return refusal;
        }
    }
    let (count, stopped_by) = page(&metadata, &objects);
    let first = objects[..count].to_vec();
    let next = if count < objects.len() {
        match store.insert_snapshot(binding, metadata.clone(), objects, count) {
            Ok(cursor) => Some(cursor),
            Err(error) => return error.into_result(None),
        }
    } else {
        None
    };
    render(&metadata, &first, next, stopped_by)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rule: INV.APP.DAEMON-RESULT-SIZE
    #[test]
    fn oversized_object_reports_the_encoded_page_size_before_saving_a_cursor() {
        let store = ViewCursorStore::default();
        let object = json!({"kind":"ExternalReport","name":"x".repeat(MAX_CANONICAL_RESULT_BYTES)});
        let result = page_source_directory(
            &store,
            "workspace",
            "sources",
            20,
            None,
            Some(("external_report", vec![object.clone()])),
        );
        assert!(!result.ok);
        assert!(result.cursor.is_none());
        let mut complete = DomainResult::success("source directory inspected");
        complete.data = Some(json!({"kind":"external_report","total":1,"objects":[object]}));
        complete.page = Some(json!({"stoppedBy":"complete"}));
        assert_eq!(
            result.data.unwrap(),
            json!({
                "resultBytes": serde_json::to_vec(&complete).unwrap().len(),
                "limitBytes": MAX_CANONICAL_RESULT_BYTES
            })
        );
    }
}
