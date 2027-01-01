"""Тесты записи очереди: весь small, medium изменённых крейтов, когда полный набор."""

from __future__ import annotations

import importlib.util
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock

import yaml

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("queue_tests", ROOT / "scripts" / "ci" / "queue-tests.py")
assert SPEC is not None and SPEC.loader is not None
queue = importlib.util.module_from_spec(SPEC)
sys.modules["queue_tests"] = queue
SPEC.loader.exec_module(queue)

DIRS = {"crates/a": "unica-a", "crates/b": "unica-b", "crates/coder": "unica-coder"}
DEPENDENTS = {"unica-a": {"unica-b", "unica-coder"}, "unica-b": {"unica-coder"}}


def choose(paths, found=(), **options):
    return queue.choose(paths, DIRS, DEPENDENTS, find=lambda text: list(found), **options)


class ChoiceTests(unittest.TestCase):
    def test_any_file_of_a_crate_selects_that_crate(self) -> None:
        for path in ("crates/a/src/lib.rs", "crates/a/tests/t.rs", "crates/a/build.rs", "crates/a/Cargo.toml", "crates/a/README.md"):
            with self.subTest(path=path):
                choice = choose([path])
                self.assertFalse(choice.full)
                self.assertEqual(choice.packages, ("unica-a",))

    def test_unica_coder_is_selected_like_any_other_crate(self) -> None:
        self.assertEqual(choose(["crates/coder/src/lib.rs", "crates/a/src/lib.rs"]).packages, ("unica-a", "unica-coder"))

    def test_direct_dependents_run_integration_targets_and_transitive_ones_wait_for_the_night(self) -> None:
        self.assertEqual(choose(["crates/a/src/lib.rs"]).dependents, ("unica-b", "unica-coder"))
        # unica-coder здесь зависит от unica-b, а не транзитивно через него попадает.
        no_direct = queue.choose(["crates/a/src/lib.rs"], DIRS, {"unica-a": {"unica-b"}, "unica-b": {"unica-coder"}}, find=lambda text: [])
        self.assertEqual(no_direct.dependents, ("unica-b",))
        self.assertEqual(choose(["crates/a/src/lib.rs", "crates/coder/src/lib.rs"]).dependents, ("unica-b",))

    def test_a_crate_chosen_by_mention_does_not_pull_its_dependents(self) -> None:
        choice = choose(["scripts/dev/x.py"], ["crates/a/src/lib.rs"])
        self.assertEqual(choice.packages, ("unica-a",))
        self.assertEqual(choice.dependents, ())

    def test_the_dependent_filter_keeps_integration_targets_without_the_ledger(self) -> None:
        self.assertEqual(queue.DEPENDENT_FILTER, "kind(test) & not binary(daemon_receipt_ledger)")
        runner = mock.Mock(LEDGER_FEATURE_SELECTION=("ledger",))
        runner.rust_command.side_effect = lambda profile, selection: [profile, *selection]
        planned = queue.commands(("unica-a",), runner, ("unica-coder",))
        self.assertEqual(planned[-1], [
            "queue", "--workspace", "-E", f"(package(unica-coder)) & ({queue.DEPENDENT_FILTER})", "--no-tests=pass",
        ])
        self.assertNotIn(["queue", "ledger"], planned)

    def test_only_the_whole_build_runs_everything(self) -> None:
        for path in ("Cargo.lock", "Cargo.toml", "rust-toolchain.toml", ".cargo/config.toml"):
            with self.subTest(path=path):
                self.assertTrue(choose([path, "crates/a/src/lib.rs"]).full)

    def test_the_whole_build_rule_is_one_function(self) -> None:
        # Его же спрашивает гейт готовности (`scripts/dev/pre-ready-check.py`).
        self.assertEqual(queue.whole_build(["crates/a/src/lib.rs", "Cargo.lock"]), "Cargo.lock")
        self.assertIsNone(queue.whole_build(["Cargo.lock"], lock_is_internal=True))
        self.assertEqual(queue.whole_build(["Cargo.lock", "rust-toolchain.toml"], lock_is_internal=True),
                         "rust-toolchain.toml")
        self.assertIsNone(queue.whole_build(["crates/a/Cargo.toml", "docs/x.md"]))

    def test_a_lock_changed_only_for_workspace_crates_selects_by_crate(self) -> None:
        choice = choose(["Cargo.lock", "crates/a/Cargo.toml", "crates/a/src/lib.rs"], lock_is_internal=True)
        self.assertFalse(choice.full)
        self.assertEqual(choice.packages, ("unica-a",))
        self.assertEqual(choice.dependents, ("unica-b", "unica-coder"))
        # Манифест рабочей области и тулчейн остаются полным набором и рядом с такой правкой.
        for path in ("Cargo.toml", "rust-toolchain.toml"):
            with self.subTest(path=path):
                self.assertTrue(choose(["Cargo.lock", path], lock_is_internal=True).full)

    def test_only_external_packages_of_the_lock_count(self) -> None:
        member = '[[package]]\nname = "unica-a"\nversion = "1.0.0"\ndependencies = ["serde"]\n'
        serde = '[[package]]\nname = "serde"\nversion = "1.0.0"\nsource = "registry+x"\nchecksum = "aa"\n'
        members = {"unica-a", "unica-new"}
        same = queue.external_packages(serde + member, members)
        self.assertEqual(same, queue.external_packages(serde, members))
        self.assertEqual(same, queue.external_packages(member + '[[package]]\nname = "unica-new"\nversion = "1.0.0"\n' + serde, members))
        # Путевой патч не член рабочей области, хотя `source` у него тоже нет.
        patched = '[[package]]\nname = "ureq"\nversion = "2.0.0"\n'
        self.assertNotEqual(queue.external_packages(serde + patched, members), queue.external_packages(serde + patched.replace("2.0.0", "2.0.1"), members))
        for changed in (
            serde.replace('version = "1.0.0"', 'version = "1.0.1"'),
            serde.replace('checksum = "aa"', 'checksum = "bb"'),
            serde.replace('registry+x', 'git+y'),
            serde + 'dependencies = ["itoa"]\n',
            serde + '[[package]]\nname = "itoa"\nversion = "1.0.0"\nsource = "registry+x"\n',
            '[[package]]\nname = "other"\nversion = "1.0.0"\n',
        ):
            with self.subTest(changed=changed):
                self.assertNotEqual(same, queue.external_packages(changed, members))

    def test_the_lock_is_compared_between_the_two_revisions(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            git = lambda *arguments: subprocess.check_output(["git", "-c", "user.name=t", "-c", "user.email=t@example.test", *arguments], cwd=root, text=True).strip()
            git("init", "-q")
            serde = '[[package]]\nname = "serde"\nversion = "1.0.0"\nsource = "registry+x"\n'
            revisions = []
            for lock in (serde, serde + '[[package]]\nname = "unica-new"\nversion = "1.0.0"\n', serde.replace("1.0.0", "1.0.1")):
                (root / "Cargo.lock").write_text(lock, encoding="utf-8")
                git("add", "Cargo.lock")
                git("commit", "-qm", "x")
                revisions.append(git("rev-parse", "HEAD"))
            self.assertTrue(queue.lock_keeps_external(revisions[0], revisions[1], {"unica-new"}, root))
            self.assertFalse(queue.lock_keeps_external(revisions[1], revisions[2], {"unica-new"}, root))

    def test_a_lock_that_cannot_be_read_runs_everything(self) -> None:
        with tempfile.TemporaryDirectory() as directory, mock.patch.dict(os.environ, {"GITHUB_OUTPUT": str(Path(directory) / "o")}):
            with mock.patch.object(queue, "workspace", return_value=(DIRS, DEPENDENTS)), mock.patch.object(queue.subprocess, "check_output", side_effect=["Cargo.lock\n", subprocess.CalledProcessError(128, "git")]):
                self.assertEqual(queue.main(["--base", "a", "--head", "b", "--dry-run"]), 0)
            # Полный набор исполняет приёмку сам: отдельное задание не нужно.
            self.assertEqual((Path(directory) / "o").read_text(encoding="utf-8"), "full=true\nacceptance=false\n")

    def test_paths_rust_tests_read_select_the_crates_that_mention_them(self) -> None:
        for path in ("tests/fixtures/xdto/a.xml", "scripts/dev/x.py"):
            with self.subTest(path=path):
                self.assertEqual(choose([path], ["crates/b/tests/t.rs"]).packages, ("unica-b",))

    def test_the_search_is_for_the_data_set_not_the_single_file(self) -> None:
        self.assertEqual(queue.needle("tests/fixtures/xdto/deep/a.xml"), "tests/fixtures/xdto")
        self.assertEqual(queue.needle("scripts/dev/x.py"), "scripts/dev/x.py")

    def test_everything_else_runs_only_small(self) -> None:
        for path in (".github/workflows/ci.yml", ".github/CODEOWNERS", "scripts/ci/run-tests.py", ".config/nextest.toml", "scripts/ci/python_sizes.py",
                     "tests/fixtures/acceptance/scenario-manifest/x.json", "tests/ci/test_x.py", "docs/release-runbook.md", ".gitattributes",
                     "plugins/unica/skills/x/SKILL.md"):
            with self.subTest(path=path):
                choice = choose([path], ["crates/b/tests/t.rs"])
                self.assertFalse(choice.full)
                self.assertEqual(choice.packages, ())

    def test_site_rules_skills_and_prose_alone_run_no_rust(self) -> None:
        for path in ("docs/pages/a.html", "docs/visual-kit/a.css", "arch/rules/core/a.md", ".agents/skills/x/SKILL.md",
                     "scripts/research/a.sh", "README.md", "AGENTS.md"):
            with self.subTest(path=path):
                choice = choose([path])
                self.assertTrue(choice.no_rust)
                self.assertFalse(choice.full)
        # Рядом с другим путём запись снова идёт по таблице.
        self.assertFalse(choose(["README.md", ".github/workflows/ci.yml"]).no_rust)
        self.assertEqual(choose(["README.md", "crates/a/src/lib.rs"]).packages, ("unica-a",))
        self.assertTrue(choose(["crates/a/README.md"]).packages)

    def test_an_empty_diff_and_the_switch_run_everything(self) -> None:
        self.assertTrue(choose([]).full)
        self.assertTrue(choose(["crates/a/src/lib.rs"], force_full=True).full)

    def test_every_crate_selected_runs_the_full_set_in_the_real_workspace(self) -> None:
        directories, dependents = queue.workspace()
        members = list(directories)
        choice = queue.choose([f"{path}/Cargo.toml" for path in members], directories, dependents)
        self.assertTrue(choice.full, choice.reason)
        # Один незатронутый крейт оставляет обычный выбор.
        choice = queue.choose([f"{path}/Cargo.toml" for path in members[1:]], directories, dependents)
        self.assertFalse(choice.full, choice.reason)
        self.assertNotIn(directories[members[0]], choice.packages)

    def test_small_runs_everywhere_and_selected_crates_are_not_run_twice(self) -> None:
        runner = mock.Mock(LEDGER_FEATURE_SELECTION=("ledger",))
        runner.rust_command.side_effect = lambda profile, selection: [profile, *selection]
        self.assertEqual(queue.commands((), runner), [["pr", "--workspace", "--no-tests=pass"]])
        self.assertEqual(queue.commands(("unica-a", "unica-b"), runner), [
            ["pr", "--workspace", "-E", "not (package(unica-a) | package(unica-b))", "--no-tests=pass"],
            ["queue", "--workspace", "-E", "package(unica-a) | package(unica-b)", "--no-tests=pass"],
        ])
        planned = queue.commands(("unica-daemon",), runner)
        self.assertEqual(planned[1], ["queue", "--workspace", "-E", "package(unica-daemon)", "--no-tests=pass"])
        self.assertEqual(planned[2:], [["queue", "ledger"]])
        # Фасад журнала живёт в демоне: правка нижнего слоя его не запускает.
        self.assertNotIn(["queue", "ledger"], queue.commands(("unica-coder",), runner))

    def test_every_workspace_call_builds_the_same_package_set(self) -> None:
        # С `-p` или `--exclude` Cargo объединяет признаки по другому набору
        # пакетов и пересобирает общие зависимости в следующем вызове.
        runner = mock.Mock(LEDGER_FEATURE_SELECTION=("ledger",))
        runner.rust_command.side_effect = lambda profile, selection: [profile, *selection]
        planned = queue.commands(("unica-a", "unica-coder"), runner, ("unica-b",))
        self.assertEqual(len(planned), 3)
        for command in planned:
            with self.subTest(command=command):
                self.assertEqual(command[1], "--workspace")
                self.assertNotIn("-p", command)
                self.assertNotIn("--exclude", command)

    def test_paths_outside_ascii_select_like_any_other(self) -> None:
        """Файл с кириллицей в имени выбирает свой крейт, крейты по упоминанию и приёмку."""
        paths = ["crates/a/tests/fixtures/src/Languages/Русский.xml",
                 "tests/fixtures/acceptance/src/Catalogs/Валюты и курсы.xml",
                 "tests/fixtures/formats/platform_xml/Роли.xml"]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            git = lambda *arguments: subprocess.run(["git", *arguments], cwd=root, check=True, capture_output=True, text=True).stdout.strip()
            git("init", "-q")
            # Умолчание git; локальное значение разработчика не должно прятать дефект.
            git("config", "core.quotePath", "true")
            identity = ("-c", "user.name=Test", "-c", "user.email=test@example.invalid")
            git(*identity, "commit", "-q", "--allow-empty", "-m", "base")
            base = git("rev-parse", "HEAD")
            for path in paths:
                (root / path).parent.mkdir(parents=True, exist_ok=True)
                (root / path).write_text("x", encoding="utf-8")
            reader = root / "crates/coder/src/читает формат.rs"
            reader.parent.mkdir(parents=True)
            reader.write_text('"tests/fixtures/formats"', encoding="utf-8")
            git("add", ".")
            git(*identity, "commit", "-q", "-m", "head")
            found = queue.changed_paths(base, "HEAD", root)
            self.assertEqual(sorted(found), sorted([*paths, "crates/coder/src/читает формат.rs"]))
            self.assertEqual(queue.mentions("tests/fixtures/formats", root), ["crates/coder/src/читает формат.rs"])
            choice = queue.choose(paths, DIRS, DEPENDENTS, find=lambda text: queue.mentions(text, root))
        self.assertEqual(choice.packages, ("unica-a", "unica-coder"))
        self.assertTrue(queue.needs_acceptance([path for path in found if "acceptance" in path], DIRS, DEPENDENTS))

    def test_a_failed_diff_runs_everything(self) -> None:
        with tempfile.TemporaryDirectory() as directory, mock.patch.dict(os.environ, {"GITHUB_OUTPUT": str(Path(directory) / "o")}):
            with mock.patch.object(queue.subprocess, "check_output", side_effect=OSError("no git")):
                self.assertEqual(queue.main(["--base", "a", "--head", "b", "--dry-run"]), 0)
            # Полный набор исполняет приёмку сам: отдельное задание не нужно.
            self.assertEqual((Path(directory) / "o").read_text(encoding="utf-8"), "full=true\nacceptance=false\n")


# Правка #2793 (739d5b265): диалекты 2.21 и 2.22 и подготовка рабочей области `newer`.
RECORD_2793 = [
    "crates/unica-coder/src/infrastructure/format_guard.rs",
    "crates/unica-metadata-designer/src/dialect/v2_21.rs",
    "crates/unica-metadata/src/info_properties.rs",
    "crates/unica-source-designer/src/format_profile.rs",
    "tests/ci/test_acceptance_scenarios.py",
    "tests/fixtures/acceptance/scenarios/S267.json",
    "tests/fixtures/formats/platform_xml/2.20/meta_info/manifest.json",
]


class AcceptanceTests(unittest.TestCase):
    """Запись, меняющая замороженные ответы продукта или саму приёмку, запускает её (#2831)."""

    PRODUCT_DIRS = {**DIRS, "crates/product": "unica-product", "crates/tests": "unica-x-integration-tests"}
    PRODUCT_DEPENDENTS = {"unica-a": {"unica-b"}, "unica-b": {"unica-product"}, "unica-coder": {"unica-x-integration-tests"}}

    def needs(self, paths):
        return queue.needs_acceptance(paths, self.PRODUCT_DIRS, self.PRODUCT_DEPENDENTS)

    def test_the_product_closure_is_transitive(self) -> None:
        self.assertEqual(queue.product_crates(self.PRODUCT_DEPENDENTS), {"unica-product", "unica-b", "unica-a"})

    def test_a_crate_the_product_is_built_from_or_the_acceptance_itself_needs_it(self) -> None:
        for path in ("crates/a/src/lib.rs", "crates/product/src/main.rs", "tests/fixtures/acceptance/scenarios/S1.json",
                     "tests/ci/acceptance_profiles.py", "tests/ci/test_acceptance_scenarios.py",
                     "tests/ci/test_acceptance_controls.py", "scripts/ci/acceptance_corpus.py"):
            with self.subTest(path=path):
                self.assertTrue(self.needs([path]))

    def test_a_crate_outside_the_product_and_other_paths_do_not(self) -> None:
        for path in ("crates/coder/src/lib.rs", "crates/tests/tests/t.rs", "docs/pages/index.md",
                     "tests/ci/test_queue_tests.py", "tests/fixtures/formats/platform_xml/2.20/x.xml"):
            with self.subTest(path=path):
                self.assertFalse(self.needs([path]))

    def test_the_2793_record_runs_the_acceptance_in_the_real_workspace(self) -> None:
        directories, dependents = queue.workspace()
        self.assertTrue(queue.needs_acceptance(RECORD_2793, directories, dependents))
        choice = queue.choose(RECORD_2793, directories, dependents)
        self.assertFalse(choice.full, "the record resolves by crates; the separate job carries the acceptance")

    def test_a_resolved_choice_writes_the_acceptance_output(self) -> None:
        real = queue.workspace()
        with tempfile.TemporaryDirectory() as directory, mock.patch.dict(os.environ, {"GITHUB_OUTPUT": str(Path(directory) / "o")}):
            with mock.patch.object(queue.subprocess, "check_output", return_value="\0".join(RECORD_2793) + "\0"), \
                    mock.patch.object(queue, "workspace", return_value=real):
                self.assertEqual(queue.main(["--base", "a", "--head", "b", "--dry-run"]), 0)
            self.assertEqual((Path(directory) / "o").read_text(encoding="utf-8"), "full=false\nacceptance=true\n")


class GuardTests(unittest.TestCase):
    """Правило держится на том, что Rust читает эти пути только прямым упоминанием."""

    def grep(self, text: str) -> list[str]:
        return subprocess.run(["git", "grep", "-lF", text, "--", "crates/*.rs", "vendor/*.rs"], cwd=ROOT, capture_output=True, text=True, encoding="utf-8").stdout.split()

    def test_rust_does_not_read_the_paths_that_run_only_small(self) -> None:
        # Упоминания `scripts/ci/` в комментариях и текстах ошибок не читают файл: ищется строка пути.
        for text in ("scenario-manifest", "CODEOWNERS", '"scripts/ci', ".github/workflows", ".agents/", '"tests/ci/', '"tests/dev/', '"docs/', "../docs/", "docs/pages", "visual-kit", '"arch/rules', '"scripts/research', '"AGENTS.md"'):
            with self.subTest(text=text):
                # `bundled_tools.rs` создаёт этот путь во временном каталоге теста, а файл репозитория не читает.
                self.assertEqual([path for path in self.grep(text) if not path.endswith("infrastructure/bundled_tools.rs")], [])

    def test_fixtures_are_really_found_by_mention(self) -> None:
        self.assertTrue(self.grep("tests/fixtures/xdto"))

    def test_a_crate_that_assembles_fixture_paths_is_selected_by_any_fixture(self) -> None:
        # Склейка из одного `tests/fixtures` прячет каталог от поиска, поэтому её ищут отдельно.
        self.assertTrue(self.grep(queue.ASSEMBLED_FIXTURES))
        asked = []

        def find(text):
            asked.append(text)
            return ["crates/coder/tests/x.rs"] if text == queue.ASSEMBLED_FIXTURES else []

        self.assertEqual(queue.choose(["tests/fixtures/xdto/a.xml"], DIRS, DEPENDENTS, find=find).packages, ("unica-coder",))
        self.assertEqual(asked, ["tests/fixtures/xdto", queue.ASSEMBLED_FIXTURES])


class WorkflowTests(unittest.TestCase):
    """Ворота `ci.yml` по поведению: шаг по `id`, условие по исходам, скрипт — исполнением."""

    def setUp(self) -> None:
        sys.path.insert(0, str(ROOT))
        from tests.ci.test_unica_workflow import bash, evaluate, step_by_id

        self.bash, self.evaluate = bash, evaluate
        jobs = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8"))["jobs"]
        self.gate, self.windows = jobs["unica-ci"], jobs["windows-clippy"]
        self.step = lambda step_id: step_by_id(self.gate, step_id)

    def test_clippy_of_the_whole_workspace_runs_on_linux_and_windows(self) -> None:
        for clippy in (self.step("clippy"), self.windows["steps"][-1]):
            for flag in ("--workspace", "--all-targets", "-D warnings"):
                self.assertIn(flag, clippy["run"])
        # Линукс линтует и PR, и очередь, пока ворота не взяты из прошлого прогона.
        for kept in ("true", "false"):
            with self.subTest(kept=kept):
                self.assertEqual(self.evaluate(self.step("clippy")["if"], {"env.KEPT": kept}), kept != "true")
        # Windows — только в очереди.
        for event in ("merge_group", "pull_request"):
            with self.subTest(event=event):
                self.assertEqual(self.evaluate(self.windows["if"], {"github.event_name": event}), event == "merge_group")

    def test_the_queue_selects_rust_and_keeps_the_rollback_switch(self) -> None:
        rust = self.step("selection")
        self.assertEqual(rust["env"]["QUEUE_FULL_TESTS"], "${{ vars.QUEUE_FULL_TESTS }}")
        self.assertEqual(rust["env"]["BASE_SHA"], "${{ github.event.merge_group.base_sha }}")
        self.assertIn("queue-tests.py", rust["run"])
        for name in ("BASE_SHA", "HEAD_SHA"):
            self.assertIn(f"${name}", rust["run"])
        for event in ("merge_group", "pull_request"):
            with self.subTest(event=event):
                self.assertEqual(self.evaluate(rust["if"], {"github.event_name": event, "env.KEPT": "false"}), event == "merge_group")

    def test_python_medium_leaves_the_queue_unless_the_choice_is_full(self) -> None:
        python = self.step("python")
        self.assertEqual(python["env"]["FULL"], "${{ steps.selection.outputs.full }}")
        # Шаг исполняется: выбор очереди решает, какой исполнитель идёт.
        for full, runner in (("false", "scripts/ci/run-static-tests.py"), ("true", "scripts/ci/run-tests.py")):
            with self.subTest(full=full), tempfile.TemporaryDirectory() as tmp:
                result = self.bash(python["run"], cwd=Path(tmp), env={"FULL": full, "GATE_PROFILE": "queue"},
                                   prelude='python() { echo "$1" >> calls.txt; }\n')
                self.assertEqual(result.returncode, 0, result.stderr)
                calls = (Path(tmp) / "calls.txt").read_text(encoding="utf-8").split()
                self.assertEqual(set(calls), {runner})


class AcceptanceJobTests(unittest.TestCase):
    """Задание «Приёмка» идёт в очереди параллельно тестам Rust и только по выходу выбора."""

    def setUp(self) -> None:
        jobs = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8"))["jobs"]
        self.job = jobs["queue-acceptance"]

    def test_the_job_is_a_queue_job_parallel_to_the_rust_tests(self) -> None:
        self.assertEqual(self.job["name"], "Приёмка")
        self.assertEqual(self.job["needs"], "admission")
        self.assertIn("github.event_name == 'merge_group'", self.job["if"])
        self.assertIn("needs.admission.outputs.kept != 'true'", self.job["if"])

    def test_the_choice_gates_the_build_and_the_source_acceptance(self) -> None:
        steps = {step.get("id") or step.get("name"): step for step in self.job["steps"]}
        choice = steps["choice"]
        self.assertIn("queue-tests.py", choice["run"])
        self.assertIn("--dry-run", choice["run"])
        for name in ("Продукт для приёмки", "Приёмка source"):
            self.assertEqual(steps[name]["if"], "${{ steps.choice.outputs.acceptance == 'true' }}")
        self.assertIn("prepared_binary.py build", steps["Продукт для приёмки"]["run"])
        self.assertIn("UNICA_PREPARED_BINARY_MANIFEST", steps["Продукт для приёмки"]["run"])
        self.assertIn(
            "test_acceptance_scenarios.AcceptanceCorpusRunTests.test_every_wire_answers_its_frozen_classes",
            steps["Приёмка source"]["run"],
        )


class MemoryTempTests(unittest.TestCase):
    def test_outside_linux_tests_keep_the_system_temp(self) -> None:
        with tempfile.TemporaryDirectory() as root:
            self.assertEqual(queue.memory_temp(Path(root), 0, platform="win32"), (None, "не Linux"))

    def test_a_missing_or_small_memory_volume_keeps_the_system_temp(self) -> None:
        with tempfile.TemporaryDirectory() as root:
            missing = Path(root) / "absent"
            self.assertEqual(queue.memory_temp(missing, 0, platform="linux")[0], None)
            if hasattr(os, "statvfs"):
                temp, why = queue.memory_temp(Path(root), 1 << 62, platform="linux")
                self.assertIsNone(temp)
                self.assertIn("нужно", why)

    @unittest.skipUnless(sys.platform.startswith("linux"), "the probe runs a shell script")
    def test_an_executable_memory_volume_gives_a_fresh_directory(self) -> None:
        with tempfile.TemporaryDirectory() as root:
            temp, _ = queue.memory_temp(Path(root), 0, platform="linux")
            self.assertIsNotNone(temp)
            self.assertEqual(temp.parent, Path(root))
            self.assertEqual(list(temp.iterdir()), [])

    @unittest.skipUnless(sys.platform.startswith("linux"), "каталог в памяти только на Linux")
    def test_the_next_run_removes_the_directory_of_a_killed_run_and_spares_a_live_one(self) -> None:
        """Запись снята с очереди: раннер добивает прогон SIGKILL, и `finally` не исполняется."""
        owner = ("import importlib.util, sys, time; from pathlib import Path; "
                 f"spec = importlib.util.spec_from_file_location('queue_tests', {queue.__spec__.origin!r}); "
                 "queue = importlib.util.module_from_spec(spec); sys.modules['queue_tests'] = queue; spec.loader.exec_module(queue); "
                 "print(queue.memory_temp(Path(sys.argv[1]), 0)[0], flush=True); time.sleep(60)")
        with tempfile.TemporaryDirectory() as root:
            runs = [subprocess.Popen([sys.executable, "-c", owner, root], stdout=subprocess.PIPE, text=True) for _ in range(2)]
            try:
                killed, live = (Path(run.stdout.readline().strip()) for run in runs)
                (killed / "state").write_bytes(b"x" * 1024)
                runs[0].send_signal(signal.SIGKILL)
                runs[0].wait(timeout=30)
                foreign = Path(root) / "другое"
                foreign.mkdir()
                later = time.time() + queue.MEMORY_TEMP_GRACE_SECONDS + 1
                # Только что созданный каталог не трогаем: его хозяин мог ещё не запереть его.
                self.assertEqual(queue.sweep_memory_temp(Path(root)), [])
                self.assertEqual(queue.sweep_memory_temp(Path(root), later), [killed])
                self.assertFalse(killed.exists())
                self.assertTrue(live.is_dir() and foreign.is_dir())
            finally:
                for run in runs:
                    run.kill()
                    run.wait(timeout=30)
                    run.stdout.close()

    @unittest.skipUnless(sys.platform.startswith("linux"), "каталог в памяти только на Linux")
    def test_a_link_in_the_volume_is_never_followed(self) -> None:
        with tempfile.TemporaryDirectory() as root, tempfile.TemporaryDirectory() as outside:
            (Path(outside) / "keep").touch()
            (Path(root) / f"{queue.MEMORY_TEMP_PREFIX}link").symlink_to(outside)
            self.assertEqual(queue.sweep_memory_temp(Path(root), time.time() + 3600), [])
            self.assertTrue((Path(outside) / "keep").exists())


if __name__ == "__main__":
    unittest.main()
