use super::*;

fn create_and_fill() -> Value {
    json!({"at":"main:Configuration","ops":[
        {"op":"object.create","args":{"values":{"kind":"Document","name":"Receipt"}}},
        {"op":"object.create","args":{"values":{"kind":"Catalog","name":"Goods"}}},
        {"op":"object.create","args":{"values":{"kind":"Sequence","name":"Posting"}}},
        {"op":"props.set","args":{"at":"main:Sequence.Posting","values":{"Documents":["main:Document.Receipt"],"Comment":"posted"}}},
        {"op":"object.create","args":{"values":{"kind":"FunctionalOptionsParameter","name":"Product"}}},
        {"op":"props.set","args":{"at":"main:FunctionalOptionsParameter.Product","values":{"Use":["Catalog.Goods"]}}}
    ]})
}

/// rule: INV.SOURCE.METADATA-MUTATION-VALIDITY
#[test]
fn required_reference_lists_complete_the_four_properties_checked_before_import() {
    use unica_metadata_designer::configuration::{validate_cf_source, CfValidationScope};
    let fixture = Fixture::blank();
    copy_image(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/formats/platform_xml/2.20/all_kinds/src"),
        &fixture.source,
    );
    let validate = || {
        validate_cf_source(
            &unica_workspace::discovery::ProjectDiscoveryReader::new(&fixture.workspace),
            &serde_json::Map::from_iter([("Detailed".to_string(), json!(true))]),
            fixture.source.join("Configuration.xml"),
            &fixture.workspace,
            CfValidationScope::Full,
        )
        .unwrap()
    };
    for (relative, field) in [
        ("Sequences/Probe.xml", "Documents"),
        ("FunctionalOptionsParameters/Probe.xml", "Use"),
        ("FunctionalOptions/ByConstant.xml", "Location"),
        ("CommonCommands/Probe.xml", "Group"),
    ] {
        let path = fixture.source.join(relative);
        let mut text = std::fs::read_to_string(&path).unwrap();
        let start = text.find(&format!("<{field}>")).unwrap();
        let end = text.find(&format!("</{field}>")).unwrap() + field.len() + 3;
        text.replace_range(start..end, &format!("<{field}/>"));
        std::fs::write(path, text).unwrap();
    }
    let errors = validate().errors;
    for field in ["Documents", "Use", "Location", "Group"] {
        assert!(
            errors
                .iter()
                .any(|message| message.contains(&format!("{field} is not set"))),
            "{errors:?}"
        );
    }
    let runtime = runtime();
    let dimension = "InformationRegister.АдминистративнаяИерархия.Dimension.Идентификатор";
    let register = fixture
        .source
        .join("InformationRegisters/АдминистративнаяИерархия.xml");
    let original = std::fs::read_to_string(&register).unwrap();
    for invalid in [
        "<Dimension>Идентификатор</Dimension>",
        "<Dimension>Идентификатор<Properties><Name>Other</Name></Properties></Dimension>",
        "<Dimension><Properties><Name>Идентификатор</Name><Name>Other</Name></Properties></Dimension>",
        "<Dimension><Properties><Name>Идентификатор</Name></Properties></Dimension><Dimension><Properties><Name>идентификатор</Name></Properties></Dimension>",
    ] {
        let mut damaged = original.clone();
        let start = damaged.find("<Dimension ").unwrap();
        let end = damaged.find("</Dimension>").unwrap() + "</Dimension>".len();
        damaged.replace_range(start..end,invalid);
        std::fs::write(&register,damaged).unwrap();
        let before = unica_workspace::test_support::tree_snapshot(&fixture.source);
        let refused = call(
            &runtime,
            &fixture,
            ToolIdentity::Apply,
            json!({
                "at":"main:FunctionalOptionsParameter.Probe",
                "ops":[{"op":"props.set","args":{"values":{"Use":[dimension]}}}]
            }),
        );
        assert!(!refused.ok, "{invalid} {refused:?}");
        assert_eq!(unica_workspace::test_support::tree_snapshot(&fixture.source), before);
    }
    std::fs::write(register, original).unwrap();
    let before = unica_workspace::test_support::tree_snapshot(&fixture.source);
    for target in [
        "InformationRegister.АдминистративнаяИерархия.Dimension.Unknown",
        "InformationRegister.АдминистративнаяИерархия.Resource.Наименование",
    ] {
        let refused = call(
            &runtime,
            &fixture,
            ToolIdentity::Apply,
            json!({
                "at":"main:FunctionalOptionsParameter.Probe",
                "ops":[{"op":"props.set","args":{"values":{"Use":[target]}}}]
            }),
        );
        assert!(!refused.ok, "{refused:?}");
        assert_eq!(
            unica_workspace::test_support::tree_snapshot(&fixture.source),
            before
        );
    }
    for (at, values) in [
        (
            "main:Sequence.Probe",
            json!({"Documents":["Document.Orders"]}),
        ),
        (
            "main:FunctionalOptionsParameter.Probe",
            json!({"Use":["Catalog.Валюты",dimension]}),
        ),
        (
            "main:FunctionalOption.ByConstant",
            json!({"Location":"Constant.Enabled"}),
        ),
        (
            "main:CommonCommand.Probe",
            json!({"Group":"NavigationPanelOrdinary"}),
        ),
    ] {
        publish(
            &runtime,
            &fixture,
            json!({"at":at,"ops":[{"op":"props.set","args":{"values":values}}]}),
        );
    }
    let result = validate();
    assert!(
        result
            .stdout
            .contains("10. Required properties: 4 objects checked"),
        "{}",
        result.stdout
    );
    let target = fixture.source.join("FunctionalOptionsParameters/Probe.xml");
    let xml = std::fs::read_to_string(target).unwrap();
    assert!(xml.contains(dimension));
    assert!(result.ok, "{:?}", result.errors);
}

/// rule: INV.SOURCE.MUTATION-PREVIEW-VALIDATION
#[test]
fn required_reference_lists_prevent_removing_a_new_target_later_in_the_batch() {
    let fixture = Fixture::blank();
    let runtime = runtime();
    let before = unica_workspace::test_support::tree_snapshot(&fixture.source);
    for target in ["main:Document.Receipt", "main:Catalog.Goods"] {
        let mut batch = create_and_fill();
        let ops = batch["ops"].as_array_mut().unwrap();
        ops.push(json!({"op":"object.remove","args":{"at":target}}));
        let refused = call(&runtime, &fixture, ToolIdentity::Apply, batch);
        assert!(
            !refused.ok && refused.summary.contains("must run in its own apply call"),
            "{refused:?}"
        );
        assert_eq!(
            unica_workspace::test_support::tree_snapshot(&fixture.source),
            before
        );
    }
    publish(&runtime, &fixture, create_and_fill());
    let before = unica_workspace::test_support::tree_snapshot(&fixture.source);
    for (target, owner) in [
        ("main:Document.Receipt", "Sequence.Posting"),
        ("main:Catalog.Goods", "FunctionalOptionsParameter.Product"),
    ] {
        let refused = call(
            &runtime,
            &fixture,
            ToolIdentity::Apply,
            json!({"at":target,"ops":[{"op":"object.remove"}]}),
        );
        assert!(
            !refused.ok && refused.summary.contains(owner),
            "{refused:?}"
        );
        assert_eq!(
            unica_workspace::test_support::tree_snapshot(&fixture.source),
            before
        );
    }
}

#[test]
fn required_reference_lists_bind_target_descriptors_to_the_preview() {
    let fixture = Fixture::blank();
    let runtime = runtime();
    publish(&runtime, &fixture, create_and_fill());
    let request = json!({"at":"main:Sequence.Posting","ops":[{"op":"props.set","args":{"values":{"Documents":["Document.Receipt"],"Comment":"change"}}}]});
    let planned = call(&runtime, &fixture, ToolIdentity::Apply, request.clone());
    assert!(planned.ok, "{planned:?}");
    let target = fixture.source.join("Documents/Receipt.xml");
    for (path, from, to) in [
        (
            target.clone(),
            "<Name>Receipt</Name>",
            "<Name>Receipt<!--x-->2</Name>",
        ),
        (
            fixture.source.join("Configuration.xml"),
            "<Document>Receipt</Document>",
            "<Document>Receipt</Document><Document>receipt</Document>",
        ),
        (
            fixture.source.join("Configuration.xml"),
            "<Document>Receipt</Document>",
            "<Document>Receipt<!--x-->2</Document>",
        ),
    ] {
        rewrite(&path, from, to);
        let before = unica_workspace::test_support::tree_snapshot(&fixture.source);
        let result = call(&runtime, &fixture, ToolIdentity::Apply, request.clone());
        assert!(!result.ok, "{to} {result:?}");
        assert_eq!(
            unica_workspace::test_support::tree_snapshot(&fixture.source),
            before
        );
        rewrite(&path, to, from);
    }
    rewrite(&target, "<Name>Receipt</Name>", "<Name>Another</Name>");
    let before = unica_workspace::test_support::tree_snapshot(&fixture.workspace);
    let token = planned.data.unwrap()["executionToken"].clone();
    for args in [json!({"executionToken":token}), request] {
        let result = call(&runtime, &fixture, ToolIdentity::Apply, args);
        assert!(!result.ok, "{result:?}");
        assert_eq!(
            unica_workspace::test_support::tree_snapshot(&fixture.workspace),
            before
        );
    }
}

/// rule: INV.SOURCE.MUTATION-PREVIEW-VALIDATION
#[test]
fn required_reference_lists_accept_registered_targets_from_the_same_batch() {
    let fixture = Fixture::blank();
    let runtime = runtime();
    publish(&runtime, &fixture, create_and_fill());
    for (owner, directory, field, target) in [
        (
            "Sequence.Posting",
            "Sequences",
            "Documents",
            "Document.Receipt",
        ),
        (
            "FunctionalOptionsParameter.Product",
            "FunctionalOptionsParameters",
            "Use",
            "Catalog.Goods",
        ),
    ] {
        let at = format!("main:{owner}");
        let profile = contract(&runtime, &fixture, &at, "props.set");
        let schema = &profile["argsSchema"]["properties"]["values"]["properties"][field];
        assert_eq!(schema["minItems"], 1, "{profile}");
        let name = owner.split_once('.').unwrap().1;
        let path = fixture.source.join(directory).join(format!("{name}.xml"));
        let xml = std::fs::read_to_string(&path).unwrap();
        let expected = format!(r#"<xr:Item xsi:type="xr:MDObjectRef">{target}</xr:Item>"#);
        let body = xml.split_once(&format!("<{field}>")).unwrap().1;
        assert_eq!(
            body.split_once(&format!("</{field}>")).unwrap().0.trim(),
            expected
        );
        if field == "Documents" {
            assert!(xml.contains("<Comment>posted</Comment>"));
        }
        publish(
            &runtime,
            &fixture,
            json!({"at":at,"ops":[{"op":"props.set","args":{"values":{field.to_lowercase():[target]}}}]}),
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), xml);
    }
}

/// rule: INV.SOURCE.METADATA-MUTATION-VALIDITY
#[test]
fn required_reference_lists_reject_empty_duplicate_unresolved_and_wrong_targets() {
    let fixture = Fixture::blank();
    let runtime = runtime();
    publish(&runtime, &fixture, create_and_fill());
    let before = unica_workspace::test_support::tree_snapshot(&fixture.workspace);
    for (at, values) in [
        ("main:Sequence.Posting", json!({"Documents":[]})),
        (
            "main:Sequence.Posting",
            json!({"Documents":["Document.Receipt","main:Document.Receipt"]}),
        ),
        (
            "main:Sequence.Posting",
            json!({"Documents":["Document.Receipt","Document.receipt"]}),
        ),
        (
            "main:Sequence.Posting",
            json!({"Documents":["Catalog.Goods"]}),
        ),
        (
            "main:Sequence.Posting",
            json!({"Documents":["Document.Missing"],"Comment":"lost"}),
        ),
        (
            "main:FunctionalOptionsParameter.Product",
            json!({"Use":["other:Catalog.Goods"]}),
        ),
        (
            "main:FunctionalOptionsParameter.Product",
            json!({"Use":["Document.Receipt"]}),
        ),
        (
            "main:FunctionalOptionsParameter.Product",
            json!({"Use":["Catalog.Goods"],"use":["Catalog.Goods"]}),
        ),
        (
            "main:FunctionalOptionsParameter.Product",
            json!({"Use":["InformationRegister.Settings"]}),
        ),
    ] {
        let result = call(
            &runtime,
            &fixture,
            ToolIdentity::Apply,
            json!({"at":at,"ops":[{"op":"props.set","args":{"values":values}}]}),
        );
        assert!(!result.ok, "{values} {result:?}");
        assert_eq!(
            unica_workspace::test_support::tree_snapshot(&fixture.workspace),
            before
        );
    }
}
