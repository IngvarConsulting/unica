#![cfg(windows)]

use super::frontend_process::{product_command, production_identity, wait_until, OwnedProcess};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use unica_analysis_services::test_support::spawn_workspace_child;
use unica_analysis_services::WorkspaceServiceRecord;
use unica_process::{test_support::wait_for_process_exit, ProcessLog};

const LIMIT: Duration = Duration::from_secs(10);

fn request(record: &WorkspaceServiceRecord, kind: &str) -> TcpStream {
    let mut socket =
        TcpStream::connect_timeout(&([127, 0, 0, 1], record.port).into(), LIMIT).unwrap();
    socket.set_read_timeout(Some(LIMIT)).unwrap();
    socket.set_write_timeout(Some(LIMIT)).unwrap();
    serde_json::to_writer(
        &mut socket,
        &serde_json::json!({
            "token": record.token, "kind": {"type": kind}
        }),
    )
    .unwrap();
    socket
}

fn finish(mut socket: TcpStream) {
    socket.write_all(b"\n").unwrap();
    let mut response = String::new();
    BufReader::new(socket).read_line(&mut response).unwrap();
    let response: serde_json::Value = serde_json::from_str(&response).unwrap();
    assert_eq!(response["ok"], true, "{response}");
}

fn record_path(root: &Path) -> PathBuf {
    root.join("services").join("fixture").join("service.json")
}

#[test]
#[ignore = "helper process: launches the workspace service"]
fn workspace_launcher() {
    let root = PathBuf::from(std::env::var_os("UNICA_FIXTURE_ROOT").unwrap());
    let ready = std::env::var_os("UNICA_FIXTURE_HANDOFF").is_some();
    let record = record_path(&root);
    let mut command = product_command();
    command
        .current_dir(&root)
        .arg("--workspace-service")
        .arg("--workspace-root")
        .arg(&root)
        .arg("--source-root")
        .arg(root.join("src"))
        .arg("--core-identity")
        .arg(production_identity())
        .arg("--service-dir")
        .arg(record.parent().unwrap())
        .args([
            "--token",
            "fixture",
            "--idle-secs",
            if ready { "2" } else { "30" },
        ]);
    let mut child = spawn_workspace_child(
        command,
        ProcessLog::create(&root.join("stdout")).unwrap(),
        ProcessLog::create(&root.join("stderr")).unwrap(),
        Instant::now() + LIMIT,
    )
    .unwrap();
    wait_until(
        LIMIT,
        || record.is_file() || child.try_wait_status().unwrap().is_some(),
        "service record",
    );
    let published: WorkspaceServiceRecord =
        serde_json::from_slice(&fs::read(record).unwrap()).unwrap();
    assert_eq!(published.pid, child.id());
    finish(request(&published, "ping"));
    if ready {
        child.detach_before(Instant::now() + LIMIT).unwrap();
    }
    fs::write(root.join("launcher-ready"), []).unwrap();
    // EOF models an orderly client exit. TerminateProcess bypasses this return and Drop.
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).unwrap();
}

fn check_exit(handoff: bool, crash: bool) {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("src")).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "workspace_service_lifetime::workspace_launcher",
            "--ignored",
            "--nocapture",
        ])
        .env("UNICA_FIXTURE_ROOT", root.path())
        .env_remove("UNICA_FIXTURE_HANDOFF")
        .stdin(Stdio::piped());
    if handoff {
        command.env("UNICA_FIXTURE_HANDOFF", "1");
    }
    let mut owner = OwnedProcess(command.spawn().unwrap());
    wait_until(
        LIMIT,
        || root.path().join("launcher-ready").exists() || owner.0.try_wait().unwrap().is_some(),
        "launcher handoff",
    );
    assert!(
        root.path().join("launcher-ready").exists(),
        "{}",
        fs::read_to_string(root.path().join("stderr")).unwrap_or_default()
    );
    let path = record_path(root.path());
    let record: WorkspaceServiceRecord = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    // Begin a request on a separate connection and complete it after the launcher exits.
    let second = handoff.then(|| request(&record, "refresh-diagnostic-model"));
    if crash {
        owner.stop();
    } else {
        drop(owner.0.stdin.take());
        wait_until(
            LIMIT,
            || owner.0.try_wait().unwrap().is_some(),
            "clean launcher exit",
        );
        assert!(owner.0.wait().unwrap().success());
    }
    if let Some(second) = second {
        finish(second);
        assert!(
            wait_for_process_exit(record.pid, LIMIT),
            "shared service stayed alive after idling"
        );
        assert!(!path.exists(), "idle service left its record");
    } else if !wait_for_process_exit(record.pid, Duration::from_secs(2)) {
        // Dispose of the exact fixture even when running against the broken launcher.
        finish(request(&record, "shutdown"));
        assert!(wait_for_process_exit(record.pid, LIMIT));
        panic!("pending service survived the launcher");
    }
}

/// rule: INV.PLATFORM.PROCESS-TREE-LIFECYCLE
#[test]
fn pending_workspace_service_exits_with_crashed_launcher() {
    check_exit(false, true);
}

/// rule: INV.PLATFORM.PROCESS-TREE-LIFECYCLE
#[test]
fn pending_workspace_service_exits_with_normal_launcher() {
    check_exit(false, false);
}

/// rule: INV.RUNTIME.SERVICE-LIFETIME
#[test]
fn second_client_finishes_after_launcher_crashes() {
    check_exit(true, true);
}

/// rule: INV.RUNTIME.SERVICE-LIFETIME
#[test]
fn second_client_finishes_after_launcher_exits_normally() {
    check_exit(true, false);
}
