from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import stat
import tarfile
import tempfile
import unittest
from pathlib import Path

if __package__:
    from .symlink_fixture import symlink_or_skip
else:
    from symlink_fixture import symlink_or_skip


REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPT = REPO_ROOT / "scripts" / "ci" / "package-unica-runtime.py"


def load_module():
    spec = importlib.util.spec_from_file_location("package_unica_runtime", SCRIPT)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"failed to load {SCRIPT}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def make_bundle(root: Path) -> Path:
    bundle = root / "bundle"
    bin_dir = bundle / "bin" / "linux-x64"
    bin_dir.mkdir(parents=True)
    unica = bin_dir / "unica"
    analyzer = bin_dir / "bsl-analyzer"
    archive_server = bin_dir / "tool-server"
    archive_index = bin_dir / "tool-index"
    shared_library = bin_dir / "libpython3.12.so.1.0"
    unica.write_bytes(b"unica")
    analyzer.write_bytes(b"analyzer")
    archive_server.write_bytes(b"archive-server")
    archive_index.write_bytes(b"archive-index")
    shared_library.write_bytes(b"shared-library")
    for executable in (unica, analyzer, archive_server, archive_index):
        executable.chmod(0o755)
    shared_library.chmod(0o644)
    runtime_paths = [unica, analyzer, archive_server, archive_index, shared_library]
    # tool-server и tool-index приезжают одним архивом на 69 МБ, и общая
    # библиотека принадлежит ему же: артефакт у всех трёх один.
    artifact_of = {
        unica: "unica",
        analyzer: "bsl-analyzer",
        archive_server: "tools-archive",
        archive_index: "tools-archive",
        shared_library: "tools-archive",
    }
    # Ядро мы пакуем сами и раскладку выбираем сами; чужая поставка ложится
    # так, как её издал тулчейн.
    delivered_of = {
        unica: "bin/linux-x64/unica",
        analyzer: "bsl-analyzer",
        archive_server: "payload/tool-server",
        archive_index: "payload/tool-index",
        shared_library: "payload/libpython3.12.so.1.0",
    }
    (bundle / "tools.json").write_text(
        json.dumps(
            {
                "schemaVersion": 2,
                "target": "linux-x64",
                "targetTriple": "x86_64-unknown-linux-gnu",
                "artifactAssets": {
                    "bsl-analyzer": {
                        "repository": "https://github.com/IngvarConsulting/unica-toolchain",
                        "tag": "bsl-analyzer-v0.2.55-build.1",
                        "name": "bsl-analyzer-linux-x64",
                        "mediaType": "application/octet-stream",
                        "sha256": "a" * 64,
                    },
                    "tools-archive": {
                        "repository": "https://github.com/IngvarConsulting/unica-toolchain",
                        "tag": "tools-archive-v1.33.0-build.3",
                        "name": "tools-archive-linux-x64.tar.gz",
                        "mediaType": "application/gzip",
                        "sha256": "b" * 64,
                    },
                },
                "runtimeFiles": [
                    {
                        "path": path.relative_to(bundle).as_posix(),
                        "deliveredPath": delivered_of[path],
                        "sha256": sha256(path),
                        "size": path.stat().st_size,
                        "executable": path != shared_library,
                        "artifact": artifact_of[path],
                    }
                    for path in sorted(runtime_paths)
                ],
                "tools": [
                    {
                        "name": "unica",
                        "version": "0.7.0",
                        "binaryPath": "bin/linux-x64/unica",
                        "sha256": sha256(unica),
                    },
                    {
                        "name": "bsl-analyzer",
                        "version": "0.2.55",
                        "binaryPath": "bin/linux-x64/bsl-analyzer",
                        "sha256": sha256(analyzer),
                    },
                    {
                        "name": "tool-server",
                        "version": "1.33.0",
                        "artifact": "tools-archive",
                        "binaryPath": "bin/linux-x64/tool-server",
                        "sha256": sha256(archive_server),
                    },
                    {
                        "name": "tool-index",
                        "version": "1.33.0",
                        "artifact": "tools-archive",
                        "binaryPath": "bin/linux-x64/tool-index",
                        "sha256": sha256(archive_index),
                    },
                ],
            }
        ),
        encoding="utf-8",
    )
    return bundle


class PackageUnicaRuntimeTests(unittest.TestCase):
    def test_a_delivered_artifact_without_a_tool_version_fails_closed(self) -> None:
        module = load_module()
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        bundle = make_bundle(root)
        manifest_path = bundle / "tools.json"
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        library = next(
            item
            for item in manifest["runtimeFiles"]
            if item["deliveredPath"] == "payload/libpython3.12.so.1.0"
        )
        library["artifact"] = "orphan-engine"
        manifest["artifactAssets"]["orphan-engine"] = {
            "repository": "https://github.com/IngvarConsulting/unica-toolchain",
            "tag": "orphan-v1.0.0-build.1",
            "name": "orphan-linux-x64.tar.gz",
            "mediaType": "application/gzip",
            "sha256": "c" * 64,
        }
        manifest_path.write_text(json.dumps(manifest), encoding="utf-8")

        with self.assertRaisesRegex(SystemExit, "artifact orphan-engine has no tool version"):
            module.package_runtime(bundle, root / "out")

    def test_runtime_archive_is_deterministic_and_target_only(self) -> None:
        """
        rule: INV.CI.RUNTIME-ARCHIVE-DETERMINISTIC
        rule: INV.PKG.RUNTIME-ARCHIVE-REPRODUCIBLE
        """
        module = load_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bundle = make_bundle(root)
            first = root / "first"
            second = root / "second"
            first = {path.name: path for path in module.package_runtime(bundle, first)}
            second = {path.name: path for path in module.package_runtime(bundle, second)}

            # Один архив на выпуск — ядро. Движки описаны адресом тулчейна.
            self.assertEqual(
                sorted(first),
                [
                    "bsl-analyzer-runtime-linux-x64.json",
                    "tools-archive-runtime-linux-x64.json",
                    "unica-runtime-linux-x64.json",
                    "unica-runtime-linux-x64.tar.gz",
                ],
            )
            self.assertEqual(sorted(first), sorted(second))
            for name, path in first.items():
                with self.subTest(produced=name):
                    self.assertEqual(path.read_bytes(), second[name].read_bytes())

            with tarfile.open(first["unica-runtime-linux-x64.tar.gz"], "r:gz") as archive:
                core_members = [member.name for member in archive.getmembers()]
            # Ядро несёт себя и манифест инструментов — и ничего сверх.
            self.assertEqual(
                core_members,
                ["bin/linux-x64/unica", "third-party/manifest.json"],
            )

            with tarfile.open(first["unica-runtime-linux-x64.tar.gz"], "r:gz") as archive:
                self.assertTrue(all(member.mtime == 0 for member in archive.getmembers()))

    def test_core_archive_retains_engine_delivery_identity(self) -> None:
        module = load_module()
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        bundle = make_bundle(root)
        source = json.loads((bundle / "tools.json").read_text(encoding="utf-8"))
        produced = {path.name: path for path in module.package_runtime(bundle, root / "out")}

        with tarfile.open(produced["unica-runtime-linux-x64.tar.gz"], "r:gz") as archive:
            member = archive.extractfile("third-party/manifest.json")
            self.assertIsNotNone(member)
            runtime = json.load(member)

        self.assertEqual(runtime["artifactAssets"], source["artifactAssets"])
        for artifact in ("bsl-analyzer", "tools-archive"):
            published = json.loads(
                produced[f"{artifact}-runtime-linux-x64.json"].read_text(encoding="utf-8")
            )
            self.assertEqual(
                runtime["artifactAssets"][artifact]["sha256"],
                published["asset"]["sha256"],
            )

    def test_only_the_core_is_packed_here(self) -> None:
        # Движки издаёт тулчейн, и перепубликация тех же байтов стоила 439 МБ
        # на выпуск. Сборка их распаковывает — ради сумм и замыкания, — но
        # архив собирает только для ядра.
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        bundle = make_bundle(root)
        out_dir = root / "out"

        produced = load_module().package_runtime(bundle, out_dir)

        self.assertEqual(
            [path.name for path in produced if path.suffix != ".json"],
            ["unica-runtime-linux-x64.tar.gz"],
        )
        self.assertEqual(
            sorted(path.name for path in out_dir.glob("*.tar.gz")),
            ["unica-runtime-linux-x64.tar.gz"],
        )
        # Движок описан, но не переиздан: адрес есть, архива нет.
        engine = json.loads(
            (out_dir / "tools-archive-runtime-linux-x64.json").read_text(encoding="utf-8")
        )
        self.assertEqual(engine["role"], "engine")
        self.assertEqual(engine["asset"]["name"], "tools-archive-linux-x64.tar.gz")
        self.assertEqual(engine["asset"]["sha256"], "b" * 64)
        self.assertEqual(
            engine["assetOrigin"],
            {
                "repository": "https://github.com/IngvarConsulting/unica-toolchain",
                "tag": "tools-archive-v1.33.0-build.3",
            },
        )
        self.assertEqual(
            [item["path"] for item in engine["files"]],
            [
                "payload/libpython3.12.so.1.0",
                "payload/tool-index",
                "payload/tool-server",
            ],
        )
        self.assertNotIn("entrypoint", engine)

    def test_metadata_hashes_archive_and_each_runtime_file(self) -> None:
        """rule: INV.CI.RUNTIME-METADATA-HASHES"""
        module = load_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bundle = make_bundle(root)
            produced = {p.name: p for p in module.package_runtime(bundle, root / "out")}
            archive = produced["unica-runtime-linux-x64.tar.gz"]
            metadata_path = produced["unica-runtime-linux-x64.json"]
            metadata = json.loads(metadata_path.read_text(encoding="utf-8"))

            self.assertEqual(metadata["schemaVersion"], 2)
            self.assertEqual(metadata["artifact"], "unica")
            self.assertEqual(metadata["role"], "core")
            self.assertEqual(metadata["version"], "0.7.0")
            self.assertEqual(metadata["target"], "linux-x64")
            self.assertEqual(metadata["pluginVersion"], "0.7.0")
            self.assertEqual(metadata["asset"]["name"], "unica-runtime-linux-x64.tar.gz")
            self.assertEqual(metadata["asset"]["sha256"], sha256(archive))
            self.assertEqual(metadata["entrypoint"], "bin/linux-x64/unica")
            actual = {item["path"]: item for item in metadata["files"]}
            self.assertEqual(
                actual["bin/linux-x64/unica"]["sha256"], hashlib.sha256(b"unica").hexdigest()
            )
            self.assertIn("third-party/manifest.json", actual)
            # Файлы движков сюда не попадают: их архив собирает тулчейн.
            self.assertEqual(
                sorted(actual),
                ["bin/linux-x64/unica", "third-party/manifest.json"],
            )
            with tarfile.open(archive) as packed:
                self.assertEqual(sorted(packed.getnames()), sorted(actual))
                for member in packed.getmembers():
                    self.assertTrue(member.isfile(), member.name)
                    payload = packed.extractfile(member).read()
                    self.assertEqual(
                        actual[member.name]["sha256"], hashlib.sha256(payload).hexdigest()
                    )
                    self.assertEqual(actual[member.name]["executable"], bool(member.mode & 0o111))

    def test_runtime_packager_rejects_symlinked_binary(self) -> None:
        module = load_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bundle = make_bundle(root)
            binary = bundle / "bin" / "linux-x64" / "unica"
            binary.unlink()
            symlink_or_skip(binary, binary.with_name("bsl-analyzer"))

            with self.assertRaisesRegex(SystemExit, "symlink"):
                module.package_runtime(bundle, root / "out")

    def test_runtime_packager_rejects_hard_linked_payload(self) -> None:
        module = load_module()
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        bundle = make_bundle(root)
        library = bundle / "bin" / "linux-x64" / "libpython3.12.so.1.0"
        os.link(library, root / "second-link")

        with self.assertRaisesRegex(SystemExit, "hard-linked"):
            module.package_runtime(bundle, root / "out")

    def test_runtime_packager_rejects_missing_extra_and_metadata_drift(self) -> None:
        """rule: INV.PKG.RUNTIME-TOOL-CLOSURE"""
        module = load_module()

        for label, expected_error in (
            ("missing", "missing"),
            ("extra", "unexpected"),
            ("digest", "checksum mismatch"),
            ("size", "size mismatch"),
        ):
            with self.subTest(label=label), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                bundle = make_bundle(root)
                library = bundle / "bin" / "linux-x64" / "libpython3.12.so.1.0"
                if label == "missing":
                    library.unlink()
                elif label == "extra":
                    (library.parent / "tools-archive").write_bytes(b"legacy")
                elif label == "digest":
                    library.write_bytes(b"drifted-payloa")
                else:
                    manifest_path = bundle / "tools.json"
                    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
                    declaration = next(
                        item
                        for item in manifest["runtimeFiles"]
                        if item["path"] == library.relative_to(bundle).as_posix()
                    )
                    declaration["size"] += 1
                    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")

                with self.assertRaisesRegex(SystemExit, expected_error):
                    module.package_runtime(bundle, root / "out")

    @unittest.skipIf(os.name == "nt", "Windows does not preserve POSIX execute bits")
    def test_runtime_packager_rejects_mode_drift(self) -> None:
        """rule: INV.PKG.RUNTIME-TOOL-CLOSURE"""
        module = load_module()
        for label in ("gained-executable", "lost-executable"):
            with self.subTest(label=label), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                bundle = make_bundle(root)
                if label == "gained-executable":
                    library = bundle / "bin" / "linux-x64" / "libpython3.12.so.1.0"
                    library.chmod(library.stat().st_mode | stat.S_IXUSR)
                else:
                    binary = bundle / "bin" / "linux-x64" / "unica"
                    binary.chmod(binary.stat().st_mode & ~0o111)

                with self.assertRaisesRegex(SystemExit, "mode|executable"):
                    module.package_runtime(bundle, root / "out")

    def test_a_publisher_archive_keeps_its_binary_in_its_own_directory(self) -> None:
        """Архив издателя кладёт бинарь в свой каталог внутри цели.

        Так приезжает v8-runner с 0.12.0: `bin/<цель>/v8-runner-<платформа>/v8-runner`.
        Вложенный путь внутри цели принимается, путь в чужой цели — нет.
        """
        module = load_module()
        for label, nested in (
            ("inside", "bin/linux-x64/bsl-analyzer-x86_64/bsl-analyzer"),
            ("other-target", "bin/win-x64/bsl-analyzer-x86_64/bsl-analyzer"),
        ):
            with self.subTest(label=label), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                bundle = make_bundle(root)
                manifest_path = bundle / "tools.json"
                manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
                destination = bundle / nested
                destination.parent.mkdir(parents=True)
                (bundle / "bin" / "linux-x64" / "bsl-analyzer").rename(destination)
                for item in manifest["runtimeFiles"]:
                    if item["path"] == "bin/linux-x64/bsl-analyzer":
                        item["path"] = nested
                analyzer = next(t for t in manifest["tools"] if t["name"] == "bsl-analyzer")
                analyzer["binaryPath"] = nested
                manifest_path.write_text(json.dumps(manifest), encoding="utf-8")

                if label == "inside":
                    module.package_runtime(bundle, root / "out")
                else:
                    with self.assertRaisesRegex(SystemExit, "outside"):
                        module.package_runtime(bundle, root / "out")

    def test_runtime_packager_rejects_duplicate_and_out_of_closure_tool_paths(self) -> None:
        """rule: INV.PKG.RUNTIME-TOOL-CLOSURE"""
        module = load_module()
        for label in ("duplicate", "duplicate-tool", "outside", "wrong-target"):
            with self.subTest(label=label), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                bundle = make_bundle(root)
                manifest_path = bundle / "tools.json"
                manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
                if label == "duplicate":
                    manifest["runtimeFiles"].append(dict(manifest["runtimeFiles"][0]))
                elif label == "duplicate-tool":
                    first, second = manifest["tools"][:2]
                    second["binaryPath"] = first["binaryPath"]
                    second["sha256"] = first["sha256"]
                elif label == "outside":
                    manifest["tools"][0]["binaryPath"] = "bin/linux-x64/not-declared"
                else:
                    manifest["runtimeFiles"][0]["path"] = "bin/win-x64/unica.exe"
                manifest_path.write_text(json.dumps(manifest), encoding="utf-8")

                with self.assertRaisesRegex(
                    SystemExit,
                    "duplicate|closure|declared|outside",
                ):
                    module.package_runtime(bundle, root / "out")


if __name__ == "__main__":
    unittest.main()
