//! The old daemon and its peer each install the same immutable build identity.
//! The parent can therefore exercise multiple origins even under ordinary cargo test.
use super::{
    endpoint_path, spawn_task_daemon_command, wait_until, CoreIdentity, OwnedProcess, Package,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use unica_daemon_protocol::client_v5::V5DaemonProcessOwner;
use unica_daemon_protocol::protocol_v5::{
    parse_v5_endpoint_record, V5InvocationRequest, V5ServerResponse,
};
use unica_execution::receipt_ledger::V5ToolIdentity;
use unica_execution::receipt_runtime::response::V5InvocationResponse;
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
struct Tasks {
    state: PathBuf,
    control: PathBuf,
    workspace: PathBuf,
    origin: CoreIdentity,
    daemon_pid: u32,
    ids: Vec<Uuid>,
}

pub(super) struct FixtureOwner {
    process: OwnedProcess,
    channel: UnixStream,
    pub(super) results: BTreeMap<Uuid, Value>,
}

impl FixtureOwner {
    pub(super) fn ping(&mut self) {
        self.channel.write_all(b"?").unwrap();
        let mut response = [0; 1];
        self.channel.read_exact(&mut response).unwrap();
        assert_eq!(&response, b"!");
    }

    pub(super) fn release(mut self) {
        self.channel.shutdown(Shutdown::Write).unwrap();
        wait_until(
            Duration::from_secs(5),
            || self.process.0.try_wait().unwrap().is_some(),
            "origin peer exited",
        );
        assert!(self.process.0.wait().unwrap().success());
    }
}

pub(super) fn start_history_fixture(
    current: &Package,
    state: &Path,
    control: &Path,
    workspace: &Path,
    origin: &CoreIdentity,
    tasks: &[Uuid],
) -> (OwnedProcess, FixtureOwner) {
    let test = std::env::current_exe().unwrap();
    let (mut channel, peer) = UnixStream::pair().unwrap();
    channel
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let process = OwnedProcess(
        current
            .command(&test, None)
            .args([
                "--exact",
                "retained_upgrade::peer::origin_peer_process_fixture",
                "--ignored",
            ])
            .stdin(Stdio::from(OwnedFd::from(peer)))
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    // The peer is running before the short idle timer on the old daemon begins.
    let mut ready = [0; 1];
    channel.read_exact(&mut ready).unwrap();
    assert_eq!(&ready, b"+");
    let mut command = current.command(&test, None);
    command.env("UNICA_TASK_RESTART_IDLE_MS", "1000");
    let daemon = spawn_task_daemon_command(command, state, control, origin.as_str());
    let request = Tasks {
        state: state.to_owned(),
        control: control.to_owned(),
        workspace: workspace.to_owned(),
        origin: origin.clone(),
        daemon_pid: daemon.0.id(),
        ids: tasks.to_vec(),
    };
    writeln!(channel, "{}", serde_json::to_string(&request).unwrap()).unwrap();
    let mut terminal = String::new();
    BufReader::new(&channel).read_line(&mut terminal).unwrap();
    let results = serde_json::from_str(&terminal).unwrap();
    (
        daemon,
        FixtureOwner {
            process,
            channel,
            results,
        },
    )
}

#[test]
#[ignore = "helper process: spawned with a private socket by the retained upgrade tests"]
fn origin_peer_process_fixture() {
    // Standard input carries the private socket pair. Libtest is free to use stdout.
    let mut channel = UnixStream::from(std::io::stdin().as_fd().try_clone_to_owned().unwrap());
    channel.write_all(b"+").unwrap();
    let mut line = String::new();
    BufReader::new(&channel).read_line(&mut line).unwrap();
    let tasks: Tasks = serde_json::from_str(&line).unwrap();
    let origin = CoreIdentity::install(tasks.origin).unwrap();
    let record =
        parse_v5_endpoint_record(&fs::read(endpoint_path(&tasks.state, origin.as_str())).unwrap())
            .unwrap();
    assert_eq!(record.pid(), tasks.daemon_pid);
    let mut owner =
        V5DaemonProcessOwner::connect_before(record, Instant::now() + Duration::from_secs(5))
            .unwrap();
    let mut results = BTreeMap::new();
    for task in tasks.ids {
        submit_fixture_task(&mut owner, &tasks.workspace, task);
        let release = tasks.control.join("release");
        fs::write(&release, b"done").unwrap();
        let terminal = fixture_result(&mut owner, task);
        fs::remove_file(release).unwrap();
        assert!(results.insert(task, terminal).is_none());
    }
    writeln!(channel, "{}", serde_json::to_string(&results).unwrap()).unwrap();
    let mut command = [0; 1];
    while channel.read(&mut command).unwrap() != 0 {
        assert_eq!(&command, b"?");
        owner.ping().unwrap();
        channel.write_all(b"!").unwrap();
    }
}

fn submit_fixture_task(owner: &mut V5DaemonProcessOwner, workspace: &Path, task: uuid::Uuid) {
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
        panic!("previous daemon did not hand off a durable Task")
    };
    assert_eq!(snapshot.task_id(), task_id);
}

fn fixture_result(owner: &mut V5DaemonProcessOwner, task: uuid::Uuid) -> Value {
    let snapshot = owner
        .wait_task_before(
            task.to_string().parse().unwrap(),
            5000,
            Instant::now() + Duration::from_secs(6),
        )
        .unwrap();
    serde_json::to_value(snapshot.completed_result().unwrap()).unwrap()
}
