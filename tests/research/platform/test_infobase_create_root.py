"""Создание файловой базы из XML в корне проекта на установленной платформе 1С."""

from tests.research.platform import test_infobase_create_then_push as platform_test


class InfobaseCreateRoot(platform_test.InfobaseProject):
    source_path = ""

    def test_create_from_workspace_root_ignores_service_files(self) -> None:
        # rule: INV.WIRE.INFOBASE-CREATE-RECREATES-BY-CHOICE
        database = self.database / "1Cv8.1CD"
        preview = self.client.run("infobase.create", {}, dry_run=True)["structuredContent"]
        self.assertIs(preview["ok"], True, preview)
        self.assertIs(preview["data"]["plan"]["initializesSources"], True)
        self.assertEqual(preview["data"]["plan"]["sourceSet"], "main")
        self.assertFalse(database.exists())

        created = self.client.run("infobase.create", {})["structuredContent"]
        self.assertIs(created["ok"], True, created)
        self.assertIs(created["data"]["initializesSources"], True)
        self.assertEqual(created["data"]["sourceSet"], "main")
        self.assertTrue(database.is_file())

        for directory in (".build", "build", ".work"):
            marker = self.workspace / directory / "service.txt"
            marker.parent.mkdir(exist_ok=True)
            marker.write_text("service data", encoding="utf-8")
        self.assert_push_skipped("push after service changes")
        self.assert_edit_applied()
        self.assert_push_skipped("push after applying the edit")

        for dry_run in (True, False):
            rejected = self.client.run("infobase.create", {}, dry_run=dry_run)["structuredContent"]
            self.assertIs(rejected["ok"], False, rejected)
            self.assertEqual(rejected["diagnostics"][0]["code"], "invalid_state", rejected)
            self.assertEqual(rejected["diagnostics"][0]["outcome"], "needsHuman", rejected)

    def assert_push_skipped(self, step: str) -> None:
        result = self.client.run("push", {"sourceSet": "main"})
        self.assert_ok(step, result)
        self.assertEqual(platform_test.main_step(result)["mode"], "skipped", result)
