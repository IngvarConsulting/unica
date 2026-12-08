//! Ретривал-гейт: golden-запросы задачи #415 против реальной
//! установки платформы. Как и остальные проверки против материалов вендора в
//! этом каталоге, помечен `#[ignore]`: в CI справки нет, и в отчёте очереди
//! гейт виден пропущенным; запуск — в `real_installation`.
//!
//! Гейт закрепляет две вещи разом: recall@5 — каждый запрос замера находит
//! свою страницу в топ-5 своей секции — и бюджет тёплой задержки: после
//! первого (холодного) вызова каждый запрос обязан укладываться в секунду.
//! Замер #415 состоял из восьми запросов. До лексического поиска пять
//! отвечали пустой секцией; они составляют ядро набора. Восьмой запрос —
//! контрольный «Свернуть» — в recall-набор не входит: он проверял
//! относительный порядок внутри легитимно широкой выдачи, а не полноту.

use std::time::{Duration, Instant};

use crate::platform_help::provider::{index_test_lock, PlatformSyntaxHelpProvider};
use crate::platform_help::real_installation::platform_help_dir;
use unica_documentation::model::{
    DocumentationContext, DocumentationProvider, DocumentationSearchRequest, SourceKind,
};

struct GoldenCase {
    query: &'static str,
    /// Фрагмент заголовка ожидаемой страницы: устойчивее пути — заголовок
    /// несёт оба имени API и не зависит от нумерации файлов корпуса.
    expected_title_fragment: &'static str,
}

/// Семь запросов замера #415: точные имена, естественные формулировки,
/// опечатка, английская пара имён. Контрольный «Свернуть» сознательно не
/// перенесён — см. шапку модуля.
const GOLDEN: [GoldenCase; 7] = [
    GoldenCase {
        query: "СтрНайти",
        expected_title_fragment: "СтрНайти (",
    },
    GoldenCase {
        query: "ТаблицаЗначений.Свернуть",
        expected_title_fragment: "ТаблицаЗначений.Свернуть",
    },
    GoldenCase {
        query: "свернуть таблицу значений",
        expected_title_fragment: "ТаблицаЗначений.Свернуть",
    },
    GoldenCase {
        query: "как удалить элемент массива",
        expected_title_fragment: "Массив.Удалить",
    },
    GoldenCase {
        query: "регистр сведений срез последних",
        expected_title_fragment: "СрезПоследних",
    },
    GoldenCase {
        query: "ValueTable GroupBy",
        expected_title_fragment: "ТаблицаЗначений.Свернуть",
    },
    GoldenCase {
        query: "СтрНайтти",
        expected_title_fragment: "СтрНайти (",
    },
];

const WARM_QUERY_BUDGET: Duration = Duration::from_secs(1);

fn request(query: &str) -> DocumentationSearchRequest {
    DocumentationSearchRequest {
        query: query.to_string(),
        source_kinds: vec![SourceKind::PlatformHelp],
        limit: 5,
        language: "ru".to_string(),
    }
}

#[test]
#[ignore = "vendor help: needs UNICA_PLATFORM_HELP_DIR=<1C platform installation>; run scripts/dev/check-platform-catalogs.py"]
fn retrieval_gate_finds_every_golden_query_within_budget() {
    let root = platform_help_dir();
    // Слот индекса общий на процесс: гейт не должен делить его перестройку
    // с синтетическими тестами.
    let _serial = index_test_lock();
    let provider = PlatformSyntaxHelpProvider::new();
    let context = DocumentationContext {
        platform_version: None,
        installation_root: Some(root),
    };
    let cold_started = Instant::now();
    provider.search(&request(GOLDEN[0].query), &context);
    eprintln!(
        "холодное построение индекса и первый запрос: {:?}",
        cold_started.elapsed()
    );

    let mut failures = Vec::new();
    for case in &GOLDEN {
        let started = Instant::now();
        let sections = provider.search(&request(case.query), &context);
        let elapsed = started.elapsed();
        let section = sections
            .iter()
            .find(|section| section.corpus == "syntax-context")
            .expect("секция Синтакс-помощника");
        let found = section
            .hits
            .iter()
            .any(|hit| hit.title.contains(case.expected_title_fragment));
        if !found {
            failures.push(format!(
                "{:?}: {:?} нет в топ-5; выдача: {:?}",
                case.query,
                case.expected_title_fragment,
                section
                    .hits
                    .iter()
                    .map(|hit| hit.title.as_str())
                    .collect::<Vec<_>>()
            ));
        }
        if elapsed > WARM_QUERY_BUDGET {
            failures.push(format!(
                "{:?}: тёплый запрос занял {elapsed:?} при бюджете {WARM_QUERY_BUDGET:?}",
                case.query
            ));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[test]
#[ignore = "vendor help: needs UNICA_PLATFORM_HELP_DIR"]
fn qualified_method_search_preserves_exact_type_lookup() {
    let _serial = index_test_lock();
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
    let _serial = index_test_lock();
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
