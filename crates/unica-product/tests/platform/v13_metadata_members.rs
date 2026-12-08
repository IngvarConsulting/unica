use super::*;
#[path = "remove_roots.rs"]
mod remove_roots;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

struct MemberCase {
    family: &'static str,
    leaf: &'static str,
    owner: &'static str,
    file: &'static str,
    item: Value,
}

fn cases() -> Vec<MemberCase> {
    vec![
        MemberCase {
            family: "tabularSection",
            leaf: "TabularSection",
            owner: "Catalog.Items",
            file: "Catalogs/Items.xml",
            item: json!({"name":"NewSection", "attributes":[{"name":"Amount", "type":{"variants":[{"kind":"number","digits":10,"fraction":2,"sign":"any"}]}}]}),
        },
        MemberCase {
            family: "dimension",
            leaf: "Dimension",
            owner: "InformationRegister.CorpusRegister",
            file: "InformationRegisters/CorpusRegister.xml",
            item: json!({"name":"NewDimension","type":{"variants":[{"kind":"string","length":20,"allowedLength":"variable"}]}}),
        },
        MemberCase {
            family: "resource",
            leaf: "Resource",
            owner: "InformationRegister.CorpusRegister",
            file: "InformationRegisters/CorpusRegister.xml",
            item: json!({"name":"NewResource","type":{"variants":[{"kind":"number","digits":10,"fraction":2,"sign":"any"}]}}),
        },
        MemberCase {
            family: "enumValue",
            leaf: "EnumValue",
            owner: "Enum.LanguageAware",
            file: "Enums/LanguageAware.xml",
            item: json!({"name":"NewValue"}),
        },
        MemberCase {
            family: "column",
            leaf: "Column",
            owner: "DocumentJournal.ДокументыОрганизации",
            file: "DocumentJournals/ДокументыОрганизации.xml",
            item: json!({"name":"NewColumn"}),
        },
    ]
}

fn fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/acceptance/workspace-metadata-members"),
        root.path(),
    );
    root
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut pending = vec![root.to_path_buf()];
    let mut observed = BTreeMap::new();
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            observed.insert(path.strip_prefix(root).unwrap().to_path_buf(), None);
            pending.extend(
                std::fs::read_dir(&path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        } else {
            observed.insert(
                path.strip_prefix(root).unwrap().to_path_buf(),
                Some(std::fs::read(path).unwrap()),
            );
        }
    }
    observed
}

fn preview(mcp: &mut McpProcess, case: &MemberCase, id: u64, verb: &str, args: Value) -> Value {
    mcp.completed_tool_call(call_tool(
        id,
        "unica.apply",
        json!({
            "at":format!("main:{}",case.owner),
            "ops":[{"op":format!("{}.{}",case.family,verb), "args":args}]
        }),
    ))
}

fn execute(mcp: &mut McpProcess, id: u64, plan: &Value) -> Value {
    assert_eq!(plan["ok"], true, "{plan:#}");
    mcp.completed_tool_call(call_tool(
        id,
        "unica.apply",
        json!({"executionToken":plan["data"]["executionToken"]}),
    ))
}

fn assert_metadata_event(result: &Value) {
    assert_eq!(result["ok"], true, "{result:#}");
    assert!(result["data"].get("cache").is_none(), "{result:#}");
    assert_eq!(result["changed"].as_array().unwrap().len(), 1, "{result:#}");
    assert_eq!(
        result["changed"][0]["event"], "MetadataChanged",
        "{result:#}"
    );
}

/// rule: INV.WIRE.V13-CAN-DICTIONARY
/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
#[test]
fn public_document_numerator_remove_refuses_references_and_preserves_neighbors() {
    let root = tempfile::tempdir().unwrap();
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/acceptance/workspace-numerator-write"),
        root.path(),
    );
    let source = root.path().join("src");
    let numerator = Path::new("DocumentNumerators/Sales.xml");
    let configuration = Path::new("Configuration.xml");
    let at = "main:DocumentNumerator.Sales";
    let request = json!({"at":at,"ops":[{"op":"object.remove","args":{}}]});
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);

    let before = snapshot(&source);
    let can = mcp.completed_tool_call(call_tool(
        2,
        "unica.view",
        json!({"at":format!("{at}.Can.object.remove")}),
    ));
    assert_eq!(can["data"]["props"]["op"], "object.remove", "{can:#}");
    let refused = mcp.completed_tool_call(call_tool(3, "unica.apply", request.clone()));
    assert_eq!(
        refused["diagnostics"][0]["code"], "invalid_state",
        "{refused:#}"
    );
    assert!(
        refused["diagnostics"][0]["message"]
            .as_str()
            .is_some_and(|message| message.contains("`main:Document.Linked` → Numerator")),
        "{refused:#}"
    );
    assert!(
        refused["data"].get("executionToken").is_none(),
        "{refused:#}"
    );
    assert_eq!(snapshot(&source), before);

    // Model the operator clearing the reference before asking to remove its target.
    let document = source.join("Documents/Linked.xml");
    let text = std::fs::read_to_string(&document).unwrap();
    let reference = "<Numerator>DocumentNumerator.Sales</Numerator>";
    assert_eq!(text.matches(reference).count(), 1);
    std::fs::write(document, text.replace(reference, "<Numerator/>")).unwrap();

    let free = snapshot(&source);
    let plan = mcp.completed_tool_call(call_tool(4, "unica.apply", request));
    assert_eq!(plan["data"]["mode"], "preview", "{plan:#}");
    assert!(plan["data"]["executionToken"].is_string(), "{plan:#}");
    assert_eq!(snapshot(&source), free);
    let published = execute(&mut mcp, 5, &plan);
    assert_metadata_event(&published);
    assert_eq!(published["data"]["mode"], "published", "{published:#}");
    assert_eq!(published["changed"][0]["at"], at, "{published:#}");

    let mut expected = free;
    assert!(expected.remove(numerator).flatten().is_some());
    let registration = "<DocumentNumerator>Sales</DocumentNumerator>";
    let bytes = expected.get_mut(configuration).unwrap().as_mut().unwrap();
    let text = std::str::from_utf8(bytes).unwrap();
    assert_eq!(text.matches(registration).count(), 1);
    *bytes = text.replacen(registration, "", 1).into_bytes();
    let mut after = snapshot(&source);
    expected.retain(|_, bytes| bytes.is_some());
    after.retain(|_, bytes| bytes.is_some());
    assert_eq!(after, expected);

    let missing = mcp.completed_tool_call(call_tool(6, "unica.view", json!({"at":at})));
    assert_eq!(
        missing["diagnostics"][0]["code"], "not_found",
        "{missing:#}"
    );
    mcp.finish();
}

/// rule: INV.WIRE.V13-CAN-DICTIONARY
/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
#[test]
fn public_session_parameter_remove_checks_role_restrictions_and_preserves_code() {
    let root = tempfile::tempdir().unwrap();
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/formats/platform_xml/2.20/empty_configuration"),
        root.path(),
    );
    let source = root.path().join("src");
    std::fs::create_dir_all(source.join("Ext")).unwrap();
    std::fs::write(
        source.join("Ext/SessionModule.bsl"),
        "Процедура УстановкаПараметровСеанса(ИменаПараметровСеанса)\r\n\tПараметрыСеанса.TemporaryParameter = \"\";\r\nКонецПроцедуры\r\n",
    )
    .unwrap();
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    let setup = mcp.completed_tool_call(call_tool(
        100,
        "unica.apply",
        json!({"at":"main:Configuration","ops":[
            {"op":"role.create","args":{"values":{"name":"Reader"}}},
            {"op":"object.create","args":{"values":{"kind":"Catalog","name":"Existing"}}}
        ]}),
    ));
    assert_eq!(setup["ok"], true, "{setup:#}");
    let setup = execute(&mut mcp, 101, &setup);
    assert_eq!(setup["data"]["mode"], "published", "{setup:#}");
    let rights = source.join("Roles/Reader/Ext/Rights.xml");
    let rights_fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join(
        "../../tests/fixtures/acceptance/workspace-role-local-eol/src/Roles/Reader/Ext/Rights.xml",
    );
    let safe_rights = std::fs::read_to_string(rights_fixture)
        .unwrap()
        .replace("ГДЕ ИСТИНА", "ГДЕ &amp;TemporaryParameterSuffix = ИСТИНА");
    std::fs::write(&rights, &safe_rights).unwrap();
    let original = snapshot(&source);
    let create = mcp.completed_tool_call(call_tool(
        2,
        "unica.apply",
        json!({"at":"main:Configuration","ops":[{"op":"object.create","args":{"values":{"kind":"SessionParameter","name":"TemporaryParameter"}}}]}),
    ));
    assert_eq!(create["ok"], true, "{create:#}");
    let created = execute(&mut mcp, 3, &create);
    assert_eq!(created["data"]["mode"], "published", "{created:#}");
    assert!(source
        .join("SessionParameters/TemporaryParameter.xml")
        .is_file());

    let at = "main:SessionParameter.TemporaryParameter";
    let can = mcp.completed_tool_call(call_tool(
        4,
        "unica.view",
        json!({"at":format!("{at}.Can.object.remove")}),
    ));
    assert_eq!(can["data"]["props"]["op"], "object.remove", "{can:#}");
    let request = json!({"at":at,"ops":[{"op":"object.remove","args":{}}]});
    std::fs::write(
        &rights,
        safe_rights.replace(
            "&amp;TemporaryParameterSuffix",
            "&amp;temporary<!-- -->parameter",
        ),
    )
    .unwrap();
    let blocked = snapshot(&source);
    let refused = mcp.completed_tool_call(call_tool(5, "unica.apply", request.clone()));
    assert_eq!(
        refused["diagnostics"][0]["code"], "invalid_state",
        "{refused:#}"
    );
    assert!(
        refused["diagnostics"][0]["message"]
            .as_str()
            .is_some_and(|message| message.contains("`main:Role.Reader` → Rights")),
        "{refused:#}"
    );
    assert!(
        refused["data"].get("executionToken").is_none(),
        "{refused:#}"
    );
    assert_eq!(snapshot(&source), blocked);
    std::fs::write(&rights, safe_rights).unwrap();

    let before = snapshot(&source);
    let plan = mcp.completed_tool_call(call_tool(6, "unica.apply", request));
    assert_eq!(plan["data"]["mode"], "preview", "{plan:#}");
    let warning = &plan["warnings"][0];
    assert_eq!(warning["code"], "code_references", "{plan:#}");
    assert_eq!(warning["count"], 1, "{plan:#}");
    assert_eq!(warning["references"][0]["line"], 2, "{plan:#}");
    assert_eq!(snapshot(&source), before);
    let removed = execute(&mut mcp, 7, &plan);
    assert_eq!(removed["data"]["mode"], "published", "{removed:#}");
    assert_eq!(removed["changed"][0]["at"], at, "{removed:#}");
    let mut after = snapshot(&source);
    after.retain(|_, bytes| bytes.is_some());
    let mut original = original;
    original.retain(|_, bytes| bytes.is_some());
    assert_eq!(after, original);
    let missing = mcp.completed_tool_call(call_tool(8, "unica.view", json!({"at":at})));
    assert_eq!(
        missing["diagnostics"][0]["code"], "not_found",
        "{missing:#}"
    );
    mcp.finish();
}

/// rule: INV.WIRE.V13-CAN-DICTIONARY
/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
#[test]
fn public_ws_reference_remove_checks_manager_references_and_removes_definition() {
    let root = tempfile::tempdir().unwrap();
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/formats/platform_xml/2.20/all_kinds"),
        root.path(),
    );
    let source = root.path().join("src");
    let at = "main:WSReference.Probe";
    let request = json!({"at":at,"ops":[{"op":"object.remove","args":{}}]});
    std::fs::create_dir(source.join("WSReferences/KeepEmpty")).unwrap();
    let form = source.join("CommonForms/MainA/Ext/Form.xml");
    let original_form = std::fs::read_to_string(&form).unwrap();
    let type_name = "cfg:ReportObject.АнализВерсийОбъектов";
    assert!(original_form.contains(type_name));
    std::fs::write(
        &form,
        original_form.replace(type_name, "cfg:WSReferenceManager.Probe"),
    )
    .unwrap();
    std::fs::create_dir_all(source.join("Ext")).unwrap();
    std::fs::write(
        source.join("Ext/SessionModule.bsl"),
        "Процедура Проверить()\n    А = WSСсылки.Probe;\n    Б = WSReferences.Probe;\n    В = WSReferences.ProbeArchive;\nКонецПроцедуры\n",
    ).unwrap();

    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    let blocked = snapshot(&source);
    let can = mcp.completed_tool_call(call_tool(
        2,
        "unica.view",
        json!({"at":format!("{at}.Can.object.remove")}),
    ));
    assert_eq!(can["data"]["props"]["op"], "object.remove", "{can:#}");
    let refused = mcp.completed_tool_call(call_tool(3, "unica.apply", request.clone()));
    assert_eq!(
        refused["diagnostics"][0]["code"], "invalid_state",
        "{refused:#}"
    );
    assert!(
        refused["diagnostics"][0]["message"]
            .as_str()
            .unwrap()
            .contains("main:CommonForm.MainA"),
        "{refused:#}"
    );
    assert!(refused["data"].get("executionToken").is_none());
    assert_eq!(snapshot(&source), blocked);

    std::fs::write(form, original_form).unwrap();
    let mut expected = snapshot(&source);
    let plan = mcp.completed_tool_call(call_tool(4, "unica.apply", request));
    assert_eq!(plan["data"]["mode"], "preview", "{plan:#}");
    let warning = &plan["warnings"][0];
    assert_eq!(warning["code"], "code_references", "{plan:#}");
    assert_eq!(warning["count"], 2, "{plan:#}");
    let lines: Vec<_> = warning["references"]
        .as_array()
        .unwrap()
        .iter()
        .map(|place| place["line"].as_u64().unwrap())
        .collect();
    assert_eq!(lines, [2, 3]);
    assert_eq!(snapshot(&source), expected);
    assert_metadata_event(&execute(&mut mcp, 5, &plan));

    assert!(expected
        .remove(Path::new("WSReferences/Probe.xml"))
        .flatten()
        .is_some());
    assert!(expected
        .remove(Path::new("WSReferences/Probe/Ext/WSDefinition.xml"))
        .flatten()
        .is_some());
    let bytes = expected
        .get_mut(Path::new("Configuration.xml"))
        .unwrap()
        .as_mut()
        .unwrap();
    let text = std::str::from_utf8(bytes).unwrap();
    let registration = "<WSReference>Probe</WSReference>";
    assert_eq!(text.matches(registration).count(), 1);
    let line = text
        .split_inclusive('\n')
        .find(|line| line.trim() == registration)
        .unwrap();
    *bytes = text.replacen(line, "", 1).into_bytes();
    assert_eq!(
        expected.remove(Path::new("WSReferences/Probe/Ext")),
        Some(None)
    );
    assert_eq!(expected.remove(Path::new("WSReferences/Probe")), Some(None));
    let after = snapshot(&source);
    assert!(
        after.keys().eq(expected.keys()),
        "unexpected set of source files"
    );
    for (path, bytes) in expected {
        assert!(
            after[&path] == bytes,
            "unexpected change to {}",
            path.display()
        );
    }
    let missing = mcp.completed_tool_call(call_tool(6, "unica.view", json!({"at":at})));
    assert_eq!(
        missing["diagnostics"][0]["code"], "not_found",
        "{missing:#}"
    );
    mcp.finish();
}

/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
#[test]
fn public_ws_reference_remove_refuses_a_descriptor_for_a_different_owner() {
    let root = tempfile::tempdir().unwrap();
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/acceptance/workspace-wsreference-location-url"),
        root.path(),
    );
    let source = root.path().join("src");
    let descriptor = source.join("WSReferences/Probe.xml");
    let original = std::fs::read_to_string(&descriptor).unwrap();
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    for malformed in [
        original.replace("<Name>Probe</Name>", "<Name>Other</Name>"),
        original
            .replace("<WSReference ", "<Catalog ")
            .replace("</WSReference>", "</Catalog>"),
    ] {
        assert_ne!(malformed, original);
        std::fs::write(&descriptor, malformed).unwrap();
        let before = snapshot(&source);
        let refused = mcp.completed_tool_call(call_tool(
            2,
            "unica.apply",
            json!({"at":"main:WSReference.Probe","ops":[{"op":"object.remove","args":{}}]}),
        ));
        assert_eq!(
            refused["diagnostics"][0]["code"], "invalid_source",
            "{refused:#}"
        );
        assert!(
            refused["data"].get("executionToken").is_none(),
            "{refused:#}"
        );
        assert!(snapshot(&source) == before, "refusal changed source files");
    }
    mcp.finish();
}

fn member_range(text: &str, leaf: &str, name: &str) -> std::ops::Range<usize> {
    let body = text.trim_start_matches('\u{feff}');
    let shift = text.len() - body.len();
    let doc = roxmltree::Document::parse(body).unwrap();
    let member = doc
        .descendants()
        .find(|node| {
            node.is_element()
                && node.tag_name().name() == leaf
                && node.children().any(|props| {
                    props.is_element()
                        && props.tag_name().name() == "Properties"
                        && props.children().any(|child| {
                            child.is_element()
                                && child.tag_name().name() == "Name"
                                && child.text() == Some(name)
                        })
                })
        })
        .unwrap_or_else(|| panic!("{leaf}.{name} is absent"));
    let range = member.range();
    shift + range.start..shift + range.end
}

/// rule: INV.APP.APPLY-CHANGE-RESULT
#[test]
fn public_metadata_members_keep_new_identity_neighbors_and_exact_rename_bytes() {
    for case in cases() {
        let root = fixture();
        let source = root.path().join("src");
        let owner = source.join(case.file);
        let original = snapshot(&source);
        let mut mcp = McpProcess::start(root.path());
        initialize_body_mcp(&mut mcp);
        let add = preview(&mut mcp, &case, 2, "add", json!({"items":[case.item]}));
        assert_eq!(snapshot(&source), original, "{} preview", case.family);
        assert_metadata_event(&execute(&mut mcp, 3, &add));
        let added = std::fs::read_to_string(&owner).unwrap();
        let after_add = snapshot(&source);
        assert_eq!(
            after_add.keys().collect::<Vec<_>>(),
            original.keys().collect::<Vec<_>>()
        );
        for (path, bytes) in &original {
            if path != Path::new(case.file) {
                assert_eq!(
                    after_add.get(path),
                    Some(bytes),
                    "{} add neighbor {path:?}",
                    case.family
                );
            }
        }
        let name = case.item["name"].as_str().unwrap();
        let range = member_range(&added, case.leaf, name);
        let new_name = format!("{name}Renamed");
        let before_node = &added[range.clone()];
        // Only the member name and its two generated type names may change.
        // Every UUID, generated TypeId/ValueId and nested attribute stays byte-identical.
        let renamed_node = before_node
            .replacen(
                &format!("<Name>{name}</Name>"),
                &format!("<Name>{new_name}</Name>"),
                1,
            )
            .replace(&format!(".{name}\""), &format!(".{new_name}\""));
        assert_ne!(before_node, renamed_node);
        let mut expected = added.clone();
        expected.replace_range(range, &renamed_node);
        let rename = preview(
            &mut mcp,
            &case,
            4,
            "set",
            json!({
                "at":format!("main:{}.{}.{name}",case.owner,case.leaf),
                "values":{"newName":new_name}
            }),
        );
        assert_eq!(
            snapshot(&source),
            after_add,
            "{} rename preview",
            case.family
        );
        assert_metadata_event(&execute(&mut mcp, 5, &rename));
        assert_eq!(
            std::fs::read(&owner).unwrap(),
            expected.as_bytes(),
            "{} exact rename",
            case.family
        );
        let mut expected_tree = after_add;
        expected_tree.insert(PathBuf::from(case.file), Some(expected.into_bytes()));
        assert_eq!(
            snapshot(&source),
            expected_tree,
            "{} neighbors",
            case.family
        );

        let remove = preview(
            &mut mcp,
            &case,
            6,
            "remove",
            json!({
                "at":format!("main:{}.{}.{new_name}",case.owner,case.leaf)
            }),
        );
        assert_eq!(
            snapshot(&source),
            expected_tree,
            "{} removal preview",
            case.family
        );
        assert_metadata_event(&execute(&mut mcp, 7, &remove));
        assert_eq!(
            snapshot(&source),
            original,
            "{} complete lifecycle",
            case.family
        );
        mcp.finish();
    }
}

#[test]
fn public_metadata_member_cancelled_batch_has_no_source_or_cache_effects() {
    for case in cases() {
        let root = fixture();
        let source = root.path().join("src");
        let original = snapshot(&source);
        let mut mcp = McpProcess::start(root.path());
        initialize_body_mcp(&mut mcp);
        let name = case.item["name"].as_str().unwrap();
        let plan = mcp.completed_tool_call(call_tool(2, "unica.apply", json!({
            "at":format!("main:{}",case.owner),
            "ops":[
                {"op":format!("{}.add",case.family),"args":{"items":[case.item]}},
                {"op":format!("{}.remove",case.family),"args":{"at":format!("main:{}.{}.{name}",case.owner,case.leaf)}}
            ]
        })));
        assert_eq!(plan["ok"], true, "{}: {plan:#}", case.family);
        assert_eq!(plan["data"]["effects"], 0, "{plan:#}");
        assert!(plan.get("changed").is_none(), "{plan:#}");
        assert_eq!(snapshot(&source), original, "{} no-op preview", case.family);

        let applied = execute(&mut mcp, 3, &plan);

        assert_eq!(applied["ok"], true, "{applied:#}");
        assert_eq!(applied["data"]["effects"], 0, "{applied:#}");
        assert!(applied.get("changed").is_none(), "{applied:#}");
        assert_eq!(snapshot(&source), original, "{} no-op execute", case.family);
        mcp.finish();
    }
}

#[test]
fn public_metadata_member_saved_plan_preserves_a_concurrent_owner_edit() {
    for case in cases() {
        let root = fixture();
        let source = root.path().join("src");
        let owner = source.join(case.file);
        let mut mcp = McpProcess::start(root.path());
        initialize_body_mcp(&mut mcp);
        let plan = preview(&mut mcp, &case, 2, "add", json!({"items":[case.item]}));
        assert_eq!(plan["ok"], true, "{plan:#}");
        let mut changed = std::fs::read(&owner).unwrap();
        changed.extend_from_slice(b"\n<!-- concurrent owner bytes -->\n");
        std::fs::write(&owner, changed).unwrap();
        let foreign = snapshot(&source);

        let refused = execute(&mut mcp, 3, &plan);

        assert_eq!(refused["ok"], false, "{}: {refused:#}", case.family);
        assert_eq!(
            refused["diagnostics"][0]["code"], "stale_revision",
            "{}: {refused:#}",
            case.family
        );
        assert_eq!(
            snapshot(&source),
            foreign,
            "{} concurrent owner",
            case.family
        );
        mcp.finish();
    }
}

fn document_copy_fixture() -> tempfile::TempDir {
    let seed = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/formats/platform_xml/2.22/document_copy");
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("src");
    copy_tree(&seed.join("src"), &source);
    std::fs::copy(
        seed.join("v8project.yaml"),
        root.path().join("v8project.yaml"),
    )
    .unwrap();
    root
}

fn plan_document_copy(mcp: &mut McpProcess, id: u64) -> Value {
    mcp.completed_tool_call(call_tool(
        id,
        "unica.apply",
        json!({
            "at":"main:Document", "ops":[{"op":"object.copy","args":{"values":{
                "from":"main:Document.Orders","name":"OrdersCopy"
            }}}]
        }),
    ))
}

/// rule: INV.APP.APPLY-CHANGE-RESULT
#[test]
fn public_document_copy_revalidates_the_source_tree_and_publishes_its_whole_native_payload() {
    let root = document_copy_fixture();
    let source = root.path().join("src");
    let before = snapshot(&source);
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);

    // All three mutations happen after a successful preview. The failed
    // commit must retain the independent writer's bytes and every original.
    for (i, path) in [
        "Documents/Orders/Templates/Blob/Ext/Template.bin",
        "Documents/Orders/Ext/NewFile.bsl",
        "Documents/OrdersCopy",
    ]
    .into_iter()
    .enumerate()
    {
        let id = 2 + 2 * i as u64;
        let preview = plan_document_copy(&mut mcp, id);
        assert_eq!(preview["ok"], true, "{preview:#}");
        assert_eq!(snapshot(&source), before);
        let target = source.join(path);
        let original = std::fs::read(&target).ok();
        if path == "Documents/OrdersCopy" {
            std::fs::create_dir(&target).unwrap();
        } else {
            std::fs::write(&target, b"independent edit").unwrap();
        }
        let concurrent = snapshot(&source);
        let refused = execute(&mut mcp, id + 1, &preview);
        assert_eq!(refused["ok"], false, "{path}: {refused:#}");
        assert_eq!(
            refused["diagnostics"][0]["code"], "stale_revision",
            "{path}: {refused:#}"
        );
        assert_eq!(snapshot(&source), concurrent);
        if let Some(bytes) = original {
            std::fs::write(target, bytes).unwrap();
        } else if target.is_dir() {
            std::fs::remove_dir(target).unwrap();
        } else {
            std::fs::remove_file(target).unwrap();
        }
    }

    let preview = plan_document_copy(&mut mcp, 8);
    assert_eq!(snapshot(&source), before);
    let applied = execute(&mut mcp, 9, &preview);
    assert_metadata_event(&applied);
    let after = snapshot(&source);
    for (path, contents) in &before {
        if path != Path::new("Configuration.xml") {
            assert_eq!(after.get(path), Some(contents), "{path:?}");
        }
    }
    let src_doc = snapshot(&source.join("Documents/Orders"));
    let dst_doc = snapshot(&source.join("Documents/OrdersCopy"));
    assert!(src_doc.keys().eq(dst_doc.keys()));
    for (path, contents) in &src_doc {
        if path
            .extension()
            .is_some_and(|ext| ext == "bsl" || ext == "bin")
        {
            assert_eq!(dst_doc[path], *contents, "{path:?}");
        }
    }
    for (i, at) in [
        "main:Document.Orders",
        "main:Document.OrdersCopy",
        "main:Document.OrdersCopy.Form.AddressProbeDocumentForm",
        "main:Document.OrdersCopy.Template.Blob",
    ]
    .into_iter()
    .enumerate()
    {
        let view =
            mcp.completed_tool_call(call_tool(10 + i as u64, "unica.view", json!({"at": at})));
        assert_eq!(view["ok"], true, "{view:#}");
        assert_eq!(view["data"]["at"], at, "{view:#}");
    }
    mcp.finish();
}

/// rule: INV.SOURCE.WRITABLE-PROFILE
#[test]
fn public_document_copy_rejects_a_mixed_descriptor_or_form_body_before_writing() {
    for relative in [
        "Documents/Orders.xml",
        "Documents/Orders/Forms/AddressProbeDocumentForm/Ext/Form.xml",
        "Documents/Orders/Ext/Help.xml",
    ] {
        let root = document_copy_fixture();
        let source = root.path().join("src");
        let path = source.join(relative);
        if relative.ends_with("/Help.xml") {
            std::fs::write(
                &path,
                r#"<Help xmlns="http://v8.1c.ru/8.3/xcf/extrnprops" version="2.22"/>"#,
            )
            .unwrap();
        }
        let original = std::fs::read_to_string(&path).unwrap();
        let mixed = original.replacen("version=\"2.22\"", "version=\"2.20\"", 1);
        assert_ne!(mixed, original, "{relative}");
        std::fs::write(&path, mixed).unwrap();
        let before = snapshot(&source);
        let mut mcp = McpProcess::start(root.path());
        initialize_body_mcp(&mut mcp);

        let refused = plan_document_copy(&mut mcp, 2);
        assert_eq!(refused["ok"], false, "{relative}: {refused:#}");
        let diagnostic = &refused["diagnostics"][0];
        assert_eq!(diagnostic["code"], "invalid_source", "{refused:#}");
        let message = diagnostic["message"].as_str().unwrap();
        for expected in [relative, "2.20", "2.22"] {
            assert!(message.contains(expected), "{expected}: {refused:#}");
        }
        assert!(refused["data"]["executionToken"].is_null(), "{refused:#}");
        assert_eq!(snapshot(&source), before, "{relative}");
        mcp.finish();
    }
}

#[test]
fn public_document_copy_refuses_a_physical_extension_declared_as_configuration() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("src");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/formats/platform_xml/2.20");
    copy_tree(&fixtures.join("empty_extension/ext"), &source);
    std::fs::write(
        root.path().join("v8project.yaml"),
        "format: DESIGNER\nsource-set:\n  - name: main\n    type: CONFIGURATION\n    path: src\n",
    )
    .unwrap();
    let descriptor = source.join("Configuration.xml");
    let xml = std::fs::read_to_string(&descriptor).unwrap();
    assert!(xml.contains("<ConfigurationExtensionPurpose>"));
    std::fs::write(
        &descriptor,
        xml.replace(
            "</ChildObjects>",
            "<Document>Orders</Document></ChildObjects>",
        ),
    )
    .unwrap();
    std::fs::create_dir_all(source.join("Documents")).unwrap();
    std::fs::copy(
        fixtures.join("cfe_borrow_kinds/Documents/Orders.xml"),
        source.join("Documents/Orders.xml"),
    )
    .unwrap();
    let before = snapshot(&source);
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    let refused = plan_document_copy(&mut mcp, 2);
    assert_eq!(refused["ok"], false, "{refused:#}");
    assert_eq!(
        refused["diagnostics"][0]["code"], "invalid_source",
        "{refused:#}"
    );
    assert!(
        refused["diagnostics"][0]["message"]
            .as_str()
            .unwrap()
            .contains("ordinary configuration descriptor"),
        "{refused:#}"
    );
    assert!(refused["data"]["executionToken"].is_null(), "{refused:#}");
    assert_eq!(snapshot(&source), before);
    mcp.finish();
}

/// The native fixture declares object and child UUIDs in the document, form
/// and template descriptors. Generated TypeId and ValueId are declarations too.
fn owned_document_ids(source: &Path, name: &str) -> std::collections::BTreeSet<uuid::Uuid> {
    let mut ids = std::collections::BTreeSet::new();
    let document = source.join("Documents").join(name);
    for descriptor in [
        document.with_extension("xml"),
        document.join("Forms/AddressProbeDocumentForm.xml"),
        document.join("Templates/Blob.xml"),
    ] {
        let xml = std::fs::read_to_string(&descriptor).unwrap();
        let doc = roxmltree::Document::parse(xml.trim_start_matches('\u{feff}')).unwrap();
        let before = ids.len();
        for node in doc.descendants().filter(|node| node.is_element()) {
            let id = node.attribute("uuid").or_else(|| {
                let owner = node.parent_element()?;
                if owner.tag_name().name() == "GeneratedType"
                    && matches!(node.tag_name().name(), "TypeId" | "ValueId")
                {
                    return node.text();
                }
                None
            });
            if let Some(id) = id {
                let id = uuid::Uuid::parse_str(id.trim()).unwrap();
                assert!(
                    ids.insert(id),
                    "duplicate owned UUID {id} at {descriptor:?}"
                );
            }
        }
        assert!(ids.len() > before, "no owned IDs in {descriptor:?}");
    }
    ids
}

#[test]
fn public_document_copy_assigns_fresh_ids_when_the_previous_copy_was_renamed() {
    let root = document_copy_fixture();
    let source = root.path().join("src");
    let original = owned_document_ids(&source, "Orders");
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    let first = plan_document_copy(&mut mcp, 2);
    assert_metadata_event(&execute(&mut mcp, 3, &first));
    let first_ids = owned_document_ids(&source, "OrdersCopy");
    assert_eq!(first_ids.len(), original.len());
    assert!(first_ids.is_disjoint(&original));

    // Rename the published copy as an external editor would, including
    // its registration and self references, while keeping its UUIDs.
    let old = source.join("Documents/OrdersCopy");
    let renamed = source.join("Documents/PreviousCopy");
    std::fs::rename(&old, &renamed).unwrap();
    std::fs::rename(old.with_extension("xml"), renamed.with_extension("xml")).unwrap();
    let mut xml_files = vec![
        source.join("Configuration.xml"),
        renamed.with_extension("xml"),
    ];
    xml_files.extend(snapshot(&renamed).into_iter().filter_map(|(path, bytes)| {
        (bytes.is_some() && path.extension().is_some_and(|ext| ext == "xml"))
            .then(|| renamed.join(path))
    }));
    for path in xml_files {
        let xml = std::fs::read_to_string(&path).unwrap();
        if xml.contains("OrdersCopy") {
            std::fs::write(path, xml.replace("OrdersCopy", "PreviousCopy")).unwrap();
        }
    }
    assert_eq!(owned_document_ids(&source, "PreviousCopy"), first_ids);
    let before = snapshot(&source);

    let second = plan_document_copy(&mut mcp, 4);
    assert_eq!(snapshot(&source), before);
    assert_metadata_event(&execute(&mut mcp, 5, &second));
    let second_ids = owned_document_ids(&source, "OrdersCopy");
    assert_eq!(second_ids.len(), original.len());
    assert!(second_ids.is_disjoint(&first_ids));
    assert!(second_ids.is_disjoint(&original));
    let after = snapshot(&source);
    for (path, contents) in &before {
        if path != Path::new("Configuration.xml") {
            assert_eq!(after.get(path), Some(contents), "{path:?}");
        }
    }
    for (id, name) in [(6, "PreviousCopy"), (7, "OrdersCopy")] {
        let at = format!("main:Document.{name}");
        let view = mcp.completed_tool_call(call_tool(id, "unica.view", json!({"at":at})));
        assert_eq!(view["ok"], true, "{view:#}");
        assert_eq!(view["data"]["at"], at, "{view:#}");
    }
    mcp.finish();
}

#[path = "document_copy_ordinary.rs"]
mod ordinary;

#[path = "catalog_copy.rs"]
mod catalog_copy;

#[path = "catalog_rename.rs"]
mod catalog_rename;
