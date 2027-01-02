from __future__ import annotations

from contextlib import contextmanager
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, call, patch


SCRIPT = Path(__file__).resolve().parents[2] / "scripts/dev/measure-designer.py"
spec = importlib.util.spec_from_file_location("measure_designer", SCRIPT)
bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bench)

STEP = {"sourceSet": "main", "mode": "partial", "files": 1}
AGENT = {"kept": True, "reused": True, "heldByUnica": True, "holders": 1}


def push(**overrides):
    return dict({"steps": [STEP], "appliesDatabaseConfiguration": True,
                 "agent": AGENT}, **overrides)


def state(**overrides):
    live = dict(this_project=True, key="current", keeper_pid=11, agent_pid=12,
                holders=[{"pid": 13, "started_at": "birth"}], busy=None,
                connected=False, closing=False, attached=False)
    return {"agents": [dict(live, **overrides)]}


class DesignerTests(unittest.TestCase):
    def test_existing_directory_cannot_be_used_as_a_fixture(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.assertRaises(FileExistsError):
                bench.provision(root, "8.5.4.2028")
            self.assertEqual(list(root.iterdir()), [])

    def test_task_polling_never_replays_launch(self):
        client = object.__new__(bench.Designer)
        client.call = Mock(side_effect=[
            {"task": {"taskId": "t", "status": "queued"}},
            {"task": {"taskId": "t", "status": "working"}},
            {"op": "launch", "dryRun": False, "pid": 25},
        ])
        args = {"clientMode": "thin"}
        self.assertEqual(client.run("launch", args)["pid"], 25)
        self.assertEqual(client.call.call_args_list, [
            call("run", {"op": "launch", "args": args, "dryRun": False}),
            call("task.result", {"taskId": "t", "waitMs": 5000}),
            call("task.result", {"taskId": "t", "waitMs": 5000}),
        ])

    def test_wrong_preview_blocks_execution(self):
        for changes in ({"mode": "full"}, {"files": 2}, {"sourceSet": "other"}):
            host = Mock()
            host.run.return_value = {"plan": {"steps": [dict(STEP, **changes)]}}
            with self.assertRaises(RuntimeError):
                bench.update(host)
            host.run.assert_called_once_with("push", {"sourceSet": "main"}, dry=True)

    def test_reject_unapplied_or_unheld_push(self):
        for result in (push(appliesDatabaseConfiguration=False),
                       push(steps=[dict(STEP, files=2)]),
                       *(push(agent=dict(AGENT, **change))
                         for change in [dict(reused=False), dict(kept=False),
                                        dict(heldByUnica=False), dict(holders=2)])):
            host = Mock()
            host.run.side_effect = [{"plan": {"steps": [STEP]}}, result]
            with self.assertRaises(RuntimeError):
                bench.update(host)
            self.assertEqual(host.run.call_count, 2)

    def test_unreachable_keeper_is_not_a_disconnected_agent(self):
        for changes in (dict(holders=[]), dict(this_project=False), dict(attached=None),
                        dict(busy="push"), dict(closing=True), dict(connected=True),
                        dict(attached=True), dict(agent_pid=0), dict(keeper_pid=0)):
            with self.assertRaises(RuntimeError):
                bench.identity(state(**changes), False)
        original = bench.identity(state(), False)
        for changes in (dict(key="other"), dict(agent_pid=14), dict(keeper_pid=15),
                        dict(holders=[{"pid": 13, "started_at": "different"}])):
            self.assertNotEqual(bench.identity(state(**changes), False), original)
        self.assertEqual(bench.identity(state(attached=True), True), original)

    def test_optional_attachment_still_requires_an_observed_boolean(self):
        for value in (None, 0, "true", 1):
            with self.subTest(value=value), self.assertRaises(RuntimeError):
                bench.identity(state(attached=value), None)
        for value in (True, False):
            self.assertEqual(bench.identity(state(attached=value), None),
                             bench.identity(state(attached=value), value))

    def test_push_failure_stops_before_launch(self):
        host = Mock()
        host.run.side_effect = [{"plan": {"steps": [STEP]}}, RuntimeError("push failed")]
        with patch.object(bench, "edit"), self.assertRaisesRegex(RuntimeError, "push failed"):
            bench.cycle(host, Path("."), Mock(), 2)
        self.assertEqual([c.args[0] for c in host.run.call_args_list], ["push", "push"])

    def test_scenario_launches_after_update_and_waits_for_exit(self):
        host = Mock()
        events = []
        host.run.side_effect = self.replies(events)

        @contextmanager
        def client(pid):
            self.assertEqual(pid, 17)
            yield
            events.append("exit")

        with (tempfile.TemporaryDirectory() as directory,
              patch.object(bench, "thin_client", client),
              patch.object(bench, "edit"),
              patch.object(bench, "observe", side_effect=lambda *args: bench.CLOCK())):
            for attached in (True, False):
                with self.subTest(attached=attached):
                    events.clear()
                    read = Mock(return_value=attached)
                    row = bench.cycle(host, Path(directory), read, 2)
                    self.assertIs(row["attached"], attached)
                    self.assertEqual(read.call_args_list,
                                     [call(True), call(None), call(attached), call(True)])
                    self.assertEqual(events, ["preview", "push", "launch", "exit", "preview", "push"])

    def replies(self, events):
        def run(op, args, dry=False):
            if op == "launch":
                events.append("launch")
                self.assertEqual(args, {"clientMode": "thin"})
                return {"pid": 17}
            self.assertEqual(op, "push")
            if dry:
                events.append("preview")
                self.assertEqual(args, {"sourceSet": "main"})
                return {"plan": {"steps": [STEP]}}
            events.append("push")
            self.assertEqual(args, {"sourceSet": "main"})
            return push()
        return run

    def test_client_exit_is_observed_even_if_a_marker_fails(self):
        api = Mock()
        api.OpenProcess.return_value = 19

        def image(_handle, _flags, buffer, _size):
            buffer.value = "1cv8c.exe"
            return True

        api.QueryFullProcessImageNameW.side_effect = image
        api.WaitForSingleObject.return_value = 258
        with patch.object(bench.ctypes, "WinDLL", return_value=api, create=True):
            with self.assertRaisesRegex(RuntimeError, "marker failed"):
                with bench.thin_client(17):
                    raise RuntimeError("marker failed")
        api.WaitForSingleObject.assert_called_once_with(19, bench.LIMIT * 1000)
        api.CloseHandle.assert_called_once_with(19)

    def test_stale_client_answer_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            marker = Path(directory) / "version"
            marker.write_text("old", encoding="utf8")
            with self.assertRaisesRegex(RuntimeError, "different version"):
                bench.observe(marker, "new", bench.CLOCK() + 1)

    def test_measure_separates_preparation_polls_and_runner_observations(self):
        pending = []

        def respond(method, params):
            if method == "initialize":
                return {}
            self.assertEqual(method, "tools/call")
            args = params["arguments"]
            if params["name"] == "unica.task.result":
                self.assertEqual(args["taskId"], "t")
                data = pending.pop(0)
            else:
                self.assertEqual(params["name"], "unica.run")
                self.assertFalse(pending)
                data = dict(op=args["op"], dryRun=args["dryRun"])
                if args["op"] == "launch":
                    data.update(pid=17)
                elif args["op"] == "push" and args["dryRun"]:
                    data.update(plan={"steps": [STEP]})
                elif args["op"] == "push":
                    pending.extend([{"task": {"taskId": "t", "status": "working"}},
                                    dict(data, **push())])
                    data = {"task": {"taskId": "t", "status": "queued"}}
            return {"structuredContent": {"ok": True, "data": data}}

        with (tempfile.TemporaryDirectory() as directory,
              patch.object(bench.threading, "Thread"),
              patch.object(bench.Designer, "request", side_effect=respond),
              patch.object(bench.Designer, "send"),
              patch.object(bench, "session") as session,
              patch.object(bench, "provision", return_value={}),
              patch.object(bench, "status", return_value=("same", True)) as status,
              patch.object(bench, "thin_client"),
              patch.object(bench, "edit"),
              patch.object(bench, "observe", side_effect=lambda *args: bench.CLOCK())):
            root = Path(directory)
            for file in ["unica.exe", "v8-runner-windows-x86_64/v8-runner.exe"]:
                path = root / "bin/win-x64" / file
                path.parent.mkdir(parents=True, exist_ok=True)
                path.touch()
            session.return_value.__enter__.return_value = bench.Designer(None, root)
            report = bench.measure(root, root, "8.5.4.2028", 1)
            rows = [json.loads(line) for line in (root / "cycles.jsonl").read_bytes().splitlines()]

        self.assertFalse(pending)
        prep = report["preparation"]
        self.assertEqual(prep["create"], {"mcp.infobase.create.preview": 1,
                                          "mcp.infobase.create.execute": 1})
        update = {"mcp.push.preview": 1, "mcp.push.execute": 1, "mcp.task.result": 2}
        self.assertEqual(prep["firstUpdate"]["requests"], update)
        self.assertEqual(prep["retainedUpdate"]["requests"], {**update, "runner.agent.status": 1})
        self.assertEqual(status.call_count, 13)
        self.assertEqual([r["warmup"] for r in rows], [True, False, False])
        for row in rows:
            self.assertEqual(row["requests"], {
                "mcp.push.preview": 2, "mcp.push.execute": 2, "mcp.launch.execute": 1,
                "mcp.task.result": 4, "runner.agent.status": 4,
            })
        self.assertEqual(report["unobserved"], ["runnerPushProcesses", "sourceFileReads"])

    def test_summary_excludes_the_warmup(self):
        fields = ("preview", "push", "launch", "status", "enter", "tail", "ready",
                  "exit", "next_preview", "next_push", "ready_plus_push")
        rows = [dict(warmup=i == 0, **dict.fromkeys(fields, value))
                for i, value in enumerate([90, 1, 3])]
        self.assertEqual(bench.summary(rows)["ready"], dict(min=1, median=2, max=3))
        with self.assertRaises(RuntimeError):
            bench.summary(rows[:1])
