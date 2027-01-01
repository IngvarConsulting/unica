#!/usr/bin/env python3
"""Выбрать и прогнать тесты Rust записи очереди.

Всегда идёт весь `small`: вместе с Clippy всего workspace он ловит поломку интерфейса
в зависимых. К нему добавляется `medium` изменённых крейтов. Крейтом считается и файл
вне крейтов, который читают его тесты: `tests/fixtures`, `scripts/dev`, по упоминанию пути
в исходниках крейта. Запись только из сайта, правил, навыков и прозы Rust не запускает:
её проверяют Python-наборы очереди. Прямые зависимые изменённого кода
исполняют интеграционные цели: логическая поломка доходит до них и без смены интерфейса.
`daemon_receipt_ledger` и транзитивные зависимые остаются ночи. Полный набор идёт при смене
внешних зависимостей в `Cargo.lock`, правке корневого `Cargo.toml`, тулчейна, при сбое чтения diff
и при `QUEUE_FULL_TESTS=true`. Правка `Cargo.lock` только в записях крейтов рабочей области полного
набора не требует: сами крейты выбраны по своим файлам. Остальное исполняет ночь; правило для красной ночи и откат —
в `.agents/skills/unica-testing/references/ci-pipeline.md`.

Приёмка `source` замораживает ответы продукта. Правка крейта, из которого собирается
`unica` (`unica-product` и всё, от чего он зависит), или самой приёмки — сценариев,
её подготовки и драйвера — запускает её отдельным заданием очереди «Приёмка»,
параллельно тестам Rust (выход `acceptance`). При полном наборе приёмку исполняют
Python medium этой записи, и отдельное задание не нужно.

На Linux временные каталоги тестов очередь держит в памяти (`TMPDIR` в `/dev/shm`): журнал
квитанций и рабочие области публикуют каждую запись через `fsync`, и на диске раннера каждый
вызов продукта ждёт его. Те же системные вызовы выполняются, ждать им нечего. Ночь и выпуск идут
на диске, поведение файловой системы проверяется там. Нет `/dev/shm`, мало места или из него нельзя
исполнять файлы — тесты идут во временном каталоге системы, как раньше.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import tomllib
from typing import Callable

ROOT = Path(__file__).resolve().parents[2]
# Меняют сборку всех крейтов: что затронуто, по пути не определить.
WHOLE_BUILD = re.compile(r"^(Cargo\.lock|Cargo\.toml|rust-toolchain[^/]*|\.cargo/.*)$")
# Интеграционные цели прямых зависимых, контракт ReceiptLedger остаётся ночи.
DEPENDENT_FILTER = "kind(test) & not binary(daemon_receipt_ledger)"
# Читаются тестами крейтов, поэтому идут по упоминанию. Манифест сценариев читает только Python.
MENTIONED = re.compile(r"^(tests/fixtures/(?!acceptance/scenario-manifest/)|scripts/(?!ci/|research/))")
# Rust их не читает, а наборы `site`, стражи правил и навыков идут в Python очереди всегда.
NO_RUST = re.compile(r"^(docs/pages/|docs/visual-kit/|arch/rules/|\.agents/|scripts/research/|[^/]+\.md$)")
# Бинарник, ответы которого заморожены в приёмке.
PRODUCT = "unica-product"
# Сценарии приёмки, её подготовка и драйвер.
ACCEPTANCE = re.compile(
    r"^(tests/fixtures/acceptance/|tests/ci/(?:test_)?acceptance_[^/]+\.py$|scripts/ci/acceptance_corpus\.py$)"
)
# Крейт, который собирает путь к данным из частей, читает любой их каталог.
ASSEMBLED_FIXTURES = '"tests/fixtures"'
MEMORY_TEMP_ROOT = Path("/dev/shm")
MEMORY_TEMP_PREFIX = "unica-queue-"
# Каталог создан, но ещё не заперт: соседний прогон не должен принять его за брошенный.
MEMORY_TEMP_GRACE_SECONDS = 60
# Дескрипторы запертых каталогов: блокировку держит жизнь процесса, поэтому их не закрывают.
_HELD: list[int] = []
# Свободного места в памяти не меньше: пик временных каталогов пяти самых
# тяжёлых крейтов (unica-product, unica-coder, unica-workspace,
# unica-project-health, unica-metadata-integration-tests) в четыре потока —
# 288 МиБ по замеру раз в секунду, остаток после прогона 6 МиБ. Запас около
# трёх с половиной раз покрывает пики между замерами и остальные крейты.
MEMORY_TEMP_MIN_FREE_BYTES = 1 << 30


@dataclass(frozen=True)
class Choice:
    full: bool
    packages: tuple[str, ...]
    reason: str
    dependents: tuple[str, ...] = ()
    no_rust: bool = False


def patched_crates(root: Path = ROOT) -> dict[str, str]:
    """Каталоги путевых патчей: у них свой `[workspace]`, поэтому в `cargo metadata --no-deps` их нет."""
    patches = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8")).get("patch", {})
    return {entry["path"]: name for source in patches.values() for name, entry in source.items() if "path" in entry}


def workspace(root: Path = ROOT) -> tuple[dict[str, str], dict[str, set[str]]]:
    """Каталоги крейтов и их прямые зависимые, включая dev-зависимости."""
    meta = json.loads(subprocess.check_output(["cargo", "metadata", "--format-version", "1", "--no-deps", "--locked"], cwd=root, text=True, encoding="utf-8"))
    base = meta["workspace_root"].replace("\\", "/").rstrip("/")
    directories = {os.path.dirname(package["manifest_path"]).replace("\\", "/").removeprefix(base + "/"): package["name"] for package in meta["packages"]}
    directories.update(patched_crates(root))
    names = set(directories.values())
    dependents: dict[str, set[str]] = {}
    for package in meta["packages"]:
        for dependency in package["dependencies"]:
            if dependency["name"] in names:
                dependents.setdefault(dependency["name"], set()).add(package["name"])
    return directories, dependents


def changed_paths(base: str, head: str, root: Path = ROOT) -> list[str]:
    """Пути diff как есть. Без `-z` git берёт путь не из ASCII в кавычки и пишет его
    восьмеричными кодами: такой путь не лежит ни в одном крейте и ни в одном наборе данных,
    и очередь молча не исполнила бы ни `medium`, ни приёмку.
    """
    output = subprocess.check_output(["git", "diff", "--name-only", "-z", "--no-renames", base, head, "--"],
                                     cwd=root, text=True, encoding="utf-8", errors="replace")
    return [path for path in output.split("\0") if path]


def crate_of(path: str, directories: dict[str, str]) -> str | None:
    best = max((name for name in directories if name and path.startswith(name + "/")), key=len, default=None)
    return directories.get(best) if best else None


def needle(path: str) -> str:
    """Что искать в исходниках: скрипт целиком или каталог набора данных."""
    parts = path.split("/")
    if parts[0] == "tests":
        return "/".join(parts[:3])
    return path


def mentions(text: str, root: Path = ROOT) -> list[str]:
    completed = subprocess.run(["git", "grep", "-lzF", text, "--", "crates"], cwd=root, capture_output=True, text=True, encoding="utf-8")
    if completed.returncode not in (0, 1):
        raise OSError(completed.stderr)
    return [path for path in completed.stdout.split("\0") if path]


def external_packages(lock: str, members: set[str]) -> list[dict]:
    """Записи `Cargo.lock` обо всём, кроме членов рабочей области: путевой патч тоже внешний."""
    packages = tomllib.loads(lock).get("package", [])
    return sorted((package for package in packages if package["name"] not in members), key=lambda package: (package["name"], package["version"], package.get("source", "")))


def lock_keeps_external(base: str, head: str, members: set[str], root: Path = ROOT) -> bool:
    """Остались ли внешние зависимости прежними между двумя ревизиями."""
    locks = [subprocess.check_output(["git", "show", f"{revision}:Cargo.lock"], cwd=root, text=True, encoding="utf-8") for revision in (base, head)]
    return external_packages(locks[0], members) == external_packages(locks[1], members)


def whole_build(paths: list[str], *, lock_is_internal: bool = False) -> str | None:
    """Путь, правка которого задевает всю сборку: внешние зависимости в `Cargo.lock`,
    корневой `Cargo.toml`, тулчейн, `.cargo/`. Единственное описание этого признака:
    по нему очередь берёт полный набор, а гейт готовности — весь workspace.
    """
    return next((path for path in paths if WHOLE_BUILD.match(path)
                 and not (path == "Cargo.lock" and lock_is_internal)), None)


def choose(paths: list[str], directories: dict[str, str], dependents: dict[str, set[str]] | None = None, *,
           force_full: bool = False, find: Callable[[str], list[str]] = mentions, lock_is_internal: bool = False) -> Choice:
    if force_full:
        return Choice(True, (), "QUEUE_FULL_TESTS")
    if not paths:
        return Choice(True, (), "пустой diff")
    if all(NO_RUST.match(path) for path in paths):
        return Choice(False, (), "Rust не нужен: сайт, правила, навыки, проза", no_rust=True)
    whole = whole_build(paths, lock_is_internal=lock_is_internal)
    if whole:
        return Choice(True, (), f"общая сборка: {whole}")
    selected, edited = set(), set()
    for path in paths:
        crate = crate_of(path, directories)
        if crate:
            edited.add(crate)
            selected.add(crate)
        elif MENTIONED.match(path):
            texts = [needle(path), *([ASSEMBLED_FIXTURES] if path.startswith("tests/") else [])]
            selected.update(crate for text in texts for crate in (crate_of(item, directories) for item in find(text)) if crate)
    # Cargo отказывает в `--workspace`, из которого исключены все члены, а `small`
    # остальных крейтов тогда запускать не для кого: это и есть полный набор.
    if set(directories.values()) <= selected:
        return Choice(True, (), "выбраны все крейты")
    reached = sorted({name for crate in edited for name in (dependents or {}).get(crate, set())} - selected)
    return Choice(False, tuple(sorted(selected)), f"medium: {sorted(selected) or 'нет'}, цели зависимых: {reached or 'нет'}", tuple(reached))


def product_crates(dependents: dict[str, set[str]], product: str = PRODUCT) -> set[str]:
    """`product` и все крейты, от которых он зависит прямо или транзитивно."""
    found = {product}
    changed = True
    while changed:
        changed = False
        for crate, users in dependents.items():
            if crate not in found and users & found:
                found.add(crate)
                changed = True
    return found


def needs_acceptance(paths: list[str], directories: dict[str, str], dependents: dict[str, set[str]]) -> bool:
    """Меняет ли запись ответы, замороженные в приёмке, или саму приёмку."""
    product = product_crates(dependents)
    return any(ACCEPTANCE.match(path) or crate_of(path, directories) in product for path in paths)


def hold(directory: Path) -> bool:
    """Запереть каталог до конца процесса; `False`, если его держит живой прогон.

    Блокировку снимает ядро при любой смерти владельца, и при SIGKILL тоже.
    """
    import fcntl  # только POSIX: вызывается на Linux

    descriptor = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        os.close(descriptor)
        return False
    _HELD.append(descriptor)
    return True


def sweep_memory_temp(root: Path, now: float | None = None) -> list[Path]:
    """Убрать каталоги прогонов, которых уже нет.

    Запись, снятую с очереди, раннер убивает, и `finally` не исполняется. На постоянном
    раннере каталог остался бы в памяти ВМ до перезагрузки, а накопившись, вытеснил бы
    тесты очереди на диск.
    """
    now = time.time() if now is None else now
    swept = []
    for directory in sorted(root.glob(f"{MEMORY_TEMP_PREFIX}*")):
        try:
            status = directory.lstat()
            if not stat.S_ISDIR(status.st_mode) or status.st_uid != os.getuid():
                continue
            if now - status.st_mtime < MEMORY_TEMP_GRACE_SECONDS or not hold(directory):
                continue
        except OSError:
            continue
        shutil.rmtree(directory, ignore_errors=True)
        os.close(_HELD.pop())
        swept.append(directory)
    return swept


def memory_temp(root: Path = MEMORY_TEMP_ROOT, min_free: int = MEMORY_TEMP_MIN_FREE_BYTES,
                platform: str = sys.platform) -> tuple[Path | None, str]:
    """Каталог для `TMPDIR` тестов очереди в памяти и почему он выбран или нет."""
    if not platform.startswith("linux"):
        return None, "не Linux"
    if not root.is_dir():
        return None, f"нет {root}"
    for abandoned in sweep_memory_temp(root):
        print(f"убран каталог прерванного прогона: {abandoned}", flush=True)
    try:
        status = os.statvfs(root)
    except OSError as error:
        return None, f"{root} не читается: {error}"
    free = status.f_bavail * status.f_frsize
    if free < min_free:
        return None, f"в {root} свободно {free >> 20} МиБ, нужно {min_free >> 20}"
    try:
        directory = Path(tempfile.mkdtemp(prefix=MEMORY_TEMP_PREFIX, dir=root))
        hold(directory)
    except OSError as error:
        return None, f"в {root} нельзя создать каталог: {error}"
    # Тесты исполняют заглушки из временного каталога: том с `noexec` не годится.
    probe = directory / "exec-probe"
    try:
        probe.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
        probe.chmod(0o700)
        runs = subprocess.run([str(probe)], check=False).returncode == 0
        probe.unlink()
    except OSError:
        runs = False
    if not runs:
        shutil.rmtree(directory, ignore_errors=True)
        return None, f"в {root} нельзя записать и исполнить файл"
    return directory, f"{free >> 20} МиБ свободно"


def load_runner():
    spec = importlib.util.spec_from_file_location("run_tests", ROOT / "scripts" / "ci" / "run-tests.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules["run_tests"] = module
    spec.loader.exec_module(module)
    return module


def commands(packages: tuple[str, ...], runner, dependents: tuple[str, ...] = ()) -> list[list[str]]:
    """`small` остальных крейтов и `small` с `medium` выбранных: без повтора одних и тех же тестов.

    Каждый вызов собирает `--workspace` и отбирает пакеты фильтром nextest. С `-p`
    и `--exclude` Cargo объединял бы признаки по другому набору пакетов, и следующий
    вызов пересобирал бы общие зависимости заново; с одним набором сборка одна.
    """
    chosen = " | ".join(f"package({package})" for package in packages)
    others = ("--workspace", "-E", f"not ({chosen})") if packages else ("--workspace",)
    planned = [[*runner.rust_command("pr", others), "--no-tests=pass"]]
    if packages:
        selection = ("--workspace", "-E", chosen)
        planned.append([*runner.rust_command("queue", selection), "--no-tests=pass"])
    if dependents:
        reached = " | ".join(f"package({package})" for package in dependents)
        selection = ("--workspace", "-E", f"({reached}) & ({DEPENDENT_FILTER})")
        planned.append([*runner.rust_command("queue", selection), "--no-tests=pass"])
    if {"unica-daemon", "unica-product"} & set(packages):
        planned.append(runner.rust_command("queue", runner.LEDGER_FEATURE_SELECTION))
    return planned


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--base", required=True)
    parser.add_argument("--head", required=True)
    parser.add_argument("--dry-run", action="store_true", help="назвать выбор и не запускать")
    args = parser.parse_args(argv)
    try:
        paths = changed_paths(args.base, args.head)
        directories, dependents = workspace()
        lock_is_internal = "Cargo.lock" in paths and lock_keeps_external(args.base, args.head, set(directories.values()))
        choice = choose(paths, directories, dependents, force_full=os.environ.get("QUEUE_FULL_TESTS") == "true", lock_is_internal=lock_is_internal)
        acceptance = not choice.full and needs_acceptance(paths, directories, dependents)
    except (subprocess.CalledProcessError, OSError, ValueError) as error:
        choice = Choice(True, (), f"выбор не определён: {error}")
        acceptance = False
    print(f"{'полный набор' if choice.full else 'выбор'}: {choice.reason}", flush=True)
    print(f"приёмка отдельным заданием: {'да' if acceptance else 'нет'}", flush=True)
    outputs = os.environ.get("GITHUB_OUTPUT")
    if outputs:
        with open(outputs, "a", encoding="utf-8") as stream:
            stream.write(f"full={str(choice.full).lower()}\n")
            stream.write(f"acceptance={str(acceptance).lower()}\n")
    if args.dry_run:
        return 0
    runner = load_runner()
    if choice.no_rust:
        return 0
    planned = runner.rust_commands("queue") if choice.full else commands(choice.packages, runner, choice.dependents)
    temp, why = memory_temp()
    environment = dict(os.environ)
    if temp is not None:
        environment["TMPDIR"] = str(temp)
        print(f"временные каталоги тестов: {temp} ({why})", flush=True)
    else:
        print(f"временные каталоги тестов: системные ({why})", flush=True)
    code = 0
    try:
        for command in planned:
            print("+ " + " ".join(command), flush=True)
            code = subprocess.run(command, cwd=ROOT, env=environment, check=False).returncode or code
    finally:
        if temp is not None:
            shutil.rmtree(temp, ignore_errors=True)
    return code


if __name__ == "__main__":
    sys.exit(main())
