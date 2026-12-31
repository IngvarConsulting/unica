use super::*;
use serde_json::Value;

/// rule: INV.SOURCE.INCOMPLETE-METADATA-READ
#[test]
fn missing_relation_preserves_known_targets_and_reports_incompleteness() {
    // Synthetic relation variants isolate reader behavior; the raw platform
    // borrowed catalog separately proves that these containers may be absent.
    for (owners, expected_unknown) in [
        ("", true),
        ("<Owners/>", false),
        ("<Owners><Broken/></Owners>", true),
        ("<Owners xmlns=\"urn:foreign\"/>", true),
    ] {
        let fixture = RealReaderFixture::new();
        let path = fixture.source.join("Catalogs/Items.xml");
        let xml = fs::read_to_string(&path).unwrap();
        let document = roxmltree::Document::parse(&xml).unwrap();
        let owner_range = document
            .descendants()
            .find(|node| node.has_tag_name("Owners"))
            .unwrap()
            .range();
        let mut xml = xml.clone();
        xml.replace_range(owner_range, "");
        let xml = xml.replace("</Properties>", &format!(r#"{owners}<BasedOn xmlns:xr="http://v8.1c.ru/8.3/xcf/readable" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><xr:Item xsi:type="xr:MDObjectRef">Document.Order</xr:Item></BasedOn></Properties>"#));
        write(&path, &xml);
        let service = fixture.view_service();
        for at in ["main:Catalog.Items", "main:Catalog.Items.Relation"] {
            let result = service.view(ViewRequest::new(at).unwrap());
            assert!(result.ok, "the read must succeed");
            let data = result.data.unwrap();
            let has_limit = data["limits"].as_array().is_some_and(|limits| {
                limits
                    .iter()
                    .any(|limit| limit.as_str().unwrap().contains("relations.owners"))
            });
            assert_eq!(
                has_limit, expected_unknown,
                "relation limits must follow the relation state"
            );
            if at.ends_with(".Relation") {
                assert!(
                    data["items"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|item| item["relation"] == "basedOn"
                            && item["at"] == "main:Document.Order"),
                    "relation limits must follow the relation state"
                );
            }
        }
        assert_eq!(fs::read_to_string(path).unwrap(), xml);
    }
}

/// rule: INV.SOURCE.INCOMPLETE-METADATA-READ
#[test]
fn specialized_relation_limits_distinguish_absence_empty_and_damage() {
    // Synthetic edits exercise each reader route. Absence of BaseCalculationTypes
    // also occurs in the unmodified platform export used by acceptance S389.
    for (directory, kind, name, property, field) in [
        (
            "DocumentJournals",
            "DocumentJournal",
            "Журнал",
            "RegisteredDocuments",
            "registeredDocuments",
        ),
        (
            "ChartsOfCalculationTypes",
            "ChartOfCalculationTypes",
            "ВидыРасчета",
            "BaseCalculationTypes",
            "baseCalculationTypes",
        ),
        (
            "WebServices",
            "WebService",
            "Exchange",
            "XDTOPackages",
            "xdtoPackages",
        ),
    ] {
        for variant in ["missing", "empty", "broken", "duplicate", "foreign"] {
            let fixture = RealReaderFixture::new();
            let path = fixture.source.join(format!("{directory}/{name}.xml"));
            let xml = fs::read_to_string(&path).unwrap();
            let doc = roxmltree::Document::parse(&xml).unwrap();
            let range = doc
                .descendants()
                .find(|node| node.has_tag_name(property))
                .unwrap()
                .range();
            let replacement = match variant {
                "missing" => String::new(),
                "empty" => format!("<{property}/>"),
                "broken" => format!("<{property}><Broken/></{property}>"),
                "duplicate" => format!("<{property}/><{property}/>"),
                "foreign" => format!("<{property} xmlns=\"urn:foreign\"/>"),
                _ => unreachable!(),
            };
            let mut xml = xml.clone();
            xml.replace_range(range, &replacement);
            write(&path, &xml);
            let service = fixture.view_service();
            for suffix in ["", ".Relation"] {
                let result =
                    service.view(ViewRequest::new(&format!("main:{kind}.{name}{suffix}")).unwrap());
                assert!(result.ok, "{variant}: the read must succeed");
                let data = result.data.unwrap();
                let relevant = data["limits"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(serde_json::Value::as_str)
                    .filter(|limit| {
                        limit.contains(&format!("details.{field}"))
                            || limit.contains(&format!("properties.{property}"))
                    })
                    .collect::<Vec<_>>();
                assert_eq!(
                    !relevant.is_empty(),
                    variant != "empty",
                    "{variant}: limits must follow the property state"
                );
                assert_eq!(
                    relevant.iter().any(|limit| limit.contains(" is absent;")),
                    variant == "missing",
                    "{variant}: limits must follow the property state"
                );
            }
            assert_eq!(fs::read_to_string(path).unwrap(), xml);
        }
    }
}

fn subscription_fixture(source: &str, with_handler: bool) -> RealReaderFixture {
    let fixture = RealReaderFixture::new();
    let path = fixture.source.join("EventSubscriptions/ПриЗаписи.xml");
    let mut xml = fs::read_to_string(&path).unwrap().replace(
        "<Source><v8:Type>cfg:CatalogObject.Items</v8:Type></Source>",
        source,
    );
    if !with_handler {
        xml = xml.replace(
            "<Handler>CommonModule.РеактивныйСервер.ПриЗаписи</Handler>",
            "",
        );
    }
    write(&path, &xml);
    fixture
}

fn subscription_view(service: &ViewService<LogicalViewReadAuthority<'_>>, at: &str) -> Value {
    let result = service.view(ViewRequest::new(at).unwrap());
    assert!(result.ok, "{at}: {:?}", refusal_codes(&result));
    result.data.unwrap()
}

const SUBSCRIPTION: &str = "main:EventSubscription.ПриЗаписи";

/// rule: INV.SOURCE.RELATIONS-ANSWER-IN-ONE-BRANCH
#[test]
fn event_source_families_alone_need_no_relation_branch() {
    let fixture = subscription_fixture(
        "<Source><v8:TypeSet>cfg:CatalogObject</v8:TypeSet></Source>",
        false,
    );
    let node = subscription_view(&fixture.view_service(), SUBSCRIPTION);
    assert_eq!(
        node["props"]["sourceFamilies"],
        json!([{"kind":"family","sourceClass":"catalogObject"}])
    );
    assert!(
        !node["branches"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|branch| {
                branch["at"]
                    .as_str()
                    .is_some_and(|at| at.ends_with(".Relation"))
            }),
        "{SUBSCRIPTION}"
    );
}

/// rule: INV.SOURCE.METADATA-NODE-PROPERTIES
#[test]
fn event_source_families_over_budget_are_read_whole() {
    let mut source = String::from("<Source>");
    let mut expected = Vec::new();
    for class in unica_metadata::EventSourceClass::ALL {
        source.push_str(&format!("<v8:TypeSet>cfg:{class:?}</v8:TypeSet>"));
        expected.push(json!({"kind":"family","sourceClass":class.as_str()}));
    }
    source.push_str("</Source>");
    assert!(serde_json::to_vec(&expected).unwrap().len() > 2048);

    let fixture = subscription_fixture(&source, true);
    let service = fixture.view_service();
    let node = subscription_view(&service, SUBSCRIPTION);
    assert!(node["props"].get("sourceFamilies").is_none());
    let address = format!("{SUBSCRIPTION}.Props.sourceFamilies");
    assert!(
        node["limits"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|limit| limit.as_str().is_some_and(|text| text.ends_with(&address))),
        "{SUBSCRIPTION}"
    );

    let whole =
        crate::infrastructure::v13_read_projection::with_whole_prop("sourceFamilies", || {
            subscription_view(&service, SUBSCRIPTION)
        });
    assert_eq!(whole["props"]["sourceFamilies"], json!(expected));
}

/// rule: INV.SOURCE.INCOMPLETE-METADATA-READ
#[test]
fn event_source_families_do_not_hide_incomplete_sources() {
    let handler = "main:CommonModule.РеактивныйСервер.Method.ПриЗаписи";
    for (source, reason) in [
        ("", Some("direct Source, found 0")),
        ("<Source/>", None),
        ("<Source><Broken/></Source>", Some("Broken")),
        (
            concat!(
                "<Source><v8:TypeSet>cfg:CatalogObject</v8:TypeSet>",
                "<v8:TypeSet>cfg:Unknown</v8:TypeSet></Source>"
            ),
            Some("Unknown"),
        ),
    ] {
        let fixture = subscription_fixture(source, true);
        let service = fixture.view_service();
        let card = subscription_view(&service, SUBSCRIPTION);
        assert!(
            card["props"].get("sourceFamilies").is_none(),
            "{SUBSCRIPTION}"
        );
        assert_eq!(card["props"]["Event"], "BeforeWrite");
        assert_eq!(card["props"]["Handler"], handler);

        let page = subscription_view(&service, card["branches"][0]["at"].as_str().unwrap());
        assert_eq!(
            page["items"],
            json!([{"relation":"handler","kind":"Method","title":"Handler","at":handler}])
        );

        for node in [card, page] {
            let limits = node["limits"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|text| text.contains("relations.source"))
                .collect::<Vec<_>>();
            match reason {
                Some(reason) => assert!(
                    limits.iter().any(|text| text.contains(reason)),
                    "{reason} missing from {limits:?}"
                ),
                None => assert!(limits.is_empty(), "{limits:?}"),
            }
        }
    }
}

/// rule: INV.APP.EVENT-SOURCE
#[test]
fn event_source_families_keep_local_targets_and_extension_type_id() {
    let uuid = "11111111-1111-4111-8111-111111111111";
    let main = subscription_fixture(
        concat!(
            "<Source><v8:Type>cfg:CatalogObject.Items</v8:Type>",
            "<v8:TypeSet>cfg:DocumentObject</v8:TypeSet></Source>"
        ),
        true,
    );
    let extension = subscription_fixture(
        &format!(
            "<Source><v8:Type>cfg:CatalogObject.Владельцы</v8:Type>\
             <v8:TypeSet>cfg:ExchangePlanObject</v8:TypeSet>\
             <v8:TypeId>{uuid}</v8:TypeId></Source>"
        ),
        true,
    );
    let authority = LogicalViewReadAuthority::new(
        &extension.cancellation,
        "ext",
        "actor-fixture-ext",
        SourceSetKind::Extension,
        Arc::new(unica_workspace::read::open_source_directory(&extension.source).unwrap()),
        PlatformProfile::v8_3_27(),
    );
    let ext = ViewService::new(authority, ViewCursorStore::default());

    for (set, service, family, catalog) in [
        (
            "main",
            main.view_service(),
            "documentObject",
            "Catalog.Items",
        ),
        ("ext", ext, "exchangePlanObject", "Catalog.Владельцы"),
    ] {
        let card = subscription_view(&service, &format!("{set}:EventSubscription.ПриЗаписи"));
        assert_eq!(
            card["props"]["sourceFamilies"],
            json!([{"kind":"family","sourceClass":family}]),
            "{set}"
        );

        let page = subscription_view(&service, card["branches"][0]["at"].as_str().unwrap());
        let mut items = vec![json!({
            "relation":"source", "at":format!("{set}:{catalog}"), "kind":"Catalog",
            "target":{"kind":"object","metadataPath":catalog}
        })];
        if set == "ext" {
            items.push(json!({"relation":"source","kind":"typeId","typeId":uuid,"readOnly":true}));
        }
        items.push(json!({
            "relation":"handler", "title":"Handler", "kind":"Method",
            "at":format!("{set}:CommonModule.РеактивныйСервер.Method.ПриЗаписи")
        }));
        assert_eq!(page["items"], json!(items));
    }
}
