use super::{
    install_form_metadata_test_sources, refusal_codes, write, RealReaderFixture, ViewRequest,
};
use serde_json::{json, Value};
use unica_metadata::support_state::{ObjectSupportData, ObjectSupportState};
use unica_workspace::test_support::tree_snapshot;

const FORM: &str = "main:CommonForm.ОбщаяФорма";
const CARD: &str = include_str!("../../../../../../tests/fixtures/acceptance/form-command-composition/src/Catalogs/Currency/Forms/Card/Ext/Form.xml");
const LIST: &str = include_str!("../../../../../../tests/fixtures/acceptance/form-command-composition/src/Catalogs/Currency/Forms/List/Ext/Form.xml");
const ORDER: &str = include_str!("../../../../../../tests/fixtures/acceptance/form-command-composition/src/Documents/Order/Forms/Card/Ext/Form.xml");

fn install(xml: &str) -> RealReaderFixture {
    let fixture = RealReaderFixture::new();
    install_form_metadata_test_sources(&fixture);
    write(
        &fixture.source.join("CommonForms/ОбщаяФорма/Ext/Form.xml"),
        xml,
    );
    fixture
}

fn read(fixture: &RealReaderFixture, address: &str) -> Value {
    let result = fixture
        .view_service()
        .view(ViewRequest::new(address).unwrap());
    assert!(result.ok, "{address}: {:?}", refusal_codes(&result));
    result.data.unwrap()
}

fn no_node(fixture: &RealReaderFixture, address: &str) {
    let result = fixture
        .view_service()
        .view(ViewRequest::new(address).unwrap());
    assert!(!result.ok, "{address} unexpectedly exists");
    assert!(result.data.is_none());
}

fn entries(fixture: &RealReaderFixture, collection: &str, count: usize) -> Vec<Value> {
    let service = fixture.view_service();
    let mut cursor = None;
    let mut entries = Vec::new();
    loop {
        let mut request = ViewRequest::new(collection).unwrap().with_limit(7).unwrap();
        if let Some(cursor) = cursor.take() {
            request = request.with_cursor(cursor);
        }
        let result = service.view(request);
        assert!(result.ok, "{collection}: {:?}", refusal_codes(&result));
        let payload = result.data.unwrap();
        for item in payload["items"].as_array().unwrap() {
            let mut row = item.as_object().unwrap().clone();
            assert!(row.get("at").is_none(), "{item}");
            assert!(row.get("can").is_none(), "{item}");
            assert!(row.get("limits").is_none(), "{item}");
            if let Some(link) = row.remove("commandAt") {
                assert_eq!(link, format!("main:{}", row["command"].as_str().unwrap()));
            }
            entries.push(Value::Object(row));
        }
        assert!(entries.len() <= count);
        cursor = result.cursor;
        if cursor.is_none() {
            break;
        }
        assert!(entries.len() < count);
    }
    assert_eq!(entries.len(), count);
    entries
}

fn typed_facts(rows: &Value, expected: &[Value]) {
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), expected.len());
    for (i, (row, expected)) in rows.iter().zip(expected).enumerate() {
        assert_eq!(row["ordinal"], i + 1);
        assert_eq!(row["limits"], json!([]));
        let mut facts = row["facts"].as_object().unwrap().clone();
        facts.retain(|_, value| !value.is_null());
        assert_eq!(&Value::Object(facts), expected);
    }
}

fn assert_panel(
    fixture: &RealReaderFixture,
    internal: &Value,
    emitted: &Value,
    name: &str,
    expected: &[Value],
) {
    assert_eq!(internal["name"], name);
    typed_facts(&internal["items"], expected);
    let panel_at = emitted["at"].as_str().unwrap();
    assert_eq!(&read(fixture, panel_at), emitted);
    assert_eq!(
        emitted["props"],
        json!({"sourcePath":format!("CommandInterface/{name}")})
    );
    assert_eq!(
        emitted["branches"],
        json!([{"at":format!("{panel_at}.Item"),"count":expected.len()}])
    );
    let collection = emitted["branches"][0]["at"].as_str().unwrap();
    assert_eq!(entries(fixture, collection, expected.len()), expected);
}

/// rule: INV.SOURCE.METADATA-NODE-PROPERTIES
#[test]
fn form_command_composition_preserves_all_48_rows_and_typed_settings() {
    let roles = json!([{"role":"Role.Editor","value":true},{"role":"Role.Auditor","value":false}]);
    let card = vec![
        json!({"command":"DataProcessor.МеждународныйКлассификаторВалют.Command.ПодборИзКлассификатора","type":"Auto","defaultVisible":false,"visible":{"common":false}}),
        json!({"command":"CommonCommand.History","type":"Auto","defaultVisible":true,"visible":{"common":true}}),
        json!({"command":"CommonCommand.Publish","type":"Auto","attribute":"","visible":{"common":false,"roles":roles}}),
        json!({"command":"CommonCommand.Attachments","type":"Auto"}),
    ];
    let list = vec![
        json!({"command":"DataProcessor.ЗагрузкаКурсовВалютЕЦБ.Command.ЗагрузитьКурсыВалютЕЦБ","type":"Added","index":1,"commandGroup":"FormNavigationPanelGoTo","defaultVisible":false,"visible":{"common":false}}),
        json!({"command":"CommonCommand.PreviousRates","type":"Added","index":0,"attribute":"Object.BaseRate"}),
    ];
    let mut order_navigation = vec![
        json!({"command":"CommonCommand.RelatedDocuments","type":"Added","index":0,"commandGroup":"FormNavigationPanelGoTo","attribute":"Object.Base","defaultVisible":false,"visible":{"common":false,"roles":roles}}),
        json!({"command":"CommonCommand.RelatedDocuments","type":"Added","index":3,"commandGroup":"FormNavigationPanelSeeAlso","attribute":"","defaultVisible":true}),
    ];
    order_navigation.extend((3..=11).map(|n| {
        json!({"command":format!("CommonCommand.Navigation{n}"),"type":"Auto","defaultVisible":false})
    }));
    let mut order_bar = vec![
        json!({"command":"CommonCommand.RelatedDocuments","type":"Auto","commandGroup":"FormCommandBarImportant","visible":{"common":false}}),
    ];
    order_bar.extend((2..=31).map(
        |n| json!({"command":format!("CommonCommand.CommandBar{n}"),"type":"Auto","index":n-1}),
    ));
    let exclusions = ["Post", "PostAndClose", "Reread", "SetDeletionMark", "Write"]
        .map(|command| json!({"command":command}));
    let mobile = [
        json!({"presentation":"","checkState":0,"value":{"type":"string","value":"КоманднаяПанель"}}),
    ];
    for (xml, navigation, bar, settings) in [
        (CARD, card.as_slice(), None, &["CommandInterface"][..]),
        (
            LIST,
            list.as_slice(),
            None,
            &["CommandInterface", "MobileDeviceCommandBarContent"][..],
        ),
        (
            ORDER,
            order_navigation.as_slice(),
            Some(order_bar.as_slice()),
            &["CommandInterface", "CommandSet"][..],
        ),
    ] {
        let parsed = unica_forms_designer::codec::parse_form_info_xml(
            xml,
            "Форма".into(),
            String::new(),
            ObjectSupportData {
                state: ObjectSupportState::Locked,
                direct_edit_safe: Some(false),
            },
            None,
        )
        .unwrap();
        let internal = serde_json::to_value(&parsed.command_composition).unwrap();
        assert!(serde_json::to_value(&parsed)
            .unwrap()
            .get("commandComposition")
            .is_none());
        let fixture = install(xml);
        let before = tree_snapshot(&fixture.source);
        let form = read(&fixture, FORM);
        assert_eq!(form["branches"][0]["at"], format!("{FORM}.Item"));
        assert_eq!(form["branches"][1]["at"], format!("{FORM}.Attribute"));
        assert_eq!(
            form["branches"][2],
            json!({"at":format!("{FORM}.Parameter"),"count":0})
        );
        assert_eq!(form["branches"][3]["at"], format!("{FORM}.Command"));
        let setting_at = format!("{FORM}.Setting");
        let branch = form["branches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|branch| branch["at"] == setting_at)
            .unwrap();
        assert_eq!(branch["count"], settings.len());
        assert!(form["branches"].as_array().unwrap().iter().any(|branch| {
            branch["at"] == format!("{FORM}.Setting.CommandInterface")
                && branch["count"] == 1 + usize::from(bar.is_some())
        }));
        let published = read(&fixture, &setting_at);
        let published = published["items"].as_array().unwrap();
        assert_eq!(published.len(), settings.len());
        for (item, name) in published.iter().zip(settings) {
            let at = item["at"].as_str().unwrap();
            assert_eq!(at, format!("{FORM}.Setting.{name}"));
            assert_eq!(&read(&fixture, at), item);
            let collection = item["branches"][0]["at"].as_str().unwrap();
            match *name {
                "CommandInterface" => {
                    let panels = read(&fixture, collection);
                    let panels = panels["items"].as_array().unwrap();
                    assert_eq!(panels.len(), 1 + usize::from(bar.is_some()));
                    let internal = &internal["commandInterface"]["items"];
                    assert_panel(
                        &fixture,
                        &internal[0],
                        &panels[0],
                        "NavigationPanel",
                        navigation,
                    );
                    if let Some(bar) = bar {
                        assert_panel(&fixture, &internal[1], &panels[1], "CommandBar", bar);
                    }
                }
                "CommandSet" => {
                    typed_facts(&internal["commandSet"]["items"], &exclusions);
                    assert_eq!(entries(&fixture, collection, 5), exclusions);
                }
                "MobileDeviceCommandBarContent" => {
                    typed_facts(&internal["mobileDeviceCommandBarContent"]["items"], &mobile);
                    assert_eq!(entries(&fixture, collection, 1), mobile);
                }
                _ => unreachable!("unexpected form setting"),
            }
        }
        assert_eq!(tree_snapshot(&fixture.source), before);
    }
}

#[test]
fn form_command_composition_keeps_empty_absent_and_other_settings_distinct() {
    let xml = r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform" version="2.20">
        <CommandSet/>
        <Attributes><ConditionalAppearance/></Attributes>
        <CommandInterface><CommandBar/></CommandInterface>
    </Form>"#;
    let fixture = install(xml);
    let settings = read(&fixture, &format!("{FORM}.Setting"));
    let settings = settings["items"].as_array().unwrap();
    assert_eq!(settings.len(), 3);
    let appearance = format!("{FORM}.Setting.ConditionalAppearance");
    assert_eq!(settings[0]["at"], appearance);
    assert_eq!(
        settings[0]["props"],
        json!({"sourcePath":"Attributes/ConditionalAppearance","ruleCount":0})
    );
    assert_eq!(&read(&fixture, &appearance), &settings[0]);
    let excluded = settings[2]["branches"][0]["at"].as_str().unwrap();
    assert_eq!(settings[2]["branches"][0]["count"], 0);
    assert_eq!(read(&fixture, excluded)["items"], json!([]));
    let panel_collection = settings[1]["branches"][0]["at"].as_str().unwrap();
    let panels = read(&fixture, panel_collection);
    assert_eq!(panels["items"][0]["branches"][0]["count"], 0);
    let panel_entries = panels["items"][0]["branches"][0]["at"].as_str().unwrap();
    assert_eq!(read(&fixture, panel_entries)["items"], json!([]));
    no_node(&fixture, &format!("{panel_collection}.NavigationPanel"));
    no_node(
        &fixture,
        &format!("{FORM}.Setting.MobileDeviceCommandBarContent"),
    );
}

#[test]
fn form_command_composition_reports_damage_without_losing_neighbors_or_ordinals() {
    let xml = LIST
        .replace("xmlns:xs=", "xmlns:schema=")
        .replace("xs:string", "schema:string")
        .replace(
            "</MobileDeviceCommandBarContent>",
            r#"<xr:Item><xr:Value xsi:type="schema:string"/></xr:Item>
               <xr:Item><xr:Value xsi:type="schema:boolean">true</xr:Value><xr:CheckState>0</xr:CheckState></xr:Item>
               </MobileDeviceCommandBarContent>"#,
        )
        .replace("<NavigationPanel>", "<NavigationPanel><VendorItem/>")
        .replace("<Index>1</Index>", "<Index>oops</Index>")
        .replace("<DefaultVisible>false", "<DefaultVisible>oops")
        .replace(
            "<xr:Common>false</xr:Common>",
            r#"<xr:Common>false</xr:Common><xr:Value>false</xr:Value><xr:Value name="Role.Valid">true</xr:Value>"#,
        );
    let fixture = install(&xml);
    let panel = format!("{FORM}.Setting.CommandInterface.Item.NavigationPanel");
    let collection = read(&fixture, &format!("{panel}.Item"));
    assert_eq!(
        collection["limits"],
        json!(["entry 1: unsupported element VendorItem"])
    );
    assert!(collection["items"][0].get("at").is_none());
    let first = &collection["items"][0];
    assert_eq!(
        first["command"],
        "DataProcessor.ЗагрузкаКурсовВалютЕЦБ.Command.ЗагрузитьКурсыВалютЕЦБ"
    );
    assert!(first.get("commandAt").is_none());
    assert_eq!(first["commandGroup"], "FormNavigationPanelGoTo");
    assert_eq!(first["type"], "Added");
    assert_eq!(
        first["visible"],
        json!({"common":false,"roles":[{"role":"Role.Valid","value":true}]})
    );
    let limits = first["limits"].as_array().unwrap();
    assert_eq!(limits.len(), 3);
    for expected in [
        "Index: invalid integer",
        "DefaultVisible: invalid boolean",
        "Visible/Value[1]: role name is absent",
    ] {
        assert!(limits.contains(&json!(expected)));
    }
    assert!(collection["items"][1].get("at").is_none());
    assert_eq!(collection["items"][1]["index"], 0);
    no_node(&fixture, &format!("{panel}.Item.Entry1"));
    let mobile = read(
        &fixture,
        &format!("{FORM}.Setting.MobileDeviceCommandBarContent.Item"),
    );
    assert_eq!(
        mobile["items"][0]["value"],
        json!({"type":"string","value":"КоманднаяПанель"})
    );
    assert_eq!(
        mobile["items"][1],
        json!({"value":{"type":"string","value":""}})
    );
    assert_eq!(mobile["items"][2]["checkState"], 0);
    assert_eq!(
        mobile["items"][2]["limits"],
        json!(["Value: unsupported xsi:type for a mobile command"])
    );
    assert_eq!(
        read(&fixture, &format!("{FORM}.Attribute"))["items"][0]["at"],
        format!("{FORM}.Attribute.Status")
    );
}

#[test]
fn form_command_composition_preserves_full_visibility_in_a_collection_row() {
    let role = format!("Role.{}", "LongRole".repeat(300));
    let xml = CARD.replace(
        "<xr:Common>false</xr:Common>",
        &format!(r#"<xr:Common>false</xr:Common><xr:Value name="{role}">false</xr:Value>"#),
    );
    let fixture = install(&xml);
    let collection = format!("{FORM}.Setting.CommandInterface.Item.NavigationPanel.Item");
    let data = read(&fixture, &collection);
    let row = &data["items"][0];
    assert_eq!(row["defaultVisible"], false);
    assert_eq!(
        row["visible"],
        json!({"common":false,"roles":[{"role":role,"value":false}]}),
    );
    assert!(row.get("limits").is_none());
    assert!(row.get("at").is_none());
    no_node(&fixture, &format!("{collection}.Entry1"));
}

#[test]
fn form_command_composition_links_only_to_existing_form_commands() {
    let xml = CARD
        .replace("CommonCommand.History", "Form.Command.Local")
        .replace("CommonCommand.Attachments", "Form.Command.Absent");
    let fixture = install(&xml);
    let collection = format!("{FORM}.Setting.CommandInterface.Item.NavigationPanel.Item");
    let data = read(&fixture, &collection);
    let defined = &data["items"][1];
    assert_eq!(defined["commandAt"], format!("{FORM}.Command.Local"));
    assert_eq!(
        read(&fixture, defined["commandAt"].as_str().unwrap())["kind"],
        "Command"
    );
    let absent = &data["items"][3];
    assert_eq!(absent["command"], "Form.Command.Absent");
    assert!(absent.get("commandAt").is_none());
    for damaged in [
        xml.replace("<Commands>", r#"<Commands xsi:nil="true">"#),
        xml.replace("</Commands>", "</Commands><Commands/>"),
        xml.replace(
            "</Commands>",
            r#"<Command name="local" id="8"/></Commands>"#,
        ),
    ] {
        let data = read(&install(&damaged), &collection);
        assert_eq!(data["items"][1]["command"], "Form.Command.Local");
        assert!(data["items"][1].get("commandAt").is_none());
    }
}

#[test]
fn form_command_composition_withholds_empty_command_names_and_nil_container_contents() {
    let xml = LIST.replace(
        "<CommandInterface>",
        "<CommandSet><ExcludedCommand> </ExcludedCommand><ExcludedCommand>Write</ExcludedCommand></CommandSet><CommandInterface>",
    ).replace(
        "<MobileDeviceCommandBarContent>",
        r#"<MobileDeviceCommandBarContent xsi:nil="true">"#,
    ).replace(
        "<Command>DataProcessor.ЗагрузкаКурсовВалютЕЦБ.Command.ЗагрузитьКурсыВалютЕЦБ</Command>",
        "<Command/>",
    ).replace(
        "<Visible>",
        r#"<Visible xsi:nil="1">"#,
    );
    let fixture = install(&xml);
    let collection = read(
        &fixture,
        &format!("{FORM}.Setting.CommandInterface.Item.NavigationPanel.Item"),
    );
    let entry = &collection["items"][0];
    assert_eq!(entry["type"], "Added");
    assert_eq!(entry["index"], 1);
    assert_eq!(entry["commandGroup"], "FormNavigationPanelGoTo");
    assert_eq!(entry["defaultVisible"], false);
    assert!(entry.get("commandAt").is_none());
    assert_eq!(
        entry["limits"],
        json!([
            "Visible: nil or invalid xsi:nil; role flags were not read",
            "Command: empty command name"
        ])
    );
    let excluded = read(&fixture, &format!("{FORM}.Setting.CommandSet.Item"));
    assert!(excluded["items"][0].get("command").is_none());
    assert_eq!(
        excluded["items"][0]["limits"],
        json!(["ExcludedCommand: empty command name"])
    );
    assert_eq!(excluded["items"][1], json!({"command":"Write"}));
    let mobile = read(
        &fixture,
        &format!("{FORM}.Setting.MobileDeviceCommandBarContent.Item"),
    );
    assert_eq!(mobile["items"], json!([]));
    assert_eq!(
        mobile["limits"],
        json!(["nil or invalid xsi:nil in a container; children were not read"])
    );
}

#[test]
fn form_command_composition_requires_a_non_nil_form() {
    let original = LIST
        .replace("xmlns:xsi=", "xmlns:instance=")
        .replace("xsi:type=", "instance:type=")
        .replace("<CommandInterface>", "<CommandSet/><CommandInterface>");
    for nil in ["true", "1", "invalid", "&#160;0"] {
        let xml = original.replace("<Form ", &format!(r#"<Form instance:nil="{nil}" "#));
        let fixture = install(&xml);
        let owner = read(&fixture, FORM);
        assert!(
            owner["limits"].as_array().unwrap().iter().any(|limit| {
                limit
                    .as_str()
                    .is_some_and(|s| s.contains("Form") && s.contains("xsi:nil"))
            }),
            "{owner}"
        );
        assert!(!owner["branches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|branch| branch["at"] == format!("{FORM}.Setting")));
        for suffix in [
            "Setting",
            "Setting.CommandInterface",
            "Setting.CommandSet",
            "Setting.MobileDeviceCommandBarContent",
            "Setting.CommandInterface.Item.Entry1",
        ] {
            no_node(&fixture, &format!("{FORM}.{suffix}"));
        }
        assert_eq!(
            read(&fixture, &format!("{FORM}.Metadata"))["kind"],
            "Metadata"
        );
    }
    for attrs in [
        r#"instance:nil=" &#9;false&#13;""#,
        r#"instance:nil="0""#,
        r#"xmlns:other="urn:other" other:nil="true""#,
    ] {
        let fixture = install(&original.replace("<Form ", &format!("<Form {attrs} ")));
        let settings = read(&fixture, &format!("{FORM}.Setting"));
        assert_eq!(settings["items"].as_array().unwrap().len(), 3);
        assert!(read(&fixture, FORM).get("limits").is_none());
    }
}

#[test]
fn form_command_composition_reads_only_xml_whitespace_around_typed_values() {
    let xml = LIST
        .replace("<Index>1", "<Index>&#160;1")
        .replace("<DefaultVisible>false", "<DefaultVisible>false&#160;")
        .replace("<Index>0", "<Index>&#13; -2&#9;")
        .replace("<xr:Common>false", "<xr:Common> &#10;0&#9;");
    let fixture = install(&xml);
    let panel = format!("{FORM}.Setting.CommandInterface.Item.NavigationPanel.Item");
    let data = read(&fixture, &panel);
    let bad = &data["items"][0];
    assert_eq!(
        bad["limits"],
        json!(["Index: invalid integer", "DefaultVisible: invalid boolean"])
    );
    assert!(bad.get("index").is_none());
    assert!(bad.get("defaultVisible").is_none());
    assert_eq!(bad["visible"], json!({"common":false}));
    let good = &data["items"][1];
    assert_eq!(good["index"], -2);
    assert!(good.get("limits").is_none());
}

#[test]
fn form_command_composition_preserves_exact_integral_mobile_check_states() {
    let cases = [
        ("0.0", Ok(0)),
        ("&#13;+0001.00 ", Ok(1)),
        ("-.00", Ok(0)),
        ("-2147483648.000", Ok(i32::MIN)),
        ("2147483647.", Ok(i32::MAX)),
        (
            "2147483648",
            Err("unsupported decimal outside the signed integer profile"),
        ),
        (
            "0.0000000000000000000000000000000000000000000001",
            Err("unsupported decimal outside the signed integer profile"),
        ),
        ("1e0", Err("invalid decimal")),
        (".", Err("invalid decimal")),
        ("--0", Err("invalid decimal")),
        ("&#160;0", Err("invalid decimal")),
    ];
    let rows = cases.iter().map(|(raw, _)| format!(
        r#"<xr:Item><xr:CheckState>{raw}</xr:CheckState><xr:Value xsi:type="xs:string">Mobile</xr:Value></xr:Item>"#
    )).collect::<String>();
    let (prefix, rest) = LIST.split_once("<xr:Item>").unwrap();
    let (_, suffix) = rest.split_once("</xr:Item>").unwrap();
    let fixture = install(&format!("{prefix}{rows}{suffix}"));
    let collection = read(
        &fixture,
        &format!("{FORM}.Setting.MobileDeviceCommandBarContent.Item"),
    );
    let items = collection["items"].as_array().unwrap();
    assert_eq!(items.len(), cases.len());
    for ((raw, expected), item) in cases.into_iter().zip(items) {
        assert_eq!(item["value"], json!({"type":"string","value":"Mobile"}));
        match expected {
            Ok(value) => {
                assert_eq!(item["checkState"], value, "{raw}");
                assert!(item.get("limits").is_none(), "{raw}");
            }
            Err(reason) => {
                assert!(item.get("checkState").is_none(), "{raw}");
                assert_eq!(
                    item["limits"],
                    json!([format!("CheckState: {reason}")]),
                    "{raw}"
                );
            }
        }
    }
}
