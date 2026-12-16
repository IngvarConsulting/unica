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
        args = {"clientMode": "thin", "afterPush": "once"}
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

    def test_reject_unapplied_unheld_or_missing_confirmation(self):
        for result in (push(), push(launchReceipt=""),
                       push(launchReceipt="x", appliesDatabaseConfiguration=False),
                       push(launchReceipt="x", steps=[dict(STEP, files=2)]),
                       *(push(launchReceipt="x", agent=dict(AGENT, **change))
                         for change in [dict(reused=False), dict(kept=False),
                                        dict(heldByUnica=False), dict(holders=2)])):
            host = Mock()
            host.run.side_effect = [{"plan": {"steps": [STEP]}}, result]
            with self.assertRaises(RuntimeError):
                bench.update(host, linked=True)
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

    def test_scenario_uses_only_the_matched_receipt_and_waits_for_exit(self):
        for linked in (False, True):
            host = Mock()
            events = []
            host.run.side_effect = self.replies(linked, events)

            @contextmanager
            def client(pid):
                self.assertEqual(pid, 17)
                yield
                events.append("exit")

            with (tempfile.TemporaryDirectory() as directory,
                  patch.object(bench, "thin_client", client),
                  patch.object(bench, "edit"),
                  patch.object(bench, "observe", side_effect=lambda *args: bench.CLOCK())):
                read = Mock()
                row = bench.cycle(host, Path(directory), read, 2, linked)
            self.assertEqual(read.call_args_list, [call(True), call(linked), call(linked), call(True)])
            self.assertEqual(events, ["preview", "push", "launch", "exit", "preview", "push"])
            self.assertNotIn("ticket", json.dumps(row))
            self.assertEqual(row["attached"], linked)

    def replies(self, linked, events):
        def run(op, args, dry=False):
            if op == "launch":
                events.append("launch")
                expected = {"clientMode": "thin"}
                if linked:
                    expected["afterPush"] = "ticket"
                self.assertEqual(args, expected)
                return {"pid": 17}
            self.assertEqual(op, "push")
            if dry:
                events.append("preview")
                self.assertEqual(args, {"sourceSet": "main"})
                return {"plan": {"steps": [STEP]}}
            events.append("push")
            if linked and "exit" not in events:
                self.assertEqual(args, {"sourceSet": "main", "prepareLaunch": True})
                return push(launchReceipt="ticket")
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

    def test_balanced_summary_excludes_both_warmups(self):
        self.assertEqual(bench.schedule(2), "ABABBABAAB")
        fields = ("preview", "push", "launch", "status", "enter", "tail", "ready",
                  "exit", "next_preview", "next_push", "ready_plus_push")
        rows = [dict(linked=mode == "B", warmup=i < 2, **dict.fromkeys(fields, value))
                for i, (mode, value) in enumerate(zip(bench.schedule(1), [90, 80, 1, 4, 6, 3]))]
        summary = bench.summary(rows)["ready"]
        self.assertEqual(summary["ordinary"], dict(min=1, median=2, max=3))
        self.assertEqual(summary["delta"], 3)
        with self.assertRaises(RuntimeError):
            bench.summary(rows[:-1])
