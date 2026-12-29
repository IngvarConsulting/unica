//! Completions for the current preprocessor line, including unfinished instructions.

use super::{CompletionEdit, CompletionItem, CompletionKind, CompletionSources, Items};
use std::ops::Range;
use unica_bsl::event_text::standard_region_names;
use unica_source_contract::ScriptVariant;

type Spellings = (&'static str, &'static str);

const INSTRUCTIONS: &[Spellings] = &[
    ("Область", "Region"),
    ("КонецОбласти", "EndRegion"),
    ("Если", "If"),
    ("ИначеЕсли", "ElsIf"),
    ("Иначе", "Else"),
    ("КонецЕсли", "EndIf"),
];

const EXTENSION_INSTRUCTIONS: &[Spellings] = &[
    ("Вставка", "Insert"),
    ("КонецВставки", "EndInsert"),
    ("Удаление", "Delete"),
    ("КонецУдаления", "EndDelete"),
];

const CONDITION_OPERANDS: &[Spellings] = &[
    ("Клиент", "Client"),
    ("НаКлиенте", "AtClient"),
    ("Сервер", "Server"),
    ("НаСервере", "AtServer"),
    ("ВебКлиент", "WebClient"),
    ("ТонкийКлиент", "ThinClient"),
    (
        "ТолстыйКлиентУправляемоеПриложение",
        "ThickClientManagedApplication",
    ),
    (
        "ТолстыйКлиентОбычноеПриложение",
        "ThickClientOrdinaryApplication",
    ),
    ("ВнешнееСоединение", "ExternalConnection"),
    ("МобильныйКлиент", "MobileClient"),
    ("МобильноеПриложениеКлиент", "MobileAppClient"),
    ("МобильноеПриложениеСервер", "MobileAppServer"),
    ("МобильныйАвтономныйСервер", "MobileStandaloneServer"),
    ("Не", "Not"),
];

const CONDITION_OPERATORS: &[Spellings] = &[("И", "And"), ("Или", "Or")];
const THEN: Spellings = ("Тогда", "Then");

pub(super) fn add(
    text: &str,
    offset: usize,
    replaces: &Range<usize>,
    sources: &dyn CompletionSources,
    items: &mut Items,
) -> bool {
    let Some(after_hash) = text[..replaces.start]
        .rsplit(['\r', '\n'])
        .next()
        .and_then(|line| {
            line.trim_start_matches('\u{feff}')
                .trim_start()
                .strip_prefix('#')
        })
    else {
        return false;
    };
    let header = after_hash.trim_start();
    let Some(prefix) = text.get(replaces.start..offset) else {
        return true;
    };
    let prefix = prefix.to_lowercase();
    if header.is_empty() {
        let preferred_english = sources
            .platform_name_preference()
            .is_some_and(|preference| preference.variant() == ScriptVariant::English);
        let instructions = INSTRUCTIONS.iter().chain(
            EXTENSION_INSTRUCTIONS
                .iter()
                .filter(|_| after_hash.is_empty()),
        );
        for &names in instructions {
            for english in [preferred_english, !preferred_english] {
                let name = spelling(names, english);
                if name.to_lowercase().starts_with(&prefix) {
                    items.add(CompletionItem {
                        label: format!("#{name}"),
                        kind: CompletionKind::Keyword,
                        rank: u8::from(english != preferred_english),
                        detail: None,
                        method: None,
                        recommendation: None,
                        edit: Some(CompletionEdit {
                            replaces: replaces.clone(),
                            filter_text: name.to_owned(),
                            new_text: name.to_owned(),
                            snippet_text: None,
                        }),
                    });
                }
            }
        }
        return true;
    }

    let end = header.find(word_separator).unwrap_or(header.len());
    let instruction = header[..end].to_lowercase();
    let arguments = header[end..].trim();
    let english = instruction.is_ascii();
    let mut offer = |names, detail| {
        let name = spelling(names, english);
        if name.to_lowercase().starts_with(&prefix) {
            items.push(name, CompletionKind::Keyword, 0, detail, None);
        }
    };
    match instruction.as_str() {
        "область" | "region" if arguments.is_empty() => {
            for (ru, en, table_prefix) in standard_region_names(sources.caller_role()) {
                let detail = table_prefix.then(|| {
                    if english {
                        "Append the form table name"
                    } else {
                        "Допишите имя таблицы формы"
                    }
                    .to_owned()
                });
                offer((ru, en), detail);
            }
        }
        "если" | "if" | "иначеесли" | "elsif" => {
            let words = condition_words(arguments);
            for &names in words {
                offer(names, None);
            }
            if words == CONDITION_OPERATORS
                && arguments.matches('(').count() == arguments.matches(')').count()
            {
                offer(THEN, None);
            }
        }
        _ => {}
    }
    true
}

fn spelling((ru, en): Spellings, english: bool) -> &'static str {
    if english {
        en
    } else {
        ru
    }
}

fn word_separator(c: char) -> bool {
    !(c.is_alphanumeric() || c == '_')
}

fn condition_words(arguments: &str) -> &'static [Spellings] {
    let lower = arguments.to_lowercase();
    if lower
        .split(word_separator)
        .any(|word| matches!(word, "тогда" | "then"))
    {
        return &[];
    }
    let last = lower.rsplit(word_separator).next().unwrap_or_default();
    if arguments.is_empty()
        || arguments.ends_with('(')
        || matches!(last, "и" | "and" | "или" | "or" | "не" | "not")
    {
        CONDITION_OPERANDS
    } else {
        CONDITION_OPERATORS
    }
}
