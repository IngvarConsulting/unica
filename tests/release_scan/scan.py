#!/usr/bin/env python3
"""Сканер выпуска unica: что работало в прошлой версии и перестало.

  python scan.py                                   последний выпуск против предыдущего
  python scan.py --release 0.18.0 --baseline 0.17.0
  python scan.py --plugin target/release/unica --source .
                                                   своя сборка против последнего выпуска
  python scan.py --quick                           только чтение, поиск и проверка, без записи

Код возврата: 0 - ничего не отвалилось, 1 - отвалилось, 2 - сервер или команда упали, зависли либо не запустились,
3 - ничего не отвалилось, но проверено не всё (прошлый выпуск не скачался, его отчёт неполный, нет движка, не прошла самопроверка,
вызов сорвался из-за самого прогона), 4 - сбой сканера или неверные ключи.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import signal
import sys
import tempfile
import time
import traceback
from collections import Counter
from pathlib import Path

if sys.version_info < (3, 10):
    sys.exit("Нужен Python 3.10 или новее.")

from unicamap import cli, extras, finds, params, reads, release, report, selftest, static_rs, sweep, writes
from unicamap.bench import Pool
from unicamap.lab import Lab
from unicamap.server import Server, lay, remove
from unicamap.truth import Dump

HERE = Path(__file__).resolve().parent
# Секунд на прогон. Задача в GitHub Actions живёт 60 минут, а прогонов до трёх.
LIMIT = 900 if os.environ.get("GITHUB_ACTIONS") and os.name != "nt" else 1800


def known() -> list[dict]:
    return json.loads((HERE / "known_issues.json").read_text(encoding="utf-8"))


def accepted() -> list[dict]:
    """Намеренные изменения. Запись действует, пока сравниваем с версией baseline, потом её можно удалить."""
    out = json.loads((HERE / "accepted_changes.json").read_text(encoding="utf-8"))
    for n, e in enumerate(out, 1):
        if not all(isinstance(e.get(k), str) and e[k].strip() for k in ("id", "baseline", "reason")):
            raise SystemExit(f"accepted_changes.json, запись {n}: нужны id, baseline и reason")
    return out


def edition() -> str:
    """Отпечаток самого сканера и эталона: отчёт, снятый другими проверками, для сравнения не годится."""
    out = hashlib.sha256()
    for p in sorted([*(HERE / "unicamap").glob("*.py"), *(p for p in (HERE / "reference").rglob("*") if p.is_file())], key=Path.as_posix):
        out.update(p.relative_to(HERE).as_posix().encode() + p.read_bytes().replace(b"\r\n", b"\n"))
    return out.hexdigest()[:16]


def scan(plugin: release.Plugin, source: Path | None, version: str, keep: bool, quick: bool) -> dict:
    started = time.monotonic()
    Server.until = started + LIMIT
    box = Path(tempfile.mkdtemp(prefix="unica-map-")).resolve()
    print(f"Проверяю unica {version}", flush=True)
    lab, static = Lab(known()), {"tools": {}}
    lab.lacks = plugin.lacks

    def done() -> dict:
        apart = [] if plugin.runner else ["run "]    # без v8-runner словарь операций запуска короче
        return report.build(lab, static, version, time.monotonic() - started, quick=quick, scanner=edition(), apart=apart, lacks=plugin.lacks, repeated=lab.repeated, left=lab.left, replanned=lab.replanned)

    def ready(ok: bool, actual: str = "") -> None:
        lab.add("server.start", "Сервер запускается", ok, tool="view", area="contract", sev="crit", cause="server-down", expected="ответ на initialize и список инструментов", actual=actual)

    try:
        try:
            ws = lay(box / "w")
            lab.s = lab.steady(plugin, box / "h", ws)
            pool = Pool(lab, plugin, box, 4)
        except Exception as exc:  # noqa: BLE001 - не запустился или прислал ответ не той формы
            ready(False, f"{type(exc).__name__}: {exc}")
            return done()
        lab.safe("tools", extras.tools, lab)
        ready(bool(lab.schema), "нет ни одного инструмента")
        if not lab.schema:
            return done()
        main_, ext = Dump(ws / "src", "main"), Dump(ws / "ext", "ext")

        def step(title: str, *run: tuple) -> None:
            """Шаг прогона. Когда сервер упал или время вышло, остальные шаги ничего не проверят."""
            if not lab.well():
                return
            t = time.monotonic()
            for f, *args in run:
                lab.safe(f.__name__, f, lab, *args)
            print(f"  {title}: {time.monotonic() - t:.0f} с", flush=True)

        step("командная строка", (cli.run, plugin, box))
        step("инструменты и отказы", (extras.protocol,), (params.paging,))
        step("объекты и модули", (reads.objects, main_), (reads.objects, ext), (reads.modules, main_), (reads.modules, ext), (reads.addresses, main_))
        step("поиск, ссылки, пути", (finds.text, [main_, ext]), (finds.names, main_, ext), (finds.references, main_, ext), (finds.resolve, [(main_, "src/"), (ext, "ext/")]), (finds.diffs, main_))
        step("граф вызовов", (finds.graph, main_))
        step("проверка исправного и испорченного", (extras.valid, [main_, ext]), (extras.defects, pool), (extras.outside, pool.all[0]))
        if not quick:
            step("запись: операции", (writes.run, pool))
            step("запись: свойства объектов", (sweep.props, main_, pool))
            step("запись: параметры операций", (sweep.members, pool))
        step("справка, задания, запуск", (extras.service, pool.all[1]), (params.service, pool.all[2]), (extras.advice, lab.hints), (reads.heads,))
        step("самопроверка", (selftest.run,), (selftest.damage, pool.all[3], main_))
        if source:
            lab.safe("static_rs", lambda: static.update(static_rs.run(source, lab.schema)))
        lab.close()
        extras.processes(lab)
        selftest.uncovered(lab)
        return done()
    finally:
        lab.close()
        if keep:
            print(f"Временная папка сохранена: {box}")
        else:
            remove(box)


def by_version(version: str, args: argparse.Namespace) -> dict:
    """Отчёт версии: готовый из results или новый прогон."""
    path = args.out / version / "report.json"
    if path.is_file() and not args.fresh:
        try:
            rep = json.loads(path.read_text(encoding="utf-8"))
            # оборванный отчёт не годится: сравнивать пришлось бы с пустотой
            if not report.cut(rep) and rep["scanner"] == edition() and rep["quick"] == args.quick:
                return rep
            print(f"Отчёт {path} неполный или снят другими проверками, проверяю версию {version} заново.")
        except (ValueError, KeyError, TypeError):    # недописан: прогон прервали
            print(f"Отчёт {path} не читается, проверяю версию {version} заново.")
    plugin, source = release.get(version, args.cache), release.source(version, args.cache)
    started = time.monotonic()
    rep = scan(plugin, source, version, args.keep, args.quick)
    if (report.cut(rep) or report.halted(rep)) and time.monotonic() - started < LIMIT / 4:    # сбой бывает разовым; зависшую версию второй раз не ждём
        rep = scan(plugin, source, version, args.keep, args.quick)
    save(rep, None, args.out / version)
    return rep


def save(rep: dict, diff: dict | None, folder: Path) -> list[Path]:
    folder.mkdir(parents=True, exist_ok=True)
    (folder / "report.json").write_text(json.dumps(rep, ensure_ascii=False, separators=(",", ":")), encoding="utf-8")
    (folder / "summary.txt").write_text(report.summary(rep, diff) + "\n", encoding="utf-8")
    report.html(rep, diff, folder / "map.html")
    return report.drafts(rep, diff, folder / "new_issues")


def stops(rep: dict, base: dict | None, diff: dict | None, accept: list[dict]) -> tuple[list[str], dict[str, str]]:
    """Из-за чего выпуск нельзя публиковать: (сервер упал, {id: что не так}). Итог остаётся в rep["verdict"]."""
    was = {c["id"]: c for c in base["checks"]} if base else {}
    by = {c["id"]: c for c in rep["checks"]}
    down = [i for i in report.SERVER if by.get(i, {}).get("status") == "fail"]    # и если прошлая версия упала так же: проверить сборку не вышло
    # Сломалась на ответе и раньше её не было. Без прошлой версии не понять: сломаться она могла и там.
    found = [(c["id"], f"проверка сломалась на ответе, {c.get('note', '')}") for c in rep["checks"]
             if base and c["cause"] == "scanner-crash" and c["status"] == "fail" and not report.quiet(c) and c["id"] not in was]
    if diff and "server.start" not in down:    # не запустился: остальное только следствие
        found += [(i, "работало и перестало") for i in diff["regressed"] if i not in down]
        found += [(s["id"], s["what"]) for s in diff["schema"] if s["bad"]]
        found += [(f["id"], f["what"]) for f in diff["fields"]]
        if not down:    # после падения не выполнилось почти всё, причина уже названа
            found += [(c["id"], f"раньше проходила, а теперь {c['what']}") for c in diff["vanished"]]
    why: dict[str, str] = {}
    for i, text in found:
        why[i] = f"{why[i]}; {text}" if i in why else text
    fine = {e["id"]: e["reason"] for e in accept if diff and e["baseline"] == diff["old"].removesuffix("-local") and e["id"] in why}
    why = {i: text for i, text in why.items() if i not in fine}
    # По разделам, для итога в GitHub Actions. Инструмент, параметр и поле ответа своей проверки не имеют.
    areas = Counter((by.get(i) or was.get(i) or {"area": "contract"})["area"] for i in (*down, *why))
    rep["verdict"] = {"down": down, "stops": why, "accepted": fine, "areas": dict(areas)}
    return down, why


def previous(args: argparse.Namespace, number: str) -> dict:
    """Отчёт версии, с которой сравниваем."""
    if args.baseline and args.baseline.endswith(".json"):
        rep = json.loads(Path(args.baseline).read_text(encoding="utf-8"))
        if rep.get("scanner") != edition() or rep.get("quick") != args.quick:
            raise SystemExit(f"{args.baseline} снят другими проверками: другой сканер либо другой ключ --quick. Укажите версию или прогоните её заново.")
        return rep
    prev = (args.baseline or "").lstrip("v") or release.published(number or None, same=bool(args.plugin) and not args.publish)
    return by_version(prev, args)


def cancelled(*_: object) -> None:
    Server.cancel()
    sys.exit(143)


def main() -> int:
    signal.signal(signal.SIGTERM, cancelled)
    for s in (sys.stdout, sys.stderr):
        s.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--release", metavar="X.Y.Z", help="выпуск из каталога unica-marketplace; по умолчанию последний стабильный")
    ap.add_argument("--plugin", type=Path, help="своя сборка: исполняемый файл unica или каталог упакованного плагина")
    ap.add_argument("--source", type=Path, help="исходники своей сборки: корень репозитория. Нужны только карте, для столбца «Код»")
    ap.add_argument("--baseline", metavar="X.Y.Z|report.json|no", help="с чем сравнить; по умолчанию предыдущий стабильный выпуск, no - не сравнивать")
    ap.add_argument("--publish", action="store_true", help="сборка для выпуска: сравнить с предыдущим, даже если выпуск с этим номером уже вышел")
    ap.add_argument("--quick", action="store_true", help="без проверок записи")
    ap.add_argument("--out", type=Path, default=HERE / "results", help="папка отчётов")
    ap.add_argument("--cache", type=Path, default=HERE / "cache", help="папка скачанных выпусков")
    ap.add_argument("--fresh", action="store_true", help="прогнать прошлую версию заново, даже если её отчёт уже есть")
    ap.add_argument("--keep", action="store_true", help="не удалять временную папку")
    args = ap.parse_args()
    args.out, args.cache = args.out.resolve(), args.cache.resolve()
    accept = accepted()
    if args.plugin and args.release:
        ap.error("--plugin и --release вместе не бывают")
    if args.source and not (args.source / "crates").is_dir():
        ap.error(f"в {args.source} нет папки crates")
    if args.source and not args.plugin:
        ap.error("--source относится к своей сборке: укажите --plugin. Исходники выпуска скачиваются сами")
    if args.baseline and args.baseline.endswith(".json") and not Path(args.baseline).is_file():
        ap.error(f"нет файла {args.baseline}")

    args.cache.mkdir(parents=True, exist_ok=True)
    if args.plugin:
        if not args.plugin.exists():
            ap.error(f"нет файла {args.plugin}")
        plugin, source = release.local(args.plugin.resolve(), args.cache, "build"), args.source.resolve() if args.source else None
        number = release.version_of(plugin)
        version = (number or "0.0.0") + "-local"
    else:
        number = version = args.release.lstrip("v") if args.release else release.published()
        plugin, source = release.get(version, args.cache), release.source(version, args.cache)

    rep = scan(plugin, source, version, args.keep, args.quick)    # раньше прошлой версии: упавшую сборку видно и без сравнения
    base, gaps = None, []
    if args.baseline != "no":
        try:
            base = previous(args, number)
        except release.Unavailable as exc:
            failed = sum(c["status"] == "fail" for c in rep["checks"])
            gaps.append(f"Сравнить не с чем, новые сбои не отличить от прежних. Всего не прошло проверок: {failed}. {exc}")
    diff = report.compare(rep, base) if base else None
    down, broken = stops(rep, base, diff, accept)
    whole = True
    if down or broken or report.cut(rep) or report.halted(rep):
        print(f"Не прошло то, что проходило раньше: {len(down) + len(broken)}." if down or broken else f"Проверено не всё: {'; '.join(report.cut(rep) or report.halted(rep)[:12])}.", "Проверяю ещё раз, чтобы отсеять случайность.", flush=True)
        again = scan(plugin, source, version, args.keep, args.quick)
        down_again, broken_again = stops(again, base, report.compare(again, base) if base else None, accept)
        # Хватает одного полного прогона без сбоев. До слияния: дальше статусы меняются.
        whole = any(not (b or report.cut(r) or report.halted(r) or report.blocked(r)) for r, b in ((rep, broken), (again, broken_again)))
        if down and not down_again:
            rep, again = again, rep    # показываем прогон, который дошёл до конца
        if down or down_again:
            report.crashed(rep, again)    # по оборванному прогону остальное не перепроверить
            diff = report.compare(rep, base) if base else None
        else:
            diff = report.confirm(rep, again, base)
        down, broken = stops(rep, base, diff, accept)
    gaps += [("Не прошла самопроверка сканера: " if report.blind(c) else "") + f"{c['title']}. {c['actual']}" for c in rep["checks"] if (report.blind(c) or c["cause"] == "scanner-crash") and c["status"] == "fail"]
    if n := report.idle(rep):
        gaps.append(f"Рядом с ядром нет движка, не выполнено проверок: {n}")
    if not plugin.runner:
        gaps.append("Рядом с ядром нет v8-runner, операции запуска не проверены")
    for r, whose in ((rep, "Вызов сорвался из-за самого прогона"), (base or {"checks": []}, "То же в прошлой версии, новую поломку там не заметить. Прогнать её заново - ключ --fresh")):
        if cut := report.halted(r):
            gaps.append(f"{whose}. Без проверки: {len(cut)}. {', '.join(cut[:12])}" + (" …" if len(cut) > 12 else ""))
    if base and report.cut(base):
        gaps.append(f"Отчёт прошлой версии {base['version']} неполный, сравнению с ним верить нельзя. Не прошло: {'; '.join(report.cut(base))}")
    if not whole and (once := report.shaky(rep)):
        gaps.append(f"В одном прогоне из двух не прошло то, без чего часть проверок ничего не значит: {'; '.join(once)}")
    if base and not down and not broken and (same := report.blocked(rep)):    # новый сбой остановил бы выпуск сам
        gaps.append(f"Не прошло и в прошлой версии, поэтому часть проверок ничего не значит: {'; '.join(same)}")
    rep["gaps"], rep["against"] = gaps, base["version"] if base else None
    new = save(rep, diff, args.out / version)
    print()
    print(report.summary(rep, diff))
    print(f"\nКарта: {args.out / version / 'map.html'}")
    if new:
        print(f"Черновики issue по новым причинам ({len(new)}): {args.out / version / 'new_issues'}")
    return 2 if down else 1 if broken else 3 if gaps else 0


if __name__ == "__main__":
    try:
        code = main()
    except SystemExit as exc:
        if isinstance(exc.code, str):
            print(exc.code, file=sys.stderr)
        elif exc.code != 2:    # с кодом 2 argparse выходит при ошибке в ключах, а здесь 2 - упавший сервер
            raise
        code = 4
    except release.Unavailable as exc:    # не скачалась сама проверяемая версия
        print(exc, file=sys.stderr)
        code = 4
    except Exception:  # noqa: BLE001 - код 1 значит «отвалилось», сбой сканера с ним путать нельзя
        traceback.print_exc()
        code = 4
    sys.exit(code)
