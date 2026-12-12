use super::*;

#[path = "remove_unreferenced.rs"]
mod unreferenced;

const SUBSYSTEM: &str = "Subsystems/СтандартныеПодсистемы.xml";
const OPTION: &str = "FunctionalOptions/ByConstant.xml";
const EXCHANGE: &str = "ExchangePlans/Codes/Ext/Content.xml";
const FORM: &str = "CommonForms/MainA/Ext/Form.xml";

fn all_kinds(version: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let fixture = match version {
        "2.20" => Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/formats/platform_xml/2.20/all_kinds"),
        "2.22" => Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/formats/platform_xml/2.22/all_kinds"),
        _ => panic!("unexpected removal fixture version {version}"),
    };
    copy_tree(&fixture, root.path());
    root
}

fn replace_one(source: &Path, file: &str, old: &str, new: &str) {
    let path = source.join(file);
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.matches(old).count(), 1, "{file}: {old}");
    std::fs::write(path, text.replacen(old, new, 1)).unwrap();
}

fn request(at: &str) -> Value {
    json!({"at":at,"ops":[{"op":"object.remove","args":{}}]})
}

fn assert_refused(plan: &Value, code: &str, reference: &str) {
    assert_eq!(plan["diagnostics"][0]["code"], code, "{plan:#}");
    assert!(
        plan["diagnostics"][0]["message"]
            .as_str()
            .unwrap()
            .contains(reference),
        "{plan:#}"
    );
    assert!(plan["data"].get("executionToken").is_none(), "{plan:#}");
}

/// rule: INV.WIRE.V13-CAN-DICTIONARY
/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
#[test]
fn public_remove_checks_typed_uuid_references_and_preserves_every_neighbor() {
    for (kind, name, folder, russian) in [
        ("Bot", "AllKindsBot", "Bots", "Боты"),
        (
            "WebSocketClient",
            "AllKindsWebSocketClient",
            "WebSocketClients",
            "WebSocketКлиенты",
        ),
        (
            "FilterCriterion",
            "Probe",
            "FilterCriteria",
            "КритерииОтбора",
        ),
        ("Sequence", "Probe", "Sequences", "Последовательности"),
        (
            "IntegrationService",
            "Probe",
            "IntegrationServices",
            "СервисыИнтеграции",
        ),
        ("Queue", "Probe", "Queues", "Очереди"),
    ] {
        let root = all_kinds("2.22");
        let source = root.path().join("src");
        let qualified = format!("{kind}.{name}");
        let at = format!("main:{qualified}");
        let descriptor = PathBuf::from(folder).join(format!("{name}.xml"));
        let text = std::fs::read_to_string(source.join(&descriptor)).unwrap();
        let document = roxmltree::Document::parse(text.trim_start_matches('\u{feff}')).unwrap();
        let id = document
            .root_element()
            .first_element_child()
            .unwrap()
            .attribute("uuid")
            .unwrap();
        std::fs::create_dir(source.join(folder).join("KeepEmpty")).unwrap();
        std::fs::create_dir_all(source.join("Ext")).unwrap();
        std::fs::write(source.join("Ext/SessionModule.bsl"),format!("Процедура Проверить()\n А = Метаданные.{russian}.{name};\n B = Metadata.{folder}.{name};\n C = Metadata.{folder}.{name}Archive;\nКонецПроцедуры\n")).unwrap();
        // A UUID in a string is ordinary data even in the same external form.
        let control=format!("<ChildItems><Button name=\"Control\" id=\"18\"><CommandName>CommonCommand.Probe</CommandName><Parameter xsi:type=\"xs:string\">{id}</Parameter></Button></ChildItems><Attributes>");
        replace_one(&source, FORM, "<Attributes>", &control);
        let mut expected = snapshot(&source);
        // The native dump stores the object by name or UUID in each composition.
        let sub_entry = format!("<xr:Item xsi:type=\"xr:MDObjectRef\">{id}</xr:Item>");
        let option_entry = format!("<xr:Object>{qualified}</xr:Object>");
        replace_one(
            &source,
            SUBSYSTEM,
            "</Content>",
            &format!("{sub_entry}</Content>"),
        );
        replace_one(
            &source,
            OPTION,
            "</Content>",
            &format!("{option_entry}</Content>"),
        );
        let exchange = std::fs::read_to_string(source.join(EXCHANGE)).unwrap();
        let site = "version=\"2.22\"/>";
        let end = "version=\"2.22\"></ExchangePlanContent>";
        expected.insert(
            PathBuf::from(EXCHANGE),
            Some(exchange.replace(site, end).into_bytes()),
        );
        replace_one(&source,EXCHANGE,site,&format!("version=\"2.22\"><Item><Metadata>{id}</Metadata><AutoRecord>Allow</AutoRecord></Item></ExchangePlanContent>"));
        let mut mcp = McpProcess::start(root.path());
        initialize_body_mcp(&mut mcp);
        let can = mcp.completed_tool_call(call_tool(
            2,
            "unica.view",
            json!({"at":format!("{at}.Can.object.remove")}),
        ));
        assert_eq!(can["data"]["props"]["op"], "object.remove", "{at}: {can:#}");
        let blocked = control.replace(
            "xsi:type=\"xs:string\"",
            "xmlns:ref=\"http://v8.1c.ru/8.3/xcf/readable\" xsi:type=\"ref:MDObjectRef\"",
        );
        replace_one(&source, FORM, &control, &blocked);
        let preimage = snapshot(&source);
        // Repeat the same call after the source has been observed once.
        for call_id in [3, 4] {
            let refused = mcp.completed_tool_call(call_tool(call_id, "unica.apply", request(&at)));
            assert_refused(&refused, "invalid_state", "main:CommonForm.MainA");
        }
        assert_eq!(snapshot(&source), preimage);
        replace_one(&source, FORM, &blocked, &control);
        let preimage = snapshot(&source);
        let plan = mcp.completed_tool_call(call_tool(5, "unica.apply", request(&at)));
        assert_eq!(plan["data"]["mode"], "preview", "{at}: {plan:#}");
        assert_eq!(
            plan["warnings"][0]["code"], "code_references",
            "{at}: {plan:#}"
        );
        assert_eq!(plan["warnings"][0]["count"], 2, "{at}: {plan:#}");
        assert_eq!(snapshot(&source), preimage);
        let published = execute(&mut mcp, 6, &plan);
        assert_eq!(published["data"]["mode"], "published", "{published:#}");
        assert_eq!(published["changed"][0]["at"], at, "{published:#}");
        expected.remove(&descriptor).unwrap();
        let owned = PathBuf::from(folder).join(name);
        expected.retain(|path, _| !path.starts_with(&owned));
        let config = expected
            .get_mut(Path::new("Configuration.xml"))
            .unwrap()
            .as_mut()
            .unwrap();
        let text = std::str::from_utf8(config).unwrap();
        let entry = format!("<{kind}>{name}</{kind}>");
        let row = text
            .split_inclusive('\n')
            .find(|row| row.trim() == entry)
            .unwrap();
        *config = text.replacen(row, "", 1).into_bytes();
        assert_eq!(snapshot(&source), expected, "{at}");
        mcp.finish();
    }
}

/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
#[test]
fn public_filter_remove_tracks_form_uuid_changes_with_the_same_parent_descriptor() {
    let root = all_kinds("2.22");
    let source = root.path().join("src");
    let at = "main:FilterCriterion.Probe";
    let forms = source.join("FilterCriteria/Probe/Forms");
    std::fs::create_dir_all(&forms).unwrap();
    let original = "7c1f5c1e-9d2a-4b3e-8f61-2a7e6b4d9c01";
    let changed = "f9e696cf-e1a7-4080-8503-999b59e2e23b";
    let descriptor = std::fs::read_to_string(source.join("Catalogs/Валюты/Forms/ФормаСписка.xml"))
        .unwrap()
        .replace("ФормаСписка", "Selector");
    assert!(descriptor.contains(original));
    let first = "2b76fa8b-a9da-40aa-9a6f-250b29500c29";
    std::fs::write(
        forms.join("Selector.xml"),
        descriptor.replace(original, first),
    )
    .unwrap();
    replace_one(
        &source,
        "FilterCriteria/Probe.xml",
        "<ChildObjects/>",
        "<ChildObjects><Form>Selector</Form></ChildObjects>",
    );
    let catalog = "Catalogs/Валюты.xml";
    replace_one(
        &source,
        catalog,
        "<DefaultObjectForm>Catalog.Валюты.Form.ФормаЭлемента</DefaultObjectForm>",
        &format!("<DefaultObjectForm>{changed}</DefaultObjectForm>"),
    );
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    let plan = mcp.completed_tool_call(call_tool(2, "unica.apply", request(at)));
    assert_eq!(plan["data"]["mode"], "preview", "{plan:#}");
    replace_one(
        &source,
        "FilterCriteria/Probe/Forms/Selector.xml",
        first,
        changed,
    );
    let before = snapshot(&source);
    let stale = execute(&mut mcp, 3, &plan);
    assert_eq!(
        stale["diagnostics"][0]["code"], "stale_revision",
        "{stale:#}"
    );
    for call_id in [4, 5] {
        let blocked = mcp.completed_tool_call(call_tool(call_id, "unica.apply", request(at)));
        assert_refused(&blocked, "invalid_state", "main:Catalog.Валюты");
    }
    assert_eq!(snapshot(&source), before);
    replace_one(
        &source,
        catalog,
        &format!("<DefaultObjectForm>{changed}</DefaultObjectForm>"),
        "<DefaultObjectForm/>",
    );
    replace_one(
        &source,
        "Configuration.xml",
        "<DefaultSearchForm/>",
        &format!("<DefaultSearchForm>{changed}</DefaultSearchForm>"),
    );
    let blocked = mcp.completed_tool_call(call_tool(6, "unica.apply", request(at)));
    assert_refused(&blocked, "invalid_state", "DefaultSearchForm");
    replace_one(
        &source,
        "Configuration.xml",
        &format!("<DefaultSearchForm>{changed}</DefaultSearchForm>"),
        "<DefaultSearchForm/>",
    );
    replace_one(
        &source,
        "FilterCriteria/Probe/Forms/Selector.xml",
        "<Name>Selector</Name>",
        "<Name>Different</Name>",
    );
    let before = snapshot(&source);
    let refused = mcp.completed_tool_call(call_tool(7, "unica.apply", request(at)));
    assert_refused(
        &refused,
        "invalid_source",
        "FilterCriterion.Probe.Form.Selector",
    );
    assert_eq!(snapshot(&source), before);
    mcp.finish();
}

/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
#[test]
fn public_remove_refuses_a_uuid_declared_by_another_object_or_its_child() {
    let root = all_kinds("2.22");
    let source = root.path().join("src");
    let at = "main:Queue.Probe";
    let queue = std::fs::read_to_string(source.join("Queues/Probe.xml")).unwrap();
    let doc = roxmltree::Document::parse(queue.trim_start_matches('\u{feff}')).unwrap();
    let target_id = doc
        .root_element()
        .first_element_child()
        .unwrap()
        .attribute("uuid")
        .unwrap();
    let entry = format!("<xr:Item xsi:type=\"xr:MDObjectRef\">{target_id}</xr:Item>");
    replace_one(
        &source,
        SUBSYSTEM,
        "</Content>",
        &format!("{entry}</Content>"),
    );
    let neighbor = "Catalogs/Валюты.xml";
    let original = std::fs::read_to_string(source.join(neighbor)).unwrap();
    let doc = roxmltree::Document::parse(original.trim_start_matches('\u{feff}')).unwrap();
    let catalog = doc.root_element().first_element_child().unwrap();
    let attribute = catalog
        .descendants()
        .find(|n| n.has_tag_name("Attribute") && n.has_attribute("uuid"))
        .unwrap();
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    for (i, node) in [catalog, attribute].into_iter().enumerate() {
        let original_id = node.attribute("uuid").unwrap();
        let other = original.replacen(
            &format!("uuid=\"{original_id}\""),
            &format!("uuid=\"{target_id}\""),
            1,
        );
        std::fs::write(source.join(neighbor), other).unwrap();
        let before = snapshot(&source);
        let refused = mcp.completed_tool_call(call_tool(2 + i as u64, "unica.apply", request(at)));
        assert_refused(&refused, "invalid_state", "metadata UUID");
        assert_eq!(snapshot(&source), before);
    }
    let comment = format!("<!-- metadata UUID: {target_id} --><Properties>");
    std::fs::write(
        source.join(neighbor),
        original.replacen("<Properties>", &comment, 1),
    )
    .unwrap();
    let before = snapshot(&source);
    let plan = mcp.completed_tool_call(call_tool(4, "unica.apply", request(at)));
    assert_eq!(plan["data"]["mode"], "preview", "{plan:#}");
    assert_eq!(snapshot(&source), before);
    mcp.finish();
}

/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
#[test]
fn public_queue_remove_follows_uuid_text_split_by_markup() {
    let root = all_kinds("2.22");
    let source = root.path().join("src");
    let at = "main:Queue.Probe";
    let descriptor = std::fs::read_to_string(source.join("Queues/Probe.xml")).unwrap();
    let doc = roxmltree::Document::parse(descriptor.trim_start_matches('\u{feff}')).unwrap();
    let id = doc
        .root_element()
        .first_element_child()
        .unwrap()
        .attribute("uuid")
        .unwrap();
    let form = format!(
        r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform" xmlns:xr="http://v8.1c.ru/8.3/xcf/readable" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><ChildItems><Button name="Select" id="1"><Parameter xsi:type="xr:MDObjectRef">{id}</Parameter></Button></ChildItems></Form>"#
    );
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    for (i, separator) in ["", "<!--note-->", "<?note held?>", "<![CDATA[]]>"]
        .iter()
        .enumerate()
    {
        let split = format!("{}{separator}{}", &id[..13], &id[13..]);
        std::fs::write(source.join(FORM), form.replace(id, &split)).unwrap();
        let before = snapshot(&source);
        let refused = mcp.completed_tool_call(call_tool(2 + i as u64, "unica.apply", request(at)));
        assert_refused(&refused, "invalid_state", "main:CommonForm.MainA");
        assert_eq!(snapshot(&source), before);
    }
    mcp.finish();
}

/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
#[test]
fn public_queue_remove_cleans_member_ids_and_preserves_strings_and_unrelated_entries() {
    let root = all_kinds("2.22");
    let source = root.path().join("src");
    let at = "main:Queue.Probe";
    let descriptor = std::fs::read_to_string(source.join("Queues/Probe.xml")).unwrap();
    let doc = roxmltree::Document::parse(descriptor.trim_start_matches('\u{feff}')).unwrap();
    let ids: Vec<_> = doc
        .descendants()
        .filter(|n| n.is_element() && matches!(n.tag_name().name(), "Dimension" | "Attribute"))
        .map(|n| n.attribute("uuid").unwrap())
        .collect();
    assert_eq!(ids.len(), 2);
    let old_sub = std::fs::read(source.join(SUBSYSTEM)).unwrap();
    let old_option = std::fs::read(source.join(OPTION)).unwrap();
    let sub = ids
        .iter()
        .map(|id| {
            format!(
                "<xr:Item xsi:type=\"xr:MDObjectRef\">{}<!--note-->{}</xr:Item>",
                &id[..8],
                &id[8..]
            )
        })
        .collect::<String>();
    let member_options = ids
        .iter()
        .map(|id| {
            format!(
                "<xr:Object>{}<?note held?>{}</xr:Object>",
                &id[..16],
                &id[16..]
            )
        })
        .collect::<String>();
    replace_one(
        &source,
        SUBSYSTEM,
        "</Content>",
        &format!("{sub}</Content>"),
    );
    replace_one(
        &source,
        OPTION,
        "</Content>",
        &format!("{member_options}</Content>"),
    );
    let note = format!(" {}</Comment>", ids[0]);
    replace_one(&source, OPTION, "</Comment>", &note);
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    let ambiguous = "<Name>Probe</Name><Name>Other</Name>";
    replace_one(&source, "Queues/Probe.xml", "<Name>Probe</Name>", ambiguous);
    let before = snapshot(&source);
    let refused = mcp.completed_tool_call(call_tool(2, "unica.apply", request(at)));
    assert_refused(&refused, "invalid_source", "Queue.Probe");
    assert_eq!(snapshot(&source), before);
    replace_one(&source, "Queues/Probe.xml", ambiguous, "<Name>Probe</Name>");
    let plan = mcp.completed_tool_call(call_tool(3, "unica.apply", request(at)));
    assert_eq!(execute(&mut mcp, 4, &plan)["data"]["mode"], "published");
    assert_eq!(std::fs::read(source.join(SUBSYSTEM)).unwrap(), old_sub);
    assert_eq!(
        std::fs::read(source.join(OPTION)).unwrap(),
        std::str::from_utf8(&old_option)
            .unwrap()
            .replace("</Comment>", &note)
            .as_bytes()
    );
    mcp.finish();
}

/// rule: INV.SOURCE.PROFILE-CAPABILITIES
#[test]
fn public_queue_remove_refuses_an_older_configuration_line_without_writes() {
    let root = all_kinds("2.20");
    let source = root.path().join("src");
    let at = "main:Queue.Probe";
    let current = all_kinds("2.22");
    std::fs::create_dir(source.join("Queues")).unwrap();
    let descriptor = std::fs::read_to_string(current.path().join("src/Queues/Probe.xml")).unwrap();
    std::fs::write(
        source.join("Queues/Probe.xml"),
        descriptor.replace("version=\"2.22\"", "version=\"2.20\""),
    )
    .unwrap();
    replace_one(
        &source,
        "Configuration.xml",
        "</ChildObjects>",
        "<Queue>Probe</Queue></ChildObjects>",
    );
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    let before = snapshot(&source);
    let can = mcp.completed_tool_call(call_tool(
        2,
        "unica.view",
        json!({"at":format!("{at}.Can.object.remove")}),
    ));
    assert_ne!(can["data"]["props"]["op"], "object.remove", "{can:#}");
    let refused = mcp.completed_tool_call(call_tool(3, "unica.apply", request(at)));
    assert_refused(&refused, "bad_value", "Queue");
    assert_eq!(snapshot(&source), before);
    mcp.finish();
}
