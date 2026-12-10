use super::*;
use std::ops::Range;

#[path = "construct_templates.rs"]
mod catalog;

const WORDS: &[(&str, &str)] = &[
    ("Procedure", "Процедура"),
    ("EndProcedure", "КонецПроцедуры"),
    ("Function", "Функция"),
    ("EndFunction", "КонецФункции"),
    ("Export", "Экспорт"),
    ("Val", "Знач"),
    ("If", "Если"),
    ("Then", "Тогда"),
    ("ElsIf", "ИначеЕсли"),
    ("Else", "Иначе"),
    ("EndIf", "КонецЕсли"),
    ("For", "Для"),
    ("Each", "Каждого"),
    ("In", "Из"),
    ("To", "По"),
    ("While", "Пока"),
    ("Do", "Цикл"),
    ("EndDo", "КонецЦикла"),
    ("Return", "Возврат"),
    ("Continue", "Продолжить"),
    ("Break", "Прервать"),
    ("Goto", "Перейти"),
    ("Try", "Попытка"),
    ("Except", "Исключение"),
    ("EndTry", "КонецПопытки"),
    ("Raise", "ВызватьИсключение"),
    ("Var", "Перем"),
    ("New", "Новый"),
    ("Execute", "Выполнить"),
    ("AddHandler", "ДобавитьОбработчик"),
    ("RemoveHandler", "УдалитьОбработчик"),
    ("Async", "Асинх"),
    ("Await", "Ждать"),
    ("And", "И"),
    ("Or", "Или"),
    ("Not", "Не"),
    ("True", "Истина"),
    ("False", "Ложь"),
    ("Undefined", "Неопределено"),
    ("Null", "Null"),
    ("#If", "#Если"),
    ("#Region", "#Область"),
];

pub(super) fn add(
    parsed: &ParsedModule<'_>,
    prefix: Range<usize>,
    cursor: usize,
    sources: &dyn CompletionSources,
    items: &mut Items,
) {
    if items.exact_name.is_some() {
        return;
    }
    let text = parsed.source_text();
    let mut pos = parsed.construct_position(prefix.clone());
    if pos
        .expected
        .iter()
        .any(|word| matches!(*word, "Async" | "Await"))
    {
        let site = CallerScope::new(sources).caller(&CompletionContexts::new(parsed), cursor);
        let mut client = CompletionSite::unrestricted();
        client.restrict(ModuleRole::Command, None);
        if !site.may_call(&client, false) {
            pos.expected
                .retain(|word| !matches!(*word, "Async" | "Await"));
        }
    }
    for name in &pos.labels {
        let label = if text[..prefix.start].ends_with('~') {
            name.clone()
        } else {
            format!("~{name}")
        };
        items.push(&label, CompletionKind::Variable, 0, None, None);
    }
    let mut range = prefix;
    let ternary = text[..range.start].ends_with('?');
    if pos.directive || ternary {
        range.start -= 1;
    }
    let typed = text[range.start..cursor].to_lowercase();
    let before = text[..range.start].rsplit('\n').next().unwrap_or("");
    let indent = &before[..before.len() - before.trim_start_matches([' ', '\t']).len()];
    let pref = sources.platform_name_preference();
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let priority = pos
        .expected
        .first()
        .filter(|s| matches!(**s, "Each" | "Then" | "Do" | "In" | "To"));
    if priority.is_some() {
        for item in &mut items.items {
            item.rank = item.rank.saturating_add(1);
        }
    }
    for &(key, ru) in WORDS {
        let closing = pos.blocks.iter().find(|(word, _)| *word == key);
        if closing.is_none() && !pos.expected.contains(&key) {
            continue;
        }
        for (label, english) in [(ru, false), (key, true)] {
            if !label.to_lowercase().starts_with(&typed) {
                continue;
            }
            let tail = &text[range.end..];
            let next = tail.trim_start_matches([' ', '\t']);
            let word = next
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .next()
                .unwrap_or("");
            let replace_end = if priority.is_some_and(|p| *p == key)
                && next.len() < tail.len()
                && word.to_lowercase() == label.to_lowercase()
            {
                range.end + tail.len() - next.len() + word.len()
            } else {
                range.end
            };
            let edit = if let Some((_, base)) =
                closing.filter(|(_, base)| before == indent && base != indent)
            {
                Some(CompletionEdit {
                    replaces: range.start - indent.len()..range.end,
                    new_text: format!("{base}{label}"),
                    snippet_text: None,
                    filter_text: format!("{indent}{label}"),
                })
            } else if pos.directive || replace_end != range.end {
                Some(CompletionEdit {
                    replaces: range.start..replace_end,
                    new_text: label.into(),
                    snippet_text: None,
                    filter_text: label.into(),
                })
            } else {
                None
            };
            let edit = if key == "Then" {
                pos.conditional_header
                    .as_ref()
                    .and_then(|header| {
                        let closer = if english {
                            "EndIf"
                        } else {
                            "КонецЕсли"
                        };
                        then_edit(
                            text,
                            range.start..replace_end,
                            label,
                            closer,
                            header,
                            newline,
                        )
                    })
                    .or(edit)
            } else {
                edit
            };
            items.add(CompletionItem {
                label: label.into(),
                edit,
                kind: CompletionKind::Keyword,
                rank: u8::from(priority.is_some_and(|p| *p != key)),
                recommendation: pref
                    .filter(|p| ru != key && (p.variant() == ScriptVariant::English) != english)
                    .map(|p| p.recommendation()),
                detail: None,
                method: None,
            });
        }
    }
    let tail = &text[range.end..];
    let rest = tail.lines().next().unwrap_or("").trim();
    if !(rest.is_empty() || rest == ";" || rest.starts_with("//")) {
        return;
    }
    let english = pref.map_or_else(
        || typed.chars().any(|c| c.is_ascii_alphabetic()),
        |p| p.variant() == ScriptVariant::English,
    );
    let unit = indentation_unit(text, indent);
    for &(name, ru_label, en_label, ru_template, en_template) in catalog::TEMPLATES {
        let key = name.split_whitespace().next().unwrap_or(name);
        let closing = pos.blocks.iter().find(|(word, _)| *word == key);
        if !pos.expected.contains(&key)
            && closing.is_none()
            && !(key == "?" && (pos.expression || ternary))
        {
            continue;
        }
        let (label, template) = if english {
            (en_label, en_template)
        } else {
            (ru_label, ru_template)
        };
        if !label.to_lowercase().starts_with(&typed) {
            continue;
        }
        let base = closing
            .filter(|_| before == indent)
            .map_or(indent, |(_, base)| base.as_str());
        let mut replaces = range.clone();
        if base != indent {
            replaces.start -= indent.len();
        }
        let next = tail.lines().skip(1).find(|l| !l.trim().is_empty());
        let closer = template.lines().last().unwrap_or("").trim_end_matches(';');
        let has_closer = template.contains('\n')
            && next.is_some_and(|l| {
                l.starts_with(base)
                    && l[base.len()..]
                        .trim_end_matches([';', ' ', '\r'])
                        .to_lowercase()
                        == closer.to_lowercase()
            });
        let mut lines: Vec<_> = template.lines().collect();
        if has_closer {
            lines.pop();
        }
        let mut inserted = lines
            .iter()
            .map(|line| line.replace('\t', &unit))
            .collect::<Vec<_>>()
            .join(&format!("{newline}{base}"));
        if base != indent {
            inserted.insert_str(0, base);
        }
        if rest == ";" && inserted.ends_with(';') {
            inserted.pop();
        }
        items.add(CompletionItem {
            label: label.into(),
            kind: CompletionKind::Snippet,
            rank: 1,
            edit: Some(CompletionEdit {
                replaces,
                new_text: inserted,
                snippet_text: None,
                filter_text: label.into(),
            }),
            recommendation: None,
            method: None,
            detail: None,
        });
    }
}

fn indentation_unit(text: &str, indent: &str) -> String {
    if indent.contains('\t') {
        "\t".to_owned()
    } else {
        // Prefer a nesting step already present in this module.
        text.lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| line.len() - line.trim_start_matches(' ').len())
            .filter(|&n| n > 0 && (indent.is_empty() || n <= indent.len()))
            .min()
            .map_or_else(
                || {
                    if indent.is_empty() {
                        "\t".into()
                    } else {
                        "    ".into()
                    }
                },
                |n| " ".repeat(n),
            )
    }
}

fn then_edit(
    text: &str,
    range: Range<usize>,
    label: &str,
    closer: &str,
    header: &unica_bsl_parser::ConditionalHeader,
    newline: &str,
) -> Option<CompletionEdit> {
    if text[range.end..]
        .lines()
        .next()
        .is_some_and(|line| !line.trim().is_empty())
    {
        return None;
    }
    let base = &header.indent;
    let unit = indentation_unit(text, base);
    let snippet = format!("{label}{newline}{base}{unit}$0");
    let snippet = if header.insert_closer {
        format!("{snippet}{newline}{base}{closer};")
    } else {
        snippet
    };
    Some(CompletionEdit {
        replaces: range,
        new_text: label.into(),
        snippet_text: Some(snippet),
        filter_text: label.into(),
    })
}

pub(super) fn add_signs(
    parsed: &ParsedModule<'_>,
    cursor: usize,
    sources: &dyn CompletionSources,
    items: &mut Items,
) {
    if items.exact_name.is_some() {
        return;
    }
    let position = parsed.sign_position(cursor);
    let mut push = |label: &str, detail: &str, rank, new_text, snippet_text| {
        items.add(CompletionItem {
            label: label.into(),
            edit: Some(CompletionEdit {
                replaces: cursor..cursor,
                new_text,
                snippet_text,
                filter_text: label.into(),
            }),
            kind: CompletionKind::Punctuation,
            rank,
            recommendation: None,
            detail: Some(detail.into()),
            method: None,
        });
    };
    if let Some((start, chain)) = position.index_receiver {
        if completion_types::at(parsed, start, &chain, sources).supports_index() {
            push(
                "[]",
                "Обратиться по индексу",
                1,
                "[]".into(),
                Some("[$0]".into()),
            );
        }
    }
    if position.terminates_statement {
        push(";", "Завершить инструкцию", 2, ";".into(), None);
    }
    if position.compares_condition {
        let text = parsed.source_text();
        let before = if text[..cursor].ends_with(char::is_whitespace) {
            ""
        } else {
            " "
        };
        let after = if text[cursor..].starts_with(char::is_whitespace) {
            ""
        } else {
            " "
        };
        for (label, detail, rank) in [
            ("=", "Равно", 1),
            ("<>", "Не равно", 2),
            ("<=", "Меньше или равно", 3),
            (">=", "Больше или равно", 4),
        ] {
            push(label, detail, rank, format!("{before}{label}{after}"), None);
        }
    }
}
