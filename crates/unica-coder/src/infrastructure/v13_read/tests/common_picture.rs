use super::*;

/// rule: INV.SOURCE.INCOMPLETE-METADATA-READ
#[test]
fn common_picture_reads_the_current_companion_with_the_same_owner() {
    let fixture = RealReaderFixture::new();
    let configuration = fixture.source.join("Configuration.xml");
    let contents = fs::read_to_string(&configuration).unwrap().replacen(
        "</ChildObjects>",
        "<CommonPicture>AppStore</CommonPicture></ChildObjects>",
        1,
    );
    fs::write(configuration, contents).unwrap();
    let from = "acceptance/workspace-common-picture-descriptor/src/CommonPictures";
    write(
        &fixture.source.join("CommonPictures/AppStore.xml"),
        &fixture_text(&format!("{from}/AppStore.xml")),
    );
    let relative = "AppStore/Ext/Picture.xml";
    let companion = fixture.source.join("CommonPictures").join(relative);
    let original = fixture_text(&format!("{from}/{relative}"));
    write(&companion, &original);

    let service = fixture.view_service();
    let view = || {
        let result = service.view(ViewRequest::new("main:CommonPicture.AppStore").unwrap());
        assert!(result.ok, "{:?}", refusal_codes(&result));
        result.data.unwrap()
    };
    assert_eq!(view()["props"]["Picture"]["LoadTransparent"], false);

    fs::write(&companion, original.replace(">false<", ">true<")).unwrap();
    assert_eq!(view()["props"]["Picture"]["LoadTransparent"], true);

    fs::remove_file(&companion).unwrap();
    let missing = view();
    assert!(missing["props"].get("Picture").is_none());
    assert_eq!(missing["props"]["AvailabilityForAppearance"], false);
    assert_eq!(missing["props"]["AvailabilityForChoice"], false);
    assert!(missing["limits"][0].as_str().unwrap().contains("is absent"));
}
