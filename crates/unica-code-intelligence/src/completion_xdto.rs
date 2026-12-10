use super::*;
use unica_bsl_parser::{CallArgument, ExpressionFact, ExpressionValue};

/// Expanded name of a type in an XDTO schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XdtoTypeKey {
    pub namespace: String,
    pub local: String,
}

/// A schema field and the expanded type name of its value, when declared.
#[derive(Debug)]
pub struct XdtoProperty {
    pub name: String,
    pub type_key: Option<XdtoTypeKey>,
}

/// The fields of a registered XDTO object type.
#[derive(Debug)]
pub struct XdtoType {
    pub key: XdtoTypeKey,
    pub properties: Vec<XdtoProperty>,
}

/// Resolve a runtime type name or a BSLDoc address.
#[derive(Clone, Copy, Debug)]
pub enum XdtoTypeLookup<'a> {
    Expanded(&'a XdtoTypeKey),
    Package { package: &'a str, local: &'a str },
}

pub(super) fn documented_type(name: &str) -> Option<XdtoTypeLookup<'_>> {
    let mut parts = name.split('.');
    let (kind, package, segment, local) =
        (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || package.is_empty() || local.is_empty() {
        return None;
    }
    (kind.eq_ignore_ascii_case("XDTOPackage") && segment.eq_ignore_ascii_case("Type"))
        .then_some(XdtoTypeLookup::Package { package, local })
}

fn factory_method(
    parsed: &ParsedModule<'_>,
    offset: usize,
    chain: &[ReceiverSegment],
    ru: &str,
    en: &str,
) -> Option<Vec<CallArgument>> {
    use unica_bsl_parser::symbols::same_name;
    let [factory, method, ..] = chain else {
        return None;
    };
    if factory.call
        || !factory.indices.is_empty()
        || !method.call
        || !(same_name(&factory.name, "ФабрикаXDTO") || same_name(&factory.name, "XDTOFactory"))
        || !(same_name(&method.name, ru) || same_name(&method.name, en))
        || has_variable_binding(parsed, offset, &factory.name)
        || parsed.visible_assignment(offset, &factory.name).is_some()
    {
        return None;
    }
    parsed.qualified_call_arguments(offset, &factory.name, &method.name)
}

fn type_key(parsed: &ParsedModule<'_>, fact: &ExpressionFact, depth: usize) -> Option<XdtoTypeKey> {
    let depth = depth.checked_sub(1)?;
    let ExpressionValue::Receiver(chain) = &fact.value else {
        return None;
    };
    if let [variable] = chain.as_slice() {
        if variable.call || !variable.indices.is_empty() {
            return None;
        }
        let values = parsed.reaching_values(fact.offset, &variable.name);
        let (first, remaining) = values.split_first()?;
        let key = type_key(parsed, first.as_ref()?, depth)?;
        return remaining
            .iter()
            .all(|value| {
                value
                    .as_ref()
                    .and_then(|fact| type_key(parsed, fact, depth))
                    .as_ref()
                    == Some(&key)
            })
            .then_some(key);
    }
    let [_, method] = chain.as_slice() else {
        return None;
    };
    if !method.indices.is_empty() {
        return None;
    }
    let args = factory_method(parsed, fact.offset, chain, "Тип", "Type")?;
    let [namespace, local] = args.as_slice() else {
        return None;
    };
    Some(XdtoTypeKey {
        namespace: namespace.string.clone()?,
        local: local.string.clone()?,
    })
}

pub(super) fn created_type(
    parsed: &ParsedModule<'_>,
    offset: usize,
    chain: &[ReceiverSegment],
    depth: usize,
) -> Option<XdtoTypeKey> {
    let args = factory_method(parsed, offset, chain, "Создать", "Create")?;
    type_key(parsed, &args.first()?.expression, depth)
}

pub(super) fn items(ty: &XdtoType, sources: &dyn CompletionSources, items: &mut Items) {
    for property in &ty.properties {
        items.push(&property.name, CompletionKind::Property, 0, None, None);
    }
    if let Some(platform) = sources
        .platform_catalog()
        .and_then(|catalog| catalog.type_by_name("XDTODataObject"))
    {
        platform_items(platform, None, sources, items);
    }
}

pub(super) fn follow(
    mut ty: XdtoType,
    tail: &[ReceiverSegment],
    sources: &dyn CompletionSources,
) -> Option<XdtoType> {
    for segment in tail {
        if segment.call || !segment.indices.is_empty() || sources.cancelled() {
            return None;
        }
        let property = ty
            .properties
            .iter()
            .find(|field| unica_bsl_parser::symbols::same_name(&field.name, &segment.name))?;
        ty = sources.xdto_type(XdtoTypeLookup::Expanded(property.type_key.as_ref()?))?;
    }
    Some(ty)
}
