//! Resolve one record value at its use site, retaining the identity and
//! documentation of its own fields through assignments and member selection.
use super::{identifier, parameter, record_kind, RecordKind};
use crate::completion::{
    documented_call_method, find_method, CompletionKind, CompletionSources, Items,
    MAX_INFERENCE_DEPTH,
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

fn documented_result(method: &unica_bsl_parser::EditorSymbol) -> Option<DocParameter> {
    if method.kind != unica_bsl_parser::EditorSymbolKind::Function {
        return None;
    }
    let Field::Parsed(result) = doc_comment::parse(method.description.as_deref()?).returns else {
        return None;
    };
    Some(DocParameter {
        types: result.types,
        type_text: result.type_text,
        description: result.description,
        keys: result.keys,
        ..Default::default()
    })
}

fn qualify_references(value: &mut DocParameter, module: &str) {
    for ty in &mut value.types {
        let leaf = array_leaf(ty);
        if let Some(target) = doc_comment::reference_target(leaf).filter(|name| !name.contains('.'))
        {
            let at = ty.len() - target.len();
            ty.insert_str(at, &format!("{module}."));
        }
    }
    for field in &mut value.keys {
        qualify_references(field, module);
    }
}

fn referenced_result(
    parsed: &ParsedModule<'_>,
    target: &str,
    sources: &dyn CompletionSources,
) -> Option<DocParameter> {
    if let Some((module, name)) = target.split_once('.') {
        let module = sources
            .metadata_names("CommonModule")
            .into_iter()
            .find(|other| same_name(other, module))?;
        let source = sources.common_module_text(&module)?;
        let external = unica_bsl_parser::parse(&source);
        let mut result = documented_result(&find_method(&external.editor_symbols(), name, false)?)?;
        qualify_references(&mut result, &module);
        Some(result)
    } else {
        documented_result(&find_method(&parsed.editor_symbols(), target, false)?)
    }
}

fn resolve_references(
    parsed: &ParsedModule<'_>,
    mut value: DocParameter,
    sources: &dyn CompletionSources,
    depth: usize,
) -> DocParameter {
    if depth == 0 || sources.cancelled() {
        return value;
    }
    let original = value.types.clone();
    for (index, ty) in original.iter().enumerate().rev() {
        let leaf = array_leaf(ty);
        let Some(name) = doc_comment::reference_target(leaf) else {
            continue;
        };
        let Some(result) = referenced_result(parsed, name, sources) else {
            continue;
        };
        let result = resolve_references(parsed, result, sources, depth - 1);
        if result.types.is_empty() || result.types.iter().any(|ty| unresolved_reference(ty)) {
            continue;
        }
        let prefix = &ty[..ty.len() - leaf.len()];
        value.types.splice(
            index..=index,
            result.types.into_iter().map(|ty| format!("{prefix}{ty}")),
        );
        if value.keys.is_empty() {
            value.keys = result.keys;
        }
        if value.description.is_empty() {
            value.description = result.description;
        }
    }
    if value.types != original {
        value.type_text = value.types.join(" | ");
    }
    value
}

pub(in crate::completion) fn return_types(
    parsed: &ParsedModule<'_>,
    method: &unica_bsl_parser::EditorSymbol,
    sources: &dyn CompletionSources,
) -> Option<Vec<String>> {
    let value = resolve_references(
        parsed,
        documented_result(method)?,
        sources,
        MAX_INFERENCE_DEPTH,
    );
    concrete_types(value)
}

pub(in crate::completion) fn parameter_types(
    parsed: &ParsedModule<'_>,
    offset: usize,
    name: &str,
    sources: &dyn CompletionSources,
) -> Option<Vec<String>> {
    formal_parameter_types(parsed, parameter(parsed, offset, name)?, sources)
}

pub(in crate::completion) fn formal_parameter_types(
    parsed: &ParsedModule<'_>,
    parameter: DocParameter,
    sources: &dyn CompletionSources,
) -> Option<Vec<String>> {
    concrete_types(resolve_references(
        parsed,
        parameter,
        sources,
        MAX_INFERENCE_DEPTH,
    ))
}

fn concrete_types(value: DocParameter) -> Option<Vec<String>> {
    let types: Vec<_> = value
        .types
        .into_iter()
        .filter(|ty| !unresolved_reference(ty))
        .collect();
    (!types.is_empty()).then_some(types)
}

fn unresolved_reference(ty: &str) -> bool {
    doc_comment::reference_target(array_leaf(ty)).is_some()
}

fn array_leaf(mut ty: &str) -> &str {
    while let Some(element) = doc_comment::strip_array(ty) {
        ty = element;
    }
    ty
}

fn array_element(mut value: DocParameter) -> Option<DocParameter> {
    let types: Vec<_> = value
        .types
        .iter()
        .filter_map(|ty| doc_comment::strip_array(ty))
        .map(str::to_owned)
        .collect();
    if types.is_empty() {
        return None;
    }
    value.type_text = types.join(" | ");
    value.types = types;
    Some(value)
}

fn indexed_values(mut values: Vec<DocParameter>, indices: &[ReceiverIndex]) -> Vec<DocParameter> {
    for index in indices {
        let mut selected = Vec::new();
        for value in values {
            let exact = map(&value);
            if exact || structure(&value) {
                selected.extend(value.keys.into_iter().filter(|field| match index {
                    ReceiverIndex::String(key) => key_matches(exact, &field.name, key),
                    ReceiverIndex::OtherLiteral => false,
                    ReceiverIndex::Dynamic => true,
                }));
            } else if !matches!(index, ReceiverIndex::String(_)) {
                selected.extend(array_element(value));
            }
        }
        values = selected;
    }
    values
}

pub(in crate::completion) fn documentation(
    parsed: &ParsedModule<'_>,
    at: usize,
    chain: &[ReceiverSegment],
    sources: &dyn CompletionSources,
) -> Option<String> {
    let values = resolve(parsed, at, chain, sources, MAX_INFERENCE_DEPTH)?;
    let [value] = values.as_slice() else {
        return None;
    };
    if value.keys.is_empty() || value.type_text.is_empty() {
        return None;
    }
    let language = sources.display_language();
    let mut summary = super::super::display_type_text(&value.type_text, language);
    if !value.description.is_empty() {
        summary.push_str("\n\n");
        summary.push_str(&value.description);
    }
    summary.push('\n');
    for field in &value.keys {
        let field = resolve_references(parsed, field.clone(), sources, MAX_INFERENCE_DEPTH);
        summary.push_str("\n- ");
        summary.push_str(&field.name);
        if !field.type_text.is_empty() {
            summary.push_str(" · ");
            summary.push_str(&super::super::display_type_text(&field.type_text, language));
        }
        if !field.description.is_empty() {
            summary.push_str(" · ");
            summary.push_str(&field.description);
        }
    }
    Some(summary)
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
        let resolved: Vec<_> = variants
            .iter()
            .map(|(key, _)| {
                resolve_references(parsed, (*key).clone(), sources, MAX_INFERENCE_DEPTH)
            })
            .collect();
        let types = type_union(resolved.iter());
        let first = &resolved[0];
        let desc = (!first.description.is_empty()
            && resolved
                .iter()
                .all(|key| key.description == first.description))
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
    } else if head.indices.is_empty() && tail.first().is_some_and(|p| p.call) {
        2
    } else {
        0
    };
    let (values, tail) = if call_len != 0 {
        let method = documented_call_method(parsed, at, &chain[..call_len], sources)?;
        if method.kind != unica_bsl_parser::EditorSymbolKind::Function {
            return None;
        }
        let documented = documented_result(&method).map(|mut value| {
            if call_len == 2 {
                qualify_references(&mut value, &head.name);
            }
            resolve_references(parsed, value, sources, depth - 1)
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
    } else if let Some(collection) = parsed.loop_value(at, &head.name).filter(|collection| {
        parsed
            .visible_assignment(at, &head.name)
            .is_none_or(|(at, _)| at < collection.offset)
    }) {
        (
            fact_values(parsed, collection, sources, depth - 1)?
                .into_iter()
                .filter_map(array_element)
                .collect(),
            tail,
        )
    } else {
        let mut values = Vec::new();
        for incoming in parsed.reaching_values(at, &head.name) {
            let (since, mut records, documented) = if let Some(fact) = incoming {
                let start = fact.offset;
                let records = fact_values(parsed, fact, sources, depth - 1)?;
                (start, records, false)
            } else {
                let doc = parameter(parsed, at, &head.name)?;
                (
                    0,
                    vec![resolve_references(parsed, doc, sources, depth - 1)],
                    true,
                )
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
    let indices = if call_len == 0 {
        &head.indices
    } else {
        &chain[call_len - 1].indices
    };
    let mut values = indexed_values(values, indices);
    for part in tail {
        if part.call {
            return None;
        }
        let fields = values
            .iter()
            .filter(|value| structure(value))
            .filter_map(|value| field(value, &part.name).cloned())
            .map(|value| resolve_references(parsed, value, sources, depth - 1))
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
