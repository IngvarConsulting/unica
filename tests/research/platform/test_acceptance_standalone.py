"""Приёмка S-3725 на Mac arm64 через MCP и закреплённый v8-runner.

UNICA_STANDALONE_PLATFORM_BUILD задаёт установленную сборку 1С.
База создаётся в каталоге теста. Путь к пользовательской ИБ тест не принимает.
"""
from __future__ import annotations

import http.client
import json
import os
import platform
import shutil
import unittest
from contextlib import closing
from pathlib import Path
from urllib.parse import urlsplit

from scripts.ci.prepared_binary import ensure_binary
from scripts.ci.temp_tree import temp_tree
from tests.ci.acceptance_controls import capture_values, content_mismatches, load_acceptance_corpus, tool_result
from tests.ci.acceptance_platform import configure_workspace, run_operation
from tests.ci.acceptance_profiles import (
    REPO, STANDALONE_PROFILE, completed_delivery_call, isolated_environment, select_profile, stage_tools,
)

BUILD_ENV = "UNICA_STANDALONE_PLATFORM_BUILD"


class StandaloneCase(unittest.TestCase):
    def check_dictionary(self, server, wire, version):
        result = tool_result(server.call("unica.run", wire[0]["args"]))
        self.assertIs(result["ok"], True)
        operations = {row["op"]: row for row in result["data"]["operations"]}
        requests = [step["args"] for step in wire[1:]]
        names = {args["op"] for args in requests}
        # Only the pre-#882 pin is expected to lack this capability. A regression
        # on a subsequent release must fail before creating the test database.
        if version == "0.19.14":
            self.assertTrue(names.isdisjoint(operations), "unsupported runner advertised standalone")
            for op in sorted(names):
                args = next(args for args in requests if args["op"] == op and not args.get("dryRun"))
                refusal = tool_result(server.call("unica.run", args))
                self.assertIs(refusal["ok"], False)
                self.assertEqual(refusal["diagnostics"][0]["code"], "unsupported_operation")
                self.assertNotIn("url", refusal.get("data") or {})
            self.skipTest(f"v8-runner/{version}: standalone operations unavailable, no server started")
        self.assertFalse(names - operations.keys(), f"missing standalone operations in v8-runner/{version}")
        for op in names:
            row = operations[op]
            self.assertEqual(row["support"]["adapter"], f"v8-runner/{version}")
            self.assertEqual(row["support"]["supportedInfobases"], ["origin"])
            self.assertEqual(row["effects"], [] if op == "standalone.status" else ["standaloneServer"])
            self.assertIs(row["dryRunRequired"], op != "standalone.status")
            self.assertEqual(row["support"]["supportedArgs"], row["argsSchema"])
            self.assertIs(row["argsSchema"]["additionalProperties"], False)
            debug = op in {"standalone.start", "standalone.restart"}
            self.assertEqual("debug" in row["argsSchema"]["properties"], debug)
        return result

    def check_page(self, url):
        self.assertRegex(url, r"\Ahttp://127\.0\.0\.1:[1-9][0-9]{0,4}/\Z")
        with closing(http.client.HTTPConnection("127.0.0.1", urlsplit(url).port, timeout=5)) as client:
            client.request("GET", "/")
            with client.getresponse() as page:
                self.assertEqual(page.status, 200)
                self.assertEqual(page.headers.get_content_type(), "text/html")
                self.assertIn(b"<html", page.read(8192).lower())

    @unittest.skipUnless(
        platform.system() == "Darwin" and platform.machine() == "arm64" and os.environ.get(BUILD_ENV),
        f"opt-in macOS arm64 1C: set {BUILD_ENV}",
    )
    def test_pinned_runner_standalone(self):
        from tests.ci.test_acceptance_scenarios import DeliveredAcceptanceServer, classify

        build = os.environ[BUILD_ENV]
        self.assertRegex(build, r"\A\d+\.\d+\.\d+\.\d+\Z")
        ensure_binary(REPO)
        corpus = select_profile(load_acceptance_corpus(), STANDALONE_PROFILE)
        scenario, = corpus["scenarios"]
        wire = scenario["wire"]
        with temp_tree("unica-standalone-") as raw:
            root = Path(raw).resolve()
            plugin = stage_tools(root / "plugin", ("v8-runner",))
            manifest = json.loads((plugin / "third-party/manifest.json").read_text(encoding="utf-8"))
            workspace = root / "workspace"
            shutil.copytree(REPO / scenario["workspace"], workspace)
            self.assertFalse((workspace / "ib").exists())
            configure_workspace(workspace, build)

            def connect(name):
                state = root / name
                state.mkdir()
                env = isolated_environment(plugin, state)
                env.pop("UNICA_CACHE_DIR", None)
                return DeliveredAcceptanceServer(workspace, state, corpus["protocolVersion"], env)

            with closing(connect("prepare")) as server:
                dictionary = self.check_dictionary(server, wire, manifest["tools"][0]["version"])
                run_operation(server, "infobase.create", {}, "create disposable file infobase")
            self.assertTrue((workspace / "ib/1Cv8.1CD").is_file())
            (workspace / "v8project.local.yaml").write_text(
                "infobases:\n  origin:\n    standalone:\n      managed:\n        name: demo\n        db-path: ib\n",
                encoding="utf-8",
            )
            context = {"captures": capture_values(wire[0], dictionary, workspace, {})}
            may_be_running = False
            try:
                # The repeated start runs in a new MCP process with an independent daemon.
                for name, steps in [("first", wire[1:5]), ("reconnected", wire[5:])]:
                    with closing(connect(name)) as server:
                        for step in steps:
                            args = step["args"]
                            op = args["op"]
                            # Cleanup also covers accidental starts during status or preview.
                            may_be_running = True
                            response = completed_delivery_call(
                                server, step["tool"], args, op, retry_pending_index=False,
                            )
                            actual, note = classify(response, context)
                            self.assertIn(actual, step["expect"], f"{op}: {note}")
                            result = tool_result(response)
                            self.assertEqual(content_mismatches(step, result, actual, note, workspace, context), [], op)
                            context["captures"] = capture_values(step, result, workspace, context)
                            if result["data"].get("httpReady"):
                                self.check_page(result["data"]["url"])
                            may_be_running = result["data"]["state"] != "not_running"
            finally:
                if may_be_running:
                    with closing(connect("cleanup")) as server:
                        run_operation(server, "standalone.stop", {}, "stop only the disposable server")
