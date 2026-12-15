use super::frontend_process::*;
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

#[test]
#[ignore = "helper process: spawned by spawn_task_daemon with UNICA_TASK_RESTART_STATE; not a standalone test"]
fn task_restart_daemon_process_fixture() {
    let state = std::env::var_os("UNICA_TASK_RESTART_STATE")
        .expect("helper process: the parent test sets the daemon state");
    let control = std::env::var_os("UNICA_TASK_RESTART_CONTROL").unwrap();
    let identity = std::env::var("UNICA_TASK_RESTART_IDENTITY").unwrap();
    let idle_grace = std::env::var("UNICA_TASK_RESTART_IDLE_MS")
        .map(|ms| Duration::from_millis(ms.parse().unwrap()))
        .unwrap_or(Duration::from_secs(20));
    unica_daemon::frontend_restart_test_support::run_daemon(
        Path::new(&state),
        &identity,
        Path::new(&control),
        idle_grace,
    )
    .unwrap();
}

fn spawn_task_daemon(state: &Path, control: &Path) -> OwnedProcess {
    spawn_task_daemon_command(
        Command::new(std::env::current_exe().unwrap()),
        state,
        control,
        production_identity(),
    )
}

pub(super) fn spawn_task_daemon_command(
    mut command: Command,
    state: &Path,
    control: &Path,
    identity: &str,
) -> OwnedProcess {
    std::fs::create_dir_all(state).unwrap();
    let process = OwnedProcess(
        command
            .args([
                "--exact",
                "frontend_restart::task_restart_daemon_process_fixture",
                "--ignored",
                "--nocapture",
            ])
            .env("UNICA_TASK_RESTART_STATE", state)
            .env("UNICA_TASK_RESTART_CONTROL", control)
            .env("UNICA_TASK_RESTART_IDENTITY", identity)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    wait_until(
        Duration::from_secs(10),
        || {
            std::fs::read(endpoint_path(state, identity))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .is_some_and(|record| record["pid"] == process.0.id())
        },
        "Task fixture daemon endpoint",
    );
    process
}

#[test]
fn same_stdio_frontend_recovers_durable_task_without_reexecution() {
    let root = tempfile::tempdir().unwrap();
    let physical = std::fs::canonicalize(root.path()).unwrap();
    let state = physical.join("state");
    let workspace = make_stdio_workspace(&physical);
    std::fs::write(workspace.join("src/Configuration.xml"), r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration><Properties><Name>Store</Name></Properties><ChildObjects/></Configuration></MetaDataObject>"#).unwrap();
    let mut initial = spawn_task_daemon(&state, &physical);
    let mut frontend = StdioFrontend::spawn(&state, &workspace);
    let initial_response = frontend.request(2, "tools/call", serde_json::json!({
        "name": "unica.view", "arguments": {"at": "main:Configuration"},
        "_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {}}
    }));
    let task_id = initial_response["result"]["structuredContent"]["data"]["task"]["taskId"]
        .as_str()
        .unwrap_or_else(|| panic!("durable Task receipt: {initial_response}"))
        .to_owned();
    wait_until(
        Duration::from_secs(5),
        || std::fs::read_to_string(physical.join("executions")).unwrap_or_default() == "execute\n",
        "provider execution begun",
    );
    initial.stop();
    let mut successor = spawn_task_daemon(&state, &physical);
    for (id, name) in [
        (3, "unica.task.get"),
        (4, "unica.task.result"),
        (5, "unica.task.cancel"),
    ] {
        if id > 3 {
            successor.stop();
            successor = spawn_task_daemon(&state, &physical);
        }
        let response = frontend.request(id, "tools/call", serde_json::json!({
            "name": name, "arguments": {"taskId": task_id},
            "_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {}}
        }));
        assert!(response.get("result").is_some(), "{name}: {response}");
        let result = &response["result"]["structuredContent"];
        assert_eq!(
            result["data"]["task"]["taskId"], task_id,
            "{name}: {response}"
        );
        assert_eq!(
            result["data"]["task"]["status"], "failed",
            "{name}: {response}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(physical.join("executions")).unwrap(),
        "execute\n",
        "recovery and Task APIs must not repeat the provider"
    );
}

/// rule: CTR.WIRE.COMPATIBILITY-TASK-TOOLS
/// rule: INV.RUNTIME.DAEMON-STATE-COLLECTION
#[test]
fn compatibility_completed_task_survives_daemon_process_restart() {
    let root = tempfile::tempdir().unwrap();
    let physical = std::fs::canonicalize(root.path()).unwrap();
    let state = physical.join("state");
    let workspace = make_stdio_workspace(&physical);
    std::fs::write(workspace.join("src/Configuration.xml"), r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration><Properties><Name>Store</Name></Properties><ChildObjects/></Configuration></MetaDataObject>"#).unwrap();
    let mut initial = spawn_task_daemon(&state, &physical);
    let mut frontend = StdioFrontend::spawn(&state, &workspace);
    let response = frontend.request(2, "tools/call", serde_json::json!({
        "name": "unica.view", "arguments": {"at": "main:Configuration"},
        "_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {}}
    }));
    let task_id = response["result"]["structuredContent"]["data"]["task"]["taskId"]
        .as_str()
        .unwrap_or_else(|| panic!("durable Task receipt: {response}"))
        .to_owned();
    wait_until(
        Duration::from_secs(5),
        || std::fs::read_to_string(physical.join("executions")).unwrap_or_default() == "execute\n",
        "provider execution begun",
    );
    std::fs::write(physical.join("release"), "release").unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let before_get = loop {
        let observed = frontend.request(3, "tools/call", serde_json::json!({
            "name": "unica.task.get", "arguments": {"taskId": task_id},
            "_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {}}
        }));
        if observed["result"]["structuredContent"]["data"]["task"]["status"] == "completed" {
            break observed;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Task did not complete: {observed}"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let before_result = frontend.request(4, "tools/call", serde_json::json!({
        "name": "unica.task.result", "arguments": {"taskId": task_id},
        "_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {}}
    }));
    assert_eq!(
        before_result["result"]["structuredContent"]["summary"],
        "provider completed"
    );

    frontend.process.stop();
    initial.stop();
    // An upgraded build's background collection runs before the original
    // owner reopens the durable result; the providers below still execute once.
    let collector = unica_daemon_protocol::identity::CoreIdentity::abi_v5();
    assert_ne!(collector.as_str(), production_identity());
    let now = std::time::SystemTime::now() + Duration::from_secs(8 * 24 * 60 * 60);
    assert!(
        unica_daemon::interfaces::daemon::collect_stale_daemon_states_at(&state, &collector, now)
            .unwrap()
            .is_empty()
    );
    let _successor = spawn_task_daemon(&state, &physical);
    let mut frontend = StdioFrontend::spawn(&state, &workspace);
    let after_get = frontend.request(5, "tools/call", serde_json::json!({
        "name": "unica.task.get", "arguments": {"taskId": task_id},
        "_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {}}
    }));
    let after_result = frontend.request(6, "tools/call", serde_json::json!({
        "name": "unica.task.result", "arguments": {"taskId": task_id},
        "_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {}}
    }));
    assert_eq!(
        after_get["result"], before_get["result"],
        "Task state changed after restart: {after_get}"
    );
    assert_eq!(
        serde_json::to_vec(&after_result["result"]).unwrap(),
        serde_json::to_vec(&before_result["result"]).unwrap(),
        "Task result changed after restart: {after_result}"
    );
    assert_eq!(
        std::fs::read_to_string(physical.join("executions")).unwrap(),
        "execute\n"
    );
}

#[test]
fn same_native_stdio_frontend_observes_uncertain_task_without_reexecution() {
    native_restart_case(false);
}

#[test]
fn same_native_stdio_frontend_preserves_completed_task_result_after_restart() {
    native_restart_case(true);
}

fn native_restart_case(complete_before_crash: bool) {
    let root = tempfile::tempdir().unwrap();
    let physical = std::fs::canonicalize(root.path()).unwrap();
    let state = physical.join("state");
    let workspace = make_stdio_workspace(&physical);
    std::fs::write(workspace.join("src/Configuration.xml"), r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration><Properties><Name>Store</Name></Properties><ChildObjects/></Configuration></MetaDataObject>"#).unwrap();
    let mut initial = spawn_task_daemon(&state, &physical);
    let mut frontend = StdioFrontend::spawn_native(&state, &workspace);
    let response = frontend.request(
        2,
        "tools/call",
        serde_json::json!({
            "name": "unica.view", "arguments": {"at": "main:Configuration"}
        }),
    );
    assert_eq!(response["result"]["resultType"], "task", "{response}");
    let task_id = response["result"]["taskId"].as_str().unwrap().to_owned();
    wait_until(
        Duration::from_secs(5),
        || std::fs::read_to_string(physical.join("executions")).unwrap_or_default() == "execute\n",
        "native provider begun",
    );
    let mut completed = None;
    if complete_before_crash {
        std::fs::write(physical.join("release"), "release").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let observed = frontend.request(3, "tasks/get", serde_json::json!({"taskId": task_id}));
            if observed["result"]["status"] == "completed" {
                assert_eq!(
                    observed["result"]["result"]["structuredContent"]["summary"],
                    "provider completed",
                    "{observed}"
                );
                completed = Some(observed["result"].clone());
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "provider did not commit terminal result: {observed}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    initial.stop();
    let mut successor = spawn_task_daemon(&state, &physical);
    let observed = frontend.request(4, "tasks/get", serde_json::json!({"taskId": task_id}));
    assert_eq!(observed["result"]["taskId"], task_id, "{observed}");
    if let Some(completed) = completed {
        assert_eq!(
            observed["result"], completed,
            "committed result and Task metadata must survive restart"
        );
    } else {
        assert_eq!(observed["result"]["status"], "failed", "{observed}");
        assert_eq!(
            observed["result"]["error"]["data"]["code"], "outcome_uncertain",
            "{observed}"
        );
    }
    successor.stop();
    let _successor = spawn_task_daemon(&state, &physical);
    let cancelled = frontend.request(5, "tasks/cancel", serde_json::json!({"taskId": task_id}));
    assert!(cancelled.get("result").is_some(), "{cancelled}");
    let after_cancel = frontend.request(6, "tasks/get", serde_json::json!({"taskId": task_id}));
    assert_eq!(
        after_cancel["result"], observed["result"],
        "cancel cannot rewrite a recovered terminal"
    );
    assert_eq!(
        std::fs::read_to_string(physical.join("executions")).unwrap(),
        "execute\n",
        "Task APIs and recovery must not execute the provider again"
    );
    frontend.check(7);
}
