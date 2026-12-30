"""Временные каталоги тестов удаляются, даже если их ещё держит процесс.

Демон Unica держит файлы своего состояния до конца паузы простоя, и Windows
не удаляет открытый файл. Удаление ждёт, а не оставляет каталог; оставленное
тестом прогон называет поимённо.
"""
from __future__ import annotations

import importlib.util
import io
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from scripts.ci import temp_tree

REPO_ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("run_unittest_for_temp", REPO_ROOT / "scripts/ci/run-unittest.py")
run_unittest = importlib.util.module_from_spec(spec)
spec.loader.exec_module(run_unittest)


MEDIUM = ("DaemonCleanupTests",)


@unittest.skipUnless(sys.platform in ("darwin", "linux"), "Unix daemon cleanup")
class DaemonCleanupTests(unittest.TestCase):
    def test_preview_daemon_exits_before_its_test_tree_is_discarded(self):
        from tests.ci import test_acceptance_scenarios as harness

        harness.ensure_binary(REPO_ROOT)
        corpus = harness.load_acceptance_corpus()
        step = next(s for s in corpus["scenarios"] if s["id"] == "S104")["wire"][0]
        with temp_tree.temp_tree("unica preview ") as raw:
            root = Path(raw).resolve()
            state = root / "state"
            state.mkdir()
            workspace = root / "workspace"
            shutil.copytree(REPO_ROOT / corpus["workspace"], workspace)
            server = harness.AcceptanceServer(workspace, state, corpus["protocolVersion"])
            try:
                reply = harness.call_step(server, step, step["args"], "S104")
                self.assertEqual(harness.tool_result(reply)["data"]["mode"], "preview")
                endpoint, = state.glob("daemon-p5-*/endpoint.json")
                pid = json.loads(endpoint.read_bytes())["pid"]
                os.kill(pid, 0)
            finally:
                server.close()
        self.assertFalse(root.exists())
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return
        status = subprocess.run(["ps", "-o", "stat=", "-p", str(pid)],
                                text=True, capture_output=True, check=False)
        if not status.stdout.strip():
            with self.assertRaises(ProcessLookupError):
                os.kill(pid, 0)
        else:
            self.assertTrue(status.stdout.strip().startswith("Z"), status.stdout)


class RemoveTreeTests(unittest.TestCase):
    def test_removal_waits_for_the_holder_and_then_succeeds(self):
        calls = []

        def busy_twice(path, **_options):
            calls.append(path)
            if len(calls) < 3:
                raise PermissionError(32, "busy", str(path))

        with mock.patch.object(temp_tree.shutil, "rmtree", side_effect=busy_twice), \
             mock.patch.object(temp_tree, "_processes", return_value=[]), \
             mock.patch.object(temp_tree.time, "sleep"):
            temp_tree.remove_tree("held", timeout=30)
        self.assertEqual(len(calls), 3)

    def test_a_directory_that_stays_held_is_an_error_naming_it(self):
        clock = iter(range(0, 1000, 10))
        with mock.patch.object(temp_tree.shutil, "rmtree", side_effect=PermissionError(32, "busy")), \
             mock.patch.object(temp_tree, "_processes", return_value=[]), \
             mock.patch.object(temp_tree.time, "sleep"), \
             mock.patch.object(temp_tree.time, "monotonic", side_effect=lambda: next(clock)):
            with self.assertRaisesRegex(OSError, "held.*не удалён за 30 с"):
                temp_tree.remove_tree("held", timeout=30)

    def test_only_processes_naming_a_path_inside_the_tree_are_stopped(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw).resolve()
            processes = [
                (4242, f"unica.exe --daemon --state-root {root / 'state'} --core-identity x"),
                (4343, f"bsl-analyzer serve {root / 'workspace' / 'src'}"),
                (4444, f"unica.exe --daemon --state-root {root.parent / 'elsewhere' / 'state'}"),
                (os.getpid(), f"python -m unittest {root}"),
            ]
            with mock.patch.object(temp_tree, "_processes", return_value=processes), \
                 mock.patch.object(temp_tree.os, "kill") as kill:
                self.assertEqual(temp_tree.stop_holders(raw), [4242, 4343])
            self.assertEqual([call.args[0] for call in kill.call_args_list], [4242, 4343])

    def test_unix_cleanup_matches_daemon_endpoint_and_analyzer_workspace(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw).resolve()
            record = root / "state/daemon-p5-abc/endpoint.json"
            record.parent.mkdir(parents=True)
            record.write_text('{"pid":4242}')
            processes = [
                (4242, ["unica", "--daemon", "--state-root", str(root / "state"), "--core-identity", "abc"]),
                (4343, ["bsl-analyzer", "serve", str(root / "workspace" / "src")]),
                (4444, ["unica", "--daemon", "--state-root", str(root.parent / "elsewhere" / "state"), "--core-identity", "abc"]),
                (os.getpid(), f"python -m unittest {root}"),
            ]
            with mock.patch.object(temp_tree, "_processes", return_value=processes), \
                 mock.patch.object(temp_tree.os, "kill") as kill:
                self.assertEqual(temp_tree.stop_holders(raw), [4242, 4343])
            self.assertEqual([call.args[0] for call in kill.call_args_list], [4242, 4343])

    def test_linux_services_require_their_own_workspace_argument(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw).resolve() / "with spaces"
            neighbour = root.with_name(root.name + "-extra")
            analyzer = ["bsl-analyzer", "mcp", "serve", "--profile", "workspace", "--source-dir"]
            service = ["unica", "--workspace-service", "--core-identity", "abc", "--workspace-root"]
            processes = [
                (41, [*analyzer, str(root / "src"), "--cache-dir", str(neighbour)]),
                (42, [*service, str(root), "--source-root", str(root / "src")]),
                (43, [*analyzer, str(neighbour), "--cache-dir", str(root)]),
                (44, [*service, str(neighbour), "--source-root", str(root / "src")]),
            ]
            with mock.patch.object(temp_tree, "_processes", return_value=processes), \
                 mock.patch.object(temp_tree.os, "kill") as kill:
                self.assertEqual(temp_tree.stop_holders(root), [41, 42])
                self.assertEqual([call.args[0] for call in kill.call_args_list], [41, 42])

    @unittest.skipIf(os.name == "nt", "Unix daemon ownership")
    def test_cleanup_rejects_neighbour_unrelated_command_and_wrong_pid(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw).resolve() / "with spaces"
            state = root / "state"
            record = state / "daemon-p5-abc/endpoint.json"
            record.parent.mkdir(parents=True)
            record.write_text('{"pid":35}')
            neighbour = root.with_name(root.name + "-extra") / "state"
            (neighbour / "daemon-p5-abc").mkdir(parents=True)
            (neighbour / "daemon-p5-abc/endpoint.json").write_text('{"pid":31}')
            (root / "alias").symlink_to(neighbour, target_is_directory=True)

            def daemon(directory):
                return ["/bin/unica", "--daemon", "--state-root", str(directory), "--core-identity", "abc"]

            processes = [
                (31, daemon(neighbour)),
                (31, daemon(root / "alias")),
                (32, ["cat", str(state)]),
                (33, daemon(state)),
                (34, ["echo", *daemon(state)]),
            ]
            with mock.patch.object(temp_tree, "_processes", return_value=processes), \
                 mock.patch.object(temp_tree.os, "kill") as kill:
                self.assertEqual(temp_tree.stop_holders(root), [])
                kill.assert_not_called()

    @unittest.skipIf(os.name == "nt", "Unix process lifetime")
    def test_live_holder_blocks_removal_until_exit_or_timeout(self):
        with mock.patch.object(temp_tree, "stop_holders", return_value=[4242]), \
             mock.patch.object(temp_tree.os, "kill") as probe, \
             mock.patch.object(temp_tree.subprocess, "run", side_effect=OSError), \
             mock.patch.object(temp_tree.shutil, "rmtree") as remove:
            with self.assertRaisesRegex(TimeoutError, "4242"):
                temp_tree.remove_tree("held", timeout=0)
            probe.assert_called_once_with(4242, 0)
            remove.assert_not_called()

    @unittest.skipIf(os.name == "nt", "Unix daemon ownership")
    def test_replaced_tree_does_not_authorize_its_target(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw).resolve()
            other = root / "other"
            record = other / "state/daemon-p5-abc/endpoint.json"
            record.parent.mkdir(parents=True)
            record.write_text('{"pid":35}')
            alias = root / "alias"
            alias.symlink_to(other, target_is_directory=True)
            process = ["unica", "--daemon", "--state-root", str(other / "state"), "--core-identity", "abc"]
            with mock.patch.object(temp_tree, "_processes", return_value=[(35, process)]), \
                 mock.patch.object(temp_tree.os, "kill") as kill:
                with self.assertRaises(OSError):
                    temp_tree.remove_tree(alias, timeout=0)
                kill.assert_not_called()
            self.assertTrue(record.is_file())

    @unittest.skipIf(os.name == "nt", "Unix daemon ownership")
    def test_link_substituted_after_stop_cannot_change_target_permissions(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw) / "tree"
            other = Path(raw) / "other"
            root.mkdir()
            other.mkdir()
            mode = other.stat().st_mode

            def replace_root(*args, **kwargs):
                root.rmdir()
                root.symlink_to(other, target_is_directory=True)
                return []

            with mock.patch.object(temp_tree, "stop_holders", side_effect=replace_root):
                with self.assertRaises(OSError):
                    temp_tree.remove_tree(root, timeout=0)
            with self.assertRaises(PermissionError):
                temp_tree._writable_and_retry(os.unlink, root, PermissionError())
            self.assertEqual(other.stat().st_mode, mode)
            self.assertTrue(root.is_symlink())

    @unittest.skipIf(os.name == "nt", "Unix daemon ownership")
    def test_unverified_daemon_prevents_removal_without_signalling(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw).resolve() / "tree"
            record = root / "state/daemon-p5-abc/endpoint.json"
            record.parent.mkdir(parents=True)
            daemon = ["unica", "--daemon", "--state-root", str(root / "state"), "--core-identity", "abc"]
            other = Path(raw) / "other.json"
            other.write_text('{"pid":35}')
            with mock.patch.object(temp_tree, "_processes", return_value=[(35, daemon)]), \
                 mock.patch.object(temp_tree.os, "kill") as kill:
                for kind in ("missing", "stale", "symlink", "oversize", "fifo"):
                    with self.subTest(kind=kind):
                        record.unlink(missing_ok=True)
                        if kind == "stale":
                            record.write_text('{"pid":91}')
                        elif kind == "symlink":
                            record.symlink_to(other)
                        elif kind == "oversize":
                            record.write_text('{"pid":35}' + ' ' * 16384)
                        elif kind == "fifo":
                            os.mkfifo(record)
                        with self.assertRaisesRegex(TimeoutError, "35"):
                            temp_tree.remove_tree(root, timeout=0)
                        kill.assert_not_called()
                        self.assertTrue(root.exists())

    @unittest.skipIf(os.name == "nt", "Unix daemon ownership")
    def test_cleanup_waits_for_publication_and_rechecks_the_process(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw).resolve() / "tree"
            record = root / "state/daemon-p5-abc/endpoint.json"
            record.parent.mkdir(parents=True)
            daemon = ["unica", "--daemon", "--state-root", str(root / "state"), "--core-identity", "abc"]

            def publish(_delay):
                kill.assert_not_called()
                record.write_text('{"pid":36}')

            with mock.patch.object(temp_tree, "_processes", side_effect=[[(35, daemon)], [(36, daemon)]]), \
                 mock.patch.object(temp_tree.time, "sleep", side_effect=publish), \
                 mock.patch.object(temp_tree.os, "kill", side_effect=[None, ProcessLookupError]) as kill:
                temp_tree.remove_tree(root)
                self.assertEqual(kill.call_args_list, [mock.call(36, temp_tree.signal.SIGTERM), mock.call(36, 0)])
            self.assertFalse(root.exists())

    @unittest.skipIf(os.name == "nt", "Unix process lifetime")
    def test_unreaped_process_does_not_hold_the_tree(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw) / "test"
            root.mkdir()
            with mock.patch.object(temp_tree, "stop_holders", return_value=[4242]), \
                 mock.patch.object(temp_tree.os, "kill"), \
                 mock.patch.object(temp_tree.subprocess, "run") as ps:
                ps.return_value.stdout = "4242 Z+\n"
                ps.return_value.returncode = 0
                temp_tree.remove_tree(root, timeout=0)
            self.assertFalse(root.exists())

    def test_a_read_only_file_is_removed(self):
        with tempfile.TemporaryDirectory() as raw:
            tree = Path(raw, "tree")
            tree.mkdir()
            locked = tree / "objects.pack"
            locked.write_bytes(b"pack")
            os.chmod(locked, stat.S_IREAD)
            with mock.patch.object(temp_tree, "_processes", return_value=[]):
                temp_tree.remove_tree(tree, timeout=5)
            self.assertFalse(tree.exists())

    def test_the_context_removes_its_directory(self):
        with mock.patch.object(temp_tree, "_processes", return_value=[]),              temp_tree.temp_tree("temp-tree-test-") as path:
            Path(path, "file").write_text("x", encoding="utf-8")
        self.assertFalse(Path(path).exists())


class TempLedgerTests(unittest.TestCase):
    def test_each_test_is_named_with_what_it_left_and_the_run_directory_goes(self):
        saved = {name: os.environ.get(name) for name in ("TEMP", "TMP", "TMPDIR")}
        saved_tempdir = tempfile.tempdir
        try:
            ledger = run_unittest.TempLedger()
            self.assertEqual(Path(tempfile.gettempdir()), ledger.root)
            before = ledger.entries()
            (ledger.root / "left-by-test").mkdir()
            self.assertEqual(ledger.record("module.Class.test_leaks", before), ["left-by-test"])
            self.assertEqual(ledger.record("module.Class.test_clean", ledger.entries()), [])
            stream = io.StringIO()
            ledger.close(stream)
            self.assertIn("module.Class.test_leaks: left-by-test", stream.getvalue())
            self.assertNotIn("test_clean", stream.getvalue())
            self.assertFalse(ledger.root.exists())
            # The run's TEMP was its own: the caller's comes back.
            self.assertEqual(tempfile.tempdir, saved_tempdir)
            self.assertEqual(os.environ.get("TEMP"), saved["TEMP"])
        finally:
            tempfile.tempdir = saved_tempdir
            for name, value in saved.items():
                if value is None:
                    os.environ.pop(name, None)
                else:
                    os.environ[name] = value


if __name__ == "__main__":
    unittest.main()
