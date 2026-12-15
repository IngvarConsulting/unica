use super::*;
use std::sync::Mutex;
use std::time::Duration;
use unica_work_control::provider_deadline::ProviderDeadline;

const MODULE_AT: &str = "main:Catalog.Валюты.Module.Manager";
const MODULE_PATH: &str = "Catalogs/Валюты/Ext/ManagerModule.bsl";
const COMMON_AT: &str = "main:CommonModule.Общий";
const COMMON_PATH: &str = "CommonModules/Общий/Ext/Module.bsl";
const COMMON_TEXT: &str = "Процедура Сделать(Значение) Экспорт\nКонецПроцедуры\n\nПроцедура Служебная()\nКонецПроцедуры\n";

const TEXT: &str = "Процедура Вызов(Параметр) Экспорт\n\tРезультат = Ф(Параметр);\n\tСсылка = Справочники.Валюты.ПустаяСсылка();\n\tОбщий.Сделать(Ссылка);\n\tВнешний.Метод(Ссылка.Код);\n\tЗапрос.Выполнить().Выбрать();\nКонецПроцедуры\n\nФункция Ф(А)\n\tВозврат А;\nКонецФункции\n";

struct Environment;

impl SymbolEnvironment for Environment {
    fn module_address(&self, path: &str) -> Option<String> {
        match path {
            MODULE_PATH => Some(MODULE_AT.to_string()),
            COMMON_PATH => Some(COMMON_AT.to_string()),
            "CommonModules/Внешний/Ext/Module.bsl" => {
                Some("main:CommonModule.Внешний".to_string())
            }
            CALLER_PATH => Some(CALLER_AT.to_string()),
            _ => None,
        }
    }

    fn metadata_address(&self, kind: &str, object: &str, member: Option<&str>) -> Option<String> {
        match (kind, object, member) {
            ("Catalog", "Валюты", None) => Some("main:Catalog.Валюты".to_string()),
            ("CommonModule", "Общий", None) => Some(COMMON_AT.to_string()),
            _ => None,
        }
    }

    fn module_text(&self, at: &str) -> Option<String> {
        (at == COMMON_AT).then(|| COMMON_TEXT.to_string())
    }

    fn module_owner(&self, at: &str) -> ModuleOwner {
        match at {
            COMMON_AT => ModuleOwner::Common {
                name: "Общий".to_string(),
                global: false,
            },
            MODULE_AT => ModuleOwner::Manager {
                kind: "Catalog".to_string(),
                object: "Валюты".to_string(),
            },
            _ => ModuleOwner::Other,
        }
    }

    fn module_source(&self, path: &str) -> Option<String> {
        match path {
            COMMON_PATH => Some(COMMON_TEXT.to_string()),
            MODULE_PATH => Some(TEXT.to_string()),
            CALLER_PATH => Some(CALLER_TEXT.to_string()),
            _ => None,
        }
    }
}

const CALLER_AT: &str = "main:Document.Заказ.Module.Object";
const CALLER_PATH: &str = "Documents/Заказ/Ext/ObjectModule.bsl";
/// Another module naming the common module's export, the catalog and the
/// manager's export, each in another letter case; plus an unrelated name.
const CALLER_TEXT: &str = "Процедура П() Экспорт\n\tОБЩИЙ.сделать(1);\n\tВ = справочники.ВАЛЮТЫ.вызов(2);\n\tСделать = 3;\nКонецПроцедуры\n";

/// The name index, ready or still being built.
struct Names(Option<Vec<(&'static str, &'static [&'static str])>>);

impl NameLookup for Names {
    fn modules_naming(&self, name: &str) -> Option<NamedModules> {
        let entries = self.0.as_ref()?;
        Some(NamedModules {
            paths: entries
                .iter()
                .filter(|(_, names)| names.iter().any(|known| same_name(known, name)))
                .map(|(path, _)| path.to_string())
                .collect(),
            complete: true,
        })
    }
}

fn range(line: usize, start: usize, end: usize) -> SymbolRange {
    SymbolRange {
        start: SymbolPosition {
            line,
            column: start,
        },
        end: SymbolPosition { line, column: end },
    }
}

/// A provider that is not `bsl-analyzer`: the service must accept it as is.
#[derive(Default)]
struct StubProvider {
    queries: Mutex<Vec<SymbolQuery>>,
    manager_definition: Option<ProviderPlace>,
}

impl SymbolProvider for StubProvider {
    fn symbol(
        &self,
        query: &SymbolQuery,
        _context: &SymbolRequestContext<'_>,
    ) -> Result<Option<ProviderSymbol>, ProviderFailure> {
        self.queries.lock().unwrap().push(query.clone());
        Ok(Some(ProviderSymbol {
            name: "Метод".to_string(),
            kind: SymbolKind::Method,
            signature: Some("Процедура Метод(Значение) Экспорт".to_string()),
            return_type: None,
            definitions: vec![
                ProviderPlace::Code {
                    path: "CommonModules/Внешний/Ext/Module.bsl".to_string(),
                    range: range(4, 10, 15),
                },
                ProviderPlace::Code {
                    path: "Outside/Unknown.bsl".to_string(),
                    range: range(0, 0, 1),
                },
            ]
            .into_iter()
            .chain(self.manager_definition.clone())
            .collect(),
            complete: true,
        }))
    }

    fn references(
        &self,
        query: &SymbolQuery,
        _context: &SymbolRequestContext<'_>,
    ) -> Result<ProviderPlaces, ProviderFailure> {
        self.queries.lock().unwrap().push(query.clone());
        Ok(ProviderPlaces {
            places: vec![
                ProviderPlace::Code {
                    path: COMMON_PATH.to_string(),
                    range: range(7, 1, 2),
                },
                ProviderPlace::Code {
                    path: MODULE_PATH.to_string(),
                    range: range(3, 7, 14),
                },
            ],
            complete: true,
        })
    }

    fn calls(
        &self,
        query: &SymbolQuery,
        _direction: CallDirection,
        _context: &SymbolRequestContext<'_>,
    ) -> Result<ProviderPlaces, ProviderFailure> {
        self.queries.lock().unwrap().push(query.clone());
        Ok(ProviderPlaces {
            places: vec![
                ProviderPlace::Code {
                    path: COMMON_PATH.to_string(),
                    range: range(0, 10, 17),
                },
                ProviderPlace::Code {
                    path: MODULE_PATH.to_string(),
                    range: range(0, 10, 15),
                },
            ],
            complete: false,
        })
    }
}

fn document<'a>(text: &'a str, saved: &'a str) -> SymbolDocument<'a> {
    SymbolDocument {
        at: MODULE_AT,
        path: MODULE_PATH,
        text,
        saved,
    }
}

fn position_of(text: &str, needle: &str, shift: usize) -> SymbolPosition {
    let start = text.find(needle).unwrap_or_else(|| panic!("{needle}"));
    let offset = start
        + text[start..]
            .chars()
            .take(shift)
            .map(char::len_utf8)
            .sum::<usize>();
    let (line, column) = LineIndex::new(text).position(offset);
    SymbolPosition { line, column }
}

fn with_context<T>(run: impl FnOnce(&SymbolRequestContext<'_>) -> T) -> T {
    let cancellation = CancellationToken::new();
    run(&SymbolRequestContext {
        deadline: ProviderDeadline::from_budget(Duration::from_secs(30)),
        cancellation: &cancellation,
    })
}

fn addresses(answer: &SymbolAnswer<Vec<SymbolLocation>>) -> Vec<&str> {
    answer
        .value
        .iter()
        .map(|location| location.at.as_str())
        .collect()
}

#[test]
fn module_names_are_answered_from_its_own_text_without_a_provider() {
    let environment = Environment;
    let service = SymbolService::new(None, &environment);
    with_context(|context| {
        let call = position_of(TEXT, "Ф(Параметр)", 0);
        let definition = service.definition(&document(TEXT, TEXT), call, context);
        assert!(definition.complete, "{definition:?}");
        assert_eq!(
            definition.value,
            [SymbolLocation {
                at: MODULE_AT.to_string(),
                range: Some(range(8, 8, 9)),
            }]
        );

        let parameter = position_of(TEXT, "Параметр);", 0);
        let references = service.references(&document(TEXT, TEXT), parameter, context);
        assert!(references.complete);
        assert_eq!(references.value.len(), 2);

        let hover = service.hover(&document(TEXT, TEXT), parameter, context);
        assert_eq!(hover.value.as_ref().unwrap().kind, SymbolKind::Parameter);

        // A method no other module sees is answered by the module alone.
        let method = service.references(&document(TEXT, TEXT), call, context);
        assert_eq!(method.value.len(), 2);
        assert!(method.complete);

        // An exported one is visible elsewhere, and there is no name index.
        let exported = service.references(
            &document(TEXT, TEXT),
            position_of(TEXT, "Вызов(", 0),
            context,
        );
        assert_eq!(exported.reasons, [Incompleteness::OtherModules]);
    });
}

#[test]
fn metadata_and_common_module_names_resolve_to_unica_nodes() {
    let environment = Environment;
    let provider = StubProvider::default();
    let service = SymbolService::new(Some(&provider), &environment);
    let edited = format!("{TEXT}\n");
    with_context(|context| {
        let catalog = service.definition(
            &document(TEXT, TEXT),
            position_of(TEXT, "Валюты.ПустаяСсылка", 1),
            context,
        );
        assert!(catalog.complete);
        assert_eq!(
            catalog.value,
            [SymbolLocation {
                at: "main:Catalog.Валюты".to_string(),
                range: None,
            }]
        );

        let common = service.definition(
            &document(&edited, TEXT),
            position_of(&edited, "Сделать(Ссылка)", 2),
            context,
        );
        assert!(common.complete, "{common:?}");
        assert_eq!(
            common.value,
            [SymbolLocation {
                at: COMMON_AT.to_string(),
                range: Some(range(0, 10, 17)),
            }]
        );
    });
    assert!(
        provider.queries.lock().unwrap().is_empty(),
        "names Unica resolves never reach the provider"
    );
}

/// rule: INV.LSP.PROVIDER-HIDDEN
#[test]
fn a_saved_module_asks_by_position_and_an_edited_one_by_saved_declaration_or_name() {
    let environment = Environment;
    let provider = StubProvider::default();
    let service = SymbolService::new(Some(&provider), &environment);
    let position = position_of(TEXT, "Метод(", 1);
    let edited = format!("// правка\n{TEXT}");
    with_context(|context| {
        let saved = service.definition(&document(TEXT, TEXT), position, context);
        assert_eq!(
            saved.value,
            [SymbolLocation {
                at: "main:CommonModule.Внешний".to_string(),
                range: Some(range(4, 10, 15)),
            }]
        );
        assert_eq!(saved.reasons, [Incompleteness::Unaddressable(1)]);

        let unknown = service.hover(
            &document(&edited, TEXT),
            position_of(&edited, "Метод(", 1),
            context,
        );
        let info = unknown.value.as_ref().unwrap();
        assert_eq!(
            info.signature.as_deref(),
            Some("Процедура Метод(Значение) Экспорт")
        );
        assert!(unknown.reasons.contains(&Incompleteness::Stale));

        // The module's own method is asked where the saved text declares it,
        // never by its bare name, which another module may share.
        let own = service.calls(
            &document(&edited, TEXT),
            position_of(&edited, "Ф(А)", 0),
            CallDirection::Incoming,
            context,
        );
        assert!(own.reasons.contains(&Incompleteness::Stale));
    });
    let queries = provider.queries.lock().unwrap();
    assert_eq!(
        queries[..2],
        [
            SymbolQuery::At {
                path: MODULE_PATH.to_string(),
                position,
            },
            SymbolQuery::Named {
                name: "Внешний.Метод".to_string(),
                path: MODULE_PATH.to_string(),
            },
        ]
    );
    assert_eq!(
        queries[2],
        SymbolQuery::At {
            path: MODULE_PATH.to_string(),
            position: position_of(TEXT, "Ф(А)", 0),
        }
    );
}

#[test]
fn an_edited_buffer_asks_unica_resolved_names_by_name_and_marks_new_ones_stale() {
    let environment = Environment;
    let provider = StubProvider::default();
    let service = SymbolService::new(Some(&provider), &environment);
    let edited = format!("{TEXT}\nПроцедура Новая()\n\tНовая();\nКонецПроцедуры\n");
    with_context(|context| {
        let common = service.calls(
            &document(&edited, TEXT),
            position_of(&edited, "Сделать(Ссылка)", 2),
            CallDirection::Incoming,
            context,
        );
        assert!(!common.complete);
        assert!(common.reasons.contains(&Incompleteness::Stale));
        assert!(!common.value.is_empty(), "{common:?}");

        // The saved text has never seen this method: the buffer alone answers.
        let new = service.calls(
            &document(&edited, TEXT),
            position_of(&edited, "Новая();", 0),
            CallDirection::Incoming,
            context,
        );
        assert_eq!(new.reasons, [Incompleteness::Stale]);
    });
    assert_eq!(
        *provider.queries.lock().unwrap(),
        [SymbolQuery::Named {
            name: "Общий.Сделать".to_string(),
            path: MODULE_PATH.to_string(),
        }]
    );
}

/// References are this module's places only: the walk over the whole
/// configuration is never started by an editor request. Calls join the
/// provider's places to the module's own.
#[test]
fn references_stay_in_the_module_and_calls_join_the_provider() {
    let environment = Environment;
    let provider = StubProvider::default();
    let service = SymbolService::new(Some(&provider), &environment);
    with_context(|context| {
        let external = service.references(
            &document(TEXT, TEXT),
            position_of(TEXT, "Метод(", 1),
            context,
        );
        assert!(external.value.is_empty());
        assert_eq!(external.reasons, [Incompleteness::OtherModules]);

        let own = service.references(&document(TEXT, TEXT), position_of(TEXT, "Ф(А)", 0), context);
        assert_eq!(addresses(&own), [MODULE_AT, MODULE_AT]);
        assert!(own.complete, "a method no other module sees");

        let common = service.references(
            &document(TEXT, TEXT),
            position_of(TEXT, "Сделать(Ссылка)", 2),
            context,
        );
        assert_eq!(common.reasons, [Incompleteness::OtherModules]);
    });
    assert!(
        provider.queries.lock().unwrap().is_empty(),
        "references never reach the provider"
    );
    with_context(|context| {
        let outgoing = service.calls(
            &document(TEXT, TEXT),
            position_of(TEXT, "Вызов(", 0),
            CallDirection::Outgoing,
            context,
        );
        assert_eq!(addresses(&outgoing), [MODULE_AT, COMMON_AT]);
        assert_eq!(outgoing.reasons, [Incompleteness::Capped]);

        let incoming = service.calls(
            &document(TEXT, TEXT),
            position_of(TEXT, "Ф(А)", 0),
            CallDirection::Incoming,
            context,
        );
        assert_eq!(
            incoming.value[0],
            SymbolLocation {
                at: MODULE_AT.to_string(),
                range: Some(range(0, 10, 15)),
            }
        );
    });
}

#[test]
fn a_saved_provider_range_cannot_restore_a_removed_manager_export() {
    let provider = StubProvider {
        manager_definition: Some(ProviderPlace::Code {
            path: MODULE_PATH.into(),
            range: range(4, 8, 19),
        }),
        ..StubProvider::default()
    };
    let caller = document(TEXT, TEXT);
    let service = SymbolService::new(Some(&provider), &Environment);
    with_context(|context| {
        let answer = service.definition_with_modules(
            &caller,
            position_of(TEXT, "ПустаяСсылка", 1),
            context,
            &|module| {
                assert!(matches!(
                    module,
                    DefinitionModule::Manager {
                        kind: "Catalog",
                        object: "Валюты"
                    }
                ));
                Ok(Some((MODULE_AT.into(), String::new())))
            },
        );
        assert_eq!(addresses(&answer), ["main:CommonModule.Внешний"]);
        assert_eq!(answer.reasons, [Incompleteness::Unaddressable(1)]);
    });
}

#[test]
fn a_name_in_a_call_chain_and_an_unknown_catalog_go_to_the_provider() {
    let environment = Environment;
    let provider = StubProvider::default();
    let service = SymbolService::new(Some(&provider), &environment);
    let text = TEXT.replace("Справочники.Валюты", "Справочники.Пропавшие");
    with_context(|context| {
        let chained = service.hover(
            &document(TEXT, TEXT),
            position_of(TEXT, "Выбрать", 1),
            context,
        );
        assert!(
            chained.value.is_some(),
            "the provider is asked: {chained:?}"
        );
        let unknown = service.definition(
            &document(&text, &text),
            position_of(&text, "Пропавшие", 1),
            context,
        );
        assert!(
            !unknown.value.is_empty(),
            "the provider is asked: {unknown:?}"
        );
    });
    assert_eq!(provider.queries.lock().unwrap().len(), 2);
}

/// rule: INV.LSP.PROVIDER-HIDDEN
#[test]
fn an_answer_names_no_provider_and_a_failed_provider_is_a_unica_reason() {
    struct Failing;
    impl SymbolProvider for Failing {
        fn symbol(
            &self,
            _: &SymbolQuery,
            _: &SymbolRequestContext<'_>,
        ) -> Result<Option<ProviderSymbol>, ProviderFailure> {
            Err(ProviderFailure::Unavailable)
        }
        fn references(
            &self,
            _: &SymbolQuery,
            _: &SymbolRequestContext<'_>,
        ) -> Result<ProviderPlaces, ProviderFailure> {
            Err(ProviderFailure::Unavailable)
        }
        fn calls(
            &self,
            _: &SymbolQuery,
            _: CallDirection,
            _: &SymbolRequestContext<'_>,
        ) -> Result<ProviderPlaces, ProviderFailure> {
            Err(ProviderFailure::Unavailable)
        }
    }
    let environment = Environment;
    let failing = Failing;
    let service = SymbolService::new(Some(&failing), &environment);
    let answer = with_context(|context| {
        service.definition(
            &document(TEXT, TEXT),
            position_of(TEXT, "Метод(", 1),
            context,
        )
    });
    assert!(answer.value.is_empty());
    assert_eq!(answer.reasons, [Incompleteness::ProviderUnavailable]);

    let provider = StubProvider::default();
    let service = SymbolService::new(Some(&provider), &environment);
    let answer = with_context(|context| {
        service.hover(
            &document(TEXT, TEXT),
            position_of(TEXT, "Метод(", 1),
            context,
        )
    });
    let wire = serde_json::to_string(&answer).unwrap();
    assert!(!wire.contains(".bsl"), "a file path leaked: {wire}");
    assert_eq!(
        serde_json::to_value(Incompleteness::Unaddressable(2)).unwrap(),
        serde_json::json!({"kind": "unaddressable", "count": 2})
    );
}

fn caller_document() -> SymbolDocument<'static> {
    SymbolDocument {
        at: CALLER_AT,
        path: CALLER_PATH,
        text: CALLER_TEXT,
        saved: CALLER_TEXT,
    }
}

#[test]
fn external_call_finds_plain_calls_inside_the_resolved_export_module() {
    let target = "dep:CommonModule.Библиотека";
    let body = "Процедура F() Экспорт\n    F();\nКонецПроцедуры";
    let caller = "Процедура Вызов()\n    Библиотека.F();\nКонецПроцедуры";
    let read = |_: &str, _: DefinitionModule<'_>| Ok(Some((target.to_owned(), body.to_owned())));
    let service = SymbolService::new(None, &Environment);
    let buffers = [(target.to_owned(), body.to_owned())];
    with_context(|context| {
        for include in [false, true] {
            let found = service.references_with_buffers(
                &document(caller, caller),
                position_of(caller, "F();", 0),
                context,
                &buffers,
                include,
                Some(&read),
            );
            let mut expected = vec![];
            if include {
                expected.push(SymbolLocation {
                    at: target.into(),
                    range: Some(range(0, 10, 11)),
                });
            }
            expected.push(SymbolLocation {
                at: target.into(),
                range: Some(range(1, 4, 5)),
            });
            expected.push(SymbolLocation {
                at: MODULE_AT.into(),
                range: Some(range(1, 15, 16)),
            });
            assert_eq!(found.value, expected);
        }
    });
}

#[test]
fn open_modules_replace_saved_candidates_and_contribute_unindexed_uses() {
    let names = Names(Some(vec![(CALLER_PATH, &["Сделать", "Общий"])]));
    let common = SymbolDocument {
        at: COMMON_AT,
        path: COMMON_PATH,
        text: COMMON_TEXT,
        saved: COMMON_TEXT,
    };
    let buffers = [
        (CALLER_AT.to_string(), String::new()),
        (MODULE_AT.to_string(), TEXT.to_string()),
        ("ext:CommonModule.Потребитель".into(), TEXT.to_string()),
        ("other:CommonModule.Потребитель".into(), TEXT.to_string()),
    ];
    let read = |caller: &str, _: DefinitionModule<'_>| {
        let at = if caller.starts_with("other:") {
            "other:CommonModule.Общий"
        } else {
            COMMON_AT
        };
        Ok(Some((at.to_owned(), COMMON_TEXT.to_owned())))
    };
    for index in [&names, &Names(None)] {
        let service = SymbolService::new(None, &Environment).with_names(index);
        with_context(|context| {
            let found = service.references_with_buffers(
                &common,
                position_of(COMMON_TEXT, "Сделать", 0),
                context,
                &buffers,
                false,
                Some(&read),
            );
            assert_eq!(
                addresses(&found),
                [MODULE_AT, "ext:CommonModule.Потребитель"]
            );
        });
    }
}

/// Other modules' uses come from the modules the name index lists,
/// each parsed and its paths resolved, in any letter case; until the index is
/// built the answer is the module's own places, marked not indexed.
#[test]
fn references_in_other_modules_come_from_the_name_index() {
    let environment = Environment;
    let names = Names(Some(vec![
        (
            CALLER_PATH,
            &["Общий", "Сделать", "Справочники", "Валюты", "Вызов", "П"],
        ),
        (
            MODULE_PATH,
            &["Общий", "Сделать", "Справочники", "Валюты", "Вызов", "Ф"],
        ),
        (COMMON_PATH, &["Сделать", "Служебная"]),
    ]));
    let service = SymbolService::new(None, &environment).with_names(&names);
    let common = SymbolDocument {
        at: COMMON_AT,
        path: COMMON_PATH,
        text: COMMON_TEXT,
        saved: COMMON_TEXT,
    };
    with_context(|context| {
        let export = service.references(&common, position_of(COMMON_TEXT, "Сделать", 0), context);
        assert!(export.complete, "{export:?}");
        let mut found = addresses(&export);
        found.sort_unstable();
        let mut expected = [MODULE_AT, CALLER_AT, COMMON_AT];
        expected.sort_unstable();
        // The declaration, `ОБЩИЙ.сделать` and `Общий.Сделать`; the
        // caller's own variable `Сделать` is not the export.
        assert_eq!(found, expected);
        assert_eq!(export.value.len(), 3);

        let catalog = service.references(
            &document(TEXT, TEXT),
            position_of(TEXT, "Валюты.ПустаяСсылка", 1),
            context,
        );
        assert!(catalog.complete);
        assert_eq!(addresses(&catalog), [MODULE_AT, CALLER_AT]);

        // The manager's export is also reached through a variable holding
        // the manager: those uses are not found.
        let manager = service.references(
            &document(TEXT, TEXT),
            position_of(TEXT, "Вызов(", 0),
            context,
        );
        assert_eq!(addresses(&manager), [MODULE_AT, CALLER_AT]);
        assert_eq!(manager.reasons, [Incompleteness::UntypedReferences]);

        // An object module's export is reached through objects only.
        let object = service.references(
            &caller_document(),
            position_of(CALLER_TEXT, "П(", 0),
            context,
        );
        assert_eq!(object.reasons, [Incompleteness::UntypedReferences]);
    });

    let building = Names(None);
    let service = SymbolService::new(None, &environment).with_names(&building);
    let answer = with_context(|context| {
        service.references(&common, position_of(COMMON_TEXT, "Сделать", 0), context)
    });
    assert_eq!(addresses(&answer), [COMMON_AT]);
    assert_eq!(answer.reasons, [Incompleteness::NamesNotIndexed]);
}
