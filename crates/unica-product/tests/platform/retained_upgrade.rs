#![cfg(unix)]

use super::frontend_process::{
    endpoint_path, make_stdio_workspace, product_command, spawn_owned_daemon_command, wait_until,
    OwnedProcess, StdioFrontend,
};
use super::frontend_restart::spawn_task_daemon_command;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use unica_artifact_delivery::{extract_verified_tar_gz, sha256_file, HostTarget, RuntimeManifest};
use unica_daemon_protocol::client_v5::V5DaemonProcessOwner;
use unica_daemon_protocol::identity::CoreIdentity;
use unica_daemon_protocol::protocol_v5::{
    parse_v5_endpoint_record, V5InvocationRequest, V5ServerResponse,
};
use unica_daemon_protocol::retained_archive::{
    official_predecessor_for_test, publish_predecessor_for_test,
};
use unica_execution::receipt_ledger::V5ToolIdentity;
use unica_execution::receipt_runtime::response::V5InvocationResponse;
use unica_workspace::state_fs::{
    create_state_directory_child, open_state_directory_nofollow, StateDirectory,
};

struct Package {
    core: PathBuf,
    manifest: Option<PathBuf>,
    home: PathBuf,
}

impl Package {
    fn direct(home: &Path) -> Self {
        Self {
            core: Path::new(product_command().get_program())
                .canonicalize()
                .unwrap(),
            manifest: None,
            home: home.to_owned(),
        }
    }

    // Both deliveries carry the actual test-built executable. Different release
    // bytes in their native archives give them genuine packaged CoreIdentity values.
    fn install(home: &Path, version: &str) -> Self {
        let host = HostTarget::current().unwrap();
        let target = host.as_str();
        let entry = format!("bin/{target}/{}", host.executable_name());
        let root = home.join(version);
        let stage = root.join("stage");
        let staged_core = stage.join(&entry);
        fs::create_dir_all(staged_core.parent().unwrap()).unwrap();
        let command = product_command();
        let built = Path::new(command.get_program());
        if fs::hard_link(built, &staged_core).is_err() {
            fs::copy(built, &staged_core).unwrap();
        }
        fs::write(stage.join("version"), version).unwrap();
        let asset = format!("unica-runtime-{target}.tar.gz");
        let archive = root.join(&asset);
        assert!(Command::new("tar")
            .current_dir(&stage)
            .env("COPYFILE_DISABLE", "1")
            .args(["--format=ustar", "-czf"])
            .arg(&archive)
            .args([entry.as_str(), "version"])
            .status()
            .unwrap()
            .success());
        let manifest_path = root.join("runtime-manifest.json");
        let manifest = json!({
            "schemaVersion": 2, "pluginVersion": version,
            "source": {"repository": "https://github.com/IngvarConsulting/unica", "commit": "workspace"},
            "release": {"repository": "https://github.com/IngvarConsulting/unica", "tag": format!("v{version}")},
            "artifacts": {"unica": {"version": version, "role": "core","targets": {(target): {
                "asset": {"name": asset, "url": format!("https://github.com/IngvarConsulting/unica/releases/download/v{version}/{asset}"),
                    "mediaType":"application/gzip", "sha256":sha256_file(&archive).unwrap()},
                "entrypoint": entry, "files":[
                    {"path":entry,"sha256":sha256_file(built).unwrap(),"executable":true},
                    {"path":"version","sha256":sha256_file(&stage.join("version")).unwrap()}
                ]
            }}}}
        });
        fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        let manifest = RuntimeManifest::load(&manifest_path).unwrap();
        let artifact = manifest.target(host).unwrap();
        let installed = root.join("installed");
        assert_eq!(sha256_file(&archive).unwrap(), artifact.asset.sha256);
        extract_verified_tar_gz(&archive, &installed, &artifact.files).unwrap();
        fs::remove_file(&archive).unwrap();
        fs::remove_file(staged_core).unwrap();
        Self {
            core: installed.join(entry),
            manifest: Some(manifest_path),
            home: home.to_owned(),
        }
    }

    fn command(&self, program: &Path, workspace: Option<&Path>) -> Command {
        let mut command = Command::new(program);
        if let Some(path) = &self.manifest {
            command.env("UNICA_RUNTIME_MANIFEST", path);
        } else {
            command.env_remove("UNICA_RUNTIME_MANIFEST");
        }
        command
            .env("HOME", &self.home)
            .env("TMPDIR", &self.home)
            .env("UNICA_ARTIFACT_CACHE", self.home.join("artifacts"))
            .env("UNICA_RUNTIME_CACHE_DIR", self.home.join("runtimes"))
            .env_remove("UNICA_HOST_CONTEXT_REQUIRED");
        let contract: Value = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/mcp/host-workspace-context.json"
        ))
        .unwrap();
        let host_variables = contract["projectEnvironment"].as_array().unwrap();
        for name in host_variables {
            command.env_remove(name.as_str().unwrap());
        }
        if let Some(workspace) = workspace {
            command.env(host_variables[0].as_str().unwrap(), workspace);
        }
        command
    }

    fn identity(&self) -> CoreIdentity {
        let result = self
            .command(&self.core, None)
            .arg("--print-core-identity")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        std::str::from_utf8(&result.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    fn frontend(&self, state: &Path, workspace: &Path) -> StdioFrontend {
        StdioFrontend::spawn_command(
            self.command(&self.core, Some(workspace)),
            state,
            workspace,
            false,
        )
    }
}

fn tool_params(name: &str, arguments: Value) -> Value {
    json!({
        "name":name, "arguments":arguments,
        "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}
    })
}

fn call(frontend: &mut StdioFrontend, id: u64, name: &str, arguments: Value) -> Value {
    let reply = frontend.request(id, "tools/call", tool_params(name, arguments));
    reply
        .get("result")
        .unwrap_or_else(|| panic!("{name}: {reply}"))
        .clone()
}

fn assert_refusal(result: &Value, code: &str, detail: Option<&str>) {
    assert_eq!(result["isError"], true, "{result}");
    let body = &result["structuredContent"];
    assert_eq!(body["ok"], false, "{result}");
    let diagnostic = &body["diagnostics"][0];
    assert_eq!(diagnostic["code"], code, "{result}");
    assert_eq!(diagnostic["detailCode"].as_str(), detail, "{result}");
    assert!(
        !result.to_string().contains("provider completed"),
        "{result}"
    );
}

fn archive_bytes(directory: &Path) -> BTreeMap<PathBuf, String> {
    let mut files = BTreeMap::new();
    let mut pending = vec![directory.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                pending.push(entry.path());
            } else {
                assert!(kind.is_file());
                files.insert(entry.path(), sha256_file(&entry.path()).unwrap());
            }
        }
    }
    files
}

fn configuration_workspace(home: &Path) -> PathBuf {
    let workspace = make_stdio_workspace(home);
    fs::write(workspace.join("src/Configuration.xml"), r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration><Properties><Name>Store</Name></Properties><ChildObjects/></Configuration></MetaDataObject>"#).unwrap();
    workspace
}

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[test]
fn updated_frontend_reads_the_previous_builds_terminal_result_in_its_original_workspace() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let owner = open_state_directory_nofollow(&home).unwrap();
    let unica = create_state_directory_child(&owner, OsStr::new(".unica")).unwrap();
    drop(create_state_directory_child(&unica, OsStr::new("provider-state")).unwrap());
    drop(create_state_directory_child(&unica, OsStr::new("retained-history-v5")).unwrap());
    let state = home.join(".unica/provider-state");
    let vault = home.join(".unica/retained-history-v5");
    let workspace = configuration_workspace(&home);

    let previous = Package::install(&home, "0.0.1");
    let origin = previous.identity();
    let mut daemon = spawn_task_daemon_command(
        previous.command(&std::env::current_exe().unwrap(), None),
        &state,
        &home,
        origin.as_str(),
    );
    let mut frontend = previous.frontend(&state, &workspace);
    let receipt = call(
        &mut frontend,
        2,
        "unica.view",
        json!({"at":"main:Configuration"}),
    );
    let task = receipt["structuredContent"]["data"]["task"]["taskId"]
        .as_str()
        .unwrap_or_else(|| panic!("durable Task receipt: {receipt}"))
        .to_owned();
    let args = json!({"taskId":task});
    let executions = home.join("executions");
    wait_until(
        Duration::from_secs(5),
        || fs::read_to_string(&executions).unwrap_or_default() == "execute\n",
        "single provider execution",
    );
    fs::write(home.join("release"), b"done").unwrap();
    wait_until(
        Duration::from_secs(5),
        || {
            call(&mut frontend, 3, "unica.task.get", args.clone())["structuredContent"]["data"]
                ["task"]["status"]
                == "completed"
        },
        "persisted terminal task",
    );
    let before = call(&mut frontend, 4, "unica.task.result", args.clone());
    assert_eq!(before["structuredContent"]["summary"], "provider completed");
    frontend.process.stop();

    let next = Package::install(&home, "0.0.2");
    let current = next.identity();
    assert_ne!(origin, current);
    wait_until(
        Duration::from_secs(30),
        || daemon.0.try_wait().unwrap().is_some(),
        "previous daemon's orderly idle exit",
    );
    assert!(daemon.0.wait().unwrap().success());
    assert!(!endpoint_path(&state, origin.as_str()).exists());
    let previous_state =
        unica_daemon_protocol::identity::DaemonStateDirectory::open(&state, &origin).unwrap();
    previous_state
        .publish_startup_failure(
            std::process::id(),
            "private diagnostic left by a later startup",
        )
        .unwrap();
    publish_predecessor_for_test(
        &state,
        &vault,
        &origin,
        Instant::now() + Duration::from_secs(15),
        unica_daemon::frontend_restart_test_support::has_recognized_snapshot,
    )
    .unwrap();
    let published = archive_bytes(&vault);
    assert!(
        !published.is_empty(),
        "publisher did not leave a retained archive"
    );
    assert!(!published.keys().any(|p| p.ends_with("startup-failure.txt")));
    let _next_daemon = spawn_owned_daemon_command(
        next.command(&next.core, None),
        &state,
        current.as_str(),
        20_000,
    );
    let mut reader = next.frontend(&state, &workspace);
    let after = call(&mut reader, 2, "unica.task.result", args.clone());
    assert_eq!(
        after, before,
        "updated frontend changed the published result"
    );
    for (id, tool) in [(3, "unica.task.cancel"), (4, "unica.task.get")] {
        assert_refusal(
            &call(&mut reader, id, tool, args.clone()),
            "task_not_found",
            None,
        );
    }
    assert_refusal(
        &call(
            &mut reader,
            5,
            "unica.task.result",
            json!({"taskId": uuid::Uuid::new_v4()}),
        ),
        "task_not_found",
        None,
    );
    let foreign = make_stdio_workspace(&home.join("second"));
    fs::copy(
        workspace.join("src/Configuration.xml"),
        foreign.join("src/Configuration.xml"),
    )
    .unwrap();
    let mut other = next.frontend(&state, &foreign);
    assert_refusal(
        &call(&mut other, 2, "unica.task.result", args.clone()),
        "task_backend_failed",
        Some("backend_incompatible"),
    );
    assert_eq!(call(&mut reader, 6, "unica.task.result", args), before);
    assert_eq!(
        archive_bytes(&vault),
        published,
        "reading or refusing changed the archive"
    );
    assert_eq!(fs::read_to_string(executions).unwrap(), "execute\n");
}

fn start_history_fixture(
    current: &Package,
    state: &Path,
    control: &Path,
    origin: &CoreIdentity,
) -> (OwnedProcess, V5DaemonProcessOwner) {
    let mut command = current.command(&std::env::current_exe().unwrap(), None);
    command.env("UNICA_TASK_RESTART_IDLE_MS", "1000");
    let process = spawn_task_daemon_command(command, state, control, origin.as_str());
    let record =
        parse_v5_endpoint_record(&fs::read(endpoint_path(state, origin.as_str())).unwrap())
            .unwrap();
    let owner =
        V5DaemonProcessOwner::connect_before(record, Instant::now() + Duration::from_secs(5))
            .unwrap();
    (process, owner)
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

fn wait_for_fixture_exit(mut process: OwnedProcess) {
    wait_until(
        Duration::from_secs(5),
        || process.0.try_wait().unwrap().is_some(),
        "old daemon idle exit",
    );
    assert!(process.0.wait().unwrap().success());
}

fn source_bytes(directory: &Path) -> BTreeMap<PathBuf, String> {
    archive_bytes(directory)
        .into_iter()
        .map(|(path, digest)| (path.strip_prefix(directory).unwrap().to_path_buf(), digest))
        .collect()
}

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[test]
fn duplicate_task_id_from_two_origins_denies_only_the_conflicting_result() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let state = home.join("provider-state");
    let parent = open_state_directory_nofollow(&home).unwrap();
    drop(create_state_directory_child(&parent, OsStr::new("provider-state")).unwrap());
    let vault = home.join(".unica/retained-history-v5");
    let workspace = configuration_workspace(&home);
    let current = Package::direct(&home);
    let shared = uuid::Uuid::new_v4();
    let neighbor = uuid::Uuid::new_v4();
    let target = HostTarget::current().unwrap();
    let first = official_predecessor_for_test(target, false).unwrap();
    let second = official_predecessor_for_test(target, true).unwrap();
    assert_ne!(first, second);
    let a_control = home.join("a-control");
    let b_control = home.join("b-control");
    fs::create_dir(&a_control).unwrap();
    fs::write(a_control.join("result-summary"), "first stored answer").unwrap();
    let (a, mut a_owner) = start_history_fixture(&current, &state, &a_control, &first);
    for task in [shared, neighbor] {
        submit_fixture_task(&mut a_owner, &workspace, task);
        fs::write(a_control.join("release"), b"done").unwrap();
        assert_eq!(
            fixture_result(&mut a_owner, task)["summary"],
            "first stored answer"
        );
        fs::remove_file(a_control.join("release")).unwrap();
    }
    drop(a_owner);
    wait_for_fixture_exit(a);
    let a_source = state.join(format!("daemon-p5-{first}"));
    let a_identity = StateDirectory::open(&a_source).unwrap().identity();
    let a_bytes = source_bytes(&a_source);
    assert!(!a_bytes.is_empty());
    let publish = |origin: &CoreIdentity| {
        publish_predecessor_for_test(
            &state,
            &vault,
            origin,
            Instant::now() + Duration::from_secs(15),
            unica_daemon::frontend_restart_test_support::has_recognized_snapshot,
        )
    };
    publish(&first).unwrap();
    let first_archive = archive_bytes(&vault);
    publish(&first).unwrap();
    assert_eq!(
        archive_bytes(&vault),
        first_archive,
        "repeated publication changed the archive"
    );
    let _daemon = spawn_owned_daemon_command(
        current.command(&current.core, None),
        &state,
        current.identity().as_str(),
        20_000,
    );
    let mut reader = current.frontend(&state, &workspace);
    let shared_args = json!({"taskId":shared});
    let neighbor_args = json!({"taskId":neighbor});
    let first_result = call(&mut reader, 2, "unica.task.result", shared_args.clone());
    assert_eq!(
        first_result["structuredContent"]["summary"],
        "first stored answer"
    );
    let independent_result = call(&mut reader, 3, "unica.task.result", neighbor_args.clone());
    assert_eq!(
        independent_result["structuredContent"]["summary"],
        "first stored answer"
    );

    // The direct form has already resolved its expected predecessor. The
    // packaged B must also consider its own live predecessor with the same ID.
    let packaged = Package::install(&home, "0.18.0");
    fs::create_dir(&b_control).unwrap();
    fs::write(b_control.join("result-summary"), "second stored answer").unwrap();
    let (b, mut b_owner) = start_history_fixture(&packaged, &state, &b_control, &second);
    submit_fixture_task(&mut b_owner, &workspace, shared);
    fs::write(b_control.join("release"), b"done").unwrap();
    assert_eq!(
        fixture_result(&mut b_owner, shared)["summary"],
        "second stored answer"
    );
    let _packaged_daemon = spawn_owned_daemon_command(
        packaged.command(&packaged.core, None),
        &state,
        packaged.identity().as_str(),
        20_000,
    );
    let mut packaged_reader = packaged.frontend(&state, &workspace);
    let provider_id = u128::from_be_bytes(
        StateDirectory::open(&state)
            .unwrap()
            .identity()
            .stable_bytes(),
    );
    let archive = vault.join(format!("{provider_id:032x}"));
    let intent = archive.join(format!("origin-{second}.json"));
    wait_until(
        Duration::from_secs(10),
        || intent.is_file(),
        "packaged B selected its live predecessor",
    );
    packaged_reader.send(json!({
        "jsonrpc":"2.0", "id":2, "method":"tools/call",
        "params":tool_params("unica.task.result", json!({"taskId":shared, "waitMs":0}))
    }));
    let pending = packaged_reader
        .receive_response(2, Duration::from_secs(3))
        .expect("an unresolved predecessor must answer a zero-wait poll immediately");
    assert_refusal(
        &pending["result"],
        "task_backend_failed",
        Some("backend_busy"),
    );
    for summary in ["first stored answer", "second stored answer"] {
        assert!(!pending.to_string().contains(summary));
    }
    b_owner.ping().unwrap();

    // Hold the existing publisher lock just across A's orderly exit so the
    // baseline includes its final bytes and excludes B's publication attempt.
    let lock = StateDirectory::open(&archive)
        .unwrap()
        .retain_regular_child(OsStr::new(".publisher.lock"))
        .unwrap()
        .open_retained_handle()
        .unwrap();
    wait_until(
        Duration::from_secs(3),
        || lock.try_lock_exclusive().is_ok(),
        "snapshot before the publisher retries",
    );
    drop(b_owner);
    wait_for_fixture_exit(b);
    let b_source = state.join(format!("daemon-p5-{second}"));
    let b_identity = StateDirectory::open(&b_source).unwrap().identity();
    let b_bytes = source_bytes(&b_source);
    assert!(!b_bytes.is_empty());
    drop(lock);

    for id in [4, 5] {
        let refusal = call(
            &mut packaged_reader,
            id,
            "unica.task.result",
            shared_args.clone(),
        );
        assert_refusal(&refusal, "task_backend_failed", Some("backend_broken"));
        let public = refusal.to_string();
        assert!(
            !public.contains("first stored answer") && !public.contains("second stored answer")
        );
    }
    assert_eq!(
        call(&mut packaged_reader, 6, "unica.task.result", neighbor_args),
        independent_result
    );
    publish(&second).expect_err("the colliding origin must not be sealed");

    let parked = fs::read_dir(&state)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            StateDirectory::open(path).is_ok_and(|directory| directory.identity() == a_identity)
        })
        .expect("the first sealed physical source still exists");
    assert_eq!(source_bytes(&parked), a_bytes);
    assert_eq!(
        StateDirectory::open(&b_source).unwrap().identity(),
        b_identity
    );
    assert_eq!(source_bytes(&b_source), b_bytes);
    assert_eq!(
        fs::read_to_string(a_control.join("executions")).unwrap(),
        "execute\nexecute\n"
    );
    assert_eq!(
        fs::read_to_string(b_control.join("executions")).unwrap(),
        "execute\n"
    );
}

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[test]
fn ordinary_daemon_start_publishes_the_previous_result_after_its_last_client_leaves() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let state = home.join("provider-state");
    let home_directory = open_state_directory_nofollow(&home).unwrap();
    drop(create_state_directory_child(&home_directory, OsStr::new("provider-state")).unwrap());
    let vault = home.join(".unica/retained-history-v5");
    let workspace = configuration_workspace(&home);
    let current = Package::direct(&home);
    let current_id = current.identity();
    // This isolated old daemon writes a real receipt under the identity of the
    // shipped direct executable. Only its operation provider is a fixture.
    let origin = official_predecessor_for_test(HostTarget::current().unwrap(), false).unwrap();
    assert_ne!(origin, current_id);
    let (mut previous, mut owner) = start_history_fixture(&current, &state, &home, &origin);
    let task_id = uuid::Uuid::new_v4();
    submit_fixture_task(&mut owner, &workspace, task_id);
    fs::write(home.join("release"), b"done").unwrap();
    let before = fixture_result(&mut owner, task_id);
    assert_eq!(before["summary"], "provider completed");
    assert!(
        !vault.exists(),
        "no archive exists before the successor starts"
    );

    let _successor = spawn_owned_daemon_command(
        current.command(&current.core, None),
        &state,
        current_id.as_str(),
        20_000,
    );
    let provider_id = u128::from_be_bytes(
        StateDirectory::open(&state)
            .unwrap()
            .identity()
            .stable_bytes(),
    );
    let archive = vault.join(format!("{provider_id:032x}"));
    let intent = archive.join(format!("origin-{origin}.json"));
    let index = archive.join("index-v1.json");
    wait_until(
        Duration::from_secs(10),
        || intent.is_file(),
        "successor selected the live predecessor",
    );
    assert!(
        !index.exists(),
        "a live predecessor cannot already be published"
    );
    let mut reader = current.frontend(&state, &workspace);
    let args = json!({"taskId":task_id.to_string()});
    let poll = json!({"taskId":task_id.to_string(), "waitMs":0});
    reader.send(json!({
        "jsonrpc":"2.0", "id":7, "method":"tools/call",
        "params":tool_params("unica.task.result", poll.clone())
    }));
    let busy = reader
        .receive_response(7, Duration::from_secs(3))
        .expect("zero-wait poll must finish before the transport deadline");
    assert_refusal(&busy["result"], "task_backend_failed", Some("backend_busy"));
    owner.ping().unwrap();
    reader.send(json!({
        "jsonrpc":"2.0", "id":2, "method":"tools/call",
        "params":tool_params("unica.task.result", args)
    }));
    assert!(
        reader
            .receive_response(2, Duration::from_millis(150))
            .is_none(),
        "the first read must wait while the old daemon still owns this result"
    );
    owner.ping().unwrap();
    assert!(previous.0.try_wait().unwrap().is_none());
    drop(owner);

    let after = reader
        .receive_response(2, Duration::from_secs(10))
        .expect("first public result");
    assert_eq!(after["result"]["structuredContent"], before, "{after}");
    wait_for_fixture_exit(previous);
    let published = archive_bytes(&vault);
    assert!(
        published.contains_key(&index),
        "successor did not publish its archive index"
    );
    assert_eq!(
        call(&mut reader, 3, "unica.task.result", poll),
        after["result"]
    );
    assert_eq!(archive_bytes(&vault), published);
    assert_eq!(
        fs::read_to_string(home.join("executions")).unwrap(),
        "execute\n"
    );
}

/// rule: INV.PKG.RETAINED-HISTORY-READER
#[test]
fn refused_capacity_schema_is_reported_for_known_tasks_until_restart_and_repair() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let state = home.join("provider-state");
    let parent = open_state_directory_nofollow(&home).unwrap();
    drop(create_state_directory_child(&parent, OsStr::new("provider-state")).unwrap());
    let workspace = configuration_workspace(&home);
    let current = Package::direct(&home);
    let identity = current.identity();
    let origin = official_predecessor_for_test(HostTarget::current().unwrap(), false).unwrap();
    let (previous, mut owner) = start_history_fixture(&current, &state, &home, &origin);
    let task = uuid::Uuid::new_v4();
    submit_fixture_task(&mut owner, &workspace, task);
    fs::write(home.join("release"), b"done").unwrap();
    let original_result = fixture_result(&mut owner, task);
    drop(owner);
    wait_for_fixture_exit(previous);

    let source = state.join(format!("daemon-p5-{origin}"));
    let original_directory = StateDirectory::open(&source).unwrap().identity();
    let capacity_dir = source.join("capacity-observation");
    let capacity = capacity_dir.join("snapshot-v1.json");
    let original = match fs::read(&capacity) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => panic!("read test capacity snapshot: {error}"),
    };
    if !capacity_dir.exists() {
        let source = open_state_directory_nofollow(&source).unwrap();
        drop(create_state_directory_child(&source, OsStr::new("capacity-observation")).unwrap());
    }
    if original.is_none() {
        let dir = open_state_directory_nofollow(&capacity_dir).unwrap();
        drop(
            unica_workspace::state_fs::create_state_file_child(
                &dir,
                OsStr::new("snapshot-v1.json"),
            )
            .unwrap(),
        );
    }
    fs::write(&capacity, br#"{"schemaVersion":999}"#).unwrap();
    let unpublishable = source_bytes(&source);
    let start = || {
        spawn_owned_daemon_command(
            current.command(&current.core, None),
            &state,
            identity.as_str(),
            1000,
        )
    };
    let mut failed = start();
    let mut reader = current.frontend(&state, &workspace);
    let query = |task: uuid::Uuid, wait| json!({"taskId":task.to_string(),"waitMs":wait});
    for (id, wait) in [(2, 7000), (3, 0)] {
        let result = call(&mut reader, id, "unica.task.result", query(task, wait));
        assert_refusal(&result, "task_backend_failed", Some("backend_broken"));
    }
    let unknown = uuid::Uuid::new_v4();
    for id in [4, 5] {
        assert_refusal(
            &call(&mut reader, id, "unica.task.result", query(unknown, 0)),
            "task_not_found",
            None,
        );
    }
    assert_eq!(source_bytes(&source), unpublishable);
    match original {
        Some(bytes) => fs::write(&capacity, bytes).unwrap(),
        None => fs::remove_file(&capacity).unwrap(),
    }

    // The same ID that B just proved absent becomes a real Task in A. B's
    // first refusal belongs to the state before this successful invocation.
    let restart_control = home.join("restarted-provider");
    fs::create_dir(&restart_control).unwrap();
    fs::write(
        restart_control.join("result-summary"),
        "second Task completed",
    )
    .unwrap();
    let (restarted, mut owner) = start_history_fixture(&current, &state, &restart_control, &origin);
    submit_fixture_task(&mut owner, &workspace, unknown);
    fs::write(restart_control.join("release"), b"done").unwrap();
    let second_result = fixture_result(&mut owner, unknown);
    assert_eq!(second_result["summary"], "second Task completed");
    drop(owner);
    wait_for_fixture_exit(restarted);
    assert_eq!(
        StateDirectory::open(&source).unwrap().identity(),
        original_directory
    );
    assert!(
        failed.0.try_wait().unwrap().is_none(),
        "the original B must still be serving"
    );
    reader.send(json!({
        "jsonrpc":"2.0", "id":6, "method":"tools/call",
        "params":tool_params("unica.task.result", query(unknown, 0))
    }));
    let stale = reader
        .receive_response(6, Duration::from_secs(3))
        .expect("an obsolete negative snapshot cannot block a zero-wait poll");
    assert_refusal(
        &stale["result"],
        "task_backend_failed",
        Some("backend_busy"),
    );
    reader.process.stop();
    wait_for_fixture_exit(failed);

    let _replacement = start();
    let mut replacement_reader = current.frontend(&state, &workspace);
    let repaired = call(
        &mut replacement_reader,
        2,
        "unica.task.result",
        query(task, 7000),
    );
    assert_eq!(repaired["structuredContent"], original_result, "{repaired}");
    let second = call(
        &mut replacement_reader,
        3,
        "unica.task.result",
        query(unknown, 0),
    );
    assert_eq!(second["structuredContent"], second_result, "{second}");
    assert_eq!(
        fs::read_to_string(home.join("executions")).unwrap(),
        "execute\n"
    );
    assert_eq!(
        fs::read_to_string(restart_control.join("executions")).unwrap(),
        "execute\n"
    );
}
