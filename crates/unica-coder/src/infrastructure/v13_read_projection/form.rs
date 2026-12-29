use super::form_companions;
use super::{dropped_by_size, item_identity, place_prop, select_named, selected_scalar_props};
use crate::domain::node_view::{BranchRef, CollectionView, NodeView, NodeViewData};
use unica_bsl::projection::EventProjection;
use unica_execution_contract::view_error::ViewError;

use serde_json::{Map, Value};
use unica_address::address::{member_address, AddressSegment, NodeKind, QualifiedAddress};
use unica_refusal::RefusalCode;

mod data_properties;
mod flat_items;
mod item_properties;

/// Скаляры корня формы в его `props`.
const FORM_ROOT_SCALAR_KEYS: &[&str] = &[
    "objectContext",
    "isExtension",
    "baseFormVersion",
    "commandBarLocation",
];

pub(super) const PAYLOAD_KEYS: &[&str] = &[
    "name",
    "title",
    "objectContext",
    "isExtension",
    "baseFormVersion",
    "support",
    "supportDetails",
    "properties",
    "runtimeProperties",
    "events",
    "autoCommandBar",
    "commandBarLocation",
    "conditionalAppearance",
    "companions",
    "companionCommands",
    "commandComposition",
    "limits",
    "localizedProperties",
    "localizedLimits",
    "knownEmptyBranches",
    "elements",
    "attributes",
    "attributeLimits",
    "parameters",
    "commands",
];

pub(super) const BRANCH_KINDS: &[NodeKind] = &[
    NodeKind::Item,
    NodeKind::Attribute,
    NodeKind::Parameter,
    NodeKind::Command,
    NodeKind::Event,
];

/// Свойства корня формы под теми же именами и с теми же типами, что
/// принимает `props.set` на форме; публикуются прочитанные значения.
fn root_properties(payload: &Value) -> Option<Value> {
    use unica_forms::root_properties::{root_property, RootProperty, RootValue};
    let mut properties = payload["properties"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|property| {
            let name = property.get("name")?.as_str()?;
            let profile = root_property(name).map(|(_, property)| property);
            if profile.is_some_and(RootProperty::is_runtime_observed) {
                return None;
            }
            let text = property.get("value")?.as_str()?;
            let value = match profile.map(|property| property.value) {
                Some(RootValue::Size) => text
                    .parse::<u64>()
                    .map_or_else(|_| Value::String(text.to_string()), Value::from),
                _ => Value::String(text.to_string()),
            };
            Some((name.to_string(), value))
        })
        .collect::<Map<String, Value>>();
    if let Some(values) = payload["runtimeProperties"]["values"].as_object() {
        properties.extend(
            values
                .iter()
                .map(|(name, value)| (name.clone(), value.clone())),
        );
    }
    (!properties.is_empty()).then_some(Value::Object(properties))
}

fn columns_issue(owner: &Value) -> Option<unica_forms::FormColumnsIssue> {
    serde_json::from_value(owner.get("columnsIssue")?.clone()).ok()
}

fn missing_form_child(address: &QualifiedAddress, parent: &Value, message: String) -> ViewError {
    let mut error = ViewError::new(RefusalCode::NotFound, message);
    let Some((child, prefix)) = address.segments().split_last() else {
        return error;
    };
    if child.kind() == NodeKind::Column {
        if let Some(issue) = columns_issue(parent) {
            return ViewError::new(
                RefusalCode::InvalidSource,
                format!("{address}: {}", issue.reason()),
            );
        }
    }
    if child.kind() == NodeKind::Column
        && child.name().is_some()
        && unica_forms::applicability::is_form_attribute(prefix)
        && parent.get("type").and_then(Value::as_str) == Some("ValueTable")
    {
        let parent = QualifiedAddress {
            source_set: address.source_set().to_string(),
            segments: prefix.to_vec(),
            line_range: None,
        };
        error.set_next(serde_json::json!({
            "tool":"unica.view", "args":{"at":format!("{parent}.Can.column.add")},
            "reason":"отсутствующую колонку создаёт column.add на реквизите ValueTable",
        }));
    }
    error
}

pub(super) fn project_form(
    address: &QualifiedAddress,
    payload: &Value,
    suffix: &[AddressSegment],
    semantic_events: Option<&[EventProjection]>,
) -> Result<NodeViewData, ViewError> {
    let form = address.prefix(address.segments().len() - suffix.len());
    if let Some(setting) = suffix
        .first()
        .filter(|part| part.kind() == NodeKind::Setting)
    {
        if form_companions::is_route(setting) {
            return form_companions::project(address, &form, payload, payload, &suffix[1..]);
        }
        return super::form_settings::project(address, payload, suffix);
    }
    if suffix
        .first()
        .is_some_and(|part| part.kind() == NodeKind::Item)
    {
        return flat_items::project(address, payload, suffix, semantic_events);
    }
    if let Some(events) = semantic_events.filter(|_| {
        suffix
            .last()
            .is_some_and(|part| part.kind() == NodeKind::Event)
    }) {
        return project_semantic_form_event(address, suffix, events);
    }
    if suffix.is_empty() {
        let mut props = selected_scalar_props(payload, FORM_ROOT_SCALAR_KEYS);
        let mut limits = dropped_by_size(payload, &props, address, |probe| {
            selected_scalar_props(probe, FORM_ROOT_SCALAR_KEYS)
        });
        limits.extend(super::form_settings::read_limits(
            &payload["commandComposition"],
        ));
        limits.extend(super::form_settings::read_limits(payload));
        localized_properties(address, payload, &mut props, &mut limits);
        limits.extend(data_properties::collection_limits(
            NodeKind::Attribute,
            Some(payload),
        ));
        limits.extend(
            payload["runtimeProperties"]["limits"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
        if let Some(properties) = root_properties(payload) {
            props.insert("properties".to_string(), properties);
        }
        if let Some(support) = payload
            .get("support")
            .and_then(|support| support.get("state"))
        {
            props.insert("support".to_string(), support.clone());
        }
        if let Some(details) = payload.get("supportDetails") {
            props.extend(selected_scalar_props(
                details,
                &["supportRule", "supportRuleReason", "directEditSafe"],
            ));
        }
        let mut branches = BRANCH_KINDS
            .iter()
            .copied()
            .filter_map(|kind| {
                if kind == NodeKind::Event {
                    if let Some(events) = semantic_events {
                        let count = form_owner_events(&address.to_string(), events).count();
                        return (count > 0)
                            .then(|| BranchRef::new(format!("{address}.Event"), count));
                    }
                }
                if kind == NodeKind::Item {
                    let count = flat_items::count(payload, &mut limits)?;
                    return (count > 0 || known_empty(payload, kind))
                        .then(|| BranchRef::new(format!("{address}.Item"), count));
                }
                let values = form_child_values(payload, kind)?;
                observed_branch(address, payload, kind, values.as_array()?, &mut limits)
            })
            .collect::<Vec<_>>();
        let settings = super::form_settings::setting_count(payload);
        if settings > 0 {
            branches.push(BranchRef::new(format!("{address}.Setting"), settings));
        }
        branches.extend(form_companions::owner_branch(address, payload));
        branches.extend(super::form_settings::command_interface_branch(
            address, payload,
        ));
        return Ok(NodeViewData::Node(
            NodeView::new(
                address.to_string(),
                "Form",
                payload
                    .get("title")
                    .and_then(Value::as_str)
                    .or_else(|| payload.get("name").and_then(Value::as_str))
                    .unwrap_or("Form"),
                props,
            )
            .with_branches(branches)
            .with_additional_limits(limits),
        ));
    }
    let first = &suffix[0];
    let mut values = form_child_values(payload, first.kind()).ok_or_else(|| {
        ViewError::new(
            RefusalCode::NotFound,
            format!("form has no {} collection", first.kind().as_str()),
        )
    })?;
    if first.name().is_none() {
        if suffix.len() != 1 {
            return Err(ViewError::new(
                RefusalCode::NotFound,
                "form collection did not consume the complete suffix",
            ));
        }
        return form_collection(
            address,
            first.kind(),
            values,
            semantic_events,
            Some(payload),
        );
    }
    let mut kind = first.kind();
    let mut item = select_named(values, first.name().unwrap()).ok_or_else(|| {
        ViewError::new(
            RefusalCode::NotFound,
            format!(
                "form {} `{}` was not found",
                first.kind().as_str(),
                first.name().unwrap()
            ),
        )
    })?;
    for (index, segment) in suffix[1..].iter().enumerate() {
        kind = segment.kind();
        values = form_nested_values(item, kind).ok_or_else(|| {
            missing_form_child(
                address,
                item,
                format!("form node has no {} collection", kind.as_str()),
            )
        })?;
        let terminal = index + 2 == suffix.len();
        let Some(name) = segment.name() else {
            if !terminal {
                return Err(ViewError::new(
                    RefusalCode::NotFound,
                    "form collection did not consume the complete suffix",
                ));
            }
            return form_collection(address, kind, values, semantic_events, Some(item));
        };
        item = select_named(values, name).ok_or_else(|| {
            missing_form_child(
                address,
                item,
                format!("form {} `{name}` was not found", kind.as_str()),
            )
        })?;
    }
    Ok(NodeViewData::Node(form_node(
        address,
        kind,
        item,
        semantic_events,
    )))
}

fn project_semantic_form_event(
    address: &QualifiedAddress,
    suffix: &[AddressSegment],
    events: &[EventProjection],
) -> Result<NodeViewData, ViewError> {
    let event = suffix
        .last()
        .expect("the semantic event route has an Event suffix");
    if event.name().is_none() {
        let address_text = address.to_string();
        let owner_at = address_text.strip_suffix(".Event").ok_or_else(|| {
            ViewError::new(RefusalCode::NotFound, "event collection owner is invalid")
        })?;
        let items = form_owner_events(owner_at, events)
            .map(crate::infrastructure::v13_read::event_node_value)
            .collect::<Vec<_>>();
        if items.is_empty() {
            return Err(ViewError::new(
                RefusalCode::NotFound,
                "form owner has no applicable events",
            ));
        }
        return Ok(NodeViewData::Collection(CollectionView::new(
            NodeView::new(
                address.to_string(),
                NodeKind::Event.as_str(),
                "Event",
                Map::new(),
            ),
            items,
        )));
    }
    events
        .iter()
        .find(|candidate| candidate.at == address.to_string())
        .map(crate::infrastructure::v13_read::event_node)
        .map(NodeViewData::Node)
        .ok_or_else(|| {
            ViewError::new(
                RefusalCode::NotFound,
                format!(
                    "form Event `{}` was not found",
                    event.name().unwrap_or_default()
                ),
            )
        })
}

fn form_owner_events<'a>(
    owner_at: &'a str,
    events: &'a [EventProjection],
) -> impl Iterator<Item = &'a EventProjection> + 'a {
    events.iter().filter(move |event| {
        event
            .at
            .rsplit_once(".Event.")
            .is_some_and(|(candidate, _)| candidate == owner_at)
    })
}

fn observed_branch(
    address: &QualifiedAddress,
    owner: &Value,
    kind: NodeKind,
    values: &[Value],
    limits: &mut Vec<String>,
) -> Option<BranchRef> {
    let branch = format!("{address}.{}", kind.as_str());
    let count = form_members(&branch, values).count();
    limits.extend(unaddressable_limit(kind, values.len(), count));
    (count > 0 || (values.is_empty() && known_empty(owner, kind)))
        .then(|| BranchRef::new(branch, count))
}

fn known_empty(owner: &Value, kind: NodeKind) -> bool {
    owner["knownEmptyBranches"].as_array().is_some_and(|kinds| {
        kinds
            .iter()
            .any(|value| value.as_str() == Some(kind.as_str()))
    })
}

// Count and enumerate precisely the declarations reachable through this collection.
fn form_members<'a>(
    branch: &'a str,
    values: &'a [Value],
) -> impl Iterator<Item = (QualifiedAddress, &'a Value)> + 'a {
    values.iter().filter_map(move |item| {
        let at = member_address(&branch, item_identity(item)?);
        Some((QualifiedAddress::parse(&at).ok()?, item))
    })
}

fn unaddressable_limit(kind: NodeKind, total: usize, count: usize) -> Option<String> {
    (count < total).then(|| {
        format!(
            "{} declarations without a valid logical address: {}",
            kind.as_str(),
            total - count
        )
    })
}

fn form_child_values(payload: &Value, kind: NodeKind) -> Option<&Value> {
    match kind {
        NodeKind::Item => payload.get("elements"),
        NodeKind::Attribute => payload.get("attributes"),
        NodeKind::Parameter => payload.get("parameters"),
        NodeKind::Command => payload.get("commands"),
        NodeKind::Event => payload.get("events"),
        _ => None,
    }
}

fn form_nested_values(item: &Value, kind: NodeKind) -> Option<&Value> {
    match kind {
        NodeKind::Item => item.get("children"),
        NodeKind::Column => item.get("columns"),
        NodeKind::AdditionalColumns => item.get("additionalColumns"),
        NodeKind::Event => item.get("events").or_else(|| item.get("actions")),
        _ => None,
    }
}

fn form_collection(
    address: &QualifiedAddress,
    kind: NodeKind,
    values: &Value,
    semantic_events: Option<&[EventProjection]>,
    owner: Option<&Value>,
) -> Result<NodeViewData, ViewError> {
    let branch = address.to_string();
    let values = values.as_array().map(Vec::as_slice).unwrap_or_default();
    let items: Vec<_> = form_members(&branch, values)
        .map(|(child, item)| serde_json::json!(form_node(&child, kind, item, semantic_events)))
        .collect();
    let mut limits = data_properties::collection_limits(kind, owner);
    limits.extend(unaddressable_limit(kind, values.len(), items.len()));
    if kind == NodeKind::Column {
        if let Some(issue) = owner.and_then(columns_issue) {
            limits.push(issue.reason().to_owned());
        }
    }
    Ok(NodeViewData::Collection(CollectionView::new(
        NodeView::new(branch, kind.as_str(), kind.as_str(), Map::new())
            .with_additional_limits(limits),
        items,
    )))
}

fn form_node(
    address: &QualifiedAddress,
    kind: NodeKind,
    item: &Value,
    semantic_events: Option<&[EventProjection]>,
) -> NodeView {
    form_node_with_layout(address, kind, item, semantic_events, None)
}

fn form_node_with_layout(
    address: &QualifiedAddress,
    kind: NodeKind,
    item: &Value,
    semantic_events: Option<&[EventProjection]>,
    layout: Option<(&str, usize)>,
) -> NodeView {
    let mut props = node_props(kind, item);
    if let Some((parent_at, order)) = layout {
        props.insert("parentAt".to_owned(), Value::from(parent_at));
        props.insert("order".to_owned(), Value::from(order));
    }
    let mut limits = dropped_by_size(item, &props, address, |probe| node_props(kind, probe));
    if let Some(issue) = columns_issue(item) {
        limits.push(issue.reason().to_owned());
    }
    if kind == NodeKind::Attribute
        && item.get("type").and_then(Value::as_str) == Some("DynamicList")
    {
        if let Some(settings) = item.get("dynamicList").and_then(Value::as_object) {
            for (key, value) in settings {
                let typed = match key.as_str() {
                    "manualQuery" | "dynamicDataRead" | "keyFieldsApplicable" => {
                        value.is_null() || value.is_boolean()
                    }
                    "queryText" | "keyType" => value.is_null() || value.is_string(),
                    "keyFields" => {
                        value.is_null()
                            || value
                                .as_array()
                                .is_some_and(|fields| fields.iter().all(Value::is_string))
                    }
                    _ => false,
                };
                if typed {
                    place_prop(
                        &mut props,
                        &mut limits,
                        address,
                        key,
                        value,
                        false,
                        &format!("DynamicList {key}"),
                    );
                }
            }
            if let Some(issues) = settings.get("limits").and_then(Value::as_array) {
                limits.extend(issues.iter().filter_map(Value::as_str).map(str::to_string));
            }
        }
    }
    localized_properties(address, item, &mut props, &mut limits);
    data_properties::project(kind, address, item, &mut props, &mut limits);
    if kind == NodeKind::Item {
        item_properties::project(address, item, &mut props, &mut limits);
        for (source, property) in [("dataPath", "DataPath"), ("commandName", "CommandName")] {
            if let Some(value) = item.get(source).filter(|value| value.is_string()) {
                super::place_prop(
                    &mut props,
                    &mut limits,
                    address,
                    property,
                    value,
                    false,
                    property,
                );
            }
        }
        limits.extend(
            item.get("bindingLimits")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string),
        );
    }
    if kind == NodeKind::Command {
        if let Some(options) = item
            .get("functionalOptions")
            .filter(|value| value.is_array())
        {
            super::place_prop(
                &mut props,
                &mut limits,
                address,
                "functionalOptions",
                options,
                false,
                "functionalOptions",
            );
        }
        limits.extend(
            item.get("propertyLimits")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string),
        );
    }
    let mut node = NodeView::new(
        address.to_string(),
        kind.as_str(),
        item.get("title")
            .and_then(Value::as_str)
            .or_else(|| item_identity(item))
            .unwrap_or(kind.as_str()),
        props,
    );
    let branch_kinds: &[NodeKind] = match kind {
        NodeKind::Item if layout.is_some() => &[NodeKind::Event],
        NodeKind::Item => &[NodeKind::Item, NodeKind::Event],
        NodeKind::Attribute => &[NodeKind::Column, NodeKind::AdditionalColumns],
        NodeKind::AdditionalColumns => &[NodeKind::Column],
        NodeKind::Command => &[NodeKind::Event],
        _ => &[],
    };
    node = node.with_branches(
        branch_kinds
            .iter()
            .filter_map(|child_kind| {
                if *child_kind == NodeKind::Event {
                    if let Some(events) = semantic_events {
                        let count = form_owner_events(&address.to_string(), events).count();
                        return (count > 0)
                            .then(|| BranchRef::new(format!("{address}.Event"), count));
                    }
                }
                let values = form_nested_values(item, *child_kind)?;
                observed_branch(address, item, *child_kind, values.as_array()?, &mut limits)
            })
            .collect(),
    );
    if kind == NodeKind::Item {
        if let Some(branch) = form_companions::owner_branch(address, item) {
            node = node.with_branch(branch);
        }
    }
    node.with_additional_limits(limits)
}

pub(super) fn branch_fields(kind: NodeKind) -> &'static [&'static str] {
    match kind {
        NodeKind::Item => &["elements", "children"],
        NodeKind::Attribute => &["attributes"],
        NodeKind::Parameter => &["parameters"],
        NodeKind::Command => &["commands"],
        NodeKind::Event => &["events", "actions"],
        _ => super::branch_field_names(kind),
    }
}

fn localized_properties(
    address: &QualifiedAddress,
    value: &Value,
    props: &mut Map<String, Value>,
    limits: &mut Vec<String>,
) {
    if let Some(values) = value["localizedProperties"].as_object() {
        for (name, value) in values {
            place_prop(props, limits, address, name, value, true, name);
        }
    }
    limits.extend(
        value["localizedLimits"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned),
    );
}

pub(super) fn node_props(kind: NodeKind, value: &Value) -> Map<String, Value> {
    let keys: &[&str] = match kind {
        NodeKind::Item => &["tag", "visible", "enabled", "readOnly", "verticalStretch"],
        NodeKind::Event => &["handler", "callType"],
        NodeKind::Attribute => &["type", "isMain", "mainTable", "columnsIssue"],
        NodeKind::Column => &["type", "parentType"],
        NodeKind::Parameter => &["type", "isKey"],
        NodeKind::Command => &[
            "shortcut",
            "picture",
            "representation",
            "currentRowUse",
            "modifiesSavedData",
            "associatedTableElementId",
            "pictureLoadTransparent",
        ],
        _ => &[],
    };
    selected_scalar_props(value, keys)
}

#[cfg(test)]
mod column_creation_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn missing_column_offers_creation_only_on_a_known_valuetable_parent() {
        let at = QualifiedAddress::parse("main:Catalog.Items.Form.Main.Attribute.Rows.Column.New")
            .unwrap();
        for columns in [Some(json!([])), None] {
            let mut attribute = json!({"name":"Rows","type":"ValueTable"});
            if let Some(columns) = columns {
                attribute["columns"] = columns;
            }
            let payload = json!({"attributes":[attribute]});
            let error = project_form(&at, &payload, &at.segments()[2..], None).unwrap_err();
            assert_eq!(error.code(), RefusalCode::NotFound);
            assert_eq!(
                error.next()[0]["args"]["at"],
                "main:Catalog.Items.Form.Main.Attribute.Rows.Can.column.add"
            );
        }
        for payload in [
            json!({"attributes":[]}),
            json!({"attributes":[{"name":"Rows","type":"ValueTree","columns":[]}]}),
            json!({"attributes":[{"name":"Rows","type":"String"}]}),
        ] {
            let error = project_form(&at, &payload, &at.segments()[2..], None).unwrap_err();
            assert_eq!(error.code(), RefusalCode::NotFound);
            assert!(error.next().is_empty());
        }
    }
}
