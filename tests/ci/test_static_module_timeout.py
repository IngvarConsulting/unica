"""Зависший модуль статических проверок: падает в срок и показывает, где стоит."""

from __future__ import annotations

from contextlib import redirect_stdout
import importlib.util
import io
from pathlib import Path
import shutil
import sys
import tempfile
import time
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("run_static_tests_timeout", ROOT / "scripts" / "ci" / "run-static-tests.py")
assert SPEC is not None and SPEC.loader is not None
static = importlib.util.module_from_spec(SPEC)
sys.modules["run_static_tests_timeout"] = static
SPEC.loader.exec_module(static)


class HangingModuleTests(unittest.TestCase):
    def test_a_hung_module_fails_in_time_and_shows_where_it_stands(self) -> None:
        """Настоящий рабочий процесс на модуле, который ждёт процесс, унаследовавший его вывод."""
        name = "tests.ci.test_zz_hung"
        module = ("import subprocess, sys, unittest\n\n\n"
                  "class Hung(unittest.TestCase):\n"
                  "    def test_waits(self):\n"
                  "        print('перед зависанием')\n"
                  "        subprocess.run([sys.executable, '-c', 'import time; time.sleep(20)'])\n")
        # Процесс, переживший модуль, на Windows держит эту папку открытой до своего конца.
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as directory:
            root = Path(directory)
            (root / "scripts/ci").mkdir(parents=True)
            for script in (ROOT / "scripts/ci").glob("*.py"):
                shutil.copy(script, root / "scripts/ci" / script.name)
            (root / "tests/ci").mkdir(parents=True)
            (root / "tests/dev").mkdir()
            (root / "tests/ci/test_zz_hung.py").write_text(module, encoding="utf-8")
            started = time.monotonic()
            with mock.patch.object(static, "ROOT", root), mock.patch.object(static, "MODULE_TIMEOUT", 2.0), \
                    mock.patch.object(static, "NOTICE_SECONDS", 0.5), \
                    mock.patch.object(static, "__file__", str(root / "scripts/ci/run-static-tests.py")), \
                    mock.patch.object(static, "modules", return_value=[name]), redirect_stdout(io.StringIO()) as printed:
                self.assertEqual(static.main([]), 1)
        self.assertLess(time.monotonic() - started, 15)
        text = printed.getvalue()
        self.assertIn(f"{name}: идёт уже ", text)
        self.assertIn("перед зависанием", text)
        self.assertRegex(text, r"test_zz_hung\.py\", line 7 in test_waits")
        self.assertIn(f"::error::{name}: тесты не проходят", text)

    def test_the_pull_request_limit_fits_into_the_wait_and_the_queue_has_none(self) -> None:
        commands = []

        class Finished:
            def __init__(self, command, **options) -> None:
                commands.append(command)

            def wait(self, timeout=None) -> int:
                return 0

        with mock.patch.object(static.subprocess, "Popen", Finished):
            static.worker("tests.ci.test_x")
            static.worker("tests.ci.test_x", queue=True)
        self.assertEqual(commands[0][-2:], ["--timeout", str(static.MODULE_TIMEOUT)])
        self.assertNotIn("--timeout", commands[1])
        self.assertLess(static.MODULE_BUDGET * 10, static.MODULE_TIMEOUT)
        self.assertLessEqual(static.MODULE_TIMEOUT * 2, 900)  # ожидание шага `static-python`


if __name__ == "__main__":
    unittest.main()
