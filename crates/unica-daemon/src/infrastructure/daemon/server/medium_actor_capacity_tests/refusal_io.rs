use super::*;
use std::fs;
use std::path::PathBuf;
use unica_process::test_support::{skip_without_host_capability, HostCapability};
use unica_workspace::test_support::set_unix_mode_for_test;

/// rule: INV.WIRE.ADMISSION-NAMES-ITS-CAUSE
#[test]
fn a_discovery_io_failure_does_not_invalidate_the_project_declaration() {
    struct RestoreDirectory(PathBuf);
    impl Drop for RestoreDirectory {
        fn drop(&mut self) {
            let _ = set_unix_mode_for_test(&self.0, 0o700);
        }
    }

    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let source = root.join("src");
    fs::create_dir(&source).unwrap();
    fs::write(root.join("v8project.yaml"), "format: DESIGNER\n").unwrap();
    if !set_unix_mode_for_test(&source, 0o000).unwrap() {
        skip_without_host_capability(
            HostCapability::UnixPermissionBits,
            "the source discovery fixture changes directory permissions",
        );
        return;
    }
    let restore = RestoreDirectory(source.clone());
    if fs::read_dir(&source).is_ok() {
        skip_without_host_capability(
            HostCapability::EnforcedPermissionBits,
            "the test process bypasses directory permissions",
        );
        return;
    }

    let runtime = bootstrap_runtime();
    for (tool, arguments) in [
        (ToolIdentity::View, serde_json::json!({})),
        (ToolIdentity::Check, serde_json::json!({})),
        (
            ToolIdentity::Resolve,
            serde_json::json!({"at": "main:Configuration"}),
        ),
    ] {
        let result = submit_canonical(&runtime, root, tool, arguments);
        assert!(!result.ok, "{tool:?}: {result:?}");
        assert_eq!(result.diagnostics.len(), 1, "{tool:?}: {result:?}");
        let diagnostic = &result.diagnostics[0];
        assert_eq!(
            diagnostic["code"], "provider_unavailable",
            "{tool:?}: {result:?}"
        );
        assert!(diagnostic["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("workspace source discovery failed: ")));
        assert!(
            result
                .data
                .as_ref()
                .and_then(|data| data.get("config"))
                .is_none(),
            "{tool:?}: {result:?}"
        );
    }
    fs::write(
        root.join("v8project.yaml"),
        "format: DESIGNER\nsource-set:\n  - name: main\n    type: CONFIGURATION\n    path: src\n",
    )
    .unwrap();
    let declared = submit_canonical(
        &runtime,
        root,
        ToolIdentity::Resolve,
        serde_json::json!({"at": "main:Configuration"}),
    );
    assert!(!declared.ok, "{declared:?}");
    assert_eq!(declared.diagnostics.len(), 1, "{declared:?}");
    assert_eq!(
        declared.diagnostics[0]["code"], "invalid_source",
        "{declared:?}"
    );
    assert_eq!(
        declared.diagnostics[0]["outcome"], "fixSource",
        "{declared:?}"
    );
    let data = declared.data.expect("the refusal names the declaration");
    assert_eq!(data["sourceSet"], "main");
    assert_eq!(data["path"], "src");
    drop(restore);

    fs::write(
        source.join("Configuration.xml"),
        r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration><Properties><Name>Demo</Name></Properties><ChildObjects/></Configuration></MetaDataObject>"#,
    )
    .unwrap();
    let recovered = submit_bootstrap(&runtime, root, serde_json::json!({}));
    assert!(recovered.ok, "{recovered:?}");
    assert_eq!(recovered.data.unwrap()["config"]["state"], "configured");
}
