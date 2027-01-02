use super::*;
use serde_json::json;
use std::fs;

fn fixture() -> tempfile::TempDir {
    let workspace = borrowing_view_fixture("normal");
    let root = workspace.path();
    let file = root.join("v8project.yaml");
    let config = fs::read_to_string(&file).unwrap();
    fs::write(&file, format!("{config}    dependsOn: [parent]\n")).unwrap();
    for (path, id, marker, body) in [
        (
            "src",
            "ca978112-ca1b-4dca-bbbb-451122334455",
            "",
            "Процедура\r\n  Расчет() Экспорт\r\nКонецПроцедуры\r\n",
        ),
        (
            "ext",
            "ca978112-ca1b-4dca-bbbb-451122334456",
            "<ObjectBelonging>Adopted</ObjectBelonging>",
            "// 😀\r\n&Перед(\"Расчет\")\r\nПроцедура Своя()\r\nКонецПроцедуры\r\n",
        ),
    ] {
        let dir = root.join(path);
        let file = dir.join("Configuration.xml");
        let mut text = fs::read_to_string(&file).unwrap().replace(
            "</ChildObjects>",
            "<CommonModule>Calc</CommonModule></ChildObjects>",
        );
        if path == "ext" {
            text=text.replace("</Properties>","<ConfigurationExtensionPurpose>Customization</ConfigurationExtensionPurpose><KeepMappingToExtendedConfigurationObjectsByIDs>false</KeepMappingToExtendedConfigurationObjectsByIDs></Properties>");
        }
        fs::write(file, text).unwrap();
        fs::create_dir_all(dir.join("CommonModules/Calc/Ext")).unwrap();
        fs::write(dir.join("CommonModules/Calc.xml"),format!(r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><CommonModule uuid="{id}"><Properties>{marker}<Name>Calc</Name><Global>false</Global><ClientManagedApplication>false</ClientManagedApplication><Server>true</Server><ExternalConnection>false</ExternalConnection><ClientOrdinaryApplication>false</ClientOrdinaryApplication><ServerCall>false</ServerCall><Privileged>false</Privileged><ReturnValuesReuse>DontUse</ReturnValuesReuse></Properties></CommonModule></MetaDataObject>"#)).unwrap();
        fs::write(dir.join("CommonModules/Calc/Ext/Module.bsl"), body).unwrap();
    }
    workspace
}

const BASE: &str = "parent:CommonModule.Calc";
const EXT: &str = "ext:CommonModule.Calc";
const CODE: &str = "ext/CommonModules/Calc/Ext/Module.bsl";

/// rule: INV.SOURCE.MODULE-EXTENSION-BINDING
#[test]
fn module_relations_identical_edges_and_ranges_on_both_sides() {
    let fixture = fixture();
    let root = fixture.path();
    let runtime = v13_runtime_for_borrowing_test();
    let view = |at: &str| submit_canonical(&runtime, root, ToolIdentity::View, json!({"at":at}));
    assert!(!view("parent:Catalog.Items.Relations").ok);
    assert!(!view("parent:CommonModule.Calc.Method.Relations").ok);
    let parent = view(&format!("{BASE}.Body")).rev.unwrap();
    for (annotation, kind) in [
        ("Перед", "before"),
        ("После", "after"),
        ("Вместо", "instead"),
        ("ИзменениеИКонтроль", "changeAndValidate"),
    ] {
        let code=format!("\u{feff}// 😀\r\n&{annotation}(\"Расчет\")\r\nПроцедура Своя()\r\nКонецПроцедуры\r\nПроцедура Расчет()\r\nКонецПроцедуры\r\n");
        fs::write(root.join(CODE), code).unwrap();
        let ext = view(&format!("{EXT}.Body")).rev.unwrap();
        let target = format!("{BASE}.Method.Расчет");
        let method = format!("{EXT}.Method.Своя");
        let mut first = None;
        for at in [BASE, EXT, &target, &method] {
            let result = view(&format!("{at}.Relations"));
            assert!(result.ok, "{result:?}");
            assert!(result.rev.is_some());
            let data = result.data.unwrap();
            assert_eq!(data["total"], 1, "{data}");
            assert_eq!(data["props"]["sourceCoverage"]["complete"], true, "{data}");
            let edge = &data["items"][0];
            assert_eq!(edge["kind"], kind);
            assert_eq!(edge["parentAt"], target);
            assert_eq!(edge["target"]["at"], target);
            assert_eq!(edge["target"]["rev"], parent);
            assert_eq!(
                edge["target"]["range"]["start"],
                json!({"line":1,"character":2})
            );
            assert_eq!(edge["declaration"]["at"], method);
            assert_eq!(edge["declaration"]["rev"], ext);
            assert_eq!(
                edge["declaration"]["range"]["start"],
                json!({"line":2,"character":10})
            );
            let start = annotation.encode_utf16().count() + 3;
            assert_eq!(
                edge["argumentRange"],
                json!({"start":{"line":1,"character":start},"end":{"line":1,"character":start+6}})
            );
            assert_eq!(first.get_or_insert_with(|| edge.clone()), edge);
        }
    }
}

/// rule: INV.APP.DEFERRED-READ
#[test]
fn module_relations_cursor_replays_while_fresh_request_checks_metadata() {
    let fixture = fixture();
    let root = fixture.path();
    let runtime = v13_runtime_for_borrowing_test();
    let ask = |args| submit_canonical(&runtime, root, ToolIdentity::View, args);
    let path = root.join(CODE);
    let code = fs::read_to_string(&path).unwrap();
    fs::write(
        path,
        format!(
            "{code}{}",
            code.replace("Перед", "После").replace("Своя", "Своя2")
        ),
    )
    .unwrap();
    let at = format!("{BASE}.Relations");
    let args = json!({"at":at,"limit":1});
    let first = ask(args.clone());
    assert_eq!(first.rev, ask(args.clone()).rev);
    assert_eq!(first.data.as_ref().unwrap()["total"], 2, "{first:?}");
    let cursor = first.cursor.unwrap();
    let file = root.join("ext/Configuration.xml");
    let config = fs::read_to_string(&file).unwrap();
    fs::write(&file, config.replace(">false<", ">true<")).unwrap();
    let fresh = ask(args);
    assert_ne!(fresh.rev, first.rev);
    let data = fresh.data.unwrap();
    assert_eq!(data["items"], json!([]));
    assert_eq!(data["props"]["sourceCoverage"]["complete"], false);
    let second = ask(json!({"at":at,"cursor":cursor,"limit":1}));
    assert_eq!(second.rev, first.rev);
    assert!(second.cursor.is_none());
    let second = second.data.unwrap();
    assert_eq!(second["offset"], 1);
    assert_eq!(second["total"], 2);
    assert_eq!(second["props"]["sourceCoverage"]["complete"], true);
    assert_ne!(second["items"][0], first.data.unwrap()["items"][0]);
    assert!(!ask(json!({"at":at,"cursor":cursor,"limit":2})).ok);
    assert!(!ask(json!({"at":format!("{EXT}.Relations"),"cursor":cursor,"limit":1})).ok);
}

/// rule: INV.SOURCE.MODULE-EXTENSION-BINDING
#[test]
fn module_relations_no_guess_for_duplicate_target_or_missing_dependency() {
    let fixture = fixture();
    let root = fixture.path();
    let runtime = v13_runtime_for_borrowing_test();
    let ask = || {
        submit_canonical(
            &runtime,
            root,
            ToolIdentity::View,
            json!({"at":format!("{EXT}.Relations")}),
        )
    };
    let file = root.join("src/CommonModules/Calc/Ext/Module.bsl");
    let body = fs::read_to_string(&file).unwrap();
    fs::write(&file, body.repeat(2)).unwrap();
    let result = ask();
    assert!(result.ok, "{result:?}");
    let data = result.data.unwrap();
    assert_eq!(data["items"], json!([]));
    assert_eq!(data["props"]["sourceCoverage"]["complete"], false);
    fs::write(file, body).unwrap();
    let project = root.join("v8project.yaml");
    let config = fs::read_to_string(&project).unwrap();
    fs::write(
        &project,
        config.replace("dependsOn: [parent]", "dependsOn: []"),
    )
    .unwrap();
    let data = ask().data.unwrap();
    assert_eq!(data["items"], json!([]));
    assert_eq!(data["props"]["sourceCoverage"]["complete"], false);
}

/// rule: INV.SOURCE.MODULE-EXTENSION-BINDING
#[test]
fn module_relations_method_cards_follow_the_current_hook() {
    let fixture = fixture();
    let root = fixture.path();
    let runtime = v13_runtime_for_borrowing_test();
    let view = |at: &str| {
        submit_canonical(&runtime, root, ToolIdentity::View, json!({"at":at}))
            .data
            .unwrap()
    };
    let file = root.join(CODE);
    let base = format!("{BASE}.Method.Расчет");
    let ext = format!("{EXT}.Method.Своя");
    let branch = |at: &str| {
        let card = view(at);
        let edge = card["branches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["at"] == format!("{at}.Relations"))
            .unwrap();
        assert!(edge.get("count").is_none());
        view(edge["at"].as_str().unwrap())
    };
    for (annotation, kind) in [
        ("Before", "before"),
        ("After", "after"),
        ("Around", "instead"),
        ("ChangeAndValidate", "changeAndValidate"),
    ] {
        let code = format!("&{annotation}(\"Расчет\")\nProcedure Своя()\nEndProcedure\n");
        fs::write(&file, &code).unwrap();
        let card = view(&ext);
        let hook = &card["props"]["extension"];
        assert_eq!(hook["kind"], kind);
        assert_eq!(hook["targetAt"], base);
        assert_eq!(view(hook["targetAt"].as_str().unwrap())["at"], base);
        for at in [&base, &ext] {
            let links = branch(at);
            assert_eq!(links["total"], 1);
            let edge = &links["items"][0];
            assert_eq!(edge["declaration"]["at"], ext);
            assert_eq!(edge["target"]["at"], base);
            assert_eq!(edge["kind"], kind);
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), code);
    }
    fs::write(
        &file,
        "&Before(\"Удален\")\nProcedure Своя()\nEndProcedure\n",
    )
    .unwrap();
    let changed = view(&ext);
    let hook = &changed["props"]["extension"];
    assert_eq!(hook["directive"], r#"&Before("Удален")"#);
    assert!(hook.get("targetAt").is_none());
    assert_eq!(branch(&ext)["props"]["sourceCoverage"]["complete"], false);
}

/// rule: INV.SOURCE.MODULE-EXTENSION-BINDING
#[test]
fn module_relations_card_omits_ambiguous_owner_or_unproved_target() {
    let fixture = fixture();
    let root = fixture.path();
    let runtime = v13_runtime_for_borrowing_test();
    let view = |at: &str| {
        submit_canonical(&runtime, root, ToolIdentity::View, json!({"at":at}))
            .data
            .unwrap()
    };
    let file = root.join("src/CommonModules/Calc/Ext/Module.bsl");
    let body = fs::read_to_string(&file).unwrap();
    let base = format!("{BASE}.Method.Расчет");
    let ext = format!("{EXT}.Method.Своя");
    let without_target = || {
        let card = view(&ext);
        let hook = &card["props"]["extension"];
        assert_eq!(hook["kind"], "before");
        assert!(hook.get("targetAt").is_none());
        assert!(card["branches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["at"] == format!("{ext}.Relations")));
    };
    fs::write(&file, format!("{body}{}", body.replace("Расчет", "РАСЧЕТ"))).unwrap();
    without_target();
    assert!(!view(&base)["branches"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b["at"] == format!("{base}.Relations")));
    fs::write(file, body).unwrap();
    assert_eq!(view(&ext)["props"]["extension"]["targetAt"], base);
    let project = root.join("v8project.yaml");
    let config = fs::read_to_string(&project).unwrap();
    fs::write(
        &project,
        config.replace("dependsOn: [parent]", "dependsOn: []"),
    )
    .unwrap();
    without_target();
}

fn subscription_fixture() -> tempfile::TempDir {
    let fixture = fixture();
    let root = fixture.path();
    for dir in ["src", "ext"] {
        let path = root.join(dir);
        fs::write(
            path.join("CommonModules/Calc/Ext/Module.bsl"),
            "Процедура Обработчик(Источник, Отказ) Экспорт\nКонецПроцедуры\n",
        )
        .unwrap();
        fs::create_dir_all(path.join("EventSubscriptions")).unwrap();
        let config = path.join("Configuration.xml");
        let mut text = fs::read_to_string(&config).unwrap();
        for (name, id) in [("One", "1"), ("Two", "2")] {
            text = text.replace(
                "</ChildObjects>",
                &format!("<EventSubscription>{name}</EventSubscription></ChildObjects>"),
            );
            let source = if dir == "ext" && name == "Two" {
                "<v8:TypeSet>cfg:CatalogObject</v8:TypeSet>"
            } else {
                "<v8:Type>cfg:CatalogObject.Items</v8:Type>"
            };
            fs::write(path.join(format!("EventSubscriptions/{name}.xml")),format!(r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:cfg="http://v8.1c.ru/8.1/data/enterprise/current-config" version="2.20"><EventSubscription uuid="0377ae2a-7025-51be-b9aa-29dbe75fbae{id}"><Properties><Name>{name}</Name><Source>{source}</Source><Event>BeforeWrite</Event><Handler>CommonModule.Calc.обработчик</Handler></Properties></EventSubscription></MetaDataObject>"#)).unwrap();
        }
        fs::write(config, text).unwrap();
    }
    fixture
}

/// rule: INV.APP.EVENT-BINDING
#[test]
fn module_relations_event_without_implementation_keeps_distinct_subscriptions() {
    let fixture = subscription_fixture();
    let root = fixture.path();
    let runtime = v13_runtime_for_borrowing_test();
    let ask = |at: &str| submit_canonical(&runtime, root, ToolIdentity::View, json!({"at":at}));
    let at = "parent:Catalog.Items.Module.Object.Relations";
    let result = ask(at);
    assert!(result.ok, "{result:?}");
    let data = result.data.unwrap();
    assert_eq!(data["total"], 4, "{data}");
    let event = "parent:Catalog.Items.Module.Object.Event.BeforeWrite";
    let event_data = ask(event).data.unwrap();
    assert_eq!(event_data["props"]["state"], "available");
    assert_eq!(
        event_data["props"].get("implementationAt"),
        Some(&serde_json::Value::Null)
    );
    for item in data["items"].as_array().unwrap() {
        assert_eq!(item["parentAt"], event);
        let set = item["subscriptionAt"]
            .as_str()
            .unwrap()
            .split_once(':')
            .unwrap()
            .0;
        assert_eq!(
            item["declaration"]["at"],
            format!("{set}:CommonModule.Calc.Method.Обработчик")
        );
    }
    let reverse = ask("ext:CommonModule.Calc.Method.Обработчик.Relations")
        .data
        .unwrap();
    assert_eq!(reverse["total"], 2, "{reverse}");
    fs::write(root.join(CODE), "").unwrap();
    let data = ask(at).data.unwrap();
    assert_eq!(data["total"], 2, "{data}");
    assert_eq!(data["props"]["sourceCoverage"]["complete"], false);
    assert!(data["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["subscriptionAt"]
            .as_str()
            .unwrap()
            .starts_with("parent:")));
}

#[test]
fn module_relations_uuid_requires_unique_readable_owner() {
    let fixture = fixture();
    let root = fixture.path();
    let runtime = v13_runtime_for_borrowing_test();
    let ask = || {
        submit_canonical(
            &runtime,
            root,
            ToolIdentity::View,
            json!({"at":format!("{EXT}.Relations")}),
        )
        .data
        .unwrap()
    };
    let path = root.join("ext/CommonModules/Calc.xml");
    let descriptor = fs::read_to_string(&path).unwrap();
    fs::write(path,descriptor.replace("</Properties>","<ExtendedConfigurationObject>ca978112-ca1b-4dca-bbbb-451122334455</ExtendedConfigurationObject></Properties>")).unwrap();
    assert_eq!(ask()["total"], 1);
    let path = root.join("src/Configuration.xml");
    let config = fs::read_to_string(&path).unwrap();
    fs::write(
        path,
        config.replace(
            "</ChildObjects>",
            "<CommonModule>Other</CommonModule></ChildObjects>",
        ),
    )
    .unwrap();
    let duplicate = fs::read_to_string(root.join("src/CommonModules/Calc.xml"))
        .unwrap()
        .replace(">Calc<", ">Other<");
    let hook = || {
        let card = submit_canonical(
            &runtime,
            root,
            ToolIdentity::View,
            json!({"at":format!("{EXT}.Method.Своя")}),
        )
        .data
        .unwrap();
        assert_eq!(card["props"]["extension"]["kind"], "before");
        card["props"]["extension"].clone()
    };
    let other = root.join("src/CommonModules/Other.xml");
    let distinct = duplicate.replace("451122334455", "451122334457");
    fs::write(&other, &distinct).unwrap();
    assert_eq!(hook()["targetAt"], format!("{BASE}.Method.Расчет"));
    let wrong_name = distinct.replace(">Other<", ">Elsewhere<");
    for contents in ["broken", &duplicate, &wrong_name] {
        fs::write(&other, contents).unwrap();
        assert!(hook().get("targetAt").is_none());
        let data = ask();
        assert_eq!(data["total"], 0, "{data}");
        assert_eq!(data["props"]["sourceCoverage"]["complete"], false);
    }
    fs::write(other, distinct).unwrap();
    assert_eq!(hook()["targetAt"], format!("{BASE}.Method.Расчет"));
}

#[test]
fn module_relations_family_without_unique_base_is_incomplete() {
    let fixture = subscription_fixture();
    let root = fixture.path();
    let cfg = root.join("ext/Configuration.xml");
    let xml = fs::read_to_string(&cfg).unwrap();
    fs::write(
        cfg,
        xml.replace("<Catalog>Items</Catalog>", "")
            .replace("<EventSubscription>One</EventSubscription>", ""),
    )
    .unwrap();
    let yaml = root.join("v8project.yaml");
    let text = fs::read_to_string(&yaml).unwrap();
    fs::create_dir(root.join("copy")).unwrap();
    fs::copy(
        root.join("src/Configuration.xml"),
        root.join("copy/Configuration.xml"),
    )
    .unwrap();
    fs::write(
        yaml,
        text.replace(
            "    dependsOn: [parent]\n",
            "  - name: other\n    type: CONFIGURATION\n    path: copy\n",
        ),
    )
    .unwrap();
    let runtime = v13_runtime_for_borrowing_test();
    let data = submit_canonical(
        &runtime,
        root,
        ToolIdentity::View,
        json!({"at":"ext:CommonModule.Calc.Method.Обработчик.Relations"}),
    )
    .data
    .unwrap();
    assert_eq!(data["total"], 0, "{data}");
    assert_eq!(data["props"]["sourceCoverage"]["complete"], false);
}

/// rule: INV.SOURCE.EXTENSION-UNBORROWED-TYPE-REF
#[test]
fn module_relations_only_unique_internal_generated_type_links_to_base() {
    let fixture = subscription_fixture();
    let root = fixture.path();
    let cfg = root.join("ext/Configuration.xml");
    let xml = fs::read_to_string(&cfg).unwrap();
    fs::write(
        cfg,
        xml.replace("<Catalog>Items</Catalog>", "")
            .replace("<EventSubscription>Two</EventSubscription>", ""),
    )
    .unwrap();
    let id = "aaaaaaaa-6789-4811-8555-aaaaaaaaaaaa";
    let sub = root.join("ext/EventSubscriptions/One.xml");
    let xml = fs::read_to_string(&sub).unwrap();
    fs::write(
        sub,
        xml.replace(
            "<v8:Type>cfg:CatalogObject.Items</v8:Type>",
            &format!("<v8:TypeId>{id}</v8:TypeId>"),
        ),
    )
    .unwrap();
    let path = root.join("src/Catalogs/Items.xml");
    let original = fs::read_to_string(&path).unwrap();
    let claim = format!(
        r#"<xr:GeneratedType xmlns:xr="http://v8.1c.ru/8.3/xcf/readable" name="CatalogObject.Items" category="Object"><xr:TypeId>{id}</xr:TypeId></xr:GeneratedType>"#
    );
    let runtime = v13_runtime_for_borrowing_test();
    for (xml, total) in [
        (
            original.replace(
                "<Properties>",
                &format!("<InternalInfo>{claim}</InternalInfo><Properties>"),
            ),
            1,
        ),
        (
            original.replace("<Properties>", &format!("<Properties>{claim}")),
            0,
        ),
        (
            original.replace(
                "<Properties>",
                &format!(
                    "<InternalInfo>{claim}{}</InternalInfo><Properties>",
                    claim.replace("CatalogObject", "CatalogRef")
                ),
            ),
            0,
        ),
    ] {
        fs::write(&path, xml).unwrap();
        let data = submit_canonical(
            &runtime,
            root,
            ToolIdentity::View,
            json!({"at":"ext:CommonModule.Calc.Method.Обработчик.Relations"}),
        )
        .data
        .unwrap();
        assert_eq!(data["total"], total, "{data}");
        assert_eq!(data["props"]["sourceCoverage"]["complete"], total == 1);
    }
}

/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
/// rule: INV.SOURCE.REVISION-PROJECTION-CAPTURE-EQUALITY
/// rule: INV.SOURCE.CODE-REPLACE-TEXT-REVISION
#[test]
fn change_control_retains_both_sources_until_publication() {
    let fixture = fixture();
    let root = fixture.path();
    let runtime = v13_runtime_for_borrowing_test();
    let ask = |tool, args| submit_canonical(&runtime, root, tool, args);
    let parent = root.join("src/CommonModules/Calc/Ext/Module.bsl");
    let ext = root.join(CODE);
    let main = "Процедура Расчет() Экспорт\r\n    А = 1;\r\nКонецПроцедуры\r\n";
    let source =
        "&ИзменениеИКонтроль(\"Расчет\")\r\nПроцедура Своя()\r\n    А = 1;\r\nКонецПроцедуры\r\n";
    fs::write(&parent, main).unwrap();
    fs::write(&ext, source).unwrap();
    let at = format!("{EXT}.Method.Своя");
    let read = || {
        ask(
            ToolIdentity::View,
            json!({"at":format!("{at}.ChangeControl")}),
        )
    };
    let prepare = || {
        let result = read();
        assert!(result.ok, "{result:?}");
        let data = result.data.unwrap();
        let p = &data["props"];
        let args = json!({"ifRev":p["sourceRev"],"control":{"from":p["targetAt"],"ifBaseRev":p["targetRev"],"ifControlRev":result.rev},"text":"    А = 2;"});
        let plan = ask(
            ToolIdentity::Apply,
            json!({"at":format!("{at}.Body"),"ops":[{"op":"code.replace","args":args}]}),
        );
        assert!(plan.ok, "{plan:?}");
        let data = plan.data.unwrap();
        assert_eq!(data["mode"], "preview");
        assert_eq!(data["control"]["text"], "    А = 2;\r\n");
        assert!(data["control"]["body"]
            .as_str()
            .unwrap()
            .contains("#Удаление\r\n"));
        assert_eq!(fs::read_to_string(&ext).unwrap(), source);
        data["executionToken"].clone()
    };
    let execute =
        |token: serde_json::Value| ask(ToolIdentity::Apply, json!({"executionToken":token}));
    for file in [
        &parent,
        &ext,
        &root.join("src/Configuration.xml"),
        &root.join("ext/CommonModules/Calc.xml"),
    ] {
        let before = fs::read(file).unwrap();
        let token = prepare();
        let mut edited = before.clone();
        edited.extend_from_slice(b"\r\n");
        fs::write(file, &edited).unwrap();
        let result = execute(token);
        assert!(!result.ok, "{result:?}");
        assert_eq!(fs::read(file).unwrap(), edited);
        fs::write(file, before).unwrap();
        assert_eq!(fs::read_to_string(&ext).unwrap(), source);
    }
    let result = execute(prepare());
    assert!(result.ok, "{result:?}");
    assert!(result
        .changed
        .iter()
        .any(|e| e["at"] == EXT && e["event"] == "ModuleChanged"));
    assert_eq!(fs::read_to_string(&parent).unwrap(), main);
    let value = read().data.unwrap();
    assert_eq!(value["props"]["edited"], "    А = 2;\r\n");
    assert_eq!(value["props"]["state"], "matched");
}

#[test]
fn change_control_mixed_endings_survive_planning_and_publication() {
    let fixture = fixture();
    let root = fixture.path();
    let runtime = v13_runtime_for_borrowing_test();
    let ask = |tool, args| submit_canonical(&runtime, root, tool, args);
    let parent = root.join("src/CommonModules/Calc/Ext/Module.bsl");
    let ext = root.join(CODE);
    let main = "Процедура Расчет() Экспорт\r\n    А = 1;\n    Б = 3;\nКонецПроцедуры\r\n";
    let head = "&ИзменениеИКонтроль(\"Расчет\")\r\nПроцедура Своя()\r\n";
    let kept = "  #Вставка // сохранить\n    В = 5;\n  #КонецВставки\n";
    let source = format!("{head}{kept}    А = 1;\n    Б = 3;\nКонецПроцедуры\r\n");
    fs::write(&parent, main).unwrap();
    fs::write(&ext, &source).unwrap();
    let at = format!("{EXT}.Method.Своя");
    let prepare = || {
        let view = ask(
            ToolIdentity::View,
            json!({"at":format!("{at}.ChangeControl")}),
        );
        let data = view.data.unwrap();
        let p = &data["props"];
        assert_eq!(p["state"], "matched");
        let args = json!({"ifRev":p["sourceRev"],"control":{"from":p["targetAt"],"ifBaseRev":p["targetRev"],"ifControlRev":view.rev},"text":"    В = 5;\n    А = 2;\n    Б = 3;\n"});
        let result = ask(
            ToolIdentity::Apply,
            json!({"at":format!("{at}.Body"),"ops":[{"op":"code.replace","args":args}]}),
        );
        assert!(result.ok, "{result:?}");
        result.data.unwrap()
    };
    let plan = prepare();
    // The excluded statement retains its original LF. New lines use the
    // extension declaration's CRLF.
    let body = format!("{kept}#Удаление\r\n    А = 1;\n#КонецУдаления\r\n#Вставка\r\n    А = 2;\r\n#КонецВставки\r\n    Б = 3;\n");
    assert_eq!(plan["control"]["body"], body);
    assert_eq!(fs::read_to_string(&ext).unwrap(), source);
    let saved = ask(
        ToolIdentity::Apply,
        json!({"executionToken":plan["executionToken"]}),
    );
    assert!(saved.ok, "{saved:?}");
    assert_eq!(
        fs::read_to_string(&ext).unwrap(),
        format!("{head}{body}КонецПроцедуры\r\n")
    );
    assert_eq!(fs::read_to_string(&parent).unwrap(), main);
    assert_eq!(prepare()["effects"], 0);
}

#[test]
fn module_relations_drafts_replace_both_sides_only_for_this_question() {
    let fixture = fixture();
    let root = fixture.path();
    let runtime = v13_runtime_for_borrowing_test();
    let ask = |args| submit_canonical(&runtime, root, ToolIdentity::View, args);
    let rev = |m: &str| ask(json!({"at":format!("{m}.Body")})).rev.unwrap();
    let base_text = "// 😀\r\nПроцедура Новая() Экспорт\nКонецПроцедуры\n";
    let ext_text = "&После(\"Новая\")\r\nПроцедура Другая()\r\nКонецПроцедуры\r\n";
    let base = json!({"moduleAt":BASE,"ifRev":rev(BASE),"text":base_text});
    let ext = json!({"moduleAt":EXT,"ifRev":rev(EXT),"text":ext_text});
    let at = format!("{BASE}.Relations");
    let saved = ask(json!({"at":at}));
    let read = |owner: &str| ask(json!({"at":format!("{owner}.Relations"),"drafts":[ext,base]}));
    let result = read(BASE);
    assert!(result.ok, "{result:?}");
    assert_ne!(result.rev, saved.rev);
    let reversed = ask(json!({"at":at,"drafts":[base,ext]}));
    assert_eq!(reversed.rev, result.rev);
    let data = result.data.unwrap();
    assert_eq!(data["total"], 1);
    let item = &data["items"][0];
    assert_eq!(item["kind"], "after");
    assert_eq!(item["target"]["at"], format!("{BASE}.Method.Новая"));
    assert_eq!(
        item["target"]["range"]["start"],
        json!({"line":1,"character":10})
    );
    assert_eq!(item["declaration"]["at"], format!("{EXT}.Method.Другая"));
    assert_eq!(
        item["argumentRange"],
        json!({"start":{"line":0,"character":8},"end":{"line":0,"character":13}})
    );
    let version = unica_source_contract::read::module_text_revision;
    assert_eq!(item["target"]["rev"], version(base_text.as_bytes()));
    assert_eq!(item["declaration"]["rev"], version(ext_text.as_bytes()));
    for owner in [
        EXT,
        &format!("{BASE}.Method.Новая"),
        &format!("{EXT}.Method.Другая"),
    ] {
        assert_eq!(&read(owner).data.unwrap()["items"][0], item);
    }
    assert!(!read(&format!("{EXT}.Method.Своя")).ok);
    let old = ask(json!({"at":at}));
    assert_eq!(old.data, saved.data);
    assert_eq!(old.rev, saved.rev);
    assert_eq!(rev(BASE), base["ifRev"]);
    assert_eq!(rev(EXT), ext["ifRev"]);
}

#[test]
fn module_relations_drafts_validate_all_inputs_and_preserve_pages() {
    let fixture = fixture();
    let root = fixture.path();
    let runtime = v13_runtime_for_borrowing_test();
    let ask = |args| submit_canonical(&runtime, root, ToolIdentity::View, args);
    let at = format!("{BASE}.Relations");
    let revision = ask(json!({"at":format!("{EXT}.Body")})).rev.unwrap();
    let original = fs::read_to_string(root.join(CODE)).unwrap();
    let code = format!(
        "{original}{}",
        original.replace("Перед", "После").replace("Своя", "Своя2")
    );
    let ext = json!({"moduleAt":EXT,"ifRev":revision,"text":code});
    let args = json!({"at":at,"limit":1,"drafts":[ext]});
    let first = ask(args.clone());
    assert_eq!(first.data.unwrap()["total"], 2);
    let cursor = first.cursor.unwrap();
    let next = json!({"at":at,"limit":1,"cursor":cursor});
    let empty =
        |text: &str| ask(json!({"at":at,"drafts":[{"moduleAt":EXT,"ifRev":revision,"text":text}]}));
    let broken = empty("Procedure Broken(\n");
    assert!(
        !broken.ok && broken.next.is_empty() && broken.data.is_none(),
        "{broken:?}"
    );
    let cleared = empty("");
    assert_eq!(cleared.data.unwrap()["total"], 0);
    assert_ne!(cleared.rev, empty("// no hooks").rev);
    for question in [
        json!({"at":at,"drafts":[]}),
        json!({"at":at,"drafts":[ext,ext]}),
        json!({"at":at,"drafts":[ext],"cursor":cursor,"limit":1}),
        json!({"at":format!("{EXT}.Body"),"drafts":[ext]}),
        json!({"at":at,"drafts":[{"moduleAt":EXT,"ifRev":revision,"text":"","extra":true}]}),
        json!({"at":at,"drafts":[{"moduleAt":EXT,"text":""}]}),
        json!({"at":at,"drafts":[{"moduleAt":format!("{EXT}.Body"),"ifRev":revision,"text":""}]}),
    ] {
        let invalid = ask(question);
        assert!(
            !invalid.ok && invalid.data.is_none() && invalid.cursor.is_none(),
            "{invalid:?}"
        );
    }
    let missing = ask(json!({"at":at,"drafts":[ext,
        {"moduleAt":"missing:CommonModule.Calc","ifRev":revision,"text":""}
    ]}));
    assert!(!missing.ok);
    assert_eq!(missing.diagnostics[0]["code"], "provider_unavailable");
    assert_eq!(missing.diagnostics[0]["detailCode"], "provider_absent");
    assert!(missing.data.is_none() && missing.rev.is_none() && missing.cursor.is_none());
    let stale = ask(json!({"at":format!("{EXT}.Relations"),"drafts":[
        {"moduleAt":EXT,"ifRev":revision,"text":""},
        {"moduleAt":BASE,"ifRev":revision,"text":"// not referenced"}
    ]}));
    assert_eq!(stale.diagnostics[0]["code"], "stale_revision");
    assert!(stale.data.is_none());
    assert_eq!(fs::read_to_string(root.join(CODE)).unwrap(), original);
    fs::write(root.join(CODE), "// changed externally").unwrap();
    let rejected = ask(args);
    assert_eq!(rejected.diagnostics[0]["code"], "stale_revision");
    let page = ask(next.clone());
    assert_eq!(page.rev, first.rev);
    assert_eq!(page.data, ask(next).data);
    assert_eq!(page.data.unwrap()["offset"], 1);
}

#[test]
fn module_relations_drafts_apply_to_subscription_handlers() {
    let fixture = subscription_fixture();
    let root = fixture.path();
    let runtime = v13_runtime_for_borrowing_test();
    let ask = |args| submit_canonical(&runtime, root, ToolIdentity::View, args);
    let at = "parent:Catalog.Items.Module.Object.Relations";
    let rev = ask(json!({"at":format!("{EXT}.Body")})).rev.unwrap();
    let draft = ask(json!({"at":at,"drafts":[{"moduleAt":EXT,"ifRev":rev,"text":""}]}));
    let data = draft.data.unwrap();
    assert_eq!(data["total"], 2, "{data}");
    assert_eq!(data["props"]["sourceCoverage"]["complete"], false);
    assert!(data["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["subscriptionAt"].as_str().unwrap().starts_with("parent:")));
    assert_eq!(ask(json!({"at":at})).data.unwrap()["total"], 4);
}

#[test]
fn change_control_replaces_only_the_if_header_and_reopens() {
    let fixture = fixture();
    let root = fixture.path();
    let runtime = v13_runtime_for_borrowing_test();
    let ask = |tool, args| submit_canonical(&runtime, root, tool, args);
    let parent = root.join("src/CommonModules/Calc/Ext/Module.bsl");
    let ext = root.join(CODE);
    let old = "    Если Сумма = 0 Тогда\n";
    let new = "    Если Сумма <= 0 Тогда\n";
    let tail = "        Возврат 0;\n    КонецЕсли;\n    Возврат Сумма;\n";
    let base = format!("Функция Расчет(Сумма) Экспорт\n{old}{tail}КонецФункции\n");
    let source =
        format!("&ИзменениеИКонтроль(\"Расчет\")\nФункция Своя(Сумма)\n{old}{tail}КонецФункции\n");
    fs::write(&parent, &base).unwrap();
    fs::write(&ext, &source).unwrap();
    let at = format!("{EXT}.Method.Своя");
    let read = || {
        ask(
            ToolIdentity::View,
            json!({"at":format!("{at}.ChangeControl")}),
        )
    };
    let view = read();
    let data = view.data.unwrap();
    let p = &data["props"];
    assert_eq!(p["state"], "matched");
    let plan = |text: &str| {
        let args = json!({"ifRev":p["sourceRev"],"control":{"from":p["targetAt"],"ifBaseRev":p["targetRev"],"ifControlRev":view.rev},"text":text});
        ask(
            ToolIdentity::Apply,
            json!({"at":format!("{at}.Body"),"ops":[{"op":"code.replace","args":args}]}),
        )
    };
    let bad = plan(&format!("    Если Сумма <= Тогда\n{tail}"));
    assert!(!bad.ok);
    assert_eq!(bad.diagnostics[0]["code"], "bad_value");
    let edited = format!("{new}{tail}");
    let preview = plan(&edited);
    assert!(preview.ok, "{preview:?}");
    let plan = preview.data.unwrap();
    let patch = format!("#Удаление\n{old}#КонецУдаления\n#Вставка\n{new}#КонецВставки\n");
    assert_eq!(plan["control"]["body"], format!("{patch}{tail}"));
    assert_eq!(fs::read_to_string(&ext).unwrap(), source);
    let saved = ask(
        ToolIdentity::Apply,
        json!({"executionToken":plan["executionToken"]}),
    );
    assert!(saved.ok, "{saved:?}");
    assert_eq!(
        fs::read_to_string(&ext).unwrap(),
        source.replace(old, &patch)
    );
    assert_eq!(fs::read_to_string(&parent).unwrap(), base);
    let reopened = read();
    assert!(reopened.ok, "{reopened:?}");
    let data = reopened.data.unwrap();
    assert_eq!(data["props"]["state"], "matched");
    assert_eq!(data["props"]["edited"], edited);
    assert_eq!(data["props"]["original"], format!("{old}{tail}"));
}

/// rule: INV.SOURCE.MODULE-EXTENSION-BINDING
/// rule: INV.WIRE.APPLY-REQUIRES-THE-FENCE
#[test]
fn change_control_manual_document_and_edit() {
    let fixture = fixture();
    let root = fixture.path();
    let runtime = v13_runtime_for_borrowing_test();
    let ask = |tool, args| submit_canonical(&runtime, root, tool, args);
    let parent = root.join("src/CommonModules/Calc/Ext/Module.bsl");
    let ext = root.join(CODE);
    let main =
        "Процедура Расчет() Экспорт\r\n    А = 3;\r\n    Б = 4;\n    В = 5;\nКонецПроцедуры\r\n";
    let header = "&ИзменениеИКонтроль(\"Расчет\")\r\nПроцедура Своя()\r\n";
    let body = "    А = 1;\n    Б = 4;\n#Удаление\n    В = 1;\n#КонецУдаления\n  #Вставка // 😀\r\n    В = 2;\r\n  #КонецВставки\r\n";
    let saved = format!("{header}{body}КонецПроцедуры\r\n");
    let text = format!("{saved}// сосед");
    fs::write(&parent, main).unwrap();
    fs::write(&ext, &saved).unwrap();
    let view = |args| ask(ToolIdentity::View, args);
    let at = format!("{EXT}.ChangeControl");
    let rev = view(json!({"at":format!("{EXT}.Body")})).rev.unwrap();
    let draft = json!({"moduleAt":EXT,"ifRev":rev,"text":text});
    let query = json!({"at":at,"drafts":[draft]});
    let result = view(query.clone());
    assert!(result.ok, "{result:?}");
    let data = result.data.unwrap();
    assert_eq!(data["props"]["complete"], true, "{data}");
    let items = &data["items"];
    assert_eq!(items[0]["targetAt"], format!("{BASE}.Method.Расчет"));
    assert_eq!(items[1]["parts"][0]["role"], "shared");
    assert_eq!(items[1]["text"], "    А = 3;\r\n");
    assert_eq!(items[2]["parts"][0]["role"], "delete");
    assert_eq!(items[2]["parts"][0]["range"]["start"]["line"], 5);
    assert_eq!(items[2]["parts"][0]["editedRange"], serde_json::Value::Null);
    assert_eq!(items[2]["fixable"], true);
    let proof = result.rev.unwrap();
    let can = view(json!({"at":format!("{EXT}.Body.Can.code.replace")}))
        .data
        .unwrap();
    assert_eq!(
        can["props"]["contract"]["argsSchema"]["properties"]["control"]["required"],
        json!(["ifControlRev"])
    );
    let bad = view(json!({"at":at,"drafts":[draft,draft]}));
    assert!(!bad.ok);
    let changed = view(
        json!({"at":format!("{EXT}.Method.Своя.ChangeControl"),"drafts":[draft],
        "edit":{"ifControlRev":proof,"text":"    А = 1;\n    Б = 7;\n    В = 2;\n"}}),
    );
    assert!(changed.ok, "{changed:?}");
    assert_eq!(changed.rev.as_deref(), Some(proof.as_str()));
    let computed = changed.data.unwrap()["props"]["body"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        computed.contains("    Б = 7;") && computed.contains("  #Вставка // 😀\r\n    В = 2;\r\n"),
        "{computed}"
    );
    assert!(computed.starts_with("    А = 1;\n"));
    let plan = |s: &str| {
        ask(
            ToolIdentity::Apply,
            json!({"at":format!("{EXT}.Body"),"ops":[{"op":"code.replace","args":{"ifRev":rev,"text":s,"control":{"ifControlRev":proof}}}]}),
        )
    };
    assert!(!plan(&saved).ok);
    let prepared = plan(&text);
    assert!(prepared.ok, "{prepared:?}");
    assert_eq!(fs::read_to_string(&ext).unwrap(), saved);
    let execute = |p: serde_json::Value| {
        ask(
            ToolIdentity::Apply,
            json!({"executionToken":p["executionToken"]}),
        )
    };
    fs::write(&parent, format!("{main}// changed")).unwrap();
    assert!(!execute(prepared.data.unwrap()).ok);
    assert!(!plan(&text).ok);
    fs::write(&parent, main).unwrap();
    assert_eq!(fs::read_to_string(&ext).unwrap(), saved);
    let published = execute(plan(&text).data.unwrap());
    assert!(published.ok, "{published:?}");
    assert_eq!(fs::read_to_string(&ext).unwrap(), text);
    assert_eq!(fs::read_to_string(&parent).unwrap(), main);
    assert_eq!(view(json!({"at":at})).data.unwrap()["total"], 3);
}

/// rule: INV.APP.DEFERRED-READ
/// rule: INV.SOURCE.BSL-SYNTAX-ERROR-READING
#[test]
fn change_control_manual_drafts_are_one_snapshot() {
    let fixture = fixture();
    let root = fixture.path();
    let runtime = v13_runtime_for_borrowing_test();
    let ask = |args| submit_canonical(&runtime, root, ToolIdentity::View, args);
    let at = format!("{EXT}.ChangeControl");
    let e = ask(json!({"at":format!("{EXT}.Body")})).rev.unwrap();
    let b = ask(json!({"at":format!("{BASE}.Body")})).rev.unwrap();
    let text = "&ИзменениеИКонтроль(\"Расчет\")\nПроцедура Своя()\n    А = 0;\nКонецПроцедуры\n";
    let ext = json!({"moduleAt":EXT,"ifRev":e,"text":text});
    let base = json!({"moduleAt":BASE,"ifRev":b,"text":"Процедура Расчет() Экспорт\n    А = 1;\nКонецПроцедуры\n"});
    let first = ask(json!({"at":at,"drafts":[ext,base],"limit":1}));
    assert!(first.ok, "{first:?}");
    let full = ask(json!({"at":at,"drafts":[base,ext]}));
    assert_eq!(first.rev, full.rev);
    let method = format!("{EXT}.Method.Своя.ChangeControl");
    let read = ask(json!({"at":method,"drafts":[base,ext]}));
    assert_eq!(first.rev, read.rev);
    assert_eq!(read.data.unwrap()["props"]["edited"], "    А = 0;\n");
    let mut broken = ext.clone();
    broken["text"] = json!(text.replace("    А", "#Вставка\n    А"));
    let problem = ask(json!({"at":at,"drafts":[broken]})).data.unwrap();
    assert_eq!(problem["props"]["complete"], false);
    assert_eq!(problem["items"][0]["code"], "markup");
    assert_eq!(problem["items"][0]["range"]["start"]["line"], 2);
    let edit = json!({"ifControlRev":first.rev,"text":"    А = 5;"});
    let stale = ask(json!({"at":method,"drafts":[ext],"edit":edit}));
    assert!(!stale.ok);
    assert_eq!(stale.diagnostics[0]["code"], "stale_revision");
    fs::write(root.join(CODE), text).unwrap();
    let second = ask(json!({"at":at,"limit":1,"cursor":first.cursor.unwrap()}));
    assert_eq!(first.rev, second.rev);
    assert_eq!(second.data.unwrap()["items"][0]["text"], "    А = 1;\n");
    let stale = ask(json!({"at":at,"drafts":[ext,base]}));
    assert_eq!(stale.diagnostics[0]["code"], "stale_revision");
}

/// rule: INV.SOURCE.CODE-REPLACE-TEXT-REVISION
#[test]
fn change_control_manual_last_annotation_and_stale_base() {
    let fixture = fixture();
    let root = fixture.path();
    let runtime = v13_runtime_for_borrowing_test();
    let ask = |tool, args| submit_canonical(&runtime, root, tool, args);
    let path = root.join(CODE);
    let saved = "&ИзменениеИКонтроль(\"Расчет\")\nПроцедура Своя()\nКонецПроцедуры\n";
    fs::write(&path, saved).unwrap();
    let text = "Процедура Своя()\nКонецПроцедуры\n";
    let rev = ask(ToolIdentity::View, json!({"at":format!("{EXT}.Body")}))
        .rev
        .unwrap();
    let view = ask(
        ToolIdentity::View,
        json!({"at":format!("{EXT}.ChangeControl"),"drafts":[{"moduleAt":EXT,"ifRev":rev,"text":text}]}),
    );
    assert_eq!(view.data.unwrap()["total"], 0);
    let plan = |if_rev: &str| {
        ask(
            ToolIdentity::Apply,
            json!({"at":format!("{EXT}.Body"),"ops":[{"op":"code.replace","args":{"ifRev":if_rev,"text":text,"control":{"ifControlRev":view.rev}}}]}),
        )
    };
    assert_eq!(plan(&"0".repeat(64)).diagnostics[0]["code"], "conflict");
    let prepared = plan(&rev);
    assert!(prepared.ok, "{prepared:?}");
    fs::write(
        root.join("src/CommonModules/Calc/Ext/Module.bsl"),
        "// new\nПроцедура Расчет()\nКонецПроцедуры\n",
    )
    .unwrap();
    assert_eq!(plan(&rev).diagnostics[0]["code"], "stale_revision");
    let stale = ask(
        ToolIdentity::Apply,
        json!({"executionToken":prepared.data.unwrap()["executionToken"]}),
    );
    assert_eq!(stale.diagnostics[0]["code"], "stale_revision");
    assert_eq!(fs::read_to_string(&path).unwrap(), saved);
}

#[test]
fn change_control_manual_does_not_hide_invalid_bindings() {
    let fixture = fixture();
    let root = fixture.path();
    let runtime = v13_runtime_for_borrowing_test();
    let ask = |args| submit_canonical(&runtime, root, ToolIdentity::View, args);
    let at = format!("{EXT}.ChangeControl");
    let path = root.join(CODE);
    let decl = "Процедура Своя()\nКонецПроцедуры\n";
    for attrs in [
        "&Перед(\"Расчет\")\n&ИзменениеИКонтроль(\"Расчет\")",
        "&ИзменениеИКонтроль(\"Расчет\")\n&Перед(\"Расчет\")",
    ] {
        fs::write(&path, format!("{attrs}\n{decl}")).unwrap();
        let doc = ask(json!({"at":at})).data.unwrap();
        assert_eq!(doc["props"]["complete"], false, "{doc}");
        assert_eq!(doc["items"][0]["code"], "binding");
        let prior = ask(json!({"at":format!("{EXT}.Body")})).rev.unwrap();
        let removed = ask(json!({"at":at,"drafts":[{"moduleAt":EXT,"ifRev":prior,"text":decl}]}));
        assert_eq!(removed.data.unwrap()["props"]["complete"], false);
    }
    fs::write(&path, format!("&ИзменениеИКонтроль(\"НетТакого\")\n{decl}")).unwrap();
    let e = ask(json!({"at":format!("{EXT}.Body")})).rev.unwrap();
    let doc = ask(json!({"at":at,"drafts":[{"moduleAt":EXT,"ifRev":e,"text":decl}]}))
        .data
        .unwrap();
    assert_eq!(doc["props"]["complete"], false, "{doc}");
    assert_eq!(doc["items"][0]["code"], "binding");
}

/// rule: INV.WIRE.READ-PAGE-BUDGET
/// rule: INV.WIRE.SOURCE-TEXT-RESPONSE-BUDGET
#[test]
fn change_control_manual_large_last_item_refuses_before_cursor() {
    let fixture = fixture();
    let root = fixture.path();
    let runtime = v13_runtime_for_borrowing_test();
    let ask = |args| submit_canonical(&runtime, root, ToolIdentity::View, args);
    fs::write(
        root.join(CODE),
        "&ИзменениеИКонтроль(\"Расчет\")\nПроцедура Своя()\n    А = 1;\nКонецПроцедуры\n",
    )
    .unwrap();
    fs::write(
        root.join("src/CommonModules/Calc/Ext/Module.bsl"),
        format!(
            "Процедура Расчет()\n    // {}\nКонецПроцедуры\n",
            "x".repeat(unica_bootstrap::DEFAULT_RESPONSE_BUDGET)
        ),
    )
    .unwrap();
    let result = ask(json!({"at":format!("{EXT}.ChangeControl"),"limit":1}));
    assert!(!result.ok && result.cursor.is_none(), "{result:?}");
    assert_eq!(result.diagnostics[0]["code"], "result_too_large");
}
