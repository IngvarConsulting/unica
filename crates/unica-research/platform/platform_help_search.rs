use std::path::PathBuf;
use unica_documentation::model::{
    DocumentationContext, DocumentationProvider, DocumentationSearchRequest, SourceKind,
};
use unica_documentation_sources::platform_help::provider::PlatformSyntaxHelpProvider;

fn platform_help_dir() -> PathBuf {
    std::env::var_os("UNICA_PLATFORM_HELP_DIR")
        .expect("задайте каталог установки платформы в UNICA_PLATFORM_HELP_DIR")
        .into()
}

fn request(query: &str) -> DocumentationSearchRequest {
    DocumentationSearchRequest {
        query: query.to_string(),
        source_kinds: vec![SourceKind::PlatformHelp],
        limit: 5,
        language: "ru".to_string(),
    }
}

#[test]
#[ignore = "vendor help: needs UNICA_PLATFORM_HELP_DIR"]
fn qualified_method_search_preserves_exact_type_lookup() {
    let provider = PlatformSyntaxHelpProvider::new();
    let context = DocumentationContext {
        platform_version: None,
        installation_root: Some(platform_help_dir()),
    };
    for (query, kind, rank_limit) in [
        ("табли най", "method", 5),
        ("Таблица значений Найти", "method", 1),
        ("ТаблицаЗначений", "type", 1),
        ("Таблица значений", "type", 1),
    ] {
        let sections = provider.search(&request(query), &context);
        let section = sections
            .iter()
            .find(|s| s.corpus == "syntax-context")
            .unwrap();
        let rank = section.hits.iter().position(|hit| {
            hit.kind.as_deref() == Some(kind)
                && if kind == "method" {
                    hit.title.contains("ТаблицаЗначений.Найти (")
                } else {
                    hit.title.split(" (").next() == Some("ТаблицаЗначений")
                }
        });
        assert!(rank.is_some_and(|r| r < rank_limit), "{query}: {rank:?}");
    }
}

#[test]
#[ignore = "vendor help: needs UNICA_PLATFORM_HELP_DIR"]
fn document_copy_matches_owner_word_in_either_order() {
    let provider = PlatformSyntaxHelpProvider::new();
    let context = DocumentationContext {
        platform_version: None,
        installation_root: Some(platform_help_dir()),
    };
    for query in [
        "объ скоп",
        "скопи объект",
        "объект скопировать",
        "скопировать объект",
    ] {
        let sections = provider.search(&request(query), &context);
        let hits = &sections
            .iter()
            .find(|s| s.corpus == "syntax-context")
            .unwrap()
            .hits;
        assert!(
            hits.iter().any(|h| h
                .title
                .starts_with("ДокументОбъект.<Имя документа>.Скопировать (")),
            "{query}"
        );
    }
}
