"""Учёт проверок: что спросили, что ожидали, что пришло."""

from __future__ import annotations

import contextlib
import fnmatch
import hashlib
import json
import re
import threading
import time
import traceback
from collections import Counter
from collections.abc import Iterator
from pathlib import Path
from typing import Any

from .release import ENGINES, Plugin
from .server import Down, Server, crashed, halted, panics, starved, unheard
from .truth import FOLDER
from .units import table_of

AREAS = {"tool": "Инструмент", "param": "Параметр", "answer": "Формирование ответа", "write": "Запись", "index": "Индекс", "contract": "Протокол", "source": "Самопроверка"}
# Поля, которые есть только у неполного ответа: предупреждения, подсказки, чего не хватило, что показано не до конца, почему проверка check не выполнена, ошибка строки resolve. Исправленная ошибка уносит их с собой, поэтому они не сравниваются: пропажу такого поля сканер не замечает.
SHORTAGE = re.compile(r"(?i)(warnings|hints?|limits|diagnostics|errors|next|missing\w*|unresolved\w*|skipped\w*|incomplete|unparsed|overBudget|cursor|totals\.rest|support\.reason|"
                      r"^data\.(dependencies\[\]\.can|checks\[\]\.reason|items\[\]\.(code|detailCode|message)))$")
# По каким полям сверяются строки двух ответов об одном и том же. Остальные не сравниваются: в новом поле у каждого ответа может стоять своё время или номер.
ROWS = {k: frozenset(v.split()) for k, v in {
    "items": """Indexing LineNumberLength TypeReductionMode Use UseInTotals addressingDimension allowedLength area at autoRecord binding branches callOptions children color comment count declarationLine
         denyIncompleteValues description digits direct directive doc docFields endLine event example export extension fillValue fraction fractions handles inExchangePlan incomplete item keys kind length limits line mainFilter
         master metadataPath methodKind methods mutationCapability name nameColumn otherSections owner parameters props relation required returns schemaVersion seeAlso sign signature synonym template text title type typeText
         types unparsed value variants""",
    "matches": "at column line scope snippet", "totals": "at files kinds matches modules rest " + " ".join(FOLDER), "changes": "at count left path right", "diagnostics": "code field message metadataPath severity validator",
    "changed": "at event", "borrowing": "index at from parentUuid created"}.items()}
# Списки, которые бывают только у удачного ответа: отказ с такими строками - противоречие. components сюда не входит: установка движков, отказав на одном, называет уже поставленные.
FOUND = ("items", "matches", "changes", "chunks", "branches", "validators", "sections")


def hide(text: str) -> str:
    """Без путей этой машины: ответы попадают в карту и в тексты issue."""
    text = re.sub(r'(?<=")(?:[A-Za-z]:|/)[^"\n]*?unica-map-\w+(?:[/\\]+[\w-]+)?', "~", text)    # в кавычках путь может быть с пробелами
    # дальше слово берётся только с начала: из середины длинного слова поиск начинался бы на каждом знаке
    text = re.sub(r"(?<![^\s\"'`(<>])[^\s\"'`(<>]*unica-map-\w+(?:[/\\]+[\w-]+)?", "~", text)
    return re.sub(r"(?<![^\s\"'`(<>])[^\s\"'`(<>]*[/\\]unica-\d+\.\d+\.\d+[/\\]", "…/", text)


def norm(text: str) -> str:
    """То, что меняется от запуска к запуску: токены, номера заданий, время."""
    text = re.sub(r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b", "<uuid>", hide(text))
    text = re.sub(r"\b[a-z]{2,3}\d\.[0-9a-f]{16,}[\w.]*", "<cursor>", text)
    text = re.sub(r"\b[0-9a-f]{40,}\b", "<hash>", text)
    return re.sub(r'("(?:\w*EpochMs|graphRevision|durationMs|elapsedMs|generation)": )\d+', r"\g<1>0", text)


def show(r: dict[str, Any], limit: int = 1500) -> str:
    """Ответ для отчёта: у отказа - причина, у удачи - данные."""
    v = {k: x for k, x in r.items() if not k.startswith("_") and k != "next"}
    if r.get("ok") is False:
        v = {"ok": False, "summary": r.get("summary"), "diagnostics": [{k: d.get(k) for k in ("code", "outcome", "detailCode") if d.get(k)} for d in r.get("diagnostics") or []]}
    text = json.dumps(v, ensure_ascii=False)
    if r.get("ok") and not r.get("_both") and r.get("_text") and "\n" in r["_text"]:
        text = r["_text"]
    return norm(text)[:limit]


class Call:
    def __init__(self, tool: str, args: dict[str, Any], r: dict[str, Any]):
        self.tool, self.args, self.r = tool, args, r
        self.ok = bool(r.get("ok"))
        self.data: dict[str, Any] = r.get("data") if isinstance(r.get("data"), dict) else {}

    @property
    def code(self) -> str:
        return next((d.get("code", "") for d in self.r.get("diagnostics") or []), "")

    def says(self, what: str) -> bool:
        """Отказ по делу: назвал то, из-за чего отказал. «Внутренняя ошибка» - тоже отказ, но не тот, которого ждут."""
        return not self.ok and bool(re.search(what, f"{self.r.get('summary')}{self.r.get('diagnostics')}"))


def plain(key: str, v: Any) -> Any:
    """Строки раздела key без полей, о которых сканер не знает."""
    if isinstance(v, dict):
        return {k: plain(key, x) for k, x in v.items() if k in ROWS[key]}
    return [plain(key, x) for x in v] if isinstance(v, list) else v


def fields(o: Any, at: str = "") -> set[str]:
    """Пути полей ответа: matches[].line. Ключ, который сам данные (имя объекта или файла), записан как «*».

    Непустой список отмечен как matches[]: список, который опустел везде, - такая же пропажа, как пропавшее поле.
    Поле без значения отмечено вопросом: title? - поле есть, но в нём null, пустая строка или пустой список."""
    if isinstance(o, list):
        return {p for v in o for p in fields(v, at + "[]")} | ({at + "[]"} if any(v not in (None, "") for v in o) else set())
    out: set[str] = set()
    if isinstance(o, dict):
        for k, v in o.items():
            p = (at + "." if at else "") + (k if re.fullmatch(r"[A-Za-z_]\w*", k, re.A) else "*")
            out |= set() if SHORTAGE.search(p) else {p + "?" if v in (None, "", []) else p} | fields(v, p)
    return out


def shape(r: dict[str, Any]) -> set[str] | None:
    """Из чего состоит удачный ответ. None - ответа нет или это отказ."""
    if not r.get("ok"):
        return None
    # рядом со structuredContent текст повторяет summary и есть не всегда: его получает итог, за которым пришлось идти в task.result
    own = (r.get("_text") or "").strip() and not r.get("_both")
    return fields({k: v for k, v in r.items() if not k.startswith("_")}) | ({"текст"} if own else set())


def passed(args: dict[str, Any]) -> list[tuple[str, Any]]:
    """Параметры операции и их значения: из items, values или прямо из args."""
    out = [(k, v) for k, v in args.items() if k not in ("items", "values", "at")]
    return out + [(k, v) for x in [args.get("values") or {}, *(args.get("items") or [])] if isinstance(x, dict) for k, v in x.items()]


def given(tool: str, args: dict[str, Any]) -> Iterator[tuple[str, str, str]]:
    """Строки, переданные в вызове: (инструмент или операция, параметр, значение). «нет» - заведомо неверное значение из проверок отказа."""
    rows = [(tool, passed(args))]
    if tool == "run":
        rows.append((f"run {args.get('op')}", passed(args.get("args") or {})))
    for o in args.get("ops") or [] if tool == "apply" else []:
        op, a = str(o.get("op")), o.get("args") or {}
        kind = str(a.get("at") or args.get("at")).split(":")[-1].split(".")[0]
        rows.append((f"{op} {kind}" if op == "props.set" else op, passed(a)))
        rows += [(f"{op} {x.get('type')}", list(x.items())) for x in a.get("items") or [] if op == "item.add"]
    for unit, pairs in rows:
        for p, v in pairs:
            deep = [v] if p not in ("cursor", "executionToken") else []
            for x in deep:    # значения бывают и в списке, и в списке списков
                if isinstance(x, list):
                    deep += x
                elif isinstance(x, str) and x != "нет":
                    yield unit, p, x


KINDS = {"CommonModule": "Module", "CommonForm": "Form"}    # эти объекты unica называет и видом содержимого


def misnamed(tool: str, args: dict[str, Any], d: dict[str, Any]) -> str:
    """Чем заголовок ответа расходится с вопросом: назван другой узел, другой вид узла или поиска."""
    if tool == "search":
        want = args["corpus"] if args.get("corpus", "text") != "text" else "regex" if args.get("regex") else "literal"
        return "" if "role" in args or d.get("mode") == want else f"поиск {json.dumps(args, ensure_ascii=False)[:120]}: mode {d.get('mode')}"
    at = args.get("at")
    if not isinstance(at, str) or ".Can." in at or not (m := re.match(r"\w+:([A-Za-z].*?)(#.*)?$", at)):
        return ""
    p = m[1].split(".")
    p = p[1:] if p[0] == "Configuration" and len(p) > 1 else p
    kind = p[-1] if len(p) % 2 else p[-2]
    if d.get("at") != at or d.get("kind") not in (kind, KINDS.get(kind, kind)):
        return f"{at}: в ответе {d.get('at')} ({d.get('kind')})"
    seen, asked = (d.get("props") or {}).get("lines"), re.fullmatch(r"#L(\d+)-L(\d+)", m[2] or "")
    if asked and isinstance(seen, dict) and [seen.get("from"), seen.get("to")] != [int(x) for x in asked.groups()]:
        return f"{at}: строки {seen.get('from')}-{seen.get('to')}"
    if twice := [x for x, n in Counter(str(o.get("op")) for o in d.get("can") or []).items() if n > 1]:
        return f"{at}: в can повторены {twice}"
    if ("total" in d or kind == "Body") and d.get("title") not in (kind, kind + "s"):
        return f"{at}: заголовок {d.get('title')!r}"
    return "" if d.get("offset", 0) == 0 or {"offset", "from", "cursor"} & args.keys() else f"{at}: первая страница с offset {d['offset']}"


def miscounted(args: dict[str, Any], r: dict[str, Any]) -> str:
    """Чем числа удачного ответа apply расходятся с его строками и с вызовом. У «Task completed» чисел нет."""
    d, rows = Call("apply", args, r).data, [x.get("at") if isinstance(x, dict) else x for x in r.get("changed") or []]
    out = [f"effects {d['effects']}, а в changed строк {len(rows)}"] if d.get("effects", len(rows)) != len(rows) else []
    out += [f"operationCount {d['operationCount']}, а операций {len(args['ops'])}"] if "ops" in args and d.get("operationCount", len(args["ops"])) != len(args["ops"]) else []
    out += [f"changed называет {x} {n} раза" for x, n in Counter(map(str, rows)).items() if n > 1]
    out += [f"{k} {d[k]!r} вместо {v!r}" for k, v in (("mode", "preview" if "ops" in args else "published"), ("validated", True), ("executable", True)) if d.get(k, v) != v]
    return f"{json.dumps(args, ensure_ascii=False)[:160]}: {'; '.join(out)}" if out else ""


def framed(tool: str, args: dict[str, Any], r: dict[str, Any]) -> str:
    """Чем поля вокруг данных расходятся с вопросом и с данными: адрес, причина конца страницы, признак неполного списка."""
    d, more = Call(tool, args, r).data, bool(r.get("cursor"))
    why = r["page"].get("stoppedBy") if isinstance(r.get("page"), dict) else None
    out = [f"at {r['at']}"] if "at" in args and r.get("at") not in (None, args["at"], d.get("at")) else []
    out += [f"stoppedBy {why}, а курсор{'' if more else 'а нет'}"] if why is not None and (why == "complete") == more else []
    out += [f"truncated {d['truncated']}, а курсор{'' if more else 'а нет'}"] if tool == "diff" and d.get("truncated", more) != more else []
    return f"{tool} {json.dumps(args, ensure_ascii=False)[:160]}: {'; '.join(out)}" if out else ""


def contrary(tool: str, args: dict[str, Any], r: dict[str, Any], again: bool = False) -> str:
    """Ответ сам себе противоречит: ok и isError говорят разное либо это отказ, а результат на месте.
    Поиск по символам отказывает вместе с найденным, а повтор исполненного токена (again) - вместе с итогом первого исполнения."""
    ok, d = bool(r.get("ok")), Call(tool, args, r).data
    odd = f"ok {ok}, а isError {ok}" if bool(r.get("_bad", not ok)) == ok else ""
    if not ok and not again and "role" not in args and (left := [k for k, v in (("changed", r.get("changed")), *((k, d.get(k)) for k in ("executionToken", *FOUND))) if v]):
        odd += ("; " if odd else "") + f"отказ, а в ответе есть {', '.join(left)}"
    return f"{tool} {json.dumps(args, ensure_ascii=False)[:160]}: {odd}" if odd else ""


def label(tool: str, args: dict[str, Any]) -> str:
    """Имя вызова, одинаковое в разных прогонах."""
    text = f"{tool} {norm(json.dumps(args, ensure_ascii=False))}"
    return text if len(text) <= 100 else f"{text[:80]}… {hashlib.sha256(text.encode()).hexdigest()[:8]}"


class Here(threading.local):
    """Что сейчас проверяет поток и сорвался ли при этом вызов."""
    unit, halted = "", False


class Lab:
    def __init__(self, known: list[dict[str, Any]]):
        self.here = Here()
        self.s: Server = None    # основной сервер, его выгрузку никто не меняет
        self.known, self.checks, self.count, self.snap, self.lock = known, [], 0, {}, threading.Lock()
        self.schema: dict[str, dict[str, Any]] = {}
        self.hints: list[tuple[str, dict, str]] = []
        self.heads: dict[str, str] = {}    # вызов → чем заголовок и числа ответа расходятся с вопросом и строками
        self.next_keys: dict[str, str] = {}
        self.shapes: dict[str, tuple[str, set[str] | None]] = {}    # вызов → инструмент и состав ответа
        self.took: dict[str, dict[str, set[str]]] = {}    # инструмент или операция → параметр → строки, принятые в удачных вызовах
        self.effects: set[tuple[str, str]] = set()    # параметры, действие которых видно в файлах
        self.refused: set[tuple[str, str]] = set()    # параметры, с которыми операция отказала по праву
        self.done: set[str] = set()    # проверки, которые дошли до конца
        self.spent: set[str] = set()    # исполненные токены. Повтор - не новое исполнение: с планом и своими числами его ответ не сверяется
        self.servers: list[tuple[str, Server]] = []
        self.fallen: list[str] = []    # процессы, которые упали или зависли
        self.lost: list[str] = []    # демоны, которые пропали сами
        self.exits: list[str] = []    # серверы, которые не вышли сами или вышли с ошибкой
        self.crash = False    # среди них есть упавшие при выходе
        self.panics: list[str] = []
        self.junk: list[str] = []
        self.repeated = 0
        self.left = 0    # демоны, которые остановились сами по правилам unica
        self.replanned = 0    # планы, которые пропали вместе с демоном
        self.lacks: tuple[str, ...] = ()    # движки, которых рядом с ядром нет

    def absent(self, r: dict[str, Any]) -> bool:
        """Не хватило движка, которого и правда нет. Если файл на месте, а unica его не нашла или не запустила, это сбой."""
        text = json.dumps(r, ensure_ascii=False)
        return "bundled_tool_missing" in text and any(x in self.lacks for x in [x for x in ENGINES if x in text] or self.lacks)

    # ── серверы ──
    def start(self, plugin: Plugin, home: Path, workspace: Path, argv: list[str] | None = None) -> Server:
        s = Server(plugin, home, workspace, argv)
        self.servers.append((home.name, s))
        s.watch()
        return s

    def steady(self, plugin: Plugin, home: Path, workspace: Path, argv: list[str] | None = None) -> Server:
        """Сервер на весь прогон. Если на занятой машине демон не поднялся в срок, сервер завершается: запустить ещё раз."""
        tries = 0
        while True:
            s = self.start(plugin, home, workspace, argv)
            if s.info.get("serverInfo"):
                s.ask("view", {"at": "main:Catalog.Склады"})    # демон поднимается с первым вызовом
                if s.alive():
                    return s
            tries += 1
            if tries == 3 or not starved(s.tail()):
                raise Down(f"{home.name}: {'сервер завершился' if s.info else 'нет ответа на initialize'}. Журнал: {s.tail()}")
            self.servers.pop()
            self.repeated += s.repeated + 1
            s.close()

    @contextlib.contextmanager
    def server(self, plugin: Plugin, home: Path, workspace: Path, argv: list[str] | None = None) -> Iterator[Server]:
        """Сервер на время одной проверки. Если он упадёт или не ответит на последний вызов, это увидит server.alive."""
        s = self.start(plugin, home, workspace, argv)
        try:
            yield s
        finally:
            self.finish(home.name, s)

    def well(self) -> bool:
        """Все серверы живы, время прогона не вышло. Иначе дальше проверять нечего."""
        for _, s in self.servers:
            s.watch()
        return not self.fallen and all(s.alive() for _, s in self.servers) and time_left() > 0

    def finish(self, name: str, s: Server) -> None:
        self.servers = [x for x in self.servers if x[1] is not s]
        down = s.silent or not s.alive()
        if down:
            self.fallen.append(f"{name}: {'нет ответа на последний вызов. ' if s.silent else ''}{s.tail()}")
        code = s.close()
        if code != 0 and not down:
            self.exits.append(f"{name}: {'не вышел за 15 с' if code is None else f'код {code}'}. {s.tail(300)}")
            self.crash = self.crash or crashed(code)
        self.lost += [f"{name}: {x}" for x in s.lost]
        self.repeated += s.repeated
        self.left += s.left
        self.junk += [f"{name}: {x}" for x in s.junk[:3]]
        for log in [s.home / "stderr.log", *sorted((s.home / "state").rglob("*.log"))]:
            with contextlib.suppress(OSError):
                self.panics += [f"{name}, {log.name}: {x}" for x in panics(log.read_text(encoding="utf-8", errors="replace"))]

    def close(self) -> None:
        while self.servers:
            self.finish(*self.servers[-1])

    # ── вызовы ──
    def call(self, tool: str, args: dict[str, Any] | None = None, server: Server | None = None, keep: str = "", timeout: float = 90) -> Call:
        args = args or {}
        r = (server or self.s).call(tool, args, timeout)
        self.here.halted = self.here.halted or halted(r)
        key, got = label(tool, args), None if ".Can." in str(args.get("at")) else shape(r)    # схема операций сравнивается отдельно
        with self.lock:
            self.count += 1
            again = args.get("executionToken") in self.spent
            if tool == "apply" and r.get("ok") and "executionToken" in args:
                self.spent.add(args["executionToken"])
            was = self.shapes.get(key, (tool, None))[1]
            self.shapes[key] = tool, got if was is None else was | (got or set())
            for h in r.get("next") or []:
                if isinstance(h, dict) and "tool" in h and server in (None, self.s):
                    self.hints.append((str(h["tool"]).removeprefix("unica."), h.get("args") or h.get("arguments") or {}, f"{tool} {json.dumps(args, ensure_ascii=False)[:120]}"))
                if isinstance(h, dict) and h.get("tool"):
                    self.next_keys[next((k for k in ("args", "arguments") if k in h), "-")] = h["tool"]
            if r.get("ok") and (tool == "search" or tool in ("view", "resolve", "check") and "at" in args) and server in (None, self.s):
                self.heads[key] = self.heads.get(key) or misnamed(tool, args, Call(tool, args, r).data)
            if r.get("ok") and ((odd := framed(tool, args, r) or (miscounted(args, r) if tool == "apply" and not again else "")) or tool == "apply"):
                self.heads[key] = self.heads.get(key) or odd
            if odd := contrary(tool, args, r, again):
                self.heads[key] = self.heads.get(key) or odd
            for unit, p, v in given(tool, args) if r.get("ok") else ():
                self.took.setdefault(unit, {}).setdefault(p, set()).add(hide(v)[:200])
            if keep:
                self.snap[keep] = {"tool": tool, "args": args, "answer": show(r, 6000)}
        return Call(tool, args, r)

    def view(self, at: str, server: Server | None = None, **more: Any) -> Call:
        return self.call("view", {"at": at, **more}, server)

    def pages(self, tool: str, args: dict[str, Any], key: str = "items", server: Server | None = None, limit: int = 400) -> tuple[Call, list[Any]]:
        """Первая страница и элементы всех страниц подряд."""
        rows = lambda c: v if isinstance(v := c.data.get(key), list) else []  # noqa: E731
        first = c = self.call(tool, args, server)
        seen, out, name = [c.data], [*rows(c)], f"{tool} {args.get('at') or args.get('query') or args.get('left') or ''}"
        while c.ok and c.r.get("cursor") and len(seen) <= limit:
            was = len(out)
            c = self.call(tool, {**args, "cursor": c.r["cursor"]}, server)
            if not c.ok:
                return c, out
            seen.append(c.data)
            out += rows(c)
            if c.data.get("offset", was) != was:
                self.heads[f"offset {name}"] = f"{name}: после {was} строк offset {c.data['offset']}"
            if len(out) == was:
                self.heads[f"cursor {name}"] = f"{name}: после {was} строк курсор ведёт на пустую страницу"
        for k in ("total", "diagnosticCount"):    # число одно на все страницы. На следующих его может и не быть
            odd = [d[k] for d in seen if d.get(k, len(out)) != len(out)]
            if first.ok and odd and "offset" not in args and "from" not in args and len(seen) <= limit:
                self.heads[f"{k} {name}"] = f"{name}: {k} {odd[0]}, а строк {len(out)}"
        return first, out

    def add(self, cid: str, title: str, ok: bool | None, *, tool: str, param: str | None = None, area: str = "answer", sev: str = "major", cause: str = "", call: Call | dict | None = None, expected: Any = "",
            actual: Any = "", note: str = "", table: str | None = None, at: str | None = None, crash: bool = False, cut: bool | None = None) -> bool | None:
        """Записать итог. cut - проверка сама отделила сорвавшиеся вызовы: есть ли такие. Сбой, найденный помимо них, остаётся сбоем."""
        if ok is False and isinstance(call, Call) and self.absent(call.r):    # в своей сборке движков нет: это не поломка
            ok, cause, actual, note = None, "no-engine", "движок не поставлен: " + str(call.r.get("summary"))[:200], "Проверяется только на выпуске или на упакованном плагине."
        if ok is not None and (cut and ok if cut is not None else self.here.halted and not ok or isinstance(call, Call) and halted(call.r)):    # подвёл прогон, а не программа
            ok, cause, note = None, "no-answer", "Вызов сорвался из-за самого прогона: машина занята или вышел срок. Ответа, который можно проверить, нет."
        if ok and isinstance(call, Call) and unheard(call.r):    # это не отказ и не пустой список: проверка, которая их ждёт, не пройдена
            ok, actual, note = False, "", "Ответа на вызов не было, проверять нечего."
        rec: dict[str, Any] = {"id": cid, "title": title, "status": "skip" if ok is None else "pass" if ok else "fail", "tool": tool, "param": param, "area": area, "sev": sev, "cause": cause or cid}
        for k, v in (("table", table or table_of(tool)), ("at", at), ("unit", self.here.unit), ("note", note), ("crash", crash and ok is False)):    # упал процесс самой проверки: удачный повтор этого не отменяет
            if v:
                rec[k] = v
        if isinstance(call, Call):
            rec["call"] = {"tool": f"unica.{call.tool}", "args": json.loads(hide(json.dumps(call.args, ensure_ascii=False)))}
            actual = actual if actual != "" else show(call.r)
        elif call:
            rec["call"] = call
        text = lambda v: v if isinstance(v, str) else json.dumps(v, ensure_ascii=False)  # noqa: E731
        if ok is not True:
            rec["expected"], rec["actual"] = text(expected), norm(text(actual))[:1800]
            for k in self.known:
                if any(fnmatch.fnmatchcase(cid, p) for p in k["checks"]) and re.search(k.get("actual", ""), rec["actual"], re.S):
                    rec["known"] = {"url": k["url"], "title": k["title"]}
                    break
        elif expected != "":
            rec["expected"] = text(expected)[:600]
        with self.lock:
            self.checks.append(rec)
        return ok

    def safe(self, title: str, f: Any, *a: Any) -> None:
        """Сбой в самой проверке не останавливает сканер, а становится записью в отчёте. Место в коде в id не входит: оно бывает разным."""
        was, (self.here.unit, self.here.halted) = (self.here.unit, self.here.halted), (title, False)
        try:
            f(*a)
            with self.lock:
                self.done.add(title)
        except Down as e:
            with self.lock:
                self.fallen.append(str(e))
        except Exception as e:  # noqa: BLE001 - проверка сломалась на ответе, остальные должны выполниться
            self.add(f"scanner.crash.{title}", f"Проверка «{title}» не выполнена", False, tool="view", area="contract", cause="scanner-crash", expected="проверка дошла до конца", actual=hide(traceback.format_exc()[-1200:]), note=f"{type(e).__name__}: {e}")
        finally:
            self.here.unit, self.here.halted = was


def time_left() -> float:
    return Server.until - time.monotonic()
