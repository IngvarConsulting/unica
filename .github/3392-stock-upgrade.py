"""Read-only MCP update probe with the published Unica 0.17.0 as build A."""
import argparse
import csv
import contextlib
import ctypes
import hashlib
import io
import json
import os
from pathlib import Path
import platform
import queue
import stat
import subprocess
import tarfile
import tempfile
import threading
import time
import urllib.request
import uuid
import zipfile

RELEASE = "https://github.com/IngvarConsulting/unica/releases/download/v0.17.0/"
PINS = {
    # Release target manifest, archive and direct entrypoint SHA-256.
    "win-x64": (
        "e0540c2ca0d6eee46d32623346899cd276d9683824a240106a9716f0f8290bf1",
        "5089f80b6bf2a5bd71094376a3effb2f43e97a4985e7137e21353a825be64bdd",
        "e2793495db5b5809ee7eb9a656458a78f2518fd99666c44711ea17e48bbc4aab",
    ),
    "linux-x64": (
        "0fa3fe59352eb683440be520a882914a8207a4f44d0fa5728e6f7d5a971455f3",
        "6c050a17d833c309b3b076d9b145c6d51967224d0a22ce373d75fd5ec11a14ef",
        "6276a9e3c04a01aefcd862126cdd3aa84719ce1112ab917e9c2948b5b844daad",
    ),
    "darwin-arm64": (
        "1c162e78478a6241c151a8836c46a20c7cea963af8939bf50de8103e415ec740",
        "a14929075a270d87dc630b7eef79deb6ac8c4682b2a14902341fdd3eefeccc0a",
        "008efc042eba50bb503e33ccd7944fbbf35a2e7f978bc550ff969dcb3fa65bc6",
    ),
}
TASKS_EXTENSION = "io.modelcontextprotocol/tasks"
WEB_URL = "http://127.0.0.1:1/stock-probe/"
WEB_PREVIEW = {"name": "unica.run", "arguments": {
    "op": "launch", "args": {"clientMode": "web"}, "dryRun": True,
}}


def sha(data):
    return hashlib.sha256(data).hexdigest()


def normal_windows_process_for_fixture():
    if os.name != "nt":
        return
    from ctypes import wintypes
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    security = ctypes.WinDLL("advapi32", use_last_error=True)

    class Luid(ctypes.Structure):
        _fields_ = [("low", wintypes.DWORD), ("high", wintypes.LONG)]

    class Privilege(ctypes.Structure):
        _fields_ = [("count", wintypes.DWORD), ("luid", Luid), ("attributes", wintypes.DWORD)]

    kernel.GetCurrentProcess.restype = wintypes.HANDLE
    security.OpenProcessToken.argtypes = (wintypes.HANDLE, wintypes.DWORD,
                                          ctypes.POINTER(wintypes.HANDLE))
    security.LookupPrivilegeValueW.argtypes = (wintypes.LPCWSTR, wintypes.LPCWSTR,
                                               ctypes.POINTER(Luid))
    security.AdjustTokenPrivileges.argtypes = (wintypes.HANDLE, wintypes.BOOL,
                                               ctypes.POINTER(Privilege), wintypes.DWORD,
                                               ctypes.c_void_p, ctypes.c_void_p)
    kernel.CloseHandle.argtypes = (wintypes.HANDLE,)
    token = wintypes.HANDLE()
    if not security.OpenProcessToken(kernel.GetCurrentProcess(), 0x28, ctypes.byref(token)):
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        change = Privilege(count=1)
        if not security.LookupPrivilegeValueW(None, "SeRestorePrivilege", ctypes.byref(change.luid)):
            raise ctypes.WinError(ctypes.get_last_error())
        changed = security.AdjustTokenPrivileges(token, False, ctypes.byref(change), 0, None, None)
        err = ctypes.get_last_error()
        if not changed or err not in (0, 1300):
            raise ctypes.WinError(err)
    finally:
        kernel.CloseHandle(token)


def read_release(name, folder=None, release=RELEASE):
    if folder:
        return (folder / name).read_bytes()
    with urllib.request.urlopen(release + name, timeout=45) as response:
        return response.read(32 * 1024 * 1024)


def stock_binary(root, target, assets=None):
    manifest_sha, archive_sha, executable_sha = PINS[target]
    name = f"unica-runtime-{target}"
    manifest_bytes = read_release(name + ".json", assets)
    archive = read_release(name + ".tar.gz", assets)
    assert sha(manifest_bytes) == manifest_sha
    assert sha(archive) == archive_sha
    manifest = json.loads(manifest_bytes)
    assert manifest["version"] == "0.17.0"
    assert manifest["schemaVersion"] == 2 and manifest["target"] == target
    assert manifest["asset"]["sha256"] == archive_sha
    entrypoint = manifest["entrypoint"]
    expected = {item["path"]: item["sha256"] for item in manifest["files"]}
    assert expected[entrypoint] == executable_sha
    assert set(expected) == {entrypoint, "third-party/manifest.json"}
    with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as source:
        for path, digest in expected.items():
            member = source.getmember(path)
            assert member.isfile()
            data = source.extractfile(member).read()
            assert sha(data) == digest
            local = root / path
            local.parent.mkdir(parents=True, exist_ok=True)
            local.write_bytes(data)
    binary = root / entrypoint
    binary.chmod(0o700)
    return binary, {"manifestSha256": manifest_sha, "archiveSha256": archive_sha,
                    "executableSha256": executable_sha}


def stock_runner(root, assets):
    manifest = json.loads((root / "third-party/manifest.json").read_bytes())
    entry = next(tool for tool in manifest["tools"] if tool["name"] == "v8-runner")
    asset = manifest["artifactAssets"]["v8-runner"]
    release = "https://github.com/IngvarConsulting/v8-runner-rust"
    assert asset["repository"] == release and asset["tag"] == "v0.19.2"
    archive = read_release(asset["name"], assets, release + "/releases/download/v0.19.2/")
    assert sha(archive) == asset["sha256"]
    if asset["name"].endswith(".zip"):
        with zipfile.ZipFile(io.BytesIO(archive)) as bundled:
            binary = bundled.read(entry["deliveredPath"])
    else:
        with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as bundled:
            member = bundled.getmember(entry["deliveredPath"])
            assert member.isfile()
            binary = bundled.extractfile(member).read()
    assert sha(binary) == entry["sha256"]
    target = root / entry["binaryPath"]
    target.parent.mkdir(parents=True)
    target.write_bytes(binary)
    target.chmod(0o700)
    return {"version": entry["version"], "archiveSha256": asset["sha256"],
            "executableSha256": entry["sha256"]}


def isolated_environment(root):
    env = dict(os.environ)
    for name in list(env):
        if name.startswith(("UNICA_", "GIT_")) or name in ("CLAUDE_PROJECT_DIR", "ZCODE_PROJECT_DIR"):
            env.pop(name)
    home = root / "home"
    cache = root / "cache"
    temporary = root / "temp"
    for path in (home, cache, temporary):
        path.mkdir()
    env.update({
        "HOME": str(home), "USERPROFILE": str(home),
        "XDG_CACHE_HOME": str(home / ".cache"), "GIT_CONFIG_NOSYSTEM": "1",
        "UNICA_PROVIDER_STATE_DIR": str(root / "provider"),
        "UNICA_ARTIFACT_CACHE": str(cache), "UNICA_RUNTIME_CACHE_DIR": str(cache),
        "UNICA_DAEMON_IDLE_GRACE_MS": "1500", "UNICA_ERROR_REPORTING": "0",
        "TEMP": str(temporary), "TMP": str(temporary), "TMPDIR": str(temporary),
    })
    return env


def make_private_windows_fixture(root):
    if os.name != "nt":
        return
    system = Path(os.environ["SystemRoot"]) / "System32"
    identity = subprocess.check_output(
        [str(system / "whoami.exe"), "/user", "/fo", "csv", "/nh"],
        text=True, errors="replace", timeout=10,
    )
    [(_, sid)] = csv.reader(identity.strip().splitlines())
    # This new synthetic profile must represent a private provider root.
    # The host's temporary directory can inherit modification by other principals.
    subprocess.run(
        [str(system / "icacls.exe"), str(root), "/inheritance:r", "/grant:r", f"*{sid}:(OI)(CI)F"],
        check=True, capture_output=True, timeout=10,
    )


def workspace(root, env):
    project = root / "project"
    source = project / "src"
    source.mkdir(parents=True)
    (project / "v8project.yaml").write_text(
        "format: DESIGNER\nsource-set:\n  - name: main\n    type: CONFIGURATION\n    path: src\n",
        encoding="utf-8",
    )
    (project / "no-platform").mkdir()
    (project / "v8project.local.yaml").write_text(
        "infobases:\n  origin:\n    connection: 'File=.local/probe'\n"
        f"    web:\n      url: '{WEB_URL}'\n"
        "tools:\n  platform:\n    path: no-platform\n    strict: true\n    version: sources\n",
        encoding="utf-8",
    )
    subprocess.run(["git", "init", "-q", str(project)], env=env, check=True, timeout=15)
    prefix = '<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20">'
    (source / "Configuration.xml").write_text(
        prefix + '<Configuration uuid="ae57ce69-b672-4df6-97a2-70a75d48d003">'
        "<Properties><Name>StockUpgradeProbe</Name></Properties>"
        "<ChildObjects/></Configuration></MetaDataObject>",
        encoding="utf-8",
    )
    return project


def core_identity(executable, project, env):
    identity = subprocess.check_output([str(executable), "--print-core-identity"], cwd=project,
                                       env=env, text=True, timeout=15).strip()
    assert len(identity) == 64 and bytes.fromhex(identity).hex() == identity
    return identity


def mcp_frame(sequence, method, params, *, native):
    meta = {
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities":
            {"extensions": {TASKS_EXTENSION: {}}} if native else {},
    }
    return {"jsonrpc": "2.0", "id": sequence, "method": method,
            "params": dict(params, _meta=meta)}


class Mcp:
    def __init__(self, executable, project, env):
        self.stderr = []
        self.queue = queue.Queue()
        self.sequence = 0
        self.process = subprocess.Popen(
            [str(executable), "mcp"], cwd=project, env=env, stdin=subprocess.PIPE,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, encoding="utf-8",
        )
        def receive():
            try:
                for line in self.process.stdout:
                    self.queue.put(json.loads(line))
            except Exception as error:
                self.queue.put(error)
            finally:
                self.queue.put(None)
        def errors():
            for line in self.process.stderr:
                self.stderr.append(line.rstrip())
        self.readers = [threading.Thread(target=f, daemon=True) for f in (receive, errors)]
        for reader in self.readers:
            reader.start()

    def request(self, method, params, *, native, timeout=15):
        self.sequence += 1
        request = mcp_frame(self.sequence, method, params, native=native)
        self.process.stdin.write(json.dumps(request) + "\n")
        self.process.stdin.flush()
        cutoff = time.monotonic() + timeout
        while time.monotonic() < cutoff:
            try:
                frame = self.queue.get(timeout=max(0, cutoff - time.monotonic()))
            except queue.Empty:
                break
            if isinstance(frame, Exception):
                raise frame
            if frame is None:
                raise RuntimeError(f"stdio EOF, status={self.process.poll()}, stderr={self.stderr}")
            if frame.get("id") == self.sequence:
                return frame
        raise TimeoutError(f"{method} timed out, stderr={self.stderr}")

    def close(self):
        self.process.stdin.close()
        try:
            return self.process.wait(timeout=15)
        except subprocess.TimeoutExpired:
            self.process.kill()  # This Popen owns the test frontend only.
            self.process.wait(timeout=5)
            raise
        finally:
            for reader in self.readers:
                reader.join(timeout=2)


def result_call(mcp, task_id, *, wait_ms=0, timeout=15):
    return mcp.request("tools/call", {"name": "unica.task.result",
                       "arguments": {"taskId": task_id, "waitMs": wait_ms}},
                       native=False, timeout=timeout)


def read_state(path):
    if os.name != "nt":
        return path.read_bytes()
    from ctypes import wintypes
    import msvcrt
    kernel = ctypes.WinDLL("kernel32.dll", use_last_error=True)
    kernel.CreateFileW.argtypes = (wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD,
                                   wintypes.LPVOID, wintypes.DWORD, wintypes.DWORD,
                                   wintypes.HANDLE)
    kernel.CreateFileW.restype = wintypes.HANDLE
    # The store retains DELETE access to its files. Share it while observing.
    handle = kernel.CreateFileW(str(path), 0x80000000, 7, None, 3, 0, None)
    if handle == ctypes.c_void_p(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())
    with os.fdopen(msvcrt.open_osfhandle(handle, os.O_RDONLY | os.O_BINARY), "rb") as file:
        return file.read()


def wait_owned_daemon_exit(pid):
    if os.name == "nt":
        from ctypes import wintypes
        kernel = ctypes.WinDLL("kernel32.dll", use_last_error=True)
        kernel.OpenProcess.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
        kernel.OpenProcess.restype = wintypes.HANDLE
        kernel.WaitForSingleObject.argtypes = (wintypes.HANDLE, wintypes.DWORD)
        kernel.WaitForSingleObject.restype = wintypes.DWORD
        kernel.CloseHandle.argtypes = (wintypes.HANDLE,)
        handle = kernel.OpenProcess(0x00100000, False, pid)  # SYNCHRONIZE
        if not handle:
            assert ctypes.get_last_error() == 87, "could not observe isolated daemon PID"
            return
        try:
            assert kernel.WaitForSingleObject(handle, 10_000) == 0, "test daemon stayed alive"
        finally:
            kernel.CloseHandle(handle)
        return
    cutoff = time.monotonic() + 10
    while time.monotonic() < cutoff:
        status = subprocess.run(["ps", "-p", str(pid), "-o", "stat="],
                                capture_output=True, text=True, timeout=2)
        if status.returncode == 1 or status.stdout.strip().startswith("Z"):
            return
        time.sleep(0.05)
    raise TimeoutError(f"test daemon {pid} stayed alive")


def start(executable, project, env, identity, action):
    mcp = Mcp(executable, project, env)
    namespace = Path(env["UNICA_PROVIDER_STATE_DIR"]) / ("daemon-p5-" + identity)
    try:
        return action(mcp, namespace)
    finally:
        endpoint_path = namespace / "endpoint.json"
        try:
            endpoint = json.loads(read_state(endpoint_path)) if endpoint_path.is_file() else None
        finally:
            status = mcp.close()
        if endpoint:
            assert endpoint["coreIdentity"] == identity and endpoint["protocolVersion"] == 5
            wait_owned_daemon_exit(endpoint["pid"])
        if mcp.stderr:
            print("frontend and daemon stderr:", " | ".join(mcp.stderr), flush=True)
        assert status == 0, (status, mcp.stderr)


def start_successor(executable, project, env, identity, action):
    state = Path(env["UNICA_PROVIDER_STATE_DIR"])
    endpoint = state / f"daemon-p5-{identity}" / "endpoint.json"
    log_path = project.parent / "successor-daemon.log"
    with log_path.open("wb") as log:
        daemon = subprocess.Popen(
            [str(executable), "--daemon", "--state-root", str(state),
             "--core-identity", identity, "--idle-grace-ms", "6000"],
            cwd=project, env=env, stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL, stderr=log,
        )
        try:
            cutoff = time.monotonic() + 12
            while not endpoint.is_file():
                assert daemon.poll() is None, daemon.returncode
                if time.monotonic() >= cutoff:
                    raise TimeoutError("successor endpoint never became ready")
                time.sleep(0.05)
            return start(executable, project, env, identity, action)
        finally:
            if daemon.poll() is None:
                try:
                    daemon.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    daemon.kill()
                    daemon.wait(timeout=3)
            print(f"successor daemon stderr: {log_path.read_text(encoding='utf-8', errors='replace')}",
                  flush=True)
            vault = Path(env["HOME"]) / ".unica/retained-history-v5"
            print("archive files:", [path.relative_to(vault).as_posix() for path in vault.rglob("*")],
                  flush=True)
            if os.name == "nt":
                paths = [project.parent, state, vault.parent]
                command = Path(os.environ["SystemRoot"]) / "System32/icacls.exe"
                for path in paths:
                    if path.exists():
                        result = subprocess.run([str(command), str(path)], check=True,
                                                capture_output=True, text=True, errors="replace",
                                                timeout=10)
                        print(result.stdout, flush=True)


def read_a(mcp, namespace):
    info = mcp.request("tools/list", {}, native=True)
    assert "result" in info, info
    started = time.monotonic()
    call = mcp.request("tools/call", WEB_PREVIEW, native=True)
    elapsed_ms = round((time.monotonic() - started) * 1000)
    handoff = call.get("result", {})
    assert handoff.get("resultType") == "task", call
    task_id = handoff["taskId"]
    assert str(uuid.UUID(task_id)) == task_id and uuid.UUID(task_id).version == 4
    cutoff = time.monotonic() + 30
    while True:
        assert time.monotonic() < cutoff, "A did not complete its Task"
        observed = mcp.request("tasks/get", {"taskId": task_id}, native=True)
        status = observed["result"]["status"]
        assert observed["result"]["taskId"] == task_id
        if status == "completed":
            break
        assert status in ("queued", "working"), observed
        time.sleep(0.2)
    compat = result_call(mcp, task_id)
    terminal = observed["result"]["result"]["structuredContent"]
    assert terminal["ok"] is True and terminal["data"]["providerDispatched"] is False, terminal
    assert terminal["data"] == {"op": "launch", "clientMode": "web", "url": WEB_URL,
                                "providerDispatched": False, "debuggerUrl": None}, terminal
    assert compat["result"]["structuredContent"] == terminal, (compat, observed)
    result_path = namespace / "tasks" / (task_id + ".json")
    raw = read_state(result_path)
    record = json.loads(raw)
    assert record["taskId"] == task_id and record["task"]["status"] == "completed"
    assert record["tool"] == WEB_PREVIEW["name"]
    assert record["task"]["result"]["summary"] == terminal["summary"]
    assert record["task"]["terminalEpochMs"] + record["ttlMs"] > int(time.time() * 1000)
    links = namespace / "task-lifecycle-links" / "task-lifecycle-links-v1.json"
    endpoint = json.loads(read_state(namespace / "endpoint.json"))
    return {
        "taskId": task_id, "handoffElapsedMs": elapsed_ms, "operation": WEB_PREVIEW, "call": call,
        "nativeResult": observed, "compatibilityResult": compat,
        "store": {key: record[key] for key in ("schemaVersion", "tool", "invocationId",
                  "receiptKeyDigest", "ttlMs", "version", "workspaceIdentityHash")},
        "terminalDigest": record["task"]["terminalDigest"], "taskSha256": sha(raw),
        "lifecycleSha256": sha(read_state(links)), "daemonPid": endpoint["pid"],
    }


def archive_files(vault):
    files = {}
    for path in sorted(vault.rglob("*")):
        assert not path.is_symlink(), path
        assert path.is_dir() or path.is_file(), path
        files[path.relative_to(vault).as_posix()] = None if path.is_dir() else sha(path.read_bytes())
    return files


def check_rollback(stock, project, env, source, original_identity, original):
    # On NTFS the durable refusal occupies the original name as a directory.
    move_error = None
    marker = None
    if os.name == "nt":
        move = ctypes.WinDLL("kernel32", use_last_error=True).MoveFileExW
        move.argtypes = (ctypes.c_wchar_p, ctypes.c_wchar_p, ctypes.c_uint32)
        target = source.with_name("stock-late-collector")
        # Match the path-level rename and MOVEFILE_WRITE_THROUGH of the old collector.
        assert move(str(source), str(target), 8) == 0, "late collector renamed the retired origin"
        move_error = ctypes.get_last_error()
        assert move_error == 5 and not target.exists(), move_error
    else:
        assert source.is_file() and not source.is_symlink(), "previous namespace has no durable refusal"
        marker = source.read_bytes()
        assert marker.startswith(b"Unica sealed v5 namespace\0v1\0"), "unknown refusal marker"
    vault = Path(env["HOME"]) / ".unica/retained-history-v5"
    [index_path] = vault.glob("*/index-v1.json")
    index = json.loads(index_path.read_bytes())
    [route] = [row for row in index["routes"] if row["task"] == original["taskId"]]
    generation = str(uuid.UUID(route["generation"]))
    [selection] = [row for row in index["archives"] if row["origin"]["generation"] == generation]
    assert selection["origin"]["core"] == original_identity
    archive = index_path.parent / ("archive-" + generation)
    assert sha((archive / "manifest.json").read_bytes()) == selection["digest"]
    task = archive / "raw/tasks" / (original["taskId"] + ".json")
    link = archive / "raw/task-lifecycle-links/task-lifecycle-links-v1.json"
    assert sha(task.read_bytes()) == original["taskSha256"]
    assert sha(link.read_bytes()) == original["lifecycleSha256"]
    before = archive_files(vault)

    # A stock v0.17 frontend prints a startup refusal and returns normally. A
    # tools/list request checks readiness without sending another operation.
    request = json.dumps(mcp_frame(1, "tools/list", {}, native=True)) + "\n"
    refused = subprocess.run([str(stock), "mcp"], input=request, cwd=project, env=env,
                             capture_output=True, encoding="utf-8", timeout=15)
    expected = "failed to connect to unica user daemon: open private daemon identity directory:"
    assert refused.returncode == 0 and not refused.stdout, (refused.returncode, refused.stdout)
    assert expected in refused.stderr, refused.stderr
    if marker is not None:
        assert source.is_file() and source.read_bytes() == marker
    assert archive_files(vault) == before
    return {"refusedBeforeMcp": True, "markerSha256": sha(marker) if marker is not None else None,
            "lateCollectorWin32Error": move_error,
            "archiveManifestSha256": selection["digest"], "archiveBytesPreserved": True}


def upgrade(stock, successor, project, env, original_identity, original, *, attached=False):
    provider = Path(env["UNICA_PROVIDER_STATE_DIR"])
    namespace = provider / ("daemon-p5-" + original_identity)
    aged = time.time() - 8 * 86400
    for path in [*namespace.iterdir(), namespace]:
        if os.name == "nt":
            assert not path.lstat().st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT
            os.utime(path, (aged, aged))
        else:
            os.utime(path, (aged, aged), follow_symlinks=False)
    terminal_file = namespace / "tasks" / (original["taskId"] + ".json")
    assert sha(terminal_file.read_bytes()) == original["taskSha256"], "aging changed the terminal"
    successor_identity = core_identity(successor, project, env)
    assert successor_identity != original_identity
    def read_b(mcp, _):
        cutoff = time.monotonic() + 20
        polls = []
        while time.monotonic() < cutoff:
            frame = result_call(mcp, original["taskId"], wait_ms=7000 if not polls else 0,
                                timeout=min(9, cutoff - time.monotonic()))
            body = frame.get("result", {}).get("structuredContent", {})
            if body == original["compatibilityResult"]["result"]["structuredContent"]:
                assert frame["result"]["isError"] is False
                return {"result": frame, "previousPolls": polls, "coreIdentity": successor_identity,
                        "simulatedAgeDays": 8, "canonicalResultMatched": True}
            diagnostics = body.get("diagnostics", [])
            code = diagnostics[0].get("code") if diagnostics else None
            detail = diagnostics[0].get("detailCode") if diagnostics else None
            assert code == "task_not_found" or (code == "task_backend_failed" and detail == "backend_busy"), frame
            polls.append(detail or code)
            time.sleep(0.1)
        raise TimeoutError(f"archived task was not found before cutoff: {polls}")
    launch_successor = start_successor if attached else start
    successor_env = dict(env, UNICA_DAEMON_IDLE_GRACE_MS="6000")
    result = launch_successor(successor, project, successor_env, successor_identity, read_b)
    result["rollback"] = check_rollback(stock, project, env, namespace, original_identity, original)
    return result


def brief(report):
    stock = report["stockA"]
    terminal = stock["compatibilityResult"]["result"]["structuredContent"]
    successor = report.get("successorB", {})
    rollback = successor.get("rollback", {})
    return {
        "host": report["target"], "stockVersion": "0.17.0",
        "stockSha256": report["hashes"]["executableSha256"],
        "runnerVersion": report["runner"]["version"],
        "taskId": stock["taskId"], "terminalDigest": stock["terminalDigest"],
        "taskSha256": stock["taskSha256"], "persistedAfterExit": stock["persistedAfterExit"],
        "stockTerminalOk": terminal["ok"], "providerDispatched": terminal["data"]["providerDispatched"],
        "successorCore": successor.get("coreIdentity"), "simulatedAgeDays": successor.get("simulatedAgeDays"),
        "canonicalResultMatched": successor.get("canonicalResultMatched"),
        "rollbackRefused": rollback.get("refusedBeforeMcp"),
        "lateCollectorWin32Error": rollback.get("lateCollectorWin32Error"),
        "archiveBytesPreserved": rollback.get("archiveBytesPreserved"),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work-parent", type=Path)
    parser.add_argument("--assets", type=Path, help="local copies of official core and runner assets")
    parser.add_argument("--successor", type=Path, help="optional direct Unica B binary")
    parser.add_argument("--receipt", type=Path)
    parser.add_argument("--brief", action="store_true", help="compact receipt on success")
    parser.add_argument("--attached", action="store_true", help="run the successor with a captured daemon log")
    args = parser.parse_args()
    normal_windows_process_for_fixture()
    target = {("Windows", "amd64"): "win-x64", ("Linux", "x86_64"): "linux-x64",
              ("Darwin", "arm64"): "darwin-arm64"}[(platform.system(), platform.machine().lower())]
    report = {"target": target}
    completed = False
    try:
        if os.name == "nt":
            # The sealed origin intentionally refuses ordinary directory
            # cleanup. The hosted runner disposes of the test volume.
            fixture = contextlib.nullcontext(tempfile.mkdtemp(prefix="stock-3392-", dir=args.work_parent))
        else:
            fixture = tempfile.TemporaryDirectory(prefix="stock-3392-", dir=args.work_parent)
        with fixture as directory:
            root = Path(directory).resolve()
            report["fixtureName"] = root.name
            make_private_windows_fixture(root)
            a, report["hashes"] = stock_binary(root / "stock", target, args.assets)
            report["runner"] = stock_runner(root / "stock", args.assets)
            env = isolated_environment(root)
            project = workspace(root, env)
            identity = core_identity(a, project, env)
            outcome = start(a, project, env, identity, read_a)
            namespace = Path(env["UNICA_PROVIDER_STATE_DIR"]) / ("daemon-p5-" + identity)
            terminal_file = namespace / "tasks" / (outcome["taskId"] + ".json")
            assert sha(terminal_file.read_bytes()) == outcome["taskSha256"]
            assert not (project / ".local" / "probe").exists()
            assert not any((project / "no-platform").iterdir())
            report["stockA"] = dict(outcome, coreIdentity=identity, frontendExitCode=0,
                                    daemonExited=True, persistedAfterExit=True)
            if args.successor:
                report["successorB"] = upgrade(a, args.successor.resolve(), project, env,
                                               identity, outcome, attached=args.attached)
        completed = True
        return 0
    finally:
        encoded = json.dumps(report, ensure_ascii=False, indent=2)
        if args.receipt:
            args.receipt.write_text(encoded + "\n", encoding="utf-8")
        print(json.dumps(brief(report), ensure_ascii=False) if args.brief and completed else encoded)


if __name__ == "__main__":
    raise SystemExit(main())
