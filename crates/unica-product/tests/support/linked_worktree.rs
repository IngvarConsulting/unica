use super::{
    assert_refusal, assert_workspace, contract, linked_worktrees, origin, spawn_owned_daemon,
    tool_params, workspace, Frontend,
};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use unica_workspace::test_support::tree_snapshot;

const MODULE: &str = "CommonModules/Probe/Ext/Module.bsl";

fn method(value: u8) -> String {
    format!("Function Target() Export\r\n    Return {value};\r\nEndFunction\r\n")
}

fn install_project(root: &Path, value: u8) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/acceptance/workspace-method-documentation");
    for (relative, bytes) in tree_snapshot(&fixture) {
        let target = root.join(relative);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(target, bytes).unwrap();
    }
    let body = format!(
        "{}\r\nProcedure Neighbor() Export\r\nEndProcedure\r\n",
        method(value)
    );
    fs::write(root.join("src").join(MODULE), body).unwrap();
}

fn assert_project(response: &Value, expected: &Path) {
    assert_workspace(response, expected);
    let channel = origin(response);
    assert_eq!(channel["channel"], "requestMetadata");
    assert_eq!(channel["capability"], contract()["metadataKey"]);
    let requested = Path::new(channel["requestedDirectory"].as_str().unwrap());
    assert_eq!(requested.canonicalize().unwrap(), expected);

    let data = &response["result"]["structuredContent"]["data"];
    assert_eq!(data["effectiveSourceSet"], "main");
    let sets = data["sourceSets"].as_array().unwrap();
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0]["name"], "main");
    assert_eq!(sets[0]["sourceState"], "supported");
    let source = expected.join("src");
    for path in [&sets[0]["path"], &data["effectiveSourceRoot"]] {
        assert_eq!(
            expected
                .join(path.as_str().unwrap())
                .canonicalize()
                .unwrap(),
            source
        );
    }
}

fn assert_body(response: &Value, value: u8) {
    let result = &response["result"];
    assert_eq!(result["isError"], false, "{response:#}");
    assert_eq!(result["content"][1]["text"], method(value), "{response:#}");
}

fn success(response: &Value) -> &Value {
    let payload = &response["result"]["structuredContent"];
    assert_eq!(payload["ok"], true, "{response:#}");
    payload
}

/// A valid but stale host directory selects the old checkout even after a
/// successful read in the linked one. Only the matching actor can publish.
/// rule: INV.WORKSPACE.HOST-CONTEXT
/// rule: INV.SOURCE.RETAINED-APPLY-WRITE-FREE
/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
#[test]
fn one_connection_reads_plans_and_publishes_in_the_requested_worktree() {
    let root = tempfile::tempdir().unwrap();
    let (a, b) = linked_worktrees(root.path(), Some("linked-project"));
    install_project(&a, 11);
    install_project(&b, 22);
    let snapshots = || [tree_snapshot(&a.join("src")), tree_snapshot(&b.join("src"))];
    let before = snapshots();

    let state = workspace(root.path(), "state");
    let _daemon = spawn_owned_daemon(&state);
    let mut client = Frontend::start(&b, &state, &[("UNICA_HOST_CONTEXT_REQUIRED", "1")]);
    let mut id = 1;
    let mut call = |project: &Path, name: &str, args: Value| {
        id += 1;
        client.send(
            id,
            "tools/call",
            tool_params(name, args, Some(json!(project))),
        );
        client.receive(id)
    };

    let initial = call(&a, "unica.view", json!({}));
    assert_project(&initial, &a);
    let set = success(&initial)["data"]["effectiveSourceSet"]
        .as_str()
        .unwrap();
    let modules = call(
        &a,
        "unica.view",
        json!({"at":format!("{set}:CommonModule")}),
    );
    let module = success(&modules)["data"]["items"][0]["at"]
        .as_str()
        .unwrap();
    let methods = call(&a, "unica.view", json!({"at":format!("{module}.Method")}));
    let target = success(&methods)["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["at"].as_str())
        .find(|at| at.ends_with(".Target"))
        .expect("Target in Probe");
    let body = json!({"at":format!("{target}.Body")});
    assert_body(&call(&a, "unica.view", body.clone()), 11);

    for (project, value) in [(&b, 22), (&a, 11)] {
        assert_project(&call(project, "unica.view", json!({})), project);
        assert_body(&call(project, "unica.view", body.clone()), value);
    }
    assert_refusal(&call(&root.path().join("missing"), "unica.view", json!({})));
    assert_project(&call(&b, "unica.view", json!({})), &b);
    assert_body(&call(&b, "unica.view", body.clone()), 22);

    let edit = json!({"at":target, "ops":[{"op":"code.replace","args":{"text":method(33)}}]});
    let mut preview = |project: &Path, value: u8| {
        let plan = call(project, "unica.apply", edit.clone());
        let token = json!({"executionToken":success(&plan)["data"]["executionToken"]});
        let diff = call(project, "unica.diff", token.clone());
        let chunks = success(&diff)["data"]["chunks"].as_array().unwrap();
        for (side, expected) in [("before", value), ("after", 33)] {
            let text = format!("Return {expected};");
            assert!(
                chunks.iter().any(|chunk| chunk["side"] == side
                    && chunk["content"].as_str().unwrap().contains(&text)),
                "{diff:#}"
            );
        }
        assert_eq!(snapshots(), before);
        (token, success(&plan)["changed"].clone())
    };
    preview(&a, 11);
    let (token, changes) = preview(&b, 22);

    let foreign = call(&a, "unica.apply", token.clone());
    assert_eq!(foreign["result"]["isError"], true, "{foreign:#}");
    assert_eq!(
        foreign["result"]["structuredContent"]["diagnostics"][0]["code"],
        "bad_value"
    );
    assert_eq!(snapshots(), before);

    let published = call(&b, "unica.apply", token.clone());
    assert_eq!(success(&published)["changed"], changes);
    assert!(changes.as_array().is_some_and(|items| !items.is_empty()));
    let mut expected = before;
    let module = expected[1].get_mut(Path::new(MODULE)).unwrap();
    *module = std::str::from_utf8(module)
        .unwrap()
        .replace(&method(22), &method(33))
        .into_bytes();
    assert_eq!(snapshots(), expected);
    assert_body(&call(&b, "unica.view", body.clone()), 33);
    assert_body(&call(&a, "unica.view", body), 11);

    let replay = call(&b, "unica.apply", token);
    assert_eq!(success(&replay), success(&published));
    assert_eq!(snapshots(), expected);
}
