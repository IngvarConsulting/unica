//! Closed, namespace-aware subset of declarations exposed by the schema reader.
use super::{
    dcs_info_nstr, DCS_COMMON_NS, DCS_CORE_NS, DCS_SCHEMA_NS, V8_DATA_NS, XML_SCHEMA_INSTANCE_NS,
};
use crate::xml::{is_valid_xs_decimal, xsi_type_matches};
use roxmltree::Node;
use serde_json::{Map, Value};
use unica_dcs::facts::{DcsAvailableValue, DcsChoiceParameter, DcsChoiceValue, DcsInputParameter};
use unica_xml_format::read::direct_text;

type Record = Map<String, Value>;

fn elements<'a, 'input>(node: Node<'a, 'input>) -> impl Iterator<Item = Node<'a, 'input>> {
    node.children().filter(Node::is_element)
}

fn nil(node: Node<'_, '_>) -> Option<bool> {
    match node.attribute((XML_SCHEMA_INSTANCE_NS, "nil")) {
        None | Some("false" | "0") => Some(false),
        Some("true" | "1") => Some(true),
        _ => None,
    }
}

fn container(node: Node<'_, '_>) -> bool {
    nil(node) == Some(false) && direct_text(node).trim().is_empty()
}

fn scalar(node: Node<'_, '_>) -> Option<String> {
    let text = direct_text(node);
    (elements(node).next().is_none() && !text.trim().is_empty() && !nil(node)?).then_some(text)
}

fn boolean(value: &str) -> Option<Value> {
    match value {
        "true" | "1" => Some(Value::Bool(true)),
        "false" | "0" => Some(Value::Bool(false)),
        _ => None,
    }
}

/// A missing declaration is normal. Mark only the affected public property
/// when a declaration exists but is ambiguous, unsupported or malformed.
#[derive(Default)]
pub(super) struct Declarations {
    pub(super) incomplete: Vec<&'static str>,
}

impl Declarations {
    fn mark(&mut self, key: &'static str) {
        if !self.incomplete.contains(&key) {
            self.incomplete.push(key);
        }
    }

    fn single<'a, 'input>(
        &mut self,
        node: Node<'a, 'input>,
        tag: &str,
        key: &'static str,
    ) -> Option<Node<'a, 'input>> {
        let mut matches = elements(node).filter(|child| child.tag_name().name() == tag);
        let first = matches.next()?;
        if !first.has_tag_name((DCS_SCHEMA_NS, tag)) || matches.next().is_some() {
            self.mark(key);
            return None;
        }
        Some(first)
    }

    fn record(
        &mut self,
        node: Node<'_, '_>,
        key: &'static str,
        ns: &str,
        decode: fn(&str, &str) -> Option<Value>,
    ) -> Option<Record> {
        let mut result = Record::new();
        let mut seen = std::collections::HashSet::new();
        if !container(node) {
            self.mark(key);
            return None;
        }
        for child in elements(node) {
            let name = child.tag_name().name();
            if child.tag_name().namespace() != Some(ns) {
                self.mark(key);
            } else if !seen.insert(name) {
                result.remove(name);
                self.mark(key);
            } else if let Some(value) = scalar(child)
                .and_then(|v| decode(name, if name == "expression" { &v } else { v.trim() }))
            {
                result.insert(name.to_owned(), value);
            } else {
                self.mark(key);
            }
        }
        if result.is_empty() {
            self.mark(key);
            return None;
        }
        Some(result)
    }

    pub(super) fn role(&mut self, field: Node<'_, '_>) -> Option<Record> {
        let node = self.single(field, "role", "role")?;
        self.record(node, "role", DCS_COMMON_NS, |name, text| match name {
            "periodNumber" => text.parse::<i64>().ok().map(Value::from),
            "periodType" if matches!(text, "Main" | "Additional" | "Specify") => {
                Some(Value::from(text))
            }
            "dimension" | "ignoreNullValues" => boolean(text),
            _ => None,
        })
    }

    pub(super) fn restriction(&mut self, field: Node<'_, '_>, key: &'static str) -> Option<Record> {
        let node = self.single(field, key, key)?;
        self.record(node, key, DCS_SCHEMA_NS, |name, text| match name {
            "field" | "condition" | "group" | "order" => boolean(text),
            _ => None,
        })
    }

    fn list<T>(
        &mut self,
        node: Node<'_, '_>,
        tag: &str,
        key: &'static str,
        parse: fn(&mut Self, Node<'_, '_>) -> Option<T>,
    ) -> Option<Vec<T>> {
        let mut items = Vec::new();
        for child in elements(node).filter(|child| child.tag_name().name() == tag) {
            if let Some(item) = child
                .has_tag_name((DCS_SCHEMA_NS, tag))
                .then(|| parse(self, child))
                .flatten()
            {
                items.push(item);
            } else {
                self.mark(key);
            }
        }
        (!items.is_empty()).then_some(items)
    }

    pub(super) fn order(&mut self, field: Node<'_, '_>) -> Option<Vec<Record>> {
        self.list(
            field,
            "orderExpression",
            "orderExpression",
            |reader, node| {
                let order = reader.record(
                    node,
                    "orderExpression",
                    DCS_COMMON_NS,
                    |name, text| match name {
                        "expression" => Some(Value::from(text)),
                        "orderType" if matches!(text, "Asc" | "Desc") => Some(Value::from(text)),
                        "autoOrder" => boolean(text),
                        _ => None,
                    },
                )?;
                order.contains_key("expression").then_some(order)
            },
        )
    }

    pub(super) fn field_type(&mut self, field: Node<'_, '_>) -> Option<String> {
        let node = self.single(field, "valueType", "type")?;
        let result = catalog_type(node);
        if result.is_none() {
            self.mark("type");
        }
        result
    }

    pub(super) fn inputs(&mut self, field: Node<'_, '_>) -> Option<Vec<DcsInputParameter>> {
        let node = self.single(field, "inputParameters", "inputParameters")?;
        let result = core_items(node, input_parameter);
        if result.is_none() {
            self.mark("inputParameters");
        }
        result
    }

    pub(super) fn usage(&mut self, param: Node<'_, '_>) -> Option<String> {
        let node = self.single(param, "use", "use")?;
        let result = scalar(node)
            .map(|s| s.trim().to_owned())
            .filter(|s| matches!(s.as_str(), "Auto" | "Always"));
        if result.is_none() {
            self.mark("use");
        }
        result
    }

    pub(super) fn available_values(
        &mut self,
        param: Node<'_, '_>,
    ) -> Option<Vec<DcsAvailableValue>> {
        self.list(param, "availableValue", "availableValues", available_value)
    }

    fn presentation(&mut self, node: Node<'_, '_>) -> Option<String> {
        let label = self.single(node, "presentation", "availableValues")?;
        if label.attribute((XML_SCHEMA_INSTANCE_NS, "type")).is_some()
            && !crate::primitives::has_value_type(label, "v8:LocalStringType")
        {
            self.mark("availableValues");
            return None;
        }
        // A label without translations contributes no property. An unreadable
        // label limits this list but does not invalidate its typed value.
        if elements(label).next().is_none()
            && direct_text(label).trim().is_empty()
            && nil(label).is_some()
        {
            return None;
        }
        let text = nil(label)
            .filter(|nil| !nil)
            .and_then(|_| dcs_info_nstr(label));
        if text.is_none() {
            self.mark("availableValues");
        }
        text
    }
}

fn catalog_type(node: Node<'_, '_>) -> Option<String> {
    let mut children = elements(node);
    let ty = children.next()?;
    if children.next().is_some() || !ty.has_tag_name((V8_DATA_NS, "Type")) || !container(node) {
        return None;
    }
    let text = scalar(ty)?;
    let qname = text.trim();
    let (prefix, name) = qname
        .split_once(':')
        .map_or((None, qname), |(prefix, name)| (Some(prefix), name));
    if ty.lookup_namespace_uri(prefix) != Some("http://v8.1c.ru/8.1/data/enterprise/current-config")
        || !name.starts_with("CatalogRef.")
        || !unica_xml_format::names::xml_ncname_is_valid(name)
    {
        return None;
    }
    crate::xml::parse_value_type(name).ok()?;
    Some(name.to_owned())
}

fn core_items<T>(node: Node<'_, '_>, read: fn(Node<'_, '_>) -> Option<T>) -> Option<Vec<T>> {
    if !container(node) {
        return None;
    }
    let mut items = Vec::new();
    for child in elements(node) {
        if !child.has_tag_name((DCS_CORE_NS, "item")) {
            return None;
        }
        items.push(read(child)?);
    }
    (!items.is_empty()).then_some(items)
}

fn input_parameter(node: Node<'_, '_>) -> Option<DcsInputParameter> {
    let mut children = elements(node);
    let key = children.next()?;
    let value = children.next()?;
    if !key.has_tag_name((DCS_CORE_NS, "parameter"))
        || !value.has_tag_name((DCS_CORE_NS, "value"))
        || !xsi_type_matches(value, DCS_CORE_NS, "ChoiceParameters")
        || children.next().is_some()
        || !container(node)
    {
        return None;
    }
    Some(DcsInputParameter {
        parameter: scalar(key)?,
        choice_parameters: core_items(value, choice_parameter)?,
    })
}

fn choice_parameter(node: Node<'_, '_>) -> Option<DcsChoiceParameter> {
    let mut children = elements(node);
    let key = children.next()?;
    if !key.has_tag_name((DCS_CORE_NS, "choiceParameter")) || !container(node) {
        return None;
    }
    let mut values = Vec::new();
    for value in children {
        if !value.has_tag_name((DCS_CORE_NS, "value"))
            || !xsi_type_matches(value, DCS_CORE_NS, "DesignTimeValue")
        {
            return None;
        }
        values.push(DcsChoiceValue {
            value_type: "DesignTimeValue",
            value: scalar(value)?,
        });
    }
    let choice_parameter = scalar(key)?;
    (!values.is_empty()).then_some(DcsChoiceParameter {
        choice_parameter,
        values,
    })
}

fn available_value(reader: &mut Declarations, node: Node<'_, '_>) -> Option<DcsAvailableValue> {
    if !container(node) {
        return None;
    }
    let mut item = DcsAvailableValue {
        value: None,
        value_type: None,
        presentation: reader.presentation(node),
    };
    for child in elements(node) {
        if child.tag_name().name() == "presentation" {
            continue;
        }
        if child.has_tag_name((DCS_SCHEMA_NS, "value")) && item.value.is_none() {
            item.value_type = if child.attribute((XML_SCHEMA_INSTANCE_NS, "type")).is_some() {
                Some(
                    ["xs:decimal", "xs:boolean"]
                        .into_iter()
                        .find(|ty| crate::primitives::has_value_type(child, ty))?,
                )
            } else {
                None
            };
            item.value = Some(if nil(child)? {
                if elements(child).next().is_some() || !direct_text(child).trim().is_empty() {
                    return None;
                }
                Value::Null
            } else {
                let text = scalar(child)?;
                match item.value_type? {
                    "xs:decimal" => decimal(text.trim())?,
                    "xs:boolean" => boolean(text.trim())?,
                    _ => return None,
                }
            });
        } else {
            return None;
        }
    }
    (item.value.is_some() || item.presentation.is_some()).then_some(item)
}

/// Reject a decimal when serializing it as a JSON number would round it.
fn decimal(text: &str) -> Option<Value> {
    if !is_valid_xs_decimal(text) {
        return None;
    }
    let digits = text.trim_start_matches(['+', '-']);
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let whole = whole.trim_start_matches('0');
    let fraction = fraction.trim_end_matches('0');
    let mut normalized = String::new();
    if text.starts_with('-') && !(whole.is_empty() && fraction.is_empty()) {
        normalized.push('-');
    }
    normalized.push_str(if whole.is_empty() { "0" } else { whole });
    if !fraction.is_empty() {
        normalized.push('.');
        normalized.push_str(fraction);
    }
    let number = normalized.parse::<serde_json::Number>().ok()?;
    (number.to_string() == normalized).then_some(Value::Number(number))
}
