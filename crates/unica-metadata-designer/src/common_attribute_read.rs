//! Наблюдение свойств и состава общего реквизита.

use crate::info_projection::{
    direct_meta_info_property, direct_text_content, meta_info_property_value_is_valid,
};
use roxmltree::{Document, Node};
use serde_json::{json, Value};
use unica_metadata::identifier::is_1c_identifier;
use unica_metadata::{MetaInfoPropertyValueKind, MetaObservedPropertyValue};

const MD: &str = "http://v8.1c.ru/8.3/MDClasses";
const XR: &str = "http://v8.1c.ru/8.3/xcf/readable";
const USE_MODES: &[&str] = &["Use", "DontUse"];
const SEPARATION_MODES: &[&str] = &["Separate", "DontUse"];
const SEPARATION_REFERENCES: &[(&str, &str, &str)] = &[
    (
        "DataSeparationValue",
        "dataSeparationValue",
        "SessionParameter",
    ),
    ("DataSeparationUse", "dataSeparationUse", "SessionParameter"),
    ("ConditionalSeparation", "conditionalSeparation", "Constant"),
];
// Every Relation page repeats its owner's findings. Keep a sample small
// enough to leave room for the rows, even when every XML item is damaged.
const MAX_CONTENT_FINDINGS: usize = 64;

#[derive(Clone, Copy)]
enum ValueKind {
    Enumeration(&'static [&'static str]),
    Boolean,
}

const PROFILE: &[(&str, ValueKind)] = &[
    (
        "Indexing",
        ValueKind::Enumeration(&["DontIndex", "Index", "IndexWithAdditionalOrder"]),
    ),
    (
        "FullTextSearch",
        ValueKind::Enumeration(&["Use", "DontUse"]),
    ),
    ("DataHistory", ValueKind::Enumeration(&["Use", "DontUse"])),
    ("FillFromFillingValue", ValueKind::Boolean),
    (
        "FillChecking",
        ValueKind::Enumeration(&["DontCheck", "ShowError"]),
    ),
    (
        "QuickChoice",
        ValueKind::Enumeration(&["Auto", "Use", "DontUse"]),
    ),
    (
        "CreateOnInput",
        ValueKind::Enumeration(&["Auto", "Use", "DontUse"]),
    ),
    (
        "ChoiceHistoryOnInput",
        ValueKind::Enumeration(&["Auto", "DontUse"]),
    ),
    ("AutoUse", ValueKind::Enumeration(USE_MODES)),
    ("DataSeparation", ValueKind::Enumeration(SEPARATION_MODES)),
    (
        "SeparatedDataUse",
        ValueKind::Enumeration(&["Independently", "IndependentlyAndSimultaneously"]),
    ),
    ("UsersSeparation", ValueKind::Enumeration(SEPARATION_MODES)),
    (
        "AuthenticationSeparation",
        ValueKind::Enumeration(SEPARATION_MODES),
    ),
    (
        "ConfigurationExtensionsSeparation",
        ValueKind::Enumeration(SEPARATION_MODES),
    ),
];

fn observe(
    properties: Node<'_, '_>,
    name: &str,
    kind: ValueKind,
) -> Result<Option<MetaObservedPropertyValue>, String> {
    let Some(node) = direct_meta_info_property(properties, "CommonAttribute", name)
        .map_err(|error| error.message)?
    else {
        return Ok(None);
    };
    let shape = match kind {
        ValueKind::Enumeration(_) => MetaInfoPropertyValueKind::String,
        ValueKind::Boolean => MetaInfoPropertyValueKind::Boolean,
    };
    let value = direct_text_content(node);
    if !meta_info_property_value_is_valid(node, shape)
        || matches!(kind, ValueKind::Enumeration(values) if !values.contains(&value.as_str()))
    {
        return Err(format!("CommonAttribute contains a malformed {name}"));
    }
    Ok(Some(match kind {
        ValueKind::Enumeration(_) => MetaObservedPropertyValue::Text { value },
        ValueKind::Boolean => MetaObservedPropertyValue::Boolean {
            value: value == "true",
        },
    }))
}

fn is_root_reference(value: &str, expected_kind: Option<&str>) -> bool {
    let Some((kind, name)) = value.split_once('.') else {
        return false;
    };
    expected_kind.is_none_or(|expected| expected == kind)
        && unica_address::kinds::METADATA_LAYOUT_TAGS.contains(&kind)
        && is_1c_identifier(name)
}

fn is_leaf(node: Node<'_, '_>) -> bool {
    node.attributes().len() == 0 && !node.children().any(|child| child.is_element())
}

fn read_separation_reference(
    properties: Node<'_, '_>,
    name: &str,
    kind: &str,
) -> Result<Option<String>, ()> {
    let node = direct_meta_info_property(properties, "CommonAttribute", name).map_err(|_| ())?;
    let Some(node) = node else {
        return Ok(None);
    };
    let value = direct_text_content(node);
    if !is_leaf(node) || (!value.is_empty() && !is_root_reference(&value, Some(kind))) {
        return Err(());
    }
    Ok(Some(value))
}

fn read_separation_references(
    properties: Node<'_, '_>,
    payload: &mut Value,
    observed: &mut Vec<Value>,
    unreadable: &mut Vec<Value>,
) {
    for &(name, relation, kind) in SEPARATION_REFERENCES {
        let value = match read_separation_reference(properties, name, kind) {
            Ok(None) => Value::Null,
            Ok(Some(value)) if value.is_empty() => json!([]),
            Ok(Some(value)) => {
                observed.push(json!({
                    "key": name,
                    "value": MetaObservedPropertyValue::Text { value: value.clone() },
                }));
                json!([{"value": value}])
            }
            Err(()) => {
                unreadable.push(json!({
                    "field": format!("relations.{relation}"),
                    "message": format!("invalid CommonAttribute {name} reference"),
                }));
                Value::Null
            }
        };
        payload["relations"][relation] = value;
    }
}

fn item_leaf(item: Node<'_, '_>, name: &str) -> Result<Option<String>, ()> {
    let mut fields = item.children().filter(|child| child.has_tag_name(name));
    let Some(field) = fields.next() else {
        return Ok(None);
    };
    if fields.next().is_some() || !field.has_tag_name((XR, name)) || !is_leaf(field) {
        return Err(());
    }
    Ok(Some(direct_text_content(field)))
}

fn is_collection_node(node: Node<'_, '_>) -> bool {
    node.attributes().len() == 0 && direct_text_content(node).trim().is_empty()
}

fn read_content(properties: Node<'_, '_>, unreadable: &mut Vec<Value>) -> Value {
    let container = match direct_meta_info_property(properties, "CommonAttribute", "Content") {
        Ok(None) => return Value::Null,
        Ok(Some(node)) if is_collection_node(node) => node,
        _ => {
            unreadable.push(json!({
                "field": "relations.content", "message": "invalid CommonAttribute Content container",
            }));
            return Value::Null;
        }
    };
    let mut rows = Vec::new();
    let mut findings = 0;
    for (index, item) in container.children().filter(Node::is_element).enumerate() {
        let mut damaged = |field: &str, message: &str| {
            findings += 1;
            if findings > MAX_CONTENT_FINDINGS {
                return;
            }
            unreadable.push(json!({
                "field": format!("relations.content[{}]{field}", index + 1), "message": message,
            }));
        };
        if !item.has_tag_name((XR, "Item")) || !is_collection_node(item) {
            damaged("", "invalid CommonAttribute Content/Item");
            continue;
        }
        let target = item_leaf(item, "Metadata")
            .ok()
            .flatten()
            .filter(|target| is_root_reference(target, None));
        let Some(target) = target else {
            damaged(
                ".metadata",
                "invalid CommonAttribute Content/Metadata reference",
            );
            continue;
        };
        let mut row = json!({"target": target});
        match item_leaf(item, "Use") {
            Ok(Some(value)) if USE_MODES.contains(&value.as_str()) => row["use"] = json!(value),
            _ => damaged(".use", "invalid CommonAttribute Content/Use value"),
        }
        match item_leaf(item, "ConditionalSeparation") {
            Ok(None) => {}
            Ok(Some(value)) if value.is_empty() || is_root_reference(&value, Some("Constant")) => {
                row["conditionalSeparation"] = json!(value);
            }
            _ => damaged(
                ".conditionalSeparation",
                "invalid CommonAttribute Content/ConditionalSeparation reference",
            ),
        }
        rows.push(row);
    }
    if findings > MAX_CONTENT_FINDINGS {
        unreadable.push(json!({
            "field": "relations.content",
            "message": format!("{} additional CommonAttribute Content findings omitted", findings - MAX_CONTENT_FINDINGS),
        }));
    }
    json!(rows)
}

/// Добавляет только наблюдаемые свойства; порча одного поля не скрывает остальные.
pub fn enrich_common_attribute(bytes: &[u8], payload: &mut Value) -> Result<(), String> {
    let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    let document =
        Document::parse(text.trim_start_matches('\u{feff}')).map_err(|error| error.to_string())?;
    let root = document.root_element();
    if !root.has_tag_name((MD, "MetaDataObject")) {
        return Err("CommonAttribute descriptor has the wrong root".into());
    }
    let owners = root.children().filter(Node::is_element).collect::<Vec<_>>();
    let [owner] = owners.as_slice() else {
        return Err("CommonAttribute descriptor must contain one owner".into());
    };
    if !owner.has_tag_name((MD, "CommonAttribute")) {
        return Err("CommonAttribute owner is absent".into());
    }
    let containers = owner
        .children()
        .filter(|node| node.is_element() && node.tag_name().name() == "Properties")
        .collect::<Vec<_>>();
    let properties = match containers.as_slice() {
        [node] if node.tag_name().namespace() == Some(MD) => *node,
        _ => return Err("CommonAttribute must contain one direct Properties container in the metadata namespace".into()),
    };
    let mut observed = Vec::new();
    let mut unreadable = Vec::new();
    for &(name, kind) in PROFILE {
        match observe(properties, name, kind) {
            Ok(Some(value)) => observed.push(json!({"key": name, "value": value})),
            Ok(None) => {}
            Err(message) => unreadable.push(json!({
                "field": format!("properties.{name}"), "message": message,
            })),
        }
    }
    read_separation_references(properties, payload, &mut observed, &mut unreadable);
    payload["relations"]["content"] = read_content(properties, &mut unreadable);
    for (key, values) in [("properties", observed), ("unreadable", unreadable)] {
        if values.is_empty() {
            continue;
        }
        if let Some(existing) = payload[key].as_array_mut() {
            existing.extend(values);
        } else {
            payload[key] = json!(values);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(properties: &str) -> String {
        format!("<MetaDataObject xmlns=\"{MD}\"><CommonAttribute><Properties><Name>Probe</Name>{properties}</Properties></CommonAttribute></MetaDataObject>")
    }

    #[test]
    fn common_attribute_profile_validates_each_property_without_hiding_independent_facts() {
        for &(name, kind) in PROFILE {
            let valid = match kind {
                ValueKind::Enumeration(values) => values[0],
                ValueKind::Boolean => "false",
            };
            for raw in [
                format!("<{name}/>"),
                format!("<{name}>Unknown</{name}>"),
                format!("<{name}><Nested>{valid}</Nested></{name}>"),
                format!("<{name} extra=\"bad\">{valid}</{name}>"),
                format!("<{name} xmlns=\"urn:foreign\">{valid}</{name}>"),
                format!("<{name}>{valid}</{name}><{name}>{valid}</{name}>"),
                format!("<{name}> {valid} </{name}>"),
            ] {
                let mut payload = json!({"properties":[{"key":"Comment", "value":"kept"}]});
                enrich_common_attribute(descriptor(&raw).as_bytes(), &mut payload).unwrap();
                assert_eq!(payload["properties"].as_array().unwrap().len(), 1, "{raw}");
                assert_eq!(payload["properties"][0]["value"], "kept");
                assert_eq!(payload["unreadable"].as_array().unwrap().len(), 1, "{raw}");
                assert_eq!(
                    payload["unreadable"][0]["field"],
                    format!("properties.{name}")
                );
            }
            let values = match kind {
                ValueKind::Enumeration(values) => values,
                ValueKind::Boolean => &["false", "true"],
            };
            for value in values {
                let mut payload = json!({});
                enrich_common_attribute(
                    descriptor(&format!("<{name}>{value}</{name}>")).as_bytes(),
                    &mut payload,
                )
                .unwrap();
                let expected = match kind {
                    ValueKind::Enumeration(_) => json!({"kind":"text", "value": value}),
                    ValueKind::Boolean => json!({"kind":"boolean", "value": *value == "true"}),
                };
                assert_eq!(payload["properties"][0]["value"], expected);
                assert!(payload.get("unreadable").is_none());
            }
        }
        let mut payload = json!({});
        enrich_common_attribute(
            descriptor("<FutureProperty>ignored</FutureProperty>").as_bytes(),
            &mut payload,
        )
        .unwrap();
        assert_eq!(
            payload,
            json!({"relations": {
                "content": null,
                "dataSeparationValue": null,
                "dataSeparationUse": null,
                "conditionalSeparation": null,
            }})
        );
    }

    #[test]
    fn common_attribute_profile_rejects_ambiguous_properties_containers() {
        for extra in ["<Properties/>", "<Properties xmlns=\"urn:foreign\"/>"] {
            let source =
                descriptor("").replace("</CommonAttribute>", &format!("{extra}</CommonAttribute>"));
            assert!(enrich_common_attribute(source.as_bytes(), &mut json!({})).is_err());
        }
    }
}
