"""Сервер unica по stdio: запускается штатным загрузчиком плагина, как у пользователя, но в своей папке состояния."""

from __future__ import annotations

import contextlib
import json
import os
import queue
import re
import shutil
import signal
import subprocess
import tempfile
import threading
import time
import weakref
from pathlib import Path
from typing import Any

from .release import Plugin

WIN = os.name == "nt"
# Что серверу нужно от системы. Остальное окружение пользователя не передаётся: ядро и движки уже скачаны.
SYSTEM = ("PATH", "SystemRoot", "SYSTEMDRIVE", "windir", "ProgramData", "ProgramFiles", "PATHEXT", "COMSPEC", "USERNAME", "PROCESSOR_ARCHITECTURE", "NUMBER_OF_PROCESSORS")
SLOW = "время прогона вышло, сервер отвечает слишком долго"
IDLE = 3_600_000    # мс, больше unica не принимает: сам от безделья демон за прогон не уходит


def clean_env(home: Path, plugin: Plugin, workspace: Path) -> dict[str, str]:
    """Окружение без настроек пользователя: свой каталог состояния, свои временные файлы, отчёты об ошибках выключены."""
    (home / "tmp").mkdir(parents=True, exist_ok=True)
    env = {k: os.environ[k] for k in SYSTEM if k in os.environ}
    env |= {k: str(home) for k in ("HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA")} | {k: str(home / "tmp") for k in ("TEMP", "TMP", "TMPDIR")}
    env |= {"UNICA_ERROR_REPORTING": "0", "UNICA_RUNTIME_CACHE_DIR": str(plugin.runtime), "UNICA_PROVIDER_STATE_DIR": str(home / "state"), "UNICA_DAEMON_IDLE_GRACE_MS": str(IDLE),
            "UNICA_HOST_CONTEXT_REQUIRED": "1", "CLAUDE_PROJECT_DIR": str(workspace)}
    if not WIN:
        env["LC_ALL"] = "C.UTF-8"
    return env


def remove(path: Path) -> None:
    """Удалить временную папку. Windows отпускает файлы завершённого процесса не сразу, поэтому попыток несколько."""
    for wait in (0, 0, 0.5, 1, 3):
        time.sleep(wait)
        shutil.rmtree(path, ignore_errors=True)
        if not path.exists():
            return
        for p in path.rglob("*") if WIN else ():    # объекты git доступны только для чтения, такие Windows не удаляет
            with contextlib.suppress(OSError):
                p.chmod(0o600)
    print(f"Временная папка не удалилась: {path}")


# ─────────────────────────── процессы ───────────────────────────────────────

def crashed(code: Any) -> bool:
    """Код возврата упавшей программы: сигнал, паника Rust или исключение Windows. Обычный отказ - это 1 или 2."""
    return isinstance(code, int) and (code < 0 or code == 101 or code >= 0xC0000000)


def image(pid: int) -> str:
    """Файл программы живого процесса. Пусто - такого процесса нет."""
    if not WIN:
        with contextlib.suppress(OSError):
            return os.readlink(f"/proc/{pid}/exe").removesuffix(" (deleted)")
        return "" if Path("/proc/self/exe").exists() else subprocess.run(["ps", "-o", "comm=", "-p", str(pid)], capture_output=True, text=True, timeout=30).stdout.strip()
    import ctypes
    from ctypes import wintypes
    k = ctypes.WinDLL("kernel32")
    k.OpenProcess.restype, k.OpenProcess.argtypes = wintypes.HANDLE, (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
    k.GetExitCodeProcess.argtypes = (wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD))
    k.QueryFullProcessImageNameW.argtypes = (wintypes.HANDLE, wintypes.DWORD, wintypes.LPWSTR, ctypes.POINTER(wintypes.DWORD))
    k.CloseHandle.argtypes = (wintypes.HANDLE,)
    h = k.OpenProcess(0x1000, False, pid)    # PROCESS_QUERY_LIMITED_INFORMATION
    if not h:
        return ""
    try:
        code, size, name = wintypes.DWORD(), wintypes.DWORD(32768), ctypes.create_unicode_buffer(32768)
        if not k.GetExitCodeProcess(h, ctypes.byref(code)) or code.value != 259:    # STILL_ACTIVE
            return ""
        return name.value if k.QueryFullProcessImageNameW(h, 0, name, ctypes.byref(size)) else "?"
    finally:
        k.CloseHandle(h)


class Exit:
    """Чем кончил чужой процесс. В Windows его код виден, пока открыт дескриптор; в Linux - пока родитель не забрал его сам."""

    def __init__(self, pid: int):
        self.pid, self.handle = pid, None
        if WIN:
            import ctypes
            from ctypes import wintypes
            self.k = ctypes.WinDLL("kernel32")
            self.k.OpenProcess.restype, self.k.OpenProcess.argtypes = wintypes.HANDLE, (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
            self.k.GetExitCodeProcess.argtypes, self.k.CloseHandle.argtypes = (wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)), (wintypes.HANDLE,)
            self.handle = self.k.OpenProcess(0x1000, False, pid)

    def code(self) -> int | None:
        """Код выхода. None - узнать нельзя либо процесс ещё жив."""
        if self.handle:
            from ctypes import byref, wintypes
            code = wintypes.DWORD()
            return code.value if self.k.GetExitCodeProcess(self.handle, byref(code)) and code.value != 259 else None
        with contextlib.suppress(OSError, ValueError, IndexError):    # Z - завершился, но не забран: последнее поле - его код в виде waitpid
            state, *rest = Path(f"/proc/{self.pid}/stat").read_text(encoding="utf-8", errors="replace").rpartition(")")[2].split()
            return os.waitstatus_to_exitcode(int(rest[-1])) if state == "Z" else None
        return None

    def close(self) -> None:
        if self.handle:
            self.k.CloseHandle(self.handle)
            self.handle = None


def ended(e: Exit) -> int | None:
    """Код процесса, которого уже нет в списке. None - узнать не удалось. В Linux программа пропадает чуть раньше, чем виден её код."""
    end = time.monotonic() + LATE
    while (code := e.code()) is None and time.monotonic() < end:
        time.sleep(0.02)
    return code


def _family(pid: int) -> list[int]:
    """Процесс и все его потомки: движки переживают завершение своего демона."""
    out = subprocess.run(["ps", "-eo", "pid=,ppid="], capture_output=True, text=True, timeout=30).stdout.split()
    kids: dict[int, list[int]] = {}
    for a, b in zip(out[::2], out[1::2]):
        kids.setdefault(int(b), []).append(int(a))
    todo, seen = [pid], []
    while todo:
        p = todo.pop()
        seen.append(p)
        todo += kids.get(p, [])
    return seen


def shared(path: Path) -> bytes:
    """Прочитать файл, который держит другой процесс. Демон открывает свой endpoint.json с правом удаления,
    и обычное открытие в Windows получает отказ: общий доступ на удаление надо разрешить явно."""
    if not WIN:
        return path.read_bytes()
    import ctypes
    import msvcrt
    from ctypes import wintypes
    create = ctypes.WinDLL("kernel32", use_last_error=True).CreateFileW
    create.restype, create.argtypes = wintypes.HANDLE, (wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, wintypes.LPVOID, wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE)
    h = create(str(path), 0x80000000, 7, None, 3, 0x80, None)    # GENERIC_READ, READ|WRITE|DELETE, OPEN_EXISTING
    if h == wintypes.HANDLE(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())
    with os.fdopen(msvcrt.open_osfhandle(h, os.O_RDONLY), "rb") as f:
        return f.read()


def daemons(home: Path) -> dict[int, str]:
    """Живые демоны этой папки состояния: номер процесса и файл программы.

    Номер из забытого файла мог достаться чужому процессу, поэтому берутся только программы с именем unica."""
    out = {}
    for f in (home / "state").glob("daemon*/endpoint.json"):
        try:
            pid = int(json.loads(shared(f))["pid"])
        except (OSError, ValueError, KeyError, TypeError):
            continue
        name = image(pid)
        if re.match(r"(?i)unica", re.split(r"[/\\]", name)[-1]):
            out[pid] = name
    return out


def kill_daemon(home: Path) -> None:
    """Остановить демона, запущенного в этой папке состояния, вместе с движками: он общий для сеансов и сам не уходит."""
    for pid in daemons(home):
        if WIN:
            subprocess.run(["taskkill", "/F", "/T", "/PID", str(pid)], capture_output=True, timeout=60)
            continue
        for p in _family(pid):
            with contextlib.suppress(OSError):
                os.kill(p, signal.SIGKILL)


class Down(RuntimeError):
    """Программа упала или зависла: это не сбой проверки, и повтором прогона он не снимается."""


def command(argv: list[str], env: dict[str, str], cwd: Path, timeout: float = 60) -> subprocess.CompletedProcess:
    """Команда с пределом времени. Дольше предела или с кодом падения - Down."""
    name = " ".join([Path(argv[0]).stem, *argv[1:3]])
    left = Server.until - time.monotonic()
    if left <= 0:
        raise Down(f"{name}: время прогона вышло, команда не запускалась")
    limit = min(timeout, max(left, 1))
    # Вывод идёт в файлы: канал унаследовал бы демон, которого команда запускает, и чтение ждало бы его выхода.
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        p = subprocess.Popen(argv, env=env, cwd=cwd, stdout=out, stderr=err, stdin=subprocess.DEVNULL)
        try:
            code = p.wait(limit)
        except subprocess.TimeoutExpired as exc:
            p.kill()
            p.wait(10)
            raise Down(f"{name}: команда не завершилась за {limit:.0f} с") from exc
        said, wrong = ((f.seek(0), f.read())[1].decode("utf-8", "replace").replace("\r\n", "\n") for f in (out, err))
    if crashed(code):
        raise Down(f"{name}: команда упала, код {code}: {(wrong or said)[-500:]}")
    return subprocess.CompletedProcess(argv, code, said, wrong)


# ─────────────────────────── сервер MCP ─────────────────────────────────────

def busy(r: dict[str, Any]) -> bool:
    """Машина занята, и демон не успел: вызов не выполнен, и отказ сам просит его повторить."""
    data = (r.get("_rpc") or {}).get("data")
    return any(isinstance(d, dict) and (d.get("code") in ("task_transport_failed", "submit_not_delivered") or d.get("detailCode") == "backend_busy") for d in [data, *(r.get("diagnostics") or [])]) or starved(str(r.get("summary")))


def unheard(r: dict[str, Any]) -> bool:
    """Вызов остался без ответа инструмента: сервер завершился, молчит или так и не нашёл для вызова времени."""
    return busy(r) or (r.get("_rpc") or {}).get("code") == 0


def halted(r: dict[str, Any]) -> bool:
    """Вызов сорвался из-за самого прогона: машина занята, задание не уложилось в срок сканера или пропало вместе с демоном, который остановился по правилам.
    О программе он не говорит ничего."""
    return busy(r) or bool(r.get("_halted"))


def starved(text: str) -> bool:
    """Демон не уложился в свой срок: не поднялся вовремя либо остановился сам, не успев записать состояние на диск."""
    return bool(re.search(r"may be repeated as is|did not (answer|become ready) (in time|within)|exited before readiness|startup deadline expired|submission rejected: (store_|overloaded)", text))


def working(r: dict[str, Any], *also: str) -> str:
    """Номер задания, которое ещё не закончено или находится в состоянии из also; пусто - ответ окончательный."""
    data = r.get("data")
    task = data.get("task") if isinstance(data, dict) else None
    if isinstance(task, dict) and task.get("status"):
        return str(task.get("taskId") or "") if task["status"] in ("queued", "submitted", "working", *also) else ""
    if "still working" not in f"{r.get('summary')} {str(r.get('_text'))[:200]}":
        return ""
    found = re.search(r'"taskId"\s*:\s*"([\w-]+)"', json.dumps(r.get("next"), ensure_ascii=False) + str(r.get("_text")))
    return found[1] if found else ""


PAUSE, BUSY = 1, 60    # секунд между повторами вызова, о которых просит сам сервер, и на все повторы
CANCEL = 30    # секунд, чтобы отменённое задание остановилось
LATE = 1    # секунд на то, чтобы стал виден код завершившегося процесса


class Server:
    until = float("inf")    # когда кончается время прогона: дальше сервер считается зависшим
    cancelled = False
    running: "weakref.WeakSet[Server]" = weakref.WeakSet()

    @classmethod
    def cancel(cls) -> None:
        """Прогон отменён: на уборку остаются секунды, поэтому серверы завершаем, а новые не запускаем."""
        cls.cancelled, cls.until = True, 0
        for sv in list(cls.running):
            sv.p.kill()

    def __init__(self, plugin: Plugin, home: Path, workspace: Path, argv: list[str] | None = None):
        if Server.cancelled:
            raise Down("прогон отменён")
        self.plugin, self.home, self.workspace, env = plugin, home, workspace, clean_env(home, plugin, workspace)
        self.log = open(home / "stderr.log", "ab")
        self.lock, self.waiting, self.n, self.events, self.dead = threading.Lock(), {}, 0, [], False
        self.silent = 0    # сколько вызовов подряд осталось без ответа
        self.junk: list[str] = []
        self.answers = 0
        self.daemons: dict[int, int] = {}    # свои демоны и сколько ответов было, когда их увидели
        self.exits: dict[int, Exit] = {}    # и чем они кончили
        self.lost: list[str] = []    # демоны, которые упали
        self.left = 0    # сколько демонов остановилось самих по своим правилам
        self.gone: set[int] = set()    # демоны, которых больше нет
        self.watching = threading.Lock()
        self.repeated = 0    # сколько раз сервер просил повторить вызов
        self.starved: set[int] = set()    # живые демоны, при которых не хватило времени: такого сервер снимает, иногда и не сразу
        self.p = subprocess.Popen(argv or plugin.command, cwd=workspace, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.log)
        Server.running.add(self)
        threading.Thread(target=self._read, daemon=True).start()
        self.info = self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "unica-map", "version": "1"}}).get("result") or {}
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def _read(self) -> None:
        with self.p.stdout as out:
            for line in out:
                try:
                    m = json.loads(line)
                except ValueError:
                    m = None
                if not isinstance(m, dict) or "method" not in m and not isinstance(m.get("result"), dict) and not isinstance(m.get("error"), dict):
                    self.junk.append(line.decode("utf-8", "replace")[:300])
                    continue
                with self.lock:
                    box = self.waiting.pop(m.get("id"), None) if "method" not in m else None
                    if "method" not in m:    # и опоздавший ответ значит, что сервер жив
                        self.silent = 0
                box.put(m) if box else self.events.append(m)
        with self.lock:
            self.dead = True
            rest, self.waiting = list(self.waiting.values()), {}
        for box in rest:
            box.put(self._gone())

    @staticmethod
    def _gone() -> dict[str, Any]:
        return {"error": {"code": 0, "message": "процесс unica завершился"}, "dead": True}

    def send(self, message: dict[str, Any]) -> None:
        with self.lock, contextlib.suppress(OSError, ValueError):    # процесс уже завершился: это покажет следующий вызов
            self.p.stdin.write((json.dumps(message, ensure_ascii=False) + "\n").encode("utf-8"))
            self.p.stdin.flush()

    def halt(self, why: str) -> None:
        with contextlib.suppress(ValueError):
            self.log.write(f"{why}, сканер его остановил\n".encode())
            self.log.flush()
        self.p.kill()

    def rpc(self, method: str, params: dict[str, Any] | None = None, timeout: float = 90) -> dict[str, Any]:
        """Ответ сервера; silent - не дождались, dead - процесс завершился. Вызовы идут и из нескольких потоков сразу."""
        left = Server.until - time.monotonic()
        if left <= 0 and self.alive():    # отвечает, но так медленно, что прогон не закончить
            self.silent += 1
            self.halt(SLOW)
            return {"error": {"code": 0, "message": SLOW}, "silent": True}
        box: queue.Queue = queue.Queue()
        with self.lock:
            if self.dead:
                return self._gone()
            self.n += 1
            i = self.n
            self.waiting[i] = box
        self.send({"jsonrpc": "2.0", "id": i, "method": method, "params": params or {}})
        limit = min(timeout, max(left, 1))
        try:
            return box.get(timeout=limit)
        except queue.Empty:
            with self.lock:
                self.waiting.pop(i, None)
                self.silent += 1
                twice, over = self.silent > 1, time.monotonic() > Server.until
            if (twice or over) and self.alive():    # завис: дальше каждый вызов ждал бы столько же
                self.halt(SLOW if over else "сервер дважды подряд не ответил")
            return {"error": {"code": 0, "message": f"нет ответа за {limit:.0f} с"}, "silent": True}

    def tool(self, name: str, args: dict[str, Any], timeout: float = 90) -> dict[str, Any]:
        """Ответ инструмента: structuredContent, текст блоков в «_text», признак isError в «_bad», «_both» - есть structuredContent, и текст его только повторяет."""
        r = self.rpc("tools/call", {"name": f"unica.{name}", "arguments": args}, timeout)
        if "error" in r:
            return {"ok": False, "summary": r["error"].get("message", ""), "_rpc": r["error"], "_bad": True}
        r = r["result"]
        self.answers += 1
        text = "\n".join(b.get("text", "") for b in r.get("content") or [])
        out = r.get("structuredContent")
        both = out is not None
        if out is None and text:
            head = text.split("\n", 1)[0]
            try:
                out = json.loads(head)
            except ValueError:
                out = {"ok": not r.get("isError")}
        return dict(out or {}, _text=text, _bad=bool(r.get("isError")), _both=both)

    def ask(self, name: str, args: dict[str, Any], timeout: float = 90) -> dict[str, Any]:
        """То же, но если занятый сервер сам просит повторить вызов, повторить его."""
        end = time.monotonic() + BUSY
        while busy(r := self.tool(name, args, timeout)) and time.monotonic() < end:
            self.repeated += 1
            if starved(str(r.get("summary"))):
                self.starved |= daemons(self.home).keys()    # пропавший раньше жалобы мог и упасть
            time.sleep(PAUSE)
        return r

    def call(self, name: str, args: dict[str, Any], timeout: float = 90) -> dict[str, Any]:
        """То же, но если работа ушла в фон, дождаться её итога: «Task is still working» приходит с ok: true.

        Задание могло закончиться, пока уходило в фон: тогда приходит «Task completed» без итога, и за ним надо сходить один раз."""
        self.watch()
        gone = set(self.gone)
        r, end = self.ask(name, args, timeout), time.monotonic() + timeout
        if name in ("task.get", "task.cancel"):    # спрашивают о самом задании
            return r
        if name != "task.result" and (task := working(r, "completed")):
            r = self.ask("task.result", {"taskId": task, "waitMs": 2000}, timeout)
        while task := working(r):
            if time.monotonic() > end:
                r = self.drop(task, timeout)
                break
            time.sleep(0.05)
            r = self.ask("task.result", {"taskId": task, "waitMs": 2000}, timeout)
        return {**r, "_halted": True} if self.orphaned(r, gone) else r

    def orphaned(self, r: dict[str, Any], before: set[int]) -> bool:
        """Отказало само задание, а за время вызова демон остановился с кодом 0: новый демон чужие задания не продолжает."""
        if r.get("ok") or not any(isinstance(d, dict) and str(d.get("code")).startswith("task_") for d in r.get("diagnostics") or []):
            return False
        self.watch()
        return any(ended(self.exits[p]) == 0 for p in self.gone - before)

    def drop(self, task: str, timeout: float) -> dict[str, Any]:
        """Срок вышел: отменить задание и дождаться его конца, иначе оно допишет файлы уже в следующую проверку. Успело закончиться само - это его итог."""
        self.ask("task.cancel", {"taskId": task}, CANCEL)
        end = time.monotonic() + CANCEL
        while (left := working(r := self.ask("task.result", {"taskId": task, "waitMs": 2000}, CANCEL))) and time.monotonic() < end:
            time.sleep(0.05)
        if left or "cancelled" in json.dumps(r.get("diagnostics")):
            return {"ok": False, "summary": f"задание не закончено за {timeout:.0f} с", "_rpc": {"code": 0}, "_bad": True, "_halted": True}
        return r

    def alive(self) -> bool:
        return not self.dead and self.p.poll() is None

    def tail(self, limit: int = 600) -> str:
        """Почему сервер остановился: последние строки журнала."""
        return (self.home / "stderr.log").read_text(encoding="utf-8", errors="replace").strip()[-limit:]

    def watch(self) -> None:
        """Заметить, что демон пропал сам: работу мог подхватить новый, и по ответам этого не видно.

        Демона, который не успел подготовиться, сервер снимает и запускает заново, это не падение. Поэтому считается
        только тот, при котором уже приходили ответы и сервер не жаловался на нехватку времени.
        Не падение и выход с кодом 0: не сумев подтвердить запись квитанции, демон по правилу unica INV.APP.DAEMON-STORE-FAIL-STOP
        останавливается сам, и сервер поднимает нового. У паники, исключения и снятого процесса код другой."""
        with self.watching:
            now, settled = daemons(self.home), {p for p, n in self.daemons.items() if n < 0}
            for p in now.keys() - (self.exits.keys() - self.gone):    # новому демону мог достаться номер прежнего
                self.exits[p] = Exit(p)
            self.gone = self.exits.keys() - now.keys()
            for p in sorted(settled - now.keys() - self.starved):
                code = ended(self.exits[p])
                self.left += code == 0
                self.lost += [] if code == 0 else [f"демон {p} завершился сам, код {'неизвестен' if code is None else code}"]
            self.daemons = {p: -1 if p in settled or self.answers > self.daemons.get(p, self.answers) else self.answers for p in now}

    def close(self) -> int | None:
        """Закрыть ввод, дождаться выхода и остановить своего демона. None - не вышел сам."""
        code: int | None
        self.watch()    # до выхода сервера: вместе с ним может уйти и демон
        with contextlib.suppress(OSError):
            self.p.stdin.close()
        try:
            code = self.p.wait(15)
        except subprocess.TimeoutExpired:
            self.p.kill()
            self.p.wait(10)
            code = None
        kill_daemon(self.home)
        for x in self.exits.values():
            x.close()
        self.log.close()
        return code


def panics(text: str) -> list[str]:
    """Паника Rust в журнале: процесс после неё мог и остаться."""
    return re.findall(r"(?m)^.*panicked at .*(?:\n(?!thread|note:).+)?", text)[:3]


PROJECT = "format: DESIGNER\nsource-set:\n- name: main\n  type: CONFIGURATION\n  path: src\n- name: ext\n  type: EXTENSION\n  path: ext\n"
OFFLINE = '[providers.v8std]\nnetwork = "deny"\n'
REFERENCE = Path(__file__).resolve().parent.parent / "reference"


def lay(where: Path) -> Path:
    """Рабочая область с эталоном: основная конфигурация в src, расширение в ext."""
    shutil.rmtree(where, ignore_errors=True)
    where.mkdir(parents=True)
    shutil.copytree(REFERENCE / "main", where / "src")
    shutil.copytree(REFERENCE / "ext", where / "ext")
    (where / "v8project.yaml").write_text(PROJECT, encoding="utf-8")
    (where / "unica.local.toml").write_text(OFFLINE, encoding="utf-8")
    return where


_SEEN: dict[str, tuple[int, int, int, bytes]] = {}


def snapshot(root: Path) -> dict[str, bytes]:
    """Содержимое всех файлов. Неизменённые (время, размер, номер файла) не перечитываются."""
    out: dict[str, bytes] = {}
    todo, cut = [str(root)], len(str(root)) + 1
    while todo:
        for e in os.scandir(todo.pop()):
            if e.is_dir(follow_symlinks=False):
                if e.name not in (".git", ".build"):
                    todo.append(e.path)
                continue
            s = os.stat(e.path)
            c = _SEEN.get(e.path)
            if c is None or c[:3] != (s.st_mtime_ns, s.st_size, s.st_ino):
                c = _SEEN[e.path] = (s.st_mtime_ns, s.st_size, s.st_ino, Path(e.path).read_bytes())
            out[e.path[cut:].replace(os.sep, "/")] = c[3]
    return out


def restore(root: Path, was: dict[str, bytes]) -> dict[str, bytes]:
    """Вернуть файлы как были; ответ - что изменилось: путь → новые байты (None - файл удалён)."""
    now, changed = snapshot(root), {}
    for p in now.keys() | was.keys():
        if now.get(p) == was.get(p):
            continue
        changed[p] = now.get(p)
        f = root / p
        if p in was:
            f.parent.mkdir(parents=True, exist_ok=True)
            f.write_bytes(was[p])
        else:
            f.unlink()
    for d, _, _ in os.walk(root, topdown=False):    # пустые каталоги тоже след: от папки Ext зависит ответ
        if ".git" not in Path(d).parts and d != str(root) and not os.listdir(d):
            os.rmdir(d)
    return changed
