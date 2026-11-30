//! Observed properties of form items, scoped by the actual XML element kind.
use super::{form_localized_value, FORM_LOGFORM_NS as FORM, FORM_V8_NS as CORE};
use roxmltree::Node;
use std::collections::BTreeMap;
use unica_forms::item_properties::{property, ItemPropertyValue, PropertyForm};
use unica_xml_format::{names::xml_ncname_is_valid, read::direct_text};

mod structured;

const XR: &str = "http://v8.1c.ru/8.3/xcf/readable";
const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";
const XS: &str = "http://www.w3.org/2001/XMLSchema";
const APP: &str = "http://v8.1c.ru/8.2/managed-application/core";
const STYLE: &str = "http://v8.1c.ru/8.1/data/ui/style";
const SYSTEM_FONT: &str = "http://v8.1c.ru/8.1/data/ui/fonts/system";
const WEB_COLOR: &str = "http://v8.1c.ru/8.1/data/ui/colors/web";
const WINDOWS_COLOR: &str = "http://v8.1c.ru/8.1/data/ui/colors/windows";

type Read<T> = Result<T, &'static str>;

pub(super) type OwnerContext = Result<(), &'static str>;

pub(super) fn owner_context(owner: Node<'_, '_>) -> OwnerContext {
    if owner.tag_name().namespace() != Some(FORM) {
        return Err("foreign owner namespace");
    }
    if owner
        .attribute((XSI, "nil"))
        .is_some_and(|value| flag(value) != Ok(false))
    {
        return Err("nil or malformed owner");
    }
    if owner.has_tag_name((FORM, "ChildItems")) {
        if !xml_trim(&direct_text(owner)).is_empty() {
            return Err("mixed text in ChildItems");
        }
        if owner.parent_element().is_some_and(|parent| {
            parent
                .children()
                .filter(|child| child.has_tag_name("ChildItems"))
                .take(2)
                .count()
                > 1
        }) {
            return Err("duplicate ChildItems");
        }
    }
    Ok(())
}

pub(super) fn read(
    item: Node<'_, '_>,
) -> (
    Option<String>,
    BTreeMap<String, ItemPropertyValue>,
    Vec<String>,
) {
    let kind = item.tag_name().name();
    let mut observed = BTreeMap::new();
    let mut limits = Vec::new();
    let mut declarations = BTreeMap::new();
    for node in item.children().filter(Node::is_element) {
        let name = node.tag_name().name();
        if property(kind, name).is_some() {
            declarations.entry(name).or_insert_with(Vec::new).push(node);
        }
    }

    for (name, nodes) in declarations {
        let spec = property(kind, name).expect("registered property");
        let result = match nodes.as_slice() {
            [node] if node.has_tag_name((FORM, name)) => decode(*node, spec.form, &mut limits),
            _ => Err("expected a unique direct declaration in the form namespace"),
        };
        match result {
            Ok(Some(value)) if spec.form.accepts(&value) => {
                observed.insert(name.to_owned(), value);
            }
            Ok(Some(_)) => limits.push(format!("{name} is unreadable: unsupported value")),
            Ok(None) => {}
            Err(reason) => limits.push(format!("{name} is unreadable: {reason}")),
        }
    }
    let observed_kind = (!observed.is_empty()).then(|| kind.to_owned());
    (observed_kind, observed, limits)
}

fn decode(
    node: Node<'_, '_>,
    shape: PropertyForm,
    limits: &mut Vec<String>,
) -> Read<Option<ItemPropertyValue>> {
    use ItemPropertyValue as V;
    use PropertyForm::*;
    if is_nil(node) {
        return if matches!(shape, NilOnly) {
            Ok(None)
        } else {
            Err("unexpected nil declaration")
        };
    }
    let value = match shape {
        Flag => V::Flag(flag(&leaf(node, &[])?)?),
        Integer => V::Integer(
            xml_trim(&leaf(node, &[])?)
                .parse()
                .map_err(|_| "expected a nonnegative integer")?,
        ),
        Text | Enum(_) | ContractEnum(_, _) => {
            let text = leaf(node, &[])?;
            let text = xml_trim(&text);
            if text.is_empty() {
                return Ok(None);
            }
            V::Text(text.to_owned())
        }
        Color => {
            let text = leaf(node, &[])?;
            let text = xml_trim(&text);
            if text.is_empty() {
                return Ok(None);
            }
            V::Text(color(node, text)?)
        }
        Localized => return Ok(localized(node)?.map(V::Text)),
        NilOnly => return Err("only an empty nil declaration is supported"),
        TypeDescription => {
            attributes(node, &[])?;
            return crate::column_type::read_type_description(node)
                .map(|value| value.map(V::Text))
                .map_err(|_| "invalid or unsupported type description");
        }
        Bound => V::Bound(structured::bound(node)?),
        ChoiceList => {
            return structured::choice_list(node, limits).map(|value| value.map(V::ChoiceList))
        }
        ChoiceLinks => {
            return structured::choice_links(node, limits).map(|value| value.map(V::ChoiceLinks))
        }
        ChoiceParameters => {
            return structured::choice_parameters(node, limits)
                .map(|value| value.map(V::ChoiceParameters))
        }
        Picture => return Ok(structured::picture(node)?.map(V::Picture)),
        Font => return Ok(structured::font(node)?.map(V::Font)),
        Period => V::Period(structured::period(node)?),
        RoleFlag => V::RoleFlag(structured::role_flag(node)?),
    };
    Ok(Some(value))
}

fn xml_trim(value: &str) -> &str {
    value.trim_matches([' ', '\t', '\r', '\n'])
}

fn attributes(node: Node<'_, '_>, allowed: &[(Option<&str>, &str)]) -> Read<()> {
    node.attributes()
        .all(|attr| allowed.contains(&(attr.namespace(), attr.name())))
        .then_some(())
        .ok_or("unsupported attribute")
}

fn leaf(node: Node<'_, '_>, allowed: &[(Option<&str>, &str)]) -> Read<String> {
    attributes(node, allowed)?;
    if node.children().any(|child| child.is_element()) {
        return Err("expected a text value");
    }
    Ok(direct_text(node))
}

fn token(node: Node<'_, '_>, allowed: &[(Option<&str>, &str)]) -> Read<String> {
    let value = leaf(node, allowed)?;
    nonempty(&value)
}

fn nonempty(value: &str) -> Read<String> {
    let value = xml_trim(value);
    (!value.is_empty())
        .then(|| value.to_owned())
        .ok_or("expected a nonempty value")
}

fn children<'a, 'i>(
    node: Node<'a, 'i>,
    allowed: &[(Option<&str>, &str)],
) -> Read<impl Iterator<Item = Node<'a, 'i>>> {
    attributes(node, allowed)?;
    if !xml_trim(&direct_text(node)).is_empty() {
        return Err("unexpected direct text");
    }
    Ok(node.children().filter(Node::is_element))
}

fn record<'a, 'i>(
    nodes: impl Iterator<Item = Node<'a, 'i>>,
    namespace: &str,
    names: &[&str],
) -> Read<BTreeMap<&'i str, Node<'a, 'i>>> {
    let mut fields = BTreeMap::new();
    for node in nodes {
        let name = node.tag_name().name();
        if node.tag_name().namespace() != Some(namespace)
            || !names.contains(&name)
            || fields.insert(name, node).is_some()
        {
            return Err("unexpected or duplicate structure member");
        }
    }
    Ok(fields)
}

fn flag(value: &str) -> Read<bool> {
    match xml_trim(value) {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err("invalid XML boolean"),
    }
}

fn is_nil(node: Node<'_, '_>) -> bool {
    node.attribute((XSI, "nil"))
        .is_some_and(|value| flag(value) == Ok(true))
        && leaf(node, &[(Some(XSI), "nil")]).is_ok_and(|text| xml_trim(&text).is_empty())
}

fn composite_id(value: &str) -> bool {
    let (id, uuid) = value
        .split_once(':')
        .map_or((value, None), |(id, uuid)| (id, Some(uuid)));
    let digits = id.strip_prefix('-').unwrap_or(id);
    !digits.is_empty()
        && digits.bytes().all(|byte| byte.is_ascii_digit())
        && uuid.is_none_or(unica_xml_format::names::is_valid_uuid)
}

fn color(node: Node<'_, '_>, value: &str) -> Read<String> {
    use unica_metadata::style_color::{ColorPalette, PaletteColor, StyleItemColor};
    if value == "auto" || composite_id(value) || StyleItemColor::parse_rgb(value).is_some() {
        return Ok(value.to_owned());
    }
    let (namespace, name) = resolve_qname(node, value)?;
    let prefix = match namespace {
        STYLE => "style",
        WINDOWS_COLOR => "win",
        WEB_COLOR if PaletteColor::new(ColorPalette::Web, name).is_some() => "web",
        _ => return Err("unsupported color"),
    };
    Ok(format!("{prefix}:{name}"))
}

fn resolve_qname<'a, 'value>(
    node: Node<'a, '_>,
    value: &'value str,
) -> Read<(&'a str, &'value str)> {
    let (prefix, local) = value
        .split_once(':')
        .map_or((None, value), |(prefix, local)| (Some(prefix), local));
    if !xml_ncname_is_valid(local) || prefix.is_some_and(|prefix| !xml_ncname_is_valid(prefix)) {
        return Err("invalid qualified name");
    }
    let namespace = node
        .lookup_namespace_uri(prefix)
        .ok_or("unbound qualified name")?;
    Ok((namespace, local))
}

fn typed_as<'a>(node: Node<'a, '_>) -> Read<(&'a str, &'a str)> {
    let value = node.attribute((XSI, "type")).ok_or("missing xsi:type")?;
    resolve_qname(node, xml_trim(value))
}

fn localized(node: Node<'_, '_>) -> Read<Option<String>> {
    form_localized_value(node).map_err(|_| "malformed multilingual value")
}
