"""Prepared binary consumers reject stale, test-feature and substituted bytes."""
from __future__ import annotations
import copy
from concurrent.futures import ThreadPoolExecutor
import io
import json
import os
from pathlib import Path
import site
import sys
import subprocess
import tarfile
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts/ci"))
import prepared_binary as product


def check_git_around_fixture():
    # On Windows, restoring an empty setting through os.environ can drop it for children.
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "dev"))
    expected = os.environ["GIT_CONFIG_VALUE_0"] + "\n"
    command = ["git", "config", "--get", "demo.empty"]
    before = subprocess.check_output(command, text=True)
    writes = []

    def observe(event, args):
        if event in ("os.putenv", "os.unsetenv") and os.fsdecode(args[0]) == "GIT_CONFIG_VALUE_0":
            writes.append(event)

    sys.addaudithook(observe)
    result = unittest.main(module=None, exit=False).result
    after = subprocess.check_output(command, text=True)
    if not result.wasSuccessful() or result.testsRun != 1 or result.skipped:
        sys.exit("Expected one successful fixture")
    if before != expected or after != expected or writes:
        sys.exit(f"Expected {expected!r}, got {before!r} then {after!r}, writes: {writes}")


class FixtureEnvironmentTests(unittest.TestCase):
    def test_fixtures_preserve_inherited_git_settings(self):
        probe = "from test_ci_prepared_binary import check_git_around_fixture; check_git_around_fixture()"
        env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        # Keep packages installed with pip --user visible under the temporary HOME.
        env["PYTHONUSERBASE"] = site.getuserbase()
        for name in (
            "test_ci_prepared_binary.PreparedBinaryTests.test_ci_without_manifest_refuses_instead_of_building",
            "test_queue_tests.ChoiceTests.test_a_lock_that_cannot_be_read_runs_everything",
            "test_rust_inventory_baseline.InventoryBaselineTests.test_own_pull_request_comes_from_the_event_payload",
            "test_codex_review.Worktree.test_review_runs_at_the_worktree_root",
        ):
            for value in ("", "ok"):
                with self.subTest(test=name, value=value), tempfile.TemporaryDirectory() as home:
                    child = dict(env, HOME=home, USERPROFILE=home, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
                                 GIT_CONFIG_COUNT="1", GIT_CONFIG_KEY_0="demo.empty", GIT_CONFIG_VALUE_0=value)
                    result = subprocess.run(
                        [sys.executable, "-B", "-X", "utf8", "-c", probe, name],
                        cwd=Path(__file__).parent, env=child, capture_output=True,
                    )
                    self.assertEqual(result.returncode, 0, result.stderr.decode(errors="replace"))


def binary_environment(values):
    return patch.object(product, "os", SimpleNamespace(name=os.name, environ=values))


class PreparedBinaryTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.identity = {"sha": "a" * 40, "sourceDigest": "source", "os": "Linux", "target": "x86_64-unknown-linux-gnu", "toolchain": "rustc pinned", "cfg": ["unix"], "rustflags": {}, "lockSha256": "lock"}
        self.prepared = self.root / "prepared"
        self.prepared.mkdir()
        self.binary = self.prepared / "unica"
        self.binary.write_bytes(b"ordinary-product-bytes")
        self.binary.chmod(0o555)
        self.manifest = self.prepared / "manifest.json"
        self.document = {"schemaVersion": 1, "kind": "ordinary-product", "identity": self.identity,
                         "profile": "dev", "features": ["default"], "binary": "unica", "mode": 0o555,
                         "sha256": product.digest(self.binary), "bytes": self.binary.stat().st_size}
        self.save()

    def save(self):
        self.manifest.write_text(json.dumps(self.document))

    def test_verified_consumer_does_not_call_cargo_and_uses_immutable_path(self):
        with binary_environment({product.MANIFEST_ENV: str(self.manifest)}), \
             patch.object(product, "identity", return_value=self.identity), patch.object(product.subprocess, "run") as build:
            self.assertEqual(product.ensure_binary(self.root), self.binary.resolve())
            self.assertEqual(product.binary_path(self.root), self.binary.resolve())
        build.assert_not_called()

    def test_missing_or_empty_manifest_never_falls_back_to_build(self):
        for path in ("", str(self.root / "missing.json")):
            with self.subTest(path=path), binary_environment({product.MANIFEST_ENV: path}), \
                 patch.object(product.subprocess, "run") as build:
                with self.assertRaises((ValueError, FileNotFoundError)):
                    product.ensure_binary(self.root)
                build.assert_not_called()

    def test_ci_without_manifest_refuses_instead_of_building(self):
        with binary_environment({"GITHUB_ACTIONS": "true"}), patch.object(product.subprocess, "run") as build:
            with self.assertRaisesRegex(ValueError, product.MANIFEST_ENV):
                product.ensure_binary(self.root)
        build.assert_not_called()

    def test_local_build_without_manifest_is_announced_and_uses_the_one_ordinary_command(self):
        binary = self.root / "target" / "debug" / ("unica.exe" if os.name == "nt" else "unica")
        binary.parent.mkdir(parents=True)
        binary.write_bytes(b"local build")
        stderr = io.StringIO()
        with binary_environment({}), patch.dict(product._LOCAL_BUILDS, clear=True), \
             patch.object(product.subprocess, "run") as build, patch.object(sys, "stderr", stderr):
            self.assertEqual(product.ensure_binary(self.root), binary.resolve())
            self.assertEqual(product.ensure_binary(self.root), binary.resolve())
        build.assert_called_once_with(product.LOCAL_BUILD, cwd=self.root, check=True)
        self.assertEqual(product.LOCAL_BUILD, ["cargo", "build", "--quiet", "--locked", "-p", "unica-product", "--bin", "unica"])
        self.assertIn(" ".join(product.LOCAL_BUILD), stderr.getvalue())
        self.assertIn(f"{product.MANIFEST_ENV}=DIR/manifest.json", stderr.getvalue())

    def test_wrong_source_target_toolchain_features_or_path_are_rejected(self):
        """rule: INV.WIRE.SDK-TRANSPORT"""
        changes = [("features", ["default", "receipt-ledger-test-support"]), ("features", []),
                   ("profile", "release"), ("binary", "../unica"), ("mode", 0o755), ("schemaVersion", 999)]
        for field, value in changes:
            with self.subTest(field=field, value=value):
                original = copy.deepcopy(self.document)
                self.document[field] = value
                self.save()
                with self.assertRaises(ValueError):
                    product.verify(self.manifest, self.root, expected=self.identity)
                self.document = original
        self.save()
        for field in self.identity:
            changed = {**self.identity, field: "different"}
            with self.subTest(identity=field), self.assertRaises(ValueError):
                product.verify(self.manifest, self.root, expected=changed)

    def test_substituted_bytes_and_writable_files_are_rejected(self):
        self.binary.chmod(0o755)
        if os.name != "nt":
            with self.assertRaises(ValueError):
                product.verify(self.manifest, self.root, expected=self.identity)
        self.binary.write_bytes(b"substituted")
        self.binary.chmod(0o555)
        with self.assertRaises(ValueError):
            product.verify(self.manifest, self.root, expected=self.identity)

    def test_archive_roundtrip_is_deterministic_and_checks_members_before_publication(self):
        first, second = self.root / "first.tar.gz", self.root / "second.tar.gz"
        with patch.object(product, "identity", return_value=self.identity):
            product.pack(self.manifest, first, self.root)
            product.pack(self.manifest, second, self.root)
            self.assertEqual(first.read_bytes(), second.read_bytes())
            binary = product.unpack(first, self.root / "extracted", self.root)
            self.assertEqual(binary.read_bytes(), self.binary.read_bytes())
            self.assertEqual(product.verify(binary.parent / "manifest.json", self.root), binary)
            for name, kind in (("../outside", tarfile.REGTYPE), ("unica", tarfile.SYMTYPE)):
                bad = self.root / "bad.tar.gz"
                with tarfile.open(bad, "w:gz") as archive:
                    member = tarfile.TarInfo(name)
                    member.type, member.size = kind, 1
                    archive.addfile(member, io.BytesIO(b"x"))
                destination = self.root / "not-published"
                with self.assertRaises(ValueError):
                    product.unpack(bad, destination, self.root)
                self.assertFalse(destination.exists())

    def test_source_digest_includes_new_modified_deleted_and_executable_inputs(self):
        source = self.root / "source.rs"
        source.write_text("before")
        with patch.object(product.subprocess, "check_output", return_value=b"source.rs\0"):
            before = product.source_digest(self.root)
            source.write_text("after")
            self.assertNotEqual(before, product.source_digest(self.root))
            source.unlink()
            self.assertNotEqual(before, product.source_digest(self.root))

    def test_relative_tools_fixture_keeps_shared_checkout_identity_while_alive(self):
        checkout = self.root / "checkout"
        checkout.mkdir()
        source = checkout / "source.rs"
        source.write_text("original source")
        for command in (["git", "init", "-q"], ["git", "add", "source.rs"]):
            subprocess.run(command, cwd=checkout, check=True, capture_output=True)
        before = product.source_digest(checkout)
        self.identity["sourceDigest"] = before
        self.save()

        # Invoke the same creator as the product case, under a shared checkout
        # cwd. Hold its real files until the parent finishes verification.
        script = "\n".join([
            "import json, os, sys",
            "sys.path.insert(0, sys.argv[1])",
            "from test_product_contracts import ProductContractTests, RELATIVE_TOOL_CONTRACT_TIMEOUT_SECONDS",
            "case = ProductContractTests('test_tool_help_contracts_accept_relative_tools_dir')",
            "with case.relative_tool_contract_fixture() as (cwd, tools):",
            "    files = sorted((cwd / tools).iterdir())",
            "    print(json.dumps({'files': [str(p) for p in files], 'relative': not tools.is_absolute(),",
            "                      'executable': all(os.access(p, os.X_OK) for p in files),",
            "                      'innerTimeout': RELATIVE_TOOL_CONTRACT_TIMEOUT_SECONDS}), flush=True)",
            "    if sys.stdin.readline().strip() != 'release': raise RuntimeError('barrier not released')",
            "    case.assertEqual(case.check_relative_tool_contracts(cwd, tools), [])",
        ])
        child = subprocess.Popen(
            [sys.executable, "-c", script, str(Path(__file__).resolve().parent)],
            cwd=checkout, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True,
        )
        released = False
        completion_timeout = 15
        with ThreadPoolExecutor(max_workers=1) as reader:
            try:
                # The timeout is a hang fuse, not synchronization by elapsed time.
                ready = reader.submit(child.stdout.readline).result(timeout=15)
                self.assertTrue(ready, "fixture child exited before the barrier")
                held = json.loads(ready)
                # The inner checker must report its own timeout and diagnostics
                # before the outer process/cleanup fuse can terminate it.
                completion_timeout = held["innerTimeout"] + 15
                files = [Path(p) for p in held["files"]]
                self.assertEqual(
                    {p.name for p in files},
                    {"bsl-analyzer.py", "v8-runner.py"},
                )
                self.assertTrue(held["relative"])
                self.assertTrue(held["executable"])
                self.assertTrue(all(p.is_file() for p in files))
                observed = {**self.identity, "sourceDigest": product.source_digest(checkout)}
                self.assertEqual(observed, self.identity)
                self.assertEqual(product.verify(self.manifest, checkout, expected=observed), self.binary.resolve())
                released = True
                stdout, stderr = child.communicate("release\n", timeout=completion_timeout)
                self.assertEqual(child.returncode, 0, stdout + stderr)
            finally:
                if child.poll() is None:
                    try:
                        # Let the creator leave its context and remove fixtures
                        # even when the parent's identity assertion fails.
                        child.communicate(None if released else "release\n", timeout=completion_timeout)
                    except subprocess.TimeoutExpired:
                        child.kill()
                child.wait(timeout=15)
                for stream in (child.stdin, child.stdout, child.stderr):
                    stream.close()
        self.assertTrue(all(not p.exists() for p in files))
        self.assertEqual(product.source_digest(checkout), before)

        # Isolation must not hide real modified or newly introduced source input.
        for change in ("tracked", "untracked"):
            with self.subTest(source_change=change):
                changed = source if change == "tracked" else checkout / "new.rs"
                changed.write_text("changed source")
                observed = {**self.identity, "sourceDigest": product.source_digest(checkout)}
                with self.assertRaisesRegex(ValueError, "another source tree"):
                    product.verify(self.manifest, checkout, expected=observed)
                if change == "tracked":
                    source.write_text("original source")
                else:
                    changed.unlink()


if __name__ == "__main__":
    unittest.main()
