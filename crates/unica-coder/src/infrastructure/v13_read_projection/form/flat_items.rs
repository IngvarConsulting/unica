use super::form_companions;
use super::{form_node_with_layout, project_semantic_form_event};
use crate::domain::node_view::{CollectionView, NodeView, NodeViewData};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use unica_address::address::{AddressSegment, NodeKind, QualifiedAddress};
use unica_bsl::projection::EventProjection;
use unica_execution_contract::view_error::ViewError;
use unica_refusal::RefusalCode;

struct Item<'a> {
    value: &'a Value,
    at: QualifiedAddress,
    parent_at: String,
    order: usize,
}

pub(super) fn count(payload: &Value, limits: &mut Vec<String>) -> Option<usize> {
    let mut names = HashMap::new();
    let mut pending = children(payload, "elements").rev().collect::<Vec<_>>();
    let mut unique = true;
    while let Some(item) = pending.pop() {
        let name = item["name"].as_str()?;
        let occurrences = names.entry(name.to_lowercase()).or_insert(0);
        *occurrences += 1;
        if *occurrences == 2 {
            unique = false;
            limits.push(format!(
                "Item collection omitted: ambiguous form element name {name}. Its Setting.Companions cannot be addressed"
            ));
        }
        pending.extend(children(item, "children").rev());
    }
    unique.then_some(names.len())
}

fn children<'a>(owner: &'a Value, key: &str) -> impl DoubleEndedIterator<Item = &'a Value> {
    owner
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn walk<'a>(
    nodes: impl Iterator<Item = &'a Value>,
    branch: &QualifiedAddress,
    parent_at: &str,
    result: &mut Vec<Item<'a>>,
) -> Result<(), ViewError> {
    for (order, value) in nodes.enumerate() {
        let name = value.get("name").and_then(Value::as_str).ok_or_else(|| {
            ViewError::new(RefusalCode::InvalidSource, "form element has no name")
        })?;
        let at = branch
            .member(name)
            .map_err(|error| ViewError::new(RefusalCode::InvalidSource, error.to_string()))?;
        let direct_parent = at.to_string();
        result.push(Item {
            value,
            at,
            parent_at: parent_at.to_owned(),
            order,
        });
        walk(children(value, "children"), branch, &direct_parent, result)?;
    }
    Ok(())
}

impl Item<'_> {
    fn name(&self) -> &str {
        self.value["name"]
            .as_str()
            .expect("walk checks the element name")
    }

    fn node(&self, events: Option<&[EventProjection]>) -> NodeView {
        form_node_with_layout(
            &self.at,
            NodeKind::Item,
            self.value,
            events,
            Some((&self.parent_at, self.order)),
        )
    }
}

fn ambiguous(name: &str) -> ViewError {
    ViewError::new(
        RefusalCode::Conflict,
        format!("form element name {name:?} is ambiguous"),
    )
}

pub(super) fn project(
    address: &QualifiedAddress,
    payload: &Value,
    suffix: &[AddressSegment],
    events: Option<&[EventProjection]>,
) -> Result<NodeViewData, ViewError> {
    let [item, tail @ ..] = suffix else {
        unreachable!("the route starts with Item")
    };
    let companions = tail.first().is_some_and(form_companions::is_route);
    if !companions
        && !tail.is_empty()
        && !matches!(tail, [event] if event.kind() == NodeKind::Event)
    {
        return Err(ViewError::new(
            RefusalCode::NotFound,
            "read the form element directly under Form.Item by name",
        ));
    }
    let form = QualifiedAddress {
        source_set: address.source_set().to_owned(),
        segments: address.segments()[..address.segments().len() - suffix.len()].to_vec(),
        line_range: None,
    };
    let branch = QualifiedAddress::parse(&format!("{form}.Item"))
        .map_err(|error| ViewError::new(RefusalCode::InvalidSource, error.to_string()))?;
    let mut items = Vec::new();
    let form_at = form.to_string();
    walk(children(payload, "elements"), &branch, &form_at, &mut items)?;

    if let Some(name) = item.name() {
        let key = name.to_lowercase();
        let mut candidates = items
            .iter()
            .filter(|item| item.name().to_lowercase() == key);
        let selected = candidates.next().ok_or_else(|| {
            ViewError::new(
                RefusalCode::NotFound,
                format!("form Item `{name}` was not found"),
            )
        })?;
        if candidates.next().is_some() {
            return Err(ambiguous(name));
        }
        if companions {
            return form_companions::project(address, &form, payload, selected.value, &tail[1..]);
        }
        if let [event] = tail {
            let at = QualifiedAddress::parse(&match event.name() {
                Some(name) => format!("{}.Event.{name}", selected.at),
                None => format!("{}.Event", selected.at),
            })
            .map_err(|error| ViewError::new(RefusalCode::NotFound, error.to_string()))?;
            return project_semantic_form_event(&at, suffix, events.unwrap_or_default());
        }
        return Ok(NodeViewData::Node(selected.node(events)));
    }

    if !tail.is_empty() {
        return Err(ViewError::new(
            RefusalCode::NotFound,
            "an event requires a named element",
        ));
    }
    let mut seen = HashSet::new();
    for item in &items {
        if !seen.insert(item.name().to_lowercase()) {
            return Err(ambiguous(item.name()));
        }
    }
    let rows = items
        .iter()
        .map(|item| {
            serde_json::to_value(item.node(events))
                .map_err(|error| ViewError::new(RefusalCode::InvalidSource, error.to_string()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(NodeViewData::Collection(CollectionView::new(
        NodeView::new(branch.to_string(), "Item", "Item", Map::new()),
        rows,
    )))
}
