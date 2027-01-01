use super::{registration_response, serve_rdbg, workspace, MAIN};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(30);
const TARGET: &str = "00000000-0000-4000-8000-000000000042";
const PROBE: &str = "f3317000-0000-4000-8000-000000000002";
const PROCESSOR: &str = "f3317000-0000-4000-8000-000000000003";
const HIDDEN: &str = "f3317000-0000-4000-8000-000000000099";
const COMMON_ROLE: &str = "d5963243-262e-4398-b4d7-fb16d06484f6";
const OBJECT_ROLE: &str = "a637f77f-3840-441d-a1c3-699c8c5cb7e0";

fn step_workspace() -> tempfile::TempDir {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/acceptance/workspace-resolve-resources/src");
    let manifest = format!("{MAIN}  - {{name: ext, type: EXTENSION, path: ext}}\n");
    let configuration = fs::read_to_string(fixture.join("Configuration.xml")).unwrap();
    let configuration = configuration.replace(
        "</ChildObjects>",
        "<CommonModule>Hidden</CommonModule></ChildObjects>",
    );
    let root = workspace(&manifest, &configuration);
    let main = root.path().join("src");
    let extension = root.path().join("ext");
    fs::create_dir(&extension).unwrap();
    fs::write(
        extension.join("Configuration.xml"),
        configuration.replace("ResourceResolve", "ProbeExtension"),
    )
    .unwrap();
    for dir in [&main, &extension] {
        for path in [
            "CommonModules/Probe.xml",
            "CommonModules/Probe/Ext/Module.bsl",
        ] {
            let dest = dir.join(path);
            fs::create_dir_all(dest.parent().unwrap()).unwrap();
            fs::copy(fixture.join(path), dest).unwrap();
        }
    }
    for path in [
        "DataProcessors/Processor.xml",
        "DataProcessors/Processor/Ext/ObjectModule.bsl",
    ] {
        let dest = main.join(path);
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::copy(fixture.join(path), dest).unwrap();
    }
    // Registered metadata with no saved BSL models the source evidence available to Unica.
    let hidden = fs::read_to_string(fixture.join("CommonModules/Probe.xml"))
        .unwrap()
        .replace(PROBE, HIDDEN)
        .replace(">Probe<", ">Hidden<");
    fs::write(main.join("CommonModules/Hidden.xml"), hidden).unwrap();
    root
}

struct Peer {
    address: SocketAddr,
    target_type: &'static str,
    events: Sender<String>,
    actions: Receiver<String>,
    server: Option<thread::JoinHandle<Vec<String>>>,
}

impl Peer {
    fn start(target_type: &'static str) -> Self {
        Self::with_targets(target_type, || "<response/>".into())
    }

    fn with_targets(
        target_type: &'static str,
        mut targets: impl FnMut() -> String + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let (events, pending) = mpsc::channel();
        let (seen, actions) = mpsc::channel();
        let server = thread::spawn(move || {
            serve_rdbg(listener, "127.0.0.1", |command, body| match command {
                "getDbgTargets" => targets(),
                "pingDebugUIParams" => pending.try_recv().unwrap_or_default(),
                "attachDetachDbgTargets" => "<response><result>true</result></response>".into(),
                "step" => {
                    let doc = roxmltree::Document::parse(body).unwrap();
                    let action = doc
                        .descendants()
                        .find(|node| node.has_tag_name("action"))
                        .unwrap();
                    assert!(doc
                        .descendants()
                        .any(|node| node.has_tag_name("id") && node.text() == Some(TARGET)));
                    seen.send(action.text().unwrap().to_owned()).unwrap();
                    if action.text() == Some("Continue") {
                        // #3361: dbgs took 5.013–5.103 s to acknowledge a single Continue.
                        thread::sleep(Duration::from_millis(5103));
                    }
                    "<response/>".into()
                }
                _ => registration_response(command),
            })
        });
        Self {
            address,
            target_type,
            events,
            actions,
            server: Some(server),
        }
    }

    fn stop(&self, stack: &[String]) {
        self.events.send(format!("<response><result><cmdID>callStackFormed</cmdID><targetID><id>{TARGET}</id><targetType>{}</targetType></targetID>{}</result></response>", self.target_type, stack.concat())).unwrap();
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = TcpStream::connect(self.address);
        if let Some(handle) = self.server.take() {
            let result = handle.join();
            if !thread::panicking() {
                result.unwrap();
            }
        }
    }
}

struct Dap {
    child: Child,
    messages: Receiver<Value>,
    seq: u64,
}

impl Dap {
    fn open(root: &Path, port: u16) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_unica"))
            .arg("dap")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let (send, messages) = mpsc::channel();
        thread::spawn(move || {
            let mut header = String::new();
            while output.read_line(&mut header).unwrap() != 0 {
                let n: usize = header
                    .trim()
                    .strip_prefix("Content-Length: ")
                    .unwrap()
                    .parse()
                    .unwrap();
                header.clear();
                output.read_line(&mut header).unwrap();
                assert_eq!(header, "\r\n");
                header.clear();
                let mut body = vec![0; n];
                output.read_exact(&mut body).unwrap();
                if send.send(serde_json::from_slice(&body).unwrap()).is_err() {
                    break;
                }
            }
        });
        let mut dap = Self {
            child,
            messages,
            seq: 0,
        };
        dap.request("initialize", json!({}));
        dap.request(
            "attach",
            json!({"rootProject": root, "debugServerPort": port}),
        );
        dap.request("configurationDone", json!({}));
        dap
    }

    fn receive(&self, matches: impl Fn(&Value) -> bool) -> Value {
        loop {
            let msg = self
                .messages
                .recv_timeout(TIMEOUT)
                .expect("timed out waiting for DAP");
            assert_ne!(msg["event"], "terminated", "{msg}");
            if msg["event"] == "output" {
                eprintln!("{}", msg["body"]);
            }
            if matches(&msg) {
                return msg;
            }
        }
    }

    fn request(&mut self, command: &str, arguments: Value) -> Value {
        self.seq += 1;
        let message =
            json!({"type": "request", "seq": self.seq, "command": command, "arguments": arguments})
                .to_string();
        let input = self.child.stdin.as_mut().unwrap();
        write!(input, "Content-Length: {}\r\n\r\n{message}", message.len()).unwrap();
        input.flush().unwrap();
        let reply = self.receive(|msg| msg["request_seq"] == self.seq);
        assert_eq!(reply["success"], true, "{reply}");
        reply["body"].clone()
    }

    fn stopped_stack(&mut self, reason: &str, expected: &[(Option<&str>, u32)]) -> u64 {
        let stopped = self.receive(|msg| msg["event"] == "stopped");
        assert_eq!(stopped["body"]["reason"], reason, "{stopped}");
        let id = stopped["body"]["threadId"].as_u64().unwrap();
        let body = self.request("stackTrace", json!({"threadId":id}));
        let frames = body["stackFrames"].as_array().unwrap();
        assert_eq!(frames.len(), expected.len(), "{body}");
        for (frame, &(path, line)) in frames.iter().zip(expected) {
            assert_eq!(frame["source"]["path"].as_str(), path, "{frame}");
            assert_eq!(frame["line"], line, "{frame}");
        }
        id
    }

    fn step(
        &mut self,
        peer: &Peer,
        thread: u64,
        command: &str,
        stack: &[String],
        expected: &[(Option<&str>, u32)],
    ) {
        self.request(command, json!({"threadId": thread}));
        let action = peer.actions.recv_timeout(TIMEOUT).unwrap();
        let expected_action = match command {
            "stepIn" => "StepIn",
            "stepOut" => "StepOut",
            _ => panic!("unsupported test step {command}"),
        };
        assert_eq!(action, expected_action);
        peer.stop(stack);
        assert_eq!(self.stopped_stack("step", expected), thread);
    }
}

impl Drop for Dap {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn module(kind_fields: &str, object: &str, property: &str, presentation: &str) -> String {
    format!("<moduleID>{kind_fields}<objectID>{object}</objectID><propertyID>{property}</propertyID></moduleID><presentation>{presentation}</presentation>")
}

fn frame(module: &str, line: u32) -> String {
    format!("<callStack>{module}<lineNo>{line}</lineNo></callStack>")
}

#[test]
fn continue_after_next_waits_for_the_dbgs_reply_without_resending() {
    let root = step_workspace();
    let peer = Peer::start("ManagedClient");
    let mut dap = Dap::open(root.path(), peer.address.port());
    let cfg = module("", PROBE, COMMON_ROLE, "UnVuKCk=");
    let source = Some("main:CommonModule.Probe");
    peer.stop(&[frame(&cfg, 4)]);
    let id = dap.stopped_stack("pause", &[(source, 4)]);
    dap.request("next", json!({"threadId": id}));
    assert_eq!(peer.actions.recv_timeout(TIMEOUT).unwrap(), "Step");
    peer.stop(&[frame(&cfg, 5)]);
    assert_eq!(dap.stopped_stack("step", &[(source, 5)]), id);

    let reply = dap.request("continue", json!({"threadId": id}));
    assert_eq!(reply["allThreadsContinued"], false);
    assert_eq!(peer.actions.recv_timeout(TIMEOUT).unwrap(), "Continue");
    let continued = dap.receive(|msg| msg["event"] == "continued");
    assert_eq!(continued["body"]["threadId"], id);
    peer.stop(&[frame(&cfg, 6)]);
    assert_eq!(dap.stopped_stack("pause", &[(source, 6)]), id);
    dap.request("disconnect", json!({}));
    assert!(peer.actions.try_recv().is_err());
}

#[test]
fn step_in_and_out_preserve_sources_across_module_boundaries() {
    let root = step_workspace();
    let peer = Peer::start("ManagedClient");
    let mut dap = Dap::open(root.path(), peer.address.port());
    // 1C 8.5.4.2028 sends a Base64-encoded presentation and omits type for the base configuration.
    // ОбщийМодуль.Probe.Модуль.Run()
    let cfg = module(
        "",
        PROBE,
        COMMON_ROLE,
        "0J7QsdGJ0LjQudCc0L7QtNGD0LvRjC5Qcm9iZS7QnNC+0LTRg9C70YwuUnVuKCk=",
    );
    // ProbeExtension ОбщийМодуль.Probe.Модуль.Entry()
    let ext = module(
        "<type>ExtensionModule</type><extensionName>ProbeExtension</extensionName>",
        PROBE,
        COMMON_ROLE,
        "UHJvYmVFeHRlbnNpb24g0J7QsdGJ0LjQudCc0L7QtNGD0LvRjC5Qcm9iZS7QnNC+0LTRg9C70YwuRW50cnkoKQ==",
    );
    // Обработка.Processor.МодульОбъекта.Entry()
    let processor = module(
        "",
        PROCESSOR,
        OBJECT_ROLE,
        "0J7QsdGA0LDQsdC+0YLQutCwLlByb2Nlc3Nvci7QnNC+0LTRg9C70YzQntCx0YrQtdC60YLQsC5FbnRyeSgp",
    );
    let hidden = module("", HIDDEN, COMMON_ROLE, "UGluZygp");
    // The external module deliberately collides with a saved configuration processor.
    let external = module(
        "<type>ExtMDModule</type><URL>file:///unsaved.epf</URL>",
        PROCESSOR,
        OBJECT_ROLE,
        "UGluZygp",
    );
    let external_url_only =
        "<moduleID><type>ExtMDModule</type><URL>file:///unsaved.epf</URL></moduleID><presentation>UGluZygp</presentation>";
    let incomplete = format!("<callStack><moduleID><type>ConfigModule</type><objectID>{PROBE}</objectID></moduleID><presentation>UGluZygp</presentation></callStack>");
    let base = Some("main:CommonModule.Probe");
    let overlay = Some("ext:CommonModule.Probe");
    let process = Some("main:DataProcessor.Processor.Module.Object");
    peer.stop(&[frame(&cfg, 4)]);
    let thread_id = dap.stopped_stack("pause", &[(base, 4)]);

    let cases = [
        (
            "stepIn",
            vec![frame(&cfg, 4), frame(&ext, 7)],
            vec![(overlay, 7), (base, 4)],
        ),
        ("stepOut", vec![frame(&cfg, 5)], vec![(base, 5)]),
        (
            "stepIn",
            vec![frame(&cfg, 5), frame(&processor, 8)],
            vec![(process, 8), (base, 5)],
        ),
        (
            "stepIn",
            vec![frame(&cfg, 5), frame(&processor, 8), frame(&cfg, 18)],
            vec![(base, 18), (process, 8), (base, 5)],
        ),
        (
            "stepOut",
            vec![frame(&cfg, 5), frame(&processor, 9)],
            vec![(process, 9), (base, 5)],
        ),
        ("stepOut", vec![frame(&cfg, 6)], vec![(base, 6)]),
        (
            "stepIn",
            vec![frame(&cfg, 6), frame(&external, 9)],
            vec![(None, 9), (base, 6)],
        ),
        ("stepOut", vec![frame(&cfg, 7)], vec![(base, 7)]),
        // A registered module with unavailable BSL can sit between two visible frames.
        (
            "stepIn",
            vec![frame(&cfg, 7), frame(&hidden, 10), frame(&processor, 11)],
            vec![(process, 11), (None, 10), (base, 7)],
        ),
        (
            "stepOut",
            vec![frame(&cfg, 7), frame(&hidden, 12)],
            vec![(None, 12), (base, 7)],
        ),
        ("stepOut", vec![frame(&cfg, 8)], vec![(base, 8)]),
        // Preserve a reported opaque frame, and a visible stack if the peer omits it entirely.
        (
            "stepIn",
            vec![frame(&cfg, 8), incomplete, frame(&processor, 13)],
            vec![(process, 13), (None, 0), (base, 8)],
        ),
        ("stepOut", vec![frame(&cfg, 9)], vec![(base, 9)]),
        (
            "stepIn",
            vec![frame(&cfg, 9), frame(external_url_only, 14)],
            vec![(None, 14), (base, 9)],
        ),
        ("stepOut", vec![frame(&cfg, 10)], vec![(base, 10)]),
    ];
    for (command, stack, expected) in cases {
        dap.step(&peer, thread_id, command, &stack, &expected);
    }
    dap.request("disconnect", json!({}));
}

#[test]
fn server_steps_from_a_loaded_external_processor_to_its_configuration_callback_and_back() {
    let root = step_workspace();
    let base = Some("main:CommonModule.Probe");
    let caller = module(
        "",
        PROBE,
        COMMON_ROLE,
        "0J7QsdGJ0LjQudCc0L7QtNGD0LvRjC5Qcm9iZS7QnNC+0LTRg9C70YwuUnVuKCk=",
    );
    let callback = module(
        "",
        PROBE,
        COMMON_ROLE,
        "0J7QsdGJ0LjQudCc0L7QtNGD0LvRjC5Qcm9iZS7QnNC+0LTRg9C70YwuTGVhZigp",
    );
    // The server connected the EPF from temporary storage and created its object.
    // Its runtime URL does not identify a file on the developer's machine.
    let external = module(
        "<type>ExtMDModule</type><URL>e1cib/tempstorage/test</URL>",
        "2df5362f-05be-5a3f-8bb8-c422d5b52470",
        OBJECT_ROLE,
        "0JLQvdC10YjQvdGP0Y/QntCx0YDQsNCx0L7RgtC60LAuU3ludGhldGljUHJvY2Vzc29yLtCc0L7QtNGD0LvRjNCe0LHRitC10LrRgtCwLkVudHJ5KCk=",
    );
    let external_path = "epf:ExternalDataProcessor.SyntheticProcessor.Module.Object";
    for source in [None, Some(external_path)] {
        if source.is_some() {
            let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/acceptance/workspace-external-alias/epf");
            let epf = root.path().join("epf");
            fs::create_dir_all(epf.join("source/Ext")).unwrap();
            fs::copy(fixture.join("source.xml"), epf.join("source.xml")).unwrap();
            fs::copy(
                fixture.join("source/Ext/ObjectModule.bsl"),
                epf.join("source/Ext/ObjectModule.bsl"),
            )
            .unwrap();
            fs::write(
                root.path().join("v8project.yaml"),
                format!("{MAIN}  - {{name: epf, type: EXTERNAL_DATA_PROCESSORS, path: epf}}\n"),
            )
            .unwrap();
        }
        let peer = Peer::start("ServerEmulation");
        let mut dap = Dap::open(root.path(), peer.address.port());
        peer.stop(&[frame(&caller, 11)]);
        let thread = dap.stopped_stack("pause", &[(base, 11)]);
        dap.step(
            &peer,
            thread,
            "stepIn",
            &[frame(&caller, 11), frame(&external, 2)],
            &[(source, 2), (base, 11)],
        );
        dap.step(
            &peer,
            thread,
            "stepIn",
            &[frame(&caller, 11), frame(&external, 2), frame(&callback, 2)],
            &[(base, 2), (source, 2), (base, 11)],
        );
        dap.step(
            &peer,
            thread,
            "stepOut",
            &[frame(&caller, 11), frame(&external, 2)],
            &[(source, 2), (base, 11)],
        );
        dap.step(
            &peer,
            thread,
            "stepOut",
            &[frame(&caller, 11)],
            &[(base, 11)],
        );
        dap.request("disconnect", json!({}));
    }
}

#[test]
fn restarted_managed_client_stops_on_its_own_thread_while_previous_target_lingers() {
    const OLD: &str = "00000000-0000-4000-8000-000000000041";

    fn target<'a>(reply: &'a Value, id: &str) -> &'a Value {
        reply["targets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == id)
            .unwrap()
    }

    let root = step_workspace();
    let targets = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let list = |ids: &[&str]| {
        let items: String = ids
            .iter()
            .map(|id| format!("<id><id>{id}</id><targetType>ManagedClient</targetType></id>"))
            .collect();
        *targets.lock().unwrap() = format!("<response>{items}</response>");
    };
    let snapshot = targets.clone();
    let peer = Peer::with_targets("ManagedClient", move || snapshot.lock().unwrap().clone());
    list(&[OLD]);
    let mut dap = Dap::open(root.path(), peer.address.port());
    let before = dap.request("unica/debugTargets", json!({}));
    let old = before["targets"][0]["threadId"].as_u64().unwrap();
    let notify = |id: &str, command: &str| {
        peer.events.send(format!("<response><result><cmdID>{command}</cmdID><targetID><id>{id}</id><targetType>ManagedClient</targetType></targetID></result></response>")).unwrap();
    };
    list(&[OLD, TARGET]);
    notify(TARGET, "targetStarted");
    let started = dap.receive(|msg| msg["event"] == "thread" && msg["body"]["reason"] == "started");
    let new = started["body"]["threadId"].as_u64().unwrap();
    assert_ne!(new, old);
    let both = dap.request("unica/debugTargets", json!({}));
    for (id, thread) in [(OLD, old), (TARGET, new)] {
        let item = target(&both, id);
        assert_eq!(item["connected"], true);
        assert_eq!(item["threadId"], thread);
    }

    let hidden = module("", HIDDEN, COMMON_ROLE, "UGluZygp");
    peer.stop(&[frame(&hidden, 7)]);
    assert_eq!(dap.stopped_stack("pause", &[(None, 7)]), new);
    dap.step(&peer, new, "stepIn", &[frame(&hidden, 8)], &[(None, 8)]);
    notify(OLD, "targetQuit");
    let exited = dap.receive(|msg| msg["event"] == "thread");
    assert_eq!(exited["body"], json!({"reason":"exited","threadId":old}));

    // Keep the stale server entry visible to isolate the effect of targetQuit.
    let after = dap.request("unica/debugTargets", json!({}));
    let previous = target(&after, OLD);
    assert_eq!(previous["connected"], false);
    assert!(previous.get("threadId").is_none());
    assert_eq!(target(&after, TARGET)["threadId"], new);
    assert_eq!(target(&after, TARGET)["connected"], true);
    let threads = dap.request("threads", json!({}));
    assert_eq!(threads["threads"].as_array().unwrap().len(), 1);
    assert_eq!(threads["threads"][0]["id"], new);
    let stack = dap.request("stackTrace", json!({"threadId":new}));
    assert_eq!(stack["stackFrames"][0]["line"], 8);
    dap.request("disconnect", json!({}));
}
