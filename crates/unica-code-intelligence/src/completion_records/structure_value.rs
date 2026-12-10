//! Resolve one record value at its use site, retaining the identity and
//! documentation of its own fields through assignments and member selection.
use super::{identifier, parameter, record_kind, RecordKind};
use crate::completion::{
    documented_call_method, CompletionKind, CompletionSources, Items, MAX_INFERENCE_DEPTH,
};
use unica_bsl_parser::{
    symbols::same_name, ExpressionFact, ExpressionValue, LiteralKind, ParsedModule, ReceiverIndex,
    ReceiverSegment,
};
use unica_bsl_types::{doc_comment, DocParameter, Field};

fn structure(value: &DocParameter) -> bool {
    matches!(value.types.as_slice(), [ty] if record_kind(ty) == Some(RecordKind::Structure))
}

fn map(value: &DocParameter) -> bool {
    matches!(value.types.as_slice(), [ty] if matches!(
        ty.to_lowercase().as_str(),
        "map" | "соответствие" | "fixedmap" | "фиксированноесоответствие"
    ))
}

fn key_matches(exact: bool, stored: &str, requested: &str) -> bool {
    if exact {
        stored == requested
    } else {
        same_name(stored, requested)
    }
}

fn indexed_values(mut values: Vec<DocParameter>, keys: &[ReceiverIndex]) -> Vec<DocParameter> {
    for key in keys {
        values = values
            .into_iter()
            .filter(|value| structure(value) || map(value))
            .flat_map(|value| {
                let exact = map(&value);
                value.keys.into_iter().filter(move |field| match key {
                    ReceiverIndex::String(key) => key_matches(exact, &field.name, key),
                    ReceiverIndex::OtherLiteral => false,
                    ReceiverIndex::Dynamic => true,
                })
            })
            .collect();
    }
    values
}

fn field<'a>(value: &'a DocParameter, name: &str) -> Option<&'a DocParameter> {
    let mut matches = value.keys.iter().filter(|key| same_name(&key.name, name));
    let key = matches.next()?;
    matches.next().is_none().then_some(key)
}

pub(in crate::completion) fn field_types(
    parsed: &ParsedModule<'_>,
    offset: usize,
    chain: &[ReceiverSegment],
    sources: &dyn CompletionSources,
) -> Option<(Vec<String>, bool)> {
    let values = resolve(parsed, offset, chain, sources, MAX_INFERENCE_DEPTH)?;
    let mut types = Vec::new();
    let unknown = values.iter().any(|value| value.types.is_empty());
    for value in values {
        for ty in value.types {
            if !types.iter().any(|other: &String| same_name(other, &ty)) {
                types.push(ty);
            }
        }
    }
    (!types.is_empty()).then_some((types, unknown))
}

fn type_union<'a>(variants: impl Iterator<Item = &'a DocParameter>) -> Option<String> {
    let mut display = Vec::new();
    for key in variants {
        if key.type_text.is_empty() {
            return None;
        }
        if !display.contains(&key.type_text.as_str()) {
            display.push(key.type_text.as_str());
        }
    }
    Some(display.join(" | "))
}

pub(in crate::completion) fn documented_items(
    parsed: &ParsedModule<'_>,
    offset: usize,
    chain: &[ReceiverSegment],
    sources: &dyn CompletionSources,
    items: &mut Items,
) -> bool {
    let Some(values) = resolve(parsed, offset, chain, sources, MAX_INFERENCE_DEPTH) else {
        return false;
    };
    if !values.iter().any(structure) {
        return false;
    }
    let mut keys = std::collections::BTreeMap::<String, Vec<(&DocParameter, &str)>>::new();
    for value in values.iter().filter(|value| structure(value)) {
        for key in &value.keys {
            keys.entry(key.name.to_lowercase())
                .or_default()
                .push((key, &value.types[0]));
        }
    }
    for variants in keys.values() {
        let first = variants[0].0;
        let types = type_union(variants.iter().map(|(key, _)| *key));
        let desc = (!first.description.is_empty()
            && variants
                .iter()
                .all(|(key, _)| key.description == first.description))
        .then_some(first.description.as_str());
        let mut detail = match (types.as_deref(), desc) {
            (Some(ty), Some(desc)) => Some(format!("{ty} · {desc}")),
            (Some(ty), None) => Some(ty.to_owned()),
            (None, Some(desc)) => Some(desc.to_owned()),
            (None, None) => None,
        };
        let rank = if variants.len() == values.len() {
            0
        } else {
            let mut owners = Vec::new();
            for (_, name) in variants {
                let owner = crate::completion::display_type_text(name, sources.display_language());
                if !owners.contains(&owner) {
                    owners.push(owner);
                }
            }
            let owners = owners.join(" | ");
            detail = Some(match detail {
                Some(detail) => format!("{detail} · {owners}"),
                None => owners,
            });
            8
        };
        items.push(&first.name, CompletionKind::Field, rank, detail, None);
    }
    true
}

fn resolve(
    parsed: &ParsedModule<'_>,
    at: usize,
    chain: &[ReceiverSegment],
    sources: &dyn CompletionSources,
    depth: usize,
) -> Option<Vec<DocParameter>> {
    if sources.cancelled() || depth == 0 {
        return None;
    }
    let (head, tail) = chain.split_first()?;
    let call_len = if head.call {
        1
    } else if tail.first().is_some_and(|p| p.call && p.indices.is_empty()) {
        2
    } else {
        0
    };
    let (values, tail) = if call_len != 0 {
        let method = documented_call_method(parsed, at, &chain[..call_len], sources)?;
        if method.kind != unica_bsl_parser::EditorSymbolKind::Function {
            return None;
        }
        let doc = method.description.as_deref().map(doc_comment::parse);
        let documented = doc.and_then(|doc| match doc.returns {
            Field::Parsed(ret) => Some(DocParameter {
                types: ret.types,
                type_text: ret.type_text,
                description: ret.description,
                keys: ret.keys,
                ..Default::default()
            }),
            _ => None,
        });
        let use_body = call_len == 1
            && documented
                .as_ref()
                .is_none_or(|v| structure(v) && v.keys.is_empty());
        let body = use_body
            .then(|| {
                let mut records = Vec::new();
                for returned in parsed.return_values(&method) {
                    records.extend(fact_values(parsed, returned?, sources, depth - 1)?);
                }
                (!records.is_empty() && records.iter().all(structure)).then_some(records)
            })
            .flatten();
        let records = body.or_else(|| documented.map(|v| vec![v]))?;
        (records, &chain[call_len..])
    } else {
        let mut values = Vec::new();
        for incoming in parsed.reaching_values(at, &head.name) {
            let (since, mut records, documented) = if let Some(fact) = incoming {
                let start = fact.offset;
                let records = fact_values(parsed, fact, sources, depth - 1)?;
                (start, records, false)
            } else {
                (0, vec![parameter(parsed, at, &head.name)?], true)
            };
            for record in &mut records {
                if structure(record) || map(record) {
                    update_keys(
                        parsed,
                        &head.name,
                        since..at,
                        record,
                        documented,
                        sources,
                        depth - 1,
                    );
                }
            }
            values.extend(records);
        }
        (values, tail)
    };
    if values.is_empty() {
        return None;
    }
    let mut values = indexed_values(values, &head.indices);
    for part in tail {
        if part.call {
            return None;
        }
        let fields = values
            .iter()
            .filter(|value| structure(value))
            .filter_map(|value| field(value, &part.name).cloned())
            .collect();
        values = indexed_values(fields, &part.indices);
    }
    (!values.is_empty()).then_some(values)
}

fn fact_values(
    parsed: &ParsedModule<'_>,
    fact: ExpressionFact,
    sources: &dyn CompletionSources,
    depth: usize,
) -> Option<Vec<DocParameter>> {
    match fact.value {
        ExpressionValue::Constructor(ty) if record_kind(&ty) == Some(RecordKind::Structure) => {
            let mut value = DocParameter {
                types: vec![ty],
                ..Default::default()
            };
            if let Some((names, types)) = parsed.constructor_field_arguments(fact.offset) {
                for (i, name) in names
                    .split(',')
                    .map(str::trim)
                    .enumerate()
                    .filter(|(_, n)| identifier(n))
                {
                    let ty = types.get(i).copied().flatten().map(literal_name);
                    value.keys.push(DocParameter {
                        name: name.to_owned(),
                        types: ty.map(str::to_owned).into_iter().collect(),
                        type_text: ty.unwrap_or_default().to_owned(),
                        ..Default::default()
                    });
                }
            }
            Some(vec![value])
        }
        ExpressionValue::Literal(kind) => Some(vec![typed(literal_name(kind))]),
        ExpressionValue::Undefined => Some(vec![typed("Неопределено")]),
        ExpressionValue::Null => Some(vec![typed("Null")]),
        ExpressionValue::Constructor(name) => Some(vec![typed(&name)]),
        ExpressionValue::Receiver(path) => resolve(parsed, fact.offset, &path, sources, depth),
        ExpressionValue::Alternatives(arms) => {
            let mut values = Vec::new();
            for arm in arms {
                values.extend(fact_values(parsed, arm, sources, depth)?);
            }
            Some(values)
        }
        _ => None,
    }
}

fn clear_value(key: &mut DocParameter) {
    key.types.clear();
    key.type_text.clear();
    key.keys.clear();
}

fn literal_name(kind: LiteralKind) -> &'static str {
    match kind {
        LiteralKind::Boolean => "Булево",
        LiteralKind::Number => "Число",
        LiteralKind::Date => "Дата",
        LiteralKind::String => "Строка",
    }
}

fn typed(name: &str) -> DocParameter {
    DocParameter {
        types: vec![name.to_owned()],
        type_text: name.to_owned(),
        ..Default::default()
    }
}

fn update_keys(
    parsed: &ParsedModule<'_>,
    name: &str,
    range: std::ops::Range<usize>,
    record: &mut DocParameter,
    documented: bool,
    sources: &dyn CompletionSources,
    depth: usize,
) {
    enum Change {
        Write(String),
        Index(ReceiverIndex, Option<ExpressionFact>),
        Call(unica_bsl_parser::symbols::LocalCall),
    }
    let writes = parsed
        .written_field_positions(range.end, range.start, name)
        .into_iter()
        .map(|(pos, key)| (pos, Change::Write(key)));
    let calls = parsed
        .preceding_calls(range.end, range.start)
        .into_iter()
        .filter(|call| matches!(call.path.as_slice(), [receiver, _] if same_name(receiver, name)))
        .map(|call| (call.range.start, Change::Call(call)));
    let indexed = parsed
        .written_indices(range.end, range.start, name)
        .into_iter()
        .map(|(pos, key, value)| (pos, Change::Index(key, value)));
    let mut changes: Vec<_> = writes.chain(calls).chain(indexed).collect();
    changes.sort_by_key(|(pos, _)| *pos);
    let exact = map(record);
    for (_, change) in changes {
        let call = match change {
            Change::Write(key) => {
                if let Some(field) = record
                    .keys
                    .iter_mut()
                    .find(|f| key_matches(exact, &f.name, &key))
                {
                    clear_value(field);
                }
                continue;
            }
            Change::Index(ReceiverIndex::Dynamic, _) => {
                record.keys.iter_mut().for_each(clear_value);
                continue;
            }
            Change::Index(ReceiverIndex::OtherLiteral, _) => continue,
            Change::Index(ReceiverIndex::String(key), fact) => {
                let value = fact.and_then(|fact| fact_values(parsed, fact, sources, depth));
                set_key(record, key, value, false);
                continue;
            }
            Change::Call(call) => call,
        };
        match call.path[1].to_lowercase().as_str() {
            "очистить" | "clear" => record.keys.clear(),
            "удалить" | "delete" => {
                if let Some(key) = &call.first_string_argument {
                    record.keys.retain(|k| !key_matches(exact, &k.name, key));
                }
            }
            "вставить" | "insert" => match call.first_string_argument {
                Some(key) if exact || identifier(&key) => {
                    let value = call
                        .second_argument
                        .and_then(|arg| fact_values(parsed, arg, sources, depth));
                    set_key(record, key, value, documented);
                }
                None if !documented => record.keys.iter_mut().for_each(clear_value),
                _ => {}
            },
            _ => {}
        }
    }
}

fn set_key(
    record: &mut DocParameter,
    key: String,
    value: Option<Vec<DocParameter>>,
    documented: bool,
) {
    let exact = map(record);
    let field = if let Some(field) = record
        .keys
        .iter_mut()
        .find(|field| key_matches(exact, &field.name, &key))
    {
        field
    } else {
        record.keys.push(DocParameter {
            name: key,
            ..Default::default()
        });
        record.keys.last_mut().unwrap()
    };
    match value.as_deref() {
        Some([source]) => {
            field.types.clone_from(&source.types);
            field.keys.clone_from(&source.keys);
            field.type_text = source.types.join(" | ");
        }
        Some(_) => clear_value(field),
        None if !documented => clear_value(field),
        None => {}
    }
}
