use super::form_appearance;
use crate::domain::node_view::{BranchRef, CollectionView, NodeView, NodeViewData};
use serde_json::{json, Map, Value};
use unica_address::address::{AddressSegment, NodeKind, QualifiedAddress};
use unica_execution_contract::view_error::ViewError;
use unica_refusal::RefusalCode;

const CONDITIONAL_APPEARANCE: &str = "ConditionalAppearance";
const COMMAND_OVERRIDE_PROPS: &[&str] = &[
    "command",
    "type",
    "index",
    "commandGroup",
    "attribute",
    "defaultVisible",
    "visible",
];

struct CommandSetting {
    name: &'static str,
    title: &'static str,
    payload_key: &'static str,
    entry_props: &'static [&'static str],
    has_panels: bool,
}

const COMMAND_SETTINGS: &[CommandSetting] = &[
    CommandSetting {
        name: "CommandInterface",
        title: "Командный интерфейс",
        payload_key: "commandInterface",
        entry_props: COMMAND_OVERRIDE_PROPS,
        has_panels: true,
    },
    CommandSetting {
        name: "CommandSet",
        title: "CommandSet",
        payload_key: "commandSet",
        entry_props: &["command"],
        has_panels: false,
    },
    CommandSetting {
        name: "MobileDeviceCommandBarContent",
        title: "MobileDeviceCommandBarContent",
        payload_key: "mobileDeviceCommandBarContent",
        entry_props: &["presentation", "checkState", "value"],
        has_panels: false,
    },
];

impl CommandSetting {
    fn content<'a>(&self, payload: &'a Value) -> Option<&'a Value> {
        payload
            .get("commandComposition")?
            .get(self.payload_key)
            .filter(|value| value.is_object())
    }
}

pub(super) fn setting_count(payload: &Value) -> usize {
    usize::from(appearance(payload).is_some())
        + COMMAND_SETTINGS
            .iter()
            .filter(|setting| setting.content(payload).is_some())
            .count()
}

pub(super) fn command_interface_branch(
    address: &QualifiedAddress,
    payload: &Value,
) -> Option<BranchRef> {
    let interface = payload
        .pointer("/commandComposition/commandInterface")?
        .as_object()?;
    let panels = interface.get("items")?.as_array()?;
    let at = format!("{address}.Setting.CommandInterface");
    Some(
        if interface
            .get("limits")
            .and_then(Value::as_array)
            .is_some_and(|limits| !limits.is_empty())
        {
            BranchRef::uncounted(at)
        } else {
            BranchRef::new(at, panels.len())
        },
    )
}

fn appearance(payload: &Value) -> Option<&Value> {
    payload
        .get("conditionalAppearance")
        .filter(|value| value.is_object())
}

fn missing() -> ViewError {
    ViewError::new(RefusalCode::NotFound, "explicit form setting was not found")
}

pub(super) fn read_limits(value: &Value) -> Vec<String> {
    value["limits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn container_node(
    address: &QualifiedAddress,
    kind: &str,
    title: &str,
    source_path: &str,
    content: &Value,
) -> NodeView {
    let count = content["items"].as_array().map_or(0, Vec::len);
    NodeView::new(
        address.to_string(),
        kind,
        title,
        Map::from_iter([("sourcePath".into(), json!(source_path))]),
    )
    .with_branches(vec![BranchRef::new(format!("{address}.Item"), count)])
    .with_limits(read_limits(content))
}

fn collection_node(address: &QualifiedAddress, name: &str, value: &Value) -> NodeView {
    NodeView::new(address.to_string(), "Item", name, Map::new()).with_limits(read_limits(value))
}

fn entry_row(value: &Value, keys: &[&str]) -> Value {
    let mut row: Map<String, Value> = keys
        .iter()
        .filter_map(|&key| {
            let fact = value["facts"].get(key).filter(|fact| !fact.is_null())?;
            Some((key.to_owned(), fact.clone()))
        })
        .collect();
    let limits = read_limits(value);
    if !limits.is_empty() {
        row.insert("limits".to_owned(), json!(limits));
    }
    Value::Object(row)
}

fn panel_node(
    address: &QualifiedAddress,
    setting: &CommandSetting,
    panel: &Value,
    name: &str,
) -> NodeView {
    container_node(
        address,
        "Item",
        name,
        &format!("{}/{name}", setting.name),
        panel,
    )
}

fn collection(node: NodeView, items: impl IntoIterator<Item = NodeView>) -> NodeViewData {
    NodeViewData::Collection(CollectionView::new(
        node,
        items
            .into_iter()
            .map(|item| serde_json::to_value(item).expect("node serializes"))
            .collect(),
    ))
}

fn project_entries(
    address: &QualifiedAddress,
    segment: &AddressSegment,
    content: &Value,
    title: &str,
    keys: &[&str],
) -> Result<NodeViewData, ViewError> {
    if segment.name().is_some() {
        return Err(missing());
    }
    let items = content["items"].as_array().ok_or_else(missing)?;
    Ok(NodeViewData::Collection(CollectionView::new(
        collection_node(address, title, content),
        items.iter().map(|value| entry_row(value, keys)).collect(),
    )))
}

fn project_panels(
    address: &QualifiedAddress,
    setting: &CommandSetting,
    content: &Value,
    suffix: &[AddressSegment],
) -> Result<NodeViewData, ViewError> {
    let panels = content["items"].as_array().ok_or_else(missing)?;
    let panels = panels
        .iter()
        .filter_map(|value| Some((value["name"].as_str()?, value)));
    match suffix {
        [panel] if panel.kind() == NodeKind::Item && panel.name().is_none() => Ok(collection(
            collection_node(address, setting.title, content),
            panels.map(|(name, panel)| {
                let child = address.member(name).expect("platform panel address");
                panel_node(&child, setting, panel, name)
            }),
        )),
        [panel, rest @ ..] if panel.kind() == NodeKind::Item => {
            let name = panel.name().ok_or_else(missing)?;
            let (_, value) = panels
                .into_iter()
                .find(|(candidate, _)| *candidate == name)
                .ok_or_else(missing)?;
            match rest {
                [] => Ok(NodeViewData::Node(panel_node(
                    address, setting, value, name,
                ))),
                [entry] if entry.kind() == NodeKind::Item => {
                    project_entries(address, entry, value, name, setting.entry_props)
                }
                _ => Err(missing()),
            }
        }
        _ => Err(missing()),
    }
}

pub(super) fn project(
    address: &QualifiedAddress,
    payload: &Value,
    suffix: &[AddressSegment],
) -> Result<NodeViewData, ViewError> {
    let Some(name) = suffix[0].name() else {
        if suffix.len() != 1 || setting_count(payload) == 0 {
            return Err(missing());
        }
        let appearance = appearance(payload).map(|value| {
            let child = address
                .member(CONDITIONAL_APPEARANCE)
                .expect("form setting address");
            form_appearance::owner(&child, value)
        });
        let settings = COMMAND_SETTINGS.iter().filter_map(|setting| {
            let value = setting.content(payload)?;
            let child = address.member(setting.name).expect("form setting address");
            Some(container_node(
                &child,
                "Setting",
                setting.title,
                setting.name,
                value,
            ))
        });
        return Ok(collection(
            NodeView::new(address.to_string(), "Setting", "Setting", Map::new())
                .with_limits(read_limits(&payload["commandComposition"])),
            appearance.into_iter().chain(settings),
        ));
    };
    if name == CONDITIONAL_APPEARANCE {
        return form_appearance::project(address, payload, suffix);
    }
    let setting = COMMAND_SETTINGS
        .iter()
        .find(|setting| setting.name == name)
        .ok_or_else(missing)?;
    let value = setting.content(payload).ok_or_else(missing)?;
    match &suffix[1..] {
        [] => Ok(NodeViewData::Node(container_node(
            address,
            "Setting",
            setting.title,
            name,
            value,
        ))),
        rest if setting.has_panels => project_panels(address, setting, value, rest),
        [entry] if entry.kind() == NodeKind::Item => {
            project_entries(address, entry, value, name, setting.entry_props)
        }
        _ => Err(missing()),
    }
}
