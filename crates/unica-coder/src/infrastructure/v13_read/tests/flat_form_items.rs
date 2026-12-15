use super::{write, RealReaderFixture, ViewRequest};
use serde_json::Value;
use unica_workspace::test_support::tree_snapshot;

const FORM: &str = "main:Report.ParityReport.Form.MainForm";
const FORM_XML: &str = "Reports/ParityReport/Forms/MainForm/Ext/Form.xml";
const FIELD: &str = r#"<InputField name="Price" id="4">
 <DataPath>Record.Price</DataPath>
 <ContextMenu name="PriceMenu" id="6"/>
 <Events><Event name="OnChange">PriceOnChange</Event></Events>
</InputField>"#;

fn form(header: &str, footer: &str) -> String {
    format!(
        r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform">
<AutoCommandBar name="FormBar" id="1"/>
<ChildItems>
 <UsualGroup name="Header" id="2"><ChildItems>{header}</ChildItems></UsualGroup>
 <UsualGroup name="Footer" id="3"><ChildItems>{footer}</ChildItems></UsualGroup>
</ChildItems>
</Form>"#
    )
}

#[test]
fn flat_form_items_keep_the_tree_across_pages_and_the_address_across_moves() {
    let fixture = RealReaderFixture::new();
    let path = fixture.source.join(FORM_XML);
    write(&path, &form(FIELD, ""));
    let before = tree_snapshot(&fixture.source);
    let service = fixture.view_service();
    let collection = format!("{FORM}.Item");
    let request = || {
        ViewRequest::new(&collection)
            .unwrap()
            .with_limit(1)
            .unwrap()
    };
    let mut next = Some(request());
    let mut rows = Vec::new();
    while let Some(page) = next.take() {
        let result = service.view(page);
        assert!(result.ok, "{result:?}");
        rows.extend(
            result.data.unwrap()["items"]
                .as_array()
                .unwrap()
                .iter()
                .cloned(),
        );
        next = result.cursor.map(|cursor| request().with_cursor(cursor));
    }
    let names = ["FormBar", "Header", "Price", "PriceMenu", "Footer"];
    assert_eq!(rows.len(), names.len());
    for (row, name) in rows.iter().zip(names) {
        assert_eq!(row["at"], format!("{FORM}.Item.{name}"));
        let detail = service.view(ViewRequest::new(row["at"].as_str().unwrap()).unwrap());
        assert!(detail.ok, "{detail:?}");
        assert_eq!(detail.data.unwrap()["props"], row["props"]);
    }
    assert_eq!(rows[0]["props"]["tag"], "[AutoCommandBar]");
    assert_eq!(rows[0]["props"]["parentAt"], FORM);
    assert_eq!(rows[1]["props"]["order"], 1);
    assert_eq!(rows[2]["props"]["parentAt"], format!("{FORM}.Item.Header"));
    assert_eq!(rows[2]["props"]["order"], 0);
    assert_eq!(rows[2]["props"]["DataPath"], "Record.Price");
    assert_eq!(rows[3]["props"]["tag"], "[ContextMenu]");
    assert_eq!(rows[3]["props"]["parentAt"], format!("{FORM}.Item.Price"));
    let price = format!("{FORM}.Item.Price");
    let alias = service.view(ViewRequest::new(&format!("{FORM}.Item.price")).unwrap());
    assert!(alias.ok, "{alias:?}");
    assert_eq!(alias.data.unwrap()["at"], price);
    let event = format!("{price}.Event.OnChange");
    let event_result = service.view(ViewRequest::new(&event).unwrap());
    assert!(event_result.ok, "{event_result:?}");
    assert_eq!(event_result.data.unwrap()["at"], event);
    let old = service.view(ViewRequest::new(&format!("{FORM}.Item.Header.Item.Price")).unwrap());
    assert!(!old.ok, "{old:?}");
    assert_eq!(tree_snapshot(&fixture.source), before);

    write(&path, &form("", FIELD));
    let moved = fixture
        .view_service()
        .view(ViewRequest::new(&price).unwrap());
    assert!(moved.ok, "{moved:?}");
    let moved: Value = moved.data.unwrap();
    assert_eq!(moved["at"], price);
    assert_eq!(moved["props"]["parentAt"], format!("{FORM}.Item.Footer"));
}

#[test]
fn flat_form_items_refuse_names_that_collide_across_groups() {
    let fixture = RealReaderFixture::new();
    write(
        &fixture.source.join(FORM_XML),
        &form(
            FIELD,
            &FIELD.replace(r#"name="Price" id="4""#, r#"name="price" id="5""#),
        ),
    );
    let service = fixture.view_service();
    for suffix in ["Item.Price", "Item"] {
        let result = service.view(ViewRequest::new(&format!("{FORM}.{suffix}")).unwrap());
        assert!(!result.ok, "{result:?}");
        assert!(format!("{result:?}").contains("ambiguous"), "{result:?}");
    }
}
