use super::{place_prop, Map, NodeKind, QualifiedAddress, Value};

fn property_limits(item: &Value) -> impl Iterator<Item = &str> {
    item.get("propertyLimits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

pub(super) fn project(
    kind: NodeKind,
    address: &QualifiedAddress,
    item: &Value,
    props: &mut Map<String, Value>,
    limits: &mut Vec<String>,
) {
    if !matches!(
        kind,
        NodeKind::Attribute | NodeKind::Column | NodeKind::AdditionalColumns
    ) {
        return;
    }
    limits.extend(property_limits(item).map(str::to_owned));
    let mut publish = |key, value| place_prop(props, limits, address, key, value, false, key);
    if matches!(kind, NodeKind::Column | NodeKind::AdditionalColumns) {
        if let Some(table) = item.get("table").filter(|value| value.is_string()) {
            publish("table", table);
        }
    }
    if matches!(kind, NodeKind::Attribute | NodeKind::Column) {
        if let Some(value) = item
            .get("fillCheck")
            .filter(|value| value.as_str() == Some("ShowError"))
        {
            publish("fillCheck", value);
        }
        if let Some(value) = item
            .get("functionalOptions")
            .filter(|value| string_list(value))
        {
            publish("functionalOptions", value);
        }
    }
    if kind == NodeKind::Attribute {
        if let Some(value) = item.get("savedData").filter(|value| value.is_boolean()) {
            publish("savedData", value);
        }
        for key in ["useAlways", "save"] {
            if let Some(value) = item.get(key).filter(|value| string_list(value)) {
                publish(key, value);
            }
        }
        if item.get("type").and_then(Value::as_str) == Some("ValueList") {
            if let Some(value) = item
                .get("valueList")
                .and_then(|settings| settings.get("valueType"))
                .filter(|value| value.is_null() || value.is_string())
            {
                publish("valueType", value);
            }
        }
    }
}

fn string_list(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(Value::is_string))
}

pub(super) fn collection_limits(kind: NodeKind, owner: Option<&Value>) -> Vec<String> {
    if kind == NodeKind::Attribute {
        return owner
            .and_then(|value| value.get("attributeLimits"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
    }
    owner
        .into_iter()
        .flat_map(property_limits)
        .filter(|limit| match kind {
            NodeKind::AdditionalColumns => {
                limit.starts_with("AdditionalColumns ") || limit.starts_with("Columns ")
            }
            NodeKind::Column => limit.starts_with("Column "),
            _ => false,
        })
        .map(str::to_owned)
        .collect()
}
