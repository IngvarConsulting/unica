"""Командная строка: ядро unica и загрузчик без MCP."""

from __future__ import annotations

import re
from pathlib import Path

from .lab import Lab
from .release import Plugin
from .server import clean_env, command, kill_daemon, starved


def run(lab: Lab, plugin: Plugin, box: Path) -> None:
    home, ws = box / "cli", lab.s.workspace
    env, core = clean_env(home, plugin, ws), str(plugin.core)

    def add(cid: str, title: str, ok: bool, r: object, expected: str) -> None:
        lab.add(f"cli.{cid}", title, ok, tool="", area="contract", cause="cli", table="Командная строка", expected=expected, actual=f"код {r.returncode}, stdout: {r.stdout.strip()[:300]!r}, stderr: {r.stderr.strip()[:300]!r}")
    try:
        r = command([core, "--help"], env, ws)
        number = re.match(r"unica (\d+\.\d+\.\d+\S*)", r.stdout)
        add("help", "unica --help: версия и режимы", r.returncode == 0 and bool(number) and all(re.search(rf"\bunica \[?{m}\b", r.stdout) for m in ("mcp", "lsp", "dap")), r, "код 0, номер версии, режимы mcp, lsp и dap")
        r = command([core, "--version"], env, ws)
        add("version", "unica --version: номер версии", r.returncode == 0 and bool(number) and number[1] in r.stdout, r, f"номер версии {number[1] if number else ''}")
        r = command([core, "нет-такой"], env, ws)
        add("unknown", "Неизвестная команда названа, код возврата не 0", r.returncode not in (0, None) and "нет-такой" in r.stderr, r, "код отказа и имя команды в stderr")
        r = command([core, "--print-core-identity"], env, ws)
        add("identity", "unica --print-core-identity: отпечаток ядра", r.returncode == 0 and bool(re.fullmatch(r"[0-9a-f]{64}\s*", r.stdout)), r, "64 шестнадцатеричных знака")
        if plugin.root.is_file():
            for x in ("version", "verify"):
                lab.add(f"cli.bootstrap.{x}", f"unica-bootstrap: {x}", None, tool="", area="contract", cause="no-boot", table="Командная строка", expected="упакованный плагин", actual="проверяется одно ядро, загрузчика рядом нет")
        else:
            boot = str(plugin.bootstrap)
            r = command([boot, "--version"], env, ws)
            add("bootstrap.version", "unica-bootstrap --version: тот же номер, что у ядра", r.returncode == 0 and bool(number) and number[1] in r.stdout, r, f"номер версии {number[1] if number else ''}")
            for _ in range(3):
                r = command([boot, "verify", "--plugin-root", str(plugin.root)], env, ws, 120)
                if not r.returncode or not starved(r.stderr):
                    break
            add("bootstrap.verify", "unica-bootstrap verify: установленный плагин исправен", r.returncode == 0, r, "код 0")
    finally:
        kill_daemon(home)    # --version и verify поднимают сервер, а с ним и демона
