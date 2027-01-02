"""Сборка отчёта, сравнение с прошлой версией, HTML-карта и черновики issue."""

from __future__ import annotations

import datetime
import json
import platform
import re
from pathlib import Path
from typing import Any

from .causes import cause
from .lab import AREAS, Lab
from .truth import RU
from .units import SOURCES, group_of

HERE = Path(__file__).resolve().parent
SEV = {"crit": 0, "major": 1, "minor": 2}
SERVER = ("server.start", "server.alive")
QUIET = ("source",)    # на выпуск не влияют: это проверки самого сканера, а не ответов
# Поиск по символам зависит от того, успел ли движок построить индекс: в сравнение версий не входит, на карте остаётся.
LUCK = ("search.symbol",)
# Пропуск по делу: нет движка или загрузчика, работа не ушла в фон, операция отказала, вызов сорвался из-за самого прогона. Пропажей проверки он не считается.
IDLE = ("no-engine", "no-boot", "no-task", "refused", "no-answer")
# Не прошла такая проверка - остальные из её раздела не выполняются или ничего не значат.
GATES = ("graph.ready", "docs.rule", "run.list", "deps", "outside.plan")


def blind(c: dict[str, Any]) -> bool:
    """Самопроверка сканера. Её сбой значит, что проверено не всё, а в самой unica ничего не отвалилось."""
    return c["cause"] == "scanner"


def quiet(c: dict[str, Any]) -> bool:
    return blind(c) or c["area"] in QUIET or c["id"].startswith(LUCK)


def blocked(rep: dict[str, Any]) -> list[str]:
    """Разделы, которых не проверить: первый же вызов не прошёл. И проверки, для которых нет движка."""
    fine = (rep.get("verdict") or {}).get("accepted") or {}    # намеренное изменение: в прошлой версии проверка проходила
    return [c["title"] for c in rep["checks"] if c["status"] == "fail" and c["id"] in GATES and c["id"] not in fine]


def idle(rep: dict[str, Any]) -> int:
    """Сколько проверок не выполнено, потому что рядом с ядром нет движка."""
    return sum(c["cause"] == "no-engine" for c in rep["checks"])


def cut(rep: dict[str, Any]) -> list[str]:
    """Почему отчёт неполный: упал сервер, сломалась проверка или не прошла самопроверка сканера. Такому отчёту верить нельзя."""
    return [c["title"] for c in rep["checks"] if c["status"] == "fail" and (c["id"] in SERVER or blind(c) or c["cause"] == "scanner-crash" and not quiet(c))]


def halted(rep: dict[str, Any]) -> list[str]:
    """Проверки, которых не выполнить из-за самого прогона: машина занята или вышел срок сканера."""
    return [c["id"] for c in rep["checks"] if c["cause"] == "no-answer" and c["status"] == "skip"]


def shaky(rep: dict[str, Any]) -> list[str]:
    """Самопроверки и первые вызовы разделов, которые прошли только в одном прогоне из двух: другому прогону верить нельзя."""
    return [c["title"] for c in rep["checks"] if c.get("flaky") and (blind(c) or c["id"] in GATES)]


def build(lab: Lab, static: dict[str, Any], version: str, seconds: float, **more: Any) -> dict[str, Any]:
    seen: dict[str, int] = {}
    for c in lab.checks:
        n = seen[c["id"]] = seen.get(c["id"], 0) + 1
        if n > 1:
            c["id"] += f"#{n}"
        c["at"] = c.get("at") or default_at(c, static)
        if not c["at"]:
            del c["at"]
    schema = {n: {"description": u.get("about") or "", "group": group_of(n), "params": {p: {"type": kind(s), "description": s.get("description") or "", "enum": enum(s)} for p, s in u["fields"].items()}, "required": u.get("required") or [], "write": u["group"] not in ("tools", "run")}
              for n, u in sorted(lab.schema.items())}
    return {"format": 1, "version": version, "version_line": f"unica {version}", "platform": f"{platform.system()} {platform.machine()}", "date": datetime.datetime.now().astimezone().isoformat(timespec="minutes"),
            "seconds": round(seconds, 1), "calls": lab.count, "schema": schema, "static": static, "checks": sorted(lab.checks, key=lambda c: c["id"]), "answers": lab.snap,
            "took": {u: {p: sorted(lab.took[u][p])[:50] for p in sorted(lab.took[u])} for u in sorted(lab.took)},    # значений бывает много, а чтобы заметить сужение, хватит и части
            "shapes": {k: [tool, None if got is None else sorted(got)] for k, (tool, got) in sorted(lab.shapes.items())}, "done": sorted(lab.done), **more}


def default_at(c: dict[str, Any], static: dict[str, Any]) -> str | None:
    t = static.get("tools", {}).get(c.get("tool") or "")
    return ((t["params"].get(c.get("param") or "") or {}).get("at") or f"{t['handler']['file']}:{t['handler']['line']}") if t else None


def kind(s: dict[str, Any]) -> str:
    """Что принимает параметр. Несколько типов - через черту: integer|string."""
    t = s.get("type") or [kind(x) for x in s.get("anyOf") or [] if x.get("type") != "null"]
    return "|".join(sorted({f"array<{kind(s.get('items') or {})}>" if x == "array" else x for x in ([t] if isinstance(t, str) else t) if x != "null"})) or "любой"


def accepts(new: str, old: str) -> bool:
    """Новый тип принимает всё, что принимал старый."""
    more, less = (set(re.split(r"\|(?![^<]*>)", x)) for x in (new, old))
    return bool(more & {"любой"}) or less - ({"integer"} if "number" in more else set()) <= more


LIKE = "по образцу "


def listed(s: Any) -> list[Any] | None:
    """Какие строки принимает схема: значения и образцы. None - любую, пустой список - никакую."""
    if not isinstance(s, dict):
        return None
    if "enum" in s or "const" in s:
        return [v for v in s.get("enum", [s.get("const")]) if v is not None]
    t = [s["type"]] if isinstance(s.get("type"), str) else s.get("type") or []
    if t and not {"string", "array"} & {*t} or "string" in (s.get("not") or {}).get("type", "") or not t and "properties" in s:
        return []
    if some := s.get("anyOf") or s.get("oneOf"):
        got = [listed(x) for x in some]
        every = [v for x in got for v in x or ()]
        return None if None in got else [v for n, v in enumerate(every) if v not in every[:n]]
    if "string" not in t and "array" in t:
        return listed(s.get("items") or {})
    return [LIKE + s["pattern"]] if "pattern" in s and "array" not in t else None


def enum(s: dict[str, Any]) -> list[Any]:
    """Список значений, в том числе из ветвей anyOf. Пусто - списка нет или годится и любая другая строка."""
    got = listed(s) or []
    return got if any(not str(v).startswith(LIKE) for v in got) else []


def fits(v: Any, among: list[Any]) -> bool:
    """Значение есть в списке или подходит под образец из него."""
    try:
        return v in among or any(re.search(x.removeprefix(LIKE), v) for x in among if isinstance(v, str) and str(x).startswith(LIKE))
    except re.error:    # образец записан не так, как принято в Python: судить не берёмся
        return True


# ─────────────────────────── сравнение версий ───────────────────────────────

def both(a: dict[str, Any], b: dict[str, Any] | None, old: dict[str, Any] | None) -> dict[str, Any]:
    """Параметр по двум прогонам: несовместим с прошлой версией только в том, что изменилось оба раза."""
    if not b:
        return a
    every = [*a["enum"], *(v for v in b["enum"] if v not in a["enum"])] if a["enum"] and b["enum"] else []    # пустой список - любое значение
    return {**a, "type": old["type"] if old and old["type"] in (a["type"], b["type"]) else a["type"], "enum": every}


def confirm(rep: dict[str, Any], again: dict[str, Any], base: dict[str, Any] | None) -> dict[str, Any] | None:
    """Свести два прогона одной сборки в rep и сравнить с прошлой версией.

    Останавливает то, что не прошло оба раза: проверка, строка схемы, поле ответа. Что случилось один раз, помечено как
    нестабильное и видно в отчёте. Падение отдельного процесса повтором не снимается."""
    first, other = (compare(r, base) if base else None for r in (rep, again))    # до слияния: дальше прогоны делят записи между собой
    mine, twins = {c["id"] for c in rep["checks"]}, {c["id"]: c for c in again["checks"]}
    once = {"status": "pass", "flaky": True, "note": "Из двух прогонов прошла в одном."}
    # Сломавшаяся проверка снимается, только если в другом прогоне она дошла до конца, а не просто не выполнялась.
    whole = lambda c, r: c["cause"] == "scanner-crash" and c["id"].removeprefix("scanner.crash.").split("#")[0] in r["done"]  # noqa: E731
    for c in rep["checks"]:
        twin = twins.get(c["id"])
        if twin and (c.get("crash") and twin["status"] != "fail" or twin.get("crash") and c["status"] != "fail"):
            c.update({} if c.get("crash") else twin, note="Случилось в одном из двух прогонов.")
        elif not twin:
            c.update(once if c["status"] == "pass" or whole(c, again) else {})
        elif c["status"] != twin["status"] and "pass" in (c["status"], twin["status"]):
            c.update(once)
        elif twin["status"] == "fail" and c["status"] == "skip":    # не прошла ни разу
            c.update(twin)
    # Если проверка сломалась один раз, следующие за ней в первом прогоне не выполнились: берём их из второго.
    more = [{**c, **(once if c["status"] == "pass" or whole(c, rep) else {})} for i, c in twins.items() if i not in mine]
    rep["checks"] = sorted(rep["checks"] + more, key=lambda c: c["id"])
    for key, (tool, got) in again["shapes"].items():
        was = rep["shapes"].get(key, [tool, None])[1]
        rep["shapes"][key] = [tool, got if was is None else sorted({*was, *(got or ())})]
    if base is None:
        return None
    for t, u in again["schema"].items():    # tools/list или контракт операции мог не ответить один раз
        unit, was = rep["schema"].setdefault(t, u), base["schema"].get(t, {}).get("params", {})
        unit["params"] = {**u["params"], **{p: both(v, u["params"].get(p), was.get(p)) for p, v in unit["params"].items()}}
        unit["required"] = [p for p in unit["required"] if p in u["required"]]
    diff = compare(rep, base)
    seen, sure = ({(s["id"], s["what"]): s for d in ds for s in d["schema"] if s["bad"]} for ds in ((first, other), (diff,)))
    diff["schema"] += [{**s, "bad": False, "once": True, "what": f"{s['what']} (в одном прогоне из двух)"} for k, s in seen.items() if k not in sure]
    stay = {f["id"] for f in diff["fields"]}
    diff["fields_once"] = sorted({f["id"] for d in (first, other) for f in d["fields"]} - stay)
    return diff


def crashed(rep: dict[str, Any], again: dict[str, Any]) -> None:
    """Падение сервера повтором не снимается: переносим его в rep из другого прогона."""
    mine = {c["id"] for c in rep["checks"] if c["status"] == "fail"}
    bad = {c["id"]: {**c, "note": "Случилось в одном из двух прогонов."} for c in again["checks"] if c["id"] in SERVER and c["status"] == "fail" and c["id"] not in mine}
    rep["checks"] = sorted([c for c in rep["checks"] if c["id"] not in bad] + list(bad.values()), key=lambda c: c["id"])


def lost_fields(old: dict[str, Any], new: dict[str, Any]) -> list[dict[str, str]]:
    """Поля, которых больше нет ни в одном ответе инструмента или которые во всех ответах опустели. Сравниваются одинаковые вызовы, удачные в обеих версиях.
    Поле, в котором и раньше ни разу не было значения, терять нечего."""
    lacks = new.get("lacks", ())    # без движка короче словарь операций запуска и сведения о самих движках
    apart = [x for x, gone in (("run data.operations", "v8-runner" in lacks), ("view data.dependencies", lacks)) if gone]
    have: dict[str, tuple[set[str], set[str]]] = {}
    for key in old["shapes"].keys() & new["shapes"].keys():
        (tool, x), y = old["shapes"][key], new["shapes"][key][1]
        if x is not None and y is not None:    # None - ответа не было или это отказ, а пустой список - удачный ответ без полей
            was, now = have.setdefault(tool, (set(), set()))
            was.update(x)
            now.update(y)
    out = []
    for tool, (was, now) in sorted(have.items()):
        lost = {f for f in was - now if not f.endswith("?") and not f"{tool} {f}".startswith(tuple(apart))}
        # вместе с полем пропадает и всё вложенное: называем только верхнее
        out += [{"id": f"field.{tool}.{f}", "tool": tool, "field": f, "what": "во всех ответах пусто" if f + "?" in now else "больше нет ни в одном ответе"}
                for f in sorted(lost) if not any(f.startswith((p + ".", p + "[]")) for p in lost)]
    return out


def compare(new: dict[str, Any], old: dict[str, Any]) -> dict[str, Any]:
    a, b = {c["id"]: c for c in old["checks"] if not quiet(c)}, {c["id"]: c for c in new["checks"] if not quiet(c)}
    failed = lambda c: c["status"] == "fail"  # noqa: E731
    out: dict[str, Any] = {"old": old["version"], "new": new["version"],
                           "regressed": [i for i, c in b.items() if failed(c) and i in a and a[i]["status"] == "pass"],
                           "appeared": [i for i, c in b.items() if failed(c) and i not in a],
                           "fixed": [i for i, c in a.items() if failed(c) and i in b and b[i]["status"] == "pass" and not b[i].get("flaky")]}
    apart = tuple({*old.get("apart", ()), *new.get("apart", ())})    # без движка этих операций нет у обеих сторон или у одной: не сравнить
    schema = []
    for t in sorted(t for t in old["schema"].keys() | new["schema"].keys() if not t.startswith(apart)):
        x, y = old["schema"].get(t), new["schema"].get(t)
        if not x or not y:
            schema.append({"tool": t, "what": "новый инструмент" if y else "инструмент убран", "bad": not y})
            continue
        for p in sorted(set(x["params"]) | set(y["params"])):
            m, n = x["params"].get(p), y["params"].get(p)
            if not m or not n:
                schema.append({"tool": t, "param": p, "what": "новый параметр" if n else "параметр убран", "bad": not n or p in y["required"]})
            else:
                for key, title in (("type", "тип"), ("enum", "список значений"), ("description", "описание")):
                    if m[key] != n[key]:
                        # Не было списка - ещё не значит, что годилось любое значение: чужое могли отклонять и раньше. Поэтому к списку добавлено то, что прошлая версия приняла.
                        had = dict.fromkeys([*(v for v in m["enum"] if not str(v).startswith(LIKE)), *old.get("took", {}).get(t, {}).get(p, [])])
                        lost = [v for v in had if not fits(v, n["enum"])] if key == "enum" and n["enum"] else []
                        what = "больше не принимает: " + ", ".join(map(str, lost[:6])) if lost else f"появился список значений: {', '.join(map(str, n['enum'][:6]))}" if key == "enum" and not m["enum"] else f"изменилось: {title}"
                        schema.append({"tool": t, "param": p, "what": what, "bad": key == "type" and not accepts(n[key], m[key]) or bool(lost), "old": m[key], "new": n[key]})
        for p in sorted(set(x["required"]) ^ set(y["required"])):
            if p in x["params"] and p in y["params"]:
                schema.append({"tool": t, "param": p, "what": "стал обязательным" if p in y["required"] else "больше не обязателен", "bad": p in y["required"]})
        if x["description"] != y["description"]:
            schema.append({"tool": t, "what": "изменилось описание инструмента", "bad": False, "old": x["description"], "new": y["description"]})
    for s in schema:
        s["id"] = ".".join(["schema", s["tool"], *([s["param"]] if s.get("param") else [])])

    # Без инструмента или параметра, а также с новым обязательным параметром часть проверок не выполнить.
    # Причина уже названа в schema, поэтому сами проверки отдельно не перечисляем.
    whole = {s["tool"] for s in schema if s["bad"] and ("param" not in s or s["param"] in new["schema"][s["tool"]]["required"])}
    changed = {(s["tool"], s["param"]) for s in schema if s["bad"] and "param" in s}

    torn = {c.get("unit") for c in b.values() if c["cause"] == "no-answer"}    # шаг сорвался, и до остальных его проверок дело не дошло
    live = {(c.get("tool"), c.get("param")) for c in b.values() if c["status"] == "pass"}

    def moot(i: str, c: dict[str, Any]) -> bool:
        """Проверять стало нечего: запись не оставила битой ссылки, которую должен был заметить check, либо у параметра теперь проходит своя проверка."""
        return i.endswith(".check") and b.get(f"{i.removesuffix('check')}whole", {}).get("status") == "pass" or i.startswith("param.") and (c.get("tool"), c.get("param")) in live

    def gone(i: str, c: dict[str, Any]) -> bool:
        if c["status"] != "pass" or i not in b and c.get("unit") in torn or (c.get("tool") or "").startswith(apart) or c.get("tool") in whole or (c.get("tool"), c.get("param")) in changed:
            return False
        return not moot(i, c) if i not in b else b[i]["status"] == "skip" and b[i]["cause"] not in IDLE
    vanished = [{k: c.get(k) for k in ("id", "title", "tool", "table")} | {"what": "не выполнилась" if i not in b else "пропущена"} for i, c in a.items() if gone(i, c)]
    answers = []
    for key in sorted(set(old["answers"]) & set(new["answers"])):
        x, y = old["answers"][key], new["answers"][key]
        if x["answer"] == y["answer"]:
            continue
        answers.append({"tool": y["tool"], "args": y["args"], "stand": y.get("stand", ""), "old": x["answer"][:2500], "new": y["answer"][:2500], "delta": delta(x["answer"], y["answer"])})
    # Проверка, которая есть, только пока есть ошибка, вместе с ней и пропадает. По неполному отчёту этого не понять.
    healed = [{k: c.get(k) for k in ("id", "title", "tool", "table")} for i, c in a.items()
              if failed(c) and i not in b and c.get("unit") not in torn and not (c.get("tool") or "").startswith(apart) and c.get("tool") not in whole and (c.get("tool"), c.get("param")) not in changed]
    out.update(schema=schema, vanished=vanished, healed=[] if cut(new) or blocked(new) else healed, fields=lost_fields(old, new), answers=answers)
    return out


def delta(old: str, new: str) -> list[str]:
    x, y = old.split("\n"), new.split("\n")
    return [f"− {i}"[:220] for i in x if i.strip() and i not in set(y)][:8] + [f"+ {i}"[:220] for i in y if i.strip() and i not in set(x)][:8]


# ─────────────────────────── группы по причинам ─────────────────────────────

def groups(rep: dict[str, Any], diff: dict[str, Any] | None) -> list[dict[str, Any]]:
    reg = set(diff["regressed"]) if diff else set()
    out: dict[str, dict[str, Any]] = {}
    for c in rep["checks"]:
        if c["status"] != "fail":
            continue
        g = out.setdefault(c["cause"], {"cause": c["cause"], **cause(c["cause"]), "checks": [], "sev": "minor", "regressed": 0, "new": 0})
        if g["title"] == c["cause"]:
            g["title"] = c["title"]
        g["checks"].append(c["id"])
        g["sev"] = min(g["sev"], c["sev"], key=SEV.get)
        g["regressed"] += c["id"] in reg
        g["new"] += not c.get("known")
    return sorted(out.values(), key=lambda g: (-g["regressed"], g["kind"] != "bug", SEV[g["sev"]], -len(g["checks"])))


def summary(rep: dict[str, Any], diff: dict[str, Any] | None) -> str:
    n = {s: sum(c["status"] == s for c in rep["checks"]) for s in ("pass", "fail", "skip")}
    lines = [f"{rep['version_line']}: проверок {len(rep['checks'])}, порядок {n['pass']}, сбои {n['fail']}, без проверки {n['skip']}. Вызовов {rep['calls']}, {rep['seconds']} с."]
    by = {c["id"]: c for c in rep["checks"]}
    verdict = rep.get("verdict") or {"down": [], "stops": {}, "accepted": {}}
    if diff:
        lines.append(f"По сравнению с {diff['old']}: отвалилось {len(diff['regressed'])}, новые сбои {len(diff['appeared'])}, исправлено {len(diff['fixed']) + len(diff['healed'])}, "
                     f"изменений в схеме {len(diff['schema'])}, изменившихся ответов {len(diff['answers'])}.")
        tools: dict[str, int] = {}
        for i in (i for i in diff["regressed"] if i not in SERVER):
            k = by[i].get("tool") or by[i].get("table") or by[i]["title"]
            tools[k] = tools.get(k, 0) + 1
        for k, v in sorted(tools.items(), key=lambda x: -x[1]):
            lines.append(f"  отвалилось  {k}: {v}")
        lines += [f"  в схеме     {s['id'].removeprefix('schema.')}: {s['what']}" for s in diff["schema"] if s["what"].startswith("появился список")]
    for i in verdict["down"]:
        lines.append(f"  сервер упал  {i}: {by[i]['title']}. {by[i].get('note', '')}".rstrip())
        lines += [f"    {x}" for x in by[i].get("actual", "")[-600:].splitlines()[-8:]]
    lines += [f"Проверено не всё: {x}" for x in rep.get("gaps", [])]
    if verdict["stops"]:
        lines.append(f"Выпуск останавливают: {len(verdict['stops'])}. Если изменение намеренное, впишите id в accepted_changes.json.")
        first = lambda i: next((f". {x.strip()[:160]}" for x in by.get(i, {}).get("actual", "").splitlines() if x.strip()), "")  # noqa: E731
        lines += [f"  {i}: {why}{first(i)}" for i, why in list(verdict["stops"].items())[:30]] + ([f"  и ещё {len(verdict['stops']) - 30}, все в report.json"] if len(verdict["stops"]) > 30 else [])
    lines += [f"Принято намеренно  {i}: {why}" for i, why in verdict["accepted"].items()]
    if rep.get("repeated"):
        lines.append(f"Сервер не успевал ответить и просил повторить вызов: {rep['repeated']}")
    if rep.get("replanned"):
        lines.append(f"План пропал вместе с демоном и был построен заново: {rep['replanned']}")
    if rep.get("left"):
        lines.append(f"Демон остановился сам с кодом 0, не подтвердив запись квитанции, и был запущен заново: {rep['left']}")
    flaky = [c["id"] for c in rep["checks"] if c.get("flaky")] + [s["id"] for s in (diff or {}).get("schema", []) if s.get("once")] + (diff or {}).get("fields_once", [])
    if flaky:
        lines.append(f"Нестабильно, прошли только в одном прогоне из двух: {len(flaky)}. {', '.join(flaky[:30])}" + (" …" if len(flaky) > 30 else ""))
    lines.append("")
    for g in groups(rep, diff):
        mark = "отвалилось" if g["regressed"] else {"crit": "ошибка!", "major": "ошибка", "minor": "мелочь"}[g["sev"]] if g["kind"] == "bug" else "улучшение"
        lines.append(f"  {mark:<11} {g['regressed'] or len(g['checks']):>3}  {g['title']}" + ("" if g["new"] else "  (уже описано)"))
    return "\n".join(lines)


# ─────────────────────────── черновики issue ────────────────────────────────

def drafts(rep: dict[str, Any], diff: dict[str, Any] | None, out: Path) -> list[Path]:
    """По файлу на причину, которой нет в known_issues.json. Готово к отправке как есть."""
    by = {c["id"]: c for c in rep["checks"]}
    reg = set(diff["regressed"]) if diff else set()
    files = []
    if out.is_dir():
        for p in out.glob("*.md"):
            p.unlink()
    for g in groups(rep, diff):
        fresh = [by[i] for i in g["checks"] if not by[i].get("known")]
        if not fresh or g["cause"].startswith(("scanner", "no-check")):
            continue
        fresh.sort(key=lambda c: (c["id"] not in reg, SEV[c["sev"]]))
        body = [f"# {g['title']}", "", "### Фактическое поведение", "", g["why"], ""]
        if any(c["id"] in reg for c in fresh):
            body += [f"В {diff['old']} эти же вызовы работали верно.", ""]
        for c in fresh[:6]:
            body += [f"**{c['title']}**" + (f" (`{c['tool']}`)" if c.get("tool") else ""), ""]
            if c.get("call"):
                body += ["```json", json.dumps(c["call"], ensure_ascii=False), "```", ""]
            body += [f"Ожидается: {c['expected']}", "", "Сейчас:", "", "````", c["actual"][:700], "````", ""]
            if c.get("at"):
                body += [f"Код: `{c['at']}`", ""]
        rest = fresh[6:]
        if rest:
            body += ["То же самое:", "", *[f"- `{c.get('tool') or c.get('table') or c.get('lang') or c['title']}`" + (f", `{c['param']}`" if c.get("param") else "") for c in rest], ""]
        body += ["### Версия Unica", "", rep["version"], ""]
        out.mkdir(parents=True, exist_ok=True)
        p = out / (re.sub(r"[^a-zA-Z0-9_.-]", "_", g["cause"]) + ".md")
        p.write_text("\n".join(body), encoding="utf-8")
        files.append(p)
    return files


# ─────────────────────────── HTML ───────────────────────────────────────────

def html(rep: dict[str, Any], diff: dict[str, Any] | None, out: Path) -> None:
    data = {k: rep[k] for k in ("version", "version_line", "platform", "date", "seconds", "calls", "schema", "checks")}
    gs: dict[str, list[str]] = {}
    for n, u in rep["schema"].items():
        gs.setdefault(u["group"], []).append(n)
    data["static"], data["sources"], data["groups_of"], data["kinds"] = rep["static"], SOURCES, dict(sorted(gs.items(), key=lambda g: (g[0] != "Инструменты", g[0]))), [[k, v] for k, v in RU.items()]
    data["areas"], data["groups"], data["diff"], data["verdict"], data["gaps"] = AREAS, groups(rep, diff), diff, rep.get("verdict"), rep.get("gaps", [])
    text = json.dumps(data, ensure_ascii=False, separators=(",", ":")).replace("</", "<\\/").replace("<!--", "<\\!--").replace("\u2028", "\\u2028").replace("\u2029", "\\u2029")
    page = (HERE / "template.html").read_text(encoding="utf-8")
    out.write_text(page.replace("/*DATA*/null", text), encoding="utf-8")
