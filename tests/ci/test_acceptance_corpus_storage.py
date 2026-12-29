"""Acceptance corpus storage: parallel additions merge, losses are caught.

The corpus is split so that two changes, each adding or editing its own
scenario, touch disjoint files (#1489).  These tests prove it on a real Git
merge and show that the per-scenario manifest still catches a dropped scenario
or step.
"""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

from tests.ci.acceptance_controls import corpus_storage

STORAGE = corpus_storage()


def scenario_file(root: Path, scenario: dict) -> Path:
    path = root / STORAGE.SCENARIO_DIR / f"{scenario['id']}.json"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(scenario, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return path


class CorpusStorageTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name) / "acceptance"
        self.root.mkdir()
        shutil.copy2(STORAGE.ROOT / STORAGE.HEADER_FILE, self.root / STORAGE.HEADER_FILE)
        shutil.copytree(STORAGE.ROOT / STORAGE.MANIFEST_DIR, self.root / STORAGE.MANIFEST_DIR)
        shutil.copytree(STORAGE.ROOT / STORAGE.SCENARIO_DIR, self.root / STORAGE.SCENARIO_DIR)

    def problems(self) -> list[str]:
        return STORAGE.manifest_problems(STORAGE.load(self.root), STORAGE.read_manifest(self.root))

    def new_scenario(self, identifier: str, task: str) -> dict:
        template = STORAGE.load(self.root)["scenarios"][0]
        return {**json.loads(json.dumps(template)), "id": identifier, "task": task}

    def scenario_path(self, identifier: str) -> Path:
        return self.root / STORAGE.SCENARIO_DIR / f"{identifier}.json"

    def scenario(self, identifier: str) -> dict:
        return json.loads(self.scenario_path(identifier).read_text(encoding="utf-8"))


class ManifestCatchesLossTests(CorpusStorageTestCase):
    def test_the_copied_corpus_matches_its_manifest(self) -> None:
        self.assertEqual(self.problems(), [])

    def test_the_header_holds_no_scenarios(self) -> None:
        header = json.loads((self.root / STORAGE.HEADER_FILE).read_text(encoding="utf-8"))
        self.assertNotIn("scenarios", header)
        (self.root / STORAGE.HEADER_FILE).write_text(
            json.dumps({**header, "scenarios": [self.scenario("S001")]}), encoding="utf-8"
        )
        with self.assertRaisesRegex(STORAGE.CorpusError, "the header holds no scenarios"):
            STORAGE.load(self.root)

    def test_dropped_historical_scenario_is_caught(self) -> None:
        self.scenario_path("S047").unlink()
        problems = self.problems()
        self.assertEqual(len(problems), 1, problems)
        self.assertTrue(problems[0].startswith("S047: the manifest freezes a scenario"), problems)

    def test_dropped_step_is_caught(self) -> None:
        scenario = self.scenario("S001")
        self.assertGreater(len(scenario["wire"]), 1)
        scenario["wire"].pop()
        scenario_file(self.root, scenario)
        with self.assertRaisesRegex(STORAGE.CorpusError, "invalid client step range"):
            STORAGE.load(self.root)
        # Without the client metadata the manifest must still detect the missing step.
        scenario.pop("journey")
        scenario_file(self.root, scenario)
        problems = self.problems()
        self.assertEqual(len(problems), 1, problems)
        self.assertTrue(problems[0].startswith("S001: the manifest freezes 2 steps"), problems)

    def test_dropped_per_file_scenario_is_caught(self) -> None:
        scenario = self.new_scenario("S-9001-dropped", "Сценарий, который потом пропадёт")
        path = scenario_file(self.root, scenario)
        STORAGE.freeze([scenario["id"]], self.root)
        self.assertEqual(self.problems(), [])
        path.unlink()
        self.assertEqual(len(self.problems()), 1)

    def test_scenario_without_manifest_is_caught(self) -> None:
        scenario_file(self.root, self.new_scenario("S-9001-unfrozen", "Сценарий без манифеста"))
        problems = self.problems()
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("--freeze S-9001-unfrozen", problems[0])

    def test_deliberate_removal_edits_the_manifest(self) -> None:
        self.scenario_path("S047").unlink()
        (self.root / STORAGE.MANIFEST_DIR / "S047.steps").unlink()
        self.assertEqual(self.problems(), [])


class StableIdentifierTests(CorpusStorageTestCase):
    def test_the_historical_block_is_closed(self) -> None:
        for identifier in (f"S{STORAGE.LEGACY_LAST + 1:03d}", "S000"):
            with self.subTest(identifier=identifier):
                path = scenario_file(self.root, {**self.scenario("S001"), "id": identifier})
                with self.assertRaisesRegex(STORAGE.CorpusError, "outside the closed block"):
                    STORAGE.load(self.root)
                path.unlink()

    def test_new_identifier_and_file_name_are_checked(self) -> None:
        for identifier in ["S-1489", "S-0-name", "S-12-name", "S-440-name", "S-1489-Name", "S-1489-name_x", "1489-name"]:
            with self.subTest(identifier=identifier):
                path = scenario_file(self.root, self.new_scenario(identifier, "Неверный идентификатор"))
                with self.assertRaises(STORAGE.CorpusError):
                    STORAGE.load(self.root)
                path.unlink()
        path = self.root / STORAGE.SCENARIO_DIR / "S-1489-other.json"
        path.write_text(json.dumps(self.new_scenario("S-1489-name", "Чужое имя файла")), encoding="utf-8")
        with self.assertRaisesRegex(STORAGE.CorpusError, "whose id is"):
            STORAGE.load(self.root)

    def test_hidden_files_are_not_part_of_the_corpus(self) -> None:
        for directory in (STORAGE.SCENARIO_DIR, STORAGE.MANIFEST_DIR):
            (self.root / directory).mkdir(exist_ok=True)
            (self.root / directory / ".DS_Store").write_bytes(b"\0")
        self.assertEqual(self.problems(), [])

    def test_order_is_the_historical_block_then_issue_number_and_slug(self) -> None:
        for identifier in ["S-1500-b", "S-999-z", "S-1500-a"]:
            scenario_file(self.root, self.new_scenario(identifier, identifier))
        identifiers = [scenario["id"] for scenario in STORAGE.load(self.root)["scenarios"]]
        self.assertEqual(identifiers[STORAGE.LEGACY_LAST - 1], f"S{STORAGE.LEGACY_LAST:03d}")
        added = [identifier for identifier in identifiers if identifier in {"S-1500-b", "S-999-z", "S-1500-a"}]
        self.assertEqual(added, ["S-999-z", "S-1500-a", "S-1500-b"])
        self.assertLess(identifiers.index(f"S{STORAGE.LEGACY_LAST:03d}"), identifiers.index("S-999-z"))


class ParallelAdditionMergeTests(CorpusStorageTestCase):
    """Two branches from one base each add a scenario; Git merges both."""

    def git(self, *args: str, check: bool = True, environment=None) -> subprocess.CompletedProcess:
        # Fixture commands finish before their temporary repository is removed.
        return subprocess.run(
            ["git", "-c", "user.name=corpus", "-c", "user.email=corpus@example.invalid",
             "-c", "commit.gpgsign=false", "-c", "init.defaultBranch=main",
             "-c", "maintenance.auto=false", "-c", "gc.auto=0", *args],
            cwd=self.root, check=check, capture_output=True, text=True, env=environment,
        )

    def test_fixture_disables_automatic_git_maintenance(self) -> None:
        trace = Path(self.temporary.name) / "git-events.jsonl"
        environment = {
            **os.environ,
            "GIT_TRACE2_EVENT": str(trace),
            "GIT_DEFAULT_HASH": "sha1",
        }
        self.git("init", "-q", environment=environment)
        for key, value in {
            "maintenance.auto": "true",
            "maintenance.autoDetach": "true",
            "gc.auto": "1",
            "gc.autoDetach": "true",
            "gc.packRefs": "true",
        }.items():
            self.git("config", "--local", key, value, environment=environment)
        # Legacy Git samples objects/17 before deciding whether to run auto GC.
        probes = (
            ("corpus auto maintenance probe 292\n", "17b35c298a39253c30a199a9de6353612e5515b7"),
            ("corpus auto maintenance probe 629\n", "17d44b6a0959537b29986286eafd64fe88fe071c"),
        )
        for index, (body, _) in enumerate(probes):
            (self.root / f".fixture-gc-probe-{index}").write_bytes(body.encode("utf-8"))
        self.git("add", "-A", environment=environment)
        for _, object_id in probes:
            self.assertTrue((self.root / ".git" / "objects" / object_id[:2] / object_id[2:]).is_file())
        self.git("commit", "-q", "-m", "base", environment=environment)
        events = [json.loads(line) for line in trace.read_text(encoding="utf-8").splitlines()]
        self.assertTrue(any(event.get("event") == "exit" for event in events))
        self.assertTrue(any(
            event.get("event") == "cmd_name" and event.get("name") == "commit"
            for event in events
        ))
        workers = []
        for event in events:
            arguments = event.get("argv", [])
            if (event.get("event") == "child_start"
                    and arguments[:2] in (["git", "maintenance"], ["git", "gc"])
                    and "--detach" in arguments):
                workers.append(event)
            hierarchy = event.get("hierarchy", "").split("/")
            if (event.get("event") == "cmd_name"
                    and any(name in {"gc", "maintenance"} for name in hierarchy[:-1])
                    and hierarchy[-1] not in {"gc", "maintenance"}):
                workers.append(event)
        self.assertEqual(workers, [], "automatic Git workers can race temporary-directory cleanup")

    def commit_all(self, message: str) -> None:
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message)

    def add_on_branch(self, branch: str, identifier: str) -> None:
        self.git("switch", "-q", "-c", branch, "main")
        scenario_file(self.root, self.new_scenario(identifier, f"Задача ветки {branch}"))
        STORAGE.freeze([identifier], self.root)
        self.assertEqual(self.problems(), [])
        self.commit_all(f"add {identifier}")

    def test_two_branches_adding_scenarios_merge_without_conflict(self) -> None:
        self.git("init", "-q")
        self.commit_all("base")
        # Adjacent issue numbers: under sequential numbering both would take
        # the same next number and append at the same place.
        self.add_on_branch("first", "S-901485-first-task")
        self.add_on_branch("second", "S-901486-second-task")
        self.git("switch", "-q", "main")
        self.git("merge", "-q", "--no-edit", "first")
        merged = self.git("merge", "--no-edit", "second", check=False)
        self.assertEqual(merged.returncode, 0, merged.stdout + merged.stderr)
        self.assertEqual(self.problems(), [])
        identifiers = [scenario["id"] for scenario in STORAGE.load(self.root)["scenarios"]]
        self.assertLess(identifiers.index("S-901485-first-task"), identifiers.index("S-901486-second-task"))

    def test_two_branches_editing_neighbouring_historical_scenarios_merge(self) -> None:
        # Adjacent historical scenarios used to sit a few lines apart in one
        # shared file, so two changes to their expectations conflicted.
        self.git("init", "-q")
        self.commit_all("base")
        for branch, identifier in [("first", "S001"), ("second", "S002")]:
            self.git("switch", "-q", "-c", branch, "main")
            scenario_file(self.root, {**self.scenario(identifier), "task": f"Задача ветки {branch}"})
            self.commit_all(f"edit {identifier}")
        self.git("switch", "-q", "main")
        self.git("merge", "-q", "--no-edit", "first")
        merged = self.git("merge", "--no-edit", "second", check=False)
        self.assertEqual(merged.returncode, 0, merged.stdout + merged.stderr)
        self.assertEqual(self.scenario("S001")["task"], "Задача ветки first")
        self.assertEqual(self.scenario("S002")["task"], "Задача ветки second")
        self.assertEqual(self.problems(), [])


if __name__ == "__main__":
    unittest.main()
