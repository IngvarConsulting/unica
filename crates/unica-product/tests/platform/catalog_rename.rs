use super::*;

const OLD: &str = "Items";
const NEW: &str = "НовыйСклад";
const DESCRIPTOR: &str = "Catalogs/Items.xml";
const DOCUMENT: &str = "Documents/Orders.xml";
const REGISTER: &str = "InformationRegisters/Facts.xml";
const MODULE: &str = "Catalogs/Items/Ext/ObjectModule.bsl";

fn fixture() -> tempfile::TempDir {
    let seed = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/acceptance/workspace-nested-member-properties");
    let root = tempfile::tempdir().unwrap();
    copy_tree(&seed, root.path());
    let source = root.path().join("src");
    std::fs::remove_file(source.join("ConfigDumpInfo.xml")).unwrap();
    let catalog = source.join(DESCRIPTOR);
    let xml = std::fs::read_to_string(&catalog).unwrap();
    std::fs::write(
        &catalog,
        xml.replace(
            ">Catalog.Items.StandardAttribute.Code<",
            "> Catalog.Items.StandardAttribute.Code <",
        ),
    )
    .unwrap();
    let register = source.join(REGISTER);
    let xml = std::fs::read_to_string(&register).unwrap();
    std::fs::write(&register, xml.replace("cfg:CatalogRef.Items", "xs:string")).unwrap();
    let document = source.join(DOCUMENT);
    let xml = std::fs::read_to_string(&document).unwrap().replacen(
        "<v8:Type>xs:string</v8:Type>",
        "<v8:Type>local:CatalogRef.Items</v8:Type>\n\t\t\t\t\t\t<v8:Type>local:CatalogRef.ItemsExtended</v8:Type>",
        1,
    );
    std::fs::write(&document, xml.replace("xmlns:cfg=", "xmlns:local=")).unwrap();
    let module = source.join(MODULE);
    std::fs::create_dir_all(module.parent().unwrap()).unwrap();
    std::fs::write(module, "// Пример в комментарии: Catalogs . Items\r\n").unwrap();
    root
}

fn rename(mcp: &mut McpProcess, id: u64, new_name: &str) -> Value {
    mcp.completed_tool_call(call_tool(
        id,
        "unica.apply",
        json!({
            "at": format!("main:Catalog.{OLD}"),
            "ops": [{"op":"object.rename", "args":{"values":{"newName":new_name}}}]
        }),
    ))
}

/// rule: INV.WIRE.OPERATION-TARGET-ADDRESS
#[test]
fn public_catalog_rename_preserves_identity_and_updates_the_exact_reference() {
    let root = fixture();
    let source = root.path().join("src");
    let before = snapshot(&source);
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    let can = mcp.completed_tool_call(call_tool(
        2,
        "unica.view",
        json!({
            "at": "main:Catalog.Items.Can.object.rename"
        }),
    ));
    assert_eq!(can["ok"], true, "{can:#}");
    assert!(can["data"]["props"]["contract"]["exampleArgs"]["values"]["newName"].is_string());
    let preview = rename(&mut mcp, 3, NEW);
    assert_eq!(preview["ok"], true, "{preview:#}");
    assert_eq!(before, snapshot(&source));
    let applied = execute(&mut mcp, 4, &preview);
    assert_metadata_event(&applied);
    assert_eq!(applied["changed"][0]["at"], format!("main:Catalog.{NEW}"));
    assert!(!source.join(DESCRIPTOR).exists());
    assert!(!source.join("Catalogs/Items").exists());
    assert!(!source.join("ConfigDumpInfo.xml").exists());
    assert_eq!(
        std::fs::read(source.join(format!("Catalogs/{NEW}/Ext/ObjectModule.bsl"))).unwrap(),
        *before[Path::new(MODULE)].as_ref().unwrap()
    );
    let old_descriptor =
        std::str::from_utf8(before[Path::new(DESCRIPTOR)].as_ref().unwrap()).unwrap();
    let expected_descriptor = old_descriptor
        .replace("<Name>Items</Name>", &format!("<Name>{NEW}</Name>"))
        .replace(
            "Catalog.Items.StandardAttribute.",
            &format!("Catalog.{NEW}.StandardAttribute."),
        );
    let expected_descriptor = ["Object", "Ref", "Selection", "List", "Manager"]
        .into_iter()
        .fold(expected_descriptor, |text, kind| {
            text.replace(
                &format!("Catalog{kind}.Items\""),
                &format!("Catalog{kind}.{NEW}\""),
            )
        });
    assert_eq!(
        std::fs::read_to_string(source.join(format!("Catalogs/{NEW}.xml"))).unwrap(),
        expected_descriptor
    );
    let old_document = std::str::from_utf8(before[Path::new(DOCUMENT)].as_ref().unwrap()).unwrap();
    assert_eq!(
        std::fs::read_to_string(source.join(DOCUMENT)).unwrap(),
        old_document.replace(
            "local:CatalogRef.Items<",
            &format!("local:CatalogRef.{NEW}<")
        )
    );
    let old_config =
        std::str::from_utf8(before[Path::new("Configuration.xml")].as_ref().unwrap()).unwrap();
    assert_eq!(
        std::fs::read_to_string(source.join("Configuration.xml")).unwrap(),
        old_config.replace(
            "<Catalog>Items</Catalog>",
            &format!("<Catalog>{NEW}</Catalog>")
        )
    );
    for (id, name, exists) in [(5, OLD, false), (6, NEW, true)] {
        let view = mcp.completed_tool_call(call_tool(
            id,
            "unica.view",
            json!({"at":format!("main:Catalog.{name}")}),
        ));
        assert_eq!(view["ok"], exists, "{view:#}");
    }
    mcp.finish();
}

#[test]
fn public_catalog_rename_refuses_collision_and_unhandled_dependency_and_fences_inputs() {
    let root = fixture();
    let source = root.path().join("src");
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    let alias = source.join(format!("Catalogs/{NEW}.xml"));
    std::fs::write(&alias, b"unregistered occupant").unwrap();
    let before = snapshot(&source);
    let occupied = rename(&mut mcp, 2, NEW);
    assert_eq!(occupied["ok"], false, "{occupied:#}");
    assert_eq!(occupied["diagnostics"][0]["code"], "invalid_state");
    assert_eq!(before, snapshot(&source));
    std::fs::remove_file(alias).unwrap();

    let module = source.join(MODULE);
    let original_module = std::fs::read(&module).unwrap();
    std::fs::write(
        &module,
        "Справочники // строка продолжается\n  . Items.НайтиПоКоду(1);\n",
    )
    .unwrap();
    let before = snapshot(&source);
    let refused = rename(&mut mcp, 3, NEW);
    assert_eq!(refused["ok"], false, "{refused:#}");
    assert!(refused["data"].get("executionToken").is_none());
    assert_eq!(before, snapshot(&source));
    std::fs::write(&module, original_module).unwrap();

    let register = source.join(REGISTER);
    let other_type = std::fs::read_to_string(&register).unwrap();
    std::fs::write(
        &register,
        other_type.replacen("xs:string", "cfg:CatalogRef.Items", 1),
    )
    .unwrap();
    let before = snapshot(&source);
    let refused = rename(&mut mcp, 4, NEW);
    assert_eq!(
        refused["diagnostics"][0]["code"], "invalid_state",
        "{refused:#}"
    );
    assert!(refused["data"].get("executionToken").is_none());
    assert_eq!(before, snapshot(&source));
    std::fs::write(&register, other_type).unwrap();

    let preview = rename(&mut mcp, 5, NEW);
    assert_eq!(preview["ok"], true, "{preview:#}");
    let scan_only = source.join("Ext/ManagedApplicationModule.bsl");
    let original = std::fs::read(&scan_only).unwrap();
    std::fs::write(&scan_only, "Справочники.Items.НайтиПоКоду(2);").unwrap();
    let before = snapshot(&source);
    let stale = execute(&mut mcp, 6, &preview);
    assert_eq!(stale["ok"], false, "{stale:#}");
    assert_eq!(stale["diagnostics"][0]["code"], "stale_revision");
    assert_eq!(before, snapshot(&source));
    std::fs::write(&scan_only, original).unwrap();

    let preview = rename(&mut mcp, 7, NEW);
    assert_eq!(preview["ok"], true, "{preview:#}");
    let new_dependency = source.join("Ext/ConnectionModule.bsl");
    std::fs::write(&new_dependency, "Справочники.Items.НайтиПоКоду(3);").unwrap();
    let before = snapshot(&source);
    let stale = execute(&mut mcp, 8, &preview);
    assert_eq!(stale["ok"], false, "{stale:#}");
    assert_eq!(stale["diagnostics"][0]["code"], "stale_revision");
    assert_eq!(before, snapshot(&source));
    mcp.finish();
}

#[test]
fn public_catalog_rename_refuses_opaque_forms_and_nonliteral_or_split_references() {
    let root = fixture();
    let source = root.path().join("src");
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    let module = source.join(MODULE);
    let original_module = std::fs::read(&module).unwrap();
    let document = source.join(DOCUMENT);
    let original_document = std::fs::read_to_string(&document).unwrap();
    let binary = source.join("Documents/Orders/Forms/List/Ext/Form.bin");
    let query = source.join("Documents/Orders/Forms/List/Ext/Form.xml");
    for (id, path, bytes) in [
        (2, &module, "Catalogs[\"It\" + \"ems\"];".as_bytes()),
        (3, &module, "Catalogs[SomeName];".as_bytes()),
        (4, &binary, b"opaque ordinary form".as_slice()),
        (5, &query, "<Form xmlns=\"http://v8.1c.ru/8.3/xcf/logform\"><QueryText>SELECT Ref FROM Catalog . Items</QueryText></Form>".as_bytes()),
        (6, &query, "<Form xmlns=\"http://v8.1c.ru/8.3/xcf/logform\"><QueryText>SELECT Ref FROM Catalog&#32;.&#32;Items</QueryText></Form>".as_bytes()),
        (7, &module, "Managers = Catalogs; Result = Managers[UnknownName];".as_bytes()),
        (8, &module, "Query.Text = \"SELECT Ref FROM Cata\" + \"log.It\" + \"ems\";".as_bytes()),
        (12, &module, r#"Result = Metadata.Catalogs.Find("Items");"#.as_bytes()),
        (13, &module, r#"Result = Метаданные.Справочники.Найти("it" + "ems");"#.as_bytes()),
        (14, &module, r#"Result = Metadata.Catalogs.Find(Name);"#.as_bytes()),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
        let before = snapshot(&source);
        let result = rename(&mut mcp, id, NEW);
        assert_eq!(result["ok"], false, "rename refusal case {id}");
        assert_eq!(result["diagnostics"][0]["code"], "invalid_state");
        assert!(result["data"].get("executionToken").is_none());
        assert_eq!(before, snapshot(&source));
        if path == &module {
            std::fs::write(path, &original_module).unwrap();
        } else {
            std::fs::remove_file(path).unwrap();
        }
    }
    let split_reference = original_document.replace(
        "local:CatalogRef.Items<",
        "local:CatalogRef.It<!-- note -->ems<",
    );
    std::fs::write(&document, split_reference).unwrap();
    let before = snapshot(&source);
    let result = rename(&mut mcp, 9, NEW);
    assert_eq!(result["ok"], false, "{result:#}");
    assert!(result["data"].get("executionToken").is_none());
    assert_eq!(before, snapshot(&source));

    // A QName without a prefix resolves in the default namespace of the
    // value element, independent of that element's own prefix.
    let default_namespace = original_document.replace(
        "<v8:Type>local:CatalogRef.Items<",
        "<v8:Type xmlns=\"http://v8.1c.ru/8.1/data/enterprise/current-config\">CatalogRef.Items<",
    );
    std::fs::write(&document, default_namespace).unwrap();
    std::fs::write(
        &module,
        "Catalogs[\"It\" + \"emsExtended\"];\nText = \"Cata\"\"\" + \"log.Items\";\nResult = Metadata.Catalogs.Find(\"ItemsExtended\");",
    )
    .unwrap();
    let preview = rename(&mut mcp, 10, NEW);
    let published = execute(&mut mcp, 11, &preview);
    assert_metadata_event(&published);
    let after = std::fs::read_to_string(&document).unwrap();
    assert!(after.contains(&format!(">CatalogRef.{NEW}</v8:Type>")));
    mcp.finish();
}

#[test]
fn public_catalog_rename_refuses_a_case_alias_of_the_catalog_payload() {
    let root = fixture();
    let source = root.path().join("src");
    let old_dir = source.join("Catalogs/Items");
    let intermediate = source.join("Catalogs/Intermediate");
    std::fs::rename(&old_dir, &intermediate).unwrap();
    std::fs::rename(intermediate, source.join("Catalogs/items")).unwrap();
    let before = snapshot(&source);
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    let refused = rename(&mut mcp, 2, NEW);
    assert_eq!(refused["ok"], false, "{refused:#}");
    assert_eq!(refused["diagnostics"][0]["code"], "invalid_state");
    assert_eq!(before, snapshot(&source));
    mcp.finish();
}

/// rule: INV.SAFETY.APPLY-SUPPORT-GATE
#[test]
fn public_catalog_rename_checks_support_of_the_referencing_document() {
    for (policy, locked, expected_ok, warning) in [
        ("deny", DOCUMENT, false, false),
        ("deny", REGISTER, true, false),
        ("warn", DOCUMENT, true, true),
    ] {
        let root = fixture();
        let source = root.path().join("src");
        let text = std::fs::read_to_string(source.join(locked)).unwrap();
        let xml = roxmltree::Document::parse(&text).unwrap();
        let uuid = xml
            .root_element()
            .first_element_child()
            .unwrap()
            .attribute("uuid")
            .unwrap();
        std::fs::write(
            source.join("Ext/ParentConfigurations.bin"),
            format!(
                "\u{feff}{{6,0,1,dddddddd-dddd-4ddd-8ddd-dddddddddddd,0,33333333-3333-4333-8333-333333333333,\"1.0\",\"Vendor\",\"VendorConf\",3,0,0,{uuid},{uuid}}}"
            ),
        ).unwrap();
        std::fs::write(
            root.path().join(".v8-project.json"),
            json!({"editingAllowedCheck":policy}).to_string(),
        )
        .unwrap();
        let before = snapshot(&source);
        let mut mcp = McpProcess::start(root.path());
        initialize_body_mcp(&mut mcp);
        let plan = rename(&mut mcp, 2, NEW);
        assert_eq!(plan["ok"], expected_ok, "{plan:#}");
        assert_eq!(
            plan["warnings"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|warning| warning["code"] == "support_locked"),
            warning,
            "{plan:#}"
        );
        if !expected_ok {
            assert_eq!(plan["diagnostics"][0]["code"], "invalid_state");
            assert_eq!(plan["at"], "main:Document.Orders.Attribute.Status");
            assert!(plan["data"].get("executionToken").is_none());
        }
        assert_eq!(before, snapshot(&source));
        mcp.finish();
    }
}

#[test]
fn public_catalog_rename_retains_the_unhandled_sidecar_without_writing() {
    let root = fixture();
    let source = root.path().join("src");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "../../tests/fixtures/acceptance/workspace-nested-member-properties/src/ConfigDumpInfo.xml",
        ),
        source.join("ConfigDumpInfo.xml"),
    ).unwrap();
    let before = snapshot(&source);
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    let denied = rename(&mut mcp, 2, NEW);
    assert_eq!(denied["ok"], false, "{denied:#}");
    assert_eq!(denied["diagnostics"][0]["code"], "invalid_state");
    assert!(denied["data"].get("executionToken").is_none());
    assert_eq!(before, snapshot(&source));
    mcp.finish();
}
