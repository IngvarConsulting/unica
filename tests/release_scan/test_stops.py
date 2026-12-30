"""Что останавливает выпуск, а что нет. Unica и сеть не нужны."""

from __future__ import annotations

import argparse
import ast
import contextlib
import copy
import fnmatch
import functools
import io
import itertools
import json
import os
import re
import subprocess
import sys
import tempfile
import time
import unittest
from collections.abc import Callable, Iterator
from pathlib import Path
from typing import Any
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import public  # noqa: E402
import scan  # noqa: E402
from unicamap import bench, cli, extras, finds, integrity, params, reads, release, report, selftest, server, static_rs, sweep, units, writes  # noqa: E402
from unicamap.lab import FOUND, ROWS, Call, Lab, fields, hide, label, misnamed, norm, plain, shape, show  # noqa: E402
from unicamap.server import REFERENCE, Down, Server, clean_env, command, working  # noqa: E402
from unicamap.truth import FOLDER, Dump  # noqa: E402

CRASH: dict[str, Any] = {"status": "fail", "cause": "scanner-crash", "actual": "AttributeError"}
SELF = ("scanner.damage.x", "scanner.integrity.1")    # самопроверка сканера: не прошла - отчёту верить нельзя, чей бы он ни был


def check(cid: str, status: str = "pass", **kw: Any) -> dict:
    return {"id": cid, "title": cid, "status": status, "tool": "t", "param": None, "area": "answer", "sev": "major", "cause": cid, "actual": "", **kw}


def blind(cid: str, status: str = "fail") -> dict:
    return check(cid, status, cause="scanner", area="source")


def rep(version: str, *found: dict) -> dict:
    params = {p: {"type": "string", "description": "", "enum": []} for p in ("q", "tz")}
    return {"version": version, "version_line": "", "platform": "", "date": "2026-01-01T00:00", "calls": 1, "seconds": 1, "static": {"tools": {}}, "answers": {}, "done": ["x"], "apart": [], "quick": False, "scanner": scan.edition(),
            "schema": {"t": {"description": "", "group": "Инструменты", "required": ["q"], "params": params}}, "shapes": {"t {}": ["t", ["rows", "rows[].line", "rows[].path"]]}, "checks": [check("server.alive"), *found]}


def verdict(new: dict, old: dict | None, *accept: dict) -> tuple[list[str], dict[str, str]]:
    return scan.stops(new, old, report.compare(new, old) if old else None, list(accept))


def twice(first: dict, second: dict, old: dict) -> tuple[set[str], set[str]]:
    """Два прогона одной сборки: (что останавливает выпуск, что названо нестабильным)."""
    one = copy.deepcopy(first)
    diff = report.confirm(one, copy.deepcopy(second), old)
    down, why = scan.stops(one, old, diff, [])
    odd = {c["id"] for c in one["checks"] if c.get("flaky")} | {s["id"] for s in diff["schema"] if s.get("once")} | set(diff["fields_once"])
    return {*down, *why}, odd


class Stops(unittest.TestCase):
    def setUp(self) -> None:
        self.old = rep("1.0.0", check("a"), check("b"), check("t.tz", param="tz"))
        self.new = copy.deepcopy(self.old)
        self.new["version"] = "1.1.0-local"

    def why(self, *accept: dict) -> dict[str, str]:
        return verdict(self.new, self.old, *accept)[1]

    def drop(self, cid: str) -> None:
        self.new["checks"] = [c for c in self.new["checks"] if c["id"] != cid]

    def test_same(self) -> None:
        self.assertEqual(self.why(), {})

    def test_regressed(self) -> None:
        self.new["checks"][1]["status"] = "fail"
        self.assertEqual(self.why(), {"a": "работало и перестало"})

    def test_old_failure_does_not_stop(self) -> None:
        for r in (self.old, self.new):
            r["checks"][1]["status"] = "fail"
        self.assertEqual(self.why(), {})

    def test_vanished_and_skipped(self) -> None:
        self.drop("b")
        self.new["checks"][1]["status"] = "skip"
        self.new["checks"].append(check("новая", "skip"))
        self.assertEqual(self.why(), {"a": "раньше проходила, а теперь пропущена", "b": "раньше проходила, а теперь не выполнилась"})

    def test_nothing_left_to_check(self) -> None:
        """Переименование больше не оставляет битых ссылок, и check на них не спрашивают (#3806). Действие параметра видно было по файлам, а теперь у него своя проверка, и она проходит. Сами по себе такие проверки не пропадают."""
        self.old["checks"] = [check("w.whole", "fail"), check("w.check"), check("param.op.p", area="param", tool="op", param="p")]
        for now, want in ([check("w.whole"), check("own", tool="op", param="p")], set()), ([check("w.whole", "fail"), check("own", "skip", tool="op", param="p")], {"w.check", "param.op.p"}), ([check("own", tool="op", param="другой")], {"w.check", "param.op.p"}), ([check("w.whole"), check("own", "fail", tool="op", param="p")], {"param.op.p"}):
            self.new["checks"] = now
            self.assertEqual(set(self.why()), want)

    def test_missing_engine_is_a_gap_not_a_stop(self) -> None:
        for cause in ("no-engine", "no-boot", "no-task", "refused"):
            self.new["checks"][1].update(status="skip", cause=cause)
            self.assertEqual(self.why(), {}, cause)
        self.new["checks"][1]["cause"] = "no-engine"
        self.assertEqual(report.idle(self.new), 1)

    def test_interrupted_step_loses_no_checks(self) -> None:
        """Сорвался вызов: его проверка пропущена, а до остальных проверок того же шага дело не дошло. Пропажа в другом шаге видна."""
        for c in (*self.old["checks"][1:3], *self.new["checks"][1:3]):
            c["unit"] = "шаг"
        self.new["checks"][1].update(status="skip", cause="no-answer")
        self.drop("b")
        self.assertEqual(self.why(), {})
        self.assertEqual(report.halted(self.new), ["a"])
        self.new["checks"][1]["unit"] = "другой шаг"
        self.assertEqual(set(self.why()), {"b"})

    def test_operations_without_engine_are_not_compared(self) -> None:
        self.old["schema"]["run push"] = copy.deepcopy(self.old["schema"]["t"])
        self.old["checks"].append(check("run.push", tool="run push"))
        self.assertEqual(set(self.why()), {"schema.run push"})
        self.new["apart"] = ["run "]
        self.assertEqual(self.why(), {})

    def test_schema_break_is_named_once(self) -> None:
        del self.new["schema"]["t"]["params"]["tz"]
        self.drop("t.tz")
        self.assertEqual(set(self.why()), {"schema.t.tz"})
        self.new["schema"] = {}
        for cid in ("a", "b"):
            self.drop(cid)
        self.assertEqual(set(self.why()), {"schema.t"})

    def test_wider_type(self) -> None:
        """Параметр стал принимать больше: прежние вызовы это не ломает."""
        was, now = (r["schema"]["t"]["params"]["tz"] for r in (self.old, self.new))
        many = {"type": "array", "items": {"type": "string"}}
        for a, b, stop in (({"type": "integer"}, {"type": ["string", "integer"]}, False), ({"type": "string"}, {"anyOf": [many, {"type": "string"}, {"type": "null"}]}, False), ({"type": "integer"}, {"type": "number"}, False), ({"type": "string"}, {}, False),
                           ({"type": ["string", "integer"]}, {"type": "integer"}, True), ({"type": "string"}, many, True), ({}, {"type": "string"}, True)):
            with self.subTest(b):
                was["type"], now["type"] = report.kind(a), report.kind(b)
                self.assertEqual(bool(self.why()), stop)

    def test_type_and_required(self) -> None:
        self.new["schema"]["t"]["params"]["tz"]["type"] = "integer"
        self.new["schema"]["t"]["required"].append("tz")
        self.assertEqual(set(self.why()), {"schema.t.tz"})
        self.assertIn("стал обязательным", self.why()["schema.t.tz"])

    def test_new_param(self) -> None:
        self.new["schema"]["t"]["params"]["extra"] = {"type": "string", "description": "", "enum": []}
        self.new["checks"].append(check("param.t.extra", "skip", param="extra"))
        self.assertEqual(self.why(), {}, "необязательный никому не мешает, проверки на него ещё не было")
        self.new["schema"]["t"]["required"].append("extra")
        self.assertEqual(set(self.why()), {"schema.t.extra"})

    def test_enum(self) -> None:
        was, now = (r["schema"]["t"]["params"]["tz"] for r in (self.old, self.new))
        was["enum"], now["enum"] = ["a", "b"], ["a", "b", "c"]
        self.assertEqual(self.why(), {}, "новое значение никому не мешает")
        now["enum"] = ["a"]
        self.assertEqual(self.why(), {"schema.t.tz": "больше не принимает: b"})
        was["enum"], now["enum"] = [], ["a", "b"]
        self.assertEqual(self.why(), {}, "чужое значение могли отклонять и раньше")
        self.assertIn("t.tz: появился список значений: a, b", report.summary(self.new, report.compare(self.new, self.old)))
        self.old["took"] = {"t": {"tz": ["a", "в"]}}
        self.assertEqual(self.why(), {"schema.t.tz": "больше не принимает: в"}, "прошлая версия это значение приняла")
        now["enum"].append(report.LIKE + "^[а-я]$")
        self.assertEqual(self.why(), {})
        was["enum"], now["enum"] = ["a"], []
        self.assertEqual(self.why(), {}, "теперь подходит любая строка")

    def test_enum_inside(self) -> None:
        """Список значений виден и в ветвях anyOf, и по ссылке. Если хоть одна ветвь берёт любую строку, списка нет."""
        some, text = {"type": "string", "enum": ["a", "b"]}, {"type": "string"}
        for s, want in (({"anyOf": [some, {"type": "null"}]}, ["a", "b"]), ({"oneOf": [{"const": "a"}, {"const": "b"}, {"const": None}]}, ["a", "b"]), ({"anyOf": [some, {"not": text}]}, ["a", "b"]),
                        ({"type": "array", "items": {"anyOf": [some, {"type": "array", "items": some}]}}, ["a", "b"]), ({"anyOf": [{"type": "string", "pattern": "^#"}, some]}, [report.LIKE + "^#", "a", "b"]),
                        ({"anyOf": [some, {"$ref": "#/$defs/more"}]}, ["a", "b", "c"]), ({"type": "string", "enum": ["a", None]}, ["a"]), ({"anyOf": [some, text]}, []), ({"anyOf": [{"type": "number"}, text]}, []),
                        ({"type": ["string", "null"]}, []), ({"type": "array", "items": text}, []), ({"type": "string", "pattern": "^#"}, []), ({"type": "integer"}, []), ({}, [])):
            with self.subTest(s):
                self.assertEqual(report.enum(units.params_of({"properties": {"p": s}, "$defs": {"more": {"enum": ["c"]}}})["p"]), want)

    def test_accepted_values(self) -> None:
        """В отчёт идут строки из удачных вызовов: у инструмента, у операции записи и у операции запуска."""
        lab = Lab([])
        lab.s = mock.Mock(call=lambda tool, args, timeout: {"ok": args.get("kind") != "Чужой"})
        for tool, args in (("search", {"query": "x", "kind": "Catalog"}), ("search", {"query": "x", "kind": "Чужой"}), ("search", {"query": "x", "role": "нет"}), ("run", {"op": "make", "args": {"output": "a.cf"}}),
                           ("apply", {"ops": [{"op": "panels.set", "args": {"at": "main:Configuration", "values": {"top": ["open", ["sections"]]}}}, {"op": "props.set", "args": {"at": "main:Catalog.Склады", "values": {"Hierarchical": True, "CodeType": "Number"}}},
                                              {"op": "item.add", "args": {"at": "main:CommonForm.Ф", "items": [{"type": "Button", "name": "К"}]}}]})):
            lab.call(tool, args)
        took = report.build(lab, {"tools": {}}, "1.0.0", 1)["took"]
        self.assertEqual({u: took[u] for u in took if u != "apply"}, {"search": {"kind": ["Catalog"], "query": ["x"]}, "run": {"op": ["make"]}, "run make": {"output": ["a.cf"]}, "panels.set": {"top": ["open", "sections"]},
                                                                      "props.set Catalog": {"CodeType": ["Number"]}, "item.add": {"name": ["К"], "type": ["Button"]}, "item.add Button": {"name": ["К"], "type": ["Button"]}})

    def test_field_gone(self) -> None:
        for left, want in ((["rows", "rows[].path"], {"field.t.rows[].line"}), (["items"], {"field.t.rows"}), ([], {"field.t.rows"}), (None, set())):    # отказ - дело отдельной проверки
            self.new["shapes"]["t {}"] = ["t", left]
            with self.subTest(left):
                self.assertEqual(set(self.why()), want)

    def test_field_of_a_missing_engine_is_not_lost(self) -> None:
        """Без v8-runner короче словарь операций, без любого движка - сведения о нём. Остальные поля сравниваются."""
        ours = {"run {}": ["run", ["data.operations[].argsSchema", "data.rows"]], "view {}": ["view", ["data.dependencies[].can", "data.title"]]}
        for tool, name in (("run", "data.operations"), ("view", "data.dependencies")):    # раздел остался, но пустой
            self.old["shapes"], self.new["shapes"] = {"t {}": [tool, [name, f"{name}[]", f"{name}[].x"]]}, {"t {}": [tool, [f"{name}?"]]}
            for lacks, want in (((), {f"field.{tool}.{name}"}), (("v8-runner",), set())):
                self.new["lacks"] = lacks
                self.assertEqual(set(self.why()), want)
        self.old["shapes"] = ours
        self.new["shapes"] = {"run {}": ["run", []], "view {}": ["view", []]}
        rest, run, view = {"field.run.data.rows", "field.view.data.title"}, "field.run.data.operations[].argsSchema", "field.view.data.dependencies[].can"
        for lacks, want in (((), rest | {run, view}), (("bsl-analyzer",), rest | {run}), (("bsl-analyzer", "v8-runner"), rest)):
            with self.subTest(lacks=lacks):
                self.new["lacks"] = lacks
                self.assertEqual(set(self.why()), want)
        self.old["lacks"], self.new["lacks"] = ("bsl-analyzer", "v8-runner"), ()
        self.assertEqual(set(self.why()), rest | {run, view}, "движка не было у прошлой версии, а у новой он есть")

    def test_field_moved_to_another_answer(self) -> None:
        for before, after, want in (((["a"], []), ([], ["a"]), set()), (([], ["a"]), (["a"], []), set()), ((["a"], None), (None, ["a"]), set()), ((["a"], []), ([], []), {"field.t.a"})):
            for r, values in ((self.old, before), (self.new, after)):
                r["shapes"] = {f"t {n}": ["t", f] for n, f in enumerate(values)}
            with self.subTest(before=before, after=after):
                self.assertEqual(set(self.why()), want)

    def test_check_broken_by_answer(self) -> None:
        self.new["checks"].append(check("scanner.crash.x", **CRASH))
        self.assertEqual(set(self.why()), {"scanner.crash.x"})
        self.assertEqual(verdict(self.new, None), ([], {}), "сравнить не с чем: сломаться она могла и раньше")
        self.old["checks"].append(check("scanner.crash.x", **CRASH))
        self.assertEqual(self.why(), {}, "сломана и на прошлой версии: дело в сканере")

    def test_source_does_not_stop(self) -> None:
        self.old["checks"] += [check("doc", area="source"), check("gone", area="source")]
        self.new["checks"] += [check("doc", "fail", area="source"), check("scanner.crash.x", **CRASH, area="source")]
        self.assertEqual(self.why(), {})

    def test_accepted(self) -> None:
        del self.new["schema"]["t"]["params"]["tz"]
        self.drop("t.tz")
        entry = {"id": "schema.t.tz", "baseline": "1.0.0", "reason": "не нужен"}
        self.assertEqual(self.why(entry), {})
        self.assertEqual(self.new["verdict"]["accepted"], {"schema.t.tz": "не нужен"})
        self.assertEqual(set(self.why({**entry, "baseline": "0.9.0"})), {"schema.t.tz"}, "запись для другой версии")

    def test_server_did_not_start_is_named_alone(self) -> None:
        self.old["checks"].append(check("server.start"))
        self.new.update(schema={}, shapes={}, checks=[check("server.start", "fail")])
        self.assertEqual(verdict(self.new, self.old), (["server.start"], {}))

    def test_both_versions_crashed(self) -> None:
        """Прошлая версия упала так же: сборка всё равно не проверена, публиковать её нельзя."""
        for cid in report.SERVER:
            with self.subTest(cid):
                self.assertIn(cid, verdict(rep("1.1.0", check(cid, "fail")), rep("1.0.0", check(cid, "fail")))[0])


class TwoRuns(unittest.TestCase):
    def test_only_what_failed_twice_stops(self) -> None:
        old, fine = rep("1.0.0", check("a")), rep("1.1.0", check("a"))
        fail, skip, gone = rep("1.1.0", check("a", "fail")), rep("1.1.0", check("a", "skip")), rep("1.1.0")
        for bad in (fail, skip, gone):
            for other in (fail, skip, gone):
                with self.subTest(first=bad["checks"], second=other["checks"]):
                    self.assertEqual(twice(bad, other, old), ({"a"}, set()))
            self.assertEqual(twice(bad, fine, old), (set(), {"a"}))
            self.assertEqual(twice(fine, bad, old), (set(), {"a"}))

    def test_schema_is_confirmed_by_second_run(self) -> None:
        old = rep("1.0.0")
        old["schema"]["t"]["params"]["tz"]["enum"] = ["a", "b"]
        tz = lambda s: s["t"]["params"]["tz"]  # noqa: E731
        for name, spoil, cid in (("параметр убран", lambda s: s["t"]["params"].pop("tz"), "schema.t.tz"), ("другой тип", lambda s: tz(s).update(type="integer"), "schema.t.tz"),
                                 ("стал обязательным", lambda s: s["t"]["required"].append("tz"), "schema.t.tz"), ("меньше значений", lambda s: tz(s).update(enum=["a"]), "schema.t.tz"),
                                 ("новый обязательный", lambda s: (s["t"]["params"].update(extra=dict(tz(s))), s["t"]["required"].append("extra")), "schema.t.extra"), ("инструмент убран", dict.clear, "schema.t")):
            fine, bad = copy.deepcopy(old), copy.deepcopy(old)
            spoil(bad["schema"])
            with self.subTest(name):
                self.assertEqual(twice(bad, bad, old), ({cid}, set()))
                self.assertEqual(twice(bad, fine, old), (set(), {cid}))
                self.assertEqual(twice(fine, bad, old), (set(), {cid}))

    def test_two_runs_must_agree_on_the_change(self) -> None:
        """Параметр менялся оба раза, но по-разному: ни одно изменение не подтвердилось."""
        old = rep("1.0.0")
        old["schema"]["t"]["params"]["tz"]["enum"] = ["a", "b", "c"]
        changes = {"тип": {"type": "integer"}, "нет a": {"enum": ["b", "c"]}, "нет b": {"enum": ["a", "c"]}, "обязателен": {}, "нет a и b": {"enum": ["c"]}}
        for one, two, want in (("тип", "нет a", set()), ("нет a", "тип", set()), ("нет a", "нет b", set()), ("обязателен", "тип", set()), ("нет a", "нет a и b", {"schema.t.tz"})):
            runs = []
            for name in (one, two):
                runs.append(copy.deepcopy(old))
                runs[-1]["schema"]["t"]["params"]["tz"].update(changes[name])
                runs[-1]["schema"]["t"]["required"] += ["tz"] if name == "обязателен" else []
            with self.subTest(one, two=two):
                self.assertEqual(twice(*runs, old), (want, {"schema.t.tz"}))

    def test_field_lost_once_is_named(self) -> None:
        old, fine, bad = rep("1.0.0"), rep("1.1.0"), rep("1.1.0")
        bad["shapes"]["t {}"][1] = ["rows", "rows[].path"]
        self.assertEqual(twice(bad, bad, old), ({"field.t.rows[].line"}, set()))
        self.assertEqual(twice(bad, fine, old), (set(), {"field.t.rows[].line"}))
        self.assertEqual(twice(fine, bad, old), (set(), {"field.t.rows[].line"}))

    def test_crash_of_separate_process_stays(self) -> None:
        old, fine, bad = rep("1.0.0", check("server.daemon")), rep("1.1.0", check("server.daemon")), rep("1.1.0", check("server.daemon", "fail", crash=True))
        for first, second in ((bad, fine), (fine, bad)):
            self.assertEqual(twice(first, second, old), ({"server.daemon"}, set()))
        self.assertEqual(twice(bad, bad, rep("1.0.0", check("server.daemon", "fail"))), (set(), set()), "было и раньше")

    def test_check_broken_once(self) -> None:
        old, full = rep("1.0.0", check("a"), check("b")), rep("1.1.0", check("a"), check("b"))
        broken = {**rep("1.1.0", check("a"), check("scanner.crash.x", **CRASH)), "done": []}
        self.assertEqual(twice(broken, full, old), (set(), {"scanner.crash.x", "b"}))
        self.assertEqual(twice(broken, broken, old), ({"scanner.crash.x", "b"}, set()))
        other = {**rep("1.1.0", check("a"), check("b"), check("scanner.crash.y", **CRASH)), "done": []}    # до x повтор не дошёл
        for first, second in ((broken, other), (other, broken)):
            self.assertEqual(twice(first, second, old)[0], {"scanner.crash.x", "scanner.crash.y"})

    def test_check_gone_with_its_defect_is_fixed(self) -> None:
        old = rep("1.0.0", check("a", "fail"), check("b", "fail"), check("c", "fail", unit="u"))
        self.assertEqual([c["id"] for c in report.compare(rep("1.1.0", check("a")), old)["healed"]], ["b", "c"])
        self.assertIn("исправлено 3", report.summary(new := rep("1.1.0", check("a")), report.compare(new, old)))
        for name, found in (("шаг сорвался", check("d", "skip", cause="no-answer", unit="u")), ("раздел не открылся", check("graph.ready", "fail")), ("сервер упал", check("server.start", "fail"))):
            with self.subTest(name):
                left = [c["id"] for c in report.compare(rep("1.1.0", check("a"), found), old)["healed"]]
                self.assertEqual(left, ["b"] if name == "шаг сорвался" else [])

    def test_flaky_is_not_fixed(self) -> None:
        one = rep("1.1.0", check("a", "fail"))
        self.assertEqual(report.confirm(one, rep("1.1.0", check("a")), rep("1.0.0", check("a", "fail")))["fixed"], [])

    def test_server_crash_stays(self) -> None:
        old, full, cut = rep("1.0.0", check("a")), rep("1.1.0", check("a")), rep("1.1.0")
        cut["checks"][0]["status"] = "fail"
        report.crashed(full, cut)
        self.assertEqual(verdict(full, old), (["server.alive"], {}))

    def test_cut_report_is_noticed(self) -> None:
        self.assertEqual(report.cut(rep("1.0.0", check("a", "fail"), check("scanner.crash.x", **CRASH, area="source"))), [])
        for c in (check("server.start", "fail"), check("scanner.crash.x", **CRASH), *map(blind, SELF)):
            self.assertEqual(report.cut(rep("1.0.0", c)), [c["title"]])

    def test_summary_names_every_reason(self) -> None:
        old, new = rep("1.0.0", check("a"), check("b"), check("c")), rep("1.1.0", check("a", "fail"), check("c"))
        again = copy.deepcopy(new)
        again["checks"][2]["status"] = "fail"
        again["schema"]["t"]["params"].pop("tz")
        diff = report.confirm(new, again, old)
        scan.stops(new, old, diff, [{"id": "b", "baseline": "1.0.0", "reason": "убрана"}])
        text = report.summary(new, diff)
        new["gaps"] = ["нет движка"]
        text += report.summary(new, diff)
        for part in ("Проверено не всё: нет движка", "отвалилось  t: 1", "  a: работало и перестало", "Принято намеренно  b: убрана", "только в одном прогоне из двух: 2. c, schema.t.tz"):
            self.assertIn(part, text)


class Codes(unittest.TestCase):
    """Код возврата целиком: прогоны подменены готовыми отчётами."""

    def code(self, runs: list[dict], base: Any, *argv: str) -> tuple[int, str]:
        out = io.TextIOWrapper(io.BytesIO(), encoding="cp1252")
        with contextlib.ExitStack() as s:
            plugin = mock.Mock(runner="--bare" not in argv, lacks=())
            for m in (mock.patch.object(sys, "argv", ["scan.py", "--release", "1.1.0", *[a for a in argv if a != "--bare"]]), mock.patch.object(scan.signal, "signal"), mock.patch.object(release, "get", return_value=plugin),
                      mock.patch.object(release, "source", return_value=None), mock.patch.object(scan, "scan", side_effect=copy.deepcopy(runs)), mock.patch.object(scan, "previous", side_effect=[copy.deepcopy(base)]),
                      mock.patch.object(Path, "mkdir"), mock.patch.object(sys, "stdout", out), mock.patch.object(sys, "stderr", out)):
                s.enter_context(m)
            save = s.enter_context(mock.patch.object(scan, "save", return_value=[]))
            code = scan.main()
            out.flush()
            self.saved = save.call_args.args[:2]
        return code, out.buffer.getvalue().decode()

    def test_every_code(self) -> None:
        fine, bad, skipped = rep("1.1.0", check("a")), rep("1.1.0", check("a", "fail")), rep("1.1.0", check("a", "skip"))
        fallen, lost = rep("1.1.0", check("server.start", "fail")), release.Unavailable("нет сети")
        old, engine, halt = rep("1.0.0", check("a")), rep("1.1.0", check("a", "skip", cause="no-engine")), rep("1.1.0", check("a", "skip", cause="no-answer"))
        for name, runs, base, want in (("всё в порядке", [fine], old, 0), ("отвалилось дважды", [bad, bad], old, 1), ("отвалилось один раз", [bad, fine], old, 0), ("не выполнилась ни разу", [skipped, skipped], old, 1),
                                       ("не выполнилась один раз", [skipped, fine], old, 0), ("упал один раз", [fallen, fine], old, 2), ("упал в повторном прогоне", [bad, fallen], old, 2), ("упал без прошлой версии", [fallen, fallen], lost, 2),
                                       ("прошлой версии нет", [bad], lost, 3), ("прошлый отчёт оборван", [fine], rep("1.0.0", check("a"), check("server.start", "fail")), 3), ("нет движка", [engine], old, 3),
                                       *((f"{c}: {name}", [rep("1.1.0", check("a", a), blind(c, s)) for a, s in runs], rep("1.0.0", check("a"), blind(c, was)), want) for c in SELF for name, runs, was, want in (
                                           ("прошла везде", [("pass", "pass")], "pass", 0), ("не прошла у новой версии", [("pass", "fail")] * 2, "pass", 3), ("не прошла у прошлой", [("pass", "pass")], "fail", 3), ("не проходит нигде", [("pass", "fail")] * 2, "fail", 3),
                                           ("прошла со второго раза", [("pass", "fail"), ("pass", "pass")], "pass", 0), ("повтор полный и без сбоев", [("fail", "fail"), ("pass", "pass")], "pass", 0),
                                           ("сбой виден только в полном прогоне, первом", [("fail", "pass"), ("pass", "fail")], "pass", 3), ("или повторном", [("pass", "fail"), ("fail", "pass")], "pass", 3))),
                                       ("вызов сорвался один раз", [halt, fine], old, 0), ("вызов сорвался оба раза", [halt, halt], old, 3), ("сорвался, а потом сбой", [halt, bad], old, 1), ("сбой, а потом сорвался", [bad, halt], old, 1),
                                       ("вызов сорвался у прошлой версии", [fine], rep("1.0.0", check("a", "skip", cause="no-answer")), 3), ("сорвался и упал", [halt, fallen], old, 2),
                                       ("вызов сорвался, а демон упал с ошибкой", [rep("1.1.0", *halt["checks"], check("server.daemon", "fail", crash=True)), rep("1.1.0", check("a"), check("server.daemon"))], rep("1.0.0", check("a"), check("server.daemon")), 1),
                                       ("раздел открылся со второго раза", [rep("1.1.0", check("graph.ready", "fail")), rep("1.1.0", check("graph.ready"))], rep("1.0.0", check("graph.ready")), 0),
                                       ("раздел открылся, а в нём сбой", [rep("1.1.0", check("graph.ready", "fail"), check("a")), rep("1.1.0", check("graph.ready"), check("a", "fail"))], rep("1.0.0", check("graph.ready"), check("a")), 3)):
            with self.subTest(name):
                self.assertEqual(self.code(runs, base)[0], want)
        self.assertEqual(self.code([fine], old, "--bare")[0], 3, "рядом с ядром нет v8-runner")

    def test_self_check_is_not_a_regression(self) -> None:
        """Не прошла только у новой версии: проверено не всё, но в unica ничего не отвалилось."""
        for cid in SELF:
            for area in ("source", "answer"):
                old, bad = (rep(v, check("a"), {**blind(cid, s), "area": area}) for v, s in (("1.0.0", "pass"), ("1.1.0", "fail")))
                with self.subTest(cid, area=area):
                    self.assertEqual(self.code([bad, bad], old)[0], 3)
                    kept, diff = self.saved
                    self.assertEqual((diff["regressed"], report.compare(kept, rep("1.0.0", check("a")))["appeared"], report.compare(old, kept)["fixed"]), ([], [], []), "заголовок карты строится по этим спискам")
                    self.assertEqual([g[:33] for g in kept["gaps"]], ["Не прошла самопроверка сканера: " + cid[0]])

    def test_self_check_without_a_previous_release(self) -> None:
        """Сравнивать не с чем, а самопроверка не прошла: отчёт обязан быть, удачный повтор сбой снимает."""
        fine = rep("1.1.0", check("a"), blind(SELF[0], "pass"))
        for bad in (rep("1.1.0", check("a"), blind(SELF[0])), rep("1.1.0", check("a"), blind(SELF[0], "pass"), check("scanner.crash.x", **CRASH))):
            for base, argv, left in ((None, ("--baseline", "no"), 0), (release.Unavailable("нет сети"), (), 1)):
                for runs, code, gaps in (([bad, bad], 3, left + 1), ([bad, fine], 3 if left else 0, left)):
                    with self.subTest(bad["checks"][-1]["id"], argv=argv, code=code):
                        self.assertEqual(self.code(runs, base, *argv)[0], code)
                        self.assertEqual((len(self.saved[0]["gaps"]), self.saved[1]), (gaps, None))

    def test_gate_failed_in_both_versions(self) -> None:
        for cid in report.GATES:
            code, text = self.code([rep("1.1.0", check(cid, "fail"))], rep("1.0.0", check(cid, "fail")))
            self.assertEqual(code, 3, cid)
            self.assertIn("Проверено не всё", text)

    def test_report_keeps_the_reason_of_code_3(self) -> None:
        with mock.patch.object(report, "summary", side_effect=lambda r, d: str(r["gaps"])):
            self.assertIn("нет сети", self.code([rep("1.1.0", check("a"))], release.Unavailable("нет сети"))[1])

    def test_reason_of_code_3_is_on_the_map(self) -> None:
        fine, bad, old = rep("1.1.0", check("a")), rep("1.1.0", check("a", "fail")), rep("1.0.0", check("a"))
        for name, runs, base, want in (("прошлый выпуск не скачался", [fine], release.Unavailable("нет сети"), "нет сети"), ("прошлый отчёт оборван", [fine], rep("1.0.0", check("a"), check("server.alive", "fail")), "сравнению с ним верить нельзя"),
                                       ("самопроверка прошлой версии", [fine], rep("1.0.0", check("a"), blind(SELF[0])), SELF[0]), ("повтор прошёл", [bad, fine], old, "")):
            with self.subTest(name), tempfile.TemporaryDirectory() as tmp:
                self.code(runs, base)
                report.html(*self.saved, Path(tmp) / "map.html")
                data = (Path(tmp) / "map.html").read_text(encoding="utf-8")
                self.assertRegex(data, f'"gaps":\\["[^\\]]*{want}' if want else r'"gaps":\[\]')

    def test_wrong_key_is_not_a_crash(self) -> None:
        for argv in (["--source", str(HERE)], ["--нет-такого"], ["--release", "1.0.0", "--plugin", "x"], ["--baseline", "нет.json"]):
            self.assertEqual(subprocess.run([sys.executable, scan.__file__, *argv], capture_output=True, timeout=60).returncode, 4, argv)


class Public(unittest.TestCase):
    """Что видно в журнале, сводке и артефакте GitHub Actions: текст сверяется целиком."""

    SECRET = "СЕКРЕТ"
    LINK = "https://github.com/IngvarConsulting/unica/issues/3804"
    TAIL = "\n" + public.LOCAL + "\n"

    def secret(self, cid: str, status: str = "pass", **kw: Any) -> dict:
        s = self.SECRET
        return check(f"{cid}.{s}", status, **{"title": s, "tool": s, "param": s, "actual": s, "expected": s, "note": s, "table": s, "at": s, "call": {"tool": s, "args": {s: s}}, **kw})

    def report(self, code: int, new: list[dict], old: list[dict] | None, version: str = "1.1.0") -> dict:
        """Отчёт таким, каким его сохраняет scan.py, со словом СЕКРЕТ во всех свободных полях."""
        one, base = rep(version, *new), rep("1.0.0", *old) if old is not None else None
        scan.stops(one, base, report.compare(one, base) if base else None, [])
        self.assertEqual(bool(one["verdict"]["down"] or one["verdict"]["stops"]), code in (1, 2), "образец не про этот код")
        return {**one, "gaps": [self.SECRET] if code == 3 else [], "against": base["version"] if base else None, "static": {self.SECRET: self.SECRET}, "answers": {self.SECRET: {"answer": self.SECRET}}}

    def seen(self, code: int, text: str | None, *argv: str, script: str = "") -> tuple[int, str]:
        """Прогнать public.py с подставным сканером: (код, итог). Наружу, кроме итога, не вышло ничего."""
        with tempfile.TemporaryDirectory() as tmp:
            fake, out = Path(tmp) / "fake.py", Path(tmp) / "new" / "итог.md"
            (Path(tmp) / "report.json").write_text(text or "", encoding="utf-8")
            fake.write_text(script or f"""
import pathlib, shutil, sys
print({self.SECRET!r}); print({self.SECRET!r}, file=sys.stderr)
folder = pathlib.Path(sys.argv[sys.argv.index("--out") + 1])
for name, source in (("1.0.0", None), ("1.1.0", {str(Path(tmp) / "report.json")!r})):
    if {text is not None}:
        (folder / name).mkdir(parents=True)
        shutil.copy(source, folder / name / "report.json") if source else (folder / name / "report.json").write_text('{{"version": "1.0.0"}}')
if {code} == 4:
    raise RuntimeError({self.SECRET!r})    # выход с кодом 1, как при регрессии
sys.exit({code})
""", encoding="utf-8")
            start = f"import pathlib, sys; sys.path.insert(0, {str(HERE)!r}); import public; public.SCAN = pathlib.Path({str(fake)!r}) if {script != 'scan.py'} else public.SCAN; sys.exit(public.main())"
            r = subprocess.run([sys.executable, "-B", "-X", "utf8", "-c", start, str(out), *argv], capture_output=True, timeout=60)
            result = out.read_text(encoding="utf-8")
        self.assertEqual((r.stdout.decode().replace("\r\n", "\n"), r.stderr.decode()), ("Сверка идёт, итог появится в конце.\n" + result + "\n", ""))
        self.assertNotIn(self.SECRET, result)
        return r.returncode, result

    def table(self, *rows: str, against: str = "1.0.0") -> str:
        return "\n".join((f"\nПроверена версия: 1.1.0. Прошлый выпуск: {against}.\n", "| Сценарий | Статус | Проверок | Отвалилось | Без проверки |", "| --- | --- | ---: | ---: | ---: |", *rows)) + "\n"

    def expect(self, code: int, new: list[dict], old: list[dict] | None, body: str) -> None:
        got, text = self.seen(code, json.dumps(self.report(code, new, old), ensure_ascii=False))
        self.assertEqual((got, text), (code, f"## Сверка с прошлым выпуском\n\n{public.STATUS[code]}\n{body}{self.TAIL}"))

    def test_nothing_is_lost(self) -> None:
        """Ошибка, которая была и раньше: видна ссылка, если issue уже открыт, иначе не видно ничего."""
        ran = [self.secret("a"), self.secret("w", area="write"), self.secret("b", "fail", known={"url": self.LINK, "title": self.SECRET}), self.secret("c", "fail"), self.secret("d", "skip", cause="no-boot")]
        self.expect(0, ran, ran, self.table("| Чтение | ничего не отвалилось | 4 | 0 | 1 |", "| Запись | ничего не отвалилось | 1 | 0 | 0 |") + f"\nУже описанные ошибки, которые встретились:\n\n- {self.LINK}\n")

    def test_regression(self) -> None:
        old = [self.secret("a"), self.secret("w", area="write"), self.secret("gone", area="index")]
        new = [self.secret("a"), self.secret("w", "fail", area="write")]
        self.expect(1, new, old, self.table("| Чтение | ничего не отвалилось | 2 | 0 | 0 |", "| Запись | отвалилось | 1 | 1 | 0 |", "| Поиск и связи | отвалилось | 0 | 1 | 0 |"))

    def test_schema_break(self) -> None:
        text = self.report(0, [self.secret("a")], [self.secret("a")])
        old = rep("1.0.0", self.secret("a"))
        text["schema"]["t"]["params"].pop("tz")
        scan.stops(text, old, report.compare(text, old), [])
        got = self.seen(1, json.dumps(text))
        self.assertIn("| Запуск, протокол и схема | отвалилось | 0 | 1 | 0 |", got[1])

    def test_server_is_down(self) -> None:
        new = [self.secret("a"), check("server.start", "fail", area="contract", title=self.SECRET, actual=self.SECRET, cause="server-down")]
        self.expect(2, new, [self.secret("a")], self.table("| Чтение | проверено не всё | 2 | 0 | 0 |", "| Запуск, протокол и схема | отвалилось | 1 | 1 | 0 |"))

    def test_incomplete(self) -> None:
        old = [self.secret("a"), self.secret("g", area="index")]
        new = [self.secret("a"), self.secret("g", "skip", area="index", cause="no-engine")]
        self.expect(3, new, old, self.table("| Чтение | ничего не отвалилось | 2 | 0 | 0 |", "| Поиск и связи | проверено не всё | 0 | 0 | 1 |"))

    def test_no_previous_release(self) -> None:
        self.expect(3, [self.secret("a", "fail")], None, self.table("| Чтение | не с чем сравнить | 2 | 0 | 0 |", against="нет данных"))

    def test_scanner_failed(self) -> None:
        """Сканер упал, вышел с чужим кодом, не оставил отчёта или оставил нечитаемый."""
        fine = json.dumps(self.report(0, [self.secret("a")], [self.secret("a")]), ensure_ascii=False)
        want = 4, f"## Сверка с прошлым выпуском\n\n{public.STATUS[4]}\n{self.TAIL}"
        for name, code, text in (("исключение", 4, fine), ("чужой код", 139, fine), ("отчёта нет", 0, None), ("отчёт оборван", 0, fine[:-40]), ("в отчёте не то", 0, '{"verdict": [], "checks": "' + self.SECRET + '"}'),
                                 ("отчёт пуст", 1, ""), ("вердикт без проверок", 1, '{"verdict": {}}')):
            with self.subTest(name):
                self.assertEqual(self.seen(code, text), want)
        with self.subTest("настоящий сканер, неверный ключ"):
            self.assertEqual(self.seen(4, None, f"--{self.SECRET}", script="scan.py"), want)

    def test_every_value_is_checked(self) -> None:
        """Ответ unica на месте версии, раздела, статуса, причины или ссылки наружу не выходит."""
        whole = self.report(1, [self.secret("a", "fail", known={"url": self.LINK, "title": ""}), self.secret("w", "skip", area="write")], [self.secret("a")])

        def spoiled(node: Any) -> Any:
            if isinstance(node, dict):
                return {k: spoiled(v) for k, v in node.items()}
            return [spoiled(v) for v in node] if isinstance(node, list) else self.SECRET if isinstance(node, str) else node
        for code in public.STATUS:
            self.assertNotIn(self.SECRET, public.render(code, spoiled(whole)))
            for url in ("https://github.com/a/b/issues/1", "https://github.com/itrous/bsl-analyzer"):    # чужой issue; ошибка движка, issue для неё нет
                self.assertNotIn(url, public.render(code, {**whole, "checks": [check("a", "fail", known={"url": url, "title": ""})]}))
        self.assertIn(self.LINK, public.render(1, whole))

    @unittest.skipIf(os.name == "nt", "в Windows процесс снимают без сигнала")
    def test_cancelled(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fake, mark = Path(tmp) / "fake.py", Path(tmp) / "mark"
            fake.write_text(f"import pathlib, signal, sys, time\nm = pathlib.Path({str(mark)!r})\nsignal.signal(signal.SIGTERM, lambda *_: (m.write_text('снят'), sys.exit(143)))\nm.write_text('идёт')\ntime.sleep(60)\n", encoding="utf-8")
            start = f"import pathlib, sys; sys.path.insert(0, {str(HERE)!r}); import public; public.SCAN = pathlib.Path({str(fake)!r}); sys.exit(public.main())"
            p = subprocess.Popen([sys.executable, "-B", "-X", "utf8", "-c", start, str(Path(tmp) / "итог.md")], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            until = time.monotonic() + 30
            while not mark.exists() and time.monotonic() < until:
                time.sleep(0.05)
            p.terminate()
            self.assertEqual((p.wait(30), mark.read_text(encoding="utf-8")), (143, "снят"))


class Shape(unittest.TestCase):
    def test_paths(self) -> None:
        value = {"forms": ["a"], "rows": [{"a": 1}, {"b": {"c": None}}], "Имя склада": 1, "warnings": ["w"], "next": [{"tool": "t"}]}
        self.assertEqual(fields(value), {"forms", "forms[]", "rows", "rows[]", "rows[].a", "rows[].b", "rows[].b.c?", "*"})
        self.assertEqual(fields({"support": {"editable": False, "reason": "x"}, "reason": "y"}), {"support", "support.editable", "reason"}, "причины ограничения не станет вместе с ограничением")
        self.assertIsNone(shape({"ok": False, "summary": "нет"}))
        self.assertEqual(shape({"ok": True, "_text": "строка"}), {"ok", "текст"})
        for text in ("Готово", "Task is still working. Call unica.task.result"):    # текст рядом со structuredContent зависит от того, ушёл ли вызов в фон
            self.assertEqual(shape({"ok": True, "summary": "Готово", "_text": text, "_both": True}), {"ok", "summary"})
        self.assertEqual([show({"ok": True, "data": 1, "_text": "а\nб", "_both": x}) for x in (True, False)], ['{"ok": true, "data": 1}', "а\nб"])

    def test_emptied_list_is_lost(self) -> None:
        old, new = rep("1.0.0"), rep("1.1.0")
        old["shapes"]["t {}"][1], new["shapes"]["t {}"][1] = (sorted(shape({"ok": True, "kinds": x})) for x in (["a"], []))
        self.assertEqual([f["field"] for f in report.compare(new, old)["fields"]], ["kinds"])

    def test_emptied_field_is_lost(self) -> None:
        """Поле, в котором теперь всегда null, пустая строка или пустой список, пропало. То, что и раньше бывало пустым, - нет: хватит одного ответа со значением. Поле, в котором значения не было ни разу, можно и убрать."""
        for was, now, want in ((["a"], [None], ["x"]), (["a"], [""], ["x"]), (["a", None], ["", "б"], []), ([None], [""], []), ([None], ["a"], []), (["a"], [0], []), (["a"], [False], []), ([""], [...], []), ([None], [...], []), (["a"], [...], ["x"]), (["a", ""], [...], ["x"]), ([{"y": 1}], [None], ["x"]), ([["a"]], [[None]], ["x[]"]),
                               (["a"], [[]], ["x"]), ([["a"]], [[]], ["x"]), ([["a"]], [None], ["x"]), ([[]], [None], []), ([None], [[]], []), ([{"next": 1}], [{}], []), ([[]], [["a"]], []), ([["a"], []], [[], ["a"]], []), ([[]], [...], []), ([["a"], []], [...], ["x"])):
            old, new = rep("1.0.0"), rep("1.1.0")
            for r, values in ((old, was), (new, now)):
                r["shapes"] = {f"t {n}": ["t", sorted(shape({"ok": True, **({} if v is ... else {"x": v})}))] for n, v in enumerate(values)}
                r["shapes"].setdefault("t 1", ["t", ["ok"]])
            with self.subTest(was=was, now=now):
                lost = report.compare(new, old)["fields"]
                self.assertEqual([f["id"] for f in lost], [f"field.t.{x}" for x in want])
                self.assertEqual([f["what"] for f in lost if now != [...]], ["во всех ответах пусто" if x == "x" else "больше нет ни в одном ответе" for x in want if now != [...]])

    def test_fixed_error_takes_its_fields_away(self) -> None:
        """Ошибку исправили, и ответ больше не говорит, чего в нём не хватает: ни в сравнении двух прогонов, ни в остановках таких полей нет. Поле с самим результатом, пропавшее вместе с ними, останавливает."""
        row, miss = {"at": "main:Catalog.Склады", "kind": "Catalog"}, {"path": "src/Roles/Р/Ext/Rights.xml", "code": "not_found", "detailCode": "no_owner", "message": "нет"}
        cases: tuple[tuple[str, dict, dict, set[str]], ...] = (
            ("#2548: части объекта находятся", {"data": {"items": [row, miss]}}, {"data": {"items": [row, {"path": miss["path"], **row}]}}, {"data.items[].at"}),
            ("#3805: тип показан полностью", {"data": {"props": {"type": {"variants": [{"kind": "string"}], "incomplete": True}}}}, {"data": {"props": {"type": {"variants": [{"kind": "string"}]}}}}, {"data.props.type.variants"}),
            ("#3805: предупреждений нет", {"data": {"status": "ok", "diagnostics": [{"code": "x", "message": "incomplete"}], "warnings": ["x"]}}, {"data": {"status": "ok"}}, {"data.status"}),
            ("check проверил всё", {"data": {"checks": [{"id": "а", "status": "passed", "reason": None}, {"id": "б", "status": "notRun", "reason": "нет git"}]}}, {"data": {"checks": [{"id": "а", "status": "passed", "reason": None}, {"id": "б", "status": "passed", "reason": None}]}}, {"data.checks"}),
            ("поиск показывает всё", {"data": {"totals": {"files": 3, "rest": {"files": 1}}}}, {"data": {"totals": {"files": 3}}}, {"data.totals"}),
            ("diff плана целиком", {"data": {"chunks": ["к"], "cursor": "1"}, "cursor": "1"}, {"data": {"chunks": ["к"]}}, {"data.chunks"}),
            ("комментарий разобран", {"data": {"docFields": {"description": "о", "unparsed": ["у"]}}}, {"data": {"docFields": {"description": "о"}}}, {"data.docFields"}),
            ("все строки поместились", {"data": {"items": [row], "overBudget": True, "missingAreas": [{"at": "x"}], "limits": ["l"]}, "next": [{"tool": "view"}]}, {"data": {"items": [row]}}, {"data.items"}))
        was, now = rep("1.0.0"), rep("1.1.0")

        def lost(before: Any, after: Any) -> set[str]:
            old, new = ({**r, "shapes": {"t {}": ["t", sorted(f)]}} for r, f in ((was, before), (now, after)))
            down, odd = twice(new, new, old)
            self.assertEqual(odd, set())
            return down
        for name, bad, good, main in cases:
            before, after = (shape({"ok": True, **r}) for r in (bad, good))
            with self.subTest(name):
                self.assertEqual(lost(before, after), set())
                self.assertEqual(lost(before, {f for f in after if not f.startswith(tuple(main))}), {f"field.t.{f}" for f in main})
        for f in ("data.items[].at", "data.items[].kind", "data.matches[].code", "data.message", "data.rest", "data.props.reason", "data.matches[].reason", "data.checks[].status", "data.dependencies[].version", "summary", "rev"):    # похожее имя в другом месте - результат
            before = shape({"ok": True, **functools.reduce(lambda v, x: {x[:-2]: [v]} if x.endswith("[]") else {x: v}, reversed(f.split(".")), 1)})
            self.assertEqual(lost(before, before - {f}), {f"field.t.{f}"}, f)

    def test_same_answers_of_two_runs_are_equal(self) -> None:
        def run(name: str, uid: str) -> str:
            root = rf"C:\Users\Имя Фамилия\Temp\unica-map-{name}\b0"
            return norm(json.dumps({"path": root + r"\src\a.xml", "taskId": f"{uid}-1111-4111-8111-111111111111", "updatedAtEpochMs": int(uid, 16)}, ensure_ascii=False))
        self.assertEqual(run("ab12cd", "0a1b2c3d"), run("zz_9", "aabbccdd"))
        self.assertNotIn("Имя", run("ab12cd", "0a1b2c3d"))
        self.assertEqual(label("task.get", {"taskId": "0a1b2c3d-1111-4111-8111-111111111111"}), label("task.get", {"taskId": "aabbccdd-1111-4111-8111-111111111111"}))

    def test_long_word_is_read_once(self) -> None:
        """Ответ чистится до обрезки, и слово в нём бывает длинным: время растёт вместе с длиной, а не с её квадратом."""
        self.assertEqual(hide("(/tmp/unica-map-ab1/b0/src/a.xml) /opt/unica-0.18.0/bin/x"), "(~/src/a.xml) …/bin/x")
        for word in ("x" * 30000, "a/" * 15000):
            begin = time.perf_counter()
            self.assertEqual(norm(word), word)
            self.assertLess(time.perf_counter() - begin, 3)


class Processes(unittest.TestCase):
    INIT = ("say = lambda m, r: print(json.dumps({'id': m['id'], 'result': r}), flush=True)\n"
            "for line in sys.stdin:\n    m = json.loads(line)\n    if m.get('method') == 'initialize': say(m, {'serverInfo': {'name': 'x'}})\n")

    def setUp(self) -> None:
        self.box, self.lab = Path(tempfile.mkdtemp()), Lab([])
        self.addCleanup(server.remove, self.box)    # Windows отпускает файлы завершённого процесса не сразу
        self.plugin = release.Plugin(Path(sys.executable), self.box / "runtime", "1.0.0")

    def program(self, body: str) -> list[str]:
        path = self.box / "program.py"
        path.write_text(f"import json, os, sys, time\n{body}", encoding="utf-8")
        return [sys.executable, str(path)]

    def server(self, body: str) -> contextlib.AbstractContextManager[Server]:
        return self.lab.server(self.plugin, self.box / "home", self.box, self.program(body))

    def statuses(self) -> dict[str, str]:
        extras.processes(self.lab)
        return {c["id"]: c["status"] for c in self.lab.checks}

    def test_hung_server_is_stopped(self) -> None:
        with self.server(self.INIT) as s:
            self.assertIn("silent", s.rpc("x", timeout=0.2))
            self.assertTrue(s.alive(), "один долгий ответ ещё не зависание")
            s.rpc("x", timeout=0.2)
            s.p.wait(5)
            self.assertIn("dead", s.rpc("x", timeout=30))
        self.assertEqual(self.statuses()["server.alive"], "fail")

    def test_no_answer_to_last_call(self) -> None:
        with self.server(self.INIT) as s:
            s.rpc("x", timeout=0.2)
        self.assertIn("нет ответа на последний вызов", self.lab.fallen[0])

    def test_incomplete_message_is_not_an_answer(self) -> None:
        with self.server(self.INIT + "    elif 'id' in m:\n        while True: print(json.dumps({'id': m['id']}), '{}', json.dumps({'method': 'x'}), sep='\\n', flush=True)\n") as s:
            self.assertIn("silent", s.rpc("x", timeout=0.5))
            self.assertIn("silent", s.rpc("x", timeout=0.5))    # второй вызов подряд без ответа: сервер завис
            s.p.wait(5)
        self.assertIn("дважды подряд", self.lab.fallen[0])

    def test_closed_output_is_a_crash(self) -> None:
        with self.server(self.INIT + "    elif 'id' in m: os.close(1); time.sleep(60)\n") as s:
            self.assertIn("dead", s.rpc("x", timeout=30))
        self.assertEqual(len(self.lab.fallen), 1)

    def test_crash_is_remembered(self) -> None:
        with self.server(self.INIT):
            pass
        self.assertEqual(self.lab.fallen, [])
        with self.server(self.INIT + "    elif 'id' in m: sys.exit('boom')\n") as s:
            self.assertIn("dead", s.rpc("x"))
        self.assertIn("boom", self.lab.fallen[0])

    def test_crash_at_exit(self) -> None:
        """Упал, когда закрыли ввод: прогон выполнен, но повтором такое не снимается."""
        for ending, crash in (("os.abort()", True), ("sys.exit(1)", None)):
            self.lab = Lab([])
            with self.server(self.INIT + ending + "\n"):
                pass
            self.assertEqual((self.lab.fallen, self.statuses()["server.exit"]), ([], "fail"))
            self.assertEqual([c.get("crash") for c in self.lab.checks if c["id"] == "server.exit"], [crash])

    def test_time_is_over(self) -> None:
        with self.server(self.INIT) as s, mock.patch.object(Server, "until", 0):
            self.assertIn("silent", s.rpc("x"))
            self.assertFalse(self.lab.well())
            self.assertEqual(self.statuses()["server.alive"], "fail")

    def test_junk_and_panic_are_noticed(self) -> None:
        body = "print('[1]', flush=True)\nprint('text', flush=True)\nsys.stderr.write(\"thread 'main' panicked at src/a.rs:1:2:\\nboom\\n\")\n"
        with self.server(body + self.INIT):
            pass
        got = self.statuses()
        self.assertEqual([got[f"server.{x}"] for x in ("alive", "exit", "stdout", "panic", "daemon")], ["pass", "pass", "fail", "fail", "pass"])
        self.assertIn("boom", self.lab.panics[0])

    def test_task_over_time_is_cancelled(self) -> None:
        """Срок сканера вышел: задание отменено, и его конца сканер дождался. Успевшее закончиться само даёт свой итог, упавшее - своё."""
        for name, last, want in (("отменено", {"ok": False, "summary": "Task was cancelled", "diagnostics": [{"code": "task_cancelled"}]}, (False, True)), ("успело", {"ok": True, "data": {"done": 1}}, (True, False)),
                                 ("отказало", {"ok": False, "summary": "bad", "diagnostics": [{"code": "bad_value"}]}, (False, False)), ("не останавливается", None, (False, True))):
            body = "over, asked = 0, []\n" + self.INIT + ("    elif 'id' in m:\n        name = m['params']['name'][6:]; asked.append(name); over += name == 'task.cancel' or over > 0\n"
                                                         f"        end = {last!r}\n        say(m, {{'structuredContent': dict(end, asked=asked) if end and over > 2 else {{'ok': True, 'data': {{'task': {{'taskId': 'n1', 'status': 'working'}}}}}}}})\n")
            with self.subTest(name), mock.patch.object(server, "CANCEL", 0.5), self.server(body) as s:
                r = s.call("view", {}, timeout=0.2)
                self.assertEqual((r["ok"], server.halted(r)), want)
                self.assertEqual((r.get("asked") or ["task.cancel"]).count("task.cancel"), 1)

    def test_task_lost_with_its_daemon(self) -> None:
        """Демон остановился по правилам, пока шло задание: это срыв прогона. Живой демон или упавший задание терять не вправе."""
        refusal = {"ok": False, "summary": "Task failed", "diagnostics": [{"code": "task_failed", "failureReason": "interrupted"}]}
        for name, code, reply, want in (("остановился", 0, refusal, True), ("код виден не сразу", 0, refusal, True), ("упал", 101, refusal, False), ("жив", None, refusal, False), ("отказ по делу", 0, {"ok": False, "summary": "x", "diagnostics": [{"code": "not_found"}]}, False)):
            with self.subTest(name), self.server(self.INIT + f"    elif 'id' in m: say(m, {{'structuredContent': {reply!r}}})\n") as s:
                s.exits[7] = mock.Mock(code=mock.Mock(side_effect=itertools.chain([None] * 3 * name.startswith("код"), itertools.repeat(code))))
                with mock.patch.object(server, "daemons", side_effect=itertools.chain([{7: "unica"}], itertools.repeat({7: "unica"} if code is None else {}))):
                    self.assertEqual(server.halted(s.call("view", {})), want)
                    self.assertFalse(server.halted(s.call("view", {})), "следующий вызов шёл уже к новому демону")

    def test_daemon_is_judged_by_its_own_call(self) -> None:
        """Прежний демон ушёл по правилам ещё до вызова, а упал уже новый: это не срыв. Новому демону мог достаться прежний номер."""
        refusal = {"ok": False, "summary": "Task failed", "diagnostics": [{"code": "task_failed"}]}
        for name, seen, codes, want in (("упал следующий", [{8}, set()], {8: 101}, [False]), ("тот же номер", [{7}, set(), {7}, set()], {7: 0}, [True, True])):
            with self.subTest(name), self.server(self.INIT + f"    elif 'id' in m: say(m, {{'structuredContent': {refusal!r}}})\n") as s:
                s.exits[7] = mock.Mock(code=lambda: 0)
                with mock.patch.object(server, "Exit", lambda p, codes=codes: mock.Mock(code=lambda: codes[p])), mock.patch.object(server, "daemons", side_effect=itertools.chain([dict.fromkeys(x, "unica") for x in seen], itertools.repeat({}))):
                    self.assertEqual([server.halted(s.call("view", {})) for _ in want], want)

    def test_background_task_is_awaited(self) -> None:
        body = self.INIT + ("    elif 'id' in m:\n        t = m['params']['name'] != 'unica.task.result'\n"
                            "        say(m, {'structuredContent': {'ok': True, 'data': {'task': {'taskId': 'n1', 'status': 'queued'}} if t else {'done': m['params']['arguments']['taskId']}}})\n")
        with self.server(body) as s:
            self.assertEqual(s.call("view", {})["data"], {"done": "n1"})
            self.assertEqual(working(s.call("task.get", {"taskId": "n1"})), "n1", "о самом задании спрашивают без ожидания")

    def test_task_finished_on_its_way_to_background(self) -> None:
        """Вместо итога пришло «Task completed»: за итогом сканер идёт сам, и поля те же, что у прямого ответа."""
        body = "asked = []\n" + self.INIT + ("    elif 'id' in m:\n        name = m['params']['name']; asked.append(name)\n"
                                            "        task = name != 'unica.task.result' or not m['params']['arguments'].get('waitMs')\n"
                                            "        data = {'task': {'taskId': 'n1', 'status': 'completed'}} if task else {'done': len(asked)}\n"
                                            "        say(m, {'structuredContent': {'ok': True, 'summary': 's', 'data': data}, 'content': [{'type': 'text', 'text': 's'}]})\n")
        with self.server(body) as s:
            got = s.call("apply", {})
            self.assertEqual((got["data"], shape(got)), ({"done": 2}, {"ok", "summary", "data", "data.done"}))
            for name in ("task.get", "task.cancel", "task.result"):    # здесь спрашивают о задании, и ответ о нём - уже ответ
                self.assertEqual(s.call(name, {"taskId": "n1"})["data"]["task"]["status"], "completed", name)

    def test_transport_failure_is_repeated(self) -> None:
        for n, refusal in enumerate(({"diagnostics": [{"code": "task_transport_failed", "outcome": "retry"}]}, {"diagnostics": [{"code": "task_backend_failed", "outcome": "retry", "detailCode": "backend_busy"}]},
                                     {"summary": "daemon invocation submission rejected: overloaded"}, {"summary": "failed to spawn protocol-v5 daemon: startup deadline expired before process creation"}), 1):
            body = "n = 0\n" + self.INIT + f"    elif 'id' in m:\n        n += 1\n        say(m, {{'structuredContent': {{'ok': True}} if n > 2 else {{'ok': False, **{refusal!r}}}}})\n"
            with mock.patch.object(server, "PAUSE", 0), self.server(body) as s:
                self.assertTrue(s.call("view", {})["ok"], refusal)
            self.assertEqual(self.lab.repeated, 2 * n)
        for code, again in (("submit_not_delivered", True), ("outcome_uncertain", False), ("receipt_pending", False)):
            self.assertEqual(server.busy({"ok": False, "_rpc": {"code": -32000, "message": "", "data": {"code": code}}}), again, "повторять можно, только если вызов не выполнялся")

    def test_late_daemon_is_not_a_crash(self) -> None:
        """Сервер вышел, не дождавшись своего демона: запускается ещё раз, а упавший по другой причине - нет."""
        for why, starts in (("daemon 7 exited before readiness with exit code: 0", 2), ("boom", 1)):
            self.lab, tries = Lab([]), self.box / f"tries{starts}"
            body = self.INIT + f"    elif 'id' in m:\n        f = open({str(tries)!r}, 'a+'); f.write('x'); f.seek(0)\n        if len(f.read()) == 1: f.close(); sys.exit({why!r})\n        say(m, {{'structuredContent': {{'ok': True}}}})\n"
            with self.assertRaisesRegex(Down, "late1.*boom") if starts == 1 else contextlib.nullcontext():
                self.assertTrue(self.lab.steady(self.plugin, self.box / f"late{starts}", self.box, self.program(body)).alive())
            self.lab.close()
            self.assertEqual((len(tries.read_text()), bool(self.lab.fallen)), (starts, starts == 1))

    def test_stand_that_did_not_start_is_named(self) -> None:
        """Основной сервер работает, а один из стендов нет: причина стоит над картой и в сводке."""
        with mock.patch.object(Lab, "steady", side_effect=[mock.Mock(), Down("bh0: сервер завершился. Журнал: boom")]), contextlib.redirect_stdout(io.StringIO()):
            got = scan.scan(self.plugin, None, "1.1.0", False, True)
        self.assertEqual(verdict(got, rep("1.0.0", check("a"))), (["server.start"], {}))
        self.assertIn("bh0: сервер завершился", report.summary(got, None))
        report.html(got, None, self.box / "map.html")
        page = (self.box / "map.html").read_text(encoding="utf-8")
        self.assertIn("bh0: сервер завершился", page)
        self.assertLess(page.index('id="why"'), page.index("<main"))

    def test_lost_daemon(self) -> None:
        """Считается только демон, при котором уже приходили ответы: не успевшего подготовиться сервер снимает сам."""
        with self.server(self.INIT + "    elif 'id' in m: say(m, {'structuredContent': {'ok': True}})\n") as s, mock.patch.object(server, "daemons", side_effect=lambda home: dict(seen)):
            for seen in ({1: "unica"}, {2: "unica"}):
                s.watch()
            self.assertEqual(s.lost, [])
            s.call("view", {})
            s.watch()
            seen = {3: "unica"}
            s.watch()
            self.assertEqual(s.lost, ["демон 2 завершился сам, код неизвестен"])
            s.call("view", {})
            s.watch()
            with mock.patch.object(server, "busy", side_effect=[True, False]), mock.patch.object(server, "starved", return_value=True), mock.patch.object(server, "PAUSE", 0):
                s.ask("view", {})
            s.watch()
            seen = {4: "unica"}    # не успел записать состояние и остановился сам, хотя и не сразу
            s.watch()
            self.assertEqual(len(s.lost), 1)
            s.call("view", {})
            s.watch()
            seen = {5: "unica"}    # а новый демон упал
            s.watch()
            self.assertEqual(s.lost[1:], ["демон 4 завершился сам, код неизвестен"])
            s.call("view", {})
            s.watch()
            seen = {}    # упал, и только потом новый не успел подняться: жалоба его не оправдывает
            with mock.patch.object(server, "busy", side_effect=[True, False]), mock.patch.object(server, "starved", return_value=True), mock.patch.object(server, "PAUSE", 0):
                s.ask("view", {})
            s.watch()
            self.assertEqual(s.lost[2:], ["демон 5 завершился сам, код неизвестен"])
        self.assertEqual(self.statuses()["server.daemon"], "fail")
        self.assertTrue(next(c for c in self.lab.checks if c["id"] == "server.daemon")["crash"])

    def test_exit_code_seen_late(self) -> None:
        """В Linux код завершившегося процесса виден не сразу: спросить надо ещё раз, но не дольше секунды."""
        for codes, lost, left in (([None, None, 0], [], 1), ([None, 3], ["код 3"], 0), ([None], ["код неизвестен"], 0)):
            with self.subTest(codes), self.server(self.INIT + "    elif 'id' in m: say(m, {'structuredContent': {'ok': True}})\n") as s:
                s.exits[7], seen = mock.Mock(code=mock.Mock(side_effect=itertools.chain(codes, itertools.repeat(codes[-1])))), {7: "unica"}
                with mock.patch.object(server, "daemons", side_effect=lambda home: dict(seen)):
                    s.watch()
                    s.call("view", {})
                    s.watch()
                    seen, begin = {}, time.monotonic()
                    s.watch()
                self.assertEqual(([x.split(", ")[1] for x in s.lost], s.left), (lost, left))
                self.assertLess(time.monotonic() - begin, 3)

    def test_daemon_that_left_by_the_rules(self) -> None:
        """Код 0 - демон остановился сам, не подтвердив запись квитанции. Любой другой код - падение."""
        for code, lost in ((0, []), (1, ["код 1"]), (101, ["код 101"])):
            with self.subTest(code), self.server(self.INIT + "    elif 'id' in m: say(m, {'structuredContent': {'ok': True}})\n") as s:
                p = subprocess.Popen([sys.executable, "-c", f"input(); raise SystemExit({code})"], stdin=subprocess.PIPE)
                with mock.patch.object(server, "daemons", side_effect=lambda home: {p.pid: "unica"} if s.exits.get(p.pid) is None or s.exits[p.pid].code() is None else {}):
                    s.watch()
                    s.call("view", {})
                    s.watch()
                    p.stdin.write(b"\n")
                    p.stdin.close()    # не wait(): в Linux он забрал бы код вместо проверки
                    end = time.monotonic() + 20
                    while s.exits[p.pid].code() is None and time.monotonic() < end:
                        time.sleep(0.05)
                    s.watch()
                self.assertEqual(([x.split(", ")[1] for x in s.lost], s.left), (lost, int(not code)))
                p.wait(10)

    def test_only_own_daemon_is_stopped(self) -> None:
        """Номер из забытого файла мог достаться чужому процессу: чужую программу не трогаем."""
        alien = subprocess.Popen(self.program("time.sleep(60)"))
        self.addCleanup(alien.wait)
        self.addCleanup(alien.kill)
        where = self.box / "home/state/daemon-1"
        where.mkdir(parents=True)
        (where / "endpoint.json").write_text(json.dumps({"pid": alien.pid}), encoding="utf-8")
        server.kill_daemon(self.box / "home")
        self.assertIsNone(alien.poll())
        self.assertTrue(server.image(alien.pid), "процесс виден, но это не unica")

    def test_cancelled(self) -> None:
        with mock.patch.object(Server, "until", 0), mock.patch.object(Server, "cancelled", False), self.server(self.INIT) as s:
            Server.cancel()
            s.p.wait(5)
            self.assertRaises(Down, Server, self.plugin, self.box / "next", self.box, self.program(self.INIT))

    def run_command(self, body: str) -> subprocess.CompletedProcess:
        return command(self.program(body), clean_env(self.box / "home", self.plugin, self.box), self.box)

    def test_command_line(self) -> None:
        self.assertEqual(self.run_command("print(1)").stdout, "1\n")
        self.assertEqual(self.run_command("sys.exit(1)").returncode, 1, "отказ - ещё не падение")
        for until, body, word in ((0, "", "не запускалась"), (time.monotonic() + 1, "time.sleep(60)", "не завершилась"), (float("inf"), "os.abort()", "упала")):
            self.lab = Lab([])
            with self.subTest(word), mock.patch.object(Server, "until", until):
                self.lab.safe("команда", lambda body=body: self.run_command(body))
            self.assertIn(word, self.lab.fallen[0])
            self.assertEqual(self.lab.checks, [])

    def test_command_does_not_wait_for_a_daemon(self) -> None:
        """Команда поднимает демона и выходит, а он наследует её вывод: ждать его выхода нельзя."""
        begin = time.monotonic()
        got = self.run_command("import subprocess\nsubprocess.Popen([sys.executable, '-c', 'import time; time.sleep(8)'], close_fds=False, cwd=sys.prefix)\nprint('готово'.encode() and 1)")
        self.assertEqual(got.stdout, "1\n")
        self.assertLess(time.monotonic() - begin, 7)

    def test_own_settings_are_dropped(self) -> None:
        foreign = {"GIT_DIR": "x", "GIT_WORK_TREE": "x", "GIT_INDEX_FILE": "x", "XDG_CONFIG_HOME": "x", "UNICA_DAEMON_IDLE_GRACE_MS": "1", "CODEX_HOME": "x", "https_proxy": "http://localhost", "UNICA_PROVIDER_STATE_DIR": "x", "GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "color.ui"}
        with mock.patch.dict(os.environ, foreign):
            env = clean_env(self.box / "home", self.plugin, self.box)
        self.assertFalse(foreign.items() & env.items())
        self.assertFalse({"CODEX_HOME", "GIT_DIR", "XDG_CONFIG_HOME", "GIT_CONFIG_COUNT", "GIT_CONFIG_KEY_0"} & env.keys())
        self.assertEqual(env["UNICA_ERROR_REPORTING"], "0")
        for key in ("HOME", "USERPROFILE", "LOCALAPPDATA", "UNICA_PROVIDER_STATE_DIR"):
            self.assertTrue(env[key].startswith(str(self.box)), key)


class Releases(unittest.TestCase):
    TAGS = "".join(f"x\trefs/tags/{t}\n" for t in ("v1.9.0", "v1.10.0", "v1.10.0^{}", "v1.11.0-rc.1", "alpha"))

    def test_failure_is_unavailable(self) -> None:
        with tempfile.TemporaryDirectory() as tmp, mock.patch("time.sleep"), mock.patch("builtins.print"):
            for how in ({"side_effect": OSError("нет git")}, {"side_effect": subprocess.TimeoutExpired("git", 1)}, {"return_value": mock.Mock(returncode=128, stderr=b"no network")}):
                with self.subTest(how), mock.patch.object(release.subprocess, "run", **how):
                    self.assertRaises(release.Unavailable, release.published)
                    self.assertRaises(release.Unavailable, release.get, "1.0.0", Path(tmp))
                    self.assertIsNone(release.source("1.0.0", Path(tmp)), "без исходников прогон продолжается")

    def test_git_of_the_caller(self) -> None:
        """Запуск из хука или rebase -x: выпуск скачан байт в байт, репозиторий пользователя не тронут."""
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp:
            box = Path(tmp)
            clean = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}

            def git(where: str, *args: str) -> str:
                return subprocess.run(["git", "-C", str(box / where), "-c", "user.name=x", "-c", "user.email=x@example.invalid", "-c", "commit.gpgsign=false", "-c", "core.autocrlf=false", *args], env=clean, check=True, capture_output=True, text=True, timeout=60).stdout
            for name in ("market", "mine"):
                (box / name).mkdir()
                (box / name / "a.txt").write_bytes(b"1\n2\n")
                git(name, "init", "-q")
                git(name, "add", ".")
                git(name, "commit", "-qm", name)
            git("market", "tag", "v1.0.0")
            (box / "xdg/git").mkdir(parents=True)
            (box / "xdg/git/attributes").write_text("* text eol=crlf\n", encoding="utf-8")
            state = lambda: (git("mine", "rev-parse", "HEAD"), git("mine", "status", "--porcelain"), (box / "mine/.git/config").read_bytes())  # noqa: E731
            was = state()
            with mock.patch.dict(os.environ, {"GIT_DIR": str(box / "mine/.git"), "GIT_WORK_TREE": str(box / "mine"), "GIT_INDEX_FILE": str(box / "mine/.git/index"), "XDG_CONFIG_HOME": str(box / "xdg")}):
                release._git("clone", "-q", "--branch", "v1.0.0", str(box / "market"), str(box / "got"))
            self.assertEqual((box / "got/a.txt").read_bytes(), b"1\n2\n")
            self.assertEqual(state(), was)

    def test_engine_beside_the_core(self) -> None:
        """Движка нет рядом - проверка пропущена. Файл на месте, а unica его не запустила - это сбой, пропуском его не объяснить."""
        with tempfile.TemporaryDirectory() as tmp:
            core = Path(tmp) / f"unica{release.EXE}"
            core.write_bytes(b"")
            (Path(tmp) / f"bsl-analyzer{release.EXE}").write_bytes(b"")
            lab = Lab([])
            lab.lacks = release.Plugin(core, Path(tmp), "").lacks
            self.assertEqual((lab.lacks, release.Plugin(Path(tmp), Path(tmp), "").lacks), (("v8-runner",), ()))
            inside = Path(tmp) / "v8-runner-linux-x86_64-musl"    # так его раскладывает сборка
            inside.mkdir()
            (inside / f"v8-runner{release.EXE}").write_bytes(b"")
            self.assertEqual(release.Plugin(core, Path(tmp), "").lacks, ())
        for name, want in (("bsl-analyzer", "fail"), ("v8-runner", "skip")):
            r = {"ok": False, "summary": f"{name} is not available", "diagnostics": [{"code": "bundled_tool_missing"}]}
            lab.add(name, name, False, tool="view", call=Call("view", {}, r))
            self.assertEqual(lab.checks[-1]["status"], want, name)
        old = rep("1.0.0", check("bsl-analyzer"))
        self.assertEqual(set(verdict(rep("1.1.0", lab.checks[0]), old)[1]), {"bsl-analyzer"})

    def test_run_without_an_engine_is_skipped(self) -> None:
        """v8-runner нет: пробный запуск и выбор базы названы пропущенными, а не исчезли из отчёта."""
        lab = Lab([])
        lab.s = mock.Mock(plugin=mock.Mock(runner=False))
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(lab, "call", lambda tool, args, *_, **__: Call(tool, args, {"ok": False})):
            params.service(lab, mock.Mock(ws=server.lay(Path(tmp) / "w")))
        self.assertEqual({c["id"]: c["cause"] for c in lab.checks if c["status"] == "skip"}, {"run.dryRun": "no-engine", "run.infobase": "no-engine"})

    def test_refused_task_is_not_skipped(self) -> None:
        """Номера задания нет, потому что вызов отказан: это не «ответ пришёл сразу»."""
        for ok, want in ((True, "skip"), (False, "fail")):
            lab = Lab([])
            lab.s = mock.Mock(ask=lambda *_, ok=ok: {"ok": ok, "summary": "x"}, plugin=mock.Mock(runner=False))
            with mock.patch.object(lab, "call", lambda tool, args, *a, **kw: Call(tool, args, {"ok": False})), contextlib.suppress(AttributeError, TypeError, OSError):
                extras.service(lab, mock.Mock(ws=Path("нет/такой")))
            self.assertEqual({c["status"] for c in lab.checks if c["id"].startswith("task.")}, {want})

    def test_baseline(self) -> None:
        with mock.patch.object(release, "_git", return_value=self.TAGS):
            self.assertEqual(release.published(), "1.10.0", "предварительный выпуск не годится")
            self.assertEqual(release.published("1.10.0"), "1.9.0")
            self.assertEqual(release.published("1.10.0", same=True), "1.10.0", "своя сборка между выпусками")
            for publish, want in ((False, "1.10.0"), (True, release.published("1.10.0"))):
                args = argparse.Namespace(baseline=None, plugin=Path("x"), publish=publish, quick=False)
                with self.subTest(publish=publish), mock.patch.object(scan, "by_version", side_effect=lambda v, _: v):
                    self.assertEqual(scan.previous(args, "1.10.0"), want, "повтор задачи после публикации не сравнивает выпуск с самим собой")
            self.assertNotEqual(release.published("1.10.0"), "1.10.0")
            self.assertRaises(release.Unavailable, release.published, "1.9.0")

    def by_version(self, runs: list[dict], ready: str = "", seconds: float = 1) -> dict:
        with tempfile.TemporaryDirectory() as tmp, contextlib.ExitStack() as s:
            if ready:
                (Path(tmp) / "1.0.0").mkdir()
                (Path(tmp) / "1.0.0/report.json").write_text(ready, encoding="utf-8")
            for m in (mock.patch.object(scan, "scan", side_effect=runs), mock.patch.object(scan, "save"), mock.patch.object(release, "get"), mock.patch.object(release, "source"), mock.patch("time.monotonic", side_effect=[0, seconds]), mock.patch("builtins.print")):
                s.enter_context(m)
            return scan.by_version("1.0.0", mock.Mock(out=Path(tmp), fresh=False, quick=False))

    def test_previous_release_is_repeated_once(self) -> None:
        cut, full = rep("1.0.0", check("server.start", "fail")), rep("1.0.0", check("a"))
        for c in SELF:
            unsure = rep("1.0.0", check("a"), blind(c))
            self.assertIs(self.by_version([unsure, full]), full)
            self.assertIs(self.by_version([full], json.dumps(unsure)), full)
        self.assertIs(self.by_version([cut, full]), full)
        self.assertIs(self.by_version([cut], seconds=scan.LIMIT), cut, "зависшую версию второй раз не ждём")
        for ready in ('{"checks": [', "{}", json.dumps(cut), json.dumps({**full, "quick": True}), json.dumps({**full, "scanner": "другой"})):
            self.assertIs(self.by_version([full], ready), full)
        self.assertEqual(self.by_version([], json.dumps(full)), full)


class Truth(unittest.TestCase):
    """Чего нет в выгрузке, то валит проверку, а не исчезает из сравнения. Ответы сервера подменены."""

    def ask(self, f: Any, *args: Any, data: Any = lambda tool, args: {}, ok: bool = True, say: str = "отказ") -> dict[str, str]:
        lab = Lab([])
        with mock.patch.object(lab, "call", lambda tool, args, *a, **kw: Call(tool, args, {"ok": ok, "summary": say, "data": data(tool, args)})), mock.patch("time.sleep"):
            f(lab, *args)
        return {c["id"]: c["status"] for c in lab.checks}

    def setUp(self) -> None:
        self.main, self.ext = Dump(REFERENCE / "main", "main"), Dump(REFERENCE / "ext", "ext")

    def test_lists(self) -> None:
        def items(prefix: str) -> Any:
            return lambda tool, args: {"items": [{"at": f"{prefix}:{k}.{n}"} for k, n in self.ext.order if args["at"] == f"ext:{k}"]}
        for prefix, want in (("ext", {"pass"}), ("main", {"fail"})):
            got = self.ask(reads.objects, self.ext, data=items(prefix))
            self.assertEqual({s for i, s in got.items() if i.startswith("ext.list.")}, want)

    def test_workspace_card(self) -> None:
        main, ext = {"name": "main", "kind": "configuration", "path": "src", "new": 1}, {"name": "ext", "kind": "extension", "path": "ext"}
        for sets, want in (([main, ext], "pass"), ([main], "fail"), ([main, ext, ext], "fail"), ([main, {**ext, "path": "src"}], "fail"), ([main, {**ext, "kind": "configuration"}], "fail")):
            self.assertEqual(self.ask(reads.configuration, self.main, data=lambda *_, sets=sets: {"sourceSets": sets})["view.workspace"], want, sets)

    def test_name_shown_twice(self) -> None:
        self.main.objects = [self.main.by["main:Catalog.Склады"]]
        syn = self.main.objects[0].scalars()["Synonym"]
        for props, want in (({"codeLength": 9}, "pass"), ({"codeLength": 8, "properties": {"codeLength": 9}}, "fail"), ({"codeLength": 9, "properties": {"codeLength": 8}}, "fail"),
                            # раздел о чём-то другом: автор, история, владелец. Его слова не свойства справочника
                            ({"codeLength": 9, "owner": {"kind": "Configuration", "synonym": "ru = 'Иное'", "comment": "x", "type": "x", "codeLength": 8, "forms": {"codeLength": 8}}}, "pass")):
            with self.subTest(props):
                self.assertEqual(self.ask(reads.objects, self.main, data=lambda *_, p=props: {"props": {"synonym": syn, **p}})["node.Catalog.Склады.props"], want)

    def test_empty_answer_is_not_the_truth(self) -> None:
        alien = {"matches": [{"at": "ext:CommonModule.НетТакого.Method.А.Body#L1", "line": 1, "column": 1}]}
        self.assertEqual(self.ask(finds.text, [self.ext], data=lambda *_: alien)["search.text.7"], "fail", "текста нет нигде, а вхождение показано")
        for f, args in ((finds.resolve, ([(self.ext, "ext/")],)), (finds.names, (self.main, self.ext)), (finds.references, (self.main, self.ext)), (reads.addresses, (self.main,))):
            got = self.ask(f, *args)
            self.assertFalse({i for i, s in got.items() if s == "pass"} - {"view.relations.open"}, f.__name__)

    def test_diagnostic_without_a_message(self) -> None:
        """Дефект подсажен, а в ответе строка без текста: замеченным он не считается."""
        for rows, want in (([{"message": "нет объекта"}], "pass"), ([{}], "fail"), ([{"message": "нет объекта"}, {"message": ""}], "fail"), ([], "fail")):
            with self.subTest(rows), tempfile.TemporaryDirectory() as tmp:
                pool, answers = mock.MagicMock(all=[1]), iter([[], rows])
                pool.take.return_value.__enter__.return_value.ws = server.lay(Path(tmp) / "w")
                with mock.patch.object(extras, "DEFECTS", [d for d in extras.DEFECTS if d.id == "borrowed"]):
                    self.assertEqual(self.ask(extras.defects, pool, data=lambda *_, a=answers: {"diagnostics": next(a)}), {"defect.borrowed": want})
        # check отказал: засчитан только отказ, который назвал дефект. Про одинаковые uuid отказ сам по себе не говорит ничего
        for name, say, want in (("xml", "internal error", "fail"), ("xml", "failed to parse Catalogs/Договоры.xml: expected 'Catalog' tag, not 'Каталог' at 135:2", "pass"), ("bsl", "internal error", "fail"),
                                ("bsl", "BSL structure is unavailable: Неожиданный токен 'Процедура' at line 20, column 1", "pass"), ("bsl", "Expected EndFunction at line 18", "pass"), ("bsl", "Expected EndFunction at line 3", "fail"), ("uuid", "internal error", "fail")):
            with self.subTest(name, say=say), tempfile.TemporaryDirectory() as tmp:
                pool = mock.MagicMock(all=[1])
                pool.take.return_value.__enter__.return_value.ws = server.lay(Path(tmp) / "w")
                with mock.patch.object(extras, "DEFECTS", [d for d in extras.DEFECTS if d.id == name]):
                    self.assertEqual(self.ask(extras.defects, pool, ok=False, say=say), {f"defect.{name}": want})

    def test_plan_diff(self) -> None:
        """Куски diff плана сверяются с байтами обоих файлов. Строка незнакомой формы, хоть и со следующей страницы, - сбой проверки, а не сканера."""
        was, now = {"а": b"123456789", "б": None}, {"а": b"12345x789", "б": "новый".encode()}

        def piece(path: str, side: str, at: int, end: int, lo: int = 0, **more: Any) -> dict:
            data = (was if side == "before" else now)[path]
            text = (data or b"")[at:end]
            return {"path": path, "side": side, "present": data is not None, "totalBytes": len(data or b""), "rangeStart": lo, "rangeEnd": len(data or b""), "startByte": at, "endByte": end, "encoding": "utf8", "content": text.decode(), **more}
        good = [piece("а", "before", 0, 4), piece("а", "before", 4, 9), piece("а", "after", 0, 9), piece("б", "before", 0, 0), piece("б", "after", 0, 10)]
        cut = [piece("а", s, 5, 9, 5) for s in ("before", "after")]
        for name, rows, want in (("верно", good, ""), ("показано только отличие", cut + good[3:], ""), ("base64", [*good[:4], {**good[4], "encoding": "base64", "content": "0L3QvtCy0YvQuQ=="}], ""),
                                 ("кусок пропал", good[1:], "байты"), ("последний кусок пропал", good[:1] + good[2:], "показано до байта 4"), ("кусок повторён", good[:1] + good, "байты"), ("чужая строка", [{**good[0], "content": "1294"}, *good[1:]], "байты"),
                                 ("размер другой", [*good[:4], {**good[4], "totalBytes": 11}], "показано до байта"), ("файла не было", [*good[:3], {**good[3], "present": True}, good[4]], "показано до байта"), ("сторона пропала", good[:4], "б after: не показано"),
                                 ("отличие вне показанного", [{**x, "startByte": 6, "rangeStart": 6, "content": x["content"][1:]} for x in cut] + good[3:], "вне показанного"), ("лишний файл", [*good, {**good[0], "path": "в"}], "файл не изменён"),
                                 ("другая форма", [*good, {"file": "а", "text": "x"}], "не той формы"), ("не строка", [*good, "x"], "не той формы"), ("ничего", [], "не показано")):
            with self.subTest(name):
                self.assertRegex("\n".join(writes.torn(rows, was, now)) or "нет", want or "^нет$")

    def test_files_known_to_be_lost_do_not_hide_others(self) -> None:
        """#2548: сейчас части объекта не находятся. Исправление - адрес владельца или части. Чужой адрес и новая пропажа видны отдельно."""
        role = {path: at for at, path, _ in self.main.modules()}
        want, issue = {x: role.get(x, at) for x, at in finds.placed(self.main).items()}, next(k["checks"] for k in scan.known() if k["url"].endswith("/2548"))
        lost = {x for x in want if any(fnmatch.fnmatchcase(f"resolve.file.{x}", p) for p in issue)}
        self.assertEqual((len(want), len(lost)), (159, 17))

        def ask(part: Any = None, more: str = "", right: str = "") -> tuple[set[str], str]:
            def items(tool: str, args: dict) -> dict:
                out = []
                for x in (p[4:] for p in args.get("paths", ()) if p[4:] in want):
                    at = right if right and x == more else want[x] + (part(x) if part and x in lost else "")
                    p = at.split(":")[1].split(".")
                    out.append({"code": "not_found"} if x in lost and not part or x == more and not right else {"at": at, "kind": p[-1 if len(p) % 2 else -2]})
                return {"items": out}
            got = self.ask(finds.resolve, [(self.main, "src/")], data=items)
            return {i[13:] for i, s in got.items() if i.startswith("resolve.file.") and s == "fail"}, got["resolve.right"]
        some, module = "Catalogs/Склады.xml", "Catalogs/Контрагенты/Ext/ObjectModule.bsl"
        self.assertEqual(ask(), (lost, "pass"))
        self.assertEqual(ask(more=some), (lost | {some}, "pass"))
        for x, right, verdict_ in ((some, "main:Catalog.Договоры", "fail"), (some, "main:Catalog.Склады.Чепуха", "fail"), (some, "main:Catalog.Склады.Metadata", "pass"), (module, "main:Catalog.Контрагенты.Module.Object", "pass"),
                                   (module, "main:Catalog.Контрагенты.Module.Manager", "fail"), (module, "main:Catalog.Контрагенты.Module", "fail"), (module, "main:Catalog.Контрагенты", "fail")):
            with self.subTest(right):
                self.assertEqual(ask(more=x, right=right), (lost, verdict_))
        for part in (lambda x: "", lambda x: ".PredefinedItem" if "Predefined" in x else ".Right" if "Rights" in x else ""):
            self.assertEqual(ask(part), (set(), "pass"))
        self.assertEqual(ask(lambda x: ".Attribute.ИНН")[1], "fail")
        with mock.patch.object(self.main, "objects", []):    # отказ на всю пачку - не «всё верно»
            self.assertEqual({s for i, s in self.ask(finds.resolve, [(self.main, "src/")], ok=False).items() if i.startswith("resolve.file.")}, {"fail"})

    def test_fixed_reading_is_right(self) -> None:
        """Ответы после исправления описанных ошибок: #3736, #3738, #3805."""
        whole = finds.mentions(self.main)["Catalog"]    # подписка на все справочники и реквизит с типом «любой справочник»
        self.assertLessEqual({("main:EventSubscription.ПриЗаписиЛюбогоСправочника", "Source"), ("main:Catalog.ВсеТипы.Attribute.ЛюбойСправочник", "Type")}, whole)
        self.assertIn(("main:Catalog.Контрагенты.PredefinedItem.РозничныйПокупатель", "PredefinedItem", "РозничныйПокупатель"), finds.walk(self.main))
        self.assertEqual(reads.shown({"variants": [{"kind": "referenceFamily", "typeName": "CatalogRef"}]}), reads.variants(["cfg:CatalogRef"]))

    def test_card_fields(self) -> None:
        """Обязательность, значение заполнения, шаблон адреса, заголовок формы."""
        nodes = {f"{o.kind}.{o.name}.{n.name}": n for o in self.main.objects for n in o.children() if n.props is not None}
        ref = {"kind": "reference", "metadataPath": "Enum.ВидыЦен", "item": "EnumValue.Розничная"}
        for at, got, want in (("Catalog.ВсеТипы.Перечисление", {"required": False, "fillvalue": ref}, 0), ("Catalog.ВсеТипы.Перечисление", {"required": True}, 1), ("Catalog.ВсеТипы.Перечисление", {"fillvalue": {**ref, "item": "EnumValue.Оптовая"}}, 1), ("Catalog.ВсеТипы.Перечисление", {"fillvalue": {**ref, "metadataPath": "Enum.Другое"}}, 1),
                              ("Catalog.Контрагенты.ИНН", {"fillvalue": {"kind": "string", "value": ""}}, 0), ("Catalog.Контрагенты.ИНН", {"fillvalue": {"kind": "string", "value": "0"}}, 1), ("Catalog.Контрагенты.ИНН", {}, 0), ("Catalog.Контрагенты.ИНН", {"fillvalue": None}, 0), ("HTTPService.Обмен.Заказы", {"template": "/orders/{id}"}, 0), ("HTTPService.Обмен.Заказы", {"template": "/orders"}, 1)):
            with self.subTest(at, got=got):
                self.assertEqual(len(reads.filled(nodes[at], got)), want)
        self.assertEqual(reads.content(self.main, self.main.by["main:CommonForm.ФормаВопроса"])[0]["AutoTitle"], False)
        for kind, path, want in (("object", "Catalog.Склады", True), ("reference", "Catalog.Склады", False), ("object", "Document.Склады", False)):
            self.assertEqual(reads.shown({"variants": [{"kind": kind, "metadataPath": path}]}) == reads.variants(["cfg:CatalogObject.Склады"]), want)

    def test_operation_may_refuse(self) -> None:
        """#3806 и #3804: переименование с оставшимися ссылками вправе отказать, если назовёт место. Молчаливый отказ - по-прежнему поломка."""
        s = next(x for x in writes.SCEN if x.op == "attribute.set" and x.may)
        old = rep("1.0.0", *(check(f"w{x}") for x in ("", ".plan", ".exec", ".xml", ".undo")))
        for say, want in (("is referenced by `main:Document.ЗаказПокупателя.Form.ФормаДокумента`", set()), ("not supported", {"w", "w.plan", "w.exec", "w.xml", "w.undo"})):
            lab, stand = Lab([]), mock.Mock(was={}, plan=lambda *_, keep, r={"ok": False, "summary": say}: (Call("apply", {}, r), ""))
            writes.scenario(lab, stand, "w", "main", "src/", s)
            self.assertEqual(set(verdict({**rep("1.1.0"), "checks": [check("server.alive"), *lab.checks]}, old)[1]), want)

    def test_neighbour_lost_in_writing(self) -> None:
        """После записи сверяется всё, что было в файле: пропажа и чужая правка видны, названное в операции - нет."""
        def job(op: str, title: str) -> Any:
            return next(x for x in writes.SCEN if x.op == op and x.title.startswith(title))
        path = "src/Catalogs/Контрагенты.xml"
        was = (REFERENCE / "main/Catalogs/Контрагенты.xml").read_text(encoding="utf-8-sig")
        command = re.search(r"\s*<Command uuid.*?</Command>", was, re.S)[0]
        attribute = next(x[0] for x in re.finditer(r"\s*<Attribute uuid.*?</Attribute>", was, re.S) if "<Name>ИНН</Name>" in x[0])
        title = attribute.replace("<v8:content>ИНН<", "<v8:content>Проверка<")
        for s, now, want in ((job("attribute.set", "Синоним"), was.replace(attribute, title), 0), (job("attribute.set", "Синоним"), was.replace(attribute, title).replace(command, ""), 1), (job("attribute.set", "Синоним"), was.replace(attribute, title).replace("<Comment/>", "<Comment>x</Comment>", 1), 1),
                             (job("attribute.set", "Смена типа"), was.replace(attribute, title), 1), (job("command.remove", "Команда"), was.replace(command, ""), 0), (job("command.remove", "Команда"), was.replace(command, "").replace(attribute, ""), 1), (job("attribute.add", "Реквизит справочника"), was.replace(command, ""), 1)):
            with self.subTest(s.title, want=want):
                self.assertNotEqual(now, was)
                self.assertEqual(bool(writes.stray(s, {path: was.encode()}, {path: now.encode()})), bool(want))
        # лишнее, чего в операции нет: реквизит дописан к верной правке, к удалению, к добавлению, в новый объект и в копию
        more, address = (attribute.replace("ИНН", x) for x in ("Лишний", "Адрес"))
        fresh = re.sub(r"<ChildObjects>.*</ChildObjects>", "<ChildObjects></ChildObjects>", was.replace("Контрагенты", "НовыйОбъект"), flags=re.S)
        for s, old, now, origin in ((job("attribute.set", "Синоним"), was, was.replace(attribute, title), ""), (job("command.set", "Переименование"), was, was.replace("ОткрытьДосье", "Досье"), ""), (job("command.remove", "Команда"), was, was.replace(command, ""), ""),
                                    (job("attribute.add", "Реквизит справочника"), was, was.replace(attribute, attribute + address), ""), (job("object.create", "Новый объект: Catalog"), "", fresh, ""), (job("object.copy", "Копия справочника"), "", was.replace("Контрагенты", "Партнеры"), was)):
            with self.subTest(s.title):
                self.assertEqual(writes.stray(s, {path: old.encode()}, {path: now.encode()}, origin), [])
                self.assertIn("Attribute[Лишний]", "".join(writes.stray(s, {path: old.encode()}, {path: now.replace("<ChildObjects>", "<ChildObjects>" + more, 1).encode()}, origin)))
        # то, что названо, но записано дважды: метод, элемент новой группы и команда, которая осталась и под прежним именем
        module, form, method = "src/CommonModules/Цены/Ext/Module.bsl", "src/CommonForms/Ф/Ext/Form.xml", "Процедура Новая()\nКонецПроцедуры\n"
        pages = '<Pages name="Закладки" id="2"/>'
        for s, file, old, one, two in ((job("code.insert", "Метод в конец"), module, "", method, method * 2), (job("command.set", "Переименование"), path, was, was.replace("ОткрытьДосье", "Досье"), was.replace(command, command + command.replace("ОткрытьДосье", "Досье"))),
                                       (job("item.add", "Группа, страницы"), form, "<Form><ChildItems/></Form>", *(f'<Form><ChildItems><UsualGroup name="Подвал"><ChildItems>{x}</ChildItems></UsualGroup></ChildItems></Form>' for x in (pages, pages * 2)))):
            with self.subTest(s.title, twice=True):
                self.assertEqual(writes.stray(s, {file: old.encode()}, {file: one.encode()}), [])
                self.assertIn("записано не один раз", "".join(writes.stray(s, {file: old.encode()}, {file: two.encode()})))
        code = "Процедура А()\n\tБ = 1;\nКонецПроцедуры\n\nПроцедура В()\n\tГ = 1;\nКонецПроцедуры\n"
        self.assertEqual(bench.facts("a.bsl", code.encode()) - bench.facts("a.bsl", code.replace("\tГ = 1;\n", "").encode()), {"a.bsl:/[В] = \tГ = 1;|": 1})

    def test_hint_names_a_real_tool(self) -> None:
        for tool, want in (("unica.view", "pass"), ("", "fail"), (None, "fail"), ("unica.нет", "fail")):
            lab = Lab([])
            lab.schema, lab.s = {"view": {}}, mock.Mock(call=lambda *_, t=tool: {"ok": True, "next": [{"tool": "unica.view", "args": {}}, {"tool": t, "args": {}}]})
            lab.call("view", {})
            extras.advice(lab, lab.hints)
            self.assertEqual({c["id"]: c["status"] for c in lab.checks}["next.works"], want, tool)

    def test_odd_row_in_the_written_file(self) -> None:
        path = "src/Configuration.xml"
        files = {path: (REFERENCE / "main/Configuration.xml").read_bytes()}
        was = integrity.problems(files)
        for row in ("<Catalog/>", "<Catalog></Catalog>", "<Catalog>Скл ады</Catalog>", "<Справочник>Склады</Справочник>"):
            text = files[path].replace(b"</ChildObjects>", row.encode() + b"</ChildObjects>")
            self.assertEqual(len(integrity.problems({path: text}) - was), 1, row)

    def test_warning_instead_of_refusal(self) -> None:
        """#3806: битую ссылку операция вправе не запретить, а назвать в плане. Имя, занятое другим объектом, и удаление объекта, на который ссылаются, - только отказ."""
        def plan(s: Any, *notes: str, token: str = "т") -> dict[str, str]:
            lab, r = Lab([]), {"ok": True, "data": {"warnings": list(notes), "note": "ФормаДокумента НетТакого"}}
            with mock.patch.object(writes, "current", return_value={}):
                writes.scenario(lab, mock.Mock(was={}, plan=lambda *_, **__: (Call("apply", {}, r), token)), "w", "main", "src/", s)
            return {c["id"]: c["status"] for c in lab.checks}
        for op, title, say, want in (("attribute.remove", "Реквизит, на который", "останется ссылка: main:Document.ЗаказПокупателя.Form.ФормаДокумента", "pass"), ("attribute.remove", "Реквизит, на который", "ссылки остались", "fail"), ("item.add", "Путь к несуществующему", "нет пути Объект.НетТакого", "pass"),
                                     ("object.remove", "Справочник", "main:AccumulationRegister.ТоварыНаСкладах.Dimension.Склад", "fail")):
            s = next(s for s in writes.SCEN if s.op == op and s.refuse and s.title.startswith(title))
            with self.subTest(op, say=say):
                self.assertEqual(plan(s, say), {"w": want})
                self.assertEqual(plan(s, say, token=""), {"w": want}, "план, который нельзя исполнить")
                self.assertEqual(plan(s), {"w": "fail"})
        self.assertEqual(writes.warnings({"at": "а", "data": {"warnings": ["б", {"text": "в"}], "items": [{"limits": "г", "name": "д"}]}, "diagnostics": [{"message": "е"}]}).split(), ["б", "в", "г", "е"])
        # операция исполнена, и в выгрузке остались битые ссылки: предупреждение снимает только те, место которых в нём названо
        files = [f"Documents/ЗаказПокупателя{x}.xml" for x in ("", "/Forms/ФормаДокумента", "/Forms/ФормаДокумента/Ext/Form")] + ["FilterCriteria/ПоКонтрагенту.xml"]
        was = {f"src/{f}": (REFERENCE / "main" / f).read_bytes() for f in files}

        def done(s: Any, old: str, new: str, *notes: str) -> dict:
            lab, r, left = Lab([]), {"ok": True, "data": {"warnings": list(notes)}}, [{}, {p: d.replace(old.encode(), new.encode()) for p, d in was.items() if p == f"src/{files[0]}"}, {}]
            stand = mock.Mock(was=was, token="т", plan=lambda *_, **__: (Call("apply", {}, r), "т"), diff=lambda *_: (Call("diff", {}, r), []), run=lambda *_, **__: (left.pop(0), Call("apply", {}, r))[1])
            with mock.patch.object(lab, "call", lambda tool, args, *_: Call(tool, args, {"ok": True})), mock.patch.object(writes, "current", lambda _: left[0]):
                writes.scenario(lab, stand, "w", "main", "src/", s)
            return rep("1.0.0", *lab.checks)
        form, criterion = "main:Document.ЗаказПокупателя.Form.ФормаДокумента", "main:FilterCriterion.ПоКонтрагенту"
        for op, cid in (("attribute.set", "w.whole"), ("attribute.remove", "w")):
            s = next(x for x in writes.SCEN if x.op == op and x.may)
            silent, one, both = (done(s, "<Name>Контрагент<", "<Name>Клиент<", *notes) for notes in ((), (form,), (form, criterion)))
            with self.subTest(op):
                self.assertEqual([{c["id"]: c["status"] for c in x["checks"]}[cid] for x in (silent, one, both)], ["fail", "fail", "pass"])
                self.assertEqual((verdict(both, silent)[1], set(verdict(one, both)[1])), ({}, {cid}))
                self.assertNotIn("ФормаДокумента", next(c["actual"] for c in one["checks"] if c["id"] == cid))
        create = next(x for x in writes.SCEN if x.op == "object.create" and x.may)    # у нового объекта названный документ битой ссылки на документ не прощает
        good, bad = (done(create, "</RegisterRecords>", f"{x}</RegisterRecords>", "регистратором выбран main:Document.ЗаказПокупателя") for x in ("", '<xr:Item xsi:type="xr:MDObjectRef">Document.НетТакого</xr:Item>'))
        self.assertEqual(set(verdict(bad, good)[1]), {"w.whole"})
        s = next(x for x in writes.SCEN if x.op == "attribute.set" and x.may)
        # с параметром, на котором операция отказала по праву, проверять в файлах нечего
        lab = Lab([])
        lab.schema[s.op] = {"group": "ops", "fields": {p: {} for *_, a in s.do for p, _ in writes.passed(a)}, "at": ""}
        writes.scenario(lab, mock.Mock(was={}, plan=lambda *_, **__: (Call("apply", {}, {"ok": False, "summary": s.may.split("|")[0]}), "")), "w", "main", "src/", s)
        selftest.uncovered(lab)
        self.assertEqual({(c["status"], c["cause"]) for c in lab.checks if c["id"].startswith("param.")}, {("skip", "refused")})

    def test_changed(self) -> None:
        a, b = "Catalogs/А.xml", "Catalogs/Б.xml"
        for told, want in ((["main:Catalog.А"], ([], [])), (["main:Catalog.А.Form.Б", "main:Configuration"], ([], [])), (["ext:Catalog.А"], ([a], ["ext:Catalog.А"])), (["main:Catalog.А", "main:Catalog.В"], ([], ["main:Catalog.В"])), (["main:Catalog.А", "", "main:Catalog.А.", "main:Catalog.А.Form."], ([], ["", "main:Catalog.А.", "main:Catalog.А.Form."])), ([], ([a], [])),
                           (["main:Catalog.А", "main:Catalog.А.Form.В"], ([], ["main:Catalog.А.Form.В"])), (["main:Configuration"], ([a], [])), (["main:Catalog.А.Module.Object"], ([a], [])), (["main:Catalog.А", "main:Catalog.А"], ([], ["main:Catalog.А"]))):
            with self.subTest(told):
                self.assertEqual(writes.named(told, "main", {a}, {a, b}, {"Form", "Б"})[1:], want)
        for told, want in ((["main:Catalog.А", "main:Catalog.А.Module.Object"], ([], [])), (["main:Catalog.А"], (["main:Catalog.А.Module.Object"], [])), (["main:Catalog.А", "main:Catalog.А.Form.Б"], (["main:Catalog.А.Module.Object"], ["main:Catalog.А.Form.Б"]))):
            with self.subTest(told, exact=True):
                self.assertEqual(writes.named(told, "main", {a}, {a, b}, {"Form", "Б"}, ["Catalog.А", "Catalog.А.Module.Object"])[1:], want)
        words = writes.touched([], {}, {"src/Catalogs/А/Templates/Макет.xml": '<x><Form>Б</Form><Attribute name="Поле"/></x>'.encode(), "src/Catalogs/А/Ext/ObjectModule.bsl": "Процедура Новый()\nКонецПроцедуры".encode()})
        for z, want in (("Form.Б", True), ("Form.В", False), ("Form.Бб", False), ("Attribute.Поле", True), ("Module.Manager", True), ("Module.Object.Method.Новый", True), ("Module.Object.Method.Нов", False), ("Form.Б.Event.OnOpen", True), ("Template.Макет", True), ("Template.Маке", False)):    # часть, которой в изменённых файлах нет ни до записи, ни после
            self.assertEqual(writes.present(f"main:Catalog.А.{z}", words), want, z)
        self.assertEqual({s.op for s in writes.SCEN if s.told == ["Configuration"]}, {"subsystemOrder.set", "panels.set", "homePage.set"}, "эти операции меняют файлы, у которых нет своего адреса")

    def test_reply_repeats_its_plan(self) -> None:
        """Ответ на исполнение - то же, что обещал план. Поле, которого у одного из них нет, не сравнивается, как и поле, о котором сканер не знает."""
        rows = {"changed": {"at": "main:Catalog.А", "event": "modified"}, "borrowing": {"index": 0, "at": "ext:Catalog.А", "from": "main:Catalog.А", "parentUuid": "и", "created": True}}
        self.assertEqual({k: set(v) for k, v in rows.items()}, {k: ROWS[k] for k in rows})
        plan = {"ok": True, "at": "main:Catalog.А", "rev": "р", "changed": [rows["changed"]], "data": {"mode": "preview", "validated": True, "executable": True, "operationCount": 1, "effects": 1, "planHash": "х", "borrowing": [rows["borrowing"]], "executionToken": "т"}}
        done = {**plan, "data": {**{k: v for k, v in plan["data"].items() if k != "executionToken"}, "mode": "published"}}
        put = lambda r, k, v: {**r, k: v} if k in r else {**r, "data": {**r["data"], k: v}}  # noqa: E731
        other = {"at": "main:Catalog.Б", "rev": "с", "changed": [{"at": "main:Catalog.Б"}], "mode": "preview", "validated": False, "executable": None, "operationCount": 2, "planHash": "ц", "borrowing": []}
        cases = [("верный", plan, done, "pass"), ("новое поле ответа", {**plan, "новое": 1}, {**done, "новое": 2}, "pass"), ("новое поле данных", put(plan, "новое", 1), put(done, "новое", 2), "pass")]
        for k, v in other.items():
            cases += [(k, plan, put(done, k, v), "fail"), (f"без {k}", plan, {**{x: y for x, y in done.items() if x != k}, "data": {x: y for x, y in done["data"].items() if x not in (k, *(["effects"] if k == "changed" else []))}}, "pass")]
        for k, row in rows.items():
            cases += [(f"{k}: {x}", plan, put(done, k, [{**row, x: not v if isinstance(v, bool) else f"{v}Х"}]), "fail") for x, v in row.items()]
            cases += [(f"{k}: новое поле", put(plan, k, [{**row, "новое": 1}]), put(done, k, [{**row, "новое": 2}]), "pass"), (f"{k}: ещё строка", plan, put(done, k, [row, {**row, "at": "main:Catalog.В"}]), "fail")]
        for name, first, reply, want in cases:
            with self.subTest(name):
                lab, b = Lab([]), bench.Bench.__new__(bench.Bench)
                b.server = lab.s = mock.Mock(call=lambda tool, args, *_, p=first, r=reply: p if "ops" in args else r, gone=set())
                b.run(lab, b.plan(lab, "main:Catalog.А", {"op": "x"})[1])
                reads.heads(lab)
                self.assertEqual({c["id"]: c["status"] for c in lab.checks}["apply.counts"], want)

    def test_replayed_token(self) -> None:
        """#2446: повтор исполненного токена - не новое исполнение, числа и план с его ответом не сверяются. Первое исполнение сверяется по-прежнему."""
        row = [{"at": "main:Catalog.Склады", "event": "MetadataChanged"}]
        data = {"mode": "preview", "validated": True, "executable": True, "operationCount": 1, "effects": 1, "planHash": "х"}
        plan = {"ok": True, "_bad": False, "at": "main:Catalog.Склады", "rev": "р", "changed": row, "data": {**data, "executionToken": "т"}}
        done, no = {**plan, "data": {**data, "mode": "published"}}, {"ok": False, "_bad": True, "summary": "executionToken was already used", "diagnostics": [{"code": "stale_token"}]}
        put = lambda **x: {**done, "data": {**done["data"], **x}}  # noqa: E731
        bare = {k: v for k, v in put(alreadyApplied=True, effects=0).items() if k != "changed"}
        ran: list[dict] = []

        def answer(tool: str, args: dict, known: set[str]) -> dict | None:
            if tool != "apply" or "ops" in args:
                return plan if tool == "apply" else None
            return {"ok": False, "_bad": True, "summary": "source changed after the plan"} if b"<CodeLength>8<" in (b.ws / "src/Catalogs/Склады.xml").read_bytes() else ran.pop(0)
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        _, b = self.bench(tmp.name, answer)
        for name, first, again, want in (("как в 0.18.0", done, done, ("fail", "pass")), ("replayed", done, put(replayed=True), ("pass", "pass")), ("alreadyApplied", done, put(alreadyApplied=True), ("pass", "pass")), ("mode", done, put(mode="replayed"), ("pass", "pass")),
                                         ("признаки повтора пусты", done, put(replayed=False, alreadyApplied=False, repeated=None, repeats=0, repeatOf="", replays=[]), ("fail", "pass")), ("слово о другом", done, {**done, "summary": "already formatted", "warnings": ["subsystem already contains the object"]}, ("fail", "pass")),
                                         ("сказано словами", done, {**done, "summary": "repeat of a spent executionToken"}, ("pass", "pass")), ("сказано без токена", done, {**done, "summary": "Nothing written: already applied"}, ("pass", "pass")), ("ничего не записано", done, bare, ("pass", "pass")), ("другой план", done, put(replayed=True, planHash="ц"), ("pass", "pass")), ("отказ", done, no, ("pass", "pass")), ("отказ и итог первого раза", done, {**no, "changed": row}, ("pass", "pass")),
                                         ("отказ без isError", done, {**no, "_bad": False}, ("pass", "fail")), ("первое исполнение: чужой план", put(planHash="ц"), put(replayed=True), ("pass", "fail")), ("первое исполнение: неверное число", put(effects=2), no, ("pass", "fail")), ("первое исполнение: отказ с итогом", {**no, "changed": row}, no, ("fail", "fail"))):
            with self.subTest(name):
                ran, lab = [first, again], Lab([])
                lab.s = b.server
                extras.outside(lab, b)
                reads.heads(lab)
                got = {c["id"]: c["status"] for c in lab.checks}
                self.assertEqual((got["outside.twice"], got["apply.counts"]), want)

    def test_answer_against_itself(self) -> None:
        """ok и isError говорят об одном. Отказ с результатом - сбой, кроме поиска по символам. Новое поле отказа, задание, подсказки и уже поставленные движки - не результат."""
        view, find, ops = {"at": "main:Catalog"}, {"query": "x", "role": "calls"}, {"at": "main:Catalog.А", "ops": [{"op": "x"}]}
        row, no = [{"at": "main:Catalog.А"}], {"ok": False, "summary": "нет", "_bad": True}
        for tool, args, r, want in (("view", view, no, "pass"), ("view", view, {**no, "_bad": False}, "fail"), ("dependencies.install", {}, {"ok": True, "_bad": True}, "fail"), ("dependencies.install", {}, {"ok": True, "_bad": False}, "pass"),
                                    *(("resolve", {"paths": ["x"]}, {**no, "data": {k: row}}, "fail") for k in ("items", "matches", "changes", "chunks", "branches", "validators", "sections")), ("resolve", {"paths": ["x"]}, {**no, "data": {"items": []}}, "pass"),
                                    ("dependencies.install", {}, {**no, "data": {"components": [{"component": "v8-runner"}]}}, "pass"),
                                    ("search", {"query": "x"}, {**no, "data": {"matches": row}}, "fail"), ("search", find, {**no, "data": {"matches": row}}, "pass"), ("search", find, {**no, "_bad": False}, "fail"),
                                    ("view", view, {**no, "data": {"task": {"taskId": "т"}}}, "pass"), ("view", view, {**no, "data": {"similar": row, "limits": row, "diagnostics": row}, "next": row}, "pass"),
                                    ("apply", ops, no, "pass"), ("apply", ops, {**no, "changed": row}, "fail"), ("apply", ops, {**no, "changed": []}, "pass"), ("apply", ops, {**no, "data": {"executionToken": "т"}}, "fail"), ("apply", ops, {"ok": True, "_bad": True}, "fail")):
            lab = Lab([])
            lab.heads = {"view": "", "apply ": ""}    # остальные ответы верны
            lab.s = mock.Mock(call=lambda *_, r=r: r)
            lab.call(tool, args)
            reads.heads(lab)
            with self.subTest(tool=tool, args=args, r=r):
                got = {c["id"]: c["status"] for c in lab.checks}
                self.assertEqual((got["apply.counts"], got["view.heads"]), (want, "pass") if tool == "apply" else ("pass", want))

    def test_neighbour_where_nothing_changed(self) -> None:
        """changed называет часть того же объекта, в которой всё прежнее, - адрес чужой. Часть, которую запись изменила попутно, названа верно."""
        path, form = "Catalogs/Контрагенты.xml", "Catalogs/Контрагенты/Forms/ФормаВыбора/Ext/Form.xml"
        old = (REFERENCE / "main" / path).read_bytes()
        gone = old.replace("<Form>ФормаЭлемента</Form>".encode(), b"").replace("Catalog.Контрагенты.Form.ФормаЭлемента<".encode(), b"<")
        self.assertIn("<Form>ФормаВыбора</Form>".encode(), gone)
        renamed, other = gone.replace("<Name>ИНН</Name>".encode(), "<Name>Код2</Name>".encode()), gone.replace("<Form>ФормаВыбора</Form>".encode(), "<Form>Иная</Form>".encode())
        do = [("Catalog.Контрагенты.Form.ФормаЭлемента", "form.remove", {})]
        for part, now, want in (("Form.ФормаЭлемента", {path: gone}, True), ("Form.ФормаВыбора", {path: gone}, False), ("Attribute.ИНН", {path: gone}, False), ("Attribute.ИНН", {path: renamed}, True), ("Attribute.Код2", {path: renamed}, True), ("Form.ФормаВыбора", {path: other}, True),
                                ("Form.ФормаВыбора", {path: gone, form: b"<Form/>"}, True)):
            told = ["main:Catalog.Контрагенты", f"main:Catalog.Контрагенты.{part}"]
            with self.subTest(part, now=len(now)):
                self.assertEqual(writes.named(told, "main", set(now), {path, form}, writes.touched(do, {path: old, form: b"<Form/>"} if form not in now else {path: old, form: b"<Form><a/></Form>"}, now))[2], [] if want else told[1:])
        self.assertIn("ИНН", writes.touched([("Catalog.Контрагенты.Attribute.ИНН", "attribute.move", {})], {path: old}, {path: old}), "порядок строк в сравнение не входит, но операция часть назвала")

    def test_counts_of_a_written_answer(self) -> None:
        ops, rows = [{"op": "x"}], [{"at": "main:Catalog.А"}, {"at": "main:Catalog.Б"}]
        for args, data, changed, want in (({"ops": ops}, {"effects": 2, "operationCount": 1}, rows, "pass"), ({"executionToken": "т"}, {"effects": 2}, rows, "pass"), ({"ops": ops}, {}, rows, "pass"), ({"ops": ops}, {"effects": 1, "operationCount": 1}, rows, "fail"),
                                          ({"ops": ops}, {"effects": 2, "operationCount": 2}, rows, "fail"), ({"executionToken": "т"}, {"effects": 3}, [*rows, rows[0]], "fail"), ({"ops": ops}, {"effects": 1}, None, "fail")):
            lab = Lab([])
            lab.s = mock.Mock(call=lambda *_, r={"ok": True, "data": data, "changed": changed}: r)
            lab.call("apply", args)
            reads.heads(lab)
            self.assertEqual({c["id"]: c["status"] for c in lab.checks}["apply.counts"], want, (args, data, changed))

    def test_refusal_passes_nothing(self) -> None:
        """Сервер отказывает на каждый вызов: ни одна проверка чтения и поиска не считается пройденной."""
        d = [self.main, self.ext]
        for f, *args in ((reads.objects, self.main), (reads.modules, self.main), (finds.text, d), (finds.names, *d), (finds.references, *d), (finds.graph, self.main), (finds.resolve, [(self.main, "src/")])):
            with self.subTest(f.__name__):
                self.assertEqual([i for i, s in self.ask(f, *args, ok=False).items() if s == "pass"], [])

    def test_refusal_must_name_the_reason(self) -> None:
        """«Внутренняя ошибка» - тоже отказ, но не тот, которого ждёт проверка: ни одна из них зелёной не остаётся."""
        crash = Call("apply", {}, {"ok": False, "summary": "internal error", "diagnostics": [{"code": "internal", "message": "internal error"}]})

        def write(s: Any, c: Call) -> str:
            lab = Lab([])
            writes.scenario(lab, mock.Mock(was={}, plan=lambda *_, **__: (c, "")), "w", "main", "src/", s)
            return lab.checks[0]["status"]
        refused = [s for s in writes.SCEN if s.refuse]
        self.assertEqual([f"{s.op}: {s.title}" for s in refused if write(s, crash) == "pass"], [])
        for op, title, say in (("object.remove", "Справочник", "`main:Catalog.Склады` is referenced by other metadata: `main:AccumulationRegister.ТоварыНаСкладах.Dimension.Склад` → Type; remove these references first"),
                               ("object.remove", "Общий модуль", "`main:CommonModule.Цены` is referenced by other metadata: `main:ScheduledJob.ОчисткаВерсий` → MethodName; remove these references first"),
                               ("supportRule.set", "Правило", "the configuration is not on vendor support (no Ext/ParentConfigurations.bin); there is no support state to switch"),
                               ("code.replace", "Незакрытая", "text makes the BSL module unparsable: Неожиданный токен 'Процедура' at line 18, column 1"), ("dataSource.remove", "Источник", "dataSource is still referenced by a dataset")):
            with self.subTest(op, title=title):
                self.assertEqual(write(next(s for s in refused if s.op == op and s.title.startswith(title)), Call("apply", {}, {"ok": False, "summary": say})), "pass")
        for say, want in (("make failed: internal error", "fail"), ("make output must be non-empty text", "pass"), ("no infobase is selected", "pass")):
            answers = iter([Call("run", {}, {"ok": True, "data": {"operations": [{"op": "make", "execution": "previewApply", "argsSchema": {"properties": {"output": {}}}}]}}), Call("run", {}, {"ok": False, "summary": say, "diagnostics": [{"code": "bad_value"}]})])
            lab = Lab([])
            lab.s = mock.Mock(ask=lambda *_: {}, plugin=mock.Mock(runner=True))
            with self.subTest(say), mock.patch.object(lab, "call", lambda tool, args, *_, **__: next(answers, crash) if tool == "run" else crash):
                lab.safe("service", extras.service, lab, mock.MagicMock())
                self.assertEqual({c["status"] for c in lab.checks if c["id"] == "run.make"}, {want})
        lab = Lab([])
        lab.s = mock.Mock(ask=lambda *_: crash.r, plugin=mock.Mock(runner=False))
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(lab, "call", lambda *_, **__: crash):
            ws = server.lay(Path(tmp) / "w")
            was = server.snapshot(ws)
            stand = mock.Mock(ws=ws, back=lambda: server.restore(ws, was), plan=lambda *_: (crash, ""), run=lambda *_, **__: crash)
            extras.outside(lab, stand)
            extras.service(lab, stand)
            extras.advice(lab, [])
        self.assertLessEqual({"outside.name", "outside.plan", "outside.twice", "docs.unknown", "run.extension.check.bad", "next.works"}, {c["id"] for c in lab.checks if c["status"] == "fail"})
        self.assertEqual([c["id"] for c in lab.checks if c["status"] == "pass"], [])

    def bench(self, tmp: str, answer: Callable[[str, dict, set[str]], dict | None]) -> tuple[Lab, Any]:
        """Стенд, где сервер подменён: план выдаёт новый токен, токен из known исполняется. answer отвечает раньше и может забыть токены.
        Демон до этого уже один раз сменился: на план, построенный позже, это не влияет."""
        lab, b, known = Lab([]), bench.Bench.__new__(bench.Bench), set()

        def call(tool: str, args: dict, *_: Any) -> dict:
            if r := answer(tool, args, known):
                return r
            if "ops" in args:
                known.add(f"т{lab.count}")
                return {"ok": True, "data": {"executionToken": f"т{lab.count}"}}
            if "executionToken" in args and args["executionToken"] not in known:
                return {"ok": False, "summary": "executionToken is unavailable in this workspace actor; request a fresh plan"}
            return {"ok": True, "data": {"chunks": ["кусок"]}}
        b.server = mock.Mock(call=call, gone={1})
        if tmp:
            b.ws = server.lay(Path(tmp) / "w")
            b.was = server.snapshot(b.ws)
        lab.s = b.server
        return lab, b

    def test_plan_lost_with_its_daemon(self) -> None:
        """Новый демон не знает токена: план строится заново один раз. Токен, которого не знают и сразу после плана или не узнал тот же демон, - ошибка программы."""
        for name, times, alive, second, want in (("один раз", 1, False, None, (True, False, 1)), ("всегда", 9, False, None, (False, False, 1)), ("новый план отвергнут", 1, False, {"ok": False, "summary": "already satisfied"}, (False, True, 1)), ("ни разу", 0, False, None, (True, False, 0)),
                                                 ("демон жив", 1, True, None, (False, False, 0)), ("ушёл сразу после плана", 1, "потом", None, (True, False, 1))):
            for how in ("run", "diff"):
                left, plans = [times], []

                def answer(tool: str, args: dict, known: set[str]) -> dict | None:
                    if "ops" in args:
                        plans.append(args)
                        b.server.gone |= {9} if alive == "потом" and len(plans) == 1 else set()
                        return second if len(plans) > 1 else None
                    if left[0]:
                        left[0] -= 1
                        known.clear()
                        b.server.gone |= set() if alive else {len(b.server.gone) + 1}
                    return None
                with self.subTest(name, how=how):
                    lab, b = self.bench("", answer)
                    token = b.plan(lab, "main:Catalog.Склады", {"op": "x"})[1]
                    c = b.run(lab, token) if how == "run" else b.diff(lab, token)[0]
                    self.assertEqual((c.ok, server.halted(c.r), lab.replanned), want)
                    self.assertEqual(plans[1:], plans[:1] * lab.replanned, "тот же вызов")

    def test_plan_lost_while_a_file_is_edited(self) -> None:
        """outside.plan начинается заново с исходного файла. outside.twice ждёт отказа, и новый план ей не нужен."""
        for times, alive, want in ((0, False, "pass"), (1, False, "pass"), (9, False, "fail"), (1, True, "fail")):
            left, ran = [times], []

            def answer(tool: str, args: dict, known: set[str]) -> dict | None:
                if "executionToken" not in args:
                    return None
                if ran and args["executionToken"] == ran[-1]:
                    known.clear()    # исполненный токен больше не действует
                elif left[0]:
                    left[0] -= 1
                    known.clear()
                    b.server.gone |= set() if alive else {len(b.server.gone) + 1}
                elif b"<CodeLength>8<" in (b.ws / "src/Catalogs/Склады.xml").read_bytes():
                    return {"ok": False, "summary": "source changed after the plan"}
                else:
                    ran.append(args["executionToken"])
                return None
            with self.subTest(times, alive=alive), tempfile.TemporaryDirectory() as tmp:
                lab, b = self.bench(tmp, answer)
                extras.outside(lab, b)
                got = {c["id"]: c["status"] for c in lab.checks}
                self.assertEqual(got["outside.plan"], want)
                if times < 9:
                    self.assertEqual(lab.replanned, 0 if alive else times)
                if want == "pass":
                    self.assertEqual(got["outside.twice"], "pass")

    def test_written_but_token_unknown(self) -> None:
        """Файлы записаны, а в ответе «токен неизвестен». Демон тот же - это сбой, а не повод построить план заново."""
        def answer(tool: str, args: dict, known: set[str]) -> dict | None:
            if tool == "apply" and "executionToken" in args:
                (b.ws / "src/Catalogs/Склады.xml").write_bytes(b.was["src/Catalogs/Склады.xml"].replace(b"<CodeLength>9<", b"<CodeLength>12<"))
                known.clear()
            return None
        s = next(x for x in writes.SCEN if not x.refuse and not x.may)
        with tempfile.TemporaryDirectory() as tmp:
            lab, b = self.bench(tmp, answer)
            writes.scenario(lab, b, "w", "main", "src/", s)
        self.assertEqual(({c["id"]: c["status"] for c in lab.checks}["w.exec"], lab.replanned), ("fail", 0))

    def test_diff_of_a_plan_that_was_replaced(self) -> None:
        """Демон ушёл между diff и исполнением: исполнен новый план, diff старого с файлами может не сойтись. Проверки не было, это не сбой."""
        s = next(x for x in writes.SCEN if (x.op, x.title) == ("command.set", "Синоним команды"))
        for leaves, want in ((True, ("skip", "no-answer")), (False, ("fail", "diff-incomplete"))):
            left = [leaves]

            def answer(tool: str, args: dict, known: set[str]) -> dict | None:
                if tool == "apply" and left[0] and "executionToken" in args:
                    left[0] = False
                    known.clear()
                    b.server.gone |= {2}
                return None
            with self.subTest(leaves), tempfile.TemporaryDirectory() as tmp:
                lab, b = self.bench(tmp, answer)
                writes.scenario(lab, b, "w", "main", "src/", s)    # куски diff на этом стенде не той формы, с файлами они не сойдутся
                self.assertEqual(next((c["status"], c["cause"]) for c in lab.checks if c["id"] == "w.diff"), want)

    def test_interrupted_value_is_not_refused(self) -> None:
        """Запись сорвалась: значение не отвергнуто, а проверки .only и .seen на месте. Отвергнутое рядом с сорванным видно."""
        o, late = self.main.by["main:Catalog.Склады"], {"ok": False, "summary": "задание не закончено за 90 с", "_rpc": {"code": 0}, "_halted": True}
        for name, vals, bad, cid, cause in (("план", [12], {12: late}, "skip", "no-answer"), ("рядом отказ", [12, 13], {12: late, 13: {"ok": False, "summary": "bad"}}, "fail", "value-refused"), ("отказ", [13], {13: {"ok": False, "summary": "bad"}}, "fail", "value-refused")):
            with self.subTest(name), tempfile.TemporaryDirectory() as tmp:
                lab, b = self.bench(tmp, lambda tool, args, known, bad=bad: bad.get(args["ops"][0]["args"]["values"]["CodeLength"]) if "ops" in args else None)
                sweep.prop(lab, b, o, "props.set Catalog", "CodeLength", vals)
                got = {c["id"].removeprefix("props.set.Catalog.CodeLength"): (c["status"], c["cause"]) for c in lab.checks}
                self.assertEqual(got, {"": (cid, cause), **dict.fromkeys((".only", ".seen"), ("skip", "refused" if name == "отказ" else "no-answer"))})

    def test_interrupted_parameter_is_not_refused(self) -> None:
        late = {"ok": False, "summary": "daemon did not answer in time"}
        for bad, want in ((late, ("skip", "no-answer")), ({"ok": False, "summary": "bad"}, ("fail", "value-refused"))):
            with tempfile.TemporaryDirectory() as tmp, mock.patch.object(sweep, "MEMBERS", [("command.add", "Catalog.Склады", "items", {"name": "Новая"}, {"synonym": ["А", "Б"]})]), mock.patch.object(sweep, "contract", return_value={}), mock.patch.object(sweep, "fields", return_value={"synonym": {}}):
                lab, b = self.bench(tmp, lambda tool, args, known, bad=bad: bad if "synonym" in str(args.get("ops")) else None)
                pool = mock.MagicMock(all=[1])
                pool.take.return_value.__enter__.return_value = b
                sweep.members(lab, pool)
                self.assertEqual({c["id"]: (c["status"], c["cause"]) for c in lab.checks}, {"member.command.add.synonym": want, "member.command.add.synonym.effect": ("skip", "no-answer" if bad is late else "refused")})

    def test_value_must_reach_the_file(self) -> None:
        """Значение свойства объекта ищется в его теге. У параметра другой операции видно только, что разные значения дают разные файлы."""
        o = self.main.by["main:Catalog.Склады"]

        def run(step: Callable[[Lab, Any], None], put: Callable[[str, dict], str]) -> list[str]:
            asked: list[dict] = []

            def answer(tool: str, args: dict, known: set[str]) -> None:
                if "ops" in args:
                    asked.append(args["ops"][0]["args"])
                elif tool == "apply":
                    f = b.ws / "src/Catalogs/Склады.xml"
                    f.write_bytes(put(f.read_bytes().decode(), asked[-1]).encode())
            with tempfile.TemporaryDirectory() as tmp:
                lab, b = self.bench(tmp, answer)
                step(lab, b)
            return [c["status"] for c in lab.checks]

        def member(lab: Lab, b: Any) -> None:
            pool = mock.MagicMock(all=[1])
            pool.take.return_value.__enter__.return_value = b
            with mock.patch.object(sweep, "MEMBERS", [("command.add", "Catalog.Склады", "items", {"name": "Новая"}, {"synonym": ["А", "Б"]})]), mock.patch.object(sweep, "contract", return_value={}), mock.patch.object(sweep, "fields", return_value={"synonym": {}}):
                sweep.members(lab, pool)
        for tag, was, want in (("CodeLength", "9", ["pass", "pass", "pass"]), ("DescriptionLength", "100", ["fail", "fail", "pass"])):    # записано в своё свойство и в соседнее
            self.assertEqual(run(lambda lab, b: sweep.prop(lab, b, o, "props.set Catalog", "CodeLength", [12]), lambda t, a, x=tag, y=was: t.replace(f"<{x}>{y}<", f"<{x}>{a['values']['CodeLength']}<")), want, tag)
        for name, put, want in (("значение видно", lambda t, a: t + str(a["items"][0].get("synonym")), "pass"), ("файл одинаковый", lambda t, a: t + "x", "fail")):
            self.assertEqual(run(member, put), ["pass", want], name)

    def test_next_page(self) -> None:
        """Числа верны на каждой странице, а страница незнакомого вида - сбой своей проверки: остальные выполняются."""
        rows = [{"at": f"main:Catalog.{x}"} for x in ("Б", "А", "Склады", "Ю")]
        for name, more, cursor, heads in (("верно", {}, "pass", "pass"), ("без чисел", {"total": None, "offset": None}, "pass", "pass"), ("total", {"total": 5}, "pass", "fail"), ("offset", {"offset": 0}, "pass", "fail"), ("пустая", {"items": []}, "fail", "fail"),
                                          ("другой заголовок", {"items": [{**rows[2], "title": "x"}, rows[3]]}, "fail", "pass"), ("не список", {"items": {"0": rows[2]}}, "fail", "fail"), ("не строки", {"items": ["x", 1]}, "fail", "pass"), ("данные списком", rows, "fail", "fail")):
            def call(tool: str, args: dict, timeout: float) -> dict:
                at = args.get("offset", 2 if args.get("from") == "ск" else 4 if "from" in args else int(args["cursor"]) if str(args.get("cursor")).isdigit() else 0)
                if tool != "view" or args.get("at") != "main:Catalog" or args.get("cursor") == "неверный" or args.get("limit") == 500 or {"from", "offset"} <= args.keys():
                    return {"ok": False, "summary": "bad"}
                d: Any = {"at": "main:Catalog", "kind": "Catalog", "title": "Catalog", "items": [{**x, "новое": time.perf_counter_ns()} for x in rows[at:at + args.get("limit", 50)]], "total": 4, "offset": at}
                if "cursor" in args:
                    d = {k: v for k, v in {**d, **more}.items() if v is not None} if isinstance(more, dict) else more
                return {"ok": True, "data": d} | ({"cursor": str(at + 2)} if "limit" in args and at + 2 < 4 and "offset" not in args else {})
            lab = Lab([])
            lab.s = mock.Mock(call=call)
            lab.safe("protocol", extras.protocol, lab)
            reads.heads(lab)
            got = {c["id"]: c["status"] for c in lab.checks}
            with self.subTest(name):
                self.assertEqual([got.get(x) for x in ("view.offset.3", "view.offset.0", "view.from", "view.from.none", "view.cursor", "view.heads", "scanner.crash.protocol")], ["pass"] * 4 + [cursor, heads, None])

    def test_diagnostics_page_by_page(self) -> None:
        """Диагностики по одной те же, что все сразу. Новое поле у каждой страницы может быть своим, известное - нет."""
        for name, change, want in (("верно", {}, "pass"), ("новое поле", {"новое": 1}, "pass"), ("другое место", {"metadataPath": "Catalog.Б"}, "fail")):
            def answer(tool: str, args: dict, known: set[str], change: dict = change) -> dict | None:
                if tool != "check":
                    return None
                at, one, rows = int(args.get("cursor", 0)), args["limit"] == 1, [{"code": "x", "message": f"нет {x}", "metadataPath": "Document.А"} for x in ("НетРегистра", "НетТакого")]
                return {"ok": True, "data": {"diagnostics": [{**x, **change} for x in rows[at:at + 1]] if one else rows}} | ({"cursor": "1"} if one and not at else {})
            with self.subTest(name), tempfile.TemporaryDirectory() as tmp:
                lab, b = self.bench("", answer)
                b.ws, b.back, path = Path(tmp), lambda: None, "Documents/ЗаказПокупателя.xml"
                (b.ws / "src/Documents").mkdir(parents=True)
                (b.ws / "src" / path).write_bytes((REFERENCE / "main" / path).read_bytes())
                params.service(lab, b)
                got = {c["id"]: c["status"] for c in lab.checks}
                self.assertEqual((got["check.limit"], got["check.cursor"]), (want, want))

    def test_lines_and_operations_of_a_card(self) -> None:
        at = "main:CommonModule.Цены.Body"
        for asked, d, fine in (("#L2-L5", {"props": {"lines": {"from": 2, "to": 5}}}, True), ("#L2-L5", {"props": {"lines": {"from": 2, "to": 6}}}, False), ("#L2-L5", {}, True), ("", {"can": [{"op": "a"}, {"op": "b"}]}, True), ("", {"can": [{"op": "a", "args": "text"}, {"op": "a"}]}, False)):
            self.assertEqual(misnamed("view", {"at": at + asked}, {"at": at + asked, "kind": "Body", "title": "Body", **d}) == "", fine, (asked, d))

    def test_both_defects_are_reported(self) -> None:
        """Две диагностики об одной поломке - не две поломки."""
        a, b = {"message": "нет НетРегистра"}, {"message": "нет НетТакого"}
        for rows, want in (([a, b], "pass"), ([a, {**a, "code": "x"}], "fail"), ([b], "fail")):
            with self.subTest(rows), tempfile.TemporaryDirectory() as tmp:
                ws = server.lay(Path(tmp) / "w")
                lab = Lab([])
                lab.s = mock.Mock(plugin=mock.Mock(runner=False), call=lambda tool, args, *_, rows=rows: {"ok": False, "summary": "bad"} if tool != "check" else
                                  {"ok": True, "data": {"diagnostics": rows[(n := int(args.get("cursor", 0))):n + args["limit"]]}} | ({"cursor": str(n + 1)} if n + args["limit"] < len(rows) else {}))
                params.service(lab, mock.Mock(ws=ws, server=lab.s))
                self.assertEqual([c["status"] for c in lab.checks if c["id"] in ("check.limit", "check.cursor")], [want] * 2)

    def test_object_found_with_its_parts(self) -> None:
        """Запрос - имя объекта: в ответе обязаны быть и его части, хотя в их именах запроса нет."""
        nodes = [x for d in (self.main, self.ext) for x in finds.walk(d)]
        for hidden, want in ((None, "pass"), ("main:Document.ЗаказПокупателя.Attribute.Контрагент", "fail")):
            def found(tool: str, args: dict) -> dict:
                q = args["query"].lower()
                return {"matches": [{"at": a, "kind": k, "title": n} for a, k, n in nodes if a != hidden and (q in n.lower() or f".{q}." in a.lower())]}
            self.assertEqual(self.ask(finds.names, self.main, self.ext, data=found)["search.names.Attribute.whole"], want, hidden)

    def test_name_search_learns_a_new_kind(self) -> None:
        """#3738: значения перечислений и предопределённые элементы поиск не находит. Находит сначала только по имени, а не по имени владельца, - выпуск не останавливается. Заголовок части - имя или синоним."""
        new, some, rows = {"EnumValue", "PredefinedItem"}, "main:Enum.ВидыЦен.EnumValue.Розничная", [x for d in (self.main, self.ext) for x in finds.nodes(d)]

        def ask(knows: set[str], path: bool, title: int = 0, hidden: str = "", at: str = "", deaf: str = "") -> dict:
            def found(tool: str, args: dict) -> dict:
                q, out = args["query"].lower(), []
                for a, k, n, syn in rows:
                    why = "name" if q in n.lower() else "synonym" if any(q in s.lower() for s in syn) else "address" if f".{q}." in a.lower() and (path or k not in new) else ""
                    if why and (a != hidden or at and (q != at or "kind" in args)) and (k not in new or k in knows) and (deaf == "kind" or args.get("kind", k) == k) and (deaf == "match" or why == "name" or "match" not in args):
                        out.append({"at": a, "kind": k, "title": syn[0] if syn and (title or a.count(".") == 1) else n, "reason": why})
                return {"matches": out, "approximate": False}
            return rep("1.1.0" if knows else "1.0.0", *(check(i, s) for i, s in self.ask(finds.names, self.main, self.ext, data=found).items()))
        old = ask(set(), True)
        self.assertEqual({c["id"] for c in old["checks"] if c["status"] == "fail"}, {"search.names.EnumValue", "search.names.PredefinedItem", "search.names.q.Розничная_цена"})
        for knows, path, title in ((new, True, 0), (new, True, 1), (new, False, 1), ({"EnumValue"}, True, 0), ({"PredefinedItem"}, False, 0)):
            with self.subTest(knows=knows, path=path, title=title):
                now = ask(knows, path, title)
                self.assertEqual(verdict(now, old)[1], {})
                self.assertEqual({c["id"] for c in now["checks"] if c["status"] != "pass" and c["id"].endswith(".whole")}, set() if path else {f"search.names.{k}.whole" for k in knows})
                self.assertEqual({c["id"] for c in now["checks"] if c["status"] == "fail"} - {c["id"] for c in old["checks"] if c["status"] == "fail"}, set())
        self.assertEqual(set(verdict(ask(set(), True, hidden="main:Document.ЗаказПокупателя.Attribute.Контрагент"), ask(new, True))[1]), {"search.names.Attribute.whole", *(f"search.names.{k}{x}" for k in new for x in ("", ".whole")), "search.names.q.Розничная_цена"})
        self.assertEqual(set(verdict(ask(new, False), ask(new, True))[1]), {f"search.names.{k}.whole" for k in new}, "раньше эти части находились и по имени объекта")
        full = ask(new, True)
        for wrong, want in (({"deaf": "kind"}, "search.names.q.Склад"), ({"deaf": "match"}, "search.names.q.оговор"), ({"hidden": "main:Catalog.Склады", "at": "склад"}, "search.names.Catalog.whole"),
                            ({"hidden": "main:Catalog.Контрагенты.Attribute.ОсновнойДоговор", "at": "оговор"}, "search.names.Attribute.whole")):    # отбор не сработал; в ответе нет узла с таким именем
            self.assertEqual(set(verdict(ask(new, True, **wrong), full)[1]), {want})
        for title, why, want in (("Розничная", "address", "pass"), ("Розничная цена", "address", "pass"), ("Розничные", "address", "fail"), ("Розничная", "synonym", "fail")):    # такого заголовка нет, такого синонима нет
            self.assertEqual(self.ask(finds.names, self.main, data=lambda *_, t=title, w=why: {"matches": [{"at": some, "kind": "EnumValue", "title": t, "reason": w}], "approximate": False})["search.alien.names"], want, (title, why))
        self.assertIn(("main:Catalog.Контрагенты.PredefinedItem.РозничныйПокупатель", "PredefinedItem", "РозничныйПокупатель", ["РозничныйПокупатель описание"]), rows)

    def test_standard_attributes_of_a_document(self) -> None:
        o = self.main.by["main:Document.ЗаказПокупателя"]
        for n, want in ((5, False), (4, True), (None, True)):
            rows = [{"at": f"{o.address}.StandardAttribute", "count": n}] if n else []
            found = reads.branches(o, o.address, Call("view", {}, {"ok": True, "data": {"branches": rows}}), {})
            self.assertEqual(any("StandardAttribute" in x for x in found), want, (n, found))

    def test_nothing_is_listed_twice(self) -> None:
        """Повтор с лишним полем - тоже повтор: инструмент, операция запуска, вызывающий метод."""
        tool, op = {"name": "unica.view", "inputSchema": {}}, {"op": "push", "argsSchema": {}}
        want = ["extension.check", "infobase.create", "pull", "make", "launch", "test.yaxunit", "infobase.dump", "infobase.restore", "extensions.list", "download", "web.publish"]
        for more, status in (([], "pass"), ([1], "fail")):
            lab = Lab([])
            lab.s = mock.Mock(rpc=lambda *_, more=more: {"result": {"tools": [tool, *({**tool, "new": 1} for _ in more)]}}, plugin=mock.Mock(runner=True), ask=lambda *_: {},
                              call=lambda tool, args, *_, more=more: {"ok": True, "data": {"operations": [op, *({**op, "new": 1} for _ in more), *({"op": x} for x in want)]}} if tool == "run" else {"ok": False, "summary": "x"})
            extras.tools(lab)
            with tempfile.TemporaryDirectory() as tmp:
                (Path(tmp) / "w/ext/Documents").mkdir(parents=True)
                (Path(tmp) / "w/ext/Documents/ЗаказПокупателя.xml").write_text("<x/>")
                extras.service(lab, mock.Mock(ws=Path(tmp) / "w", server=lab.s))
            got = {c["id"]: c["status"] for c in lab.checks}
            self.assertEqual((got["tool.twins"], got["run.list"]), (status, status))
            caller = {"at": "main:CommonModule.РаботаСЗаказами.Method.РассчитатьСумму"}
            seen = self.ask(finds.graph, self.main, data=lambda *_, more=more: {"props": {"callGraph": "ready"}, "items": [caller, *({**caller, "new": 1} for _ in more)]})
            self.assertEqual(seen["graph.CommonModule.ОбщегоНазначения.ОкруглитьСумму.extra"], status)

    def test_hint_that_was_interrupted(self) -> None:
        for r, want in (({"ok": False, "summary": "daemon did not answer in time"}, "skip"), ({"ok": False, "summary": "bad"}, "fail"), ({"ok": True}, "pass")):
            lab = Lab([])
            lab.schema, lab.s = {"view": {}}, mock.Mock(call=lambda *_, r=r: r)
            extras.advice(lab, [("view", {"at": "main:Catalog"}, "apply")])
            self.assertEqual({c["id"]: c["status"] for c in lab.checks}["next.works"], want)

    def test_no_answer_is_not_a_refusal(self) -> None:
        """Проверка ждёт отказа или пустого списка, а сервер просто не ответил: повтор с таким итогом ничего не снимает."""
        for r, want in (({"summary": "not_found"}, "pass"), ({"_rpc": {"code": -32602}}, "pass"), ({"_rpc": {"code": 0}}, "fail"), ({"summary": "daemon did not answer in time"}, "skip"), ({"_rpc": {"code": 0}, "_halted": True}, "skip")):
            for ok in (True, False) if want == "skip" else (True,):    # машина занята или вышел срок сканера: проверено не было ничего, ни хорошего, ни плохого
                lab = Lab([])
                lab.add("x", "x", ok, tool="view", call=Call("view", {}, {"ok": False, **r}))
                self.assertEqual((lab.checks[0]["status"], lab.checks[0]["cause"]), (want, "no-answer" if want == "skip" else "x"), r)


class Answers(unittest.TestCase):
    """Настоящие ответы unica 0.18.0 на часть эталона (answers.json). Каждый портится в одном месте: порчу обязана заметить хотя бы одна проверка."""

    ROWS = {"search": "matches", "view": "items", "diff": "changes", "check": "diagnostics"}
    # Правильного значения в эталоне нет: порядок там, где он не обещан, служебные признаки, подсказанные операции, слова диагностик, похожие имена.
    FREE = re.compile(r"порядок$|(mutationCapability|dataFreshness|pageConsistency|detailsTruncated|scanComplete|uncoveredIsLowerBound|omitted)$|sourceCoverage|can\[\]|props\.(role|overrides|overridesComplete)$|"
                      r"diagnostics\[\](\.(code|field|message|count|scope)| пропала)|checks\[\](\.(id|reason|scope|sourceSet)| пропала)|нулевая ветвь пропала|похожее имя|remediation|необязательная пропала")

    def setUp(self) -> None:
        self.answers = json.loads((Path(__file__).parent / "answers.json").read_text(encoding="utf-8"))
        self.main, self.ext = Dump(REFERENCE / "main", "main"), Dump(REFERENCE / "ext", "ext")
        self.asked: set[str] | None = None

    def written(self, lab: Lab) -> None:
        """Один сценарий записи: план, diff, исполнение. Файл после исполнения - исходный с новым синонимом."""
        path, b = "src/Catalogs/Контрагенты.xml", bench.Bench.__new__(bench.Bench)
        old = (REFERENCE / "main/Catalogs/Контрагенты.xml").read_bytes()
        b.server, b.was, b.token, lab.heads["view"] = lab.s, {path: old}, "", ""
        done = lambda b: {path: old.replace("content>ОткрытьДосье<".encode(), "content>Проверка<".encode())} if lab.count > 2 else {}  # noqa: E731
        with mock.patch.object(writes, "current", done):
            writes.scenario(lab, b, "w", "main", "src/", next(s for s in writes.SCEN if (s.op, s.title) == ("command.set", "Синоним команды")))

    def heard(self, v: Any) -> Any:
        """Ответ, который запоминает, какие поля у него спросили."""
        asked = self.asked

        class Heard(dict):
            def get(self, k: Any, d: Any = None) -> Any:
                asked.add(k)
                return dict.get(self, k, d)

            def __getitem__(self, k: Any) -> Any:
                asked.add(k)
                return dict.__getitem__(self, k)

            def __contains__(self, k: Any) -> bool:
                asked.add(k)
                return dict.__contains__(self, k)
        return Heard({k: self.heard(x) for k, x in v.items()}) if isinstance(v, dict) else [self.heard(x) for x in v] if isinstance(v, list) else v

    def part(self, *names: str) -> Dump:
        d = Dump(REFERENCE / "main", "main")
        d.objects = [d.by[f"main:{n}"] for n in names]
        d.order = [x for x in d.order if x[0] in {o.kind for o in d.objects}]
        d.of = self.main.of
        return d

    def ask(self, *steps: tuple, turn: Callable[[dict, dict], dict] = lambda args, r: r) -> tuple[dict[str, str], set[str]]:
        """Результаты проверок и вызовы, на которые был ответ. Сервер отдаёт записанное страницами, turn меняет каждый ответ."""
        lab, used = Lab([]), set()

        def call(tool: str, args: dict, timeout: float) -> dict:
            key = f"{tool} {json.dumps({k: v for k, v in args.items() if k not in ('cursor', 'limit')}, ensure_ascii=False, sort_keys=True)}"
            if key not in self.answers:
                return {"ok": False, "summary": "не записано"}
            used.add(key)
            r, rows, at = dict(self.answers[key]), self.ROWS.get(tool, ""), int(args.get("cursor", 0))
            size = args.get("limit", 1000)
            if rows in r["data"]:
                r["data"] = {**r["data"], rows: r["data"][rows][at:at + size]}
                if at + size < len(self.answers[key]["data"][rows]):
                    r["cursor"], r["page"] = str(at + size), {"stoppedBy": "limit"}
                    r["data"] |= {"fileCoverage": {**r["data"]["fileCoverage"], "complete": False}} if "fileCoverage" in r["data"] else {"truncated": True} if tool == "diff" else {}
            return self.heard(r) if self.asked is not None else turn(args, r)
        lab.s = mock.Mock(call=call, gone=set())
        for f, *args in steps:
            lab.safe(f.__name__, f, lab, *args)
        reads.heads(lab)
        return {c["id"]: c["status"] for c in lab.checks}, used

    def spots(self, answer: dict) -> Iterator[tuple[str, dict]]:
        """Все порчи ответа по одной: признак успеха, каждое поле, лишняя строка, повтор, пропажа, чужой набор, порядок."""
        def turn(v: Any) -> Any:
            if isinstance(v, str) and re.match("(main|ext):", v):
                return ("ext:" if v[0] == "m" else "main:") + v.split(":", 1)[1]
            return not v if isinstance(v, bool) else v + 1 if isinstance(v, (int, float)) else v + "Х" if isinstance(v, str) else None

        def go(v: Any, path: str) -> Iterator[tuple[str, Callable[[Any], None], list]]:
            for k, x in v.items():
                at = f"{path}.{k}"
                if turn(x) is not None:
                    yield at, lambda o, k=k, x=x: o.update({k: turn(x)}), []
                elif isinstance(x, dict):
                    yield from ((n, f, [k, *w]) for n, f, w in go(x, at))
                elif isinstance(x, list) and x and isinstance(x[0], dict):
                    yield from ((n, f, [k, len(x) // 2, *w]) for n, f, w in go(x[len(x) // 2], f"{at}[]"))
                    zero = " нулевая ветвь" if k == "branches" and not x[-1].get("count", 1) else ""
                    zero = " необязательная" if str(x[-1].get("at")).endswith(".Binding") and "count" not in x[-1] else zero
                    near = " похожее имя" if x[-1].get("reason", "name") not in ("name", "synonym") else ""
                    yield f"{at}[]{zero}{near} пропала", lambda o, k=k: o[k].pop(), []
                    yield f"{at}[]{zero}{near} пропала, и числа с ней", lambda o, k=k, n=len(x): (o[k].pop(), [d.update({i: n - 1}) for d in (o, o.get("totals", {})) for i, v in d.items() if v == n]), []
                    yield f"{at}[] повтор", lambda o, k=k: o[k].append(o[k][0]), []
                    yield f"{at}[] повтор с новым полем", lambda o, k=k: o[k].append({**o[k][0], "новое": "x"}), []
                    if x[0] != x[-1]:
                        yield f"{at}[] повтор вместо соседней", lambda o, k=k: o[k].__setitem__(-1, {**o[k][0], "новое": "x"}), []
                    yield f"{at}[] пустая строка", lambda o, k=k: o[k].append({}), []
                    if "at" in x[0]:
                        yield f"{at}[] без адреса", lambda o, k=k: o[k].append({**o[k][0], "at": ""}), []
                        yield f"{at}[] адрес оборван", lambda o, k=k: o[k].append({**o[k][0], "at": o[k][0]["at"] + "."}), []
                        yield f"{at}[] лишняя", lambda o, k=k: o[k].append({**o[k][0], "at": "main:SessionParameter.ТекущийПользователь"}), []
                    if "at" in x[0] and sorted(str(turn(y["at"])) for y in x if y.get("at")) != sorted(y["at"] for y in x if y.get("at")):
                        yield f"{at}[] чужой набор", lambda o, k=k: [y.update(at=turn(y["at"])) for y in o[k] if y.get("at")], []
                    if x != x[::-1]:
                        yield f"{at}[] порядок", lambda o, k=k: o[k].reverse(), []
        yield "ok: false", {**answer, "ok": False, "_bad": True}
        yield "isError: true", {**answer, "_bad": True}
        for name, spoil, where in go({k: x for k, x in answer.items() if k not in ("ok", "summary", "_text")}, ""):
            o = bad = copy.deepcopy(answer)
            for k in where:
                o = o[k]
            spoil(o)
            yield name.removeprefix("."), bad

    def test_each_answer_has_its_own_new_field(self) -> None:
        """Новое поле на каждом уровне, и в каждом ответе своё: время, номер вызова. Это не сбой. Известное поле, другое на короткой странице, - сбой."""
        def fresh(args: dict, r: dict) -> dict:
            n = next(count)
            go = lambda v: {**{k: go(x) for k, x in v.items()}, "новое": n, "added": n} if isinstance(v, dict) else [go(x) for x in v] if isinstance(v, list) else v  # noqa: E731
            return go(r)

        def other(field: str) -> Any:
            return lambda args, r: {**r, "data": {k: [{**x, **({field: "иное"} if field in x else {})} for x in v] if k in ("matches", "changes") else v for k, v in r["data"].items()}} if args.get("limit", 50) < 50 else r
        count, steps = itertools.count(), self.steps()
        with mock.patch.object(finds, "TEXTS", [("Возврат", {})]):
            for step in steps:
                with self.subTest(step[0].__name__):
                    self.assertEqual(self.ask(step, turn=fresh)[0], self.ask(step)[0])
            for step, field, want in ((next(s for s in steps if s[0] is params.paging), "scope", {"search.limit"}), (next(s for s in steps if s[0] is params.paging), "left", {"diff.limit"}), (next(s for s in steps if s[0] is finds.diffs), "right", {"diff.pages"})):
                with self.subTest(field):
                    good, got = self.ask(step)[0], self.ask(step, turn=other(field))[0]
                    self.assertEqual({i for i, s in good.items() if s == "pass" and got[i] != "pass"}, want)

    def test_new_difference_of_two_cards(self) -> None:
        """Сравнение показало и новое поле карточек, а значение в нём у каждого ответа своё. Стороны сверяются только у известных."""
        step = next(s for s in self.steps() if s[0] is finds.diffs)
        good, sides = self.ask(step)[0], [k for k in self.answers if k in ('view {"at": "main:Catalog.Контрагенты"}', 'view {"at": "main:Catalog.Склады"}')]
        self.assertEqual((good["diff.props"], len(sides)), ("pass", 2))
        for path, want in (("/новое", "pass"), ("/props/новое", "pass"), ("/branches/0/новое", "pass"), ("/title", "fail")):
            keep, self.answers = self.answers, copy.deepcopy(self.answers)
            for n, k in enumerate(sides):
                *up, last = path[1:].split("/")
                functools.reduce(lambda o, x: o[int(x) if x.isdigit() else x], up, self.answers[k]["data"])[last] = n
            rows = next(v for k, v in self.answers.items() if k.startswith("diff ") and "Склады" in k)["data"]["changes"]
            rows[:] = [x for x in rows if x["path"] != path] + [{"path": path, "left": "а", "right": "б"}]
            with self.subTest(path):
                self.assertEqual(self.ask(step)[0]["diff.props"], want)
            self.answers = keep

    def test_only_known_fields_are_compared(self) -> None:
        for key, names in ROWS.items():
            for x in names:
                with self.subTest(key, field=x):
                    self.assertEqual(plain(key, [{x: {x: 1, "новое": 2}, "new": 3}]), [{x: {x: 1}}])

    def test_refused_list(self) -> None:
        """Список полный, но ответ - отказ."""
        key = 'view {"at": "main:CommonCommand"}'
        step = next(s for s in self.steps() if key in self.ask(s)[1])
        good, self.answers[key]["ok"] = self.ask(step)[0], False
        self.assertEqual((good["list.CommonCommand"], self.ask(step)[0]["list.CommonCommand"]), ("pass", "fail"))

    def test_alien_word_in_a_parsed_comment(self) -> None:
        """Разобранный комментарий говорит то, чего в комментарии нет."""
        key = 'view {"at": "main:CommonModule.Цены.Method"}'
        step = next(s for s in self.steps() if key in self.ask(s)[1])
        good = self.ask(step)[0]
        next(i["props"]["docFields"] for i in self.answers[key]["data"]["items"] if "docFields" in i["props"])["returns"]["description"] = "чужое"
        self.assertEqual([i for i, s in self.ask(step)[0].items() if s != good[i]], ["module.CommonModules/Цены/Ext/Module.facts"])

    def test_familiar_name_in_a_new_place(self) -> None:
        """Новое сведение может называться привычно: kind в строке модуля, at в строке вида, ветвь только в карточке. Лишняя, чужая и пропавшая строка - по-прежнему ошибка."""
        search, item = 'search {"query": "Возврат"}', "main:Catalog.Контрагенты.TabularSection.КонтактнаяИнформация"
        card = f'view {{"at": "{item}"}}'
        cases: tuple[tuple[str, str, Callable[[dict], Any], bool], ...] = (
            ("вид и число файлов у модуля", search, lambda d: [x.update(kind="CommonModule", files=1) for x in d["totals"]["modules"]], True),
            ("адрес у вида", search, lambda d: [x.update(at="main:Configuration") for x in d["totals"]["kinds"].values()], True),
            ("лишний модуль", search, lambda d: d["totals"]["modules"].append({"at": "main:CommonModule.НетТакого", "matches": 1}), False),
            ("чужой модуль", search, lambda d: d["totals"]["modules"][0].update(at="main:CommonModule.НетТакого"), False),
            ("пропавший модуль", search, lambda d: d["totals"]["modules"].pop(), False),
            ("лишний вид", search, lambda d: d["totals"]["kinds"].update(Bot={"matches": 1, "files": 1}), False),
            ("пропавший вид", search, lambda d: d["totals"]["kinds"].popitem(), False),
            ("новая ветвь только в карточке", card, lambda d: d["branches"].append({"at": f"{item}.Relation", "count": 1}), True),
            ("известная ветвь только в карточке", card, lambda d: d["branches"].append({"at": f"{item}.Module", "count": 1}), False),
            ("чужая ветвь", card, lambda d: d["branches"].append({"at": "main:Catalog.Склады.Relation", "count": 1}), False),
            ("пропавшая ветвь", card, lambda d: d["branches"].pop(), False))
        steps = {search: (finds.text, [self.main, self.ext]), card: (reads.objects, self.part("Catalog.Контрагенты"))}
        with mock.patch.object(finds, "TEXTS", [("Возврат", {})]):
            good = {key: self.ask(step)[0] for key, step in steps.items()}
            for name, key, change, fine in cases:
                whole, self.answers[key] = self.answers[key], copy.deepcopy(self.answers[key])
                change(self.answers[key]["data"])
                got = self.ask(steps[key])[0]
                self.answers[key] = whole
                with self.subTest(name):
                    self.assertEqual([i for i, s in good[key].items() if s == "pass" and got.get(i) != "pass"] == [], fine)
        # одно и то же правило для списка и карточки, с какой бы стороны ни была новая ветвь
        own, new = {"at": f"{item}.Attribute", "count": 2}, {"at": f"{item}.Relation", "count": 1}
        for a, b, want in (([own, new], [own], True), ([own], [own, new], True), ([own], [{"at": own["at"]}], True), ([own], [], False), ([], [own], False), ([own], [{**own, "count": 3}], False), ([new], [{**new, "count": 2}], False), ([own], [own, own], False), ([own], [own, {}], False)):
            with self.subTest(a=a, b=b):
                self.assertEqual(reads.twigs(item, a, b), want)

    def test_link_of_a_new_sort(self) -> None:
        """#3736: ветвь Relation показывает и связи, о которых сканер не знает. Если в карточке столько же, сколько строк, это не ошибка. Лишняя связь известного вида - ошибка."""
        card, branch, at = 'view {"at": "main:Catalog.Контрагенты"}', 'view {"at": "main:Catalog.Контрагенты.Relation"}', "main:Catalog.Контрагенты.Relation"
        row, half = {"at": "main:EventSubscription.ПриЗаписиЛюбогоСправочника", "kind": "EventSubscription", "title": "ПриЗаписиЛюбогоСправочника"}, self.part("Catalog.Контрагенты")
        steps = ((reads.objects, half), (reads.addresses, self.main))
        good, was = [self.ask(s)[0] for s in steps], {k: self.answers[k] for k in (card, branch)}
        for name, link, rows, count, want in (("строка и число", "source", 1, 1, [True, True]), ("только строка", "source", 1, 0, [True, True]), ("только число", "source", 0, 1, [False, True]), ("известный вид", "content", 1, 1, [False, False]), ("чужое число", "source", 1, 2, [False, True])):
            self.answers |= copy.deepcopy(was)
            d = self.answers[branch]["data"]
            d["items"] += [{**row, "relation": link}] * rows
            d["total"] = len(d["items"])
            next(b for b in self.answers[card]["data"]["branches"] if b["at"] == at)["count"] += count
            with self.subTest(name):
                got = [self.ask(s)[0] for s in steps]
                self.assertEqual([[i for i, x in g.items() if x == "pass" and now.get(i) != "pass"] == [] for g, now in zip(good, got)], want)

    # Имена полей, которых в answers.json нет, но они есть в полной записи ответов unica 0.18.0: справка, задания, движки, словарь запуска, схема операций, граф вызовов.
    RECORDED = ("Indexing TypeReductionMode UseInTotals addressingDimension anyOf argsSchema arguments borrowing callGraph color component components const contract created denyIncompleteValues detailCode digits "
                "documentId effect enum execution fraction fractions hits incomplete index inputSchema item mainFilter master maximum methods minimum next operations parentUuid pattern rest result sections sign sourceSets task taskId template tool tools")
    # Нет и там: тип «любой справочник» версия 0.18.0 не показывает (#3805), typeName взято из исходника. Остальное - протокол MCP.
    SOURCE = "typeName error isError method serverInfo structuredContent"
    # Не поля ответов: параметры вызова, строки эталона, свои записи сканера и слова, которые ищут в тексте.
    OWN = ("Catalog Check Ext Register UnusedParameters actual bundled_tool_missing cancelled corpus dryRun ignoreCase in infobase last match newName objectType ops params pid query ref regex url valueType values ype")

    def test_every_field_in_the_rules_exists(self) -> None:
        """Правило, которое читает поле с несуществующим именем, не срабатывает никогда. Каждое имя должно быть в записанном ответе или в списке выше."""
        names, there = set(), set()
        for f in ("server", "lab", "reads", "finds", "writes", "bench", "sweep", "extras", "params"):
            for x in ast.walk(ast.parse((HERE / f"unicamap/{f}.py").read_text(encoding="utf-8"))):
                k = x.args[0] if isinstance(x, ast.Call) and isinstance(x.func, ast.Attribute) and x.func.attr == "get" and x.args else x.slice if isinstance(x, ast.Subscript) and isinstance(x.ctx, ast.Load) else x.left if isinstance(x, ast.Compare) and isinstance(x.ops[0], (ast.In, ast.NotIn)) else None
                names |= {k.value} if isinstance(k, ast.Constant) and isinstance(k.value, str) else set()
        # и те, что спрошены на деле: имя могло прийти из таблицы
        self.asked = set()
        with mock.patch.object(finds, "TEXTS", [("Возврат", {})]):
            for step in self.steps():
                self.ask(step)
        names |= {x for x in self.asked if isinstance(x, str)} | set(FOUND) | set().union(*ROWS.values()) - FOLDER.keys()

        def walk(v: Any) -> None:
            there.update(k.lower() for k in (v if isinstance(v, dict) else ()))
            for x in v.values() if isinstance(v, dict) else v if isinstance(v, list) else ():
                walk(x)
        walk(list(self.answers.values()))
        listed = " ".join((self.RECORDED, self.SOURCE, self.OWN)).split()
        self.assertEqual({k for k in names if re.fullmatch(r"[A-Za-z]\w*", k, re.A) and k.lower() not in there} ^ set(listed), set())

    def test_new_information_is_not_damage(self) -> None:
        self.test_any_damage_is_noticed(news=True)

    def places(self, answer: dict) -> Iterator[tuple[str, dict]]:
        """Верный ответ с новым сведением: по полю сразу во все строки одного вида, как и бывает в новой версии."""
        found: dict[str, list[tuple]] = {}

        def go(v: Any, path: tuple) -> None:
            if isinstance(v, dict):
                found.setdefault(".".join("[]" if isinstance(x, int) else x for x in path), []).append(path)
            for k, x in v.items() if isinstance(v, dict) else enumerate(v) if isinstance(v, list) else ():
                go(x, (*path, k))
        go(answer, ())
        for name, paths in found.items():
            new = copy.deepcopy(answer)
            for p in paths:
                functools.reduce(lambda o, k: o[k], p, new)["новое"] = "x"
            yield name, new

    def steps(self) -> list[tuple]:
        """Проверки, которым хватает записанных ответов."""
        prices, half = self.part("CommonModule.Цены"), self.part("Catalog.Контрагенты", "Catalog.Склады", "CommonModule.Цены")
        mods = list(self.main.modules())
        self.main.modules = half.modules = lambda: iter(mods)    # эталон в этом тесте не меняется: читать его на каждую порчу незачем
        ours = Dump(REFERENCE / "ext", "ext")
        ours.modules = lambda own=[x for x in ours.modules() if x[0] == "ext:CommonModule.ОбщегоНазначения"]: iter(own)
        prices.modules = lambda: iter([x for x in mods if x[0] in ("main:CommonModule.Цены", "main:CommonForm.ФормаВопроса.Module.Form")])
        return [(finds.text, [self.main, self.ext]), (finds.names, self.part("Catalog.Склады"), self.main, self.ext), (finds.references, self.main, self.ext), (reads.objects, half), (reads.objects, self.ext), (reads.modules, prices), (reads.modules, ours),
                (reads.objects, self.part("CommonCommand.ПоказатьОстатки", "DefinedType.Владелец")), (self.written,),
                (reads.addresses, self.main), (finds.resolve, [(self.ext, "ext/")]), (finds.diffs, self.part("Catalog.Контрагенты")), (params.paging,), (extras.valid, [self.part("Catalog.ВсеТипы", "Catalog.Склады")]), (reads.configuration, self.main)]

    def test_any_damage_is_noticed(self, news: bool = False) -> None:
        steps, once = self.steps(), {f: functools.cache(getattr(finds, f)) for f in ("mentions", "placed", "nodes", "walk", "lines")}
        with mock.patch.object(finds, "TEXTS", [("Возврат", {}), (r"Окр\w+\(", {"regex": True})]), mock.patch.multiple(finds, **once), mock.patch("unicamap.lab.shape"), mock.patch("unicamap.lab.label", lambda tool, args: f"{tool} {args}"):
            good = [self.ask(step) for step in steps]
            for (f, *_), (got, _) in zip(steps, good):
                self.assertIn("pass", got.values(), f.__name__)
                self.assertEqual(got["view.heads"], "pass", f.__name__)
            self.assertEqual(set().union(*(used for _, used in good)), set(self.answers), "записан лишний ответ")
            missed = []
            for key, whole in self.answers.items():
                for name, bad in self.places(whole) if news else self.spots(whole):
                    self.answers[key] = bad
                    if (news or not self.FREE.search(name)) and news == any(s == "pass" and got.get(i) != "pass" for step, (was, used) in zip(steps, good) if key in used for got in [self.ask(step)[0]] for i, s in was.items()):
                        missed.append(f"{key[:100]} {name}")
                self.answers[key] = whole
        self.assertEqual(missed, [])


class Files(unittest.TestCase):
    def test_lists_are_readable(self) -> None:
        scan.accepted()
        for e in scan.known():
            self.assertTrue(e["url"].startswith("https://github.com/") and e["title"] and e["checks"])

    def test_known_issue_is_found_by_check_name(self) -> None:
        lab = Lab(scan.known())
        for cid, issue in (("write.object.create.7.told", 3804), ("search.names.AccountingFlag", 3805), ("part.Catalog.ВсеТипы.Attribute.ЛюбойСправочник.type", 3805), ("defect.type", 3806), ("cli.version", 3807), ("search.names.EnumValue.вложенный", 3738)):
            lab.add(cid, cid, False, tool="view")
            self.assertTrue(lab.checks[-1].get("known", {}).get("url", "").endswith(f"/{issue}"), cid)

    def page(self, new: dict, old: dict | None) -> str:
        diff = report.compare(new, old) if old else None
        scan.stops(new, old, diff, [])
        with tempfile.TemporaryDirectory() as tmp:
            report.html(new, diff, Path(tmp) / "map.html")
            return (Path(tmp) / "map.html").read_text(encoding="utf-8")

    def test_page_is_built(self) -> None:
        page = self.page(rep("1.1.0", check("a", "fail")), rep("1.0.0", check("a")))
        self.assertNotIn("/*DATA*/null", page)
        self.assertIn('"stops":{"a"', page)
        fallen = rep("1.1.0", check("server.start", "fail", actual="не запустился: нет библиотеки"))
        fallen.update(schema={}, shapes={})
        self.assertIn("нет библиотеки", self.page(fallen, None))

    def test_source_key_adds_no_checks(self) -> None:
        """Одна и та же программа с исходниками и без них обязана получить один код возврата."""
        lab = Lab([])
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / "crates").mkdir()
            static_rs.run(Path(tmp), {"view": {"group": "tools", "fields": {}, "at": ""}})
        self.assertEqual(lab.checks, [])

    def test_parameter_seen_in_files(self) -> None:
        self.assertEqual(writes.passed({"at": "x", "items": [{"name": "А"}], "values": {"b": 1}, "text": "т"}), [("text", "т"), ("b", 1), ("name", "А")])
        for name, value, want in (("name", "Новый", True), ("name", "Иной", False), ("autoRecord", True, True), ("autoRecord", False, False), ("code", "77", False)):
            self.assertEqual(writes.visible(name, value, "<Name>Новый</Name>\n<AutoRecord>true</AutoRecord>\n77"), want, (name, value))

    def test_self_check_notices_blind_checks(self) -> None:
        """Параметр без проверки отмечен, а тот, что виден в файлах, проверен, даже если своя проверка у него не прошла."""
        lab = Lab([])
        lab.add("own", "", False, tool="op", param="name")
        lab.schema["op"] = {"group": "ops", "fields": {"name": {}, "color": {}}, "at": ""}
        lab.effects.add(("op", "name"))
        selftest.uncovered(lab)
        self.assertEqual({c["id"]: (c["status"], c["cause"]) for c in lab.checks[1:]}, {"param.op.name": ("pass", "param-no-effect"), "param.op.color": ("skip", "no-check")})

    def test_self_check_reads_the_damaged_dump(self) -> None:
        """Проверки чтения и правда выполняются на испорченной выгрузке, и каждая названная доходит до своего объекта."""
        ids = [i for *_, group in selftest.DAMAGE for i in group]
        nodes = {i for i in ids if i.startswith("node.") and i != "node.Configuration"}
        for gone, halt in (("", False), ("list.Catalog", False), ("list.Catalog", True)):    # проверки, которой больше нет, самопроверка не прощает. Сорвался вызов - судить не по чему
            lab, given = Lab([]), []
            lab.checks = [check(i) for i in ids if i != gone]

            def objects(other: Lab, d: Dump) -> None:
                given.extend(f"node.{o.kind}.{o.name}" for o in d.objects)
                for i in ids:
                    if i != gone:
                        other.add(i, i, False, tool="view")
                if halt:
                    other.add("x", "x", False, tool="view", call=Call("view", {}, {"ok": False, "summary": "daemon did not answer in time"}))

            with self.subTest(gone, halt=halt), tempfile.TemporaryDirectory() as tmp, contextlib.ExitStack() as s:
                s.enter_context(mock.patch.object(reads, "objects", objects))
                for where, name in ((reads, "modules"), (finds, "references")):
                    s.enter_context(mock.patch.object(where, name, autospec=True))
                s.enter_context(mock.patch.object(selftest, "sabotage"))
                selftest.damage(lab, mock.Mock(ws=server.lay(Path(tmp) / "w")), Dump(REFERENCE / "main", "main"))
                self.assertEqual({c["id"]: c["status"] for c in lab.checks if c["id"].startswith("scanner.")}, {f"scanner.damage.{i}": ("skip" if halt else "fail") if i == gone else "pass" for i in ids})
                self.assertLessEqual({n.removesuffix(".props") for n in nodes}, set(given))

    def test_command_line_checks(self) -> None:
        """--version молчит: названа именно эта проверка."""
        lab, plugin = Lab([]), mock.Mock(core=Path("unica"), root=HERE / "scan.py")
        lab.s = mock.Mock(workspace=HERE)
        answers = {"--help": (0, "unica 1.2.3\nunica [mcp] unica lsp unica dap", ""), "--version": (0, "", ""), "нет-такой": (2, "", "unknown command нет-такой"), "--print-core-identity": (0, "a" * 64 + "\n", "")}
        run = lambda argv, *_: subprocess.CompletedProcess(argv, *answers[argv[1]])  # noqa: E731
        with mock.patch.object(cli, "command", run), mock.patch.object(cli, "clean_env", return_value={}), mock.patch.object(cli, "kill_daemon"):
            cli.run(lab, plugin, HERE)
        self.assertEqual([c["id"] for c in lab.checks if c["status"] == "fail"], ["cli.version"])
        # у одного ядра загрузчика нет: его проверки пропущены, а не пропали
        self.assertEqual({c["id"]: c["cause"] for c in lab.checks if c["status"] == "skip"}, dict.fromkeys(("cli.bootstrap.version", "cli.bootstrap.verify"), "no-boot"))


if __name__ == "__main__":
    unittest.main()
