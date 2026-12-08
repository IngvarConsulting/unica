"""Каналы публикации проверяются исполнением самих шагов workflow.

Шаги `stage`, `anchor`, `promote` и загрузка каталога кандидата в проверках
установки берутся из release.yml как есть и выполняются над
локальным репозиторием вместо маркетплейса: `gh repo clone` клонирует его,
а `git push` пишет в него. Так проверяется то, что увидят потребители каналов,
— ref каталогов на ветках `main` и `next` и внутри тегов, — а не текст шагов.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from collections.abc import Callable
from pathlib import Path

from tests.ci.test_release_channel import MARKETPLACE, write_payload
from tests.ci.test_unica_workflow import PUBLISH_WORKFLOW, REPO_ROOT, job, load, step_by_id

# Размер тестов модуля (scripts/ci/python_sizes.py).
PR_SKIP = "дольше бюджета модуля уровня PR"

CHANNEL_SCRIPT = REPO_ROOT / "scripts" / "ci" / "release-channel.py"
STAGE_STEP = ("stage", "push")
ANCHOR_STEP = ("anchor", "anchor")
PROMOTE_STEP = ("promote", "promote")
FRESH_CATALOG_STEP = ("verify-fresh-install", "catalog")
UPGRADE_CATALOG_STEP = ("verify-upgrade", "catalog")
CODEX = ".agents/plugins/marketplace.json"
CLAUDE = ".claude-plugin/marketplace.json"
FAKE_GH = """#!/usr/bin/env bash
set -euo pipefail
if [ "$#" -eq 4 ] && [ "$1 $2 $3" = "repo clone IngvarConsulting/unica-marketplace" ]; then
  exec git clone -q "$FAKE_MARKETPLACE" "$4"
fi
if [ "$#" -ge 4 ] && [ "$1 $2" = "run download" ] && [ "${@:$#-1:1}" = "--dir" ]; then
  exec cp -R "$FAKE_PAYLOAD" "${@:$#}"
fi
echo "fake gh: unsupported: $*" >&2
exit 64
"""


def write_plugin(root: Path, version: str, *, dsh: bool = True) -> None:
    for manifest in (".codex-plugin", ".claude-plugin", ".zcode-plugin"):
        path = root / "plugins" / "unica" / manifest / "plugin.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps({"name": "unica", "version": version}), encoding="utf-8")
    if dsh:
        plugin = root / "plugins/unica"
        package = {"name": "@ingvarconsulting/unica", "version": version, "description": "Unica",
                   "dsh": {"bundle": {"patch": "./dsh/cordis.patch.yml"}}}
        (plugin / "package.json").write_text(json.dumps(package), encoding="utf-8")
        (plugin / "dsh").mkdir()
        (plugin / "dsh/cordis.patch.yml").write_text("[]\n", encoding="utf-8")


class PublishChannelTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.publish = load(PUBLISH_WORKFLOW)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        for name, body in (("gh", FAKE_GH), ("python3", f'#!/bin/sh\nexec "{sys.executable}" "$@"\n')):
            path = self.bin / name
            path.write_text(body, encoding="utf-8")
            path.chmod(0o755)
        self.env = {
            **os.environ,
            "PATH": f"{self.bin}{os.pathsep}{os.environ['PATH']}",
            "FAKE_MARKETPLACE": str(self.root / "marketplace.git"),
            # Подпись коммитов и прочие глобальные настройки пользователя не
            # должны попасть в опыт: он исполняет git так же, как раннер.
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_AUTHOR_NAME": "test",
            "GIT_AUTHOR_EMAIL": "test@example.invalid",
            "GIT_COMMITTER_NAME": "test",
            "GIT_COMMITTER_EMAIL": "test@example.invalid",
        }
        seed = self.root / "seed"
        write_plugin(seed, "0.12.3", dsh=False)
        write_payload(seed, "v0.12.3")
        self.git("init", "-q", "-b", "main", cwd=seed)
        self.git("add", "-A", cwd=seed)
        self.git("commit", "-q", "-m", "promote: Unica v0.12.3", cwd=seed)
        self.git("clone", "-q", "--bare", str(seed), str(self.root / "marketplace.git"))
        self.runs = 0
        # The staging commit the last successful stage step reported, as the
        # stage job hands it to the jobs after it.
        self.staging_sha = ""

    def tearDown(self) -> None:
        self.temp.cleanup()

    def git(self, *args: str, cwd: Path | None = None) -> str:
        return subprocess.run(
            ["git", *args], cwd=cwd, env=self.env, check=True, capture_output=True, text=True
        ).stdout

    def marketplace(self, *args: str) -> str:
        return self.git("--git-dir", str(self.root / "marketplace.git"), *args)

    def catalog(self, branch: str, path: str) -> dict:
        return json.loads(self.marketplace("show", f"{branch}:{path}"))

    def served(self, branch: str) -> tuple[str, str, str]:
        """(marketplace name, codex ref, claude ref) the branch serves."""
        codex, claude = self.catalog(branch, CODEX), self.catalog(branch, CLAUDE)
        self.assertEqual(codex["name"], claude["name"])
        return codex["name"], codex["plugins"][0]["source"]["ref"], claude["plugins"][0]["source"]["ref"]

    def branches(self) -> set[str]:
        return {line.strip().removeprefix("* ") for line in self.marketplace("branch").splitlines()}

    def assert_dsh_release(self, branch: str, tag: str) -> None:
        index = self.catalog(branch, "index.json")
        plugin, = index["plugins"]
        version, = plugin["versions"]
        self.assertEqual(index["format"], 1)
        self.assertEqual(index["title"], "Unica (next)" if branch == "next" else "Unica")
        self.assertEqual(plugin["name"], "@ingvarconsulting/unica")
        self.assertEqual(version["version"], tag.removeprefix("v"))
        commit = self.marketplace("rev-parse", f"candidate-{tag}^{{commit}}").strip()
        self.assertEqual(version["source"], {"type": "git", "url": MARKETPLACE, "commit": commit,
                                              "path": "plugins/unica"})
        self.assertEqual(self.catalog(commit, "plugins/unica/package.json")["version"], version["version"])

    def run_step(self, step: tuple[str, str], tag: str, channel: str) -> subprocess.CompletedProcess:
        self.runs += 1
        workspace = self.root / f"run-{self.runs}"
        rules = workspace / "rules" / "scripts" / "ci"
        rules.mkdir(parents=True)
        shutil.copy(CHANNEL_SCRIPT, rules / CHANNEL_SCRIPT.name)
        # A download step fetches the build artifact itself; the others find
        # it where the job's earlier download put it.
        downloads = step in (FRESH_CATALOG_STEP, UPGRADE_CATALOG_STEP)
        payload = workspace / ("artifact" if downloads else "payload")
        write_plugin(payload, tag.removeprefix("v"))
        write_payload(payload, tag)
        output = workspace / "github-output"
        output.touch()
        env = {
            **self.env,
            "RELEASE_TAG": tag,
            "CHANNEL": channel,
            "GITHUB_OUTPUT": str(output),
            "STAGING_SHA": self.staging_sha,
            "PYTHON": "python3",
            "SOURCE_RUN_ID": "1",
            "DOWNLOAD_TOKEN": "unused",
            "FAKE_PAYLOAD": str(payload),
        }
        text = step_by_id(job(self.publish, step[0]), step[1])["run"]
        result = subprocess.run(["bash", "-c", text], cwd=workspace, env=env, capture_output=True, text=True)
        if step == STAGE_STEP and result.returncode == 0:
            self.staging_sha = output.read_text(encoding="utf-8").split("staging_sha=", 1)[1].split()[0]
        return result

    def release(self, tag: str, channel: str) -> None:
        for step in (STAGE_STEP, ANCHOR_STEP, PROMOTE_STEP):
            result = self.run_step(step, tag, channel)
            self.assertEqual(result.returncode, 0, f"{step[0]} {tag}: {result.stderr}")

    def tags(self) -> dict[str, str]:
        """Every marketplace tag and the commit it names."""
        lines = self.marketplace(
            "for-each-ref", "--format=%(refname:short) %(objectname) %(*objectname)", "refs/tags"
        ).splitlines()
        named = {}
        for line in lines:
            name, direct, peeled = (line.split(" ") + [""])[:3]
            named[name] = peeled or direct
        return named

    def tag_serves(self, tag: str) -> tuple[str, str, str]:
        """(marketplace name, codex ref, claude ref) the catalogs inside the tag name."""
        return self.served(f"refs/tags/{tag}^{{commit}}")

    def tree(self, revision: str) -> str:
        return self.marketplace("rev-parse", f"{revision}:plugins/unica").strip()

    def heads(self) -> dict[str, str]:
        return {branch: self.marketplace("rev-parse", branch) for branch in sorted(self.branches())}

    def plugin_version(self, branch: str) -> str:
        versions = [
            json.loads(self.marketplace("show", f"{branch}:plugins/unica/{manifest}/plugin.json"))["version"]
            for manifest in (".codex-plugin", ".claude-plugin", ".zcode-plugin")
        ]
        self.assertEqual(len(set(versions)), 1, versions)
        return versions[0]

    def change_main(self, message: str, edit) -> None:
        """Commit an unrelated maintenance change to the marketplace main branch."""
        work = self.root / f"main-{self.runs}-{abs(hash(message))}"
        self.git("clone", "-q", "-b", "main", str(self.root / "marketplace.git"), str(work))
        edit(work)
        self.git("add", "-A", cwd=work)
        self.git("commit", "-q", "-m", message, cwd=work)
        self.git("push", "-q", "origin", "main", cwd=work)

    def lock_main(self) -> Path:
        """An update hook refuses main while the returned flag exists.

        The hook judges each ref on its own, as a branch protection does: a
        push that is not atomic would still move every other ref it carries.
        """
        flag = self.root / "main-locked"
        hook = self.root / "marketplace.git" / "hooks" / "update"
        hook.write_text(
            "#!/bin/sh\n"
            f'if [ "$1" = refs/heads/main ] && [ -f "{flag}" ]; then echo "main is locked" >&2; exit 1; fi\n',
            encoding="utf-8",
        )
        hook.chmod(0o755)
        flag.touch()
        return flag

    def test_a_candidate_reaches_only_the_next_channel(self) -> None:
        """rule: INV.PKG.STABLE-CATALOG-RELEASES-ONLY"""
        main_before = self.marketplace("rev-parse", "main")

        self.release("v0.13.0-rc.3", "next")

        self.assertEqual(self.marketplace("rev-parse", "main"), main_before)
        self.assertEqual(self.served("main"), ("unica", "v0.12.3", "v0.12.3"))
        self.assertEqual(self.served("next"), ("unica-next", "v0.13.0-rc.3", "v0.13.0-rc.3"))
        self.assertEqual(self.plugin_version("next"), "0.13.0-rc.3")
        self.assert_dsh_release("next", "v0.13.0-rc.3")
        # Канал рождается копией основного, а не пустым: до первого кандидата
        # его подписчики получают действующий стабильный выпуск.
        history = self.marketplace("log", "--format=%s", "next").splitlines()
        self.assertIn("next: start from main at v0.12.3", history)

    def test_a_release_reaches_both_channels_after_its_candidate(self) -> None:
        """rule: INV.PKG.NEXT-CHANNEL-NOT-OLDER"""
        self.release("v0.13.0-rc.3", "next")
        self.release("v0.13.0", "stable")

        self.assertEqual(self.served("main"), ("unica", "v0.13.0", "v0.13.0"))
        self.assertEqual(self.served("next"), ("unica-next", "v0.13.0", "v0.13.0"))
        # next carries the bytes it serves, so its tree passes the same checks as main.
        self.assertEqual(self.plugin_version("next"), "0.13.0")
        for branch, name in (("main", "unica"), ("next", "unica-next")):
            with self.subTest(branch=branch):
                catalog = json.loads(self.marketplace("show", f"{branch}:.zcode-plugin/marketplace.json"))
                self.assertEqual(catalog["name"], name)
                self.assertEqual(catalog["plugins"][0]["source"]["ref"], "v0.13.0")
        self.assert_dsh_release("main", "v0.13.0")
        self.assert_dsh_release("next", "v0.13.0")

    def test_a_stable_release_opens_the_next_channel_when_none_exists(self) -> None:
        """rule: INV.PKG.NEXT-CHANNEL-NOT-OLDER"""
        self.release("v0.12.4", "stable")

        self.assertEqual(self.served("main"), ("unica", "v0.12.4", "v0.12.4"))
        self.assertEqual(self.served("next"), ("unica-next", "v0.12.4", "v0.12.4"))

    def test_an_older_stable_release_leaves_the_newer_candidate_in_next(self) -> None:
        """rule: INV.PKG.NEXT-CHANNEL-NOT-OLDER"""
        self.release("v0.13.0", "stable")
        self.release("v0.14.0-rc.1", "next")
        self.release("v0.13.1", "stable")

        self.assertEqual(self.served("main"), ("unica", "v0.13.1", "v0.13.1"))
        self.assertEqual(self.served("next"), ("unica-next", "v0.14.0-rc.1", "v0.14.0-rc.1"))
        self.assert_dsh_release("main", "v0.13.1")
        self.assert_dsh_release("next", "v0.14.0-rc.1")

    def test_a_candidate_older_than_a_served_release_is_refused(self) -> None:
        self.release("v0.13.0", "stable")
        before = {branch: self.marketplace("rev-parse", branch) for branch in ("main", "next")}

        result = self.run_step(STAGE_STEP, "v0.13.0-rc.4", "next")

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("older than v0.13.0", result.stderr)
        self.assertEqual({branch: self.marketplace("rev-parse", branch) for branch in before}, before)

    def test_a_rerun_of_a_completed_publication_changes_nothing(self) -> None:
        """rule: INV.PKG.MARKETPLACE-TAG-IS-PUBLISHED-CATALOG"""
        for tag, channel in (("v0.13.0-rc.3", "next"), ("v0.13.0", "stable")):
            with self.subTest(tag=tag):
                self.release(tag, channel)
                before = (self.heads(), self.tags())

                self.release(tag, channel)

                self.assertEqual((self.heads(), self.tags()), before)

    def test_a_stale_stable_release_is_refused_at_stage(self) -> None:
        self.release("v0.13.0", "stable")
        before = self.heads()

        result = self.run_step(STAGE_STEP, "v0.12.4", "stable")

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("older than v0.13.0", result.stderr)
        self.assertEqual(self.heads(), before)

    def test_a_candidate_older_than_next_is_refused_at_stage(self) -> None:
        # main still serves v0.12.3: only the check against next stops rc.2.
        self.release("v0.13.0-rc.3", "next")
        before = self.heads()

        result = self.run_step(STAGE_STEP, "v0.13.0-rc.2", "next")

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("older than v0.13.0-rc.3", result.stderr)
        self.assertEqual(self.heads(), before)

    def test_next_main_and_the_tag_move_in_one_push_and_a_rerun_completes_the_release(self) -> None:
        """
        rule: INV.PKG.MARKETPLACE-TAG-IS-PUBLISHED-CATALOG
        rule: INV.PKG.NEXT-CHANNEL-NOT-OLDER
        """
        self.release("v0.13.0-rc.3", "next")
        for step in (STAGE_STEP, ANCHOR_STEP):
            self.assertEqual(self.run_step(step, "v0.13.0", "stable").returncode, 0)
        flag = self.lock_main()

        failed = self.run_step(PROMOTE_STEP, "v0.13.0", "stable")

        self.assertNotEqual(failed.returncode, 0)
        # The push is atomic: a refused main leaves next and the tag where they
        # were, so next never falls behind main and no tag exists without the
        # catalog that names it.
        self.assertEqual(self.served("next"), ("unica-next", "v0.13.0-rc.3", "v0.13.0-rc.3"))
        self.assertEqual(self.served("main"), ("unica", "v0.12.3", "v0.12.3"))
        self.assert_dsh_release("next", "v0.13.0-rc.3")
        self.assertNotIn("index.json", self.marketplace("ls-tree", "--name-only", "main").splitlines())
        self.assertNotIn("v0.13.0", self.tags())

        flag.unlink()
        rerun = self.run_step(PROMOTE_STEP, "v0.13.0", "stable")

        self.assertEqual(rerun.returncode, 0, rerun.stderr)
        self.assertEqual(self.served("main"), ("unica", "v0.13.0", "v0.13.0"))
        self.assertEqual(self.served("next"), ("unica-next", "v0.13.0", "v0.13.0"))
        self.assertEqual(self.tags()["v0.13.0"], self.marketplace("rev-parse", "main").strip())

    def test_the_release_tag_is_the_published_catalog(self) -> None:
        # Тег vX называет коммит продвижения: поставивший по --ref vX получает
        # каталог, который называет vX, а не предыдущий выпуск.
        """rule: INV.PKG.MARKETPLACE-TAG-IS-PUBLISHED-CATALOG"""
        for tag, channel, home, name in (
            ("v0.13.0-rc.3", "next", "next", "unica-next"),
            ("v0.13.0", "stable", "main", "unica"),
        ):
            with self.subTest(tag=tag):
                self.release(tag, channel)
                tags = self.tags()

                self.assertEqual(tags[tag], self.marketplace("rev-parse", home).strip())
                self.assertEqual(self.tag_serves(tag), (name, tag, tag))
                self.assertEqual(self.tree(f"refs/tags/{tag}^{{commit}}"), self.tree(self.staging_sha))
                # The install checks resolved the anchor on the staging commit,
                # whose catalogs still name the previous release.
                self.assertEqual(tags[f"candidate-{tag}"], self.staging_sha)
                self.assertNotEqual(self.tag_serves(f"candidate-{tag}")[1], tag)

    def test_a_stable_release_kept_out_of_next_is_tagged_on_main(self) -> None:
        """rule: INV.PKG.MARKETPLACE-TAG-IS-PUBLISHED-CATALOG"""
        self.release("v0.13.0", "stable")
        self.release("v0.14.0-rc.1", "next")
        self.release("v0.13.1", "stable")

        tags = self.tags()
        self.assertEqual(tags["v0.13.1"], self.marketplace("rev-parse", "main").strip())
        self.assertEqual(self.tag_serves("v0.13.1"), ("unica", "v0.13.1", "v0.13.1"))
        self.assertEqual(tags["v0.14.0-rc.1"], self.marketplace("rev-parse", "next").strip())

    def test_install_checks_resolve_the_candidate_anchor(self) -> None:
        """rule: INV.PKG.MARKETPLACE-TAG-IS-PUBLISHED-CATALOG"""
        for tag, channel, name in (("v0.13.0-rc.3", "next", "unica-next"), ("v0.13.0", "stable", "unica")):
            for step in (FRESH_CATALOG_STEP, UPGRADE_CATALOG_STEP):
                with self.subTest(tag=tag, job=step[0]):
                    result = self.run_step(step, tag, channel)

                    self.assertEqual(result.returncode, 0, result.stderr)
                    candidate = self.root / f"run-{self.runs}" / "candidate"
                    for path in (CODEX, CLAUDE):
                        catalog = json.loads((candidate / path).read_text(encoding="utf-8"))
                        self.assertEqual(catalog["name"], name)
                        self.assertEqual(catalog["plugins"][0]["source"]["ref"], f"candidate-{tag}")

    def test_a_tag_left_on_the_staging_commit_is_kept_and_the_catalog_completes(self) -> None:
        # До 0.13.0-rc.6 тег vX ставился на коммит stage. Повтор такого выпуска
        # тег не двигает: деревья плагина совпали — продвигаются одни ветки.
        """rule: INV.PKG.MARKETPLACE-TAG-IS-PUBLISHED-CATALOG"""
        for step in (STAGE_STEP, ANCHOR_STEP):
            self.assertEqual(self.run_step(step, "v0.13.0-rc.3", "next").returncode, 0)
        self.marketplace("tag", "-a", "v0.13.0-rc.3", self.staging_sha, "-m", "Unica v0.13.0-rc.3")

        result = self.run_step(PROMOTE_STEP, "v0.13.0-rc.3", "next")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.tags()["v0.13.0-rc.3"], self.staging_sha)
        self.assertEqual(self.served("next"), ("unica-next", "v0.13.0-rc.3", "v0.13.0-rc.3"))

    def test_an_anchor_with_other_bytes_stops_the_install_checks(self) -> None:
        # Якорь не двигается: повтор с якорем на чужих байтах — отказ, а не
        # проверка установки по не тем байтам.
        """rule: INV.PKG.MARKETPLACE-TAG-IS-PUBLISHED-CATALOG"""
        self.release("v0.13.0-rc.3", "next")
        self.assertEqual(self.run_step(STAGE_STEP, "v0.13.0-rc.4", "next").returncode, 0)
        self.marketplace("tag", "-a", "candidate-v0.13.0-rc.4", "v0.13.0-rc.3^{commit}", "-m", "stale")
        before = (self.heads(), self.tags())

        result = self.run_step(ANCHOR_STEP, "v0.13.0-rc.4", "next")

        self.assertNotEqual(result.returncode, 0)
        self.assertEqual((self.heads(), self.tags()), before)

    def test_a_push_refused_once_is_rebuilt_and_published(self) -> None:
        """rule: INV.PKG.MARKETPLACE-TAG-IS-PUBLISHED-CATALOG"""
        self.release("v0.13.0-rc.3", "next")
        for step in (STAGE_STEP, ANCHOR_STEP):
            self.assertEqual(self.run_step(step, "v0.13.0", "stable").returncode, 0)
        # The first push is refused whole; the step itself must rebuild and
        # publish on its second pass, without a rerun of the job.
        flag = self.root / "refuse-once"
        flag.touch()
        hook = self.root / "marketplace.git" / "hooks" / "pre-receive"
        hook.write_text(
            f'#!/bin/sh\nif [ -f "{flag}" ]; then rm -f "{flag}"; echo "refused once" >&2; exit 1; fi\n',
            encoding="utf-8",
        )
        hook.chmod(0o755)

        result = self.run_step(PROMOTE_STEP, "v0.13.0", "stable")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("refused once", result.stderr)
        self.assertEqual(self.served("main"), ("unica", "v0.13.0", "v0.13.0"))
        self.assertEqual(self.served("next"), ("unica-next", "v0.13.0", "v0.13.0"))
        self.assertEqual(self.tags()["v0.13.0"], self.marketplace("rev-parse", "main").strip())
        self.assertEqual(self.tag_serves("v0.13.0"), ("unica", "v0.13.0", "v0.13.0"))

    def test_a_candidate_overtaken_before_promote_leaves_next_alone(self) -> None:
        # Гонка: к promote кандидата rc.4 next уже раздаёт rc.5. Опоздавший
        # кандидат не откатывает канал и не получает тега.
        """rule: INV.PKG.NEXT-CHANNEL-NOT-OLDER"""
        self.release("v0.13.0-rc.3", "next")
        for step in (STAGE_STEP, ANCHOR_STEP):
            self.assertEqual(self.run_step(step, "v0.13.0-rc.4", "next").returncode, 0)
        late_staging = self.staging_sha
        self.release("v0.13.0-rc.5", "next")
        before = (self.heads(), self.tags())
        self.staging_sha = late_staging

        result = self.run_step(PROMOTE_STEP, "v0.13.0-rc.4", "next")

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("next already serves a release newer than v0.13.0-rc.4", result.stderr)
        self.assertEqual((self.heads(), self.tags()), before)
        self.assertEqual(self.served("next"), ("unica-next", "v0.13.0-rc.5", "v0.13.0-rc.5"))

    def test_a_release_tag_with_other_bytes_stops_the_publication(self) -> None:
        # Опубликованный тег не двигается: тот же номер с другими байтами —
        # сожжённая версия, а не повтор.
        """rule: INV.PKG.MARKETPLACE-TAG-IS-PUBLISHED-CATALOG"""
        self.release("v0.13.0-rc.3", "next")
        self.assertEqual(self.run_step(STAGE_STEP, "v0.13.0-rc.4", "next").returncode, 0)
        self.marketplace("tag", "-a", "v0.13.0-rc.4", "v0.13.0-rc.3^{commit}", "-m", "burnt")
        before = (self.heads(), self.tags())

        for step in (ANCHOR_STEP, PROMOTE_STEP):
            with self.subTest(job=step[0]):
                result = self.run_step(step, "v0.13.0-rc.4", "next")

                self.assertNotEqual(result.returncode, 0)
                self.assertEqual((self.heads(), self.tags()), before)

    def test_next_follows_main_outside_the_served_plugin(self) -> None:
        # The marketplace checks its branches with the scripts and workflows
        # the branch carries; next must not keep the ones it was born with.
        def checks(version: str, *, retired: bool) -> Callable[[Path], None]:
            def edit(work: Path) -> None:
                (work / "checks").mkdir(exist_ok=True)
                (work / "checks" / "verify.txt").write_text(version, encoding="utf-8")
                retired_file = work / "checks" / "retired.txt"
                if retired:
                    retired_file.unlink(missing_ok=True)
                else:
                    retired_file.write_text("old", encoding="utf-8")
            return edit

        self.change_main("add checks", checks("v1", retired=False))
        self.release("v0.13.0-rc.3", "next")
        self.change_main("update checks", checks("v2", retired=True))

        # A candidate is staged, tagged and checked on a tree that already follows main.
        staged = self.run_step(STAGE_STEP, "v0.13.0-rc.4", "next")
        self.assertEqual(staged.returncode, 0, staged.stderr)
        output = (self.root / f"run-{self.runs}" / "github-output").read_text(encoding="utf-8")
        staging_sha = output.split("staging_sha=", 1)[1].split()[0]
        self.assertEqual(self.marketplace("show", f"{staging_sha}:checks/verify.txt"), "v2")
        self.assertNotIn("checks/retired.txt", self.marketplace("ls-tree", "-r", "--name-only", staging_sha))
        self.assert_dsh_release("next", "v0.13.0-rc.3")
        anchored = self.run_step(ANCHOR_STEP, "v0.13.0-rc.4", "next")
        self.assertEqual(anchored.returncode, 0, anchored.stderr)
        promoted = self.run_step(PROMOTE_STEP, "v0.13.0-rc.4", "next")
        self.assertEqual(promoted.returncode, 0, promoted.stderr)
        self.assert_dsh_release("next", "v0.13.0-rc.4")

        # A stable release stages on main only, so promote alone brings next along.
        self.change_main("update checks again", checks("v3", retired=True))
        self.release("v0.13.0", "stable")

        self.assertEqual(self.marketplace("show", "next:checks/verify.txt"), "v3")
        self.assertEqual(self.served("next"), ("unica-next", "v0.13.0", "v0.13.0"))
        self.assertEqual(self.plugin_version("next"), "0.13.0")
        self.assertEqual(self.served("main"), ("unica", "v0.13.0", "v0.13.0"))

    def test_host_catalogs_that_disagree_stop_the_publication(self) -> None:
        self.release("v0.13.0-rc.3", "next")
        work = self.root / "tamper"
        self.git("clone", "-q", "-b", "next", str(self.root / "marketplace.git"), str(work))
        claude = work / CLAUDE
        catalog = json.loads(claude.read_text(encoding="utf-8"))
        catalog["plugins"][0]["source"]["ref"] = "v0.12.3"
        claude.write_text(json.dumps(catalog), encoding="utf-8")
        self.git("commit", "-q", "-am", "diverge", cwd=work)
        self.git("push", "-q", "origin", "next", cwd=work)
        before = self.marketplace("rev-parse", "next")

        result = self.run_step(PROMOTE_STEP, "v0.13.0-rc.4", "next")

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("host catalogs disagree", result.stderr)
        self.assertEqual(self.marketplace("rev-parse", "next"), before)
        self.assertEqual(self.branches(), {"main", "next"})


if __name__ == "__main__":
    unittest.main()
