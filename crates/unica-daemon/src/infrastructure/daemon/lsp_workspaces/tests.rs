//! Служба LSP демона над рабочей областью на диске: те же актор и наборы,
//! что у MCP, буфер виден только своей сессии и не пишется на диск.
//! Что служба делает с сессиями, буферами и акторами сама, проверяет
//! `crates/unica-editor-analysis/src/service_tests.rs`; здесь — допуск и чтение продукта.
use super::*;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;
use unica_address::source_target::MetadataAddress;
use unica_editor_analysis::UnicaLspHost;
use unica_lsp_contract::host::{LspCallContext, LspClientChannel, LspHost};
use unica_lsp_contract::protocol::{
    V5LspCall, V5LspContentChange, V5LspLocation, V5LspNotification, V5LspOutcome, V5LspPosition,
    V5LspRange, V5LspSessionId, V5LspWorkspaceFolder, V5LspWorkspaceSpace,
};

const MODULE: &str = "src/CommonModules/Main/Ext/Module.bsl";
const DISK: &str = "Procedure Disk() EndProcedure\n";
const BODY_URI: &str = "unica://work/main/CommonModule.Main.Body";

fn workspace() -> tempfile::TempDir {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    fs::write(
        root.join("v8project.yaml"),
        "format: DESIGNER\nsource-set:\n  - name: main\n    type: CONFIGURATION\n    path: src\n",
    )
    .unwrap();
    fs::create_dir_all(root.join(MODULE).parent().unwrap()).unwrap();
    fs::write(
        root.join("src/Configuration.xml"),
        r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration><Properties><Name>Store</Name></Properties><ChildObjects><CommonModule>Main</CommonModule></ChildObjects></Configuration></MetaDataObject>"#,
    )
    .unwrap();
    fs::write(root.join(MODULE), DISK).unwrap();
    workspace
}

fn file_uri(path: &Path) -> String {
    url::Url::from_file_path(path.canonicalize().unwrap())
        .unwrap()
        .into()
}

fn folder(path: &Path, name: &str) -> V5LspWorkspaceFolder {
    V5LspWorkspaceFolder {
        uri: file_uri(path),
        name: name.to_owned(),
    }
}

/// The daemon's composition: one actor registry behind MCP and the service.
fn service() -> (UnicaLspHost, Arc<ProductLspWorkspaces>) {
    let workspaces = Arc::new(ProductLspWorkspaces::new(
        Arc::new(crate::infrastructure::source_workspace::actor_registry()),
        Arc::new(super::super::v13_service::CanonicalV13ReadService::default()),
    ));
    (UnicaLspHost::new(workspaces.clone()), workspaces)
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

fn client() -> LspClientChannel {
    LspClientChannel::detached_for_test()
}

fn content(host: &UnicaLspHost, session: &V5LspSessionId, uri: &str) -> V5LspOutcome {
    ask(
        host,
        session,
        V5LspCall::TextDocumentContent {
            uri: uri.to_owned(),
        },
    )
}

fn ask(host: &UnicaLspHost, session: &V5LspSessionId, call: V5LspCall) -> V5LspOutcome {
    host.call(session, call, &LspCallContext::for_test(soon()))
}

fn open_buffer(host: &UnicaLspHost, session: &V5LspSessionId, uri: &str, text: &str) {
    host.notify(
        session,
        V5LspNotification::DidOpen {
            uri: uri.into(),
            language_id: "bsl".into(),
            version: 1,
            text: text.into(),
        },
        soon(),
    )
    .unwrap();
}

fn replace_buffer(
    host: &UnicaLspHost,
    session: &V5LspSessionId,
    uri: &str,
    version: i32,
    text: &str,
) {
    host.notify(
        session,
        V5LspNotification::DidChange {
            uri: uri.into(),
            version,
            changes: vec![V5LspContentChange {
                range: None,
                text: text.into(),
            }],
        },
        soon(),
    )
    .unwrap();
}

fn close_buffer(host: &UnicaLspHost, session: &V5LspSessionId, uri: &str) {
    host.notify(
        session,
        V5LspNotification::DidClose { uri: uri.into() },
        soon(),
    )
    .unwrap();
}

fn definition(
    host: &UnicaLspHost,
    session: &V5LspSessionId,
    line: u32,
    character: u32,
) -> V5LspOutcome {
    ask(
        host,
        session,
        V5LspCall::Definition {
            uri: BODY_URI.into(),
            position: V5LspPosition { line, character },
        },
    )
}

fn symbol_location(uri: &str, line: u32, start: u32, end: u32) -> V5LspLocation {
    V5LspLocation {
        uri: uri.into(),
        range: V5LspRange {
            start: V5LspPosition {
                line,
                character: start,
            },
            end: V5LspPosition {
                line,
                character: end,
            },
        },
    }
}

fn location(uri: &str, line: u32, start: u32, end: u32) -> V5LspOutcome {
    V5LspOutcome::Locations {
        locations: vec![symbol_location(uri, line, start, end)],
    }
}

fn assert_no_definition(answer: V5LspOutcome) {
    match answer {
        V5LspOutcome::Locations { locations } => assert!(locations.is_empty(), "{locations:?}"),
        V5LspOutcome::Failed {
            failure: V5LspFailure::Incomplete,
        } => {}
        other => panic!("unexpected definition response: {other:?}"),
    }
}

fn text(text: &str) -> V5LspOutcome {
    V5LspOutcome::Text {
        text: text.to_owned(),
    }
}

#[test]
fn an_editor_folder_reaches_the_mcp_actor_and_its_buffer_stays_in_its_session() {
    let workspace = workspace();
    let (host, workspaces) = service();
    let (editor, other) = (V5LspSessionId::new(), V5LspSessionId::new());
    let folders = [folder(workspace.path(), "Work")];

    let opening = host.open(&editor, &folders, client(), soon()).unwrap();
    host.open(&other, &folders, client(), soon()).unwrap();

    assert!(opening.capabilities.text_document_content);
    assert_eq!(
        opening.workspaces,
        vec![V5LspWorkspaceSpace::opened(&folders[0].uri, "work")]
    );
    let module = file_uri(&workspace.path().join(MODULE));
    let uri = BODY_URI.to_owned();
    assert_eq!(content(&host, &editor, &uri), text(DISK));
    // A file path names no document: only `unica://` does.
    assert_eq!(
        content(&host, &editor, &module),
        V5LspOutcome::Failed {
            failure: V5LspFailure::DocumentUnknown
        }
    );

    host.notify(
        &editor,
        V5LspNotification::DidOpen {
            uri: uri.clone(),
            language_id: "bsl".into(),
            version: 1,
            text: "Procedure Buffer() EndProcedure\n".into(),
        },
        soon(),
    )
    .unwrap();
    host.notify(
        &editor,
        V5LspNotification::DidChange {
            uri: uri.clone(),
            version: 2,
            changes: vec![V5LspContentChange {
                range: None,
                text: "Procedure Edited() EndProcedure\n".into(),
            }],
        },
        soon(),
    )
    .unwrap();

    assert_eq!(
        content(&host, &editor, &uri),
        text("Procedure Edited() EndProcedure\n")
    );
    assert_eq!(
        content(&host, &other, &uri),
        text(DISK),
        "another session reads the disk"
    );
    assert_eq!(
        fs::read_to_string(workspace.path().join(MODULE)).unwrap(),
        DISK
    );
    // MCP admission of the same workspace reaches the actor holding the buffer.
    let admitted = workspaces.admit(workspace.path(), soon()).unwrap();
    // The analysis read of the editor's session sees the buffer as well, and
    // the read of another session sees the file.
    let module_target = MetadataAddress::parse_logical("CommonModule.Main.Module").unwrap();
    let module_of = |session: &V5LspSessionId| {
        admitted
            .reads
            .read(session.as_str(), "main")
            .unwrap()
            .module_source(&module_target)
            .unwrap()
    };
    assert_eq!(
        module_of(&editor).as_deref(),
        Some("Procedure Edited() EndProcedure\n")
    );
    assert_eq!(module_of(&other).as_deref(), Some(DISK));
    let mcp = admitted.actor.clone();
    assert!(!mcp
        .documents()
        .session_documents(editor.as_str(), "main")
        .unwrap()
        .is_empty());

    host.close(&editor);

    assert!(mcp
        .documents()
        .session_documents(editor.as_str(), "main")
        .unwrap()
        .is_empty());
    assert_eq!(
        content(&host, &editor, &uri),
        V5LspOutcome::Failed {
            failure: V5LspFailure::SessionUnknown
        }
    );
}

/// The whole of a large module in one `workspace/textDocumentContent`.
/// Point `UNICA_LSP_UT_SOURCE` at a Designer dump of a large configuration
/// (its `src`, beside a `v8project.yaml`), run with `--ignored --nocapture`.
#[test]
#[ignore = "needs a large local Designer dump in UNICA_LSP_UT_SOURCE"]
fn a_large_common_module_comes_whole_in_one_request() {
    let Some(source) = std::env::var_os("UNICA_LSP_UT_SOURCE").map(PathBuf::from) else {
        return;
    };
    let source = source.canonicalize().unwrap();
    let (host, _workspaces) = service();
    let editor = V5LspSessionId::new();
    host.open(
        &editor,
        &[folder(source.parent().unwrap(), "Work")],
        client(),
        soon(),
    )
    .unwrap();
    let uri = "unica://work/main/CommonModule.ОбщегоНазначения.Body";
    let started = Instant::now();
    let answer = content(&host, &editor, uri);
    let elapsed = started.elapsed();
    let disk =
        fs::read_to_string(source.join("CommonModules/ОбщегоНазначения/Ext/Module.bsl")).unwrap();
    let disk = disk.trim_start_matches('\u{feff}');
    assert_eq!(answer, text(disk));
    println!(
        "textDocumentContent {uri}: {} lines, {} bytes in {:.1} ms",
        disk.lines().count(),
        disk.len(),
        elapsed.as_secs_f64() * 1000.0
    );
}

/// The module address `unica.resolve` gives a file, followed by `Body`, is
/// the address a document has.
#[test]
fn the_module_address_mcp_gives_a_file_with_body_is_its_document_address() {
    let workspace = workspace();
    let source = workspace.path().join("src");
    let (host, _workspaces) = service();
    let editor = V5LspSessionId::new();
    host.open(
        &editor,
        &[folder(workspace.path(), "Work")],
        client(),
        soon(),
    )
    .unwrap();
    for relative in [
        "CommonModules/Main/Ext/Module.bsl",
        "Catalogs/Items/Ext/ObjectModule.bsl",
        "Catalogs/Items/Ext/ManagerModule.bsl",
        "Catalogs/Items/Forms/Item/Ext/Form/Module.bsl",
        "CommonForms/Dialog/Ext/Form/Module.bsl",
        "Ext/ManagedApplicationModule.bsl",
    ] {
        let path = source.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, relative).unwrap();
        let module = crate::infrastructure::event_sources::module_address_for_relative(
            "main",
            unica_source_contract::SourceSetKind::Configuration,
            unica_bsl::profile::PlatformProfile::v8_3_27(),
            Path::new(relative),
        )
        .unwrap();
        let logical = module.to_string().replacen(':', "/", 1);
        let uri = format!("unica://work/{logical}.Body");
        assert_eq!(content(&host, &editor, &uri), text(relative), "{uri}");
    }
}

/// Product admission after the source set changes on disk: a replaced root and
/// a root moved in `v8project.yaml` each get a new actor bound to the new root,
/// never the old one.
#[test]
fn product_admission_gives_a_new_actor_for_a_replaced_or_moved_root() {
    let workspace = workspace();
    let root = workspace.path();
    let (_host, workspaces) = service();
    let first = Arc::downgrade(&workspaces.admit(root, soon()).unwrap().actor);

    fs::rename(root.join("src"), root.join("src.old")).unwrap();
    fs::create_dir_all(root.join(MODULE).parent().unwrap()).unwrap();
    fs::copy(
        root.join("src.old/Configuration.xml"),
        root.join("src/Configuration.xml"),
    )
    .unwrap();
    fs::write(root.join(MODULE), DISK).unwrap();
    let replaced = workspaces
        .admit(root, soon())
        .expect("the new root is admitted");
    assert!(first
        .upgrade()
        .is_none_or(|old| !Arc::ptr_eq(&old, &replaced.actor)));
    assert!(replaced.source_sets[0].root.ends_with("src"));

    fs::rename(root.join("src"), root.join("moved")).unwrap();
    fs::write(
        root.join("v8project.yaml"),
        "format: DESIGNER\nsource-set:\n  - name: main\n    type: CONFIGURATION\n    path: moved\n",
    )
    .unwrap();
    let moved = workspaces
        .admit(root, soon())
        .expect("the moved root is admitted");
    assert!(!Arc::ptr_eq(&replaced.actor, &moved.actor));
    assert!(moved.source_sets[0].root.ends_with("moved"));
}

/// A provider still indexing: it answers nothing yet.
struct NotReady;

impl unica_code_intelligence::symbols::SymbolProvider for NotReady {
    fn symbol(
        &self,
        _: &unica_code_intelligence::symbols::SymbolQuery,
        _: &unica_code_intelligence::symbols::SymbolRequestContext<'_>,
    ) -> Result<
        Option<unica_code_intelligence::symbols::ProviderSymbol>,
        unica_code_intelligence::symbols::ProviderFailure,
    > {
        Err(unica_code_intelligence::symbols::ProviderFailure::NotReady)
    }

    fn references(
        &self,
        _: &unica_code_intelligence::symbols::SymbolQuery,
        _: &unica_code_intelligence::symbols::SymbolRequestContext<'_>,
    ) -> Result<
        unica_code_intelligence::symbols::ProviderPlaces,
        unica_code_intelligence::symbols::ProviderFailure,
    > {
        Err(unica_code_intelligence::symbols::ProviderFailure::NotReady)
    }

    fn calls(
        &self,
        _: &unica_code_intelligence::symbols::SymbolQuery,
        _: unica_code_intelligence::symbols::CallDirection,
        _: &unica_code_intelligence::symbols::SymbolRequestContext<'_>,
    ) -> Result<
        unica_code_intelligence::symbols::ProviderPlaces,
        unica_code_intelligence::symbols::ProviderFailure,
    > {
        Err(unica_code_intelligence::symbols::ProviderFailure::NotReady)
    }
}

/// The product's symbol service answers the editor from its buffer, at the
/// document's own address; a name only the provider knows, while it is not
/// ready, is refused as incomplete rather than answered as absent.
#[test]
fn symbols_answer_from_the_buffer_at_the_documents_address() {
    struct ResetOverride;
    impl Drop for ResetOverride {
        fn drop(&mut self) {
            crate::infrastructure::application_ports::SYMBOL_PROVIDER_OVERRIDE
                .with(|slot| *slot.borrow_mut() = None);
        }
    }
    let _reset = ResetOverride;
    crate::infrastructure::application_ports::SYMBOL_PROVIDER_OVERRIDE
        .with(|slot| *slot.borrow_mut() = Some(Arc::new(NotReady)));
    let workspace = workspace();
    // The symbol service reads modules as MCP does: through their objects.
    let source = workspace.path().join("src");
    fs::write(
        source.join("Configuration.xml"),
        r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration><Properties><Name>Store</Name></Properties><ChildObjects><CommonModule>Main</CommonModule><CommonModule>Other</CommonModule></ChildObjects></Configuration></MetaDataObject>"#,
    )
    .unwrap();
    for (name, uuid) in [
        ("Main", "11111111-1111-4111-8111-111111111111"),
        ("Other", "22222222-2222-4222-8222-222222222222"),
    ] {
        fs::write(
            source.join(format!("CommonModules/{name}.xml")),
            format!(r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><CommonModule uuid="{uuid}"><Properties><Name>{name}</Name><Synonym/><Comment/><Global>false</Global><ClientManagedApplication>false</ClientManagedApplication><Server>true</Server><ExternalConnection>false</ExternalConnection><ClientOrdinaryApplication>false</ClientOrdinaryApplication><ServerCall>true</ServerCall><Privileged>false</Privileged><ReturnValuesReuse>DontUse</ReturnValuesReuse></Properties></CommonModule></MetaDataObject>"#),
        )
        .unwrap();
    }
    fs::create_dir_all(source.join("CommonModules/Other/Ext")).unwrap();
    fs::write(
        source.join("CommonModules/Other/Ext/Module.bsl"),
        "Procedure Shared() Export EndProcedure
",
    )
    .unwrap();
    let (host, _workspaces) = service();
    let editor = V5LspSessionId::new();
    host.open(
        &editor,
        &[folder(workspace.path(), "Work")],
        client(),
        soon(),
    )
    .unwrap();
    let buffer =
        "Procedure Callee() EndProcedure\nProcedure Caller() Callee(); Unknown(); Other.Shared();\nOther.Renamed(); EndProcedure\n";
    host.notify(
        &editor,
        V5LspNotification::DidOpen {
            uri: BODY_URI.into(),
            language_id: "bsl".into(),
            version: 1,
            text: buffer.into(),
        },
        soon(),
    )
    .unwrap();
    let at = |line, character| unica_lsp_contract::protocol::V5LspPosition { line, character };

    assert_eq!(
        ask(
            &host,
            &editor,
            V5LspCall::Definition {
                uri: BODY_URI.into(),
                position: at(1, 20),
            },
        ),
        V5LspOutcome::Locations {
            locations: vec![unica_lsp_contract::protocol::V5LspLocation {
                uri: BODY_URI.into(),
                range: unica_lsp_contract::protocol::V5LspRange {
                    start: at(0, 10),
                    end: at(0, 16),
                },
            }],
        }
    );
    assert!(matches!(
        ask(
            &host,
            &editor,
            V5LspCall::Hover {
                uri: BODY_URI.into(),
                position: at(1, 20),
            },
        ),
        V5LspOutcome::Hover { contents: Some(text), .. } if text.contains("Callee")
    ));
    assert_eq!(
        ask(
            &host,
            &editor,
            V5LspCall::Definition {
                uri: BODY_URI.into(),
                position: at(1, 30),
            },
        ),
        V5LspOutcome::Failed {
            failure: V5LspFailure::Incomplete
        }
    );
    let other = "unica://work/main/CommonModule.Other.Body";
    let saved = location(other, 0, 10, 16);
    assert_eq!(definition(&host, &editor, 1, 47), saved);
    open_buffer(
        &host,
        &editor,
        other,
        "Procedure Shared() Export EndProcedure\n",
    );
    replace_buffer(
        &host,
        &editor,
        other,
        2,
        "\nProcedure Renamed() Export EndProcedure\n",
    );
    assert_eq!(definition(&host, &editor, 2, 8), location(other, 1, 10, 17));
    assert_no_definition(definition(&host, &editor, 1, 47));
    close_buffer(&host, &editor, other);
    assert_eq!(definition(&host, &editor, 1, 47), saved);
}

/// A workspace whose saved module declares a variable after its method, as
/// the platform does not compile it; its objects have full descriptors.
fn diagnosed_workspace() -> tempfile::TempDir {
    let workspace = workspace();
    let source = workspace.path().join("src");
    fs::write(
        source.join("CommonModules/Main.xml"),
        r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><CommonModule uuid="11111111-1111-4111-8111-111111111111"><Properties><Name>Main</Name><Synonym/><Comment/><Global>false</Global><ClientManagedApplication>false</ClientManagedApplication><Server>true</Server><ExternalConnection>false</ExternalConnection><ClientOrdinaryApplication>false</ClientOrdinaryApplication><ServerCall>true</ServerCall><Privileged>false</Privileged><ReturnValuesReuse>DontUse</ReturnValuesReuse></Properties></CommonModule></MetaDataObject>"#,
    )
    .unwrap();
    fs::write(
        workspace.path().join(MODULE),
        "Procedure Disk() EndProcedure\nVar Late;\n",
    )
    .unwrap();
    workspace
}

fn report(host: &UnicaLspHost, session: &V5LspSessionId) -> Vec<String> {
    match ask(
        host,
        session,
        V5LspCall::Diagnostic {
            uri: BODY_URI.into(),
        },
    ) {
        V5LspOutcome::Diagnostics { items } => items
            .into_iter()
            .map(|item| format!("{}: {}", item.code, item.message))
            .collect(),
        other => panic!("not a diagnostic report: {other:?}"),
    }
}

struct ResetDiagnosticOverride;

impl Drop for ResetDiagnosticOverride {
    fn drop(&mut self) {
        crate::infrastructure::application_ports::DIAGNOSTIC_PROVIDER_OVERRIDE
            .with(|slot| *slot.borrow_mut() = None);
    }
}

/// The editor's document gets `check`'s own finding and the analysis of its
/// saved module by `check`'s coordinator. A resident that fails leaves the
/// module to the one-shot analysis `check` runs, with no deadline put on
/// it; an analysis that fails is named, never an empty complete report.
#[test]
fn diagnostics_run_checks_own_findings_and_its_analysis_of_the_saved_module() {
    let _reset = ResetDiagnosticOverride;
    let (provider, analyzer) =
        unica_coder::infrastructure::analysis_composition::diagnostics_probe::recording_provider();
    crate::infrastructure::application_ports::DIAGNOSTIC_PROVIDER_OVERRIDE
        .with(|slot| *slot.borrow_mut() = Some(provider));
    let workspace = diagnosed_workspace();
    let (host, _workspaces) = service();
    let editor = V5LspSessionId::new();
    host.open(
        &editor,
        &[folder(workspace.path(), "Work")],
        client(),
        soon(),
    )
    .unwrap();

    let found = report(&host, &editor);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].starts_with("VariableDeclarationPlacement: "),
        "{found:?}"
    );
    // This probe proves no module for the resident, so the resident refuses
    // before it is asked and only the one-shot analysis runs.
    assert_eq!(analyzer.timeouts(), [None], "no deadline, as `check`");

    crate::infrastructure::application_ports::DIAGNOSTIC_PROVIDER_OVERRIDE.with(|slot| {
        *slot.borrow_mut() = Some(
            unica_coder::infrastructure::analysis_composition::diagnostics_probe::failing_provider(
                unica_coder::infrastructure::analysis_composition::diagnostics_probe::AnalyzerRunFailureKind::Exited,
            ),
        )
    });
    let failing = diagnosed_workspace();
    let (host, _workspaces) = service();
    host.open(&editor, &[folder(failing.path(), "Work")], client(), soon())
        .unwrap();
    let found = report(&host, &editor);
    assert!(
        found.last().is_some_and(
            |marker| marker.starts_with("unica.diagnostics_incomplete: ")
                && marker.contains("analysis_unavailable")
        ),
        "{found:?}"
    );
}

/// rule: INV.LSP.PARTIAL-ANSWERS
#[test]
fn diagnostics_report_unavailable_analysis_for_incomplete_common_module_metadata() {
    use unica_lsp_contract::protocol::V5LspIncompleteReason;

    let _reset = ResetDiagnosticOverride;
    let (provider, analyzer) =
        unica_coder::infrastructure::analysis_composition::diagnostics_probe::recording_provider();
    crate::infrastructure::application_ports::DIAGNOSTIC_PROVIDER_OVERRIDE
        .with(|slot| *slot.borrow_mut() = Some(provider));
    let workspace = diagnosed_workspace();
    let descriptor = workspace.path().join("src/CommonModules/Main.xml");
    let complete = fs::read_to_string(&descriptor).unwrap();
    let incomplete = complete.replace("<ExternalConnection>false</ExternalConnection>", "");
    assert_ne!(incomplete, complete);
    fs::write(descriptor, incomplete).unwrap();
    let (host, _workspaces) = service();
    let editor = V5LspSessionId::new();
    host.open(
        &editor,
        &[folder(workspace.path(), "Work")],
        client(),
        soon(),
    )
    .unwrap();

    for _ in 0..2 {
        let answer = ask(
            &host,
            &editor,
            V5LspCall::Diagnostic {
                uri: BODY_URI.into(),
            },
        );
        let V5LspOutcome::Diagnostics { items } = answer else {
            panic!("not a diagnostic report: {answer:?}");
        };
        assert_eq!(items.len(), 2, "{items:?}");
        assert_eq!(items[0].code, "VariableDeclarationPlacement");
        assert_eq!(items[1].code, "unica.diagnostics_incomplete");
        assert_eq!(
            items[1].reasons,
            [V5LspIncompleteReason::AnalyzerUnavailable]
        );
    }
    assert!(analyzer.timeouts().is_empty());
}

/// The editor's analysis comes from the resident analyzer, asked for every
/// level of finding: opening the folder brings the resident up, and a
/// document asked about while its database builds is answered once it is
/// ready, without a one-shot pass over the whole configuration (#2790).
///
/// rule: INV.LSP.MCP-PRIORITY
#[test]
fn diagnostics_come_from_the_resident_once_its_database_is_ready() {
    let _reset = ResetDiagnosticOverride;
    let ready = serde_json::json!({
        "stale": false,
        "reload": "none",
        "result": {"findings": [{
            "code": "MagicNumber",
            "severity": "Hint",
            "message": "provider wording",
            "range": {"start_line": 0, "start_column": 10, "end_line": 0, "end_column": 14},
        }]},
    });
    let (provider, analyzer) =
        unica_coder::infrastructure::analysis_composition::diagnostics_probe::resident_provider(
            vec![
                serde_json::json!({"state": "loading", "status": "loading"}).to_string(),
                ready.to_string(),
            ],
        );
    crate::infrastructure::application_ports::DIAGNOSTIC_PROVIDER_OVERRIDE
        .with(|slot| *slot.borrow_mut() = Some(provider));
    let workspace = diagnosed_workspace();
    let (host, _workspaces) = service();
    let editor = V5LspSessionId::new();
    host.open(
        &editor,
        &[folder(workspace.path(), "Work")],
        client(),
        soon(),
    )
    .unwrap();
    let opened = Instant::now();
    while !analyzer
        .resident_calls()
        .iter()
        .any(|call| call["action"] == "status")
    {
        assert!(
            opened.elapsed() < Duration::from_secs(10),
            "opening the folder did not bring the resident up"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    let found = report(&host, &editor);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(
        found
            .iter()
            .all(|finding| !finding.starts_with("unica.diagnostics_incomplete")),
        "{found:?}"
    );
    let files = analyzer
        .resident_calls()
        .into_iter()
        .filter(|call| call["action"] == "file")
        .collect::<Vec<_>>();
    assert_eq!(files.len(), 2, "asked again once the database was ready");
    assert!(files.iter().all(|call| call["min_severity"] == "hint"));
    assert!(
        analyzer.timeouts().iter().all(Option::is_some),
        "no one-shot analysis: {:?}",
        analyzer.timeouts()
    );
}

#[test]
fn completion_prioritizes_bilingual_platform_names_by_source() {
    use unica_code_intelligence::completion::PlatformMember;
    use unica_lsp_contract::protocol::{V5LspCompletionKind, V5LspPosition};

    for (variant, locale) in [("Russian", V5LspLocale::En), ("English", V5LspLocale::Ru)] {
        let workspace = workspace();
        let root = workspace.path();
        let config = root.join("src/Configuration.xml");
        let xml = fs::read_to_string(&config).unwrap().replace(
            "</Properties>",
            &format!("<ScriptVariant>{variant}</ScriptVariant></Properties>"),
        );
        fs::write(config, xml).unwrap();
        fs::create_dir_all(root.join("src/Ext")).unwrap();
        fs::write(root.join("src/Ext/CommandInterface.xml"), "<invalid").unwrap();

        let declaration = root.join("v8project.yaml");
        let mut project = fs::read_to_string(&declaration).unwrap();
        let mut documents = vec![(BODY_URI.to_owned(), true)];
        for (name, kind, tag, linked) in [
            (
                "linkedProc",
                "EXTERNAL_DATA_PROCESSORS",
                "ExternalDataProcessor",
                true,
            ),
            ("linkedReport", "EXTERNAL_REPORTS", "ExternalReport", true),
            (
                "standaloneProc",
                "EXTERNAL_DATA_PROCESSORS",
                "ExternalDataProcessor",
                false,
            ),
            (
                "standaloneReport",
                "EXTERNAL_REPORTS",
                "ExternalReport",
                false,
            ),
        ] {
            let dependency = if linked {
                "    dependsOn: [main]\n"
            } else {
                ""
            };
            project.push_str(&format!(
                "  - name: {name}\n    type: {kind}\n    path: {name}\n{dependency}"
            ));
            let source = root.join(name);
            fs::create_dir_all(source.join("Sample/Ext")).unwrap();
            fs::write(source.join("Sample.xml"), format!(
                r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><{tag}><Properties><Name>Sample</Name></Properties><ChildObjects/></{tag}></MetaDataObject>"#
            )).unwrap();
            fs::write(source.join("Sample/Ext/ObjectModule.bsl"), DISK).unwrap();
            documents.push((
                format!("unica://work/{name}/{tag}.Sample.Module.Object.Body"),
                linked,
            ));
        }
        fs::write(declaration, project).unwrap();

        let workspaces = ProductLspWorkspaces::new(
            Arc::new(crate::infrastructure::source_workspace::actor_registry()),
            Arc::new(super::super::v13_service::CanonicalV13ReadService::default()),
        )
        .with_platform_for_test(
            root.join("platform"),
            vec![
                PlatformMember {
                    description: None,
                    name: "Сообщить".into(),
                    english_name: Some("Message".into()),
                    method: true,
                    parameters: Vec::new(),
                },
                PlatformMember {
                    description: None,
                    name: "КодВозврата".into(),
                    english_name: Some("ExitCode".into()),
                    method: false,
                    parameters: Vec::new(),
                },
            ],
        );

        let host = UnicaLspHost::new(Arc::new(workspaces));
        let editor = V5LspSessionId::new();
        host.open(&editor, &[folder(root, "Work")], client(), soon())
            .unwrap();

        for (uri, from_configuration) in documents {
            let prefer_russian = if from_configuration {
                variant == "Russian"
            } else {
                locale == V5LspLocale::Ru
            };
            let (expected_source, expected_reason) = match (from_configuration, prefer_russian) {
                (true, true) => ("scriptVariant", "Встроенный язык Русский"),
                (true, false) => ("scriptVariant", "Встроенный язык Английский"),
                (false, true) => ("clientLocale", "Язык клиента Русский"),
                (false, false) => ("clientLocale", "Язык клиента Английский"),
            };
            let buffer = "Procedure LocalUser()\nСо\nMe\nКод\nEx\nEndProcedure";
            host.notify(
                &editor,
                V5LspNotification::DidOpen {
                    uri: uri.clone(),
                    language_id: "bsl".into(),
                    version: 1,
                    text: buffer.into(),
                },
                soon(),
            )
            .unwrap_or_else(|error| panic!("{uri}: {error:?}"));

            let tokens = ask(
                &host,
                &editor,
                V5LspCall::SemanticTokens { uri: uri.clone() },
            );
            assert!(
                matches!(tokens, V5LspOutcome::SemanticTokens { .. }),
                "{uri}: {tokens:?}"
            );

            for (russian, english, kind, first_line, russian_prefix, english_prefix) in [
                (
                    "Сообщить",
                    "Message",
                    V5LspCompletionKind::Function,
                    1,
                    "Со",
                    "Me",
                ),
                (
                    "КодВозврата",
                    "ExitCode",
                    V5LspCompletionKind::Property,
                    3,
                    "Код",
                    "Ex",
                ),
            ] {
                for (line, prefix, spelling) in [
                    (first_line, russian_prefix, russian),
                    (first_line + 1, english_prefix, english),
                ] {
                    let position = V5LspPosition {
                        line,
                        character: prefix.encode_utf16().count() as u32,
                    };
                    let result = ask(
                        &host,
                        &editor,
                        V5LspCall::Completion {
                            filter_prefix: None,
                            uri: uri.clone(),
                            position,
                            locale: Some(locale),
                        },
                    );
                    let V5LspOutcome::CompletionList { items, .. } = result else {
                        panic!("{uri}: {result:?}");
                    };
                    let item = |name| {
                        items
                            .iter()
                            .find(|item| item.label == name)
                            .unwrap_or_else(|| panic!("{uri}: missing {name}"))
                    };
                    let (preferred, alternate) = if prefer_russian {
                        (item(russian), item(english))
                    } else {
                        (item(english), item(russian))
                    };
                    assert!(preferred.sort_text < alternate.sort_text, "{uri}");
                    assert!(preferred.recommendation.is_none(), "{uri}");
                    let recommendation = alternate.recommendation.as_ref().unwrap();
                    assert_eq!(recommendation.group, 1, "{uri}");
                    assert_eq!(recommendation.reason, expected_reason, "{uri}");
                    assert_eq!(
                        recommendation.source.as_deref(),
                        Some(expected_source),
                        "{uri}"
                    );
                    assert!(item("LocalUser").recommendation.is_none(), "{uri}");

                    let mut matches = [preferred, alternate]
                        .into_iter()
                        .filter(|item| item.label.starts_with(prefix));
                    let selected = matches.next().unwrap();
                    assert!(matches.next().is_none(), "{uri}: {prefix}");
                    assert_eq!(selected.label, spelling, "{uri}: {prefix}");
                    assert_eq!(selected.kind, kind, "{uri}: {prefix}");
                    let edit = selected.text_edit.as_ref().unwrap();
                    let (insertion, snippet) = if kind == V5LspCompletionKind::Function {
                        (format!("{spelling}()"), Some(format!("{spelling}($0)")))
                    } else {
                        (spelling.to_owned(), None)
                    };
                    assert_eq!(edit.new_text, insertion, "{uri}: {prefix}");
                    assert_eq!(edit.snippet_text, snippet, "{uri}: {prefix}");
                    assert_eq!(
                        edit.range.start,
                        V5LspPosition { line, character: 0 },
                        "{uri}: {prefix}"
                    );
                    assert_eq!(edit.range.end, position, "{uri}: {prefix}");
                }
            }
        }
    }
}

#[test]
fn semantic_tokens_and_hover_read_the_open_buffer() {
    use unica_code_intelligence::completion::PlatformMember;
    use unica_lsp_contract::protocol::{SemanticTokenType as Kind, V5LspPosition, V5LspRange};
    let workspace = diagnosed_workspace();
    let workspaces = ProductLspWorkspaces::new(
        Arc::new(crate::infrastructure::source_workspace::actor_registry()),
        Arc::new(super::super::v13_service::CanonicalV13ReadService::default()),
    )
    .with_platform_for_test(
        workspace.path().join("platform"),
        vec![PlatformMember {
            name: "СтрДлина".into(),
            english_name: Some("StrLen".into()),
            description: Some("Длина строки.".into()),
            method: true,
            parameters: vec!["Строка".into()],
        }],
    );
    let host = UnicaLspHost::new(Arc::new(workspaces));
    let editor = V5LspSessionId::new();
    let opening = host
        .open(
            &editor,
            &[folder(workspace.path(), "Work")],
            client(),
            soon(),
        )
        .unwrap();
    assert!(opening.capabilities.semantic_tokens);

    let lines = [
        "// Параметры:",
        "// Данные - Структура - Входные данные.",
        "//   * Код - Строка - код получателя.",
        "Процедура Тест(Данные)",
        "Код = \"😀Код\"; Данные.Код = СтрДлина(Код); Main.Посчитать(Код);",
        "Результат = Посчитать(Код);",
        "Проверка = Результат;",
        "КонецПроцедуры",
        "// Возвращает длину.",
        "// Параметры:",
        "// Значение - Строка - исходное значение.",
        "// Возвращаемое значение:",
        "// Число - длина значения.",
        "Функция Посчитать(Значение) Экспорт",
        "    Возврат СтрДлина(Значение);",
        "КонецФункции",
    ];
    let buffer = lines.join("\r\n");
    host.notify(
        &editor,
        V5LspNotification::DidOpen {
            uri: BODY_URI.into(),
            language_id: "bsl".into(),
            version: 1,
            text: buffer.clone(),
        },
        soon(),
    )
    .unwrap();

    let position = |line: u32, label: &str| {
        let source = lines[line as usize];
        let byte = source.find(label).unwrap();
        V5LspPosition {
            line,
            character: source[..byte].encode_utf16().count() as u32,
        }
    };
    let at = |line, label| {
        ask(
            &host,
            &editor,
            V5LspCall::Hover {
                uri: BODY_URI.into(),
                position: position(line, label),
            },
        )
    };
    let V5LspOutcome::Hover {
        contents: Some(field),
        range: Some(field_range),
    } = at(4, "Код = Стр")
    else {
        panic!("expected the property under the cursor");
    };
    assert!(field.contains("код получателя."), "{field}");
    let start = position(4, "Код = Стр");
    assert_eq!(
        field_range,
        V5LspRange {
            start,
            end: V5LspPosition {
                character: start.character + 3,
                ..start
            },
        }
    );
    for (label, expected) in [
        ("СтрДлина", "Длина строки."),
        ("Main", "Общий модуль"),
        ("Посчитать(", "длина значения."),
        ("Код = \"", "```bsl\nКод\n```\n\nСтрока"),
    ] {
        let answer = at(4, label);
        assert!(
            matches!(&answer, V5LspOutcome::Hover { contents: Some(text), range: Some(_) }
            if text.contains(expected)),
            "{label}: {answer:?}"
        );
    }

    for line in [3, 4] {
        let answer = at(line, "Данные");
        assert!(
            matches!(&answer, V5LspOutcome::Hover { contents: Some(text), range: Some(_) }
            if text.contains("Параметр · Структура") && text.contains("Входные данные.")),
            "{answer:?}"
        );
    }
    let result_hover = at(6, "Результат");
    assert!(
        matches!(&result_hover, V5LspOutcome::Hover { contents: Some(text), range: Some(_) }
        if text.contains("Число")),
        "{result_hover:?}"
    );

    let tokens = || match ask(
        &host,
        &editor,
        V5LspCall::SemanticTokens {
            uri: BODY_URI.into(),
        },
    ) {
        V5LspOutcome::SemanticTokens { data } => {
            let mut line = 0;
            let mut column = 0;
            let (tokens, remainder) = data.as_chunks::<5>();
            assert!(remainder.is_empty());
            tokens
                .iter()
                .map(|token| {
                    line += token[0];
                    column = if token[0] == 0 {
                        column + token[1]
                    } else {
                        token[1]
                    };
                    (
                        V5LspPosition {
                            line,
                            character: column,
                        },
                        token[2],
                        token[3],
                    )
                })
                .collect::<Vec<_>>()
        }
        answer => panic!("{answer:?}"),
    };
    let before = tokens();
    for (line, label, length, kind) in [
        (
            2,
            "//",
            lines[2].encode_utf16().count() as u32,
            Kind::Comment,
        ),
        (3, "Данные", 6, Kind::Parameter),
        (4, "Код", 3, Kind::Variable),
        (4, "\"😀Код\"", 7, Kind::String),
        (4, "Код = Стр", 3, Kind::Property),
        (4, "СтрДлина", 8, Kind::Method),
        (4, "Main", 4, Kind::Namespace),
    ] {
        let token = (position(line, label), length, kind as u32);
        assert!(before.contains(&token), "{token:?} absent from {before:?}");
    }
    let string = position(4, "\"😀Код\"").character;
    assert!(!before
        .iter()
        .any(|(at, _, _)| at.line == 4 && (string + 1..string + 7).contains(&at.character)));

    let completion = ask(
        &host,
        &editor,
        V5LspCall::Completion {
            filter_prefix: None,
            uri: BODY_URI.into(),
            position: position(4, "СтрДлина"),
            locale: None,
        },
    );
    let V5LspOutcome::CompletionList { items, .. } = completion else {
        panic!("{completion:?}")
    };
    let item = items
        .into_iter()
        .find(|item| item.label == "СтрДлина")
        .unwrap();
    let resolved = ask(
        &host,
        &editor,
        V5LspCall::CompletionResolve {
            item: Box::new(item),
        },
    );
    assert!(
        matches!(&resolved, V5LspOutcome::CompletionItem { item }
        if item.documentation.as_deref() == Some("Длина строки.")
            && item.detail.as_deref() == Some("СтрДлина(Строка)")),
        "{resolved:?}"
    );

    let signature = ask(
        &host,
        &editor,
        V5LspCall::SignatureHelp {
            uri: BODY_URI.into(),
            position: position(4, "Код);"),
        },
    );
    assert!(
        matches!(&signature, V5LspOutcome::SignatureHelp { signature: Some(signature) }
        if signature.signatures.len() == 1 && signature.signatures[0].label == "СтрДлина(Строка)"),
        "{signature:?}"
    );

    let exported = ask(
        &host,
        &editor,
        V5LspCall::Completion {
            filter_prefix: None,
            uri: BODY_URI.into(),
            position: position(4, "Посчитать(Код"),
            locale: None,
        },
    );
    let V5LspOutcome::CompletionList { items, .. } = exported else {
        panic!("{exported:?}")
    };
    let item = items
        .into_iter()
        .find(|item| item.label == "Посчитать")
        .unwrap();
    let resolved = ask(
        &host,
        &editor,
        V5LspCall::CompletionResolve {
            item: Box::new(item),
        },
    );
    assert!(
        matches!(&resolved, V5LspOutcome::CompletionItem { item }
        if item.documentation.as_deref().is_some_and(|doc| doc.contains("исходное значение."))
            && item.detail.as_deref() == Some("Посчитать(Значение) Экспорт → Число")),
        "{resolved:?}"
    );

    let external_argument = position(4, "Посчитать(Код");
    let signature = ask(
        &host,
        &editor,
        V5LspCall::SignatureHelp {
            uri: BODY_URI.into(),
            position: V5LspPosition {
                character: external_argument.character + 10,
                ..external_argument
            },
        },
    );
    assert!(
        matches!(&signature, V5LspOutcome::SignatureHelp { signature: Some(signature) }
        if signature.signatures.len() == 1 && signature.signatures[0].label == "Посчитать(Значение)"),
        "{signature:?}"
    );

    host.notify(
        &editor,
        V5LspNotification::DidChange {
            uri: BODY_URI.into(),
            version: 2,
            changes: vec![V5LspContentChange {
                range: None,
                text: buffer.replace("Тест(Данные)", "Тест(Данные, Main)"),
            }],
        },
        soon(),
    )
    .unwrap();
    assert!(!tokens()
        .iter()
        .any(|(_, _, kind)| *kind == Kind::Namespace as u32));
    let shadowed = at(4, "Посчитать(");
    assert!(
        !matches!(&shadowed, V5LspOutcome::Hover { contents: Some(text), .. }
        if text.contains("Посчитать")),
        "{shadowed:?}"
    );
}

/// Completion over the product's sources: an exported method of another
/// common module, its documentation on resolve and hover, and a member of the project's
/// platform global context; the list is whole once that context is loaded.
#[test]
fn completion_offers_common_module_exports_and_the_platform_context() {
    let workspace = diagnosed_workspace();
    let source = workspace.path().join("src");
    fs::write(
        source.join("Configuration.xml"),
        r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration><Properties><Name>Store</Name></Properties><ChildObjects><CommonModule>Main</CommonModule><CommonModule>Other</CommonModule></ChildObjects></Configuration></MetaDataObject>"#,
    )
    .unwrap();
    fs::write(
        source.join("CommonModules/Other.xml"),
        r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><CommonModule uuid="22222222-2222-4222-8222-222222222222"><Properties><Name>Other</Name><Synonym/><Comment/><Global>false</Global><ClientManagedApplication>false</ClientManagedApplication><Server>true</Server><ServerCall>true</ServerCall><ReturnValuesReuse>DontUse</ReturnValuesReuse></Properties></CommonModule></MetaDataObject>"#,
    )
    .unwrap();
    fs::create_dir_all(source.join("CommonModules/Other/Ext")).unwrap();
    fs::write(
        source.join("CommonModules/Other/Ext/Module.bsl"),
        "// Shares a value.\n// Returns:\n// String - the shared value.\nFunction Shared() Export\n    Return \"value\";\nEndFunction\nProcedure Hidden() EndProcedure\n",
    )
    .unwrap();
    let workspaces = Arc::new(
        ProductLspWorkspaces::new(
            Arc::new(crate::infrastructure::source_workspace::actor_registry()),
            Arc::new(super::super::v13_service::CanonicalV13ReadService::default()),
        )
        .with_platform_for_test(
            workspace.path().join("platform"),
            vec![unica_code_intelligence::completion::PlatformMember {
                description: None,
                english_name: None,
                name: "Сообщить".into(),
                method: true,
                parameters: vec!["ТекстСообщения".into()],
            }],
        ),
    );
    let host = UnicaLspHost::new(workspaces);
    let editor = V5LspSessionId::new();
    host.open(
        &editor,
        &[folder(workspace.path(), "Work")],
        client(),
        soon(),
    )
    .unwrap();
    let buffer = "Procedure P()\n\tValue = Other.Shared();\n\tСо\nEndProcedure\n";
    host.notify(
        &editor,
        V5LspNotification::DidOpen {
            uri: BODY_URI.into(),
            language_id: "bsl".into(),
            version: 1,
            text: buffer.into(),
        },
        soon(),
    )
    .unwrap();
    let at = |line, character| unica_lsp_contract::protocol::V5LspPosition { line, character };
    let complete = |line, character| match ask(
        &host,
        &editor,
        V5LspCall::Completion {
            filter_prefix: None,
            locale: None,
            uri: BODY_URI.into(),
            position: at(line, character),
        },
    ) {
        V5LspOutcome::CompletionList {
            incomplete, items, ..
        } => (incomplete, items),
        other => panic!("not a completion list: {other:?}"),
    };

    let (incomplete, exports) = complete(1, 15);
    assert!(!incomplete);
    assert_eq!(
        exports
            .iter()
            .map(|item| item.label.as_str())
            .collect::<Vec<_>>(),
        ["Shared"]
    );
    match ask(
        &host,
        &editor,
        V5LspCall::CompletionResolve {
            item: Box::new(exports[0].clone()),
        },
    ) {
        V5LspOutcome::CompletionItem { item } => {
            assert!(item
                .documentation
                .as_deref()
                .is_some_and(|doc| doc.contains("Shares a value.")));
        }
        other => panic!("not an item: {other:?}"),
    }

    let hover = ask(
        &host,
        &editor,
        V5LspCall::Hover {
            uri: BODY_URI.into(),
            position: at(1, 17),
        },
    );
    assert!(
        matches!(&hover, V5LspOutcome::Hover { contents: Some(text), range: Some(_) }
            if text.contains("Shared() Экспорт → String") && text.contains("Shares a value.")),
        "{hover:?}"
    );

    let (_, names) = complete(2, 3);
    assert!(
        names.iter().any(|item| item.label == "Сообщить"),
        "{names:?}"
    );
    assert!(names.iter().any(|item| item.label == "Other"), "{names:?}");
}

/// rule: INV.LSP.PARTIAL-ANSWERS
#[test]
fn completion_is_incomplete_while_the_platform_context_loads() {
    let workspace = diagnosed_workspace();
    let platform_root = workspace.path().join("platform");
    let workspaces = Arc::new(
        ProductLspWorkspaces::new(
            Arc::new(crate::infrastructure::source_workspace::actor_registry()),
            Arc::new(super::super::v13_service::CanonicalV13ReadService::default()),
        )
        .with_platform_loading_for_test(platform_root.clone()),
    );
    let platform = Arc::clone(&workspaces.platform);
    let host = UnicaLspHost::new(workspaces);
    let editor = V5LspSessionId::new();
    host.open(
        &editor,
        &[folder(workspace.path(), "Work")],
        client(),
        soon(),
    )
    .unwrap();

    let complete = || {
        ask(
            &host,
            &editor,
            V5LspCall::Completion {
                filter_prefix: None,
                locale: None,
                uri: BODY_URI.into(),
                position: unica_lsp_contract::protocol::V5LspPosition {
                    line: 0,
                    character: 0,
                },
            },
        )
    };

    let loaded_name = "PlatformReadyExample";
    let outcome = complete();
    let V5LspOutcome::CompletionList {
        incomplete, items, ..
    } = outcome
    else {
        panic!("expected a completion list, got {outcome:?}");
    };
    assert!(incomplete);
    assert!(items.iter().all(|item| item.label != loaded_name));

    platform.ready_for_test(
        platform_root,
        PlatformCompletion {
            globals: vec![PlatformMember {
                name: loaded_name.into(),
                english_name: None,
                description: None,
                method: true,
                parameters: Vec::new(),
            }],
            catalog: None,
        },
    );

    let outcome = complete();
    let V5LspOutcome::CompletionList {
        incomplete, items, ..
    } = outcome
    else {
        panic!("expected a completion list, got {outcome:?}");
    };
    assert!(!incomplete);
    assert!(
        items.iter().any(|item| item.label == loaded_name),
        "{items:?}"
    );
}
#[test]
fn common_attribute_completion_respects_the_direction_of_source_dependencies() {
    let workspace = diagnosed_workspace();
    let root = workspace.path();
    let main = root.join("src");
    let ext = root.join("ext");
    fs::write(root.join("v8project.yaml"), "format: DESIGNER\nsource-set:\n  - {name: main, type: CONFIGURATION, path: src}\n  - {name: ext, type: EXTENSION, path: ext, dependsOn: [main]}\n").unwrap();
    fs::create_dir_all(ext.join("CommonModules/Main/Ext")).unwrap();
    for path in [
        "CommonModules/Main.xml",
        "CommonModules/Main/Ext/Module.bsl",
    ] {
        fs::copy(main.join(path), ext.join(path)).unwrap();
    }
    let config = fs::read_to_string(main.join("Configuration.xml")).unwrap();
    for (dir, attr, extra) in [
        (&main, "BaseField", "<Catalog>Goods</Catalog>"),
        (&ext, "ExtensionField", ""),
    ] {
        fs::write(
            dir.join("Configuration.xml"),
            config.replace(
                "</ChildObjects>",
                &format!("<CommonAttribute>{attr}</CommonAttribute>{extra}</ChildObjects>"),
            ),
        )
        .unwrap();
        fs::create_dir_all(dir.join("CommonAttributes")).unwrap();
        fs::write(dir.join(format!("CommonAttributes/{attr}.xml")), format!(r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><CommonAttribute><Properties><Name>{attr}</Name><AutoUse>Use</AutoUse><Content/></Properties></CommonAttribute></MetaDataObject>"#)).unwrap();
    }
    let catalog = main.join("Catalogs");
    fs::create_dir_all(catalog.join("Goods/Ext")).unwrap();
    fs::write(catalog.join("Goods.xml"), r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Catalog uuid="11111111-1111-4111-8111-111111111112"><Properties><Name>Goods</Name><CodeType>String</CodeType></Properties><ChildObjects/></Catalog></MetaDataObject>"#).unwrap();
    fs::write(catalog.join("Goods/Ext/Predefined.xml"), r#"<PredefinedData xmlns="http://v8.1c.ru/8.3/xcf/predef" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:type="CatalogPredefinedItems" version="2.20"><Item id="22222222-2222-4222-8222-222222222221"><Name>Sample</Name><Code>001</Code><Description>Sample</Description><IsFolder>false</IsFolder></Item></PredefinedData>"#).unwrap();
    let (host, _workspaces) = service();
    let editor = V5LspSessionId::new();
    host.open(&editor, &[folder(root, "Work")], client(), soon())
        .unwrap();
    let expression = "Catalogs.Goods.Sample.";
    for caller in ["main", "ext"] {
        let uri = format!("unica://work/{caller}/CommonModule.Main.Body");
        host.notify(
            &editor,
            V5LspNotification::DidOpen {
                uri: uri.clone(),
                language_id: "bsl".into(),
                version: 1,
                text: format!("Procedure Check()\n{expression}\nEndProcedure"),
            },
            soon(),
        )
        .unwrap();
        let result = ask(
            &host,
            &editor,
            V5LspCall::Completion {
                filter_prefix: None,
                uri,
                position: V5LspPosition {
                    line: 1,
                    character: expression.len() as u32,
                },
                locale: None,
            },
        );
        let V5LspOutcome::CompletionList { items, .. } = result else {
            panic!("{result:?}");
        };
        let labels: Vec<_> = items.iter().map(|i| i.label.as_str()).collect();
        assert!(labels.contains(&"BaseField"), "{caller}: {labels:?}");
        assert_eq!(
            labels.contains(&"ExtensionField"),
            caller == "ext",
            "{caller}: {labels:?}"
        );
    }
}

/// rule: INV.LSP.DOCUMENT-ADDRESS
#[test]
fn definition_opens_exported_methods_in_source_set_dependencies() {
    use unica_lsp_contract::protocol::{V5LspLocation, V5LspPosition, V5LspRange};

    let at = |line, character| V5LspPosition { line, character };
    for dependencies in ["bridge", "bridge, main"] {
        let workspace = diagnosed_workspace();
        let root = workspace.path();
        fs::write(
            root.join("v8project.yaml"),
            format!("format: DESIGNER\nsource-set:\n  - {{name: main, type: CONFIGURATION, path: src}}\n  - {{name: bridge, type: EXTENSION, path: bridge, dependsOn: [main]}}\n  - {{name: checks, type: EXTENSION, path: checks, dependsOn: [{dependencies}]}}\n"),
        )
        .unwrap();
        fs::create_dir_all(root.join("bridge")).unwrap();
        let config = fs::read_to_string(root.join("src/Configuration.xml")).unwrap();
        fs::write(
            root.join("bridge/Configuration.xml"),
            config.replace("<CommonModule>Main</CommonModule>", ""),
        )
        .unwrap();
        fs::create_dir_all(root.join("checks/CommonModules/Main/Ext")).unwrap();
        for file in ["Configuration.xml", "CommonModules/Main.xml"] {
            fs::copy(root.join("src").join(file), root.join("checks").join(file)).unwrap();
        }
        let config = config.replace(
            "<CommonModule>Main</CommonModule>",
            "<CommonModule>Service</CommonModule><CommonModule>Main</CommonModule><Catalog>Номенклатура</Catalog>",
        );
        fs::write(root.join("src/Configuration.xml"), config).unwrap();
        let descriptor = fs::read_to_string(root.join("src/CommonModules/Main.xml")).unwrap();
        fs::write(
            root.join("src/CommonModules/Service.xml"),
            descriptor
                .replace("<Name>Main</Name>", "<Name>Service</Name>")
                .replace(
                    "11111111-1111-4111-8111-111111111111",
                    "22222222-2222-4222-8222-222222222222",
                ),
        )
        .unwrap();
        fs::create_dir_all(root.join("src/CommonModules/Service/Ext")).unwrap();
        fs::write(
            root.join("src/CommonModules/Service/Ext/Module.bsl"),
            "// Returns the value.\nFunction GetValue() Export\n    Return 1;\nEndFunction\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("src/Catalogs")).unwrap();
        fs::write(
            root.join("src/Catalogs/Номенклатура.xml"),
            r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Catalog uuid="33333333-3333-4333-8333-333333333333"><Properties><Name>Номенклатура</Name></Properties></Catalog></MetaDataObject>"#,
        )
        .unwrap();
        let caller = r#"Procedure Check() Export
    Value = Service.GetValue();
    Check();
    Value = service.GETVALUE();
    mAiN.Check();
    Value = Справочники.Номенклатура.Проверить();
    Query = Новый Запрос("ВЫБРАТЬ Ссылка
        |ИЗ Справочник.номенклатура");
EndProcedure
"#;
        fs::write(
            root.join("checks/CommonModules/Main/Ext/Module.bsl"),
            caller,
        )
        .unwrap();

        let (host, _workspaces) = service();
        let editor = V5LspSessionId::new();
        host.open(&editor, &[folder(root, "Work")], client(), soon())
            .unwrap();
        let uri = "unica://work/checks/CommonModule.Main.Body";
        host.notify(
            &editor,
            V5LspNotification::DidOpen {
                uri: uri.into(),
                language_id: "bsl".into(),
                version: 1,
                text: caller.into(),
            },
            soon(),
        )
        .unwrap();
        let definition = |position| {
            ask(
                &host,
                &editor,
                V5LspCall::Definition {
                    uri: uri.into(),
                    position,
                },
            )
        };
        let location = |uri: &str, start, end| V5LspOutcome::Locations {
            locations: vec![V5LspLocation {
                uri: uri.into(),
                range: V5LspRange { start, end },
            }],
        };
        let expected = location(
            "unica://work/main/CommonModule.Service.Body",
            at(1, 9),
            at(1, 17),
        );
        assert_eq!(definition(at(1, 22)), expected, "{dependencies}");
        assert!(matches!(
            ask(&host, &editor, V5LspCall::Hover { uri: uri.into(), position: at(1, 22) }),
            V5LspOutcome::Hover { contents: Some(text), .. }
                if text.contains("GetValue()") && text.contains("Returns the value.")
        ));
        assert_eq!(definition(at(1, 22)), expected, "{dependencies}");
        assert_eq!(definition(at(2, 6)), location(uri, at(0, 10), at(0, 15)));
        assert_eq!(
            definition(at(3, 22)),
            expected,
            "{dependencies}, mixed case"
        );
        assert_eq!(definition(at(4, 10)), location(uri, at(0, 10), at(0, 15)));
        let catalog = location(
            "unica://work/main/Catalog.%D0%9D%D0%BE%D0%BC%D0%B5%D0%BD%D0%BA%D0%BB%D0%B0%D1%82%D1%83%D1%80%D0%B0",
            at(0, 0),
            at(0, 0),
        );
        assert_eq!(definition(at(5, 25)), catalog, "{dependencies}");
        assert_eq!(definition(at(7, 27)), catalog, "{dependencies}");

        let references = |uri: &str, position, include_declaration| {
            ask(
                &host,
                &editor,
                V5LspCall::References {
                    uri: uri.into(),
                    position,
                    include_declaration,
                },
            )
        };
        let edited = caller.replace("EndProcedure", "    Service.GetValue();\nEndProcedure");
        replace_buffer(&host, &editor, uri, 2, &edited);
        let V5LspOutcome::Locations { locations } = references(
            "unica://work/main/CommonModule.Service.Body",
            at(1, 10),
            false,
        ) else {
            panic!("expected calls from the dependent source set");
        };
        assert_eq!(locations.len(), 3, "{dependencies}");
        for (line, start, end) in [(1, 20, 28), (3, 20, 28), (8, 12, 20)] {
            assert!(locations.contains(&symbol_location(uri, line, start, end)));
        }

        // Main in checks shadows the module of the same name in main.
        open_buffer(
            &host,
            &editor,
            BODY_URI,
            "Procedure Check() Export\nEndProcedure\n",
        );
        assert_eq!(
            references(BODY_URI, at(0, 11), true),
            location(BODY_URI, at(0, 10), at(0, 15)),
            "{dependencies}"
        );
        host.close(&editor);
    }
}

/// rule: INV.LSP.NO-WRITES
#[test]
fn medium_definition_tracks_the_manager_export_in_each_editors_document() {
    const SAVED: &str =
        "// Сохранённая цена\n//\nФункция СтараяЦена() Экспорт\n    Возврат 1;\nКонецФункции\n";
    const EDITED: &str =
        "// Цена товара\n//\nФункция ЦенаПоУмолчанию() Экспорт\n    Возврат 2;\nКонецФункции\n";
    const CALLER: &str = "Процедура Проверить()\n    Цена = \"🍏\" + Справочники.Товары.ЦенаПоУмолчанию();\n    Цена = Справочники.тОВАРЫ.СтараяЦена();\nКонецПроцедуры\n";
    let workspace = diagnosed_workspace();
    let source = workspace.path().join("src");
    let config_file = source.join("Configuration.xml");
    let config = fs::read_to_string(&config_file).unwrap();
    fs::write(
        &config_file,
        config.replace(
            "</ChildObjects>",
            "<Catalog>Товары</Catalog></ChildObjects>",
        ),
    )
    .unwrap();
    let manager_file = source.join("Catalogs/Товары/Ext/ManagerModule.bsl");
    fs::create_dir_all(manager_file.parent().unwrap()).unwrap();
    fs::write(
        source.join("Catalogs/Товары.xml"),
        r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Catalog uuid="aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"><Properties><Name>Товары</Name><Synonym/><Comment/></Properties><ChildObjects/></Catalog></MetaDataObject>"#,
    )
    .unwrap();
    fs::write(&manager_file, SAVED).unwrap();
    fs::write(workspace.path().join(MODULE), DISK).unwrap();
    let manager = url::Url::parse("unica://work/main/Catalog.Товары.Module.Manager.Body").unwrap();
    let (host, _workspaces) = service();
    let editor = V5LspSessionId::new();
    let other = V5LspSessionId::new();
    let folders = [folder(workspace.path(), "Work")];
    host.open(&editor, &folders, client(), soon()).unwrap();
    host.open(&other, &folders, client(), soon()).unwrap();
    open_buffer(&host, &editor, BODY_URI, DISK);
    open_buffer(&host, &editor, manager.as_str(), SAVED);
    open_buffer(&host, &other, BODY_URI, CALLER);
    replace_buffer(&host, &editor, BODY_URI, 2, CALLER);
    replace_buffer(&host, &editor, manager.as_str(), 2, EDITED);

    let check_hover = |uri: &str, line, column, signature: &str, description: &str| {
        let hover = ask(
            &host,
            &editor,
            V5LspCall::Hover {
                uri: uri.into(),
                position: V5LspPosition {
                    line,
                    character: column,
                },
            },
        );
        assert!(
            matches!(&hover, V5LspOutcome::Hover { contents: Some(text), range: Some(_) }
            if text.contains(signature) && text.contains(description)),
            "{hover:?}"
        );
    };
    check_hover(
        manager.as_str(),
        2,
        10,
        "ЦенаПоУмолчанию() Экспорт",
        "Цена товара",
    );
    check_hover(BODY_URI, 1, 37, "ЦенаПоУмолчанию() Экспорт", "Цена товара");
    assert_eq!(
        definition(&host, &editor, 1, 37),
        location(manager.as_str(), 2, 8, 23)
    );
    let references = |include_declaration| {
        ask(
            &host,
            &editor,
            V5LspCall::References {
                uri: manager.to_string(),
                position: V5LspPosition {
                    line: 2,
                    character: 10,
                },
                include_declaration,
            },
        )
    };
    assert_eq!(references(false), location(BODY_URI, 1, 37, 52));
    let V5LspOutcome::Locations { locations } = references(true) else {
        panic!("expected the declaration and the call");
    };
    assert_eq!(locations.len(), 2);
    assert!(locations.contains(&symbol_location(BODY_URI, 1, 37, 52)));
    assert!(locations.contains(&symbol_location(manager.as_str(), 2, 8, 23)));
    assert_no_definition(definition(&host, &editor, 2, 30));
    assert_eq!(
        definition(&host, &other, 2, 30),
        location(manager.as_str(), 2, 8, 18)
    );
    assert_no_definition(definition(&host, &other, 1, 37));
    assert_eq!(fs::read_to_string(&manager_file).unwrap(), SAVED);

    replace_buffer(&host, &editor, manager.as_str(), 3, "");
    assert_no_definition(definition(&host, &editor, 1, 37));
    assert_no_definition(definition(&host, &editor, 2, 30));
    close_buffer(&host, &editor, manager.as_str());
    check_hover(BODY_URI, 2, 30, "СтараяЦена() Экспорт", "Сохранённая цена");
    assert_eq!(
        definition(&host, &editor, 2, 30),
        location(manager.as_str(), 2, 8, 18)
    );
    assert_no_definition(definition(&host, &editor, 1, 37));

    open_buffer(&host, &editor, manager.as_str(), SAVED);
    replace_buffer(&host, &editor, manager.as_str(), 2, EDITED);
    fs::write(&manager_file, EDITED).unwrap();
    close_buffer(&host, &editor, manager.as_str());
    assert_eq!(
        definition(&host, &editor, 1, 37),
        location(manager.as_str(), 2, 8, 23)
    );
    assert_eq!(
        definition(&host, &other, 1, 37),
        location(manager.as_str(), 2, 8, 23)
    );
    assert_no_definition(definition(&host, &editor, 2, 30));
    // Only the other editor still has the call in its buffer.
    replace_buffer(&host, &editor, BODY_URI, 3, DISK);
    assert_eq!(references(true), location(manager.as_str(), 2, 8, 23));
    host.close(&editor);
    host.close(&other);
}

#[test]
fn expression_requests_infer_array_members_at_the_start_of_the_context_statement() {
    let workspace = diagnosed_workspace();
    let root = workspace.path().join("platform");
    let mut workspaces = ProductLspWorkspaces::new(
        Arc::new(crate::infrastructure::source_workspace::actor_registry()),
        Arc::new(super::super::v13_service::CanonicalV13ReadService::default()),
    );
    let catalog = serde_json::from_value(serde_json::json!({
        "platform": "synthetic", "generator": 1, "types": [{
            "id": "Array", "ru": "Массив", "en": "Array",
            "properties": [], "enum_values": [], "events": [], "constructors": [],
            "collection_element": [], "contexts": [],
            "methods": [{
                "ru": "Количество", "en": "Count", "description": "Число элементов массива.",
                "variants": [{"name": "", "params": [], "returns": [{
                    "ty": {"Primitive": "Number"}, "element": null
                }]}],
                "contexts": [], "server_call": false
            }]
        }]
    }))
    .unwrap();
    workspaces.platform.ready_for_test(
        root.clone(),
        PlatformCompletion {
            globals: Vec::new(),
            catalog: Some(catalog),
        },
    );
    workspaces.installation = Arc::new(move |_| Some(root.clone()));
    let host = UnicaLspHost::new(Arc::new(workspaces));
    let editor = V5LspSessionId::new();
    host.open(
        &editor,
        &[folder(workspace.path(), "Work")],
        client(),
        soon(),
    )
    .unwrap();
    host.notify(
        &editor,
        V5LspNotification::DidOpen {
            uri: BODY_URI.into(),
            language_id: "bsl".into(),
            version: 1,
            text: concat!(
                "Процедура Проверить()\n",
                "    Поля = Новый Массив;\n",
                "    Сообщить(\"Первая строка\n",
                "        |Вторая строка\");\n",
                "КонецПроцедуры\n",
            )
            .into(),
        },
        soon(),
    )
    .unwrap();

    let at = |character| V5LspPosition { line: 0, character };
    let complete = |context_line| match ask(
        &host,
        &editor,
        V5LspCall::ExpressionCompletion {
            uri: BODY_URI.into(),
            context_line,
            expression: "Поля.".into(),
            position: at(5),
        },
    ) {
        V5LspOutcome::CompletionList {
            incomplete: false,
            items,
            ..
        } => items,
        other => panic!("expected a complete list: {other:?}"),
    };
    assert!(complete(1).iter().all(|item| item.label != "Количество"));
    for context_line in [2, 3] {
        let items = complete(context_line);
        let count = items
            .iter()
            .find(|item| item.label == "Количество")
            .unwrap_or_else(|| panic!("missing array method: {items:?}"));
        let edit = count.text_edit.as_ref().expect("method text edit");
        assert_eq!(edit.new_text, "Количество()");
        assert_eq!(
            edit.range,
            V5LspRange {
                start: at(5),
                end: at(5)
            }
        );

        let hover = ask(
            &host,
            &editor,
            V5LspCall::ExpressionHover {
                uri: BODY_URI.into(),
                context_line,
                expression: "Поля.Количество()".into(),
                position: at(8),
            },
        );
        assert!(
            matches!(&hover, V5LspOutcome::Hover { contents: Some(text), range: Some(range) }
            if text.contains("Количество()") && text.contains("Число элементов массива.")
            && range.start == at(5) && range.end == at(15)),
            "{hover:?}"
        );
    }
}
