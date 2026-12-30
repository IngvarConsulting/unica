"""Каталог сборки скриптов: `CARGO_TARGET_DIR`, без неё — `target` workspace.

Скрипт, который сам называет `target` внутри рабочей копии, обходит каталог
сборки сессии и наполняет checkout. Страж держит это в одном месте:
`scripts/ci/cargo_target.py`.
"""
from __future__ import annotations

import importlib.util
import os
import re
import subprocess
import sys
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("cargo_target", REPO_ROOT / "scripts/ci/cargo_target.py")
cargo_target = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cargo_target)

# Literal build directories inside the working copy: `root / "target"`,
# `"target/…"` and a string argument right after `--target-dir`.
LITERAL_TARGET = re.compile(r'/\s*"target(?:/[^"]*)?"|"target/|"--target-dir",\s*"')
# Where a literal is the point: the helper itself, and the report that finds
# stray `target/` directories in working copies.
ALLOWED = {"scripts/ci/cargo_target.py", "scripts/dev/prune-build-caches.py"}
# A line that names `target` on purpose says why: `mapped` (a vendored selection
# `targeted()` maps) or `extracted archive` (reuse extracts into `<root>/target`).
MARKER = "# cargo-target: "


def check_git_after_fixture() -> None:
    # Let unittest run module cleanup before asking Git what the child inherited.
    result = unittest.main(module=None, exit=False).result
    if not result.wasSuccessful() or result.testsRun != 1 or result.skipped:
        sys.exit(1)
    value = subprocess.check_output(["git", "config", "--get", "demo.empty"])
    if value != b"\n":
        sys.exit(f"Expected an empty Git setting, got {value!r}")


class CargoTargetTests(unittest.TestCase):
    def test_build_directory_fixtures_preserve_empty_git_settings(self):
        # On Windows, os.environ can retain an empty value that child processes lose.
        env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_CONFIG_")}
        env.update(
            GIT_CONFIG_COUNT="1", GIT_CONFIG_KEY_0="demo.empty", GIT_CONFIG_VALUE_0="",
            CARGO_TARGET_DIR="outside-target",
        )
        probe = "from test_cargo_target import check_git_after_fixture; check_git_after_fixture()"
        for name in (
            "test_cargo_target.CargoTargetTests.test_the_session_variable_wins_and_its_absence_keeps_the_workspace_target",
            "test_gate_profiles.GateProfileCompositionTests.test_pr_gate_excludes_the_shared_medium_and_large_expressions",
            "test_unica_workflow.UnicaWorkflowGuardrailTests.test_rust_cache_is_shared_without_a_lint_only_writer",
        ):
            with self.subTest(test=name):
                result = subprocess.run(
                    [sys.executable, "-B", "-c", probe, name],
                    cwd=Path(__file__).parent, env=env, capture_output=True,
                )
                self.assertEqual(result.returncode, 0, result.stderr.decode(errors="replace"))

    def test_the_session_variable_wins_and_its_absence_keeps_the_workspace_target(self):
        root = Path("/repo")
        env = {}
        with mock.patch.object(cargo_target, "os", SimpleNamespace(environ=env)):
            self.assertEqual(cargo_target.cargo_target_dir(root), root / "target")
            absolute = Path("/builds/session").resolve()
            env["CARGO_TARGET_DIR"] = str(absolute)
            self.assertEqual(cargo_target.cargo_target_dir(root), absolute)
            env["CARGO_TARGET_DIR"] = "out"
            self.assertEqual(cargo_target.cargo_target_dir(root), root / "out")

    def test_scripts_take_the_build_directory_from_the_helper(self):
        offenders = []
        for path in sorted((REPO_ROOT / "scripts").rglob("*.py")):
            relative = path.relative_to(REPO_ROOT).as_posix()
            if relative in ALLOWED:
                continue
            for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
                if LITERAL_TARGET.search(line) and MARKER not in line:
                    offenders.append(f"{relative}:{number}: {line.strip()}")
        self.assertEqual(offenders, [], "build directories come from scripts/ci/cargo_target.py")

    def test_the_guard_sees_each_literal_shape(self):
        for line in ('root / "target"', 'REPO_ROOT / "target/debug/unica"', '"--target-dir", "target",',
                     'root / "target/nextest" / profile'):
            with self.subTest(line=line):
                self.assertTrue(LITERAL_TARGET.search(line))
        for line in ('manifest["target"]', '"--target-dir", str(cargo_target_dir(root))', 'metadata.get("target")'):
            with self.subTest(line=line):
                self.assertFalse(LITERAL_TARGET.search(line))


if __name__ == "__main__":
    unittest.main()
