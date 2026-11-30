use super::frontend_process::{
    endpoint_path, make_stdio_workspace, product_command, spawn_owned_daemon_command, wait_until,
    OwnedProcess, StdioFrontend,
};
use super::frontend_restart::spawn_task_daemon_command;
use serde_json::{json, Value};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use unica_artifact_delivery::HostTarget;
use unica_daemon_protocol::client_v5::V5DaemonProcessOwner;
use unica_daemon_protocol::identity::{CoreIdentity, DaemonStateDirectory};
use unica_daemon_protocol::protocol_v5::{
    parse_v5_endpoint_record, V5InvocationRequest, V5ServerResponse,
};
use unica_daemon_protocol::retained_archive::{
    official_predecessor_for_test, publish_predecessor_for_test,
};
use unica_execution::receipt_ledger::V5ToolIdentity;
use unica_execution::receipt_runtime::response::V5InvocationResponse;
use unica_workspace::state_fs::{self, FileIdentity, StateDirectory};

fn isolated_product(home: &Path) -> Command {
    let mut command = product_command();
    command
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("UNICA_ARTIFACT_CACHE", home.join("artifacts"))
        .env("UNICA_RUNTIME_CACHE_DIR", home.join("runtimes"))
        .env("UNICA_ERROR_REPORTING", "0")
        .env_remove("UNICA_RUNTIME_MANIFEST")
        .env_remove("UNICA_HOST_CONTEXT_REQUIRED");
    command
}

struct OriginFixture {
    provider: StateDirectory,
    name: OsString,
    id: FileIdentity,
}

impl Drop for OriginFixture {
    fn drop(&mut self) {
        state_fs::restore_windows_history_fixture(&self.provider, &self.name, self.id)
            .expect("restore only the isolated legacy fixture after the daemon exits");
    }
}

fn previous_result(
    state: &Path,
    control: &Path,
    workspace: &Path,
    core: &CoreIdentity,
) -> (uuid::Uuid, Value) {
    fs::create_dir(control).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.env("UNICA_TASK_RESTART_IDLE_MS", "1000");
    let mut previous = spawn_task_daemon_command(command, state, control, core.as_str());
    let record =
        parse_v5_endpoint_record(&fs::read(endpoint_path(state, core.as_str())).unwrap()).unwrap();
    let mut owner =
        V5DaemonProcessOwner::connect_before(record, Instant::now() + Duration::from_secs(5))
            .unwrap();
    let legacy = DaemonStateDirectory::open(state, core).unwrap();
    drop(legacy.try_spawn_lock().unwrap().unwrap());
    drop(legacy);
    let task = uuid::Uuid::new_v4();
    let task_id = task.to_string().parse().unwrap();
    let request = V5InvocationRequest::new(
        uuid::Uuid::new_v4().to_string().parse().unwrap(),
        task_id,
        V5ToolIdentity::View,
        json!({"at":"main:Configuration"})
            .as_object()
            .unwrap()
            .clone(),
        unica_bootstrap::ResolvedWorkspace::launch_cwd(workspace.to_str().unwrap()),
        7000,
    )
    .unwrap();
    let V5ServerResponse::Invocation {
        outcome: V5InvocationResponse::Task { snapshot },
    } = owner.submit_invocation(request).unwrap()
    else {
        panic!("old daemon did not hand off a durable Task");
    };
    assert_eq!(snapshot.task_id(), task_id);
    fs::write(control.join("release"), b"done").unwrap();
    let result = owner
        .wait_task_before(task_id, 5000, Instant::now() + Duration::from_secs(6))
        .unwrap();
    let result = serde_json::to_value(result.completed_result().unwrap()).unwrap();
    drop(owner);
    wait_until(
        Duration::from_secs(10),
        || previous.0.try_wait().unwrap().is_some(),
        "old process idle exit",
    );
    assert!(previous.0.wait().unwrap().success());
    (task, result)
}

fn read_task(mcp: &mut StdioFrontend, id: u64, task: uuid::Uuid) -> Value {
    mcp.request(
        id,
        "tools/call",
        json!({
            "name":"unica.task.result",
            "arguments":{"taskId":task,"waitMs":7000},
            "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
                     "io.modelcontextprotocol/clientCapabilities":{}}
        }),
    )
}

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[test]
fn a_busy_stage_does_not_hide_a_later_windows_task_or_repeat_a_stored_execution() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path().canonicalize().unwrap();
    let root = StateDirectory::open(&home).unwrap();
    let dot_unica = state_fs::create_history_directory(&root, OsStr::new(".unica")).unwrap();
    let provider =
        state_fs::create_history_directory(&dot_unica, OsStr::new("provider-state")).unwrap();
    let vault_path = dot_unica.path().join("retained-history-v5");
    let vault = format!(
        "{:032x}",
        u128::from_be_bytes(provider.identity().stable_bytes())
    );
    let vault = vault_path.join(vault);
    let workspace = make_stdio_workspace(&home);
    fs::write(
        workspace.join("src/Configuration.xml"),
        r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration><Properties><Name>Store</Name></Properties><ChildObjects/></Configuration></MetaDataObject>"#,
    ).unwrap();
    let origin = official_predecessor_for_test(HostTarget::WinX64, false).unwrap();
    let first_control = home.join("first-provider");
    let first = previous_result(provider.path(), &first_control, &workspace, &origin);
    let name = OsString::from(format!("daemon-p5-{origin}"));
    let held = provider.retain_directory_child(&name).unwrap();
    let fixture = OriginFixture {
        provider: provider.clone(),
        name,
        id: held.identity(),
    };

    // This open predates the successor's attempt. All five old locks are
    // free, so the copy is prepared, but the final exclusive open must fail.
    let busy = publish_predecessor_for_test(
        provider.path(),
        &vault_path,
        &origin,
        Instant::now() + Duration::from_secs(15),
        unica_daemon::frontend_restart_test_support::has_recognized_snapshot,
    )
    .unwrap_err();
    assert_eq!(busy.kind(), std::io::ErrorKind::WouldBlock, "{busy}");
    let intent = vault.join(format!("origin-{origin}.json"));
    let generation = |path: &Path| -> String {
        serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap()["generation"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let first_generation = generation(&intent);
    let first_copy = vault.join(format!("archive-{first_generation}"));
    assert!(first_copy.join("windows-seal-v1.json").is_file());
    assert!(!vault.join("index-v1.json").exists());
    assert_eq!(
        state_fs::observe_windows_history_origin(&provider, &fixture.name).unwrap(),
        (fixture.id, false)
    );
    drop(held);

    // The old build is still admitted and persists a second outcome.
    let second_control = home.join("second-provider");
    let second = previous_result(provider.path(), &second_control, &workspace, &origin);
    assert_ne!(first.0, second.0);

    let own = isolated_product(&home)
        .arg("--print-core-identity")
        .output()
        .unwrap();
    assert!(
        own.status.success(),
        "{}",
        String::from_utf8_lossy(&own.stderr)
    );
    let own = std::str::from_utf8(&own.stdout).unwrap().trim();
    assert_ne!(own, origin.as_str());
    let _daemon: OwnedProcess =
        spawn_owned_daemon_command(isolated_product(&home), provider.path(), own, 20_000);
    let mut reader =
        StdioFrontend::spawn_command(isolated_product(&home), provider.path(), &workspace, false);
    let before = [first, second];
    for (index, (task, result)) in before.iter().enumerate() {
        let after = read_task(&mut reader, (index + 2) as u64, *task);
        assert_eq!(after["result"]["structuredContent"], *result, "{after}");
    }
    assert_ne!(generation(&intent), first_generation);
    assert!(vault.join("index-v1.json").is_file());
    assert_eq!(
        state_fs::observe_windows_history_origin(&provider, &fixture.name).unwrap(),
        (fixture.id, true)
    );
    assert!(DaemonStateDirectory::open(provider.path(), &origin).is_err());
    let source = provider.path().join(&fixture.name);
    let target = provider.path().join("unexpected-trash");
    let move_error = state_fs::rename_state_no_replace(&source, &target).unwrap_err();
    assert_eq!(move_error.raw_os_error(), Some(5));
    assert!(!target.exists());
    for folder in [first_control, second_control] {
        assert_eq!(
            fs::read_to_string(folder.join("executions")).unwrap(),
            "execute\n"
        );
    }
}
