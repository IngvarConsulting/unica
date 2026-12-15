#!/usr/bin/env python3
"""Build one target bundle of Unica tool binaries from third-party/tools.lock.json."""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import http.client
import json
import os
import platform
import re
import shutil
import ssl
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.error
import urllib.request
import uuid
import zipfile
from collections import defaultdict
from collections.abc import Callable
from pathlib import Path


SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from unica_runtime_archive import RuntimeArchiveFile, load_verified_archive


ArchiveIdentity = tuple[str, str, str, str, str]

# Конверт архива тулчейна: он лежит в корне рядом с `payload/` и приезжает
# вместе с ним, потому что доставка распаковывает архив как есть.
ARCHIVE_ENVELOPE = "manifest.json"

# C-код зависимостей (ring) собирает системный компилятор, и набор инструкций
# он берёт из своих умолчаний: GCC 15 образа ubuntu-26.04 выдал AVX2, и выпуск
# падал SIGILL на процессорах без AVX2 (#3190). Rust для этой цели собирается
# под базовый x86-64; C-код держим на той же планке. cc-rs склеивает CFLAGS,
# HOST_CFLAGS и обе формы CFLAGS_<триплет>, и форма с дефисами идёт последней,
# поэтому её -march побеждает унаследованные флаги. Смена переменной заставляет
# cc-rs пересобрать C-код, и кэш с прежними флагами в выпуск не попадает.
C_BASELINE_FLAGS = {"linux-x64": ("x86_64-unknown-linux-gnu", "-march=x86-64")}


def cargo_build_environment(target: str) -> dict[str, str] | None:
    """Окружение Cargo, которое закрепляет набор инструкций C-кода цели."""
    if target not in C_BASELINE_FLAGS:
        return None
    triple, flags = C_BASELINE_FLAGS[target]
    return {**os.environ, f"CFLAGS_{triple}": flags, f"CXXFLAGS_{triple}": flags}


def delivered_archive_path(archive_path: str) -> str:
    """Где файл архива окажется после распаковки поставки."""
    return f"payload/{archive_path}"


def artifact_asset_entry(tool: dict, asset: dict, *, media_type: str) -> dict:
    """Откуда артефакт приезжает к пользователю.

    Тулчейн уже издал его — по своему тегу, со своей суммой. Записываем адрес,
    а не байты: перепубликация тех же байтов в выпуске плагина стоила 439 МБ и
    привязывала версию движка к темпу выпусков Unica.
    """
    return {
        "repository": tool.get("assetRepository", tool["repository"]),
        "tag": tool.get("assetTag", tool["sourceTag"]),
        "name": asset["assetName"],
        "mediaType": media_type,
        "sha256": asset["sha256"],
    }


def load_lock(path: Path) -> dict:
    lock = json.loads(path.read_text(encoding="utf-8"))
    if lock.get("schemaVersion") != 1:
        raise SystemExit(f"unsupported tools lock schemaVersion in {path}: {lock.get('schemaVersion')}")
    if not lock.get("targets") or not lock.get("tools"):
        raise SystemExit(f"invalid tools lock: {path}")
    return lock


def run(args: list[str], *, cwd: Path | None = None, env: dict[str, str] | None = None) -> None:
    print("+", " ".join(args), flush=True)
    subprocess.run(args, cwd=cwd, env=env, check=True)


def load_cargo_workspace_binary_owners(repo_root: Path) -> dict[str, set[str]]:
    command = ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"]
    print("+", " ".join(command), flush=True)
    completed = subprocess.run(
        command,
        cwd=repo_root,
        check=True,
        text=True,
        stdout=subprocess.PIPE,
    )
    metadata = json.loads(completed.stdout)
    owners: dict[str, set[str]] = {}
    for package in metadata.get("packages", []):
        package_name = package["name"]
        for target in package.get("targets", []):
            if "bin" in target.get("kind", []):
                owners.setdefault(target["name"], set()).add(package_name)
    return owners


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def verify_asset_checksum(path: Path, asset: dict, *, tool_name: str, target: str) -> None:
    expected = asset.get("sha256")
    if not expected:
        raise SystemExit(f"{tool_name} {target} asset {asset.get('assetName')} is missing sha256 in tools lock")
    actual = sha256(path)
    if actual != expected:
        raise SystemExit(
            f"{tool_name} {target} asset checksum mismatch for {asset.get('assetName')}: "
            f"{actual} != {expected}"
        )


def verify_asset_size(path: Path, asset: dict, *, tool_name: str, target: str) -> None:
    expected = asset.get("size")
    if not isinstance(expected, int) or isinstance(expected, bool) or expected <= 0:
        raise SystemExit(
            f"{tool_name} {target} asset {asset.get('assetName')} is missing positive size in tools lock"
        )
    actual = path.stat().st_size
    if actual != expected:
        raise SystemExit(
            f"{tool_name} {target} asset size mismatch for {asset.get('assetName')}: "
            f"{actual} != {expected}"
        )


# Сетевой сбой повторяется: попытки различаются только сетью, а полное тело
# всё равно сверяется с суммой из lock. Несовпадение суммы не повторяется.
DOWNLOAD_ATTEMPTS = 3
TOOL_CACHE_ENV = "UNICA_TOOL_CACHE"


class DownloadInterrupted(OSError):
    """The response ended before the length the server announced."""


def download(url: str, dest: Path, *, timeout: float | None = None) -> None:
    dest.parent.mkdir(parents=True, exist_ok=True)
    print(f"download {url}", flush=True)
    response = urllib.request.urlopen(url) if timeout is None else urllib.request.urlopen(url, timeout=timeout)
    with response, dest.open("wb") as out:
        shutil.copyfileobj(response, out)
        announced = response.headers.get("Content-Length")
        received = out.tell()
    if announced is not None and received != int(announced):
        raise DownloadInterrupted(f"download of {url} ended after {received} of {announced} bytes")


def is_network_failure(error: BaseException) -> bool:
    if isinstance(error, urllib.error.HTTPError):
        return error.code >= 500
    return isinstance(
        error,
        (
            urllib.error.URLError,
            http.client.HTTPException,
            ConnectionError,
            TimeoutError,
            ssl.SSLError,
            DownloadInterrupted,
        ),
    )


def tool_cache_dir() -> Path:
    # Умолчание совпадает с путём `~/.cache/unica-tools`, который CI сохраняет.
    configured = os.environ.get(TOOL_CACHE_ENV)
    return Path(configured) if configured else Path.home() / ".cache" / "unica-tools"


def fetch_verified_asset(
    url: str,
    dest: Path,
    asset: dict,
    *,
    tool_name: str,
    target: str,
    timeout: float | None = None,
) -> None:
    """Place the asset whose sha256 the lock pins, from the cache or the network."""

    expected = asset.get("sha256")
    if not expected:
        raise SystemExit(f"{tool_name} {target} asset {asset.get('assetName')} is missing sha256 in tools lock")
    cached = tool_cache_dir() / expected
    dest.parent.mkdir(parents=True, exist_ok=True)
    if cached.is_file() and sha256(cached) == expected:
        print(f"cache {expected} for {url}", flush=True)
        shutil.copyfile(cached, dest)
        return
    for attempt in range(1, DOWNLOAD_ATTEMPTS + 1):
        try:
            download(url, dest, timeout=timeout)
            break
        except Exception as error:
            if not is_network_failure(error) or attempt == DOWNLOAD_ATTEMPTS:
                raise
            print(f"download attempt {attempt} failed, retrying: {error}", flush=True)
    verify_asset_checksum(dest, asset, tool_name=tool_name, target=target)
    # Кеш только ускоряет следующие прогоны: недоступный для записи каталог
    # не отменяет уже проверенную загрузку.
    partial = cached.with_name(f"{cached.name}.{os.getpid()}.part")
    try:
        cached.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(dest, partial)
        os.replace(partial, cached)
    except OSError as error:
        print(f"tool cache not updated: {error}", flush=True)
        with contextlib.suppress(OSError):
            partial.unlink(missing_ok=True)


def release_asset_url(tool: dict, asset: dict) -> str:
    repository = tool.get("assetRepository", tool["repository"])
    tag = tool.get("assetTag", tool["sourceTag"])
    return f"{repository}/releases/download/{tag}/{asset['assetName']}"


def archive_identity(tool: dict, asset: dict, *, target: str) -> ArchiveIdentity:
    repository = tool.get("assetRepository", tool["repository"])
    tag = tool.get("assetTag", tool["sourceTag"])
    name = asset.get("assetName")
    digest = asset.get("sha256")
    if not isinstance(name, str) or not name or "/" in name or "\\" in name:
        raise SystemExit(f"{tool['name']} {target} archive has unsafe assetName: {name}")
    if not isinstance(digest, str) or len(digest) != 64:
        raise SystemExit(f"{tool['name']} {target} archive is missing sha256")
    return repository, tag, target, name, digest


def set_file_mode(path: Path, *, executable: bool) -> None:
    path.chmod(0o755 if executable else 0o644)


def artifact_name(tool: dict) -> str:
    """Имя скачиваемого архива. Несколько инструментов могут делить один: тогда
    его имя стоит в `releaseName`. Где архив свой,
    артефакт зовётся как инструмент."""
    return tool.get("releaseName", tool["name"])


def runtime_file_entry(
    path: Path,
    *,
    relative_path: str,
    delivered_path: str,
    executable: bool,
    artifact: str,
) -> dict:
    return {
        "path": relative_path,
        # Где файл окажется внутри доставленного артефакта. Раскладку задаёт
        # издатель поставки, и совпадать с раскладкой плагина она не обязана:
        # то, что мы собираем сами, кладём куда хотим, а чужой архив
        # распаковывается как есть.
        "deliveredPath": delivered_path,
        "sha256": sha256(path),
        "size": path.stat().st_size,
        "executable": executable,
        # Из какого артефакта приехал файл: без этого разрезать поставку
        # нечем — замыкание плоское и принадлежности не помнит.
        "artifact": artifact,
    }


def materialize_archive_group(
    tools: list[dict],
    *,
    target: str,
    target_triple: str,
    downloads_dir: Path,
    target_bin_dir: Path,
    reserved_paths: dict[str, str],
) -> tuple[dict[str, Path], list[dict], float]:
    first = tools[0]
    first_asset = first["assets"][target]
    identity = archive_identity(first, first_asset, target=target)
    for tool in tools[1:]:
        asset = tool["assets"][target]
        if archive_identity(tool, asset, target=target) != identity:
            raise SystemExit(
                f"conflicting archive identities for release {identity[0]} {identity[1]} {target}"
            )
        comparable = {key: value for key, value in asset.items() if key != "archiveBinary"}
        first_comparable = {
            key: value for key, value in first_asset.items() if key != "archiveBinary"
        }
        if comparable != first_comparable:
            raise SystemExit(f"conflicting archive metadata for {identity[3]}")
        if tool["sourceCommit"] != first["sourceCommit"]:
            raise SystemExit(f"conflicting archive source commits for {identity[3]}")

    entrypoints: dict[str, str] = {}
    for tool in tools:
        archive_binary = tool["assets"][target].get("archiveBinary")
        if not isinstance(archive_binary, str) or not archive_binary:
            raise SystemExit(
                f"{tool['name']} {target} archive is missing archiveBinary selector"
            )
        entrypoints[tool["name"]] = archive_binary

    downloaded = downloads_dir / f"{identity[4][:16]}-{identity[3]}"
    download_started_at = time.monotonic()
    fetch_verified_asset(
        release_asset_url(first, first_asset),
        downloaded,
        first_asset,
        tool_name=first["name"],
        target=target,
    )
    download_seconds = time.monotonic() - download_started_at
    verify_asset_size(downloaded, first_asset, tool_name=first["name"], target=target)
    verified = load_verified_archive(
        downloaded,
        release_tag=identity[1],
        source_commit=first["sourceCommit"],
        target={"key": target, "triple": target_triple},
        entrypoints=entrypoints,
    )

    planned: list[tuple[RuntimeArchiveFile, str]] = []
    for item in verified.files:
        relative = (Path("bin") / target / Path(*item.path.parts)).as_posix()
        owner = reserved_paths.get(relative)
        if owner is not None:
            raise SystemExit(
                f"runtime destination collision at {relative}: {owner} and archive {identity[3]}"
            )
        reserved_paths[relative] = f"archive {identity[3]}"
        planned.append((item, relative))

    # У конверта нет пути в сборке: переупаковка его не переносит, он живёт
    # только в поставке. Поэтому запись называет доставку и молчит о сборке.
    runtime_files: list[dict] = [
        {
            "deliveredPath": ARCHIVE_ENVELOPE,
            "sha256": verified.envelope.sha256,
            "size": verified.envelope.size,
            "executable": verified.envelope.executable,
            "artifact": artifact_name(first),
        }
    ]
    by_archive_path: dict[str, Path] = {}
    for item, relative in planned:
        destination = target_bin_dir.joinpath(*item.path.parts)
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes(item.payload)
        set_file_mode(destination, executable=item.executable)
        runtime_files.append(
            runtime_file_entry(
                destination,
                relative_path=relative,
                delivered_path=delivered_archive_path(item.path.as_posix()),
                executable=item.executable,
                artifact=artifact_name(first),
            )
        )
        by_archive_path[item.path.as_posix()] = destination

    built_paths = {
        tool["name"]: by_archive_path[tool["assets"][target]["archiveBinary"]]
        for tool in tools
    }
    return built_paths, runtime_files, download_seconds


# Архив издателя приезжает к пользователю как есть, поэтому его тип содержимого
# выводится из имени ассета, а не задаётся упаковщиком.
UPSTREAM_ARCHIVE_MEDIA_TYPES = {
    ".tar.gz": "application/gzip",
    ".zip": "application/zip",
}


def upstream_archive_media_type(asset_name: str) -> str:
    for suffix, media_type in UPSTREAM_ARCHIVE_MEDIA_TYPES.items():
        if asset_name.endswith(suffix):
            return media_type
    raise SystemExit(f"upstream archive {asset_name} is neither .tar.gz nor .zip")


def safe_archive_member(name: str, *, archive: str) -> str:
    """Путь файла архива, пригодный для поставки на любой платформе."""
    parts = name.split("/")
    if (
        not name
        or "\\" in name
        or name.startswith("/")
        or any(part in ("", ".", "..") for part in parts)
        or re.match(r"^[A-Za-z]:", name)
    ):
        raise SystemExit(f"upstream archive {archive} has unsafe member path: {name!r}")
    return name


def read_upstream_archive(path: Path, *, asset_name: str, binary: str) -> list[tuple[str, bytes, bool]]:
    """Прочитать архив издателя: только обычные файлы с безопасными путями.

    Каталоги пропускаются, ссылки, устройства, шифрование и повтор пути
    отклоняются. Признак исполняемости берётся из режима файла; в `zip` без
    режима Unix исполняемым считается только объявленный бинарь.
    """
    members: list[tuple[str, bytes, bool]] = []
    if upstream_archive_media_type(asset_name) == "application/gzip":
        with tarfile.open(path, mode="r:gz") as archive:
            for info in archive.getmembers():
                if info.isdir():
                    continue
                if not info.isreg():
                    raise SystemExit(
                        f"upstream archive {asset_name} has non-regular member {info.name!r}"
                    )
                name = safe_archive_member(info.name, archive=asset_name)
                stream = archive.extractfile(info)
                if stream is None:
                    raise SystemExit(f"upstream archive {asset_name} member {name!r} is unreadable")
                members.append((name, stream.read(), bool(info.mode & 0o111)))
    else:
        with zipfile.ZipFile(path) as archive:
            for info in archive.infolist():
                if info.is_dir():
                    continue
                # Режим Unix есть только у записей, созданных под Unix (3) или
                # macOS (19): архиватор Darwin пишет тот же режим.
                unix_mode = info.external_attr >> 16 if info.create_system in (3, 19) else 0
                if stat.S_IFMT(unix_mode) not in (0, stat.S_IFREG):
                    raise SystemExit(
                        f"upstream archive {asset_name} has non-regular member {info.filename!r}"
                    )
                if info.flag_bits & 0x1:
                    raise SystemExit(
                        f"upstream archive {asset_name} member {info.filename!r} is encrypted"
                    )
                name = safe_archive_member(info.filename, archive=asset_name)
                executable = bool(unix_mode & 0o111)
                members.append((name, archive.read(info), executable))
    names = [name for name, _, _ in members]
    duplicates = sorted({name for name in names if names.count(name) > 1})
    if duplicates:
        raise SystemExit(f"upstream archive {asset_name} repeats members {duplicates}")
    if binary not in names:
        raise SystemExit(f"upstream archive {asset_name} has no binary {binary}")
    return [
        (name, payload, executable or name == binary)
        for name, payload, executable in members
    ]


def materialize_upstream_archive(
    tool: dict,
    *,
    target: str,
    downloads_dir: Path,
    target_bin_dir: Path,
    reserved_paths: dict[str, str],
) -> tuple[Path, list[dict], float]:
    """Описать архив издателя целиком и разложить его в локальной сборке.

    Пользователь получает тот же архив по адресу издателя, а bootstrap сверяет
    каждый его файл. Поэтому описание перечисляет все файлы архива, а не только
    бинарь: иначе распаковка отказала бы на «лишних» README и лицензии.
    """
    asset = tool["assets"].get(target)
    if not asset:
        raise SystemExit(f"{tool['name']} has no asset for target {target}")
    binary = asset.get("archiveBinary")
    if not isinstance(binary, str) or not binary:
        raise SystemExit(f"{tool['name']} {target} archive is missing archiveBinary selector")
    identity = archive_identity(tool, asset, target=target)
    downloaded = downloads_dir / f"{identity[4][:16]}-{identity[3]}"
    started_at = time.monotonic()
    fetch_verified_asset(
        release_asset_url(tool, asset), downloaded, asset, tool_name=tool["name"], target=target
    )
    download_seconds = time.monotonic() - started_at
    verify_asset_size(downloaded, asset, tool_name=tool["name"], target=target)
    members = read_upstream_archive(downloaded, asset_name=asset["assetName"], binary=binary)

    runtime_files: list[dict] = []
    built_binary: Path | None = None
    for name, payload, executable in members:
        relative = f"bin/{target}/{name}"
        owner = reserved_paths.get(relative)
        if owner is not None:
            raise SystemExit(
                f"runtime destination collision at {relative}: {owner} and {tool['name']}"
            )
        reserved_paths[relative] = tool["name"]
        destination = target_bin_dir.joinpath(*name.split("/"))
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes(payload)
        set_file_mode(destination, executable=executable)
        runtime_files.append(
            runtime_file_entry(
                destination,
                relative_path=relative,
                delivered_path=name,
                executable=executable,
                artifact=artifact_name(tool),
            )
        )
        if name == binary:
            built_binary = destination
    assert built_binary is not None
    return built_binary, runtime_files, download_seconds


def assert_host(target: str, targets: dict) -> None:
    cfg = targets[target]
    system = platform.system()
    machine = platform.machine().lower()
    supported_machines = {str(item).lower() for item in cfg["hostMachines"]}
    if system != cfg["hostSystem"] or machine not in supported_machines:
        expected = f"{cfg['hostSystem']} {sorted(supported_machines)}"
        actual = f"{system} {machine}"
        raise SystemExit(f"target {target} must be built on {expected}; current runner is {actual}")


def build_cargo_workspace_binaries(
    cargo_tools: list[dict],
    *,
    repo_root: Path,
    target_dir: Path,
    target_bin_dir: Path,
    bundle_root: Path,
    target: str,
    exe: str,
    workspace_binary_owners: dict[str, set[str]],
) -> tuple[dict[str, Path], Path, float]:
    """Build runtime and package infrastructure in one locked Cargo invocation."""
    requested_pairs = [
        (tool["cargoPackage"], tool.get("cargoBin", tool["binaryName"]))
        for tool in cargo_tools
    ]
    requested_pairs.append(("unica-bootstrap", "unica-bootstrap"))
    packages = list(dict.fromkeys(package for package, _ in requested_pairs))
    selected_packages = set(packages)
    for package, binary_name in requested_pairs:
        owners = workspace_binary_owners.get(binary_name, set())
        if package not in owners:
            raise SystemExit(f"cargo package {package} does not own binary target {binary_name}")
        selected_owners = owners & selected_packages
        if selected_owners != {package}:
            raise SystemExit(
                f"cargo binary target {binary_name} is ambiguous across selected packages: "
                f"{', '.join(sorted(selected_owners))}"
            )
    binary_names = list(
        dict.fromkeys(binary_name for _, binary_name in requested_pairs)
    )

    command = ["cargo", "build", "--release", "--locked"]
    for package in packages:
        command.extend(["--package", package])
    for binary_name in binary_names:
        command.extend(["--bin", binary_name])
    command.extend(["--target-dir", str(target_dir)])

    started_at = time.monotonic()
    run(command, cwd=repo_root, env=cargo_build_environment(target))
    cargo_build_seconds = time.monotonic() - started_at

    target_bin_dir.mkdir(parents=True, exist_ok=True)
    built_paths: dict[str, Path] = {}
    for tool in cargo_tools:
        binary_name = tool.get("cargoBin", tool["binaryName"])
        produced = target_dir / "release" / f"{binary_name}{exe}"
        if not produced.exists():
            raise SystemExit(f"cargo build output not found: {produced}")
        destination = target_bin_dir / f"{tool['binaryName']}{exe}"
        shutil.copy2(produced, destination)
        built_paths[tool["name"]] = destination

    produced = target_dir / "release" / f"unica-bootstrap{exe}"
    if not produced.exists():
        raise SystemExit(f"cargo build output not found: {produced}")

    destination = bundle_root / "bootstrap" / "bin" / target / f"unica-bootstrap{exe}"
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(produced, destination)
    if not destination.name.endswith(".exe"):
        destination.chmod(destination.stat().st_mode | 0o755)
    return built_paths, destination, cargo_build_seconds


def write_build_metrics(
    path: Path,
    *,
    target: str,
    cargo_build_seconds: float,
    archive_download_seconds: float,
) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(
            {
                "schemaVersion": 1,
                "target": target,
                "cargoBuildSeconds": round(cargo_build_seconds, 3),
                "archiveDownloadSeconds": round(archive_download_seconds, 3),
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )


def delivered_binary_path(tool: dict, *, target: str, exe: str) -> str:
    """Где бинарь инструмента окажется внутри доставленного артефакта.

    Раскладку выбирает тот, кто пакует: свой архив мы кладём как хотим, чужой
    распаковываем как есть, а голый ассет ложится под именем бинаря.
    """
    strategy = tool["assetStrategy"]
    if strategy == "archive-release-asset":
        return delivered_archive_path(tool["assets"][target]["archiveBinary"])
    if strategy == "direct-release-asset":
        return f"{tool['binaryName']}{exe}"
    if strategy == "upstream-archive-release-asset":
        return tool["assets"][target]["archiveBinary"]
    if strategy == "cargo-workspace":
        return f"bin/{target}/{tool['binaryName']}{exe}"
    raise SystemExit(f"unsupported assetStrategy for {tool['name']}: {strategy}")


def tool_entry(
    *,
    target: str,
    target_triple: str,
    name: str,
    version: str,
    repository: str,
    tag: str,
    commit: str,
    license_id: str,
    binary: Path,
    relative_binary: str,
    delivered_binary: str,
    artifact: str,
) -> dict:
    return {
        "name": name,
        "version": version,
        "artifact": artifact,
        "repository": repository,
        "upstreamUrl": f"{repository}/releases/tag/{tag}",
        "sourceTag": tag,
        "sourceCommit": commit,
        "license": license_id,
        "target": target,
        "targetTriple": target_triple,
        "binaryPath": relative_binary,
        "deliveredPath": delivered_binary,
        "sha256": sha256(binary),
    }


def build_bundle_atomically(
    output_dir: Path,
    build: Callable[[Path], object],
) -> object:
    """Build outside the visible output path and publish it with one rename."""
    if output_dir.exists():
        raise SystemExit(f"bundle output already exists: {output_dir}")
    output_dir.parent.mkdir(parents=True, exist_ok=True)
    staging = Path(
        tempfile.mkdtemp(
            prefix=f".{output_dir.name}.staging-",
            dir=output_dir.parent,
        )
    )
    try:
        result = build(staging)
        os.replace(staging, output_dir)
        return result
    except BaseException:
        shutil.rmtree(staging, ignore_errors=True)
        raise


def register_artifact_asset(
    artifact_assets: dict[str, dict], name: str, entry: dict
) -> None:
    """Keep one byte identity per delivered artifact name."""
    existing = artifact_assets.setdefault(name, entry)
    if existing != entry:
        raise SystemExit(f"conflicting asset metadata for artifact {name}")


def build_locked_bundle(
    args: argparse.Namespace,
    lock: dict,
    cfg: dict,
    *,
    output_dir: Path,
) -> tuple[float, float]:
    exe = cfg["exe"]

    target_bin_dir = output_dir / "bin" / args.target
    downloads_dir = args.work_dir / args.target / "downloads"
    target_bin_dir.mkdir(parents=True, exist_ok=True)
    downloads_dir.mkdir(parents=True, exist_ok=True)

    built_paths: dict[str, Path] = {}
    cargo_tools: list[dict] = []
    direct_tools: list[dict] = []
    upstream_tools: list[dict] = []
    archive_groups: dict[ArchiveIdentity, list[dict]] = defaultdict(list)
    archive_release_identities: dict[tuple[str, str, str], tuple[str, str, int]] = {}
    reserved_paths: dict[str, str] = {}
    runtime_files: list[dict] = []
    artifact_assets: dict[str, dict] = {}
    archive_download_seconds = 0.0
    for tool in lock["tools"]:
        strategy = tool["assetStrategy"]
        if strategy in ("direct-release-asset", "cargo-workspace"):
            relative = f"bin/{args.target}/{tool['binaryName']}{exe}"
            owner = reserved_paths.get(relative)
            if owner is not None:
                raise SystemExit(
                    f"runtime destination collision at {relative}: {owner} and {tool['name']}"
                )
            reserved_paths[relative] = tool["name"]

        if strategy == "direct-release-asset":
            direct_tools.append(tool)
        elif strategy == "upstream-archive-release-asset":
            upstream_tools.append(tool)
        elif strategy == "archive-release-asset":
            asset = tool["assets"].get(args.target)
            if not asset:
                raise SystemExit(f"{tool['name']} has no asset for target {args.target}")
            identity = archive_identity(tool, asset, target=args.target)
            release_key = identity[:3]
            size = asset.get("size")
            if not isinstance(size, int) or isinstance(size, bool) or size <= 0:
                raise SystemExit(
                    f"{tool['name']} {args.target} archive is missing positive size in tools lock"
                )
            asset_identity = (identity[3], identity[4], size)
            existing = archive_release_identities.setdefault(release_key, asset_identity)
            if existing != asset_identity:
                raise SystemExit(
                    f"conflicting archive identities for release {identity[0]} {identity[1]} {args.target}"
                )
            archive_groups[identity].append(tool)
        elif strategy == "cargo-workspace":
            cargo_tools.append(tool)
        else:
            raise SystemExit(f"unsupported assetStrategy for {tool['name']}: {strategy}")

    for tool in direct_tools:
        asset = tool["assets"].get(args.target)
        if not asset:
            raise SystemExit(f"{tool['name']} has no asset for target {args.target}")
        dest = target_bin_dir / f"{tool['binaryName']}{exe}"
        url = release_asset_url(tool, asset)
        downloaded = downloads_dir / asset["assetName"]
        fetch_verified_asset(url, downloaded, asset, tool_name=tool["name"], target=args.target)
        shutil.copy2(downloaded, dest)
        set_file_mode(dest, executable=True)
        built_paths[tool["name"]] = dest
        register_artifact_asset(
            artifact_assets,
            artifact_name(tool),
            artifact_asset_entry(tool, asset, media_type="application/octet-stream"),
        )
        runtime_files.append(
            runtime_file_entry(
                dest,
                relative_path=f"bin/{args.target}/{dest.name}",
                delivered_path=dest.name,
                executable=True,
                artifact=artifact_name(tool),
            )
        )

    for tool in upstream_tools:
        asset = tool["assets"].get(args.target)
        if not asset:
            raise SystemExit(f"{tool['name']} has no asset for target {args.target}")
        register_artifact_asset(
            artifact_assets,
            artifact_name(tool),
            artifact_asset_entry(
                tool, asset, media_type=upstream_archive_media_type(asset["assetName"])
            ),
        )
        binary, upstream_files, upstream_seconds = materialize_upstream_archive(
            tool,
            target=args.target,
            downloads_dir=downloads_dir,
            target_bin_dir=target_bin_dir,
            reserved_paths=reserved_paths,
        )
        built_paths[tool["name"]] = binary
        runtime_files.extend(upstream_files)
        archive_download_seconds += upstream_seconds

    for identity in sorted(archive_groups):
        group = archive_groups[identity]
        register_artifact_asset(
            artifact_assets,
            artifact_name(group[0]),
            artifact_asset_entry(
                group[0],
                group[0]["assets"][args.target],
                media_type="application/gzip",
            ),
        )
        archive_paths, archive_files, group_download_seconds = materialize_archive_group(
            group,
            target=args.target,
            target_triple=cfg["targetTriple"],
            downloads_dir=downloads_dir,
            target_bin_dir=target_bin_dir,
            reserved_paths=reserved_paths,
        )
        built_paths.update(archive_paths)
        runtime_files.extend(archive_files)
        archive_download_seconds += group_download_seconds

    cargo_paths, _, cargo_build_seconds = build_cargo_workspace_binaries(
        cargo_tools,
        repo_root=args.repo_root.resolve(),
        target_dir=args.work_dir / args.target / "cargo-target",
        target_bin_dir=target_bin_dir,
        bundle_root=output_dir,
        target=args.target,
        exe=exe,
        workspace_binary_owners=load_cargo_workspace_binary_owners(args.repo_root.resolve()),
    )
    built_paths.update(cargo_paths)
    for tool in cargo_tools:
        path = cargo_paths[tool["name"]]
        set_file_mode(path, executable=True)
        runtime_files.append(
            runtime_file_entry(
                path,
                relative_path=f"bin/{args.target}/{path.name}",
                delivered_path=f"bin/{args.target}/{path.name}",
                executable=True,
                artifact=artifact_name(tool),
            )
        )
    tools = [
        tool_entry(
            target=args.target,
            target_triple=cfg["targetTriple"],
            name=tool["name"],
            version=tool["version"],
            repository=tool["repository"],
            tag=tool["sourceTag"],
            commit=tool["sourceCommit"],
            license_id=tool["license"],
            binary=built_paths[tool["name"]],
            relative_binary=built_paths[tool["name"]].relative_to(output_dir).as_posix(),
            delivered_binary=delivered_binary_path(tool, target=args.target, exe=exe),
            artifact=artifact_name(tool),
        )
        for tool in lock["tools"]
    ]

    (output_dir / "tools.json").write_text(
        json.dumps(
            {
                "schemaVersion": 2,
                "target": args.target,
                "targetTriple": cfg["targetTriple"],
                "lockFile": str(args.lock_file),
                "tools": tools,
                # Откуда каждый артефакт приезжает. Ядра здесь нет: его пакует
                # выпуск, а не тулчейн.
                "artifactAssets": {
                    name: artifact_assets[name] for name in sorted(artifact_assets)
                },
                "runtimeFiles": sorted(
                    runtime_files,
                    key=lambda item: item.get("path") or item["deliveredPath"],
                ),
            },
            ensure_ascii=False,
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    return cargo_build_seconds, archive_download_seconds


def build_dev_bundle(args: argparse.Namespace, lock: dict, cfg: dict) -> tuple[float, float]:
    """Publish a new local runtime without replacing files used by a running daemon."""
    plugin = args.repo_root.resolve() / "plugins/unica"
    dev_root = plugin / ".dev-tools"
    lock_digest = sha256(args.lock_file)
    if load_lock(args.lock_file) != lock:
        raise SystemExit("tools lock changed before the dev build; retry the command")
    output = dev_root / uuid.uuid4().hex
    result = build_bundle_atomically(
        output, lambda staging: build_locked_bundle(args, lock, cfg, output_dir=staging)
    )
    bundle = json.loads((output / "tools.json").read_text(encoding="utf-8"))
    if sha256(args.lock_file) != lock_digest:
        raise SystemExit("tools lock changed during the dev build; retry the command")
    for tool in bundle["tools"]:
        tool["binaryPath"] = (output.relative_to(plugin) / tool["binaryPath"]).as_posix()
    manifest = {
        "schemaVersion": 2,
        "sourceManifest": True,
        "sourceLockSha256": lock_digest,
        "targetTriple": bundle["targetTriple"],
        "tools": bundle["tools"],
    }
    temporary = dev_root / f"manifest-{output.name}.tmp"
    try:
        temporary.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
        os.replace(temporary, dev_root / "manifest.json")
    finally:
        temporary.unlink(missing_ok=True)
    print(f"Dev tools ready in {output}; restart the Unica daemon before retrying.", flush=True)
    return result


def main() -> None:
    if sys.version_info < (3, 12):
        raise SystemExit("build-unica-tools.py requires Python >= 3.12")

    parser = argparse.ArgumentParser()
    parser.add_argument("--target", required=True)
    parser.add_argument("--lock-file", type=Path)
    parser.add_argument("--repo-root", type=Path, default=Path("."))
    destination = parser.add_mutually_exclusive_group(required=True)
    destination.add_argument("--out-dir", type=Path)
    destination.add_argument("--dev", action="store_true", help="prepare checkout tools without packaging")
    parser.add_argument("--work-dir", type=Path, default=Path(".build/unica-tools"))
    parser.add_argument("--metrics-file", type=Path)
    args = parser.parse_args()
    source_lock = args.repo_root.resolve() / "plugins/unica/third-party/tools.lock.json"
    if args.lock_file is None:
        args.lock_file = source_lock
    if args.dev and args.lock_file.resolve() != source_lock:
        parser.error("--dev uses the checkout's plugins/unica/third-party/tools.lock.json")

    lock = load_lock(args.lock_file)
    targets = lock["targets"]
    if args.target not in targets:
        raise SystemExit(f"unknown target {args.target}; expected one of {', '.join(sorted(targets))}")

    assert_host(args.target, targets)
    cfg = targets[args.target]
    if args.dev:
        cargo_build_seconds, archive_download_seconds = build_dev_bundle(args, lock, cfg)
    else:
        cargo_build_seconds, archive_download_seconds = build_bundle_atomically(
            args.out_dir,
            lambda output_dir: build_locked_bundle(args, lock, cfg, output_dir=output_dir),
        )
    if args.metrics_file is not None:
        write_build_metrics(
            args.metrics_file,
            target=args.target,
            cargo_build_seconds=cargo_build_seconds,
            archive_download_seconds=archive_download_seconds,
        )


if __name__ == "__main__":
    main()
