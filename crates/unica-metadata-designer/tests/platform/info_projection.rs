use unica_address::source_target::MetadataAddress;
use unica_metadata::{MetaDiagnosticCode, MetadataKind};

fn project(xml: &str, kind: MetadataKind, metadata_path: &str) -> serde_json::Value {
    let document = roxmltree::Document::parse(xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let properties = unica_xml_format::read::child_element(object, "Properties");
    let child_objects = unica_xml_format::read::child_element(object, "ChildObjects");
    let target = MetadataAddress::parse_logical(metadata_path).unwrap();
    let mut diagnostics = Vec::new();
    let details = crate::info_projection::project_meta_info_details(
        kind,
        properties,
        child_objects,
        &target,
        &mut diagnostics,
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    serde_json::to_value(details).unwrap()["details"].clone()
}

/// Фикстура в обоих концах строк. В репозитории она хранится в LF без BOM,
/// Git для Windows выписывает её с CRLF, а сырая выгрузка 8.3.27 тоже пишет
/// CRLF (см. `staged_dump_roots`). Поэтому пробы с переводом строки строятся
/// от конца строки варианта и проверяются в обоих вариантах на любой ОС,
/// а не в том, что выписал checkout.
fn line_ending_variants(fixture: &str) -> [(&'static str, String); 2] {
    let lf = fixture.replace("\r\n", "\n");
    let crlf = lf.replace('\n', "\r\n");
    [("\n", lf), ("\r\n", crlf)]
}

#[test]
fn report_profile_observes_the_tracked_auxiliary_variant_form() {
    let xml = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/unica_mcp_script_parity/bsp/meta/Reports/",
        "АнализВерсийОбъектов.xml"
    ));
    let document = roxmltree::Document::parse(xml.trim_start_matches('\u{feff}')).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let properties = unica_xml_format::read::child_element(object, "Properties");

    crate::info_projection::validate_meta_info_profile(MetadataKind::Report, properties, None)
        .unwrap();
    let projected = serde_json::to_value(crate::info::typed_properties(
        properties,
        MetadataKind::Report,
    ))
    .unwrap()
    .as_array()
    .unwrap()
    .clone();
    assert!(projected
        .iter()
        .any(|property| { property["key"] == "AuxiliaryVariantForm" && property["value"] == "" }));
}

fn project_declarations(xml: &str, kind: MetadataKind, metadata_path: &str) -> serde_json::Value {
    let document = roxmltree::Document::parse(xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let target = MetadataAddress::parse_logical(metadata_path).unwrap();
    let mut diagnostics = Vec::new();
    let declarations = crate::info_projection::project_meta_info_declarations(
        kind,
        unica_xml_format::read::child_element(object, "Properties"),
        &target,
        &mut diagnostics,
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    serde_json::to_value(declarations).unwrap()
}

#[test]
fn scheduled_job_details_split_the_logical_common_module_method() {
    let xml = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/meta_info/edge/scheduled-job.xml"
    ));

    let details = project(xml, MetadataKind::ScheduledJob, "ScheduledJob.MonthClose");

    assert_eq!(
        details["method"],
        serde_json::json!({
            "metadataPath": "CommonModule.MonthClose",
            "method": "RunScheduled"
        })
    );
}

#[test]
fn scheduled_job_rejects_a_two_part_value_that_is_not_a_common_module_method() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses"><ScheduledJob><Properties><Name>Invalid</Name><MethodName>Catalog.Items</MethodName></Properties></ScheduledJob></MetaDataObject>"#;
    let document = roxmltree::Document::parse(xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let target = MetadataAddress::parse_logical("ScheduledJob.Invalid").unwrap();
    let mut diagnostics = Vec::new();

    let value = serde_json::to_value(crate::info_projection::project_meta_info_details(
        MetadataKind::ScheduledJob,
        unica_xml_format::read::child_element(object, "Properties"),
        None,
        &target,
        &mut diagnostics,
    ))
    .unwrap();

    assert!(value["details"]["method"].is_null());
    assert_eq!(diagnostics[0].field.as_deref(), Some("details.method"));
}

#[test]
fn calculation_register_details_keep_the_schedule_triple_at_its_real_owner() {
    let xml = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/meta_info/edge/calculation-register.xml"
    ));

    let details = project(
        xml,
        MetadataKind::CalculationRegister,
        "CalculationRegister.Payroll",
    );

    assert_eq!(
        details["schedule"],
        serde_json::json!({
            "register": "InformationRegister.WorkSchedules",
            "valueField": "InformationRegister.WorkSchedules.Resource.DayValue",
            "dateField": "InformationRegister.WorkSchedules.Dimension.Date"
        })
    );

    let document = roxmltree::Document::parse(xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    assert!(crate::info_projection::validate_meta_info_profile(
        MetadataKind::CalculationRegister,
        unica_xml_format::read::child_element(object, "Properties"),
        unica_xml_format::read::child_element(object, "ChildObjects"),
    )
    .is_ok());
}

#[test]
fn http_service_details_preserve_templates_and_methods() {
    let xml = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/meta_info/edge/http-service.xml"
    ));

    let details = project(xml, MetadataKind::HTTPService, "HTTPService.ExternalAPI");

    assert_eq!(
        details["urlTemplates"],
        serde_json::json!([{
            "name": "Metrics",
            "template": "/v1/kpi/",
            "methods": [{
                "name": "Get",
                "httpMethod": "GET",
                "handler": "MetricsGet"
            }]
        }])
    );
}

/// Конфигуратор 8.3.27 пишет у шаблона и метода `Synonym` и `<Comment/>`
/// всегда, даже пустыми: так устроены все 55 шаблонов и 61 метод локальной
/// выгрузки. Без них разбор отвечал `urlTemplates: null`, и `view` не видел
/// ни одного шаблона настоящего сервиса.
#[test]
fn http_service_details_accept_the_configurator_synonym_and_comment() {
    let xml = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/meta_info/edge/http-service-configurator.xml"
    ));

    let details = project(xml, MetadataKind::HTTPService, "HTTPService.ПроверкаСвязи");

    assert_eq!(
        details["urlTemplates"],
        serde_json::json!([
            {
                "name": "Пинг",
                "template": "/ping/",
                "methods": [{"name": "GET", "httpMethod": "GET", "handler": "ПингGET"}]
            },
            {
                "name": "ПринятьДанные",
                "template": "/data/{id}/",
                "methods": [{"name": "POST", "httpMethod": "POST", "handler": "ПринятьДанныеPOST"}]
            }
        ])
    );
}

#[test]
fn http_service_descriptive_properties_still_reject_nested_markup() {
    let target = MetadataAddress::parse_logical("HTTPService.ПроверкаСвязи").unwrap();
    for (eol, original) in line_ending_variants(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/meta_info/edge/http-service-configurator.xml"
    ))) {
        for (field, xml) in [
            (
                "details.urlTemplates[0].comment",
                original.replacen(
                    &format!("<Comment/>{eol}\t\t\t\t\t<Template>"),
                    &format!("<Comment><Hidden/></Comment>{eol}\t\t\t\t\t<Template>"),
                    1,
                ),
            ),
            (
                "details.urlTemplates[0].synonym",
                original.replacen(
                    "<v8:content>Пинг</v8:content>",
                    "<v8:content><Hidden/></v8:content>",
                    1,
                ),
            ),
            (
                "details.urlTemplates[0].methods[0].comment",
                original.replacen(
                    &format!("<Comment/>{eol}\t\t\t\t\t\t\t<HTTPMethod>"),
                    &format!("<Comment><Hidden/></Comment>{eol}\t\t\t\t\t\t\t<HTTPMethod>"),
                    1,
                ),
            ),
            (
                "details.urlTemplates[0].methods[0].synonym",
                original.replacen(
                    "<v8:content>GET</v8:content>",
                    "<v8:content><Hidden/></v8:content>",
                    1,
                ),
            ),
        ] {
            assert_ne!(
                xml, original,
                "{field}: the probe must change the {eol:?} fixture"
            );
            let document = roxmltree::Document::parse(&xml).unwrap();
            let object = document.root_element().first_element_child().unwrap();
            let mut diagnostics = Vec::new();

            let value = serde_json::to_value(crate::info_projection::project_meta_info_details(
                MetadataKind::HTTPService,
                unica_xml_format::read::child_element(object, "Properties"),
                unica_xml_format::read::child_element(object, "ChildObjects"),
                &target,
                &mut diagnostics,
            ))
            .unwrap();

            assert!(
                value["details"]["urlTemplates"].is_null(),
                "{field} ({eol:?}): {value}"
            );
            assert_eq!(diagnostics.len(), 1, "{field} ({eol:?}): {diagnostics:?}");
            assert_eq!(diagnostics[0].field.as_deref(), Some(field));
        }
    }
}

/// rule: INV.SOURCE.XDTO-EXPANDED-TYPE-NAME
#[test]
fn web_service_details_preserve_packages_operations_and_expanded_qnames() {
    let xml = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/meta_info/edge/web-service.xml"
    ));

    let details = project(xml, MetadataKind::WebService, "WebService.Exchange");

    assert_eq!(
        details["xdtoPackages"],
        serde_json::json!([
            {"kind": "package", "metadataPath": "XDTOPackage.Exchange"},
            {"kind": "namespace", "namespace": "http://v8.1c.ru/8.1/data/core"}
        ])
    );
    assert_eq!(
        details["operations"],
        serde_json::json!([{
            "name": "Send",
            "returnType": {
                "namespace": "http://www.w3.org/2001/XMLSchema",
                "localName": "boolean"
            },
            "nillable": false,
            "transactioned": true,
            "procedure": "SendData",
            "parameters": [{
                "name": "Payload",
                "type": {"namespace": "urn:example:service", "localName": "Payload"},
                "nillable": true,
                "direction": "in"
            }]
        }])
    );
}

/// Конфигуратор 8.3.27 пишет у операции `Synonym`, `<Comment/>` и
/// `DataLockControlMode`, а у параметра `Synonym` и `<Comment/>` всегда:
/// так устроены все 192 операции и 523 параметра локальной выгрузки. Без них
/// разбор отвечал `operations: null`, и `view` не открывал операцию.
#[test]
fn web_service_details_accept_the_configurator_operation_properties() {
    let xml = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/meta_info/edge/web-service-configurator.xml"
    ));

    let details = project(xml, MetadataKind::WebService, "WebService.ОбменДанными");

    let xs = |local_name: &str| serde_json::json!({"namespace": "http://www.w3.org/2001/XMLSchema", "localName": local_name});
    assert_eq!(
        details["operations"],
        serde_json::json!([
            {
                "name": "Пинг",
                "returnType": xs("string"),
                "nillable": false,
                "transactioned": false,
                "procedure": "Пинг",
                "parameters": []
            },
            {
                "name": "ПринятьПакет",
                "returnType": xs("boolean"),
                "nillable": false,
                "transactioned": true,
                "procedure": "ПринятьПакет",
                "parameters": [
                    {"name": "Отправитель", "type": xs("string"), "nillable": false, "direction": "in"},
                    {"name": "Данные", "type": xs("base64Binary"), "nillable": true, "direction": "in"},
                    {"name": "Ошибка", "type": xs("string"), "nillable": true, "direction": "out"}
                ]
            }
        ])
    );
}

#[test]
fn web_service_operation_properties_still_reject_foreign_content() {
    let target = MetadataAddress::parse_logical("WebService.ОбменДанными").unwrap();
    for (eol, original) in line_ending_variants(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/meta_info/edge/web-service-configurator.xml"
    ))) {
        for (field, xml) in [
            (
                "details.operations[0].comment",
                original.replacen(
                    &format!("<Comment/>{eol}\t\t\t\t\t<XDTOReturningValueType>"),
                    &format!("<Comment><Hidden/></Comment>{eol}\t\t\t\t\t<XDTOReturningValueType>"),
                    1,
                ),
            ),
            (
                "details.operations[0].synonym",
                original.replacen(
                    "<v8:content>Пинг</v8:content>",
                    "<v8:content><Hidden/></v8:content>",
                    1,
                ),
            ),
            (
                "details.operations[0].dataLockControlMode",
                original.replacen(
                    "<DataLockControlMode>Managed</DataLockControlMode>",
                    "<DataLockControlMode>AutomaticAndManaged</DataLockControlMode>",
                    1,
                ),
            ),
            (
                "details.operations[1].dataLockControlMode",
                original.replacen(
                    "<DataLockControlMode>Automatic</DataLockControlMode>",
                    "<DataLockControlMode><Hidden/></DataLockControlMode>",
                    1,
                ),
            ),
            (
                "details.operations[1].parameters[0].comment",
                original.replacen(
                    &format!("<Comment/>{eol}\t\t\t\t\t\t\t<XDTOValueType>"),
                    &format!("<Comment><Hidden/></Comment>{eol}\t\t\t\t\t\t\t<XDTOValueType>"),
                    1,
                ),
            ),
            (
                "details.operations[1].parameters[0].synonym",
                original.replacen(
                    "<v8:content>Отправитель</v8:content>",
                    "<v8:content><Hidden/></v8:content>",
                    1,
                ),
            ),
        ] {
            assert_ne!(
                xml, original,
                "{field}: the probe must change the {eol:?} fixture"
            );
            let document = roxmltree::Document::parse(&xml).unwrap();
            let object = document.root_element().first_element_child().unwrap();
            let mut diagnostics = Vec::new();

            let value = serde_json::to_value(crate::info_projection::project_meta_info_details(
                MetadataKind::WebService,
                unica_xml_format::read::child_element(object, "Properties"),
                unica_xml_format::read::child_element(object, "ChildObjects"),
                &target,
                &mut diagnostics,
            ))
            .unwrap();

            assert!(
                value["details"]["operations"].is_null(),
                "{field} ({eol:?}): {value}"
            );
            assert_eq!(diagnostics.len(), 1, "{field} ({eol:?}): {diagnostics:?}");
            assert_eq!(diagnostics[0].field.as_deref(), Some(field));
        }
    }
}

#[test]
fn manifest_edge_fixtures_keep_the_canonical_platform_wrapper() {
    let manifest: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/meta_info/manifest.json"
    )))
    .unwrap();
    let fixture_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/formats/platform_xml/2.20/meta_info");

    for entry in manifest["kinds"].as_array().unwrap() {
        for relative in entry
            .get("edgeFixtures")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
        {
            let path = fixture_root.join(relative.as_str().unwrap());
            let xml = std::fs::read_to_string(&path).unwrap();
            assert_eq!(
                xml.strip_prefix('\u{feff}').unwrap_or(&xml).lines().next(),
                Some("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"),
                "{} must preserve the canonical XML declaration",
                path.display()
            );
            let document = roxmltree::Document::parse(&xml).unwrap();
            let object = document.root_element().first_element_child().unwrap();
            assert!(
                object
                    .attribute("uuid")
                    .is_some_and(|uuid| !uuid.is_empty()),
                "{} must preserve the canonical metadata-object UUID",
                path.display()
            );
        }
    }
}

/// rule: INV.APP.META-INFO-COVERAGE
#[test]
fn manifest_and_profile_cover_every_platform_gated_metadata_kind() {
    let manifest: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/meta_info/manifest.json"
    )))
    .unwrap();
    let manifest_kinds = manifest["kinds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["kind"].as_str().unwrap())
        .collect::<Vec<_>>();
    let expected_kinds = MetadataKind::ALL
        .iter()
        .map(|kind| kind.as_str())
        .collect::<Vec<_>>();
    assert_eq!(manifest_kinds, expected_kinds);

    let platform_cases = manifest["kinds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            assert_eq!(entry["mainFixture"], "canonical-template");
            entry["platformCase"].as_str().unwrap()
        })
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(platform_cases.len(), MetadataKind::ALL.len());

    let mut profile_errors = Vec::new();
    let mut observed_routes = std::collections::BTreeSet::new();
    for kind in MetadataKind::ALL {
        let (xml, _) =
            crate::template_catalog::minimal_metadata_xml_for_tests(*kind, "Evidence").unwrap();
        let document = roxmltree::Document::parse(&xml).unwrap();
        let object = document.root_element().first_element_child().unwrap();
        let properties = unica_xml_format::read::child_element(object, "Properties");
        let child_objects = unica_xml_format::read::child_element(object, "ChildObjects");
        let errors =
            crate::info_projection::meta_info_profile_errors(*kind, properties, child_objects);
        if !errors.is_empty() {
            profile_errors.extend(
                errors
                    .into_iter()
                    .map(|error| format!("{}: {error:?}", kind.as_str())),
            );
            continue;
        }
        observed_routes.extend(crate::info_projection::observed_meta_info_semantic_routes(
            *kind,
            properties,
            child_objects,
        ));
        let target =
            MetadataAddress::parse_logical(&format!("{}.Evidence", kind.as_str())).unwrap();
        let mut diagnostics = Vec::new();
        let value = serde_json::to_value(crate::info_projection::project_meta_info_details(
            *kind,
            properties,
            child_objects,
            &target,
            &mut diagnostics,
        ))
        .unwrap();
        assert!(diagnostics.is_empty(), "{}: {diagnostics:?}", kind.as_str());
        assert_eq!(value["kind"], kind.as_str());
        assert!(value["details"].is_object(), "{}: {value}", kind.as_str());
    }
    assert!(
        profile_errors.is_empty(),
        "unclassified canonical profile nodes:\n{}",
        profile_errors.join("\n")
    );

    let fixture_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/formats/platform_xml/2.20/meta_info");
    for entry in manifest["kinds"].as_array().unwrap() {
        let kind = MetadataKind::parse(entry["kind"].as_str().unwrap()).unwrap();
        for relative in entry
            .get("edgeFixtures")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
        {
            let path = fixture_root.join(relative.as_str().unwrap());
            let xml = std::fs::read_to_string(&path).unwrap();
            let document = roxmltree::Document::parse(&xml).unwrap();
            let object = document.root_element().first_element_child().unwrap();
            assert_eq!(
                object.tag_name().name(),
                kind.as_str(),
                "{}",
                path.display()
            );
            let properties = unica_xml_format::read::child_element(object, "Properties");
            let child_objects = unica_xml_format::read::child_element(object, "ChildObjects");
            crate::info_projection::validate_meta_info_profile(kind, properties, child_objects)
                .unwrap();
            observed_routes.extend(crate::info_projection::observed_meta_info_semantic_routes(
                kind,
                properties,
                child_objects,
            ));
            let name = properties
                .and_then(|node| unica_xml_format::read::child_direct_text(node, "Name"))
                .unwrap();
            let target =
                MetadataAddress::parse_logical(&format!("{}.{name}", kind.as_str())).unwrap();
            let mut diagnostics = Vec::new();
            let details = serde_json::to_value(crate::info_projection::project_meta_info_details(
                kind,
                properties,
                child_objects,
                &target,
                &mut diagnostics,
            ))
            .unwrap();
            assert!(
                diagnostics.is_empty(),
                "{}: {diagnostics:?}",
                path.display()
            );
            assert_eq!(details["kind"], kind.as_str());
        }
    }

    let mut manifest_collection_routes = std::collections::BTreeSet::new();
    for (kind_name, tags) in manifest["collectionRouteMatrix"].as_object().unwrap() {
        let kind = MetadataKind::parse(kind_name).unwrap();
        for tag in tags
            .as_array()
            .unwrap()
            .iter()
            .map(|tag| tag.as_str().unwrap())
        {
            let route = format!("{}.childObjects.{tag}", kind.as_str());
            assert!(manifest_collection_routes.insert(route.clone()), "{route}");
            let item = match tag {
                "AccountingFlag" | "ExtDimensionAccountingFlag" => format!(
                    "<{tag}><Properties><Name>Evidence</Name><Type><v8:Type>xs:boolean</v8:Type></Type></Properties></{tag}>"
                ),
                "AddressingAttribute" => format!(
                    "<{tag}><Properties><Name>Evidence</Name><Type><v8:Type>xs:string</v8:Type><v8:StringQualifiers><v8:Length>10</v8:Length><v8:AllowedLength>Variable</v8:AllowedLength></v8:StringQualifiers></Type><AddressingDimension>InformationRegister.Evidence.Dimension.Evidence</AddressingDimension></Properties></{tag}>"
                ),
                _ => format!("<{tag}>Evidence</{tag}>"),
            };
            let xml = format!(
                r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema"><{kind}><ChildObjects>{item}</ChildObjects></{kind}></MetaDataObject>"#,
                kind = kind.as_str(),
            );
            let document = roxmltree::Document::parse(&xml).unwrap();
            let object = document.root_element().first_element_child().unwrap();
            let target =
                MetadataAddress::parse_logical(&format!("{}.Evidence", kind.as_str())).unwrap();
            let mut diagnostics = Vec::new();
            let values = crate::info::typed_root_collection(
                &xml,
                unica_xml_format::read::child_element(object, "ChildObjects"),
                crate::info::TypedRootCollectionRoute::new(
                    kind,
                    tag,
                    tag == "TabularSection",
                    "collections.routeEvidence",
                ),
                &target,
                &mut diagnostics,
            );
            assert_eq!(values.len(), 1, "{route}");
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
            observed_routes.insert(route);
        }
    }
    let declared_collection_routes = crate::info_projection::declared_meta_info_collection_routes()
        .into_iter()
        .map(|(kind, tag)| format!("{}.childObjects.{tag}", kind.as_str()))
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(manifest_collection_routes, declared_collection_routes);

    for (kind_name, names) in manifest["propertyRouteMatrix"].as_object().unwrap() {
        let kind = MetadataKind::parse(kind_name).unwrap();
        for name in names
            .as_array()
            .unwrap()
            .iter()
            .map(|name| name.as_str().unwrap())
        {
            let xml = format!(
                r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses"><{kind}><Properties><Name>Evidence</Name><{name}>false</{name}></Properties></{kind}></MetaDataObject>"#,
                kind = kind.as_str(),
            );
            let document = roxmltree::Document::parse(&xml).unwrap();
            let object = document.root_element().first_element_child().unwrap();
            let properties = unica_xml_format::read::child_element(object, "Properties");
            assert!(
                crate::info_projection::meta_info_profile_errors(kind, properties, None).is_empty(),
                "{}.properties.{name}",
                kind.as_str()
            );
            assert_eq!(crate::info::typed_properties(properties, kind).len(), 1);
            observed_routes.extend(crate::info_projection::observed_meta_info_semantic_routes(
                kind, properties, None,
            ));
        }
    }

    let declared_routes = crate::info_projection::declared_meta_info_semantic_routes();
    let missing_routes = declared_routes
        .difference(&observed_routes)
        .cloned()
        .collect::<Vec<_>>();
    assert!(
        missing_routes.is_empty(),
        "declared semantic routes without canonical, edge, or explicit route-matrix evidence:\n{}",
        missing_routes.join("\n")
    );
}

#[test]
fn defined_type_details_preserve_type_sets_and_qualifiers() {
    let xml = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/meta_info/edge/defined-type.xml"
    ));

    let details = project(xml, MetadataKind::DefinedType, "DefinedType.Identifier");

    assert_eq!(
        details["type"],
        serde_json::json!({
            "variants": [
                {"kind": "string", "length": 13, "allowedLength": "fixed"},
                {"kind": "definedType", "metadataPath": "DefinedType.GLN"}
            ],
            "mutationCapability": "editable"
        })
    );
}

#[test]
fn characteristic_type_details_preserve_the_observed_value_type() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema"><ChartOfCharacteristicTypes><Properties><Name>Characteristics</Name><Type><v8:Type>xs:boolean</v8:Type></Type></Properties></ChartOfCharacteristicTypes></MetaDataObject>"#;

    let details = project(
        xml,
        MetadataKind::ChartOfCharacteristicTypes,
        "ChartOfCharacteristicTypes.Characteristics",
    );

    assert_eq!(
        details["type"],
        serde_json::json!({
            "variants": [{"kind": "boolean"}],
            "mutationCapability": "editable"
        })
    );
}

#[test]
fn canonical_standard_attributes_and_tabular_sections_have_typed_owners() {
    let (xml, _) = crate::template_catalog::minimal_metadata_xml_for_tests(
        MetadataKind::ChartOfAccounts,
        "Accounts",
    )
    .unwrap();

    let declarations = project_declarations(
        &xml,
        MetadataKind::ChartOfAccounts,
        "ChartOfAccounts.Accounts",
    );

    let attributes = declarations["standardAttributes"].as_array().unwrap();
    assert!(!attributes.is_empty());
    let reference = attributes
        .iter()
        .find(|attribute| attribute["name"] == "Ref")
        .unwrap();
    assert!(reference["properties"]
        .as_array()
        .unwrap()
        .iter()
        .any(|property| {
            property["name"] == "FillChecking" && property["value"]["kind"] == "text"
        }));
    let sections = declarations["standardTabularSections"].as_array().unwrap();
    assert_eq!(sections[0]["name"], "ExtDimensionTypes");
    assert_eq!(
        sections[0]["standardAttributes"].as_array().unwrap().len(),
        4
    );
}

#[test]
fn declaration_localized_strings_preserve_language_and_content_pairs() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:xr="http://v8.1c.ru/8.3/xcf/readable" xmlns:v8="http://v8.1c.ru/8.1/data/core"><Catalog><Properties><Name>Items</Name><StandardAttributes><xr:StandardAttribute name="Ref"><xr:ToolTip><v8:item><v8:lang>ru</v8:lang><v8:content>Ссылка</v8:content></v8:item><v8:item><v8:lang>en</v8:lang><v8:content>Reference</v8:content></v8:item></xr:ToolTip></xr:StandardAttribute></StandardAttributes></Properties></Catalog></MetaDataObject>"#;

    let declarations = project_declarations(xml, MetadataKind::Catalog, "Catalog.Items");
    let tooltip = declarations["standardAttributes"][0]["properties"][0]["value"].clone();

    assert_eq!(
        tooltip,
        serde_json::json!({
            "kind": "localizedString",
            "values": [
                {"language": "ru", "content": "Ссылка"},
                {"language": "en", "content": "Reference"}
            ]
        })
    );
}

#[test]
fn applicable_declaration_collections_distinguish_absent_from_inapplicable() {
    let chart = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses"><ChartOfAccounts><Properties><Name>Accounts</Name></Properties></ChartOfAccounts></MetaDataObject>"#;
    let declarations = project_declarations(
        chart,
        MetadataKind::ChartOfAccounts,
        "ChartOfAccounts.Accounts",
    );

    assert!(declarations.get("standardAttributes").unwrap().is_null());
    assert!(declarations.get("characteristics").unwrap().is_null());
    assert!(declarations
        .get("standardTabularSections")
        .unwrap()
        .is_null());

    let service = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses"><WebService><Properties><Name>Exchange</Name></Properties></WebService></MetaDataObject>"#;
    let declarations =
        project_declarations(service, MetadataKind::WebService, "WebService.Exchange");
    assert_eq!(declarations, serde_json::json!({}));
}

#[test]
fn implicit_document_attributes_do_not_replace_an_explicit_or_unreadable_declaration() {
    use unica_source_contract::SourceSetKind;
    let native = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/all_kinds/src/Documents/Orders.xml"
    ));
    let target = MetadataAddress::parse_logical("Document.Orders").unwrap();
    let read = |xml: &str, kind| {
        crate::info::parse_typed_meta_local_info_for_source(
            xml.as_bytes(),
            &target,
            unica_metadata::MetaSupportStatus::Supported,
            kind,
        )
        .unwrap()
    };
    let inferred = read(native, SourceSetKind::Configuration)
        .declarations
        .standard_attributes
        .unwrap()
        .unwrap();
    assert_eq!(
        inferred
            .iter()
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>(),
        ["Posted", "Ref", "DeletionMark", "Date", "Number"]
    );
    assert!(inferred.iter().all(|row| row.properties.is_empty()));
    assert_eq!(
        read(native, SourceSetKind::Extension)
            .declarations
            .standard_attributes,
        Some(None)
    );

    for (override_xml, expected_names) in [
        ("<StandardAttributes/>", Some(vec![])),
        (
            "<StandardAttributes><xr:StandardAttribute name=\"Date\"/></StandardAttributes>",
            Some(vec!["Date".to_owned()]),
        ),
        ("<StandardAttributes/><StandardAttributes/>", None),
        ("<StandardAttributes xmlns=\"urn:foreign\"/>", None),
    ] {
        let xml = native.replacen("</Properties>", &format!("{override_xml}</Properties>"), 1);
        let parsed = read(&xml, SourceSetKind::Configuration);
        let names = parsed
            .declarations
            .standard_attributes
            .unwrap()
            .map(|rows| rows.into_iter().map(|row| row.name).collect::<Vec<_>>());
        assert_eq!(names, expected_names, "{override_xml}");
        if expected_names.is_none() {
            assert!(
                parsed
                    .diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.field.as_deref()
                        == Some("properties.StandardAttributes")),
                "{override_xml}: {:?}",
                parsed.diagnostics
            );
        }
    }
}

#[test]
fn declaration_localized_leaves_reject_unmodelled_attributes() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:xr="http://v8.1c.ru/8.3/xcf/readable" xmlns:foreign="urn:foreign"><ChartOfAccounts><Properties><Name>Accounts</Name><StandardTabularSections><xr:StandardTabularSection name="ExtDimensionTypes"><xr:Synonym foreign:source="poison"/><xr:Comment/><xr:ToolTip/><xr:FillChecking>DontCheck</xr:FillChecking><xr:StandardAttributes/></xr:StandardTabularSection></StandardTabularSections></Properties></ChartOfAccounts></MetaDataObject>"#;
    let document = roxmltree::Document::parse(xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let target = MetadataAddress::parse_logical("ChartOfAccounts.Accounts").unwrap();
    let mut diagnostics = Vec::new();

    let declarations =
        serde_json::to_value(crate::info_projection::project_meta_info_declarations(
            MetadataKind::ChartOfAccounts,
            unica_xml_format::read::child_element(object, "Properties"),
            &target,
            &mut diagnostics,
        ))
        .unwrap();

    assert!(declarations["standardTabularSections"].is_null());
    assert_eq!(diagnostics[0].code, MetaDiagnosticCode::ProviderUnavailable);
}

#[test]
fn non_empty_characteristics_are_preserved_in_a_closed_typed_shape() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:xr="http://v8.1c.ru/8.3/xcf/readable" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><Catalog><Properties><Name>Items</Name><Characteristics><xr:Characteristic><xr:CharacteristicTypes from="Catalog.Sets.TabularSection.Fields.Attribute.Property"><xr:KeyField>InformationRegister.Values.Dimension.Property</xr:KeyField><xr:TypesFilterField>Catalog.Sets.TabularSection.Fields.Attribute.Property</xr:TypesFilterField><xr:TypesFilterValue xsi:type="xs:string">Catalog_Items</xr:TypesFilterValue><xr:DataPathField>-1</xr:DataPathField><xr:MultipleValuesUseField>-1</xr:MultipleValuesUseField></xr:CharacteristicTypes><xr:CharacteristicValues from="InformationRegister.Values"><xr:ObjectField>InformationRegister.Values.Dimension.Object</xr:ObjectField><xr:TypeField>InformationRegister.Values.Dimension.Property</xr:TypeField><xr:ValueField>InformationRegister.Values.Resource.Value</xr:ValueField><xr:MultipleValuesKeyField>-1</xr:MultipleValuesKeyField><xr:MultipleValuesOrderField>-1</xr:MultipleValuesOrderField></xr:CharacteristicValues></xr:Characteristic></Characteristics></Properties></Catalog></MetaDataObject>"#;

    let declarations = project_declarations(xml, MetadataKind::Catalog, "Catalog.Items");

    assert_eq!(
        declarations["characteristics"][0]["types"]["typesFilterValue"],
        serde_json::json!({
            "kind": "typed",
            "type": {"namespace": "http://www.w3.org/2001/XMLSchema", "localName": "string"},
            "value": "Catalog_Items"
        })
    );
    assert_eq!(
        declarations["characteristics"][0]["values"]["valueField"],
        "InformationRegister.Values.Resource.Value"
    );
}

#[test]
fn observed_type_rejects_a_defined_type_qname_with_the_wrong_metadata_kind() {
    let xml = r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:cfg="http://v8.1c.ru/8.1/data/enterprise/current-config"><Type><v8:TypeSet>cfg:Catalog.Items</v8:TypeSet></Type></Properties>"#;
    let document = roxmltree::Document::parse(xml).unwrap();

    assert!(
        crate::info_projection::parse_observed_metadata_type_node(document.root_element()).is_err()
    );
}

#[test]
fn root_details_localize_unknown_platform_qnames_as_warnings() {
    for type_value in ["v8:FutureOpaque", "cfg:FutureRef.Item"] {
        let xml = format!(
            r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:cfg="http://v8.1c.ru/8.1/data/enterprise/current-config"><Constant><Properties><Name>Value</Name><Type><v8:Type>{type_value}</v8:Type></Type></Properties></Constant></MetaDataObject>"#
        );
        let document = roxmltree::Document::parse(&xml).unwrap();
        let object = document.root_element().first_element_child().unwrap();
        let target = MetadataAddress::parse_logical("Constant.Value").unwrap();
        let mut diagnostics = Vec::new();
        let details = serde_json::to_value(crate::info_projection::project_meta_info_details(
            MetadataKind::Constant,
            unica_xml_format::read::child_element(object, "Properties"),
            None,
            &target,
            &mut diagnostics,
        ))
        .unwrap();

        assert!(details["details"]["type"].is_null(), "{type_value}");
        assert_eq!(
            serde_json::to_value(&diagnostics[0]).unwrap()["severity"],
            "warning",
            "{type_value}"
        );
        assert_eq!(diagnostics[0].field.as_deref(), Some("details.type"));
    }
}

#[test]
fn unknown_platform_type_with_a_malformed_qualifier_remains_an_error() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core"><Constant><Properties><Name>Value</Name><Type><v8:Type>v8:FutureOpaque</v8:Type><v8:StringQualifiers><v8:Length>garbage</v8:Length></v8:StringQualifiers></Type></Properties></Constant></MetaDataObject>"#;
    let document = roxmltree::Document::parse(xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let target = MetadataAddress::parse_logical("Constant.Value").unwrap();
    let mut diagnostics = Vec::new();

    let _ = crate::info_projection::project_meta_info_details(
        MetadataKind::Constant,
        unica_xml_format::read::child_element(object, "Properties"),
        None,
        &target,
        &mut diagnostics,
    );

    assert_eq!(diagnostics.len(), 1);
    assert_eq!(
        diagnostics[0].severity,
        unica_metadata::MetaDiagnosticSeverity::Error
    );
}

#[test]
fn observed_type_rejects_a_foreign_namespace_qualifier_decoy() {
    let xml = r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:foreign="urn:foreign"><Type><v8:Type>xs:string</v8:Type><v8:StringQualifiers><foreign:Length>36</foreign:Length><v8:AllowedLength>Fixed</v8:AllowedLength></v8:StringQualifiers></Type></Properties>"#;
    let document = roxmltree::Document::parse(xml).unwrap();

    assert!(
        crate::info_projection::parse_observed_metadata_type_node(document.root_element()).is_err()
    );
}

#[test]
fn observed_type_requires_present_qualifiers_to_be_complete_and_match_a_primitive() {
    for xml in [
        r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema"><Type><v8:Type>xs:string</v8:Type><v8:StringQualifiers><v8:Length>10</v8:Length></v8:StringQualifiers></Type></Properties>"#,
        r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema"><Type><v8:Type>xs:boolean</v8:Type><v8:StringQualifiers><v8:Length>10</v8:Length><v8:AllowedLength>Fixed</v8:AllowedLength></v8:StringQualifiers></Type></Properties>"#,
    ] {
        let document = roxmltree::Document::parse(xml).unwrap();
        assert!(
            crate::info_projection::parse_observed_metadata_type_node(document.root_element())
                .is_err(),
            "qualifiers must be complete and owned by a matching primitive: {xml}"
        );
    }

    let canonical_default = r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema"><Type><v8:Type>xs:string</v8:Type></Type></Properties>"#;
    let document = roxmltree::Document::parse(canonical_default).unwrap();
    assert!(
        crate::info_projection::parse_observed_metadata_type_node(document.root_element()).is_ok(),
        "the platform emitter uses omitted qualifiers for the canonical default string"
    );
}

#[test]
fn observed_type_rejects_nested_markup_in_type_and_qualifier_leaves() {
    for xml in [
        r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema"><Type><v8:Type>xs:boolean<v8:Unexpected/></v8:Type></Type></Properties>"#,
        r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema"><Type><v8:Type>xs:string</v8:Type><v8:StringQualifiers><v8:Length>10<v8:Unexpected/></v8:Length></v8:StringQualifiers></Type></Properties>"#,
    ] {
        let document = roxmltree::Document::parse(xml).unwrap();
        assert!(
            crate::info_projection::parse_observed_metadata_type_node(document.root_element())
                .is_err(),
            "nested markup must not be hidden by node.text(): {xml}"
        );
    }
}

#[test]
fn observed_type_rejects_attributes_and_mixed_text_on_type_containers() {
    for xml in [
        r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:foreign="urn:foreign"><Type foreign:source="poison">ignored<v8:Type>xs:boolean</v8:Type></Type></Properties>"#,
        r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:foreign="urn:foreign"><Type><v8:Type>xs:string</v8:Type><v8:StringQualifiers foreign:source="poison"><v8:Length>10</v8:Length><v8:AllowedLength>Fixed</v8:AllowedLength></v8:StringQualifiers></Type></Properties>"#,
    ] {
        let document = roxmltree::Document::parse(xml).unwrap();
        assert!(
            crate::info_projection::parse_observed_metadata_type_node(document.root_element())
                .is_err(),
            "container attributes or mixed text must fail closed: {xml}"
        );
    }
}

#[test]
fn unknown_platform_qnames_are_classified_by_uri_and_unbound_prefixes_are_rejected() {
    let unknown = r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:core="http://v8.1c.ru/8.1/data/core"><Type><core:Type>core:FutureOpaque</core:Type></Type></Properties>"#;
    let document = roxmltree::Document::parse(unknown).unwrap();
    assert!(
        crate::info_projection::observed_type_is_strict_but_unmodelled(document.root_element())
    );

    let unbound = r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:core="http://v8.1c.ru/8.1/data/core"><Type><core:Type>v8:UUID</core:Type></Type></Properties>"#;
    let document = roxmltree::Document::parse(unbound).unwrap();
    assert!(
        crate::info_projection::parse_observed_metadata_type_node(document.root_element()).is_err()
    );
}

#[test]
fn malformed_known_variants_are_not_downgraded_by_an_unknown_qname() {
    for xml in [
        r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:cfg="http://v8.1c.ru/8.1/data/enterprise/current-config"><Type><v8:TypeSet>cfg:DefinedType.GLN.Form.Main</v8:TypeSet><v8:Type>v8:FutureOpaque</v8:Type></Type></Properties>"#,
        r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core"><Type><v8:Type>v8:ValueStorage</v8:Type><v8:Type>v8:FutureOpaque</v8:Type></Type></Properties>"#,
        r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema"><Type><v8:Type>xs:base64Binary</v8:Type><v8:Type>xs:binary</v8:Type><v8:Type>v8:FutureOpaque</v8:Type></Type></Properties>"#,
    ] {
        let document = roxmltree::Document::parse(xml).unwrap();
        assert!(
            crate::info_projection::parse_observed_metadata_type_node(document.root_element())
                .is_err()
        );
        assert!(
            !crate::info_projection::observed_type_is_strict_but_unmodelled(
                document.root_element()
            ),
            "malformed known semantics must stay in the error branch: {xml}"
        );
    }
}

#[test]
fn details_reject_nested_markup_in_reference_and_qname_leaves() {
    let journal = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:xr="http://v8.1c.ru/8.3/xcf/readable" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><DocumentJournal><Properties><Name>Journal</Name><RegisteredDocuments><xr:Item xsi:type="xr:MDObjectRef">Document.Orders<xr:Unexpected/></xr:Item></RegisteredDocuments></Properties></DocumentJournal></MetaDataObject>"#;
    let document = roxmltree::Document::parse(journal).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let target = MetadataAddress::parse_logical("DocumentJournal.Journal").unwrap();
    let mut diagnostics = Vec::new();
    let details = serde_json::to_value(crate::info_projection::project_meta_info_details(
        MetadataKind::DocumentJournal,
        unica_xml_format::read::child_element(object, "Properties"),
        None,
        &target,
        &mut diagnostics,
    ))
    .unwrap();
    assert!(details["details"]["registeredDocuments"].is_null());
    assert_eq!(
        diagnostics[0].field.as_deref(),
        Some("details.registeredDocuments[0]")
    );

    let web = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core"><WebService><Properties><Name>Service</Name></Properties><ChildObjects><Operation><Properties><Name>Run</Name><XDTOReturningValueType>v8:Value<v8:Unexpected/></XDTOReturningValueType><Nillable>false</Nillable><Transactioned>false</Transactioned><ProcedureName>Run</ProcedureName></Properties><ChildObjects/></Operation></ChildObjects></WebService></MetaDataObject>"#;
    let document = roxmltree::Document::parse(web).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let target = MetadataAddress::parse_logical("WebService.Service").unwrap();
    let mut diagnostics = Vec::new();
    let details = serde_json::to_value(crate::info_projection::project_meta_info_details(
        MetadataKind::WebService,
        unica_xml_format::read::child_element(object, "Properties"),
        unica_xml_format::read::child_element(object, "ChildObjects"),
        &target,
        &mut diagnostics,
    ))
    .unwrap();
    assert!(details["details"]["operations"].is_null());
    assert_eq!(
        diagnostics[0].field.as_deref(),
        Some("details.operations[0].returnType")
    );
}

#[test]
fn reference_and_xdto_entries_reject_unmodelled_attributes() {
    let journal = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:xr="http://v8.1c.ru/8.3/xcf/readable" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns:foreign="urn:foreign"><DocumentJournal><Properties><Name>Journal</Name><RegisteredDocuments><xr:Item xsi:type="xr:MDObjectRef" foreign:source="poison">Document.Orders</xr:Item></RegisteredDocuments></Properties></DocumentJournal></MetaDataObject>"#;
    let document = roxmltree::Document::parse(journal).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let target = MetadataAddress::parse_logical("DocumentJournal.Journal").unwrap();
    let mut diagnostics = Vec::new();

    let details = serde_json::to_value(crate::info_projection::project_meta_info_details(
        MetadataKind::DocumentJournal,
        unica_xml_format::read::child_element(object, "Properties"),
        None,
        &target,
        &mut diagnostics,
    ))
    .unwrap();

    assert!(details["details"]["registeredDocuments"].is_null());
    assert_eq!(diagnostics[0].code, MetaDiagnosticCode::ProviderUnavailable);
}

#[test]
fn root_reference_lists_reject_nested_metadata_addresses() {
    let journal = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:xr="http://v8.1c.ru/8.3/xcf/readable" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><DocumentJournal><Properties><Name>Journal</Name><RegisteredDocuments><xr:Item xsi:type="xr:MDObjectRef">Document.Orders.Form.Item</xr:Item></RegisteredDocuments></Properties></DocumentJournal></MetaDataObject>"#;
    let document = roxmltree::Document::parse(journal).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let target = MetadataAddress::parse_logical("DocumentJournal.Journal").unwrap();
    let mut diagnostics = Vec::new();
    let details = serde_json::to_value(crate::info_projection::project_meta_info_details(
        MetadataKind::DocumentJournal,
        unica_xml_format::read::child_element(object, "Properties"),
        None,
        &target,
        &mut diagnostics,
    ))
    .unwrap();
    assert!(details["details"]["registeredDocuments"].is_null());

    let web = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/meta_info/edge/web-service.xml"
    ))
    .replace(
        "XDTOPackage.Exchange</xr:Value>",
        "XDTOPackage.Exchange.Form.Item</xr:Value>",
    );
    let document = roxmltree::Document::parse(&web).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let target = MetadataAddress::parse_logical("WebService.Exchange").unwrap();
    let mut diagnostics = Vec::new();
    let details = serde_json::to_value(crate::info_projection::project_meta_info_details(
        MetadataKind::WebService,
        unica_xml_format::read::child_element(object, "Properties"),
        unica_xml_format::read::child_element(object, "ChildObjects"),
        &target,
        &mut diagnostics,
    ))
    .unwrap();
    assert!(details["details"]["xdtoPackages"].is_null());
}

#[test]
fn observed_type_does_not_scan_type_nodes_outside_the_direct_type_property() {
    let xml = r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema"><StandardAttributes><v8:Type>xs:boolean</v8:Type></StandardAttributes></Properties>"#;
    let document = roxmltree::Document::parse(xml).unwrap();

    assert!(
        crate::info_projection::parse_observed_metadata_type_node(document.root_element()).is_err()
    );
}

#[test]
fn non_empty_type_without_a_known_variant_is_not_silently_treated_as_absent() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:foreign="urn:foreign"><Constant><Properties><Name>Value</Name><Type><foreign:Type>foreign:Opaque</foreign:Type></Type></Properties></Constant></MetaDataObject>"#;
    let document = roxmltree::Document::parse(xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let target = MetadataAddress::parse_logical("Constant.Value").unwrap();
    let mut diagnostics = Vec::new();

    let details = serde_json::to_value(crate::info_projection::project_meta_info_details(
        MetadataKind::Constant,
        unica_xml_format::read::child_element(object, "Properties"),
        None,
        &target,
        &mut diagnostics,
    ))
    .unwrap();

    assert!(details["details"]["type"].is_null());
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].code, MetaDiagnosticCode::ProviderUnavailable);
}

#[test]
fn document_journal_details_preserve_registered_documents() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:xr="http://v8.1c.ru/8.3/xcf/readable" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><DocumentJournal><Properties><Name>Journal</Name><RegisteredDocuments><xr:Item xsi:type="xr:MDObjectRef">Document.Sale</xr:Item></RegisteredDocuments></Properties></DocumentJournal></MetaDataObject>"#;

    let details = project(
        xml,
        MetadataKind::DocumentJournal,
        "DocumentJournal.Journal",
    );

    assert_eq!(
        details["registeredDocuments"],
        serde_json::json!(["Document.Sale"])
    );
}

#[test]
fn an_incomplete_http_collection_is_null_and_names_the_public_field() {
    let xml = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/meta_info/edge/http-service.xml"
    ))
    .replace("<Handler>MetricsGet</Handler>", "<Handler/>");
    let document = roxmltree::Document::parse(&xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let target = MetadataAddress::parse_logical("HTTPService.ExternalAPI").unwrap();
    let mut diagnostics = Vec::new();

    let value = serde_json::to_value(crate::info_projection::project_meta_info_details(
        MetadataKind::HTTPService,
        unica_xml_format::read::child_element(object, "Properties"),
        unica_xml_format::read::child_element(object, "ChildObjects"),
        &target,
        &mut diagnostics,
    ))
    .unwrap();

    assert!(value["details"]["urlTemplates"].is_null());
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(
        diagnostics[0].field.as_deref(),
        Some("details.urlTemplates[0].methods[0].handler")
    );
    assert_eq!(diagnostics[0].metadata_path.as_ref(), Some(&target));
}

#[test]
fn a_missing_http_methods_container_is_not_reported_as_an_empty_collection() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses"><HTTPService><Properties><Name>ExternalAPI</Name></Properties><ChildObjects><URLTemplate><Properties><Name>Metrics</Name><Template>/metrics</Template></Properties></URLTemplate></ChildObjects></HTTPService></MetaDataObject>"#;
    let document = roxmltree::Document::parse(xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let target = MetadataAddress::parse_logical("HTTPService.ExternalAPI").unwrap();
    let mut diagnostics = Vec::new();

    let value = serde_json::to_value(crate::info_projection::project_meta_info_details(
        MetadataKind::HTTPService,
        unica_xml_format::read::child_element(object, "Properties"),
        unica_xml_format::read::child_element(object, "ChildObjects"),
        &target,
        &mut diagnostics,
    ))
    .unwrap();

    assert!(value["details"]["urlTemplates"].is_null());
    assert_eq!(
        diagnostics[0].field.as_deref(),
        Some("details.urlTemplates[0].methods")
    );
}

#[test]
fn an_unexpected_nested_http_child_is_not_reported_as_an_empty_collection() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses"><HTTPService><Properties><Name>ExternalAPI</Name></Properties><ChildObjects><URLTemplate><Properties><Name>Metrics</Name><Template>/metrics</Template></Properties><ChildObjects><Unexpected/></ChildObjects></URLTemplate></ChildObjects></HTTPService></MetaDataObject>"#;
    let document = roxmltree::Document::parse(xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let target = MetadataAddress::parse_logical("HTTPService.ExternalAPI").unwrap();
    let mut diagnostics = Vec::new();

    let value = serde_json::to_value(crate::info_projection::project_meta_info_details(
        MetadataKind::HTTPService,
        unica_xml_format::read::child_element(object, "Properties"),
        unica_xml_format::read::child_element(object, "ChildObjects"),
        &target,
        &mut diagnostics,
    ))
    .unwrap();

    assert!(value["details"]["urlTemplates"].is_null());
    assert_eq!(
        diagnostics[0].field.as_deref(),
        Some("details.urlTemplates[0].methods")
    );
    assert_eq!(diagnostics[0].code, MetaDiagnosticCode::ProviderUnavailable);
}

#[test]
fn duplicate_nested_structure_has_a_stable_provider_unavailable_code() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses"><HTTPService><Properties><Name>ExternalAPI</Name></Properties><ChildObjects><URLTemplate><Properties><Name>Metrics</Name><Template>/metrics</Template></Properties><ChildObjects/><ChildObjects/></URLTemplate></ChildObjects></HTTPService></MetaDataObject>"#;
    let document = roxmltree::Document::parse(xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let target = MetadataAddress::parse_logical("HTTPService.ExternalAPI").unwrap();
    let mut diagnostics = Vec::new();

    let value = serde_json::to_value(crate::info_projection::project_meta_info_details(
        MetadataKind::HTTPService,
        unica_xml_format::read::child_element(object, "Properties"),
        unica_xml_format::read::child_element(object, "ChildObjects"),
        &target,
        &mut diagnostics,
    ))
    .unwrap();

    assert!(value["details"]["urlTemplates"].is_null());
    assert_eq!(diagnostics[0].code, MetaDiagnosticCode::ProviderUnavailable);
}

#[test]
fn nested_http_and_web_leaves_reject_unmodelled_attributes() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:foreign="urn:foreign"><HTTPService><Properties><Name>ExternalAPI</Name></Properties><ChildObjects><URLTemplate><Properties><Name>Metrics</Name><Template>/metrics</Template></Properties><ChildObjects><Method><Properties><Name>Get</Name><HTTPMethod>GET</HTTPMethod><Handler foreign:source="poison">MetricsGet</Handler></Properties></Method></ChildObjects></URLTemplate></ChildObjects></HTTPService></MetaDataObject>"#;
    let document = roxmltree::Document::parse(xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let target = MetadataAddress::parse_logical("HTTPService.ExternalAPI").unwrap();
    let mut diagnostics = Vec::new();

    let value = serde_json::to_value(crate::info_projection::project_meta_info_details(
        MetadataKind::HTTPService,
        unica_xml_format::read::child_element(object, "Properties"),
        unica_xml_format::read::child_element(object, "ChildObjects"),
        &target,
        &mut diagnostics,
    ))
    .unwrap();

    assert!(value["details"]["urlTemplates"].is_null());
    assert_eq!(diagnostics[0].code, MetaDiagnosticCode::ValidationFailed);
    assert_eq!(
        diagnostics[0].field.as_deref(),
        Some("details.urlTemplates[0].methods[0].handler")
    );
}

#[test]
fn a_missing_web_parameters_container_is_not_reported_as_an_empty_collection() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:xs="http://www.w3.org/2001/XMLSchema"><WebService><Properties><Name>Exchange</Name></Properties><ChildObjects><Operation><Properties><Name>Ping</Name><XDTOReturningValueType>xs:boolean</XDTOReturningValueType><Nillable>false</Nillable><Transactioned>false</Transactioned><ProcedureName>Ping</ProcedureName></Properties></Operation></ChildObjects></WebService></MetaDataObject>"#;
    let document = roxmltree::Document::parse(xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let target = MetadataAddress::parse_logical("WebService.Exchange").unwrap();
    let mut diagnostics = Vec::new();

    let value = serde_json::to_value(crate::info_projection::project_meta_info_details(
        MetadataKind::WebService,
        unica_xml_format::read::child_element(object, "Properties"),
        unica_xml_format::read::child_element(object, "ChildObjects"),
        &target,
        &mut diagnostics,
    ))
    .unwrap();

    assert!(value["details"]["operations"].is_null());
    assert_eq!(
        diagnostics[0].field.as_deref(),
        Some("details.operations[0].parameters")
    );
}

#[test]
fn an_unexpected_nested_web_child_is_not_reported_as_an_empty_collection() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:xs="http://www.w3.org/2001/XMLSchema"><WebService><Properties><Name>Exchange</Name></Properties><ChildObjects><Operation><Properties><Name>Ping</Name><XDTOReturningValueType>xs:boolean</XDTOReturningValueType><Nillable>false</Nillable><Transactioned>false</Transactioned><ProcedureName>Ping</ProcedureName></Properties><ChildObjects><Unexpected/></ChildObjects></Operation></ChildObjects></WebService></MetaDataObject>"#;
    let document = roxmltree::Document::parse(xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let target = MetadataAddress::parse_logical("WebService.Exchange").unwrap();
    let mut diagnostics = Vec::new();

    let value = serde_json::to_value(crate::info_projection::project_meta_info_details(
        MetadataKind::WebService,
        unica_xml_format::read::child_element(object, "Properties"),
        unica_xml_format::read::child_element(object, "ChildObjects"),
        &target,
        &mut diagnostics,
    ))
    .unwrap();

    assert!(value["details"]["operations"].is_null());
    assert_eq!(
        diagnostics[0].field.as_deref(),
        Some("details.operations[0].parameters")
    );
    assert_eq!(diagnostics[0].code, MetaDiagnosticCode::ProviderUnavailable);
}

#[test]
fn web_service_rejects_a_qname_with_an_invalid_local_name() {
    let xml = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/meta_info/edge/web-service.xml"
    ))
    .replace("xs:boolean", "xs:1invalid");
    let document = roxmltree::Document::parse(&xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let target = MetadataAddress::parse_logical("WebService.Exchange").unwrap();
    let mut diagnostics = Vec::new();

    let value = serde_json::to_value(crate::info_projection::project_meta_info_details(
        MetadataKind::WebService,
        unica_xml_format::read::child_element(object, "Properties"),
        unica_xml_format::read::child_element(object, "ChildObjects"),
        &target,
        &mut diagnostics,
    ))
    .unwrap();

    assert!(value["details"]["operations"].is_null());
    assert_eq!(
        diagnostics[0].field.as_deref(),
        Some("details.operations[0].returnType")
    );
    assert_eq!(diagnostics[0].code, MetaDiagnosticCode::ValidationFailed);
}

/// rule: INV.SOURCE.XDTO-EXPANDED-TYPE-NAME
#[test]
fn expanded_xdto_names_do_not_depend_on_the_xml_prefix() {
    let original = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/meta_info/edge/web-service.xml"
    ));
    let aliased = original
        .replace("xmlns:svc=", "xmlns:alternate=")
        .replace("svc:Payload", "alternate:Payload");

    let original_details = project(original, MetadataKind::WebService, "WebService.Exchange");
    let aliased_details = project(&aliased, MetadataKind::WebService, "WebService.Exchange");

    assert_eq!(aliased_details, original_details);
}

#[test]
fn profile_rejects_a_foreign_namespace_decoy_with_a_known_local_name() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:foreign="urn:foreign"><Catalog><Properties><Name>Items</Name><foreign:Hierarchical>false</foreign:Hierarchical></Properties></Catalog></MetaDataObject>"#;
    let document = roxmltree::Document::parse(xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();

    let error = crate::info_projection::validate_meta_info_profile(
        MetadataKind::Catalog,
        unica_xml_format::read::child_element(object, "Properties"),
        None,
    )
    .unwrap_err();

    assert_eq!(error.field, "properties.Hierarchical");
}

#[test]
fn profile_rejects_a_malformed_known_scalar_instead_of_dropping_it() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses"><Catalog><Properties><Name>Items</Name><Hierarchical>unknown</Hierarchical></Properties></Catalog></MetaDataObject>"#;
    let document = roxmltree::Document::parse(xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();

    let error = crate::info_projection::validate_meta_info_profile(
        MetadataKind::Catalog,
        unica_xml_format::read::child_element(object, "Properties"),
        None,
    )
    .unwrap_err();

    assert_eq!(error.field, "properties.Hierarchical");
}

#[test]
fn profile_rejects_a_boolean_suffix_hidden_after_an_xml_comment() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses"><Catalog><Properties><Name>Items</Name><Hierarchical>true<!--split-->garbage</Hierarchical></Properties></Catalog></MetaDataObject>"#;
    let document = roxmltree::Document::parse(xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();

    let error = crate::info_projection::validate_meta_info_profile(
        MetadataKind::Catalog,
        unica_xml_format::read::child_element(object, "Properties"),
        None,
    )
    .unwrap_err();

    assert_eq!(error.field, "properties.Hierarchical");
}

#[test]
fn nested_http_names_use_the_complete_direct_text_value() {
    let xml = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/meta_info/edge/http-service.xml"
    ))
    .replace("<Name>Metrics</Name>", "<Name>Met<!--split-->rics</Name>");

    let details = project(&xml, MetadataKind::HTTPService, "HTTPService.ExternalAPI");

    assert_eq!(details["urlTemplates"][0]["name"], "Metrics");
}

#[test]
fn http_url_template_name_must_be_a_platform_identifier() {
    let xml = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/meta_info/edge/http-service.xml"
    ))
    .replace("<Name>Metrics</Name>", "<Name>bad name</Name>");
    let document = roxmltree::Document::parse(&xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let target = MetadataAddress::parse_logical("HTTPService.ExternalAPI").unwrap();
    let mut diagnostics = Vec::new();

    let value = serde_json::to_value(crate::info_projection::project_meta_info_details(
        MetadataKind::HTTPService,
        unica_xml_format::read::child_element(object, "Properties"),
        unica_xml_format::read::child_element(object, "ChildObjects"),
        &target,
        &mut diagnostics,
    ))
    .unwrap();

    assert!(value["details"]["urlTemplates"].is_null());
    assert_eq!(
        diagnostics[0].field.as_deref(),
        Some("details.urlTemplates[0].name")
    );
}

#[test]
fn profile_rejects_a_known_string_property_with_nested_markup() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses"><Catalog><Properties><Name>Items</Name><Comment><Unexpected>hidden</Unexpected></Comment></Properties></Catalog></MetaDataObject>"#;
    let document = roxmltree::Document::parse(xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();

    let error = crate::info_projection::validate_meta_info_profile(
        MetadataKind::Catalog,
        unica_xml_format::read::child_element(object, "Properties"),
        None,
    )
    .unwrap_err();

    assert_eq!(error.field, "properties.Comment");
}

#[test]
fn profile_rejects_nested_markup_in_every_scalar_property_kind() {
    let cases = [
        (
            "<Hierarchical>true<Unexpected/></Hierarchical>",
            "Hierarchical",
        ),
        ("<CodeLength>9<Unexpected/></CodeLength>", "CodeLength"),
        (
            "<Synonym><Unexpected><content>hidden</content></Unexpected></Synonym>",
            "Synonym",
        ),
    ];

    for (property, name) in cases {
        let xml = format!(
            r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses"><Catalog><Properties><Name>Items</Name>{property}</Properties></Catalog></MetaDataObject>"#
        );
        let document = roxmltree::Document::parse(&xml).unwrap();
        let object = document.root_element().first_element_child().unwrap();

        let error = crate::info_projection::validate_meta_info_profile(
            MetadataKind::Catalog,
            unica_xml_format::read::child_element(object, "Properties"),
            None,
        )
        .unwrap_err();

        assert_eq!(error.field, format!("properties.{name}"), "{name}");
    }
}

#[test]
fn profile_rejects_duplicate_details_and_nested_text_leaves() {
    for (kind, xml) in [
        (
            MetadataKind::ScheduledJob,
            r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses"><Name>Job</Name><MethodName>CommonModule.A.Run</MethodName><MethodName>CommonModule.B.Run</MethodName></Properties>"#,
        ),
        (
            MetadataKind::CalculationRegister,
            r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses"><Name>Calc</Name><Schedule>InformationRegister.Schedule<Unexpected/></Schedule><ScheduleValue>InformationRegister.Schedule.Resource.Value</ScheduleValue><ScheduleDate>InformationRegister.Schedule.Dimension.Date</ScheduleDate></Properties>"#,
        ),
    ] {
        let document = roxmltree::Document::parse(xml).unwrap();
        assert!(
            crate::info_projection::validate_meta_info_profile(
                kind,
                Some(document.root_element()),
                None
            )
            .is_err(),
            "{} must fail closed",
            kind.as_str()
        );
    }
}

#[test]
fn profile_rejects_localized_leaf_markup_duplicate_languages_and_scalar_attributes() {
    for xml in [
        r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core"><Name>Items</Name><Synonym><v8:item><v8:lang><v8:x/></v8:lang><v8:content>Items</v8:content></v8:item></Synonym></Properties>"#,
        r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core"><Name>Items</Name><Synonym><v8:item><v8:lang>ru</v8:lang><v8:content>One</v8:content></v8:item><v8:item><v8:lang>ru</v8:lang><v8:content>Two</v8:content></v8:item></Synonym></Properties>"#,
        r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses"><Name>Items</Name><CodeLength source="foreign">9</CodeLength></Properties>"#,
    ] {
        let document = roxmltree::Document::parse(xml).unwrap();
        assert!(
            crate::info_projection::validate_meta_info_profile(
                MetadataKind::Catalog,
                Some(document.root_element()),
                None,
            )
            .is_err(),
            "{xml}"
        );
    }
}

#[test]
fn profile_rejects_a_known_child_object_under_the_wrong_kind() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses"><Catalog><Properties><Name>Items</Name></Properties><ChildObjects><Operation><Properties><Name>Foreign</Name></Properties></Operation></ChildObjects></Catalog></MetaDataObject>"#;
    let document = roxmltree::Document::parse(xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();

    let error = crate::info_projection::validate_meta_info_profile(
        MetadataKind::Catalog,
        unica_xml_format::read::child_element(object, "Properties"),
        unica_xml_format::read::child_element(object, "ChildObjects"),
    )
    .unwrap_err();

    assert_eq!(error.field, "collections.Operation");
}

#[test]
fn profile_rejects_child_objects_for_platform_childless_kinds() {
    for kind in [
        MetadataKind::CommonModule,
        MetadataKind::Constant,
        MetadataKind::DefinedType,
        MetadataKind::EventSubscription,
        MetadataKind::ScheduledJob,
    ] {
        let xml = format!(
            r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses"><{kind}><Properties><Name>Evidence</Name></Properties><ChildObjects/></{kind}></MetaDataObject>"#,
            kind = kind.as_str(),
        );
        let document = roxmltree::Document::parse(&xml).unwrap();
        let object = document.root_element().first_element_child().unwrap();

        let error = crate::info_projection::validate_meta_info_profile(
            kind,
            unica_xml_format::read::child_element(object, "Properties"),
            unica_xml_format::read::child_element(object, "ChildObjects"),
        )
        .unwrap_err();

        assert_eq!(error.field, "collections", "{}", kind.as_str());
        assert_eq!(error.code, MetaDiagnosticCode::ProviderUnavailable);
    }
}

#[test]
fn profile_rejects_a_relation_property_under_the_wrong_kind() {
    let xml = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses"><WebService><Properties><Name>Exchange</Name><Owners/></Properties></WebService></MetaDataObject>"#;
    let document = roxmltree::Document::parse(xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();

    let error = crate::info_projection::validate_meta_info_profile(
        MetadataKind::WebService,
        unica_xml_format::read::child_element(object, "Properties"),
        None,
    )
    .unwrap_err();

    assert_eq!(error.field, "properties.Owners");
}

#[test]
fn http_method_projection_accepts_every_8_3_27_enum_literal() {
    let base = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/meta_info/edge/http-service.xml"
    ));
    let allowed = crate::validation::meta_validate_property_values()
        .iter()
        .find(|(name, _)| *name == "HTTPMethod")
        .map(|(_, allowed)| *allowed)
        .unwrap();
    for literal in allowed {
        let xml = base.replace(
            "<HTTPMethod>GET</HTTPMethod>",
            &format!("<HTTPMethod>{literal}</HTTPMethod>"),
        );
        let details = project(&xml, MetadataKind::HTTPService, "HTTPService.ExternalAPI");
        assert_eq!(
            details["urlTemplates"][0]["methods"][0]["httpMethod"], *literal,
            "platform enum literal '{literal}' must project"
        );
    }
}

/// Ссылка расширения на тип расширяемой конфигурации (`v8:TypeId`)
/// читается как есть и закрыта для записи: имени типа у неё нет.
/// rule: INV.SOURCE.OBSERVED-TYPE-CAPABILITY
#[test]
fn observed_type_reads_an_extension_type_id_as_a_read_only_variant() {
    use unica_metadata::{
        MetadataMutationCapability, MetadataType, ObservedMetadataTypeVariant, StringLengthMode,
    };
    let properties = |type_children: &str| {
        format!(
            r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:cfg="http://v8.1c.ru/8.1/data/enterprise/current-config"><Type>{type_children}</Type></Properties>"#
        )
    };
    let single = properties("<v8:TypeId>41dbb66b-ff77-4b8f-aaf8-0ca2012d3a6f</v8:TypeId>");
    let document = roxmltree::Document::parse(&single).unwrap();
    let observed =
        crate::info_projection::parse_observed_metadata_type_node(document.root_element()).unwrap();
    assert_eq!(
        observed.variants,
        vec![ObservedMetadataTypeVariant::TypeId {
            type_id: "41dbb66b-ff77-4b8f-aaf8-0ca2012d3a6f".to_string()
        }]
    );
    assert_eq!(
        observed.mutation_capability,
        MetadataMutationCapability::ReadOnly
    );
    assert_eq!(
        serde_json::to_value(&observed.variants[0]).unwrap(),
        serde_json::json!({"kind": "typeId", "typeId": "41dbb66b-ff77-4b8f-aaf8-0ca2012d3a6f"})
    );
    assert!(MetadataType::try_from(observed).is_err());

    let composite = properties(
        "<v8:Type>cfg:CatalogRef.Settings</v8:Type><v8:Type>xs:string</v8:Type><v8:TypeId>41dbb66b-ff77-4b8f-aaf8-0ca2012d3a6f</v8:TypeId><v8:TypeId>d7bc4697-f470-58f7-aca4-4e6bf45f9e69</v8:TypeId><v8:StringQualifiers><v8:Length>50</v8:Length><v8:AllowedLength>Variable</v8:AllowedLength></v8:StringQualifiers>",
    );
    let document = roxmltree::Document::parse(&composite).unwrap();
    let observed =
        crate::info_projection::parse_observed_metadata_type_node(document.root_element()).unwrap();
    assert_eq!(observed.variants.len(), 4);
    assert_eq!(
        observed.variants[1],
        ObservedMetadataTypeVariant::String {
            length: 50,
            allowed_length: StringLengthMode::Variable
        }
    );
    assert_eq!(
        observed.mutation_capability,
        MetadataMutationCapability::ReadOnly
    );

    for broken in [
        "<v8:TypeId>not-a-uuid</v8:TypeId>",
        "<v8:TypeId>41dbb66b-ff77-4b8f-aaf8-0ca2012d3a6f</v8:TypeId><v8:TypeId>41dbb66b-ff77-4b8f-aaf8-0ca2012d3a6f</v8:TypeId>",
        "<v8:TypeId>41dbb66b-ff77-4b8f-aaf8-0ca2012d3a6f</v8:TypeId><v8:TypeId>41DBB66B-FF77-4B8F-AAF8-0CA2012D3A6F</v8:TypeId>",
    ] {
        let xml = properties(broken);
        let document = roxmltree::Document::parse(&xml).unwrap();
        assert!(
            crate::info_projection::parse_observed_metadata_type_node(document.root_element()).is_err(),
            "{broken}"
        );
    }
}

/// rule: INV.SOURCE.INCOMPLETE-METADATA-READ
#[test]
fn property_observation_distinguishes_missing_false_empty_nil_and_damage() {
    // Synthetic property fragments test the reader, not platform export policy.

    use unica_metadata::MetaInfoPropertyValue;
    for (kind, property) in [
        (MetadataKind::CommonModule, "Server"),
        (MetadataKind::Catalog, "Hierarchical"),
        (MetadataKind::Document, "PostInPrivilegedMode"),
        (MetadataKind::InformationRegister, "MainFilterOnPeriod"),
    ] {
        for raw in ["", "false", "true", "maybe"] {
            let fragment = if raw.is_empty() {
                String::new()
            } else {
                format!("<{property}>{raw}</{property}>")
            };
            let xml = format!("<Properties xmlns=\"http://v8.1c.ru/8.3/MDClasses\">{fragment}<Comment/></Properties>");
            let doc = roxmltree::Document::parse(&xml).unwrap();
            let props = doc.root_element();
            let observed =
                crate::info_projection::observe_meta_info_property(props, kind, property);
            match raw {
                "" => assert_eq!(observed.unwrap(), None),
                "false" => assert_eq!(
                    observed.unwrap(),
                    Some(MetaInfoPropertyValue::Boolean(false))
                ),
                "true" => assert_eq!(
                    observed.unwrap(),
                    Some(MetaInfoPropertyValue::Boolean(true))
                ),
                _ => assert!(observed.is_err()),
            }
            assert_eq!(
                crate::info_projection::observe_meta_info_property(props, kind, "Comment").unwrap(),
                Some(MetaInfoPropertyValue::String(String::new()))
            );
            let diagnostics =
                crate::info_projection::meta_info_profile_errors(kind, Some(props), None);
            assert_eq!(diagnostics.is_empty(), raw != "maybe");
        }
    }
    for fragment in [
        "<Server/>",
        "<Server>false</Server><Server>true</Server>",
        "<Server xmlns=\"urn:other\">false</Server>",
        "<Server><Nested>false</Nested></Server>",
        "<Server attr=\"x\">false</Server>",
    ] {
        let xml =
            format!("<Properties xmlns=\"http://v8.1c.ru/8.3/MDClasses\">{fragment}</Properties>");
        let doc = roxmltree::Document::parse(&xml).unwrap();
        assert!(
            crate::info_projection::observe_meta_info_property(
                doc.root_element(),
                MetadataKind::CommonModule,
                "Server"
            )
            .is_err(),
            "{fragment}"
        );
    }
    let doc = roxmltree::Document::parse(r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><MinValue xsi:nil="true"/></Properties>"#).unwrap();
    let nil = crate::info_projection::observe_meta_info_property(
        doc.root_element(),
        MetadataKind::Constant,
        "MinValue",
    )
    .unwrap();
    assert!(nil.is_some());
    assert_ne!(
        nil,
        crate::info_projection::observe_meta_info_property(
            doc.root_element(),
            MetadataKind::Constant,
            "MaxValue"
        )
        .unwrap()
    );
}

#[test]
fn observed_binary_type_accepts_native_qnames_and_keeps_legacy_read_compatibility() {
    use unica_metadata::{ObservedMetadataTypeVariant, StringLengthMode};
    let native = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/binary-data/native-type.xml"
    ));
    let wrap = |fragment: &str, namespace: &str| {
        format!(
        "<Properties xmlns=\"http://v8.1c.ru/8.3/MDClasses\" xmlns:v8=\"http://v8.1c.ru/8.1/data/core\" xmlns:xs=\"{namespace}\" xmlns:renamed=\"{namespace}\">{fragment}</Properties>"
    )
    };
    for fragment in [
        native.to_string(),
        native.replace("xs:base64Binary", "renamed:base64Binary"),
        native.replace("xs:base64Binary", "xs:binary"),
    ] {
        let xml = wrap(&fragment, "http://www.w3.org/2001/XMLSchema");
        let document = roxmltree::Document::parse(&xml).unwrap();
        let observed =
            crate::info_projection::parse_observed_metadata_type_node(document.root_element())
                .unwrap();
        assert_eq!(
            observed.variants,
            vec![ObservedMetadataTypeVariant::BinaryData {
                length: 32,
                allowed_length: StringLengthMode::Variable,
            }]
        );
        assert!(
            !crate::info_projection::observed_type_is_strict_but_unmodelled(
                document.root_element()
            )
        );
        let with_unknown = fragment.replace("</Type>", "<v8:Type>v8:FutureOpaque</v8:Type></Type>");
        let xml = wrap(&with_unknown, "http://www.w3.org/2001/XMLSchema");
        let document = roxmltree::Document::parse(&xml).unwrap();
        assert!(
            crate::info_projection::observed_type_is_strict_but_unmodelled(document.root_element())
        );
    }
    for fragment in [
        native.replace("<v8:Length>32</v8:Length>", "<v8:Length>oops</v8:Length>"),
        native
            .replace("<v8:Length>32</v8:Length>", "<v8:Length>0</v8:Length>")
            .replace(
                "<v8:AllowedLength>Variable</v8:AllowedLength>",
                "<v8:AllowedLength>Fixed</v8:AllowedLength>",
            ),
        native.replace("<v8:Length>32</v8:Length>", ""),
        native.replace(
            "<v8:Length>32</v8:Length>",
            "<v8:Length>32</v8:Length><v8:Length>32</v8:Length>",
        ),
        native.replace(
            "<v8:Length>32</v8:Length>",
            "<foreign:Length xmlns:foreign=\"urn:foreign\">32</foreign:Length>",
        ),
        native.replace(
            "<v8:AllowedLength>Variable</v8:AllowedLength>",
            "<v8:AllowedLength>Unknown</v8:AllowedLength>",
        ),
        native.replace(
            "<v8:Type>xs:base64Binary</v8:Type>",
            "<v8:Type>xs:base64Binary</v8:Type><v8:Type>xs:binary</v8:Type>",
        ),
    ] {
        let xml = wrap(&fragment, "http://www.w3.org/2001/XMLSchema");
        let document = roxmltree::Document::parse(&xml).unwrap();
        assert!(
            crate::info_projection::parse_observed_metadata_type_node(document.root_element())
                .is_err(),
            "{fragment}"
        );
        assert!(
            !crate::info_projection::observed_type_is_strict_but_unmodelled(
                document.root_element()
            ),
            "{fragment}"
        );
        let with_unknown = fragment.replace("</Type>", "<v8:Type>v8:FutureOpaque</v8:Type></Type>");
        let xml = wrap(&with_unknown, "http://www.w3.org/2001/XMLSchema");
        let document = roxmltree::Document::parse(&xml).unwrap();
        assert!(
            !crate::info_projection::observed_type_is_strict_but_unmodelled(
                document.root_element()
            ),
            "{with_unknown}"
        );
    }
    let foreign = wrap(native, "urn:foreign");
    let document = roxmltree::Document::parse(&foreign).unwrap();
    assert!(
        crate::info_projection::parse_observed_metadata_type_node(document.root_element()).is_err()
    );
    assert!(
        !crate::info_projection::observed_type_is_strict_but_unmodelled(document.root_element())
    );
}

/// Голый текст локализуемого свойства стандартного реквизита отвергается
/// одинаково у справочника, табличной части и стандартной табличной части.
/// Набор свойств — по выгрузке 8.3.27, где `Format` и `EditFormat` пишутся
/// `<v8:item>`.
#[test]
fn bare_text_of_a_localized_standard_attribute_property_is_refused_for_every_owner() {
    const NS: &str = r#"xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:xr="http://v8.1c.ru/8.3/xcf/readable" xmlns:v8="http://v8.1c.ru/8.1/data/core""#;
    let localized = "<v8:item><v8:lang>ru</v8:lang><v8:content>ДЛФ=D</v8:content></v8:item>";
    let attributes = |property: &str, value: &str| {
        // Голый текст — у второго реквизита: путь ошибки называет его индекс.
        format!(
            r#"<StandardAttributes><xr:StandardAttribute name="Ref"><xr:{property}>{localized}</xr:{property}></xr:StandardAttribute><xr:StandardAttribute name="Code"><xr:{property}>{value}</xr:{property}></xr:StandardAttribute></StandardAttributes>"#
        )
    };
    let target = |path| MetadataAddress::parse_logical(path).unwrap();
    for property in ["Synonym", "ToolTip", "Format", "EditFormat"] {
        for (value, accepted) in [(localized, true), ("ДЛФ=D", false)] {
            // Справочник.
            let xml = format!(
                "<MetaDataObject {NS}><Catalog><Properties><Name>Items</Name>{}</Properties></Catalog></MetaDataObject>",
                attributes(property, value)
            );
            let document = roxmltree::Document::parse(&xml).unwrap();
            let object = document.root_element().first_element_child().unwrap();
            let mut diagnostics = Vec::new();
            let declarations =
                serde_json::to_value(crate::info_projection::project_meta_info_declarations(
                    MetadataKind::Catalog,
                    unica_xml_format::read::child_element(object, "Properties"),
                    &target("Catalog.Items"),
                    &mut diagnostics,
                ))
                .unwrap();
            assert_eq!(
                declarations["standardAttributes"].is_array(),
                accepted,
                "catalog {property} {value}: {diagnostics:?}"
            );
            if !accepted {
                assert_eq!(
                    serde_json::to_value(&diagnostics).unwrap()[0]["field"],
                    format!("standardAttributes[1].properties.{property}")
                );
            }

            // Стандартная табличная часть.
            let xml = format!(
                r#"<MetaDataObject {NS}><ChartOfAccounts><Properties><Name>Accounts</Name><StandardTabularSections><xr:StandardTabularSection name="ExtDimensionTypes"><xr:Synonym/><xr:Comment/><xr:ToolTip/><xr:FillChecking>DontCheck</xr:FillChecking>{}</xr:StandardTabularSection></StandardTabularSections></Properties></ChartOfAccounts></MetaDataObject>"#,
                attributes(property, value)
                    .replace("<StandardAttributes>", "<xr:StandardAttributes>")
                    .replace("</StandardAttributes>", "</xr:StandardAttributes>")
            );
            let document = roxmltree::Document::parse(&xml).unwrap();
            let object = document.root_element().first_element_child().unwrap();
            let mut diagnostics = Vec::new();
            let declarations =
                serde_json::to_value(crate::info_projection::project_meta_info_declarations(
                    MetadataKind::ChartOfAccounts,
                    unica_xml_format::read::child_element(object, "Properties"),
                    &target("ChartOfAccounts.Accounts"),
                    &mut diagnostics,
                ))
                .unwrap();
            assert_eq!(
                declarations["standardTabularSections"].is_array(),
                accepted,
                "standard tabular section {property} {value}: {diagnostics:?}"
            );
            if !accepted {
                assert_eq!(
                    serde_json::to_value(&diagnostics).unwrap()[0]["field"],
                    format!(
                        "standardTabularSections[0].standardAttributes[1].properties.{property}"
                    )
                );
            }

            // Табличная часть.
            let xml = format!(
                "<Properties {NS}>{}</Properties>",
                attributes(property, value)
            );
            let document = roxmltree::Document::parse(&xml).unwrap();
            let observed = crate::info_projection::observe_tabular_standard_attributes(
                document.root_element(),
                "standardAttributes",
            );
            assert_eq!(
                observed.is_ok(),
                accepted,
                "tabular section {property} {value}: {observed:?}"
            );
            if let Err(error) = observed {
                assert_eq!(
                    error.field,
                    format!("standardAttributes[1].properties.{property}")
                );
            }
        }
    }
}

#[test]
fn defined_type_observes_object_and_reference_as_distinct_read_only_members() {
    let xml = r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:core="http://v8.1c.ru/8.1/data/core" xmlns:configuration="http://v8.1c.ru/8.1/data/enterprise/current-config"><Type><core:Type>configuration:CatalogObject.Items</core:Type><core:Type>configuration:CatalogRef.Items</core:Type></Type></Properties>"#;
    let document = roxmltree::Document::parse(xml).unwrap();
    let observed =
        crate::info_projection::parse_observed_metadata_type_node(document.root_element()).unwrap();
    let value = serde_json::to_value(observed).unwrap();
    assert_eq!(value["mutationCapability"], "readOnly");
    assert_eq!(
        value["variants"],
        serde_json::json!([
            {"kind": "object", "metadataPath": "Catalog.Items"},
            {"kind": "reference", "metadataPath": "Catalog.Items"}
        ])
    );
}

#[test]
fn defined_type_object_members_keep_malformed_and_unmodelled_compositions_distinct() {
    let wrap = |body: &str| {
        format!(
            r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:cfg="http://v8.1c.ru/8.1/data/enterprise/current-config" xmlns:xs="http://www.w3.org/2001/XMLSchema"><Type>{body}</Type></Properties>"#
        )
    };
    for body in [
        "<v8:Type>cfg:CatalogObject.Items.Form.Main</v8:Type>",
        "<v8:Type>unknown:CatalogObject.Items</v8:Type>",
        "<v8:Type>cfg:CatalogObject.Items</v8:Type><v8:Type>cfg:CatalogObject.Items</v8:Type>",
        "<v8:Type>cfg:CatalogObject.Items</v8:Type><v8:Type>xs:decimal</v8:Type><v8:NumberQualifiers><v8:Digits>39</v8:Digits><v8:FractionDigits>40</v8:FractionDigits><v8:AllowedSign>Any</v8:AllowedSign></v8:NumberQualifiers>",
    ] {
        let xml = wrap(body);
        let document = roxmltree::Document::parse(&xml).unwrap();
        let properties = document.root_element();
        assert!(crate::info_projection::parse_observed_metadata_type_node(properties).is_err(), "{body}");
        assert!(!crate::info_projection::observed_type_is_strict_but_unmodelled(properties), "{body}");
    }
    for (tag, name) in [("TypeSet", "CatalogObject"), ("Type", "FutureOpaque.Items")] {
        let xml = wrap(&format!(
            "<v8:Type>cfg:CatalogObject.Items</v8:Type><v8:{tag}>cfg:{name}</v8:{tag}>"
        ));
        let document = roxmltree::Document::parse(&xml).unwrap();
        let target = MetadataAddress::parse_logical("DefinedType.Source").unwrap();
        let mut diagnostics = Vec::new();
        let details = crate::info_projection::project_meta_info_details(
            MetadataKind::DefinedType,
            Some(document.root_element()),
            None,
            &target,
            &mut diagnostics,
        );
        let value = serde_json::to_value(details).unwrap();
        assert!(value["details"]["type"].is_null());
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].code, MetaDiagnosticCode::ValidationWarning);
        assert!(diagnostics[0].message.contains(&format!(
            "{tag} QName {{http://v8.1c.ru/8.1/data/enterprise/current-config}}{name}"
        )));
        assert!(diagnostics[0].message.contains("incomplete"));
    }
}

#[test]
fn constant_exchange_plan_family_is_read_only_without_a_metadata_address() {
    let xml = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/formats/platform_xml/2.20/meta_info/edge/constant-exchange-plan-family.xml"
    ));
    let details = project(xml, MetadataKind::Constant, "Constant.ГлавныйУзел");
    assert_eq!(
        details["type"],
        serde_json::json!({
            "variants":[{"kind":"referenceFamily", "typeName":"ExchangePlanRef", "namespaceUri":"http://v8.1c.ru/8.1/data/enterprise/current-config"}],
            "mutationCapability":"readOnly"
        })
    );
}

fn parse_reference_family_control(
    fragment: &str,
) -> (
    Result<unica_metadata::ObservedMetadataType, unica_metadata::MetaDiagnostic>,
    bool,
) {
    let xml = format!(
        r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:cfg="http://v8.1c.ru/8.1/data/enterprise/current-config" xmlns:alias="http://v8.1c.ru/8.1/data/enterprise/current-config" xmlns:bad="urn:foreign"><Type>{fragment}</Type></Properties>"#
    );
    let document = roxmltree::Document::parse(&xml).unwrap();
    (
        crate::info_projection::parse_observed_metadata_type_node(document.root_element()),
        crate::info_projection::observed_type_is_strict_but_unmodelled(document.root_element()),
    )
}

#[test]
fn exchange_plan_reference_family_admission_is_qname_exact_and_preserves_concrete_controls() {
    use unica_metadata::MetadataMutationCapability;
    let (family, unmodelled) =
        parse_reference_family_control("<v8:TypeSet>cfg:ExchangePlanRef</v8:TypeSet>");
    let family = family.unwrap();
    assert!(!unmodelled);
    assert_eq!(
        family,
        parse_reference_family_control("<v8:TypeSet>alias:ExchangePlanRef</v8:TypeSet>")
            .0
            .unwrap()
    );
    for invalid in [
        "<v8:TypeSet>cfg:ExchangePlanRef</v8:TypeSet><v8:TypeSet>alias:ExchangePlanRef</v8:TypeSet>",
        "<v8:Type>cfg:ExchangePlanRef</v8:Type>",
        "<v8:TypeSet>bad:ExchangePlanRef</v8:TypeSet>",
        "<v8:TypeSet>unbound:ExchangePlanRef</v8:TypeSet>",
        "<v8:TypeSet>cfg:ExchangePlanRef:broken</v8:TypeSet>",
        "<v8:TypeSet>cfg:ExchangePlanRef.Node</v8:TypeSet>",
        "<v8:TypeSet><Nested>cfg:ExchangePlanRef</Nested></v8:TypeSet>",
    ] {
        assert!(parse_reference_family_control(invalid).0.is_err(), "{invalid}");
    }
    let (unknown, unmodelled) =
        parse_reference_family_control("<v8:TypeSet>cfg:CatalogRef</v8:TypeSet>");
    assert!(unknown.is_err());
    assert!(unmodelled);
    let named = parse_reference_family_control("<v8:Type>cfg:ExchangePlanRef.Node</v8:Type>")
        .0
        .unwrap();
    assert_eq!(
        named.mutation_capability,
        MetadataMutationCapability::Editable
    );
    assert_eq!(
        serde_json::to_value(&named.variants[0]).unwrap(),
        serde_json::json!({"kind":"reference", "metadataPath":"ExchangePlan.Node"})
    );
    let union = parse_reference_family_control(
        "<v8:Type>cfg:ExchangePlanRef.Node</v8:Type><v8:TypeSet>cfg:ExchangePlanRef</v8:TypeSet>",
    )
    .0
    .unwrap();
    assert_eq!(
        union.mutation_capability,
        MetadataMutationCapability::ReadOnly
    );
    assert_eq!(union.variants[0], named.variants[0]);
    assert_eq!(union.variants[1], family.variants[0]);
    for name in [
        "ВидКартыСерверЛояльности",
        "ЕдиницаИзмеренияКилограммИС",
        "ЕдиницаИзмеренияЛитрИС",
        "ПрофильБезопасностиИнформационнойБазы",
    ] {
        let observed = parse_reference_family_control(&format!(
            "<v8:TypeSet>cfg:DefinedType.{name}</v8:TypeSet>"
        ))
        .0
        .unwrap();
        assert_eq!(
            observed.mutation_capability,
            MetadataMutationCapability::Editable
        );
        assert_eq!(
            serde_json::to_value(&observed.variants[0]).unwrap(),
            serde_json::json!({"kind":"definedType", "metadataPath":format!("DefinedType.{name}")})
        );
    }
}

#[test]
fn any_ref_is_a_readonly_reference_family_with_exact_qname() {
    let (observed, unmodelled) = parse_reference_family_control(
        "<v8:Type>xs:boolean</v8:Type><v8:TypeSet>alias:AnyRef</v8:TypeSet>",
    );
    assert!(!unmodelled);
    assert_eq!(
        serde_json::to_value(observed.unwrap()).unwrap(),
        serde_json::json!({
            "variants": [
                {"kind": "boolean"},
                {"kind": "referenceFamily", "typeName": "AnyRef",
                 "namespaceUri": "http://v8.1c.ru/8.1/data/enterprise/current-config"}
            ],
            "mutationCapability": "readOnly"
        })
    );

    for invalid in [
        "<v8:Type>cfg:AnyRef</v8:Type>",
        "<v8:TypeSet>bad:AnyRef</v8:TypeSet>",
        "<v8:TypeSet>cfg:AnyRef</v8:TypeSet><v8:TypeSet>alias:AnyRef</v8:TypeSet>",
    ] {
        assert!(
            parse_reference_family_control(invalid).0.is_err(),
            "{invalid}"
        );
    }

    let (observed, unmodelled) = parse_reference_family_control(
        "<v8:TypeSet>cfg:AnyRef</v8:TypeSet><v8:TypeSet>cfg:AnyIBRef</v8:TypeSet>",
    );
    assert!(observed.is_err());
    assert!(unmodelled);
}

#[test]
fn defined_type_observes_record_set_and_nested_type_without_losing_scalar_members() {
    let xml = r#"<Properties xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:cfg="http://v8.1c.ru/8.1/data/enterprise/current-config" xmlns:xs="http://www.w3.org/2001/XMLSchema"><Type><v8:Type>cfg:InformationRegisterRecordSet.Facts</v8:Type><v8:Type>xs:boolean</v8:Type><v8:TypeSet>cfg:DefinedType.Other</v8:TypeSet></Type></Properties>"#;
    let document = roxmltree::Document::parse(xml).unwrap();
    let observed =
        crate::info_projection::parse_observed_metadata_type_node(document.root_element()).unwrap();
    let value = serde_json::to_value(observed).unwrap();
    assert_eq!(value["mutationCapability"], "readOnly");
    assert_eq!(
        value["variants"],
        serde_json::json!([
            {"kind": "recordSet", "metadataPath": "InformationRegister.Facts"},
            {"kind": "boolean"},
            {"kind": "definedType", "metadataPath": "DefinedType.Other"}
        ])
    );
}

#[test]
fn reference_family_never_downgrades_malformed_qualifiers_or_value_storage_composition() {
    for primitive in [
        "<v8:Type>xs:decimal</v8:Type><v8:TypeSet>cfg:ExchangePlanRef</v8:TypeSet><v8:NumberQualifiers><v8:Digits>39</v8:Digits><v8:FractionDigits>0</v8:FractionDigits><v8:AllowedSign>Any</v8:AllowedSign></v8:NumberQualifiers>",
        "<v8:Type>xs:string</v8:Type><v8:TypeSet>cfg:ExchangePlanRef</v8:TypeSet><v8:StringQualifiers><v8:Length>0</v8:Length><v8:AllowedLength>Fixed</v8:AllowedLength></v8:StringQualifiers>",
        "<v8:Type>xs:string</v8:Type><v8:TypeSet>cfg:ExchangePlanRef</v8:TypeSet><v8:StringQualifiers><v8:Length>1025</v8:Length><v8:AllowedLength>Variable</v8:AllowedLength></v8:StringQualifiers>",
        "<v8:Type>v8:ValueStorage</v8:Type><v8:TypeSet>cfg:ExchangePlanRef</v8:TypeSet>",
    ] {
        let (observed, unmodelled) = parse_reference_family_control(primitive);
        assert!(observed.is_err(), "{primitive}");
        assert!(!unmodelled, "invalid composition must remain an error: {primitive}");
    }
}

fn command_group(properties: &str) -> String {
    format!(
        "<MetaDataObject xmlns=\"http://v8.1c.ru/8.3/MDClasses\" \
         xmlns:v8=\"http://v8.1c.ru/8.1/data/core\" \
         xmlns:xr=\"http://v8.1c.ru/8.3/xcf/readable\" version=\"2.20\">\
         <CommandGroup uuid=\"16000000-0000-4000-8000-000000002060\"><Properties>\
         <Name>Печать</Name>{properties}</Properties></CommandGroup></MetaDataObject>"
    )
}

fn command_group_details(properties: &str) -> (serde_json::Value, Vec<String>) {
    let xml = command_group(properties);
    let document = roxmltree::Document::parse(&xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let properties = unica_xml_format::read::child_element(object, "Properties");
    let target = MetadataAddress::parse_logical("CommandGroup.Печать").unwrap();
    let mut diagnostics = Vec::new();
    let details = crate::info_projection::project_meta_info_details(
        MetadataKind::CommandGroup,
        properties,
        None,
        &target,
        &mut diagnostics,
    );
    (
        serde_json::to_value(details).unwrap()["details"].clone(),
        diagnostics
            .into_iter()
            .map(|diagnostic| diagnostic.field.unwrap_or_default())
            .collect(),
    )
}

/// rule: INV.SOURCE.METADATA-NODE-PROPERTIES
#[test]
fn command_group_picture_keeps_platform_reference_and_transparency() {
    let (details, diagnostics) = command_group_details(
        "<Picture><xr:Ref>StdPicture.Print</xr:Ref>\
         <xr:LoadTransparent>false</xr:LoadTransparent></Picture>",
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(
        details["picture"],
        serde_json::json!({"Ref": "StdPicture.Print", "LoadTransparent": false})
    );
    // Признак прозрачности не подставляется, пустая картинка значения не даёт.
    let (details, _) =
        command_group_details("<Picture><xr:Ref>CommonPicture.Печать</xr:Ref></Picture>");
    assert_eq!(
        details["picture"],
        serde_json::json!({"Ref": "CommonPicture.Печать"})
    );
    let (details, diagnostics) = command_group_details("<Picture/>");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert!(details["picture"].is_null());
}

#[test]
fn a_damaged_command_group_picture_is_a_diagnostic_not_an_absence() {
    for damaged in [
        "<Picture><xr:LoadTransparent>true</xr:LoadTransparent></Picture>",
        "<Picture><xr:Ref>StdPicture.A</xr:Ref><xr:LoadTransparent>yes</xr:LoadTransparent></Picture>",
        "<Picture><xr:Ref>StdPicture.A</xr:Ref><xr:Ref>StdPicture.B</xr:Ref></Picture>",
        "<Picture>StdPicture.A</Picture>",
    ] {
        let (details, diagnostics) = command_group_details(damaged);
        assert_eq!(diagnostics, ["details.picture"], "{damaged}");
        assert!(details["picture"].is_null(), "{damaged}");
    }
}

/// rule: INV.SOURCE.METADATA-NODE-PROPERTIES
#[test]
fn command_group_settings_are_read_with_platform_enumerations() {
    let xml = command_group(
        "<Representation>PictureAndText</Representation>\
         <ToolTip><v8:item><v8:lang>ru</v8:lang><v8:content>Печать</v8:content></v8:item></ToolTip>\
         <Category>FormNavigationPanel</Category><Representation2/>",
    );
    let document = roxmltree::Document::parse(&xml).unwrap();
    let object = document.root_element().first_element_child().unwrap();
    let props = unica_xml_format::read::child_element(object, "Properties").unwrap();
    let observe = |name| {
        crate::info_projection::observe_meta_info_property(props, MetadataKind::CommandGroup, name)
    };
    assert_eq!(
        serde_json::to_value(observe("Representation").unwrap()).unwrap(),
        "PictureAndText"
    );
    assert_eq!(
        serde_json::to_value(observe("Category").unwrap()).unwrap(),
        "FormNavigationPanel"
    );
    assert!(observe("ToolTip").unwrap().is_some());
    assert!(observe("Representation2").is_err());

    for (name, value) in [("Representation", "Button"), ("Category", "Toolbar")] {
        let xml = command_group(&format!("<{name}>{value}</{name}>"));
        let document = roxmltree::Document::parse(&xml).unwrap();
        let object = document.root_element().first_element_child().unwrap();
        let props = unica_xml_format::read::child_element(object, "Properties").unwrap();
        let error = crate::info_projection::observe_meta_info_property(
            props,
            MetadataKind::CommandGroup,
            name,
        )
        .unwrap_err();
        assert_eq!(error.field, format!("properties.{name}"));
    }
}
