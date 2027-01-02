"""Допуск к тестам и проверка `PR metadata`: шаг workflow исполняется как есть над подставным `gh`."""

from __future__ import annotations

import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import yaml

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts/ci"))
from ci_shell import shell_path  # noqa: E402

METADATA = ROOT / ".github/workflows/pr-metadata.yml"
GUARD = ROOT / ".github/workflows/issue-milestone-guard.yml"
CI = ROOT / ".github/workflows/ci.yml"
FAKE_GH = """#!/usr/bin/env bash
echo "$*" > "$FAKE_ARGS"
if [[ "$*" == *"parentNumber="* ]]; then
    [[ " $* " == *" parentNumber=2958 "* ]] || exit 1
    [[ -s "$FAKE_PARENT" ]] || exit 1
    cat "$FAKE_PARENT"
else
    cat "$FAKE_RESPONSE"
fi
"""
OWNER = "zeegin"


def events(actor):
    return {"nodes": [{"actor": {"login": actor}}] if actor else []}


def milestone(title):
    return {"id": title, "title": title}


def issue(number, title="v0.16", *, repository="unica", actor=OWNER):
    return {"number": number, "repository": {"id": repository},
            "milestone": milestone(title) if title else None, "timelineItems": events(actor)}


def response(actor=OWNER, assignees=1, issues=(), draft=False, title="v0.16", body="") -> dict:
    return {"data": {"repository": {"id": "unica", "pullRequest": {
        "isDraft": draft, "body": body,
        "milestone": milestone(title) if actor else None,
        "assignees": {"totalCount": assignees},
        "timelineItems": events(actor),
        "closingIssuesReferences": {"nodes": list(issues)},
    }}}}


def load(path: Path) -> dict:
    return yaml.safe_load(path.read_text(encoding="utf-8"))


class WorkflowShapeTests(unittest.TestCase):
    def setUp(self) -> None:
        self.metadata = load(METADATA)
        self.ci = load(CI)
        self.job = self.metadata["jobs"]["metadata"]
        self.gate = self.ci["jobs"]["admission"]
        self.tests = self.ci["jobs"]["unica-ci"]

    def test_the_required_check_has_a_stable_name_and_no_condition(self) -> None:
        self.assertEqual(self.job["name"], "PR metadata")
        self.assertNotIn("if", self.job)
        self.assertNotIn("needs", self.job)

    def test_it_runs_on_every_metadata_change_and_in_the_queue_without_the_code_of_the_pr(self) -> None:
        on = self.metadata[True]
        # Файл берётся из main: PR не может поправить его и получить зелёную проверку.
        # Кроме перезапуска по отзыву: тот прогон берёт файл из ветки PR.
        self.assertEqual(set(on), {"pull_request_target", "pull_request_review", "merge_group"})
        self.assertEqual(set(on["pull_request_review"]["types"]), {"submitted", "dismissed"})
        self.assertEqual(
            set(on["pull_request_target"]["types"]),
            {"opened", "reopened", "ready_for_review", "edited", "milestoned", "demilestoned", "assigned", "unassigned", "synchronize"},
        )
        self.assertEqual(self.metadata["permissions"], {"contents": "read", "pull-requests": "read", "issues": "read"})
        for job in (self.job, self.gate):
            self.assertFalse(any("uses" in step for step in job["steps"]))

    def test_the_gate_and_the_check_apply_one_rule(self) -> None:
        check = self.job["steps"][0]
        gate = next(step for step in self.gate["steps"] if step["id"] == "admission")
        self.assertEqual(check["run"], gate["run"])
        self.assertEqual(check["env"]["MILESTONE_OWNER"], gate["env"]["MILESTONE_OWNER"])
        self.assertEqual(check["env"]["STRICT"], "true")
        self.assertEqual(gate["env"]["STRICT"], "false")

    def test_the_gate_asks_github_whether_the_pr_is_a_draft(self) -> None:
        # Сохранённое событие прогона знает черновиковость на момент события;
        # выживший прогон и его перезапуск должны спрашивать, что истинно сейчас.
        gate = next(step for step in self.gate["steps"] if step["id"] == "admission")
        self.assertEqual(gate["if"], "${{ github.event_name == 'pull_request' }}")
        self.assertNotIn("draft", gate["if"])
        self.assertIn("isDraft", gate["run"])

    def test_tests_wait_for_the_gate_and_the_queue_is_always_admitted(self) -> None:
        self.assertEqual(self.tests["needs"], "admission")
        self.assertIn("needs.admission.outputs.admitted == 'true'", self.tests["if"])
        self.assertIn("github.event_name == 'merge_group' ||", self.gate["outputs"]["admitted"])
        self.assertEqual(self.ci["jobs"]["windows-clippy"]["if"], "github.event_name == 'merge_group'")

    def test_an_unread_previous_result_runs_the_tests_instead_of_failing_the_gate(self) -> None:
        kept = next(step for step in self.gate["steps"] if step["id"] == "kept")
        for answer, expected in (("echo success", "kept=true\n"), ("echo failure", ""), ("echo 'HTTP 502' >&2; exit 1", "")):
            with self.subTest(answer=answer), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                (root / "output").touch()
                script = f"gh() {{ ({answer}); }}\n" + kept["run"].replace("\r\n", "\n")
                completed = subprocess.run([shell_path("bash"), "-e", "-c", script], cwd=root, capture_output=True, text=True, encoding="utf-8",
                                           env={**os.environ, "GITHUB_OUTPUT": "output", "GITHUB_REPOSITORY": "o/r", "HEAD_SHA": "a"})
                self.assertEqual(completed.returncode, 0, completed.stderr)
                self.assertEqual((root / "output").read_text(encoding="utf-8"), expected)

    def test_a_milestone_on_a_green_head_keeps_the_result_and_runs_nothing(self) -> None:
        kept = next(step for step in self.gate["steps"] if step["id"] == "kept")
        self.assertIn("github.event.action == 'milestoned'", kept["if"])
        self.assertIn("steps.admission.outputs.admitted == 'true'", kept["if"])
        self.assertIn('select(.status == "completed" and .conclusion != "skipped")', kept["run"])
        self.assertEqual(self.tests["env"]["KEPT"], "${{ needs.admission.outputs.kept }}")
        for step in self.tests["steps"]:
            with self.subTest(step=step.get("name") or step.get("uses") or step.get("run")):
                self.assertIn("env.KEPT != 'true'", step["if"])


class GuardTests(unittest.TestCase):
    def setUp(self) -> None:
        self.workflow = load(GUARD)
        self.job = self.workflow["jobs"]["guard"]

    def test_it_acts_only_on_a_foreign_milestone_with_the_least_rights_and_no_code(self) -> None:
        self.assertEqual(self.workflow[True], {"issues": {"types": ["milestoned"]}})
        self.assertEqual(self.workflow["permissions"], {"issues": "write"})
        self.assertEqual(self.job["if"], "${{ github.event.sender.login != 'zeegin' }}")
        self.assertFalse(any("uses" in step for step in self.job["steps"]))

    def test_the_tests_do_not_listen_to_issue_events(self) -> None:
        self.assertNotIn("issues", load(CI)[True])
        self.assertNotIn("issues", load(METADATA)[True])

    def test_it_removes_the_milestone_and_explains(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            gh = root / "gh"
            gh.write_text('#!/usr/bin/env bash\necho "$*" >> calls.txt\n', encoding="utf-8", newline="\n")
            gh.chmod(gh.stat().st_mode | stat.S_IEXEC)
            variables = {**os.environ, "PATH": f"{root}{os.pathsep}{os.environ['PATH']}", "GITHUB_REPOSITORY": "o/r", "ISSUE_NUMBER": "5"}
            completed = subprocess.run([shell_path("bash"), "-c", self.job["steps"][0]["run"].replace("\r\n", "\n")], cwd=root, env=variables,
                                       capture_output=True, text=True, encoding="utf-8")
            self.assertEqual(completed.returncode, 0, completed.stderr)
            calls = (root / "calls.txt").read_text(encoding="utf-8").splitlines()
        self.assertEqual(calls, ["issue edit 5 --repo o/r --remove-milestone",
                                 "issue comment 5 --repo o/r --body Веху ставит владелец после чтения issue"])


@unittest.skipUnless(shutil.which("jq"), "шаг читает ответ через jq; на раннере он есть")
class CheckStepTests(unittest.TestCase):
    def run_step(self, answer: dict, *, strict=True, working="v0.16", parent=None, **env: str) -> tuple[subprocess.CompletedProcess, str, str]:
        script = load(METADATA)["jobs"]["metadata"]["steps"][0]["run"]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            gh = root / "gh"
            gh.write_text(FAKE_GH, encoding="utf-8", newline="\n")
            gh.chmod(gh.stat().st_mode | stat.S_IEXEC)
            (root / "response.json").write_text(json.dumps(answer), encoding="utf-8")
            if parent is not None:
                (root / "parent.json").write_text(json.dumps({"data": {"repository": {"issue": parent}}}), encoding="utf-8")
            variables = {
                **os.environ, "PATH": f"{root}{os.pathsep}{os.environ['PATH']}", "GITHUB_REPOSITORY": "o/r",
                "GITHUB_REF": "refs/pull/7/merge", "PR_NUMBER": "7", "MILESTONE_OWNER": OWNER,
                "STRICT": "true" if strict else "false", "GITHUB_OUTPUT": "output.txt",
                "WORKING_MILESTONE": working,
                "FAKE_PARENT": "parent.json", "FAKE_RESPONSE": "response.json", "FAKE_ARGS": "args.txt", **env,
            }
            completed = subprocess.run([shell_path("bash"), "-c", script.replace("\r\n", "\n")], cwd=root, env=variables,
                                       capture_output=True, text=True, encoding="utf-8")
            read = lambda name: (root / name).read_text(encoding="utf-8") if (root / name).exists() else ""
            return completed, read("args.txt"), read("output.txt")

    def assert_verdict(self, answer: dict, admitted: bool, *messages: str, passes: bool | None = None) -> None:
        completed, _, output = self.run_step(answer)
        self.assertIn(f"admitted={str(admitted).lower()}", output, completed.stdout + completed.stderr)
        self.assertEqual(completed.returncode == 0, admitted if passes is None else passes, completed.stdout + completed.stderr)
        for message in messages:
            self.assertIn(f"::error::{message}", completed.stdout)

    def test_a_pull_request_without_an_issue_needs_the_owners_milestone(self) -> None:
        self.assert_verdict(response(), True)
        self.assert_verdict(response(actor="agent"), False, "Веху на PR поставил agent, нужна от zeegin")
        self.assert_verdict(response(actor=None), False, "Поставьте веху: на PR без issue её ставит zeegin")

    def test_a_closing_pr_can_copy_its_approved_issues_milestone(self) -> None:
        self.assert_verdict(response(actor="agent", issues=[issue(5)]), True)
        self.assert_verdict(response(actor=None, issues=[issue(5)]), False, "Поставьте веху: скопируйте её с issue")
        self.assert_verdict(response(actor="agent", issues=[issue(5), issue(8, None)]), False,
                            "Issue #8 без вехи, PR не рассматривается")
        self.assert_verdict(response(actor="agent", issues=[issue(5, "v0.15")]), False,
                            "Веха PR должна совпадать с вехой связанной задачи этого репозитория")
        self.assert_verdict(response(actor="agent", issues=[issue(5, repository="other")]), False,
                            "Веху на PR поставил agent, нужна от zeegin")
        self.assert_verdict(response(actor="agent", issues=[issue(5, actor="agent")]), False,
                            "Веху issue #5 должен подтвердить zeegin")

    def test_intermediate_pr_inherits_the_owners_milestone_from_its_first_line(self) -> None:
        answer = response(actor="kollega", body="Refs #2958\r\n\r\nМатрица #3304", title="v0.17")
        for strict, environment in [(False, {}), (True, {"PR_NUMBER": "", "GITHUB_REF":
                "refs/heads/gh-readonly-queue/main/pr-3304-abcd"})]:
            with self.subTest(strict=strict):
                result, args, output = self.run_step(answer, parent=issue(2958, "v0.17"), working="v0.17",
                                                     strict=strict, **environment)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("parentNumber=2958", args)
                self.assertIn("admitted=true", output)

    def test_unconfirmed_wrong_or_unavailable_parent_cannot_admit_a_pr(self) -> None:
        answer = response(actor="kollega", body="Refs #2958")
        for parent in (None, issue(2958, None), issue(2958, "v0.15"), issue(2958, actor="kollega"),
                       issue(2958, repository="foreign")):
            with self.subTest(parent=parent):
                result, _, output = self.run_step(answer, parent=parent)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("admitted=false", output, result.stderr)
                if parent is None:
                    self.assertIn("Не удалось прочитать родительскую задачу Refs #2958", result.stdout)
                    self.assertNotIn("нужна от zeegin", result.stdout)

    def test_only_a_local_parent_declaration_counts_and_closing_issues_take_precedence(self) -> None:
        for body in ("Пример\nRefs #2958", "> Refs #2958", "Refs other/repo#2958", "Refs #2958 and #2"):
            _, args, output = self.run_step(response(actor="kollega", body=body), parent=issue(2958))
            self.assertNotIn("parentNumber=", args)
            self.assertIn("admitted=false", output)
        self.assert_verdict(response(actor="kollega", issues=[issue(7, "v0.15")], body="Refs #2958"), False)
        self.assert_verdict(response(actor=OWNER, body="Refs #999999"), True)

    def test_the_required_check_refuses_future_milestones_but_pr_tests_can_run(self) -> None:
        future = response(actor="agent", title="v0.17", issues=[issue(5, "v0.17")])
        self.assert_verdict(future, False, "Веха PR v0.17 выше рабочей v0.16")
        completed, _, output = self.run_step(future, strict=False, working="")
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        self.assertIn("admitted=true", output)
        self.assert_verdict(response(title="v0.17"), False, "Веха PR v0.17 выше рабочей v0.16")

    def test_a_current_pr_cannot_close_a_future_issue(self) -> None:
        self.assert_verdict(response(actor="agent", issues=[issue(5), issue(8, "v0.17")]), False,
                            "Веха issue #8 v0.17 выше рабочей v0.16")
        self.assert_verdict(response(actor="agent", issues=[issue(5), issue(8, "v0.15")]), True)

    def test_release_lines_are_compared_numerically(self) -> None:
        self.assert_verdict(response(title="v0.9"), True)
        self.assert_verdict(response(title="v1.0"), False, "Веха PR v1.0 выше рабочей v0.16")
        self.assert_verdict(response(title="prototype"), False, "У вехи PR prototype нужен формат vN.N")

    def test_an_invalid_working_milestone_blocks_merging(self) -> None:
        completed, _, _ = self.run_step(response(), working="")
        self.assertEqual(completed.returncode, 1, completed.stdout + completed.stderr)
        self.assertIn("::error::Рабочая веха должна быть задана в формате vN.N", completed.stdout)

    def test_the_queue_rejects_a_future_milestone(self) -> None:
        ref = "refs/heads/gh-readonly-queue/main/pr-7-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        completed, _, _ = self.run_step(response(title="v0.17"), GITHUB_REF=ref, PR_NUMBER="")
        self.assertEqual(completed.returncode, 1, completed.stdout + completed.stderr)
        self.assertIn("::error::Веха PR v0.17 выше рабочей v0.16", completed.stdout)

    def test_a_missing_assignee_reddens_the_check_but_does_not_stop_the_tests(self) -> None:
        self.assert_verdict(response(assignees=0), True, "Укажите ответственного", passes=False)
        completed, _, output = self.run_step(response(assignees=0), strict=False)
        self.assertEqual(completed.returncode, 0)
        self.assertIn("admitted=true", output)
        self.assertNotIn("ответственного", completed.stdout)

    def test_the_gate_never_fails_it_only_withholds_the_tests(self) -> None:
        completed, _, output = self.run_step(response(actor=None), strict=False)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn("admitted=false", output)
        self.assertIn("::notice::", completed.stdout)
        self.assertNotIn("::error::", completed.stdout)

    def test_a_draft_withholds_the_tests_without_reddening_the_check(self) -> None:
        for strict in (False, True):
            with self.subTest(strict=strict):
                completed, _, output = self.run_step(response(draft=True), strict=strict)
                self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
                self.assertIn("admitted=false", output)
                self.assertIn("::notice::PR #7 — черновик", completed.stdout)
                self.assertNotIn("::error::", completed.stdout)
        completed, _, output = self.run_step(response(draft=False), strict=False)
        self.assertIn("admitted=true", output)

    def test_the_queue_takes_the_number_from_the_ref_and_checks_again(self) -> None:
        ref = "refs/heads/gh-readonly-queue/main/pr-2494-b8d576dca6e9ffa40b9b10fe006472736fcc5a23"
        completed, arguments, _ = self.run_step(response(actor=None), GITHUB_REF=ref, PR_NUMBER="")
        self.assertEqual(completed.returncode, 1)
        self.assertIn("number=2494", arguments)

    def test_an_unknown_ref_is_refused_so_nothing_passes_unchecked(self) -> None:
        completed, arguments, _ = self.run_step(response(), GITHUB_REF="refs/heads/main", PR_NUMBER="")
        self.assertEqual(completed.returncode, 1)
        self.assertEqual(arguments, "")
        self.assertIn("Номер PR не определён", completed.stdout)


OWNER_GH = """import json, os, sys
args = " ".join(sys.argv[1:])
fixture = json.load(open(os.environ["FAKE_FIXTURE"], encoding="utf-8"))
with open(os.environ["FAKE_ARGS"], "a", encoding="utf-8") as calls:
    calls.write(args + "\\n")
if "/contents/.github/CODEOWNERS" in args:
    print(fixture["codeowners"], end="")
elif "/files" in args:
    for name in fixture["files"]:
        print(name)
elif "/reviews" in args:
    for login, state, commit in fixture["reviews"]:
        print(login + "\\t" + state + "\\t" + commit)
else:
    print(fixture["author"] + " " + fixture["head"])
"""
CODEOWNERS = "# comment\n/arch/rules/** @zeegin\n/.github/** @zeegin\n/docs/release-runbook.md @zeegin\n"
HEAD = "a" * 40


class OwnerReviewTests(unittest.TestCase):
    """PR не от владельца, который меняет путь из CODEOWNERS, ждёт его одобрения на текущем head."""

    def setUp(self) -> None:
        self.step = next(step for step in load(METADATA)["jobs"]["metadata"]["steps"] if step["name"] == "Одобрение владельца")

    def run_check(self, author: str, files, reviews=(), **variables):
        bash = shutil.which(shell_path("bash"))
        if bash is None:
            self.skipTest("bash is not available")
        # The step calls `python3`; this interpreter stands in for it on every host.
        python = Path(sys.executable).as_posix()
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            gh_script = root / "owner-gh.py"
            gh_script.write_text(OWNER_GH, encoding="utf-8", newline="\n")
            gh = root / "gh"
            gh.write_text('#!/usr/bin/env bash\nexec python3 "$FAKE_GH_SCRIPT" "$@"\n',
                          encoding="utf-8", newline="\n")
            gh.chmod(gh.stat().st_mode | stat.S_IEXEC)
            shim = root / "python3"
            shim.write_text('#!/usr/bin/env bash\nexec "$FAKE_PYTHON" "$@"\n', encoding="utf-8", newline="\n")
            shim.chmod(0o755)
            fixture = root / "fixture.json"
            fixture.write_text(json.dumps({"author": author, "head": HEAD, "codeowners": CODEOWNERS,
                                           "files": list(files), "reviews": [list(review) for review in reviews]}), encoding="utf-8")
            environment = {**os.environ, "PATH": f"{root}{os.pathsep}{os.environ['PATH']}", "GITHUB_REPOSITORY": "o/r",
                           "PR_NUMBER": "7", "CODE_OWNER": self.step["env"]["CODE_OWNER"], "FAKE_FIXTURE": str(fixture),
                           "FAKE_PYTHON": python, "FAKE_GH_SCRIPT": str(gh_script),
                           "FAKE_ARGS": str(root / "calls"), **variables}
            completed = subprocess.run([bash, "-c", self.step["run"].replace("\r\n", "\n")], cwd=root, env=environment,
                                       capture_output=True, text=True, encoding="utf-8")
            calls = (root / "calls").read_text(encoding="utf-8") if (root / "calls").exists() else ""
        return completed, calls

    def assert_api_calls(self, calls: str, *endpoints: str) -> None:
        commands = [call.split(maxsplit=2)[:2] for call in calls.splitlines()]
        self.assertEqual(commands, [["api", f"repos/o/r/{endpoint}"] for endpoint in endpoints])

    def assert_review_verdict(self, completed, calls: str, path: str, *, approved=False, number=7) -> None:
        self.assertEqual(completed.returncode, 0 if approved else 1, completed.stdout + completed.stderr)
        if approved:
            self.assertIn(f"PR #{number}: {OWNER} одобрил {HEAD[:7]}", completed.stdout.splitlines())
        else:
            self.assertIn(
                f"::error::PR #{number} от pasha меняет пути из CODEOWNERS; "
                f"нужен одобряющий отзыв {OWNER} на {HEAD[:7]}:",
                completed.stdout.splitlines(),
            )
            self.assertIn(f"::error::  {path}", completed.stdout.splitlines())
        self.assert_api_calls(
            calls, f"pulls/{number}", "contents/.github/CODEOWNERS?ref=main",
            f"pulls/{number}/files?per_page=100", f"pulls/{number}/reviews?per_page=100",
        )

    def test_the_step_runs_after_a_refused_milestone_and_reads_owners_from_main(self) -> None:
        self.assertEqual(self.step["if"], "${{ !cancelled() }}")
        self.assertEqual(self.step["env"]["CODE_OWNER"], OWNER)
        self.assertIn("CODEOWNERS?ref=main", self.step["run"])

    def test_a_pr_by_the_owner_passes_without_asking_for_files_or_reviews(self) -> None:
        completed, calls = self.run_check(OWNER, [".github/workflows/ci.yml"])
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        self.assertIn(f"PR #7 от {OWNER}: одобрение не требуется", completed.stdout.splitlines())
        self.assert_api_calls(calls, "pulls/7")

    def test_a_pr_that_touches_no_owned_path_passes_without_a_review(self) -> None:
        completed, calls = self.run_check("pasha", ["crates/unica-coder/src/lib.rs", "docs/other.md"])
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        self.assertIn("PR #7 не меняет путей из CODEOWNERS", completed.stdout.splitlines())
        self.assert_api_calls(calls, "pulls/7", "contents/.github/CODEOWNERS?ref=main", "pulls/7/files?per_page=100")

    def test_an_owned_path_needs_the_owners_approval_of_the_current_head(self) -> None:
        for path in (".github/workflows/ci.yml", "docs/release-runbook.md", "arch/rules/core/x.md"):
            with self.subTest(path=path):
                completed, calls = self.run_check("pasha", ["src/a.rs", path])
                self.assert_review_verdict(completed, calls, path)
                completed, calls = self.run_check("pasha", [path], [(OWNER, "APPROVED", HEAD)])
                self.assert_review_verdict(completed, calls, path, approved=True)

    def test_an_approval_of_an_older_head_by_someone_else_or_withdrawn_does_not_count(self) -> None:
        for reviews in ([(OWNER, "APPROVED", "b" * 40)], [("viktor", "APPROVED", HEAD)],
                        [(OWNER, "APPROVED", HEAD), (OWNER, "CHANGES_REQUESTED", HEAD)],
                        [(OWNER, "APPROVED", HEAD), (OWNER, "DISMISSED", HEAD)]):
            with self.subTest(reviews=reviews):
                path = ".github/CODEOWNERS"
                completed, calls = self.run_check("pasha", [path], reviews)
                self.assert_review_verdict(completed, calls, path)

    def test_a_comment_after_the_approval_keeps_it(self) -> None:
        path = ".github/CODEOWNERS"
        completed, calls = self.run_check("pasha", [path], [(OWNER, "APPROVED", HEAD), (OWNER, "COMMENTED", HEAD)])
        self.assert_review_verdict(completed, calls, path, approved=True)

    def test_the_owner_review_step_runs_python_from_a_path_with_spaces(self) -> None:
        path = ".github/CODEOWNERS"
        interpreter = Path(sys.executable).as_posix()
        with tempfile.TemporaryDirectory(prefix="python with spaces ") as directory:
            launcher = Path(directory) / "python"
            launcher.write_text(
                '#!/usr/bin/env bash\nexec "$FAKE_REAL_PYTHON" "$@"\n',
                encoding="utf-8", newline="\n",
            )
            launcher.chmod(0o755)
            with patch.object(sys, "executable", str(launcher)):
                completed, calls = self.run_check(
                    "pasha", [path], [(OWNER, "APPROVED", HEAD)],
                    FAKE_REAL_PYTHON=interpreter,
                )
        self.assert_review_verdict(completed, calls, path, approved=True)

    def test_the_queue_checks_again_with_the_number_from_its_ref(self) -> None:
        ref = "refs/heads/gh-readonly-queue/main/pr-2494-b8d576dca6e9ffa40b9b10fe006472736fcc5a23"
        path = ".github/CODEOWNERS"
        completed, calls = self.run_check("pasha", [path], GITHUB_REF=ref, PR_NUMBER="")
        self.assert_review_verdict(completed, calls, path, number=2494)

    def test_the_runbook_is_owned(self) -> None:
        self.assertIn("/docs/release-runbook.md @zeegin", (ROOT / ".github/CODEOWNERS").read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
