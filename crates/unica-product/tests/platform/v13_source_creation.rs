use super::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const PLAN_ARGS: &str = r#"{"name":"Seed","formatVersion":"2.20"}"#;
const PARENT_LANGUAGE: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";

fn source_fixture(kind: &str, existing_root: bool) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path();
    if existing_root {
        std::fs::create_dir(workspace.join("source")).unwrap();
    }
    let mut declaration = format!(
        "# Prepared by the project editor.\nformat: DESIGNER\nsource-set:\n  - name: seed\n    type: {kind}\n    path: source\n"
    );
    if kind == "EXTENSION" {
        let native = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/formats/platform_xml/2.20/empty_configuration/src");
        for (name, path) in [("main", "main-base"), ("chosen", "chosen-base")] {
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
        assert_eq!(declared["data"]["can"], json!([{"op":op,"args":"values"}]));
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
    ] {
        let result = apply(&mut mcp, id, with_form(name));
        assert_eq!(result["diagnostics"][0]["code"], "bad_value", "{result:#}");
        assert_eq!(result["at"], "ops[0].args.values.formName", "{result:#}");
        assert!(result["data"].get("executionToken").is_none());
        assert!(files(&target).is_empty());
    }
    std::fs::write(target.join("keep.txt"), b"user file").unwrap();
    let before = files(&target);
    let result = apply(&mut mcp, 6, with_form(json!("Main")));
    assert_eq!(
        result["diagnostics"][0]["code"], "invalid_state",
        "{result:#}"
    );
    assert!(result["data"].get("executionToken").is_none());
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
