"""Шаг в фоне: ожидание несёт исход и вывод команды, пропущенный старт — отказ."""
from __future__ import annotations

import io
from pathlib import Path
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts/ci"))
import background_step as background  # noqa: E402


class BackgroundStepTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.state = Path(temporary.name) / "state"
        self.cwd = Path(temporary.name)

    def start_tracked(self, name, script):
        popen = background.subprocess.Popen

        def launch(*args, **kwargs):
            process = popen(*args, **kwargs)
            # После публикации .exit Bash ещё может держать каталог. Очистки
            # идут в обратном порядке, поэтому сначала дожидаемся оболочки.
            self.addCleanup(process.wait, timeout=30)
            return process

        with redirect_stdout(io.StringIO()), patch.object(background.subprocess, "Popen", launch):
            background.start(name, [background.shell_path("bash"), "-c", script], state=self.state, cwd=self.cwd)

    def run_and_wait(self, name, script):
        self.start_tracked(name, script)
        stdout = io.StringIO()
        with redirect_stdout(stdout):
            code = background.wait(name, state=self.state, timeout=30, interval=0.05)
        return code, stdout.getvalue()

    def test_wait_returns_the_command_exit_code_and_its_output(self):
        self.assertEqual(self.run_and_wait("green", "echo linted; exit 0"), (0, "linted\n"))
        code, output = self.run_and_wait("red", "echo warning >&2; exit 101")
        self.assertEqual(code, 101)
        self.assertIn("warning", output)

    def test_start_returns_before_the_command_finishes(self):
        self.start_tracked("slow", "sleep 2; exit 3")
        self.assertFalse(background.paths("slow", self.state)[2].exists())
        with redirect_stdout(io.StringIO()):
            self.assertEqual(background.wait("slow", state=self.state, timeout=30, interval=0.05), 3)

    def test_a_missing_start_or_an_unfinished_command_is_a_failure(self):
        with redirect_stdout(io.StringIO()):
            self.assertEqual(background.wait("never-started", state=self.state, timeout=1, interval=0.05), 1)

        # Оболочка ещё может держать каталог после публикации .exit.
        popen = background.subprocess.Popen

        def start_tracked(*args, **kwargs):
            process = popen(*args, **kwargs)
            self.addCleanup(process.wait, timeout=30)
            return process

        script = "for i in {1..100}; do test -f release && exit 0; sleep 0.05; done; exit 2"
        with redirect_stdout(io.StringIO()), patch.object(background.subprocess, "Popen", start_tracked):
            background.start("hang", [background.shell_path("bash"), "-c", script], state=self.state, cwd=self.cwd)

        output = io.StringIO()
        try:
            with redirect_stdout(output):
                self.assertEqual(background.wait("hang", state=self.state, timeout=0.2, interval=0.05), 1)
            self.assertIn("hang: background command did not finish in", output.getvalue())
        finally:
            (self.cwd / "release").touch()
        with redirect_stdout(io.StringIO()):
            self.assertEqual(background.wait("hang", state=self.state, timeout=30, interval=0.05), 0)

    def test_a_restart_forgets_the_previous_outcome(self):
        self.assertEqual(self.run_and_wait("again", "exit 0")[0], 0)
        self.assertEqual(self.run_and_wait("again", "exit 7")[0], 7)


if __name__ == "__main__":
    unittest.main()
