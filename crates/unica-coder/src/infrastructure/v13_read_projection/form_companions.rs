use super::place_prop;
use crate::domain::node_view::{BranchRef, CollectionView, NodeView, NodeViewData};
use serde_json::{json, Map, Value};
use unica_address::address::{AddressSegment, NodeKind, QualifiedAddress};
use unica_execution_contract::view_error::ViewError;
use unica_refusal::RefusalCode;

const COMPANIONS: &str = "Companions";
const PROPERTIES: &[&str] = &[
    "Type",
    "CommandName",
    "EnableContentChange",
    "title",
    "tooltip",
    "AdditionSource",
    "HorizontalLocation",
];

pub(in crate::infrastructure) fn is_route(segment: &AddressSegment) -> bool {
    segment.kind() == NodeKind::Setting && segment.name() == Some(COMPANIONS)
}

pub(super) fn owner_branch(owner: &QualifiedAddress, item: &Value) -> Option<BranchRef> {
    let companions = item.get("companions")?;
    Some(BranchRef::new(
        format!("{owner}.Setting.{COMPANIONS}.Item"),
        count(companions),
    ))
}

fn missing() -> ViewError {
    ViewError::new(
        RefusalCode::NotFound,
        "explicit form companion was not found",
    )
}

fn count(children: &Value) -> usize {
    children["items"].as_array().map_or(0, Vec::len)
}

fn limits(data: &Value) -> Vec<String> {
    data["limits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

fn command_at(
    form: &QualifiedAddress,
    commands: &Value,
    raw: &Value,
    issues: &mut Vec<String>,
) -> Option<QualifiedAddress> {
    let name = raw
        .as_str()?
        .trim_matches([' ', '\t', '\r', '\n'])
        .strip_prefix("Form.Command.")?;
    match commands.get(name.to_lowercase())? {
        Value::Null => {
            issues.push(format!("commandAt omitted: ambiguous form command {name}"));
            return None;
        }
        Value::String(exact) if exact == name => {}
        _ => return None,
    }
    QualifiedAddress::parse(&format!("{form}.Command"))
        .ok()?
        .member(name)
        .ok()
}

fn entry(
    address: &QualifiedAddress,
    value: &Value,
    form: &QualifiedAddress,
    commands: &Value,
) -> NodeView {
    let children = &value["children"];
    let properties = &value["props"];
    let child_limits = limits(children);
    let count = count(children);
    let branches = if count > 0 || !child_limits.is_empty() {
        vec![BranchRef::new(format!("{address}.Item"), count)]
    } else {
        Vec::new()
    };
    let mut issues = limits(properties);
    issues.extend(child_limits);
    let mut props = Map::new();
    if let Some(tag) = value.get("tag") {
        place_prop(&mut props, &mut issues, address, "tag", tag, false, "tag");
    }
    for &key in PROPERTIES {
        if let Some(value) = properties.get(key) {
            place_prop(&mut props, &mut issues, address, key, value, false, key);
        }
    }
    if let Some(at) = command_at(form, commands, &properties["CommandName"], &mut issues) {
        place_prop(
            &mut props,
            &mut issues,
            address,
            "commandAt",
            &json!(at.to_string()),
            false,
            "commandAt",
        );
    }
    NodeView::new(
        address.to_string(),
        "Item",
        value["name"].as_str().unwrap_or("Item"),
        props,
    )
    .with_limits(issues)
    .with_branches(branches)
}

pub(super) fn project(
    address: &QualifiedAddress,
    form: &QualifiedAddress,
    payload: &Value,
    owner: &Value,
    path: &[AddressSegment],
) -> Result<NodeViewData, ViewError> {
    let mut container = owner.get("companions").ok_or_else(missing)?;
    if path.is_empty() {
        return Ok(NodeViewData::Node(
            NodeView::new(address.to_string(), "Setting", COMPANIONS, Map::new())
                .with_limits(limits(container))
                .with_branches(vec![BranchRef::new(
                    format!("{address}.Item"),
                    count(container),
                )]),
        ));
    }
    let commands = &payload["companionCommands"];
    for (index, part) in path.iter().enumerate() {
        if part.kind() != NodeKind::Item {
            return Err(missing());
        }
        let items = container["items"].as_array().ok_or_else(missing)?;
        let last = index + 1 == path.len();
        let Some(name) = part.name() else {
            if !last {
                return Err(missing());
            }
            let rows = items
                .iter()
                .filter_map(|item| {
                    let child = address.member(item["name"].as_str()?).ok()?;
                    serde_json::to_value(entry(&child, item, form, commands)).ok()
                })
                .collect();
            return Ok(NodeViewData::Collection(CollectionView::new(
                NodeView::new(address.to_string(), "Item", "Item", Map::new())
                    .with_limits(limits(container)),
                rows,
            )));
        };
        let item = items
            .iter()
            .find(|item| item["name"] == name)
            .ok_or_else(missing)?;
        if last {
            return Ok(NodeViewData::Node(entry(address, item, form, commands)));
        }
        let children = &item["children"];
        if count(children) == 0 && limits(children).is_empty() {
            return Err(missing());
        }
        container = children;
    }
    Err(missing())
}
