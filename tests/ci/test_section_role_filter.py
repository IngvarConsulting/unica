"""Отбор разделов в Конфигураторе 8.3.27.2490 на выгрузке RoleCheck (#3174)."""
from pathlib import Path
import shutil
import tempfile
import unittest
import xml.etree.ElementTree as ET

from scripts.ci.prepared_binary import ensure_binary
from scripts.ci.temp_tree import remove_tree
from tests.ci.acceptance_controls import tool_result
from tests.ci.acceptance_profiles import isolated_environment
from tests.ci.test_acceptance_scenarios import AcceptanceServer, REPO_ROOT

MEDIUM = ("SectionFilterTests",)
FIXTURE = REPO_ROOT / "tests/fixtures/acceptance/workspace-role-filter"


def files(root: Path):
    return {p.relative_to(root): p.read_bytes() for p in root.rglob("*") if p.is_file()}


class SectionFilterTests(unittest.TestCase):
    def test_sections_match_configurator(self):
        """rule: INV.SOURCE.INTERFACE-ORDER-MEMBERSHIP"""
        ensure_binary(REPO_ROOT)
        root = Path(tempfile.mkdtemp()).resolve()
        self.addCleanup(remove_tree, root, 30)
        workspace = shutil.copytree(FIXTURE, root / "workspace")
        before = files(workspace)
        interface = ET.fromstring(before[Path("src/Ext/CommandInterface.xml")])
        alpha = interface.find(".//{*}Subsystem[@name='Subsystem.Alpha']/{*}Visibility/{*}Common")
        self.assertIsNotNone(alpha)
        self.assertEqual(alpha.text, "false")
        state = root / "state"
        state.mkdir()
        server = AcceptanceServer(
            workspace, state, "2025-11-25", isolated_environment(REPO_ROOT / "plugins/unica", state)
        )
        self.addCleanup(server.close)

        def view(**args):
            result = tool_result(server.call("unica.view", args))
            self.assertTrue(result and result["ok"], result)
            return result

        def rows(at):
            args = {"at": at, "limit": 2}
            while True:
                page = view(**args)
                yield from page["data"]["items"]
                if "cursor" not in page:
                    break
                args["cursor"] = page["cursor"]

        config = view(at=view()["next"][0]["args"]["at"])["data"]
        branches = {b["at"].split(":")[-1]: b["at"] for b in config["branches"]}
        top = {row["title"]: row["at"] for row in rows(branches["Subsystem"])}
        order = config["props"]["interface"]["subsystemOrder"]
        self.assertNotIn(top["Extra"], order)
        ordered = dict.fromkeys([*order, *top.values()])
        included = [at for at in ordered if view(at=at)["data"]["props"]["IncludeInCommandInterface"] == "true"]
        grants = {}
        for role in rows(branches["Role"]):
            rights = view(at=role["at"])["data"]["branches"]
            branch = next(b["at"] for b in rights if b["at"].endswith(".Right"))
            grants[role["title"]] = {
                top[r["title"]] for r in rows(branch)
                if r["props"]["objectKind"] == "Subsystem" and r["title"] in top
                and r["props"]["allowedCount"] == 1
            }

        # Эталон снят в редакторе командного интерфейса. У Alpha снята видимость,
        # у Hidden есть View, но отключено включение в командный интерфейс.
        self.assertIn(top["Hidden"], grants["First"])
        cases = {
            (): ["Delta", "Beta", "Alpha", "NoneRight", "Extra"],
            ("First",): ["Alpha", "Extra"],
            ("First", "Second"): ["Beta", "Alpha", "Extra"],
            ("First", "Second", "Third"): ["Delta", "Beta", "Alpha", "Extra"],
        }
        for selected, expected in cases.items():
            with self.subTest(roles=selected):
                actual = [at for at in included if not selected or any(at in grants[r] for r in selected)]
                self.assertEqual(actual, [top[name] for name in expected])
        self.assertEqual(files(workspace), before)
