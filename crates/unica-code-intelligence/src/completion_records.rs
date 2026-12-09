//! Fields declared by BSLDoc, a constructor, or local collection calls.

use super::{CompletionKind, Items};
use std::collections::BTreeMap;
use unica_bsl_parser::{symbols::same_name, LiteralKind, ParsedModule, ReceiverSegment};
use unica_bsl_types::{doc_comment, DocParameter, Field};

#[derive(Clone, Copy, PartialEq)]
enum RecordKind {
    Structure,
    ValueTable,
    ValueTree,
}

fn record_kind(name: &str) -> Option<RecordKind> {
    match name.to_lowercase().as_str() {
        "структура" | "structure" | "фиксированнаяструктура" | "fixedstructure" => {
            Some(RecordKind::Structure)
        }
        "таблицазначений" | "valuetable" => Some(RecordKind::ValueTable),
        "деревозначений" | "valuetree" => Some(RecordKind::ValueTree),
        _ => None,
    }
}

pub(super) fn parameter(
    parsed: &ParsedModule<'_>,
    offset: usize,
    name: &str,
) -> Option<DocParameter> {
    let description = parsed.method_description_at(offset)?;
    let Field::Parsed(parameters) = doc_comment::parse(&description).parameters else {
        return None;
    };
    parameters
        .into_iter()
        .find(|parameter| same_name(&parameter.name, name))
}

fn declared_fields(parameter: &DocParameter) -> BTreeMap<String, (String, Option<String>)> {
    parameter
        .keys
        .iter()
        .map(|field| {
            let detail = match (field.type_text.is_empty(), field.description.is_empty()) {
                (false, false) => Some(format!("{} · {}", field.type_text, field.description)),
                (false, true) => Some(field.type_text.clone()),
                (true, false) => Some(field.description.clone()),
                (true, true) => None,
            };
            (field.name.to_lowercase(), (field.name.clone(), detail))
        })
        .collect()
}

pub(super) fn record_items(
    parsed: &ParsedModule<'_>,
    offset: usize,
    path: &[String],
    items: &mut Items,
) -> bool {
    let Some((head, tail)) = path.split_first() else {
        return false;
    };
    let loop_source = if tail.is_empty() {
        parsed
            .active_loop_collection(offset, head)
            .filter(|(start, _)| {
                parsed
                    .visible_assignment(offset, head)
                    .is_none_or(|(assignment, _)| assignment < *start)
            })
            .or_else(|| {
                let (at, chain) = parsed.visible_assigned_receiver(offset, head)?;
                if let [source] = chain.as_slice() {
                    if source.indices == 1 && !source.call {
                        return Some((at, vec![source.name.clone()]));
                    }
                }
                let (at, path) = parsed.visible_assigned_call(offset, head)?;
                let [table, method] = path.as_slice() else {
                    return None;
                };
                adds_row(method).then(|| (at, vec![table.clone()]))
            })
    } else {
        None
    };
    let (name, lookup_at, row) = match &loop_source {
        Some((start, collection)) => {
            let [name] = collection.as_slice() else {
                return false;
            };
            (name.as_str(), *start, true)
        }
        None => (head.as_str(), offset, false),
    };
    record_fields(
        parsed,
        lookup_at,
        offset,
        name,
        tail,
        row.then_some(RecordKind::ValueTable),
        items,
    )
}

pub(super) fn called_row_items(
    parsed: &ParsedModule<'_>,
    offset: usize,
    chain: &[ReceiverSegment],
    items: &mut Items,
) {
    if let [table] = chain {
        if !table.call && table.indices == 1 {
            record_fields(
                parsed,
                offset,
                offset,
                &table.name,
                &[],
                Some(RecordKind::ValueTable),
                items,
            );
        }
    }
    if let [table, method] = chain {
        if table.indices == 0
            && method.indices == 0
            && !table.call
            && method.call
            && adds_row(&method.name)
        {
            record_fields(
                parsed,
                offset,
                offset,
                &table.name,
                &[],
                Some(RecordKind::ValueTable),
                items,
            );
        }
    }
}

pub(super) fn tree_row_items(
    parsed: &ParsedModule<'_>,
    offset: usize,
    tree: &str,
    items: &mut Items,
) -> bool {
    record_fields(
        parsed,
        offset,
        offset,
        tree,
        &[],
        Some(RecordKind::ValueTree),
        items,
    )
}

fn adds_row(method: &str) -> bool {
    same_name(method, "Добавить") || same_name(method, "Add")
}

fn record_fields(
    parsed: &ParsedModule<'_>,
    lookup_at: usize,
    offset: usize,
    name: &str,
    tail: &[String],
    row: Option<RecordKind>,
    items: &mut Items,
) -> bool {
    let assignment = parsed.visible_assignment(lookup_at, name);
    let documented = assignment
        .is_none()
        .then(|| parameter(parsed, lookup_at, name))
        .flatten();
    let constructor = assignment.as_ref().and_then(|(_, name)| name.as_deref());
    let kind = constructor.and_then(record_kind).or_else(|| {
        let [type_name] = documented.as_ref()?.types.as_slice() else {
            return None;
        };
        record_kind(type_name)
    });
    let Some(kind) = kind else { return false };
    if row.is_some_and(|collection| collection != kind) {
        return false;
    }

    let collection = matches!(kind, RecordKind::ValueTable | RecordKind::ValueTree);
    let columns = collection && matches!(tail, [name] if column_collection(name));
    if collection && row.is_none() && !columns {
        return tail.is_empty();
    }
    if kind == RecordKind::Structure && !tail.is_empty() {
        let Some(nested) = documented.as_ref().and_then(|root| {
            tail.iter().try_fold(root, |parent, part| {
                parent
                    .keys
                    .iter()
                    .find(|child| same_name(&child.name, part))
            })
        }) else {
            return false;
        };
        for (_, (label, detail)) in declared_fields(nested) {
            items.push(&label, CompletionKind::Field, 0, detail, None);
        }
        return true;
    }

    let mut fields = documented.as_ref().map(declared_fields).unwrap_or_default();
    if let Some((start, (names, types))) = assignment
        .as_ref()
        .filter(|_| kind == RecordKind::Structure)
        .and_then(|(at, _)| Some((*at, parsed.constructor_field_arguments(*at)?)))
    {
        for (index, label) in names.split(',').map(str::trim).enumerate() {
            if !identifier(label) {
                continue;
            }
            let detail = types.get(index).copied().flatten().map(|kind| match kind {
                LiteralKind::Number => "Число",
                LiteralKind::String => "Строка",
                LiteralKind::Date => "Дата",
                LiteralKind::Boolean => "Булево",
            });
            fields.insert(
                label.to_lowercase(),
                (label.to_owned(), detail.map(str::to_owned)),
            );
        }
        for name in parsed.written_fields(offset, start, name) {
            if let Some((_, detail)) = fields.get_mut(&name.to_lowercase()) {
                *detail = None;
            }
        }
    }
    let changes_until = parsed
        .visible_rebinding_after(offset, name, lookup_at)
        .unwrap_or(offset);
    for call in parsed.preceding_calls(changes_until, assignment.map_or(0, |(at, _)| at)) {
        let method = match (kind, call.path.as_slice()) {
            (RecordKind::Structure, [receiver, method]) if same_name(receiver, name) => method,
            (RecordKind::ValueTable | RecordKind::ValueTree, [receiver, columns, method])
                if same_name(receiver, name) && column_collection(columns) =>
            {
                method
            }
            _ => continue,
        };
        let method = method.to_lowercase();
        if matches!(method.as_str(), "очистить" | "clear") {
            fields.clear();
            continue;
        }
        if kind == RecordKind::Structure
            && documented.is_none()
            && matches!(method.as_str(), "вставить" | "insert")
            && call.first_string_argument.is_none()
        {
            // Any of the existing keys might be assigned the new value.
            for (_, detail) in fields.values_mut() {
                *detail = None;
            }
        }
        let Some(label) = call.first_string_argument.filter(|label| identifier(label)) else {
            continue;
        };
        let key = label.to_lowercase();
        match (kind, method.as_str()) {
            (RecordKind::Structure, "вставить" | "insert")
            | (RecordKind::ValueTable | RecordKind::ValueTree, "добавить" | "add") => {
                let field = fields.entry(key).or_insert((label, None));
                if documented.is_none() {
                    // A new value supersedes the type inherited from the constructor.
                    field.1 = None;
                }
            }
            (_, "удалить" | "delete") => {
                fields.remove(&key);
            }
            _ => {}
        }
    }
    for (_, (label, detail)) in fields {
        items.push(&label, CompletionKind::Field, 0, detail, None);
    }
    true
}

fn column_collection(name: &str) -> bool {
    matches!(name.to_lowercase().as_str(), "колонки" | "columns")
}

fn identifier(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|first| first.is_alphabetic() || first == '_')
        && chars.all(|character| character.is_alphanumeric() || character == '_')
}
