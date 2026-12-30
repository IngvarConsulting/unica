#!/usr/bin/env python3
"""Сверка выпуска для GitHub Actions: наружу выходит только итог, подробности остаются на машине прогона.

  python public.py итог.md [ключи scan.py]

Сканер работает отдельным процессом, его вывод и отчёты лежат во временной папке, она удаляется. В журнал и в итог.md
попадают сценарий, версии, статус, число проверок и ссылки из known_issues.json. Каждое значение сначала проверяется:
что не похоже на версию, число или известную ссылку, не печатается. Код возврата тот же, что у scan.py.
"""

from __future__ import annotations

import json
import re
import signal
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
SCAN = HERE / "scan.py"
KNOWN = HERE / "known_issues.json"
VERSION = re.compile(r"\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?")
LINK = re.compile(r"https://github\.com/[\w.-]+/[\w.-]+/issues/\d+")
# Раздел проверки -> сценарий. Незнакомый раздел попадает в последний.
SCENARIOS = {"tool": "Инструменты", "param": "Параметры", "answer": "Чтение", "write": "Запись", "index": "Поиск и связи",
             "contract": "Запуск, протокол и схема", "source": "Самопроверка сканера"}
OTHER = "Остальное"
STATUS = {0: "Ничего не отвалилось.",
          1: "Отвалилось то, что работало в прошлом выпуске.",
          2: "Сервер или команда упали, зависли либо не запустились.",
          3: "Ничего не отвалилось, но проверено не всё.",
          4: "Сбой сканера или неверные ключи запуска. Сравнения нет."}
UNKNOWN = "нет данных"
GAPS = ("no-engine", "no-answer", "scanner", "scanner-crash")    # нет движка, вызов сорвался, сбой самой проверки


def version(value: Any) -> str:
    return value if isinstance(value, str) and VERSION.fullmatch(value) else UNKNOWN


def outcome(folder: Path) -> dict[str, Any] | None:
    """Отчёт проверенной версии: только в нём есть вердикт. Отчёт прошлого выпуска лежит рядом без него."""
    for path in sorted(folder.glob("*/report.json")):
        rep = json.loads(path.read_text(encoding="utf-8"))
        if "verdict" in rep:
            return rep
    return None


def agreed(code: int, rep: dict[str, Any]) -> bool:
    """Тот ли это код, который следует из отчёта. Упавший Python тоже выходит с кодом 1."""
    v = rep["verdict"]
    return code == (2 if v["down"] else 1 if v["stops"] else 3 if rep["gaps"] else 0)


def render(code: int, rep: dict[str, Any] | None) -> str:
    """Всё, что увидят снаружи. Имена проверок, вызовы, ответы и причины сюда не попадают."""
    lines = ["## Сверка с прошлым выпуском", "", STATUS[code]]
    if code == 4 or rep is None:
        return "\n".join([*lines, "", LOCAL]) + "\n"
    lines += ["", f"Проверена версия: {version(rep.get('version'))}. Прошлый выпуск: {version(rep.get('against'))}.", "",
              "| Сценарий | Статус | Проверок | Отвалилось | Без проверки |", "| --- | --- | ---: | ---: | ---: |"]
    rows: dict[str, list[int]] = {name: [0, 0, 0] for name in [*SCENARIOS.values(), OTHER]}
    torn = set()
    for c in rep["checks"]:
        name = SCENARIOS.get(c["area"], OTHER)
        rows[name][2 if c["status"] == "skip" else 0] += 1
        if c["status"] != "pass" and c["cause"] in GAPS:
            torn.add(name)
    for area, count in (rep["verdict"].get("areas") or {}).items():
        rows[SCENARIOS.get(area, OTHER)][1] += int(count)
    for name, (done, broken, idle) in rows.items():
        if done or broken or idle:
            status = "отвалилось" if broken else "не с чем сравнить" if not rep.get("against") else "проверено не всё" if code == 2 or code == 3 and name in torn else "ничего не отвалилось"
            lines.append(f"| {name} | {status} | {done} | {broken} | {idle} |")
    listed = [e["url"] for e in json.loads(KNOWN.read_text(encoding="utf-8")) if LINK.fullmatch(e["url"])]
    met = {(c.get("known") or {}).get("url") for c in rep["checks"] if c["status"] == "fail"}
    if links := [url for url in listed if url in met]:
        lines += ["", "Уже описанные ошибки, которые встретились:", "", *(f"- {url}" for url in links)]
    return "\n".join([*lines, "", LOCAL]) + "\n"


LOCAL = "Подробный отчёт строится на своей машине: `python tests/release_scan/scan.py`, ключи - в `tests/release_scan/README.md`."


def run(argv: list[str], folder: Path) -> int:
    """Сканер отдельным процессом: что бы он ни напечатал и как бы ни упал, в журнал это не попадёт."""
    with (folder / "scan.log").open("wb") as private:
        child = subprocess.Popen([sys.executable, str(SCAN), *argv, "--out", str(folder / "out")], stdin=subprocess.DEVNULL, stdout=private, stderr=subprocess.STDOUT)
        # Сам обработчик ждать процесс не может: его уже ждёт прерванная строка, и ожидание не кончится.
        for s in (signal.SIGTERM, signal.SIGINT):
            signal.signal(s, lambda *_: sys.exit(143))
        try:
            code = child.wait()
        finally:
            for s in (signal.SIGTERM, signal.SIGINT):
                signal.signal(s, signal.SIG_IGN)
            if child.poll() is None:    # прогон отменили
                child.terminate()    # scan.py сам погасит серверы и демонов
                child.wait()
    return code if code in STATUS else 4


def main() -> int:
    for s in (sys.stdout, sys.stderr):
        s.reconfigure(encoding="utf-8", errors="replace")
    if len(sys.argv) < 2 or sys.argv[1].startswith("-"):
        print("Первым укажите файл итога: public.py итог.md [ключи scan.py]", file=sys.stderr)
        return 4
    out = Path(sys.argv[1])
    out.parent.mkdir(parents=True, exist_ok=True)
    print("Сверка идёт, итог появится в конце.", flush=True)
    code, text = 4, render(4, None)
    try:
        with tempfile.TemporaryDirectory(prefix="unica-scan-", ignore_cleanup_errors=True) as tmp:
            found = run(sys.argv[2:], Path(tmp))
            rep = None if found == 4 else outcome(Path(tmp) / "out")
            if rep and agreed(found, rep):    # отчёта нет или он о другом: тоже сбой сканера
                code, text = found, render(found, rep)
    except Exception:  # noqa: BLE001 - в трассировке бывают ответы unica
        code, text = 4, render(4, None)
    out.write_text(text, encoding="utf-8")
    print(text)
    return code


if __name__ == "__main__":
    sys.exit(main())
