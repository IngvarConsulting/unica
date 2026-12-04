//! Fields whose names are given in BSLDoc or added by local collection calls.

use super::{CompletionKind, Items};
use std::collections::BTreeMap;
use unica_bsl_parser::{symbols::same_name, ParsedModule};
use unica_bsl_types::{doc_comment, DocParameter, Field};

#[derive(Clone, Copy, PartialEq)]
enum RecordKind {
    Structure,
    ValueTable,
}

fn record_kind(name: &str) -> Option<RecordKind> {
    match name.to_lowercase().as_str() {
        "структура" | "structure" | "фиксированнаяструктура" | "fixedstructure" => {
            Some(RecordKind::Structure)
        }
        "таблицазначений" | "valuetable" => Some(RecordKind::ValueTable),
        _ => None,
    }
}

fn parameter(parsed: &ParsedModule<'_>, offset: usize, name: &str) -> Option<DocParameter> {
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
    if row && kind != RecordKind::ValueTable {
        return false;
    }

    let columns =
        kind == RecordKind::ValueTable && matches!(tail, [name] if column_collection(name));
    if kind == RecordKind::ValueTable && !row && !columns {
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
    for call in parsed.preceding_calls(lookup_at, assignment.map_or(0, |(at, _)| at)) {
        let method = match (kind, call.path.as_slice()) {
            (RecordKind::Structure, [receiver, method]) if same_name(receiver, name) => method,
            (RecordKind::ValueTable, [receiver, columns, method])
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
        let Some(label) = call.first_string_argument.filter(|label| identifier(label)) else {
            continue;
        };
        let key = label.to_lowercase();
        match (kind, method.as_str()) {
            (RecordKind::Structure, "вставить" | "insert")
            | (RecordKind::ValueTable, "добавить" | "add") => {
                fields.entry(key).or_insert((label, None));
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
