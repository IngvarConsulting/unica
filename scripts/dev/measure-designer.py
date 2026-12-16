#!/usr/bin/env python3
"""Measure a Designer F5 cycle over public Unica MCP on a fresh Windows fixture.

python scripts/dev/measure-designer.py --plugin PLUGIN --platform 8.5.4.2028 --work NEW_DIRECTORY --blocks 2

Requires an interactive Windows desktop, Git, 1C and a plugin with linked launch.
The directory must not exist. Keep the generated project and file database private.
One warm-up per path precedes balanced blocks of four cycles. Times are milliseconds.
Only Unica operates the agent. Its bundled runner supplies read-only observations.
A launches normally, B uses the same push and launch operations with prepareLaunch
and afterPush. The two paths also differ in validation before the client starts.
See CONTRIBUTING.md for the timing boundaries.
"""

from __future__ import annotations

import argparse
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import queue
import re
import shutil
import statistics
import subprocess
import sys
import threading
import time
from contextlib import contextmanager

FIXTURE = (Path(__file__).resolve().parents[2] / "tests/fixtures/formats"
           / "platform_xml/2.22/empty_configuration/src")
CLOCK = time.perf_counter
LIMIT = 120
MODULE = """Процедура ПриНачалеРаботыСистемы()
    ЗаписатьМеткуЗамера("{enter}");
    ПодключитьОбработчикОжидания("ПервыйОтветЗамера", 0.1, Истина);
КонецПроцедуры

Процедура ПервыйОтветЗамера() Экспорт
    ЗаписатьМеткуЗамера("{answer}");
    ПодключитьОбработчикОжидания("КонецЗамера", 0.4, Истина);
КонецПроцедуры

Процедура ЗаписатьМеткуЗамера(Путь)
    Запись = Новый ЗаписьТекста(Путь, КодировкаТекста.UTF8);
    Запись.ЗаписатьСтроку("{marker}");
    Запись.Закрыть();
КонецПроцедуры

Процедура КонецЗамера() Экспорт
    ЗавершитьРаботуСистемы(Ложь);
КонецПроцедуры
"""


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def ms(start, end):
    return round((end - start) * 1000, 3)


def edit(work, marker):
    module = work / "project/src/Ext/ManagedApplicationModule.bsl"
    text = MODULE.format(enter=work / "enter.txt", answer=work / "answer.txt", marker=marker)
    module.write_bytes(text.replace("\n", "\r\n").encode("utf-8-sig"))


def provision(work, platform):
    require(re.fullmatch(r"\d+\.\d+\.\d+\.\d+", platform), "expected a platform build")
    require(not any(c in str(work) for c in '";\r\n'), "unsafe fixture path")
    work.mkdir(parents=True, exist_ok=False)
    project = work / "project"
    shutil.copytree(FIXTURE, project / "src")
    edit(work, "F5000000")
    config = {
        "workPath": ".build", "format": "DESIGNER",
        "source-set": [{"name": "main", "type": "CONFIGURATION", "path": "src"}],
        "tools": {"platform": {"version": platform, "strict": True}},
    }
    local = {"infobases": {"origin": {"connection": "File=" + str(work / "db")}}}
    for name, value in [("v8project.yaml", config), ("v8project.local.yaml", local)]:
        (project / name).write_text(json.dumps(value, ensure_ascii=False), encoding="utf8")
    (project / ".gitignore").write_text("/.build/\n/.local/\n/v8project.local.yaml\n")
    state = work / "provider"
    state.mkdir()
    temp = work / "tmp"
    temp.mkdir()
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    # The daemon may still be draining after stdio closes. Keep its temporary
    # files with the disposable project for the full lifetime of its processes.
    env.update(TMP=str(temp), TEMP=str(temp), UNICA_PROVIDER_STATE_DIR=str(state),
               UNICA_DAEMON_IDLE_GRACE_MS="2500",
               UNICA_WORKSPACE_SERVICE_IDLE_SECS="5", UNICA_ERROR_REPORTING="0",
               V8_RUNNER_STATE_DIR=str(work / "agent-state"),
               GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
               GIT_CEILING_DIRECTORIES=str(work))
    for args in (["init", "-q", "--template="],
                 ["-c", "core.autocrlf=false", "add", "src", "v8project.yaml", ".gitignore"]):
        subprocess.run(["git", *args], cwd=project, env=env, timeout=30, check=True,
                       capture_output=True)
    return env


class Designer:
    """One stdio host and one project for the entire series."""

    def __init__(self, process, project):
        self.process = process
        self.project = project
        self.seq = 0
        self.inbox = queue.Queue()
        threading.Thread(target=self.read, daemon=True).start()
        self.request("initialize", {
            "protocolVersion": "2025-06-18",
            "capabilities": {"roots": {"listChanged": False}},
            "clientInfo": {"name": "unica-designer", "version": "0.10.3"},
        })
        self.send(method="notifications/initialized", params={})

    def read(self):
        try:
            for line in self.process.stdout:
                self.inbox.put(line)
        finally:
            self.inbox.put(None)

    def send(self, **fields):
        data = json.dumps({"jsonrpc": "2.0", **fields}).encode()
        self.process.stdin.write(data + b"\n")
        self.process.stdin.flush()

    def request(self, method, params):
        self.seq += 1
        self.send(id=self.seq, method=method, params=params)
        deadline = CLOCK() + LIMIT
        while True:
            try:
                line = self.inbox.get(timeout=max(0, deadline - CLOCK()))
            except queue.Empty:
                raise RuntimeError("MCP response timeout") from None
            require(line, "MCP closed before replying")
            reply = json.loads(line)
            if reply.get("method") == "roots/list":
                root = {"uri": self.project.as_uri(), "name": self.project.name}
                self.send(id=reply["id"], result={"roots": [root]})
            elif "method" not in reply and reply.get("id") == self.seq:
                require("result" in reply, "MCP request failed")
                return reply["result"]

    def call(self, tool, args):
        response = self.request("tools/call", {"name": "unica." + tool, "arguments": args})
        value = response.get("structuredContent") or json.loads(response["content"][0]["text"])
        require(value.get("ok") is True, f"{tool} refused")
        return value["data"]

    def run(self, op, args, dry=False):
        deadline = CLOCK() + LIMIT
        data = self.call("run", {"op": op, "args": args, "dryRun": dry})
        task = data.get("task")
        if task:
            while True:
                require(CLOCK() < deadline, f"{op} task timeout")
                data = self.call("task.result", {"taskId": task["taskId"], "waitMs": 5000})
                if data.get("task", {}).get("status") not in ("working", "queued"):
                    break
        require(data.get("op") == op and data.get("dryRun") is dry, f"unexpected {op} result")
        return data


@contextmanager
def session(binary, project, env):
    with (project.parent / "mcp.stderr").open("xb") as errors:
        proc = subprocess.Popen([binary], cwd=project, env=env, stdin=subprocess.PIPE,
                                stdout=subprocess.PIPE, stderr=errors)
        try:
            yield Designer(proc, project)
        finally:
            proc.stdin.close()
            proc.wait(timeout=30)
            proc.stdout.close()


def identity(data, attached):
    matches = [a for a in data["agents"] if a.get("this_project") is True]
    require(len(matches) == 1, "expected one project agent")
    a = matches[0]
    require(a.get("attached") is attached and a.get("connected") is False
            and a.get("closing") is False and not a.get("busy"), "unexpected agent state")
    require(len(a.get("holders", [])) == 1, "expected one daemon holder")
    holder = a["holders"][0]
    pids = (a["keeper_pid"], a["agent_pid"], holder["pid"])
    require(a["key"] and all(type(p) is int and p > 0 for p in pids), "invalid agent identity")
    return (a["key"], *pids, holder.get("started_at"))


def status(runner, project, env, attached):
    result = subprocess.run(
        [runner, "--config", "v8project.yaml", "--infobase", "origin",
         "--json-message", "agent", "status"],
        cwd=project, env=env, capture_output=True, timeout=20, check=True)
    value = json.loads(result.stdout)
    require(value.get("ok"), "agent status failed")
    return identity(value["data"], attached)


def partial(data):
    steps = data["steps"]
    require(len(steps) == 1 and steps[0].get("sourceSet") == "main"
            and steps[0].get("mode") == "partial" and steps[0].get("files") == 1,
            "expected exactly one changed main file")


def update(host, linked=False, *, warm=False):
    start = CLOCK()
    args = {"sourceSet": "main"}
    preview = host.run("push", args, dry=True)
    partial(preview["plan"])
    if linked:
        args = {**args, "prepareLaunch": True}
    planned = CLOCK()
    data = host.run("push", args)
    done = CLOCK()
    partial(data)
    require(data.get("appliesDatabaseConfiguration") is True, "push was not applied")
    agent = data.get("agent", {})
    require(agent.get("kept") is True, "no retained agent")
    if not warm:
        require(agent.get("heldByUnica") is True and agent.get("reused") is True
                and agent.get("holders") == 1, "daemon did not retain the same agent")
    receipt = data.get("launchReceipt")
    require((isinstance(receipt, str) and bool(receipt)) if linked else receipt is None,
            "unexpected launch receipt")
    return receipt, ms(start, planned), ms(planned, done)


@contextmanager
def thin_client(pid):
    """Observe the process returned by launch, without controlling its lifetime."""
    api = ctypes.WinDLL("kernel32", use_last_error=True)
    api.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    api.OpenProcess.restype = wintypes.HANDLE
    api.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
    api.WaitForSingleObject.restype = wintypes.DWORD
    api.CloseHandle.argtypes = [wintypes.HANDLE]
    api.QueryFullProcessImageNameW.argtypes = [wintypes.HANDLE, wintypes.DWORD,
                                              wintypes.LPWSTR, ctypes.POINTER(wintypes.DWORD)]
    require(type(pid) is int and pid > 0, "missing client PID")
    handle = api.OpenProcess(0x101000, False, pid)  # synchronize + query limited information
    require(handle, "cannot observe client")
    try:
        buf = ctypes.create_unicode_buffer(32768)
        size = wintypes.DWORD(len(buf))
        require(api.QueryFullProcessImageNameW(handle, 0, buf, ctypes.byref(size))
                and Path(buf.value).name.lower() == "1cv8c.exe", "unexpected launched client")
        try:
            yield
        finally:
            # A rejected observation must not abandon the self-closing client.
            outcome = api.WaitForSingleObject(handle, LIMIT * 1000)
        require(outcome == 0, "client did not exit")
    finally:
        api.CloseHandle(handle)


def observe(path, expected, deadline):
    while CLOCK() < deadline:
        try:
            marker = path.read_text(encoding="utf-8-sig").strip()
        except (OSError, UnicodeError):
            marker = ""
        if marker:
            require(marker == expected, "client returned a different version")
            return CLOCK()
        time.sleep(0.005)
    raise RuntimeError("no fresh response from the module")


def cycle(host, work, read_status, index, linked):
    marker = f"F5{2 * index:06d}"
    edit(work, marker)
    receipt, preview, push = update(host, linked)
    read_status(True)
    enter, answer = work / "enter.txt", work / "answer.txt"
    enter.unlink(missing_ok=True)
    answer.unlink(missing_ok=True)
    args = {"clientMode": "thin"}
    if linked:
        args["afterPush"] = receipt
    start = CLOCK()
    launched = host.run("launch", args)
    returned = CLOCK()
    with thin_client(launched["pid"]):
        read_status(linked)
        checked = CLOCK()
        require(not enter.exists() and not answer.exists(), "client entered before status check")
        entered = observe(enter, marker, start + LIMIT)
        ready = observe(answer, marker, start + LIMIT)
    exited = CLOCK()
    read_status(linked)
    edit(work, f"F5{2 * index + 1:06d}")
    _, next_preview, next_push = update(host)
    read_status(True)
    return dict(index=index, linked=linked, attached=linked, preview=preview, push=push,
                launch=ms(start, returned), status=ms(returned, checked),
                enter=ms(start, entered), tail=ms(returned, ready), ready=ms(start, ready),
                exit=ms(ready, exited), next_preview=next_preview, next_push=next_push,
                ready_plus_push=round(ms(start, ready) + next_push, 3))


def schedule(blocks):
    return "AB" + "".join("ABBA" if i % 2 == 0 else "BAAB" for i in range(blocks))


def summary(rows):
    measured = [r for r in rows if not r["warmup"]]
    ordinary = [r for r in measured if not r["linked"]]
    linked = [r for r in measured if r["linked"]]
    require(ordinary and len(ordinary) == len(linked), "unbalanced observations")
    result = {}
    for key in ("preview", "push", "launch", "status", "enter", "tail", "ready",
                "exit", "next_preview", "next_push", "ready_plus_push"):
        groups = {}
        for name, group in [("ordinary", ordinary), ("linked", linked)]:
            values = [r[key] for r in group]
            groups[name] = dict(median=round(statistics.median(values), 3),
                                min=min(values), max=max(values))
        groups["delta"] = round(groups["linked"]["median"] - groups["ordinary"]["median"], 3)
        result[key] = groups
    return result


def measure(plugin, work, platform, blocks):
    folder = plugin / "bin/win-x64"
    binary = folder / "unica.exe"
    runner = folder / "v8-runner-windows-x86_64/v8-runner.exe"
    hashes = {}
    for path in (binary, runner):
        with path.open("rb") as stream:
            hashes[path.name] = hashlib.file_digest(stream, "sha256").hexdigest()
    project = work / "project"
    env = provision(work, platform)
    env["UNICA_PLUGIN_ROOT"] = str(plugin)
    rows = []
    with session(binary, project, env) as host:
        catalog = json.dumps(host.call("run", {}))
        require('"prepareLaunch"' in catalog and '"afterPush"' in catalog,
                "plugin does not advertise linked launch")
        print("Creating synthetic database", file=sys.stderr, flush=True)
        host.run("infobase.create", {}, dry=True)
        host.run("infobase.create", {})
        edit(work, "F5000001")
        update(host, warm=True)
        # The first retained command schedules the daemon's hold asynchronously.
        edit(work, "F5000002")
        update(host)
        original = status(runner, project, env, True)

        def read_status(attached):
            require(status(runner, project, env, attached) == original,
                    "agent, keeper or holder changed")

        with (work / "cycles.jsonl").open("x", encoding="utf8") as stream:
            for index, mode in enumerate(schedule(blocks), start=2):
                row = cycle(host, work, read_status, index, mode == "B")
                row["warmup"] = index < 4
                rows.append(row)
                print(json.dumps(row), file=stream, flush=True)
                print(mode, row["ready"], row["next_push"], file=sys.stderr, flush=True)
    return dict(platform=platform, sha256=hashes, per_mode=blocks * 2,
                warmups=2, order=schedule(blocks)[2:], milliseconds=summary(rows))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--plugin", required=True, type=Path)
    parser.add_argument("--platform", required=True)
    parser.add_argument("--work", required=True, type=Path)
    parser.add_argument("--blocks", type=int, default=2)
    args = parser.parse_args()
    if os.name != "nt" or not 1 <= args.blocks <= 100:
        parser.error("requires Windows and 1 to 100 blocks")
    report = measure(args.plugin.resolve(), args.work.resolve(), args.platform, args.blocks)
    text = json.dumps(report, indent=2)
    (args.work / "summary.json").write_text(text + "\n", encoding="utf8")
    print(text)


if __name__ == "__main__":
    main()
