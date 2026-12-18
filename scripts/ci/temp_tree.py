"""Удаление временного каталога теста вместе с демонами, которые его держат.

Демон Unica переживает процесс, который его поднял, держит файлы своего
состояния открытыми и, пока хранит квитанции, не выходит и по паузе простоя.
В Unix удаление открытых файлов оставляет процесс живым. Поэтому перед
удалением проверяем владельца демона и ждём завершения. В Windows открытые
файлы могут мешать удалению, поэтому повторяем его до истечения срока.
"""
from __future__ import annotations

import json
import os
import re
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path


def _mac_daemons() -> list[tuple[int, list[str]]]:
    # macOS has no /proc. ps prints argv without quoting, so accept only
    # the daemon's fixed argument layout and verify its endpoint below.
    output = subprocess.run(
        ["ps", "-axww", "-o", "pid=,ucomm=,command="],
        capture_output=True, check=True, timeout=10,
    ).stdout
    found = []
    for line in os.fsdecode(output).splitlines():
        match = re.fullmatch(
            r"\s*(\d+)\s+unica\s+(.*/unica) --daemon --state-root (.+) "
            r"--core-identity ([0-9a-f]+) --idle-grace-ms (\d+)", line,
        )
        if match:
            pid, binary, state, identity, grace = match.groups()
            found.append((int(pid), [binary, "--daemon", "--state-root", state,
                                     "--core-identity", identity, "--idle-grace-ms", grace]))
    return found


def _processes() -> list[tuple[int, str | list[str]]]:
    """(pid, командная строка) всех видимых процессов."""
    if os.name == "nt":
        # The daemon keeps its endpoint file open without read sharing, so the
        # process table, not the state directory, names its pid.
        script = "Get-CimInstance Win32_Process | ForEach-Object { \"$($_.ProcessId)`t$($_.CommandLine)\" }"
        listed = subprocess.run(["powershell", "-NoProfile", "-Command", script],
                                capture_output=True, check=False).stdout.decode("utf-8", "replace")
        found = []
        for line in listed.splitlines():
            pid, _, command = line.partition("\t")
            if pid.strip().isdigit() and command.strip():
                found.append((int(pid), command))
        return found
    if sys.platform == "darwin":
        return _mac_daemons()
    found = []
    for entry in Path("/proc").glob("[0-9]*"):
        try:
            args = os.fsdecode((entry / "cmdline").read_bytes()).rstrip("\0").split("\0")
        except OSError:
            continue
        if args[0]:
            found.append((int(entry.name), args))
    return found


def _holds_tree(pid: int, command: str | list[str], root: Path) -> bool:
    if isinstance(command, str):  # Windows command line from Win32_Process
        return os.path.normcase(str(root)) in os.path.normcase(command)
    def inside(argument: str) -> bool:
        path = Path(argument)
        return path.is_absolute() and path.resolve().is_relative_to(root)

    # Keep argv boundaries from /proc. A workspace mentioned in an
    # unrelated argument does not make the process ours.
    binary = Path(command[0]).name
    if binary == "bsl-analyzer":
        if command[1:2] == ["serve"]:
            return len(command) > 2 and inside(command[2])
        return (len(command) > 6 and
                command[1:6] == ["mcp", "serve", "--profile", "workspace", "--source-dir"]
                and inside(command[6]))
    if binary != "unica":
        return False
    if command[1:3] == ["--workspace-service", "--core-identity"]:
        return len(command) > 5 and command[4] == "--workspace-root" and inside(command[5])
    if (len(command) < 6 or command[1:3] != ["--daemon", "--state-root"]
            or command[4] != "--core-identity" or not re.fullmatch("[0-9a-f]+", command[5])
            or not inside(command[3])):
        return False
    state = Path(command[3])
    record = state / f"daemon-p5-{command[5]}" / "endpoint.json"
    try:
        return json.loads(record.read_bytes())["pid"] == pid
    except (OSError, ValueError, TypeError, KeyError):
        return False


def stop_holders(path: Path | str) -> list[int]:
    """Остановить процессы теста, исключая текущий процесс и родителя."""
    root = Path(path).resolve()
    own = {os.getpid(), os.getppid()}
    stopped = []
    for pid, command in _processes():
        if pid in own or not _holds_tree(pid, command, root):
            continue
        try:
            os.kill(pid, signal.SIGTERM)
        except OSError as error:
            if os.name == "nt" or isinstance(error, ProcessLookupError):
                continue
            raise
        stopped.append(pid)
    return stopped


def _writable_and_retry(function, path, _error) -> None:
    """Windows не удаляет файл только для чтения (`.git`, бинарь движка): снять атрибут и повторить."""
    os.chmod(path, stat.S_IWRITE)
    function(path)


def remove_tree(path: Path | str, timeout: float = 30.0) -> None:
    """Остановить держащие `path` процессы и удалить его, повторяя, пока они не выйдут."""
    stopped = set(stop_holders(path))
    deadline = time.monotonic() + timeout
    # Unix can unlink the entire tree while the daemon still owns its files.
    # A missing endpoint alone is not evidence that the process exited.
    if os.name != "nt":
        while stopped:
            for pid in tuple(stopped):
                try:
                    os.kill(pid, 0)
                except ProcessLookupError:
                    stopped.remove(pid)
            if stopped:
                if time.monotonic() >= deadline:
                    raise TimeoutError(f"процессы временного каталога {path} не завершились: {sorted(stopped)}")
                time.sleep(0.05)
    while True:
        try:
            shutil.rmtree(path, onexc=_writable_and_retry)
            return
        except FileNotFoundError:
            return
        except OSError as error:
            if time.monotonic() >= deadline:
                raise OSError(f"временный каталог {path} не удалён за {timeout:g} с: {error}") from error
            time.sleep(0.25)


@contextmanager
def temp_tree(prefix: str, timeout: float = 30.0) -> Iterator[str]:
    """`tempfile.TemporaryDirectory`, удаление которого ждёт выхода держащего процесса."""
    path = tempfile.mkdtemp(prefix=prefix)
    try:
        yield path
    finally:
        remove_tree(path, timeout)
