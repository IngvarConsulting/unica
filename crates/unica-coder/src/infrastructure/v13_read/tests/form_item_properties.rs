use super::{write, RealReaderFixture, ViewRequest};
use serde_json::{json, Value};
use unica_workspace::test_support::tree_snapshot;

const XML: &str = include_str!("../../../../../../tests/fixtures/acceptance/workspace-form-item-observed-properties/src/Catalogs/Items/Forms/Main/Ext/Form.xml");
const FORM: &str = "main:Report.ParityReport.Form.MainForm";
const FORM_PATH: &str = "Reports/ParityReport/Forms/MainForm/Ext/Form.xml";
const PRICE: &str = "main:Report.ParityReport.Form.MainForm.Item.Layout.Item.Price";

fn fixture(xml: &str) -> RealReaderFixture {
    let fixture = RealReaderFixture::new();
    write(&fixture.source.join(FORM_PATH), xml);
    fixture
}

fn read(fixture: &RealReaderFixture, at: &str) -> Value {
    let result = fixture.view_service().view(ViewRequest::new(at).unwrap());
    assert!(result.ok, "{at}: {result:?}");
    result.data.unwrap()
}

/// rule: INV.SOURCE.METADATA-NODE-PROPERTIES
/// rule: INV.WIRE.READ-PAGE-BUDGET
#[test]
fn form_item_properties_follow_declared_kinds_and_remain_consistent_across_pages() {
    let fixture = fixture(XML);
    let before = tree_snapshot(&fixture.source);
    let at = format!("{FORM}.Item");
    let request = || ViewRequest::new(&at).unwrap().with_limit(4).unwrap();
    let service = fixture.view_service();
    let mut next = Some(request());
    let mut collected = Vec::new();
    while let Some(page) = next.take() {
        let result = service.view(page);
        assert!(result.ok, "{result:?}");
        let data = result.data.unwrap();
        assert_eq!(data["total"], 11);
        collected.extend(data["items"].as_array().unwrap().iter().cloned());
        next = result.cursor.map(|cursor| request().with_cursor(cursor));
    }
    assert_eq!(collected.len(), 11);
    for item in collected {
        let node = read(&fixture, item["at"].as_str().unwrap());
        assert_eq!(node["props"], item["props"]);
    }

    let price = read(&fixture, PRICE);
    assert_eq!(price["props"]["title"], "ru = 'Price'");
    assert_eq!(price["props"]["DataPath"], "Record.Price");
    assert_eq!(
        price["props"]["MinValue"],
        json!({"type":"xs:decimal","value":"-99.00"})
    );
    assert_eq!(price["props"]["ChoiceList"].as_array().unwrap().len(), 2);
    assert!(price["props"].get("AutoRefresh").is_none());
    assert!(price["props"].get("VendorOnly").is_none());
    assert!(price["limits"][0]
        .as_str()
        .unwrap()
        .contains("ChoiceList is incomplete"));
    let button = read(&fixture, &format!("{FORM}.Item.Action"));
    assert!(button["props"].get("SpinButton").is_none());
    assert_eq!(button["props"]["DefaultButton"], false);
    let rows = read(&fixture, &format!("{FORM}.Item.Rows"));
    assert_eq!(rows["props"]["AutoRefreshPeriod"], 0);
    assert_eq!(rows["props"]["VerticalLines"], false);
    assert!(rows["props"].get("RowFilter").is_none());
    assert!(rows.get("limits").is_none());
    assert_eq!(tree_snapshot(&fixture.source), before);
}

#[test]
fn form_item_properties_confirm_namespaces_and_keep_damage_local() {
    let xml = XML
        .replace(
            "xmlns:xs=",
            "xmlns:schema=\"http://www.w3.org/2001/XMLSchema\" xmlns:xs=",
        )
        .replace(
            "<MinValue xsi:type=\"xs:decimal\">",
            "<MinValue xsi:type=\"schema:decimal\">",
        )
        .replace(
            "<RowFilter xsi:nil=\"true\"/>",
            "<RowFilter><alien:Unknown/></RowFilter>",
        )
        .replace(
            "<DropListWidth>0</DropListWidth>",
            "<DropListWidth>0</DropListWidth><DropListWidth>1</DropListWidth>",
        );
    let fixture = fixture(&xml);
    let node = read(&fixture, PRICE);
    assert_eq!(
        node["props"]["MinValue"],
        json!({"type":"xs:decimal","value":"-99.00"})
    );
    assert!(node["props"].get("DropListWidth").is_none());
    assert!(node["limits"]
        .to_string()
        .contains("DropListWidth is unreadable"));
    let damaged = read(&fixture, &format!("{FORM}.Item.Layout.Item.Damaged"));
    assert!(damaged["props"].get("MinValue").is_none());
    assert!(damaged["props"].get("ChoiceHistoryOnInput").is_none());
    assert_eq!(
        damaged["props"]["MaxValue"],
        json!({"type":"xs:string","value":"100"})
    );
    let table = read(&fixture, &format!("{FORM}.Item.Rows"));
    assert!(table["props"].get("RowFilter").is_none());
    assert_eq!(table["props"]["AutoRefresh"], true);
    assert!(table["limits"]
        .to_string()
        .contains("RowFilter is unreadable"));
}

#[test]
fn form_item_properties_do_not_read_foreign_or_nilled_element_owners() {
    let xml = XML.replace(
        "</ChildItems>\n</Form>",
        r#"<InputField name="Nilled" id="101" xsi:nil="true"><SpinButton>true</SpinButton><VerticalStretch>true</VerticalStretch>
             <Title><v8:item><v8:lang>en</v8:lang><v8:content>Broken title</v8:content></v8:item></Title>
             <InputHint><v8:item><v8:lang>en</v8:lang><v8:content>Broken hint</v8:content></v8:item></InputHint>
           </InputField>
           <UsualGroup name="Foreign" id="102"><alien:ChildItems>
             <InputField name="Intruder" id="103"><SpinButton>true</SpinButton>
               <ToolTip><v8:item><v8:lang>en</v8:lang><v8:content>Broken tooltip</v8:content></v8:item></ToolTip>
             </InputField>
           </alien:ChildItems></UsualGroup>
           <UsualGroup name="Mixed" id="104"><ChildItems>text
             <InputField name="Child" id="105"><SpinButton>true</SpinButton></InputField>
           </ChildItems></UsualGroup>
           <UsualGroup name="Duplicate" id="106"><ChildItems>
             <InputField name="Child" id="107"><SpinButton>true</SpinButton></InputField>
           </ChildItems><ChildItems/></UsualGroup>
           <InputField name="NilFlag" id="108"><SpinButton xsi:nil="true"/><Width>0</Width></InputField>
           <InputField name="ExplicitStretch" id="109"><VerticalStretch>false</VerticalStretch></InputField>
           </ChildItems></Form>"#,
    );
    let fixture = fixture(&xml);
    let nilled = read(&fixture, &format!("{FORM}.Item.Nilled"));
    assert!(nilled["props"].get("SpinButton").is_none());
    assert!(nilled["props"].get("VerticalStretch").is_none());
    assert!(nilled["props"].get("verticalStretch").is_none());
    let explicit_stretch = read(&fixture, &format!("{FORM}.Item.ExplicitStretch"));
    assert_eq!(explicit_stretch["props"]["VerticalStretch"], false);
    assert_eq!(explicit_stretch["props"]["verticalStretch"], false);
    assert_eq!(nilled["title"], "Nilled");
    assert!(nilled["props"].get("title").is_none());
    assert!(nilled["props"].get("inputHint").is_none());
    assert!(nilled["limits"]
        .to_string()
        .contains("nil or malformed owner"));
    let foreign = read(&fixture, &format!("{FORM}.Item.Foreign.Item.Intruder"));
    assert!(foreign["props"].get("SpinButton").is_none());
    assert!(foreign["props"].get("tooltip").is_none());
    for (owner, reason) in [
        ("Mixed", "mixed text in ChildItems"),
        ("Duplicate", "duplicate ChildItems"),
    ] {
        let child = read(&fixture, &format!("{FORM}.Item.{owner}.Item.Child"));
        assert!(child["props"].get("SpinButton").is_none());
        assert!(child["limits"].to_string().contains(reason));
    }
    let nil_flag = read(&fixture, &format!("{FORM}.Item.NilFlag"));
    assert!(nil_flag["props"].get("SpinButton").is_none());
    assert_eq!(nil_flag["props"]["Width"], 0);
    assert!(nil_flag["limits"]
        .to_string()
        .contains("unexpected nil declaration"));
    assert_eq!(read(&fixture, PRICE)["props"]["SpinButton"], true);
}

#[test]
fn form_item_properties_resolve_style_aliases_and_reject_shadowed_references() {
    let valid = fixture(XML);
    let label = read(&valid, &format!("{FORM}.Item.Label"));
    assert_eq!(label["props"]["TextColor"], "web:FireBrick");
    let item = read(&valid, PRICE);
    assert_eq!(item["props"]["FooterFont"]["ref"], "style:NormalTextFont");
    assert_eq!(
        item["props"]["ChoiceList"][0]["presentation"],
        "Display label"
    );
    assert_eq!(
        item["props"]["ChoiceList"][0]["value"]["presentation"],
        "en = 'Preferred'"
    );
    assert_eq!(item["props"]["ChoiceList"][0]["checkState"], 0);

    let invalid = fixture(
        &XML.replace("<TextColor>", "<TextColor xmlns:w=\"urn:shadow\">")
            .replace("<FooterFont ref=\"st:", "<FooterFont ref=\"missing:"),
    );
    let label = read(&invalid, &format!("{FORM}.Item.Label"));
    assert!(label["props"].get("TextColor").is_none());
    assert_eq!(label["props"]["Hyperlink"], true);
    assert!(label["limits"]
        .to_string()
        .contains("TextColor is unreadable"));
    let price = read(&invalid, PRICE);
    assert!(price["props"].get("FooterFont").is_none());
    assert_eq!(price["props"]["FooterDataPath"], "Record.Total");
    assert!(price["limits"]
        .to_string()
        .contains("FooterFont is unreadable"));
}

#[test]
fn form_item_properties_use_xml_whitespace_for_typed_leaves() {
    let xml = XML
        .replace(
            "<SpinButton>true</SpinButton>",
            "<SpinButton>&#160;true&#160;</SpinButton>",
        )
        .replace(
            "<AutoRefreshPeriod>0</AutoRefreshPeriod>",
            "<AutoRefreshPeriod>&#160;0&#160;</AutoRefreshPeriod>",
        );
    let fixture = fixture(&xml);
    let price = read(&fixture, PRICE);
    assert!(price["props"].get("SpinButton").is_none());
    assert!(price["limits"].to_string().contains("invalid XML boolean"));
    let rows = read(&fixture, &format!("{FORM}.Item.Rows"));
    assert!(rows["props"].get("AutoRefreshPeriod").is_none());
    assert!(rows["limits"]
        .to_string()
        .contains("expected a nonnegative integer"));
}

#[test]
fn form_item_properties_expose_a_complete_large_choice_list_by_property_address() {
    let choices = (0..120)
        .map(|index| {
            format!(r#"<xr:Link><xr:Name>Filter.Link{index}</xr:Name><xr:DataPath xsi:type="xs:string">Record.Field{index}</xr:DataPath><xr:ValueChange>DontChange</xr:ValueChange></xr:Link>"#)
        })
        .collect::<String>();
    let start = XML.find("<ChoiceParameterLinks>").unwrap();
    let end = XML.find("</ChoiceParameterLinks>").unwrap() + "</ChoiceParameterLinks>".len();
    let mut xml = XML.to_owned();
    xml.replace_range(
        start..end,
        &format!("<ChoiceParameterLinks>{choices}</ChoiceParameterLinks>"),
    );
    let fixture = fixture(&xml);
    let compact = read(&fixture, PRICE);
    assert!(compact["props"].get("ChoiceParameterLinks").is_none());
    assert!(compact["limits"]
        .to_string()
        .contains(&format!("{PRICE}.Props.ChoiceParameterLinks")));
    let whole =
        crate::infrastructure::v13_read_projection::with_whole_prop("ChoiceParameterLinks", || {
            read(&fixture, PRICE)
        });
    let links = whole["props"]["ChoiceParameterLinks"].as_array().unwrap();
    assert_eq!(links.len(), 120);
    for (index, link) in links.iter().enumerate() {
        assert_eq!(
            link,
            &json!({
                "name": format!("Filter.Link{index}"),
                "dataPaths": [format!("Record.Field{index}")],
                "valueChange": "DontChange",
            })
        );
    }
    assert_eq!(whole["props"]["MinValue"], compact["props"]["MinValue"]);
}
