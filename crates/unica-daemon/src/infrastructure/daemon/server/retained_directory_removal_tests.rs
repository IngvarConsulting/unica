use super::actor_capacity_tests::direct_v5;
use super::*;
use std::path::Path;
use unica_execution::invocation_store::ToolIdentity;
use unica_workspace::state_fs::StateDirectory as RetainedDirectoryCapability;

fn invoke_apply(
    runtime: &V5CanonicalInvocationRuntime,
    workspace: &Path,
    arguments: serde_json::Value,
) -> DomainResult {
    direct_v5(
        runtime,
        InvocationRequest::new(
            ToolIdentity::Apply,
            arguments,
            std::fs::canonicalize(workspace).unwrap().to_string_lossy(),
            7_000,
        )
        .unwrap(),
    )
    .unwrap()
}

fn object_fixture(unknown_sibling: bool) -> (tempfile::TempDir, std::path::PathBuf) {
    let workspace = tempfile::tempdir().unwrap();
    let source = std::fs::canonicalize(workspace.path()).unwrap().join("src");
    let payload = source.join("Documents/Order");
    std::fs::create_dir_all(payload.join("Ext")).unwrap();
    std::fs::create_dir_all(payload.join("Empty/Deep")).unwrap();
    let untouched = source.join("UnrelatedEmpty");
    std::fs::create_dir(&untouched).unwrap();
    if unknown_sibling {
        std::fs::create_dir_all(source.join("Documents/Unknown/Empty")).unwrap();
    }
    std::fs::write(
        workspace.path().join("v8project.yaml"),
        "format: DESIGNER\nsource-set:\n  - name: main\n    type: CONFIGURATION\n    path: src\n",
    )
    .unwrap();
    std::fs::write(
        source.join("Configuration.xml"),
        r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration><Properties><Name>Store</Name></Properties><ChildObjects><Document>Order</Document></ChildObjects></Configuration></MetaDataObject>"#,
    )
    .unwrap();
    let descriptor = source.join("Documents/Order.xml");
    std::fs::write(
        &descriptor,
        r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:app="http://v8.1c.ru/8.2/managed-application/core" xmlns:cfg="http://v8.1c.ru/8.1/data/enterprise/current-config" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xr="http://v8.1c.ru/8.3/xcf/readable" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" version="2.20"><Document uuid="11111111-1111-4111-8111-111111111111"><Properties><Name>Order</Name><Synonym/><Comment/></Properties><ChildObjects/></Document></MetaDataObject>"#,
    )
    .unwrap();
    let module = payload.join("Ext/ObjectModule.bsl");
    std::fs::write(&module, b"Procedure Execute() Export\nEndProcedure\n").unwrap();
    (workspace, source)
}

fn runtime() -> V5CanonicalInvocationRuntime {
    V5CanonicalInvocationRuntime::new(
        Arc::new(crate::infrastructure::daemon::v13_service::CanonicalV13ReadService::default()),
        Arc::new(TokioClock),
    )
}

fn removal_preview(runtime: &V5CanonicalInvocationRuntime, workspace: &Path) -> serde_json::Value {
    let preview = invoke_apply(
        runtime,
        workspace,
        serde_json::json!({"at":"main:Document.Order","ops":[{"op":"object.remove"}]}),
    );
    assert!(preview.ok, "{preview:?}");
    preview.data.unwrap()["executionToken"].clone()
}

#[test]
fn canonical_object_remove_removes_its_directories_and_preserves_unknown_siblings() {
    for unknown_sibling in [false, true] {
        let (workspace, source) = object_fixture(unknown_sibling);
        let payload = source.join("Documents/Order");
        let descriptor = source.join("Documents/Order.xml");
        let module = payload.join("Ext/ObjectModule.bsl");
        let untouched = source.join("UnrelatedEmpty");
        let before = unica_workspace::test_support::tree_snapshot(&source);
        let directory_paths = [
            payload.clone(),
            payload.join("Empty/Deep"),
            untouched.clone(),
        ];
        let identities = directory_paths
            .iter()
            .map(|path| RetainedDirectoryCapability::open(path).unwrap().identity())
            .collect::<Vec<_>>();
        let runtime = V5CanonicalInvocationRuntime::new(
            Arc::new(
                crate::infrastructure::daemon::v13_service::CanonicalV13ReadService::default(),
            ),
            Arc::new(TokioClock),
        );
        let preview = invoke_apply(
            &runtime,
            workspace.path(),
            serde_json::json!({"at":"main:Document.Order","ops":[{"op":"object.remove","args":{}}]}),
        );
        assert!(preview.ok, "{preview:?}");
        assert_eq!(
            unica_workspace::test_support::tree_snapshot(&source),
            before
        );
        for (path, identity) in directory_paths.iter().zip(&identities) {
            assert_eq!(
                RetainedDirectoryCapability::open(path).unwrap().identity(),
                *identity
            );
        }
        let token = preview.data.as_ref().unwrap()["executionToken"]
            .as_str()
            .unwrap();
        let published = invoke_apply(
            &runtime,
            workspace.path(),
            serde_json::json!({"executionToken":token}),
        );
        assert!(published.ok, "{published:?}");
        assert_eq!(published.data.as_ref().unwrap()["mode"], "published");
        assert!(!descriptor.exists());
        assert!(!module.exists());
        assert!(
            !payload.exists(),
            "canonical object.remove left its payload directories"
        );
        assert_eq!(source.join("Documents").exists(), unknown_sibling);
        if unknown_sibling {
            assert!(source.join("Documents/Unknown/Empty").is_dir());
        }
        assert_eq!(
            RetainedDirectoryCapability::open(&untouched)
                .unwrap()
                .identity(),
            identities[2]
        );
        assert!(!std::fs::read_to_string(source.join("Configuration.xml"))
            .unwrap()
            .contains("<Document>Order</Document>"));
        let successor = source.join("Documents/Order/NewOwnerEmpty");
        std::fs::create_dir_all(&successor).unwrap();
        let successor_identity = RetainedDirectoryCapability::open(&successor)
            .unwrap()
            .identity();
        let after = unica_workspace::test_support::tree_snapshot(&source);
        let replay = invoke_apply(
            &runtime,
            workspace.path(),
            serde_json::json!({"executionToken":token}),
        );
        assert_eq!(
            serde_json::to_value(&replay).unwrap(),
            serde_json::to_value(&published).unwrap()
        );
        assert_eq!(unica_workspace::test_support::tree_snapshot(&source), after);
        assert_eq!(
            RetainedDirectoryCapability::open(&successor)
                .unwrap()
                .identity(),
            successor_identity
        );
    }
}

#[test]
fn canonical_remove_preserves_generated_subtree_and_all_its_ancestors() {
    let (workspace, source) = object_fixture(false);
    let generated = source.join("Documents/Order/Ext/.build/owned-empty");
    std::fs::create_dir_all(&generated).unwrap();
    let paths = [
        source.join("Documents"),
        source.join("Documents/Order"),
        source.join("Documents/Order/Ext"),
        generated,
    ];
    let identities = paths
        .iter()
        .map(|path| RetainedDirectoryCapability::open(path).unwrap().identity())
        .collect::<Vec<_>>();
    let runtime = runtime();
    let token = removal_preview(&runtime, workspace.path());
    let result = invoke_apply(
        &runtime,
        workspace.path(),
        serde_json::json!({"executionToken":token}),
    );
    assert!(result.ok, "{result:?}");
    assert!(!source.join("Documents/Order.xml").exists());
    assert!(!source.join("Documents/Order/Ext/ObjectModule.bsl").exists());
    assert!(!source.join("Documents/Order/Empty").exists());
    for (path, identity) in paths.iter().zip(identities) {
        assert_eq!(
            RetainedDirectoryCapability::open(path).unwrap().identity(),
            identity
        );
    }
}

#[test]
fn canonical_remove_rejects_a_late_empty_directory_without_deleting_it() {
    let (workspace, source) = object_fixture(false);
    let runtime = runtime();
    let token = removal_preview(&runtime, workspace.path());
    let foreign = source.join("Documents/Order/late-empty");
    std::fs::create_dir(&foreign).unwrap();
    let identity = RetainedDirectoryCapability::open(&foreign)
        .unwrap()
        .identity();
    let before = unica_workspace::test_support::tree_snapshot(&source);
    let result = invoke_apply(
        &runtime,
        workspace.path(),
        serde_json::json!({"executionToken":token}),
    );
    assert!(!result.ok, "{result:?}");
    assert_eq!(result.diagnostics[0]["code"], "stale_revision");
    assert_eq!(
        unica_workspace::test_support::tree_snapshot(&source),
        before
    );
    assert_eq!(
        RetainedDirectoryCapability::open(&foreign)
            .unwrap()
            .identity(),
        identity
    );
}

#[test]
fn canonical_remove_restores_original_directories_and_cache_on_each_publication_failure() {
    use unica_workspace::compile_transaction::{
        set_retained_apply_failpoint, RetainedApplyFailpoint,
    };
    use unica_workspace::test_support::portable_permissions_for_test as portable_permissions;
    for failpoint in [
        RetainedApplyFailpoint::Source(1),
        RetainedApplyFailpoint::StateMarker,
        RetainedApplyFailpoint::AfterAllPostimages,
    ] {
        let (workspace, source) = object_fixture(false);
        let runtime = runtime();
        let token = removal_preview(&runtime, workspace.path());
        let paths = [
            source.join("Documents"),
            source.join("Documents/Order"),
            source.join("Documents/Order/Empty/Deep"),
        ];
        let identities = paths
            .iter()
            .map(|path| RetainedDirectoryCapability::open(path).unwrap().identity())
            .collect::<Vec<_>>();
        let permissions = paths
            .iter()
            .map(|path| portable_permissions(&std::fs::metadata(path).unwrap()))
            .collect::<Vec<_>>();
        let before = unica_workspace::test_support::tree_snapshot(&source);
        let cache = workspace.path().join(".build/unica");
        let cache_before = cache
            .exists()
            .then(|| unica_workspace::test_support::tree_snapshot(&cache));
        set_retained_apply_failpoint(failpoint);
        let result = invoke_apply(
            &runtime,
            workspace.path(),
            serde_json::json!({"executionToken":token}),
        );
        assert!(!result.ok, "{failpoint:?}: {result:?}");
        assert_eq!(
            unica_workspace::test_support::tree_snapshot(&source),
            before,
            "{failpoint:?}"
        );
        assert_eq!(
            cache
                .exists()
                .then(|| unica_workspace::test_support::tree_snapshot(&cache)),
            cache_before,
            "{failpoint:?}"
        );
        for ((path, identity), permissions) in paths.iter().zip(identities).zip(permissions) {
            assert_eq!(
                RetainedDirectoryCapability::open(path).unwrap().identity(),
                identity
            );
            assert!(permissions.matches(&std::fs::metadata(path).unwrap()));
        }
        assert!(std::fs::read_dir(&source).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".unica-apply-dir-")));
    }
}

#[test]
fn canonical_remove_keeps_foreign_public_directory_and_original_recovery_on_rollback_conflict() {
    use unica_workspace::compile_transaction::{
        set_retained_apply_before_rollback_hook, set_retained_apply_failpoint,
        RetainedApplyFailpoint,
    };
    let (workspace, source) = object_fixture(false);
    let runtime = runtime();
    let token = removal_preview(&runtime, workspace.path());
    let original_identity = RetainedDirectoryCapability::open(&source.join("Documents"))
        .unwrap()
        .identity();
    let foreign = source.join("Documents");
    set_retained_apply_before_rollback_hook(move || {
        std::fs::create_dir(&foreign).unwrap();
        std::fs::write(foreign.join("foreign.txt"), b"foreign owner").unwrap();
    });
    set_retained_apply_failpoint(RetainedApplyFailpoint::Source(1));
    let result = invoke_apply(
        &runtime,
        workspace.path(),
        serde_json::json!({"executionToken":token}),
    );
    assert!(!result.ok, "{result:?}");
    assert_eq!(
        result.diagnostics[0]["code"], "rollback_incomplete",
        "{result:?}"
    );
    assert_eq!(
        std::fs::read(source.join("Documents/foreign.txt")).unwrap(),
        b"foreign owner"
    );
    let recovery = std::fs::read_dir(&source)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".unica-apply-dir-")
        })
        .expect("original tree must remain recoverable");
    assert_eq!(
        RetainedDirectoryCapability::open(&recovery)
            .unwrap()
            .identity(),
        original_identity
    );
    assert_eq!(
        std::fs::read(recovery.join("Order/Ext/ObjectModule.bsl")).unwrap(),
        b"Procedure Execute() Export\nEndProcedure\n"
    );
    assert!(recovery.join("Order/Empty/Deep").is_dir());
}

/// Writers that synthesize synonyms need the configuration default language.
fn add_default_language(source: &Path) {
    let configuration = source.join("Configuration.xml");
    let text = std::fs::read_to_string(&configuration)
        .unwrap()
        .replace(
            "<Name>Store</Name>",
            "<Name>Store</Name><DefaultLanguage>Language.Русский</DefaultLanguage>",
        )
        .replace(
            "<ChildObjects>",
            "<ChildObjects><Language>Русский</Language>",
        );
    std::fs::write(configuration, text).unwrap();
    std::fs::create_dir(source.join("Languages")).unwrap();
    std::fs::write(source.join("Languages/Русский.xml"), r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Language uuid="33333333-3333-4333-8333-333333333333"><Properties><Name>Русский</Name><Comment/><LanguageCode>ru</LanguageCode></Properties></Language></MetaDataObject>"#).unwrap();
}

#[test]
fn canonical_form_remove_deletes_its_payload_directories_and_only_its_collection() {
    for unknown_sibling in [false, true] {
        let (workspace, source) = object_fixture(false);
        add_default_language(&source);
        let owner = source.join("Documents/Order.xml");
        let text = std::fs::read_to_string(&owner).unwrap().replace(
            "<Comment/>",
            "<Comment/><DefaultObjectForm/><DefaultListForm/><DefaultChoiceForm/>",
        );
        std::fs::write(&owner, text).unwrap();
        let runtime = runtime();
        let add = invoke_apply(
            &runtime,
            workspace.path(),
            serde_json::json!({"at":"main:Document.Order","ops":[{"op":"form.add","args":{"items":[{"name":"Main","type":"ObjectForm"}]}}]}),
        );
        assert!(add.ok, "{add:?}");
        let published = invoke_apply(
            &runtime,
            workspace.path(),
            serde_json::json!({"executionToken":add.data.unwrap()["executionToken"]}),
        );
        assert!(published.ok, "{published:?}");
        let forms = source.join("Documents/Order/Forms");
        std::fs::create_dir_all(forms.join("Main/Ext/Form/Items/Empty")).unwrap();
        let other = forms.join("Unrelated/Empty");
        let other_identity = if unknown_sibling {
            std::fs::create_dir_all(&other).unwrap();
            Some(
                RetainedDirectoryCapability::open(&other)
                    .unwrap()
                    .identity(),
            )
        } else {
            None
        };
        let owner_module = source.join("Documents/Order/Ext/ObjectModule.bsl");
        let owner_bytes = std::fs::read(&owner_module).unwrap();
        let before = unica_workspace::test_support::tree_snapshot(&source);
        let preview = invoke_apply(
            &runtime,
            workspace.path(),
            serde_json::json!({"at":"main:Document.Order.Form.Main","ops":[{"op":"form.remove"}]}),
        );
        assert!(preview.ok, "{preview:?}");
        assert_eq!(
            unica_workspace::test_support::tree_snapshot(&source),
            before
        );
        assert!(forms.join("Main/Ext/Form/Items/Empty").is_dir());
        let published = invoke_apply(
            &runtime,
            workspace.path(),
            serde_json::json!({"executionToken":preview.data.unwrap()["executionToken"]}),
        );
        assert!(published.ok, "{published:?}");
        assert_eq!(forms.exists(), unknown_sibling);
        assert!(!forms.join("Main").exists());
        if let Some(identity) = other_identity {
            assert_eq!(
                RetainedDirectoryCapability::open(&other)
                    .unwrap()
                    .identity(),
                identity
            );
        }
        assert_eq!(std::fs::read(owner_module).unwrap(), owner_bytes);
        assert!(source.join("Documents/Order/Empty/Deep").is_dir());
        assert!(owner.exists());
    }
}

#[test]
fn canonical_remove_preserves_a_foreign_entry_added_to_displaced_tree() {
    use unica_workspace::compile_transaction::set_retained_apply_before_post_validation_hook;
    let (workspace, source) = object_fixture(false);
    let runtime = runtime();
    let token = removal_preview(&runtime, workspace.path());
    let original_identity = RetainedDirectoryCapability::open(&source.join("Documents"))
        .unwrap()
        .identity();
    let moved_root = source.clone();
    set_retained_apply_before_post_validation_hook(move || {
        let recovery = std::fs::read_dir(&moved_root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".unica-apply-dir-")
            })
            .unwrap();
        std::fs::create_dir(recovery.join("late-foreign-empty")).unwrap();
        std::fs::write(recovery.join("late-foreign.txt"), b"new owner bytes").unwrap();
    });
    let result = invoke_apply(
        &runtime,
        workspace.path(),
        serde_json::json!({"executionToken":token}),
    );
    assert!(!result.ok, "{result:?}");
    assert_eq!(
        result.diagnostics[0]["code"], "rollback_incomplete",
        "{result:?}"
    );
    let recovery = std::fs::read_dir(&source)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".unica-apply-dir-")
        })
        .unwrap();
    assert_eq!(
        RetainedDirectoryCapability::open(&recovery)
            .unwrap()
            .identity(),
        original_identity
    );
    assert_eq!(
        std::fs::read(recovery.join("late-foreign.txt")).unwrap(),
        b"new owner bytes"
    );
    assert!(recovery.join("late-foreign-empty").is_dir());
    assert!(recovery.join("Order/Empty/Deep").is_dir());
    assert_eq!(
        std::fs::read(recovery.join("Order/Ext/ObjectModule.bsl")).unwrap(),
        b"Procedure Execute() Export\nEndProcedure\n"
    );
}

/// Every directory under `root`, so empty template directories are visible.
fn directory_set(root: &Path) -> std::collections::BTreeSet<std::path::PathBuf> {
    fn visit(
        root: &Path,
        current: &Path,
        output: &mut std::collections::BTreeSet<std::path::PathBuf>,
    ) {
        for entry in std::fs::read_dir(current).unwrap() {
            let path = entry.unwrap().path();
            if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                output.insert(path.strip_prefix(root).unwrap().to_path_buf());
                visit(root, &path, output);
            }
        }
    }
    let mut output = std::collections::BTreeSet::new();
    visit(root, root, &mut output);
    output
}

/// `Document.Order` with a spreadsheet, a DCS and a binary template. The
/// spreadsheet payload also carries an empty nested directory.
fn template_fixture() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    V5CanonicalInvocationRuntime,
) {
    let (workspace, source) = object_fixture(false);
    add_default_language(&source);
    let runtime = runtime();
    let add = invoke_apply(
        &runtime,
        workspace.path(),
        serde_json::json!({"at":"main:Document.Order","ops":[{"op":"template.add","args":{"items":[
            {"name":"Sheet","templateType":"SpreadsheetDocument"},
            {"name":"Schema","templateType":"DataCompositionSchema"}
        ]}}]}),
    );
    assert!(add.ok, "{add:?}");
    let published = invoke_apply(
        &runtime,
        workspace.path(),
        serde_json::json!({"executionToken":add.data.unwrap()["executionToken"]}),
    );
    assert!(published.ok, "{published:?}");
    let templates = source.join("Documents/Order/Templates");
    // The binary template is the sheet descriptor with another identity;
    // its registration follows the sheet one in the owner.
    let sheet = std::fs::read_to_string(templates.join("Sheet.xml")).unwrap();
    let uuid_start = sheet.find("uuid=\"").unwrap() + "uuid=\"".len();
    let uuid = &sheet[uuid_start..uuid_start + 36];
    let data = sheet
        .replace(uuid, "22222222-2222-4222-8222-222222222222")
        .replace("<Name>Sheet</Name>", "<Name>Data</Name>")
        .replace(
            "<TemplateType>SpreadsheetDocument</TemplateType>",
            "<TemplateType>BinaryData</TemplateType>",
        );
    assert_ne!(data, sheet);
    std::fs::write(templates.join("Data.xml"), data).unwrap();
    std::fs::create_dir_all(templates.join("Data/Ext")).unwrap();
    std::fs::write(
        templates.join("Data/Ext/Template.bin"),
        b"\x00\x01binary\xff",
    )
    .unwrap();
    let owner = source.join("Documents/Order.xml");
    let text = std::fs::read_to_string(&owner).unwrap();
    assert_eq!(text.matches("<Template>Sheet</Template>").count(), 1);
    std::fs::write(
        &owner,
        text.replace(
            "<Template>Sheet</Template>",
            "<Template>Sheet</Template><Template>Data</Template>",
        ),
    )
    .unwrap();
    std::fs::create_dir_all(templates.join("Sheet/Ext/Empty/Deep")).unwrap();
    (workspace, source, runtime)
}

fn template_removal_preview(
    runtime: &V5CanonicalInvocationRuntime,
    workspace: &Path,
    name: &str,
) -> serde_json::Value {
    let at = format!("main:Document.Order.Template.{name}");
    let preview = invoke_apply(
        runtime,
        workspace,
        serde_json::json!({"at":at,"ops":[{"op":"template.remove","args":{"at":at}}]}),
    );
    assert!(preview.ok, "{name}: {preview:?}");
    assert_eq!(preview.data.as_ref().unwrap()["mode"], "preview");
    preview.data.unwrap()["executionToken"].clone()
}

/// rule: INV.SOURCE.WHOLE-TEMPLATE-REMOVAL
#[test]
fn canonical_template_remove_deletes_its_payload_directories_and_only_its_collection() {
    for foreign_entry in [false, true] {
        let (workspace, source, runtime) = template_fixture();
        let templates = source.join("Documents/Order/Templates");
        let foreign = templates.join("Unrelated/Empty");
        if foreign_entry {
            std::fs::create_dir_all(&foreign).unwrap();
            std::fs::write(templates.join("notes.txt"), b"foreign owner").unwrap();
        }
        let owner_module = source.join("Documents/Order/Ext/ObjectModule.bsl");
        let owner_bytes = std::fs::read(&owner_module).unwrap();
        let order = ["Sheet", "Schema", "Data"];
        for (index, name) in order.iter().copied().enumerate() {
            let remaining = &order[index + 1..];
            let payload = templates.join(name);
            assert!(payload.join("Ext").is_dir(), "{name}");
            let neighbors = remaining
                .iter()
                .map(|other| {
                    let path = templates.join(other);
                    let identity = RetainedDirectoryCapability::open(&path).unwrap().identity();
                    (path, identity)
                })
                .collect::<Vec<_>>();
            let before = unica_workspace::test_support::tree_snapshot(&source);
            let directories = directory_set(&source);
            let token = template_removal_preview(&runtime, workspace.path(), name);
            assert_eq!(
                unica_workspace::test_support::tree_snapshot(&source),
                before
            );
            assert_eq!(directory_set(&source), directories, "{name}: preview wrote");
            let published = invoke_apply(
                &runtime,
                workspace.path(),
                serde_json::json!({"executionToken":token}),
            );
            assert!(published.ok, "{name}: {published:?}");
            assert_eq!(published.data.as_ref().unwrap()["mode"], "published");
            assert!(!payload.exists(), "{name}: payload directories remain");
            assert!(!templates.join(format!("{name}.xml")).exists());
            assert_eq!(
                templates.exists(),
                foreign_entry || !remaining.is_empty(),
                "{name}: collection"
            );
            for (path, identity) in &neighbors {
                assert_eq!(
                    RetainedDirectoryCapability::open(path).unwrap().identity(),
                    *identity,
                    "{name}: neighbor {path:?}"
                );
            }
            let removed_directories = directories
                .difference(&directory_set(&source))
                .cloned()
                .collect::<Vec<_>>();
            let payload_relative = payload.strip_prefix(&source).unwrap();
            assert!(removed_directories.iter().all(|path| {
                path.starts_with(payload_relative)
                    || (remaining.is_empty()
                        && !foreign_entry
                        && path == templates.strip_prefix(&source).unwrap())
            }));
        }
        assert_eq!(std::fs::read(&owner_module).unwrap(), owner_bytes);
        assert!(source.join("Documents/Order/Empty/Deep").is_dir());
        assert!(!std::fs::read_to_string(source.join("Documents/Order.xml"))
            .unwrap()
            .contains("<Template>"));
        if foreign_entry {
            assert!(foreign.is_dir());
            assert_eq!(
                std::fs::read(templates.join("notes.txt")).unwrap(),
                b"foreign owner"
            );
        }
    }
}

/// rule: INV.SOURCE.WHOLE-TEMPLATE-REMOVAL
#[test]
fn canonical_template_remove_rejects_a_late_entry_in_its_payload_without_deleting_it() {
    for late_file in [false, true] {
        let (workspace, source, runtime) = template_fixture();
        let token = template_removal_preview(&runtime, workspace.path(), "Sheet");
        let late = source.join("Documents/Order/Templates/Sheet/Ext/late");
        if late_file {
            std::fs::write(&late, b"late owner").unwrap();
        } else {
            std::fs::create_dir(&late).unwrap();
        }
        let before = unica_workspace::test_support::tree_snapshot(&source);
        let directories = directory_set(&source);
        let result = invoke_apply(
            &runtime,
            workspace.path(),
            serde_json::json!({"executionToken":token}),
        );
        assert!(!result.ok, "{result:?}");
        assert_eq!(result.diagnostics[0]["code"], "stale_revision");
        assert_eq!(
            unica_workspace::test_support::tree_snapshot(&source),
            before
        );
        assert_eq!(directory_set(&source), directories);
    }
}

#[test]
fn canonical_template_remove_rejects_a_late_entry_in_its_emptied_collection() {
    for late_file in [false, true] {
        let (workspace, source, runtime) = template_fixture();
        for name in ["Sheet", "Schema"] {
            let token = template_removal_preview(&runtime, workspace.path(), name);
            let published = invoke_apply(
                &runtime,
                workspace.path(),
                serde_json::json!({"executionToken":token}),
            );
            assert!(published.ok, "{published:?}");
        }
        // The last template plans its collection away; a later foreign entry
        // there makes the plan stale instead of being deleted with it.
        let token = template_removal_preview(&runtime, workspace.path(), "Data");
        let late = source.join("Documents/Order/Templates/late");
        if late_file {
            std::fs::write(&late, b"late owner").unwrap();
        } else {
            std::fs::create_dir(&late).unwrap();
        }
        let before = unica_workspace::test_support::tree_snapshot(&source);
        let directories = directory_set(&source);
        let result = invoke_apply(
            &runtime,
            workspace.path(),
            serde_json::json!({"executionToken":token}),
        );
        assert!(!result.ok, "{result:?}");
        assert_eq!(result.diagnostics[0]["code"], "stale_revision");
        assert_eq!(
            unica_workspace::test_support::tree_snapshot(&source),
            before
        );
        assert_eq!(directory_set(&source), directories);
    }
}

/// rule: INV.SOURCE.WHOLE-TEMPLATE-REMOVAL
#[test]
fn canonical_template_remove_restores_its_directories_on_each_publication_failure() {
    use unica_workspace::compile_transaction::{
        set_retained_apply_failpoint, RetainedApplyFailpoint,
    };
    for failpoint in [
        RetainedApplyFailpoint::Source(1),
        RetainedApplyFailpoint::StateMarker,
        RetainedApplyFailpoint::AfterAllPostimages,
    ] {
        let (workspace, source, runtime) = template_fixture();
        // The last template takes its collection along; a rollback must
        // bring back both levels with their identities.
        for name in ["Sheet", "Schema"] {
            let token = template_removal_preview(&runtime, workspace.path(), name);
            let published = invoke_apply(
                &runtime,
                workspace.path(),
                serde_json::json!({"executionToken":token}),
            );
            assert!(published.ok, "{published:?}");
        }
        let templates = source.join("Documents/Order/Templates");
        let paths = [templates.clone(), templates.join("Data/Ext")];
        let identities = paths
            .iter()
            .map(|path| RetainedDirectoryCapability::open(path).unwrap().identity())
            .collect::<Vec<_>>();
        let token = template_removal_preview(&runtime, workspace.path(), "Data");
        let before = unica_workspace::test_support::tree_snapshot(&source);
        let directories = directory_set(&source);
        set_retained_apply_failpoint(failpoint);
        let result = invoke_apply(
            &runtime,
            workspace.path(),
            serde_json::json!({"executionToken":token}),
        );
        assert!(!result.ok, "{failpoint:?}: {result:?}");
        assert_eq!(
            unica_workspace::test_support::tree_snapshot(&source),
            before,
            "{failpoint:?}"
        );
        assert_eq!(directory_set(&source), directories, "{failpoint:?}");
        for (path, identity) in paths.iter().zip(identities) {
            assert_eq!(
                RetainedDirectoryCapability::open(path).unwrap().identity(),
                identity,
                "{failpoint:?}: {path:?}"
            );
        }
        // The restored state is the one a new plan removes completely.
        let token = template_removal_preview(&runtime, workspace.path(), "Data");
        let retried = invoke_apply(
            &runtime,
            workspace.path(),
            serde_json::json!({"executionToken":token}),
        );
        assert!(retried.ok, "{failpoint:?}: {retried:?}");
        assert!(!templates.exists(), "{failpoint:?}");
    }
}

fn common_template_fixture(report_schema: bool) -> (tempfile::TempDir, std::path::PathBuf) {
    let workspace = tempfile::tempdir().unwrap();
    let source = std::fs::canonicalize(workspace.path()).unwrap().join("src");
    let payload = source.join("CommonTemplates/Print");
    std::fs::create_dir_all(payload.join("Ext")).unwrap();
    std::fs::create_dir_all(source.join("Subsystems")).unwrap();
    std::fs::create_dir_all(source.join("CommonModules/Printing/Ext")).unwrap();
    std::fs::write(
        workspace.path().join("v8project.yaml"),
        "format: DESIGNER\nsource-set:\n  - name: main\n    type: CONFIGURATION\n    path: src\n",
    )
    .unwrap();
    let report = if report_schema {
        "<Report>Sales</Report>"
    } else {
        ""
    };
    std::fs::write(
        source.join("Configuration.xml"),
        format!(r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration><Properties><Name>Store</Name></Properties><ChildObjects><Subsystem>Sales</Subsystem><CommonTemplate>Print</CommonTemplate><CommonModule>Printing</CommonModule>{report}</ChildObjects></Configuration></MetaDataObject>"#),
    )
    .unwrap();
    std::fs::write(
        source.join("CommonTemplates/Print.xml"),
        r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" version="2.20"><CommonTemplate uuid="1f0e0000-0000-4000-8000-000000000107"><Properties><Name>Print</Name><Synonym/><Comment/><TemplateType>SpreadsheetDocument</TemplateType></Properties></CommonTemplate></MetaDataObject>"#,
    )
    .unwrap();
    std::fs::write(
        payload.join("Ext/Template.xml"),
        r#"<document xmlns="http://v8.1c.ru/8.2/data/spreadsheet"/>"#,
    )
    .unwrap();
    std::fs::write(
        source.join("Subsystems/Sales.xml"),
        r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:xr="http://v8.1c.ru/8.3/xcf/readable" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" version="2.20"><Subsystem uuid="00000000-0000-4000-8000-000000001832"><Properties><Name>Sales</Name><Synonym/><Comment/><IncludeHelpInContents>false</IncludeHelpInContents><IncludeInCommandInterface>true</IncludeInCommandInterface><UseOneCommand>false</UseOneCommand><Explanation/><Picture/><Content><xr:Item xsi:type="xr:MDObjectRef">CommonTemplate.Print</xr:Item></Content></Properties><ChildObjects/></Subsystem></MetaDataObject>"#,
    )
    .unwrap();
    std::fs::write(
        source.join("CommonModules/Printing.xml"),
        r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><CommonModule uuid="22222222-2222-4222-8222-222222222222"><Properties><Name>Printing</Name><Synonym/><Comment/><Server>true</Server></Properties></CommonModule></MetaDataObject>"#,
    )
    .unwrap();
    std::fs::write(
        source.join("CommonModules/Printing/Ext/Module.bsl"),
        "Function Layout() Export\n\tReturn ПолучитьОбщийМакет(\"Print\");\nEndFunction\n",
    )
    .unwrap();
    if report_schema {
        std::fs::create_dir_all(source.join("Reports")).unwrap();
        std::fs::write(
            source.join("Reports/Sales.xml"),
            r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Report uuid="33333333-3333-4333-8333-333333333333"><Properties><Name>Sales</Name><Synonym/><Comment/><MainDataCompositionSchema>CommonTemplate.Print</MainDataCompositionSchema></Properties><ChildObjects/></Report></MetaDataObject>"#,
        )
        .unwrap();
    }
    (workspace, source)
}

#[test]
fn canonical_object_remove_takes_a_common_template_with_its_payload_and_registrations() {
    let (workspace, source) = common_template_fixture(false);
    let before = unica_workspace::test_support::tree_snapshot(&source);
    let runtime = runtime();
    let preview = invoke_apply(
        &runtime,
        workspace.path(),
        serde_json::json!({"at":"main:CommonTemplate.Print","ops":[{"op":"object.remove","args":{}}]}),
    );
    assert!(preview.ok, "{preview:?}");
    assert_eq!(
        unica_workspace::test_support::tree_snapshot(&source),
        before
    );
    let code = preview
        .warnings
        .iter()
        .find(|warning| warning["code"] == "code_references")
        .expect("the plan names the code that takes the template");
    assert_eq!(code["references"][0]["at"], "main:CommonModule.Printing");
    assert_eq!(code["references"][0]["line"], 2);
    let cleaned = preview
        .warnings
        .iter()
        .find(|warning| warning["code"] == "composition_cleaned")
        .expect("the plan names the subsystem it cleans");
    assert_eq!(cleaned["entries"][0]["at"], "main:Subsystem.Sales");
    let token = preview.data.as_ref().unwrap()["executionToken"]
        .as_str()
        .unwrap();
    let published = invoke_apply(
        &runtime,
        workspace.path(),
        serde_json::json!({"executionToken":token}),
    );
    assert!(published.ok, "{published:?}");
    assert!(!source.join("CommonTemplates").exists());
    let configuration = std::fs::read_to_string(source.join("Configuration.xml")).unwrap();
    assert!(!configuration.contains("<CommonTemplate>"));
    assert!(configuration.contains("<CommonModule>Printing</CommonModule>"));
    let subsystem = std::fs::read_to_string(source.join("Subsystems/Sales.xml")).unwrap();
    assert!(!subsystem.contains("CommonTemplate.Print"));
    // Code that took the template by name is left as it is.
    assert!(
        std::fs::read_to_string(source.join("CommonModules/Printing/Ext/Module.bsl"))
            .unwrap()
            .contains("ПолучитьОбщийМакет(\"Print\")")
    );
}

#[test]
fn canonical_object_remove_refuses_a_common_template_other_metadata_names() {
    let (workspace, source) = common_template_fixture(true);
    let before = unica_workspace::test_support::tree_snapshot(&source);
    let refused = invoke_apply(
        &runtime(),
        workspace.path(),
        serde_json::json!({"at":"main:CommonTemplate.Print","ops":[{"op":"object.remove","args":{}}]}),
    );
    assert!(!refused.ok);
    assert_eq!(refused.diagnostics[0]["code"], "invalid_state");
    let message = refused.diagnostics[0]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(message.contains("referenced by other metadata"));
    assert!(message.contains("`main:Report.Sales`"));
    assert_eq!(
        unica_workspace::test_support::tree_snapshot(&source),
        before
    );
}

#[test]
fn document_removal_previews_and_cleans_common_attribute_and_form_settings() {
    check_document_removal_with_cleanups(false);
}

/// rule: INV.SOURCE.STAGED-REFERENCE-SNAPSHOT
#[test]
fn staged_document_removal_previews_and_cleans_common_attribute_and_form_settings() {
    check_document_removal_with_cleanups(true);
}

fn check_document_removal_with_cleanups(staged: bool) {
    let (workspace, source) = object_fixture(false);
    let attribute = source.join("CommonAttributes/Probe.xml");
    let form = source.join("CommonForms/Window/Ext/Form.xml");
    for path in [&attribute, &form] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    }
    let attr_entry =
        "<xr:Item><xr:Metadata>Document.Order</xr:Metadata><xr:Use>DontUse</xr:Use></xr:Item>";
    let attr_xml = format!(
        "<MetaDataObject xmlns=\"http://v8.1c.ru/8.3/MDClasses\" xmlns:xr=\"http://v8.1c.ru/8.3/xcf/readable\"><CommonAttribute><Properties><Name>Probe</Name><Content>{attr_entry}<xr:Item><xr:Metadata>Document.Other</xr:Metadata><xr:Use>Use</xr:Use></xr:Item></Content></Properties></CommonAttribute></MetaDataObject>"
    );
    let form_entry = "<Item><Command>Document.Order.StandardCommand.CreateBasedOn</Command><Type>Auto</Type><DefaultVisible>false</DefaultVisible></Item>";
    let form_xml = format!(
        "<Form xmlns=\"http://v8.1c.ru/8.3/xcf/logform\"><CommandInterface><CommandBar>{form_entry}<Item><Command>Document.Other.StandardCommand.CreateBasedOn</Command><DefaultVisible>false</DefaultVisible></Item></CommandBar></CommandInterface></Form>"
    );
    std::fs::write(&attribute, &attr_xml).unwrap();
    std::fs::write(&form, &form_xml).unwrap();
    let module = source.join("CommonModules/Printing/Ext/Module.bsl");
    std::fs::create_dir_all(module.parent().unwrap()).unwrap();
    let bsl = "Function QueryText() Export\n    Return \"SELECT * FROM Document.\" + \"Order\";\n    // Document.Order\nEndFunction\n";
    std::fs::write(&module, bsl).unwrap();
    if staged {
        git_fixture(workspace.path(), &["init", "--quiet"]);
        git_fixture(workspace.path(), &["add", "--", "src"]);
    }
    let runtime = runtime();
    let preview = invoke_apply(
        &runtime,
        workspace.path(),
        serde_json::json!({
            "at":"main:Document.Order", "ops":[{"op":"object.remove"}]
        }),
    );
    assert!(preview.ok, "{preview:?}");
    let code = preview
        .warnings
        .iter()
        .find(|warning| warning["code"] == "code_references")
        .expect("preview reports the reference in the joined query text");
    assert_eq!(
        code["references"],
        serde_json::json!([{
            "at": "main:CommonModule.Printing",
            "line": 2
        }])
    );
    let warnings = preview
        .warnings
        .iter()
        .find(|item| item["code"] == "composition_cleaned")
        .unwrap();
    let entries = warnings["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(
        entries
            .iter()
            .any(|entry| entry["at"] == "main:CommonAttribute.Probe"
                && entry["property"] == "Content"),
        "{entries:?}"
    );
    assert!(
        entries
            .iter()
            .any(|entry| entry["at"] == "main:CommonForm.Window"
                && entry["property"] == "CommandInterface"),
        "{entries:?}"
    );
    assert_eq!(std::fs::read_to_string(&attribute).unwrap(), attr_xml);
    assert_eq!(std::fs::read_to_string(&form).unwrap(), form_xml);
    let applied = invoke_apply(
        &runtime,
        workspace.path(),
        serde_json::json!({
            "executionToken": preview.data.unwrap()["executionToken"]
        }),
    );
    assert!(applied.ok, "{applied:?}");
    assert_eq!(std::fs::read_to_string(module).unwrap(), bsl);
    assert!(!source.join("Documents/Order.xml").exists());
    assert_eq!(
        std::fs::read_to_string(attribute).unwrap(),
        attr_xml.replace(attr_entry, "")
    );
    assert_eq!(
        std::fs::read_to_string(form).unwrap(),
        form_xml.replace(form_entry, "")
    );
}

fn git_fixture(workspace: &Path, arguments: &[&str]) {
    let output = std::process::Command::new("git")
        .current_dir(workspace)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn catalog_fixture() -> (tempfile::TempDir, std::path::PathBuf) {
    let (workspace, source) = object_fixture(false);
    // Both fixtures use a registered metadata object with an object module.
    std::fs::rename(source.join("Documents"), source.join("Catalogs")).unwrap();
    for path in ["Configuration.xml", "Catalogs/Order.xml"] {
        let file = source.join(path);
        let bytes = std::fs::read_to_string(&file)
            .unwrap()
            .replace("<Document", "<Catalog")
            .replace("</Document>", "</Catalog>");
        std::fs::write(file, bytes).unwrap();
    }
    (workspace, source)
}

fn catalog_removal() -> serde_json::Value {
    serde_json::json!({"at":"main:Catalog.Order","ops":[{"op":"object.remove"}]})
}

fn preview_catalog(runtime: &V5CanonicalInvocationRuntime, workspace: &Path) -> serde_json::Value {
    let result = invoke_apply(runtime, workspace, catalog_removal());
    assert!(result.ok, "{result:?}");
    result.data.unwrap()["executionToken"].clone()
}

/// rule: INV.SOURCE.REVISION-PROJECTION-CAPTURE-EQUALITY
#[test]
fn external_save_changes_both_a_pending_removal_and_the_next_preview() {
    let (workspace, source) = catalog_fixture();
    let runtime = runtime();
    let pending = source.join("Catalogs/Audit.xml");
    let other_catalog = std::fs::read_to_string(source.join("Catalogs/Order.xml"))
        .unwrap()
        .replace("<Name>Order</Name>", "<Name>Audit</Name>")
        .replace("11111111-1111-4111-8111-111111111111", "22222222-2222-4222-8222-222222222222")
        .replace("<ChildObjects/>", r#"<ChildObjects><Attribute uuid="33333333-3333-4333-8333-333333333333"><Properties><Name>Source</Name><Type><v8:Type>cfg:CatalogRef.Other</v8:Type></Type></Properties></Attribute></ChildObjects>"#);
    std::fs::write(&pending, &other_catalog).unwrap();
    let config = source.join("Configuration.xml");
    let registration = std::fs::read_to_string(&config)
        .unwrap()
        .replace("</ChildObjects>", "<Catalog>Audit</Catalog></ChildObjects>");
    std::fs::write(&config, &registration).unwrap();
    let token = preview_catalog(&runtime, workspace.path());

    let modified = std::fs::metadata(&pending).unwrap().modified().unwrap();
    let changed = other_catalog.replace("cfg:CatalogRef.Other", "cfg:CatalogRef.Order");
    assert_ne!(changed, other_catalog);
    assert_eq!(changed.len(), other_catalog.len());
    std::fs::write(&pending, &changed).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&pending)
        .unwrap()
        .set_modified(modified)
        .unwrap();

    let stale = invoke_apply(
        &runtime,
        workspace.path(),
        serde_json::json!({"executionToken":token}),
    );
    assert!(!stale.ok, "{stale:?}");
    assert_eq!(stale.diagnostics[0]["code"], "stale_revision");
    let next = invoke_apply(&runtime, workspace.path(), catalog_removal());
    assert!(!next.ok, "{next:?}");
    assert_eq!(next.diagnostics[0]["code"], "invalid_state");
    assert!(next.diagnostics[0]["message"]
        .as_str()
        .unwrap()
        .contains("Catalog.Audit"));
    assert!(source.join("Catalogs/Order.xml").is_file());
    assert_eq!(std::fs::read_to_string(config).unwrap(), registration);
    assert_eq!(std::fs::read_to_string(pending).unwrap(), changed);
}

#[test]
fn first_removal_reuses_reference_search_observations() {
    use unica_workspace::test_support::retained_read_probe::{RetainedRead, RetainedReadProbe};

    let (workspace, source) = catalog_fixture();
    let relative = Path::new("CommonModules/Unrelated/Ext/Module.bsl");
    let module = source.join(relative);
    std::fs::create_dir_all(module.parent().unwrap()).unwrap();
    std::fs::write(&module, "Procedure Unrelated() Export\nEndProcedure\n").unwrap();
    let reader = source.join("CommonModules/Reader/Ext/Module.bsl");
    std::fs::create_dir_all(reader.parent().unwrap()).unwrap();
    std::fs::write(&reader, "Procedure Reader() Export\nEndProcedure\n").unwrap();
    git_fixture(workspace.path(), &["init", "--quiet"]);
    git_fixture(workspace.path(), &["add", "--", "src"]);
    let runtime = runtime();
    let request = InvocationRequest::new(
        ToolIdentity::Search,
        serde_json::json!({"corpus":"references","at":"main:Catalog.Order"}),
        std::fs::canonicalize(workspace.path())
            .unwrap()
            .to_string_lossy(),
        7_000,
    )
    .unwrap();
    let search = runtime
        .bind(request)
        .unwrap()
        .prepare()
        .unwrap()
        .execute(CancellationToken::new())
        .unwrap();
    assert!(search.ok, "{search:?}");

    std::fs::write(
        &reader,
        r#"Function QueryText() Export
    Return "SELECT * FROM Catalog." + "Order";
EndFunction
"#,
    )
    .unwrap();
    let probe = RetainedReadProbe::watch(&source);
    let preview = invoke_apply(&runtime, workspace.path(), catalog_removal());
    assert!(preview.ok, "{preview:?}");
    assert!(
        !preview
            .warnings
            .iter()
            .any(|warning| warning["code"] == "code_references"),
        "{preview:?}"
    );
    let token = preview.data.unwrap()["executionToken"].clone();
    let applied = invoke_apply(
        &runtime,
        workspace.path(),
        serde_json::json!({"executionToken":token}),
    );
    assert!(applied.ok, "{applied:?}");
    assert!(!source.join("Catalogs/Order.xml").exists());
    assert!(module.is_file());
    let reads = probe.take();
    assert!(
        !reads.contains(&RetainedRead::Listed(relative.parent().unwrap().to_owned())),
        "{reads:?}"
    );
    assert!(
        !reads.contains(&RetainedRead::Opened(relative.to_owned())),
        "{reads:?}"
    );
}

/// rule: INV.SOURCE.REVISION-PROJECTION-CAPTURE-EQUALITY
#[test]
fn adding_a_subsystem_parent_invalidates_removal_with_a_preexisting_nested_reference() {
    if !unica_workspace::read::ObservedSourceTree::is_available() {
        return;
    }
    for late in [false, true] {
        let (workspace, source) = catalog_fixture();
        let nested = source.join("Subsystems/Root/Subsystems/Nested.xml");
        std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
        std::fs::write(
        nested,
        r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses"><Subsystem><Properties><Name>Nested</Name><Content><Item>Catalog.Order</Item></Content></Properties></Subsystem></MetaDataObject>"#,
    )
    .unwrap();
        let runtime = runtime();
        let token = preview_catalog(&runtime, workspace.path());
        let parent = source.join(if late {
            "Subsystems/Root.XML"
        } else {
            "Subsystems/Root.xml"
        });
        let external_edit = move || {
            std::fs::write(
        parent,
        r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses"><Subsystem><Properties><Name>Root</Name><Content/></Properties></Subsystem></MetaDataObject>"#,
    ).unwrap()
        };
        if late {
            unica_workspace::compile_transaction::set_retained_apply_before_post_validation_hook(
                external_edit,
            );
        } else {
            external_edit();
        }
        let result = invoke_apply(
            &runtime,
            workspace.path(),
            serde_json::json!({"executionToken":token}),
        );
        assert!(!result.ok, "{result:?}");
        assert_eq!(result.diagnostics[0]["code"], "stale_revision");
        assert!(source.join("Catalogs/Order.xml").is_file());
    }
}

/// rule: INV.SOURCE.STAGED-REFERENCE-SNAPSHOT
#[test]
fn git_removal_refuses_dirty_targets_and_stage_changes() {
    for change_snapshot in [false, true] {
        let (workspace, source) = catalog_fixture();
        git_fixture(workspace.path(), &["init", "--quiet"]);
        git_fixture(workspace.path(), &["add", "--", "src"]);
        let descriptor = source.join("Catalogs/Order.xml");
        let original = std::fs::read_to_string(&descriptor).unwrap();
        let edited = original.replace("<Name>Order</Name>", "<Name>Changed</Name>");
        assert_ne!(original, edited);
        if !change_snapshot {
            std::fs::write(&descriptor, &edited).unwrap();
        }
        let runtime = runtime();
        let token = preview_catalog(&runtime, workspace.path());
        if change_snapshot {
            std::fs::write(source.join("Unrelated.xml"), "<External/>").unwrap();
            git_fixture(workspace.path(), &["add", "--", "src/Unrelated.xml"]);
        }
        let applied = invoke_apply(
            &runtime,
            workspace.path(),
            serde_json::json!({"executionToken":token}),
        );
        assert!(!applied.ok, "{applied:?}");
        assert_eq!(applied.diagnostics[0]["code"], "stale_revision");
        let expected = if change_snapshot { &original } else { &edited };
        assert_eq!(&std::fs::read_to_string(&descriptor).unwrap(), expected);
    }
}

/// rule: INV.SOURCE.STAGED-REFERENCE-SNAPSHOT
#[test]
fn git_removal_in_metadata_batch_uses_the_same_snapshot_and_fence() {
    use unica_workspace::test_support::retained_read_probe::{RetainedRead, RetainedReadProbe};

    let (workspace, source) = object_fixture(false);
    let descriptor = source.join("Documents/Order.xml");
    let configuration = source.join("Configuration.xml");
    let original = std::fs::read_to_string(&descriptor)
        .unwrap()
        .replace("<Comment/>", "<Comment>Original comment</Comment>");
    std::fs::write(&descriptor, &original).unwrap();
    let relative = Path::new("CommonModules/Reader/Ext/Module.bsl");
    let module = source.join(relative);
    std::fs::create_dir_all(module.parent().unwrap()).unwrap();
    std::fs::write(
        &module,
        "Procedure ReadOrder() Export\n    Documents.Order.EmptyRef();\nEndProcedure\n",
    )
    .unwrap();
    git_fixture(workspace.path(), &["init", "--quiet"]);
    git_fixture(workspace.path(), &["add", "--", "src"]);
    let runtime = runtime();
    let search = direct_v5(
        &runtime,
        InvocationRequest::new(
            ToolIdentity::Search,
            serde_json::json!({"corpus":"references","at":"main:Document.Order"}),
            std::fs::canonicalize(workspace.path())
                .unwrap()
                .to_string_lossy(),
            7_000,
        )
        .unwrap(),
    )
    .unwrap();
    assert!(search.ok, "{search:?}");
    let unstaged = b"Procedure ReadOrder() Export\nEndProcedure\n";
    std::fs::write(&module, unstaged).unwrap();

    let request = serde_json::json!({
        "at":"main:Document.Order",
        "ops":[
            {"op":"props.set","args":{"values":{"Comment":"Original comment"}}},
            {"op":"object.remove"}
        ]
    });
    let mut changed_first = request.clone();
    changed_first["ops"][0]["args"]["values"]["Comment"] = serde_json::json!("Changed comment");
    let blocked = invoke_apply(&runtime, workspace.path(), changed_first);
    assert!(!blocked.ok, "{blocked:?}");
    assert_eq!(blocked.at.as_deref(), Some("ops[1].args.at"));
    assert!(blocked.summary.contains("own apply call"), "{blocked:?}");
    assert_eq!(std::fs::read_to_string(&descriptor).unwrap(), original);
    let probe = RetainedReadProbe::watch(&source);
    let preview = invoke_apply(&runtime, workspace.path(), request.clone());
    assert!(preview.ok, "{preview:?}");
    let code = preview
        .warnings
        .iter()
        .find(|warning| warning["code"] == "code_references")
        .expect("the mixed preview must report the staged BSL reference");
    assert_eq!(
        code["references"],
        serde_json::json!([{"at":"main:CommonModule.Reader","line":2}])
    );
    let reads = probe.take();
    assert!(!reads.contains(&RetainedRead::Opened(relative.to_owned())));
    assert!(!reads.contains(&RetainedRead::Listed(relative.parent().unwrap().to_owned())));
    assert_eq!(std::fs::read_to_string(&descriptor).unwrap(), original);

    std::fs::write(source.join("Unrelated.txt"), "new staged file").unwrap();
    git_fixture(workspace.path(), &["add", "--", "src/Unrelated.txt"]);
    let stale = invoke_apply(
        &runtime,
        workspace.path(),
        serde_json::json!({"executionToken":preview.data.unwrap()["executionToken"]}),
    );
    assert!(!stale.ok, "{stale:?}");
    assert_eq!(stale.diagnostics[0]["code"], "stale_revision");
    assert_eq!(std::fs::read_to_string(&descriptor).unwrap(), original);

    let preview = invoke_apply(&runtime, workspace.path(), request);
    assert!(preview.ok, "{preview:?}");
    let applied = invoke_apply(
        &runtime,
        workspace.path(),
        serde_json::json!({"executionToken":preview.data.unwrap()["executionToken"]}),
    );
    assert!(applied.ok, "{applied:?}");
    assert!(!descriptor.exists());
    let config = std::fs::read_to_string(configuration).unwrap();
    assert!(!config.contains("<Document>Order</Document>"));
    assert_eq!(std::fs::read(module).unwrap(), unstaged);
}
