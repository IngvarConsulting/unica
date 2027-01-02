"""Read the actual MCP task after a synthetic test run. The source corpus forbids unica.run."""
from collections import Counter
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import platform
import subprocess
import unittest
import xml.etree.ElementTree as ET

from scripts.ci.prepared_binary import ensure_binary
from scripts.ci.temp_tree import temp_tree
from tests.ci.acceptance_controls import load_corpus, tool_result
from tests.ci.acceptance_profiles import (
    ACCEPTANCE_ROOT, REPO, completed_delivery_call, host_target, isolated_environment, tools_builder,
)
from tests.ci.test_acceptance_scenarios import AcceptanceServer

MEDIUM = ("YaxunitResultsTests",)


def install_test_runner(workspace):
    lock = tools_builder().load_lock(REPO / "plugins/unica/third-party/tools.lock.json")
    target = host_target(lock, platform.system(), platform.machine())
    version = next(tool["version"] for tool in lock["tools"] if tool["name"] == "v8-runner")
    plugin = workspace / "plugins/unica"
    relative = Path("bin") / target / ("v8-runner" + lock["targets"][target]["exe"])
    binary = plugin / relative
    binary.parent.mkdir(parents=True)
    (plugin / "third-party").mkdir()
    source = ACCEPTANCE_ROOT / "runner-probes/yaxunit-results.rs"
    subprocess.run([os.environ.get("RUSTC", "rustc"), "--edition=2021", str(source), "-o", str(binary)],
                   check=True, timeout=60)

    checksum = hashlib.sha256(binary.read_bytes()).hexdigest()
    manifest = {"sourceManifest": False, "tools": [{
        "name": "v8-runner", "version": version,
        "binaries": {target: {"binaryPath": relative.as_posix(), "sha256": checksum}},
    }]}
    (plugin / "third-party/manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    return plugin


class YaxunitResultsTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        ensure_binary(REPO)

    def test_module_and_all_keep_the_mixed_report(self):
        protocol = load_corpus(ACCEPTANCE_ROOT / "scenario-corpus.json")["protocolVersion"]
        with temp_tree("unica-yaxunit-") as raw:
            root = Path(raw).resolve()
            workspace, state = root / "workspace", root / "state"
            workspace.mkdir()
            state.mkdir()
            (workspace / "v8project.yaml").write_text(
                "format: DESIGNER\nsource-set: []\nworkPath: .build/runner-tests\n", encoding="utf-8")
            plugin = install_test_runner(workspace)
            environment = isolated_environment(plugin, state)
            with closing(AcceptanceServer(workspace, state, protocol, environment)) as server:
                dictionary = self.run_operation(server, {})
                self.assertIn("test.yaxunit", [row["op"] for row in dictionary["operations"]])
                for scope, total in [({"mode": "module", "module": "Suite"}, 86), ({"mode": "all"}, 1100)]:
                    with self.subTest(scope=scope):
                        self.check_selection(server, workspace, scope, total)

                for module in ("Counts", "Mismatch", "TooLarge"):
                    with self.subTest(module=module):
                        self.check_refusal(server, module)

    def check_refusal(self, server, module):
        scope = {"mode": "module", "module": module}
        call = {"op": "test.yaxunit", "dryRun": False,
                "args": {"infobase": "qa", "sourceSet": "Tests", "scope": scope}}
        response = completed_delivery_call(server, "unica.run", call, "test.yaxunit",
                                           retry_pending_index=False)
        result = tool_result(response)
        self.assertIsNotNone(result)
        self.assertFalse(result["ok"])
        if module == "TooLarge":
            self.assertEqual(result["diagnostics"][0]["code"], "result_too_large")
            self.assertEqual(result["data"]["limitBytes"], 8 * 1024 * 1024)
            self.assertGreater(result["data"]["resultBytes"], result["data"]["limitBytes"])
        else:
            self.assertEqual(result["diagnostics"][0]["code"], "invalid_result")
            self.assertIsNone(result["data"]["junit"])
            self.assertNotIn("report", result["data"]["result"])

    def run_operation(self, server, arguments):
        response = completed_delivery_call(server, "unica.run", arguments, "test.yaxunit",
                                           retry_pending_index=False)
        result = tool_result(response)
        self.assertIsNotNone(result)
        self.assertTrue(result["ok"], result.get("summary"))
        return result["data"]

    def check_selection(self, server, workspace, scope, total):
        call = {"op": "test.yaxunit", "args": {"infobase": "qa", "sourceSet": "Tests", "scope": scope}}
        preview = self.run_operation(server, {**call, "dryRun": True})
        self.assertIs(preview["providerDispatched"], False)
        self.assertEqual(preview["scope"], scope)

        data = self.run_operation(server, {**call, "dryRun": False})
        report = data["result"]["report"]
        self.assertEqual(data["result"]["error_kind"], "test_failures")
        self.assertEqual(report["summary"], dict(total=total, passed=total - 67, failed=0, errors=64, skipped=3))
        self.assertEqual(report, data["result"]["execution"]["payload"])
        self.assertEqual(data["steps"][0]["name"], "test")
        self.assertEqual(data["warnings"], ["mixed run"])

        file = workspace / ".build/runner-tests/temp/yaxunit/runs" / scope["mode"] / "report.xml"
        xml = file.read_text(encoding="utf-8")
        self.assertEqual(len(xml.encode()) > 1024**2, scope["mode"] == "all")
        self.assertEqual(len(json.dumps(data["result"]).encode()) > 1024**2, scope["mode"] == "module")
        self.assertEqual(data["junit"], xml)
        cases = ET.fromstring(xml).findall("testcase")
        self.assertEqual(len(cases), total)
        expected = [(case.get("name"), case[0].tag.upper() if len(case) else "PASSED") for case in cases]
        self.assertEqual(Counter(status for _, status in expected), Counter(PASSED=total - 67, ERROR=64, SKIPPED=3))
        self.assertEqual(expected, [(row["name"], row["status"]) for row in report["suites"][0]["cases"]])
