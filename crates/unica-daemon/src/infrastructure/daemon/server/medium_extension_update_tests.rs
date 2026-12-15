use super::actor_capacity_tests::{canonical_v13_service, install_runner_probe, LiveV5Daemon};
use super::medium_extension_import_tests::{apply, call, PROBE};
use serde_json::json;
use std::fs;
use std::path::Path;
use unica_execution::invocation_store::ToolIdentity;
use unica_workspace::test_support::tree_snapshot;

const CONFIGURATIONS: [(&str, &str, bool, &str); 3] = [
    (
        "Locked",
        "11111111-1111-4111-8111-111111111111",
        false,
        "configurationReadOnly",
    ),
    (
        "Editable",
        "22222222-2222-4222-8222-222222222222",
        true,
        "editableWithSupport",
    ),
    (
        "Free",
        "33333333-3333-4333-8333-333333333333",
        true,
        "notSupported",
    ),
];

fn write_configuration(directory: &Path, name: &str, uuid: &str) {
    fs::create_dir_all(directory).unwrap();
    fs::write(
        directory.join("Configuration.xml"),
        format!(r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.22"><Configuration uuid="{uuid}"><Properties><Name>{name}</Name><Comment/></Properties><ChildObjects/></Configuration></MetaDataObject>"#),
    )
    .unwrap();
}

fn write_vendors(directory: &Path, uuid: &str, locked: bool, count: usize) {
    use unica_metadata_designer::support::parse_support_state_strict_bytes;

    // The vendor row uses the same UUIDs, three quoted names and explicit
    // object rule as the configuration fixture in support_choice_tests.rs.
    let rule = u8::from(!locked);
    let vendors = (1..=count)
        .map(|index| {
            format!(r#"dddddddd-dddd-4ddd-8ddd-{index:012},0,33333333-3333-4333-8333-333333333333,"1.0","Vendor{index}","Product{index}",3,{rule},0,{uuid},{uuid}"#)
        })
        .collect::<Vec<_>>()
        .join(",");
    let marker = format!("\u{feff}{{6,{},{count},{vendors}}}", u8::from(locked));
    let state = parse_support_state_strict_bytes(Some(marker.as_bytes()))
        .unwrap()
        .unwrap();
    assert_eq!(state.vendor_count, count);
    assert_eq!(state.vendors.len(), count);
    assert_eq!(state.global_editing_enabled(), !locked);
    assert_eq!(state.object_rule(uuid), Some(rule));
    fs::create_dir_all(directory.join("Ext")).unwrap();
    fs::write(directory.join("Ext/ParentConfigurations.bin"), marker).unwrap();
}

/// rule: INV.WIRE.OPERATION-TARGET-ADDRESS
/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
/// rule: INV.APP.SUPPORT-STATE
/// rule: INV.SOURCE.WRITABLE-PROFILE
#[test]
fn extension_update_seals_the_source_baseline_and_replays_the_saved_publication() {
    let sandbox = tempfile::tempdir().unwrap();
    install_runner_probe(sandbox.path(), PROBE);
    let root = sandbox.path().join("workspace");
    for path in ["delivery", "imports", "test-infobase"] {
        fs::create_dir_all(root.join(path)).unwrap();
    }
    let yaml = b"# Project settings\nformat: DESIGNER\nsource-set:\n  - {name: Locked, type: CONFIGURATION, path: Locked}\n  - {name: Editable, type: CONFIGURATION, path: Editable}\n  - {name: Free, type: CONFIGURATION, path: Free}\n  - {name: Delivery, type: EXTENSION, path: delivery, dependsOn: [Locked]}\n";
    let local =
        b"tools:\n  platform:\n    version: sources\ninfobase:\n  connection: private-fixture\n";
    for (name, uuid, _, _) in CONFIGURATIONS {
        write_configuration(&root.join(name), name, uuid);
    }
    write_vendors(&root.join("Locked"), CONFIGURATIONS[0].1, true, 1);
    write_vendors(&root.join("Editable"), CONFIGURATIONS[1].1, false, 2);
    fs::write(root.join("v8project.yaml"), yaml).unwrap();
    fs::write(root.join("v8project.local.yaml"), local).unwrap();
    fs::write(root.join("test-infobase/1Cv8.1CD"), b"untouched").unwrap();
    fs::write(root.join("imports/old.cfe"), b"package-one").unwrap();
    let incoming = root.join("imports/new.cfe");
    fs::write(&incoming, b"package-one-v2").unwrap();
    fs::write(root.join("imports/another.cfe"), b"package-two").unwrap();
    fs::write(root.join("imports/support.cfe"), b"package-one-supported").unwrap();
    let legacy = root.join("imports/legacy.cfe");
    fs::write(&legacy, b"package-one-legacy").unwrap();

    let daemon = LiveV5Daemon::start_with_owned_stop(canonical_v13_service());
    let owner = daemon.owner();
    let submit = |args| apply(&daemon, &owner, &root, args);
    let view = |at: &str| call(&daemon, &owner, &root, ToolIdentity::View, json!({"at":at}));
    let snapshot_configurations =
        || CONFIGURATIONS.map(|(name, _, _, _)| tree_snapshot(&root.join(name)));
    let check_configurations = || {
        for (name, _, editable, reason) in CONFIGURATIONS {
            let at = format!("{name}:Configuration");
            let shown = view(&at);
            assert!(shown.ok, "{shown:?}");
            let support = &shown.data.as_ref().unwrap()["props"]["support"];
            assert_eq!(support["editable"], editable, "{name}: {support}");
            assert_eq!(support["reason"], reason, "{name}: {support}");
            assert_eq!(support["policy"], "deny", "{name}: {support}");
            let preview = submit(
                json!({"at":at,"ops":[{"op":"props.set","args":{"values":{"Comment":"control"}}}]}),
            );
            if editable {
                assert!(preview.ok, "{preview:?}");
                assert_eq!(preview.data.unwrap()["mode"], "preview");
            } else {
                assert_eq!(preview.diagnostics[0]["code"], "invalid_state");
                assert!(preview
                    .data
                    .is_none_or(|data| data.get("executionToken").is_none()));
            }
        }
    };
    let configurations_before = snapshot_configurations();
    check_configurations();
    assert_eq!(snapshot_configurations(), configurations_before);
    let request = |input| json!({"at":"Delivery:Configuration","ops":[{"op":"extension.update","args":{"values":{"input":input}}}]});
    let import = submit(
        json!({"at":"Delivery:Configuration","ops":[{"op":"extension.import","args":{"values":{"input":"imports/old.cfe","parent":"Locked:Configuration"}}}]}),
    );
    assert!(import.ok, "{import:?}");
    let published = submit(json!({"executionToken": import.data.unwrap()["executionToken"]}));
    assert!(published.ok, "{published:?}");
    let extension = view("Delivery:Configuration");
    assert_eq!(
        extension.data.unwrap()["props"]["support"]["reason"],
        "extension"
    );
    let target = root.join("delivery");
    let svg = target.join("CommonPictures/Mark/Ext/Picture/Picture.svg");
    let imported_svg = fs::read_to_string(&svg).unwrap();
    let windows_svg = imported_svg.replace('\n', "\r\n");
    assert_ne!(windows_svg, imported_svg);
    fs::write(&svg, &windows_svg).unwrap();
    let installed = tree_snapshot(&target);

    let manual = sandbox.path().join("manual-workspace");
    for path in ["base", "delivery", "imports"] {
        fs::create_dir_all(manual.join(path)).unwrap();
    }
    write_configuration(&manual.join("base"), "Base", CONFIGURATIONS[0].1);
    fs::write(
        manual.join("v8project.yaml"),
        b"format: DESIGNER\nsource-set:\n  - {name: Base, type: CONFIGURATION, path: base}\n  - {name: Delivery, type: EXTENSION, path: delivery, dependsOn: [Base]}\n",
    )
    .unwrap();
    for (relative, bytes) in &installed {
        let path = manual.join("delivery").join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
    fs::copy(&incoming, manual.join("imports/new.cfe")).unwrap();
    let before_manual = tree_snapshot(&manual);
    let missing_baseline = apply(&daemon, &owner, &manual, request("imports/new.cfe"));
    assert_eq!(missing_baseline.diagnostics[0]["code"], "invalid_state");
    assert_eq!(missing_baseline.diagnostics[1]["code"], "baseline_required");
    assert_eq!(
        missing_baseline.diagnostics[1]["at"],
        "ops[0].args.values.baseline"
    );
    assert!(missing_baseline
        .data
        .is_none_or(|data| data.get("executionToken").is_none()));
    assert_eq!(tree_snapshot(&manual), before_manual);

    let wrong_uuid = submit(request("imports/another.cfe"));
    assert_eq!(wrong_uuid.diagnostics[0]["code"], "conflict");
    let introduces_support = submit(request("imports/support.cfe"));
    assert_eq!(introduces_support.diagnostics[0]["code"], "invalid_source");
    assert!(introduces_support.human_choice.is_none());
    let unexpected = target.join("Ext/ParentConfigurations.bin");
    fs::create_dir_all(unexpected.parent().unwrap()).unwrap();
    fs::write(&unexpected, b"not an extension artifact").unwrap();
    let unexpected_file = submit(request("imports/new.cfe"));
    assert_eq!(unexpected_file.diagnostics[0]["code"], "invalid_source");
    assert!(unexpected_file.human_choice.is_none());
    assert_eq!(fs::read(&unexpected).unwrap(), b"not an extension artifact");
    fs::remove_file(unexpected).unwrap();
    let edited = target.join("CommonModules/Probe/Ext/Module.bsl");
    fs::write(&edited, b"// local changes").unwrap();
    let refused = submit(request("imports/new.cfe"));
    assert_eq!(refused.diagnostics[0]["code"], "conflict");
    assert_eq!(refused.diagnostics[1]["code"], "extension_source_conflict");
    assert_eq!(refused.diagnostics[1]["at"], "ops[0].args.values.baseline");
    assert!(refused
        .data
        .is_none_or(|data| data.get("executionToken").is_none()));
    let refused_with_baseline = submit(
        json!({"at":"Delivery:Configuration","ops":[{"op":"extension.update","args":{"values":{"input":"imports/new.cfe","baseline":"imports/old.cfe"}}}]}),
    );
    assert_eq!(refused_with_baseline.diagnostics[0]["code"], "conflict");
    assert_eq!(
        refused_with_baseline.diagnostics[1]["code"],
        "extension_source_conflict"
    );
    assert_eq!(
        refused_with_baseline.diagnostics[1]["at"],
        "ops[0].args.values.baseline"
    );
    assert!(refused_with_baseline
        .data
        .is_none_or(|data| data.get("executionToken").is_none()));
    assert_eq!(fs::read(&edited).unwrap(), b"// local changes");
    fs::write(
        &edited,
        &installed[std::path::Path::new("CommonModules/Probe/Ext/Module.bsl")],
    )
    .unwrap();
    assert_eq!(tree_snapshot(&target), installed);

    let pending = submit(request("imports/new.cfe"));
    assert!(pending.ok, "{pending:?}");
    assert_eq!(tree_snapshot(&target), installed);
    let token = pending.data.unwrap()["executionToken"].clone();
    fs::write(&incoming, b"package-two").unwrap();
    let stale = submit(json!({"executionToken": token}));
    assert_eq!(stale.diagnostics[0]["code"], "stale_revision");
    assert_eq!(tree_snapshot(&target), installed);
    fs::write(&incoming, b"package-one-v2").unwrap();

    let pending = submit(request("imports/new.cfe"));
    assert!(pending.ok, "{pending:?}");
    fs::write(&svg, &imported_svg).unwrap();
    let stale = submit(json!({"executionToken":pending.data.unwrap()["executionToken"]}));
    assert_eq!(stale.diagnostics[0]["code"], "stale_revision");
    assert_eq!(fs::read_to_string(&svg).unwrap(), imported_svg);
    fs::write(&svg, &windows_svg).unwrap();
    assert_eq!(tree_snapshot(&target), installed);

    let explicit = submit(
        json!({"at":"Delivery:Configuration","ops":[{"op":"extension.update","args":{"values":{"input":"imports/new.cfe","baseline":"imports/old.cfe"}}}]}),
    );
    assert!(explicit.ok, "{explicit:?}");
    let plan = explicit.data.unwrap();
    assert_eq!(plan["extensionUpdate"]["previousVersion"], "1.2.3");
    assert_eq!(plan["extensionUpdate"]["version"], "2.0.0");
    assert_eq!(plan["extensionUpdate"]["added"], 2);
    assert_eq!(plan["extensionUpdate"]["removed"], 2);
    assert_eq!(plan["extensionUpdate"]["replaced"], 1);
    assert_eq!(tree_snapshot(&target), installed);
    let token = json!({"executionToken":plan["executionToken"]});
    let updated = submit(token.clone());
    assert!(updated.ok, "{updated:?}");
    let updated = updated.data.unwrap();
    assert_eq!(updated["extensionUpdate"], plan["extensionUpdate"]);
    assert_eq!(updated["mode"], "published");
    let replacement = tree_snapshot(&target);
    assert_eq!(fs::read_to_string(&svg).unwrap(), windows_svg);
    assert!(target.join("CommonModules/Fresh/Ext/Module.bsl").is_file());
    assert!(!edited.exists());
    let replay = submit(token);
    assert_eq!(replay.data, Some(updated));

    let no_op = submit(request("imports/new.cfe"));
    assert!(no_op.ok, "{no_op:?}");
    let no_op = no_op.data.unwrap();
    assert_eq!(no_op["extensionUpdate"]["added"], 0);
    assert_eq!(no_op["extensionUpdate"]["replaced"], 0);
    assert_eq!(no_op["extensionUpdate"]["removed"], 0);
    let no_op_published = submit(json!({"executionToken":no_op["executionToken"]}));
    assert!(no_op_published.ok, "{no_op_published:?}");
    assert_eq!(tree_snapshot(&target), replacement);
    assert_eq!(snapshot_configurations(), configurations_before);
    write_vendors(&root.join("Editable"), CONFIGURATIONS[1].1, false, 15);
    let configurations_before = snapshot_configurations();
    check_configurations();
    assert_eq!(snapshot_configurations(), configurations_before);

    let refused = submit(request("imports/legacy.cfe"));
    assert_eq!(refused.diagnostics[0]["code"], "invalid_source");
    assert_eq!(tree_snapshot(&target), replacement);
    let question = refused
        .human_choice
        .expect("an incoming read-only mode asks the person");
    assert_eq!(question.code, "source.compatibility_mode");
    assert!(question.question.contains("В файле CFE"));
    assert!(question.question.contains("понизится с 8.3.10 до 8.3.8"));
    let choice_data = question.data.as_ref().unwrap();
    assert_eq!(choice_data["mode"], "8.2.13");
    assert_eq!(choice_data["currentMode"], "8.3.10");
    assert_eq!(choice_data["resultingMode"], "8.3.8");
    let selected = submit(serde_json::Value::Object(
        question.options[0].arguments.clone(),
    ));
    assert!(selected.ok, "{selected:?}");
    let selected = selected.data.unwrap();
    assert_eq!(
        selected["extensionUpdate"]["previousCompatibilityMode"],
        "Version8_3_10"
    );
    assert_eq!(
        selected["extensionUpdate"]["packageCompatibilityMode"],
        "Version8_2_13"
    );
    assert_eq!(
        selected["extensionUpdate"]["compatibilityMode"],
        "Version8_3_8"
    );
    assert_eq!(tree_snapshot(&target), replacement);
    let raised = submit(json!({"executionToken":selected["executionToken"]}));
    assert!(raised.ok, "{raised:?}");
    assert!(fs::read_to_string(target.join("Configuration.xml"))
        .unwrap()
        .contains(">Version8_3_8<"));
    assert_eq!(fs::read(&legacy).unwrap(), b"package-one-legacy");
    assert_eq!(fs::read(root.join("v8project.yaml")).unwrap(), yaml);
    assert_eq!(fs::read(root.join("v8project.local.yaml")).unwrap(), local);
    assert_eq!(snapshot_configurations(), configurations_before);
    assert_eq!(
        fs::read(root.join("test-infobase/1Cv8.1CD")).unwrap(),
        b"untouched"
    );
    assert_eq!(fs::read(&incoming).unwrap(), b"package-one-v2");
    daemon.finish(owner);
}
