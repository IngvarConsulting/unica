from __future__ import annotations

import hashlib
import importlib.util
import io
import json
import os
import stat
import tarfile
import tempfile
import unittest
from pathlib import Path

if __package__:
    from .assessment_engine_fixture import run_windows_engine, windows_engine_bytes
    from .symlink_fixture import symlink_or_skip
else:
    from assessment_engine_fixture import run_windows_engine, windows_engine_bytes
    from symlink_fixture import symlink_or_skip


# Предохранитель call_mcp против зависшего фейка, а не проверяемый срок:
# фейки ниже отвечают сразу или выходят сами, и прогон кончается событием.
MCP_FAKE_FUSE_SECONDS = 60
# Сколько молчит фейк в проверке срока. Срок call_mcp — контракт этой
# проверки; длительность сравнивается с молчанием фейка, а не с машиной:
# без срока вызов длился бы не меньше всего молчания.
SILENT_FAKE_SECONDS = 60


def load_assessment_module():
    module_path = Path(__file__).resolve().parents[2] / "scripts" / "ci" / "release-assessment.py"
    spec = importlib.util.spec_from_file_location("release_assessment", module_path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"failed to load {module_path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def load_bsp_harvest_module():
    module_path = Path(__file__).resolve().parents[2] / "scripts" / "ci" / "harvest-bsp-parity-fixtures.py"
    spec = importlib.util.spec_from_file_location("harvest_bsp_parity_fixtures", module_path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"failed to load {module_path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class ReleaseAssessmentTests(unittest.TestCase):
    def test_runtime_version_comes_from_the_candidate_tool_manifest(self) -> None:
        module = load_assessment_module()
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        runtime = root / "runtime"
        manifest = runtime / "third-party" / "manifest.json"
        manifest.parent.mkdir(parents=True)
        manifest.write_text(
            json.dumps(
                {
                    "schemaVersion": 2,
                    "tools": [
                        {"name": "unica", "version": "0.12.0"},
                        {"name": "bsl-analyzer", "version": "0.2.67"},
                    ],
                }
            ),
            encoding="utf-8",
        )
        run_unica = runtime / "bin" / "linux-x64" / "unica"
        run_unica.parent.mkdir(parents=True)
        run_unica.write_bytes(b"unica")

        self.assertEqual(module.unica_version(run_unica), "0.12.0")

    def test_unica_version_names_the_manifest_that_lacks_the_unica_entry(self) -> None:
        # Манифест есть, записи `unica` нет — так устроен исходный
        # `plugins/unica/third-party/manifest.json` с пустым `tools`. Отказ
        # обязан назвать файл, а не абстрактного «кандидата» (п. 5).
        module = load_assessment_module()
        runtime = Path(self.enterContext(tempfile.TemporaryDirectory()))
        manifest = runtime / "third-party" / "manifest.json"
        manifest.parent.mkdir(parents=True)
        manifest.write_text(json.dumps({"schemaVersion": 2, "tools": []}), encoding="utf-8")
        run_unica = runtime / "bin" / "linux-x64" / "unica"
        run_unica.parent.mkdir(parents=True)
        run_unica.write_bytes(b"unica")

        with self.assertRaisesRegex(SystemExit, r"third-party[/\\]manifest\.json.*unica"):
            module.unica_version(run_unica)

    def test_dry_assessment_declares_separate_p0_lifecycle_outcomes(self) -> None:
        module = load_assessment_module()

        self.assertEqual(
            module.dry_lifecycle_outcomes(),
            {
                name: {
                    "status": "deferred",
                    "supported": False,
                    "evidence": [f"release-assessment:{name}:not-run"],
                }
                for name in (
                    "fresh_install",
                    "upgrade",
                    "offline_prefetch",
                    "restart",
                    "rollback",
                )
            },
        )

    def building_section(self, role: str, provider: str) -> dict:
        """A role whose index is still being built: retryable, not broken."""
        return {
            "role": role,
            "provider": provider,
            "status": "timedOut",
            "termination": {
                "code": "dependencyPending",
                "retryable": True,
                "detailCode": "index_building",
            },
            "hits": [],
            "diagnostics": [],
        }

    def ready_section(self, role: str, provider: str) -> dict:
        return {
            "role": role,
            "provider": provider,
            "status": "empty",
            "termination": None,
            "hits": [],
            "diagnostics": [],
        }

    def failed_section(self, role: str, provider: str) -> dict:
        return {
            "role": role,
            "provider": provider,
            "status": "failed",
            "termination": {"code": "providerFailed", "retryable": False},
            "hits": [],
            "diagnostics": ["index build failed"],
        }

    def search_payload(self, *, symbol: dict | None = None) -> dict:
        return {
            "data": {
                "sections": [
                    symbol or self.building_section("symbol", "bsl-analyzer"),
                    {
                        "role": "lexical",
                        "provider": "git-grep",
                        "status": "empty",
                        "termination": None,
                        "hits": [],
                        "diagnostics": [],
                    },
                ]
            }
        }

    def search_scenario(self, *, status: str, errors: list[str] | None = None) -> dict:
        module = load_assessment_module()
        return module.scenario_result(
            scenario_id="code-search",
            title="search",
            tool="unica.code.search",
            arguments={},
            status=status,
            duration_ms=5,
            blocking=True,
            errors=errors,
        )

    def test_release_gate_requires_exact_v13_compatibility_surface(self) -> None:
        module = load_assessment_module()

        self.assertEqual(
            module.EXPECTED_PUBLIC_TOOLS,
            {
                "unica.view",
                "unica.apply",
                "unica.resolve",
                "unica.search",
                "unica.check",
                "unica.diff",
                "unica.run",
                "unica.docs",
                "unica.dependencies.install",
                "unica.task.get",
                "unica.task.result",
                "unica.task.cancel",
            },
        )

    def write_response_id_mcp(self, path: Path, response_ids: list[int]) -> None:
        path.write_text(
            f"""#!/usr/bin/env python3
from __future__ import annotations

import json
import sys

for raw in sys.stdin:
    message = json.loads(raw)
    if message.get("method") == "initialize":
        print(json.dumps({{
            "jsonrpc": "2.0",
            "id": message["id"],
            "result": {{"serverInfo": {{"name": "unica"}}}},
        }}), flush=True)
        continue
    if "id" not in message:
        continue
    for response_id in {json.dumps(response_ids)}:
        print(json.dumps({{
            "jsonrpc": "2.0",
            "id": response_id,
            "result": {{"content": [{{"type": "text", "text": "ok"}}]}},
        }}), flush=True)
    break
for _raw in sys.stdin:
    pass
""",
            encoding="utf-8",
        )
        path.chmod(path.stat().st_mode | stat.S_IXUSR)

    def write_handshake_error_mcp(self, path: Path) -> None:
        path.write_text(
            """#!/usr/bin/env python3
from __future__ import annotations

import json
import sys

for raw in sys.stdin:
    message = json.loads(raw)
    if message.get("method") == "initialize":
        print(json.dumps({
            "jsonrpc": "2.0",
            "id": message["id"],
            "error": {"code": -32001, "message": "initialize rejected"},
        }), flush=True)
        continue
    if "id" not in message:
        continue
    print(json.dumps({
        "jsonrpc": "2.0",
        "id": message["id"],
        "result": {"content": [{"type": "text", "text": "ok"}]},
    }), flush=True)
""",
            encoding="utf-8",
        )
        path.chmod(path.stat().st_mode | stat.S_IXUSR)

    def write_eof_sensitive_mcp(self, path: Path) -> None:
        path.write_text(
            """#!/usr/bin/env python3
from __future__ import annotations

import json
import sys
import threading
import time

cancelled = threading.Event()
workers = []

def respond(message):
    time.sleep(0.2)
    response = {"jsonrpc": "2.0", "id": message.get("id")}
    if cancelled.is_set():
        response["error"] = {"code": -32800, "message": "request cancelled"}
    else:
        response["result"] = {"content": [{"type": "text", "text": "ok"}]}
    print(json.dumps(response), flush=True)

for raw in sys.stdin:
    message = json.loads(raw)
    if message.get("method") == "initialize":
        print(json.dumps({
            "jsonrpc": "2.0",
            "id": message["id"],
            "result": {"serverInfo": {"name": "unica"}},
        }), flush=True)
        continue
    if "id" not in message:
        continue
    print(json.dumps({"jsonrpc": "2.0", "method": "notifications/progress", "params": {}}), flush=True)
    worker = threading.Thread(target=respond, args=(message,))
    worker.start()
    workers.append(worker)

cancelled.set()
for worker in workers:
    worker.join()
""",
            encoding="utf-8",
        )
        path.chmod(path.stat().st_mode | stat.S_IXUSR)

    def write_fake_mcp(self, path: Path) -> None:
        path.write_text(
            """#!/usr/bin/env python3
from __future__ import annotations

import json
import sys

TOOLS = [
    "unica.view",
    "unica.apply",
    "unica.resolve",
    "unica.search",
    "unica.check",
    "unica.diff",
    "unica.run",
    "unica.docs",
    "unica.dependencies.install",
    "unica.task.get",
    "unica.task.result",
    "unica.task.cancel",
]

for raw in sys.stdin:
    message = json.loads(raw)
    method = message.get("method")
    if "id" not in message:
        continue
    response = {"jsonrpc": "2.0", "id": message.get("id")}
    if method == "initialize":
        response["result"] = {"serverInfo": {"name": "unica"}}
    elif method == "tools/list":
        response["result"] = {"tools": [{"name": name} for name in TOOLS]}
    elif method == "tools/call":
        params = message["params"]
        name = params["name"]
        arguments = params.get("arguments", {})
        payload = {
            "ok": True,
            "summary": f"{name} completed",
            "warnings": [],
            "errors": [],
            "artifacts": [],
        }
        if name == "unica.check":
            payload = {
                "ok": True,
                "summary": "Task is still working",
                "data": {"task": {
                    "taskId": "check-task",
                    "status": "working",
                    "pollIntervalMs": 1,
                }},
            }
        elif name == "unica.task.result":
            payload = {
                "ok": True,
                "summary": "workspace is ready",
                "data": {"status": "passed", "ready": True, "checks": [], "diagnostics": []},
            }
        elif name == "unica.view":
            if arguments:
                payload["data"] = {"kind": "Configuration", "branches": []}
            else:
                payload["data"] = {"sourceSets": [{"name": "main"}]}
        elif name == "unica.resolve":
            payload["data"] = {
                "at": "main:CommonModule.Shared",
                "kind": "CommonModule",
                "path": "src/CommonModules/Shared.xml",
                "lines": {"state": "notLineBased"},
            }
        elif name == "unica.search":
            if arguments.get("corpus") == "names":
                payload["data"] = {"matches": [{"at": "main:CommonModule.Shared"}]}
            else:
                payload["data"] = {
                    "mode": "literal",
                    "matches": [{
                        "scope": "main:Configuration",
                        "line": 1,
                        "column": 1,
                        "snippet": "Процедура Smoke()",
                    }],
                }
        elif name == "unica.diff":
            payload["data"] = {"equal": True, "changes": [], "truncated": False}
        response["result"] = {
            "content": [],
            "structuredContent": payload,
            "isError": False,
        }
    else:
        response["error"] = {"code": -32601, "message": f"unsupported {method}"}
    print(json.dumps(response), flush=True)
""",
            encoding="utf-8",
        )
        path.chmod(path.stat().st_mode | stat.S_IXUSR)

    def test_non_default_bsp_ref_is_recorded_in_actual_report(self) -> None:
        module = load_assessment_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fake_mcp = root / ("run-unica.py" if os.name == "nt" else "run-unica")
            self.write_fake_mcp(fake_mcp)
            (root / ".codex-plugin").mkdir()
            (root / ".codex-plugin" / "plugin.json").write_text(
                json.dumps({"name": "unica", "version": "9.9.9"}),
                encoding="utf-8",
            )
            bsp_root = root / "bsp"
            (bsp_root / "src" / "cf").mkdir(parents=True)
            (bsp_root / "src" / "cf" / "Module.bsl").write_text("Процедура Smoke()\nКонецПроцедуры\n", encoding="utf-8")
            (bsp_root / "description.json").write_text(
                json.dumps({"Версия": "3.2.1.446", "Дата": "2026-06-17T00:00:00"}, ensure_ascii=False),
                encoding="utf-8",
            )
            out_dir = root / "out"

            report = module.build_assessment_report(
                run_unica=fake_mcp,
                bsp_root=bsp_root,
                cache_dir=root / "cache",
                out_dir=out_dir,
                release_tag="v9.9.9",
                github_run_id="12345",
                candidate_package="unica-codex-marketplace-linux-x64.tar.gz",
                bsp_commit="abc123",
                timeout_seconds=10,
                bsp_ref="review/non-default-ref",
            )

            self.assertEqual(report["schemaVersion"], 1)
            self.assertEqual(report["summary"]["status"], "passed")
            self.assertEqual(report["bsp"]["commit"], "abc123")
            self.assertEqual(report["bsp"]["ref"], "review/non-default-ref")
            self.assertEqual(report["bsp"]["requestedRef"], "review/non-default-ref")
            persisted = json.loads(
                (out_dir / "assessment.json").read_text(encoding="utf-8")
            )
            self.assertEqual(
                persisted["bsp"]["requestedRef"], "review/non-default-ref"
            )
            self.assertTrue(all(scenario["durationMs"] >= 0 for scenario in report["scenarios"]))
            self.assertEqual(
                report["summary"]["qualityFindings"]["diagnosticCodes"], []
            )
            self.assertEqual(
                [scenario["id"] for scenario in report["scenarios"]],
                [
                    "mcp-tools-list",
                    "workspace-facts",
                    "workspace-check",
                    "configuration-view",
                    "logical-find",
                    "layout-resolve",
                    "literal-search",
                    "identity-diff",
                ],
            )
            self.assertGreater(
                next(
                    scenario["metrics"]["taskPolls"]
                    for scenario in report["scenarios"]
                    if scenario["id"] == "workspace-check"
                ),
                0,
            )
            self.assertFalse(
                next(
                    scenario["blocking"]
                    for scenario in report["scenarios"]
                    if scenario["id"] == "logical-find"
                )
            )
            self.assertTrue((out_dir / "assessment.json").is_file())
            self.assertTrue((out_dir / "assessment.ndjson").is_file())
            lines = (out_dir / "assessment.ndjson").read_text(encoding="utf-8").splitlines()
            self.assertEqual(len(lines), len(report["scenarios"]))
            self.assertTrue((out_dir / "index.html").read_text(encoding="utf-8").startswith("<!doctype html>"))
            self.assertIn("v9.9.9", (out_dir / "summary.md").read_text(encoding="utf-8"))

    def test_scenario_runner_records_success_metrics_and_json_lines(self) -> None:
        """Keep the report-shape architecture check on the same real scenario run."""
        self.test_non_default_bsp_ref_is_recorded_in_actual_report()

    def test_mcp_client_keeps_stdin_open_until_delayed_response(self) -> None:
        module = load_assessment_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fake_mcp = root / ("run-unica.py" if os.name == "nt" else "run-unica")
            self.write_eof_sensitive_mcp(fake_mcp)

            responses, _duration_ms, _stdout, stderr, returncode = module.call_mcp(
                fake_mcp,
                [module.tool_call_message(1, "unica.cf.info", {})],
                cwd=root,
                cache_dir=root / "cache",
                timeout_seconds=MCP_FAKE_FUSE_SECONDS,
            )

            self.assertEqual(returncode, 0, stderr)
            self.assertEqual(len(responses), 1)
            self.assertNotIn("error", responses[0])

    def test_v13_read_reports_a_lost_submit_response_instead_of_replaying_it(self) -> None:
        # Демон v5 сам восстанавливает потерянный submit-response по точному
        # ключу квитанции; до провода `-32000` доходит только когда не
        # уложились и в окно восстановления. Оценка обязана показать это как
        # отказ сценария, а не прятать одним повтором.
        module = load_assessment_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fake_mcp = root / ("run-unica.py" if os.name == "nt" else "run-unica")
            fake_mcp.write_text(
                """#!/usr/bin/env python3
import json
import os
import sys
from pathlib import Path

for raw in sys.stdin:
    message = json.loads(raw)
    if "id" not in message:
        continue
    response = {"jsonrpc": "2.0", "id": message["id"]}
    if message["method"] == "initialize":
        response["result"] = {"serverInfo": {"name": "unica"}}
    elif message["method"] == "tools/call":
        executions = Path(os.environ["UNICA_CACHE_DIR"]) / "view-executions"
        count = int(executions.read_text(encoding="utf-8")) + 1 if executions.exists() else 1
        executions.write_text(str(count), encoding="utf-8")
        if count == 1:
            response["error"] = {
                "code": -32000,
                "message": "daemon deadline expired during invocation submit response",
            }
        else:
            response["result"] = {
                "content": [],
                "structuredContent": {
                    "ok": True,
                    "summary": "view completed",
                    "warnings": [],
                    "errors": [],
                    "artifacts": [],
                    "data": {"kind": "Configuration", "branches": []},
                },
                "isError": False,
            }
    print(json.dumps(response), flush=True)
""",
                encoding="utf-8",
            )
            fake_mcp.chmod(fake_mcp.stat().st_mode | stat.S_IXUSR)

            scenario, payload = module.run_v13_tool_scenario(
                fake_mcp,
                bsp_root=root,
                cache_dir=root / "cache",
                scenario_id="configuration-view",
                title="view",
                tool="unica.view",
                arguments={"at": "main:Configuration"},
                timeout_seconds=10,
            )

            self.assertEqual(scenario["status"], "failed", scenario)
            self.assertTrue(
                any("-32000" in error and "submit response" in error for error in scenario["errors"]),
                scenario["errors"],
            )
            self.assertNotIn("submitRetries", scenario["metrics"])
            self.assertNotIn("submitReplaySemantics", scenario["metrics"])
            executions = root / "cache" / "view-executions"
            self.assertEqual(executions.read_text(encoding="utf-8"), "1")
            self.assertIsNone(payload)

    def test_v13_structured_result_accepts_supplementary_text(self) -> None:
        module = load_assessment_module()
        task_id = "06df3829-6993-4d54-847e-aaad8f55a962"
        next_actions = [{"tool": "unica.view", "arguments": {}}]
        cases = (
            (
                {"ok": True, "data": {"task": {"status": "working", "taskId": task_id}}},
                [f'Task is still working. Call unica.task.result with {{"taskId":"{task_id}"}}.'],
            ),
            ({"ok": True, "data": {"status": "passed"}}, ["Workspace check finished"]),
            (
                {"ok": False, "summary": "Invalid source", "next": next_actions},
                ["Invalid source", json.dumps({"next": next_actions})],
            ),
        )
        for structured, texts in cases:
            with self.subTest(text=texts[0]):
                response = {"result": {
                    "structuredContent": structured,
                    "content": [{"type": "text", "text": text} for text in texts],
                }}
                self.assertEqual(module.parse_tool_payload(response), (structured, []))

    def test_v13_structured_result_rejects_duplicate_and_malformed_blocks(self) -> None:
        module = load_assessment_module()
        structured = {"ok": True, "summary": "Workspace check finished", "data": {"status": "passed"}}
        duplicate = [{"type": "text", "text": json.dumps(structured, indent=2, sort_keys=True)}]
        for blocks, expected in (
            (duplicate, "duplicates structuredContent"),
            ([{"type": "text", "text": "Workspace check finished"}, *duplicate], "duplicates structuredContent"),
            ("Workspace check finished", "invalid text content blocks"),
            ([None], "invalid text content blocks"),
            ([{"type": "image", "text": "ignored"}], "invalid text content blocks"),
            ([{"type": "text", "text": 1}], "invalid text content blocks"),
        ):
            with self.subTest(content=blocks):
                payload, errors = module.parse_tool_payload({"result": {
                    "structuredContent": structured, "content": blocks,
                }})
                self.assertIsNone(payload)
                self.assertIn(expected, errors[0])

    def test_v13_scenario_polls_until_the_task_is_terminal(self) -> None:
        # Снимок задачи несёт статус из словаря продукта
        # (`project_task_snapshot`): `queued` и `working` ещё не результат и
        # приходят с `ok=true`, принятый за результат снимок проваливает
        # блокирующий сценарий на проверке данных. `failed` — уже результат:
        # опрос на нём заканчивается, и сценарий падает.
        module = load_assessment_module()
        task_id = "f741d562-9d42-4a4f-a626-fcd5c3fb9bc4"

        def snapshot(status: str, ok: bool = True) -> dict:
            return {
                "ok": ok,
                "summary": "Task is still working" if ok else "Task failed",
                "data": {"task": {"taskId": task_id, "status": status, "pollIntervalMs": 1}},
            }

        view = {
            "ok": True,
            "summary": "view completed",
            "warnings": [],
            "errors": [],
            "artifacts": [],
            "data": {"kind": "Configuration", "branches": []},
        }
        cases = {
            "completed": ([snapshot("queued"), snapshot("working"), view], "passed", 2),
            "failed": ([snapshot("queued"), snapshot("failed", ok=False)], "failed", 1),
        }

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fake_mcp = root / ("run-unica.py" if os.name == "nt" else "run-unica")
            fake_mcp.write_text(
                """#!/usr/bin/env python3
import json
import os
import sys
from pathlib import Path

cache = Path(os.environ["UNICA_CACHE_DIR"])
answers = json.loads((cache / "answers.json").read_text(encoding="utf-8"))
for raw in sys.stdin:
    message = json.loads(raw)
    if "id" not in message:
        continue
    response = {"jsonrpc": "2.0", "id": message["id"]}
    if message["method"] == "initialize":
        response["result"] = {"serverInfo": {"name": "unica"}}
    elif message["method"] == "tools/call":
        calls = cache / "tool-calls"
        with calls.open("a", encoding="utf-8") as log:
            log.write(json.dumps(message["params"]) + "\\n")
        content = answers[len(calls.read_text(encoding="utf-8").splitlines()) - 1]
        task = content.get("data", {}).get("task")
        if task and task["status"] in {"queued", "working"}:
            task_arguments = json.dumps({"taskId": task["taskId"]})
            text = "Task is still working. Call unica.task.result with " + task_arguments + "."
        else:
            text = content.get("summary", "Invocation completed")
        response["result"] = {
            "content": [{"type": "text", "text": text}],
            "structuredContent": content,
            "isError": not content["ok"],
        }
    print(json.dumps(response), flush=True)
""",
                encoding="utf-8",
            )
            fake_mcp.chmod(fake_mcp.stat().st_mode | stat.S_IXUSR)

            for name, (answers, status, polls) in cases.items():
                with self.subTest(name):
                    cache = root / name
                    cache.mkdir()
                    (cache / "answers.json").write_text(json.dumps(answers), encoding="utf-8")

                    scenario, payload = module.run_v13_tool_scenario(
                        fake_mcp,
                        bsp_root=root,
                        cache_dir=cache,
                        scenario_id="configuration-view",
                        title="view",
                        tool="unica.view",
                        arguments={"at": "main:Configuration"},
                        timeout_seconds=10,
                    )

                    self.assertEqual(scenario["status"], status, scenario)
                    self.assertEqual(scenario["metrics"]["taskPolls"], polls)
                    self.assertEqual(payload, answers[-1])
                    calls = [
                        json.loads(line)
                        for line in (cache / "tool-calls").read_text(encoding="utf-8").splitlines()
                    ]
                    self.assertEqual(calls, [
                        {"name": "unica.view", "arguments": {"at": "main:Configuration"}},
                        *([{"name": "unica.task.result", "arguments": {"taskId": task_id, "waitMs": 1}}] * polls),
                    ])

    def test_mcp_client_surfaces_injected_handshake_error(self) -> None:
        module = load_assessment_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fake_mcp = root / ("run-unica.py" if os.name == "nt" else "run-unica")
            self.write_handshake_error_mcp(fake_mcp)

            responses, _duration_ms, _stdout, stderr, returncode = module.call_mcp(
                fake_mcp,
                [module.tool_call_message(1, "unica.cf.info", {})],
                cwd=root,
                cache_dir=root / "cache",
                timeout_seconds=MCP_FAKE_FUSE_SECONDS,
            )

            self.assertEqual(returncode, 0, stderr)
            self.assertTrue(
                any(
                    response.get("error", {}).get("message")
                    == "MCP handshake failed: initialize rejected"
                    for response in responses
                ),
                responses,
            )

    def test_mcp_client_rejects_unexpected_response_id(self) -> None:
        module = load_assessment_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fake_mcp = root / ("run-unica.py" if os.name == "nt" else "run-unica")
            self.write_response_id_mcp(fake_mcp, [999])

            responses, _duration_ms, _stdout, _stderr, _returncode = module.call_mcp(
                fake_mcp,
                [module.tool_call_message(1, "unica.cf.info", {})],
                cwd=root,
                cache_dir=root / "cache",
                timeout_seconds=MCP_FAKE_FUSE_SECONDS,
            )

            self.assertTrue(
                any("unexpected JSON-RPC response id" in response.get("error", {}).get("message", "") for response in responses)
            )

    def test_mcp_client_rejects_duplicate_response_id(self) -> None:
        module = load_assessment_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fake_mcp = root / ("run-unica.py" if os.name == "nt" else "run-unica")
            self.write_response_id_mcp(fake_mcp, [1, 1])

            responses, _duration_ms, _stdout, _stderr, _returncode = module.call_mcp(
                fake_mcp,
                [module.tool_call_message(1, "unica.cf.info", {})],
                cwd=root,
                cache_dir=root / "cache",
                timeout_seconds=MCP_FAKE_FUSE_SECONDS,
            )

            self.assertTrue(
                any("duplicate JSON-RPC response id" in response.get("error", {}).get("message", "") for response in responses)
            )

    def test_mcp_client_returns_responses_in_request_order(self) -> None:
        module = load_assessment_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fake_mcp = root / ("run-unica.py" if os.name == "nt" else "run-unica")
            self.write_response_id_mcp(fake_mcp, [2, 1])

            responses, _duration_ms, _stdout, _stderr, _returncode = module.call_mcp(
                fake_mcp,
                [
                    module.tool_call_message(1, "unica.project.status", {}),
                    module.tool_call_message(2, "unica.project.map", {}),
                ],
                cwd=root,
                cache_dir=root / "cache",
                timeout_seconds=MCP_FAKE_FUSE_SECONDS,
            )

            self.assertEqual([response.get("id") for response in responses], [1, 2])

    def test_mcp_client_reports_invalid_json_line(self) -> None:
        module = load_assessment_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fake_mcp = root / ("run-unica.py" if os.name == "nt" else "run-unica")
            fake_mcp.write_text(
                "#!/usr/bin/env python3\nimport sys\nsys.stdin.readline()\nprint('not-json', flush=True)\nfor _raw in sys.stdin: pass\n",
                encoding="utf-8",
            )
            fake_mcp.chmod(fake_mcp.stat().st_mode | stat.S_IXUSR)

            responses, _duration_ms, _stdout, _stderr, _returncode = module.call_mcp(
                fake_mcp,
                [module.tool_call_message(1, "unica.cf.info", {})],
                cwd=root,
                cache_dir=root / "cache",
                timeout_seconds=MCP_FAKE_FUSE_SECONDS,
            )

            self.assertTrue(
                any("invalid JSON-RPC line" in response.get("error", {}).get("message", "") for response in responses)
            )

    def test_mcp_client_preserves_early_exit_stderr(self) -> None:
        module = load_assessment_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fake_mcp = root / ("run-unica.py" if os.name == "nt" else "run-unica")
            fake_mcp.write_text(
                "#!/usr/bin/env python3\nimport sys\nsys.stderr.write('fatal stderr\\n')\nsys.stderr.flush()\nraise SystemExit(7)\n",
                encoding="utf-8",
            )
            fake_mcp.chmod(fake_mcp.stat().st_mode | stat.S_IXUSR)

            responses, _duration_ms, _stdout, stderr, returncode = module.call_mcp(
                fake_mcp,
                [module.tool_call_message(1, "unica.cf.info", {})],
                cwd=root,
                cache_dir=root / "cache",
                timeout_seconds=MCP_FAKE_FUSE_SECONDS,
            )

            self.assertEqual(returncode, 7)
            self.assertIn("fatal stderr", stderr)
            self.assertTrue(any("missing JSON-RPC responses" in response.get("error", {}).get("message", "") for response in responses))

    def test_mcp_client_times_out_and_reaps_silent_process(self) -> None:
        module = load_assessment_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fake_mcp = root / ("run-unica.py" if os.name == "nt" else "run-unica")
            fake_mcp.write_text(
                "#!/usr/bin/env python3\nimport sys\nimport time\nsys.stdin.readline()\n"
                f"time.sleep({SILENT_FAKE_SECONDS})\n",
                encoding="utf-8",
            )
            fake_mcp.chmod(fake_mcp.stat().st_mode | stat.S_IXUSR)

            responses, duration_ms, _stdout, stderr, returncode = module.call_mcp(
                fake_mcp,
                [module.tool_call_message(1, "unica.cf.info", {})],
                cwd=root,
                cache_dir=root / "cache",
                timeout_seconds=0.1,
            )

            self.assertEqual(responses, [])
            self.assertEqual(returncode, 124)
            self.assertIn("timed out", stderr)
            self.assertLess(duration_ms, SILENT_FAKE_SECONDS * 1000)

    def test_mcp_client_closes_and_reaps_process_after_write_error(self) -> None:
        module = load_assessment_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fake_mcp = root / ("run-unica.py" if os.name == "nt" else "run-unica")
            marker = fake_mcp.with_suffix(".closed")
            fake_mcp.write_text(
                "#!/usr/bin/env python3\nfrom pathlib import Path\nPath(__file__).with_suffix('.closed').write_text('closed', encoding='utf-8')\n",
                encoding="utf-8",
            )
            fake_mcp.chmod(fake_mcp.stat().st_mode | stat.S_IXUSR)

            _responses, _duration_ms, _stdout, stderr, returncode = module.call_mcp(
                fake_mcp,
                [module.tool_call_message(1, "unica.cf.info", {"value": "Ж" * 1_000_000})],
                cwd=root,
                cache_dir=root / "cache",
                timeout_seconds=MCP_FAKE_FUSE_SECONDS,
            )

            self.assertNotEqual(returncode, 0)
            self.assertIn("failed to write MCP request", stderr)
            self.assertEqual(marker.read_text(encoding="utf-8"), "closed")

    def test_report_rendering_escapes_failure_text(self) -> None:
        module = load_assessment_module()

        report = {
            "schemaVersion": 1,
            "unicaVersion": "0.4.4",
            "releaseTag": "v0.4.4",
            "githubRunId": "run",
            "candidatePackage": "pkg.tar.gz",
            "bsp": {
                "repo": "https://github.com/1c-syntax/ssl_3_2",
                "ref": "master",
                "commit": "abc",
                "descriptionVersion": "3.2.1.446",
                "descriptionDate": "2026-06-17T00:00:00",
            },
            "environment": {"os": "Linux", "python": "3.12"},
            "summary": {
                "status": "failed",
                "blockingFailures": 1,
                "qualityFindings": {"diagnosticCodes": []},
                "performance": {"totalDurationMs": 7},
            },
            "scenarios": [
                {
                    "id": "broken",
                    "title": "Broken scenario",
                    "tool": "unica.cf.info",
                    "argumentsDigest": "sha256:abc",
                    "status": "failed",
                    "durationMs": 7,
                    "blocking": True,
                    "metrics": {},
                    "errors": ["<script>alert('x')</script>"],
                    "artifacts": [],
                }
            ],
        }

        html = module.render_html(report)

        self.assertIn("&lt;script&gt;alert", html)
        self.assertNotIn("<script>alert", html)
        self.assertIn("Blocking failures", html)

    def test_summary_passes_when_only_non_blocking_scenarios_failed(self) -> None:
        module = load_assessment_module()

        scenarios = [
            module.scenario_result(
                scenario_id="quality-smoke",
                title="Quality smoke",
                tool="unica.form.info",
                arguments={},
                status="failed",
                duration_ms=7,
                blocking=False,
                errors=["runtime dependency missing"],
            )
        ]

        summary = module.build_summary(scenarios, [], Path("/tmp/unica-no-cache"))

        self.assertEqual(summary["status"], "passed")
        self.assertEqual(summary["blockingFailures"], 0)
        self.assertEqual(summary["qualityFindings"]["nonBlockingFailures"], 1)

    def test_a_failed_blocking_scenario_fails_the_assessment_summary(self) -> None:
        module = load_assessment_module()
        scenarios = [
            module.scenario_result(
                scenario_id="blocking-smoke",
                title="Blocking smoke",
                tool="unica.code.search",
                arguments={},
                status="failed",
                duration_ms=7,
                blocking=True,
                errors=["contract mismatch"],
            )
        ]

        summary = module.build_summary(scenarios, [], Path("/tmp/unica-no-cache"))

        self.assertEqual(summary["status"], "failed")
        self.assertEqual(summary["blockingFailures"], 1)

    def test_code_search_is_blocking_and_requires_fixed_role_sections(self) -> None:
        module = load_assessment_module()
        project_map = {
            "data": {
                "sourceSets": [
                    {
                        "name": "configuration",
                        "path": module.SOURCE_DIR,
                        "sourceFormat": "platform_xml",
                    }
                ]
            }
        }
        scenarios = {
            scenario_id: (arguments, blocking, require_payload_ok)
            for scenario_id, _title, _tool, arguments, blocking, require_payload_ok
            in module.base_tool_scenarios(Path("/missing-bsp"), project_map)
        }

        self.assertEqual(scenarios["code-search"][1:], (True, True))
        self.assertEqual(scenarios["code-search"][0]["sourceSet"], "configuration")
        self.assertNotIn("sourceDir", scenarios["code-search"][0])

        scenario = module.scenario_result(
            scenario_id="code-search",
            title="search",
            tool="unica.code.search",
            arguments={},
            status="passed",
            duration_ms=1,
            blocking=True,
        )
        module.validate_code_search(
            scenario,
            {
                "ok": True,
                "data": {
                    "sections": [
                        {"provider": "git-grep", "status": "ok"},
                    ]
                },
            },
        )
        self.assertEqual(scenario["status"], "failed")
        self.assertTrue(
            any("symbol, lexical" in error for error in scenario["errors"]),
            scenario,
        )

    def test_diagnostics_release_probe_uses_logical_analyze_contract(self) -> None:
        module = load_assessment_module()
        project_map = {
            "data": {
                "sourceSets": [
                    {
                        "name": "configuration",
                        "path": module.SOURCE_DIR,
                        "sourceFormat": "platform_xml",
                    }
                ]
            }
        }
        diagnostics = next(
            scenario
            for scenario in module.base_tool_scenarios(
                Path("/missing-bsp"), project_map
            )
            if scenario[2] == "unica.code.diagnostics"
        )
        arguments = diagnostics[3]

        self.assertEqual(arguments["action"], "analyze")
        self.assertEqual(arguments["sourceSet"], "configuration")
        for legacy in ("mode", "sourceDir", "path", "codes"):
            self.assertNotIn(legacy, arguments)

    def test_diagnostic_code_extraction_reads_provider_neutral_items(self) -> None:
        module = load_assessment_module()
        payload = {
            "data": {
                "items": [
                    {
                        "kind": "diagnostic",
                        "provider": "bsl-analyzer",
                        "code": "UnusedLocalVariable",
                    },
                    {"kind": "resourceFailure", "error": {"code": "source_failed"}},
                ]
            }
        }

        self.assertEqual(module.extract_diagnostic_codes(payload), ["UnusedLocalVariable"])

    def test_code_search_rejects_an_invalid_match_count_contract(self) -> None:
        module = load_assessment_module()

        def section(role: str, provider: str, ranking: str, ordering: str) -> dict:
            return {
                "role": role,
                "provider": provider,
                "status": "empty",
                "termination": None,
                "searchComplete": True,
                "ranking": ranking,
                "ordering": ordering,
                "matches": {"returned": 0, "total": 0, "relation": "exact"},
                "hits": [],
                "diagnostics": [],
            }

        invalid_matches = (
            {},
            {"returned": 0, "total": 0, "relation": "estimated"},
            {"returned": False, "total": 0, "relation": "exact"},
        )
        for matches in invalid_matches:
            with self.subTest(matches=matches):
                scenario = module.scenario_result(
                    scenario_id="code-search",
                    title="search",
                    tool="unica.code.search",
                    arguments={},
                    status="passed",
                    duration_ms=1,
                    blocking=True,
                )
                sections = [
                    section("symbol", "bsl-analyzer", "provider", "provider"),
                    section("lexical", "git-grep", "none", "providerTraversal"),
                ]
                sections[0]["matches"] = matches

                module.validate_code_search(
                    scenario,
                    {"ok": True, "data": {"sections": sections}},
                )

                self.assertEqual(scenario["status"], "failed", scenario)
                self.assertTrue(
                    any("count" in error for error in scenario["errors"]), scenario
                )

    def test_code_search_rejects_a_missing_or_inconsistent_terminal_reason(self) -> None:
        module = load_assessment_module()

        def section(role: str, provider: str, ranking: str, ordering: str) -> dict:
            return {
                "role": role,
                "provider": provider,
                "status": "empty",
                "termination": None,
                "searchComplete": True,
                "ranking": ranking,
                "ordering": ordering,
                "matches": {"returned": 0, "total": 0, "relation": "exact"},
                "hits": [],
                "diagnostics": [],
            }

        invalid_termination = object()
        for termination in (
            invalid_termination,
            {"code": "deadlineExceeded", "retryable": True},
        ):
            with self.subTest(termination=termination):
                scenario = module.scenario_result(
                    scenario_id="code-search",
                    title="search",
                    tool="unica.code.search",
                    arguments={},
                    status="passed",
                    duration_ms=1,
                    blocking=True,
                )
                sections = [
                    section("symbol", "bsl-analyzer", "provider", "provider"),
                    section("lexical", "git-grep", "none", "providerTraversal"),
                ]
                if termination is invalid_termination:
                    sections[0].pop("termination")
                else:
                    sections[0]["termination"] = termination

                module.validate_code_search(
                    scenario,
                    {"ok": True, "data": {"sections": sections}},
                )

                self.assertEqual(scenario["status"], "failed", scenario)
                self.assertTrue(
                    any("termination" in error for error in scenario["errors"]),
                    scenario,
                )

    def test_code_search_call_requests_and_records_typed_progress(self) -> None:
        module = load_assessment_module()

        message = module.tool_call_message(
            1,
            "unica.code.search",
            {"sourceSet": "main", "query": "Procedure"},
            progress_token="release-assessment-code-search",
        )

        self.assertEqual(
            message["params"]["_meta"]["progressToken"],
            "release-assessment-code-search",
        )

    def test_indexed_code_search_waits_for_a_building_role_to_become_ready(self) -> None:
        """A fresh BSP has no index, and that is not a release defect.

        The pending state arrives as a typed retryable `dependencyPending`
        termination, so the poller must read the code rather than the
        diagnostics prose it happens to carry.
        """
        module = load_assessment_module()
        attempts = iter(
            [
                (
                    self.search_scenario(status="failed", errors=["no role served the request"]),
                    self.search_payload(symbol=self.building_section("symbol", "bsl-analyzer")),
                ),
                (
                    self.search_scenario(status="passed"),
                    self.search_payload(symbol=self.ready_section("symbol", "bsl-analyzer")),
                ),
            ]
        )
        sleeps: list[float] = []

        scenario, payload = module.wait_for_indexed_code_search(
            lambda _remaining_seconds: next(attempts),
            timeout_seconds=10,
            poll_interval_seconds=2,
            sleep=sleeps.append,
        )

        self.assertEqual("passed", scenario["status"])
        self.assertEqual(2, scenario["metrics"]["indexAttempts"])
        self.assertEqual("ready", scenario["metrics"]["indexedState"])
        self.assertEqual([2], sleeps)
        self.assertEqual("ready", module.indexed_code_search_state(payload))

    def test_indexed_code_search_treats_a_non_retryable_pending_role_as_terminal(self) -> None:
        """`dependencyPending` promises a retry; without one there is none.

        The code alone does not say the wait is worth taking — the contract
        pairs it with `retryable`, and a payload that drops the pair is
        invalid. Reading only the code would spend the whole readiness
        deadline before failing on something already known to be broken.
        """
        module = load_assessment_module()
        pending = self.building_section("symbol", "bsl-analyzer")
        pending["termination"]["retryable"] = False
        payload = self.search_payload(
            symbol=pending,
        )
        sleeps: list[float] = []

        self.assertEqual("terminal", module.indexed_code_search_state(payload))

        scenario, _payload = module.wait_for_indexed_code_search(
            lambda _remaining_seconds: (self.search_scenario(status="passed"), payload),
            timeout_seconds=300,
            sleep=sleeps.append,
        )

        self.assertEqual("failed", scenario["status"])
        self.assertEqual(1, scenario["metrics"]["indexAttempts"])
        self.assertEqual([], sleeps)

    def test_indexed_code_search_fails_when_no_role_can_become_ready(self) -> None:
        module = load_assessment_module()
        terminal_payload = self.search_payload(
            symbol=self.failed_section("symbol", "bsl-analyzer"),
        )
        sleeps: list[float] = []

        scenario, payload = module.wait_for_indexed_code_search(
            lambda _remaining_seconds: (self.search_scenario(status="passed"), terminal_payload),
            timeout_seconds=10,
            sleep=sleeps.append,
        )

        self.assertEqual("failed", scenario["status"])
        self.assertIs(payload, terminal_payload)
        self.assertEqual(1, scenario["metrics"]["indexAttempts"])
        self.assertEqual("terminal", scenario["metrics"]["indexedState"])
        self.assertTrue(
            any("no indexed provider became ready" in error for error in scenario["errors"]),
            scenario,
        )
        self.assertEqual([], sleeps)

    def test_terminal_indexed_search_names_what_each_role_reported(self) -> None:
        """The artifact keeps counts, not payloads, so the error must carry them.

        A role that is absent, one still building, and one whose binary is
        missing all end the wait the same way. Without the status, the
        termination code and the diagnostic in the message, the report cannot
        tell a reader which of those happened.
        """
        module = load_assessment_module()
        payload = self.search_payload(
            symbol=self.failed_section("symbol", "bsl-analyzer"),
        )

        described = module.describe_indexed_roles(payload)

        self.assertIn("symbol=failed/providerFailed", described)
        self.assertIn("index build failed", described)

        scenario, _payload = module.wait_for_indexed_code_search(
            lambda _remaining_seconds: (self.search_scenario(status="passed"), payload),
            timeout_seconds=10,
            sleep=lambda _seconds: None,
        )

        self.assertTrue(
            any("symbol=failed/providerFailed" in error for error in scenario["errors"]),
            scenario["errors"],
        )

    def test_indexed_code_search_caps_each_attempt_to_the_remaining_deadline(self) -> None:
        """Retrying must not buy another full per-attempt timeout."""
        module = load_assessment_module()
        pending_payload = self.search_payload(
            symbol=self.building_section("symbol", "bsl-analyzer"),
        )
        now = [0.0]
        budgets: list[float] = []

        def run_attempt(remaining_seconds: float):
            budgets.append(remaining_seconds)
            now[0] += 4.0
            return (
                self.search_scenario(status="failed", errors=["still indexing"]),
                pending_payload,
            )

        scenario, _payload = module.wait_for_indexed_code_search(
            run_attempt,
            timeout_seconds=10,
            poll_interval_seconds=1,
            monotonic=lambda: now[0],
            sleep=lambda seconds: now.__setitem__(0, now[0] + seconds),
        )

        self.assertEqual("failed", scenario["status"])
        self.assertEqual([10.0, 5.0], budgets)
        self.assertTrue(
            any("did not become ready within 10 seconds" in error for error in scenario["errors"]),
            scenario,
        )

    def test_default_bsp_ref_is_pinned(self) -> None:
        module = load_assessment_module()

        self.assertNotEqual(module.BSP_REF, "master")
        self.assertEqual(module.BSP_REF, "3.2.1.446")

    def test_bsp_parity_harvest_selects_text_fixtures_and_writes_manifest(self) -> None:
        module = load_bsp_harvest_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bsp = root / "bsp"
            src = bsp / "src" / "cf"
            (src / "Catalogs" / "Партнеры" / "Forms" / "ФормаЭлемента" / "Ext").mkdir(parents=True)
            (
                src
                / "Reports"
                / "ОтчетПродажи"
                / "Templates"
                / "ОсновнаяСхемаКомпоновкиДанных"
                / "Ext"
            ).mkdir(parents=True)
            (src / "Roles" / "ПолныеПрава" / "Ext").mkdir(parents=True)
            (src / "Languages").mkdir(parents=True)
            (src / ".build").mkdir(parents=True)
            (src / ".build" / "bsl-search.db").write_bytes(b"cache")
            (src / "Configuration.xml").write_text("<MetaDataObject/>", encoding="utf-8")
            (src / "Catalogs" / "Партнеры.xml").write_text("<MetaDataObject/>", encoding="utf-8")
            (src / "Languages" / "Русский.xml").write_text(
                "<MetaDataObject/>",
                encoding="utf-8",
            )
            (src / "Catalogs" / "Партнеры" / "Forms" / "ФормаЭлемента" / "Ext" / "Form.xml").write_text(
                "<Form/>", encoding="utf-8"
            )
            (
                src
                / "Reports"
                / "ОтчетПродажи"
                / "Templates"
                / "ОсновнаяСхемаКомпоновкиДанных"
                / "Ext"
                / "Template.xml"
            ).write_text("<DataCompositionSchema/>", encoding="utf-8")
            (src / "Roles" / "ПолныеПрава" / "Ext" / "Rights.xml").write_text("<Rights/>", encoding="utf-8")

            out = root / "fixtures"
            manifest = module.harvest(bsp_root=bsp, out_root=out, bsp_ref="test-ref", bsp_commit="abc123")

            self.assertEqual(manifest["bsp"]["ref"], "test-ref")
            self.assertEqual(manifest["bsp"]["commit"], "abc123")
            self.assertEqual(json.loads((out / "manifest.json").read_text(encoding="utf-8")), manifest)
            self.assertEqual(
                manifest["files"],
                sorted(manifest["files"], key=lambda entry: (entry["target"], entry["source"])),
            )
            self.assertTrue(
                all({"category", "sha256", "size", "source", "target"} <= set(entry) for entry in manifest["files"])
            )
            self.assertEqual(
                module.harvest(bsp_root=bsp, out_root=out, bsp_ref="test-ref", bsp_commit="abc123"),
                manifest,
            )
            harvested = sorted(path.relative_to(out).as_posix() for path in out.rglob("*") if path.is_file())
            self.assertIn("manifest.json", harvested)
            self.assertIn("cf/Configuration.xml", harvested)
            self.assertIn("meta/Languages/Русский.xml", harvested)
            self.assertTrue(any(path.startswith("forms/") and path.endswith("/Form.xml") for path in harvested))
            self.assertTrue(any(path.startswith("dcs/") and path.endswith("/Template.xml") for path in harvested))
            self.assertTrue(any(path.startswith("roles/") and path.endswith("/Rights.xml") for path in harvested))
            self.assertFalse(any(".build" in path or path.endswith(".db") for path in harvested))

    def test_bsp_parity_harvest_projects_profile_without_changing_byte_envelope(self) -> None:
        module = load_bsp_harvest_module()

        source_payload = (
            b'\xef\xbb\xbf<?xml version="1.0" encoding="UTF-8"?>\r\n'
            b'<MetaDataObject version="2.21">\r\n'
            b"\t<ConfigurationExtensionCompatibilityMode>"
            b"Version8_5_1"
            b"</ConfigurationExtensionCompatibilityMode>\r\n"
            b"\t<InterfaceCompatibilityMode>"
            b"Version8_5EnableTaxi"
            b"</InterfaceCompatibilityMode>\r\n"
            b"\t<CompatibilityMode>"
            b"Version8_5_1"
            b"</CompatibilityMode>\r\n"
            b'\t<Nested version="2.21"/>\r\n'
            b"</MetaDataObject>"
        )
        expected_payload = (
            b'\xef\xbb\xbf<?xml version="1.0" encoding="UTF-8"?>\r\n'
            b'<MetaDataObject version="2.20">\r\n'
            b"\t<ConfigurationExtensionCompatibilityMode>"
            b"Version8_3_24"
            b"</ConfigurationExtensionCompatibilityMode>\r\n"
            b"\t<InterfaceCompatibilityMode>"
            b"Taxi"
            b"</InterfaceCompatibilityMode>\r\n"
            b"\t<CompatibilityMode>"
            b"Version8_3_24"
            b"</CompatibilityMode>\r\n"
            b'\t<Nested version="2.21"/>\r\n'
            b"</MetaDataObject>"
        )

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bsp = root / "bsp"
            src = bsp / "src" / "cf"
            src.mkdir(parents=True)
            (src / "Configuration.xml").write_bytes(source_payload)
            out = root / "fixtures"

            manifest = module.harvest(
                bsp_root=bsp,
                out_root=out,
                bsp_ref="test-ref",
                bsp_commit="abc123",
                recipe="bsp-2.21-to-2.20-v1",
            )
            repeated = module.harvest(
                bsp_root=bsp,
                out_root=out,
                bsp_ref="test-ref",
                bsp_commit="abc123",
                recipe="bsp-2.21-to-2.20-v1",
            )
            target_payload = (out / "cf" / "Configuration.xml").read_bytes()

        self.assertEqual(manifest, repeated)
        self.assertEqual(manifest["schemaVersion"], 2)
        self.assertEqual(
            manifest["derivation"],
            {
                "exportFormat": "2.20",
                "kind": "profile-projection",
                "platformLine": "8.3.27",
                "recipe": "bsp-2.21-to-2.20-v1",
            },
        )
        self.assertEqual(target_payload, expected_payload)
        self.assertTrue(target_payload.startswith(b"\xef\xbb\xbf"))
        self.assertEqual(target_payload.count(b"\r\n"), source_payload.count(b"\r\n"))
        self.assertFalse(target_payload.endswith((b"\r", b"\n")))
        self.assertIn(b'<Nested version="2.21"/>', target_payload)

        entry = manifest["files"][0]
        self.assertEqual(
            set(entry),
            {
                "category",
                "harvestedSha256",
                "harvestedSize",
                "sha256",
                "size",
                "source",
                "target",
            },
        )
        self.assertEqual(entry["harvestedSize"], len(source_payload))
        self.assertEqual(entry["harvestedSha256"], hashlib.sha256(source_payload).hexdigest())
        self.assertEqual(entry["size"], len(expected_payload))
        self.assertEqual(entry["sha256"], hashlib.sha256(expected_payload).hexdigest())

    def test_bsp_parity_harvest_keeps_selected_report_template_pair_outside_dcs_limit(self) -> None:
        module = load_bsp_harvest_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bsp = root / "bsp"
            src = bsp / "src" / "cf"
            report_templates = src / "Reports" / "Анализ" / "Templates"
            report_content = report_templates / "Основная" / "Ext"
            report_content.mkdir(parents=True)
            (src / "Reports" / "Анализ.xml").write_text("<MetaDataObject/>", encoding="utf-8")
            (report_templates / "Основная.xml").write_text("<MetaDataObject/>", encoding="utf-8")
            (report_content / "Template.xml").write_text(
                "<DataCompositionSchema/>",
                encoding="utf-8",
            )
            for index in range(3):
                dcs_content = (
                    src
                    / "Catalogs"
                    / f"Источник{index}"
                    / "Templates"
                    / f"Схема{index}"
                    / "Ext"
                )
                dcs_content.mkdir(parents=True)
                (dcs_content / "Template.xml").write_text(
                    "<DataCompositionSchema/>",
                    encoding="utf-8",
                )

            out = root / "fixtures"
            manifest = module.harvest(
                bsp_root=bsp,
                out_root=out,
                bsp_ref="test-ref",
                bsp_commit="abc123",
            )

        by_target = {entry["target"]: entry for entry in manifest["files"]}
        report_descriptor = "meta/Reports/Анализ.xml"
        template_descriptor = "meta/Reports/Анализ/Templates/Основная.xml"
        template_content = "meta/Reports/Анализ/Templates/Основная/Ext/Template.xml"
        self.assertIn(report_descriptor, by_target)
        self.assertIn(template_descriptor, by_target)
        self.assertIn(template_content, by_target)
        self.assertEqual(by_target[template_descriptor]["category"], "meta")
        self.assertEqual(by_target[template_content]["category"], "meta")
        self.assertEqual(
            sum(entry["category"] == "dcs" for entry in manifest["files"]),
            3,
        )

    def test_bsp_parity_harvest_profile_recipe_rejects_unknown_source_version(self) -> None:
        module = load_bsp_harvest_module()

        source_payload = (
            b'<MetaDataObject version="2.22">'
            b"<ConfigurationExtensionCompatibilityMode>"
            b"Version8_5_1"
            b"</ConfigurationExtensionCompatibilityMode>"
            b"<InterfaceCompatibilityMode>"
            b"Version8_5EnableTaxi"
            b"</InterfaceCompatibilityMode>"
            b"<CompatibilityMode>"
            b"Version8_5_1"
            b"</CompatibilityMode>"
            b"</MetaDataObject>"
        )

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bsp = root / "bsp"
            src = bsp / "src" / "cf"
            src.mkdir(parents=True)
            (src / "Configuration.xml").write_bytes(source_payload)
            out = root / "fixtures"

            with self.assertRaisesRegex(ValueError, "unsupported root export version"):
                module.harvest(
                    bsp_root=bsp,
                    out_root=out,
                    bsp_ref="test-ref",
                    bsp_commit="abc123",
                    recipe="bsp-2.21-to-2.20-v1",
                )

            self.assertFalse(out.exists())

    def test_bsp_parity_harvest_profile_recipe_requires_each_configuration_token(self) -> None:
        module = load_bsp_harvest_module()

        source_payload = (
            b'<MetaDataObject version="2.21">'
            b"<ConfigurationExtensionCompatibilityMode>"
            b"Version8_5_1"
            b"</ConfigurationExtensionCompatibilityMode>"
            b"<CompatibilityMode>"
            b"Version8_5_1"
            b"</CompatibilityMode>"
            b"</MetaDataObject>"
        )

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bsp = root / "bsp"
            src = bsp / "src" / "cf"
            src.mkdir(parents=True)
            (src / "Configuration.xml").write_bytes(source_payload)
            out = root / "fixtures"

            with self.assertRaisesRegex(ValueError, "InterfaceCompatibilityMode"):
                module.harvest(
                    bsp_root=bsp,
                    out_root=out,
                    bsp_ref="test-ref",
                    bsp_commit="abc123",
                    recipe="bsp-2.21-to-2.20-v1",
                )

            self.assertFalse(out.exists())

    def test_bsp_parity_harvest_rejects_dangerous_out_root_and_leaves_sentinel(self) -> None:
        module = load_bsp_harvest_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bsp = root / "bsp"
            src = bsp / "src" / "cf"
            src.mkdir(parents=True)
            (src / "Configuration.xml").write_text("<MetaDataObject/>", encoding="utf-8")
            sentinel = bsp / "sentinel.txt"
            sentinel.write_text("keep", encoding="utf-8")

            with self.assertRaises(ValueError):
                module.harvest(bsp_root=bsp, out_root=bsp, bsp_ref="test-ref", bsp_commit="abc123")

            self.assertEqual(sentinel.read_text(encoding="utf-8"), "keep")

            symlink_target = root / "symlink-target"
            symlink_target.mkdir()
            symlink_sentinel = symlink_target / "sentinel.txt"
            symlink_sentinel.write_text("keep", encoding="utf-8")
            symlink_out = root / "out-link"
            try:
                symlink_out.symlink_to(symlink_target, target_is_directory=True)
            except (NotImplementedError, OSError):
                return

            with self.assertRaises(ValueError):
                module.harvest(bsp_root=bsp, out_root=symlink_out, bsp_ref="test-ref", bsp_commit="abc123")

            self.assertEqual(symlink_sentinel.read_text(encoding="utf-8"), "keep")

    def test_bsp_parity_harvest_rejects_existing_unmarked_directory(self) -> None:
        module = load_bsp_harvest_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bsp = root / "bsp"
            src = bsp / "src" / "cf"
            src.mkdir(parents=True)
            (src / "Configuration.xml").write_text("<MetaDataObject/>", encoding="utf-8")
            out = root / "fixtures"
            out.mkdir()
            sentinel = out / "sentinel.txt"
            sentinel.write_text("keep", encoding="utf-8")

            with self.assertRaisesRegex(ValueError, "without BSP harvest manifest marker"):
                module.harvest(bsp_root=bsp, out_root=out, bsp_ref="test-ref", bsp_commit="abc123")

            self.assertEqual(sentinel.read_text(encoding="utf-8"), "keep")

    def test_bsp_parity_harvest_rejects_parity_fixture_parent(self) -> None:
        module = load_bsp_harvest_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bsp = root / "bsp"
            src = bsp / "src" / "cf"
            src.mkdir(parents=True)
            (src / "Configuration.xml").write_text("<MetaDataObject/>", encoding="utf-8")
            fixture_parent = root / "tests" / "fixtures" / "unica_mcp_script_parity"
            fixture_parent.mkdir(parents=True)
            sentinel = fixture_parent / "existing-fixture.xml"
            sentinel.write_text("<Fixture/>", encoding="utf-8")

            with self.assertRaisesRegex(ValueError, "without BSP harvest manifest marker"):
                module.harvest(
                    bsp_root=bsp,
                    out_root=fixture_parent,
                    bsp_ref="test-ref",
                    bsp_commit="abc123",
                )

            self.assertEqual(sentinel.read_text(encoding="utf-8"), "<Fixture/>")

    def test_bsp_parity_harvest_skips_symlinked_source_file(self) -> None:
        module = load_bsp_harvest_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bsp = root / "bsp"
            src = bsp / "src" / "cf"
            catalogs = src / "Catalogs"
            catalogs.mkdir(parents=True)
            external = root / "external.xml"
            external.write_text("<MetaDataObject/>", encoding="utf-8")
            try:
                (catalogs / "Linked.xml").symlink_to(external)
            except (NotImplementedError, OSError) as exc:
                self.skipTest(f"symlink not available: {exc}")

            out = root / "fixtures"
            manifest = module.harvest(bsp_root=bsp, out_root=out, bsp_ref="test-ref", bsp_commit="abc123")

            targets = {entry["target"] for entry in manifest["files"]}
            self.assertNotIn("meta/Catalogs/Linked.xml", targets)
            self.assertFalse((out / "meta" / "Catalogs" / "Linked.xml").exists())

    def test_bsp_parity_harvest_includes_common_module_descriptor_and_bsl(self) -> None:
        module = load_bsp_harvest_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bsp = root / "bsp"
            src = bsp / "src" / "cf"
            module_dir = src / "CommonModules" / "Demo" / "Ext"
            module_dir.mkdir(parents=True)
            (src / "CommonModules" / "Demo.xml").write_text("<MetaDataObject/>", encoding="utf-8")
            (module_dir / "Module.bsl").write_text("Процедура Demo()\nКонецПроцедуры\n", encoding="utf-8")

            out = root / "fixtures"
            manifest = module.harvest(bsp_root=bsp, out_root=out, bsp_ref="test-ref", bsp_commit="abc123")

            targets = {entry["target"] for entry in manifest["files"]}
            self.assertIn("meta/CommonModules/Demo.xml", targets)
            self.assertIn("meta/CommonModules/Demo/Module.bsl", targets)
            self.assertEqual(
                (out / "meta" / "CommonModules" / "Demo" / "Module.bsl").read_text(encoding="utf-8"),
                "Процедура Demo()\nКонецПроцедуры\n",
            )

    def test_bsp_parity_harvest_skips_non_utf8_and_large_fixture_candidates(self) -> None:
        module = load_bsp_harvest_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bsp = root / "bsp"
            src = bsp / "src" / "cf"
            (src / "Catalogs").mkdir(parents=True)
            (src / "Documents").mkdir(parents=True)
            (src / "Catalogs" / "BadEncoding.xml").write_bytes(b"\xff\xfe\x00")
            (src / "Documents" / "Huge.xml").write_text("x" * (256 * 1024 + 1), encoding="utf-8")

            out = root / "fixtures"
            manifest = module.harvest(bsp_root=bsp, out_root=out, bsp_ref="test-ref", bsp_commit="abc123")

            targets = {entry["target"] for entry in manifest["files"]}
            self.assertNotIn("meta/Catalogs/BadEncoding.xml", targets)
            self.assertNotIn("meta/Documents/Huge.xml", targets)
            self.assertFalse((out / "meta" / "Catalogs" / "BadEncoding.xml").exists())
            self.assertFalse((out / "meta" / "Documents" / "Huge.xml").exists())

    def test_versioned_pages_copy_preserves_existing_versions_and_latest(self) -> None:
        module = load_assessment_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            pages_root = root / "pages"
            existing = pages_root / "assessments" / "v0.4.4"
            existing.mkdir(parents=True)
            (existing / "index.html").write_text("old", encoding="utf-8")
            report_dir = root / "report"
            report_dir.mkdir()
            (report_dir / "index.html").write_text("new", encoding="utf-8")
            (report_dir / "assessment.json").write_text("{}", encoding="utf-8")

            module.copy_versioned_pages(report_dir, pages_root, "v0.4.5")

            self.assertEqual((existing / "index.html").read_text(encoding="utf-8"), "old")
            self.assertEqual(
                (pages_root / "assessments" / "v0.4.5" / "index.html").read_text(encoding="utf-8"),
                "new",
            )
            self.assertEqual(
                (pages_root / "assessments" / "latest" / "assessment.json").read_text(encoding="utf-8"),
                "{}",
            )

    def test_extract_unica_binary_from_linux_marketplace_archive(self) -> None:
        module = load_assessment_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            package_root = root / "pkg" / "unica-codex-marketplace-linux-x64"
            plugin_root = package_root / "plugins" / "unica"
            bin_dir = plugin_root / "bin" / "linux-x64"
            bin_dir.mkdir(parents=True)
            (plugin_root / ".codex-plugin").mkdir(parents=True)
            (plugin_root / ".codex-plugin" / "plugin.json").write_text("{}", encoding="utf-8")
            run_unica = bin_dir / "unica"
            run_unica.write_text("#!/usr/bin/env sh\n", encoding="utf-8")
            run_unica.chmod(run_unica.stat().st_mode | stat.S_IXUSR)
            archive = root / "unica-codex-marketplace-linux-x64.tar.gz"
            with tarfile.open(archive, "w:gz") as tf:
                tf.add(package_root, arcname="unica-codex-marketplace-linux-x64")

            extracted = module.extract_marketplace_archive(archive, root / "extract")

            self.assertEqual(extracted.name, "unica")
            self.assertEqual(module.plugin_root_for(extracted).name, "unica")
            self.assertTrue(extracted.is_file())

    def test_extract_unica_binary_from_thin_delivery_runtime_archive(self) -> None:
        module = load_assessment_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            runtime_root = root / "runtime"
            binary = runtime_root / "bin" / "linux-x64" / "unica"
            binary.parent.mkdir(parents=True)
            binary.write_text("#!/usr/bin/env sh\n", encoding="utf-8")
            (runtime_root / "third-party").mkdir()
            (runtime_root / "third-party" / "manifest.json").write_text("{}", encoding="utf-8")
            archive = root / "unica-runtime-linux-x64.tar.gz"
            with tarfile.open(archive, "w:gz") as tf:
                tf.add(binary, arcname="bin/linux-x64/unica")
                tf.add(
                    runtime_root / "third-party" / "manifest.json",
                    arcname="third-party/manifest.json",
                )

            extracted = module.extract_marketplace_archive(archive, root / "extract")

            self.assertEqual(extracted.relative_to(module.plugin_root_for(extracted)).as_posix(), "bin/linux-x64/unica")

    def test_runtime_assessment_overlay_adds_only_regular_engine_files(self) -> None:
        module = load_assessment_module()
        entrypoint = (
            "bin/win-x64/bsl-analyzer.exe" if os.name == "nt" else "bin/linux-x64/bsl-analyzer"
        )
        payload = windows_engine_bytes() if os.name == "nt" else b"analyzer"

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            runtime = root / "runtime"
            (runtime / "third-party").mkdir(parents=True)
            (runtime / "third-party/manifest.json").write_text(
                json.dumps(
                    {
                        "tools": [
                            {
                                "name": "bsl-analyzer",
                                "artifact": "bsl-analyzer",
                                "deliveredPath": entrypoint,
                            }
                        ]
                    }
                ),
                encoding="utf-8",
            )
            run_unica = runtime / Path(entrypoint).parent / ("unica.exe" if os.name == "nt" else "unica")
            run_unica.parent.mkdir(parents=True)
            run_unica.write_bytes(b"unica")
            overlay = root / "overlay"
            engine = overlay / entrypoint
            engine.parent.mkdir(parents=True)
            engine.write_bytes(payload)
            engine.chmod(0o755)

            copied = module.overlay_runtime_files(run_unica, overlay)

            self.assertEqual(copied, [entrypoint])
            copied_engine = runtime / entrypoint
            self.assertEqual(copied_engine.read_bytes(), payload)
            if os.name == "nt":
                self.assertEqual(run_windows_engine(copied_engine), "assessment-engine")

    def test_directory_overlay_rejects_a_non_executable_engine_entrypoint(self) -> None:
        module = load_assessment_module()
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        runtime = root / "runtime"
        (runtime / "third-party").mkdir(parents=True)
        (runtime / "third-party/manifest.json").write_text(
            json.dumps(
                {
                    "tools": [
                        {
                            "name": "bsl-analyzer",
                            "artifact": "bsl-analyzer",
                            "deliveredPath": "bin/linux-x64/bsl-analyzer",
                        }
                    ]
                }
            ),
            encoding="utf-8",
        )
        run_unica = runtime / "bin/linux-x64/unica"
        run_unica.parent.mkdir(parents=True)
        run_unica.write_bytes(b"unica")
        overlay = root / "overlay"
        engine = overlay / "bin/linux-x64/bsl-analyzer"
        engine.parent.mkdir(parents=True)
        engine.write_bytes(b"analyzer")
        engine.chmod(0o644)

        with self.assertRaisesRegex(SystemExit, "not executable"):
            module.overlay_runtime_files(run_unica, overlay)

    def make_overlay_candidate(self, root: Path) -> tuple[Path, Path]:
        runtime = root / "runtime"
        (runtime / "third-party").mkdir(parents=True)
        (runtime / "third-party/manifest.json").write_text("{}", encoding="utf-8")

        run_unica = runtime / "bin/linux-x64/unica"
        run_unica.parent.mkdir(parents=True)
        run_unica.write_bytes(b"unica")
        candidate = run_unica.with_name("existing")
        candidate.write_bytes(b"candidate")
        return run_unica, candidate

    def test_runtime_overlay_guards_replacement_and_empty_input(self) -> None:
        module = load_assessment_module()
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        run_unica, candidate = self.make_overlay_candidate(root)

        empty = root / "empty"
        empty.mkdir()
        with self.assertRaisesRegex(SystemExit, "empty"):
            module.overlay_runtime_files(run_unica, empty)

        replacement = root / "replacement"
        source = replacement / candidate.relative_to(root / "runtime")
        source.parent.mkdir(parents=True)
        source.write_bytes(b"overlay")
        with self.assertRaisesRegex(SystemExit, "replace candidate"):
            module.overlay_runtime_files(run_unica, replacement)

    def test_runtime_overlay_rejects_symlink(self) -> None:
        module = load_assessment_module()
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        run_unica, candidate = self.make_overlay_candidate(root)

        overlay = root / "overlay"
        overlay.mkdir()
        symlink_or_skip(overlay / "engine", candidate)

        with self.assertRaisesRegex(SystemExit, "contains a symlink"):
            module.overlay_runtime_files(run_unica, overlay)

    def test_runtime_assessment_extracts_an_overlay_archive_with_executable_modes(self) -> None:
        module = load_assessment_module()
        entrypoint = (
            "bin/win-x64/engine-mcp.exe" if os.name == "nt" else "bin/linux-x64/engine-mcp"
        )
        payload = windows_engine_bytes() if os.name == "nt" else b"engine"

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = root / "engine.tar.gz"
            with tarfile.open(archive, "w:gz") as packaged:
                member = tarfile.TarInfo(entrypoint)
                member.mode = 0o755
                member.size = len(payload)
                packaged.addfile(member, io.BytesIO(payload))

            overlay = module.prepare_runtime_overlay(
                archive,
                root / "extracted-overlay",
            )

            engine = overlay / entrypoint
            self.assertEqual(engine.read_bytes(), payload)
            if os.name == "nt":
                self.assertEqual(run_windows_engine(engine), "assessment-engine")
            else:
                self.assertEqual(stat.S_IMODE(engine.stat().st_mode), 0o755)


if __name__ == "__main__":
    unittest.main()
