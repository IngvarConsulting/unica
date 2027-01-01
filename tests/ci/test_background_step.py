"""Шаг в фоне: ожидание несёт исход и вывод команды, пропущенный старт — отказ."""
from __future__ import annotations

import io
import os
from pathlib import Path
import signal
import sys
import tempfile
import time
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
            background.start(name, ["bash", "-c", script], state=self.state, cwd=self.cwd)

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
            background.start("hang", ["bash", "-c", script], state=self.state, cwd=self.cwd)

        output = io.StringIO()
        try:
            with redirect_stdout(output):
                self.assertEqual(background.wait("hang", state=self.state, timeout=0.2, interval=0.05), 1)
            self.assertIn("hang: background command did not finish in", output.getvalue())
        finally:
            (self.cwd / "release").touch()
        with redirect_stdout(io.StringIO()):
            self.assertEqual(background.wait("hang", state=self.state, timeout=30, interval=0.05), 0)

    @unittest.skipIf(os.name == "nt", "фон и сигналы POSIX нужны только Linux-раннеру")
    def test_a_killed_wrapper_fails_at_once_instead_of_waiting_out_the_timeout(self):
        with redirect_stdout(io.StringIO()):
            background.start("killed", ["bash", "-c", "echo working; sleep 30"], state=self.state, cwd=self.cwd)
        log = background.paths("killed", self.state)[1]
        limit = time.monotonic() + 10
        while time.monotonic() < limit and not (log.is_file() and log.read_text(encoding="utf-8")):
            time.sleep(0.02)
        os.killpg(background.recorded_pid("killed", self.state), signal.SIGKILL)
        stdout, began = io.StringIO(), time.monotonic()
        with redirect_stdout(stdout):
            self.assertEqual(background.wait("killed", state=self.state, timeout=20, interval=0.05), 1)
        self.assertLess(time.monotonic() - began, 10)
        self.assertIn("was killed before it reported its exit code", stdout.getvalue())
        self.assertIn("working", stdout.getvalue())

    @unittest.skipIf(os.name == "nt", "фон и сигналы POSIX нужны только Linux-раннеру")
    def test_a_timeout_stops_the_command_and_its_children(self):
        with redirect_stdout(io.StringIO()):
            background.start("hang", ["bash", "-c", "sleep 31 & echo $! > child; wait"], state=self.state, cwd=self.cwd)
            limit = time.monotonic() + 10
            while time.monotonic() < limit and not ((self.cwd / "child").is_file() and (self.cwd / "child").read_text().strip()):
                time.sleep(0.02)
            child = int((self.cwd / "child").read_text())
            self.assertTrue(background.alive(child))
            self.assertEqual(background.wait("hang", state=self.state, timeout=0.1, interval=0.05,
                                             sleep=lambda seconds: time.sleep(min(seconds, 0.2))), 1)
        limit = time.monotonic() + 10
        while time.monotonic() < limit and background.alive(child):
            time.sleep(0.02)
        self.assertFalse(background.alive(child))
        self.assertFalse(background.alive(background.recorded_pid("hang", self.state)))

    def test_a_code_written_just_before_the_wrapper_exits_is_not_a_death(self):
        with redirect_stdout(io.StringIO()):
            background.start("late", ["bash", "-c", "exit 0"], state=self.state, cwd=self.cwd)
        exit_file = background.paths("late", self.state)[2]
        limit = time.monotonic() + 10
        while time.monotonic() < limit and not exit_file.is_file():
            time.sleep(0.02)
        code = exit_file.read_text(encoding="utf-8")
        exit_file.unlink()

        def dead_after_reporting(pid):
            exit_file.write_text(code, encoding="utf-8")
            return False

        original, background.alive = background.alive, dead_after_reporting
        self.addCleanup(setattr, background, "alive", original)
        with redirect_stdout(io.StringIO()):
            self.assertEqual(background.wait("late", state=self.state, timeout=5, interval=0.05), 0)

    def test_a_restart_forgets_the_previous_outcome(self):
        self.assertEqual(self.run_and_wait("again", "exit 0")[0], 0)
        self.assertEqual(self.run_and_wait("again", "exit 7")[0], 7)


if __name__ == "__main__":
    unittest.main()
