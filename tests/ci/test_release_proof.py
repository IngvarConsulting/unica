from __future__ import annotations

import importlib.util
import inspect
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[2]
BASELINE_PATH = REPO_ROOT / "tests" / "fixtures" / "migration" / "v0.12.3-baseline.json"
SURFACE_LEDGER = REPO_ROOT / "docs" / "tool-surface.md"
SCRIPT = REPO_ROOT / "scripts" / "ci" / "release-proof.py"


def load_module():
    module_path = SCRIPT
    spec = importlib.util.spec_from_file_location("release_proof", module_path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"failed to load {module_path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class ReleaseProofTests(unittest.TestCase):
    def setUp(self) -> None:
        self.module = load_module()
        self.baseline = json.loads(BASELINE_PATH.read_text(encoding="utf-8"))
        self.tempdir = tempfile.TemporaryDirectory()
        self.package_dir = Path(self.tempdir.name) / "marketplace"
        plugin_dir = self.package_dir / "plugins" / "unica"
        for host in (".codex-plugin", ".claude-plugin", ".zcode-plugin"):
            manifest_dir = plugin_dir / host
            manifest_dir.mkdir(parents=True, exist_ok=True)
            (manifest_dir / "plugin.json").write_text(
                json.dumps({"name": "unica", "version": "0.12.0"}),
                encoding="utf-8",
            )
        (plugin_dir / "runtime-manifest.json").write_text(
            json.dumps({"schemaVersion": 1, "tools": []}),
            encoding="utf-8",
        )
        self.asset_dir = Path(self.tempdir.name) / "asset-verification"
        self.asset_dir.mkdir()
        self.native_names = {
            "unica.view",
            "unica.apply",
            "unica.resolve",
            "unica.search",
            "unica.check",
            "unica.diff",
            "unica.run",
            "unica.docs",
            "unica.dependencies.install",
        }
        self.compatibility_names = self.native_names | {
            "unica.task.get",
            "unica.task.result",
            "unica.task.cancel",
        }

    def wire(self, profile: str, target: str, names: set[str]) -> dict:
        return {
            "schemaVersion": 1,
            "profile": profile,
            "target": target,
            "protocolVersion": "2026-07-28" if profile != "compatibility" else "2025-06-18",
            "serverProtocolVersion": "2026-07-28" if profile != "compatibility" else "2025-06-18",
            "serverInfo": (
                None
                if profile != "compatibility"
                else {"name": "unica", "version": "0.12.0"}
            ),
            "tasksCapability": "on" if profile == "native" else "off",
            "toolCount": len(names),
            "toolNames": sorted(names),
        }

    def tearDown(self) -> None:
        self.tempdir.cleanup()

    def wire_sets(self) -> tuple[dict[str, dict], dict[str, dict]]:
        return (
            {
                target: self.wire("native", target, self.native_names)
                for target in self.module.TARGETS
            },
            {
                target: self.wire("compatibility", target, self.compatibility_names)
                for target in self.module.TARGETS
            },
        )

    def assessment(self, *, lifecycle: dict[str, dict] | None = None) -> dict:
        return {
            "schemaVersion": 1,
            "unicaVersion": "0.12.0",
            "releaseTag": "v0.12.0",
            "summary": {"status": "passed"},
            "scenarios": [{"id": "mcp-tools-list", "status": "passed"}],
            "lifecycle": lifecycle or {
                name: {
                    "status": "deferred",
                    "supported": False,
                    "evidence": [f"dry:{name}"],
                }
                for name in self.module.LIFECYCLE_SCENARIOS
            },
        }

    def package(self, **overrides: object) -> dict:
        version = str(overrides.get("pluginVersion", "0.12.0"))
        for host in (".codex-plugin", ".claude-plugin", ".zcode-plugin"):
            (self.package_dir / "plugins" / "unica" / host / "plugin.json").write_text(
                json.dumps({"name": "unica", "version": version}),
                encoding="utf-8",
            )
        (self.package_dir / "plugins/unica/package.json").write_text(
            json.dumps({"name": "@ingvarconsulting/unica", "version": version}), encoding="utf-8"
        )
        package = {
            "schemaVersion": 1,
            "packageHashFormat": "sha256-u64be-path-mode-content-v2",
            "pluginVersion": version,
            "sourceCommit": "a" * 40,
            "packageSha256": self.module.tree_sha256(self.package_dir),
            "runtimeManifestSha256": self.module.file_sha256(
                self.package_dir / "plugins" / "unica" / "runtime-manifest.json"
            ),
        }
        package.update(overrides)
        return package

    def asset_reports(
        self, *, source: str = "local-build", version: str = "0.12.0"
    ) -> None:
        for target in self.module.TARGETS:
            (self.asset_dir / f"asset-verification-{target}.json").write_text(
                json.dumps(
                    {
                        "schemaVersion": 1,
                        "status": "passed",
                        "source": source,
                        "pluginVersion": version,
                        "targets": [target],
                        "checks": {
                            "artifactSet": True,
                            "archiveChecksum": True,
                            "memberChecksums": True,
                            "memberMetadata": True,
                        },
                    }
                ),
                encoding="utf-8",
            )

    def evaluate(self, **overrides: object) -> dict:
        native_wires, compatibility_wires = self.wire_sets()
        package = overrides.get("package")
        if package is None:
            package = self.package()
        if not any(self.asset_dir.glob("asset-verification-*.json")):
            self.asset_reports(version=package["pluginVersion"])
        values = {
            "native_wires": native_wires,
            "direct_wires": {
                t: self.wire("direct", t, self.compatibility_names) for t in self.module.TARGETS
            },
            "compatibility_wires": compatibility_wires,
            "baseline": self.baseline,
            "assessment": self.assessment(),
            "package": package,
            "package_dir": self.package_dir,
            "asset_verification_dir": self.asset_dir,
            "source_commit": "a" * 40,
            "release_tag": "v0.12.0",
            "surface_ledger": SURFACE_LEDGER,
        }
        values.update(overrides)
        return self.module.evaluate_proof(**values)

    def test_dry_proof_accepts_exact_profiles_and_records_all_lifecycle_outcomes(self) -> None:
        report = self.evaluate()

        self.assertEqual(report["status"], "passed")
        self.assertEqual(report["surfaces"]["native"]["toolCount"], len(self.native_names))
        self.assertEqual(report["surfaces"]["direct"]["toolCount"], len(self.compatibility_names))
        self.assertEqual(report["surfaces"]["compatibility"]["toolCount"], len(self.compatibility_names))
        self.assertEqual(report["legacyBaseline"]["overlap"], [])
        self.assertEqual(
            set(report["lifecycle"]),
            {
                "fresh_install",
                "upgrade",
                "offline_prefetch",
                "restart",
                "rollback",
            },
        )
        self.assertTrue(all(item["status"] == "deferred" for item in report["lifecycle"].values()))
        # Отчёт утверждает только наблюдённое. «Нет бампа, тега, публикации»
        # наблюдением не является — это устройство джобы, и приколочено оно в
        # test_unica_workflow, а не литералом в JSON.
        self.assertNotIn("guards", report)
        self.assertNotIn("guards", self.module.render_summary(report))

    def test_direct_profile_requires_modern_without_tasks_and_all_observers(self) -> None:
        for change, error in [
            ({"tasksCapability": "on"}, "with Tasks off"),
            ({"protocolVersion": "2025-06-18", "serverProtocolVersion": "2025-06-18"}, "2026-07-28"),
            ({"toolNames": sorted(self.native_names), "toolCount": len(self.native_names)}, "missing"),
        ]:
            wires = {t: self.wire("direct", t, self.compatibility_names) for t in self.module.TARGETS}
            wires["win-x64"].update(change)
            with self.subTest(change=change), self.assertRaisesRegex(self.module.ProofError, error):
                self.evaluate(direct_wires=wires)

    def test_proof_holds_no_copy_of_the_surface(self) -> None:
        # Поверхность нормирует arch/rules/mcp/mcp-tool-profiles.md, а показывает
        # порождаемая ведомость docs/tool-surface.md. Proof читает её, а не
        # держит четвёртую копию имён.
        self.assertFalse(hasattr(self.module, "NATIVE_TOOLS"))
        self.assertFalse(hasattr(self.module, "COMPATIBILITY_TOOLS"))
        self.assertEqual(
            set(self.module.read_surface_ledger(SURFACE_LEDGER)), self.compatibility_names
        )

    def test_proof_names_both_places_when_wire_drifts_from_the_ledger(self) -> None:
        drifted = Path(self.tempdir.name) / "tool-surface.md"
        drifted.write_text(
            SURFACE_LEDGER.read_text(encoding="utf-8").replace("### `unica.docs`", "### `unica.help`"),
            encoding="utf-8",
        )

        with self.assertRaises(self.module.ProofError) as caught:
            self.evaluate(surface_ledger=drifted)

        message = str(caught.exception)
        self.assertIn(str(drifted), message)
        self.assertIn("native wire surface", message)
        self.assertIn("missing: unica.help", message)
        self.assertIn("unexpected: unica.docs", message)

    def test_native_direct_first_proof_accepts_absent_server_info(self) -> None:
        native_wires, compatibility_wires = self.wire_sets()
        for evidence in native_wires.values():
            evidence["serverInfo"] = None

        report = self.evaluate(
            native_wires=native_wires,
            compatibility_wires=compatibility_wires,
        )

        self.assertEqual(report["status"], "passed")

    def test_proof_rejects_any_v0123_tool_name_outside_the_exact_rc_surface(self) -> None:
        legacy_name = self.baseline["wire"]["toolNames"][0]
        self.native_names.add(legacy_name)

        with self.assertRaisesRegex(
            self.module.ProofError,
            f"native wire surface of .* differs from .*tool-surface\\.md.*unexpected: .*{legacy_name}",
        ):
            self.evaluate()

    def test_proof_rejects_non_string_legacy_tool_names(self) -> None:
        baseline = json.loads(json.dumps(self.baseline))
        baseline["wire"]["toolNames"][0] = None

        with self.assertRaisesRegex(self.module.ProofError, "74 unique tool names"):
            self.evaluate(baseline=baseline)

    def test_proof_pins_the_canonical_v0123_baseline_content(self) -> None:
        baseline = json.loads(json.dumps(self.baseline))
        baseline["wire"]["toolNames"][0] = "attacker.replacement"

        with self.assertRaisesRegex(self.module.ProofError, "canonical"):
            self.evaluate(baseline=baseline)

    def test_proof_rejects_wrong_negotiated_protocol(self) -> None:
        native_wires, compatibility_wires = self.wire_sets()
        compatibility_wires["linux-x64"]["serverProtocolVersion"] = "1999-01-01"

        with self.assertRaisesRegex(self.module.ProofError, "negotiated protocol"):
            self.evaluate(
                native_wires=native_wires,
                compatibility_wires=compatibility_wires,
            )

    def test_proof_rejects_a_missing_zcode_manifest_even_with_matching_hashes(self) -> None:
        package = self.package()
        (self.package_dir / "plugins/unica/.zcode-plugin/plugin.json").unlink()
        package["packageSha256"] = self.module.tree_sha256(self.package_dir)
        with self.assertRaisesRegex(self.module.ProofError, r"\.zcode-plugin"):
            self.evaluate(package=package)

    def test_proof_rejects_a_different_zcode_version_even_with_matching_hashes(self) -> None:
        package = self.package()
        (self.package_dir / "plugins/unica/.zcode-plugin/plugin.json").write_text(
            json.dumps({"name": "unica", "version": "0.0.1"}), encoding="utf-8"
        )
        package["packageSha256"] = self.module.tree_sha256(self.package_dir)
        with self.assertRaisesRegex(self.module.ProofError, "host manifest versions"):
            self.evaluate(package=package)

    def test_proof_rejects_hashes_not_matching_downloaded_package(self) -> None:
        with self.assertRaisesRegex(self.module.ProofError, "packageSha256 does not match"):
            self.evaluate(package=self.package(packageSha256="b" * 64))

    def test_tree_hash_frames_path_and_content_boundaries(self) -> None:
        root = Path(self.tempdir.name)
        first = root / "first-tree"
        second = root / "second-tree"
        first.mkdir()
        second.mkdir()
        (first / "a").write_bytes(b"x\0y")
        (first / "z").write_bytes(b"w")
        (second / "a").write_bytes(b"x\0yz\0w")

        first_digest = self.module.tree_sha256(first)
        self.assertEqual(
            first_digest,
            "b849d8517c4382efe5ab53dbed90a249ae953f7695a806b260aa3c9d07782a34",
        )
        self.assertNotEqual(first_digest, self.module.tree_sha256(second))

    def test_tree_hash_frames_the_executable_bit(self) -> None:
        # Пакет несёт исполняемый bootstrap; потеря бита исполнения при
        # переупаковке или в транспорте — настоящая поломка, и идентичность
        # пакета обязана её видеть.
        root = Path(self.tempdir.name)
        plain = root / "plain-tree"
        executable = root / "executable-tree"
        for tree in (plain, executable):
            tree.mkdir()
            (tree / "bin").write_bytes(b"#!/bin/sh\n")
        (executable / "bin").chmod(0o755)
        (plain / "bin").chmod(0o644)

        self.assertNotEqual(self.module.tree_sha256(plain), self.module.tree_sha256(executable))

    def test_tree_hash_rejects_symlinks_instead_of_dereferencing_them(self) -> None:
        root = Path(self.tempdir.name) / "linked-tree"
        root.mkdir()
        (root / "real").write_bytes(b"payload")
        try:
            (root / "alias").symlink_to("real")
        except OSError as error:
            if getattr(error, "winerror", None) != 1314:
                raise
            self.skipTest("host capability symlink: missing Windows privilege (WinError 1314)")

        with self.assertRaisesRegex(self.module.ProofError, "symlink"):
            self.module.tree_sha256(root)

    def test_proof_requires_the_framed_package_hash_format(self) -> None:
        for value in (None, "sha256-path-nul-content-v0", "sha256-u64be-path-content-v1"):
            package = self.package()
            if value is None:
                del package["packageHashFormat"]
            else:
                package["packageHashFormat"] = value
            with self.subTest(value=value):
                with self.assertRaisesRegex(self.module.ProofError, "packageHashFormat"):
                    self.evaluate(package=package)

    def test_proof_requires_assessment_release_tag_to_match_candidate(self) -> None:
        for value in (None, "646/merge"):
            assessment = self.assessment()
            if value is None:
                del assessment["releaseTag"]
            else:
                assessment["releaseTag"] = value
            with self.subTest(value=value):
                with self.assertRaisesRegex(self.module.ProofError, "assessment releaseTag"):
                    self.evaluate(assessment=assessment)

    def test_proof_requires_assessment_unica_version_to_match_candidate(self) -> None:
        for value in (None, "unknown"):
            assessment = self.assessment()
            if value is None:
                del assessment["unicaVersion"]
            else:
                assessment["unicaVersion"] = value
            with self.subTest(value=value):
                with self.assertRaisesRegex(self.module.ProofError, "assessment unicaVersion"):
                    self.evaluate(assessment=assessment)

    def test_proof_requires_all_target_wire_profiles(self) -> None:
        native_wires, compatibility_wires = self.wire_sets()
        del native_wires["win-x64"]

        with self.assertRaisesRegex(self.module.ProofError, "all targets"):
            self.evaluate(
                native_wires=native_wires,
                compatibility_wires=compatibility_wires,
            )

    def test_proof_rejects_wire_evidence_copied_from_another_target(self) -> None:
        native_wires, compatibility_wires = self.wire_sets()
        native_wires["linux-x64"]["target"] = "darwin-arm64"

        with self.assertRaisesRegex(self.module.ProofError, "wrong target"):
            self.evaluate(
                native_wires=native_wires,
                compatibility_wires=compatibility_wires,
            )

    def test_proof_rejects_non_boolean_asset_check(self) -> None:
        self.asset_reports()
        path = self.asset_dir / "asset-verification-linux-x64.json"
        report = json.loads(path.read_text(encoding="utf-8"))
        report["checks"]["artifactSet"] = "false"
        path.write_text(json.dumps(report), encoding="utf-8")

        with self.assertRaisesRegex(self.module.ProofError, "checks are incomplete"):
            self.evaluate()

    def test_proof_rejects_asset_version_mismatch(self) -> None:
        self.asset_reports()
        path = self.asset_dir / "asset-verification-linux-x64.json"
        report = json.loads(path.read_text(encoding="utf-8"))
        report["pluginVersion"] = "0.99.0"
        path.write_text(json.dumps(report), encoding="utf-8")

        with self.assertRaisesRegex(self.module.ProofError, "pluginVersion does not match"):
            self.evaluate()

    def test_dry_proof_certifies_only_deferred_lifecycle_outcomes(self) -> None:
        # Продюсера исходов до публикации нет, значит `passed` здесь может быть
        # только подделкой или дрейфом формата — и proof его не удостоверяет.
        lifecycle = self.assessment()["lifecycle"]
        lifecycle["fresh_install"] = {
            "status": "passed",
            "supported": True,
            "evidence": ["forged:fresh_install"],
        }
        with self.assertRaisesRegex(self.module.ProofError, "fresh_install.*must be deferred"):
            self.evaluate(assessment=self.assessment(lifecycle=lifecycle))

    def test_proof_has_a_single_dry_mode_by_construction(self) -> None:
        # Сценарии жизненного цикла доказываются только на опубликованных байтах,
        # а этот proof идёт до публикации: второго режима у него нет ни в
        # сигнатуре, ни в CLI, ни в отчёте.
        self.assertNotIn("mode", inspect.signature(self.module.evaluate_proof).parameters)

        report = self.evaluate()
        self.assertNotIn("mode", report)
        self.assertNotIn("Mode:", self.module.render_summary(report))

        required = [
            "--wire-dir", "wire",
            "--baseline", "baseline.json",
            "--assessment", "assessment.json",
            "--package", "package.json",
            "--package-dir", "package",
            "--asset-verification-dir", "assets",
            "--source-commit", "a" * 40,
            "--release-tag", "v0.12.0",
            "--surface-ledger", "tool-surface.md",
            "--out-dir", "out",
        ]
        cli = subprocess.run(
            [sys.executable, str(SCRIPT), *required, "--mode", "dry"],
            cwd=self.tempdir.name,
            text=True,
            capture_output=True,
            check=False,
        )
        self.assertEqual(cli.returncode, 2, cli.stderr)
        self.assertIn("unrecognized arguments: --mode", cli.stderr)

    def test_proof_ignores_self_reported_mutation_flags(self) -> None:
        # Продюсер писал `versionBumped`/`published`/`tag` литералами, а proof
        # сверял их с теми же литералами: условие не могло стать ложным ни при
        # какой правке репозитория. Такие поля не читаются — ни как гарантия,
        # ни как отказ.
        report = self.evaluate(
            package=self.package(versionBumped=True, published=True, tag="v0.12.0")
        )
        self.assertEqual(report["status"], "passed")
        for key in ("versionBumped", "published", "tag"):
            self.assertNotIn(key, report["package"])

    def test_prerelease_is_explicitly_non_promotable(self) -> None:
        report = self.evaluate(
            release_tag="v0.13.0-rc.1",
            package=self.package(pluginVersion="0.13.0-rc.1"),
            assessment={
                **self.assessment(),
                "unicaVersion": "0.13.0-rc.1",
                "releaseTag": "v0.13.0-rc.1",
            },
        )

        self.assertEqual(
            report["promotion"],
            {
                "releaseTag": "v0.13.0-rc.1",
                "promote": False,
                "reason": "P0 proof is never a publication or promotion action",
            },
        )


if __name__ == "__main__":
    unittest.main()
