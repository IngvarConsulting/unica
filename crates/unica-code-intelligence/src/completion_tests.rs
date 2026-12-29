use super::*;

struct FixtureSources {
    platform: Vec<PlatformMember>,
    catalog: Option<PlatformCatalog>,
    preference: Option<PlatformNamePreference>,
    language: Option<ScriptVariant>,
    stale: bool,
    form: bool,
    role: Option<ModuleRole>,
    owner_kind: Option<unica_address::address::NodeKind>,
    common: Option<CommonModuleProperties>,
}

impl CompletionSources for FixtureSources {
    fn platform_members(&self) -> &[PlatformMember] {
        &self.platform
    }

    fn platform_name_preference(&self) -> Option<PlatformNamePreference> {
        self.preference
    }

    fn display_language(&self) -> Option<ScriptVariant> {
        self.language
    }

    fn platform_catalog(&self) -> Option<&PlatformCatalog> {
        self.catalog.as_ref()
    }

    fn metadata_names(&self, kind: &str) -> Vec<String> {
        match kind {
            "CommonModule" => [
                "ОбщМод",
                "Factory",
                "Records",
                "Checks",
                "Selection",
                "ЮТест",
                "ЮТУтверждения",
            ]
            .map(str::to_owned)
            .to_vec(),
            "Catalog" => ["Банки", "Валюты", "Номенклатура"]
                .map(str::to_owned)
                .to_vec(),
            "Document" => vec!["Заказ".to_owned()],
            _ => Vec::new(),
        }
    }

    fn manager_module_text(&self, kind: &str, name: &str) -> Option<String> {
        (kind == "Catalog" && name == "Номенклатура").then(|| {
            "Функция Проверить() Экспорт\nКонецФункции\nПроцедура Скрытая()\nКонецПроцедуры".into()
        })
    }

    fn common_module_text(&self, name: &str) -> Option<String> {
        let fixture = match name {
            "ЮТест" => Some(
                "// Возвращаемое значение:
//  CommonModule.ЮТУтверждения - методы проверок.
Функция ОжидаетЧто(Значение) Экспорт
КонецФункции",
            ),
            "ЮТУтверждения" => Some(
                "Функция Больше(Значение) Экспорт
КонецФункции
Функция БольшеИлиРавно(Значение) Экспорт
КонецФункции",
            ),
            "Records" => Some(
                r#"// Returns:
//    Structure:
//     * Nested - see Details
Function Build() Export
EndFunction

// Returns:
//    Structure:
//     * Remote - String - from the declaring module
Function Details()
EndFunction"#,
            ),
            "Factory" => Some(
                "Function Start(Value) Export
Return Checks.Begin(Value);
EndFunction
Function Unknown(Flag) Export
If Flag Then
Return Checks;
EndIf;
Return Selection;
EndFunction",
            ),
            "Checks" => Some(
                "// Returns:
// CommonModule.Checks - fluent context.
Function Begin(Value) Export
Return Checks;
EndFunction
Function Field(Name) Export
Return Selection;
EndFunction
Procedure Stop() Export
EndProcedure",
            ),
            "Selection" => Some(
                "Function Equal(Expected) Export
Return Selection;
EndFunction
Function Whole() Export
Return Checks;
EndFunction",
            ),
            _ => None,
        };
        if let Some(fixture) = fixture {
            return Some(fixture.to_owned());
        }
        (name == "ОбщМод").then(|| {
            "// Описание метода.\nПроцедура Метод(Первый) Экспорт\nКонецПроцедуры\nПроцедура Скрытый()\nКонецПроцедуры\n"
                .to_owned()
        })
    }

    fn object_members(&self, kind: &str, name: &str) -> Option<ObjectMembers> {
        let attribute = match (kind, name) {
            ("Catalog", "Банки") => Some("КодДляПриёмки"),
            ("Document", "Заказ") => Some("КодДокумента"),
            _ => None,
        };
        if let Some(attribute) = attribute {
            return Some(ObjectMembers {
                attribute_types: Default::default(),
                tabular_column_types: Default::default(),
                attributes: vec![attribute.to_owned()],
                tabular_sections: Vec::new(),
            });
        }
        (kind == "Catalog" && name == "Номенклатура").then(|| ObjectMembers {
            attribute_types: Default::default(),
            tabular_column_types: Default::default(),
            attributes: vec!["Артикул".to_owned()],
            tabular_sections: vec![(
                "Штрихкоды".to_owned(),
                vec!["Штрихкод".to_owned(), "Упаковка".to_owned()],
            )],
        })
    }

    fn form_table_row(&self, table: &str) -> Option<FormTableRow> {
        let type_name = match table {
            "Tree" => "FormDataTreeItem",
            "Grid" => "FormDataCollectionItem",
            _ => return None,
        };
        self.form.then(|| FormTableRow {
            type_name,
            fields: vec![FormRowField {
                name: "Caption".into(),
                alias: None,
                type_name: Some("String".into()),
            }],
        })
    }

    fn caller_role(&self) -> Option<ModuleRole> {
        self.role
    }

    fn caller_owner_kind(&self) -> Option<unica_address::address::NodeKind> {
        self.owner_kind
    }

    fn caller_common_module(&self) -> Option<String> {
        self.common.as_ref().map(|_| "ОбщМод".into())
    }

    fn common_module_properties(&self, _: &str) -> Option<CommonModuleProperties> {
        self.common.clone()
    }

    fn caller_manager_owner(&self) -> Option<ModuleOwner> {
        (self.role == Some(ModuleRole::Manager))
            .then(|| self.module_owner())
            .flatten()
    }

    fn module_owner(&self) -> Option<ModuleOwner> {
        Some(ModuleOwner {
            kind: "Catalog".to_owned(),
            name: "Номенклатура".to_owned(),
            form: self.form,
        })
    }

    fn cancelled(&self) -> bool {
        self.stale
    }
}

const OBJECT_MODULE: &str = "Перем МодульнаяПеременная;

// Пересчитывает строки.
Процедура Пересчитать(Режим) Экспорт
\tПерем Сумма;
\tЭлемент = Справочники.Номенклатура.СоздатьЭлемент();
\tДля Каждого Строка Из ЭтотОбъект.Штрихкоды Цикл
\t\tСтрока.
\tКонецЦикла;
\tЭлемент.
\tСправочники.Ном
\tОбщМод.
\tЭтотОбъект.
\tСу // Сумма
\tСу
КонецПроцедуры
";

fn sources() -> FixtureSources {
    FixtureSources {
        platform: vec![PlatformMember {
            description: None,
            english_name: None,
            name: "Сообщить".to_owned(),
            method: true,
            parameters: vec!["ТекстСообщения".to_owned(), "Статус".to_owned()],
        }],
        catalog: None,
        preference: None,
        language: None,
        stale: false,
        form: false,
        role: None,
        owner_kind: None,
        common: None,
    }
}

fn after(text: &str, needle: &str) -> usize {
    text.find(needle).unwrap() + needle.len()
}

fn labels(completion: &Completion) -> Vec<&str> {
    completion
        .items
        .iter()
        .map(|item| item.label.as_str())
        .collect()
}

#[test]
fn completion_recognizes_the_preprocessor_line_before_offering_code_symbols() {
    let sources = sources();
    for (marked, expected, replacement) in [
        ("\u{feff}\t#Об¦ла\r\n", "#Область", "Обла"),
        ("  # EndR¦", "#EndRegion", "EndR"),
        ("#ИначеЕ¦", "#ИначеЕсли", "ИначеЕ"),
        ("#Если Клиент И Тон¦", "ТонкийКлиент", "Тон"),
        ("#If (Client)Or Se¦", "Server", "Se"),
        ("#If (Client Or Server) Th¦", "Then", "Th"),
        ("#EndIns¦", "#EndInsert", "EndIns"),
    ] {
        let offset = marked.find('¦').unwrap();
        let text = marked.replace('¦', "");
        let result = completion(&text, offset, &sources).unwrap();
        assert_eq!(labels(&result), [expected], "{marked}");
        assert_eq!(&text[result.replaces.clone()], replacement, "{marked}");
        if let Some(directive) = expected.strip_prefix('#') {
            let edit = result.items[0].edit.as_ref().unwrap();
            assert_eq!(edit.replaces, result.replaces);
            assert_eq!(edit.new_text, directive);
        }
    }
    for marked in ["// #Об¦", "А = \"#Об¦\";", "А = \"Строка\n|#Об¦\";"] {
        let offset = marked.find('¦').unwrap();
        assert!(completion(&marked.replace('¦', ""), offset, &sources).is_none());
    }
    let after_condition = "#Если Сервер Тогда ";
    assert!(completion(after_condition, after_condition.len(), &sources)
        .unwrap()
        .items
        .is_empty());
    assert!(completion("# Вст", "# Вст".len(), &sources)
        .unwrap()
        .items
        .is_empty());
    let empty = completion("#", 1, &sources).unwrap();
    assert!(labels(&empty).contains(&"#Область"));
    assert!(labels(&empty).contains(&"#Region"));
}

#[test]
fn region_completion_uses_standard_names_for_the_module_and_directive_language() {
    let object = FixtureSources {
        role: Some(ModuleRole::Object),
        ..sources()
    };
    let form = FixtureSources {
        role: Some(ModuleRole::Form),
        ..sources()
    };
    for (text, sources, expected) in [
        ("#Область Прог", &object, "ПрограммныйИнтерфейс"),
        ("#Region Even", &object, "EventHandlers"),
        (
            "#Область ОбработчикиСобытийФ",
            &form,
            "ОбработчикиСобытийФормы",
        ),
        ("#Region FormEvent", &form, "FormEventHandlers"),
    ] {
        let result = completion(text, text.len(), sources).unwrap();
        assert_eq!(labels(&result), [expected], "{text}");
    }
    let text = "#Область Пользовательская // Прог";
    assert!(completion(text, text.len(), &object).is_none());

    let table_region = "#Region FormTable";
    let result = completion(table_region, table_region.len(), &form).unwrap();
    assert_eq!(labels(&result), ["FormTableItemsEventHandlers"]);
    assert_eq!(
        result.items[0].detail.as_deref(),
        Some("Append the form table name")
    );

    let session = FixtureSources {
        role: Some(ModuleRole::Session),
        ..sources()
    };
    let text = "#Region Var";
    assert!(completion(text, text.len(), &session)
        .unwrap()
        .items
        .is_empty());
}

#[test]
fn completion_offers_function_end_at_the_unfinished_statement() {
    for (text, keyword) in [
        ("Функция Пример() Экспорт\nКонец", "КонецФункции"),
        ("Function Example() Export\n  enD", "EndFunction"),
    ] {
        let result = completion(text, text.len(), &sources()).unwrap();
        assert!(labels(&result).contains(&keyword));
        assert_eq!(result.replaces.end, text.len());
    }
    let text = "Функция Пример()\n  коНЕцОкончание";
    let result = completion(text, after(text, "коНЕц"), &sources()).unwrap();
    assert!(result.items.iter().any(|item| {
        item.label == "КонецФункции" && item.kind == CompletionKind::Keyword
    }));
    assert_eq!(&text[result.replaces], "коНЕцОкончание");
    for text in [
        "Процедура Пример()\nКонец",
        "Функция Пример()\nЗначение = Конец",
        "Функция Пример()\nОбъект.Конец",
        "Функция Пример()\nКонецФункции\nКонец",
    ] {
        let result = completion(text, text.len(), &sources()).unwrap();
        assert!(!labels(&result).contains(&"КонецФункции"));
    }
}

#[test]
fn function_end_edit_uses_the_declaration_indent() {
    for (header, typed, keyword, expected_line) in [
        (
            "Функция Пример()",
            "\tКонец",
            "КонецФункции",
            "КонецФункции",
        ),
        (
            "  Function Example()",
            "End",
            "EndFunction",
            "  EndFunction",
        ),
        (
            "&НаКлиенте\r\n \tФункция Пример()",
            "    Конец",
            "КонецФункции",
            " \tКонецФункции",
        ),
        (
            "\tFunction Example()",
            "\tEnd",
            "EndFunction",
            "\tEndFunction",
        ),
    ] {
        let mut text = format!("{header}\r\n{typed}Suffix");
        let result = completion(&text, text.len() - "Suffix".len(), &sources()).unwrap();
        let item = result
            .items
            .iter()
            .find(|item| item.label == keyword)
            .unwrap();
        assert!(result
            .items
            .iter()
            .filter(|other| other.kind != CompletionKind::Keyword)
            .all(|other| other.edit.is_none()));
        if let Some(edit) = &item.edit {
            assert!(edit.filter_text.starts_with(typed));
            text.replace_range(edit.replaces.clone(), &edit.new_text);
        } else {
            text.replace_range(result.replaces, &item.label);
        }
        assert_eq!(text, format!("{header}\r\n{expected_line}"));
    }
}

#[test]
fn completion_offers_scope_names_metadata_and_object_members() {
    let sources = sources();
    let at = OBJECT_MODULE.rfind("\tСу\n").unwrap() + "\tСу".len();
    let answer = completion(OBJECT_MODULE, at, &sources).unwrap();
    let names = labels(&answer);
    for expected in [
        "Режим",
        "Сумма",
        "Элемент",
        "Строка",
        "МодульнаяПеременная",
        "Пересчитать",
        "Артикул",
        "Штрихкоды",
        "ОбщМод",
        "Справочники",
        "Документы",
        "Сообщить",
    ] {
        assert!(names.contains(&expected), "{expected} in {names:?}");
    }
    // Locals come before module names and the global context.
    let rank = |label: &str| {
        answer
            .items
            .iter()
            .find(|item| item.label == label)
            .unwrap()
            .rank
    };
    assert!(rank("Сумма") < rank("Пересчитать") && rank("Пересчитать") < rank("Сообщить"));
    let message = answer
        .items
        .iter()
        .find(|item| item.label == "Сообщить")
        .unwrap();
    assert_eq!(
        message.detail.as_deref(),
        Some("Сообщить(ТекстСообщения, Статус)")
    );
    // The item replaces the typed «Су».
    assert_eq!(&OBJECT_MODULE[answer.replaces.clone()], "Су");

    let members = |needle: &str| {
        completion(OBJECT_MODULE, after(OBJECT_MODULE, needle), &sources)
            .unwrap()
            .items
            .into_iter()
            .map(|item| item.label)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        members("Справочники.Ном"),
        ["Банки", "Валюты", "Номенклатура"]
    );
    assert_eq!(members("\tОбщМод."), ["Метод"]);
    assert_eq!(members("\tЭтотОбъект."), ["Артикул", "Штрихкоды"]);
    assert_eq!(members("\tЭлемент."), ["Артикул", "Штрихкоды"]);
    assert_eq!(members("\t\tСтрока."), ["Штрихкод", "Упаковка"]);

    // No completion in a comment; a request no longer wanted answers nothing.
    assert_eq!(
        completion(OBJECT_MODULE, after(OBJECT_MODULE, "// Сум"), &sources),
        None
    );
    let stale = FixtureSources {
        stale: true,
        ..self::sources()
    };
    assert_eq!(
        completion(OBJECT_MODULE, after(OBJECT_MODULE, "\tОбщМод."), &stale),
        None
    );
}

#[test]
fn typed_current_data_fields_keep_platform_row_methods() {
    let row = |name: &str, method: &str| PlatformType {
        description: None,
        id: name.into(),
        ru: String::new(),
        en: name.into(),
        methods: vec![unica_bsl_types::Method {
            ru: String::new(),
            en: method.into(),
            description: None,
            variants: Vec::new(),
            contexts: Vec::new(),
            server_call: false,
        }],
        constructors: Vec::new(),
        events: Vec::new(),
        properties: Vec::new(),
        enum_values: Vec::new(),
        collection_element: Vec::new(),
        contexts: Vec::new(),
    };
    let mut source = sources();
    source.form = true;
    source.catalog = Some(PlatformCatalog {
        platform: "fixture".into(),
        generator: 0,
        types: vec![
            row("FormDataCollectionItem", "GetID"),
            row("FormDataTreeItem", "GetParent"),
        ],
    });
    for (table, method) in [("Grid", "GetID"), ("Tree", "GetParent")] {
        let text = format!("Print(Items.{table}.CurrentData.Caption);");
        let result = completion(&text, after(&text, "CurrentData."), &source).unwrap();
        assert!(labels(&result).contains(&method));
        let field = result
            .items
            .iter()
            .find(|item| item.label == "Caption")
            .unwrap();
        assert_eq!(field.detail.as_deref(), Some("String"));
    }
}

#[test]
fn this_object_completion_follows_the_module_role_and_compilation_context() {
    use unica_address::address::NodeKind;
    use unica_bsl_types::{Context, Property, TypeRef};

    let ty = |name: &str, contexts| PlatformType {
        id: name.into(),
        ru: String::new(),
        en: name.into(),
        description: None,
        constructors: Vec::new(),
        enum_values: Vec::new(),
        properties: vec![Property {
            ru: "ЭтотОбъект".into(),
            en: "ThisObject".into(),
            description: None,
            types: vec![TypeRef {
                ty: TypeName::Context(name.into()),
                element: None,
            }],
            access: None,
            contexts,
        }],
        methods: Vec::new(),
        events: Vec::new(),
        collection_element: Vec::new(),
        contexts: Vec::new(),
    };
    let mut sources = sources();
    sources.catalog = Some(PlatformCatalog {
        platform: "fixture".into(),
        generator: 0,
        types: vec![
            ty("CatalogObject.<Name>", vec![Context::Server]),
            ty(
                "ClientApplicationForm",
                vec![Context::Server, Context::ThinClient],
            ),
            ty("CommandInterfaceCommand", vec![Context::ThinClient]),
            ty(
                "CommonModule",
                vec![Context::ThinClient, Context::ThickClient],
            ),
            ty("ConstantValueManager.<Name>", vec![Context::Server]),
            ty("ExternalReport", vec![Context::Server]),
            ty("InformationRegisterRecordSet.<Name>", vec![Context::Server]),
        ],
    });
    sources.common = Some(CommonModuleProperties {
        global: Some(false),
        client_managed_application: Some(true),
        server: Some(true),
        external_connection: Some(false),
        client_ordinary_application: Some(false),
        server_call: Some(true),
        privileged: Some(false),
        return_values_reuse: None,
    });
    for (role, owner, directive, body, expected) in [
        (ModuleRole::Common, None, "", "ЭтотОб", true),
        (
            ModuleRole::Common,
            None,
            "",
            "#Если Сервер Тогда\nЭтотОб\n#КонецЕсли",
            false,
        ),
        (
            ModuleRole::Common,
            None,
            "",
            "#Если Клиент Тогда\nЭтотОб\n#КонецЕсли",
            true,
        ),
        (ModuleRole::Command, None, "", "ЭтотОб", true),
        (ModuleRole::Form, None, "&НаСервере\n", "ЭтотОб", true),
        (
            ModuleRole::Form,
            None,
            "&НаСервереБезКонтекста\n",
            "ЭтотОб",
            false,
        ),
        (
            ModuleRole::Object,
            Some(NodeKind::Catalog),
            "",
            "ЭтотОб",
            true,
        ),
        (
            ModuleRole::Object,
            Some(NodeKind::ExternalReport),
            "",
            "ЭтотОб",
            true,
        ),
        (
            ModuleRole::Manager,
            Some(NodeKind::Catalog),
            "",
            "ЭтотОб",
            false,
        ),
        (
            ModuleRole::RecordSet,
            Some(NodeKind::InformationRegister),
            "",
            "ЭтотОб",
            true,
        ),
        (
            ModuleRole::ValueManager,
            Some(NodeKind::Constant),
            "",
            "ЭтотОб",
            true,
        ),
        (ModuleRole::ManagedApplication, None, "", "ЭтотОб", false),
    ] {
        sources.role = Some(role);
        sources.owner_kind = owner;
        let text = format!("{directive}Процедура П()\n{body}\nКонецПроцедуры");
        let result = completion(&text, after(&text, "ЭтотОб"), &sources).unwrap();
        let object = result.items.iter().find(|item| item.label == "ЭтотОбъект");
        assert_eq!(
            object.map(|item| item.kind),
            expected.then_some(CompletionKind::Property),
            "{role:?}: {directive}{body}"
        );
    }
    sources.role = Some(ModuleRole::Form);
    let text = "&НаСервереБезКонтекста\nПроцедура П()\nЭтотОб";
    assert!(!labels(&completion(text, text.len(), &sources).unwrap()).contains(&"ЭтотОбъект"));

    sources.role = Some(ModuleRole::Common);
    let text = "Procedure P()\nThisOb\nEndProcedure";
    assert!(
        labels(&completion(text, after(text, "ThisOb"), &sources).unwrap()).contains(&"ThisObject")
    );
    sources.common.as_mut().unwrap().client_managed_application = Some(false);
    let text = "Процедура П()\nЭтотОб\nКонецПроцедуры";
    assert!(
        !labels(&completion(text, after(text, "ЭтотОб"), &sources).unwrap())
            .contains(&"ЭтотОбъект")
    );
}

#[test]
fn a_form_module_reaches_its_object_as_object_not_as_its_own_names() {
    let sources = FixtureSources {
        form: true,
        ..sources()
    };
    let text = "Процедура П()\n\tОбъект.\n\tА\nКонецПроцедуры\n";
    let members = completion(text, after(text, "Объект."), &sources).unwrap();
    assert_eq!(labels(&members), ["Артикул", "Штрихкоды"]);
    let names = completion(text, after(text, "\tА"), &sources).unwrap();
    assert!(!labels(&names).contains(&"Артикул"));
}

#[test]
fn an_item_names_its_method_and_resolves_its_description() {
    let sources = sources();
    let answer = completion(OBJECT_MODULE, after(OBJECT_MODULE, "\tОбщМод."), &sources).unwrap();
    let item = &answer.items[0];
    let method = item.method.clone().unwrap();
    assert_eq!(
        method,
        CompletionMethod {
            platform_owner: None,
            applied_owner: None,
            name: "Метод".to_owned(),
            common_module: Some("ОбщМод".to_owned()),
        }
    );
    assert_eq!(item.detail.as_deref(), Some("Метод(Первый) Экспорт"));
    assert_eq!(
        method_description(&sources.common_module_text("ОбщМод").unwrap(), &method).as_deref(),
        Some("Описание метода.")
    );
    // A module's own method is found whether exported or not.
    let own = CompletionMethod {
        platform_owner: None,
        applied_owner: None,
        name: "Пересчитать".to_owned(),
        common_module: None,
    };
    assert_eq!(
        method_description(OBJECT_MODULE, &own).as_deref(),
        Some("Пересчитывает строки.")
    );
}

#[test]
fn fluent_completion_follows_documented_and_inferred_common_module_results() {
    let sources = sources();
    for (expr, required, absent) in [
        ("Factory.Start(Nested(1, \")\" )).", "Field", "Equal"),
        (
            "Factory.Start(1)
    .Field(\"Rows[0].Value\").",
            "Equal",
            "Field",
        ),
        (
            "Factory.Start(1).Field(\"Name\").Equal(1).Whole().",
            "Field",
            "Equal",
        ),
        ("Factory.Start(1).Stop().", "", "Field"),
        ("Factory.Unknown(True).", "", "Equal"),
    ] {
        let text = format!(
            "Procedure Probe()
    {expr}
EndProcedure"
        );
        let answer = completion(&text, after(&text, expr), &sources).unwrap();
        let labels = labels(&answer);
        if required.is_empty() {
            assert!(labels.is_empty(), "{expr}: {labels:?}");
        } else {
            assert!(labels.contains(&required), "{expr}: {labels:?}");
        }
        assert!(!labels.contains(&absent), "{expr}: {labels:?}");
    }
}

#[test]
fn hover_shows_only_the_resolved_variable_declarations_comment() {
    let text = r#"Перем Сумма; // Число - Сумма модуля.
Перем Примечание; // Описание справа.
Перем Пустая;
Примечание = 1;
Сообщить(Примечание);

Процедура Показать()
    // Строка - Описание локальной переменной.
    // Вторая строка.
    //
    Перем Сумма;
    Сообщить(Сумма);
КонецПроцедуры

Процедура ПоказатьМодуль()
    Сообщить(Сумма);
КонецПроцедуры
"#;
    for (site, name, detail) in [
        (
            "Перем Сумма;",
            "Сумма",
            "Переменная модуля · Число\n\nСумма модуля.",
        ),
        (
            "Перем Примечание",
            "Примечание",
            "Переменная модуля\n\nОписание справа.",
        ),
        ("Перем Пустая", "Пустая", "Переменная модуля"),
        (
            "Сообщить(Примечание);",
            "Примечание",
            "Число\n\nОписание справа.",
        ),
        (
            "    Перем Сумма;",
            "Сумма",
            "Локальная переменная · Строка\n\nОписание локальной переменной.\nВторая строка.",
        ),
        (
            "Сообщить(Сумма);\nКонецПроцедуры\n\n",
            "Сумма",
            "Локальная переменная · Строка\n\nОписание локальной переменной.\nВторая строка.",
        ),
        (
            "Сообщить(Сумма);\nКонецПроцедуры\n",
            "Сумма",
            "Переменная модуля · Число\n\nСумма модуля.",
        ),
    ] {
        let offset = if detail.contains("Сумма модуля.") && site.starts_with("Сообщить")
        {
            text.rfind(site).unwrap()
        } else {
            text.find(site).unwrap()
        } + site.find(name).unwrap()
            + 1;
        let (item, range) = hover_candidate(text, offset, &sources()).unwrap();
        assert_eq!(&text[range], name);
        assert_eq!(item.detail.as_deref(), Some(detail));
    }
}

#[test]
fn hover_resolves_an_enumeration_root_and_its_value_separately() {
    let mut sources = sources();
    sources.catalog = Some(
        serde_json::from_value(serde_json::json!({
            "platform": "fixture", "generator": 0, "types": [{
                "id": "TextEncoding", "ru": "КодировкаТекста", "en": "TextEncoding",
                "description": "Кодировки текстовых данных.",
                "properties": [{
                    "ru": "UTF8", "en": "UTF8", "description": "Кодировка UTF-8.",
                    "types": [{"ty": {"Context": "TextEncoding"}, "element": null}],
                    "read_only": true, "contexts": []
                }],
                "enum_values": ["UTF8"], "methods": [], "events": [], "constructors": [],
                "collection_element": [], "contexts": ["Server"]
            }]
        }))
        .unwrap(),
    );

    let text = "Процедура П()\n#Если ТонкийКлиент Тогда\n    Результат = КодировкаТекста.UTF8;\n#КонецЕсли\nКонецПроцедуры";
    let completion = completion(text, after(text, "КодировкаТекста."), &sources).unwrap();
    assert!(!labels(&completion).contains(&"UTF8"));

    let root = text.find("КодировкаТекста").unwrap();
    let (subject, range) = hover_subject(text, root + "Ко".len(), &sources).unwrap();
    assert_eq!(&text[range], "КодировкаТекста");
    let HoverSubject::Method {
        doc,
        owner,
        compilation: None,
    } = subject
    else {
        panic!("expected documentation for the enumeration root");
    };
    assert_eq!(
        doc.detail.as_deref(),
        Some("КодировкаТекста: КодировкаТекста")
    );
    assert_eq!(
        doc.description.as_deref(),
        Some("Кодировки текстовых данных.")
    );
    assert_eq!(owner.as_deref(), Some("Глобальный контекст"));

    let (subject, range) = hover_subject(text, after(text, "UTF"), &sources).unwrap();
    assert_eq!(&text[range], "UTF8");
    let HoverSubject::Candidate(item) = subject else {
        panic!("expected a platform property for the enumeration value");
    };
    let method = item.method.as_ref().unwrap();
    let doc = platform_documentation(
        sources.platform_catalog(),
        sources.platform_members(),
        method.platform_owner.as_deref().unwrap(),
        &method.name,
        None,
        None,
    )
    .unwrap();
    assert_eq!(doc.description.as_deref(), Some("Кодировка UTF-8."));

    let text =
        "Процедура П(КодировкаТекста)\n    Результат = КодировкаТекста.UTF8;\nКонецПроцедуры";
    let root = text.rfind("КодировкаТекста").unwrap();
    let (subject, range) = hover_subject(text, root + "Ко".len(), &sources).unwrap();
    assert_eq!(&text[range], "КодировкаТекста");
    assert!(
        matches!(subject, HoverSubject::Candidate(item) if item.kind == CompletionKind::Variable)
    );
}

#[test]
fn hover_uses_documented_result_of_a_local_function_after_assignment() {
    let text = r#"// Параметры:
//   Заказ - Структура - Заказ для печати.
//     * Номер - Строка - номер заказа.
// Возвращаемое значение:
//   Строка - номер для печати.
Функция НомерДляПечати(Заказ) Экспорт
    Возврат Заказ.Номер;
КонецФункции

Процедура Проверить()
    Заказ = Новый Структура("Номер", "123");
    Результат = НомерДляПечати(Заказ);
    Проверка = Результат;
    Результат = 1;
    ПослеПерезаписи = Результат;
КонецПроцедуры"#;
    for site in ["НомерДляПечати(", "Возврат "] {
        let at = after(text, site);
        let (item, selected) = hover_candidate(text, at + 1, &sources()).unwrap();
        assert_eq!(
            item.detail.as_deref(),
            Some("Параметр · Структура\n\nЗаказ для печати.\n\n- Номер · Строка · номер заказа.")
        );
        assert_eq!(&text[selected], "Заказ");
    }

    for (language, string_type) in [
        (ScriptVariant::Russian, "Строка"),
        (ScriptVariant::English, "String"),
    ] {
        let sources = FixtureSources {
            language: Some(language),
            ..sources()
        };
        for (site, target, expected) in [
            ("Заказ = Новый", "Заказ", Some("Структура")),
            ("Результат = НомерДляПечати", "Результат", Some(string_type)),
            ("Результат;", "Результат", Some(string_type)),
        ] {
            let offset = text.find(site).unwrap() + 1;
            let (item, selected) = hover_candidate(text, offset, &sources).unwrap();
            assert_eq!(item.detail.as_deref(), expected, "{site}");
            assert_eq!(&text[selected], target);
        }
        for offset in [
            text.find("Результат = 1").unwrap(),
            after(text, "ПослеПерезаписи = "),
        ] {
            let (item, _) = hover_candidate(text, offset + 1, &sources).unwrap();
            assert_ne!(item.detail.as_deref(), Some(string_type));
        }
    }
}

#[test]
fn platform_constructor_and_call_chains_use_catalog_types() {
    use unica_bsl_types::{Method, Signature, TypeRef};
    let signature = |returns| Signature {
        name: String::new(),
        params: Vec::new(),
        returns,
    };
    let method = |name: &str, returns| Method {
        description: None,
        ru: name.to_owned(),
        en: String::new(),
        variants: vec![signature(returns)],
        contexts: Vec::new(),
        server_call: false,
    };
    let ty = |name: &str, id: &str, methods| PlatformType {
        description: None,
        id: id.into(),
        ru: name.into(),
        en: String::new(),
        constructors: vec![signature(Vec::new())],
        enum_values: Vec::new(),
        properties: Vec::new(),
        methods,
        events: Vec::new(),
        collection_element: Vec::new(),
        contexts: Vec::new(),
    };
    let mut sources = sources();
    sources.catalog = Some(PlatformCatalog {
        platform: "fixture".into(),
        generator: 0,
        types: vec![
            ty(
                "Набор",
                "a",
                vec![method(
                    "Развернуть",
                    vec![TypeRef {
                        ty: TypeName::Context("b".into()),
                        element: None,
                    }],
                )],
            ),
            ty(
                "Снимок",
                "b",
                vec![
                    method("Прочитать", Vec::new()),
                    Method {
                        en: "<Name of a procedure or a function>".into(),
                        ..method("<Имя процедуры или функции>", Vec::new())
                    },
                ],
            ),
            ty(
                "Запрос",
                "query",
                vec![method(
                    "Выполнить",
                    vec![
                        TypeRef {
                            ty: TypeName::Context("query-result".into()),
                            element: None,
                        },
                        TypeRef {
                            ty: TypeName::Primitive("Undefined".into()),
                            element: None,
                        },
                    ],
                )],
            ),
            ty(
                "РезультатЗапроса",
                "query-result",
                vec![
                    method("Выбрать", Vec::new()),
                    Method {
                        contexts: vec![unica_bsl_types::Context::Server],
                        ..method("Выгрузить", Vec::new())
                    },
                    method("Пустой", Vec::new()),
                ],
            ),
        ],
    });
    let text = "Процедура Пример()\n    Перем Набор;\n    Набор = Новый Набор();\nКонецПроцедуры";
    for (offset, expected) in [
        (text.find("Набор =").unwrap(), CompletionKind::Variable),
        (after(text, "Новый "), CompletionKind::Class),
    ] {
        let (item, range) = hover_candidate(text, offset + 'Н'.len_utf8(), &sources).unwrap();
        assert_eq!(item.kind, expected);
        assert_eq!(range, offset..offset + "Набор".len());
    }
    let answer = completion(text, after(text, "Новый Наб"), &sources).unwrap();
    let matches: Vec<_> = answer
        .items
        .iter()
        .filter(|item| item.label == "Набор")
        .collect();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].kind, CompletionKind::Class);
    assert_eq!(&text[answer.replaces], "Набор");

    for (expr, expected, absent) in [
        ("Переменная = Новый Наб", "Набор", "Сообщить"),
        (
            "ОбщМод = Новый Набор;
    ОбщМод.",
            "Развернуть",
            "Метод",
        ),
        (
            "ОбщМод = Новый Набор;
    ОбщМод.Развернуть().",
            "Прочитать",
            "Развернуть",
        ),
    ] {
        let text = format!(
            "Процедура Пример()
    {expr}
КонецПроцедуры"
        );
        let result = completion(&text, after(&text, expr), &sources).unwrap();
        let labels = labels(&result);
        assert!(labels.contains(&expected), "{expr}: {labels:?}");
        assert!(!labels.contains(&absent), "{expr}: {labels:?}");
        assert!(
            !labels.iter().any(|name| name.starts_with('<')),
            "{expr}: {labels:?}"
        );
    }

    for (call, expected) in [
        ("ЮТест.ОжидаетЧто(1)", vec!["Больше", "БольшеИлиРавно"]),
        ("ЮТест.НеизвестныйМетод(1)", vec![]),
    ] {
        let text = format!("Процедура Тест()\n    {call}\n        .\nКонецПроцедуры");
        let result = completion(&text, after(&text, "        ."), &sources).unwrap();
        assert_eq!(labels(&result), expected, "{call}");
    }

    for (statement, site) in [
        ("Запрос.Выполнить().", "Запрос.Выполнить()."),
        (
            "Результат = Запрос.Выполнить();\n    Результат.",
            "Результат.",
        ),
    ] {
        let query = format!(
            r#"Процедура Пример()
    Запрос = Новый Запрос;
    Запрос.Текст = "ВЫБРАТЬ 1 КАК Значение";
    {statement}
КонецПроцедуры"#
        );
        let offset = after(&query, site);
        let answer = completion(&query, offset, &sources).unwrap();
        assert_eq!(
            labels(&answer),
            ["Выбрать", "Выгрузить", "Пустой"],
            "{site}"
        );
        if site == "Результат." {
            let (item, _) = hover_candidate(&query, after(&query, site) - 1, &sources).unwrap();
            assert_eq!(
                item.detail.as_deref(),
                Some("Неопределено | РезультатЗапроса")
            );
        }
    }

    sources.role = Some(ModuleRole::Form);
    let client = "&НаКлиенте\nПроцедура Пример()\n    Запрос = Новый Запрос;\n    Запрос.Выполнить().\nКонецПроцедуры";
    let answer = completion(client, after(client, "Запрос.Выполнить()."), &sources).unwrap();
    assert_eq!(labels(&answer), ["Выбрать", "Пустой"]);
}

#[test]
fn a_comment_ending_in_new_does_not_hide_names_in_scope() {
    let text = "Процедура Пример()
    // Новый
    Сообщ
КонецПроцедуры";
    let result = completion(text, after(text, "Сообщ"), &sources()).unwrap();
    assert!(labels(&result).contains(&"Сообщить"));
}

#[test]
fn constructor_fields_belong_to_the_assigned_structure() {
    let text = r#"Процедура Проверить(Имя)
    Первая = Новый Структура("Цена, Код", 1, "Т");
    Вторая = New Structure("Артикул", 2);
    Сообщить(Первая.Цена);
    Сообщить(Вторая.Артикул);
    Вторая.Артикул = Имя;
    Сообщить(Вторая.Артикул);
    Первая.Вставить("Цена", Имя);
    Сообщить(Первая.Цена);
    Первая.Вставить(Имя, 0);
    Сообщить(Первая.Код);
    Первая = Новый Структура(Имя, 3);
    Сообщить(Первая.Цена);
КонецПроцедуры"#;
    let sources = sources();
    for (site, name, own_fields) in [
        ("Сообщить(Первая.", "Цена", &["Код", "Цена"][..]),
        ("Сообщить(Вторая.", "Артикул", &["Артикул"][..]),
    ] {
        let at = after(text, site);
        let result = completion(text, at, &sources).unwrap();
        assert_eq!(labels(&result), own_fields);
        let (item, range) = hover_candidate(text, at, &sources).unwrap();
        assert_eq!(item.kind, CompletionKind::Field);
        assert_eq!(&text[range], name);
        assert_eq!(item.detail.as_deref(), Some("Число"));
    }
    let at = after(text, "Артикул = Имя;\n    Сообщить(Вторая.");
    let (field, _) = hover_candidate(text, at, &sources).unwrap();
    assert!(field.detail.is_none());
    let at = after(text, "Имя);\n    Сообщить(Первая.");
    let (field, _) = hover_candidate(text, at, &sources).unwrap();
    assert!(field.detail.is_none());
    let at = after(text, "Сообщить(Первая.Код") - "Код".len();
    let (field, _) = hover_candidate(text, at, &sources).unwrap();
    assert!(field.detail.is_none());
    let at = text.rfind("Первая.Цена").unwrap() + "Первая.".len();
    assert!(completion(text, at, &sources).unwrap().items.is_empty());
}

#[test]
fn structure_constructor_keeps_types_aligned_with_omitted_arguments() {
    let text = r#"Procedure Test(Value)
    Data = New Structure("Missing, Active, Day, Caption, Computed", , True, '20261209', "total", Value + 1);
    Print(Data.Missing);
    Print(Data.Active);
    Print(Data.Day);
    Print(Data.Caption);
    Print(Data.Computed);
EndProcedure"#;
    let sources = FixtureSources {
        language: Some(ScriptVariant::English),
        ..sources()
    };
    for (label, detail) in [
        ("Missing", None),
        ("Active", Some("Boolean")),
        ("Day", Some("Date")),
        ("Caption", Some("String")),
        ("Computed", None),
    ] {
        let at = text.find(&format!("Data.{label}")).unwrap() + "Data.".len();
        let (item, range) = hover_candidate(text, at, &sources).unwrap();
        assert_eq!(&text[range], label);
        assert_eq!(item.detail.as_deref(), detail);
    }
}

#[test]
fn completion_combines_documented_keys_and_prior_structure_insertions() {
    let text = r#"// Параметры:
//  Заказ - Структура:
//    * Номер - Строка - номер документа
//    * Сумма - Число - итог
Процедура Проверить(Заказ)
    Заказ.Вставить("Скидка", 0);
    Заказ.Вставить(ВычислитьИмя(), 1);
    Если Условие Тогда
        Заказ.Вставить("УсловноеПоле", 1);
    КонецЕсли;
    Заказ.
    Заказ.Вставить("Позже", 2);
КонецПроцедуры"#;
    let answer = completion(text, after(text, "    Заказ.\n") - 1, &sources()).unwrap();
    assert_eq!(labels(&answer), ["Номер", "Скидка", "Сумма"]);
    assert!(answer
        .items
        .iter()
        .any(|item| item.label == "Номер"
            && item.detail.as_deref() == Some("Строка · номер документа")));
}

#[test]
fn completion_reads_value_table_columns_and_rows_and_stops_at_reassignment() {
    let text = r#"Procedure Verify()
    Table = New ValueTable;
    Table.Columns.Add("Stale");
    Table = New ValueTable;
    Table.Columns.Add("Article");
    Table.Columns.Add("Price");
    Table.Columns.
    For Each Row In Table Do
        Row.
    EndDo;
    Row.
EndProcedure"#;
    for (at, expected) in [
        (
            after(text, "    Table.Columns.\n") - 1,
            vec!["Article", "Price"],
        ),
        (after(text, "        Row.\n") - 1, vec!["Article", "Price"]),
        (text.rfind("Row.").unwrap() + "Row.".len(), vec![]),
    ] {
        let answer = completion(text, at, &sources()).unwrap();
        assert_eq!(labels(&answer), expected, "at {at}");
    }
}

#[test]
fn indexed_tree_rows_keep_columns_of_their_own_tree() {
    let text = r#"Procedure Inspect()
    First = New ValueTree;
    First.Columns.Add("Old");
    First.Columns.Clear();
    First.Columns.Add("Price");
    Second = New ValueTree;
    Second.Columns.Add("Code");
    Items = New ValueTable;
    Items.Columns.Add("Hidden");
"#;
    for (expression, expected) in [
        ("First.Rows[0].", vec!["Price"]),
        ("First.Rows[0].Rows[0].", vec!["Price"]),
        ("Second.Rows[0].", vec!["Code"]),
        ("Items.Rows[0].", vec![]),
        ("First[0].", vec![]),
    ] {
        let module = format!("{text}    {expression}\nEndProcedure");
        let answer = completion(&module, after(&module, expression), &sources()).unwrap();
        assert_eq!(labels(&answer), expected, "{expression}");
    }
}

#[test]
fn indexed_tabular_section_offers_only_the_row_columns_in_scope() {
    for receiver in ["ЭтотОбъект.Штрихкоды[0].", "Штрихкоды[0]."] {
        let text = format!("Процедура Прочитать()\n    {receiver}\nКонецПроцедуры");
        let answer = completion(&text, after(&text, receiver), &sources()).unwrap();
        let names = labels(&answer);
        assert!(
            names.contains(&"Штрихкод") && names.contains(&"Упаковка"),
            "{receiver}: {names:?}"
        );
        assert!(!names.contains(&"Артикул"), "{receiver}: {names:?}");
    }
    let text = "Процедура Другая(Штрихкоды)\n    Штрихкоды[0].\nКонецПроцедуры";
    let answer = completion(text, after(text, "Штрихкоды[0]."), &sources()).unwrap();
    assert!(!labels(&answer).contains(&"Штрихкод"));
}

#[test]
fn record_completion_ignores_sibling_assignments_and_honors_local_parameters() {
    let text = r#"// Параметры:
//  ОбщМод - Структура:
//    * Код - Строка
Процедура Проверить(ОбщМод)
    Запись = Новый Массив;
    Если Условие Тогда
        Запись = Новый Структура;
    Иначе
        Запись.Вставить("ЛожноеПоле", 1);
        Запись.
    КонецЕсли;
    ОбщМод.
КонецПроцедуры"#;
    let first = completion(text, after(text, "        Запись.\n") - 1, &sources()).unwrap();
    assert!(!labels(&first).contains(&"ЛожноеПоле"));
    let second = completion(text, after(text, "    ОбщМод.\n") - 1, &sources()).unwrap();
    assert_eq!(labels(&second), ["Код"]);
}

#[test]
fn a_row_in_an_unfinished_loop_has_the_table_columns() {
    let text = r#"Процедура Проверить()
    Таблица = Новый ТаблицаЗначений;
    Таблица.Колонки.Добавить("Цена");
    Для Каждого Строка Из Таблица Цикл
        Строка."#;
    let answer = completion(text, text.len(), &sources()).unwrap();
    assert_eq!(labels(&answer), ["Цена"]);
}

#[test]
fn completion_keeps_added_row_columns_with_their_table() {
    let body = r#"Процедура Проверить()
        Первая = Новый ТаблицаЗначений;
        Вторая = Новый ТаблицаЗначений;
        Первая.Колонки.Добавить("Артикул");
        Вторая.Columns.Add("Цена");
        СтрокаПервой = Первая.Добавить();
        СтрокаВторой = Вторая.Add();
"#;
    for (receiver, expected) in [
        ("СтрокаПервой.", "Артикул"),
        ("СтрокаВторой.", "Цена"),
        ("Первая.Добавить().", "Артикул"),
        ("Вторая.Add().", "Цена"),
        ("Для Каждого Строка Из Первая Цикл\nСтрока.", "Артикул"),
    ] {
        let text = format!("{body}{receiver}");
        let result = completion(&text, text.len(), &sources()).unwrap();
        assert_eq!(labels(&result), [expected], "{receiver}");
    }
    let text = format!(
        r#"{body}
        Первая.Колонки.Добавить("Позже");
        Первая = Новый ТаблицаЗначений;
        Первая.Колонки.Добавить("Чужая");
        СтрокаПервой."#
    );
    let result = completion(&text, text.len(), &sources()).unwrap();
    assert_eq!(labels(&result), ["Артикул", "Позже"]);
}

#[test]
fn exported_api_and_its_module_are_ranked_from_three_boundaries() {
    use ApiBoundary::{Outside, SameLibrary, SameSubsystem};
    use MethodArea::{Internal, Private, Public};

    for (boundary, method_groups) in [
        (SameSubsystem, [0, 0, 0]),
        (SameLibrary, [0, 0, 2]),
        (Outside, [0, 1, 2]),
    ] {
        for (area, group) in [Public, Internal, Private].into_iter().zip(method_groups) {
            let advice = method_recommendation(Some(area), boundary);
            assert_eq!(advice.map_or(0, |item| item.group), group);
            assert_eq!(
                module_recommendation(boundary, &[Some(area)]).map_or(0, |item| item.group),
                group
            );
        }
        assert!(module_recommendation(boundary, &[Some(Private), Some(Public)]).is_none());
    }
    assert!(module_recommendation(SameLibrary, &[]).is_some());
    assert!(module_recommendation(ApiBoundary::Unknown, &[Some(Private)]).is_none());
}

#[test]
fn signature_help_uses_the_live_argument_and_the_resolved_common_module() {
    let text = r#"Процедура Пример()
    Проверить(Число("1,2"),)
КонецПроцедуры

Процедура Проверить(Первый, Второй = 2)
КонецПроцедуры"#;
    let sources = sources();
    let common_text = "Процедура Пример()\n    ОбщМод.Метод()\nКонецПроцедуры";
    let common =
        signature_help(common_text, after(common_text, "ОбщМод.Метод("), &sources).unwrap();
    assert_eq!(common.signatures.len(), 1);
    assert_eq!(common.signatures[0].label, "Метод(Первый)");
    assert_eq!(common.active_parameter, 0);
    let first = signature_help(text, after(text, "Проверить("), &sources).unwrap();
    let second = signature_help(text, after(text, "Число(\"1,2\"),"), &sources).unwrap();
    assert_eq!(first.active_parameter, 0);
    assert_eq!(second.active_parameter, 1);
    assert_eq!(
        parameter_labels(&second.signatures[0].parameters),
        "Первый, Второй = 2"
    );
    assert!(signature_help(common_text, after(common_text, "ОбщМод.Метод()"), &sources).is_none());
}

#[test]
fn hover_infers_a_primitive_result_of_a_global_platform_function() {
    let mut sources = sources();
    sources.catalog = Some(unica_bsl_types::build_catalog(
        "8.5.4.0",
        &[
            (
                "objects/Global context.html".into(),
                r#"<p class="V8SH_title">Глобальный контекст (Global context)</p>"#.into(),
            ),
            (
                "objects/Global context/methods/StrLen.html".into(),
                r#"<p class="V8SH_heading">СтрДлина (StrLen)</p>
<p class="V8SH_chapter">Синтаксис:</p>СтрДлина(&lt;Текст&gt;)
<p class="V8SH_chapter">Возвращаемое значение:</p>
Тип: <a href="v8help://SyntaxHelperLanguage/def_Number">Число</a>."#
                    .into(),
            ),
        ],
        &[],
    ));
    for (function, language, local, expected) in [
        ("СтрДлина", None, "", "Число"),
        ("StrLen", Some(ScriptVariant::English), "", "Number"),
        (
            "СтрДлина",
            Some(ScriptVariant::Russian),
            "Функция СтрДлина(Текст)\n    Возврат Ложь;\nКонецФункции\n",
            "Булево",
        ),
    ] {
        sources.language = language;
        let text = format!(
            "{local}Процедура Тест(Имя)\n    Длина = {function}(Имя);\n    Сообщить(Длина);\nКонецПроцедуры"
        );
        for offset in [text.find("Длина =").unwrap(), text.rfind("Длина)").unwrap()] {
            let (item, name) = hover_candidate(&text, offset + 'Д'.len_utf8(), &sources).unwrap();
            assert_eq!(&text[name], "Длина");
            assert_eq!(
                item.detail.as_deref(),
                Some(expected),
                "{function}: {local}"
            );
        }
    }
}

#[test]
fn signature_help_uses_the_active_platform_parameter_description_in_each_language() {
    let mut sources = sources();
    let global = (
        "objects/Global context.html".into(),
        r#"<p class="V8SH_title">Глобальный контекст (Global context)</p>"#.into(),
    );
    let path = "objects/Global context/methods/Repeat.html";
    let russian = r#"<p class="V8SH_heading">Повторить (Repeat)</p>
<p class="V8SH_chapter">Синтаксис:</p>Повторить(&lt;Текст&gt;, &lt;Число&gt;)
<p class="V8SH_chapter">Параметры:</p>
<div class="V8SH_rubric">&lt;Текст&gt; (обязательный)</div><p>Исходный текст.</p>
<div class="V8SH_rubric">&lt;Число&gt; (обязательный)</div><p>Число повторов.</p>"#;
    let english = r#"<p class="V8SH_heading">Repeat</p>
<p class="V8SH_chapter">Syntax:</p>Repeat(&lt;Text&gt;, &lt;Count&gt;)
<p class="V8SH_chapter">Parameters:</p>
<div class="V8SH_rubric">&lt;Text&gt; (required)</div><p>Source text.</p>
<div class="V8SH_rubric">&lt;Count&gt; (required)</div><p>Number of repetitions.</p>"#;
    sources.catalog = Some(unica_bsl_types::build_catalog(
        "8.3.27.0",
        &[global, (path.into(), russian.into())],
        &[(path.into(), english.into())],
    ));
    for (language, call, expected) in [
        (
            ScriptVariant::Russian,
            "Повторить",
            ["Исходный текст.", "Число повторов."],
        ),
        (
            ScriptVariant::English,
            "Repeat",
            ["Source text.", "Number of repetitions."],
        ),
    ] {
        sources.language = Some(language);
        let text = format!("Procedure Test()\n    {call}(\"x\", 2);\nEndProcedure");
        let before = after(&text, "(\"x\"");
        for (active, description) in expected.into_iter().enumerate() {
            let signature = signature_help(&text, before + active, &sources).unwrap();
            assert_eq!(signature.active_parameter, active);
            assert_eq!(
                signature.signatures[signature.active_signature].parameters[active]
                    .documentation
                    .as_deref(),
                Some(description)
            );
        }
    }
}

#[test]
fn argument_completion_ranks_compatible_variables_for_the_active_parameter() {
    let text = r#"// Параметры:
    //   Сумма - См. ОбычнаяСумма, Булево - Первый аргумент.
    //   Ключи - Массив из Строка - Второй аргумент.
    //   Контекст - Произвольный - Третий аргумент.
    Процедура Подготовить(Сумма, Ключи, Контекст)
    КонецПроцедуры

    // Возвращаемое значение:
    //   Number - Сумма.
    Функция ОбычнаяСумма()
        Возврат 1;
    КонецФункции

    Процедура Вызов(Неизвестно)
        Данные = Новый Массив;
        Имя = "";
        Флаг = Истина;
        ЧислоЗаказа = 1;
        Подготовить();
        Подготовить(ЧислоЗаказа, );
        Подготовить(ЧислоЗаказа, Данные, );
    КонецПроцедуры"#;
    for (prefix, preferred) in [
        ("    Подготовить(", &["Флаг", "ЧислоЗаказа"][..]),
        ("    Подготовить(ЧислоЗаказа, ", &["Данные"][..]),
        (
            "    Подготовить(ЧислоЗаказа, Данные, ",
            &["Данные", "Имя", "Флаг", "ЧислоЗаказа", "Неизвестно"][..],
        ),
    ] {
        let answer = completion(text, after(text, prefix), &sources()).unwrap();
        let rank = |name| {
            answer
                .items
                .iter()
                .find(|item| item.label == name)
                .unwrap()
                .rank
        };
        for name in ["Данные", "Имя", "Флаг", "ЧислоЗаказа", "Неизвестно", "Null"]
        {
            assert_eq!(
                rank(name) == 0,
                preferred.contains(&name),
                "{prefix} / {name}"
            );
        }
    }
}

#[test]
fn constructor_signature_follows_the_types_of_entered_arguments() {
    use unica_bsl_types::{Param, TypeRef};

    let parameter = |name: &str, ty: &str| Param {
        ru: name.into(),
        en: name.into(),
        optional: false,
        types: vec![TypeRef {
            ty: TypeName::Primitive(ty.into()),
            element: None,
        }],
        default: None,
        description_ru: String::new(),
        description_en: String::new(),
    };
    let variant = |first, second| Signature {
        name: String::new(),
        params: vec![parameter("Первый", first), parameter("Второй", second)],
        returns: Vec::new(),
    };
    let mut sources = sources();
    sources.language = Some(ScriptVariant::Russian);
    sources.catalog = Some(PlatformCatalog {
        platform: "fixture".into(),
        generator: 0,
        types: vec![PlatformType {
            id: "test".into(),
            ru: "Набор".into(),
            en: "Set".into(),
            description: None,
            properties: Vec::new(),
            enum_values: Vec::new(),
            methods: Vec::new(),
            events: Vec::new(),
            constructors: vec![
                variant("Number", "String"),
                variant("String", "Number"),
                Signature {
                    name: String::new(),
                    params: vec![parameter("Первый", "Number")],
                    returns: Vec::new(),
                },
                Signature {
                    name: String::new(),
                    params: vec![
                        Param {
                            optional: true,
                            ..parameter("Первый", "Date")
                        },
                        parameter("Второй", "Number"),
                    ],
                    returns: Vec::new(),
                },
            ],
            collection_element: Vec::new(),
            contexts: Vec::new(),
        }],
    });
    for (arguments, signature, parameter) in [
        ("", 0, 0),
        ("Строковое", 1, 0),
        ("Числовое", 2, 0),
        ("Числовое, ", 0, 1),
        ("Строковое, ", 1, 1),
        (", Числовое", 3, 1),
        ("Неизвестно", 2, 0),
    ] {
        let prefix = format!(
            r#"Процедура Проверить(Неизвестно)
    Строковое = "значение";
    Числовое = 2;
    Результат = Новый Набор({arguments}"#
        );
        let text = format!("{prefix});\nКонецПроцедуры");
        let help = signature_help(&text, prefix.len(), &sources).unwrap();
        assert_eq!(
            (help.active_signature, help.active_parameter),
            (signature, parameter),
            "{arguments}"
        );
    }
}

#[test]
fn constructor_signature_help_preserves_bilingual_overloads_and_selects_by_argument() {
    use unica_bsl_types::{Param, Signature};
    let parameter = |ru: &str, en: &str| Param {
        ru: ru.into(),
        en: en.into(),
        optional: false,
        types: Vec::new(),
        default: None,
        description_ru: String::new(),
        description_en: String::new(),
    };
    let short = Signature {
        name: String::new(),
        params: vec![Param {
            optional: true,
            ..parameter("Источник", "Source")
        }],
        returns: Vec::new(),
    };
    let long = Signature {
        name: String::new(),
        params: vec![
            parameter("Ключи", "Keys"),
            Param {
                types: vec![unica_bsl_types::TypeRef {
                    ty: TypeName::Unresolved("Произвольный".into()),
                    element: None,
                }],
                ..parameter("Значения", "Values")
            },
        ],
        returns: Vec::new(),
    };
    let mut sources = sources();
    sources.catalog = Some(PlatformCatalog {
        platform: "fixture".into(),
        generator: 0,
        types: vec![PlatformType {
            description: None,
            id: "structure".into(),
            ru: "Структура".into(),
            en: "Structure".into(),
            constructors: vec![short.clone(), long.clone()],
            enum_values: Vec::new(),
            properties: Vec::new(),
            methods: vec![unica_bsl_types::Method {
                ru: "Заполнить".into(),
                en: "Fill".into(),
                description: Some("Описание метода.".into()),
                variants: vec![short, long],
                contexts: Vec::new(),
                server_call: false,
            }],
            events: Vec::new(),
            collection_element: Vec::new(),
            contexts: Vec::new(),
        }],
    });
    for (language, source, prefix, expected) in [
        (
            ScriptVariant::Russian,
            "X = Новый Структура(1, );",
            "X = Новый Структура(1,",
            [
                "Структура(Источник)",
                "Структура(Ключи, Значения: Произвольный)",
            ],
        ),
        (
            ScriptVariant::English,
            "X = New Structure(1, );",
            "X = New Structure(1,",
            ["Structure(Source)", "Structure(Keys, Values: Arbitrary)"],
        ),
    ] {
        sources.language = Some(language);
        let (owner, member) = match language {
            ScriptVariant::Russian => ("Структура", "Заполнить"),
            ScriptVariant::English => ("Structure", "Fill"),
        };
        let empty = format!("{owner}()");
        let help = signature_help(source, prefix.len(), &sources).unwrap();
        assert_eq!(
            help.signatures
                .iter()
                .map(|signature| signature.label.as_str())
                .collect::<Vec<_>>(),
            [expected[0], expected[1], empty.as_str()],
        );
        assert_eq!(help.active_signature, 1);
        assert_eq!(help.active_parameter, 1);

        let bare = format!("{};", source.split_once('(').unwrap().0);
        let offset = bare.find(owner).unwrap() + 1;
        let (
            HoverSubject::Method {
                doc, owner: found, ..
            },
            _,
        ) = hover_subject(&bare, offset, &sources).unwrap()
        else {
            panic!("expected the platform constructor");
        };
        assert_eq!(found.as_deref(), Some(owner));
        assert_eq!(
            doc.detail,
            Some(format!("{empty}\n{}", expected.join("\n")))
        );

        let platform = PlatformCompletion {
            catalog: sources.catalog.clone(),
            globals: Vec::new(),
        };
        let (found, doc) = platform_hover_documentation(
            &platform,
            &CompletionMethod {
                name: member.into(),
                common_module: None,
                platform_owner: Some("structure".into()),
                applied_owner: None,
            },
            Some(language),
        )
        .unwrap();
        assert_eq!(found, owner);
        assert_eq!(doc.detail, Some(expected.join("\n").replace(owner, member)));
        assert_eq!(doc.description.as_deref(), Some("Описание метода."));
    }
}

#[test]
fn english_keyword_hover_uses_the_short_language_help() {
    let source = "Function Answer()\n    Return 42;\nEndFunction";
    let start = source.find("Return").unwrap();
    let (subject, range) = hover_subject(source, start + 1, &sources()).unwrap();
    assert!(matches!(
        subject,
        HoverSubject::Keyword {
            syntax: "Return [Expression]",
            description: "Exits the method and returns a value from a function.",
        }
    ));
    assert_eq!(&source[range], "Return");
}

#[test]
fn constructor_completion_filters_known_contexts_and_keeps_unknown_ones() {
    use unica_bsl_types::{Context, Signature};
    let constructor = |id: &str, ru: &str, en: &str, contexts| PlatformType {
        description: None,
        id: id.into(),
        ru: ru.into(),
        en: en.into(),
        properties: Vec::new(),
        enum_values: Vec::new(),
        methods: Vec::new(),
        events: Vec::new(),
        constructors: vec![Signature {
            name: String::new(),
            params: Vec::new(),
            returns: Vec::new(),
        }],
        collection_element: Vec::new(),
        contexts,
    };
    let mut sources = sources();
    sources.catalog = Some(PlatformCatalog {
        platform: "fixture".into(),
        generator: 0,
        types: vec![
            constructor("a", "Запрос", "Query", vec![Context::Server]),
            constructor("b", "Неизвестный", "Unknown", vec![]),
        ],
    });
    let text = "Procedure Check()\n#If ThinClient Then\nX = New Que\n#EndIf\nEndProcedure";
    let thin = completion(text, after(text, "New Que"), &sources).unwrap();
    assert!(!labels(&thin).contains(&"Query"));
    assert!(labels(&thin).contains(&"Unknown"));

    let text =
        "Процедура Проверить()\n#Если Сервер Тогда\nX = Новый Зап\n#КонецЕсли\nКонецПроцедуры";
    let server = completion(text, after(text, "Новый Зап"), &sources).unwrap();
    assert!(labels(&server).contains(&"Запрос"));
}

#[test]
fn completion_ranks_builtin_collections_without_a_catalog() {
    let mut sources = sources();
    sources.preference = Some(PlatformNamePreference::ClientLocale(ScriptVariant::English));
    let text = "Procedure Work(Документы)\nCa\nEndProcedure";
    let result = completion(text, after(text, "Ca"), &sources).unwrap();
    let item = |name| result.items.iter().find(|item| item.label == name).unwrap();
    assert!(item("Catalogs").recommendation.is_none());
    assert_eq!(
        item("Справочники").recommendation.unwrap().source,
        Some("clientLocale")
    );
    let user_parameter = item("Документы");
    assert_eq!(user_parameter.kind, CompletionKind::Variable);
    assert!(user_parameter.recommendation.is_none());
}

#[test]
fn for_each_source_prioritizes_known_collections_over_other_expressions() {
    let sources = sources();
    for (marked, collections, other) in [
        (
            "// Параметры:\n//  Строки - Массив из Структура - Строки заказа.\nФункция Проверить(Строки)\nСумма = 3;\nРезультат = Новый Массив;\nДля Каждого Строка Из ¦\nВозврат Результат;\nКонецФункции",
            ["Строки", "Результат"],
            ["Сумма", "Null"],
        ),
        (
            "// Parameters:\n//  Rows - Array of Structure - Order rows.\nProcedure Check(Rows)\nRate = 3;\nResult = New Map;\nFor Each Row In R¦\nEndProcedure",
            ["Rows", "Result"],
            ["Rate", "Check"],
        ),
    ] {
        let offset = marked.find('¦').unwrap();
        let text = marked.replace('¦', "");
        let answer = completion(&text, offset, &sources).unwrap();
        let rank = |name| answer.items.iter().find(|item| item.label == name).unwrap().rank;
        for name in collections {
            for ordinary in other {
                assert!(rank(name) < rank(ordinary), "{name} should precede {ordinary}");
            }
        }
    }
}

#[test]
fn collections_keep_their_normal_rank_outside_the_for_each_source() {
    for statement in [
        "Total = ¦",
        "For Number = 1 To ¦",
        "For Each Row In Rows Do\n¦",
    ] {
        let marked =
            format!("Procedure Check()\nRows = New Array;\nCount = 3;\n{statement}\nEndProcedure");
        let offset = marked.find('¦').unwrap();
        let text = marked.replace('¦', "");
        let answer = completion(&text, offset, &sources()).unwrap();
        let rank = |name| {
            answer
                .items
                .iter()
                .find(|item| item.label == name)
                .unwrap()
                .rank
        };
        assert_eq!(rank("Rows"), rank("Count"), "{statement}");
    }
}

#[test]
fn metadata_collection_follows_help_templates_and_keeps_the_concrete_object() {
    use unica_bsl_types::{Method, Property, Signature, TypeRef};

    let link = |id: &str| TypeRef {
        ty: TypeName::Context(id.to_owned()),
        element: None,
    };
    let property = |ru: &str, en: &str, id: &str| Property {
        description: None,
        ru: ru.to_owned(),
        en: en.to_owned(),
        types: vec![link(id)],
        access: Some(unica_bsl_types::PropertyAccess::ReadOnly),
        contexts: vec![],
    };
    let method = |ru: &str, en: &str, id: &str| Method {
        description: None,
        ru: ru.to_owned(),
        en: en.to_owned(),
        variants: vec![Signature {
            name: String::new(),
            params: vec![],
            returns: vec![link(id)],
        }],
        contexts: vec![],
        server_call: false,
    };
    let ty = |id: &str, en: &str, properties, methods| PlatformType {
        description: None,
        id: id.to_owned(),
        ru: String::new(),
        en: en.to_owned(),
        properties,
        methods,
        constructors: vec![],
        enum_values: Vec::new(),
        events: vec![],
        collection_element: vec![],
        contexts: vec![],
    };
    let mut sources = sources();
    sources.preference = Some(PlatformNamePreference::ScriptVariant(
        ScriptVariant::English,
    ));
    sources.catalog = Some(PlatformCatalog {
        platform: "fixture".into(),
        generator: 0,
        types: vec![
            ty(
                "collection",
                "CatalogsManager",
                vec![property("<Имя>", "<Name>", "catalog/manager")],
                vec![method("ТипВсеСсылки", "AllRefsType", "type-description")],
            ),
            ty(
                "catalog/manager",
                "CatalogManager.<Name>",
                vec![],
                vec![
                    method("НайтиПоКоду", "FindByCode", "catalog/ref"),
                    method("НайтиПоНаименованию", "FindByDescription", "catalog/ref"),
                    method("СоздатьЭлемент", "CreateItem", "catalog/object"),
                ],
            ),
            ty(
                "catalog/object",
                "CatalogObject.<Name>",
                vec![
                    property("ПометкаУдаления", "DeletionMark", "boolean"),
                    property("Код", "Code", "string"),
                    property("Наименование", "Description", "string"),
                ],
                vec![
                    method("Ссылка", "Ref", "catalog/ref"),
                    method("Записать", "Write", "void"),
                ],
            ),
            ty(
                "objects/Global context",
                "Global context",
                vec![
                    property("Справочники", "Catalogs", "collection"),
                    property("Документы", "Documents", "document/collection"),
                ],
                vec![method("СтрРазделить", "StrSplit", "array")],
            ),
            ty(
                "catalog/ref",
                "CatalogRef.<Name>",
                vec![],
                vec![method("ПолучитьОбъект", "GetObject", "catalog/object")],
            ),
            ty(
                "type-description",
                "TypeDescription",
                vec![],
                vec![method("СодержитТип", "ContainsType", "boolean")],
            ),
        ],
    });
    let catalog = sources.catalog.as_mut().unwrap();
    catalog.types.extend([
        ty(
            "tabular-section/row",
            "Line of a tabular section",
            vec![property("НомерСтроки", "LineNumber", "number")],
            vec![],
        ),
        ty(
            "document/collection",
            "DocumentsManager",
            vec![property("<Имя>", "<Name>", "document/manager")],
            vec![],
        ),
        ty(
            "document/manager",
            "DocumentManager.<Name>",
            vec![],
            vec![method(
                "СоздатьДокумент",
                "CreateDocument",
                "document/object",
            )],
        ),
        ty(
            "document/object",
            "DocumentObject.<Name>",
            vec![property("Дата", "Date", "date")],
            vec![],
        ),
        ty(
            "array",
            "Array",
            vec![],
            vec![method("Количество", "Count", "number")],
        ),
        ty(
            "value-table",
            "ValueTable",
            vec![],
            vec![method("Добавить", "Add", "value-row")],
        ),
        ty(
            "value-row",
            "ValueTableRow",
            vec![property("Владелец", "Owner", "value-table")],
            vec![],
        ),
        ty("boolean", "Boolean", vec![], vec![]),
    ]);
    catalog
        .types
        .iter_mut()
        .find(|ty| ty.id == "catalog/object")
        .unwrap()
        .ru = "СправочникОбъект.<Имя>".into();
    catalog
        .types
        .iter_mut()
        .find(|ty| ty.id == "value-table")
        .unwrap()
        .ru = "ТаблицаЗначений".into();
    let object = catalog
        .types
        .iter_mut()
        .find(|ty| ty.id == "catalog/object")
        .unwrap();
    object
        .methods
        .iter_mut()
        .find(|method| method.en == "Write")
        .unwrap()
        .description = Some("Записывает объект.".into());

    object
        .properties
        .iter_mut()
        .find(|property| property.en == "DeletionMark")
        .unwrap()
        .description = Some("Пометка удаления объекта.".into());
    catalog.types.sort_by(|left, right| left.id.cmp(&right.id));

    let scope = "Процедура Тест()\n\t";
    for (role, expected, missing) in [
        (
            ModuleRole::Manager,
            vec!["НайтиПоКоду", "НайтиПоНаименованию", "СоздатьЭлемент"],
            vec!["Записать"],
        ),
        (ModuleRole::Object, vec!["Записать"], vec!["НайтиПоКоду"]),
        (
            ModuleRole::Common,
            vec![],
            vec!["НайтиПоКоду", "СоздатьЭлемент", "Записать"],
        ),
    ] {
        let mut scoped = self::sources();
        scoped.role = Some(role);
        scoped.catalog = Some(catalog.clone());
        let result = completion(scope, scope.len(), &scoped).unwrap();
        for name in expected {
            assert!(
                result.items.iter().any(|item| item.label == name),
                "{role:?}: {name}"
            );
        }
        for name in missing {
            assert!(
                !result.items.iter().any(|item| item.label == name),
                "{role:?}: {name}"
            );
        }
        if role == ModuleRole::Object {
            let platform = PlatformCompletion {
                catalog: scoped.catalog.clone(),
                globals: Vec::new(),
            };
            for local in [
                "",
                "#Если Клиент И Не Клиент Тогда\nПроцедура Записать()\nКонецПроцедуры\n#КонецЕсли\n",
            ] {
                let call = format!("{local}{scope}Записать();\nКонецПроцедуры");
                let (item, _) =
                    hover_candidate(&call, local.len() + scope.len() + 1, &scoped).unwrap();
                let (_, doc) =
                    platform_hover_documentation(&platform, &item.method.unwrap(), None).unwrap();
                assert_eq!(doc.description.as_deref(), Some("Записывает объект."));
            }
        }
    }

    let mut manager_sources = self::sources();
    manager_sources.role = Some(ModuleRole::Manager);
    let mut manager_catalog = sources.catalog.clone().unwrap();
    let global = manager_catalog
        .types
        .iter_mut()
        .find(|ty| ty.id == "objects/Global context")
        .unwrap();
    let mut global_find = method("НайтиПоКоду", "FindByCode", "number");
    global_find.variants[0].returns[0].ty = TypeName::Primitive("Number".into());
    global.methods.push(global_find);
    manager_sources.catalog = Some(manager_catalog);
    let text = "Процедура Тест()\n    Результат = НайтиПоКоду(1);\nКонецПроцедуры";
    let (item, _) = hover_candidate(text, after(text, "Рез"), &manager_sources).unwrap();
    assert_eq!(item.detail.as_deref(), Some("Локальная переменная"));

    for body in ["Штрихкоды.Добавить().", "Row = Штрихкоды.Add();\nRow."]
    {
        let text = format!("Процедура Проверка()\n{body}");
        let result = completion(&text, text.len(), &sources).unwrap();
        for label in ["НомерСтроки", "LineNumber"] {
            let item = result
                .items
                .iter()
                .find(|item| item.label == label)
                .unwrap();
            assert_eq!(
                item.method.as_ref().unwrap().applied_owner.as_deref(),
                Some("Номенклатура")
            );
        }
        assert!(labels(&result).contains(&"Штрихкод"));
    }

    let table = "Таблица = Новый ТаблицаЗначений;\nТаблица.Колонки.Добавить(\"Артикул\");\n";
    let candidates = |body: &str| {
        let text = format!("Процедура Пример()\n{body}");
        let result = completion(&text, text.len(), &sources).unwrap();
        result
            .items
            .into_iter()
            .map(|item| item.label)
            .collect::<BTreeSet<_>>()
    };
    let manager = candidates("    Справочники.Номенклатура.");
    assert!(manager.contains("Проверить"));
    assert!(manager.contains("СоздатьЭлемент"));
    assert!(!manager.contains("Скрытая"));
    for (setup, expr, required, absent) in [
        (
            "",
            "Справочники.Банки.СоздатьЭлемент()",
            &["Код", "Наименование", "Записать", "КодДляПриёмки"][..],
            "НайтиПоКоду",
        ),
        (
            "",
            "Документы.Заказ.СоздатьДокумент()",
            &["Дата", "КодДокумента"],
            "КодДляПриёмки",
        ),
        (
            "",
            "Catalogs.Банки.FindByCode(\"1\").GetObject()",
            &["Записать", "КодДляПриёмки"],
            "FindByCode",
        ),
        (
            "СсылкаБанка = Catalogs.Банки.FindByCode(\"1\");\n",
            "СсылкаБанка.GetObject()",
            &["Записать", "КодДляПриёмки"],
            "GetObject",
        ),
        (
            table,
            "Таблица.Добавить()",
            &["Артикул", "Владелец"],
            "СоздатьЭлемент",
        ),
        (
            "",
            "СтрРазделить(\"а,б\", \",\")",
            &["Количество"],
            "Записать",
        ),
    ] {
        let direct = candidates(&format!("{setup}{expr}."));
        let assigned = candidates(&format!("{setup}Временная = {expr};\nВременная."));
        assert_eq!(assigned, direct, "{expr}");
        for member in required {
            assert!(assigned.contains(*member), "{expr}: {assigned:?}");
        }
        assert!(!assigned.contains(absent), "{expr}: {assigned:?}");
    }
    let setup = "Временная = Справочники.Банки.СоздатьЭлемент();\n";
    let switched = candidates(&format!(
        "{setup}Временная = Документы.Заказ.СоздатьДокумент();\nВременная."
    ));
    assert!(switched.contains("КодДокумента"));
    assert!(!switched.contains("КодДляПриёмки"));
    assert!(candidates(&format!("{setup}Временная = 1;\nВременная.")).is_empty());

    let text = format!("Процедура Пример()\n{setup}Сообщить(Временная);\nКонецПроцедуры");
    let hover = hover_candidate(&text, after(&text, "Сообщить("), &sources)
        .unwrap()
        .0;
    assert_eq!(hover.detail.as_deref(), Some("СправочникОбъект.Банки"));
    let catalog = sources.platform_catalog().unwrap();
    let docs = platform_documentation(
        Some(catalog),
        &[],
        "catalog/object",
        "ПометкаУдаления",
        None,
        None,
    )
    .unwrap();
    assert_eq!(docs.detail.as_deref(), Some("ПометкаУдаления: Boolean"));
    assert_eq!(
        docs.description.as_deref(),
        Some("Пометка удаления объекта.")
    );
    let docs = platform_documentation(Some(catalog), &[], "catalog/object", "Записать", None, None)
        .unwrap();
    assert_eq!(docs.detail.as_deref(), Some("Записать()"));
    assert_eq!(docs.description.as_deref(), Some("Записывает объект."));
    let types = |owner, name, object, language| {
        platform_documentation(
            Some(catalog),
            &[],
            owner,
            name,
            Some(object),
            Some(language),
        )
        .unwrap()
        .detail
        .unwrap()
    };
    assert_eq!(
        types(
            "catalog/manager",
            "СоздатьЭлемент",
            "Банки",
            ScriptVariant::Russian
        ),
        "СоздатьЭлемент() → СправочникОбъект.Банки",
    );
    assert_eq!(
        types(
            "catalog/ref",
            "ПолучитьОбъект",
            "Банки",
            ScriptVariant::Russian
        ),
        "ПолучитьОбъект() → СправочникОбъект.Банки",
    );
    assert_eq!(
        types(
            "document/manager",
            "CreateDocument",
            "Заказ",
            ScriptVariant::English
        ),
        "CreateDocument() → DocumentObject.Заказ",
    );
    assert_eq!(
        types(
            "catalog/object",
            "DeletionMark",
            "Банки",
            ScriptVariant::Russian
        ),
        "DeletionMark: Булево",
    );
    assert_eq!(
        types(
            "catalog/object",
            "ПометкаУдаления",
            "Банки",
            ScriptVariant::English
        ),
        "ПометкаУдаления: Boolean",
    );

    for (expr, expected) in [
        ("Справочники.", "Номенклатура"),
        ("Catalogs.AllRefsType().", "ContainsType"),
        ("Справочники.Номенклатура.", "НайтиПоКоду"),
        (r#"Catalogs.номенклатура.FindByCode("1")."#, "GetObject"),
        (
            r#"Справочники.Номенклатура.НайтиПоКоду("1").ПолучитьОбъект()."#,
            "Артикул",
        ),
    ] {
        let text = format!(
            "Процедура Пример()
    {expr}
КонецПроцедуры"
        );
        let result = completion(&text, after(&text, expr), &sources).unwrap();
        assert!(
            labels(&result).contains(&expected),
            "{expr}: {:?}",
            labels(&result)
        );
    }
    let shadow = "Процедура Пример(Справочники)
    Перем ОбщМод;
    Справочники.Банки.СоздатьЭлемент().
    Неизвестно = Справочники.Банки.СоздатьЭлемент();
    Неизвестно.
    ОбщМод.
    ОбщМод.Метод(
КонецПроцедуры";
    for site in ["СоздатьЭлемент().", "Неизвестно.", "    ОбщМод."] {
        let result = completion(shadow, after(shadow, site), &sources).unwrap();
        assert!(result.items.is_empty(), "{site}: {:?}", labels(&result));
    }
    assert!(signature_help(shadow, after(shadow, "ОбщМод.Метод("), &sources).is_none());

    let text = "Процедура Пример()
    Справочники.Номенклатура.НайтиПоКоду(\"1\").ПолучитьОбъект().
КонецПроцедуры";
    let result = completion(text, after(text, "ПолучитьОбъект()."), &sources).unwrap();
    let item = |name| result.items.iter().find(|item| item.label == name).unwrap();
    for (preferred, alternate) in [("Ref", "Ссылка"), ("DeletionMark", "ПометкаУдаления")]
    {
        assert!(item(preferred).recommendation.is_none(), "{preferred}");
        let recommendation = item(alternate).recommendation.unwrap();
        assert_eq!(recommendation.group, 1, "{alternate}");
        assert_eq!(recommendation.source, Some("scriptVariant"), "{alternate}");
    }
    assert!(item("Артикул").recommendation.is_none());

    for expr in [
        "Справочники.Отсутствует.",
        r#"Справочники.Валюты.НайтиПоКоду("1").Неизвестно()."#,
    ] {
        let text = format!(
            "Процедура Пример()
    {expr}
КонецПроцедуры"
        );
        assert!(completion(&text, after(&text, expr), &sources)
            .unwrap()
            .items
            .is_empty());
    }
}

#[test]
fn hover_distinguishes_a_documented_structure_field_from_a_local_namesake() {
    let text = r#"// Параметры:
//  Заказ - Структура:
//    * Сумма - Число - стоимость заказа
Процедура Показать(Заказ)
    Сумма = "локальное значение";
    Сообщить(Заказ.Сумма);
    Сообщить(Сумма);
КонецПроцедуры"#;
    let sources = sources();
    let field_offset = after(text, "Сообщить(Заказ.");
    let local_offset = text.rfind("Сообщить(Сумма").unwrap() + "Сообщить(".len();
    for (at, kind) in [
        (field_offset, CompletionKind::Field),
        (local_offset, CompletionKind::Variable),
    ] {
        let (HoverSubject::Candidate(item), range) = hover_subject(text, at, &sources).unwrap()
        else {
            panic!("expected a source symbol")
        };
        assert_eq!(range, at..at + "Сумма".len());
        assert_eq!(item.kind, kind);
        if kind == CompletionKind::Field {
            assert_eq!(item.detail.as_deref(), Some("Число · стоимость заказа"));
        }
    }
}

#[test]
fn completion_distinguishes_code_from_its_spelling_in_comments_and_strings() {
    let text = r#"Процедура Проверить()
    Сообщить("Сооб и ОбщМод.Мет");
    // Сооб и ОбщМод.Мет
    ОбщМод.Метод();
КонецПроцедуры"#;
    let sources = sources();
    for prefix in [
        "Сообщить(\"Сооб",
        "Сообщить(\"Сооб и ОбщМод.Мет",
        "// Сооб",
        "// Сооб и ОбщМод.Мет",
    ] {
        assert!(completion(text, after(text, prefix), &sources).is_none());
    }
    let globals = completion(text, after(text, "    Сооб"), &sources).unwrap();
    assert!(labels(&globals).contains(&"Сообщить"));
    let answer = completion(text, after(text, "    ОбщМод.Мет"), &sources).unwrap();
    assert_eq!(&text[answer.replaces.clone()], "Метод");
    assert_eq!(labels(&answer), ["Метод"]);
}

#[test]
fn bsl_doc_fields_survive_references_arrays_and_unsaved_edits() {
    let text = r#"// Параметры:
//   Ветка - см. Узлы
Процедура Обойти(Ветка)
    Записи = Узлы();
    Карта = Новый Соответствие;
    Карта.Вставить("Записи", Узлы());
    Имя = 1;
    Сообщить(Ветка[0].Данные.Имя);
    Сообщить(Записи[0].Данные.Имя);
    Сообщить(Карта["Записи"][0].Данные.Имя);
    Сообщить(Имя);
КонецПроцедуры

// Возвращаемое значение:
//    Массив из Структура - Узлы:
//     * Данные - см. ДанныеУзла - данные записи
Функция Узлы()
    Возврат Новый Массив;
КонецФункции

// Возвращаемое значение:
//    Структура:
//     * Имя - Строка - имя узла
Функция ДанныеУзла()
    Возврат Новый Структура;
КонецФункции"#;
    let sources = sources();
    for (field, ty, description) in [("Имя", "Строка", "имя узла"), ("Код", "Число", "код узла")]
    {
        let edited = text
            .replace("Данные.Имя", &format!("Данные.{field}"))
            .replace(
                "Имя - Строка - имя узла",
                &format!("{field} - {ty} - {description}"),
            );
        for receiver in ["Ветка", "Записи", r#"Карта["Записи"]"#] {
            let at = after(&edited, &format!("Сообщить({receiver}[0].Данные."));
            let answer = completion(&edited, at, &sources).unwrap();
            assert_eq!(labels(&answer), [field]);
            let (candidate, range) = hover_candidate(&edited, at, &sources).unwrap();
            assert_eq!(&edited[range], field);
            assert_eq!(candidate.detail, Some(format!("{ty} · {description}")));
        }
        for prefix in ["Процедура Обойти(", "    Записи"] {
            let at = after(&edited, prefix);
            let (item, _) = hover_candidate(&edited, at, &sources).unwrap();
            assert!(item
                .detail
                .unwrap()
                .contains("Данные · Структура · данные записи"));
        }
        let local_at = edited.rfind("Сообщить(Имя").unwrap() + "Сообщить(".len();
        let (local, _) = hover_candidate(&edited, local_at, &sources).unwrap();
        assert_eq!(local.kind, CompletionKind::Variable);
        assert_eq!(local.detail.as_deref(), Some("Число"));
    }
}

#[test]
fn common_module_documentation_resolves_nested_references_in_its_own_module() {
    let text = r#"// Returns:
//    Structure:
//     * Local - Number
Function Details()
EndFunction

Procedure Example()
    Info = Records.Build();
    Print(Info.Nested.Remote);
EndProcedure"#;
    let sources = sources();
    let at = after(text, "Print(Info.Nested.");
    let answer = completion(text, at, &sources).unwrap();
    assert_eq!(labels(&answer), ["Remote"]);
    let (item, _) = hover_candidate(text, at, &sources).unwrap();
    assert_eq!(
        item.detail.as_deref(),
        Some("String · from the declaring module")
    );
}

#[test]
fn unresolved_return_references_leave_body_inference_available() {
    let text = r#"// Returns:
//   see Missing
Function Create()
    Return New Array;
EndFunction

Procedure Example()
    Items = Create();
    Print(Items);
EndProcedure"#;
    let (item, _) = hover_candidate(text, after(text, "Print("), &sources()).unwrap();
    assert_eq!(item.detail.as_deref(), Some("Array"));
}

#[test]
fn documented_structure_return_keeps_nested_field_identity_after_assignment() {
    let text = r#"// Возвращаемое значение:
//   Структура:
//    * Клиент - Структура - данные клиента
//     ** Код - Строка - код клиента
Функция Карточка()
КонецФункции
Процедура Проверить()
    Запись = Карточка();
    Получатель = Запись.Клиент;
    Другая = Новый Структура("Код, Лишнее", 5, 2);
    Сообщить(Получатель.Код);
    Сообщить(Карточка().Клиент.Код);
    Сообщить(Другая.Код);
КонецПроцедуры"#;
    let src = sources();
    for prefix in ["Сообщить(Получатель.", "Сообщить(Карточка().Клиент."]
    {
        let at = after(text, prefix);
        let completion = completion(text, at, &src).unwrap();
        assert_eq!(labels(&completion), ["Код"]);
        let (hover, range) = hover_candidate(text, at, &src).unwrap();
        assert_eq!(&text[range], "Код");
        assert_eq!(hover.detail.as_deref(), Some("Строка · код клиента"));
    }
    let (other, _) = hover_candidate(text, after(text, "Сообщить(Другая."), &src).unwrap();
    assert_eq!(other.detail.as_deref(), Some("Число"));
}

#[test]
fn structure_alternatives_rank_shared_fields_before_branch_specific_fields() {
    let text = r#"Procedure Probe(Flag)
    Other = New Structure("Foreign", 1);
    If Flag Then
        Data = New Structure("Id, Price", 1, 100);
    Else
        Data = New Structure("Id, Note", 2, "ok");
    EndIf;
    Print(Data.Price);
EndProcedure"#;
    let at = after(text, "Print(Data.");
    let answer = completion(text, at, &sources()).unwrap();
    assert_eq!(labels(&answer), ["Id", "Note", "Price"]);
    let id = answer.items.iter().find(|i| i.label == "Id").unwrap();
    let price = answer.items.iter().find(|i| i.label == "Price").unwrap();
    assert!(id.rank < price.rank);
    let (hover, _) = hover_candidate(text, at, &sources()).unwrap();
    assert_eq!(hover.detail, price.detail);
    assert_eq!(hover.detail.as_deref(), Some("Число · Structure"));
}

#[test]
fn local_function_returns_only_its_constructed_structure_fields() {
    let text = r#"// Возвращаемое значение:
//   Структура
Function NewBox()
    Box = New Structure("Code", 2);
    Return Box;
EndFunction
Procedure Inspect()
    Unrelated = New Structure("Other", 1);
    Box = NewBox();
    Print(Box.Code);
EndProcedure"#;
    let offset = after(text, "Print(Box.");
    let answer = completion(text, offset, &sources()).unwrap();
    assert_eq!(labels(&answer), ["Code"]);
    let (hover, _) = hover_candidate(text, offset, &sources()).unwrap();
    assert_eq!(hover.detail.as_deref(), Some("Число"));
}

#[test]
fn structure_mixed_with_array_marks_the_field_with_its_receiver_type() {
    let text = r#"Процедура Проверить(Флаг)
    Чужая = Новый Структура("Артикул", 2);
    Если Флаг Тогда
        Данные = Новый Массив;
    Иначе
        Данные = Новый Структура("Цена", 1);
    КонецЕсли;
    Сообщить(Данные.Цена);
КонецПроцедуры"#;
    let at = after(text, "Сообщить(Данные.");
    let result = completion(text, at, &sources()).unwrap();
    assert!(!labels(&result).contains(&"Артикул"));
    let price = result.items.iter().find(|i| i.label == "Цена").unwrap();
    assert_eq!(price.detail.as_deref(), Some("Число · Структура"));
    assert_eq!(price.rank, 8);
    assert_eq!(
        hover_candidate(text, at, &sources()).unwrap().0.detail,
        price.detail
    );
}

#[test]
fn module_level_structure_insertions_preserve_their_value_types() {
    let text = r#"First = New Structure;
First.Insert("Value", 123);
Second = New Structure;
Second.Insert("Value", "other");
Second.Insert("Extra", True);
Print(First.Value);
Print(Second.Value);"#;
    for (prefix, value, extra) in [
        ("Print(First.", "Число", false),
        ("Print(Second.", "Строка", true),
    ] {
        let at = after(text, prefix);
        let answer = completion(text, at, &sources()).unwrap();
        assert_eq!(labels(&answer).contains(&"Extra"), extra);
        let (key, _) = hover_candidate(text, at, &sources()).unwrap();
        assert_eq!(key.detail.as_deref(), Some(value));
    }
}

#[test]
fn hover_reads_platform_type_descriptions_and_property_access_from_the_catalog() {
    use unica_bsl_types::{Property, PropertyAccess, Signature, TypeName, TypeRef};

    let property = |name: &str, description: &str, access| Property {
        ru: name.into(),
        en: name.into(),
        description: Some(description.into()),
        types: vec![TypeRef {
            ty: TypeName::Primitive("String".into()),
            element: None,
        }],
        access,
        contexts: Vec::new(),
    };
    let ty = |name: &str, description: &str, properties, enum_values, constructors| PlatformType {
        id: name.into(),
        ru: name.into(),
        en: name.into(),
        description: Some(description.into()),
        properties,
        constructors,
        enum_values,
        methods: Vec::new(),
        events: Vec::new(),
        collection_element: Vec::new(),
        contexts: Vec::new(),
    };
    let catalog = PlatformCatalog {
        platform: "fixture".into(),
        generator: 0,
        types: vec![ty(
            "Модель",
            "Объект для примера.",
            vec![
                property(
                    "Читаемое",
                    "Первое свойство.",
                    Some(PropertyAccess::ReadOnly),
                ),
                property(
                    "Изменяемое",
                    "Второе свойство.",
                    Some(PropertyAccess::ReadWrite),
                ),
                property("Обычное", "Третье свойство.", None),
            ],
            Vec::new(),
            vec![Signature {
                name: String::new(),
                params: Vec::new(),
                returns: Vec::new(),
            }],
        )],
    };
    let platform = PlatformCompletion {
        catalog: Some(catalog),
        globals: Vec::new(),
    };
    let sources = FixtureSources {
        catalog: platform.catalog.clone(),
        language: Some(ScriptVariant::Russian),
        ..sources()
    };
    let source = "Б = Новый Модель;\nА = Б.Читаемое;\nА = Б.Изменяемое;\nА = Б.Обычное;";
    let name = "Модель";
    let Some((HoverSubject::Method { doc, .. }, range)) =
        hover_subject(source, source.find(name).unwrap() + 1, &sources)
    else {
        panic!("missing documentation for {name}");
    };
    assert_eq!(&source[range], name);
    assert_eq!(doc.detail.as_deref(), Some("Модель()"));
    assert_eq!(doc.description.as_deref(), Some("Объект для примера."));
    for (name, description) in [
        (
            "Читаемое",
            "Первое свойство.\n\nРежим доступа: только чтение",
        ),
        (
            "Изменяемое",
            "Второе свойство.\n\nРежим доступа: чтение и запись",
        ),
        ("Обычное", "Третье свойство."),
    ] {
        let (item, range) =
            hover_candidate(source, source.find(name).unwrap() + 1, &sources).unwrap();
        assert_eq!(&source[range], name);
        let (_, doc) = platform_hover_documentation(
            &platform,
            &item.method.unwrap(),
            sources.display_language(),
        )
        .unwrap();
        assert_eq!(
            doc.detail.as_deref(),
            Some(format!("{name}: Строка").as_str())
        );
        assert_eq!(doc.description.as_deref(), Some(description));
    }
}

#[test]
fn cycle_and_exception_closers_follow_the_current_branch() {
    for (marked, closer, unwanted, expected) in [
        (
            "Procedure P()\n    While True Do\n        EndD¦; // Done\nEndProcedure",
            "EndDo",
            "Continue",
            "Procedure P()\n    While True Do\n    EndDo; // Done\nEndProcedure",
        ),
        (
            "Процедура П()\n    Пока Истина Цикл\n        КонецЦи¦; // Готово\nКонецПроцедуры",
            "КонецЦикла",
            "Продолжить",
            "Процедура П()\n    Пока Истина Цикл\n    КонецЦикла; // Готово\nКонецПроцедуры",
        ),
        (
            "Procedure P()\n    Try\n    Except\n        ¦\nEndProcedure",
            "EndTry",
            "Except",
            "Procedure P()\n    Try\n    Except\n    EndTry\nEndProcedure",
        ),
        (
            "Процедура П()\n    Попытка\n    Исключение\n        ¦\nКонецПроцедуры",
            "КонецПопытки",
            "Исключение",
            "Процедура П()\n    Попытка\n    Исключение\n    КонецПопытки\nКонецПроцедуры",
        ),
    ] {
        let offset = marked.find('¦').unwrap();
        let mut text = marked.replace('¦', "");
        let result = completion(&text, offset, &sources()).unwrap();
        assert!(!labels(&result).contains(&unwanted), "{marked}: {unwanted}");
        let item = result
            .items
            .iter()
            .find(|item| item.label == closer)
            .unwrap_or_else(|| panic!("{marked}: missing {closer}"));
        let edit = item.edit.as_ref().unwrap();
        text.replace_range(edit.replaces.clone(), &edit.new_text);
        assert_eq!(text, expected);
    }
}

#[test]
fn then_completion_enters_the_branch_and_closes_only_an_open_if() {
    for (marked, label, expected) in [
        (
            "Функция Ф(А)\n    Если А = 0 То¦\n    Возврат А;\nКонецФункции",
            "Тогда",
            "Функция Ф(А)\n    Если А = 0 Тогда\n        $0\n    КонецЕсли;\n    Возврат А;\nКонецФункции",
        ),
        (
            "Процедура П()\n    Если А = 0 То¦\n        Проверить();\n    КонецЕсли;\nКонецПроцедуры",
            "Тогда",
            "Процедура П()\n    Если А = 0 Тогда\n        $0\n        Проверить();\n    КонецЕсли;\nКонецПроцедуры",
        ),
        (
            "Процедура П()\n    Если А = 0 Тогда\n    ИначеЕсли А = 1 То¦\n        Проверить();\n    КонецЕсли;\nКонецПроцедуры",
            "Тогда",
            "Процедура П()\n    Если А = 0 Тогда\n    ИначеЕсли А = 1 Тогда\n        $0\n        Проверить();\n    КонецЕсли;\nКонецПроцедуры",
        ),
        (
            "Процедура П()\n    Если А То¦\n    Иначе\nКонецПроцедуры",
            "Тогда",
            "Процедура П()\n    Если А Тогда\n        $0\n    Иначе\nКонецПроцедуры",
        ),
        (
            "Procedure P()\r\n\tIf A = 0 Then\r\n\tElsIf A = 1 Th¦\r\nEndProcedure",
            "Then",
            "Procedure P()\r\n\tIf A = 0 Then\r\n\tElsIf A = 1 Then\r\n\t\t$0\r\n\tEndIf;\r\nEndProcedure",
        ),
        (
            "Процедура П()\n    Если Внешнее Тогда\n        Если Внутреннее То¦\n    КонецЕсли;\nКонецПроцедуры",
            "Тогда",
            "Процедура П()\n    Если Внешнее Тогда\n        Если Внутреннее Тогда\n            $0\n        КонецЕсли;\n    КонецЕсли;\nКонецПроцедуры",
        ),
    ] {
        let offset = marked.find('¦').expect("cursor marker");
        let mut text = marked.replace('¦', "");
        let answer = completion(&text, offset, &sources()).expect("completion");
        let item = answer.items.iter().find(|item| item.label == label).expect(label);
        assert_eq!(item.kind, CompletionKind::Keyword, "{marked}");
        let edit = item.edit.as_ref().expect("keyword edit with a snippet");
        assert_eq!(edit.new_text, label, "{marked}");
        let snippet = edit.snippet_text.as_deref().expect("branch body snippet");
        text.replace_range(edit.replaces.clone(), snippet);
        assert_eq!(text, expected, "{marked}");
    }
}

#[test]
fn completion_follows_platform_collection_elements() {
    use unica_bsl_types::{Method, Property, PropertyAccess, TypeRef};

    let link = |id: &str| TypeRef {
        ty: TypeName::Context(id.into()),
        element: None,
    };
    let property = |name: &str, types| Property {
        ru: String::new(),
        en: name.into(),
        description: None,
        types,
        access: Some(PropertyAccess::ReadOnly),
        contexts: Vec::new(),
    };
    let ty = |name: &str, properties, element: Option<&str>| PlatformType {
        id: name.into(),
        ru: String::new(),
        en: name.into(),
        description: None,
        properties,
        enum_values: Vec::new(),
        methods: Vec::new(),
        events: Vec::new(),
        constructors: Vec::new(),
        collection_element: element.map(link).into_iter().collect(),
        contexts: Vec::new(),
    };
    let mut array = ty("Array", vec![], None);
    array.methods.push(Method {
        ru: String::new(),
        en: "Add".into(),
        description: None,
        variants: Vec::new(),
        contexts: Vec::new(),
        server_call: false,
    });
    let mut sources = sources();
    sources.catalog = Some(PlatformCatalog {
        platform: "fixture".into(),
        generator: 0,
        types: vec![
            array,
            ty(
                "KeyAndValue",
                vec![property("Key", vec![]), property("Value", vec![])],
                None,
            ),
            ty("Map", vec![], Some("KeyAndValue")),
            ty("Structure", vec![], Some("KeyAndValue")),
            ty("ValueList", vec![], Some("ValueListItem")),
            ty(
                "ValueListItem",
                vec![property("Presentation", vec![]), property("Value", vec![])],
                None,
            ),
            ty(
                "ValueTable",
                vec![property(
                    "Columns",
                    vec![link("ValueTableColumnCollection")],
                )],
                None,
            ),
            ty(
                "ValueTableColumn",
                vec![
                    property(
                        "Name",
                        vec![TypeRef {
                            ty: TypeName::Primitive("String".into()),
                            element: None,
                        }],
                    ),
                    property("Title", vec![]),
                ],
                None,
            ),
            ty(
                "ValueTableColumnCollection",
                vec![],
                Some("ValueTableColumn"),
            ),
        ],
    });

    let keyed = r#"Collection = New {name};
Collection.Insert("Array", New Array);
Collection.Insert("Table", New ValueTable);
Result = Collection[{key}]."#;
    for name in ["Map", "Structure"] {
        for (key, has_columns) in [(r#""Array""#, false), ("DynamicKey", true)] {
            let text = keyed.replace("{name}", name).replace("{key}", key);
            let answer = completion(&text, text.len(), &sources).unwrap();
            let has = |label| answer.items.iter().any(|item| item.label == label);
            assert!(has("Add"), "{text}: {:?}", answer.items);
            assert_eq!(has("Columns"), has_columns, "{text}: {:?}", answer.items);
        }
    }

    for (body, fields) in [
        (
            "Collection = New Map;\nFor Each Item In Collection Do\nItem.|\nEndDo;",
            ["Key", "Value"],
        ),
        (
            "Collection = New Structure;\nFor Each Item In Collection Do\nItem.|\nEndDo;",
            ["Key", "Value"],
        ),
        (
            "Collection = New ValueList;\nFor Each Item In Collection Do\nItem.|\nEndDo;",
            ["Presentation", "Value"],
        ),
        (
            "Collection = New ValueList;\nCollection[0].|",
            ["Presentation", "Value"],
        ),
        (
            "Table = New ValueTable;\nTable.Columns[0].|",
            ["Name", "Title"],
        ),
    ] {
        let text = body.to_owned();
        let offset = text.find('|').unwrap();
        let text = text.replace('|', "");
        let answer = completion(&text, offset, &sources).unwrap();
        for field in fields {
            assert!(
                answer.items.iter().any(|item| item.label == field),
                "{field} is missing for {body}: {:?}",
                answer.items
            );
        }
    }

    let map = r#"Collection = New Map;
Collection.Insert("Key", New Array);
Collection.Insert("key", New ValueTable);
Collection.Insert("Unknown", UnknownFn());"#;
    for (key, has_add, has_columns) in [
        (r#""Key""#, true, false),
        (r#""key""#, false, true),
        ("UnknownKey", true, true),
        ("0", false, false),
    ] {
        let text = format!("{map}\nResult = Collection[{key}].");
        let answer = completion(&text, text.len(), &sources).unwrap();
        let has = |label| answer.items.iter().any(|item| item.label == label);
        assert_eq!(has("Add"), has_add, "{text}: {:?}", answer.items);
        assert_eq!(has("Columns"), has_columns, "{text}: {:?}", answer.items);
    }
    let overwritten = format!(
        r#"{map}
Collection["Key"] = New ValueTable;
Result = Collection["Key"]."#
    );
    let answer = completion(&overwritten, overwritten.len(), &sources).unwrap();
    assert_eq!(labels(&answer), ["Columns"]);

    let source = "Table = New ValueTable;\nResult = Table.Columns[0].Nxxx + 1;";
    let cursor = after(source, ".N");
    let before = source.replace("Table.Columns[0]", "Collection[0]");
    let previous = format!("Collection = New ValueList;\n{before}");
    let previous_answer = completion(&previous, after(&previous, ".N"), &sources).unwrap();
    assert!(!previous_answer
        .items
        .iter()
        .any(|item| item.label == "Name"));
    let answer = completion(source, cursor, &sources).unwrap();
    assert!(answer.items.iter().any(|item| item.label == "Name"));
    assert_eq!(&source[answer.replaces.clone()], "Nxxx");
    let mut edited = source.to_owned();
    edited.replace_range(answer.replaces, "Name");
    assert!(edited.ends_with("Table.Columns[0].Name + 1;"));
    let (candidate, range) = hover_candidate(&edited, cursor, &sources).unwrap();
    assert_eq!(&edited[range], "Name");
    let platform = PlatformCompletion {
        catalog: sources.catalog,
        globals: Vec::new(),
    };
    let (_, doc) = platform_hover_documentation(
        &platform,
        &candidate.method.unwrap(),
        Some(ScriptVariant::English),
    )
    .unwrap();
    assert_eq!(doc.detail.as_deref(), Some("Name: String"));
}

#[test]
fn broad_ranked_scope_computes_recommendations_only_for_possible_matches() {
    use std::cell::{Cell, RefCell};

    struct BroadScope {
        count: usize,
        ranked: bool,
        recommended: RefCell<Vec<String>>,
        scope_size: Cell<usize>,
    }

    impl CompletionSources for BroadScope {
        fn manager_module_text(&self, _: &str, _: &str) -> Option<String> {
            None
        }
        fn module_owner(&self) -> Option<ModuleOwner> {
            None
        }
        fn cancelled(&self) -> bool {
            false
        }
        fn metadata_names(&self, kind: &str) -> Vec<String> {
            if kind != "CommonModule" {
                return Vec::new();
            }
            (0..self.count)
                .map(|index| format!("Unrelated{index}"))
                .chain(["МодульДанных", "МногоДокументов", "Справочники"].map(str::to_owned))
                .collect()
        }
        fn object_members(&self, _: &str, _: &str) -> Option<ObjectMembers> {
            None
        }
        fn common_module_text(&self, _: &str) -> Option<String> {
            None
        }
        fn platform_members(&self) -> &[PlatformMember] {
            &[]
        }
        fn platform_name_preference(&self) -> Option<PlatformNamePreference> {
            self.ranked
                .then_some(PlatformNamePreference::ClientLocale(ScriptVariant::Russian))
        }
        fn common_module_recommendations(
            &self,
            names: &[String],
            scope_size: usize,
        ) -> Vec<Option<CompletionRecommendation>> {
            self.recommended.replace(names.to_vec());
            self.scope_size.set(scope_size);
            vec![None; names.len()]
        }
    }

    let text = "Procedure Probe()\n    Unrelated0 = 0;\n    МдSuffix\nEndProcedure";
    let offset = text.find("Suffix").unwrap();
    let mut sources = BroadScope {
        count: 2_010,
        ranked: true,
        recommended: RefCell::default(),
        scope_size: Cell::default(),
    };
    let original = completion(text, offset, &sources).unwrap();
    assert_eq!(
        sources.recommended.borrow().first().map(String::as_str),
        Some("Unrelated0")
    );
    assert_eq!(
        original
            .items
            .iter()
            .find(|item| item.label == "Unrelated0")
            .unwrap()
            .kind,
        CompletionKind::Variable
    );
    let filtered = completion_with_filter(text, offset, &sources, Some("Мд")).unwrap();
    assert_eq!(filtered.unfiltered_item_count, Some(original.items.len()));
    assert_eq!(sources.scope_size.get(), 2_013);
    assert_eq!(filtered.replaces, original.replaces);
    assert_eq!(
        *sources.recommended.borrow(),
        ["МодульДанных", "МногоДокументов"]
    );
    assert_eq!(
        filtered.items,
        original
            .items
            .iter()
            .filter(|item| {
                item.kind != CompletionKind::Module
                    || ["МодульДанных", "МногоДокументов"].contains(&item.label.as_str())
            })
            .cloned()
            .collect::<Vec<_>>()
    );
    assert_eq!(
        completion_with_filter(text, offset, &sources, Some("М")).unwrap(),
        original
    );

    sources.ranked = false;
    assert_eq!(
        completion_with_filter(text, offset, &sources, Some("Мд")).unwrap(),
        completion(text, offset, &sources).unwrap()
    );
    sources.ranked = true;
    sources.count = 20;
    assert_eq!(
        completion_with_filter(text, offset, &sources, Some("Мд")).unwrap(),
        completion(text, offset, &sources).unwrap()
    );
}
