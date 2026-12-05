use super::actor_capacity_tests::{
    canonical_v13_service, install_runner_probe, LiveV5Daemon, V5Submission,
};
use super::*;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use unica_daemon_protocol::client_v5::V5DaemonProcessOwner;
use unica_execution::invocation_store::ToolIdentity;
use unica_execution::receipt_runtime::response::V5DaemonTaskSnapshot;

pub(super) const PROBE: &str =
    include_str!("../../../../../../tests/fixtures/acceptance/runner-probes/cfe-import.rs");

pub(super) fn apply(
    daemon: &LiveV5Daemon,
    owner: &V5DaemonProcessOwner,
    root: &Path,
    arguments: Value,
) -> DomainResult {
    call(daemon, owner, root, ToolIdentity::Apply, arguments)
}

pub(super) fn call(
    daemon: &LiveV5Daemon,
    owner: &V5DaemonProcessOwner,
    root: &Path,
    tool: ToolIdentity,
    arguments: Value,
) -> DomainResult {
    let request = InvocationRequest::new(tool, arguments, root.to_string_lossy(), 7_000).unwrap();
    match daemon.submit(owner, &request) {
        V5Submission::Direct(result) => *result,
        V5Submission::Task(task) => {
            match daemon.wait_terminal(owner, task, Duration::from_secs(30)) {
                V5DaemonTaskSnapshot::Completed { result, .. } => *result,
                other => panic!("invocation did not complete: {other:?}"),
            }
        }
    }
}

/// rule: INV.APP.RETAINED-SOURCE-SELECTION-FINALITY
/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
#[test]
fn extension_import_previews_exact_cfe_metadata_and_refuses_a_replaced_input() {
    let sandbox = tempfile::tempdir().unwrap();
    install_runner_probe(sandbox.path(), PROBE);
    let root = sandbox.path().join("workspace");
    for dir in ["base", "first", "second", "imports"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    let parent = include_bytes!("../../../../../../tests/fixtures/acceptance/workspace-cfe-file-import/base/Configuration.xml");
    fs::write(root.join("base/Configuration.xml"), parent).unwrap();
    let yaml = b"# Original project\nformat: DESIGNER\nsource-set:\n  - {name: main, type: CONFIGURATION, path: base}\n  - {name: Delivery, type: EXTENSION, path: first}\n  - {name: Other, type: EXTENSION, path: second}\n";
    let local =
        b"tools:\n  platform:\n    version: sources\ninfobase:\n  connection: private-fixture\n";
    fs::write(root.join("v8project.yaml"), yaml).unwrap();
    fs::write(root.join("v8project.local.yaml"), local).unwrap();
    let package = root.join("imports/Delivery-18.0.cfe");
    fs::write(&package, b"package-one").unwrap();
    fs::write(root.join("imports/Another.cfe"), b"package-two").unwrap();
    fs::write(root.join("imports/Malformed.cfe"), b"broken-package").unwrap();
    fs::write(root.join("imports/Unowned.cfe"), b"unowned-picture").unwrap();
    let daemon = LiveV5Daemon::start_with_owned_stop(canonical_v13_service());
    let owner = daemon.owner();
    let submit = |args| apply(&daemon, &owner, &root, args);
    let request = |at, input| json!({"at":at,"ops":[{"op":"extension.import","args":{"values":{"input":input,"parent":"main:Configuration"}}}]});
    let first = submit(request(
        "Delivery:Configuration",
        "imports/Delivery-18.0.cfe",
    ));
    assert!(first.ok, "{first:?}");
    let first = first.data.unwrap();
    assert_eq!(first["mode"], "preview");
    assert_eq!(
        first["extensionImport"],
        json!({"name":"First","uuid":"21f61fdb-a41d-49c3-8dc7-2486c7204b4e","version":"1.2.3","formatVersion":"2.22"})
    );
    assert!(fs::read_dir(root.join("first")).unwrap().next().is_none());
    fs::rename(&package, root.join("imports/previous.cfe")).unwrap();
    fs::write(&package, b"package-two").unwrap();
    let stale = submit(json!({"executionToken":first["executionToken"]}));
    assert!(!stale.ok, "{stale:?}");
    assert_eq!(stale.diagnostics[0]["code"], "stale_revision");
    assert!(fs::read_dir(root.join("first")).unwrap().next().is_none());

    let malformed = submit(request("Other:Configuration", "imports/Malformed.cfe"));
    assert!(!malformed.ok, "{malformed:?}");
    let unowned = submit(request("Other:Configuration", "imports/Unowned.cfe"));
    assert!(!unowned.ok, "{unowned:?}");
    let outside = submit(request("Other:Configuration", "../package.cfe"));
    assert!(!outside.ok, "{outside:?}");
    assert_eq!(outside.diagnostics[0]["code"], "bad_value");
    let other_name = root.join("imports/Hardlinked.cfe");
    fs::hard_link(root.join("imports/Another.cfe"), &other_name).unwrap();
    let linked = submit(request("Other:Configuration", "imports/Hardlinked.cfe"));
    assert!(!linked.ok, "{linked:?}");
    assert_eq!(linked.diagnostics[0]["code"], "invalid_source");
    fs::remove_file(other_name).unwrap();
    assert!(fs::read_dir(root.join("second")).unwrap().next().is_none());
    fs::write(&package, b"package-one").unwrap();
    for (at, dir, path, name, version) in [
        (
            "Delivery:Configuration",
            "first",
            "imports/Delivery-18.0.cfe",
            "First",
            "1.2.3",
        ),
        (
            "Other:Configuration",
            "second",
            "imports/Another.cfe",
            "Second",
            "7.0.0",
        ),
    ] {
        let plan = submit(request(at, path));
        assert!(plan.ok, "{plan:?}");
        let plan = plan.data.unwrap();
        assert_eq!(plan["extensionImport"]["name"], name);
        assert_eq!(plan["extensionImport"]["version"], version);
        assert!(fs::read_dir(root.join(dir)).unwrap().next().is_none());
        let pending = submit(request(at, path));
        assert!(pending.ok, "{pending:?}");
        let pending_token = pending.data.unwrap()["executionToken"].clone();
        let token = json!({"executionToken":plan["executionToken"]});
        let published = submit(token.clone());
        assert!(published.ok, "{published:?}");
        let data = published.data.unwrap();
        assert_eq!(data["mode"], "published");
        assert_eq!(data["extensionImport"], plan["extensionImport"]);
        let replay = submit(token);
        assert!(replay.ok, "{replay:?}");
        assert_eq!(replay.data, Some(data));
        let pending = submit(json!({"executionToken": pending_token}));
        assert!(!pending.ok, "{pending:?}");
        let descriptor = fs::read_to_string(root.join(dir).join("Configuration.xml")).unwrap();
        assert!(descriptor.contains(&format!("<Name>{name}</Name>")));
        assert_eq!(
            fs::read(root.join(dir).join("CommonModules/Probe/Ext/Module.bsl")).unwrap(),
            b"\xef\xbb\xbf// fixture\r\n"
        );
        assert_eq!(
            fs::read(
                root.join(dir)
                    .join("CommonPictures/Mark/Ext/Picture/Picture.svg")
            )
            .unwrap(),
            b"<svg xmlns=\"http://www.w3.org/2000/svg\">\n  <path fill=\"red\"/>\n</svg>\n"
        );
    }
    let refusal = submit(request("Delivery:Configuration", "imports/Another.cfe"));
    assert!(!refusal.ok, "{refusal:?}");
    assert_eq!(fs::read(root.join("v8project.yaml")).unwrap(), yaml);
    assert_eq!(fs::read(root.join("v8project.local.yaml")).unwrap(), local);
    assert_eq!(
        fs::read(root.join("base/Configuration.xml")).unwrap(),
        parent
    );
    assert_eq!(fs::read(package).unwrap(), b"package-one");
    daemon.finish(owner);
}
