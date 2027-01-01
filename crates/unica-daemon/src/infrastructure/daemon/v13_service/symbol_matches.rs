//! Evidence for one method name in the selected symbol index.
use super::{
    CancellationToken, CodeIntelligenceContext, CodeIntelligenceRegistry, ProviderDeadline,
    ProviderRole,
};
use serde_json::{json, Map, Value};
use unica_code_intelligence::model::ProviderSearchHit;
use unica_code_intelligence::symbols::SymbolRequestContext;
use unica_metadata::identifier::{is_1c_identifier, is_1c_identifier_part};

use crate::application::v13::view::PREFERRED_PAGE_BYTES;
use std::panic::{catch_unwind, AssertUnwindSafe};

fn classify(
    query: &str,
    kind: Option<&str>,
    symbol: Option<&str>,
    snippet: &str,
    declared: bool,
) -> Option<&'static str> {
    let name = symbol.filter(|name| is_1c_identifier(name))?;
    if !matches!(kind, Some("procedure" | "function")) {
        return None;
    }
    if name.to_lowercase() == query {
        return declared.then_some("definition");
    }
    snippet
        .split(|c| !is_1c_identifier_part(c))
        .any(|token| token.to_lowercase() == query)
        .then_some("reference")
}

pub(super) fn project(
    query: &str,
    hits: &[ProviderSearchHit],
    declarations: &[bool],
    projected: &mut [Map<String, Value>],
) {
    if !is_1c_identifier(query) {
        return;
    }
    let key = query.to_lowercase();
    for ((hit, fields), &declared) in hits.iter().zip(projected).zip(declarations) {
        if let Some(kind) = classify(
            &key,
            hit.kind.as_deref(),
            hit.symbol.as_deref(),
            &hit.snippet,
            declared,
        ) {
            fields.insert("match".into(), json!(kind));
        }
    }
}

fn add_names(names: &mut Vec<String>, prefix: &str, candidates: Vec<String>, limit: usize) {
    // Follow the requested page size. Identifier characters never need
    // JSON escaping, so count the quotes, separator and array brackets.
    let mut bytes = 2 + names.iter().map(|name| name.len() + 3).sum::<usize>();
    for name in candidates {
        if names.len() >= limit {
            break;
        }
        let cost = name.len() + 3;
        if bytes + cost > PREFERRED_PAGE_BYTES || !is_1c_identifier(&name) {
            continue;
        }
        let key = name.to_lowercase();
        if key != prefix
            && key.starts_with(prefix)
            && !names.iter().any(|n| n.to_lowercase() == key)
        {
            bytes += cost;
            names.push(name);
        }
    }
}

pub(super) fn suggestions(
    registry: &CodeIntelligenceRegistry,
    query: &str,
    contexts: impl IntoIterator<Item = CodeIntelligenceContext>,
    limit: usize,
    deadline: ProviderDeadline,
    cancellation: &CancellationToken,
) -> Option<Box<[String]>> {
    if !is_1c_identifier(query) || cancellation.is_cancelled() || deadline.is_elapsed() {
        return None;
    }
    let provider = registry
        .search_providers()
        .find(|p| p.identity().role == ProviderRole::Symbol)?;
    let request = SymbolRequestContext {
        deadline,
        cancellation,
    };
    let mut names = Vec::new();
    let prefix = query.to_lowercase();
    for context in contexts {
        if deadline.is_elapsed() || cancellation.is_cancelled() {
            break;
        }
        // Failure of the optional lookup cannot invalidate an observed zero.
        let candidates = catch_unwind(AssertUnwindSafe(|| {
            provider.symbol_suggestions(query, &context, &request)
        }))
        .unwrap_or_default();
        if deadline.is_elapsed() || cancellation.is_cancelled() {
            break;
        }
        add_names(&mut names, &prefix, candidates, limit);
        if names.len() == limit {
            break;
        }
    }
    (!names.is_empty()).then(|| names.into_boxed_slice())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_named_method_and_a_whole_mention_prove_the_match() {
        assert_eq!(
            classify(
                "цель",
                Some("function"),
                Some("Цель"),
                "Функция Цель()",
                false
            ),
            None
        );
        let classify = |kind, name, text: &str| classify("цель", kind, name, text, true);
        assert_eq!(
            classify(Some("function"), Some("Цель"), ""),
            Some("definition")
        );
        assert_eq!(
            classify(Some("procedure"), Some("Вызов"), "Модуль.ЦЕЛЬ();"),
            Some("reference")
        );
        assert_eq!(
            classify(Some("procedure"), Some("Вызов"), "Цель1 dx_Цель Целька"),
            None
        );
        assert_eq!(classify(Some("procedure"), None, "Цель"), None);
        assert_eq!(classify(None, Some("Цель"), "Цель"), None);
        assert_eq!(classify(Some("module"), Some("Цель"), "Цель"), None);
        assert_eq!(classify(Some("procedure"), Some(""), "Цель"), None);
    }

    #[test]
    fn hints_only_contain_distinct_longer_identifiers_in_provider_order() {
        let mut hints = Vec::new();
        add_names(
            &mut hints,
            "найти",
            vec![
                "Найти".into(),
                "Найти/файл".into(),
                "Найти".repeat(PREFERRED_PAGE_BYTES),
                "НайтиВсе".into(),
                "найтивсе".into(),
                "НеНайти".into(),
                "НайтиДалее".into(),
            ],
            3,
        );
        assert_eq!(json!(hints), json!(["НайтиВсе", "НайтиДалее"]));
        let long = format!("Найти{}", "я".repeat(129));
        add_names(
            &mut hints,
            "найти",
            vec![long.clone(), "НайтиЕщё".into()],
            3,
        );
        assert_eq!(hints.len(), 3);
        assert_eq!(hints[2], long);
    }
}
