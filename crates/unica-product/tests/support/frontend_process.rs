// Shared process helpers are compiled into targets that use different subsets.
#![allow(dead_code)]

use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

pub fn product_command() -> Command {
    // Nextest provides the binary from the running archive. Cargo's embedded
    // path also supports running the integration test executable directly.
    Command::new(
        std::env::var_os("CARGO_BIN_EXE_unica")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_unica").into()),
    )
}

/// The daemon identity of the built `unica`: the binary names its own build.
pub fn production_identity() -> &'static str {
    static IDENTITY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    IDENTITY.get_or_init(|| {
        let output = product_command()
            .arg("--print-core-identity")
            .env_remove("UNICA_RUNTIME_MANIFEST")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    })
}

pub struct OwnedProcess(pub Child);

impl OwnedProcess {
    pub fn stop(&mut self) {
        if self.0.try_wait().unwrap().is_none() {
            self.0.kill().unwrap();
        }
        self.0.wait().unwrap();
    }
}

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn spawn_owned_daemon(state: &Path) -> OwnedProcess {
    spawn_owned_daemon_with_idle_grace(state, 20_000)
}

pub fn spawn_owned_daemon_with_idle_grace(state: &Path, idle_grace_ms: u64) -> OwnedProcess {
    spawn_owned_daemon_command(
        product_command(),
        state,
        production_identity(),
        idle_grace_ms,
    )
}

pub fn spawn_owned_daemon_command(
    mut command: Command,
    state: &Path,
    identity: &str,
    idle_grace_ms: u64,
) -> OwnedProcess {
    std::fs::create_dir_all(state).unwrap();
    let process = OwnedProcess(
        command
            .args(["--daemon", "--state-root"])
            .arg(state)
            .args([
                "--core-identity",
                identity,
                "--idle-grace-ms",
                &idle_grace_ms.to_string(),
            ])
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
        "owned daemon endpoint",
    );
    process
}

pub fn make_stdio_workspace(root: &Path) -> PathBuf {
    let workspace = root.join("workspace");
    std::fs::create_dir_all(workspace.join("src")).unwrap();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .arg(&workspace)
        .status()
        .unwrap()
        .success());
    std::fs::write(
        workspace.join("v8project.yaml"),
        "format: DESIGNER\nsource-set:\n  - name: main\n    type: CONFIGURATION\n    path: src\n",
    )
    .unwrap();
    workspace
}

pub struct StdioFrontend {
    pub process: OwnedProcess,
    input: ChildStdin,
    responses: Receiver<Value>,
    /// A native client speaks 2026-07-28: it has no initialize handshake and
    /// every request carries its protocol version and Tasks capability.
    native: bool,
}

impl StdioFrontend {
    pub fn spawn(state: &Path, workspace: &Path) -> Self {
        Self::spawn_profile(state, workspace, false)
    }

    pub fn spawn_native(state: &Path, workspace: &Path) -> Self {
        Self::spawn_profile(state, workspace, true)
    }

    fn spawn_profile(state: &Path, workspace: &Path, native: bool) -> Self {
        Self::spawn_command(product_command(), state, workspace, native)
    }

    pub fn spawn_command(
        mut command: Command,
        state: &Path,
        workspace: &Path,
        native: bool,
    ) -> Self {
        let mut process = OwnedProcess(
            command
                .current_dir(workspace)
                .env("UNICA_PROVIDER_STATE_DIR", state)
                .env("UNICA_DAEMON_IDLE_GRACE_MS", "400")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let input = process.0.stdin.take().unwrap();
        let output = process.0.stdout.take().unwrap();
        let (sender, responses) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let Ok(line) = line else { break };
                let Ok(value) = serde_json::from_str(&line) else {
                    break;
                };
                if sender.send(value).is_err() {
                    break;
                }
            }
        });
        let mut frontend = Self {
            process,
            input,
            responses,
            native,
        };
        if native {
            return frontend;
        }
        let response = frontend.request(
            1,
            "initialize",
            serde_json::json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "daemon-replacement-test", "version": "1"}
            }),
        );
        assert!(response.get("result").is_some(), "initialize: {response}");
        frontend.send(serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        frontend
    }

    pub fn send(&mut self, message: Value) {
        writeln!(self.input, "{message}").unwrap();
        self.input.flush().unwrap();
    }

    pub fn request(&mut self, id: u64, method: &str, mut params: Value) -> Value {
        if self.native && params.get("_meta").is_none() {
            params["_meta"] = serde_json::json!({
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {
                    "extensions": {"io.modelcontextprotocol/tasks": {}}
                }
            });
        }
        self.send(
            serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        );
        self.receive_response(id, Duration::from_secs(15))
            .expect("bounded MCP response from the same frontend")
    }

    pub fn receive_response(&mut self, id: u64, timeout: Duration) -> Option<Value> {
        let deadline = Instant::now() + timeout;
        loop {
            let response = match self
                .responses
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(response) => response,
                Err(mpsc::RecvTimeoutError::Timeout) => return None,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("MCP frontend closed before responding")
                }
            };
            if response["id"] == id {
                return Some(response);
            }
        }
    }

    pub fn check(&mut self, id: u64) {
        let response = self.request(
            id,
            "tools/call",
            serde_json::json!({"name": "unica.check", "arguments": {}}),
        );
        assert!(
            response.get("result").is_some(),
            "ordinary call through surviving frontend: {response}"
        );
        assert_ne!(response["result"]["isError"], true, "{response}");
    }
}
pub fn endpoint_path(state_root: &Path, identity: &str) -> PathBuf {
    unica_daemon::interfaces::daemon::endpoint_path_for_protocol_test(state_root, identity)
}

pub fn read_endpoint(state_root: &Path, identity: &str) -> Value {
    serde_json::from_slice(&std::fs::read(endpoint_path(state_root, identity)).unwrap()).unwrap()
}

pub fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool, what: &str) {
    let deadline = Instant::now() + timeout;
    while !predicate() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}
