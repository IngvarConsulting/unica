use super::{
    install_form_metadata_test_sources, refusal_codes, write, RealReaderFixture, ViewRequest,
};
use serde_json::{json, Value};
use unica_forms::facts::FormInfoData;
use unica_metadata::support_state::{ObjectSupportData, ObjectSupportState};
use unica_workspace::test_support::tree_snapshot;

const FORM: &str = "main:CommonForm.ОбщаяФорма";
const PRODUCTS: &str = "main:CommonForm.ОбщаяФорма.Item.Products";
const CATALOG: &str = include_str!("../../../../../../tests/fixtures/acceptance/form-context-menu-additions/src/Catalogs/Currencies/Forms/List/Ext/Form.xml");
const DOCUMENT: &str = include_str!("../../../../../../tests/fixtures/acceptance/form-context-menu-additions/src/Documents/Order/Forms/Main/Ext/Form.xml");
const COMMON: &str = include_str!("../../../../../../tests/fixtures/acceptance/form-context-menu-additions/src/CommonForms/ExtraSettings/Ext/Form.xml");

fn install(xml: &str) -> RealReaderFixture {
    let fixture = RealReaderFixture::new();
    install_form_metadata_test_sources(&fixture);
    write(
        &fixture.source.join("CommonForms/ОбщаяФорма/Ext/Form.xml"),
        xml,
    );
    fixture
}

fn parse(xml: &str) -> FormInfoData {
    unica_forms_designer::codec::parse_form_info_xml(
        xml,
        "Form".into(),
        String::new(),
        ObjectSupportData {
            state: ObjectSupportState::Locked,
            direct_edit_safe: Some(false),
        },
        None,
    )
    .unwrap()
}

fn read(fixture: &RealReaderFixture, address: &str) -> Value {
    let result = fixture
        .view_service()
        .view(ViewRequest::new(address).unwrap());
    assert!(result.ok, "{address}: {:?}", refusal_codes(&result));
    result.data.unwrap()
}

fn refused(fixture: &RealReaderFixture, address: &str) {
    let result = fixture
        .view_service()
        .view(ViewRequest::new(address).unwrap());
    assert!(!result.ok, "{address} unexpectedly resolved");
    assert_eq!(refusal_codes(&result), ["not_found"]);
}

fn companions(fixture: &RealReaderFixture, owner: &str, count: usize) -> String {
    let node = read(fixture, owner);
    let expected = format!("{owner}.Setting.Companions.Item");
    let branch = node["branches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|branch| branch["at"] == expected)
        .unwrap();
    assert_eq!(branch["count"], count);
    branch["at"].as_str().unwrap().into()
}

fn page_all(fixture: &RealReaderFixture, at: &str, count: usize) -> Vec<Value> {
    let service = fixture.view_service();
    let mut cursor = None;
    let mut rows = Vec::new();
    loop {
        let mut request = ViewRequest::new(at).unwrap().with_limit(2).unwrap();
        if let Some(cursor) = cursor.take() {
            request = request.with_cursor(cursor);
        }
        let result = service.view(request);
        assert!(result.ok, "{at}: {:?}", refusal_codes(&result));
        let data = result.data.unwrap();
        for row in data["items"].as_array().unwrap() {
            let address = row["at"].as_str().unwrap();
            assert_eq!(read(fixture, address), *row);
            assert!(row.get("limits").is_none(), "{address}: unexpected limits");
            rows.push(row.clone());
        }
        assert!(rows.len() <= count);
        cursor = result.cursor;
        if cursor.is_none() {
            break;
        }
        assert!(rows.len() < count);
    }
    assert_eq!(rows.len(), count);
    rows
}

fn assert_button(fixture: &RealReaderFixture, row: &Value, parent: &str, name: &str) {
    let command = format!("{FORM}.Command.{name}");
    assert_eq!(row["at"], format!("{parent}.Menu{name}"));
    assert_eq!(
        row["props"],
        json!({
            "tag":"Button","Type":"CommandBarButton",
            "CommandName":format!("Form.Command.{name}"),"commandAt":command
        })
    );
    assert_eq!(
        read(fixture, row["props"]["commandAt"].as_str().unwrap())["at"],
        command
    );
}

/// rule: INV.SOURCE.LOCALIZED-STRING-NSTR
#[test]
fn form_companions_preserve_every_menu_button_group_and_confirmed_command_address() {
    let data = parse(DOCUMENT);
    let table = &data.elements[0].children[0].children[0];
    assert_eq!(table.name, "Products");
    assert_eq!(table.children.len(), 2);
    assert_eq!(table.children[0].name, "ProductsMenu");
    assert_eq!(table.children[1].name, "Column");
    let typed = table.companions.as_ref().unwrap();
    let menu = &typed.items[0];
    assert_eq!(menu.name, "ProductsMenu");
    assert_eq!(menu.children.items.len(), 7);
    let group = &menu.children.items[5];
    assert_eq!(group.name, "SupplyGroup");
    assert_eq!(group.children.items.len(), 5);
    assert_eq!(group.props.enable_content_change, Some(true));
    assert_eq!(
        group.props.title.as_deref(),
        Some("ru = 'Обеспечение товаров'; en = 'Supply'")
    );
    assert_eq!(
        group.props.tooltip.as_deref(),
        Some("en = 'Order''s supply'; ru = 'Обеспечение заказа'")
    );
    assert_eq!(
        menu.children.items[0].props.command_name.as_deref(),
        Some("Form.Command.CopyRows")
    );
    let legacy = serde_json::to_value(&data).unwrap();
    assert!(legacy["elements"][0]["children"][0]["children"][0]
        .get("companions")
        .is_none());

    let fixture = install(DOCUMENT);
    let before = tree_snapshot(&fixture.source);
    let settings = companions(&fixture, PRODUCTS, 4);
    let companion_rows = page_all(&fixture, &settings, 4);
    let menu = &companion_rows[0];
    assert_eq!(menu["props"], json!({"tag":"ContextMenu"}));
    assert_eq!(menu["at"], format!("{settings}.ProductsMenu"));
    assert_eq!(menu["branches"][0]["count"], 7);
    let buttons = menu["branches"][0]["at"].as_str().unwrap();
    let rows = page_all(&fixture, buttons, 7);
    for (row, command) in rows[..5].iter().zip([
        "CopyRows",
        "PasteRows",
        "SplitRow",
        "OpenDiscounts",
        "BundleContents",
    ]) {
        assert_button(&fixture, row, buttons, command);
    }
    assert_button(&fixture, &rows[6], buttons, "ShowPartnerItem");
    let group = &rows[5];
    assert_eq!(group["at"], format!("{buttons}.SupplyGroup"));
    assert_eq!(
        group["props"],
        json!({
            "tag":"ButtonGroup","EnableContentChange":true,
            "title":"ru = 'Обеспечение товаров'; en = 'Supply'",
            "tooltip":"en = 'Order''s supply'; ru = 'Обеспечение заказа'"
        })
    );
    assert_eq!(group["branches"][0]["count"], 5);
    let group_buttons = group["branches"][0]["at"].as_str().unwrap();
    for (row, command) in page_all(&fixture, group_buttons, 5).iter().zip([
        "Ship",
        "Reserve",
        "ReserveOnReceipt",
        "ToSupply",
        "DoNotSupply",
    ]) {
        assert_button(&fixture, row, group_buttons, command);
    }
    assert_eq!(
        read(&fixture, &format!("{FORM}.Item.ProductsMenu"))["props"]["parentAt"],
        PRODUCTS
    );
    assert_eq!(
        read(&fixture, &format!("{FORM}.Item.Column"))["props"]["parentAt"],
        PRODUCTS
    );
    refused(&fixture, &format!("{PRODUCTS}.Item.ProductsMenu"));
    assert_eq!(tree_snapshot(&fixture.source), before);
}

fn assert_additions(
    fixture: &RealReaderFixture,
    typed: &unica_forms::facts::companions::FormCompanions,
    owner: &str,
    companion_count: usize,
    expected: &[(&str, &str, &str, &str, Option<&str>)],
) {
    let at = companions(fixture, owner, companion_count);
    let rows = page_all(fixture, &at, companion_count);
    let start = companion_count - expected.len();
    for ((row, evidence), (name, tag, item, kind, location)) in rows[start..]
        .iter()
        .zip(&typed.items[start..])
        .zip(expected)
    {
        assert_eq!(row["at"], format!("{at}.{name}"));
        let mut props = json!({"tag":tag,"AdditionSource":{"Item":item,"Type":kind}});
        if let Some(value) = location {
            props["HorizontalLocation"] = json!(value);
        }
        assert_eq!(row["props"], props);
        assert_eq!(evidence.name, *name);
        assert_eq!(serde_json::to_value(evidence.tag).unwrap(), *tag);
        assert_eq!(
            serde_json::to_value(&evidence.props.addition_source).unwrap(),
            props["AdditionSource"]
        );
        assert_eq!(
            serde_json::to_value(evidence.props.horizontal_location).unwrap(),
            props["HorizontalLocation"]
        );
    }
}

/// rule: INV.SOURCE.METADATA-NODE-PROPERTIES
#[test]
fn form_companions_preserve_all_eleven_explicit_addition_sources_at_the_right_owner() {
    for (xml, at, companion_count, expected) in [
        (
            CATALOG,
            "Currencies",
            3,
            [
                (
                    "CurrenciesSearch",
                    "SearchStringAddition",
                    "Currencies",
                    "SearchStringRepresentation",
                    None,
                ),
                (
                    "CurrenciesStatus",
                    "ViewStatusAddition",
                    "Currencies",
                    "ViewStatusRepresentation",
                    Some("Left"),
                ),
                (
                    "CurrenciesControl",
                    "SearchControlAddition",
                    "Currencies",
                    "SearchControl",
                    None,
                ),
            ],
        ),
        (
            DOCUMENT,
            "Products",
            4,
            [
                (
                    "ProductsSearch",
                    "SearchStringAddition",
                    "Products",
                    "SearchStringRepresentation",
                    None,
                ),
                (
                    "ProductsStatus",
                    "ViewStatusAddition",
                    "Products",
                    "ViewStatusRepresentation",
                    Some("Left"),
                ),
                (
                    "ProductsControl",
                    "SearchControlAddition",
                    "Products",
                    "SearchControl",
                    None,
                ),
            ],
        ),
        (
            COMMON,
            "ExtraAttributes",
            3,
            [
                (
                    "ExtraSearch",
                    "SearchStringAddition",
                    "ExtraAttributes",
                    "SearchStringRepresentation",
                    None,
                ),
                (
                    "ExtraStatus",
                    "ViewStatusAddition",
                    "ExtraAttributes",
                    "ViewStatusRepresentation",
                    None,
                ),
                (
                    "ExtraControl",
                    "SearchControlAddition",
                    "ExtraAttributes",
                    "SearchControl",
                    None,
                ),
            ],
        ),
    ] {
        let fixture = install(xml);
        let data = parse(xml);
        let table = if at == "Products" {
            &data.elements[0].children[0].children[0]
        } else {
            &data.elements[0]
        };
        assert_additions(
            &fixture,
            table.companions.as_ref().unwrap(),
            &format!("{FORM}.Item.{at}"),
            companion_count,
            &expected,
        );
        if at == "Currencies" {
            assert_additions(
                &fixture,
                data.companions.as_ref().unwrap(),
                FORM,
                2,
                &[
                    (
                        "Find",
                        "SearchStringAddition",
                        "Currencies",
                        "SearchStringRepresentation",
                        None,
                    ),
                    (
                        "SearchOptions",
                        "SearchControlAddition",
                        "Currencies",
                        "SearchControl",
                        None,
                    ),
                ],
            );
            let ordinary = read(&fixture, &format!("{FORM}.Item"));
            assert_eq!(ordinary["items"].as_array().unwrap().len(), 3);
            assert_eq!(
                ordinary["items"][1]["at"],
                format!("{FORM}.Item.CurrenciesMenu")
            );
            assert_eq!(ordinary["items"][2]["at"], format!("{FORM}.Item.Column"));
            assert_eq!(
                ordinary["items"][0]["at"],
                format!("{FORM}.Item.Currencies")
            );
        } else {
            assert!(data.companions.is_none());
            refused(&fixture, &format!("{FORM}.Setting.Companions.Item"));
        }
    }
}

#[test]
fn form_companions_withhold_ambiguous_and_malformed_values_locally() {
    let xml = DOCUMENT
        .replace("name=\"MenuPasteRows\"", "name=\"MenuCopyRows\"")
        .replace("<EnableContentChange>true", "<EnableContentChange>&#160;true&#160;")
        .replace("<CommandName>Form.Command.SplitRow</CommandName>",
                 "<CommandName>Form.Command.Missing</CommandName><VendorProperty>not a fact</VendorProperty>")
        .replace("<Type>ViewStatusRepresentation</Type>", "<Type>SearchControl</Type>")
        .replace("<ExtendedTooltip name=\"ProductsSearchTooltip\" id=\"134\"/>",
                 "<ExtendedTooltip name=\"ProductsSearchTooltip\" id=\"134\"></ExtendedTooltip>");
    let fixture = install(&xml);
    let context = format!("{PRODUCTS}.Setting.Companions.Item");
    let menu = format!("{context}.ProductsMenu.Item");
    let buttons = read(&fixture, &menu);
    assert_eq!(buttons["items"].as_array().unwrap().len(), 5);
    assert_eq!(
        buttons["limits"],
        json!(["ambiguous companion name MenuCopyRows"])
    );
    refused(&fixture, &format!("{menu}.MenuCopyRows"));
    let split = read(&fixture, &format!("{menu}.MenuSplitRow"));
    assert_eq!(
        split["props"],
        json!({"tag":"Button","Type":"CommandBarButton","CommandName":"Form.Command.Missing"})
    );
    assert!(split["limits"][0]
        .as_str()
        .unwrap()
        .contains("VendorProperty"));
    assert_eq!(split["limits"].as_array().unwrap().len(), 1);
    let group = read(&fixture, &format!("{menu}.SupplyGroup"));
    assert!(group["props"].get("EnableContentChange").is_none());
    assert_eq!(
        group["props"]["title"],
        "ru = 'Обеспечение товаров'; en = 'Supply'"
    );
    assert!(group["limits"][0]
        .as_str()
        .unwrap()
        .contains("EnableContentChange"));
    let status = read(&fixture, &format!("{context}.ProductsStatus"));
    assert_eq!(
        status["props"],
        json!({"tag":"ViewStatusAddition","HorizontalLocation":"Left"})
    );
    assert!(status["limits"][0]
        .as_str()
        .unwrap()
        .contains("AdditionSource"));
    assert_eq!(
        read(&fixture, &format!("{FORM}.Item.Column"))["props"]["parentAt"],
        PRODUCTS
    );
    assert_eq!(
        read(&fixture, &format!("{FORM}.Attribute"))["items"][0]["at"],
        format!("{FORM}.Attribute.Status")
    );
}

#[test]
fn form_companions_skip_vacant_menus_and_withhold_unproven_command_addresses() {
    let xml = CATALOG.replace(
        "<ContextMenu name=\"CurrenciesMenu\" id=\"3\"/>",
        "<ContextMenu name=\"CurrenciesMenu\" id=\"3\"><ChildItems/></ContextMenu>",
    );
    let fixture = install(&xml);
    assert_eq!(
        companions(&fixture, &format!("{FORM}.Item.Currencies"), 3),
        format!("{FORM}.Item.Currencies.Setting.Companions.Item")
    );
    refused(
        &fixture,
        &format!("{FORM}.Item.Currencies.Setting.Companions.Item.CurrenciesMenu"),
    );
    for duplicate in [
        r#"<Command name="CopyRows" id="80"/>"#,
        r#"<Command name="copyrows" id="80"/>"#,
        r#"<vendor:Command xmlns:vendor="urn:future" name="CopyRows" id="80"/>"#,
    ] {
        let xml = DOCUMENT.replace("<Commands>", &format!("<Commands>{duplicate}"));
        let fixture = install(&xml);
        let button = read(
            &fixture,
            &format!("{PRODUCTS}.Setting.Companions.Item.ProductsMenu.Item.MenuCopyRows"),
        );
        assert_eq!(button["props"]["CommandName"], "Form.Command.CopyRows");
        assert!(button["props"].get("commandAt").is_none());
        assert_eq!(
            button["limits"],
            json!(["commandAt omitted: ambiguous form command CopyRows"])
        );
        let menu = format!("{PRODUCTS}.Setting.Companions.Item.ProductsMenu.Item");
        let rows = read(&fixture, &menu);
        assert_eq!(rows["items"][0], button);
        assert_button(&fixture, &rows["items"][1], &menu, "PasteRows");
    }
}

/// rule: INV.SOURCE.LOGICAL-BRANCH-COUNT
#[test]
fn form_companions_report_ambiguous_owners_without_blocking_unique_items() {
    for xml in [
        DOCUMENT.replace(
            r#"<Table name="Products" id="2">"#,
            r#"<Table name="Products" id="90"/><Table name="Products" id="2">"#,
        ),
        DOCUMENT.replace("</Table>", r#"</Table><Table name="Products" id="90"/>"#),
        DOCUMENT.replacen(
            "<ChildItems>",
            r#"<ChildItems><Table name="products" id="90"/>"#,
            1,
        ),
    ] {
        let fixture = install(&xml);
        let form = read(&fixture, FORM);
        assert!(form["limits"].as_array().unwrap().iter().any(|limit| {
            let message = limit.as_str().unwrap();
            message.contains("ambiguous")
                && message.to_lowercase().contains("products")
                && message.contains("Companions")
        }));
        assert!(!form["branches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|branch| branch["at"] == format!("{FORM}.Item")));
        for at in [
            format!("{FORM}.Item"),
            PRODUCTS.to_owned(),
            format!("{PRODUCTS}.Setting.Companions.Item"),
        ] {
            let result = fixture.view_service().view(ViewRequest::new(&at).unwrap());
            assert_eq!(refusal_codes(&result), ["conflict"]);
        }
        assert_eq!(
            read(&fixture, &format!("{FORM}.Item.Column"))["props"]["parentAt"],
            PRODUCTS
        );
    }
    let xml = DOCUMENT.replacen(
        "<ChildItems>",
        r#"<ChildItems><UsualGroup name="RowsPage" id="90"/>"#,
        1,
    );
    let fixture = install(&xml);
    let branch = companions(&fixture, PRODUCTS, 4);
    assert_eq!(
        read(&fixture, &branch)["items"][0]["at"],
        format!("{branch}.ProductsMenu")
    );
    assert_eq!(
        read(&fixture, &branch.replace("Products", "products"))["at"],
        branch
    );
}

#[test]
fn form_companions_uses_the_common_property_bound_for_menu_localization() {
    let long = "Обеспечение".repeat(200);
    let xml = DOCUMENT.replace("Обеспечение товаров", &long);
    let fixture = install(&xml);
    let address = format!("{PRODUCTS}.Setting.Companions.Item.ProductsMenu.Item.SupplyGroup");
    let compact = read(&fixture, &address);
    assert!(compact["props"].get("title").is_none());
    assert_eq!(compact["props"]["EnableContentChange"], true);
    assert!(compact["limits"][0]
        .as_str()
        .unwrap()
        .ends_with(&format!("{address}.Props.title")));
    let full = crate::infrastructure::v13_read_projection::with_whole_prop("title", || {
        read(&fixture, &address)
    });
    assert_eq!(
        full["props"]["title"],
        format!("ru = '{long}'; en = 'Supply'")
    );
}

#[test]
fn form_companions_hide_unreadable_owner_contents_without_erasing_ordinary_nodes() {
    let nil = CATALOG.replace("version=\"2.20\">", "xsi:nil=\"1\" version=\"2.20\">");
    let fixture = install(&nil);
    let root = companions(&fixture, FORM, 0);
    assert_eq!(read(&fixture, &root)["items"], json!([]));
    assert!(read(&fixture, &root)["limits"][0]
        .as_str()
        .unwrap()
        .contains("nil"));
    let owner = format!("{FORM}.Item.Currencies");
    let nested = companions(&fixture, &owner, 0);
    assert_eq!(read(&fixture, &nested)["items"], json!([]));
    assert!(read(&fixture, &nested)["limits"][0]
        .as_str()
        .unwrap()
        .contains("nil"));
    assert_eq!(
        read(&fixture, &format!("{FORM}.Item.Column"))["props"]["parentAt"],
        owner
    );

    let foreign = CATALOG
        .replace(
            "<Table name=",
            "<vendor:Table xmlns:vendor=\"urn:future\" name=",
        )
        .replace("</Table>", "</vendor:Table>");
    let fixture = install(&foreign);
    assert_eq!(
        companions(&fixture, FORM, 2),
        format!("{FORM}.Setting.Companions.Item")
    );
    let nested = companions(&fixture, &owner, 0);
    assert_eq!(read(&fixture, &nested)["items"], json!([]));
    assert!(read(&fixture, &nested)["limits"][0]
        .as_str()
        .unwrap()
        .contains("unsupported owner"));
    assert_eq!(
        read(&fixture, &format!("{FORM}.Attribute"))["items"][0]["at"],
        format!("{FORM}.Attribute.Status")
    );
}

#[test]
fn form_companions_do_not_use_unsupported_command_declarations_as_proof() {
    let detail = format!("{PRODUCTS}.Setting.Companions.Item.ProductsMenu.Item.MenuCopyRows");
    for xml in [
        DOCUMENT
            .replace(
                "<Commands>",
                "<vendor:Commands xmlns:vendor=\"urn:future\">",
            )
            .replace("</Commands>", "</vendor:Commands>"),
        DOCUMENT.replace("<Commands>", "<Commands xsi:nil=\"true\">"),
        DOCUMENT.replace(
            "<Commands>",
            "<Commands><Command name=\"CopyRows\" id=\"80\"/></Commands><Commands>",
        ),
        DOCUMENT.replace(
            "<Command name=\"CopyRows\" id=\"1\"/>",
            "<Command name=\"CopyRows\" id=\"1\" xsi:nil=\"true\"/>",
        ),
    ] {
        let data = parse(&xml);
        assert!(!data.companion_commands.contains_key("copyrows"));
        let fixture = install(&xml);
        let button = read(&fixture, &detail);
        assert_eq!(button["props"]["CommandName"], "Form.Command.CopyRows");
        assert!(button["props"].get("commandAt").is_none());
    }
}

#[test]
fn form_companions_withhold_additions_in_mixed_and_repeated_child_items() {
    let mixed = CATALOG.replacen("<ChildItems>", "<ChildItems>unexpected text", 1);
    let fixture = install(&mixed);
    let root = companions(&fixture, FORM, 0);
    assert_eq!(read(&fixture, &root)["items"], json!([]));
    assert!(read(&fixture, &root)["limits"][0]
        .as_str()
        .unwrap()
        .contains("container"));
    let owner = format!("{FORM}.Item.Currencies");
    let scoped = companions(&fixture, &owner, 0);
    assert_eq!(read(&fixture, &scoped)["items"], json!([]));
    assert_eq!(
        read(&fixture, &format!("{FORM}.Item.Column"))["props"]["parentAt"],
        owner
    );

    let repeated = DOCUMENT.replacen(
        "</ChildItems></UsualGroup>",
        "</ChildItems><ChildItems/></UsualGroup>",
        1,
    );
    let fixture = install(&repeated);
    let scoped = companions(&fixture, PRODUCTS, 0);
    assert_eq!(read(&fixture, &scoped)["items"], json!([]));
    assert!(read(&fixture, &scoped)["limits"][0]
        .as_str()
        .unwrap()
        .contains("duplicate"));
    assert_eq!(
        read(&fixture, &format!("{FORM}.Item.Column"))["props"]["parentAt"],
        PRODUCTS
    );
}
