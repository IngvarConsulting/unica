use roxmltree::{Document, Node};

use unica_address::source_target::MetadataAddress;
use unica_metadata::{
    DateFractions, MetadataKind, MetadataType, MetadataTypeVariant, NumberSign, StringLengthMode,
};

fn fresh_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn direct_child_names<'a>(node: Node<'a, '_>) -> Vec<&'a str> {
    node.children()
        .filter(Node::is_element)
        .map(|child| child.tag_name().name())
        .collect()
}

#[test]
fn typed_minimal_catalog_emits_non_hierarchical_platform_shape() {
    let (xml, _) = crate::template_catalog::minimal_metadata_xml_for_tests(
        MetadataKind::ChartOfAccounts,
        "Accounts",
    )
    .expect("typed ChartOfAccounts template");
    let document = Document::parse(&xml).unwrap();
    let properties = document
        .descendants()
        .find(|node| node.tag_name().name() == "ChartOfAccounts")
        .and_then(|node| unica_xml_format::read::child_element(node, "Properties"))
        .unwrap();

    assert_eq!(
        direct_child_names(properties),
        [
            "Name",
            "Synonym",
            "Comment",
            "UseStandardCommands",
            "IncludeHelpInContents",
            "BasedOn",
            "ExtDimensionTypes",
            "MaxExtDimensionCount",
            "CodeMask",
            "CodeLength",
            "DescriptionLength",
            "CodeSeries",
            "CheckUnique",
            "DefaultPresentation",
            "StandardAttributes",
            "Characteristics",
            "StandardTabularSections",
            "PredefinedDataUpdate",
            "EditType",
            "QuickChoice",
            "ChoiceMode",
            "InputByString",
            "SearchStringModeOnInputByString",
            "FullTextSearchOnInputByString",
            "ChoiceDataGetModeOnInputByString",
            "CreateOnInput",
            "ChoiceHistoryOnInput",
            "DefaultObjectForm",
            "DefaultListForm",
            "DefaultChoiceForm",
            "AuxiliaryObjectForm",
            "AuxiliaryListForm",
            "AuxiliaryChoiceForm",
            "AutoOrderByCode",
            "OrderLength",
            "DataLockFields",
            "DataLockControlMode",
            "FullTextSearch",
            "DataHistory",
            "UpdateDataHistoryImmediatelyAfterWrite",
            "ExecuteAfterWriteDataHistoryVersionProcessing",
            "ObjectPresentation",
            "ExtendedObjectPresentation",
            "ListPresentation",
            "ExtendedListPresentation",
            "Explanation",
        ],
        "{xml}"
    );
    assert!(
        unica_xml_format::read::child_element(properties, "Hierarchical").is_none(),
        "{xml}"
    );
    assert_eq!(
        unica_xml_format::read::child_direct_text(properties, "MaxExtDimensionCount").as_deref(),
        Some("0")
    );
}

#[test]
fn typed_minimal_templates_cover_all_public_add_kinds() {
    for kind in MetadataKind::ALL {
        let (xml, _) =
            crate::template_catalog::minimal_metadata_xml_for_tests(*kind, "Evidence").unwrap();
        let document = Document::parse(&xml).unwrap();
        assert_eq!(
            document.root_element().tag_name().name(),
            "MetaDataObject",
            "{}",
            kind.as_str()
        );
        assert!(
            crate::template_catalog::metadata_generated_types_8_3_27(kind.as_str()).is_some(),
            "{}",
            kind.as_str()
        );
    }
}

#[test]
fn minimal_templates_emit_child_objects_only_where_the_kind_declares_them() {
    // 8.3.27 refuses to import a descriptor carrying `ChildObjects` for a kind
    // that has no child collection: `document format error: unexpected read
    // property. Current property: ChildObjects, expected property: <Kind>`.
    // The childless set is measured against a real 8.3.27 dump — across 12k
    // descriptors every kind is all-or-nothing, never mixed — and confirmed by
    // the exact platform gate, where every other kind imports with the element.
    const CHILDLESS: &[MetadataKind] = &[
        MetadataKind::CommandGroup,
        MetadataKind::CommonModule,
        MetadataKind::Constant,
        MetadataKind::DefinedType,
        MetadataKind::EventSubscription,
        MetadataKind::ScheduledJob,
    ];

    for kind in MetadataKind::ALL {
        let (xml, _) =
            crate::template_catalog::minimal_metadata_xml_for_tests(*kind, "Evidence").unwrap();
        let document = Document::parse(&xml).unwrap();
        let object = document
            .root_element()
            .children()
            .find(Node::is_element)
            .unwrap();

        let emitted = unica_xml_format::read::child_element(object, "ChildObjects").is_some();
        assert_eq!(
            emitted,
            !CHILDLESS.contains(kind),
            "{} emitted ChildObjects={emitted}: {xml}",
            kind.as_str()
        );
    }
}

#[test]
fn business_process_template_names_its_mandatory_task() {
    // 8.3.27 refuses to import a business process without a task:
    // `БизнесПроцесс.<Имя> - Business process task not selected`.
    let context = crate::template_catalog::MinimalTemplateContext::<()> {
        chart_of_accounts: None,
        chart_of_calculation_types: None,
        task: Some("Task.CorpusTask".to_string()),
        registered_documents: vec![],
        method_name: None,
        event_source: None,
        event_handler: None,
        event: Some("BeforeWrite"),
        dependencies: Vec::new(),
        language: "ru".to_string(),
        new_language_code: None,
    };
    let (xml, _) = crate::template_catalog::minimal_metadata_xml(
        unica_metadata::CreatableKind::Typed(MetadataKind::BusinessProcess),
        "Evidence",
        "2.20",
        &context,
        fresh_uuid,
    )
    .unwrap();
    assert!(
        xml.contains("<Task>Task.CorpusTask</Task>"),
        "business process template must reference the registered task: {xml}"
    );
}

#[test]
fn document_journal_template_registers_its_mandatory_document() {
    // 8.3.27 refuses to import a journal with no registered documents:
    // `ЖурналДокументов.<Имя> - No recorded documents specified for log`.
    let context = crate::template_catalog::MinimalTemplateContext::<()> {
        chart_of_accounts: None,
        chart_of_calculation_types: None,
        task: None,
        registered_documents: vec!["Document.CorpusDocument".to_string()],
        method_name: None,
        event_source: None,
        event_handler: None,
        event: Some("BeforeWrite"),
        dependencies: Vec::new(),
        language: "ru".to_string(),
        new_language_code: None,
    };
    let (xml, _) = crate::template_catalog::minimal_metadata_xml(
        unica_metadata::CreatableKind::Typed(MetadataKind::DocumentJournal),
        "Evidence",
        "2.20",
        &context,
        fresh_uuid,
    )
    .unwrap();
    assert!(
        xml.contains(
            "<RegisteredDocuments>\r\n\t\t\t\t<xr:Item xsi:type=\"xr:MDObjectRef\">Document.CorpusDocument</xr:Item>\r\n\t\t\t</RegisteredDocuments>"
        ),
        "journal template must register the document: {xml}"
    );
    assert!(!xml.contains("<RegisteredDocuments/>"), "{xml}");
}

/// rule: INV.SOURCE.MINIMAL-REGISTER-HAS-NO-INVENTED-RESOURCE
#[test]
fn minimal_templates_never_invent_content() {
    // Выдуманный ресурс — молчаливое решение за вызывающего, которое почти
    // всегда переделывают, а в выгрузке остаётся мусором.
    for kind in [
        MetadataKind::AccountingRegister,
        MetadataKind::CalculationRegister,
    ] {
        let (xml, _) =
            crate::template_catalog::minimal_metadata_xml_for_tests(kind, "Evidence").unwrap();
        assert!(
            !xml.contains("<Resource"),
            "{} invented a resource: {xml}",
            kind.as_str()
        );
    }
}

#[test]
fn generated_synonym_separates_digits_from_the_words_around_them() {
    for (name, synonym) in [
        ("СуммаЗакупокЗа30Дней", "Сумма закупок за 30 дней"),
        ("SumOfPurchasesFor30Days", "Sum of purchases for 30 days"),
        ("Строка1", "Строка 1"),
        ("Версия20250101", "Версия 20250101"),
        ("ДатаНачала", "Дата начала"),
        ("Товар", "Товар"),
        ("", ""),
    ] {
        assert_eq!(
            crate::template_catalog::split_meta_camel_case(name),
            synonym,
            "{name}"
        );
    }
}

#[test]
fn typed_value_type_groups_platform_tags_before_qualifiers() {
    let value_type = MetadataType {
        variants: vec![
            MetadataTypeVariant::DefinedType {
                metadata_path: MetadataAddress::parse_logical("DefinedType.Money").unwrap(),
            },
            MetadataTypeVariant::String {
                length: 100,
                allowed_length: StringLengthMode::Variable,
            },
            MetadataTypeVariant::Number {
                digits: 15,
                fraction: 2,
                sign: NumberSign::Any,
            },
            MetadataTypeVariant::Date {
                fractions: DateFractions::DateTime,
            },
        ],
    };
    let mut lines = Vec::new();
    crate::xml_model::emit_meta_typed_value_type(&mut lines, "", &value_type);
    let xml = lines.join("");

    let concrete = xml.find("<v8:Type>xs:string</v8:Type>").unwrap();
    let type_set = xml
        .find("<v8:TypeSet>cfg:DefinedType.Money</v8:TypeSet>")
        .unwrap();
    let number = xml.find("<v8:NumberQualifiers>").unwrap();
    let string = xml.find("<v8:StringQualifiers>").unwrap();
    let date = xml.find("<v8:DateQualifiers>").unwrap();
    assert!(concrete < type_set && type_set < number && number < string && string < date);
}

#[test]
fn typed_auxiliary_xml_matches_platform_fixtures() {
    let exchange =
        crate::template_catalog::minimal_auxiliary_files(MetadataKind::ExchangePlan, "2.20");
    assert_eq!(exchange.len(), 1);
    assert_eq!(
        exchange[0].2.replace("\r\n", "\n"),
        include_str!(
            "../../../../tests/fixtures/formats/platform_xml/2.20/exchange_plan/Content.xml"
        )
        .replace("\r\n", "\n")
    );

    let process =
        crate::template_catalog::minimal_auxiliary_files(MetadataKind::BusinessProcess, "2.20");
    assert_eq!(process.len(), 1);
    assert!(process[0].2.contains("<GraphicalSchema "));
    assert!(process[0].2.contains("<Items/>"));
}

/// Новая группа команд совпадает с той, что создаёт Конфигуратор 8.3.27
/// с умолчаниями. Различаются идентификатор объекта и синоним: эталон создан
/// без интерфейса, а `object.create` у всех видов выводит синоним из имени.
#[test]
fn command_group_template_matches_configurator_defaults() {
    let platform = include_str!(
        "../../../../tests/fixtures/formats/platform_xml/2.20/command_group/CommandGroup.xml"
    )
    .replace("\r\n", "\n");
    let (xml, _) = crate::template_catalog::minimal_metadata_xml_for_tests(
        MetadataKind::CommandGroup,
        "ГруппаКоманд1",
    )
    .unwrap();
    let uuid = |text: &str| {
        let start = text.find(" uuid=\"").unwrap() + 7;
        text[start..start + 36].to_string()
    };
    let xml = xml
        .replace("\r\n", "\n")
        .replace(&uuid(&xml), &uuid(&platform));
    let synonym = "\t\t\t<Synonym>\n\t\t\t\t<v8:item>\n\t\t\t\t\t<v8:lang>ru</v8:lang>\n\
                   \t\t\t\t\t<v8:content>Группа команд 1</v8:content>\n\t\t\t\t</v8:item>\n\
                   \t\t\t</Synonym>";
    assert!(xml.contains(synonym), "{xml}");
    let xml = xml.replace(synonym, "\t\t\t<Synonym/>");
    assert_eq!(
        xml.trim_start_matches('\u{feff}'),
        platform.trim_start_matches('\u{feff}')
    );
}
