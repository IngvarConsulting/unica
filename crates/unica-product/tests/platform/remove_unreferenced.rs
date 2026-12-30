use super::*;

const NAME: &str = "RemovalTarget";
const NAMESPACE: &str = "urn:unica:remove";
const PACKAGE: &str = "XDTOPackages/RemovalTarget/Ext/Package.bin";
const NEIGHBOR: &str = "XDTOPackages/EnterpriseData_1_17_3/Ext/Package.bin";
const ROOTS: &[(&str, &str)] = &[
    ("CommonAttribute", "CommonAttributes"),
    ("CommonCommand", "CommonCommands"),
    ("CommonPicture", "CommonPictures"),
    ("FunctionalOption", "FunctionalOptions"),
    ("FunctionalOptionsParameter", "FunctionalOptionsParameters"),
    ("Style", "Styles"),
    ("StyleItem", "StyleItems"),
    ("PaletteColor", "PaletteColors"),
    ("XDTOPackage", "XDTOPackages"),
    ("Subsystem", "Subsystems"),
];

fn create(mcp: &mut McpProcess, kind: &str, id: u64) {
    create_named(mcp, kind, NAME, id);
}

fn create_named(mcp: &mut McpProcess, kind: &str, name: &str, id: u64) {
    let mut values = json!({"name":name});
    let op = if kind == "Subsystem" {
        "subsystem.create"
    } else {
        values["kind"] = json!(kind);
        if kind == "XDTOPackage" {
            values["namespace"] = json!(NAMESPACE);
        }
        "object.create"
    };
    let plan = mcp.completed_tool_call(call_tool(
        id,
        "unica.apply",
        json!({"at":"main:Configuration","ops":[{"op":op,"args":{"values":values}}]}),
    ));
    let result = execute(mcp, id + 1, &plan);
    assert_eq!(result["data"]["mode"], "published", "{kind}: {result:#}");
}

fn uuid(source: &Path, descriptor: &str) -> String {
    let xml = std::fs::read_to_string(source.join(descriptor)).unwrap();
    let doc = roxmltree::Document::parse(xml.trim_start_matches('\u{feff}')).unwrap();
    doc.root_element()
        .first_element_child()
        .unwrap()
        .attribute("uuid")
        .unwrap()
        .to_owned()
}

/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
#[test]
fn typed_form_references_and_configuration_defaults_block_removal() {
    let root = all_kinds("2.22");
    let source = root.path().join("src");
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    let fields = [
        ("CommonCommand", "<CommandName>0:$id</CommandName>"),
        ("CommonPicture", "<Picture><xr:Ref>0:$id</xr:Ref></Picture>"),
        (
            "FunctionalOption",
            "<FunctionalOptions><Item>$id</Item></FunctionalOptions>",
        ),
        ("StyleItem", "<TextColor>style:RemovalTarget</TextColor>"),
        ("PaletteColor", "<BackColor>pal:RemovalTarget</BackColor>"),
        (
            "FunctionalOptionsParameter",
            concat!(
                "<dcssch:parameter>",
                "<dcssch:functionalOptionsParameter>RemovalTarget</dcssch:functionalOptionsParameter>",
                "</dcssch:parameter>",
            ),
        ),
        ("Style", "<DefaultStyle>Style.RemovalTarget</DefaultStyle>"),
    ];
    for (i, (kind, field)) in fields.into_iter().enumerate() {
        let id = 2 + i as u64 * 4;
        create(&mut mcp, kind, id);
        let folder = ROOTS.iter().find(|(k, _)| *k == kind).unwrap().1;
        let selected = uuid(&source, &format!("{folder}/{NAME}.xml"));
        let (file, old, new, owner) = if kind == "Style" {
            (
                "Configuration.xml",
                "<DefaultStyle/>",
                field.to_owned(),
                "main:Configuration",
            )
        } else {
            (
                FORM,
                "<Attributes>",
                format!("{}<Attributes>", field.replace("$id", &selected)),
                "main:CommonForm.MainA",
            )
        };
        replace_one(&source, file, old, &new);
        let before = snapshot(&source);
        let at = format!("main:{kind}.{NAME}");
        let blocked = mcp.completed_tool_call(call_tool(id + 2, "unica.apply", request(&at)));
        assert_refused(&blocked, "invalid_state", owner);
        assert!(snapshot(&source) == before, "{at}");
        replace_one(&source, file, &new, old);
    }
    mcp.finish();
}

/// rule: INV.WIRE.V13-CAN-DICTIONARY
/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
#[test]
fn new_removals_require_clear_references_and_only_remove_the_selected_root() {
    let root = all_kinds("2.22");
    let source = root.path().join("src");
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    for (index, &(kind, folder)) in ROOTS.iter().enumerate() {
        let id = 2 + index as u64 * 10;
        let before = snapshot(&source);
        create(&mut mcp, kind, id);
        let at = format!("main:{kind}.{NAME}");
        let can = mcp.completed_tool_call(call_tool(
            id + 2,
            "unica.view",
            json!({"at":format!("{at}.Can.object.remove")}),
        ));
        assert_eq!(can["data"]["props"]["op"], "object.remove", "{at}: {can:#}");
        let selected = uuid(&source, &format!("{folder}/{NAME}.xml"));
        let plain = snapshot(&source);
        let entry = format!(r#"<xr:Item xsi:type="xr:MDObjectRef">{selected}</xr:Item></Content>"#);
        replace_one(&source, SUBSYSTEM, "</Content>", &entry);
        let with_reference = snapshot(&source);
        let blocked = mcp.completed_tool_call(call_tool(id + 3, "unica.apply", request(&at)));
        assert_refused(
            &blocked,
            "invalid_state",
            "main:Subsystem.СтандартныеПодсистемы",
        );
        assert!(snapshot(&source) == with_reference, "{at}");
        replace_one(&source, SUBSYSTEM, &entry, "</Content>");
        let plan = mcp.completed_tool_call(call_tool(id + 4, "unica.apply", request(&at)));
        assert_eq!(plan["data"]["mode"], "preview", "{at}: {plan:#}");
        assert!(snapshot(&source) == plain, "{at}");
        let result = execute(&mut mcp, id + 5, &plan);
        assert_eq!(result["data"]["mode"], "published", "{at}: {result:#}");
        assert!(snapshot(&source) == before, "{at}");
    }
    mcp.finish();
}

/// rule: INV.SOURCE.SUBSYSTEM-REGISTRATION
#[test]
fn root_subsystem_requires_verified_empty_content_and_children() {
    let root = all_kinds("2.22");
    let source = root.path().join("src");
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    let plan = mcp.completed_tool_call(call_tool(
        2,
        "unica.apply",
        request("main:Subsystem.СтандартныеПодсистемы"),
    ));
    assert_refused(&plan, "invalid_state", "Content");
    create(&mut mcp, "Subsystem", 3);
    let target = "Subsystems/RemovalTarget.xml";
    for (id, key, body, code) in [
        (
            5,
            "Content",
            r#"<xr:Item xsi:type="xr:MDObjectRef">CommonModule.EventHandlers</xr:Item>"#,
            "invalid_state",
        ),
        (
            6,
            "ChildObjects",
            "<Subsystem>Child</Subsystem>",
            "invalid_state",
        ),
        (7, "Content", "<Unrecognized/>", "invalid_source"),
        (8, "ChildObjects", "<Unrecognized/>", "invalid_source"),
        (9, "Content", "&#160;", "invalid_source"),
    ] {
        let empty = format!("<{key}/>");
        let filled = format!("<{key}>{body}</{key}>");
        replace_one(&source, target, &empty, &filled);
        let before = snapshot(&source);
        let plan = mcp.completed_tool_call(call_tool(
            id,
            "unica.apply",
            request("main:Subsystem.RemovalTarget"),
        ));
        assert_refused(&plan, code, key);
        assert!(snapshot(&source) == before);
        replace_one(&source, target, &filled, &empty);
    }
    let nil = r#"<ChildObjects xsi:nil="true"/>"#;
    replace_one(&source, target, "<ChildObjects/>", nil);
    let before = snapshot(&source);
    let blocked = mcp.completed_tool_call(call_tool(
        10,
        "unica.apply",
        request("main:Subsystem.RemovalTarget"),
    ));
    assert_refused(&blocked, "invalid_source", "ChildObjects");
    assert!(snapshot(&source) == before);
    replace_one(&source, target, nil, "<ChildObjects/>");
    let child = source.join("Subsystems/RemovalTarget/Subsystems/Orphan.xml");
    std::fs::create_dir_all(child.parent().unwrap()).unwrap();
    std::fs::write(child, "<Subsystem/>").unwrap();
    let before = snapshot(&source);
    let blocked = mcp.completed_tool_call(call_tool(
        11,
        "unica.apply",
        request("main:Subsystem.RemovalTarget"),
    ));
    assert_refused(&blocked, "invalid_source", "unregistered");
    assert!(snapshot(&source) == before);
    mcp.finish();
}

fn git(root: &Path, args: &[&str]) {
    git_output(root, args);
}

fn git_output(root: &Path, args: &[&str]) -> Vec<u8> {
    let output = std::process::Command::new("git")
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

/// rule: INV.SOURCE.STAGED-REFERENCE-SNAPSHOT
#[test]
fn git_catalog_removal_after_creation_checks_the_new_catalog() {
    check_catalog_removal(NAME, "Existing", "object is missing from the Git index");
}

/// rule: INV.SOURCE.STAGED-REFERENCE-SNAPSHOT
#[test]
fn git_catalog_removal_after_creation_checks_the_existing_catalog() {
    check_catalog_removal("Existing", NAME, "configuration differs from the Git index");
}

fn check_catalog_removal(target: &str, neighbor: &str, reason: &str) {
    let root = fixture();
    let source = root.path().join("src");
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    create_named(&mut mcp, "Catalog", "Existing", 2);
    git(root.path(), &["init", "--quiet"]);
    git(root.path(), &["add", "--", "src"]);
    let index = || git_output(root.path(), &["ls-files", "--stage"]);
    let initial = index();
    create(&mut mcp, "Catalog", 4);
    let at = format!("main:Catalog.{target}");
    let view = mcp.completed_tool_call(call_tool(6, "unica.view", json!({"at":at})));
    assert_eq!(view["data"]["at"], at, "{view:#}");
    let at = view["data"]["at"].as_str().unwrap();
    let can = mcp.completed_tool_call(call_tool(
        7,
        "unica.view",
        json!({"at":format!("{at}.Can.object.remove")}),
    ));
    assert_eq!(can["data"]["props"]["op"], "object.remove", "{can:#}");
    let before = snapshot(&source);
    let blocked = mcp.completed_tool_call(call_tool(8, "unica.apply", request(at)));
    assert_eq!(blocked["ok"], false, "{blocked:#}");
    assert_refused(&blocked, "invalid_state", "git add");
    assert!(
        blocked["diagnostics"][0]["message"]
            .as_str()
            .unwrap()
            .contains(reason),
        "{blocked:#}"
    );
    assert_eq!(snapshot(&source), before);
    assert_eq!(index(), initial);

    git(root.path(), &["add", "--", "src"]);
    let staged = index();
    assert_ne!(staged, initial);
    let plan = mcp.completed_tool_call(call_tool(9, "unica.apply", request(at)));
    let result = execute(&mut mcp, 10, &plan);
    assert_eq!(result["data"]["mode"], "published", "{result:#}");
    let missing = mcp.completed_tool_call(call_tool(11, "unica.view", json!({"at":at})));
    assert_eq!(
        missing["diagnostics"][0]["code"], "not_found",
        "{missing:#}"
    );
    let other = format!("main:Catalog.{neighbor}");
    let kept = mcp.completed_tool_call(call_tool(12, "unica.view", json!({"at":other})));
    assert_eq!(kept["data"]["at"], other, "{kept:#}");
    let path = PathBuf::from(format!("Catalogs/{neighbor}.xml"));
    assert_eq!(snapshot(&source)[&path], before[&path]);
    assert_eq!(index(), staged);
}

/// rule: INV.SOURCE.STAGED-REFERENCE-SNAPSHOT
/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
#[test]
fn option_removal_blocks_calls_and_unreadable_dependencies_in_both_snapshots() {
    for staged in [false, true] {
        let root = all_kinds("2.22");
        let source = root.path().join("src");
        let mut mcp = McpProcess::start(root.path());
        initialize_body_mcp(&mut mcp);
        create(&mut mcp, "FunctionalOption", 2);
        let at = "main:FunctionalOption.RemovalTarget";
        let module = source.join("CommonModules/EventHandlers/Ext/Module.bsl");
        let original = std::fs::read(&module).unwrap();
        std::fs::write(
            &module,
            "Procedure Read()\n A = GetFunctionalOption(\"RemovalTarget\");\nEndProcedure\n",
        )
        .unwrap();
        if staged {
            git(root.path(), &["init", "--quiet"]);
        }
        let save = || {
            if staged {
                git(
                    root.path(),
                    &["-c", "core.autocrlf=false", "add", "--", "src"],
                );
            }
        };
        save();
        let before = snapshot(&source);
        let plan = mcp.completed_tool_call(call_tool(4, "unica.apply", request(at)));
        assert_refused(&plan, "invalid_state", "EventHandlers");
        assert!(snapshot(&source) == before);
        for (id, getter) in [
            (5, r#"GetFunctionalOption("Removal" + "Target")"#),
            (6, "ПолучитьФункциональнуюОпциюИнтерфейса(Имя)"),
        ] {
            std::fs::write(
                &module,
                format!("Procedure Read()\n A = {getter};\nEndProcedure\n"),
            )
            .unwrap();
            save();
            let before = snapshot(&source);
            let plan = mcp.completed_tool_call(call_tool(id, "unica.apply", request(at)));
            assert_refused(&plan, "invalid_source", "EventHandlers");
            assert!(snapshot(&source) == before);
        }
        std::fs::write(&module, original).unwrap();
        let form = source.join(FORM);
        let original = std::fs::read(&form).unwrap();
        std::fs::write(&form, "<Form>").unwrap();
        save();
        let before = snapshot(&source);
        let plan = mcp.completed_tool_call(call_tool(7, "unica.apply", request(at)));
        assert_refused(&plan, "invalid_source", "CommonForm.MainA");
        assert!(snapshot(&source) == before);
        std::fs::write(&form, original).unwrap();
        save();
        let plan = mcp.completed_tool_call(call_tool(8, "unica.apply", request(at)));
        let result = execute(&mut mcp, 9, &plan);
        assert_eq!(result["data"]["mode"], "published", "{result:#}");
        assert!(!source.join("FunctionalOptions/RemovalTarget.xml").exists());
        mcp.finish();
    }
}

/// rule: INV.SOURCE.STAGED-REFERENCE-SNAPSHOT
/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
#[test]
fn xdto_removal_checks_package_bodies_and_revalidates_the_snapshot() {
    for staged in [false, true] {
        let root = all_kinds("2.22");
        let source = root.path().join("src");
        let mut mcp = McpProcess::start(root.path());
        initialize_body_mcp(&mut mcp);
        create(&mut mcp, "XDTOPackage", 2);
        let at = "main:XDTOPackage.RemovalTarget";
        if staged {
            git(root.path(), &["init", "--quiet"]);
        }
        for (id, file, owner) in [
            (4, PACKAGE, "XDTOPackage.RemovalTarget"),
            (5, "WebServices/ОбменДанными.xml", "WebService.ОбменДанными"),
            (
                6,
                "XDTOPackages/EnterpriseData_1_17_3.xml",
                "XDTOPackage.EnterpriseData_1_17_3",
            ),
            (7, NEIGHBOR, "XDTOPackage.EnterpriseData_1_17_3"),
        ] {
            let body = std::fs::read(source.join(file)).unwrap();
            std::fs::remove_file(source.join(file)).unwrap();
            if staged {
                git(
                    root.path(),
                    &["-c", "core.autocrlf=false", "add", "--", "src"],
                );
            }
            let before = snapshot(&source);
            let plan = mcp.completed_tool_call(call_tool(id, "unica.apply", request(at)));
            assert_refused(&plan, "invalid_source", owner);
            assert!(snapshot(&source) == before);
            std::fs::write(source.join(file), body).unwrap();
        }
        if staged {
            git(
                root.path(),
                &["-c", "core.autocrlf=false", "add", "--", "src"],
            );
        }
        let plan = mcp.completed_tool_call(call_tool(8, "unica.apply", request(at)));
        assert_eq!(plan["data"]["mode"], "preview", "{plan:#}");
        let imported = format!(
            r#"<package xmlns="http://v8.1c.ru/8.1/xdto" targetNamespace="urn:other"><import namespace="{NAMESPACE}"/></package>"#
        );
        std::fs::write(source.join(NEIGHBOR), imported).unwrap();
        if staged {
            let old = mcp.completed_tool_call(call_tool(9, "unica.apply", request(at)));
            assert_eq!(old["data"]["mode"], "preview", "{old:#}");
            git(
                root.path(),
                &["-c", "core.autocrlf=false", "add", "--", "src"],
            );
        }
        let before = snapshot(&source);
        let stale = execute(&mut mcp, 10, &plan);
        assert_eq!(
            stale["diagnostics"][0]["code"], "stale_revision",
            "{stale:#}"
        );
        let blocked = mcp.completed_tool_call(call_tool(11, "unica.apply", request(at)));
        assert_refused(
            &blocked,
            "invalid_state",
            "XDTOPackage.EnterpriseData_1_17_3",
        );
        assert!(snapshot(&source) == before);
        mcp.finish();
    }
}
