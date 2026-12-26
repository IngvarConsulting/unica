"""Выпуски unica: какие опубликованы, скачать плагин и движки, исходники для столбца «Код» на карте."""

from __future__ import annotations

import os
import platform
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

REPO = "https://github.com/IngvarConsulting/unica"
MARKET = "https://github.com/IngvarConsulting/unica-marketplace"
EXE = ".exe" if os.name == "nt" else ""
ENGINES = ("bsl-analyzer", "v8-runner")


class Unavailable(Exception):
    """Выпуск не получить: сеть, каталог проекта или загрузчик. Сама проверка при этом исправна."""


def target() -> str:
    m = platform.machine().lower()
    t = {"Linux": "linux-x64", "Windows": "win-x64", "Darwin": "darwin-arm64"}.get(platform.system())
    if not t or (t == "darwin-arm64") != (m in ("arm64", "aarch64")):
        raise SystemExit(f"Для {platform.system()} {m} готовых сборок unica нет: бывают Windows x64, Linux x64 и macOS arm64.")
    return t


def _git(*args: str, timeout: int = 600) -> str:
    """Команда git с тремя попытками: сеть иногда подводит.

    Файлы выпуска ложатся байт в байт: autocrlf и attributes пользователя, в том числе из $XDG_CONFIG_HOME/git, их не меняют.
    GIT_DIR и другие переменные, с которыми git запускает хуки и rebase -x, не передаются."""
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")} | {"GIT_TERMINAL_PROMPT": "0"}
    why = ""
    for attempt in range(3):
        try:
            r = subprocess.run(["git", "-c", "core.quotepath=off", "-c", "core.longpaths=true", "-c", "core.autocrlf=false", "-c", "core.attributesFile=", *args], capture_output=True, timeout=timeout, env=env)
        except (OSError, subprocess.TimeoutExpired) as exc:
            raise Unavailable(f"git {' '.join(args[:3])}: {exc}") from exc
        if not r.returncode:
            return r.stdout.decode("utf-8", "replace")
        why = r.stderr.decode("utf-8", "replace")[-500:]
        if "not found" in why:    # такой метки или репозитория нет
            break
        if attempt < 2:
            time.sleep(5)
    raise Unavailable(f"git {' '.join(args[:3])}: {why}")


def vkey(v: str) -> tuple[int, ...]:
    return tuple(int(x) for x in re.findall(r"\d+", v)[:3])


def published(below: str | None = None, same: bool = False) -> str:
    """Последний стабильный выпуск по меткам каталога; below - строго раньше этой версии.

    same: годится и сама эта версия. Номер в исходниках между выпусками совпадает с последним выпуском, с ним сборку
    и сравнивают, а выпуска, который ещё готовится, в каталоге нет."""
    ready = re.findall(r"refs/tags/v(\d+\.\d+\.\d+)$", _git("ls-remote", "--tags", MARKET, timeout=120), re.M)
    # кандидат 0.19.0-rc.1 раньше выпуска 0.19.0, но сравнивать его всё равно надо с прошлым выпуском
    ready = [v for v in ready if below is None or vkey(v) < vkey(below) or same and vkey(v) == vkey(below)]
    if not ready:
        raise Unavailable(f"В каталоге нет стабильного выпуска{f' старше {below}' if below else ''}: укажите --baseline.")
    return max(ready, key=vkey)


class Plugin:
    """Установленный плагин: загрузчик из каталога проекта и ядро с движками, которые он скачал и проверил."""

    def __init__(self, root: Path, runtime: Path, version: str):
        self.root, self.runtime, self.version = root, runtime, version

    @property
    def command(self) -> list[str]:
        """Как запускать: штатный загрузчик либо само ядро из своей сборки."""
        return [str(self.root)] if self.root.is_file() else [str(self.bootstrap), "run", "--plugin-root", str(self.root)]

    @property
    def core(self) -> Path | None:
        """Само ядро, без загрузчика. None - загрузчик его ещё не ставил."""
        if self.root.is_file():
            return self.root
        return next(iter(sorted(self.runtime.glob(f"unica/*/{target()}/bin/{target()}/unica{EXE}"))), None)

    @property
    def bootstrap(self) -> Path:
        return self.root / "bootstrap" / "bin" / target() / f"unica-bootstrap{EXE}"

    @property
    def runner(self) -> bool:
        """Есть ли v8-runner. У ядра прямо из cargo build движков рядом нет, и словарь операций запуска короче."""
        return "v8-runner" not in self.lacks

    @property
    def lacks(self) -> tuple[str, ...]:
        """Движки, которых рядом с ядром нет. Упакованный плагин обязан найти оба. Движок из архива своего проекта лежит
        в папке этого архива: v8-runner-linux-x86_64-musl/v8-runner."""
        near = lambda x: [self.root.parent / f"{x}{EXE}", *self.root.parent.glob(f"{x}-*/{x}{EXE}")]  # noqa: E731
        return tuple(x for x in ENGINES if self.root.is_file() and not any(p.is_file() for p in near(x)))


def prefetch(plugin: Plugin) -> None:
    """Скачать ядро и движки штатным загрузчиком: он же сверяет их SHA-256."""
    plugin.runtime.mkdir(parents=True, exist_ok=True)
    home = str(plugin.runtime.parent)
    env = {k: v for k, v in os.environ.items() if not k.startswith(("UNICA_", "CLAUDE", "CODEX", "ZCODE"))}
    env |= {"UNICA_ERROR_REPORTING": "0", "UNICA_RUNTIME_CACHE_DIR": str(plugin.runtime), "UNICA_PROVIDER_STATE_DIR": str(Path(home, "state")), "HOME": home, "USERPROFILE": home}
    try:
        r = subprocess.run([str(plugin.bootstrap), "prefetch", "--plugin-root", str(plugin.root)], env=env, capture_output=True, timeout=1200)
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise Unavailable(f"Загрузчик unica {plugin.version} не справился: {exc}") from exc
    if r.returncode:
        raise Unavailable(f"Загрузчик unica {plugin.version} не справился: {(r.stderr or r.stdout).decode('utf-8', 'replace')[-900:]}")


def get(version: str, cache: Path) -> Plugin:
    where = cache / f"unica-{version}"
    plugin = Plugin(where / "market" / "plugins" / "unica", where / "runtime", version)
    if (where / "ok").is_file():
        prefetch(plugin)    # на готовом кэше это полсекунды и без сети: загрузчик сверяет SHA-256 файлов
        return plugin
    print(f"  скачиваю unica {version}", file=sys.stderr, flush=True)
    shutil.rmtree(where, ignore_errors=True)
    where.mkdir(parents=True)
    _git("clone", "-q", "--depth", "1", "--branch", f"v{version}", MARKET, str(where / "market"))
    prefetch(plugin)
    (where / "ok").write_text(version, encoding="utf-8")
    return plugin


def local(root: Path, cache: Path, name: str) -> Plugin:
    """Своя сборка: исполняемый файл unica либо упакованный плагин (каталог с bootstrap/bin)."""
    plugin = Plugin(root, cache / f"local-{name}", name)
    if not root.is_file():
        if not plugin.bootstrap.is_file():
            raise SystemExit(f"В {root} нет загрузчика {plugin.bootstrap.relative_to(root)}: укажите каталог упакованного плагина или исполняемый файл unica.")
        prefetch(plugin)
    return plugin


def version_of(plugin: Plugin) -> str:
    """Номер версии своей сборки: у ядра из первой строки справки, у плагина из plugin.json. Пусто - узнать не вышло."""
    if plugin.root.is_file():
        try:
            r = subprocess.run([str(plugin.root), "--help"], env=dict(os.environ, UNICA_ERROR_REPORTING="0"), capture_output=True, timeout=60, stdin=subprocess.DEVNULL)
        except (OSError, subprocess.TimeoutExpired):
            return ""    # не запускается: об этом скажет проверка server.start
        text = r.stdout.decode("utf-8", "replace")
    else:
        text = (plugin.root / ".codex-plugin" / "plugin.json").read_text(encoding="utf-8").partition('"version"')[2]
    found = re.search(r"\d+\.\d+\.\d+", text[:200])
    return found.group() if found else ""


def source(version: str, cache: Path) -> Path | None:
    """Исходники Rust выпуска. Нужны только карте, поэтому без них прогон продолжается."""
    where = cache / f"source-{version}"
    if not (where / "ok").is_file():
        shutil.rmtree(where, ignore_errors=True)
        try:
            _git("clone", "-q", "--depth", "1", "--filter=blob:none", "--sparse", "--branch", f"v{version}", REPO, str(where))
            _git("-C", str(where), "sparse-checkout", "set", "--no-cone", "/crates/*/src/**/*.rs", "/docs/tool-surface.md")
        except Unavailable as e:
            print(f"  исходники {version} не скачались, на карте не будет столбца «Код»: {e}", file=sys.stderr)
            return None
        (where / "ok").write_text(version, encoding="utf-8")
    return where
