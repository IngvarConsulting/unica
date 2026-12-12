use super::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const PLAN_ARGS: &str = r#"{"name":"Seed","formatVersion":"2.20"}"#;
const PARENT_LANGUAGE: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";

fn source_fixture(kind: &str, existing_root: bool) -> tempfile::TempDir {
    source_fixture_with_parent_format(kind, existing_root, "2.20")
}

fn source_fixture_with_parent_format(
    kind: &str,
    existing_root: bool,
    chosen_format: &str,
) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path();
    if existing_root {
        std::fs::create_dir(workspace.join("source")).unwrap();
    }
    let mut declaration = format!(
        "# Prepared by the project editor.\nformat: DESIGNER\nsource-set:\n  - name: seed\n    type: {kind}\n    path: source\n"
    );
    if kind == "EXTENSION" {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
        let native_2_20 =
            repo.join("../../tests/fixtures/formats/platform_xml/2.20/empty_configuration/src");
        let selected = match chosen_format {
            "2.20" => native_2_20.clone(),
            "2.22" => {
                repo.join("../../tests/fixtures/formats/platform_xml/2.22/empty_configuration/src")
            }
            _ => panic!("no source creation fixture for {chosen_format}"),
        };
        for (name, path, native) in [
            ("main", "main-base", native_2_20),
            ("chosen", "chosen-base", selected),
        ] {
            copy_tree(&native, &workspace.join(path));
            declaration.push_str(&format!(
                "  - name: {name}\n    type: CONFIGURATION\n    path: {path}\n"
            ));
        }
        let language = workspace.join("chosen-base/Languages/Русский.xml");
        let xml = std::fs::read_to_string(&language).unwrap();
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let old = doc
            .root_element()
            .first_element_child()
            .unwrap()
            .attribute("uuid")
            .unwrap();
        assert_ne!(old, PARENT_LANGUAGE);
        std::fs::write(language, xml.replacen(old, PARENT_LANGUAGE, 1)).unwrap();
    }
    std::fs::write(workspace.join("v8project.yaml"), declaration).unwrap();
    if kind != "CONFIGURATION" {
        std::fs::write(
            workspace.join("v8project.local.yaml"),
            "# local settings\n{}\n",
        )
        .unwrap();
    }
    root
}

fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    if !root.exists() {
        return BTreeMap::new();
    }
    let mut result = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            pending.extend(std::fs::read_dir(path).unwrap().map(|e| e.unwrap().path()));
        } else {
            result.insert(
                path.strip_prefix(root).unwrap().to_owned(),
                std::fs::read(path).unwrap(),
            );
        }
    }
    result
}

fn apply(mcp: &mut McpProcess, id: u64, args: Value) -> Value {
    mcp.completed_tool_call(call_tool(id, "unica.apply", args))
}

fn request(at: &str, op: &str, values: Value) -> Value {
    json!({"at":at,"ops":[{"op":op,"args":{"values":values}}]})
}

fn view(mcp: &mut McpProcess, id: u64, at: &str) -> Value {
    mcp.completed_tool_call(call_tool(id, "unica.view", json!({"at": at})))
}

#[test]
fn public_view_pages_all_declared_external_owners() {
    for (declaration, kind) in [
        ("EXTERNAL_DATA_PROCESSORS", "ExternalDataProcessor"),
        ("EXTERNAL_REPORTS", "ExternalReport"),
    ] {
        let directory = source_fixture(declaration, true);
        for (index, name) in ["Alpha", "Beta", "Gamma"].iter().enumerate() {
            let descriptor = format!(
                r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><{kind} uuid="10000000-0000-4000-8000-{index:012}"><Properties><Name>{name}</Name></Properties><ChildObjects/></{kind}></MetaDataObject>"#
            );
            std::fs::write(
                directory.path().join(format!("source/Export{index}.xml")),
                descriptor,
            )
            .unwrap();
        }
        let mut mcp = McpProcess::start(directory.path());
        initialize_body_mcp(&mut mcp);
        let at = format!("seed:{kind}");
        let mut arguments = json!({"at": at, "limit": 1});
        for (index, expected) in ["Alpha", "Beta", "Gamma"].iter().enumerate() {
            let result = mcp.completed_tool_call(call_tool(
                2 + index as u64,
                "unica.view",
                arguments.clone(),
            ));
            assert_eq!(result["ok"], true);
            let items = result["data"]["items"].as_array().unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0]["kind"], kind);
            assert_eq!(items[0]["title"], *expected);
            assert_eq!(items[0]["at"], format!("{at}.{expected}"));
            if index < 2 {
                assert_eq!(result["page"]["stoppedBy"], "limit");
                arguments["cursor"] = json!(result["cursor"].as_str().unwrap());
            } else {
                assert_eq!(result["page"]["stoppedBy"], "complete");
                assert!(result["cursor"].is_null());
            }
        }
        mcp.finish();
    }
}

// rule: INV.SOURCE.SOURCE-PATH-RESOLUTION
// rule: CTR.WIRE.PROVIDER-INDEPENDENT-SURFACE
#[test]
fn public_view_inspects_undeclared_directories_and_pages_every_owner() {
    let directory = source_fixture("CONFIGURATION", true);
    let workspace = directory.path();
    let incoming = workspace.join("incoming");
    let descriptor = |kind: &str, name: &str, purpose: &str| {
        format!(
            r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><{kind} uuid="10000000-0000-4000-8000-000000000001"><Properties><Name>{name}</Name>{purpose}</Properties><ChildObjects/></{kind}></MetaDataObject>"#
        )
    };
    std::fs::write(
        workspace.join("source/Configuration.xml"),
        descriptor("Configuration", "Declared", ""),
    )
    .unwrap();
    let mut cases = Vec::new();
    for (path, label, kind, names) in [
        ("one", "configuration", "Configuration", vec!["Base"]),
        ("two", "extension", "Configuration", vec!["Addon"]),
        (
            "three",
            "external_processor",
            "ExternalDataProcessor",
            vec!["Alpha"],
        ),
        (
            "four",
            "external_processor",
            "ExternalDataProcessor",
            vec!["Alpha", "Beta"],
        ),
        ("five", "external_report", "ExternalReport", vec!["First"]),
        (
            "six",
            "external_report",
            "ExternalReport",
            vec!["First", "Second"],
        ),
        ("seven", "mixed", "ExternalDataProcessor", vec!["Alpha"]),
        ("eight", "empty", "", vec![]),
        ("nine", "unsupported", "", vec![]),
    ] {
        let folder = incoming.join(path);
        std::fs::create_dir_all(&folder).unwrap();
        let mut objects = Vec::new();
        for (index, name) in names.into_iter().enumerate() {
            let file = if kind == "Configuration" {
                "Configuration.xml".to_owned()
            } else {
                format!("Export{index}.xml")
            };
            let purpose = if label == "extension" {
                "<ConfigurationExtensionPurpose>Customization</ConfigurationExtensionPurpose>"
            } else {
                ""
            };
            std::fs::write(folder.join(file), descriptor(kind, name, purpose)).unwrap();
            objects.push(json!({"kind":kind,"name":name}));
        }
        if label == "mixed" {
            std::fs::write(
                folder.join("Report.xml"),
                descriptor("ExternalReport", "First", ""),
            )
            .unwrap();
            objects.push(json!({"kind":"ExternalReport","name":"First"}));
        }
        if label == "unsupported" {
            std::fs::write(folder.join("sample.txt"), "sample").unwrap();
        }
        cases.push((format!("incoming/{path}"), label, objects));
    }
    let before = files(&incoming);
    let declared = files(&workspace.join("source"));
    let config = std::fs::read(workspace.join("v8project.yaml")).unwrap();
    let mut mcp = McpProcess::start(workspace);
    initialize_body_mcp(&mut mcp);
    let mut id = 2;
    for (path, label, objects) in cases {
        let resolved =
            mcp.completed_tool_call(call_tool(id, "unica.resolve", json!({"path":path})));
        id += 1;
        assert_eq!(resolved["ok"], true, "{label}");
        let at = resolved["data"]["at"].as_str().unwrap();
        let mut args = json!({"at":at,"limit":1});
        let mut observed = Vec::new();
        for _ in 0..objects.len().max(1) {
            let result = mcp.completed_tool_call(call_tool(id, "unica.view", args.clone()));
            id += 1;
            assert_eq!(result["ok"], true, "{label}");
            assert_eq!(result["data"]["kind"], label);
            assert_eq!(result["data"]["total"], objects.len());
            let rows = result["data"]["objects"].as_array().unwrap();
            assert_eq!(rows.len(), usize::from(!objects.is_empty()));
            observed.extend(rows.iter().cloned());
            if observed.len() == objects.len() {
                assert_eq!(result["page"]["stoppedBy"], "complete");
                assert!(result["cursor"].is_null());
                break;
            }
            assert_eq!(result["page"]["stoppedBy"], "limit");
            args = result["next"][0]["args"].clone();
            assert_eq!(args["at"], at);
            assert!(args.get("path").is_none());
            assert_eq!(args["cursor"], result["cursor"]);
        }
        assert_eq!(observed, objects);
    }
    let outside =
        mcp.completed_tool_call(call_tool(id, "unica.resolve", json!({"path":"../outside"})));
    assert_eq!(outside["ok"], false);
    assert!(files(&incoming) == before);
    assert!(files(&workspace.join("source")) == declared);
    assert!(std::fs::read(workspace.join("v8project.yaml")).unwrap() == config);
    mcp.finish();
}

#[test]
fn public_view_inspects_first_candidate() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("v8project.yaml"),
        "format: DESIGNER\nsource-set: []\n",
    )
    .unwrap();
    std::fs::create_dir(directory.path().join("incoming")).unwrap();
    let mut mcp = McpProcess::start(directory.path());
    initialize_body_mcp(&mut mcp);
    let resolved =
        mcp.completed_tool_call(call_tool(2, "unica.resolve", json!({"path":"incoming"})));
    assert_eq!(resolved["ok"], true);
    let at = resolved["data"]["at"].as_str().unwrap();
    let result = view(&mut mcp, 3, at);
    assert_eq!(result["data"]["kind"], "empty");
    mcp.finish();
}

fn workspace_state(mcp: &mut McpProcess, id: u64) -> Value {
    let result = mcp.completed_tool_call(call_tool(id, "unica.view", json!({})));
    assert_eq!(result["ok"], true, "{result:#}");
    result["data"]["sourceSets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|set| set["name"] == "seed")
        .unwrap()["sourceState"]
        .clone()
}

/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
/// rule: INV.SOURCE.MULTI-FORMAT-WORKSPACE
#[test]
fn public_source_creation_publishes_each_declared_root_and_replays_the_same_token() {
    for (kind, anchor, op, created, expected_files) in [
        (
            "CONFIGURATION",
            "Configuration",
            "configuration.create",
            "Configuration",
            3,
        ),
        (
            "EXTENSION",
            "Configuration",
            "extension.create",
            "Configuration",
            2,
        ),
        (
            "EXTERNAL_DATA_PROCESSORS",
            "ExternalDataProcessor",
            "external.create",
            "ExternalDataProcessor.Seed",
            1,
        ),
        (
            "EXTERNAL_REPORTS",
            "ExternalReport",
            "external.create",
            "ExternalReport.Seed",
            1,
        ),
    ] {
        let directory = source_fixture(kind, true);
        let root = directory.path();
        let config = std::fs::read(root.join("v8project.yaml")).unwrap();
        let local = std::fs::read(root.join("v8project.local.yaml")).ok();
        let parent_before = files(&root.join("chosen-base"));
        let mut mcp = McpProcess::start(root);
        initialize_body_mcp(&mut mcp);
        assert_eq!(workspace_state(&mut mcp, 2), "declared");
        let at = format!("seed:{anchor}");
        let declared = view(&mut mcp, 3, &at);
        assert_eq!(declared["ok"], true, "{declared:#}");
        assert_eq!(declared["data"]["props"]["state"], "declared");
        let expected_can = if kind == "EXTENSION" {
            json!([{"op":op,"args":"values"},{"op":"extension.import","args":"values"}])
        } else {
            json!([{"op":op,"args":"values"}])
        };
        assert_eq!(declared["data"]["can"], expected_can);
        let contract = view(&mut mcp, 4, &format!("{at}.Can.{op}"));
        assert_eq!(contract["ok"], true, "{contract:#}");
        assert_eq!(contract["data"]["props"]["op"], op);
        let values = if kind == "EXTENSION" {
            json!({"name":"Seed", "parent":"chosen:Configuration", "namePrefix":"Try_", "purpose":"AddOn"})
        } else {
            serde_json::from_str(PLAN_ARGS).unwrap()
        };
        let preview = apply(&mut mcp, 5, request(&at, op, values));
        assert_eq!(preview["data"]["mode"], "preview", "{preview:#}");
        assert!(files(&root.join("source")).is_empty());
        let token = json!({"executionToken":preview["data"]["executionToken"]});
        let diff = mcp.completed_tool_call(call_tool(6, "unica.diff", token.clone()));
        assert_eq!(diff["ok"], true, "{diff:#}");
        assert!(files(&root.join("source")).is_empty());
        let published = apply(&mut mcp, 7, token.clone());
        assert_eq!(published["data"]["mode"], "published", "{published:#}");
        let address = format!("seed:{created}");
        assert_eq!(published["changed"][0]["at"], address);
        assert_eq!(published["changed"][0]["event"], "MetadataChanged");
        let bytes = files(&root.join("source"));
        assert_eq!(bytes.len(), expected_files, "{kind}: {bytes:?}");
        if kind == "EXTENSION" {
            let config = std::str::from_utf8(&bytes[Path::new("Configuration.xml")]).unwrap();
            assert!(config.contains("<NamePrefix>Try_</NamePrefix>"));
            assert!(config
                .contains("<ConfigurationExtensionPurpose>AddOn</ConfigurationExtensionPurpose>"));
            let language = std::str::from_utf8(&bytes[Path::new("Languages/Русский.xml")]).unwrap();
            assert!(language.contains(&format!(
                "<ExtendedConfigurationObject>{PARENT_LANGUAGE}</ExtendedConfigurationObject>"
            )));
            assert!(!language.contains(&format!("uuid=\"{PARENT_LANGUAGE}\"")));
        }
        assert_eq!(workspace_state(&mut mcp, 8), "supported");
        let opened = view(&mut mcp, 9, &address);
        assert_eq!(opened["ok"], true, "{opened:#}");
        let replay = apply(&mut mcp, 10, token);
        for field in ["ok", "rev", "data", "changed"] {
            assert_eq!(replay[field], published[field], "{replay:#}");
        }
        assert_eq!(files(&root.join("source")), bytes);
        assert_eq!(std::fs::read(root.join("v8project.yaml")).unwrap(), config);
        assert_eq!(std::fs::read(root.join("v8project.local.yaml")).ok(), local);
        assert_eq!(files(&root.join("chosen-base")), parent_before);
        let verify = mcp.completed_tool_call(call_tool(11, "unica.check", json!({})));
        assert_eq!(verify["ok"], true, "{verify:#}");
        assert_eq!(verify["data"]["discoveredReady"], true, "{verify:#}");
        mcp.finish();
    }
}

/// rule: INV.SOURCE.WRITABLE-PROFILE
#[test]
fn public_extension_creation_uses_the_selected_parent_format() {
    let directory = source_fixture_with_parent_format("EXTENSION", true, "2.22");
    let root = directory.path();
    let base_xml = root.join("chosen-base/Configuration.xml");
    let base_text = std::fs::read_to_string(&base_xml).unwrap();
    std::fs::write(
        &base_xml,
        base_text
            .replace(
                "<CompatibilityMode>Version8_3_27</CompatibilityMode>",
                "<CompatibilityMode>Version8_5_1</CompatibilityMode>",
            )
            .replace("TaxiEnableVersion8_2", "TaxiEnableVersion8_5"),
    )
    .unwrap();
    let base = files(&root.join("chosen-base"));
    let other_base = files(&root.join("main-base"));
    let config = std::fs::read(root.join("v8project.yaml")).unwrap();
    let local = std::fs::read(root.join("v8project.local.yaml")).unwrap();
    let mut mcp = McpProcess::start(root);
    initialize_body_mcp(&mut mcp);

    let at = "seed:Configuration";
    let plan = apply(
        &mut mcp,
        2,
        request(
            at,
            "extension.create",
            json!({"name":"Seed", "parent":"chosen:Configuration"}),
        ),
    );
    assert_eq!(plan["data"]["mode"], "preview", "{plan:#}");
    assert!(files(&root.join("source")).is_empty());
    let token = json!({"executionToken": plan["data"]["executionToken"]});
    let published = apply(&mut mcp, 3, token.clone());
    assert_eq!(published["data"]["mode"], "published", "{published:#}");
    assert_eq!(published["changed"][0]["at"], at);
    let created = files(&root.join("source"));
    assert_eq!(created.len(), 2);
    for path in ["Configuration.xml", "Languages/Русский.xml"] {
        let xml = std::str::from_utf8(&created[Path::new(path)]).unwrap();
        let descriptor = roxmltree::Document::parse(xml).unwrap();
        assert_eq!(descriptor.root_element().attribute("version"), Some("2.22"));
        assert!(xml.contains("<ActionOnConfigurationObjectMissing>Auto"));
    }
    let descriptor = std::str::from_utf8(&created[Path::new("Configuration.xml")]).unwrap();
    assert!(descriptor.contains(
        "<ConfigurationExtensionCompatibilityMode>Version8_5_1</ConfigurationExtensionCompatibilityMode>"
    ));
    assert!(descriptor
        .contains("<InterfaceCompatibilityMode>TaxiEnableVersion8_5</InterfaceCompatibilityMode>"));
    let language = std::str::from_utf8(&created[Path::new("Languages/Русский.xml")]).unwrap();
    assert!(language.contains(&format!(
        "<ExtendedConfigurationObject>{PARENT_LANGUAGE}</ExtendedConfigurationObject>"
    )));
    assert_eq!(workspace_state(&mut mcp, 4), "supported");
    let verify = mcp.completed_tool_call(call_tool(5, "unica.check", json!({"at": at})));
    assert_eq!(verify["ok"], true, "{verify:#}");
    let replay = apply(&mut mcp, 6, token);
    for field in ["ok", "rev", "data", "changed"] {
        assert_eq!(replay[field], published[field], "{replay:#}");
    }
    assert_eq!(files(&root.join("source")), created);

    assert_eq!(files(&root.join("chosen-base")), base);
    assert_eq!(files(&root.join("main-base")), other_base);
    assert_eq!(std::fs::read(root.join("v8project.yaml")).unwrap(), config);
    assert_eq!(
        std::fs::read(root.join("v8project.local.yaml")).unwrap(),
        local
    );
    mcp.finish();
}

/// rule: INV.SOURCE.MUTATION-PREVIEW-VALIDATION
#[test]
fn public_source_creation_refuses_occupied_absent_and_invalid_targets_before_writing() {
    for (existing, occupied, values, code) in [
        (false, false, PLAN_ARGS, "invalid_source"),
        (true, true, PLAN_ARGS, "invalid_state"),
        (
            true,
            false,
            r#"{"name":"Seed","formatVersion":"2.22"}"#,
            "bad_value",
        ),
    ] {
        let directory = source_fixture("CONFIGURATION", existing);
        let root = directory.path();
        if occupied {
            std::fs::write(root.join("source/notes.txt"), "user text").unwrap();
        }
        let before = files(&root.join("source"));
        let mut mcp = McpProcess::start(root);
        initialize_body_mcp(&mut mcp);
        let result = apply(
            &mut mcp,
            2,
            request(
                "seed:Configuration",
                "configuration.create",
                serde_json::from_str(values).unwrap(),
            ),
        );
        assert_eq!(result["ok"], false, "{result:#}");
        assert_eq!(result["diagnostics"][0]["code"], code, "{result:#}");
        assert!(result["data"].get("executionToken").is_none());
        assert_eq!(root.join("source").exists(), existing);
        assert_eq!(files(&root.join("source")), before);
        mcp.finish();
    }
}

#[test]
fn public_source_creation_refuses_invalid_form_names_and_preserves_an_occupied_root() {
    let directory = source_fixture("EXTERNAL_DATA_PROCESSORS", true);
    let root = directory.path();
    let target = root.join("source");
    let at = "seed:ExternalDataProcessor";
    let with_form = |form_name: Value| {
        let mut values: Value = serde_json::from_str(PLAN_ARGS).unwrap();
        values["formName"] = form_name;
        request(at, "external.create", values)
    };
    let mut mcp = McpProcess::start(root);
    initialize_body_mcp(&mut mcp);
    for (id, name) in [
        (2, json!("")),
        (3, json!("../Main")),
        (4, json!("cOm2")),
        (5, json!(null)),
        (6, json!("Main")),
    ] {
        let result = apply(&mut mcp, id, with_form(name));
        assert_eq!(result["diagnostics"][0]["code"], "bad_value", "{result:#}");
        assert_eq!(result["at"], "ops[0].args.values.formName", "{result:#}");
        assert!(result["data"].get("executionToken").is_none());
        assert!(files(&target).is_empty());
    }
    std::fs::write(target.join("keep.txt"), b"user file").unwrap();
    let before = files(&target);
    let result = apply(
        &mut mcp,
        7,
        request(
            at,
            "external.create",
            serde_json::from_str(PLAN_ARGS).unwrap(),
        ),
    );
    assert_eq!(
        result["diagnostics"][0]["code"], "invalid_state",
        "{result:#}"
    );
    assert!(result["data"].get("executionToken").is_none());
    assert_eq!(files(&target), before);
    mcp.finish();
}

fn form_request(at: &str, name: &str, purpose: &str) -> Value {
    json!({"at": at, "ops": [{"op": "form.add", "args": {
        "items": [{"name": name, "type": purpose}]
    }}]})
}

fn preview_token(result: &Value) -> Value {
    assert_eq!(result["data"]["mode"], "preview", "{result:#}");
    let token = &result["data"]["executionToken"];
    assert!(token.is_string(), "{result:#}");
    json!({"executionToken": token})
}

/// rule: INV.SOURCE.MUTATION-PREVIEW-VALIDATION
/// rule: INV.WIRE.V13-CAN-DICTIONARY
#[test]
fn public_external_form_add_uses_its_own_plan_after_blank_creation() {
    for (kind, tag) in [
        ("EXTERNAL_DATA_PROCESSORS", "ExternalDataProcessor"),
        ("EXTERNAL_REPORTS", "ExternalReport"),
    ] {
        let directory = source_fixture(kind, true);
        let root = directory.path();
        let target = root.join("source");
        let project = std::fs::read(root.join("v8project.yaml")).unwrap();
        let local = std::fs::read(root.join("v8project.local.yaml")).unwrap();
        let mut mcp = McpProcess::start(root);
        initialize_body_mcp(&mut mcp);
        let at = format!("seed:{tag}");
        let old = apply(
            &mut mcp,
            2,
            request(
                &at,
                "external.create",
                json!({"name":"Seed","formatVersion":"2.20","formName":"Main"}),
            ),
        );
        assert_eq!(old["diagnostics"][0]["code"], "bad_value", "{old:#}");
        assert_eq!(old["at"], "ops[0].args.values.formName", "{old:#}");
        assert!(files(&target).is_empty());
        let blank = apply(
            &mut mcp,
            3,
            request(
                &at,
                "external.create",
                serde_json::from_str(PLAN_ARGS).unwrap(),
            ),
        );
        let created = apply(&mut mcp, 4, preview_token(&blank));
        assert_eq!(created["data"]["mode"], "published", "{created:#}");
        let before = files(&target);
        assert_eq!(before.len(), 1);
        let at = format!("{at}.Seed");
        let node = view(&mut mcp, 5, &at);
        assert_eq!(
            node["data"]["can"],
            json!([{"op":"props.set","args":"values"},{"op":"attribute.add","args":"items"},{"op":"tabularSection.add","args":"items"},{"op":"form.add","args":"items"},{"op":"form.set","args":"values"},{"op":"template.add","args":"items"}]),
            "{node:#}"
        );
        let can = view(&mut mcp, 6, &format!("{at}.Can.form.add"));
        assert_eq!(can["data"]["props"]["op"], "form.add", "{can:#}");
        assert_eq!(
            can["data"]["props"]["contract"]["argsSchema"]["properties"]["items"]["items"]
                ["properties"]["type"]["enum"],
            json!(["ObjectForm"]),
            "{can:#}",
        );
        let plan = apply(&mut mcp, 7, form_request(&at, "Main", "ObjectForm"));
        let token = preview_token(&plan);
        assert_eq!(files(&target), before);
        let published = apply(&mut mcp, 8, token.clone());
        assert_eq!(published["data"]["mode"], "published", "{published:#}");
        let after = files(&target);
        assert_eq!(after.len(), 4, "{after:?}");
        let owner = std::str::from_utf8(&after[Path::new("Seed.xml")]).unwrap();
        assert!(owner.contains(&format!("<DefaultForm>{tag}.Seed.Form.Main</DefaultForm>")));
        assert!(owner.contains("<Form>Main</Form>"));
        let owner_before = std::str::from_utf8(&before[Path::new("Seed.xml")]).unwrap();
        let expected = owner_before
            .replace(
                "<DefaultForm/>",
                &format!("<DefaultForm>{tag}.Seed.Form.Main</DefaultForm>"),
            )
            .replace(
                "<ChildObjects/>",
                "<ChildObjects>\r\n\t\t\t<Form>Main</Form>\r\n\t\t</ChildObjects>",
            );
        assert_eq!(owner, expected);
        let body = std::str::from_utf8(&after[Path::new("Seed/Forms/Main/Ext/Form.xml")]).unwrap();
        assert!(body.contains(&format!("cfg:{tag}Object.Seed")), "{body}");
        let form = format!("{at}.Form.Main");
        let opened = view(&mut mcp, 9, &form);
        assert_eq!(opened["ok"], true, "{opened:#}");
        let check = mcp.completed_tool_call(call_tool(10, "unica.check", json!({"at":form})));
        assert_eq!(check["data"]["status"], "passed", "{check:#}");
        let replay = apply(&mut mcp, 11, token);
        for key in ["ok", "rev", "data", "changed"] {
            assert_eq!(published[key], replay[key], "{replay:#}");
        }
        assert_eq!(files(&target), after);
        assert_eq!(std::fs::read(root.join("v8project.yaml")).unwrap(), project);
        assert_eq!(
            std::fs::read(root.join("v8project.local.yaml")).unwrap(),
            local
        );
        mcp.finish();
    }
}

/// rule: INV.SOURCE.EXTERNAL-ARTIFACT-WRITE
/// rule: INV.SOURCE.EXTERNAL-ARTIFACT-ROOTS
/// rule: INV.SOURCE.BOUND-PREIMAGES
#[test]
fn public_external_form_add_retains_the_alias_owner_and_its_neighbors() {
    let directory = source_fixture("EXTERNAL_DATA_PROCESSORS", true);
    let root = directory.path();
    let target = root.join("source");
    let native = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/formats/platform_xml/2.20/external_artifacts/epf");
    let owner = std::fs::read(native.join("SyntheticProcessor.xml")).unwrap();
    std::fs::write(target.join("alias.xml"), &owner).unwrap();
    copy_tree(&native.join("SyntheticProcessor"), &target.join("alias"));
    let original = std::str::from_utf8(&owner).unwrap();
    let neighbor = original.replace("SyntheticProcessor", "Neighbor");
    let neighbor_path = target.join("neighbor.xml");
    std::fs::write(&neighbor_path, &neighbor).unwrap();
    let at = "seed:ExternalDataProcessor.SyntheticProcessor";
    let request = form_request(at, "NewForm", "ObjectForm");
    let mut mcp = McpProcess::start(root);
    initialize_body_mcp(&mut mcp);
    let preview = apply(&mut mcp, 2, request.clone());
    let token = preview_token(&preview);
    // This leaves the directory membership and the target's preimage intact.
    std::fs::write(&neighbor_path, original).unwrap();
    let before = files(&target);
    let refused = apply(&mut mcp, 3, token);
    assert!(!refused["ok"].as_bool().unwrap(), "{refused:#}");
    assert_eq!(files(&target), before);
    assert_eq!(std::fs::read(target.join("alias.xml")).unwrap(), owner);
    let duplicate = view(&mut mcp, 4, &format!("{at}.Can.form.add"));
    assert_eq!(duplicate["ok"], false, "{duplicate:#}");
    std::fs::write(&neighbor_path, &neighbor).unwrap();
    let preview = apply(&mut mcp, 5, request.clone());
    let token = preview_token(&preview);
    let third = target.join("third.xml");
    std::fs::write(&third, original.replace("SyntheticProcessor", "Third")).unwrap();
    let before = files(&target);
    let refused = apply(&mut mcp, 6, token);
    assert!(!refused["ok"].as_bool().unwrap(), "{refused:#}");
    assert_eq!(files(&target), before);
    let preview = apply(&mut mcp, 7, request);
    let published = apply(&mut mcp, 8, preview_token(&preview));
    assert_eq!(published["data"]["mode"], "published", "{published:#}");
    let after = files(&target);
    assert_eq!(after.len(), before.len() + 3);
    let actual_changes: std::collections::BTreeSet<_> = after
        .iter()
        .filter(|(path, bytes)| before.get(*path) != Some(*bytes))
        .map(|(path, _)| {
            path.to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/")
        })
        .collect();
    let previewed_changes: std::collections::BTreeSet<_> = preview["data"]["changedFiles"]
        .as_array()
        .expect("planned source files")
        .iter()
        .map(|path| {
            assert_eq!(path["pathEncoding"], "utf8");
            path["path"]
                .as_str()
                .expect("relative file name")
                .to_owned()
        })
        .collect();
    assert_eq!(previewed_changes, actual_changes);

    for (path, bytes) in &before {
        if path != Path::new("alias.xml") {
            assert_eq!(&after[path], bytes, "{}", path.display());
        }
    }
    let edited = std::str::from_utf8(&after[Path::new("alias.xml")]).unwrap();
    assert!(edited
        .contains("<DefaultForm>ExternalDataProcessor.SyntheticProcessor.Form.Main</DefaultForm>"));
    assert!(edited.contains("<Form>NewForm</Form>"));
    assert!(after.contains_key(Path::new("alias/Forms/NewForm/Ext/Form.xml")));
    assert!(!target.join("SyntheticProcessor.xml").exists());
    assert!(!target.join("SyntheticProcessor").exists());
    let opened = view(&mut mcp, 9, &format!("{at}.Form.NewForm"));
    assert_eq!(opened["ok"], true, "{opened:#}");
    mcp.finish();
}

const EXTERNAL_ATTRIBUTE_CASES: [(&str, &str, &str, &str); 2] = [
    (
        "EXTERNAL_DATA_PROCESSORS",
        "ExternalDataProcessor",
        "epf",
        "SyntheticProcessor",
    ),
    (
        "EXTERNAL_REPORTS",
        "ExternalReport",
        "erf",
        "SyntheticReport",
    ),
];

fn external_attribute_fixture(
    kind: &str,
    extension: &str,
    name: &str,
) -> (tempfile::TempDir, String) {
    let directory = source_fixture(kind, true);
    let target = directory.path().join("source");
    let native = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/formats/platform_xml/2.20/external_artifacts")
        .join(extension);
    let descriptor = std::fs::read_to_string(native.join(format!("{name}.xml"))).unwrap();
    std::fs::write(target.join("alias.xml"), &descriptor).unwrap();
    copy_tree(&native.join(name), &target.join("alias"));
    let neighbor = target.join("neighbor.xml");
    let neighbor_xml = descriptor.replace(name, "Neighbor");
    std::fs::write(&neighbor, &neighbor_xml).unwrap();
    (directory, descriptor)
}

/// rule: INV.SOURCE.EXTERNAL-ARTIFACT-WRITE
#[test]
fn public_external_members_refuse_ambiguous_descriptors_without_writes() {
    for (kind, tag, extension, name) in EXTERNAL_ATTRIBUTE_CASES {
        for (member, marker, duplicate, target, op) in [
            ("Attribute", "<Attribute uuid=", "<Properties><Name>Other</Name><Name>Flag</Name></Properties>", ".Attribute.Flag", "attribute.remove"),
            ("TabularSection", "<TabularSection uuid=", "<Properties><Name>Other</Name></Properties><Properties><Name>Lines</Name></Properties>", ".TabularSection.Lines.Attribute.Item", "attribute.remove"),
        ] {
            let (directory, descriptor) = external_attribute_fixture(kind, extension, name);
            let root = directory.path().join("source");
            let bad = format!("<{member} uuid=\"323e4567-e89b-42d3-a456-426614174000\">{duplicate}</{member}>");
            let xml = descriptor.replacen(marker, &format!("{bad}{marker}"), 1);
            assert_ne!(xml, descriptor);
            std::fs::write(root.join("alias.xml"), xml).unwrap();
            let original = files(&root);
            let mut mcp = McpProcess::start(directory.path());
            initialize_body_mcp(&mut mcp);
            let at = format!("seed:{tag}.{name}{target}");
            let refused = apply(&mut mcp, 2, json!({"at":at,"ops":[{"op":op,"args":{}}]}));
            assert_eq!(refused["ok"], false, "{refused:#}");
            assert!(refused["data"].get("executionToken").is_none());
            assert_eq!(files(&root), original);
            mcp.finish();
        }
    }
}

/// rule: INV.SOURCE.EXTERNAL-ARTIFACT-WRITE
#[test]
fn public_external_apply_cannot_redirect_an_operation_to_a_second_named_artifact() {
    for (kind, tag, extension, name) in EXTERNAL_ATTRIBUTE_CASES {
        let (directory, _) = external_attribute_fixture(kind, extension, name);
        let root = directory.path().join("source");
        copy_tree(&root.join("alias"), &root.join("neighbor"));
        let at = format!("seed:{tag}.{name}");
        let mut mcp = McpProcess::start(directory.path());
        initialize_body_mcp(&mut mcp);
        let original = files(&root);
        let mut ops = Vec::new();
        for (i, owner) in [at.as_str(), &format!("seed:{tag}.Neighbor")]
            .into_iter()
            .enumerate()
        {
            let leaf = format!("{owner}.Attribute.Flag");
            let op = json!({"op":"attribute.set","args":{"at":leaf,"values":{"comment":"Edited"}}});
            let standalone = apply(&mut mcp, 2 + i as u64, json!({"at":owner,"ops":[op]}));
            preview_token(&standalone);
            ops.push(op);
        }
        let refused = apply(&mut mcp, 4, json!({"at":at,"ops":ops}));
        assert_eq!(refused["ok"], false, "{refused:#}");
        assert!(
            refused.to_string().contains("ops[1].args.at"),
            "{refused:#}"
        );
        assert_eq!(files(&root), original);
        mcp.finish();
    }
}

/// rule: INV.SOURCE.EXTERNAL-ARTIFACT-WRITE
/// rule: INV.SOURCE.BOUND-PREIMAGES
/// rule: INV.WIRE.V13-CAN-DICTIONARY
#[test]
fn public_external_tabular_sections_and_attributes_follow_the_same_saved_plan() {
    for (kind, tag, extension, name) in EXTERNAL_ATTRIBUTE_CASES {
        let (directory, _) = external_attribute_fixture(kind, extension, name);
        let root = directory.path().join("source");
        let at = format!("seed:{tag}.{name}");
        let mut mcp = McpProcess::start(directory.path());
        initialize_body_mcp(&mut mcp);
        let section = ".TabularSection.NewLines";
        let column = ".TabularSection.NewLines.Attribute.NewColumn";
        let renamed = ".TabularSection.RenamedLines";
        let renamed_column = ".TabularSection.RenamedLines.Attribute.Updated";
        let cases = [
            (
                "tabularSection.add",
                "",
                json!({"items":[{"name":"NewLines","attributes":[{"name":"FirstColumn"}]}]}),
                "<Name>FirstColumn</Name>",
                true,
            ),
            (
                "attribute.add",
                section,
                json!({"items":[{"name":"NewColumn"}]}),
                "<Name>NewColumn</Name>",
                true,
            ),
            (
                "attribute.set",
                column,
                json!({"values":{"newName":"Updated","comment":"Changed column"}}),
                "<Comment>Changed column</Comment>",
                true,
            ),
            (
                "tabularSection.set",
                section,
                json!({"values":{"newName":"RenamedLines"}}),
                ".RenamedLines\" category=\"TabularSectionRow\"",
                true,
            ),
            (
                "attribute.remove",
                renamed_column,
                json!({}),
                "<Name>Updated</Name>",
                false,
            ),
            (
                "tabularSection.remove",
                renamed,
                json!({}),
                "<Name>RenamedLines</Name>",
                false,
            ),
            (
                "attribute.remove",
                ".Attribute.Flag",
                json!({}),
                "<Name>Flag</Name>",
                false,
            ),
        ];
        for (i, (op, tail, args, marker, present)) in cases.into_iter().enumerate() {
            let id = 2 + 5 * i as u64;
            let target = format!("{at}{tail}");
            let can = view(&mut mcp, id, &format!("{target}.Can.{op}"));
            assert_eq!(can["data"]["props"]["op"], op, "{can:#}");
            if op == "tabularSection.add" {
                let schema = &can["data"]["props"]["contract"]["argsSchema"]["properties"]["items"]
                    ["items"]["properties"]["attributes"]["items"]["properties"];
                assert!(
                    schema["type"].is_object() && schema.get("indexing").is_none(),
                    "{schema:#}"
                );
                let invalid = json!({"at":target,"ops":[{"op":op,"args":{"items":[{"name":"Bad","attributes":[{"name":"Column","indexing":"Index"}]}]}}]});
                let before = files(&root);
                assert_eq!(apply(&mut mcp, id + 1, invalid)["ok"], false);
                assert_eq!(files(&root), before);
            }
            let before = files(&root);
            let preview = apply(
                &mut mcp,
                id + 2,
                json!({"at":target,"ops":[{"op":op,"args":args}]}),
            );
            let token = preview_token(&preview);
            assert_eq!(
                preview["data"]["changedFiles"],
                json!([{"pathEncoding":"utf8","path":"alias.xml"}])
            );
            assert_eq!(files(&root), before);
            let published = apply(&mut mcp, id + 3, token);
            assert_eq!(published["data"]["mode"], "published", "{published:#}");
            let mut after = files(&root);
            let path = Path::new("alias.xml");
            let bytes = after.insert(path.to_owned(), before[path].clone()).unwrap();
            let xml = std::str::from_utf8(&bytes).unwrap();
            assert_eq!(xml.contains(marker), present, "{op}: {marker}");
            if op == "tabularSection.add" {
                let prefix = if extension == "epf" {
                    "DataProcessor"
                } else {
                    "Report"
                };
                assert!(xml.contains(&format!("name=\"{prefix}TabularSection.{name}.NewLines\"")));
                assert!(xml.contains(&format!(
                    "name=\"{prefix}TabularSectionRow.{name}.NewLines\""
                )));

                let new_section = xml.split_once("<Name>NewLines</Name>").unwrap().1;
                let first_column = new_section
                    .split_once("<Name>FirstColumn</Name>")
                    .unwrap()
                    .1;
                let column_type = first_column.split_once("</Type>").unwrap().0;
                assert!(column_type.contains("<v8:Length>0</v8:Length>"));
                assert!(column_type.contains("<v8:AllowedLength>Variable</v8:AllowedLength>"));
            }
            assert_eq!(after, before, "{op} changed a second file");
        }
        mcp.finish();
    }
}

/// rule: INV.SOURCE.EXTERNAL-ARTIFACT-WRITE
/// rule: INV.SOURCE.EXTERNAL-ARTIFACT-ROOTS
/// rule: INV.SOURCE.BOUND-PREIMAGES
/// rule: INV.WIRE.V13-CAN-DICTIONARY
#[test]
fn public_external_attribute_set_preserves_sibling_artifacts_and_other_fields() {
    for (kind, tag, extension, name) in EXTERNAL_ATTRIBUTE_CASES {
        let (directory, descriptor) = external_attribute_fixture(kind, extension, name);
        let target = directory.path().join("source");
        let original = files(&target);
        let at = format!("seed:{tag}.{name}.Attribute.TextValue");
        let mut mcp = McpProcess::start(directory.path());
        initialize_body_mcp(&mut mcp);
        let can = view(&mut mcp, 2, &format!("{at}.Can.attribute.set"));
        assert_eq!(can["data"]["props"]["op"], "attribute.set", "{can:#}");
        let fields =
            &can["data"]["props"]["contract"]["argsSchema"]["properties"]["values"]["properties"];
        assert!(fields.get("synonym").is_some());
        assert!(fields.get("indexing").is_none());
        let refused = apply(
            &mut mcp,
            3,
            request(&at, "attribute.set", json!({"indexing":"Index"})),
        );
        assert_eq!(refused["ok"], false, "{refused:#}");
        let values = json!({"synonym":"ru = 'Новое значение'"});
        for (id, refused_at) in [
            (
                8,
                format!("seed:{tag}.{name}.TabularSection.Lines.Attribute"),
            ),
            (10, format!("seed:Catalog.{name}.Attribute.TextValue")),
        ] {
            let can = view(&mut mcp, id, &format!("{refused_at}.Can.attribute.set"));
            assert_eq!(can["ok"], false, "{can:#}");
            let refused = apply(
                &mut mcp,
                id + 1,
                request(&refused_at, "attribute.set", values.clone()),
            );
            assert_eq!(refused["ok"], false, "{refused:#}");
        }
        let preview = apply(&mut mcp, 4, request(&at, "attribute.set", values.clone()));
        let token = preview_token(&preview);
        assert_eq!(files(&target), original);
        let published = apply(&mut mcp, 5, token);
        assert_eq!(published["data"]["mode"], "published", "{published:#}");
        let mut expected = original;
        let edited = descriptor.replacen(
            "<v8:content>Текст</v8:content>",
            "<v8:content>Новое значение</v8:content>",
            1,
        );
        assert_ne!(edited, descriptor);
        expected.insert(PathBuf::from("alias.xml"), edited.into_bytes());
        assert_eq!(files(&target), expected);
        // Comments and nested markup can spell the same tags as the edited properties.
        let leaf = "<Name>TextValue</Name>";
        let start = descriptor[..descriptor.find(leaf).unwrap()]
            .rfind("<Properties>")
            .unwrap();
        let mut annotated = descriptor.clone();
        let decoy =
            "<!-- <Properties><Name>Keep</Name><Comment>Keep</Comment><Synonym/></Properties> -->";
        annotated.insert_str(start, decoy);
        let first_name = annotated.find(leaf).unwrap();
        let inner = "<!-- <Name>Comment</Name><Comment>Comment</Comment><Synonym/> -->";
        annotated.insert_str(first_name, inner);
        std::fs::write(target.join("alias.xml"), &annotated).unwrap();
        let before = files(&target);
        let changed_fields =
            json!({"newName":"ChangedValue","comment":"Marker","synonym":"ru = 'Новое значение'"});
        let preview = apply(&mut mcp, 12, request(&at, "attribute.set", changed_fields));
        let token = preview_token(&preview);
        assert_eq!(files(&target), before);
        let published = apply(&mut mcp, 13, token);
        assert_eq!(published["ok"], true, "{published:#}");
        let (head, member) = annotated.split_at(annotated.find(leaf).unwrap());
        let member = member
            .replacen(leaf, "<Name>ChangedValue</Name>", 1)
            .replacen("<Comment/>", "<Comment>Marker</Comment>", 1)
            .replacen(
                "<v8:content>Текст</v8:content>",
                "<v8:content>Новое значение</v8:content>",
                1,
            );
        assert_eq!(
            std::fs::read_to_string(target.join("alias.xml")).unwrap(),
            format!("{head}{member}")
        );
        std::fs::write(target.join("alias.xml"), &descriptor).unwrap();
        let neighbor = target.join("neighbor.xml");
        std::fs::write(
            &neighbor,
            descriptor
                .replace(name, "Neighbor")
                .replace("version=\"2.20\"", "version=\"2.21\""),
        )
        .unwrap();
        let mixed = files(&target);
        assert_eq!(
            view(&mut mcp, 6, &format!("{at}.Can.attribute.set"))["ok"],
            false
        );
        assert_eq!(
            apply(&mut mcp, 7, request(&at, "attribute.set", values))["ok"],
            false
        );
        assert_eq!(files(&target), mixed);
        mcp.finish();
    }
}

/// rule: INV.SOURCE.EXTERNAL-ARTIFACT-WRITE
/// rule: INV.SOURCE.EXTERNAL-ARTIFACT-ROOTS
/// rule: INV.SOURCE.BOUND-PREIMAGES
/// rule: INV.WIRE.V13-CAN-DICTIONARY
#[test]
fn public_external_attribute_add_edits_only_the_descriptor_of_the_named_owner() {
    for (kind, tag, extension, name) in EXTERNAL_ATTRIBUTE_CASES {
        let (directory, descriptor) = external_attribute_fixture(kind, extension, name);
        let root = directory.path();
        let target = root.join("source");
        let neighbor = target.join("neighbor.xml");
        let neighbor_xml = descriptor.replace(name, "Neighbor");
        let original = files(&target);
        let at = format!("seed:{tag}.{name}");
        let mut mcp = McpProcess::start(root);
        initialize_body_mcp(&mut mcp);

        let can = view(&mut mcp, 2, &format!("{at}.Can.attribute.add"));
        assert_eq!(can["data"]["props"]["op"], "attribute.add", "{can:#}");
        assert!(
            can["data"]["props"]["contract"]["target"]
                .as_str()
                .is_some_and(
                    |target| target.contains("ExternalDataProcessor or ExternalReport root")
                ),
            "{can:#}"
        );
        let request = json!({"at":at,"ops":[{"op":"attribute.add","args":{"items":[{
            "name":"Witness","type":{"variants":[{"kind":"string","length":20,"allowedLength":"variable"}]}
        }]}}]});
        assert!(
            can["data"]["props"]["contract"]["argsSchema"]["properties"]["items"]["items"]
                ["properties"]
                .get("indexing")
                .is_none(),
            "{can:#}"
        );
        let mut indexed = request.clone();
        indexed["ops"][0]["args"]["items"][0]["indexing"] = json!("Index");
        let refused = apply(&mut mcp, 20, indexed);
        assert_eq!(
            refused["diagnostics"][0]["code"], "bad_value",
            "{refused:#}"
        );
        assert!(
            refused["data"].get("executionToken").is_none(),
            "{refused:#}"
        );
        assert_eq!(files(&target), original);
        let preview = apply(&mut mcp, 3, request.clone());
        let token = preview_token(&preview);
        assert_eq!(files(&target), original);
        std::fs::write(&neighbor, &descriptor).unwrap();
        let changed_inventory = files(&target);
        let stale = apply(&mut mcp, 4, token);
        assert_eq!(stale["ok"], false, "{stale:#}");
        assert_eq!(files(&target), changed_inventory);

        std::fs::write(
            &neighbor,
            neighbor_xml.replace("version=\"2.20\"", "version=\"2.21\""),
        )
        .unwrap();
        let mixed_inventory = files(&target);
        let mixed_can = view(&mut mcp, 5, &format!("{at}.Can.attribute.add"));
        assert_eq!(mixed_can["ok"], false, "{mixed_can:#}");
        let mixed_apply = apply(&mut mcp, 6, request.clone());
        assert_eq!(mixed_apply["ok"], false, "{mixed_apply:#}");
        assert_eq!(files(&target), mixed_inventory);

        std::fs::write(&neighbor, neighbor_xml).unwrap();
        let preview = apply(&mut mcp, 7, request.clone());
        let published = apply(&mut mcp, 8, preview_token(&preview));
        assert_eq!(published["data"]["mode"], "published", "{published:#}");
        let mut after = files(&target);
        let edited = after.remove(Path::new("alias.xml")).unwrap();
        let edited = std::str::from_utf8(&edited).unwrap();
        assert!(edited.contains("<Name>Witness</Name>"), "{edited}");
        assert!(edited.contains("<v8:Length>20</v8:Length>"), "{edited}");
        after.insert(
            PathBuf::from("alias.xml"),
            original[Path::new("alias.xml")].clone(),
        );
        assert_eq!(after, original);
        let readback = view(&mut mcp, 9, &format!("{at}.Attribute.Witness"));
        assert_eq!(readback["ok"], true, "{readback:#}");
        let before_duplicate = files(&target);
        let duplicate = apply(&mut mcp, 10, request);
        assert_eq!(duplicate["ok"], false, "{duplicate:#}");
        assert!(
            duplicate["data"].get("executionToken").is_none(),
            "{duplicate:#}"
        );
        assert_eq!(files(&target), before_duplicate);
        mcp.finish();
    }
}

/// rule: INV.SOURCE.EXTERNAL-ARTIFACT-WRITE
/// rule: INV.SOURCE.EXTERNAL-ARTIFACT-CODE-WRITE
/// rule: INV.SOURCE.BOUND-PREIMAGES
/// rule: INV.SOURCE.WRITABLE-PROFILE
/// rule: INV.WIRE.V13-CAN-DICTIONARY
#[test]
fn public_code_edits_publish_only_the_proved_external_module() {
    for (kind, tag, extension, name) in [
        (
            "EXTERNAL_DATA_PROCESSORS",
            "ExternalDataProcessor",
            "epf",
            "SyntheticProcessor",
        ),
        (
            "EXTERNAL_REPORTS",
            "ExternalReport",
            "erf",
            "SyntheticReport",
        ),
    ] {
        let directory = source_fixture(kind, true);
        let root = directory.path();
        let target = root.join("source");
        let native = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/formats/platform_xml/2.20/external_artifacts")
            .join(extension);
        let descriptor = std::fs::read_to_string(native.join(format!("{name}.xml"))).unwrap();
        std::fs::write(target.join("alias.xml"), &descriptor).unwrap();
        copy_tree(&native.join(name), &target.join("alias"));
        let neighbor = target.join("neighbor.xml");
        std::fs::write(&neighbor, descriptor.replace(name, "Neighbor")).unwrap();
        let relative = Path::new("alias/Ext/ObjectModule.bsl");
        let module_path = target.join(relative);
        let native_text = std::fs::read_to_string(&module_path).unwrap();
        std::fs::remove_file(&module_path).unwrap();
        let original = files(&target);
        let module = format!("seed:{tag}.{name}.Module.Object");
        let body = format!("{module}.Body");
        let neighbor_before = std::fs::read_to_string(&neighbor).unwrap();
        std::fs::write(
            &neighbor,
            neighbor_before.replace("version=\"2.20\"", "version=\"2.21\""),
        )
        .unwrap();

        let mut mcp = McpProcess::start(root);
        initialize_body_mcp(&mut mcp);
        let can = view(&mut mcp, 2, &format!("{module}.Can.code.insert"));
        assert_eq!(can["ok"], false, "{can:#}");
        let request = json!({
            "at": module,
            "ops": [{
                "op": "code.insert",
                "args": {"text": native_text.trim_start_matches('\u{feff}')}
            }]
        });
        let mixed_before = files(&target);
        let refused = apply(&mut mcp, 3, request.clone());
        assert_eq!(refused["ok"], false, "{refused:#}");
        assert_eq!(files(&target), mixed_before);

        std::fs::write(&neighbor, &neighbor_before).unwrap();
        let preview = apply(&mut mcp, 4, request);
        let token = preview_token(&preview);
        // A second descriptor changes the proved ownership while the target
        // descriptor, destination and directory membership stay the same.
        std::fs::write(&neighbor, &descriptor).unwrap();
        let duplicate_before = files(&target);
        let refused = apply(&mut mcp, 5, token);
        assert_eq!(
            refused["diagnostics"][0]["code"], "stale_revision",
            "{refused:#}"
        );
        assert_eq!(files(&target), duplicate_before);
        std::fs::write(&neighbor, &neighbor_before).unwrap();
        let mut id = 5;
        for (op, at, text) in [
            (
                "code.insert",
                module.as_str(),
                native_text.trim_start_matches('\u{feff}').to_string(),
            ),
            (
                "code.replace",
                body.as_str(),
                format!(
                    "// External module edit\r\n{}",
                    native_text.trim_start_matches('\u{feff}')
                ),
            ),
        ] {
            id += 1;
            let can = view(&mut mcp, id, &format!("{at}.Can.{op}"));
            assert_eq!(can["data"]["props"]["op"], op, "{can:#}");
            let before = files(&target);
            id += 1;
            let preview = apply(
                &mut mcp,
                id,
                json!({"at": at, "ops": [{"op": op, "args": {"text": text}}]}),
            );
            let relative_module = module_path
                .strip_prefix(&target)
                .unwrap()
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/");
            assert_eq!(
                preview["data"]["changedFiles"],
                json!([{"pathEncoding":"utf8","path":relative_module}])
            );
            let token = preview_token(&preview);
            assert_eq!(files(&target), before);
            id += 1;
            let published = apply(&mut mcp, id, token);
            assert_eq!(published["data"]["mode"], "published", "{published:#}");
            let module_text = std::fs::read_to_string(&module_path).unwrap();
            assert_eq!(
                module_text
                    .trim_start_matches('\u{feff}')
                    .replace("\r\n", "\n"),
                text.replace("\r\n", "\n"),
            );
            let mut after = files(&target);
            assert!(after.remove(relative).is_some());
            assert_eq!(after, original);
        }
        id += 1;
        let opened = view(&mut mcp, id, &body);
        assert_eq!(opened["ok"], true, "{opened:#}");
        let before = files(&target);
        let owner_at = format!("seed:{tag}.{name}");
        let form = format!("{owner_at}.Form.Main");
        for (at, operation, args) in [
            (
                &owner_at,
                "props.set",
                json!({"values": {"Comment": "preview"}}),
            ),
            (&form, "form.remove", json!({})),
        ] {
            id += 1;
            let can = view(&mut mcp, id, &format!("{at}.Can.{operation}"));
            assert_eq!(can["ok"], true, "{can:#}");
            id += 1;
            let preview = apply(
                &mut mcp,
                id,
                json!({"at": at, "ops": [{"op": operation, "args": args}]}),
            );
            preview_token(&preview);
            assert_eq!(files(&target), before);
        }
        mcp.finish();
    }
}

/// rule: INV.SOURCE.EXTERNAL-ARTIFACT-CODE-WRITE
#[test]
fn public_external_code_advertises_and_publishes_edits_for_only_one_proved_module() {
    let directory = source_fixture("EXTERNAL_REPORTS", true);
    let root = directory.path();
    let target = root.join("source");
    let native = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/formats/platform_xml/2.20/external_artifacts/erf");
    copy_tree(&native, &target);
    let owner = "seed:ExternalReport.SyntheticReport";
    let object = format!("{owner}.Module.Object");
    let form = format!("{owner}.Form.Main.Module.Form");
    let relative = Path::new("SyntheticReport/Ext/ObjectModule.bsl");
    let form_descriptor = target.join("SyntheticReport/Forms/Main.xml");
    let original_form = std::fs::read_to_string(&form_descriptor).unwrap();
    let operation = |at: &str, text: &str| json!({"op":"code.insert","args":{"at":at,"text":text}});
    let mut mcp = McpProcess::start(root);
    initialize_body_mcp(&mut mcp);
    for (id, names) in [
        (2, "<Name>Other</Name>"),
        (20, "<Name>Main</Name><Name>Other</Name>"),
    ] {
        let malformed = original_form.replace("<Name>Main</Name>", names);
        assert_ne!(malformed, original_form);
        std::fs::write(&form_descriptor, malformed).unwrap();
        let before = files(&target);
        let can = view(&mut mcp, id, &format!("{form}.Can.code.insert"));
        assert_eq!(can["ok"], false, "{can:#}");
        let plan = apply(
            &mut mcp,
            id + 1,
            json!({"at":owner,"ops":[operation(&form, "// no write")]}),
        );
        assert_eq!(plan["ok"], false, "{plan:#}");
        assert!(plan["data"].get("executionToken").is_none());
        assert_eq!(files(&target), before);
    }
    std::fs::write(&form_descriptor, original_form).unwrap();

    let descriptor = target.join("SyntheticReport.xml");
    let registered = std::fs::read_to_string(&descriptor).unwrap();
    let other = registered.replace("<Form>Main</Form>", "<Form>Main<!--split-->Other</Form>");
    assert_ne!(other, registered);
    std::fs::write(&descriptor, other).unwrap();
    let snapshot = files(&target);
    let can = view(&mut mcp, 22, &format!("{form}.Can.code.insert"));
    assert_eq!(can["ok"], false, "{can:#}");
    let refused = apply(
        &mut mcp,
        23,
        json!({"at":owner,"ops":[operation(&form, "// no write")]}),
    );
    assert_eq!(refused["ok"], false, "{refused:#}");
    assert!(refused["data"].get("executionToken").is_none());
    assert_eq!(files(&target), snapshot);
    std::fs::write(descriptor, registered).unwrap();

    let link = root.join("module-witness.bsl");
    std::fs::hard_link(target.join(relative), &link).unwrap();
    let before = files(&target);
    let can = view(&mut mcp, 4, &format!("{object}.Can.code.replace"));
    assert_eq!(can["ok"], false, "{can:#}");
    let plan = apply(
        &mut mcp,
        5,
        json!({"at":owner,"ops":[{"op":"code.replace","args":{"at":format!("{object}.Body"),"text":"// no write"}}]}),
    );
    assert_eq!(plan["ok"], false, "{plan:#}");
    assert_eq!(files(&target), before);
    assert_eq!(std::fs::read(&link).unwrap(), before[relative]);
    std::fs::remove_file(link).unwrap();

    let before = files(&target);
    for (id, second, rejected_at) in [
        (6, operation(&form, "// other module"), "ops[1].args.at"),
        (
            7,
            json!({"op":"form.add","args":{"at":owner,"items":[{"name":"Separate","type":"ObjectForm"}]}}),
            "ops[1].op",
        ),
    ] {
        let plan = apply(
            &mut mcp,
            id,
            json!({"at":owner,"ops":[operation(&object, "// first"), second]}),
        );
        assert_eq!(plan["diagnostics"][0]["code"], "bad_value", "{plan:#}");
        assert_eq!(plan["at"], rejected_at, "{plan:#}");
        assert!(plan["data"].get("executionToken").is_none(), "{plan:#}");
        assert_eq!(files(&target), before);
    }
    let body = format!("{object}.Body");
    let first = "// one module, first operation";
    let second = "// one module, second operation";
    let plan = apply(
        &mut mcp,
        8,
        json!({"at":owner,"ops":[operation(&object, first), operation(&body, second)]}),
    );
    let token = preview_token(&plan);
    assert_eq!(files(&target), before);
    let published = apply(&mut mcp, 9, token);
    assert_eq!(published["data"]["mode"], "published", "{published:#}");
    let after = files(&target);
    for (path, bytes) in &before {
        if path != relative {
            assert_eq!(&after[path], bytes, "{}", path.display());
        }
    }
    assert_eq!(before.len(), after.len());
    let module = std::str::from_utf8(&after[relative]).unwrap();
    assert!(
        module.contains(first) && module.contains(second),
        "{module}"
    );
    mcp.finish();
}

/// rule: INV.SOURCE.EXTERNAL-ARTIFACT-CODE-WRITE
#[test]
fn public_external_code_refuses_another_owner_at_its_payload() {
    use std::io::Write;

    let directory = source_fixture("EXTERNAL_DATA_PROCESSORS", true);
    let root = directory.path();
    let target = root.join("source");
    let descriptor = external_processor_descriptor();
    // Two descriptor filenames can resolve to a common payload directory.
    // On case-insensitive volumes the second pair cannot coexist. The first
    // pair still checks that a payload cannot occupy another descriptor path.
    for (owner, neighbor) in [("alias.xml.xml", "alias.xml"), ("alias.xml", "alias.XML")] {
        let owner = target.join(owner);
        let neighbor = target.join(neighbor);
        std::fs::write(&owner, &descriptor).unwrap();
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&neighbor)
        {
            Ok(mut file) => file
                .write_all(
                    descriptor
                        .replace("SyntheticProcessor", "Neighbor")
                        .as_bytes(),
                )
                .unwrap(),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                std::fs::remove_file(&owner).unwrap();
                continue;
            }
            Err(error) => panic!("cannot create another external descriptor: {error}"),
        }
        let at = "seed:ExternalDataProcessor.SyntheticProcessor.Module.Object";
        let before = files(&target);
        let mut mcp = McpProcess::start(root);
        initialize_body_mcp(&mut mcp);
        let can = view(&mut mcp, 2, &format!("{at}.Can.code.insert"));
        assert_eq!(can["ok"], false, "{can:#}");
        let plan = apply(
            &mut mcp,
            3,
            json!({"at": at, "ops": [{"op":"code.insert","args":{"text":"// not published"}}]}),
        );
        assert_eq!(plan["diagnostics"][0]["code"], "invalid_source", "{plan:#}");
        assert_eq!(files(&target), before);
        mcp.finish();
        std::fs::remove_file(&owner).unwrap();
        std::fs::remove_file(&neighbor).unwrap();
    }
}

/// rule: INV.SOURCE.EVENT-IMPLEMENTATION-PAIR
/// rule: INV.SOURCE.FORM-EVENT-HANDLER-PARAMETERS
/// rule: INV.WIRE.V13-CAN-DICTIONARY
#[test]
fn public_events_use_the_proved_external_form_owner_and_publish_the_pair() {
    for (kind, tag, extension, name, form_event, object_event) in [
        (
            "EXTERNAL_DATA_PROCESSORS",
            "ExternalDataProcessor",
            "epf",
            "SyntheticProcessor",
            "OnCreateAtServer",
            "FillCheckProcessing",
        ),
        (
            "EXTERNAL_REPORTS",
            "ExternalReport",
            "erf",
            "SyntheticReport",
            "OnLoadVariantAtServer",
            "OnComposeResult",
        ),
    ] {
        let directory = source_fixture(kind, true);
        let root = directory.path();
        let target = root.join("source");
        let native = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/formats/platform_xml/2.20/external_artifacts")
            .join(extension);
        std::fs::copy(
            native.join(format!("{name}.xml")),
            target.join("physical.xml"),
        )
        .unwrap();
        copy_tree(&native.join(name), &target.join("physical"));

        let form_at = format!("seed:{tag}.{name}.Form.Main");
        let event_at = format!("{form_at}.Event.{form_event}");
        let form = Path::new("physical/Forms/Main/Ext/Form.xml");
        let form_module = Path::new("physical/Forms/Main/Ext/Form/Module.bsl");
        let module_at = format!("seed:{tag}.{name}.Module.Object");
        let platform_event_at = format!("{module_at}.Event.{object_event}");
        let object_module = Path::new("physical/Ext/ObjectModule.bsl");
        let form_fixture = std::fs::read_to_string(target.join(form)).unwrap();
        // The report control preserves the existing binding. The processor
        // control removes the binding and expects the token to publish a pair.
        if extension == "epf" {
            let removed = "<Event name=\"OnCreateAtServer\">OnCreateAtServer</Event>";
            assert!(form_fixture.contains(removed));
            std::fs::write(target.join(form), form_fixture.replace(removed, "")).unwrap();
        }
        let module_fixture = std::fs::read_to_string(target.join(form_module)).unwrap();
        let declaration = format!("Процедура {form_event}(");
        let method = module_fixture.find(&declaration).unwrap();
        let start = module_fixture[..method].rfind("&НаСервере").unwrap();
        let terminal = "КонецПроцедуры";
        let end = method + module_fixture[method..].find(terminal).unwrap() + terminal.len();
        let initial_module = format!("{}{}", &module_fixture[..start], &module_fixture[end..]);
        std::fs::write(target.join(form_module), initial_module).unwrap();
        let before = files(&target);

        let operation =
            |at: &str| json!({"at":at,"ops":[{"op":"event.implement","args":{"at":at}}]});
        let mut mcp = McpProcess::start(root);
        initialize_body_mcp(&mut mcp);
        let mut id = 1;
        if extension == "epf" {
            let unsupported = format!("{form_at}.Event.OnLoadVariantAtServer");
            id += 1;
            let can = view(&mut mcp, id, &format!("{unsupported}.Can.event.implement"));
            assert_eq!(can["ok"], false, "{can:#}");
            id += 1;
            let refused = apply(&mut mcp, id, operation(&unsupported));
            assert_eq!(refused["ok"], false, "{refused:#}");
            assert!(refused["data"].get("executionToken").is_none());
            assert_eq!(files(&target), before);
        } else {
            let wrong_format = form_fixture.replace("version=\"2.20\"", "version=\"2.21\"");
            assert_ne!(wrong_format, form_fixture);
            std::fs::write(target.join(form), wrong_format).unwrap();
            let bad_source = files(&target);
            id += 1;
            let can = view(&mut mcp, id, &format!("{event_at}.Can.event.implement"));
            assert_eq!(can["ok"], false, "{can:#}");
            id += 1;
            let events = mcp.completed_tool_call(call_tool(
                id,
                "unica.view",
                json!({"at":format!("{form_at}.Event"),"limit":50}),
            ));
            let report_event = events["data"]["items"]
                .as_array()
                .and_then(|rows| rows.iter().find(|event| event["at"] == event_at))
                .expect("the incompatible format still has a readable report event");
            assert!(report_event["can"]
                .as_array()
                .is_none_or(|ops| ops.iter().all(|op| op["op"] != "event.implement")));
            id += 1;
            let refused = apply(&mut mcp, id, operation(&event_at));
            assert_eq!(
                refused["diagnostics"][0]["code"], "invalid_source",
                "{refused:#}"
            );
            assert_eq!(files(&target), bad_source);
            std::fs::write(target.join(form), &form_fixture).unwrap();

            let wrapper = target.join("physical/Forms/Main.xml");
            let managed = std::fs::read_to_string(&wrapper).unwrap();
            let ordinary = managed.replace(
                "<FormType>Managed</FormType>",
                "<FormType>Ordinary</FormType>",
            );
            assert_ne!(ordinary, managed);
            std::fs::write(&wrapper, ordinary).unwrap();
            let ineligible = files(&target);
            id += 1;
            let can = view(&mut mcp, id, &format!("{event_at}.Can.event.implement"));
            assert_eq!(can["ok"], false, "{can:#}");
            id += 1;
            let refused = apply(&mut mcp, id, operation(&event_at));
            assert_eq!(
                refused["diagnostics"][0]["code"], "invalid_source",
                "{refused:#}"
            );
            assert_eq!(files(&target), ineligible);
            std::fs::write(&wrapper, managed).unwrap();

            let descriptor = target.join("physical.xml");
            let original = std::fs::read(&descriptor).unwrap();
            let mut changed = original.clone();
            changed.push(b'\n');
            id += 1;
            let preview = apply(&mut mcp, id, operation(&event_at));
            let token = preview_token(&preview);
            assert_eq!(files(&target), before);
            std::fs::write(&descriptor, changed).unwrap();
            let stale_before = files(&target);
            id += 1;
            let stale = apply(&mut mcp, id, token);
            assert_eq!(
                stale["diagnostics"][0]["code"], "stale_revision",
                "{stale:#}"
            );
            assert_eq!(files(&target), stale_before);
            std::fs::write(&descriptor, original).unwrap();
        }
        id += 1;
        let event = view(&mut mcp, id, &event_at);
        assert_eq!(event["ok"], true, "{event:#}");
        assert_eq!(
            event["data"]["props"]["state"],
            if extension == "epf" {
                "available"
            } else {
                "missing"
            },
            "{event:#}"
        );
        for at in [&event_at, &platform_event_at] {
            id += 1;
            let can = view(&mut mcp, id, &format!("{at}.Can.event.implement"));
            assert_eq!(can["data"]["props"]["op"], "event.implement", "{can:#}");
            let preimage = files(&target);
            id += 1;
            let preview = apply(&mut mcp, id, operation(at));
            let token = preview_token(&preview);
            assert_eq!(files(&target), preimage);
            id += 1;
            let result = apply(&mut mcp, id, token);
            assert_eq!(result["data"]["mode"], "published", "{result:#}");
            id += 1;
            let event = view(&mut mcp, id, at);
            assert_eq!(event["data"]["props"]["state"], "implemented", "{event:#}");
            assert!(
                event["data"]["props"]["implementationAt"].is_string(),
                "{event:#}"
            );
            id += 1;
            let can = view(&mut mcp, id, &format!("{at}.Can.event.implement"));
            assert_eq!(can["ok"], false, "{can:#}");
        }
        let after = files(&target);
        assert_ne!(after.get(object_module), before.get(object_module));
        assert_ne!(after.get(form_module), before.get(form_module));
        assert!(std::str::from_utf8(&after[form_module])
            .unwrap()
            .contains("Процедура TextValueOnChange(Элемент)"));
        let body = std::str::from_utf8(&after[form]).unwrap();
        assert!(
            body.contains(&format!("<Event name=\"{form_event}\">")),
            "{body}"
        );
        if extension == "erf" {
            assert_eq!(after[form], before[form]);
        } else {
            assert_ne!(after[form], before[form]);
        }
        for (path, bytes) in before {
            if path != form && path != object_module && path != form_module {
                assert_eq!(&after[&path], &bytes, "{}", path.display());
            }
        }
        id += 1;
        let check = mcp.completed_tool_call(call_tool(id, "unica.check", json!({"at":form_at})));
        assert_eq!(check["data"]["status"], "passed", "{check:#}");
        mcp.finish();
    }
}

/// rule: INV.SOURCE.EXTERNAL-ARTIFACT-ROOTS
/// rule: INV.SOURCE.BOUND-PREIMAGES
/// rule: INV.WIRE.V13-CAN-DICTIONARY
#[test]
fn public_external_form_content_edits_use_the_registered_managed_form() {
    for (kind, tag, extension, name) in [
        (
            "EXTERNAL_DATA_PROCESSORS",
            "ExternalDataProcessor",
            "epf",
            "SyntheticProcessor",
        ),
        (
            "EXTERNAL_REPORTS",
            "ExternalReport",
            "erf",
            "SyntheticReport",
        ),
    ] {
        let (directory, descriptor) = external_attribute_fixture(kind, extension, name);
        let root = directory.path();
        let target = root.join("source");
        let form = Path::new("alias/Forms/Main/Ext/Form.xml");
        let at = format!("seed:{tag}.{name}.Form.Main");
        let mut mcp = McpProcess::start(root);
        initialize_body_mcp(&mut mcp);
        let mut id = 2;
        for op in ["item.add", "command.add", "attribute.add", "props.set"] {
            let opened = view(&mut mcp, id, &format!("{at}.Can.{op}"));
            assert_eq!(opened["ok"], true, "{opened:#}");
            id += 1;
        }
        let before = files(&target);
        let request = json!({"at":at, "ops":[
            {"op":"attribute.add","args":{"items":[{"name":"FormFlag","type":"Boolean"}]}},
            {"op":"item.add","args":{"items":[{"name":"FlagField","type":"InputField","path":"FormFlag"}]}},
            {"op":"command.add","args":{"items":[{"name":"RunTask"}]}},
            {"op":"props.set","args":{"values":{"Width":60}}}
        ]});
        let plan = apply(&mut mcp, id, request.clone());
        id += 1;
        let token = preview_token(&plan);
        let diff = mcp.completed_tool_call(call_tool(id, "unica.diff", token.clone()));
        id += 1;
        assert_eq!(diff["ok"], true, "{diff:#}");
        assert_eq!(files(&target), before);
        let published = apply(&mut mcp, id, token);
        id += 1;
        assert_eq!(published["data"]["mode"], "published", "{published:#}");
        let after = files(&target);
        assert_eq!(after.len(), before.len());
        for (path, bytes) in &before {
            if path != form {
                assert_eq!(&after[path], bytes, "{}", path.display());
            }
        }
        let changed = std::str::from_utf8(&after[form]).unwrap();
        for marker in ["FormFlag", "FlagField", "RunTask", "<Width>60</Width>"] {
            assert!(changed.contains(marker), "{marker}");
        }
        let check = mcp.completed_tool_call(call_tool(id, "unica.check", json!({"at":at})));
        id += 1;
        assert_eq!(check["data"]["status"], "passed", "{check:#}");
        let leaf = format!("{at}.Item.FlagField");
        let opened = view(&mut mcp, id, &format!("{leaf}.Can.item.remove"));
        id += 1;
        assert_eq!(opened["ok"], true, "{opened:#}");
        let plan = apply(
            &mut mcp,
            id,
            json!({"at":leaf,"ops":[{"op":"item.remove"}]}),
        );
        id += 1;
        let token = preview_token(&plan);
        std::fs::write(
            target.join("alias.xml"),
            descriptor.replace("<Form>Main</Form>", ""),
        )
        .unwrap();
        let edited = files(&target);
        let stale = apply(&mut mcp, id, token);
        id += 1;
        assert_eq!(stale["ok"], false, "{stale:#}");
        let orphan = apply(&mut mcp, id, request.clone());
        assert_eq!(orphan["ok"], false, "{orphan:#}");
        assert_eq!(files(&target), edited);
        id += 1;
        std::fs::write(target.join("alias.xml"), &descriptor).unwrap();
        for (path, marker) in [
            (target.join("alias.xml"), format!("<Name>{name}</Name>")),
            (
                target.join("alias/Forms/Main.xml"),
                "<Name>Main</Name>".to_owned(),
            ),
            (target.join("alias.xml"), "<Form>Main</Form>".to_owned()),
        ] {
            let original = std::fs::read_to_string(&path).unwrap();
            assert!(original.contains(&marker));
            std::fs::write(&path, original.replacen(&marker, &marker.repeat(2), 1)).unwrap();
            let before = files(&target);
            for op in ["item.add", "form.remove"] {
                let can = view(&mut mcp, id, &format!("{at}.Can.{op}"));
                id += 1;
                assert_eq!(can["ok"], false, "{can:#}");
            }
            let refused = apply(&mut mcp, id, request.clone());
            id += 1;
            assert_eq!(refused["ok"], false, "{refused:#}");
            assert!(refused["data"].get("executionToken").is_none());
            assert_eq!(files(&target), before);
            std::fs::write(&path, original).unwrap();
        }
        mcp.finish();
    }
}

fn external_processor_descriptor() -> String {
    let native = include_str!("../../../../tests/fixtures/formats/platform_xml/2.20/external_artifacts/epf/SyntheticProcessor.xml");
    let (owner, _) = native.split_once("<ChildObjects>").unwrap();
    let owner = owner
        .replace("<DefaultForm>ExternalDataProcessor.SyntheticProcessor.Form.Main</DefaultForm>", "<DefaultForm/>")
        .replace("<AuxiliaryForm>ExternalDataProcessor.SyntheticProcessor.Form.Auxiliary</AuxiliaryForm>", "<AuxiliaryForm/>");
    format!("{owner}<ChildObjects/>\r\n\t</ExternalDataProcessor>\r\n</MetaDataObject>\r\n")
}

/// rule: INV.SOURCE.WRITABLE-PROFILE
/// rule: INV.WIRE.V13-CAN-DICTIONARY
#[test]
fn public_external_form_add_refuses_profile_fallback_and_unsafe_destinations() {
    let directory = source_fixture("EXTERNAL_DATA_PROCESSORS", true);
    let root = directory.path();
    let target = root.join("source");
    let descriptor = external_processor_descriptor();
    let owner = target.join("alias.xml");
    let neighbor = target.join("neighbor.xml");
    let at = "seed:ExternalDataProcessor.SyntheticProcessor";
    let request = form_request(at, "Probe", "ObjectForm");
    for (owner_version, neighbor_version) in
        [("2.21", "2.21"), ("2.20", "2.21"), ("2.&#50;0", "2.20")]
    {
        std::fs::write(&owner, descriptor.replacen("2.20", owner_version, 1)).unwrap();
        std::fs::write(
            &neighbor,
            descriptor
                .replace("SyntheticProcessor", "Neighbor")
                .replacen("2.20", neighbor_version, 1),
        )
        .unwrap();
        let before = files(&target);
        let mut mcp = McpProcess::start(root);
        initialize_body_mcp(&mut mcp);
        let can = view(&mut mcp, 2, &format!("{at}.Can.form.add"));
        assert_eq!(can["ok"], false, "{can:#}");
        let refused = apply(&mut mcp, 3, request.clone());
        assert_eq!(
            refused["diagnostics"][0]["code"], "invalid_source",
            "{refused:#}"
        );
        assert!(refused["data"].get("executionToken").is_none());
        assert_eq!(files(&target), before);
        mcp.finish();
    }
    std::fs::write(&owner, &descriptor).unwrap();
    let body = target.join("alias/Forms/Probe/Ext/Form.xml");
    std::fs::create_dir_all(body.parent().unwrap()).unwrap();
    std::fs::write(&body, "a user's unpublished draft").unwrap();
    let before = files(&target);
    let mut mcp = McpProcess::start(root);
    initialize_body_mcp(&mut mcp);
    for (index, operation) in [
        form_request(at, "Probe", "ObjectForm"),
        form_request(at, "List", "ListForm"),
        form_request(at, "cOm2", "ObjectForm"),
        form_request("seed:ExternalDataProcessor.Unknown", "Probe", "ObjectForm"),
        form_request(
            "seed:ExternalReport.SyntheticProcessor",
            "Probe",
            "ObjectForm",
        ),
        json!({"at":at, "ops":[{"op":"form.set", "args":{"values":{"defaultForm":"Main"}}}]}),
    ]
    .into_iter()
    .enumerate()
    {
        let refused = apply(&mut mcp, 2 + index as u64, operation);
        assert_eq!(refused["ok"], false, "{refused:#}");
        assert!(refused["data"].get("executionToken").is_none());
        assert_eq!(files(&target), before);
    }
    let sidecar = target.join("ConfigDumpInfo.xml");
    std::fs::write(&sidecar, "<ConfigDumpInfo/>").unwrap();
    let can = view(&mut mcp, 11, &format!("{at}.Can.form.add"));
    assert_eq!(can["ok"], true, "{can:#}");
    for (original, backup) in [(&owner, "owner.backup"), (&sidecar, "dump.backup")] {
        let backup = target.join(backup);
        std::fs::hard_link(original, &backup).unwrap();
        let before = files(&target);
        let readable = view(&mut mcp, 12, at);
        assert_eq!(readable["ok"], true, "{readable:#}");
        assert_eq!(readable["data"]["can"], json!([]), "{readable:#}");
        let can = view(&mut mcp, 13, &format!("{at}.Can.form.add"));
        assert_eq!(can["ok"], false, "{can:#}");
        let refused = apply(&mut mcp, 14, form_request(at, "Fresh", "ObjectForm"));
        assert_eq!(refused["ok"], false, "{refused:#}");
        assert!(refused["data"].get("executionToken").is_none());
        assert_eq!(files(&target), before);
        std::fs::remove_file(backup).unwrap();
    }
    mcp.finish();
}

#[cfg(unix)]
#[test]
fn public_external_form_add_does_not_offer_a_source_root_with_an_unretained_member() {
    let directory = source_fixture("EXTERNAL_DATA_PROCESSORS", true);
    let root = directory.path();
    let target = root.join("source");
    std::fs::write(target.join("alias.xml"), external_processor_descriptor()).unwrap();
    let witness = root.join("witness.txt");
    std::fs::write(&witness, "owner-independent witness").unwrap();
    std::os::unix::fs::symlink(&witness, target.join("note.link")).unwrap();
    let mut mcp = McpProcess::start(root);
    initialize_body_mcp(&mut mcp);
    let at = "seed:ExternalDataProcessor.SyntheticProcessor";
    let readable = view(&mut mcp, 2, at);
    assert_eq!(readable["ok"], true, "{readable:#}");
    assert_eq!(readable["data"]["can"], json!([]), "{readable:#}");
    let plan = apply(&mut mcp, 3, form_request(at, "Fresh", "ObjectForm"));
    assert_eq!(plan["ok"], false, "{plan:#}");
    assert!(plan["data"].get("executionToken").is_none());
    assert!(!target.join("alias").exists());
    assert_eq!(
        std::fs::read_to_string(witness).unwrap(),
        "owner-independent witness"
    );
    mcp.finish();
}

#[test]
fn public_external_form_add_requires_a_usable_collection_path() {
    let directory = source_fixture("EXTERNAL_DATA_PROCESSORS", true);
    let root = directory.path();
    let target = root.join("source");
    std::fs::write(target.join("alias.xml"), external_processor_descriptor()).unwrap();
    let at = "seed:ExternalDataProcessor.SyntheticProcessor";
    let mut mcp = McpProcess::start(root);
    initialize_body_mcp(&mut mcp);
    for (id, name) in [(2, "alias"), (5, "alias/Forms")] {
        let file = target.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "user file at required directory").unwrap();
        let before = files(&target);
        let readable = view(&mut mcp, id, at);
        assert_eq!(readable["ok"], true, "{readable:#}");
        assert_eq!(
            readable["data"]["can"],
            if name == "alias" {
                json!([{"op":"props.set","args":"values"},{"op":"attribute.add","args":"items"},{"op":"tabularSection.add","args":"items"},{"op":"form.set","args":"values"}])
            } else {
                json!([{"op":"props.set","args":"values"},{"op":"attribute.add","args":"items"},{"op":"tabularSection.add","args":"items"},{"op":"form.set","args":"values"},{"op":"template.add","args":"items"}])
            },
            "{readable:#}"
        );
        let can = view(&mut mcp, id + 1, &format!("{at}.Can.form.add"));
        assert_eq!(can["ok"], false, "{can:#}");
        let refused = apply(&mut mcp, id + 2, form_request(at, "Fresh", "ObjectForm"));
        assert_eq!(refused["ok"], false, "{refused:#}");
        assert!(refused["data"].get("executionToken").is_none());
        assert_eq!(files(&target), before);
        std::fs::remove_file(file).unwrap();
    }
    let available = view(&mut mcp, 8, &format!("{at}.Can.form.add"));
    assert_eq!(available["ok"], true, "{available:#}");

    std::fs::rename(target.join("alias.xml"), target.join(".build.xml")).unwrap();
    let before = files(&target);
    let can = view(&mut mcp, 9, &format!("{at}.Can.form.add"));
    assert_eq!(can["ok"], false, "{can:#}");
    let refused = apply(&mut mcp, 10, form_request(at, "Fresh", "ObjectForm"));
    assert_eq!(refused["ok"], false, "{refused:#}");
    assert!(refused["data"].get("executionToken").is_none());
    assert_eq!(files(&target), before);
    mcp.finish();
}

/// rule: INV.WIRE.V13-CAN-DICTIONARY
#[test]
fn public_source_creation_can_follows_the_same_empty_root_and_local_config_guard() {
    for overlap in [false, true] {
        let directory = source_fixture(
            if overlap {
                "EXTENSION"
            } else {
                "CONFIGURATION"
            },
            true,
        );
        let root = directory.path();
        let (op, values, target) = if overlap {
            let project = root.join("v8project.yaml");
            let yaml = std::fs::read_to_string(&project).unwrap();
            std::fs::write(
                project,
                yaml.replace("path: source", "path: main-base/seed"),
            )
            .unwrap();
            let target = root.join("main-base/seed");
            std::fs::create_dir(&target).unwrap();
            (
                "extension.create",
                json!({"name":"Seed", "parent":"chosen:Configuration"}),
                target,
            )
        } else {
            std::fs::create_dir(root.join("v8project.local.yaml")).unwrap();
            (
                "configuration.create",
                serde_json::from_str(PLAN_ARGS).unwrap(),
                root.join("source"),
            )
        };
        let mut mcp = McpProcess::start(root);
        initialize_body_mcp(&mut mcp);
        let at = "seed:Configuration";
        let declared = view(&mut mcp, 2, at);
        assert_eq!(
            declared["data"]["props"]["state"], "declared",
            "{declared:#}"
        );
        assert_eq!(declared["data"]["can"], json!([]), "{declared:#}");
        let contract = view(&mut mcp, 3, &format!("{at}.Can.{op}"));
        assert_eq!(contract["ok"], false, "{contract:#}");
        let plan = apply(&mut mcp, 4, request(at, op, values));
        assert_eq!(plan["ok"], false, "{plan:#}");
        assert!(plan["data"].get("executionToken").is_none(), "{plan:#}");
        assert!(files(&target).is_empty());
        mcp.finish();
    }
}

/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
#[test]
fn public_source_creation_refuses_a_competing_token_and_a_changed_parent() {
    let directory = source_fixture("EXTENSION", true);
    let root = directory.path();
    let mut mcp = McpProcess::start(root);
    initialize_body_mcp(&mut mcp);
    let request = request(
        "seed:Configuration",
        "extension.create",
        json!({"name":"Seed", "parent":"chosen:Configuration"}),
    );
    let prepare = |mcp: &mut McpProcess, id| {
        let plan = apply(mcp, id, request.clone());
        assert_eq!(plan["data"]["mode"], "preview", "{plan:#}");
        json!({"executionToken":plan["data"]["executionToken"]})
    };
    let rejected = prepare(&mut mcp, 2);
    let language = root.join("chosen-base/Languages/Русский.xml");
    let mut changed = std::fs::read(&language).unwrap();
    changed.push(b'\n');
    std::fs::write(&language, &changed).unwrap();
    let outdated = apply(&mut mcp, 3, rejected);
    assert_eq!(
        outdated["diagnostics"][0]["code"], "stale_revision",
        "{outdated:#}"
    );
    assert_eq!(std::fs::read(&language).unwrap(), changed);
    assert!(files(&root.join("source")).is_empty());
    let first = prepare(&mut mcp, 4);
    let second = prepare(&mut mcp, 5);
    let published = apply(&mut mcp, 6, first);
    assert_eq!(published["data"]["mode"], "published", "{published:#}");
    let before = files(&root.join("source"));
    let conflict = apply(&mut mcp, 7, second);
    assert_eq!(conflict["ok"], false, "{conflict:#}");
    assert_eq!(files(&root.join("source")), before);
    mcp.finish();
}
#[path = "external_template_tests.rs"]
mod external_template_tests;

/// rule: INV.SOURCE.EXTERNAL-ARTIFACT-WRITE
#[test]
fn public_external_root_properties_apply_only_to_the_named_descriptor() {
    for (kind, tag, ext, name) in EXTERNAL_ATTRIBUTE_CASES {
        let (directory, descriptor) = external_attribute_fixture(kind, ext, name);
        let root = directory.path().join("source");
        let annotated = descriptor.replacen(
            "<Properties>",
            "<!-- <Properties><Comment>Keep</Comment></Properties> --><Properties>",
            1,
        );
        std::fs::write(root.join("alias.xml"), &annotated).unwrap();
        let original = files(&root);
        let owner = format!("seed:{tag}.{name}");
        let mut mcp = McpProcess::start(directory.path());
        initialize_body_mcp(&mut mcp);
        let can = view(&mut mcp, 2, &format!("{owner}.Can.props.set"));
        assert_eq!(can["data"]["props"]["op"], "props.set", "{can:#}");
        let fields =
            &can["data"]["props"]["contract"]["argsSchema"]["properties"]["values"]["properties"];
        assert!(
            fields["Comment"].is_object()
                && fields["Synonym"].is_object()
                && fields.as_object().unwrap().len() == 2,
            "{fields:#}"
        );
        let invalid = apply(
            &mut mcp,
            3,
            request(&owner, "props.set", json!({"Name":"Other"})),
        );
        assert_eq!(invalid["ok"], false, "{invalid:#}");
        let preview = apply(
            &mut mcp,
            4,
            request(
                &owner,
                "props.set",
                json!({"Comment":"Verified","Synonym":"ru = 'New title'"}),
            ),
        );
        assert_eq!(files(&root), original);
        let result = apply(&mut mcp, 5, preview_token(&preview));
        assert_eq!(result["data"]["mode"], "published", "{result:#}");
        let path = Path::new("alias.xml");
        let mut after = files(&root);
        let bytes = after
            .insert(path.to_owned(), original[path].clone())
            .unwrap();
        let xml = std::str::from_utf8(&bytes).unwrap();
        assert!(xml.contains("<!-- <Properties><Comment>Keep</Comment></Properties> -->"));
        assert!(
            xml.contains("<Comment>Verified</Comment>")
                && xml.contains("<v8:content>New title</v8:content>")
        );
        assert_eq!(
            xml.split_once("</Properties>\r\n\t\t<ChildObjects>")
                .unwrap()
                .1,
            annotated
                .split_once("</Properties>\r\n\t\t<ChildObjects>")
                .unwrap()
                .1
        );
        assert_eq!(after, original);
        mcp.finish();
    }
}

/// rule: INV.SOURCE.EXTERNAL-ARTIFACT-WRITE
#[test]
fn public_external_form_registration_refuses_ambiguous_source_without_writes() {
    for (kind, tag, ext, name) in EXTERNAL_ATTRIBUTE_CASES {
        let (directory, _) = external_attribute_fixture(kind, ext, name);
        let source = directory.path().join("source");
        let wrapper = source.join("alias/Forms/Auxiliary.xml");
        let valid = std::fs::read_to_string(&wrapper).unwrap();
        let ambiguous = valid.replacen(
            "<Name>Auxiliary</Name>",
            "<Name>Auxiliary</Name><Name>Other</Name>",
            1,
        );
        assert_ne!(ambiguous, valid);
        std::fs::write(wrapper, ambiguous).unwrap();
        let owner = format!("seed:{tag}.{name}");
        let target = format!("{owner}.Form.Auxiliary");
        let mut mcp = McpProcess::start(directory.path());
        initialize_body_mcp(&mut mcp);
        let original = files(&source);
        for (id, req) in [
            (
                2,
                request(&owner, "form.set", json!({"defaultForm":"Auxiliary"})),
            ),
            (
                3,
                json!({"at":target,"ops":[{"op":"form.remove","args":{}}]}),
            ),
        ] {
            let refused = apply(&mut mcp, id, req);
            assert_eq!(refused["ok"], false, "{refused:#}");
            assert!(refused["data"].get("executionToken").is_none());
        }
        let can = view(&mut mcp, 4, &format!("{target}.Can.form.remove"));
        assert_eq!(can["ok"], false, "{can:#}");
        assert_eq!(files(&source), original);
        mcp.finish();
    }
}

/// rule: INV.SOURCE.EXTERNAL-ARTIFACT-WRITE
#[test]
fn public_external_form_slots_and_removal_follow_the_registered_alias() {
    for (kind, tag, ext, name) in EXTERNAL_ATTRIBUTE_CASES {
        let (directory, _) = external_attribute_fixture(kind, ext, name);
        let source = directory.path().join("source");
        let owner = format!("seed:{tag}.{name}");
        let form = format!("{owner}.Form.Auxiliary");
        let mut mcp = McpProcess::start(directory.path());
        initialize_body_mcp(&mut mcp);
        let original = files(&source);
        for (id, address, op) in [(2, &owner, "form.set"), (3, &form, "form.remove")] {
            let can = view(&mut mcp, id, &format!("{address}.Can.{op}"));
            assert_eq!(can["data"]["props"]["op"], op, "{can:#}");
        }
        let mut values = json!({"defaultForm":"Auxiliary","auxiliaryForm":"Main"});
        if ext == "erf" {
            values["auxiliarySettingsForm"] = json!("Settings");
        }
        let plan = apply(
            &mut mcp,
            4,
            json!({"at":owner,"ops":[{"op":"form.set","args":{"values":values}}]}),
        );
        assert_eq!(original, files(&source));
        let result = apply(&mut mcp, 5, preview_token(&plan));
        assert_eq!(result["data"]["mode"], "published", "{result:#}");
        let mut assigned = files(&source);
        let root = Path::new("alias.xml");
        let xml = std::str::from_utf8(&assigned[root]).unwrap().to_owned();
        assert!(xml.contains(&format!(
            "<DefaultForm>{tag}.{name}.Form.Auxiliary</DefaultForm>"
        )));
        assert!(xml.contains(&format!(
            "<AuxiliaryForm>{tag}.{name}.Form.Main</AuxiliaryForm>"
        )));
        if ext == "erf" {
            assert!(xml.contains(&format!(
                "<AuxiliarySettingsForm>{tag}.{name}.Form.Settings</AuxiliarySettingsForm>"
            )));
        }
        let mut exactly = original.clone();
        exactly.insert(root.to_owned(), xml.as_bytes().to_owned());
        assert_eq!(assigned, exactly);
        let preview = apply(
            &mut mcp,
            6,
            json!({"at":form,"ops":[{"op":"form.remove","args":{}}]}),
        );
        assert_eq!(assigned, files(&source));
        let result = apply(&mut mcp, 7, preview_token(&preview));
        assert_eq!(result["data"]["mode"], "published", "{result:#}");
        assigned.retain(|path, _| {
            path != Path::new("alias/Forms/Auxiliary.xml")
                && !path.starts_with("alias/Forms/Auxiliary")
        });
        let expected = xml
            .replace(
                &format!("<DefaultForm>{tag}.{name}.Form.Auxiliary</DefaultForm>"),
                "<DefaultForm/>",
            )
            .replace("\t\t\t<Form>Auxiliary</Form>\r\n", "");
        assigned.insert(root.to_owned(), expected.into_bytes());
        assert_eq!(files(&source), assigned);
        let unavailable = view(&mut mcp, 8, &format!("{form}.Can.form.remove"));
        assert_eq!(unavailable["ok"], false, "{unavailable:#}");
        mcp.finish();
    }
}

/// rule: CTR.WIRE.PROVIDER-INDEPENDENT-SURFACE
/// rule: INV.WIRE.RUN-NAMES-ARE-LAYER-AND-DIRECTION
#[test]
fn public_run_checks_an_external_extension_before_attachment() {
    let fixture = tempfile::tempdir().unwrap();
    let workspace = fixture.path().join("project");
    let import = unica_workspace::test_support::canonical_path(fixture.path()).join("incoming");
    let descriptor = |kind: &str, id: &str, props: &str, children: &str| {
        format!(
            r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><{kind} uuid="{id}"><Properties>{props}</Properties><ChildObjects>{children}</ChildObjects></{kind}></MetaDataObject>"#
        )
    };
    let root = |name: &str, properties: &str, children: &str| {
        descriptor(
            "Configuration",
            "10000000-0000-4000-8000-000000000001",
            &format!("<Name>{name}</Name>{properties}"),
            children,
        )
    };
    let object_id = "10000000-0000-4000-8000-000000000002";
    let wrong_id = "10000000-0000-4000-8000-000000000003";
    let extension_id = "10000000-0000-4000-8000-000000000004";
    let registration = "<Catalog>Goods</Catalog>";
    let base_mode = "<CompatibilityMode>Version8_3_27</CompatibilityMode>";
    for (folder, name, id) in [("src", "Main", object_id), ("other", "Other", wrong_id)] {
        let directory = workspace.join(folder);
        std::fs::create_dir_all(directory.join("Catalogs")).unwrap();
        std::fs::write(
            directory.join("Configuration.xml"),
            root(name, base_mode, registration),
        )
        .unwrap();
        std::fs::write(
            directory.join("Catalogs/Goods.xml"),
            descriptor("Catalog", id, "<Name>Goods</Name>", ""),
        )
        .unwrap();
    }
    let declaration = "format: DESIGNER\nsource-set:\n  - name: main\n    type: CONFIGURATION\n    path: src\n  - name: other\n    type: CONFIGURATION\n    path: other\n";
    std::fs::write(workspace.join("v8project.yaml"), declaration).unwrap();
    std::fs::create_dir_all(import.join("Catalogs")).unwrap();
    let extension_props = concat!(
        "<ConfigurationExtensionPurpose>Customization</ConfigurationExtensionPurpose>",
        "<KeepMappingToExtendedConfigurationObjectsByIDs>true</KeepMappingToExtendedConfigurationObjectsByIDs>",
        "<ConfigurationExtensionCompatibilityMode>Version8_3_27</ConfigurationExtensionCompatibilityMode>"
    );
    std::fs::write(
        import.join("Configuration.xml"),
        root("Addon", extension_props, registration),
    )
    .unwrap();
    let extension_catalog = descriptor(
        "Catalog",
        extension_id,
        &format!("<Name>Goods</Name><ObjectBelonging>Adopted</ObjectBelonging><ExtendedConfigurationObject>{object_id}<!-- annotation --></ExtendedConfigurationObject>"),
        "",
    );
    std::fs::write(import.join("Catalogs/Goods.xml"), &extension_catalog).unwrap();
    std::fs::create_dir(workspace.join("plain")).unwrap();
    std::fs::write(
        workspace.join("plain/Configuration.xml"),
        root("Plain", base_mode, ""),
    )
    .unwrap();
    std::fs::create_dir(workspace.join("empty")).unwrap();
    copy_tree(&import, &workspace.join("transfer/AddOn"));
    copy_tree(&import, &workspace.join("transfer/Mixed"));
    std::fs::write(workspace.join("transfer/Mixed/.project"), "EDT marker").unwrap();
    copy_tree(&import, &workspace.join("transfer/Incomplete"));
    std::fs::write(
        workspace.join("transfer/Incomplete/Configuration.xml"),
        root("Addon", extension_props, registration)
            .replace("<ChildObjects><Catalog>Goods</Catalog></ChildObjects>", ""),
    )
    .unwrap();
    copy_tree(&import, &workspace.join("transfer/Ambiguous"));
    std::fs::write(
        workspace.join("transfer/Ambiguous/Catalogs/Goods.xml"),
        extension_catalog.replace(
            "</ExtendedConfigurationObject>",
            "<!-- split text -->invalid</ExtendedConfigurationObject>",
        ),
    )
    .unwrap();
    let project_inputs = || {
        (
            std::fs::read(workspace.join("v8project.yaml")).unwrap(),
            ["src", "other", "plain", "empty", "transfer"]
                .map(|folder| files(&workspace.join(folder))),
        )
    };
    let workspace_before = project_inputs();
    let external_before = files(&import);

    let mut mcp = McpProcess::start(&workspace);
    initialize_body_mcp(&mut mcp);
    let dictionary = mcp.completed_tool_call(call_tool(2, "unica.run", json!({})));
    let operations = dictionary["data"]["operations"].as_array().unwrap();
    let entry = operations
        .iter()
        .find(|op| op["op"] == "extension.check")
        .unwrap();
    assert_eq!(entry["support"]["adapter"], "native");
    assert_eq!(entry["support"]["supportedInfobases"], json!([]));
    assert_eq!(entry["dryRunRequired"], false);
    assert_eq!(entry["effects"], json!([]));

    let mut run = |id, input: &Path, base| {
        mcp.completed_tool_call(call_tool(
            id,
            "unica.run",
            json!({"op":"extension.check","args":{"input":input,"base":base}}),
        ))
    };
    let relative = run(11, Path::new("transfer/AddOn"), "main:Configuration");
    let compatible = run(3, &import, "main:Configuration");
    assert_eq!(relative["data"], compatible["data"], "{relative:#}");
    assert_eq!(
        compatible["data"],
        json!({"op":"extension.check","status":"compatible"}),
        "{compatible:#}"
    );
    for (id, path, base, status, field) in [
        (
            4,
            Path::new("plain"),
            "main:Configuration",
            "not_extension",
            "input",
        ),
        (
            5,
            Path::new("empty"),
            "main:Configuration",
            "sources_missing",
            "input",
        ),
        (
            6,
            Path::new("missing"),
            "main:Configuration",
            "sources_missing",
            "input",
        ),
        (
            7,
            import.as_path(),
            "other:Configuration",
            "incompatible_base",
            "base",
        ),
        (
            8,
            Path::new("src"),
            "main:Configuration",
            "input_overlaps_source",
            "input",
        ),
        (
            9,
            Path::new("."),
            "main:Configuration",
            "input_overlaps_source",
            "input",
        ),
        (
            10,
            import.as_path(),
            "unknown:Configuration",
            "base_unavailable",
            "base",
        ),
        (
            12,
            Path::new("transfer/Mixed"),
            "main:Configuration",
            "invalid_sources",
            "input",
        ),
        (
            13,
            Path::new("transfer/Incomplete"),
            "main:Configuration",
            "invalid_sources",
            "input",
        ),
        (
            14,
            Path::new("transfer/Ambiguous"),
            "main:Configuration",
            "invalid_sources",
            "input",
        ),
    ] {
        let result = run(id, path, base);
        assert_eq!(result["ok"], true, "{result:#}");
        assert_eq!(result["data"]["status"], status, "{result:#}");
        assert_eq!(result["data"]["field"], field, "{result:#}");
        assert!(result["data"].get("input").is_none(), "{result:#}");
    }
    mcp.finish();
    assert_eq!(project_inputs(), workspace_before);
    assert_eq!(files(&import), external_before);
}
