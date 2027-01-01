"""Чтение API GitHub: проходящий сбой повторяется, ответ и постоянный отказ — нет."""

from __future__ import annotations

from contextlib import redirect_stderr
import importlib.util
import io
import json
from pathlib import Path
import subprocess
import sys
import unittest
from unittest import mock

SCRIPTS = Path(__file__).resolve().parents[2] / "scripts" / "ci"
sys.path.insert(0, str(SCRIPTS))
import github_api  # noqa: E402


def load(name: str):
    spec = importlib.util.spec_from_file_location(f"{name.replace('-', '_')}_api", SCRIPTS / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


BAD_GATEWAY = "gh: Bad Gateway (HTTP 502)"


class GithubApiTests(unittest.TestCase):
    def setUp(self) -> None:
        self.pauses: list[float] = []
        self.commands: list[list[str]] = []
        sleep = mock.patch.object(github_api.time, "sleep", side_effect=self.pauses.append)
        sleep.start()
        self.addCleanup(sleep.stop)

    def answers(self, *answers: str | dict | list):
        """Ответы `gh` по порядку: строка — отказ с этим stderr, остальное — JSON."""
        queue = list(answers)

        def run(command, **options):
            self.commands.append(command)
            answer = queue.pop(0)
            failed = isinstance(answer, str)
            completed = subprocess.CompletedProcess(command, int(failed), stdout="" if failed else json.dumps(answer),
                                                    stderr=answer if failed else "")
            if failed and options.get("check"):
                completed.check_returncode()
            return completed

        patched = mock.patch.object(github_api.subprocess, "run", side_effect=run)
        patched.start()
        self.addCleanup(patched.stop)
        quiet = redirect_stderr(io.StringIO())
        quiet.__enter__()
        self.addCleanup(quiet.__exit__, None, None, None)

    def test_a_passing_failure_is_repeated_until_the_answer(self) -> None:
        for stderr in (BAD_GATEWAY, "gh: HTTP 503", "gh: Too Many Requests (HTTP 429)", "error connecting to api.github.com",
                       'Get "https://api.github.com/x": read tcp 1.1.1.1:1->2.2.2.2:443: read: connection reset by peer',
                       'Get "https://api.github.com/x": net/http: TLS handshake timeout', 'Get "https://api.github.com/x": EOF'):
            with self.subTest(stderr=stderr):
                self.pauses.clear()
                self.answers(stderr, stderr, {"ok": True})
                self.assertEqual(github_api.read(["api", "x"]).returncode, 0)
                self.assertEqual(self.pauses, [2.0, 5.0])

    def test_an_answer_is_never_repeated(self) -> None:
        for stderr in ("gh: Not Found (HTTP 404)", "gh: Resource not accessible by integration (HTTP 403)",
                       "gh: Validation Failed (HTTP 422)", "gh: To use GitHub CLI in a GitHub Actions workflow, set the GH_TOKEN"):
            with self.subTest(stderr=stderr):
                self.answers(stderr)
                self.assertEqual(github_api.read(["api", "x"]).stderr, stderr)
        self.assertEqual(self.pauses, [])

    def test_a_lasting_outage_stays_a_failure(self) -> None:
        self.answers(*[BAD_GATEWAY] * 4)
        completed = github_api.read(["api", "x"])
        self.assertEqual((completed.returncode, completed.stderr), (1, BAD_GATEWAY))
        self.assertEqual(self.pauses, list(github_api.PAUSES))

    def test_the_gates_survive_one_bad_answer(self) -> None:
        baseline, marks, status, alpha = (load(name) for name in ("rust_inventory_baseline", "open_marks", "site-status", "release-alpha"))
        for name, read, answer, expected in (
            ("инвентарь", lambda: json.loads(baseline.gh("api", "repos/o/r/pulls/1")), {"n": 1}, {"n": 1}),
            ("пометки", lambda: marks.issue_state("o/r", 7), {"state": "open"}, marks.OPEN),
            ("сайт", lambda: status.gh("o/r", "branches"), [[{"name": "main"}]], [{"name": "main"}]),
            ("alpha", lambda: alpha.gh_api("repos/o/r/tags"), [{"name": "v1"}], [{"name": "v1"}]),
        ):
            with self.subTest(name=name):
                self.answers(BAD_GATEWAY, answer)
                self.assertEqual(read(), expected)

    def test_a_write_is_sent_once(self) -> None:
        alpha = load("release-alpha")
        self.answers(BAD_GATEWAY)
        with self.assertRaises(alpha.AlphaError):
            alpha.gh_api("repos/o/r/git/refs/tags/v1", method="DELETE")
        self.assertEqual(len(self.commands), 1)


if __name__ == "__main__":
    unittest.main()
