"""Где в исходниках Rust живёт инструмент или операция. Поиск по именам, без разбора кода."""

from __future__ import annotations

import re
from pathlib import Path
from typing import Any

from .units import table_of

APP = "crates/unica-application/src/application/v13"
MAIN = {"view": "view.rs", "search": "find.rs", "check": "check.rs", "diff": "diff.rs", "resolve": "resolve.rs", "apply": "apply.rs", "dependencies.install": "dependencies.rs", "task.get": "task_tools.rs", "task.result": "task_tools.rs", "task.cancel": "task_tools.rs"}
ORDER = ("operations.rs", "unica-metadata", "unica-forms", "unica-dcs", "unica-xdto", "unica-roles", "unica-templates", "unica-bsl", "unica-coder", "unica-application", "unica-domain", "unica-execution", "unica-adapter-v8-runner", "unica-daemon")


def run(root: Path, units: dict[str, dict]) -> dict[str, Any]:
    files: dict[str, list[str]] = {}
    tests: dict[str, str] = {}
    for f in sorted((root / "crates").rglob("*.rs")):
        rel = f.relative_to(root).as_posix()
        t = f.read_text(encoding="utf-8", errors="replace")
        if "test" in rel or "/fixtures" in rel:
            tests[rel] = t
            continue
        cut = t.find("#[cfg(test)]")
        files[rel] = t[:cut if cut >= 0 else None].split("\n")
        if cut >= 0:
            tests[rel] = t[cut:]
    index: dict[str, list[tuple[str, int]]] = {}
    for rel, lines in files.items():
        for n, line in enumerate(lines, 1):
            for m in re.finditer(r'"((?:unica\.)?[a-zA-Z][\w-]*(?:\.[\w-]+)*)"', line):
                index.setdefault(m[1], []).append((rel, n))
    crate = lambda rel: rel.split("/")[1]  # noqa: E731
    out: dict[str, Any] = {}
    for unit, about in units.items():
        name = unit.split(" ", 1)[1] if unit.startswith("run ") else unit.split(" ")[0]
        hits = index.get(f"unica.{name}", []) + index.get(name, []) if about.get("group") == "tools" else index.get(name, [])
        hits = sorted(hits, key=lambda h: (next((i for i, o in enumerate(ORDER) if o in h[0]), 99), h[0], h[1]))
        chain, seen = [], set()
        if about.get("group") == "tools" and f"{APP}/{MAIN.get(name, '')}" in files and name in MAIN:
            chain.append({"file": f"{APP}/{MAIN[name]}", "line": 1, "name": crate(APP), "depth": 0, "end": 10 ** 6})
            seen.add(chain[0]["file"])
        for rel, n in hits:
            if rel in seen or len(chain) >= 8:
                continue
            seen.add(rel)
            chain.append({"file": rel, "line": n, "name": crate(rel), "depth": 0 if not chain else 1, "end": n})
        if not chain:
            continue
        rx = f'"{name}"'
        out[unit] = {"description": about.get("about", ""), "handler": {k: chain[0][k] for k in ("file", "line", "name")}, "chain": chain, "tables": {table_of(unit): {"at": f"{chain[0]['file']}:{chain[0]['line']}"}}, "params": {},
                     "tests": sum(rx in t or f'"unica.{name}"' in t for t in tests.values()), "docs": []}
    return {"tools": out}
