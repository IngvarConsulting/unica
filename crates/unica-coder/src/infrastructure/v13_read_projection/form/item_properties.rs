use super::{place_prop, Map, QualifiedAddress, Value};
use unica_forms::item_properties::{property, ItemPropertyValue};

pub(super) fn project(
    address: &QualifiedAddress,
    item: &Value,
    props: &mut Map<String, Value>,
    limits: &mut Vec<String>,
) {
    limits.extend(
        item["propertyLimits"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned),
    );
    let Some((kind, observed)) = item["observedKind"]
        .as_str()
        .zip(item["observedProperties"].as_object())
    else {
        return;
    };
    for (key, fact) in observed {
        let Some(spec) = property(kind, key) else {
            continue;
        };
        let Ok(value) = serde_json::from_value::<ItemPropertyValue>(fact.clone()) else {
            continue;
        };
        if spec.form.accepts(&value) {
            place_prop(props, limits, address, key, &fact["content"], false, key);
        }
    }
}
