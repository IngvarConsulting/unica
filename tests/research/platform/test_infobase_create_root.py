"""Создание файловой базы из XML в корне проекта на установленной платформе 1С."""

import os
import shutil
import tempfile
import time
import unittest
from pathlib import Path

from tests.research.platform import test_infobase_create_then_push as platform_test


@unittest.skipUnless(
    os.environ.get("UNICA_BIN") and os.environ.get("UNICA_PLATFORM_BUILD"),
    "нужны UNICA_BIN и UNICA_PLATFORM_BUILD",
)
class InfobaseCreateRoot(unittest.TestCase):
    def test_create_from_workspace_root_ignores_service_files(self) -> None:
        # rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
        root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        workspace = root / "project"
        shutil.copytree(platform_test.FIXTURE, workspace)
        (workspace / "v8project.yaml").write_text(
            "workPath: .work\n"
            "format: DESIGNER\n"
            "tools:\n"
            "  platform:\n"
            f"    version: '{os.environ['UNICA_PLATFORM_BUILD']}'\n"
            "  designer_agent:\n"
            "    live: false\n"
            "source-set:\n"
            "  - name: main\n"
            "    type: CONFIGURATION\n"
            "    path: ''\n",
            encoding="utf-8",
        )
        (workspace / "v8project.local.yaml").write_text(
            "infobases:\n  origin:\n    connection: File=build/ib\n", encoding="utf-8"
        )
        (workspace / "build").mkdir()
        database = workspace / "build" / "ib" / "1Cv8.1CD"
        state = root / "state"
        state.mkdir()
        client = platform_test.McpClient(Path(os.environ["UNICA_BIN"]).resolve(), workspace, state)
        self.addCleanup(self.wait_for_shutdown, state)
        self.addCleanup(client.close)
        client.initialize(platform_test.PROTOCOL_VERSION)

        preview = client.run("infobase.create", {}, dry_run=True)["structuredContent"]
        self.assertIs(preview["ok"], True, preview)
        self.assertIs(preview["data"]["plan"]["initializesSources"], True)
        self.assertEqual(preview["data"]["plan"]["sourceSet"], "main")
        self.assertFalse(database.exists())

        created = client.run("infobase.create", {})["structuredContent"]
        self.assertIs(created["ok"], True, created)
        self.assertIs(created["data"]["initializesSources"], True)
        self.assertEqual(created["data"]["sourceSet"], "main")
        self.assertTrue(database.is_file())

        for directory in (".build", "build", ".work"):
            marker = workspace / directory / "service.txt"
            marker.parent.mkdir(exist_ok=True)
            marker.write_text("service data", encoding="utf-8")
        unchanged = client.run("push", {"sourceSet": "main"})
        self.assertIs(unchanged["structuredContent"]["ok"], True, unchanged)
        self.assertEqual(platform_test.main_step(unchanged)["mode"], "skipped", unchanged)

        for dry_run in (True, False):
            rejected = client.run("infobase.create", {}, dry_run=dry_run)["structuredContent"]
            self.assertIs(rejected["ok"], False, rejected)
            self.assertEqual(rejected["diagnostics"][0]["code"], "invalid_state", rejected)
            self.assertEqual(rejected["diagnostics"][0]["outcome"], "needsHuman", rejected)

    def wait_for_shutdown(self, state: Path) -> None:
        deadline = time.monotonic() + platform_test.DAEMON_SHUTDOWN_SECONDS
        while any(state.glob("daemon-p5-*/endpoint.json")):
            self.assertLess(time.monotonic(), deadline, "the isolated daemon did not stop")
            time.sleep(0.05)
