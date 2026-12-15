use super::{write, RealReaderFixture, ViewRequest};
use serde_json::{json, Value};
use unica_workspace::test_support::tree_snapshot;

const XML: &str = include_str!(
    "../../../../../../tests/fixtures/acceptance/workspace-form-data-properties/src/Catalogs/Items/Forms/Main/Ext/Form.xml"
);
const FORM: &str = "main:Report.ParityReport.Form.MainForm";
const FORM_PATH: &str = "Reports/ParityReport/Forms/MainForm/Ext/Form.xml";

fn fixture(xml: &str) -> RealReaderFixture {
    let fixture = RealReaderFixture::new();
    write(&fixture.source.join(FORM_PATH), xml);
    fixture
}

/// rule: CTR.SOURCE.EMPTY-BRANCHES
#[test]
fn additional_columns_need_a_readable_form_to_prove_an_empty_group() {
    let group = format!("{FORM}.Attribute.Object.AdditionalColumns.Empty");
    for xml in [
        XML.replace("</Form>", "<BaseForm/></Form>"),
        XML.replace("</Form>", "<BaseForm xmlns='urn:other'/></Form>"),
        XML.replace("<Attributes>", "<Attributes hidden='true'>"),
        XML.replacen("<Columns>", "<Columns>&#160;", 1),
        XML.replace(
            r#"<AdditionalColumns table="Object.Empty"/>"#,
            r#"<AdditionalColumns table="Object.Empty">&#160;</AdditionalColumns>"#,
        ),
    ] {
        let fixture = fixture(&xml);
        let node = detail(&fixture, &group);
        assert!(node.get("branches").is_none(), "{node:#}");
        let rows = detail(
            &fixture,
            &format!("{FORM}.Attribute.Object.AdditionalColumns.Rows"),
        );
        assert_eq!(rows["branches"][0]["count"], 30);
    }
}

#[test]
fn completion_reads_main_composite_and_untyped_form_attributes() {
    let fixture = fixture(
        r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform" xmlns:v8="http://v8.1c.ru/8.1/data/core"
            xmlns:cfg="http://v8.1c.ru/8.1/data/enterprise/current-config"
            xmlns:xs="http://www.w3.org/2001/XMLSchema" version="2.20"><Attributes>
          <Attribute name="Report" id="1"><Type><v8:Type>cfg:ReportObject.ParityReport</v8:Type></Type><MainAttribute>true</MainAttribute></Attribute>
          <Attribute name="Choice" id="2"><Type><v8:Type>xs:string</v8:Type><v8:Type>xs:decimal</v8:Type><v8:Type>xs:boolean</v8:Type><v8:Type>xs:dateTime</v8:Type>
            <v8:StringQualifiers><v8:Length>20</v8:Length></v8:StringQualifiers>
            <v8:NumberQualifiers><v8:Digits>10</v8:Digits><v8:FractionDigits>2</v8:FractionDigits></v8:NumberQualifiers>
          </Type></Attribute>
          <Attribute name="Untyped" id="3"/>
        </Attributes></Form>"#,
    );
    let module = super::QualifiedAddress::parse(&format!("{FORM}.Module.Form")).unwrap();
    assert_eq!(
        fixture
            .read_authority()
            .completion_form_attributes(&module)
            .unwrap(),
        vec![
            ("Report".into(), Some("ReportObject.ParityReport".into())),
            (
                "Choice".into(),
                Some("String | Number | Boolean | Date".into())
            ),
            ("Untyped".into(), None),
        ]
    );
}

#[test]
fn completion_rows_use_the_attribute_bound_to_each_table() {
    use crate::infrastructure::v13_read::FormRowSource;

    let fixture = fixture(
        r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform" xmlns:v8="http://v8.1c.ru/8.1/data/core"
        xmlns:md="http://v8.1c.ru/8.1/data/enterprise/current-config" xmlns:cfg="urn:foreign" xmlns:core="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema" version="2.20">
      <ChildItems>
        <Table name="Hierarchy" id="1"><DataPath>Tree</DataPath></Table>
        <Table name="Grid" id="2"><DataPath>Doc.Lines</DataPath></Table>
        <Table name="Prices" id="3"><DataPath>Records</DataPath></Table>
        <Table name="Nested" id="4"><DataPath>Doc.Lines.Other</DataPath></Table>
        <Table name="Untyped" id="5"><DataPath>Missing</DataPath></Table>
        <Table name="Invalid" id="6"><DataPath>Records.Lines</DataPath></Table>
        <Table name="Forged" id="7"><DataPath>Other.Lines</DataPath></Table>
        <Table name="ForeignTree" id="9"><DataPath>ForeignTreeData</DataPath></Table>
        <Table name="ForeignSet" id="10"><DataPath>ForeignSetData</DataPath></Table>
        <Table name="Damaged" id="8"><DataPath>DamagedTree</DataPath></Table>
      </ChildItems>
      <Attributes>
        <Attribute name="Tree" id="1"><Type><v8:Type>core:ValueTree</v8:Type></Type><Columns><Column name="Depth" id="1"><Type><v8:Type>xs:boolean</v8:Type></Type></Column></Columns></Attribute>
        <Attribute name="Doc" id="2"><Type><v8:Type>md:DocumentObject.Orders</v8:Type></Type></Attribute>
        <Attribute name="Records" id="3"><Type><v8:Type>md:InformationRegisterRecordSet.Prices</v8:Type></Type></Attribute>
        <Attribute name="Other" id="4"><Type><v8:Type>cfg:DocumentObject.Orders</v8:Type></Type></Attribute>
        <Attribute name="ForeignTreeData" id="6"><Type><v8:Type>cfg:ValueTree</v8:Type></Type></Attribute>
        <Attribute name="ForeignSetData" id="7"><Type><v8:Type>cfg:InformationRegisterRecordSet.Prices</v8:Type></Type></Attribute>
        <Attribute name="DamagedTree" id="5"><Type><v8:Type>core:ValueTree</v8:Type></Type><Columns/><Columns/></Attribute>
      </Attributes></Form>"#,
    );
    let module = super::QualifiedAddress::parse(&format!("{FORM}.Module.Form")).unwrap();
    let authority = fixture.read_authority();
    let attrs = authority.completion_form_attributes(&module).unwrap();
    assert!(attrs.contains(&("Doc".into(), Some("DocumentObject.Orders".into()))));
    assert!(attrs.contains(&("Other".into(), None)));
    assert!(authority.completion_row_source(&module, "Damaged").is_err());
    let row = |name| authority.completion_row_source(&module, name).unwrap();
    assert_eq!(
        row("hierarchy"),
        Some(FormRowSource::Tree(vec![(
            "Depth".to_owned(),
            Some("Boolean".to_owned())
        )]))
    );
    assert!(
        matches!(row("Grid"), Some(FormRowSource::TabularSection { owner, name }) if owner.as_str() == "Document.Orders" && name == "Lines")
    );
    assert!(
        matches!(row("Prices"), Some(FormRowSource::RecordSet(owner)) if owner.as_str() == "InformationRegister.Prices")
    );
    for name in [
        "Nested",
        "Untyped",
        "Invalid",
        "Forged",
        "ForeignTree",
        "ForeignSet",
    ] {
        assert_eq!(row(name), None, "{name}");
    }
}

fn detail(fixture: &RealReaderFixture, at: &str) -> Value {
    let reply = fixture.view_service().view(ViewRequest::new(at).unwrap());
    assert!(reply.ok, "{at}: {reply:?}");
    reply.data.unwrap()
}

/// rule: INV.SOURCE.METADATA-NODE-PROPERTIES
/// rule: INV.WIRE.READ-PAGE-BUDGET
#[test]
fn form_data_properties_match_details_and_preserve_every_paged_column() {
    let fixture = fixture(XML);
    let before = tree_snapshot(&fixture.source);
    let attrs = detail(&fixture, &format!("{FORM}.Attribute"));
    let items = attrs["items"].as_array().unwrap();
    assert_eq!(items.len(), 10);
    for attr in items {
        let at = attr["at"].as_str().unwrap();
        assert_eq!(detail(&fixture, at)["props"], attr["props"], "{at}");
    }
    assert_eq!(items[0]["props"]["fillCheck"], "ShowError");
    assert_eq!(items[0]["props"]["type"], "dateTime");
    assert_eq!(items[1]["props"]["isMain"], true);
    assert_eq!(items[1]["props"]["savedData"], true);
    assert_eq!(
        items[1]["props"]["useAlways"],
        json!(["Object.RegisterRecords", "~Object.Extra"])
    );
    assert_eq!(
        items[1]["props"]["save"],
        json!(["Object", "Object.Settings.Filter", "1/0"])
    );
    assert_eq!(items[2]["props"]["savedData"], false);
    assert_eq!(items[2]["props"]["save"], json!([]));
    assert_eq!(items[2]["props"]["title"], "ru = 'Сумма'; en = 'Amount'");
    assert_eq!(
        items[2]["props"]["functionalOptions"],
        json!(["FunctionalOption.Prices", "FunctionalOption.Taxes"])
    );
    assert!(items[2]["props"].get("VendorOnly").is_none());

    let group_at = items[1]["branches"][0]["at"].as_str().unwrap();
    let groups = detail(&fixture, group_at);
    let groups = groups["items"].as_array().unwrap();
    assert_eq!(groups.len(), 3);
    for group in groups {
        assert_eq!(
            detail(&fixture, group["at"].as_str().unwrap())["props"],
            group["props"]
        );
    }
    assert_eq!(groups[0]["props"]["table"], "Object.Rows");
    assert_eq!(groups[0]["branches"][0]["count"], 30);
    assert_eq!(groups[1]["props"]["table"], "Object.Other");
    assert_eq!(groups[2]["props"]["table"], "Object.Empty");
    assert_eq!(groups[2]["branches"][0]["count"], 0);
    let other = detail(&fixture, groups[1]["branches"][0]["at"].as_str().unwrap());
    assert_eq!(other["items"][0]["title"], "Extra01");
    assert_eq!(other["items"][0]["props"]["type"], "boolean");
    assert_eq!(other["items"][0]["props"]["table"], "Object.Other");
    let empty = detail(&fixture, groups[2]["branches"][0]["at"].as_str().unwrap());
    assert_eq!(empty["items"], json!([]));
    assert!(empty.get("limits").is_none());

    let at = groups[0]["branches"][0]["at"].as_str().unwrap();
    let service = fixture.view_service();
    let request = || ViewRequest::new(at).unwrap().with_limit(20).unwrap();
    let first = service.view(request());
    assert!(first.ok, "{first:?}");
    let second = service.view(request().with_cursor(first.cursor.unwrap()));
    assert!(second.ok, "{second:?}");
    assert!(second.cursor.is_none());
    let first = first.data.unwrap();
    let second = second.data.unwrap();
    assert_eq!(first["total"], 30);
    assert_eq!(second["offset"], 20);
    let ordered = first["items"]
        .as_array()
        .unwrap()
        .iter()
        .chain(second["items"].as_array().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ordered.len(), 30);
    for (position, column) in ordered.into_iter().enumerate() {
        let number = position + 1;
        let name = format!("Extra{number:02}");
        let props = &column["props"];
        assert_eq!(column["at"], format!("{at}.{name}"));
        assert_eq!(props["table"], "Object.Rows");
        assert_eq!(
            props["type"],
            ["decimal(13,2,nonneg)", "string(12,fixed)", "date"][position % 3]
        );
        if number <= 28 {
            assert_eq!(
                props["title"],
                format!("ru = 'Колонка {number}'; en = 'Column {number}'")
            );
        } else {
            assert!(props.get("title").is_none());
        }
        if number == 1 {
            assert_eq!(
                props["functionalOptions"],
                json!(["FunctionalOption.Prices"])
            );
        } else {
            assert!(props.get("functionalOptions").is_none());
        }
        assert_eq!(
            detail(&fixture, column["at"].as_str().unwrap())["props"],
            *props
        );
    }

    let direct_at = format!("{FORM}.Attribute.Rows.Column");
    let direct = detail(&fixture, &direct_at);
    assert_eq!(direct["total"], 7);
    for (idx, column) in direct["items"].as_array().unwrap().iter().enumerate() {
        assert_eq!(column["at"], format!("{direct_at}.Value{:02}", idx + 1));
        assert_eq!(column["props"]["type"], "boolean");
        assert_eq!(column["props"]["parentType"], "ValueTable");
        assert!(column["props"].get("table").is_none());
    }
    assert_eq!(direct["items"][0]["props"]["fillCheck"], "ShowError");
    assert_eq!(
        detail(&fixture, &format!("{FORM}.Attribute.Tree.Column.Branch"))["props"]["parentType"],
        "ValueTree"
    );
    assert_eq!(items[5]["props"]["type"], "ValueList");
    assert_eq!(items[5]["props"]["valueType"], "DocumentRef");
    assert_eq!(items[6]["props"].get("valueType"), Some(&Value::Null));
    assert!(items[7]["props"].get("valueType").is_none());
    assert!(items[7].get("limits").is_none());
    assert_eq!(items[8]["props"]["mainTable"], "Catalog.Items");
    assert_eq!(items[8]["props"]["manualQuery"], false);
    assert!(items[8]["props"].get("valueType").is_none());
    let damaged = &items[9];
    assert!(damaged["props"].get("valueType").is_none());
    assert!(damaged["props"].get("savedData").is_none());
    assert!(damaged["props"].get("fillCheck").is_none());
    assert_eq!(damaged["props"]["useAlways"], json!(["Damaged.Valid"]));
    assert_eq!(damaged["props"]["functionalOptions"], json!([]));
    assert_eq!(damaged["limits"].as_array().unwrap().len(), 4);
    assert_eq!(tree_snapshot(&fixture.source), before);
}

#[test]
fn form_data_properties_report_malformed_and_duplicate_observations_locally() {
    let xml = XML
        .replace("<SavedData>0</SavedData>", "<SavedData>&#160;false&#160;</SavedData>")
        .replace("<Save/>", "<Save><Field> </Field></Save>")
        .replace(
            "<AdditionalColumns table=\"Object.Empty\"/>",
            "<AdditionalColumns table=\"Object.Empty\"/><foreign:AdditionalColumns table=\"Object.Empty\"/><AdditionalColumns table=\"Other.Wrong\"/>",
        )
        .replace(
            "<Column name=\"Extra30\" id=\"130\">",
            "<foreign:Column name=\"Extra01\"/><foreign:Column name=\"Foreign\"/><Column name=\"Extra30\" id=\"130\">",
        )
        .replace(
            "<v8:TypeSet>cfg:DocumentRef</v8:TypeSet>",
            "<v8:Type>xs:decimal</v8:Type><v8:NumberQualifiers><v8:Digits>bad</v8:Digits></v8:NumberQualifiers>",
        )
        .replace(
            r#"<Column name="Extra29" id="129">"#,
            r#"<Column name="Nilled" xsi:nil="true"/><Column name="Mixed">text</Column><Column name="Extra29" id="129">"#,
        )
        .replace(
            r#"<Attribute name="NoSettings" id="8"><Type><v8:Type>v8:ValueListType</v8:Type></Type></Attribute>"#,
            r#"<Attribute name="NoSettings" id="8"><Type><v8:Type>v8:ValueListType</v8:Type></Type><Type><v8:Type>xs:decimal</v8:Type></Type><Settings xsi:type="v8:TypeDescription"><v8:TypeSet>cfg:DocumentRef</v8:TypeSet></Settings></Attribute>"#,
        )
        .replace(
            "<FillCheck>ShowError</FillCheck></Attribute>",
            r#"<FillCheck>ShowError</FillCheck><Columns><AdditionalColumns table="EntryDate.Rows"><Column name="Stray"/></AdditionalColumns></Columns></Attribute>"#,
        );
    let fixture = fixture(&xml);
    let amount = detail(&fixture, &format!("{FORM}.Attribute.Amount"));
    assert!(amount["props"].get("save").is_none());
    assert!(amount["props"].get("savedData").is_none());
    assert_eq!(amount["limits"].as_array().unwrap().len(), 2);
    let list = detail(&fixture, &format!("{FORM}.Attribute.Restricted"));
    assert!(list["props"].get("valueType").is_none());
    assert!(list["limits"][0].as_str().unwrap().starts_with("Settings "));

    let ambiguous = detail(&fixture, &format!("{FORM}.Attribute.NoSettings"));
    assert!(ambiguous["props"]["type"].is_null());
    assert!(ambiguous["props"].get("valueType").is_none());
    assert_eq!(
        ambiguous["limits"],
        json!([
            "Type is unreadable because the source contains multiple Type declarations",
            "Type declaration 1 reports ValueList",
            "Type declaration 2 reports decimal"
        ])
    );

    let date = detail(&fixture, &format!("{FORM}.Attribute.EntryDate"));
    assert_eq!(date["props"]["fillCheck"], "ShowError");
    assert!(date.get("branches").is_none());
    assert!(date["limits"][0]
        .as_str()
        .unwrap()
        .starts_with("AdditionalColumns "));

    let at = format!("{FORM}.Attribute.Object.AdditionalColumns");
    let groups = detail(&fixture, &at);
    assert_eq!(groups["total"], 2);
    assert!(groups["limits"][0]
        .as_str()
        .unwrap()
        .starts_with("AdditionalColumns "));
    let columns = detail(&fixture, &format!("{at}.Rows.Column"));
    assert_eq!(columns["total"], 29);
    assert_eq!(columns["items"][0]["title"], "Extra02");
    assert!(columns["limits"][0]
        .as_str()
        .unwrap()
        .starts_with("Column "));
    assert_eq!(
        detail(&fixture, &format!("{at}.Other.Column.Extra01"))["props"]["type"],
        "boolean"
    );
}

#[test]
fn form_data_properties_distinguish_non_nil_columns_from_unreadable_groups() {
    let changed = XML
        .replacen("<Columns>", "<Columns xsi:nil=\"0\">", 1)
        .replace(
            "<AdditionalColumns table=\"Object.Empty\"/>",
            "<AdditionalColumns table=\"Object.Empty\"><Column/></AdditionalColumns>",
        );
    let fixture = fixture(&changed);
    let group = format!("{FORM}.Attribute.Object.AdditionalColumns");
    assert_eq!(
        detail(&fixture, &format!("{group}.Rows.Column"))["total"],
        30
    );
    let malformed = detail(&fixture, &format!("{group}.Empty"));
    assert!(malformed.get("branches").is_none());
    assert!(malformed["limits"][0]
        .as_str()
        .unwrap()
        .starts_with("Column "));
}

#[test]
fn form_data_properties_reject_additional_columns_under_competing_main_attributes() {
    let xml = XML.replace(
        "</Attributes>",
        r#"<Attribute name="Another" id="11">
            <Type><v8:Type>cfg:CatalogObject.Items</v8:Type></Type>
            <MainAttribute>1</MainAttribute>
            <Columns><AdditionalColumns table="Another.Rows"/></Columns>
        </Attribute></Attributes>"#,
    );
    let fixture = fixture(&xml);
    let attributes = detail(&fixture, &format!("{FORM}.Attribute"));
    for name in ["Object", "Another"] {
        let at = format!("{FORM}.Attribute.{name}");
        let row = attributes["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["at"] == at)
            .unwrap();
        let node = detail(&fixture, &at);
        for observation in [row, &node] {
            assert_eq!(observation["props"]["isMain"], true);
            assert!(observation.get("branches").is_none());
            assert!(observation["limits"][0]
                .as_str()
                .unwrap()
                .starts_with("AdditionalColumns "));
        }
        let unavailable = fixture
            .view_service()
            .view(ViewRequest::new(&format!("{at}.AdditionalColumns.Rows.Column")).unwrap());
        assert!(!unavailable.ok, "{unavailable:?}");
    }
    assert_eq!(
        detail(&fixture, &format!("{FORM}.Attribute.Object"))["props"]["savedData"],
        true
    );
    assert_eq!(
        detail(&fixture, &format!("{FORM}.Attribute.Rows.Column"))["total"],
        7
    );
}

#[test]
fn form_data_properties_keep_oversized_field_lists_readable_by_the_named_property() {
    let fields = (0..160)
        .map(|index| format!("Object.Field{index}"))
        .collect::<Vec<_>>();
    let field_xml = fields
        .iter()
        .map(|field| format!("<Field>{field}</Field>"))
        .collect::<String>();
    let fixture = fixture(&XML.replace(
        "<Field>Object.RegisterRecords</Field><Field>~Object.Extra</Field>",
        &field_xml,
    ));
    let at = format!("{FORM}.Attribute.Object");
    let compact = detail(&fixture, &at);
    assert!(compact["props"].get("useAlways").is_none());
    assert!(compact["limits"]
        .to_string()
        .contains(&format!("{at}.Props.useAlways")));
    let whole = crate::infrastructure::v13_read_projection::with_whole_prop("useAlways", || {
        detail(&fixture, &at)
    });
    assert_eq!(whole["props"]["useAlways"], json!(fields));
    assert_eq!(whole["props"]["savedData"], true);
}
#[test]
fn form_data_properties_require_one_non_nil_attribute_section() {
    for xml in [
        XML.replace("Attributes>", "foreign:Attributes>"),
        XML.replace("</Attributes>", "</Attributes><Attributes/>"),
        XML.replace("</Attributes>", "</Attributes><foreign:Attributes/>"),
        XML.replace("<Form xmlns=", "<Form xsi:nil=\"1\" xmlns="),
        XML.replace("<Attributes>", "<Attributes xsi:nil=\"true\">"),
    ] {
        let fixture = fixture(&xml);
        let root = detail(&fixture, FORM);
        let collection = detail(&fixture, &format!("{FORM}.Attribute"));
        assert_eq!(collection["total"], 0);
        for node in [&root, &collection] {
            assert!(node["limits"]
                .as_array()
                .unwrap()
                .iter()
                .any(|limit| limit.as_str().unwrap().starts_with("Attributes ")));
        }
        let request = ViewRequest::new(&format!("{FORM}.Attribute.Object")).unwrap();
        assert!(!fixture.view_service().view(request).ok);
    }
}

#[test]
fn form_data_properties_require_definite_main_markers_from_every_attribute() {
    for marker in [
        "<MainAttribute>true</MainAttribute><MainAttribute>false</MainAttribute>",
        "<MainAttribute>maybe</MainAttribute>",
        "<foreign:MainAttribute>true</foreign:MainAttribute>",
        "<MainAttribute xsi:nil=\"true\"/>",
    ] {
        let fixture = fixture(&XML.replace(
            "</Attributes>",
            &format!("<Attribute name=\"Other\">{marker}</Attribute></Attributes>"),
        ));
        let other = detail(&fixture, &format!("{FORM}.Attribute.Other"));
        assert!(other["props"].get("isMain").is_none());
        assert!(other["limits"][0]
            .as_str()
            .unwrap()
            .starts_with("MainAttribute "));
        let object = detail(&fixture, &format!("{FORM}.Attribute.Object"));
        assert_eq!(object["props"]["isMain"], true);
        assert_eq!(object["props"]["savedData"], true);
        assert!(object.get("branches").is_none());
        assert!(object["limits"][0]
            .as_str()
            .unwrap()
            .starts_with("AdditionalColumns "));
        let request =
            ViewRequest::new(&format!("{FORM}.Attribute.Object.AdditionalColumns.Rows")).unwrap();
        assert!(!fixture.view_service().view(request).ok);
        assert_eq!(
            detail(&fixture, &format!("{FORM}.Attribute.Rows.Column"))["total"],
            7
        );
    }
}

#[test]
fn form_data_properties_distinguish_xml_whitespace_from_nonbreaking_spaces_in_type_qnames() {
    let at = format!("{FORM}.Attribute.Rows");
    for (token, valid) in [
        ("&#160;v8:ValueTable&#160;", false),
        ("&#160;types:ValueTable&#160;", false),
        ("&#9;types:ValueTable&#10;", true),
    ] {
        let fixture = fixture(&XML.replace(">v8:ValueTable<", &format!(">{token}<")));
        let node = detail(&fixture, &at);
        let column = fixture
            .view_service()
            .view(ViewRequest::new(&format!("{at}.Column.Value01")).unwrap());
        if valid {
            assert_eq!(node["props"]["type"], "ValueTable");
            assert!(node.get("limits").is_none());
            assert!(column.ok);
        } else {
            assert!(node["props"]["type"].is_null());
            assert!(node["limits"][0].as_str().unwrap().starts_with("Type "));
            assert!(!column.ok);
        }
    }
}

#[test]
fn form_data_properties_distinguish_repeated_blocks_from_one_composed_type() {
    let xml = XML
        .replace(
            "<SavedData>0</SavedData>",
            "<Type><v8:Type>xs:string</v8:Type></Type><SavedData>0</SavedData>",
        )
        .replace(
            "<FillCheck>ShowError</FillCheck></Column>",
            "<Type><v8:Type>xs:string</v8:Type></Type><FillCheck>ShowError</FillCheck></Column>",
        )
        .replace(
            r#"<Attribute name="Tree" id="5"><Type><v8:Type>v8:ValueTree</v8:Type></Type>"#,
            r#"<Attribute name="Tree" id="5"><Type><v8:Type>xs:string</v8:Type><v8:Type>xs:boolean</v8:Type></Type>"#,
        );
    let test = fixture(&xml);
    let amount = detail(&test, &format!("{FORM}.Attribute.Amount"));
    assert!(amount["props"]["type"].is_null());
    assert_eq!(
        amount["limits"][0],
        "Type is unreadable because the source contains multiple Type declarations"
    );
    assert_eq!(
        amount["limits"][1],
        "Type declaration 1 reports decimal(13,2,nonneg)"
    );
    assert_eq!(amount["limits"][2], "Type declaration 2 reports string");

    let column = detail(&test, &format!("{FORM}.Attribute.Rows.Column.Value01"));
    assert!(column["props"]["type"].is_null());
    assert_eq!(column["props"]["parentType"], "ValueTable");
    assert_eq!(column["limits"][1], "Type declaration 1 reports boolean");
    assert_eq!(column["limits"][2], "Type declaration 2 reports string");

    let composed = detail(&test, &format!("{FORM}.Attribute.Tree"));
    assert_eq!(composed["props"]["type"], "string | boolean");
    assert!(composed.get("limits").is_none());
}

#[test]
fn form_data_properties_report_unreadable_duplicate_types_without_a_partial_summary() {
    for declaration in [
        "<Type><v8:Type>xs:boolean</v8:Type><v8:Unknown>other</v8:Unknown></Type>",
        r#"<Type xmlns:xs="urn:wrong"><v8:Type>xs:boolean</v8:Type></Type>"#,
        "<Type><v8:Type>&#160;xs:boolean</v8:Type></Type>",
    ] {
        let xml = XML.replace(
            "<SavedData>0</SavedData>",
            &format!("{declaration}<SavedData>0</SavedData>"),
        );
        let test = fixture(&xml);
        let amount = detail(&test, &format!("{FORM}.Attribute.Amount"));
        assert!(amount["props"]["type"].is_null());
        assert_eq!(
            amount["limits"][1],
            "Type declaration 1 reports decimal(13,2,nonneg)"
        );
        assert_eq!(amount["limits"][2], "Type declaration 2 could not be read");
    }
}

#[test]
fn additional_columns_require_one_valid_object_name_segment() {
    let unicode =
        fixture(&XML.replace("cfg:CatalogObject.Items", "cfg:CatalogObject.Objednávka_2"));
    let groups = detail(
        &unicode,
        &format!("{FORM}.Attribute.Object.AdditionalColumns"),
    );
    assert_eq!(groups["total"], 3);
    let rows = detail(
        &unicode,
        &format!("{FORM}.Attribute.Object.AdditionalColumns.Rows.Column"),
    );
    assert_eq!(rows["total"], 30);

    let malformed =
        fixture(&XML.replace("cfg:CatalogObject.Items", "cfg:CatalogObject.Items.Extra"));
    let owner = detail(&malformed, &format!("{FORM}.Attribute.Object"));
    assert!(owner.get("branches").is_none());
    assert!(owner["limits"].as_array().unwrap().iter().any(|limit| {
        limit
            .as_str()
            .is_some_and(|message| message.starts_with("AdditionalColumns "))
    }));
}
