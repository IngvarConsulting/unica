use super::{catalog_workspace, initialize_params, Frontend, Teardown};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

fn write_package(src: &Path, name: &str, namespace: &str, types: &str) {
    let packages = src.join("XDTOPackages");
    let folder = packages.join(name).join("Ext");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        packages.join(format!("{name}.xml")),
        format!(r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><XDTOPackage><Properties><Name>{name}</Name><Namespace>{namespace}</Namespace></Properties></XDTOPackage></MetaDataObject>"#),
    ).unwrap();
    fs::write(
        folder.join("Package.bin"),
        format!(r#"<package xmlns="http://v8.1c.ru/8.1/xdto" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:local="{namespace}" targetNamespace="{namespace}">{types}</package>"#),
    ).unwrap();
}

#[test]
fn completion_uses_registered_xdto_types_for_created_and_documented_values() {
    let workspace = catalog_workspace();
    let platform = workspace.path().join("platform/8.3.27.2074");
    fs::create_dir_all(&platform).unwrap();
    fs::write(
        platform.join("shcntx_ru.hbk"),
        include_bytes!("xdto-help.hbk"),
    )
    .unwrap();
    let config = workspace.path().join("v8project.yaml");
    let mut project = fs::read_to_string(&config).unwrap();
    let platform_path = platform.to_string_lossy().replace('\'', "''");
    project.push_str(&format!(
        "tools:\n  platform:\n    path: '{platform_path}'\n"
    ));
    fs::write(config, project).unwrap();
    let src = workspace.path().join("src");
    let configuration = src.join("Configuration.xml");
    let xml = fs::read_to_string(&configuration).unwrap().replace(
        "</ChildObjects>",
        "<XDTOPackage>Contacts</XDTOPackage><XDTOPackage>Foreign</XDTOPackage></ChildObjects>",
    );
    fs::write(configuration, xml).unwrap();
    write_package(
        &src,
        "Contacts",
        "urn:example:contacts",
        r#"
        <objectType name="Адрес">
            <property name="Страна" type="xs:string"/>
            <property name="Индекс" type="xs:string"/>
            <property name="Актуальный" type="xs:boolean"/>
        </objectType>
        <objectType name="Контакт">
            <property name="Адрес" type="local:Адрес"/>
            <property name="Адреса" type="local:Адрес" upperBound="-1"/>
        </objectType>
    "#,
    );
    write_package(
        &src,
        "Foreign",
        "urn:example:foreign",
        r#"
        <objectType name="Адрес"><property name="ЧужоеПоле" type="xs:string"/></objectType>
    "#,
    );

    let marked = r#"
// Параметры:
//  ДокументированныйАдрес - XDTOPackage.Contacts.Type.Адрес - Адрес для проверки.
Процедура Проверить(ДокументированныйАдрес)
    ТипАдреса = ФабрикаXDTO.Тип("urn:example:contacts", "Адрес");
    Адрес = ФабрикаXDTO.Создать(ТипАдреса);
    ТипАдреса = ФабрикаXDTO.Тип("urn:example:foreign", "Адрес");
    Сообщить(Адрес.¦Поле);
    Сообщить(ФабрикаXDTO.Создать(ФабрикаXDTO.Тип("urn:example:contacts", "Адрес")).¦Поле);
    Сообщить(ДокументированныйАдрес.¦Поле);
    ТипКонтакта = ФабрикаXDTO.Тип("urn:example:contacts", "Контакт");
    Контакт = ФабрикаXDTO.Создать(ТипКонтакта);
    Сообщить(Контакт.Адрес.¦Поле);
    ВложенныйАдрес = Контакт.Адрес;
    Сообщить(ВложенныйАдрес.¦Поле);
    ЧужойАдрес = ФабрикаXDTO.Создать(ТипАдреса);
    Сообщить(ЧужойАдрес.¦Поле);
    Пропуск = ФабрикаXDTO.Создать(, ТипАдреса);
    Сообщить(Пропуск.¦Поле);
    ВычисленныйТип = ФабрикаXDTO.Тип("urn:example:contacts" + Суффикс, "Адрес");
    ВычисленныйАдрес = ФабрикаXDTO.Создать(ВычисленныйТип);
    Сообщить(ВычисленныйАдрес.¦Поле);
    Сообщить(Контакт.Адреса.¦Поле);
КонецПроцедуры
"#;
    let buffer = marked.replace('¦', "");
    let folder = src.join("Catalogs/Items/Ext");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("ObjectModule.bsl"), &buffer).unwrap();
    let state = workspace.path().join(".unica-test-state");
    fs::create_dir_all(&state).unwrap();
    let _teardown = Teardown(state.clone());
    let mut editor = Frontend::start(workspace.path(), &state, &["lsp"]);
    let mut initialize = initialize_params(workspace.path());
    initialize["locale"] = json!("ru");
    assert!(editor.lsp_request(1, "initialize", initialize)["result"].is_object());
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
    let uri = "unica://work/main/Catalog.Items.Module.Object.Body";
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"bsl","version":1,"text":buffer}}}));

    let cursors = marked.lines().enumerate().filter_map(|(line, text)| {
        let (before, _) = text.split_once('¦')?;
        Some((line, before.encode_utf16().count()))
    });
    for ((line, character), request_id) in cursors.zip(2..11) {
        let deadline = std::time::Instant::now() + super::RESPONSE_DEADLINE;
        let response = loop {
            let response = editor.lsp_request(
                request_id,
                "textDocument/completion",
                json!({"textDocument":{"uri":uri},"position":{"line":line,"character":character}}),
            );
            if response["result"]["isIncomplete"] != true {
                break response;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "completion did not become complete"
            );
            std::thread::sleep(std::time::Duration::from_millis(30));
        };
        let items = response["result"]["items"]
            .as_array()
            .expect("completion list");
        let contains = |label: &str, kind| {
            items
                .iter()
                .any(|item| item["label"] == label && item["kind"] == kind)
        };
        let own = request_id <= 6;
        let foreign = request_id == 7;
        for field in ["Страна", "Индекс", "Актуальный"] {
            assert_eq!(contains(field, 10), own, "line {line}, {field}");
        }
        assert_eq!(contains("ЧужоеПоле", 10), foreign, "line {line}");
        if own || foreign {
            assert!(contains("Получить", 2), "line {line}, XDTO platform method");
        }
    }
    editor.lsp_request(11, "shutdown", Value::Null);
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"exit"}));
    assert_eq!(editor.wait(), Some(0));
}
