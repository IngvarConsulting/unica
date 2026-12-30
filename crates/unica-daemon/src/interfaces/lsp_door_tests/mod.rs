//! Дверь LSP над живым демоном в потоке: жизненный цикл, отмена,
//! приоритет MCP и уход редактора посреди запроса.
#![cfg(test)]
use crate::infrastructure::daemon::protocol::InvocationRequest;
use crate::infrastructure::daemon::server::actor_capacity_tests::{
    canonical_v13_service, LiveV5Daemon, V5Submission,
};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::io::{BufReader, Cursor, Read};
use std::path::Path;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Condvar};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use unica_daemon_protocol::client_v5::{V5DaemonClient, V5DaemonProcessOwner};
use unica_daemon_protocol::lsp_lane::MAX_LSP_LANE_WORKERS;
use unica_execution::invocation_store::ToolIdentity;
use unica_lsp::test_support::*;
use unica_lsp_contract::host::{LspCallContext, LspClientChannel, LspHost};
use unica_lsp_contract::protocol::{
    V5LspCall, V5LspCapabilities, V5LspCompletionData, V5LspCompletionItem, V5LspCompletionKind,
    V5LspDiagnostic, V5LspFailure, V5LspLocation, V5LspMessageLevel, V5LspNotification,
    V5LspOpening, V5LspOutcome, V5LspPosition, V5LspRange, V5LspServerNotification, V5LspSessionId,
    V5LspSeverity, V5LspTextSync, V5LspWorkspaceFolder, V5LspWorkspaceSpace,
};

/// Допуск задержки MCP под потоком hover: медиана вызова MCP при занятой
/// полосе LSP не больше полутора медиан без LSP плюс `MCP_LATENCY_TOLERANCE`.
/// Доля следует за скоростью машины: на загруженной машине медленнее и
/// вызов без LSP. Hover стоит `HOVER_COST`, больше допуска: вызов MCP,
/// вставший в очередь хотя бы за одним hover, его превысит.
const MCP_LATENCY_TOLERANCE: Duration = Duration::from_millis(100);
const HOVER_COST: Duration = Duration::from_millis(300);
const MCP_SAMPLES: usize = 9;
const WAIT: Duration = Duration::from_secs(10);

#[test]
fn lsp_frames_round_trip_and_broken_frames_are_refused() {
    let mut bytes = Vec::new();
    codec::write_message(&mut bytes, &json!({"jsonrpc": "2.0", "method": "exit"})).unwrap();
    codec::write_message(&mut bytes, &json!({"id": 1})).unwrap();
    let mut reader = BufReader::new(Cursor::new(bytes));
    assert_eq!(
        codec::read_message(&mut reader).unwrap().unwrap(),
        br#"{"jsonrpc":"2.0","method":"exit"}"#
    );
    assert_eq!(
        codec::read_message(&mut reader).unwrap().unwrap(),
        br#"{"id":1}"#
    );
    assert!(codec::read_message(&mut reader).unwrap().is_none());

    for broken in [
        b"Content-Type: x\r\n\r\n{}".to_vec(),
        b"Content-Length: 2\n\n{}".to_vec(),
        b"Content-Length: 10\r\n\r\n{}".to_vec(),
        b"Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}".to_vec(),
        format!(
            "Content-Length: {}\r\n\r\n",
            codec::MAX_LSP_MESSAGE_BYTES + 1
        )
        .into_bytes(),
        b"Content-Length: 2\r\n".to_vec(),
    ] {
        let mut reader = BufReader::new(Cursor::new(broken.clone()));
        assert!(
            codec::read_message(&mut reader).is_err(),
            "{}",
            String::from_utf8_lossy(&broken)
        );
    }
}

struct ReleaseOnDrop(Option<mpsc::Sender<()>>);

struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl ReleaseOnDrop {
    fn release(&mut self) {
        if let Some(sender) = self.0.take() {
            let _ = sender.send(());
        }
    }
}

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        self.release();
    }
}

fn output_only_editor() -> (Editor, SharedWriter) {
    let output = Arc::new((Mutex::new(EditorOutput::default()), Condvar::new()));
    let writer = SharedWriter::new(Arc::clone(&output));
    (
        Editor {
            input: None,
            output,
            received: VecDeque::new(),
            next_id: 0,
            thread: None,
            lost: Arc::new(AtomicBool::new(false)),
        },
        writer,
    )
}

#[test]
fn editor_output_waits_for_a_complete_fragmented_frame() {
    let expected = json!({"jsonrpc": "2.0", "id": 7, "result": "готово"});
    let mut frame = Vec::new();
    codec::write_message(&mut frame, &expected).unwrap();
    let split = b"Content-Len".len();
    assert!(frame.starts_with(b"Content-Len"));
    let (mut editor, mut writer) = output_only_editor();
    let (prefix_written, prefix_ready) = mpsc::channel();
    let (release, released) = mpsc::channel();
    thread::scope(|scope| {
        let writing = scope.spawn(move || {
            writer.write_all(&frame[..split]).unwrap();
            prefix_written.send(()).unwrap();
            released.recv_timeout(WAIT).unwrap();
            for chunk in frame[split..].chunks(3) {
                writer.write_all(chunk).unwrap();
            }
            writer.flush().unwrap();
        });
        // Release the writer before the scope joins, including on assertion unwind.
        let mut release = ReleaseOnDrop(Some(release));
        prefix_ready.recv_timeout(WAIT).unwrap();
        editor.receive(Instant::now());
        assert!(editor.received.is_empty());
        release.release();
        writing.join().unwrap();
    });
    editor.receive(Instant::now());
    assert_eq!(editor.received.pop_front(), Some(expected));
    assert!(editor.received.is_empty());
}

#[test]
fn editor_output_reads_complete_and_coalesced_frames_then_terminal_eof() {
    let first = json!({"id": 1, "result": "первый"});
    let second = json!({"id": 2, "result": "second"});
    for messages in [vec![first.clone()], vec![first.clone(), second]] {
        let (mut editor, mut writer) = output_only_editor();
        let mut frames = Vec::new();
        for message in &messages {
            codec::write_message(&mut frames, message).unwrap();
        }
        writer.write_all(&frames).unwrap();
        writer.flush().unwrap();
        editor.receive_result(Instant::now()).unwrap();
        assert_eq!(editor.received.drain(..).collect::<Vec<_>>(), messages);
        drop(writer);
        assert!(editor.output.0.lock().unwrap().closed);
        assert!(!editor.receive_result(Instant::now() + WAIT).unwrap());
        assert!(editor.received.is_empty());
    }
}

#[test]
fn editor_output_releases_and_joins_the_writer_when_a_reader_assertion_unwinds() {
    let expected = json!({"id": 9, "result": "after unwind"});
    let mut frame = Vec::new();
    codec::write_message(&mut frame, &expected).unwrap();
    let (mut editor, mut writer) = output_only_editor();
    let (prefix_written, prefix_ready) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let completed = Arc::new(AtomicBool::new(false));
    let written = Arc::clone(&completed);
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        thread::scope(|scope| {
            scope.spawn(move || {
                writer.write_all(&frame[..11]).unwrap();
                prefix_written.send(()).unwrap();
                released.recv_timeout(WAIT).unwrap();
                writer.write_all(&frame[11..]).unwrap();
                writer.flush().unwrap();
                written.store(true, Ordering::Release);
            });
            let _release = ReleaseOnDrop(Some(release));
            prefix_ready.recv_timeout(WAIT).unwrap();
            panic!("injected reader assertion with the writer waiting for release");
        });
    }));
    assert!(unwound.is_err());
    assert!(completed.load(Ordering::Acquire));
    assert!(editor.output.0.lock().unwrap().closed);
    editor.receive(Instant::now());
    assert_eq!(editor.received.pop_front(), Some(expected));
}

#[test]
fn editor_output_reports_truncated_published_frames_without_poisoning_writer() {
    for (prefix, expected_error) in [
        (b"Content-Len".as_slice(), io::ErrorKind::InvalidData),
        (
            b"Content-Length: 2\r\n\r\n{".as_slice(),
            io::ErrorKind::UnexpectedEof,
        ),
    ] {
        for terminal_eof in [false, true] {
            let (mut editor, mut writer) = output_only_editor();
            writer.write_all(prefix).unwrap();
            assert!(editor.receive_result(Instant::now()).unwrap());
            assert!(editor.received.is_empty());
            if terminal_eof {
                drop(writer);
            } else {
                // An explicit flush of an incomplete frame violates the producer contract.
                writer.flush().unwrap();
            }
            let error = editor.receive_result(Instant::now()).unwrap_err();
            assert_eq!(error.kind(), expected_error);
            assert!(editor.received.is_empty());
            assert!(!editor.output.0.is_poisoned());
        }
    }
}

#[test]
fn lsp_lifecycle_declares_only_ready_capabilities_and_ends_with_exit() {
    let daemon = LiveV5Daemon::start(canonical_v13_service());
    let mut editor = Editor::start(&daemon);

    let early = editor.request("textDocument/hover", hover_params("file:///a.bsl"));
    assert_eq!(error_code(&early), SERVER_NOT_INITIALIZED);
    let initialized = editor.initialize();
    let capabilities = &initialized["result"]["capabilities"];
    assert_eq!(capabilities["positionEncoding"], "utf-16");
    for served in ["hoverProvider", "definitionProvider", "referencesProvider"] {
        assert_eq!(
            capabilities[served], true,
            "{served} is served, so declared"
        );
    }
    assert!(
        capabilities["diagnosticProvider"].is_object(),
        "diagnostics are served, so declared"
    );
    assert!(
        capabilities["completionProvider"]["resolveProvider"] == true,
        "completion is served, so declared"
    );
    assert!(
        capabilities["signatureHelpProvider"]["triggerCharacters"] == json!(["(", ","]),
        "signature help is declared for opening calls and argument separators"
    );
    assert_eq!(
        capabilities["experimental"]["unica"]["workspaces"],
        json!([{"folder": "file:///work", "failure": "lsp_workspace_unavailable"}]),
        "a folder that is no workspace gets no space"
    );
    assert_eq!(initialized["result"]["serverInfo"]["name"], "unica");
    assert_eq!(
        error_code(&editor.request("initialize", json!({}))),
        INVALID_REQUEST
    );
    // A file path names no document.
    let hover = editor.request("textDocument/hover", hover_params("file:///a.bsl"));
    assert_eq!(hover["error"]["message"], "unica: lsp_document_unknown");
    assert_eq!(
        error_code(&editor.request("textDocument/definition", json!({}))),
        INVALID_PARAMS
    );
    assert_eq!(
        error_code(&editor.request("textDocument/typeDefinition", json!({}))),
        METHOD_NOT_FOUND
    );

    assert_eq!(
        editor.request("shutdown", Value::Null)["result"],
        Value::Null
    );
    let late = editor.request("textDocument/hover", hover_params("file:///a.bsl"));
    assert_eq!(error_code(&late), INVALID_REQUEST);
    editor.notify("exit", Value::Null);
    assert_eq!(editor.finish(), 0);
}

#[test]
fn an_editor_that_leaves_without_shutdown_exits_with_failure() {
    let daemon = LiveV5Daemon::start(canonical_v13_service());
    let mut editor = Editor::start(&daemon);
    editor.initialize();
    editor.notify("exit", Value::Null);
    assert_eq!(editor.finish(), 1);
}

#[test]
fn capabilities_follow_what_the_lsp_service_declares() {
    let host = Arc::new(HeldHost::default());
    let daemon = LiveV5Daemon::start_with_lsp_host(
        canonical_v13_service(),
        Arc::clone(&host) as Arc<dyn LspHost>,
    );
    let mut editor = Editor::start(&daemon);
    let initialized = editor.initialize_with_locale(Some("en-US"));
    assert_eq!(
        initialized["result"]["capabilities"],
        json!({
            "positionEncoding": "utf-16",
            "textDocumentSync": {"openClose": true, "change": 2},
            "hoverProvider": true,
            "definitionProvider": true,
            "referencesProvider": true,
            "signatureHelpProvider": {"triggerCharacters": ["(", ","], "retriggerCharacters": [")"]},
            "completionProvider": {"triggerCharacters": [".", " ", "#"], "resolveProvider": true},
            "diagnosticProvider": {"interFileDependencies": true, "workspaceDiagnostics": false},
            "workspace": {"textDocumentContent": {"schemes": ["unica"]}},
            "experimental": {"unica": {"workspaces": [{"folder": "file:///work", "space": "w0"}]}},
        })
    );
    assert_eq!(
        *host.folders.lock().unwrap(),
        vec![V5LspWorkspaceFolder {
            uri: "file:///work".into(),
            name: "work".into(),
        }]
    );
    host.push(V5LspServerNotification::LogMessage {
        level: V5LspMessageLevel::Info,
        message: "index ready".into(),
    });
    let notification = editor.next_notification("window/logMessage");
    assert_eq!(
        notification["params"],
        json!({"type": 3, "message": "index ready"})
    );
    host.release();
    let hover = editor.request("textDocument/hover", hover_params("file:///work/a.bsl"));
    assert_eq!(
        hover["result"],
        json!({"contents": {"kind": "markdown", "value": "answer"}})
    );
    let definition = editor.request(
        "textDocument/definition",
        hover_params("file:///work/a.bsl"),
    );
    assert_eq!(
        definition["result"],
        json!([{
            "uri": "file:///work/a.bsl",
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}},
        }])
    );
    let report = editor.request(
        "textDocument/diagnostic",
        json!({"textDocument": {"uri": "file:///work/a.bsl"}}),
    );
    assert_eq!(
        report["result"],
        json!({"kind": "full", "items": [{
            "range": {"start": {"line": 1, "character": 2}, "end": {"line": 1, "character": 2}},
            "severity": 2,
            "code": "UnusedLocalMethod",
            "source": "unica",
            "message": "Текст Unica",
        }]})
    );
    let completion = editor.request(
        "textDocument/completion",
        hover_params("file:///work/a.bsl"),
    );
    let item = completion["result"]["items"][0].clone();
    assert_eq!(completion["result"]["isIncomplete"], true);
    assert!(completion["result"]
        .get("unicaUnfilteredItemCount")
        .is_none());
    let mut params = hover_params("file:///work/a.bsl");
    params["unicaFilterPrefix"] = json!("Су");
    let filtered = editor.request("textDocument/completion", params);
    assert_eq!(filtered["result"]["unicaUnfilteredItemCount"], 2_500);

    assert_eq!(
        item,
        json!({
            "label": "Сумма", "kind": 2, "sortText": "0сумма",
            "data": {"unicaDocument": "file:///work/a.bsl", "method": "Сумма", "commonModule": null},
        })
    );
    let alternate = completion["result"]["items"][1].clone();
    assert_eq!(
        alternate,
        json!({
            "label": "Свойство", "kind": 10, "sortText": "15свойство",
            "textEdit": {
                "newText": "Свойство",
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}},
            },
            "data": {"unicaRecommendation": {
                "group": 1, "reason": "Язык клиента Английский", "source": "clientLocale",
            }},
        })
    );
    assert_eq!(
        editor.request("completionItem/resolve", alternate.clone())["result"],
        alternate
    );
    let resolved = editor.request("completionItem/resolve", item);
    assert_eq!(
        resolved["result"]["documentation"],
        json!({"kind": "plaintext", "value": "Описание."})
    );
    let signature = editor.request(
        "textDocument/signatureHelp",
        hover_params("file:///work/a.bsl"),
    );
    assert_eq!(
        signature["result"],
        json!({
            "signatures": [
                {"label": "Method(First)", "parameters": [{"label": "First"}]},
                {
                    "label": "Method(First, Second)",
                    "parameters": [{"label": "First"}, {"label": "Second"}]
                }
            ],
            "activeSignature": 1,
            "activeParameter": 1
        })
    );
    // An item this server did not give comes back as it was.
    let foreign = json!({"label": "Чужой", "kind": 1});
    assert_eq!(
        editor.request("completionItem/resolve", foreign.clone())["result"],
        foreign
    );
    // Nothing found while a source is not ready is no empty list.
    let references = editor.request(
        "textDocument/references",
        hover_params("file:///work/a.bsl"),
    );
    assert_eq!(
        references["error"]["message"],
        "unica: lsp_answer_incomplete"
    );
}

#[test]
fn completion_snippets_follow_the_editor_capability_and_preserve_exact_edits() {
    let daemon =
        LiveV5Daemon::start_with_lsp_host(canonical_v13_service(), Arc::new(HeldHost::default()));
    for support in [Some(true), Some(false), None] {
        let mut editor = Editor::start(&daemon);
        let capabilities = support.map_or_else(|| json!({}), |value| json!({
            "textDocument": { "completion": { "completionItem": { "snippetSupport": value } } }
        }));
        let initialized = editor.request("initialize", json!({
            "capabilities": capabilities, "workspaceFolders": [{"uri": "file:///work", "name": "work"}]
        }));
        assert!(initialized.get("result").is_some());
        editor.notify("initialized", json!({}));
        let response = editor.request(
            "textDocument/completion",
            hover_params("file:///work/a.bsl"),
        );
        let items = response["result"]["items"].as_array().unwrap();
        assert!(items
            .iter()
            .any(|item| item["kind"] == 2 && item.get("insertTextFormat").is_none()));
        let snippet = items.iter().find(|item| item["kind"] == 15);
        if support == Some(true) {
            let item = snippet.unwrap();
            assert_eq!(item["insertTextFormat"], 2);
            assert_eq!(item["insertTextMode"], 1);
            assert_eq!(
                item["textEdit"],
                json!({
                    "range": {"start": {"line": 2, "character": 4}, "end": {"line": 2, "character": 6}},
                    "newText": "Если ${1:Условие} Тогда\r\n\t\t$0\r\n\tКонецЕсли;"
                })
            );
        } else {
            assert!(snippet.is_none());
        }
    }
}

#[test]
fn every_workspace_folder_is_answered_with_its_space_or_a_failure_in_order() {
    let host = Arc::new(HeldHost::default());
    let daemon = LiveV5Daemon::start_with_lsp_host(
        canonical_v13_service(),
        Arc::clone(&host) as Arc<dyn LspHost>,
    );
    let mut editor = Editor::start(&daemon);
    let initialized = editor.request(
        "initialize",
        json!({"workspaceFolders": [
            {"uri": "file:///b", "name": "b"},
            {"uri": "file:///broken", "name": "broken"},
            {"uri": "file:///a", "name": "a"},
        ]}),
    );
    assert_eq!(
        initialized["result"]["capabilities"]["experimental"]["unica"]["workspaces"],
        json!([
            {"folder": "file:///b", "space": "w0"},
            {"folder": "file:///broken", "failure": "lsp_workspace_unavailable"},
            {"folder": "file:///a", "space": "w2"},
        ])
    );

    let content = editor.request(
        "workspace/textDocumentContent",
        json!({"uri": "unica://w0/main/CommonModule.A.Module"}),
    );
    assert_eq!(
        content["result"],
        json!({
            "text": "// unica://w0/main/CommonModule.A.Module",
            "rev": "5df25f71343a19627da6c0b79e0636bfa474dc846e16b0a818a0d75917cc4099",
        })
    );
    assert_eq!(
        error_code(&editor.request("workspace/textDocumentContent", json!({}))),
        INVALID_PARAMS
    );
}

#[test]
fn a_document_notification_the_daemon_would_refuse_keeps_the_session() {
    let host = Arc::new(HeldHost::default());
    let daemon = LiveV5Daemon::start_with_lsp_host(
        canonical_v13_service(),
        Arc::clone(&host) as Arc<dyn LspHost>,
    );
    let mut editor = Editor::start(&daemon);
    editor.initialize();
    let waiting = editor.send_request("textDocument/hover", hover_params("file:///work/a.bsl"));
    wait_until(|| host.started.load(Ordering::Acquire) == 1);

    editor.notify(
        "textDocument/didOpen",
        json!({"textDocument": {
            "uri": "file:///work/a.bsl", "languageId": "", "version": 1, "text": "",
        }}),
    );
    editor.notify(
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": "file:///work/a.bsl", "version": 3_000_000_000_u64},
            "contentChanges": [{"text": ""}],
        }),
    );

    assert_eq!(error_code(&editor.response(&waiting)), CONTENT_MODIFIED);
    wait_until(|| host.notified.lock().unwrap().len() == 2);
    assert_eq!(
        *host.notified.lock().unwrap(),
        vec![
            "textDocument/didClose file:///work/a.bsl".to_string(),
            "textDocument/didClose file:///work/a.bsl".to_string(),
        ],
        "the daemon drops the document instead of keeping a text the editor no longer has"
    );
    host.release();
    // The document is out of sync until the editor opens it again.
    let held = editor.request("textDocument/hover", hover_params("file:///work/a.bsl"));
    assert_eq!(error_code(&held), CONTENT_MODIFIED);
    editor.notify(
        "textDocument/didOpen",
        json!({"textDocument": {
            "uri": "file:///work/a.bsl", "languageId": "bsl", "version": 4, "text": "",
        }}),
    );
    let hover = editor.request("textDocument/hover", hover_params("file:///work/a.bsl"));
    assert!(hover["result"]["contents"].is_object(), "{hover}");
    assert!(!editor.lost.load(Ordering::Acquire));
}

/// Служба продукта: папка редактора и вызов MCP той же рабочей области
/// приходят к одному актору; буфер редактора виден в его ответах и не
/// попадает на диск.
/// rule: INV.SOURCE.CODE-REPLACE-TEXT-REVISION
#[test]
fn the_product_service_serves_an_editor_folder_over_the_mcp_workspace_actor() {
    let daemon = LiveV5Daemon::start_with_product_lsp(canonical_v13_service());
    let owner = daemon.owner();
    let workspace = catalog_workspace();
    let module = workspace
        .path()
        .join("src/CommonModules/Main/Ext/Module.bsl");
    std::fs::create_dir_all(module.parent().unwrap()).unwrap();
    let registration = workspace.path().join("src/Configuration.xml");
    let configuration = std::fs::read_to_string(&registration).unwrap().replace(
        "</ChildObjects>",
        "<CommonModule>Main</CommonModule></ChildObjects>",
    );
    std::fs::write(registration, configuration).unwrap();
    std::fs::write(
        workspace.path().join("src/CommonModules/Main.xml"),
        r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><CommonModule uuid="aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaab"><Properties><Name>Main</Name></Properties></CommonModule></MetaDataObject>"#,
    ).unwrap();
    let disk = "Procedure Disk() EndProcedure\r\n";
    std::fs::write(&module, format!("\u{feff}{disk}")).unwrap();
    let root = std::fs::canonicalize(workspace.path()).unwrap();
    let folder: String = url::Url::from_file_path(&root).unwrap().into();
    // The document is the module body, as MCP `view` and `resolve` name it.
    let module_uri = "unica://work/main/CommonModule.Main.Body".to_owned();
    let mut editor = Editor::start(&daemon);

    let initialized = editor.request(
        "initialize",
        json!({"workspaceFolders": [{"uri": folder, "name": "Work"}]}),
    );
    let capabilities = &initialized["result"]["capabilities"];
    assert_eq!(
        capabilities["experimental"]["unica"]["workspaces"],
        json!([{"folder": folder, "space": "work"}])
    );
    assert_eq!(
        capabilities["workspace"]["textDocumentContent"],
        json!({"schemes": ["unica"]})
    );
    assert_eq!(capabilities["textDocumentSync"]["change"], 2);
    assert_eq!(
        capabilities["semanticTokensProvider"],
        json!({
            "legend": {
                "tokenTypes": ["namespace", "type", "parameter", "variable", "property", "method",
                    "keyword", "modifier", "comment", "string", "number"],
                "tokenModifiers": ["declaration"],
            },
            "full": true,
        })
    );
    mcp_view(&daemon, &owner, &view_request(workspace.path()));
    assert_eq!(
        daemon.live_workspace_actors(),
        1,
        "MCP and LSP share the actor"
    );

    let content = |editor: &mut Editor| {
        editor.request(
            "workspace/textDocumentContent",
            json!({"uri": "unica://work/main/CommonModule.Main.Body"}),
        )["result"]
            .clone()
    };
    let body = InvocationRequest::new(
        ToolIdentity::View,
        json!({"at":"main:CommonModule.Main.Body"}),
        root.to_string_lossy(),
        7_000,
    )
    .unwrap();
    let V5Submission::Direct(read) = daemon.submit(&owner, &body) else {
        panic!("a warm Body view replies inline");
    };
    assert!(read.ok, "{read:?}");
    assert_eq!(read.source_text.as_deref(), Some(disk));
    let saved = content(&mut editor);
    assert_eq!(saved["text"], disk);
    assert_eq!(saved["rev"], json!(read.rev));
    assert_eq!(
        saved["rev"],
        unica_source_contract::read::module_text_revision(disk.as_bytes())
    );
    editor.notify(
        "textDocument/didOpen",
        json!({"textDocument": {
            "uri": module_uri, "languageId": "bsl", "version": 1,
            "text": "Procedure Buffer() EndProcedure\n",
        }}),
    );
    let open = content(&mut editor);
    assert_eq!(open["text"], "Procedure Buffer() EndProcedure\n");
    assert_eq!(capabilities["documentSymbolProvider"], true);
    let symbols = editor.request(
        "textDocument/documentSymbol",
        json!({"textDocument":{"uri":module_uri}}),
    );
    assert_eq!(
        symbols["result"],
        json!([{
            "name":"Buffer", "kind":6,
            "selectionRange":{"start":{"line":0,"character":10},"end":{"line":0,"character":16}},
            "range":{"start":{"line":0,"character":0},"end":{"line":0,"character":31}}
        }])
    );
    let semantic = editor.request(
        "textDocument/semanticTokens/full",
        json!({
            "textDocument": {"uri": module_uri},
        }),
    );
    assert_eq!(
        semantic["result"],
        json!({
            "data": [0, 0, 9, 6, 0, 0, 10, 6, 5, 1, 0, 9, 12, 6, 0],
        })
    );
    assert_ne!(open["rev"], saved["rev"]);
    assert_eq!(
        open["rev"],
        unica_source_contract::read::module_text_revision(
            "Procedure Buffer() EndProcedure\n".as_bytes()
        )
    );
    assert_eq!(
        std::fs::read_to_string(&module).unwrap(),
        format!("\u{feff}{disk}")
    );
    let foreign = editor.request(
        "workspace/textDocumentContent",
        json!({"uri": "unica://other/main/CommonModule.Main.Body"}),
    );
    assert_eq!(foreign["error"]["message"], "unica: lsp_document_unknown");

    // A change the buffer cannot take puts the document out of sync: no
    // answer about it until the editor sends its whole text again.
    editor.notify(
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": module_uri, "version": 2},
            "contentChanges": [{
                "range": {"start": {"line": 99, "character": 0}, "end": {"line": 99, "character": 0}},
                "text": "x",
            }],
        }),
    );
    let stale = editor.request("workspace/textDocumentContent", json!({"uri": module_uri}));
    assert_eq!(error_code(&stale), CONTENT_MODIFIED, "{stale}");
    editor.notify(
        "textDocument/didOpen",
        json!({"textDocument": {
            "uri": module_uri, "languageId": "bsl", "version": 3,
            "text": "Procedure Reopened() EndProcedure\n",
        }}),
    );
    assert_eq!(
        content(&mut editor)["text"],
        "Procedure Reopened() EndProcedure\n"
    );
    editor.notify("textDocument/didChange", json!({
        "textDocument":{"uri":module_uri,"version":4},
        "contentChanges":[{"text":"#Region Api\nProcedure Run(Arg) Export\nEndProcedure\n#EndRegion"}]
    }));
    let outline = editor.request(
        "textDocument/documentSymbol",
        json!({"textDocument":{"uri":module_uri}}),
    );
    let method = &outline["result"][0]["children"][0];
    assert_eq!(method["name"], "Run");
    assert_eq!(method["detail"], "Экспорт");
    assert_eq!(method["children"][0]["name"], "Arg");
    assert!(!editor.lost.load(Ordering::Acquire));
}

/// rule: INV.LSP.NO-WRITES
/// rule: INV.SOURCE.CODE-REPLACE-TEXT-REVISION
#[test]
fn medium_lsp_opens_empty_logical_modules_and_reads_the_first_mcp_write() {
    let daemon = LiveV5Daemon::start_with_product_lsp(canonical_v13_service());
    let owner = daemon.owner();
    let workspace = catalog_workspace();
    let root = std::fs::canonicalize(workspace.path()).unwrap();
    let source = root.join("src");
    let session_file = source.join("Ext/SessionModule.bsl");
    let unreadable = source.join("Catalogs/Items/Ext/ObjectModule.bsl");
    std::fs::create_dir_all(unreadable.parent().unwrap()).unwrap();
    std::fs::write(unreadable, [0xff]).unwrap();
    let before = unica_workspace::test_support::tree_snapshot(&source);

    let mut editor = Editor::start(&daemon);
    let initialized = editor.request(
        "initialize",
        json!({"workspaceFolders":[{"uri":url::Url::from_file_path(&root).unwrap(),"name":"Work"}]}),
    );
    let space = initialized["result"]["capabilities"]["experimental"]["unica"]["workspaces"][0]
        ["space"]
        .as_str()
        .expect("the workspace is admitted");
    let content = |editor: &mut Editor, body| {
        editor.request(
            "workspace/textDocumentContent",
            json!({"uri":format!("unica://{space}/{body}")}),
        )
    };
    let mcp = |tool, args| {
        let request = InvocationRequest::new(tool, args, root.to_string_lossy(), 7_000).unwrap();
        let V5Submission::Direct(response) = daemon.submit(&owner, &request) else {
            panic!("a source-only invocation answers directly");
        };
        assert!(response.ok, "{response:?}");
        response
    };

    let body = "main:Module.Session.Body";
    let empty_rev = unica_source_contract::read::module_text_revision(b"");
    let viewed = mcp(ToolIdentity::View, json!({"at":body}));
    assert_eq!(viewed.source_text.as_deref(), Some(""));
    assert_eq!(viewed.rev.as_ref(), Some(&empty_rev));
    for module in [
        "main/Module.Session.Body",
        "main/Catalog.Items.Module.Manager.Body",
    ] {
        let reply = content(&mut editor, module);
        assert_eq!(
            reply["result"],
            json!({"text":"","rev":empty_rev}),
            "{reply}"
        );
    }
    for invalid in [
        "main/Module.Session",
        "main/Catalog.Ghost.Module.Manager.Body",
        "main/Catalog.Items.Module.Session.Body",
        "other/Module.Session.Body",
    ] {
        assert_eq!(
            content(&mut editor, invalid)["error"]["message"],
            "unica: lsp_document_unknown"
        );
    }
    assert_eq!(
        content(&mut editor, "main/Catalog.Items.Module.Object.Body")["error"]["message"],
        "unica: lsp_unavailable"
    );
    assert_eq!(
        unica_workspace::test_support::tree_snapshot(&source),
        before
    );

    let text = "Procedure SessionBody()\nEndProcedure\n";
    let planned = mcp(
        ToolIdentity::Apply,
        json!({"at":body,"ops":[{"op":"code.replace","args":{"text":text,"ifRev":empty_rev}}]}),
    )
    .data
    .unwrap();
    assert_eq!(planned["mode"], "preview");
    mcp(
        ToolIdentity::Diff,
        json!({"executionToken":planned["executionToken"]}),
    );
    assert!(!session_file.exists());
    assert_eq!(
        unica_workspace::test_support::tree_snapshot(&source),
        before
    );
    let published = mcp(
        ToolIdentity::Apply,
        json!({"executionToken":planned["executionToken"]}),
    );
    let published = published.data.unwrap();
    assert_eq!(published["mode"], "published");
    assert_eq!(published["planHash"], planned["planHash"]);

    let saved = std::fs::read_to_string(&session_file).unwrap();
    assert_eq!(saved.trim_start_matches('\u{feff}'), text);
    let saved_rev = unica_source_contract::read::module_text_revision(saved.as_bytes());
    assert_eq!(
        content(&mut editor, "main/Module.Session.Body")["result"],
        json!({"text":text,"rev":saved_rev}),
    );
}

#[test]
fn a_session_the_daemon_no_longer_serves_ends_the_frontend() {
    let host = Arc::new(HeldHost::default());
    let mut daemon = LiveV5Daemon::start_with_lsp_host(
        canonical_v13_service(),
        Arc::clone(&host) as Arc<dyn LspHost>,
    );
    let editor = Editor::start(&daemon);
    let mut editor = editor;
    editor.initialize();
    assert!(!editor.lost.load(Ordering::Acquire));

    daemon.stop(daemon.owner());

    wait_until(|| editor.lost.load(Ordering::Acquire));
}

/// Поток hover не задерживает параллельный вызов MCP.
///
/// Сначала полоса LSP занята целиком и стоит: вызов MCP той же рабочей
/// области отвечает, не дожидаясь её. Затем полоса непрерывно занята
/// расчётом hover, и медиана задержки MCP сравнивается с медианой без LSP.
#[test]
fn medium_an_lsp_hover_stream_does_not_delay_a_parallel_mcp_call() {
    let host = Arc::new(HeldHost::default());
    let daemon = LiveV5Daemon::start_with_lsp_host(
        canonical_v13_service(),
        Arc::clone(&host) as Arc<dyn LspHost>,
    );
    let owner = daemon.owner();
    let workspace = catalog_workspace();
    let view = view_request(workspace.path());
    // A warm call: the first one opens the workspace actor and its index.
    mcp_view(&daemon, &owner, &view);
    let baseline = median((0..MCP_SAMPLES).map(|_| mcp_view(&daemon, &owner, &view)));

    let mut editor = Editor::start(&daemon);
    editor.initialize();
    let held = (0..MAX_LSP_LANE_WORKERS + 6)
        .map(|_| editor.send_request("textDocument/hover", hover_params("file:///work/a.bsl")))
        .collect::<Vec<_>>();
    wait_until(|| host.started.load(Ordering::Acquire) == MAX_LSP_LANE_WORKERS);

    mcp_view(&daemon, &owner, &view);
    assert_eq!(
        host.started.load(Ordering::Acquire),
        MAX_LSP_LANE_WORKERS,
        "MCP answered while every LSP worker was still held"
    );
    assert!(editor.try_response(&held[0]).is_none());

    host.spin_for(HOVER_COST);
    for id in &held {
        assert!(editor.response(id)["result"]["contents"].is_object());
    }
    let stop = Arc::new(AtomicBool::new(false));
    let hovers = Arc::new(AtomicUsize::new(0));
    thread::scope(|scope| {
        let stream = {
            let (stop, hovers) = (Arc::clone(&stop), Arc::clone(&hovers));
            scope.spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    let ids = (0..MAX_LSP_LANE_WORKERS * 4)
                        .map(|_| {
                            editor.send_request(
                                "textDocument/hover",
                                hover_params("file:///work/a.bsl"),
                            )
                        })
                        .collect::<Vec<_>>();
                    for id in ids {
                        assert!(editor.response(&id)["result"]["contents"].is_object());
                        hovers.fetch_add(1, Ordering::AcqRel);
                    }
                }
                editor
            })
        };
        let _stop_on_drop = StopOnDrop(Arc::clone(&stop));
        wait_until(|| hovers.load(Ordering::Acquire) > 0);
        let before = host.answered.load(Ordering::Acquire);
        let started = Instant::now();
        let under_lsp = median((0..MCP_SAMPLES).map(|_| mcp_view(&daemon, &owner, &view)));
        let window = started.elapsed();
        let during = host.answered.load(Ordering::Acquire) - before;
        stop.store(true, Ordering::Release);
        let _editor = stream.join().unwrap();

        // The lane was computing hovers through the window: at least half of
        // what its workers fit in it, the rest lost between the stream's batches.
        let capacity =
            (window.as_millis() / HOVER_COST.as_millis()) as usize * MAX_LSP_LANE_WORKERS;
        assert!(
            during * 2 >= capacity,
            "the LSP lane answered {during} hovers in {window:?}, under half of its {capacity}"
        );
        let allowed = baseline * 3 / 2 + MCP_LATENCY_TOLERANCE;
        assert!(
        under_lsp <= allowed,
        "MCP median {under_lsp:?} under a hover stream exceeds {allowed:?} (median {baseline:?} without LSP)"
    );
    });
}

/// A completes its daemon call before cancellation, but cannot remove pending
/// until B has reused its public id and reached the same completion boundary.
#[test]
fn medium_a_late_cancelled_worker_cannot_remove_a_reused_public_request_id() {
    let host = Arc::new(HeldHost::default());
    let daemon =
        LiveV5Daemon::start_with_lsp_host(canonical_v13_service(), host as Arc<dyn LspHost>);
    let (entered, entering) = mpsc::channel();
    let (finished, finishing) = mpsc::channel();
    let (release_a, gate_a) = mpsc::channel();
    let (release_b, gate_b) = mpsc::channel();
    let gates = Mutex::new(HashMap::from([(1, gate_a), (2, gate_b)]));
    let hook: WorkerHook = Arc::new(move |ticket, stage| {
        if stage == WorkerStage::BeforePendingRemoval {
            let gate = gates.lock().unwrap().remove(&ticket);
            if let Some(gate) = gate {
                let _ = entered.send(ticket);
                // Closing the guard also releases a worker after an assertion.
                let _ = gate.recv();
            }
        } else {
            let _ = finished.send(ticket);
        }
    });
    let mut editor = Editor::start_with_worker_hook(&daemon, Some(hook));
    // Declared after Editor: gates open before its Drop joins the frontend.
    let mut release_a = ReleaseOnDrop(Some(release_a));
    let mut release_b = ReleaseOnDrop(Some(release_b));
    editor.initialize();
    let id = json!(7);
    let send = |editor: &Editor, id: Value, uri: &str| {
        editor.send(json!({
            "jsonrpc":"2.0", "id":id, "method":"workspace/textDocumentContent", "params":{"uri":uri}
        }))
    };
    send(&editor, id.clone(), "unica://old-A");
    assert_eq!(entering.recv_timeout(WAIT).unwrap(), 1);
    editor.notify("$/cancelRequest", json!({"id":id}));
    assert_eq!(error_code(&editor.response(&id)), REQUEST_CANCELLED);
    send(&editor, id.clone(), "unica://new-B");
    assert_eq!(entering.recv_timeout(WAIT).unwrap(), 2);
    send(&editor, json!(8), "unica://neighbor-C");
    assert_eq!(
        editor.response(&json!(8))["result"]["text"],
        "// unica://neighbor-C"
    );
    release_a.release();
    while finishing.recv_timeout(WAIT).unwrap() != 1 {}
    assert!(
        editor.try_response(&id).is_none(),
        "late A must not answer for B"
    );
    release_b.release();
    while finishing.recv_timeout(WAIT).unwrap() != 2 {}
    assert_eq!(editor.response(&id)["result"]["text"], "// unica://new-B");
    assert!(
        editor.try_response(&id).is_none(),
        "B gets exactly one response"
    );
    // A late cancel without pending does not prohibit legal reuse.
    editor.notify("$/cancelRequest", json!({"id":id}));
    send(&editor, id.clone(), "unica://reused-D");
    assert_eq!(
        editor.response(&id)["result"]["text"],
        "// unica://reused-D"
    );
}

/// rule: INV.LSP.ERROR-CODES
#[test]
fn a_timed_out_lsp_request_returns_the_terminal_deadline_code() {
    let host = Arc::new(HeldHost::default());
    let daemon = LiveV5Daemon::start_with_lsp_host(canonical_v13_service(), host.clone());
    let mut editor = Editor::start(&daemon);
    editor.initialize();

    let id = editor.send_request("textDocument/hover", hover_params("file:///work/a.bsl"));
    wait_until(|| host.started.load(Ordering::Acquire) == 1);
    let reply = editor.response(&id);
    assert_eq!(
        reply["error"],
        json!({"code": 10007, "message": "unica: lsp_deadline_exceeded"})
    );
}

/// rule: INV.LSP.ERROR-CODES
#[test]
fn typing_cancels_pending_completion_and_allows_the_next_request() {
    let host = Arc::new(HeldHost {
        hold_completion: true,
        ..Default::default()
    });
    let daemon = LiveV5Daemon::start_with_lsp_host(
        canonical_v13_service(),
        Arc::clone(&host) as Arc<dyn LspHost>,
    );
    let mut editor = Editor::start(&daemon);
    editor.initialize();
    let uri = "file:///work/a.bsl";
    editor.notify(
        "textDocument/didOpen",
        json!({"textDocument":{"uri":uri,"languageId":"bsl","version":1,"text":"С"}}),
    );
    let params = |character: u32| json!({"textDocument":{"uri":uri},"position":{"line":0,"character":character}});
    let pending = editor.send_request("textDocument/completion", params(1));
    wait_until(|| host.started.load(Ordering::Acquire) == 1);
    editor.notify(
        "textDocument/didChange",
        json!({"textDocument":{"uri":uri,"version":2},"contentChanges":[{"text":"Су"}]}),
    );
    assert_eq!(error_code(&editor.response(&pending)), CONTENT_MODIFIED);
    wait_until(|| host.saw_cancellation.load(Ordering::Acquire) == 1);

    host.release();
    let next = editor.request("textDocument/completion", params(2));
    assert_eq!(next["result"]["items"][0]["label"], "Сумма", "{next}");
}

/// Устаревший запрос отменяется и его результат не выдаётся.
#[test]
fn a_stale_lsp_request_is_cancelled_and_its_answer_withheld() {
    let host = Arc::new(HeldHost::default());
    let daemon = LiveV5Daemon::start_with_lsp_host(
        canonical_v13_service(),
        Arc::clone(&host) as Arc<dyn LspHost>,
    );
    let mut editor = Editor::start(&daemon);
    editor.initialize();

    let cancelled = editor.send_request("textDocument/hover", hover_params("file:///work/a.bsl"));
    wait_until(|| host.started.load(Ordering::Acquire) == 1);
    editor.notify("$/cancelRequest", json!({"id": cancelled}));
    assert_eq!(error_code(&editor.response(&cancelled)), REQUEST_CANCELLED);
    wait_until(|| host.saw_cancellation.load(Ordering::Acquire) == 1);

    let outdated = editor.send_request("textDocument/hover", hover_params("file:///work/a.bsl"));
    let other = editor.send_request("textDocument/hover", hover_params("file:///work/b.bsl"));
    wait_until(|| host.started.load(Ordering::Acquire) == 3);
    editor.notify(
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": "file:///work/a.bsl", "version": 2},
            "contentChanges": [{"text": "Процедура А() КонецПроцедуры"}],
        }),
    );
    assert_eq!(error_code(&editor.response(&outdated)), CONTENT_MODIFIED);
    wait_until(|| host.saw_cancellation.load(Ordering::Acquire) == 2);
    assert_eq!(
        *host.notified.lock().unwrap(),
        vec!["textDocument/didChange file:///work/a.bsl v2".to_string()]
    );

    host.release();
    assert!(editor.response(&other)["result"]["contents"].is_object());
    assert_eq!(host.answered.load(Ordering::Acquire), 1);
}

/// Редактор, пропавший посреди запроса, не роняет демон и MCP.
#[test]
fn a_vanished_lsp_client_leaves_the_daemon_and_mcp_serving() {
    let host = Arc::new(HeldHost::default());
    let daemon = LiveV5Daemon::start_with_lsp_host(
        canonical_v13_service(),
        Arc::clone(&host) as Arc<dyn LspHost>,
    );
    let owner = daemon.owner();
    let deadline = || Instant::now() + WAIT;
    let mut anchor = owner.connect_peer_before(deadline()).unwrap();
    let (session, _) = anchor
        .lsp_open_before(vec![], false, None, deadline())
        .expect("open an LSP session");
    let in_flight = {
        let mut peer = owner.connect_peer_before(deadline()).unwrap();
        let session = session.clone();
        thread::spawn(move || {
            peer.lsp_call_before(
                &session,
                1,
                5_000,
                position_call("textDocument/hover", &hover_params("file:///a.bsl")).unwrap(),
                deadline(),
            )
        })
    };
    wait_until(|| host.started.load(Ordering::Acquire) == 1);

    // The socket closes as it would when the editor's process dies: no
    // shutdown, no close, a request still running.
    drop(anchor);

    assert_eq!(
        in_flight.join().unwrap().unwrap(),
        V5LspOutcome::Cancelled {}
    );
    wait_until(|| host.closed.load(Ordering::Acquire) == 1);
    assert_eq!(host.saw_cancellation.load(Ordering::Acquire), 1);
    let workspace = catalog_workspace();
    mcp_view(&daemon, &owner, &view_request(workspace.path()));
    let mut probe = owner.connect_peer_before(deadline()).unwrap();
    probe.ping().expect("the daemon still answers");
    assert!(matches!(
        probe.lsp_call_before(
            &session,
            2,
            1_000,
            position_call("textDocument/hover", &hover_params("file:///a.bsl")).unwrap(),
            deadline()
        ),
        Ok(V5LspOutcome::Failed {
            failure: V5LspFailure::SessionUnknown
        })
    ));
    let mut editor = Editor::start(&daemon);
    editor.initialize();
}

/// Служба LSP, чей hover держит исполнителя, пока тест его не отпустит.
#[derive(Default)]
struct HeldHost {
    hold_completion: bool,
    folders: Mutex<Vec<V5LspWorkspaceFolder>>,
    client: Mutex<Option<LspClientChannel>>,
    notified: Mutex<Vec<String>>,
    started: AtomicUsize,
    saw_cancellation: AtomicUsize,
    answered: AtomicUsize,
    closed: AtomicUsize,
    released: AtomicBool,
    spin_ms: std::sync::atomic::AtomicU64,
}

impl HeldHost {
    fn wait_for_release(&self, context: &LspCallContext) -> bool {
        self.started.fetch_add(1, Ordering::AcqRel);
        while !self.released.load(Ordering::Acquire) {
            if context.is_cancelled() {
                self.saw_cancellation.fetch_add(1, Ordering::AcqRel);
                return false;
            }
            thread::sleep(Duration::from_millis(1));
        }
        true
    }

    fn release(&self) {
        self.released.store(true, Ordering::Release);
    }

    fn spin_for(&self, duration: Duration) {
        self.spin_ms
            .store(duration.as_millis() as u64, Ordering::Release);
        self.release();
    }

    fn push(&self, notification: V5LspServerNotification) {
        let client = self.client.lock().unwrap().clone().unwrap();
        assert!(client.push(notification));
    }
}

impl LspHost for HeldHost {
    fn open(
        &self,
        _: &V5LspSessionId,
        folders: &[V5LspWorkspaceFolder],
        client: LspClientChannel,
        _: Instant,
    ) -> Result<V5LspOpening, V5LspFailure> {
        *self.folders.lock().unwrap() = folders.to_vec();
        *self.client.lock().unwrap() = Some(client);
        Ok(V5LspOpening {
            capabilities: V5LspCapabilities {
                text_document_sync: V5LspTextSync::Incremental,
                hover: true,
                definition: true,
                references: true,
                diagnostics: true,
                completion: true,
                signature_help: true,
                document_symbol: false,
                semantic_tokens: false,
                text_document_content: true,
            },
            workspaces: folders
                .iter()
                .enumerate()
                .map(|(index, folder)| match folder.name.as_str() {
                    "broken" => V5LspWorkspaceSpace::refused(
                        &folder.uri,
                        V5LspFailure::WorkspaceUnavailable,
                    ),
                    _ => V5LspWorkspaceSpace::opened(&folder.uri, format!("w{index}")),
                })
                .collect(),
        })
    }

    fn notify(
        &self,
        _: &V5LspSessionId,
        notification: V5LspNotification,
        _: Instant,
    ) -> Result<(), V5LspFailure> {
        let entry = match &notification {
            V5LspNotification::DidChange { uri, version, .. } => {
                format!("textDocument/didChange {uri} v{version}")
            }
            V5LspNotification::DidClose { uri } => format!("textDocument/didClose {uri}"),
            other => format!("{other:?}"),
        };
        self.notified.lock().unwrap().push(entry);
        Ok(())
    }

    fn call(&self, _: &V5LspSessionId, call: V5LspCall, context: &LspCallContext) -> V5LspOutcome {
        match call {
            V5LspCall::TextDocumentContent { uri } => {
                let text = format!("// {uri}");
                return V5LspOutcome::Text { text };
            }
            V5LspCall::Definition { uri, position } => {
                return V5LspOutcome::Locations {
                    locations: vec![V5LspLocation {
                        uri,
                        range: V5LspRange {
                            start: position,
                            end: position,
                        },
                    }],
                };
            }
            V5LspCall::References { .. } => {
                return V5LspOutcome::Failed {
                    failure: V5LspFailure::Incomplete,
                };
            }
            V5LspCall::Diagnostic { .. } => {
                let start = V5LspPosition {
                    line: 1,
                    character: 2,
                };
                return V5LspOutcome::Diagnostics {
                    items: vec![V5LspDiagnostic {
                        range: V5LspRange { start, end: start },
                        severity: V5LspSeverity::Warning,
                        code: "UnusedLocalMethod".into(),
                        message: "Текст Unica".into(),
                        reasons: Vec::new(),
                    }],
                };
            }
            V5LspCall::Completion {
                uri,
                locale,
                filter_prefix,
                ..
            } => {
                use unica_lsp_contract::protocol::{
                    V5LspCompletionRecommendation, V5LspLocale, V5LspTextEdit,
                };
                if self.hold_completion && !self.wait_for_release(context) {
                    return V5LspOutcome::Cancelled {};
                }
                let mut items = vec![V5LspCompletionItem {
                    filter_text: None,
                    label: "Сумма".into(),
                    kind: V5LspCompletionKind::Method,
                    sort_text: "0сумма".into(),
                    recommendation: None,
                    detail: None,
                    documentation: None,
                    text_edit: None,
                    data: Some(V5LspCompletionData {
                        platform_owner: None,
                        applied_owner: None,
                        uri,
                        method: "Сумма".into(),
                        common_module: None,
                    }),
                }];
                if locale == Some(V5LspLocale::En) {
                    items.push(V5LspCompletionItem {
                        filter_text: None,
                        label: "Свойство".into(),
                        kind: V5LspCompletionKind::Property,
                        sort_text: "15свойство".into(),
                        recommendation: Some(V5LspCompletionRecommendation {
                            group: 1,
                            reason: "Язык клиента Английский".into(),
                            source: Some("clientLocale".into()),
                        }),
                        detail: None,
                        documentation: None,
                        text_edit: Some(V5LspTextEdit {
                            range: V5LspRange {
                                start: V5LspPosition {
                                    line: 0,
                                    character: 0,
                                },
                                end: V5LspPosition {
                                    line: 0,
                                    character: 1,
                                },
                            },
                            new_text: "Свойство".into(),
                            snippet_text: None,
                        }),
                        data: None,
                    });
                }
                items.push(V5LspCompletionItem {
                    label: "Если".into(),
                    kind: V5LspCompletionKind::Snippet,
                    sort_text: "9если".into(),
                    filter_text: None,
                    recommendation: None,
                    detail: None,
                    documentation: None,
                    text_edit: Some(V5LspTextEdit {
                        range: V5LspRange {
                            start: V5LspPosition {
                                line: 2,
                                character: 4,
                            },
                            end: V5LspPosition {
                                line: 2,
                                character: 6,
                            },
                        },
                        new_text: "Если ${1:Условие} Тогда\r\n\t\t$0\r\n\tКонецЕсли;".into(),
                        snippet_text: None,
                    }),
                    data: None,
                });
                return V5LspOutcome::CompletionList {
                    incomplete: true,
                    unfiltered_item_count: filter_prefix
                        .as_deref()
                        .filter(|prefix| *prefix == "Су")
                        .map(|_| 2_500),
                    items,
                };
            }
            V5LspCall::SignatureHelp { .. } => {
                let parameter =
                    |label: &str| unica_lsp_contract::protocol::V5LspSignatureParameter {
                        label: label.into(),
                        documentation: None,
                    };
                return V5LspOutcome::SignatureHelp {
                    signature: Some(unica_lsp_contract::protocol::V5LspSignature {
                        signatures: vec![
                            unica_lsp_contract::protocol::V5LspSignatureInformation {
                                label: "Method(First)".into(),
                                parameters: vec![parameter("First")],
                            },
                            unica_lsp_contract::protocol::V5LspSignatureInformation {
                                label: "Method(First, Second)".into(),
                                parameters: vec![parameter("First"), parameter("Second")],
                            },
                        ],
                        active_signature: 1,
                        active_parameter: 1,
                    }),
                };
            }
            V5LspCall::CompletionResolve { mut item } => {
                item.documentation = Some("Описание.".into());
                return V5LspOutcome::CompletionItem { item };
            }
            V5LspCall::DocumentSymbol { .. } => {
                return V5LspOutcome::DocumentSymbols { symbols: vec![] }
            }
            V5LspCall::SemanticTokens { .. } => {
                return V5LspOutcome::SemanticTokens { data: vec![] }
            }
            V5LspCall::ExpressionCompletion { .. } | V5LspCall::ExpressionHover { .. } => {
                return V5LspOutcome::Failed {
                    failure: V5LspFailure::NotSupported,
                };
            }
            V5LspCall::Hover { .. } => {}
        }
        if !self.wait_for_release(context) {
            return V5LspOutcome::Cancelled {};
        }
        // A hover that costs processor time, as analysis does.
        let spin = Duration::from_millis(self.spin_ms.load(Ordering::Acquire));
        let started = Instant::now();
        let mut work = 0_u64;
        while started.elapsed() < spin && !context.is_cancelled() {
            work = std::hint::black_box(work.wrapping_mul(6364136223846793005).wrapping_add(1));
        }
        self.answered.fetch_add(1, Ordering::AcqRel);
        V5LspOutcome::Hover {
            contents: Some("answer".into()),
            range: None,
        }
    }

    fn close(&self, _: &V5LspSessionId) {
        self.closed.fetch_add(1, Ordering::AcqRel);
    }
}

/// Редактор на другом конце stdio: пишет кадры во вход `serve` и разбирает
/// кадры её вывода.
#[derive(Default)]
struct EditorOutput {
    bytes: Vec<u8>,
    closed: bool,
}

struct Editor {
    input: Option<mpsc::Sender<Vec<u8>>>,
    output: Arc<(Mutex<EditorOutput>, Condvar)>,
    received: VecDeque<Value>,
    next_id: u64,
    thread: Option<thread::JoinHandle<i32>>,
    lost: Arc<AtomicBool>,
}

impl Editor {
    fn start(daemon: &LiveV5Daemon) -> Self {
        Self::start_with_worker_hook(daemon, None)
    }

    fn start_with_worker_hook(daemon: &LiveV5Daemon, worker_hook: Option<WorkerHook>) -> Self {
        let (input, receiver) = mpsc::channel();
        let output = Arc::new((Mutex::new(EditorOutput::default()), Condvar::new()));
        let client = Arc::new(V5DaemonClient::from(daemon.owner()));
        let writer = SharedWriter::new(Arc::clone(&output));
        let lost = Arc::new(AtomicBool::new(false));
        let session_lost: SessionLost = {
            let lost = Arc::clone(&lost);
            Arc::new(move || lost.store(true, Ordering::Release))
        };
        let thread = thread::spawn(move || {
            let input = BufReader::new(ChannelReader {
                receiver,
                pending: Cursor::new(Vec::new()),
            });
            match worker_hook {
                Some(hook) => serve_with_worker_hook(input, writer, client, session_lost, hook),
                None => serve(input, writer, client, session_lost),
            }
        });
        Self {
            input: Some(input),
            output,
            received: VecDeque::new(),
            next_id: 0,
            thread: Some(thread),
            lost,
        }
    }

    fn initialize(&mut self) -> Value {
        self.initialize_with_locale(None)
    }

    fn initialize_with_locale(&mut self, locale: Option<&str>) -> Value {
        let initialized = self.request(
            "initialize",
            json!({
                "locale": locale,
                "processId": null,
                "capabilities": {},
                "workspaceFolders": [{"uri": "file:///work", "name": "work"}],
            }),
        );
        assert!(initialized.get("result").is_some(), "{initialized}");
        self.notify("initialized", json!({}));
        initialized
    }

    fn send(&self, message: Value) {
        let mut bytes = Vec::new();
        codec::write_message(&mut bytes, &message).unwrap();
        self.input.as_ref().unwrap().send(bytes).unwrap();
    }

    fn send_request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = json!(self.next_id);
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.send_request(method, params);
        self.response(&id)
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    fn response(&mut self, id: &Value) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(message) = self.take(|message| message.get("id") == Some(id)) {
                return message;
            }
            assert!(Instant::now() < deadline, "no response to request {id}");
            self.receive(deadline);
        }
    }

    fn try_response(&mut self, id: &Value) -> Option<Value> {
        self.receive(Instant::now() + Duration::from_millis(50));
        self.take(|message| message.get("id") == Some(id))
    }

    fn next_notification(&mut self, method: &str) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(message) = self.take(|message| {
                message.get("id").is_none() && message.get("method") == Some(&json!(method))
            }) {
                return message;
            }
            assert!(Instant::now() < deadline, "no {method} notification");
            self.receive(deadline);
        }
    }

    fn take(&mut self, matches: impl Fn(&Value) -> bool) -> Option<Value> {
        let index = self.received.iter().position(matches)?;
        self.received.remove(index)
    }

    /// Move every complete frame written so far into `received`, waiting
    /// for output until `deadline` when there is none.
    fn receive(&mut self, deadline: Instant) {
        assert!(
            self.receive_result(deadline).unwrap(),
            "LSP output ended while awaiting a message"
        );
    }

    /// `false` is terminal EOF between messages, not a temporarily empty buffer.
    fn receive_result(&mut self, deadline: Instant) -> io::Result<bool> {
        let (incoming, closed) = {
            let (output, written) = &*self.output;
            let output = output.lock().unwrap();
            let wait = deadline.saturating_duration_since(Instant::now());
            let mut output = written
                .wait_timeout_while(output, wait, |output| {
                    output.bytes.is_empty() && !output.closed
                })
                .unwrap()
                .0;
            (std::mem::take(&mut output.bytes), output.closed)
        };
        let ended = closed && incoming.is_empty();
        // A malformed terminal frame must not poison the writer's mutex.
        let mut reader = BufReader::new(Cursor::new(incoming));
        while let Some(body) = codec::read_message(&mut reader)? {
            self.received.push_back(
                serde_json::from_slice(&body)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
            );
        }
        Ok(!ended)
    }

    fn finish(mut self) -> i32 {
        self.input.take();
        self.thread.take().unwrap().join().unwrap()
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        self.input.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// `codec::write_message` ends each whole message with `flush`.
/// Keep its individual write chunks private until that publication point.
struct SharedWriter {
    output: Arc<(Mutex<EditorOutput>, Condvar)>,
    pending: Vec<u8>,
}

impl SharedWriter {
    fn new(output: Arc<(Mutex<EditorOutput>, Condvar)>) -> Self {
        Self {
            output,
            pending: Vec::new(),
        }
    }

    fn publish(&mut self, closed: bool) {
        let (output, written) = &*self.output;
        let mut output = output.lock().unwrap();
        output.bytes.append(&mut self.pending);
        output.closed |= closed;
        drop(output);
        written.notify_all();
    }
}

impl Write for SharedWriter {
    fn write(&mut self, chunk: &[u8]) -> io::Result<usize> {
        self.pending.extend_from_slice(chunk);
        Ok(chunk.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.publish(false);
        Ok(())
    }
}

impl Drop for SharedWriter {
    fn drop(&mut self) {
        // Do not hide an unflushed truncated prefix when the producer ends.
        self.publish(true);
    }
}

struct ChannelReader {
    receiver: mpsc::Receiver<Vec<u8>>,
    pending: Cursor<Vec<u8>>,
}

impl Read for ChannelReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            let read = self.pending.read(buffer)?;
            if read > 0 {
                return Ok(read);
            }
            match self.receiver.recv() {
                Ok(bytes) => self.pending = Cursor::new(bytes),
                Err(_) => return Ok(0),
            }
        }
    }
}

fn hover_params(uri: &str) -> Value {
    json!({"textDocument": {"uri": uri}, "position": {"line": 0, "character": 0}})
}

fn error_code(response: &Value) -> i64 {
    response["error"]["code"]
        .as_i64()
        .unwrap_or_else(|| panic!("not an error response: {response}"))
}

fn wait_until(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "condition did not hold in time");
        thread::sleep(Duration::from_millis(1));
    }
}

fn median(samples: impl Iterator<Item = Duration>) -> Duration {
    let mut samples = samples.collect::<Vec<_>>();
    samples.sort();
    samples[samples.len() / 2]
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

fn view_request(workspace: &Path) -> InvocationRequest {
    let hint = std::fs::canonicalize(workspace).unwrap();
    InvocationRequest::new(
        ToolIdentity::View,
        json!({"at": "main:Catalog.Items"}),
        hint.to_string_lossy(),
        7_000,
    )
    .unwrap()
}

/// One MCP `unica.view` over the daemon wire; returns how long it took.
fn mcp_view(
    daemon: &LiveV5Daemon,
    owner: &V5DaemonProcessOwner,
    request: &InvocationRequest,
) -> Duration {
    let started = Instant::now();
    let V5Submission::Direct(result) = daemon.submit(owner, request) else {
        panic!("a warm view answers inline");
    };
    assert!(result.ok, "{} {:?}", result.summary, result.diagnostics);
    started.elapsed()
}

/// A diagnostics refresh reaches an editor that declared it can take one,
/// as its own server request; another editor asks again by itself.
#[test]
fn a_diagnostics_refresh_is_asked_only_of_an_editor_that_supports_it() {
    let refresh = server_notification_json(V5LspServerNotification::DiagnosticsRefresh {}, true)
        .expect("a supporting editor is asked");
    assert_eq!(refresh["method"], "workspace/diagnostic/refresh");
    assert!(refresh["id"].is_string());
    assert!(
        server_notification_json(V5LspServerNotification::DiagnosticsRefresh {}, false).is_none()
    );
}

/// The marker of an incomplete answer names its reasons as codes in
/// `data.reasons`; a finding has no `data` (#2790).
///
/// rule: INV.LSP.PARTIAL-ANSWERS
#[test]
fn an_incomplete_marker_names_its_reasons_in_data() {
    let start = V5LspPosition {
        line: 0,
        character: 0,
    };
    let mut marker = V5LspDiagnostic {
        range: V5LspRange { start, end: start },
        severity: V5LspSeverity::Information,
        code: "unica.diagnostics_incomplete".into(),
        message: "Unica: показаны не все находки: анализ кода ещё идёт (analysis_not_ready)".into(),
        reasons: vec![
            unica_lsp_contract::protocol::V5LspIncompleteReason::Warming,
            unica_lsp_contract::protocol::V5LspIncompleteReason::UnsavedBuffer,
        ],
    };
    assert_eq!(
        diagnostic_json(&marker)["data"],
        serde_json::json!({"reasons": ["warming", "unsaved_buffer"]})
    );
    marker.reasons.clear();
    assert!(diagnostic_json(&marker).get("data").is_none());
}
