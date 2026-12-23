//! `unica lsp` процессом: убитый редактор не роняет демон и не мешает MCP.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

#[path = "platform/daemon_teardown.rs"]
mod daemon_teardown;

#[path = "lsp_door/xdto.rs"]
mod xdto;

const RESPONSE_DEADLINE: Duration = Duration::from_secs(20);

#[test]
fn signature_help_shows_the_next_parameter_description() {
    let workspace = catalog_workspace();
    let module = workspace
        .path()
        .join("src/Catalogs/Items/Ext/ObjectModule.bsl");
    std::fs::create_dir_all(module.parent().unwrap()).unwrap();
    let source = "// Параметры:\n// Первый - Строка - Исходное значение.\n// Второй - Число - Число повторов.\nПроцедура Обработать(Первый, Второй)\nКонецПроцедуры\nПроцедура Проверить()\n    Обработать(\"x\", 2);\nКонецПроцедуры";
    std::fs::write(&module, source).unwrap();
    let state = workspace.path().join(".unica-test-state");
    std::fs::create_dir_all(&state).unwrap();
    let _teardown = Teardown(state.clone());
    let mut lsp = Frontend::start(workspace.path(), &state, &["lsp"]);
    lsp.lsp_request(1, "initialize", initialize_params(workspace.path()));
    lsp.lsp_send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
    let uri = "unica://work/main/Catalog.Items.Module.Object.Body";
    lsp.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"bsl","version":1,"text":source}}}));
    let before = "    Обработать(\"x\"".encode_utf16().count();
    for (active, documentation) in ["Исходное значение.", "Число повторов."]
        .into_iter()
        .enumerate()
    {
        let reply = lsp.lsp_request(
            2 + active as u64,
            "textDocument/signatureHelp",
            json!({
                "textDocument":{"uri":uri},"position":{"line":6,"character":before+active}
            }),
        );
        let result = &reply["result"];
        assert_eq!(result["activeParameter"], active);
        assert_eq!(
            result["signatures"][0]["parameters"][active]["documentation"],
            documentation
        );
    }
    lsp.lsp_request(4, "shutdown", Value::Null);
    lsp.lsp_send(json!({"jsonrpc":"2.0","method":"exit"}));
    assert_eq!(lsp.wait(), Some(0));
}

/// rule: INV.LSP.ERROR-CODES
#[test]
fn a_killed_lsp_client_leaves_the_same_daemon_serving_mcp_and_a_new_editor() {
    let workspace = catalog_workspace();
    let state = workspace.path().join(".unica-test-state");
    std::fs::create_dir_all(&state).unwrap();
    let state = std::fs::canonicalize(state).unwrap();
    let _teardown = Teardown(state.clone());

    let mut editor = Frontend::start(workspace.path(), &state, &["lsp"]);
    let initialized = editor.lsp_request(1, "initialize", initialize_params(workspace.path()));
    assert_eq!(initialized["result"]["serverInfo"]["name"], "unica");
    let daemon = daemon_pid(&state);
    editor.lsp_send(json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didOpen",
        "params": {"textDocument": {
            "uri": "file:///work/a.bsl", "languageId": "bsl", "version": 1,
            "text": "Процедура А() КонецПроцедуры",
        }},
    }));
    editor.lsp_send(json!({
        "jsonrpc": "2.0", "id": 2, "method": "textDocument/hover",
        "params": {"textDocument": {"uri": "file:///work/a.bsl"}, "position": {"line": 0, "character": 0}},
    }));
    // The editor's process dies with its session open and a request sent.
    editor.kill();
    // A reply may already be buffered before the kill. The disconnected
    // transport itself ends at EOF without a terminal failure response.
    while let Some(reply) = editor.lsp_read_until_eof() {
        assert!(!matches!(
            reply["error"]["code"].as_i64(),
            Some(10007 | 10008)
        ));
    }

    // `unica mcp` is the same MCP as a bare `unica`: tooling starts it so.
    let mut mcp = Frontend::start(workspace.path(), &state, &["mcp"]);
    mcp.mcp_request(json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "lsp-door", "version": "0"}},
    }));
    mcp.mcp_send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let view = mcp.mcp_request(json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "unica.view", "arguments": {"at": "main:Catalog.Items"}},
    }));
    assert_eq!(view["result"]["isError"], json!(false), "{view:#}");
    assert_eq!(daemon_pid(&state), daemon, "the same daemon kept serving");

    let mut next = Frontend::start(workspace.path(), &state, &["lsp"]);
    next.lsp_request(1, "initialize", initialize_params(workspace.path()));
    assert_eq!(
        next.lsp_request(2, "shutdown", Value::Null)["result"],
        Value::Null
    );
    next.lsp_send(json!({"jsonrpc": "2.0", "method": "exit"}));
    assert_eq!(next.wait(), Some(0));
    assert_eq!(daemon_pid(&state), daemon);
    mcp.close();
}

#[test]
fn completing_the_middle_of_a_method_name_preserves_its_argument() {
    let workspace = catalog_workspace();
    let module = workspace
        .path()
        .join("src/Catalogs/Items/Ext/ObjectModule.bsl");
    std::fs::create_dir_all(module.parent().unwrap()).unwrap();
    std::fs::write(&module, "").unwrap();
    let state = workspace.path().join(".unica-test-state");
    std::fs::create_dir_all(&state).unwrap();
    let _teardown = Teardown(state.clone());
    let mut lsp = Frontend::start(workspace.path(), &state, &["lsp"]);
    let mut params = initialize_params(workspace.path());
    params["capabilities"]["textDocument"]["completion"]["completionItem"]["snippetSupport"] =
        json!(true);
    let initialized = lsp.lsp_request(1, "initialize", params);
    assert!(initialized["result"]["capabilities"]["completionProvider"].is_object());
    lsp.lsp_send(json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}));
    let uri = "unica://work/main/Catalog.Items.Module.Object.Body";
    let prefix = r#"    Текст = "🧾" + Строка("#;
    let line = format!("{prefix}ценаПозиции(1));");
    let source = format!("Функция ЦенаПозиции(Номер)\nВозврат Номер;\nКонецФункции\nПроцедура Проверить()\n{line}\nКонецПроцедуры");
    lsp.lsp_send(json!({
        "jsonrpc": "2.0", "method": "textDocument/didOpen",
        "params": {"textDocument": {"uri": uri, "languageId": "bsl", "version": 1, "text": source}}
    }));
    let start = prefix.encode_utf16().count();
    let end = start + "ценаПозиции".encode_utf16().count();
    let request = |lsp: &mut Frontend, id, character| {
        lsp.lsp_request(
            id,
            "textDocument/completion",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": 4, "character": character}
            }),
        )["result"]["items"]
            .as_array()
            .unwrap()
            .clone()
    };
    let apply = |items: &[Value], line: &str| {
        let item = items
            .iter()
            .find(|item| item["label"] == "ЦенаПозиции")
            .unwrap();
        let edit = &item["textEdit"];
        assert_eq!(
            edit["range"],
            json!({
                "start": {"line": 4, "character": start},
                "end": {"line": 4, "character": end}
            })
        );
        let mut edited = line.encode_utf16().collect::<Vec<_>>();
        edited.splice(start..end, edit["newText"].as_str().unwrap().encode_utf16());
        String::from_utf16(&edited).unwrap()
    };
    for (index, character) in [start, start + "ценаПо".encode_utf16().count(), end]
        .into_iter()
        .enumerate()
    {
        let items = request(&mut lsp, 2 + index as u64, character);
        assert_eq!(apply(&items, &line), format!("{prefix}ЦенаПозиции(1));"));
    }
    let new_call_line = format!("{prefix}ценаПозиции); // ЦенаПозиции");
    let updated = source.replace(&line, &new_call_line);
    lsp.lsp_send(json!({
        "jsonrpc":"2.0", "method":"textDocument/didChange",
        "params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{"text":updated}]}
    }));
    let items = request(&mut lsp, 5, end);
    let item = items
        .iter()
        .find(|item| item["label"] == "ЦенаПозиции")
        .unwrap();
    assert_eq!(item["insertTextFormat"], 2);
    assert_eq!(item["kind"], 3);
    assert_eq!(item["data"]["method"], "ЦенаПозиции");
    let resolved = lsp.lsp_request(9, "completionItem/resolve", item.clone());
    for field in ["kind", "insertTextFormat", "textEdit", "data"] {
        assert_eq!(resolved["result"][field], item[field], "{field}");
    }
    assert_eq!(
        apply(&items, &new_call_line),
        format!("{prefix}ЦенаПозиции($0)); // ЦенаПозиции")
    );
    for (id, character) in [(6, end + 8), (7, "    Текст = \"".encode_utf16().count())] {
        assert!(request(&mut lsp, id, character).is_empty());
    }
    let commented_call = format!("{prefix}ценаПозиции // пояснение\n        (1));");
    let updated = source.replace(&line, &commented_call);
    lsp.lsp_send(json!({
        "jsonrpc":"2.0", "method":"textDocument/didChange",
        "params":{"textDocument":{"uri":uri,"version":3},"contentChanges":[{"text":updated}]}
    }));
    assert_eq!(
        apply(&request(&mut lsp, 10, end), &commented_call),
        format!("{prefix}ЦенаПозиции // пояснение\n        (1));")
    );
    assert_eq!(
        lsp.lsp_request(8, "shutdown", Value::Null)["result"],
        Value::Null
    );
    lsp.lsp_send(json!({"jsonrpc": "2.0", "method": "exit"}));
    assert_eq!(lsp.wait(), Some(0));
}

/// rule: INV.LSP.DOCUMENT-ADDRESS
#[test]
fn unica_lsp_opens_a_module_by_the_address_of_its_body() {
    let workspace = catalog_workspace();
    let module = workspace
        .path()
        .join("src/Catalogs/Items/Ext/ObjectModule.bsl");
    std::fs::create_dir_all(module.parent().unwrap()).unwrap();
    std::fs::write(&module, "Procedure Disk() EndProcedure\n").unwrap();
    let state = workspace.path().join(".unica-test-state");
    std::fs::create_dir_all(&state).unwrap();
    let _teardown = Teardown(state.clone());
    let mut lsp = Frontend::start(workspace.path(), &state, &["lsp"]);

    let opened = lsp.lsp_request(1, "initialize", initialize_params(workspace.path()));
    assert_eq!(
        opened["result"]["capabilities"]["workspace"]["textDocumentContent"]["schemes"],
        json!(["unica"]),
        "{opened}"
    );
    lsp.lsp_send(json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}));
    let uri = "unica://work/main/Catalog.Items.Module.Object.Body";
    let content = |frontend: &mut Frontend, id| {
        frontend.lsp_request(id, "workspace/textDocumentContent", json!({"uri": uri}))
    };

    let disk = content(&mut lsp, 2);
    assert_eq!(
        disk["result"]["text"], "Procedure Disk() EndProcedure\n",
        "{disk}"
    );

    lsp.lsp_send(json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didOpen",
        "params": {"textDocument": {
            "uri": uri, "languageId": "bsl", "version": 1,
            "text": "Procedure Buffer() EndProcedure\n",
        }},
    }));
    let buffer = content(&mut lsp, 3);
    assert_eq!(
        buffer["result"]["text"], "Procedure Buffer() EndProcedure\n",
        "{buffer}"
    );
    assert_eq!(
        std::fs::read_to_string(&module).unwrap(),
        "Procedure Disk() EndProcedure\n",
        "an open buffer is never written to the source"
    );

    // A file path names no document, even of a module of this workspace.
    let file = url::Url::from_file_path(std::fs::canonicalize(&module).unwrap()).unwrap();
    let refused = lsp.lsp_request(
        4,
        "workspace/textDocumentContent",
        json!({"uri": file.as_str()}),
    );
    assert_eq!(
        refused["error"]["message"], "unica: lsp_document_unknown",
        "{refused}"
    );

    lsp.lsp_request(5, "shutdown", Value::Null);
    lsp.lsp_send(json!({"jsonrpc": "2.0", "method": "exit"}));
    assert_eq!(lsp.wait(), Some(0));
}

// rule: INV.LSP.ERROR-CODES
#[test]
fn completion_and_hover_distinguish_document_and_position_errors() {
    let workspace = catalog_workspace();
    let (_teardown, mut lsp, uri) = open_catalog_module(workspace.path(), "// 😀");
    let mut id = 2;
    for method in ["textDocument/completion", "textDocument/hover"] {
        let mut request = |uri: &str, line, character| {
            let reply = lsp.lsp_request(
                id,
                method,
                json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}}),
            );
            id += 1;
            reply
        };
        for (uri, line, character, code, message) in [
            (
                "unica://foreign/main/Catalog.Items.Module.Object.Body",
                1,
                0,
                10000,
                "unica: lsp_document_unknown",
            ),
            (uri, 1, 0, 10001, "unica: lsp_position_invalid"),
            (uri, 0, 4, 10001, "unica: lsp_position_invalid"),
        ] {
            let reply = request(uri, line, character);
            assert_eq!(
                reply["error"],
                json!({"code": code, "message": message}),
                "{method}: {reply}"
            );
        }
        let expected = if method == "textDocument/completion" {
            json!({"isIncomplete": false, "items": []})
        } else {
            Value::Null
        };
        for character in [5, 99] {
            let reply = request(uri, 0, character);
            assert_eq!(reply.get("result"), Some(&expected), "{method}: {reply}");
        }
    }
    let item = json!({"label": "Foreign", "kind": 1, "custom": {"value": true}});
    let reply = lsp.lsp_request(id, "completionItem/resolve", item.clone());
    assert_eq!(reply["result"], item, "{reply}");
    lsp.lsp_request(id + 1, "shutdown", Value::Null);
    lsp.lsp_send(json!({"jsonrpc":"2.0","method":"exit"}));
    assert_eq!(lsp.wait(), Some(0));
}

/// rule: INV.LSP.NO-WRITES
#[test]
fn completion_tracks_a_parameter_renamed_only_in_the_editor() {
    let workspace = catalog_workspace();
    let source = "Procedure Example(ProbeOld)\n    Probe\nEndProcedure";
    let (_teardown, mut lsp, uri) = open_catalog_module(workspace.path(), source);
    for (id, expected, absent) in [(2, "ProbeOld", "ProbeNew"), (3, "ProbeNew", "ProbeOld")] {
        if id == 3 {
            lsp.lsp_send(json!({
                "jsonrpc":"2.0", "method":"textDocument/didChange",
                "params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{
                    "range":{"start":{"line":0,"character":23},"end":{"line":0,"character":26}},
                    "text":"New"
                }]}
            }));
        }
        let reply = lsp.lsp_request(
            id,
            "textDocument/completion",
            json!({"textDocument":{"uri":uri},"position":{"line":1,"character":9}}),
        );
        let items = reply["result"]["items"]
            .as_array()
            .expect("completion list");
        assert!(
            items.iter().any(|item| item["label"] == expected),
            "{expected}"
        );
        assert!(
            !items.iter().any(|item| item["label"] == absent),
            "{absent}"
        );
    }
    lsp.lsp_request(4, "shutdown", Value::Null);
    lsp.lsp_send(json!({"jsonrpc":"2.0","method":"exit"}));
    assert_eq!(lsp.wait(), Some(0));
    let module = workspace
        .path()
        .join("src/Catalogs/Items/Ext/ObjectModule.bsl");
    assert_eq!(std::fs::read_to_string(module).unwrap(), "");
}

#[test]
fn completion_inside_comments_and_string_literals_has_no_candidates() {
    let workspace = catalog_workspace();
    let (_teardown, mut lsp, uri) = open_catalog_module(
        workspace.path(),
        concat!(
            "Procedure Control()\nEndProcedure\n",
            "Procedure Example()\n    // Con\n    Text = \"Con\";\n    Text = \"\n    |Con\";\n",
            "    Con\nEndProcedure",
        ),
    );

    for (id, line, character) in [(2, 3, 10), (3, 4, 15), (4, 6, 8)] {
        let answer = lsp.lsp_request(
            id,
            "textDocument/completion",
            json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}}),
        );
        assert_eq!(answer["result"]["items"], json!([]), "{answer}");
    }
    let control = lsp.lsp_request(
        5,
        "textDocument/completion",
        json!({"textDocument": {"uri": uri}, "position": {"line": 7, "character": 7}}),
    );
    assert!(
        control["result"]["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["label"] == "Control")),
        "{control}"
    );
    lsp.lsp_request(6, "shutdown", Value::Null);
    lsp.lsp_send(json!({"jsonrpc": "2.0", "method": "exit"}));
    assert_eq!(lsp.wait(), Some(0));
}

#[test]
fn completion_inserts_the_metadata_name_through_either_catalog_alias() {
    let workspace = catalog_workspace();
    let (_teardown, mut lsp, uri) = open_catalog_module(
        workspace.path(),
        "Procedure Example()\n    Справочники.\n    Catalogs.\nEndProcedure",
    );

    for (line, prefix) in [(1, "    Справочники."), (2, "    Catalogs.")] {
        let character = prefix.encode_utf16().count();
        let answer = lsp.lsp_request(
            line + 1,
            "textDocument/completion",
            json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}}),
        );
        let item = answer["result"]["items"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["label"] == "Items"))
            .unwrap_or_else(|| panic!("missing catalog after {prefix}: {answer}"));
        assert_eq!(item["kind"], 7, "{item}"); // CompletionItemKind::Class
        let edit = &item["textEdit"];
        assert_eq!(
            edit["range"],
            json!({"start": {"line": line, "character": character}, "end": {"line": line, "character": character}}),
            "{item}"
        );
        let text = edit["newText"].as_str().unwrap();
        assert_eq!(format!("{prefix}{text}"), format!("{prefix}Items"));
    }
    lsp.lsp_request(4, "shutdown", Value::Null);
    lsp.lsp_send(json!({"jsonrpc": "2.0", "method": "exit"}));
    assert_eq!(lsp.wait(), Some(0));
}

#[test]
fn hover_on_literals_is_empty_and_local_call_keeps_its_documentation() {
    let workspace = catalog_workspace();
    let (_teardown, mut lsp, uri) = open_catalog_module(
        workspace.path(),
        concat!(
            "// Возвращает цену позиции.\n//\n",
            "Функция ЦенаПозиции(Знач Количество) Экспорт\n",
            "    Возврат Количество;\nКонецФункции\n",
            "Процедура Проверить()\n",
            "    Число = 12345;\n",
            "    Текст = \"строка\";\n",
            "    Дата = '20200101';\n",
            "    Цена = ЦенаПозиции(2);\nКонецПроцедуры",
        ),
    );

    for (id, line, character) in [(2, 6, 14), (3, 7, 15), (4, 8, 14)] {
        let answer = lsp.lsp_request(
            id,
            "textDocument/hover",
            json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}}),
        );
        assert_eq!(answer.get("result"), Some(&Value::Null), "{answer}");
    }
    let answer = lsp.lsp_request(
        5,
        "textDocument/hover",
        json!({"textDocument": {"uri": uri}, "position": {"line": 9, "character": 13}}),
    );
    let hover = &answer["result"];
    assert_eq!(
        hover["range"],
        json!({"start": {"line": 9, "character": 11}, "end": {"line": 9, "character": 22}}),
        "{answer}"
    );
    let contents = hover["contents"]["value"].as_str().unwrap();
    assert!(
        contents.contains("ЦенаПозиции(Знач Количество)"),
        "{contents}"
    );
    assert!(contents.contains("Возвращает цену позиции."), "{contents}");
    lsp.lsp_request(6, "shutdown", Value::Null);
    lsp.lsp_send(json!({"jsonrpc": "2.0", "method": "exit"}));
    assert_eq!(lsp.wait(), Some(0));
}

#[test]
fn completion_resolve_reads_local_bsldoc_from_the_current_buffer() {
    for formats in [json!(["markdown", "plaintext"]), json!(["plaintext"])] {
        let workspace = catalog_workspace();
        let source = concat!(
            "// Original description.\n",
            "//\n",
            "// Returns:\n",
            "//   String - The greeting.\n",
            "Function Greeting(Name, Prefix = \"Hello\")\n",
            "    Return Prefix + Name;\n",
            "EndFunction\n",
            "Procedure Example()\n",
            "    Greet\n",
            "EndProcedure\n",
        );
        let mut params = initialize_params(workspace.path());
        params["capabilities"]["textDocument"]["completion"]["completionItem"] = json!({
            "documentationFormat": formats,
            "resolveSupport": {"properties": ["detail", "documentation"]},
            "snippetSupport": true,
        });
        let (_teardown, mut lsp, uri) =
            open_catalog_module_with_params(workspace.path(), source, params);
        for (id, description, return_type) in [
            (2, "Original description.", "String"),
            (4, "Updated description.", "Number"),
        ] {
            if id == 4 {
                let updated = source
                    .replace("Original description.", description)
                    .replace("String - The greeting.", "Number - The greeting code.");
                lsp.lsp_send(json!({
                    "jsonrpc": "2.0", "method": "textDocument/didChange",
                    "params": {
                        "textDocument": {"uri": uri, "version": 2},
                        "contentChanges": [{"text": updated}],
                    },
                }));
            }
            let completion = lsp.lsp_request(
                id,
                "textDocument/completion",
                json!({
                    "textDocument": {"uri": uri},
                    "position": {"line": 8, "character": 9},
                }),
            );
            let item = completion["result"]["items"]
                .as_array()
                .and_then(|items| items.iter().find(|item| item["label"] == "Greeting"))
                .unwrap_or_else(|| panic!("missing Greeting: {completion}"));
            assert!(item["data"].is_object() && item["textEdit"].is_object());
            let response = lsp.lsp_request(id + 1, "completionItem/resolve", item.clone());
            let resolved = &response["result"];
            let detail = resolved["detail"].as_str().unwrap_or_default();
            assert!(
                detail.starts_with("Greeting(Name, Prefix = \"Hello\")"),
                "{response}"
            );
            assert!(detail.ends_with(&format!(" → {return_type}")), "{response}");
            let documentation = resolved["documentation"]["value"]
                .as_str()
                .unwrap_or_default();
            assert!(documentation.contains(description), "{response}");
            for field in ["kind", "data", "textEdit", "insertTextFormat"] {
                assert_eq!(resolved[field], item[field], "{field}");
            }
        }
        lsp.lsp_request(6, "shutdown", Value::Null);
        lsp.lsp_send(json!({"jsonrpc": "2.0", "method": "exit"}));
        assert_eq!(lsp.wait(), Some(0));
    }
}

fn open_catalog_module(workspace: &Path, source: &str) -> (Teardown, Frontend, &'static str) {
    open_catalog_module_with_params(workspace, source, initialize_params(workspace))
}

fn open_catalog_module_with_params(
    workspace: &Path,
    source: &str,
    params: Value,
) -> (Teardown, Frontend, &'static str) {
    let module = workspace.join("src/Catalogs/Items/Ext/ObjectModule.bsl");
    std::fs::create_dir_all(module.parent().unwrap()).unwrap();
    std::fs::write(module, "").unwrap();
    let state = workspace.join(".unica-test-state");
    std::fs::create_dir_all(&state).unwrap();
    let teardown = Teardown(state.clone());
    let mut lsp = Frontend::start(workspace, &state, &["lsp"]);
    let response = lsp.lsp_request(1, "initialize", params);
    assert!(response["result"]["capabilities"].is_object(), "{response}");
    lsp.lsp_send(json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}));
    let uri = "unica://work/main/Catalog.Items.Module.Object.Body";
    lsp.lsp_send(json!({
        "jsonrpc": "2.0", "method": "textDocument/didOpen",
        "params": {"textDocument": {"uri": uri, "languageId": "bsl", "version": 1, "text": source}}
    }));
    (teardown, lsp, uri)
}

#[test]
fn an_unknown_subcommand_fails_at_once_instead_of_starting_mcp() {
    let workspace = catalog_workspace();
    let state = workspace.path().join(".unica-test-state");
    std::fs::create_dir_all(&state).unwrap();
    let _teardown = Teardown(state.clone());
    for command in ["lspx", "serve", "LSP"] {
        let started = Instant::now();
        // Stdin stays open: MCP would wait on it instead of exiting.
        let mut child = Command::new(env!("CARGO_BIN_EXE_unica"))
            .arg(command)
            .current_dir(workspace.path())
            .env("UNICA_PROVIDER_STATE_DIR", &state)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut frontend = Frontend {
            stdin: child.stdin.take(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            child,
        };
        let code = frontend.wait();
        let mut stderr = String::new();
        frontend
            .child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        assert_eq!(code, Some(2), "{command}: {stderr}");
        assert!(
            stderr.contains(&format!("unknown command `{command}`")),
            "{stderr}"
        );
        let mut stdout = String::new();
        frontend.stdout.read_to_string(&mut stdout).unwrap();
        assert!(stdout.is_empty(), "nothing is written to stdout: {stdout}");
        assert!(started.elapsed() < RESPONSE_DEADLINE);
        assert!(
            std::fs::read_dir(&state).unwrap().next().is_none(),
            "no daemon was started for {command}"
        );
    }
}

#[test]
fn current_dynamic_list_row_uses_the_bound_table_source() {
    let workspace = catalog_workspace();
    let source = workspace.path().join("src");
    let catalog = source.join("Catalogs/Items.xml");
    let xml = std::fs::read_to_string(&catalog).unwrap();
    let owner_attribute = r#"<Attribute uuid="abababab-abab-4bab-8bab-abababababab"><Properties><Name>ForeignField</Name></Properties></Attribute>"#;
    std::fs::write(
        &catalog,
        xml.replace(
            "<ChildObjects/>",
            &format!("<ChildObjects><Form>List</Form>{owner_attribute}</ChildObjects>"),
        ),
    )
    .unwrap();
    let configuration = source.join("Configuration.xml");
    let xml = std::fs::read_to_string(&configuration).unwrap().replace(
        "<Catalog>Items</Catalog>",
        "<Catalog>Items</Catalog><Catalog>Prices</Catalog>",
    );
    std::fs::write(configuration, xml).unwrap();
    let metadata = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Catalog uuid="bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb"><Properties><Name>Prices</Name><CodeLength>9</CodeLength><DescriptionLength>50</DescriptionLength></Properties><ChildObjects><Attribute uuid="cccccccc-cccc-4ccc-8ccc-cccccccccccc"><Properties><Name>Цена</Name></Properties></Attribute></ChildObjects></Catalog></MetaDataObject>"#;
    std::fs::write(source.join("Catalogs/Prices.xml"), metadata).unwrap();
    let forms = source.join("Catalogs/Items/Forms");
    let form = forms.join("List/Ext");
    std::fs::create_dir_all(form.join("Form")).unwrap();
    std::fs::write(forms.join("List.xml"), r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Form uuid="dddddddd-dddd-4ddd-8ddd-dddddddddddd"><Properties><Name>List</Name><FormType>Managed</FormType></Properties></Form></MetaDataObject>"#).unwrap();
    std::fs::write(form.join("Form.xml"), r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:cfg="http://v8.1c.ru/8.1/data/enterprise/current-config" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" version="2.20"><ChildItems><Table name="ТаблицаЦен" id="1"><DataPath>ДанныеЦен</DataPath></Table></ChildItems><Attributes><Attribute name="ДанныеЦен" id="1"><Type><v8:Type>cfg:DynamicList</v8:Type></Type><Settings xsi:type="DynamicList"><MainTable>Catalog.Prices</MainTable><ManualQuery>false</ManualQuery></Settings></Attribute></Attributes></Form>"#).unwrap();
    let line = "    Элементы.ТаблицаЦен.ТекущиеДанные.";
    let text = format!("Процедура Показать()\n{line}\nКонецПроцедуры\n");
    std::fs::write(form.join("Form/Module.bsl"), &text).unwrap();
    let state = workspace.path().join(".unica-test-state");
    std::fs::create_dir_all(&state).unwrap();
    let _teardown = Teardown(state.clone());
    let mut editor = Frontend::start(workspace.path(), &state, &["lsp"]);
    editor.lsp_request(1, "initialize", initialize_params(workspace.path()));
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
    let uri = "unica://work/main/Catalog.Items.Form.List.Module.Form.Body";
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"bsl","version":1,"text":text}}}));
    let result = editor.lsp_request(2, "textDocument/completion", json!({"textDocument":{"uri":uri},"position":{"line":1,"character":line.encode_utf16().count()}}));
    let labels: Vec<_> = result["result"]["items"]
        .as_array()
        .unwrap_or_else(|| panic!("completion response: {result}"))
        .iter()
        .filter_map(|item| item["label"].as_str())
        .collect();
    for expected in ["Цена", "Наименование", "Код", "Ссылка"] {
        assert!(labels.contains(&expected), "{expected}: {labels:?}");
    }
    assert!(!labels.contains(&"ForeignField"), "{labels:?}");
    editor.lsp_request(3, "shutdown", Value::Null);
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"exit"}));
    assert_eq!(editor.wait(), Some(0));
}

/// rule: INV.SOURCE.COMPLETION-API-BOUNDARY
#[test]
fn completion_keeps_foreign_exports_and_alternate_platform_names_selectable() {
    let workspace = catalog_workspace();
    let source = workspace.path().join("src");
    let configuration = source.join("Configuration.xml");
    let xml = std::fs::read_to_string(&configuration)
        .unwrap()
        .replace(
            "</Properties>",
            "<ScriptVariant>Russian</ScriptVariant></Properties>",
        )
        .replace(
            "</ChildObjects>",
            "<CommonModule>Tools</CommonModule></ChildObjects>",
        );
    std::fs::write(configuration, xml).unwrap();
    let modules = source.join("CommonModules");
    std::fs::create_dir_all(modules.join("Tools/Ext")).unwrap();
    std::fs::write(modules.join("Tools.xml"), r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><CommonModule uuid="bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb"><Properties><Name>Tools</Name><Server>true</Server></Properties></CommonModule></MetaDataObject>"#).unwrap();
    let mut methods = String::new();
    for (region, method) in [
        ("ПрограммныйИнтерфейс", "FindPublic"),
        ("СлужебныйПрограммныйИнтерфейс", "FindInternal"),
        ("СлужебныеПроцедурыИФункции", "FindPrivate"),
    ] {
        methods.push_str(&format!(
            "#Область {region}\nПроцедура {method}() Экспорт\nКонецПроцедуры\n#КонецОбласти\n"
        ));
    }
    std::fs::write(modules.join("Tools/Ext/Module.bsl"), methods).unwrap();
    let object_module = source.join("Catalogs/Items/Ext");
    std::fs::create_dir_all(&object_module).unwrap();
    let buffer = "Процедура Проверить()\nTools.Find\nCata\nКонецПроцедуры";
    std::fs::write(object_module.join("ObjectModule.bsl"), buffer).unwrap();

    let state = workspace.path().join(".unica-test-state");
    std::fs::create_dir_all(&state).unwrap();
    let _teardown = Teardown(state.clone());
    let mut editor = Frontend::start(workspace.path(), &state, &["lsp"]);
    let mut params = initialize_params(workspace.path());
    params["locale"] = json!("en");
    editor.lsp_request(1, "initialize", params);
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
    let uri = "unica://work/main/Catalog.Items.Module.Object.Body";
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"bsl","version":1,"text":buffer}}}));

    fn candidate<'a>(reply: &'a Value, label: &str) -> &'a Value {
        reply["result"]["items"]
            .as_array()
            .expect("completion items")
            .iter()
            .find(|item| item["label"] == label)
            .unwrap_or_else(|| panic!("missing {label}"))
    }
    let exports = editor.lsp_request(
        2,
        "textDocument/completion",
        json!({"textDocument":{"uri":uri},"position":{"line":1,"character":10}}),
    );
    let mut previous = "";
    for (name, recommendation) in [
        ("FindPublic", Value::Null),
        (
            "FindInternal",
            json!({"group":1,"reason":"Служебный API другой библиотеки"}),
        ),
        (
            "FindPrivate",
            json!({"group":2,"reason":"Внутренний метод другой подсистемы"}),
        ),
    ] {
        let item = candidate(&exports, name);
        assert_eq!(item["data"]["unicaRecommendation"], recommendation);
        let sort = item["sortText"].as_str().unwrap();
        assert!(previous < sort);
        previous = sort;
        assert_eq!(
            item["textEdit"],
            json!({"range":{"start":{"line":1,"character":6},"end":{"line":1,"character":10}},"newText":format!("{name}()")})
        );
    }

    let names = editor.lsp_request(
        3,
        "textDocument/completion",
        json!({"textDocument":{"uri":uri},"position":{"line":2,"character":4}}),
    );
    let preferred = candidate(&names, "Справочники");
    let alternate = candidate(&names, "Catalogs");
    let filter = alternate["filterText"]
        .as_str()
        .unwrap_or_else(|| alternate["label"].as_str().unwrap());
    assert!(filter.to_ascii_lowercase().starts_with("cata"), "{filter}");
    assert!(preferred["data"]["unicaRecommendation"].is_null());
    assert!(preferred["sortText"].as_str().unwrap() < alternate["sortText"].as_str().unwrap());
    assert_eq!(
        alternate["data"]["unicaRecommendation"],
        json!({"group":1,"source":"scriptVariant","reason":"Встроенный язык Русский"})
    );
    assert_eq!(
        alternate["textEdit"],
        json!({"range":{"start":{"line":2,"character":0},"end":{"line":2,"character":4}},"newText":"Catalogs"})
    );

    editor.lsp_request(4, "shutdown", Value::Null);
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"exit"}));
    assert_eq!(editor.wait(), Some(0));
}

#[test]
fn bare_object_attribute_has_its_declared_type_and_owner() {
    bare_attribute_requests(false);
}

#[test]
fn bare_form_attributes_include_the_main_attribute_and_exclude_object_fields() {
    bare_attribute_requests(true);
}

fn bare_attribute_requests(form: bool) {
    let workspace = catalog_workspace();
    let src = workspace.path().join("src");
    let catalog = src.join("Catalogs/Items.xml");
    let xml = std::fs::read_to_string(&catalog).unwrap().replace("<ChildObjects/>", r#"<ChildObjects><Attribute uuid="cccccccc-cccc-4ccc-8ccc-cccccccccccc"><Properties><Name>FlagItem</Name><Type xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema"><v8:Type>xs:string</v8:Type><v8:StringQualifiers><v8:Length>10</v8:Length><v8:AllowedLength>Variable</v8:AllowedLength></v8:StringQualifiers></Type></Properties></Attribute><Form>Card</Form></ChildObjects>"#);
    std::fs::write(catalog, xml).unwrap();
    let forms = src.join("Catalogs/Items/Forms");
    std::fs::create_dir_all(forms.join("Card/Ext/Form")).unwrap();
    std::fs::write(forms.join("Card.xml"),r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Form uuid="dddddddd-dddd-4ddd-8ddd-dddddddddddd"><Properties><Name>Card</Name><FormType>Managed</FormType></Properties></Form></MetaDataObject>"#).unwrap();
    std::fs::write(forms.join("Card/Ext/Form.xml"),r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:cfg="http://v8.1c.ru/8.1/data/enterprise/current-config" version="2.20"><Attributes><Attribute name="Объект" id="1"><Type><v8:Type>cfg:CatalogObject.Items</v8:Type></Type><MainAttribute>true</MainAttribute></Attribute><Attribute name="FlagForm" id="2"><Type><v8:Type>xs:string</v8:Type></Type></Attribute></Attributes></Form>"#).unwrap();
    let (uri, file, own, foreign, owner) = if form {
        (
            "unica://work/main/Catalog.Items.Form.Card.Module.Form.Body",
            forms.join("Card/Ext/Form/Module.bsl"),
            "FlagForm",
            "FlagItem",
            "Card",
        )
    } else {
        (
            "unica://work/main/Catalog.Items.Module.Object.Body",
            src.join("Catalogs/Items/Ext/ObjectModule.bsl"),
            "FlagItem",
            "FlagForm",
            "Items",
        )
    };
    let buffer = format!(
        "Процедура Проверить()\n    Сообщить({own});\n    Сообщить(Объект);\n    Сообщить(Объект.FlagItem);\nКонецПроцедуры\nПроцедура Затенение()\n    Перем {own};\n    Сообщить({own});\nКонецПроцедуры"
    );
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, &buffer).unwrap();
    let manager_uri = "unica://work/main/Catalog.Items.Module.Manager.Body";
    let manager = "Процедура Проверить(FlagParameter)\n    Сообщить(FlagItem);\nКонецПроцедуры";
    std::fs::create_dir_all(src.join("Catalogs/Items/Ext")).unwrap();
    std::fs::write(src.join("Catalogs/Items/Ext/ManagerModule.bsl"), manager).unwrap();
    let state = workspace.path().join(".unica-test-state");
    std::fs::create_dir_all(&state).unwrap();
    let _teardown = Teardown(state.clone());
    let mut editor = Frontend::start(workspace.path(), &state, &["lsp"]);
    let mut params = initialize_params(workspace.path());
    params["locale"] = json!("ru");
    editor.lsp_request(1, "initialize", params);
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"bsl","version":1,"text":buffer}}}));
    let position = "    Сообщить(".encode_utf16().count() + 2;
    let request =
        |line| json!({"textDocument":{"uri":uri},"position":{"line":line,"character":position}});
    let completion = editor.lsp_request(2, "textDocument/completion", request(1));
    let items = completion["result"]["items"]
        .as_array()
        .expect("completion list");
    assert!(items.iter().any(|i| i["label"] == own), "missing {own}");
    assert!(
        !items.iter().any(|i| i["label"] == foreign),
        "unexpected {foreign}"
    );
    let hover = editor.lsp_request(3, "textDocument/hover", request(1));
    let markup = hover["result"]["contents"]["value"]
        .as_str()
        .expect("attribute hover");
    assert!(
        markup.contains(own) && markup.contains("Строка") && markup.contains(owner),
        "{markup}"
    );
    if form {
        let reply = editor.lsp_request(4, "textDocument/completion", request(2));
        assert!(reply["result"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["label"] == "Объект"));
        let hover = editor.lsp_request(5, "textDocument/hover", request(2));
        let markup = hover["result"]["contents"]["value"]
            .as_str()
            .expect("main attribute hover");
        assert!(
            markup.contains("Объект") && markup.contains("Items") && markup.contains(owner),
            "{markup}"
        );
    }
    let shadow = editor.lsp_request(6, "textDocument/completion", request(7));
    let same_name: Vec<_> = shadow["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["label"] == own)
        .collect();
    assert_eq!(same_name.len(), 1);
    assert_eq!(same_name[0]["kind"], 6, "shadowed name must be a variable");
    let hover = editor.lsp_request(7, "textDocument/hover", request(7));
    assert!(hover["result"]["contents"]["value"]
        .as_str()
        .unwrap()
        .contains("Локальная переменная"));
    if form {
        let qualified = json!({"textDocument":{"uri":uri},"position":{"line":3,"character":position+"Объект.".encode_utf16().count()}});
        let reply = editor.lsp_request(8, "textDocument/completion", qualified.clone());
        let fields = reply["result"]["items"].as_array().unwrap();
        assert!(fields.iter().any(|i| i["label"] == "FlagItem"));
        assert!(!fields.iter().any(|i| i["label"] == "FlagForm"));
        let hover = editor.lsp_request(9, "textDocument/hover", qualified);
        let text = hover["result"]["contents"]["value"].as_str().unwrap();
        assert!(
            text.contains("FlagItem") && text.contains("Реквизит"),
            "{text}"
        );

        editor.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":manager_uri,"languageId":"bsl","version":1,"text":manager}}}));
        let position =
            json!({"textDocument":{"uri":manager_uri},"position":{"line":1,"character":position}});
        let reply = editor.lsp_request(10, "textDocument/completion", position.clone());
        let fields = reply["result"]["items"].as_array().unwrap();
        assert!(fields.iter().any(|i| i["label"] == "FlagParameter"));
        assert!(!fields
            .iter()
            .any(|i| i["label"] == "FlagItem" || i["label"] == "FlagForm"));
        let hover = editor.lsp_request(11, "textDocument/hover", position);
        assert!(hover.get("error").is_none(), "{hover}");
        assert!(!hover["result"]["contents"]["value"]
            .as_str()
            .unwrap_or_default()
            .contains("Реквизит"));
    }
    editor.lsp_request(12, "shutdown", Value::Null);
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"exit"}));
    assert_eq!(editor.wait(), Some(0));
}

#[test]
fn completion_in_nested_preprocessor_branch_excludes_the_opposite_branch() {
    assert_form_method_completion(
        "#Если Сервер Тогда
#Если Сервер Тогда
&НаСервере
Процедура КандидатВнутренний()
КонецПроцедуры
#Иначе
&НаСервере
Процедура КандидатПротивоположный()
КонецПроцедуры
#КонецЕсли
&НаСервере
Процедура Проверить()
    Кандидат¦Внутренний();
КонецПроцедуры
#КонецЕсли",
        &["КандидатВнутренний"],
        &["КандидатПротивоположный"],
    );
}

#[test]
fn completion_inside_impossible_branch_keeps_ordinary_methods() {
    assert_form_method_completion(
        "&НаСервере
Процедура КандидатОбычный()
КонецПроцедуры

&НаСервере
Процедура Проверить()
#Если Сервер И Не Сервер Тогда
    Кандидат¦Обычный();
#КонецЕсли
КонецПроцедуры",
        &["КандидатОбычный"],
        &[],
    );
}

#[test]
fn form_server_method_completion_excludes_client_only_method() {
    assert_form_method_completion(
        "&НаКлиенте
Процедура КандидатКлиент()
КонецПроцедуры
&НаСервере
Процедура КандидатСервер()
КонецПроцедуры
&НаСервере
Процедура Проверить()
    Кандидат¦Сервер();
КонецПроцедуры",
        &["КандидатСервер"],
        &["КандидатКлиент"],
    );
}

#[test]
fn form_client_method_completion_includes_callable_server_method() {
    assert_form_method_completion(
        "&НаСервере
Процедура КандидатСервер()
КонецПроцедуры
&НаКлиенте
Процедура Проверить()
    Кандидат¦Сервер();
КонецПроцедуры",
        &["КандидатСервер"],
        &[],
    );
}

#[test]
fn hover_distinguishes_form_compilation_directives_and_excluded_declarations() {
    let workspace = catalog_workspace();
    let forms = completion_form(&workspace);
    let source = concat!(
        "// Разрешённый вызов.\n",
        "&НаСервере\nПроцедура СКонтекстом()\nКонецПроцедуры\n",
        "&НаСервереБезКонтекста\nПроцедура БезКонтекста()\nКонецПроцедуры\n",
        "#Если Сервер И Не Сервер Тогда\nПроцедура Исключена()\nКонецПроцедуры\n#КонецЕсли\n",
        "Процедура Неизвестно()\nКонецПроцедуры\n",
        "&НаКлиенте\nПроцедура Проверить()\n    СКонтекстом();\n    БезКонтекста();\nКонецПроцедуры\n",
        "#Если Клиент Тогда\n// Клиентская ветка.\nПроцедура Ветка(Первый)\nКонецПроцедуры\n",
        "#Иначе\n// Серверная ветка.\nПроцедура Ветка(Второй)\nКонецПроцедуры\n#КонецЕсли\n",
        "&НаСервере\nПроцедура ВызовИзВетки()\n    Ветка(1);\nКонецПроцедуры\n",
    );
    std::fs::write(forms.join("Card/Ext/Form/Module.bsl"), source).unwrap();
    let uri = "unica://work/main/Catalog.Items.Form.Card.Module.Form.Body";
    let state = workspace.path().join(".unica-test-state");
    std::fs::create_dir_all(&state).unwrap();
    let _teardown = Teardown(state.clone());
    let mut editor = Frontend::start(workspace.path(), &state, &["lsp"]);
    editor.lsp_request(1, "initialize", initialize_params(workspace.path()));
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"bsl","version":1,"text":source}}}));
    for (line, character, expected) in [
        (
            15,
            6,
            vec![
                "`&НаСервере`",
                "Разрешённый вызов.",
                "Серверный вызов: доступен",
            ],
        ),
        (
            16,
            6,
            vec!["`&НаСервереБезКонтекста`", "Серверный вызов: доступен"],
        ),
        (8, 12, vec!["Исключена()", "объявление исключено"]),
        (
            11,
            12,
            vec!["Неизвестно()", "Контексты компиляции: неизвестны"],
        ),
        (20, 12, vec!["Ветка(Первый)", "Клиентская ветка."]),
        (24, 12, vec!["Ветка(Второй)", "Серверная ветка."]),
        (29, 6, vec!["Ветка(Второй)", "Серверная ветка."]),
    ] {
        let reply = editor.lsp_request(
            2 + line as u64,
            "textDocument/hover",
            json!({"textDocument":{"uri":uri},"position":{"line":line,"character":character}}),
        );
        let hover = reply["result"]["contents"]["value"]
            .as_str()
            .unwrap_or_default();
        for expected in expected {
            assert!(hover.contains(expected), "{reply}");
        }
    }
    editor.lsp_request(40, "shutdown", Value::Null);
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"exit"}));
    assert_eq!(editor.wait(), Some(0));
}

#[test]
fn completion_keeps_methods_in_both_branches_of_unknown_flag() {
    assert_form_method_completion(
        "#Если ФлагРасширения Тогда
&НаСервере
Процедура КандидатПервый()
КонецПроцедуры
#Иначе
&НаСервере
Процедура КандидатВторой()
КонецПроцедуры
#КонецЕсли
&НаСервере
Процедура Проверить()
    Кандидат¦Первый();
КонецПроцедуры",
        &["КандидатПервый", "КандидатВторой"],
        &[],
    );
}

fn assert_form_method_completion(marked: &str, visible: &[&str], hidden: &[&str]) {
    let workspace = catalog_workspace();
    let forms = completion_form(&workspace);
    let (before, after) = marked.split_once('¦').unwrap();
    let buffer = format!("{before}{after}");
    std::fs::write(forms.join("Card/Ext/Form/Module.bsl"), &buffer).unwrap();
    let uri = "unica://work/main/Catalog.Items.Form.Card.Module.Form.Body";
    let state = workspace.path().join(".unica-test-state");
    std::fs::create_dir_all(&state).unwrap();
    let _teardown = Teardown(state.clone());
    let mut editor = Frontend::start(workspace.path(), &state, &["lsp"]);
    editor.lsp_request(1, "initialize", initialize_params(workspace.path()));
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"bsl","version":1,"text":buffer}}}));
    let line = before.lines().count() - 1;
    let character = before.lines().last().unwrap().encode_utf16().count();
    let reply = editor.lsp_request(
        2,
        "textDocument/completion",
        json!({"textDocument":{"uri":uri},"position":{"line":line,"character":character}}),
    );
    let candidates: Vec<_> = reply["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["label"].as_str())
        .filter(|label| label.starts_with("Кандидат"))
        .collect();
    for name in visible {
        assert!(candidates.contains(name), "missing {name}: {candidates:?}");
    }
    for name in hidden {
        assert!(
            !candidates.contains(name),
            "unexpected {name}: {candidates:?}"
        );
    }
    editor.lsp_request(3, "shutdown", Value::Null);
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"exit"}));
    assert_eq!(editor.wait(), Some(0));
}

#[test]
fn common_module_export_from_client_form_respects_server_call_when_known() {
    let workspace = catalog_workspace();
    let forms = completion_form(&workspace);
    let src = workspace.path().join("src");
    let config = src.join("Configuration.xml");
    let mut xml = std::fs::read_to_string(&config).unwrap();
    let modules = src.join("CommonModules");
    for (index, (name, execution_properties)) in [
        ("Allowed", "<ClientOrdinaryApplication>false</ClientOrdinaryApplication><ExternalConnection>false</ExternalConnection><ServerCall>true</ServerCall>"),
        ("Denied", "<ClientOrdinaryApplication>false</ClientOrdinaryApplication><ExternalConnection>false</ExternalConnection><ServerCall>false</ServerCall>"),
        ("Unknown", ""), ("Partial", "<ClientOrdinaryApplication>false</ClientOrdinaryApplication><ServerCall>false</ServerCall>"),
    ]
    .iter()
    .enumerate()
    {
        xml = xml.replace(
            "</ChildObjects>",
            &format!("<CommonModule>{name}</CommonModule></ChildObjects>"),
        );
        let method_dir = modules.join(name).join("Ext");
        std::fs::create_dir_all(&method_dir).unwrap();
        std::fs::write(modules.join(format!("{name}.xml")),format!(r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><CommonModule uuid="bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb{index}"><Properties><Name>{name}</Name><Server>true</Server><ClientManagedApplication>false</ClientManagedApplication>{execution_properties}</Properties></CommonModule></MetaDataObject>"#)).unwrap();
        std::fs::write(method_dir.join("Module.bsl"), "#Область ПрограммныйИнтерфейс\nПроцедура FindPublic() Экспорт\nКонецПроцедуры\n#КонецОбласти").unwrap();
    }
    std::fs::write(config, xml).unwrap();
    let marked = "&НаКлиенте\nПроцедура ПроверитьКлиент()\n    Allowed.Find¦Public();\n    Denied.Find¦Public();\n    Unknown.Find¦Public();\n    Partial.Find¦Public();\nКонецПроцедуры\n&НаСервере\nПроцедура ПроверитьСервер()\n    Denied.Find¦Public();\nКонецПроцедуры";
    let buffer = marked.replace('¦', "");
    std::fs::write(forms.join("Card/Ext/Form/Module.bsl"), &buffer).unwrap();
    let uri = "unica://work/main/Catalog.Items.Form.Card.Module.Form.Body";
    let state = workspace.path().join(".unica-test-state");
    std::fs::create_dir_all(&state).unwrap();
    let _teardown = Teardown(state.clone());
    let mut editor = Frontend::start(workspace.path(), &state, &["lsp"]);
    editor.lsp_request(1, "initialize", initialize_params(workspace.path()));
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"bsl","version":1,"text":buffer}}}));
    for (line, visible) in [(2, true), (3, false), (4, true), (5, false), (9, true)] {
        let statement = marked.lines().nth(line).unwrap();
        let character = statement.split_once('¦').unwrap().0.encode_utf16().count();
        let reply = editor.lsp_request(
            line as u64 + 2,
            "textDocument/completion",
            json!({"textDocument":{"uri":uri},"position":{"line":line,"character":character}}),
        );
        let items = reply["result"]["items"]
            .as_array()
            .expect("completion list");
        assert_eq!(
            items.iter().any(|item| item["label"] == "FindPublic"),
            visible,
            "{statement}: {items:?}"
        );
    }
    for (line, context, status) in [
        (2, "Сервер", "доступен из текущего контекста"),
        (3, "Сервер", "запрещён настройками общего модуля"),
        (4, "неизвестны", "настройка общего модуля неизвестна"),
        (
            9,
            "Сервер",
            "запрещён настройками общего модуля. Прямой вызов доступен",
        ),
    ] {
        let statement = marked.lines().nth(line).unwrap();
        let character = statement.split_once('¦').unwrap().0.encode_utf16().count();
        let reply = editor.lsp_request(
            20 + line as u64,
            "textDocument/hover",
            json!({"textDocument":{"uri":uri},"position":{"line":line,"character":character}}),
        );
        let hover = reply["result"]["contents"]["value"]
            .as_str()
            .unwrap_or_default();
        for expected in [
            "FindPublic() Экспорт",
            &format!("Контексты компиляции: {context}"),
            &format!("Серверный вызов: {status}"),
        ] {
            assert!(hover.contains(expected), "{reply}");
        }
    }
    editor.lsp_request(30, "shutdown", Value::Null);
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"exit"}));
    assert_eq!(editor.wait(), Some(0));
}

fn completion_form(workspace: &tempfile::TempDir) -> PathBuf {
    let catalog = workspace.path().join("src/Catalogs/Items.xml");
    let descriptor = std::fs::read_to_string(&catalog).unwrap().replace(
        "<ChildObjects/>",
        "<ChildObjects><Form>Card</Form></ChildObjects>",
    );
    std::fs::write(catalog, descriptor).unwrap();
    let forms = workspace.path().join("src/Catalogs/Items/Forms");
    std::fs::create_dir_all(forms.join("Card/Ext/Form")).unwrap();
    std::fs::write(forms.join("Card.xml"), r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Form uuid="dddddddd-dddd-4ddd-8ddd-dddddddddddd"><Properties><Name>Card</Name><FormType>Managed</FormType></Properties></Form></MetaDataObject>"#).unwrap();
    std::fs::write(
        forms.join("Card/Ext/Form.xml"),
        r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform" version="2.20"><Attributes/></Form>"#,
    )
    .unwrap();
    forms
}

#[test]
fn continue_completion_follows_loop_body_in_both_script_variants() {
    for (variant, locale, keyword, close_loop, close_try, except, marked) in [
        (
            "Russian",
            "ru",
            "Продолжить",
            "КонецЦикла",
            "КонецПопытки",
            "Исключение",
            "Процедура Проверка()
    Пока Продол¦жатьРаботу Цикл
        Для Счетчик = 1 По 2 Цикл
            Продол¦;
        КонецЦикла;
        Если Истина Тогда
            ~Повтор: Продол¦;
        КонецЕсли;
    КонецЦикла;
КонецПроцедуры

Процедура Рядом()
    Продол¦;
КонецПроцедуры

Процедура Завершения()
    Пока Истина Цикл
        КонецЦи¦; // Готово
    Попытка
    Исключение
        ¦
КонецПроцедуры",
        ),
        (
            "English",
            "en",
            "Continue",
            "EndDo",
            "EndTry",
            "Except",
            "Procedure CheckLoop()
    While Conti¦nuingWork Do
        For Counter = 1 To 2 Do
            Conti¦;
        EndDo;
        If True Then
            ~Retry: Conti¦;
        EndIf;
    EndDo;
EndProcedure

Procedure Neighbor()
    Conti¦;
EndProcedure

Procedure Closers()
    While True Do
        EndD¦; // Done
    Try
    Except
        ¦
EndProcedure",
        ),
    ] {
        let workspace = catalog_workspace();
        let src = workspace.path().join("src");
        let config = src.join("Configuration.xml");
        let descriptor = std::fs::read_to_string(&config).unwrap().replace(
            "</Properties>",
            &format!("<ScriptVariant>{variant}</ScriptVariant></Properties>"),
        );
        std::fs::write(config, descriptor).unwrap();
        let module = src.join("Catalogs/Items/Ext");
        std::fs::create_dir_all(&module).unwrap();
        let buffer = marked.replace('¦', "");
        std::fs::write(module.join("ObjectModule.bsl"), &buffer).unwrap();
        let state = workspace.path().join(".unica-test-state");
        std::fs::create_dir_all(&state).unwrap();
        let _teardown = Teardown(state.clone());
        let mut editor = Frontend::start(workspace.path(), &state, &["lsp"]);
        let mut initialize = initialize_params(workspace.path());
        initialize["locale"] = json!(locale);
        editor.lsp_request(1, "initialize", initialize);
        editor.lsp_send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
        let uri = "unica://work/main/Catalog.Items.Module.Object.Body";
        editor.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"bsl","version":1,"text":buffer}}}));
        for (line, visible) in [(1, false), (3, true), (6, true), (12, false)] {
            let prefix = marked.lines().nth(line).unwrap().split_once('¦').unwrap().0;
            let character = prefix.encode_utf16().count();
            let reply = editor.lsp_request(
                line as u64 + 2,
                "textDocument/completion",
                json!({"textDocument":{"uri":uri},"position":{"line":line,"character":character}}),
            );
            let candidates = reply["result"]["items"]
                .as_array()
                .expect("completion list");
            let item = candidates.iter().find(|item| item["label"] == keyword);
            assert_eq!(item.is_some(), visible, "{variant}, line {line}: {keyword}");
            if let Some(item) = item {
                assert_eq!(item["kind"], 14, "{keyword} must be a keyword");
            }
        }
        for (line, closer, unwanted) in [(17, close_loop, keyword), (20, close_try, except)] {
            let line_text = marked.lines().nth(line).unwrap();
            let (before, _) = line_text.split_once('¦').unwrap();
            let character = before.encode_utf16().count();
            let reply = editor.lsp_request(
                line as u64 + 2,
                "textDocument/completion",
                json!({"textDocument":{"uri":uri},"position":{"line":line,"character":character}}),
            );
            let candidates = reply["result"]["items"]
                .as_array()
                .expect("completion list");
            assert!(candidates.iter().all(|item| item["label"] != unwanted));
            let item = candidates
                .iter()
                .find(|item| item["label"] == closer)
                .unwrap_or_else(|| panic!("{variant}, line {line}: missing {closer}"));
            assert_eq!(item["kind"], 14);
            assert_ne!(item["insertTextFormat"], 2);
            let edit = &item["textEdit"];
            assert_eq!(
                edit["range"],
                json!({"start":{"line":line,"character":0},"end":{"line":line,"character":character}})
            );
            assert_eq!(edit["newText"], format!("    {closer}"));
        }
        editor.lsp_request(30, "shutdown", Value::Null);
        editor.lsp_send(json!({"jsonrpc":"2.0","method":"exit"}));
        assert_eq!(editor.wait(), Some(0));
    }
}

#[test]
fn conditional_construct_completion_applies_localized_snippet_edits() {
    for (variant, locale, open, then, end, procedure, end_procedure) in [
        (
            "Russian",
            "ru",
            "Если",
            "Тогда",
            "КонецЕсли",
            "Процедура",
            "КонецПроцедуры",
        ),
        (
            "English",
            "en",
            "If",
            "Then",
            "EndIf",
            "Procedure",
            "EndProcedure",
        ),
    ] {
        let workspace = catalog_workspace();
        let src = workspace.path().join("src");
        let config = src.join("Configuration.xml");
        let xml = std::fs::read_to_string(&config).unwrap().replace(
            "</Properties>",
            &format!("<ScriptVariant>{variant}</ScriptVariant></Properties>"),
        );
        std::fs::write(config, xml).unwrap();
        let module = src.join("Catalogs/Items/Ext");
        std::fs::create_dir_all(&module).unwrap();
        let prefix = "\t\tValue = \"🧾\"; ";
        let suffix = " // keep";
        let line = format!("{prefix}{open}Suffix{suffix}");
        let buffer = format!("{procedure} Test()\r\n\t{open} TestOuter {then}\r\n{line}\r\n\t{end};\r\n{end_procedure}\r\n");
        std::fs::write(module.join("ObjectModule.bsl"), &buffer).unwrap();
        let state = workspace.path().join(".unica-test-state");
        std::fs::create_dir_all(&state).unwrap();
        let _teardown = Teardown(state.clone());
        let uri = "unica://work/main/Catalog.Items.Module.Object.Body";
        let label = format!("{open} … {end}");
        for supports_snippets in [false, true] {
            let mut editor = Frontend::start(workspace.path(), &state, &["lsp"]);
            let mut initialize = initialize_params(workspace.path());
            initialize["locale"] = json!(locale);
            initialize["capabilities"]["textDocument"]["completion"]["completionItem"]
                ["snippetSupport"] = json!(supports_snippets);
            editor.lsp_request(1, "initialize", initialize);
            editor.lsp_send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
            editor.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"bsl","version":1,"text":buffer}}}));
            let start = prefix.encode_utf16().count();
            let keyword_end = start + open.encode_utf16().count();
            let reply = editor.lsp_request(
                2,
                "textDocument/completion",
                json!({"textDocument":{"uri":uri},"position":{"line":2,"character":keyword_end}}),
            );
            let items = reply["result"]["items"]
                .as_array()
                .expect("completion list");
            let matching = |name: &str| {
                items
                    .iter()
                    .filter(|item| item["label"] == name)
                    .collect::<Vec<_>>()
            };
            let ordinary = matching(open);
            assert_eq!(ordinary.len(), 1, "{variant}: {open}");
            let constructs = matching(&label);
            assert_eq!(
                constructs.len(),
                usize::from(supports_snippets),
                "{variant}: {label}"
            );
            if let Some(item) = constructs.first() {
                let keyword_order = ordinary[0]["sortText"].as_str().unwrap();
                let snippet_order = item["sortText"].as_str().unwrap();
                assert!(
                    keyword_order < snippet_order,
                    "{variant}: {keyword_order}, {snippet_order}"
                );
                assert_eq!(item["insertTextFormat"], 2);
                let edit = &item["textEdit"];
                let replace_end = keyword_end + "Suffix".len();
                assert_eq!(
                    edit["range"],
                    json!({"start":{"line":2,"character":start},"end":{"line":2,"character":replace_end}})
                );
                let mut text = line.encode_utf16().collect::<Vec<_>>();
                let from = edit["range"]["start"]["character"].as_u64().unwrap() as usize;
                let to = edit["range"]["end"]["character"].as_u64().unwrap() as usize;
                text.splice(from..to, edit["newText"].as_str().unwrap().encode_utf16());
                let applied = String::from_utf16(&text).unwrap();
                let condition = if let Some(begin) = applied.find("${1:") {
                    let close = applied[begin..].find('}').expect("condition placeholder");
                    &applied[begin..=begin + close]
                } else {
                    "$1"
                };
                assert_eq!(
                    applied
                        .replace(condition, "TestCondition")
                        .replace("$0", "TestBody"),
                    format!(
                        "{prefix}{open} TestCondition {then}\r\n\t\t\tTestBody\r\n\t\t{end};{suffix}"
                    )
                );
            } else {
                assert!(items.iter().all(|item| item["insertTextFormat"] != 2));
            }
            if supports_snippets {
                let alternatives: Vec<_> = items
                    .iter()
                    .filter(|candidate| {
                        candidate["kind"] == 15
                            && candidate["textEdit"]["newText"]
                                .as_str()
                                .is_some_and(|text| {
                                    text.contains(if locale == "ru" {
                                        "Иначе"
                                    } else {
                                        "Else"
                                    })
                                })
                    })
                    .collect();
                assert_eq!(alternatives.len(), 1, "{variant}: alternative conditional");
                let headers = if locale == "ru" {
                    [
                        ("Если Условие ¦Тогда\nКонецЕсли;", "Тогда"),
                        ("Пока Условие ¦Цикл\nКонецЦикла;", "Цикл"),
                        (
                            "Для ¦Каждого Элемент Из Коллекция Цикл\nКонецЦикла;",
                            "Каждого",
                        ),
                        ("Для Каждого Элемент ¦Из Коллекция Цикл\nКонецЦикла;", "Из"),
                        ("Для Счетчик = 1 ¦По 10 Цикл\nКонецЦикла;", "По"),
                    ]
                } else {
                    [
                        ("If Condition ¦Then\nEndIf;", "Then"),
                        ("While Condition ¦Do\nEndDo;", "Do"),
                        ("For ¦Each Item In Collection Do\nEndDo;", "Each"),
                        ("For Each Item ¦In Collection Do\nEndDo;", "In"),
                        ("For Counter = 1 ¦To 10 Do\nEndDo;", "To"),
                    ]
                };
                for (index, (header, expected)) in headers.into_iter().enumerate() {
                    let updated = format!(
                        "{procedure} Test()\n{}\n{end_procedure}",
                        header.replace('¦', "")
                    );
                    editor.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":index+2},"contentChanges":[{"text":updated}]}}));
                    let col = header.split_once('¦').unwrap().0.encode_utf16().count();
                    let reply = editor.lsp_request(
                        index as u64 + 4,
                        "textDocument/completion",
                        json!({"textDocument":{"uri":uri},"position":{"line":1,"character":col}}),
                    );
                    let choices = reply["result"]["items"]
                        .as_array()
                        .expect("completion list");
                    let exact: Vec<_> = choices.iter().filter(|c| c["label"] == expected).collect();
                    assert_eq!(exact.len(), 1, "{variant}: {expected}");
                    assert_eq!(exact[0]["kind"], 14);
                    let rank = exact[0]["sortText"].as_str().unwrap();
                    let first_choice = choices.iter().filter_map(|c| c["sortText"].as_str()).min();
                    assert_eq!(Some(rank), first_choice, "{variant}: {header}");
                }
            }
            if supports_snippets {
                // The closing line is already present at the insertion indentation.
                let existing =
                    format!("{procedure} Test()\r\n\t{open}\r\n\t{end};\r\n{end_procedure}");
                editor.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":20},"contentChanges":[{"text":existing}]}}));
                let reply = editor.lsp_request(10, "textDocument/completion", json!({"textDocument":{"uri":uri},"position":{"line":1,"character":1+open.encode_utf16().count()}}));
                let item = reply["result"]["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|item| item["label"] == label)
                    .expect("simple conditional snippet");
                let insert = item["textEdit"]["newText"].as_str().unwrap();
                assert!(
                    !insert.contains(end),
                    "{variant}: repeated closing line in {insert}"
                );
                assert!(insert.contains("$0"), "{variant}: missing body stop");
            }
            for (index, has_closer) in [false, true].into_iter().enumerate() {
                let partial: String = then.chars().take(2).collect();
                let line = format!("\t{open} A = 0 {partial}");
                let closer = if has_closer {
                    format!("\t{end};\r\n")
                } else {
                    String::new()
                };
                let updated = format!("{procedure} Test()\r\n{line}\r\n{closer}{end_procedure}");
                editor.lsp_send(json!({ "jsonrpc":"2.0", "method":"textDocument/didChange",
                    "params":{"textDocument":{"uri":uri,"version":21+index},"contentChanges":[{"text":updated}]}}));
                let reply = editor.lsp_request(40 + index as u64, "textDocument/completion",
                    json!({"textDocument":{"uri":uri},"position":{"line":1,"character":line.encode_utf16().count()}}));
                let item = reply["result"]["items"]
                    .as_array()
                    .expect("completion list")
                    .iter()
                    .find(|item| item["label"] == then)
                    .expect("Then completion");
                assert_eq!(item["kind"], 14);
                let expected = if supports_snippets {
                    assert_eq!(item["insertTextFormat"], 2);
                    assert_eq!(item["insertTextMode"], 1);
                    if has_closer {
                        format!("{then}\r\n\t\t$0")
                    } else {
                        format!("{then}\r\n\t\t$0\r\n\t{end};")
                    }
                } else {
                    assert!(item["insertTextFormat"].is_null());
                    then.to_owned()
                };
                assert_eq!(
                    item["textEdit"]["newText"], expected,
                    "{variant}: {has_closer}"
                );
            }
            editor.lsp_request(11, "shutdown", Value::Null);
            editor.lsp_send(json!({"jsonrpc":"2.0","method":"exit"}));
            assert_eq!(editor.wait(), Some(0));
        }
    }
}

#[test]
fn indexed_value_table_completion_keeps_each_tables_columns() {
    let workspace = catalog_workspace();
    let buffer = "Процедура Проверить()\n    Цены = Новый ТаблицаЗначений;\n    Цены.Колонки.Добавить(\"Цена\");\n    Остатки = Новый ТаблицаЗначений;\n    Остатки.Колонки.Добавить(\"Остаток\");\n    Сообщить(Цены[0].Цена);\n    Сообщить(Остатки[0].Остаток);\nКонецПроцедуры";
    let module = workspace
        .path()
        .join("src/Catalogs/Items/Ext/ObjectModule.bsl");
    std::fs::create_dir_all(module.parent().unwrap()).unwrap();
    std::fs::write(module, buffer).unwrap();
    let state = workspace.path().join(".unica-test-state");
    std::fs::create_dir_all(&state).unwrap();
    let _teardown = Teardown(state.clone());
    let mut editor = Frontend::start(workspace.path(), &state, &["lsp"]);
    let uri = "unica://work/main/Catalog.Items.Module.Object.Body";
    editor.lsp_request(1, "initialize", initialize_params(workspace.path()));
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"bsl","version":1,"text":buffer}}}));
    for (line, own, foreign) in [(5, "Цена", "Остаток"), (6, "Остаток", "Цена")]
    {
        let statement = buffer.lines().nth(line).unwrap();
        let before_dot = statement.split_once('.').unwrap().0;
        let character = before_dot.encode_utf16().count() + 1;
        let reply = editor.lsp_request(line as u64, "textDocument/completion",json!({"textDocument":{"uri":uri},"position":{"line":line,"character":character},"context":{"triggerKind":2,"triggerCharacter":"."}}));
        let labels: Vec<_> = reply["result"]["items"]
            .as_array()
            .expect("completion list")
            .iter()
            .filter_map(|item| item["label"].as_str())
            .collect();
        assert!(labels.contains(&own), "{statement}: {labels:?}");
        for excluded in [
            foreign,
            "Колонки",
            "Добавить",
            "Свернуть",
            "Columns",
            "Add",
            "GroupBy",
        ] {
            assert!(!labels.contains(&excluded), "{statement}: {excluded}");
        }
    }
    editor.lsp_request(8, "shutdown", Value::Null);
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"exit"}));
    assert_eq!(editor.wait(), Some(0));
}

#[test]
fn form_current_rows_follow_tree_section_and_record_set_bindings() {
    let workspace = catalog_workspace();
    let forms = completion_form(&workspace);
    let source = workspace.path().join("src");
    let catalog = source.join("Catalogs/Items.xml");
    let descriptor = std::fs::read_to_string(&catalog).unwrap().replace("<Form>Card</Form>", r#"
        <Attribute uuid="aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa4"><Properties><Name>ПризнакТовара</Name><Type xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema"><v8:Type>xs:string</v8:Type><v8:StringQualifiers><v8:Length>10</v8:Length><v8:AllowedLength>Variable</v8:AllowedLength></v8:StringQualifiers></Type></Properties></Attribute>
        <Form>Card</Form>"#);
    std::fs::write(catalog, descriptor).unwrap();
    std::fs::create_dir_all(source.join("Documents")).unwrap();
    std::fs::write(source.join("Documents/Orders.xml"), r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:cfg="http://v8.1c.ru/8.1/data/enterprise/current-config" version="2.20">
      <Document uuid="eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee"><Properties><Name>Orders</Name></Properties><ChildObjects>
        <TabularSection uuid="bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb"><Properties><Name>Lines</Name></Properties><ChildObjects>
          <Attribute uuid="aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1"><Properties><Name>Quantity</Name><Type><v8:Type>cfg:CatalogRef.Items</v8:Type></Type></Properties></Attribute>
        </ChildObjects></TabularSection>
      </ChildObjects></Document></MetaDataObject>"#).unwrap();
    let config = source.join("Configuration.xml");
    let descriptor = std::fs::read_to_string(&config).unwrap().replace(
        "</ChildObjects>",
        "<InformationRegister>Prices</InformationRegister><Document>Orders</Document></ChildObjects>",
    );
    std::fs::write(config, descriptor).unwrap();
    std::fs::create_dir_all(source.join("InformationRegisters")).unwrap();
    std::fs::write(source.join("InformationRegisters/Prices.xml"),r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20">
      <InformationRegister uuid="cccccccc-cccc-4ccc-8ccc-cccccccccccc"><Properties><Name>Prices</Name></Properties><ChildObjects>
        <Dimension uuid="aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa2"><Properties><Name>Product</Name><Type><v8:Type xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema">xs:string</v8:Type></Type></Properties></Dimension>
        <Resource uuid="aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa3"><Properties><Name>Price</Name></Properties></Resource>
      </ChildObjects></InformationRegister></MetaDataObject>"#).unwrap();
    std::fs::write(forms.join("Card/Ext/Form.xml"), r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:cfg="http://v8.1c.ru/8.1/data/enterprise/current-config" version="2.20">
      <ChildItems>
        <Table name="Nodes" id="1"><DataPath>Tree</DataPath></Table>
        <Table name="Branches" id="2"><DataPath>OtherTree</DataPath></Table>
        <Table name="LinesView" id="3"><DataPath>Doc.Lines</DataPath></Table>
        <Table name="PricesView" id="4"><DataPath>Rows</DataPath></Table>
      </ChildItems>
      <Attributes>
        <Attribute name="Tree" id="1"><Type><v8:Type>v8:ValueTree</v8:Type></Type><Columns>
          <Column name="Caption" id="1"><Type><v8:Type>xs:boolean</v8:Type></Type></Column>
          <Column name="Depth" id="2"><Type><v8:Type>xs:decimal</v8:Type></Type></Column>
        </Columns></Attribute>
        <Attribute name="OtherTree" id="2"><Type><v8:Type>v8:ValueTree</v8:Type></Type><Columns>
          <Column name="BranchCode" id="1"><Type><v8:Type>xs:string</v8:Type></Type></Column>
          <Column name="Caption" id="2"><Type><v8:Type>xs:decimal</v8:Type></Type></Column>
        </Columns></Attribute>
        <Attribute name="Объект" id="3"><Type><v8:Type>cfg:CatalogObject.Items</v8:Type></Type><MainAttribute>true</MainAttribute></Attribute>
        <Attribute name="Doc" id="5"><Type><v8:Type>cfg:DocumentObject.Orders</v8:Type></Type></Attribute>
        <Attribute name="Rows" id="4"><Type><v8:Type>cfg:InformationRegisterRecordSet.Prices</v8:Type></Type></Attribute>
      </Attributes></Form>"#).unwrap();
    let cases: &[(&str, &[&str])] = &[
        ("Nodes", &["Caption", "Depth"]),
        ("Branches", &["Caption", "BranchCode"]),
        ("LinesView", &["Quantity"]),
        ("PricesView", &["Product", "Price"]),
    ];
    let expected_types = [
        ["Boolean", "Булево"],
        ["Number", "Число"],
        ["CatalogRef.Items", "СправочникСсылка.Items"],
        ["String", "Строка"],
    ];
    let mut buffer = String::from("Процедура Проверить()\n");
    for (table, fields) in cases {
        buffer.push_str(&format!(
            "    Сообщить(Элементы.{table}.ТекущиеДанные.{});\n",
            fields[0]
        ));
    }
    buffer.push_str("    Сообщить(Объект.ПризнакТовара);\nКонецПроцедуры");
    std::fs::write(forms.join("Card/Ext/Form/Module.bsl"), &buffer).unwrap();
    let state = workspace.path().join(".unica-test-state");
    std::fs::create_dir_all(&state).unwrap();
    let _teardown = Teardown(state.clone());
    let mut editor = Frontend::start(workspace.path(), &state, &["lsp"]);
    let uri = "unica://work/main/Catalog.Items.Form.Card.Module.Form.Body";
    editor.lsp_request(1, "initialize", initialize_params(workspace.path()));
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"bsl","version":1,"text":buffer}}}));
    for (index, (table, expected)) in cases.iter().enumerate() {
        let character = format!("    Сообщить(Элементы.{table}.ТекущиеДанные.")
            .encode_utf16()
            .count();
        let reply = editor.lsp_request(
            index as u64 + 2,
            "textDocument/completion",
            json!({"textDocument":{"uri":uri},"position":{"line":index+1,"character":character}}),
        );
        let items = reply["result"]["items"]
            .as_array()
            .expect("completion list");
        let labels: Vec<_> = items.iter().filter_map(|i| i["label"].as_str()).collect();
        for field in cases.iter().flat_map(|(_, fields)| fields.iter()) {
            assert_eq!(
                labels.contains(field),
                expected.contains(field),
                "{table}, {field}: {labels:?}"
            );
        }
        let first = items
            .iter()
            .find(|item| item["label"] == expected[0])
            .unwrap();
        let detail = first["detail"].as_str().unwrap();
        assert!(
            expected_types[index].iter().any(|ty| detail.contains(ty)),
            "{first}"
        );
        let reply = editor.lsp_request(
            20 + index as u64,
            "textDocument/hover",
            json!({"textDocument":{"uri":uri},"position":{"line":index+1,"character":character+1}}),
        );
        let value = reply["result"]["contents"]["value"].as_str().unwrap();
        assert!(
            expected_types[index].iter().any(|ty| value.contains(ty)),
            "{reply}"
        );
    }
    let object_character = "    Сообщить(Объект.".encode_utf16().count();
    let object_reply = editor.lsp_request(
        24,
        "textDocument/completion",
        json!({"textDocument":{"uri":uri},"position":{"line":cases.len()+1,"character":object_character}}),
    );
    let object_item = object_reply["result"]["items"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["label"] == "ПризнакТовара"))
        .unwrap_or_else(|| panic!("{object_reply}"));
    let detail = object_item["detail"].as_str().unwrap();
    assert!(
        ["String", "Строка"]
            .into_iter()
            .any(|ty| detail.contains(ty)),
        "{object_item}"
    );
    let object_position = json!({"line":cases.len()+1,"character":object_character+1});
    let reply = editor.lsp_request(
        25,
        "textDocument/hover",
        json!({"textDocument":{"uri":uri},"position":object_position}),
    );
    let value = reply["result"]["contents"]["value"].as_str().unwrap();
    assert!(
        ["String", "Строка"]
            .into_iter()
            .any(|ty| value.contains(ty)),
        "{reply}"
    );
    editor.lsp_request(7, "shutdown", Value::Null);
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"exit"}));
    assert_eq!(editor.wait(), Some(0));
}

#[test]
fn predefined_items_common_attributes_and_added_rows_stay_with_their_owner() {
    let workspace = catalog_workspace();
    let src = workspace.path().join("src");
    let owners = [
        (
            "Items",
            "ПредОпрSKU",
            "ОбщийSKU",
            "КолонкаSKU",
            "Справочники",
            "Добавить",
        ),
        (
            "Prices",
            "PriceDefault",
            "PriceShared",
            "PriceColumn",
            "Catalogs",
            "Add",
        ),
    ];
    std::fs::create_dir_all(src.join("CommonAttributes")).unwrap();
    let mut entries = String::new();
    for (i, (owner, predefined, common, column, _, _)) in owners.iter().enumerate() {
        entries.push_str(&format!(
            "<Catalog>{owner}</Catalog><CommonAttribute>{common}</CommonAttribute>"
        ));
        let ext = src.join(format!("Catalogs/{owner}/Ext"));
        std::fs::create_dir_all(&ext).unwrap();
        std::fs::write(src.join(format!("Catalogs/{owner}.xml")), format!(r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Catalog uuid="aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa{i}"><Properties><Name>{owner}</Name><CodeType>String</CodeType><CodeLength>9</CodeLength></Properties><ChildObjects>
        <TabularSection uuid="bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb{i}"><Properties><Name>Lines</Name></Properties><ChildObjects>
        <Attribute uuid="cccccccc-cccc-4ccc-8ccc-ccccccccccc{i}"><Properties><Name>{column}</Name></Properties></Attribute></ChildObjects></TabularSection>
        </ChildObjects></Catalog></MetaDataObject>"#)).unwrap();
        std::fs::write(ext.join("Predefined.xml"),format!(r#"<PredefinedData xmlns="http://v8.1c.ru/8.3/xcf/predef" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:type="CatalogPredefinedItems" version="2.20"><Item id="dddddddd-dddd-4ddd-8ddd-ddddddddddd{i}"><Name>{predefined}</Name><Code>001</Code><Description>Default</Description><IsFolder>false</IsFolder></Item></PredefinedData>"#)).unwrap();
        std::fs::write(src.join(format!("CommonAttributes/{common}.xml")), format!(r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:xr="http://v8.1c.ru/8.3/xcf/readable" version="2.20"><CommonAttribute uuid="eeeeeeee-eeee-4eee-8eee-eeeeeeeeeee{i}"><Properties><Name>{common}</Name><Content><xr:Item><xr:Metadata>Catalog.{owner}</xr:Metadata><xr:Use>Use</xr:Use><xr:ConditionalSeparation/></xr:Item></Content><AutoUse>DontUse</AutoUse></Properties></CommonAttribute></MetaDataObject>"#)).unwrap();
    }
    let config = src.join("Configuration.xml");
    let descriptor = std::fs::read_to_string(&config)
        .unwrap()
        .replace("<Catalog>Items</Catalog>", &entries);
    std::fs::write(config, descriptor).unwrap();
    let state = workspace.path().join(".unica-test-state");
    std::fs::create_dir_all(&state).unwrap();
    let _teardown = Teardown(state.clone());
    let mut editor = Frontend::start(workspace.path(), &state, &["lsp"]);
    editor.lsp_request(1, "initialize", initialize_params(workspace.path()));
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
    let mut request_id = 2;
    for (index, (owner, predefined, common, column, manager, add)) in owners.iter().enumerate() {
        let (_, other_predefined, other_common, other_column, _, _) = owners[1 - index];
        let uri = format!("unica://work/main/Catalog.{owner}.Module.Object.Body");
        let receivers = [
            format!("{manager}.{owner}."),
            format!("{manager}.{owner}.{predefined}."),
            format!("Lines.{add}()."),
            "CreatedRow.".to_owned(),
        ];
        let names = [
            (*predefined, other_predefined),
            (*common, other_common),
            (*column, other_column),
            (*column, other_column),
        ];
        let mut buffer = format!("Процедура Проверить()\n    CreatedRow = Lines.{add}();\n");
        for (receiver, (own, _)) in receivers.iter().zip(names) {
            buffer.push_str(&format!("    Сообщить({receiver}{own});\n"));
        }
        buffer.push_str("    Если Условие Тогда\n        CreatedRow = 1;\n    Иначе\n        CreatedRow = 2;\n    КонецЕсли;\n");
        let overwritten_line = buffer.lines().count();
        buffer.push_str(&format!(
            "    Сообщить(CreatedRow.{column});\nКонецПроцедуры"
        ));
        std::fs::write(
            src.join(format!("Catalogs/{owner}/Ext/ObjectModule.bsl")),
            &buffer,
        )
        .unwrap();
        editor.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"bsl","version":1,"text":buffer}}}));
        for (line, (receiver, (own, foreign))) in receivers.iter().zip(names).enumerate() {
            let character = format!("    Сообщить({receiver}").encode_utf16().count();
            let reply=editor.lsp_request(request_id,"textDocument/completion",json!({"textDocument":{"uri":uri},"position":{"line":line+2,"character":character}}));
            request_id += 1;
            let items = reply["result"]["items"]
                .as_array()
                .expect("completion list");
            let labels: Vec<_> = items
                .iter()
                .filter_map(|item| item["label"].as_str())
                .collect();
            let matches: Vec<_> = labels
                .iter()
                .copied()
                .filter(|label| label.to_lowercase() == own.to_lowercase())
                .collect();
            assert_eq!(matches, [own], "{receiver}: {labels:?}");
            assert!(
                !labels
                    .iter()
                    .any(|label| label.to_lowercase() == foreign.to_lowercase()),
                "{receiver}: {foreign}"
            );
        }
        let character = "    Сообщить(CreatedRow.".encode_utf16().count();
        let reply = editor.lsp_request(request_id,"textDocument/completion",json!({"textDocument":{"uri":uri},"position":{"line":overwritten_line,"character":character}}));
        request_id += 1;
        let items = reply["result"]["items"]
            .as_array()
            .expect("completion list");
        assert!(
            !items.iter().any(|i| i["label"] == *column),
            "stale {column} after both assignments"
        );
    }
    editor.lsp_request(request_id, "shutdown", Value::Null);
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"exit"}));
    assert_eq!(editor.wait(), Some(0));
}

const INFERRED_TYPES_SOURCE: &str = r#"// Возвращаемое значение:
//  Структура:
//    * Итоги - Структура:
//      ** Сумма - Число - сумма заказа
Функция Сводка()
    Возврат Новый Структура;
КонецФункции

Функция РазныеТипы(Условие)
    Если Условие Тогда
        Возврат 1;
    Иначе
        Возврат "пример";
    КонецЕсли;
КонецФункции

Функция Посчитать()
    Возврат 42;
КонецФункции

// Параметры:
//  Описание - Строка - начальное описание
Процедура Проверка(Условие, НеизвестноеЗначение, Описание)
    Если Условие Тогда
        Описание = 42;
    КонецЕсли;
    Сообщить(Описание);
    Результат = РазныеТипы(Условие);
    ИзВызова = Посчитать();
    Сообщить(ИзВызова);
    Стоимость = 12;
    Текст = "пример";
    Действует = Истина;
    Начало = '20250101';
    Сообщить(Стоимость);
    Сообщить(Текст);
    Сообщить(Действует);
    Сообщить(Начало);

    Если Условие Тогда
        Смешанное = Новый Массив;
    Иначе
        Смешанное = Новый Структура;
    КонецЕсли;
    Смешанное.Количество();

    Если Условие Тогда
        Частичное = Новый Массив;
    Иначе
        Частичное = НеизвестноеЗначение;
    КонецЕсли;
    Частичное.Количество();
    Сообщить(НеизвестноеЗначение);

    Левая = Новый Структура("Цена", 1);
    Правая = Новый Структура("Текст", "abc");
    Сообщить(Левая.Цена);
    Сообщить(Правая.Текст);

    Отчёт = Сводка();
    Сообщить(Отчёт.Итоги.Сумма);
    Сообщить(Сводка().Итоги.Сумма);

    Таблица = Новый ТаблицаЗначений;
    Таблица.Колонки.Добавить("Цена");
    Для Каждого СтрокаОбхода Из Таблица Цикл
        Сообщить(СтрокаОбхода.Цена);
        Если Условие Тогда
            СтрокаОбхода = 42;
        КонецЕсли;
        Сообщить(СтрокаОбхода);
    КонецЦикла;
КонецПроцедуры"#;

#[test]
fn inferred_types_follow_assignments_branches_and_documented_rows() {
    let workspace = catalog_workspace();
    let file = workspace
        .path()
        .join("src/Catalogs/Items/Ext/ObjectModule.bsl");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, INFERRED_TYPES_SOURCE).unwrap();
    let state = workspace.path().join(".unica-test-state");
    std::fs::create_dir_all(&state).unwrap();
    let _teardown = Teardown(state.clone());
    let mut editor = Frontend::start(workspace.path(), &state, &["lsp"]);
    let mut initialize = initialize_params(workspace.path());
    initialize["locale"] = json!("ru");
    editor.lsp_request(1, "initialize", initialize);
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
    let uri = "unica://work/main/Catalog.Items.Module.Object.Body";
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"bsl","version":1,"text":INFERRED_TYPES_SOURCE}}}));
    let mut request_id = 2;
    let mut ask = |method: &str, statement: &str, prefix: &str| {
        let (line, source) = INFERRED_TYPES_SOURCE
            .lines()
            .enumerate()
            .find(|(_, s)| s.trim() == statement)
            .unwrap();
        let offset = source.find(prefix).unwrap() + prefix.len();
        let character = source[..offset].encode_utf16().count();
        let reply = editor.lsp_request(
            request_id,
            method,
            json!({"textDocument":{"uri":uri},"position":{"line":line,"character":character}}),
        );
        request_id += 1;
        assert!(reply.get("error").is_none(), "{reply}");
        reply
    };
    for (statement, prefix, types) in [
        ("Сообщить(Стоимость);", "Стои", &["Число"][..]),
        ("Сообщить(Текст);", "Тек", &["Строка"]),
        ("Сообщить(Действует);", "Дейс", &["Булево"]),
        ("Сообщить(Начало);", "Нач", &["Дата"]),
        ("Смешанное.Количество();", "Смеш", &["Массив", "Структура"]),
        ("Сообщить(Левая.Цена);", "Левая.Це", &["Число"]),
        ("Сообщить(Правая.Текст);", "Правая.Те", &["Строка"]),
        ("Сообщить(Отчёт.Итоги.Сумма);", "Итоги.Су", &["Число"]),
        ("Сообщить(Сводка().Итоги.Сумма);", "Итоги.Су", &["Число"]),
    ] {
        let reply = ask("textDocument/hover", statement, prefix);
        let text = reply["result"]["contents"]["value"].as_str().unwrap_or("");
        for ty in types {
            assert!(text.contains(ty), "{statement}: missing {ty}: {text}");
        }
    }
    for (name, ty) in [
        ("Стоимость", "Число"),
        ("Текст", "Строка"),
        ("Действует", "Булево"),
        ("Начало", "Дата"),
        ("ИзВызова", "Число"),
    ] {
        let statement = format!("Сообщить({name});");
        let prefix = &name[..name.char_indices().nth(2).unwrap().0];
        let reply = ask("textDocument/completion", &statement, prefix);
        let found = reply["result"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["label"] == name)
            .expect("variable");
        let detail = found["detail"].as_str().unwrap_or("");
        assert!(detail.contains(ty), "{name}: {detail}");
    }
    for statement in [
        "Функция РазныеТипы(Условие)",
        "Результат = РазныеТипы(Условие);",
    ] {
        let reply = ask("textDocument/hover", statement, "РазныеТ");
        let text = reply["result"]["contents"]["value"].as_str().unwrap_or("");
        assert!(
            text.contains("РазныеТипы") && text.contains("Число") && text.contains("Строка"),
            "{statement}: {text}"
        );
    }
    let rebound = ask("textDocument/hover", "Сообщить(Описание);", "Опис");
    let text = rebound["result"]["contents"]["value"]
        .as_str()
        .unwrap_or("");
    assert!(text.contains("Строка") && text.contains("Число"), "{text}");
    let partial = ask("textDocument/hover", "Частичное.Количество();", "Части");
    let text = partial["result"]["contents"]["value"]
        .as_str()
        .unwrap_or("")
        .to_lowercase();
    assert!(
        text.contains("массив") && text.contains("тип неизвестен"),
        "{text}"
    );
    let unknown = ask(
        "textDocument/hover",
        "Сообщить(НеизвестноеЗначение);",
        "Неиз",
    );
    let text = unknown["result"]["contents"]["value"]
        .as_str()
        .unwrap_or("");
    assert!(
        text.contains("НеизвестноеЗначение")
            && !text.contains("Массив")
            && !text.contains("Строка"),
        "{text}"
    );
    let local_return = ask("textDocument/hover", "Сообщить(ИзВызова);", "ИзВы");
    let text = local_return["result"]["contents"]["value"]
        .as_str()
        .unwrap_or("");
    assert!(text.contains("Число"), "{text}");
    for (statement, prefix, field, foreign) in [
        ("Сообщить(Левая.Цена);", "Левая.", "Цена", "Текст"),
        ("Сообщить(Правая.Текст);", "Правая.", "Текст", "Цена"),
        (
            "Сообщить(Отчёт.Итоги.Сумма);",
            "Отчёт.Итоги.",
            "Сумма",
            "Итоги",
        ),
        (
            "Сообщить(Сводка().Итоги.Сумма);",
            "Сводка().Итоги.",
            "Сумма",
            "Итоги",
        ),
        (
            "Сообщить(СтрокаОбхода.Цена);",
            "СтрокаОбхода.",
            "Цена",
            "Колонки",
        ),
    ] {
        let reply = ask("textDocument/completion", statement, prefix);
        let items = reply["result"]["items"]
            .as_array()
            .expect("completion list");
        assert!(
            items.iter().any(|i| i["label"] == field),
            "{statement}: missing {field}"
        );
        assert!(
            !items.iter().any(|i| i["label"] == foreign),
            "{statement}: unexpected {foreign}"
        );
    }
    editor.lsp_request(request_id, "shutdown", Value::Null);
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"exit"}));
    assert_eq!(editor.wait(), Some(0));
}

struct Teardown(PathBuf);

impl Drop for Teardown {
    fn drop(&mut self) {
        daemon_teardown::stop_daemons_under(&self.0);
    }
}

struct Frontend {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl Frontend {
    fn start(workspace: &Path, state: &Path, args: &[&str]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_unica"));
        for key in unica_bootstrap::response_budget_environment_keys() {
            command.env_remove(key);
        }
        let mut child = command
            .args(args)
            .current_dir(workspace)
            .env("UNICA_PROVIDER_STATE_DIR", state)
            .env("UNICA_DAEMON_IDLE_GRACE_MS", "5000")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start unica");
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
        }
    }

    fn lsp_send(&mut self, message: Value) {
        let body = serde_json::to_vec(&message).unwrap();
        let stdin = self.stdin.as_mut().unwrap();
        write!(stdin, "Content-Length: {}\r\n\r\n", body.len()).unwrap();
        stdin.write_all(&body).unwrap();
        stdin.flush().unwrap();
    }

    fn lsp_request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.lsp_send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let deadline = Instant::now() + RESPONSE_DEADLINE;
        loop {
            assert!(Instant::now() < deadline, "no LSP response to {method}");
            let message = self.lsp_read();
            if message.get("id") == Some(&json!(id)) {
                return message;
            }
        }
    }

    fn lsp_read(&mut self) -> Value {
        self.lsp_read_until_eof().expect("unica lsp exited")
    }

    fn lsp_read_until_eof(&mut self) -> Option<Value> {
        let mut length = None;
        loop {
            let mut line = String::new();
            if self.stdout.read_line(&mut line).unwrap() == 0 || !line.ends_with('\n') {
                return None;
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some(value) = line.strip_prefix("Content-Length: ") {
                length = Some(value.parse::<usize>().unwrap());
            }
        }
        let mut body = vec![0; length.expect("Content-Length header")];
        match self.stdout.read_exact(&mut body) {
            Ok(()) => Some(serde_json::from_slice(&body).unwrap()),
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => None,
            Err(error) => panic!("{error}"),
        }
    }

    fn mcp_send(&mut self, message: Value) {
        let stdin = self.stdin.as_mut().unwrap();
        serde_json::to_writer(&mut *stdin, &message).unwrap();
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
    }

    fn mcp_request(&mut self, request: Value) -> Value {
        let id = request["id"].clone();
        self.mcp_send(request);
        let deadline = Instant::now() + RESPONSE_DEADLINE;
        loop {
            assert!(Instant::now() < deadline, "no MCP response");
            let mut line = String::new();
            assert!(self.stdout.read_line(&mut line).unwrap() > 0, "MCP exited");
            let response: Value = serde_json::from_str(&line).unwrap();
            if response.get("id") == Some(&id) {
                return response;
            }
        }
    }

    fn kill(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    fn close(&mut self) {
        self.stdin.take();
        self.wait();
    }

    fn wait(&mut self) -> Option<i32> {
        let deadline = Instant::now() + RESPONSE_DEADLINE;
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("unica did not exit");
    }
}

impl Drop for Frontend {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn daemon_pid(state: &Path) -> u64 {
    let pids = std::fs::read_dir(state)
        .unwrap()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("daemon-p5-")
        })
        .filter_map(|entry| std::fs::read(entry.path().join("endpoint.json")).ok())
        .filter_map(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter_map(|record| record["pid"].as_u64())
        .collect::<Vec<_>>();
    assert_eq!(pids.len(), 1, "exactly one daemon serves this state");
    pids[0]
}

fn initialize_params(workspace: &Path) -> Value {
    json!({
        "processId": null,
        "capabilities": {},
        "workspaceFolders": [{
            "uri": url::Url::from_file_path(std::fs::canonicalize(workspace).unwrap()).unwrap().as_str(),
            "name": "work",
        }],
    })
}

fn catalog_workspace() -> tempfile::TempDir {
    let workspace = tempfile::tempdir().unwrap();
    let source = workspace.path().join("src");
    std::fs::create_dir_all(source.join("Catalogs")).unwrap();
    std::fs::write(
        workspace.path().join("v8project.yaml"),
        "format: DESIGNER\nsource-set:\n  - name: main\n    type: CONFIGURATION\n    path: src\n",
    )
    .unwrap();
    std::fs::write(
        source.join("Configuration.xml"),
        r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration><Properties><Name>Store</Name></Properties><ChildObjects><Catalog>Items</Catalog></ChildObjects></Configuration></MetaDataObject>"#,
    )
    .unwrap();
    std::fs::write(
        source.join("Catalogs/Items.xml"),
        r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Catalog uuid="aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"><Properties><Name>Items</Name></Properties><ChildObjects/></Catalog></MetaDataObject>"#,
    )
    .unwrap();
    workspace
}

#[test]
fn hover_shows_the_manager_owner_and_reads_the_open_declaration() {
    let workspace = catalog_workspace();
    let folder = workspace.path().join("src/Catalogs/Items/Ext");
    std::fs::create_dir_all(&folder).unwrap();
    let declaration = "// Цена позиции.\n//\n// Возвращаемое значение:\n//  Число - Цена.\nФункция ЦенаПозиции() Экспорт\n    Возврат 2;\nКонецФункции";
    let caller = "Процедура Проверить()\n    Сумма = Справочники.Items.ЦенаПозиции();\n    Сообщить(Сумма);\nКонецПроцедуры";
    std::fs::write(folder.join("ManagerModule.bsl"), declaration).unwrap();
    std::fs::write(folder.join("ObjectModule.bsl"), caller).unwrap();
    let state = workspace.path().join(".unica-test-state");
    std::fs::create_dir_all(&state).unwrap();
    let _teardown = Teardown(state.clone());
    let mut editor = Frontend::start(workspace.path(), &state, &["lsp"]);
    let mut params = initialize_params(workspace.path());
    params["locale"] = json!("ru");
    assert!(editor.lsp_request(1, "initialize", params)["result"].is_object());
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
    let manager = "unica://work/main/Catalog.Items.Module.Manager.Body";
    let object = "unica://work/main/Catalog.Items.Module.Object.Body";
    for (uri, text) in [(manager, declaration), (object, caller)] {
        editor.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"bsl","version":1,"text":text}}}));
    }
    let mut id = 2;
    for (version, signature, summary) in [
        (1, "ЦенаПозиции()", "Цена позиции."),
        (2, "НоваяЦена(Код)", "Изменённое описание."),
    ] {
        if version == 2 {
            let declaration = declaration
                .replace("ЦенаПозиции()", signature)
                .replace("Цена позиции.", summary);
            let caller = caller.replace("ЦенаПозиции()", "НоваяЦена(1)");
            for (uri, text) in [(manager, &declaration), (object, &caller)] {
                editor.lsp_send(json!({
                    "jsonrpc":"2.0","method":"textDocument/didChange",
                    "params":{"textDocument":{"uri":uri,"version":version},"contentChanges":[{"text":text}]}
                }));
            }
        }

        let declaration =
            json!({"textDocument":{"uri":manager},"position":{"line":4,"character":9}});
        let call = json!({"textDocument":{"uri":object},"position":{"line":1,"character":31}});
        let declared = editor.lsp_request(id, "textDocument/hover", declaration);
        let used = editor.lsp_request(id + 1, "textDocument/hover", call.clone());
        let expected = format!(
            "```bsl\n{signature} Экспорт → Число\n```\n\n`Catalog.Items.Module.Manager`\n\n{summary}\n\nВозвращаемое значение:\n Число - Цена."
        );
        let expected_declaration = format!(
            "{expected}\n\nКонтексты компиляции: Сервер, Внешнее соединение, Толстый клиент (обычное приложение), Мобильное приложение (сервер), Автономный мобильный сервер."
        );
        assert_eq!(
            declared["result"]["contents"]["value"], expected_declaration,
            "{declared}"
        );
        assert_eq!(used["result"]["contents"]["value"], expected, "{used}");

        let target = editor.lsp_request(id + 2, "textDocument/definition", call);
        let name = signature.split_once('(').unwrap().0;
        assert_eq!(
            target["result"],
            json!([{"uri":manager,"range":{
                "start":{"line":4,"character":8},
                "end":{"line":4,"character":8 + name.encode_utf16().count()}
            }}]),
            "{target}"
        );
        id += 3;
    }

    let keyword = editor.lsp_request(
        id,
        "textDocument/hover",
        json!({
            "textDocument":{"uri":manager},"position":{"line":5,"character":5}
        }),
    );
    assert_eq!(
        keyword["result"]["contents"]["value"],
        "```bsl\nВозврат [Выражение]\n```\n\nЗавершает выполнение метода и возвращает значение из функции.",
        "{keyword}"
    );
    id += 1;
    editor.lsp_request(id, "shutdown", Value::Null);
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"exit"}));
    assert_eq!(editor.wait(), Some(0));
}

#[test]
fn expression_requests_use_module_scope_and_expression_ranges_without_editing_the_module() {
    let workspace = catalog_workspace();
    let folder = workspace.path().join("src/Catalogs/Items/Ext");
    std::fs::create_dir_all(&folder).unwrap();
    let module = folder.join("ObjectModule.bsl");
    let disk = "Процедура Диск() КонецПроцедуры\n";
    std::fs::write(&module, disk).unwrap();
    let buffer = concat!(
        "// Курс для расчёта.\n",
        "Функция ПолучитьКурс()\n",
        "    Возврат 2;\n",
        "КонецФункции\n",
        "\n",
        "Процедура Проверить()\n",
        "    Поля = Новый Массив;\n",
        "    Сообщить(ПолучитьКурс());\n",
        "КонецПроцедуры\n",
        "Процедура Другая()\n",
        "    Сообщить(0);\n",
        "КонецПроцедуры\n",
    );
    let state = workspace.path().join(".unica-test-state");
    std::fs::create_dir_all(&state).unwrap();
    let _teardown = Teardown(state.clone());
    let mut editor = Frontend::start(workspace.path(), &state, &["lsp"]);
    let mut params = initialize_params(workspace.path());
    params["locale"] = json!("ru");
    assert!(editor.lsp_request(1, "initialize", params)["result"].is_object());
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
    let uri = "unica://work/main/Catalog.Items.Module.Object.Body";
    editor.lsp_send(json!({
        "jsonrpc":"2.0","method":"textDocument/didOpen",
        "params":{"textDocument":{"uri":uri,"languageId":"bsl","version":1,"text":buffer}}
    }));

    let expression_params = |context_line, expression: &str, character| {
        json!({
            "textDocument":{"uri":uri},
            "contextLine":context_line,"expression":expression,
            "position":{"line":0,"character":character},
        })
    };
    for (id, input, name, new_text, start, end) in [
        (2, "ПолучитьКу", "ПолучитьКурс", "ПолучитьКурс()", 0, 10),
        (4, "Пол", "Поля", "Поля", 0, 3),
    ] {
        let reply = editor.lsp_request(
            id,
            "unica/expressionCompletion",
            expression_params(7, input, end),
        );
        let item = reply["result"]["items"]
            .as_array()
            .unwrap_or_else(|| panic!("{reply}"))
            .iter()
            .find(|item| item["label"] == name)
            .unwrap_or_else(|| panic!("{reply}"));
        assert_eq!(
            item["textEdit"],
            json!({
                "range":{"start":{"line":0,"character":start},"end":{"line":0,"character":end}},
                "newText":new_text,
            })
        );
    }
    let foreign = editor.lsp_request(
        6,
        "unica/expressionCompletion",
        expression_params(10, "Пол", 3),
    );
    assert!(
        foreign["result"]["items"]
            .as_array()
            .unwrap_or_else(|| panic!("{foreign}"))
            .iter()
            .all(|item| item["label"] != "Поля"),
        "{foreign}"
    );

    let hover = editor.lsp_request(
        7,
        "unica/expressionHover",
        expression_params(7, "ПолучитьКурс()", 4),
    );
    let normal = editor.lsp_request(
        8,
        "textDocument/hover",
        json!({
            "textDocument":{"uri":uri},"position":{"line":7,"character":17}
        }),
    );
    let markdown = hover["result"]["contents"]["value"]
        .as_str()
        .unwrap_or_else(|| panic!("{hover}"));
    assert!(
        markdown.contains("ПолучитьКурс()") && markdown.contains("Курс для расчёта."),
        "{hover}"
    );
    assert_eq!(
        hover["result"]["contents"], normal["result"]["contents"],
        "{normal}"
    );
    assert_eq!(
        hover["result"]["range"],
        json!({
            "start":{"line":0,"character":0},"end":{"line":0,"character":12}
        })
    );

    let invalid = editor.lsp_request(
        11,
        "unica/expressionHover",
        expression_params(100, "Поля", 2),
    );
    assert_eq!(invalid["error"]["code"], -32602, "{invalid}");
    let contents = editor.lsp_request(12, "workspace/textDocumentContent", json!({"uri":uri}));
    assert_eq!(contents["result"]["text"], buffer, "{contents}");
    assert_eq!(std::fs::read(&module).unwrap(), disk.as_bytes());

    let header = editor.lsp_request(
        14,
        "unica/expressionHover",
        expression_params(1, "ПолучитьКурс()", 4),
    );
    assert!(
        header["result"]["contents"]["value"]
            .as_str()
            .is_some_and(|text| text.contains("Курс для расчёта.")),
        "{header}"
    );
    editor.lsp_request(15, "shutdown", Value::Null);
    editor.lsp_send(json!({"jsonrpc":"2.0","method":"exit"}));
    assert_eq!(editor.wait(), Some(0));
}

#[test]
fn completion_inserts_bsl_signs_in_context() {
    let workspace = catalog_workspace();
    let folder = workspace.path().join("src/Catalogs/Items/Ext");
    std::fs::create_dir_all(&folder).unwrap();
    let module = folder.join("ObjectModule.bsl");
    let disk = "Процедура Проверить() КонецПроцедуры\n";
    std::fs::write(&module, disk).unwrap();
    let state = workspace.path().join(".unica-test-state");
    std::fs::create_dir_all(&state).unwrap();
    let _teardown = Teardown(state.clone());
    let uri = "unica://work/main/Catalog.Items.Module.Object.Body";
    let comparisons = ["=", "<>", "<=", ">="];
    for supports_snippets in [false, true] {
        let mut editor = Frontend::start(workspace.path(), &state, &["lsp"]);
        let mut initialize = initialize_params(workspace.path());
        initialize["capabilities"]["textDocument"]["completion"]["completionItem"]
            ["snippetSupport"] = json!(supports_snippets);
        assert!(editor.lsp_request(1, "initialize", initialize)["result"].is_object());
        editor.lsp_send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
        editor.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"bsl","version":1,"text":disk}}}));

        for (index, (marked, expected)) in [
            (r#"Сообщить("🧾 Готово")¦"#, &[";"][..]),
            ("Строка = Строки¦", &["[]", ";"]),
            ("Сообщить(Строки¦);", &["[]"]),
            ("Если Количество ¦10 Тогда\nКонецЕсли;", &comparisons),
            ("Пока Количество¦ Цикл\nКонецЦикла;", &comparisons),
            (
                "Если Истина Тогда\nИначеЕсли Не (Количество ¦10) Тогда\nКонецЕсли;",
                &comparisons,
            ),
            (
                "Если Количество > 1 И Остаток ¦10 Тогда\nКонецЕсли;",
                &comparisons,
            ),
            ("Сообщить(0)¦ ;", &[]),
            ("Строка = Строки¦[0];", &[]),
            ("Строка = Строки[¦0];", &[]),
            ("Сообщить(1¦);", &[]),
            ("Строка = Строка(1¦", &[]),
            ("Если Количество ¦>= 10 Тогда\nКонецЕсли;", &[]),
            ("Если Количество >= 10¦ Тогда\nКонецЕсли;", &[]),
            ("Если Объект¦.Поле Тогда\nКонецЕсли;", &[]),
            ("Если Получить¦() Тогда\nКонецЕсли;", &[]),
            ("Если Строки¦[0] Тогда\nКонецЕсли;", &[]),
            (r#"Сообщить("Готово¦!");"#, &[]),
            ("// Сообщить(0)¦", &[]),
            ("Строка = 123¦", &[";"]),
        ]
        .into_iter()
        .enumerate()
        {
            let (left, right) = marked.split_once('¦').expect("cursor marker");
            let before = format!("Процедура Проверить()\nСтроки = Новый Массив;\n{left}");
            let line = before.bytes().filter(|&byte| byte == b'\n').count();
            let character = before.rsplit('\n').next().unwrap().encode_utf16().count();
            let buffer = format!("{before}{right}\nКонецПроцедуры");
            editor.lsp_send(json!({"jsonrpc":"2.0","method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":index+2},"contentChanges":[{"text":buffer}]}}));
            let point = json!({"line":line,"character":character});
            let reply = editor.lsp_request(
                index as u64 + 2,
                "textDocument/completion",
                json!({"textDocument":{"uri":uri},"position":point}),
            );
            let items = reply["result"]["items"]
                .as_array()
                .expect("completion list");
            let signs: Vec<_> = items
                .iter()
                .filter(|item| {
                    matches!(
                        item["label"].as_str(),
                        Some("[]" | ";" | "=" | "<>" | "<=" | ">=")
                    )
                })
                .collect();
            let labels: Vec<_> = signs
                .iter()
                .map(|item| item["label"].as_str().unwrap())
                .collect();
            assert_eq!(labels, expected, "{marked}");
            assert!(
                signs.windows(2).all(|pair| {
                    pair[0]["sortText"].as_str().unwrap() < pair[1]["sortText"].as_str().unwrap()
                }),
                "{marked}"
            );
            for (item, label) in signs.into_iter().zip(labels) {
                assert!(
                    item["detail"].as_str().is_some_and(|text| !text.is_empty()),
                    "{item}"
                );
                let snippet = label == "[]" && supports_snippets;
                let new_text = if snippet {
                    "[$0]".to_owned()
                } else if comparisons.contains(&label) {
                    let before = if left.ends_with(' ') { "" } else { " " };
                    let after = if right.starts_with(' ') { "" } else { " " };
                    format!("{before}{label}{after}")
                } else {
                    label.to_owned()
                };
                assert_eq!(
                    item["insertTextFormat"].as_u64().unwrap_or(1),
                    if snippet { 2 } else { 1 },
                    "{item}"
                );
                assert_eq!(
                    item["textEdit"],
                    json!({
                        "range":{"start":point,"end":point},
                        "newText":new_text
                    }),
                    "{marked}"
                );
            }
        }
        let reply = editor.lsp_request(
            30,
            "unica/expressionCompletion",
            json!({
                "textDocument":{"uri":uri},
                "contextLine":2,
                "expression":"Сообщить(Строки)",
                "position":{"line":0,"character":"Сообщить(Строки".encode_utf16().count()}
            }),
        );
        let items = reply["result"]["items"]
            .as_array()
            .expect("completion list");
        assert!(items.iter().all(|item| item["label"] != "[]"));
        editor.lsp_request(31, "shutdown", Value::Null);
        editor.lsp_send(json!({"jsonrpc":"2.0","method":"exit"}));
        assert_eq!(editor.wait(), Some(0));
    }
    assert_eq!(std::fs::read_to_string(module).unwrap(), disk);
}
