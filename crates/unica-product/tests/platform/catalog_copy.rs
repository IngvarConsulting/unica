use super::*;
use std::collections::BTreeSet;

const CATALOG: &str = "Catalogs/Inspectable";

fn catalog_fixture(name: &str) -> tempfile::TempDir {
    let seed = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/acceptance")
        .join(name);
    let root = tempfile::tempdir().unwrap();
    copy_tree(&seed.join("src"), &root.path().join("src"));
    std::fs::copy(
        seed.join("v8project.yaml"),
        root.path().join("v8project.yaml"),
    )
    .unwrap();
    root
}

fn plan_copy(mcp: &mut McpProcess, id: u64, source: &str, name: &str) -> Value {
    mcp.completed_tool_call(call_tool(
        id,
        "unica.apply",
        json!({
            "at": "cf:Catalog",
            "ops": [{"op": "object.copy", "args": {"values": {"from": source, "name": name}}}]
        }),
    ))
}

fn typed_identifiers(xml: &str) -> BTreeSet<String> {
    let doc = roxmltree::Document::parse(xml).unwrap();
    doc.descendants()
        .filter_map(|node| {
            node.attribute("uuid").or_else(|| {
                node.parent_element()
                    .filter(|parent| {
                        parent.has_tag_name(("http://v8.1c.ru/8.3/xcf/readable", "GeneratedType"))
                    })
                    .filter(|_| matches!(node.tag_name().name(), "TypeId" | "ValueId"))
                    .and_then(|_| node.text())
            })
        })
        .map(str::to_owned)
        .collect()
}

/// rule: INV.APP.APPLY-CHANGE-RESULT
#[test]
fn public_catalog_copy_publishes_new_owned_ids_and_preserves_the_resource_tree() {
    let root = catalog_fixture("workspace-object-copy");
    let source = root.path().join("src");
    let before = snapshot(&source);
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);

    let can = mcp.completed_tool_call(call_tool(
        2,
        "unica.view",
        json!({"at":"cf:Catalog.Can.object.copy"}),
    ));
    assert_eq!(can["ok"], true, "{can:#}");
    assert_eq!(
        can["data"]["props"]["contract"]["exampleArgs"]["values"]["from"],
        "cf:Catalog.Source"
    );

    let preview = plan_copy(&mut mcp, 3, "cf:Catalog.Inspectable", "A");
    assert_eq!(preview["ok"], true, "{preview:#}");
    assert_eq!(snapshot(&source), before);
    let published = execute(&mut mcp, 4, &preview);
    assert_metadata_event(&published);
    assert_eq!(
        published["changed"][0]["at"], "cf:Catalog.A",
        "{published:#}"
    );
    let after = snapshot(&source);
    for (path, bytes) in &before {
        if path != Path::new("Configuration.xml") {
            assert_eq!(after.get(path), Some(bytes), "{path:?}");
        }
    }
    let source_tree = snapshot(&source.join(CATALOG));
    let copy_tree = snapshot(&source.join("Catalogs/A"));
    assert!(source_tree.keys().eq(copy_tree.keys()));
    for relative in [
        "Ext/ObjectModule.bsl",
        "Ext/Predefined.xml",
        "Forms/Main/Ext/Form.xml",
        "Templates/Blob/Ext/Template.bin",
        "Templates/Layout/Ext/Template.xml",
    ] {
        assert_eq!(
            source_tree[Path::new(relative)],
            copy_tree[Path::new(relative)],
            "{relative}"
        );
    }
    for tail in [
        ".xml",
        "/Forms/Main.xml",
        "/Templates/Blob.xml",
        "/Templates/Layout.xml",
    ] {
        let old = std::fs::read_to_string(source.join(format!("{CATALOG}{tail}"))).unwrap();
        let new = std::fs::read_to_string(source.join(format!("Catalogs/A{tail}"))).unwrap();
        let original = typed_identifiers(&old);
        let copied = typed_identifiers(&new);
        assert!(
            !original.is_empty() && original.is_disjoint(&copied),
            "{tail}"
        );
        assert_eq!(original.len(), copied.len(), "{tail}");
    }
    let descriptor = std::fs::read_to_string(source.join("Catalogs/A.xml")).unwrap();
    let doc = roxmltree::Document::parse(&descriptor).unwrap();
    let own_ref = doc
        .descendants()
        .find(|node| {
            node.has_tag_name(("http://v8.1c.ru/8.3/xcf/readable", "GeneratedType"))
                && node.attribute("name") == Some("CatalogRef.A")
        })
        .unwrap();
    let type_id = own_ref
        .children()
        .find(|node| node.has_tag_name(("http://v8.1c.ru/8.3/xcf/readable", "TypeId")))
        .unwrap()
        .text()
        .unwrap();
    assert!(doc.descendants().any(|node| node
        .has_tag_name(("http://v8.1c.ru/8.1/data/core", "TypeId"))
        && node.text() == Some(type_id)));
    for fragment in [
        "CatalogTabularSection.A.Rows",
        "<Name>CustomCode</Name>",
        "<Name>Amount</Name>",
        "<xr:Field>Catalog.A.StandardAttribute.Description</xr:Field>",
        "<xr:ChoiceForm>Catalog.A.Form.Main</xr:ChoiceForm>",
        "<DefaultFolderForm>Catalog.A.Form.Main</DefaultFolderForm>",
        "<DefaultFolderChoiceForm>Catalog.A.Form.Main</DefaultFolderChoiceForm>",
        "<v8:Type>cfg:CatalogRef.A</v8:Type>",
        "<v8:Type>cfg:CatalogRef.External</v8:Type>",
        "<v8:TypeId>34447986-fb48-438a-aff5-a75628618ae0</v8:TypeId>",
        "<FillValue xsi:type=\"xs:string\">Catalog.Inspectable</FillValue>",
        "<Comment>Catalog.Inspectable</Comment>",
        "<!-- Catalog.Inspectable 0c3c2bb5-c599-4fdf-80a9-fdaf6deb1761 -->",
        "<v8:content>0c3c2bb5-c599-4fdf-80a9-fdaf6deb1761</v8:content>",
    ] {
        assert!(descriptor.contains(fragment), "{fragment}");
    }
    let config = std::fs::read_to_string(source.join("Configuration.xml")).unwrap();
    let parsed = roxmltree::Document::parse(&config).unwrap();
    let registered: Vec<_> = parsed
        .descendants()
        .filter(|node| node.has_tag_name(("http://v8.1c.ru/8.3/MDClasses", "Catalog")))
        .filter_map(|node| node.text())
        .collect();
    assert_eq!(registered, ["Inspectable", "External", "A"]);
    mcp.finish();
}

/// rule: INV.SAFETY.APPLY-SUPPORT-GATE
#[test]
fn public_catalog_copy_obeys_the_lock_of_its_registration_owner() {
    for (lock_owner, locked_descriptor) in [
        (true, "Configuration.xml"),
        (false, "Catalogs/Inspectable.xml"),
    ] {
        let root = catalog_fixture("workspace-object-copy");
        let source = root.path().join("src");
        let xml = std::fs::read_to_string(source.join(locked_descriptor)).unwrap();
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let uuid = doc
            .root_element()
            .first_element_child()
            .unwrap()
            .attribute("uuid")
            .unwrap();
        std::fs::write(
            root.path().join(".v8-project.json"),
            r#"{"editingAllowedCheck":"deny"}"#,
        )
        .unwrap();
        std::fs::write(
            source.join("Ext/ParentConfigurations.bin"),
            format!(
                "\u{feff}{{6,0,1,dddddddd-dddd-4ddd-8ddd-dddddddddddd,0,33333333-3333-4333-8333-333333333333,\"1.0\",\"Vendor\",\"VendorConf\",3,0,0,{uuid},{uuid}}}"
            ),
        )
        .unwrap();
        let before = snapshot(&source);
        let mut mcp = McpProcess::start(root.path());
        initialize_body_mcp(&mut mcp);
        let view = mcp.completed_tool_call(call_tool(2, "unica.view", json!({"at": "cf:Catalog"})));
        assert_eq!(view["ok"], true, "{view:#}");
        let entry = view["data"]["can"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["op"] == "object.copy")
            .unwrap();
        let plan = plan_copy(&mut mcp, 3, "cf:Catalog.Inspectable", "A");
        assert_eq!(snapshot(&source), before);
        assert_eq!(
            (entry["blocked"]["reason"].as_str(), plan["ok"].as_bool()),
            (lock_owner.then_some("locked"), Some(!lock_owner)),
            "{locked_descriptor}: Can={entry:#}, preview={plan:#}"
        );
        if lock_owner {
            assert_eq!(plan["diagnostics"][0]["code"], "invalid_state", "{plan:#}");
            assert!(plan["data"].get("executionToken").is_none(), "{plan:#}");
        } else {
            let original = mcp.completed_tool_call(call_tool(
                4,
                "unica.view",
                json!({"at": "cf:Catalog.Inspectable"}),
            ));
            assert_eq!(
                original["data"]["props"]["support"]["reason"], "locked",
                "{original:#}"
            );
            let published = execute(&mut mcp, 5, &plan);
            assert_eq!(published["data"]["mode"], "published", "{published:#}");
            let after = snapshot(&source);
            for (path, bytes) in &before {
                if path != Path::new("Configuration.xml") {
                    assert_eq!(after.get(path), Some(bytes), "{path:?}");
                }
            }
            assert!(source.join("Catalogs/A.xml").is_file());
        }
        mcp.finish();
    }
}

/// rule: INV.SOURCE.BOUND-PREIMAGES
#[test]
fn public_catalog_copy_checks_inline_names_within_their_owner() {
    let root = catalog_fixture("workspace-object-copy");
    let source = root.path().join("src");
    let descriptor = source.join("Catalogs/Inspectable.xml");
    let original = std::fs::read_to_string(&descriptor).unwrap();
    let doc = roxmltree::Document::parse(&original).unwrap();
    let row = doc
        .descendants()
        .find(|node| node.has_tag_name("TabularSection"))
        .unwrap()
        .descendants()
        .find(|node| node.has_tag_name("Attribute"))
        .unwrap();
    let duplicate = original[row.range()]
        .replacen(
            row.attribute("uuid").unwrap(),
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
            1,
        )
        .replacen("<Name>Value</Name>", "<Name>VALUE</Name>", 1);
    let mut duplicate_row = original.clone();
    duplicate_row.insert_str(row.range().end, &duplicate);
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    for (id, malformed) in [
        (
            2,
            original.replace("<Name>Amount</Name>", "<Name>CustomCode</Name>"),
        ),
        (3, duplicate_row),
    ] {
        assert_ne!(malformed, original);
        std::fs::write(&descriptor, malformed).unwrap();
        let before = snapshot(&source);
        let refused = plan_copy(&mut mcp, id, "cf:Catalog.Inspectable", "A");
        assert_eq!(snapshot(&source), before);
        assert_eq!(refused["ok"], false, "{refused:#}");
        assert_eq!(
            refused["diagnostics"][0]["code"], "invalid_source",
            "{refused:#}"
        );
        assert!(
            refused["data"].get("executionToken").is_none(),
            "{refused:#}"
        );
    }
    std::fs::write(
        &descriptor,
        original.replace("<Name>Value</Name>", "<Name>CustomCode</Name>"),
    )
    .unwrap();
    let plan = plan_copy(&mut mcp, 4, "cf:Catalog.Inspectable", "A");
    assert_eq!(plan["ok"], true, "{plan:#}");
    mcp.finish();
}

/// rule: INV.SOURCE.BOUND-PREIMAGES
#[test]
fn public_catalog_copy_refuses_invalid_inputs_and_stale_plans_before_publication() {
    let root = catalog_fixture("workspace-object-copy");
    let source = root.path().join("src");
    let baseline = snapshot(&source);
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    let from = "cf:Catalog.Inspectable";
    for (id, from, name, code) in [
        (2, "other:Catalog.Inspectable", "A", "bad_value"),
        (3, "cf:Document.Inspectable", "A", "bad_value"),
        (4, from, "eXTERNAL", "invalid_state"),
    ] {
        let refused = plan_copy(&mut mcp, id, from, name);
        assert_eq!(refused["ok"], false, "{refused:#}");
        assert_eq!(refused["diagnostics"][0]["code"], code, "{refused:#}");
        assert_eq!(snapshot(&source), baseline);
    }
    let target = source.join("Catalogs/A");
    std::fs::create_dir(&target).unwrap();
    let occupied = snapshot(&source);
    let refused = plan_copy(&mut mcp, 5, from, "A");
    assert_eq!(
        refused["diagnostics"][0]["code"], "invalid_state",
        "{refused:#}"
    );
    assert_eq!(snapshot(&source), occupied);
    std::fs::remove_dir(&target).unwrap();
    for (id, path, replacement) in [
        (
            6,
            "Configuration.xml",
            Some((
                "<Catalog>Inspectable</Catalog>",
                "<Catalog>Inspectable</Catalog><Catalog>Inspectable</Catalog>",
            )),
        ),
        (7, "Catalogs/Inspectable/Forms/Main/Ext/Form.xml", None),
        (
            8,
            "Catalogs/Inspectable/Ext/Predefined.xml",
            Some(("http://v8.1c.ru/8.3/xcf/predef", "urn:example:foreign")),
        ),
        (
            9,
            "Catalogs/Inspectable/Forms/Main.xml",
            Some((
                "<FormType>Managed</FormType>",
                "<FormType>Ordinary</FormType>",
            )),
        ),
    ] {
        let path = source.join(path);
        let original = std::fs::read(&path).unwrap();
        let corrupt = if let Some((before, after)) = replacement {
            let original = std::str::from_utf8(&original).unwrap();
            assert!(original.contains(before));
            original.replacen(before, after, 1)
        } else {
            "<broken>".to_owned()
        };
        std::fs::write(&path, corrupt).unwrap();
        let changed = snapshot(&source);
        let refused = plan_copy(&mut mcp, id, from, "A");
        assert_eq!(refused["ok"], false, "{refused:#}");
        assert_eq!(
            refused["diagnostics"][0]["code"], "invalid_source",
            "{refused:#}"
        );
        assert_eq!(snapshot(&source), changed);
        std::fs::write(path, original).unwrap();
    }
    assert_eq!(snapshot(&source), baseline);
    for (id, relative) in [
        (10, "Templates/Blob/Ext/Template.bin"),
        (12, "Templates/Empty"),
    ] {
        let plan = plan_copy(&mut mcp, id, from, "A");
        assert_eq!(plan["ok"], true, "{plan:#}");
        let path = source.join(CATALOG).join(relative);
        let original = std::fs::read(&path).ok();
        if original.is_some() {
            std::fs::write(&path, "concurrent change").unwrap();
        } else {
            std::fs::create_dir(&path).unwrap();
        }
        let edited = snapshot(&source);
        let refused = execute(&mut mcp, id + 1, &plan);
        assert_eq!(
            refused["diagnostics"][0]["code"], "stale_revision",
            "{refused:#}"
        );
        assert_eq!(snapshot(&source), edited);
        if let Some(original) = original {
            std::fs::write(path, original).unwrap();
        } else {
            std::fs::remove_dir(path).unwrap();
        }
    }
    assert_eq!(snapshot(&source), baseline);
    mcp.finish();
}

#[test]
fn public_catalog_copy_is_unavailable_in_an_extension() {
    let root = catalog_fixture("workspace-code");
    let source = root.path().join("src");
    let before = snapshot(&source);
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    let view = mcp.completed_tool_call(call_tool(2, "unica.view", json!({"at":"ext:Catalog"})));
    assert_eq!(view["ok"], true, "{view:#}");
    assert!(!view["data"]["can"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["op"] == "object.copy"));
    let refusal = mcp.completed_tool_call(call_tool(3, "unica.apply", json!({
        "at": "ext:Catalog",
        "ops": [{"op": "object.copy", "args": {"values": {"from": "ext:Catalog.Source", "name": "A"}}}]
    })));
    assert_eq!(refusal["ok"], false, "{refusal:#}");
    assert_eq!(snapshot(&source), before);
    mcp.finish();
}
