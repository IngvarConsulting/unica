from __future__ import annotations

import importlib.util
import hashlib
import json
import os
import re
import stat
import subprocess
from unittest.mock import patch
import tempfile
import unittest
from pathlib import Path

if __package__:
    from .package_tree_fixture import assert_executable_bit_changes_hash
else:
    from package_tree_fixture import assert_executable_bit_changes_hash


TOOLCHAIN_REPOSITORY = "https://github.com/IngvarConsulting/unica-toolchain"
# Independent of the packager's map: omitting a supported host must fail the test.
EXPECTED_HOST_MANIFEST_DIRS = {
    "codex": ".codex-plugin",
    "claude": ".claude-plugin",
    "zcode": ".zcode-plugin",
}


def load_package_module():
    module_path = Path(__file__).resolve().parents[2] / "scripts" / "ci" / "package-unica-plugin.py"
    spec = importlib.util.spec_from_file_location("package_unica_plugin", module_path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"failed to load {module_path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


SCRIPT_INTERPRETERS = {"python", "python3", "bash", "powershell", "pwsh"}


def script_interpreter_launches(source: str) -> list[str]:
    if __package__:
        from .rust_process_calls import command_calls
    else:
        from rust_process_calls import command_calls

    return [
        name for call in command_calls(source.encode())
        if (name := call.program.removesuffix(".exe")) in SCRIPT_INTERPRETERS
    ]


class PackageUnicaPluginTests(unittest.TestCase):
    def test_package_tree_hash_frames_path_and_content_boundaries(self) -> None:
        module = load_package_module()
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        first = root / "first"
        second = root / "second"
        first.mkdir()
        second.mkdir()
        (first / "a").write_bytes(b"x\0y")
        (first / "z").write_bytes(b"w")
        (second / "a").write_bytes(b"x\0yz\0w")

        first_digest = module.package_tree_sha256(first)
        self.assertEqual(
            first_digest,
            "b849d8517c4382efe5ab53dbed90a249ae953f7695a806b260aa3c9d07782a34",
        )
        self.assertNotEqual(first_digest, module.package_tree_sha256(second))

    def test_package_tree_hash_frames_the_executable_bit(self) -> None:
        # Тот же кадр, что у proof: бит исполнения входит в идентичность
        # пакета, иначе потерянный `+x` у bootstrap пройдёт сверку.
        module = load_package_module()
        assert_executable_bit_changes_hash(self, module.package_tree_sha256)

    def test_package_tree_hash_rejects_symlinks(self) -> None:
        module = load_package_module()
        root = Path(self.enterContext(tempfile.TemporaryDirectory())) / "linked"
        root.mkdir()
        (root / "real").write_bytes(b"payload")
        try:
            (root / "alias").symlink_to("real")
        except OSError as error:
            if getattr(error, "winerror", None) != 1314:
                raise
            self.skipTest("host capability symlink: missing Windows privilege (WinError 1314)")

        with self.assertRaisesRegex(SystemExit, "symlink"):
            module.package_tree_sha256(root)

    def test_runtime_metadata_asset_must_be_an_object(self) -> None:
        module = load_package_module()
        with tempfile.TemporaryDirectory() as tmp:
            metadata_root = Path(tmp)
            (metadata_root / "unica-runtime-linux-x64.json").write_text(
                json.dumps(
                    {
                        "schemaVersion": 2,
                        "artifact": "unica",
                        "role": "core",
                        "version": "0.12.0",
                        "pluginVersion": "0.12.0",
                        "target": "linux-x64",
                        "targetTriple": "x86_64-unknown-linux-gnu",
                        "asset": None,
                        "files": [
                            {
                                "path": "bin/linux-x64/unica",
                                "sha256": "a" * 64,
                                "executable": True,
                            }
                        ],
                        "entrypoint": "bin/linux-x64/unica",
                    }
                ),
                encoding="utf-8",
            )

            with self.assertRaisesRegex(SystemExit, "asset.*object"):
                module.load_runtime_metadata(metadata_root, plugin_version="0.12.0")

    def make_lock(self) -> dict:
        return {
            "schemaVersion": 1,
            "targets": {
                "darwin-arm64": {"targetTriple": "aarch64-apple-darwin"},
                "linux-x64": {"targetTriple": "x86_64-unknown-linux-gnu"},
            },
            "tools": [
                {
                    "name": "v8-runner",
                    "version": "0.3.0",
                    "repository": "https://example.invalid/v8-runner",
                    "sourceTag": "v0.3.0",
                    "sourceCommit": "abc",
                    "license": "MIT",
                    "assets": {
                        "darwin-arm64": {"assetName": "v8-runner"},
                        "linux-x64": {"assetName": "v8-runner"},
                    },
                }
            ],
        }

    def test_source_mcp_declares_single_unica_orchestrator(self) -> None:
        """rule: INV.WIRE.ONE-SERVER"""
        repo_root = Path(__file__).resolve().parents[2]
        mcp = json.loads((repo_root / "plugins" / "unica" / ".mcp.json").read_text(encoding="utf-8"))

        self.assertEqual(sorted(mcp["mcpServers"]), ["unica"])

        server = mcp["mcpServers"]["unica"]

        self.assertEqual(server["command"], "cargo")
        self.assertEqual(
            server["args"],
            ["run", "--quiet", "--manifest-path", "../../Cargo.toml", "--bin", "unica", "--"],
        )
        manifest_index = server["args"].index("--manifest-path") + 1
        source_manifest = (repo_root / "plugins" / "unica" / server["args"][manifest_index]).resolve()
        self.assertEqual(source_manifest, repo_root / "Cargo.toml")
        self.assertIn("orchestrator", server["note"])
        self.assertNotIn(
            "timeout",
            server,
            "the current preview-only runtime surface must not weaken Claude's watchdog for every unica.* call",
        )
        self.assertNotIn(
            "tool_timeout_sec",
            server,
            "the current preview-only runtime surface must not weaken Codex's watchdog for every unica.* call",
        )
        self.assertNotIn(
            "UNICA_MCP_CALL_BUDGET_SECONDS",
            server.get("env", {}),
            "a server marker must not claim a host budget that no current applied runtime call uses",
        )
        self.assertNotIn("bash", json.dumps(server))
        self.assertNotIn("run-unica.sh", json.dumps(server))

    def test_source_tree_does_not_ship_runtime_shell_wrappers(self) -> None:
        repo_root = Path(__file__).resolve().parents[2]
        scripts_dir = repo_root / "plugins" / "unica" / "scripts"

        wrappers = sorted(
            {
                path.relative_to(repo_root).as_posix()
                for pattern in ("run-*.sh", "run-*.cmd", "run-*.ps1", "run-tool.*")
                for path in scripts_dir.glob(pattern)
            }
        )

        self.assertEqual(wrappers, [])

    def test_parity_fixtures_do_not_contain_runtime_cache_artifacts(self) -> None:
        repo_root = Path(__file__).resolve().parents[2]
        fixture_root = repo_root / "tests" / "fixtures" / "unica_mcp_script_parity"
        forbidden = []
        for path in fixture_root.rglob("*"):
            rel = path.relative_to(fixture_root).as_posix()
            if "/.build/" in f"/{rel}/" or rel.endswith((".db", ".db-wal", ".db-shm")):
                forbidden.append(rel)
        self.assertEqual(forbidden, [])

    def test_bsp_parity_manifest_matches_committed_fixture_files(self) -> None:
        repo_root = Path(__file__).resolve().parents[2]
        bsp_root = repo_root / "tests" / "fixtures" / "unica_mcp_script_parity" / "bsp"
        manifest = json.loads((bsp_root / "manifest.json").read_text(encoding="utf-8"))
        manifest_targets = {entry["target"] for entry in manifest["files"]}
        fixture_files = {
            path.relative_to(bsp_root).as_posix()
            for path in bsp_root.rglob("*")
            if path.is_file() and path.name != "manifest.json"
        }
        self.assertEqual(fixture_files, manifest_targets)

    def test_bsp_parity_manifest_hashes_match_committed_fixture_files(self) -> None:
        repo_root = Path(__file__).resolve().parents[2]
        bsp_root = repo_root / "tests" / "fixtures" / "unica_mcp_script_parity" / "bsp"
        manifest = json.loads((bsp_root / "manifest.json").read_text(encoding="utf-8"))

        mismatches = []
        for entry in manifest["files"]:
            path = bsp_root / entry["target"]
            payload = path.read_bytes()
            actual = {
                "size": len(payload),
                "sha256": hashlib.sha256(payload).hexdigest(),
            }
            expected = {"size": entry["size"], "sha256": entry["sha256"]}
            if actual != expected:
                mismatches.append({"target": entry["target"], "expected": expected, "actual": actual})

        self.assertEqual(mismatches, [])

    def test_bsp_parity_profile_projection_preserves_both_source_and_target_identity(self) -> None:
        repo_root = Path(__file__).resolve().parents[2]
        manifest_path = (
            repo_root
            / "tests"
            / "fixtures"
            / "unica_mcp_script_parity"
            / "bsp"
            / "manifest.json"
        )
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))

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
        projected = []
        for entry in manifest["files"]:
            self.assertIn("harvestedSha256", entry)
            self.assertIn("harvestedSize", entry)
            if (
                entry["harvestedSha256"] != entry["sha256"]
                or entry["harvestedSize"] != entry["size"]
            ):
                projected.append(entry["target"])

        self.assertEqual(len(projected), 17)
        self.assertIn("cf/Configuration.xml", projected)
        self.assertIn("meta/Languages/Русский.xml", projected)
        self.assertTrue(all(target.endswith(".xml") for target in projected))

    def test_bsp_parity_fixture_bytes_are_not_transformed_by_git(self) -> None:
        repo_root = Path(__file__).resolve().parents[2]
        result = subprocess.run(
            [
                "git",
                "check-attr",
                "text",
                "whitespace",
                "--",
                "tests/fixtures/unica_mcp_script_parity/bsp/cf/Configuration.xml",
            ],
            cwd=repo_root,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            check=False,
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(": text: unset", result.stdout)
        self.assertIn(": whitespace: unset", result.stdout)

    def test_unica_coder_has_no_runtime_operation_script_fallback(self) -> None:
        """rule: INV.APP.NATIVE-OPERATION-BACKEND"""
        repo_root = Path(__file__).resolve().parents[2]
        rust_sources = sorted(
            path
            for package in (
                "unica-coder",
                "unica-daemon",
                "unica-mcp",
                "unica-product",
                "unica-application",
                "unica-domain",
            )
            for path in (repo_root / "crates" / package / "src").rglob("*.rs")
        )
        matches = [
            f"{path.relative_to(repo_root)}:{interpreter}"
            for path in rust_sources
            for interpreter in script_interpreter_launches(path.read_text(encoding="utf-8"))
        ]

        self.assertEqual(matches, [])

    def test_a_script_interpreter_launch_is_found_however_it_is_spelled(self) -> None:
        source = (
            'Command::new("python3"); Command::new( "bash" ); std::process::Command::new("pwsh.exe"); '
            'Command::new("powershell"); Command::new("cargo"); Command::new(path);'
        )
        self.assertEqual(script_interpreter_launches(source), ["python3", "bash", "pwsh", "powershell"])

    def test_script_interpreters_are_found_through_imports_and_local_programs(self) -> None:
        """rule: INV.APP.NATIVE-OPERATION-BACKEND"""
        for interpreter in ("python", "python3", "bash", "powershell", "pwsh"):
            for name in (interpreter, interpreter + ".exe"):
                with self.subTest(name=name):
                    source = f'''use std::process::Command;
use std::process::Command as Runner;
use std::{{process::{{Command as Run}}}};
type Launch = std::process::Command;
fn operation() {{
    std::process::Command::new("{name}");
    Command::new("{name}");
    Runner::new(r#"{name}"#);
    let tool = "{name}";
    Command::new(tool);
    const PROGRAM: &str = "{name}";
    Run::new(PROGRAM);
    Launch::new(tool);
}}'''
                    self.assertEqual(script_interpreter_launches(source), [interpreter] * 6)

    def test_script_interpreter_guard_resolves_groups_and_parentheses(self) -> None:
        """rule: INV.APP.NATIVE-OPERATION-BACKEND"""
        for declaration, call in [
            ("use ::{std::process::Command as P};", "P::new(tool)"),
            ("use std::process::{self as p};", "p::Command::new(tool)"),
            ("use std::process:: /* runner */ Command as Runner;", "Runner::new(tool)"),
            ("use std::process::Command;", "Command::new((tool))"),
        ]:
            with self.subTest(declaration=declaration):
                source = f'{declaration} fn f() {{ let tool = "python3"; {call}; }}'
                self.assertEqual(script_interpreter_launches(source), ["python3"])

    def test_script_interpreter_guard_respects_pattern_bindings(self) -> None:
        """rule: INV.APP.NATIVE-OPERATION-BACKEND"""
        source = """
use std::process::Command;
fn f() {
    let tool = "bash";
    { let (tool, _) = ("cargo", false); Command::new(tool); }
    for tool in ["cargo"] { Command::new(tool); }
    match Some("cargo") { Some(tool) => { Command::new(tool); } None => {} }
    if let Some(tool) = Some("cargo") { Command::new(tool); } else { Command::new(tool); }
    while let Some(tool) = Some("cargo") { Command::new(tool); break; }
    let run = |mut tool| Command::new(tool);
    Command::new(tool);
}
"""
        self.assertEqual(script_interpreter_launches(source), ["bash", "bash"])

    def test_script_interpreter_guard_ignores_mentions_and_test_code(self) -> None:
        """rule: INV.APP.NATIVE-OPERATION-BACKEND"""
        for allowed in [
            '// Command::new("bash")',
            '/* std::process::Command::new("python") */',
            'fn f() { let s = r#"Command::new("python3")"#; }',
            '#![cfg(test)]\nfn fixture() { Command::new("pwsh"); }',
            '#[cfg(test)] /// fixture\nmod tests { fn f() { Command::new("python3"); } }',
            'fn f() { #[cfg(test)] { Command::new("bash"); } }',
            'use other::Command; fn f() { Command::new("python"); }',
            'type Command = other::Command; fn f() { Command::new("python"); }',
            'mod Command { pub fn new(_: &str) {} } fn f() { Command::new("bash"); }',
            '#[cfg(/* test */ test)] fn f() { Command::new("pwsh"); }',
            'fn f() { use std::process::Command as R; } fn g() { R::new("bash"); }',
            'fn f() { Command::new("cargo"); }',
        ]:
            with self.subTest(allowed=allowed):
                self.assertEqual(script_interpreter_launches(allowed), [])

        source = """
use std::process::Command;
fn f() {
    let tool = "bash";
    Command::new(tool);
    { let tool = "cargo"; Command::new(tool); }
    Command::new(tool);
    let tool = "pwsh";
    Command::new(tool);
}
fn g(tool: &str) { Command::new(tool); let tool = "python"; }
#[cfg(not(test))]
fn h() { Command::new("powershell"); }
"""
        self.assertEqual(script_interpreter_launches(source), ["bash", "bash", "pwsh", "powershell"])

    def test_source_mcp_does_not_use_runtime_shell_wrappers(self) -> None:
        repo_root = Path(__file__).resolve().parents[2]
        mcp = json.loads((repo_root / "plugins" / "unica" / ".mcp.json").read_text(encoding="utf-8"))
        serialized = json.dumps(mcp)

        forbidden = sorted(
            {
                pattern
                for pattern in ("bash", "cmd.exe", "powershell", ".sh", ".cmd", ".ps1", "run-tool", "run-unica")
                if pattern in serialized
            }
        )

        self.assertEqual(forbidden, [])

    def test_packaged_mcp_uses_only_the_approved_git_shell_wrapper(self) -> None:
        module = load_package_module()
        repo_root = Path(__file__).resolve().parents[2]

        with tempfile.TemporaryDirectory() as tmp:
            plugin_dir = Path(tmp) / "plugins" / "unica"
            plugin_dir.mkdir(parents=True)
            (plugin_dir / ".mcp.json").write_text(
                (repo_root / "plugins" / "unica" / ".mcp.json").read_text(encoding="utf-8"),
                encoding="utf-8",
            )
            module.write_packaged_mcp_launcher(
                plugin_dir,
                {
                    "unica": {
                        "binaries": {
                            "linux-x64": {
                                "binaryPath": "bin/linux-x64/unica",
                            }
                        }
                    }
                },
            )
            mcp = json.loads((plugin_dir / ".mcp.json").read_text(encoding="utf-8"))

        serialized = json.dumps(mcp)
        forbidden = sorted(
            {
                pattern
                for pattern in ("bash", "cmd.exe", "powershell", ".cmd", ".ps1", "run-tool", "run-unica")
                if pattern in serialized
            }
        )

        self.assertEqual(forbidden, [])
        self.assertEqual(mcp["mcpServers"]["unica"]["command"], "git")
        self.assertIn("bootstrap/launch.sh", serialized)
        self.assertEqual(mcp["mcpServers"]["unica"]["cwd"], ".")

    def test_packaged_mcp_uses_command_scoped_git_shell_alias(self) -> None:
        module = load_package_module()
        repo_root = Path(__file__).resolve().parents[2]

        with tempfile.TemporaryDirectory() as tmp:
            plugin_dir = Path(tmp) / "plugins" / "unica"
            plugin_dir.mkdir(parents=True)
            (plugin_dir / ".mcp.json").write_text(
                (repo_root / "plugins" / "unica" / ".mcp.json").read_text(encoding="utf-8"),
                encoding="utf-8",
            )
            module.write_packaged_mcp_launcher(plugin_dir, {})
            server = json.loads((plugin_dir / ".mcp.json").read_text(encoding="utf-8"))["mcpServers"][
                "unica"
            ]

        self.assertEqual(server["command"], "git")
        self.assertEqual(server["cwd"], ".")
        self.assertEqual(server["env"]["UNICA_HOST_CONTEXT_REQUIRED"], "1")
        self.assertEqual(server["args"][0], "-c")
        self.assertTrue(server["args"][1].startswith("alias.unica-bootstrap=!"))
        self.assertIn("bootstrap/launch.sh", server["args"][1])
        self.assertEqual(server["args"][2], "unica-bootstrap")

    def resolve_packaged_alias(
        self, plugin_root: Path, *, claude_root: str | None, cwd: Path | None = None
    ) -> str:
        """Run the packaged Git alias and return the plugin root it hands the launcher."""
        module = load_package_module()
        alias = module.PACKAGED_MCP_ALIAS
        env = os.environ.copy()
        env.pop("CLAUDE_PLUGIN_ROOT", None)
        env.pop("GIT_PREFIX", None)
        if claude_root is not None:
            # Claude Code rewrites the token in the config before the shell runs.
            alias = alias.replace("${CLAUDE_PLUGIN_ROOT}", claude_root)

        result = subprocess.run(
            ["git", "-c", alias, "unica-bootstrap"],
            cwd=cwd or plugin_root,
            env=env,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout.strip()

    @staticmethod
    def make_alias_fixture(root: Path) -> Path:
        """A marketplace clone holding the plugin, with a launcher that echoes its argument."""
        # Resolved so the expectation matches the physical path Git reports on
        # platforms where the temporary directory is reached through a symlink.
        root.mkdir(parents=True)
        root = root.resolve()
        plugin_root = root / "plugins" / "unica"
        launcher = plugin_root / "bootstrap" / "launch.sh"
        launcher.parent.mkdir(parents=True)
        launcher.write_text('#!/bin/sh\nprintf "resolved=%s\\n" "$1"\n', encoding="utf-8")
        launcher.chmod(0o755)
        subprocess.run(["git", "init", "-q", str(root)], check=True)
        return plugin_root

    @unittest.skipIf(os.name == "nt", "alias fixture uses POSIX test scripts")
    def test_packaged_alias_resolves_the_plugin_root_for_both_hosts(self) -> None:
        """rule: INV.PKG.POSIX-TWO-HOSTS-ONE-ROOT"""
        with tempfile.TemporaryDirectory() as tmp:
            plugin_root = self.make_alias_fixture(Path(tmp) / "marketplace")

            # Codex launches with cwd at the plugin directory and no Claude token,
            # so Git's own PWD/GIT_PREFIX pair has to resolve the root.
            codex_resolved = self.resolve_packaged_alias(plugin_root, claude_root=None)
            # Run from the marketplace root, where the Codex fallback would resolve
            # to the wrong directory and the launcher would not be found at all.
            # Only the substituted token can produce the plugin root from here, so
            # this distinguishes the two paths instead of letting them agree by
            # sharing a working directory.
            claude_resolved = self.resolve_packaged_alias(
                plugin_root, cwd=plugin_root.parent.parent, claude_root=str(plugin_root)
            )

        self.assertEqual(codex_resolved, f"resolved={plugin_root}")
        self.assertEqual(claude_resolved, f"resolved={plugin_root}")

    @unittest.skipIf(os.name == "nt", "alias fixture uses POSIX test scripts")
    def test_packaged_alias_launches_with_zcode_expansion_from_another_cwd(self) -> None:
        """Exercise the shared launcher after ZCode's documented token expansion.

        This models the loader boundary; it does not run an installed ZCode client.

        rule: INV.PKG.POSIX-TWO-HOSTS-ONE-ROOT
        """
        module = load_package_module()
        source = Path(__file__).resolve().parents[2] / "plugins/unica"
        manifest = json.loads((source / ".zcode-plugin/plugin.json").read_text(encoding="utf-8"))
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            plugin_root = root / "Каталог плагинов" / "unica"
            launcher = plugin_root / "bootstrap/launch.sh"
            launcher.parent.mkdir(parents=True)
            launcher.write_bytes((source / "bootstrap/launch.sh").read_bytes())
            (plugin_root / manifest["mcpServers"]).write_bytes((source / ".mcp.json").read_bytes())
            module.write_packaged_mcp_launcher(plugin_root)
            server = json.loads((plugin_root / ".mcp.json").read_text(encoding="utf-8"))["mcpServers"]["unica"]
            self.assertNotIn("timeoutMs", server)
            bootstrap = plugin_root / "bootstrap/bin/linux-x64/unica-bootstrap"
            bootstrap.parent.mkdir(parents=True)
            bootstrap.write_text(
                '#!/bin/sh\nprintf "%s\\n" "$@" "$CLAUDE_PLUGIN_ROOT" "$ZCODE_PLUGIN_ROOT" '
                '"$CLAUDE_PLUGIN_DATA" "$ZCODE_PLUGIN_DATA" "$UNICA_RUNTIME_CACHE_DIR" '
                '"$PROJECT_DIR" "$UNICA_HOST_CONTEXT_REQUIRED"\n',
                encoding="utf-8",
            )
            bootstrap.chmod(0o755)
            project = root / "Другой рабочий проект"
            project.mkdir()
            data = root / "Данные плагина"
            aliases = {
                "CLAUDE_PLUGIN_ROOT": str(plugin_root),
                "ZCODE_PLUGIN_ROOT": str(plugin_root),
                "CLAUDE_PLUGIN_DATA": str(data),
                "ZCODE_PLUGIN_DATA": str(data),
                "PROJECT_DIR": str(project),
            }

            def expand(value: str) -> str:
                for name, replacement in aliases.items():
                    value = value.replace("${" + name + "}", replacement)
                return value

            env = {key: value for key, value in os.environ.items() if not key.startswith(("UNICA_", "CLAUDE_", "ZCODE_", "GIT_"))}
            env.update(aliases)
            env.update({name: expand(value) for name, value in server["env"].items()})
            env.update(UNICA_BOOTSTRAP_UNAME_S="Linux", UNICA_BOOTSTRAP_UNAME_M="x86_64")
            result = subprocess.run(
                [expand(server["command"]), *(expand(arg) for arg in server["args"])],
                cwd=project, env=env, text=True, capture_output=True, check=False, timeout=10,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout.splitlines(), [
                "run", "--plugin-root", str(plugin_root), str(plugin_root), str(plugin_root),
                str(data), str(data), str(data / "runtimes"), str(project), "1",
            ])

    @unittest.skipIf(os.name == "nt", "alias fixture uses POSIX test scripts")
    def test_packaged_alias_keeps_the_codex_root_resolution_unchanged(self) -> None:
        legacy_alias = (
            'alias.unica-bootstrap=!f() { root="$PWD/${GIT_PREFIX:-}"; '
            'exec sh "${root}bootstrap/launch.sh" "$root"; }; f'
        )
        with tempfile.TemporaryDirectory() as tmp:
            plugin_root = self.make_alias_fixture(Path(tmp) / "marketplace")
            env = os.environ.copy()
            env.pop("CLAUDE_PLUGIN_ROOT", None)
            env.pop("GIT_PREFIX", None)
            legacy = subprocess.run(
                ["git", "-c", legacy_alias, "unica-bootstrap"],
                cwd=plugin_root,
                env=env,
                text=True,
                stdout=subprocess.PIPE,
                check=True,
            ).stdout.strip()
            current = self.resolve_packaged_alias(plugin_root, claude_root=None)

        # The launcher normalises the trailing separator, so the two forms must
        # only agree once it is stripped.
        self.assertEqual(legacy.rstrip("/"), current.rstrip("/"))

    def test_packaged_plugin_serves_both_hosts_from_one_directory(self) -> None:
        """rule: INV.WIRE.ONE-SERVER"""
        module = load_package_module()
        repo_root = Path(__file__).resolve().parents[2]

        with tempfile.TemporaryDirectory() as tmp:
            plugin_dir = Path(tmp) / "plugins" / "unica"
            plugin_dir.mkdir(parents=True)
            (plugin_dir / ".mcp.json").write_text(
                (repo_root / "plugins" / "unica" / ".mcp.json").read_text(encoding="utf-8"),
                encoding="utf-8",
            )
            module.write_packaged_mcp_launcher(plugin_dir)
            server = json.loads((plugin_dir / ".mcp.json").read_text(encoding="utf-8"))[
                "mcpServers"
            ]["unica"]

        self.assertIn("${CLAUDE_PLUGIN_ROOT}", server["args"][1])
        self.assertIn("$PWD/${GIT_PREFIX:-}", server["args"][1])
        self.assertEqual(
            server["env"]["UNICA_RUNTIME_CACHE_DIR"], "${CLAUDE_PLUGIN_DATA}/runtimes"
        )

    def test_source_plugin_carries_a_manifest_for_every_host(self) -> None:
        """rule: INV.PKG.VERSION-LOCKSTEP"""
        module = load_package_module()
        repo_root = Path(__file__).resolve().parents[2]

        self.assertEqual(module.HOST_MANIFEST_DIRS, EXPECTED_HOST_MANIFEST_DIRS)
        module.assert_host_manifests_present(repo_root / "plugins" / "unica")

        versions = {
            host: json.loads(
                (repo_root / "plugins" / "unica" / manifest_dir / "plugin.json").read_text(
                    encoding="utf-8"
                )
            )["version"]
            for host, manifest_dir in EXPECTED_HOST_MANIFEST_DIRS.items()
        }

        self.assertEqual(len(set(versions.values())), 1, versions)

    def test_zcode_manifest_declares_portable_shared_components(self) -> None:
        """rule: INV.WIRE.ONE-SERVER"""
        plugin_root = Path(__file__).resolve().parents[2] / "plugins/unica"
        manifest = json.loads(
            (plugin_root / ".zcode-plugin/plugin.json").read_text(encoding="utf-8")
        )
        self.assertEqual(manifest["name"], "unica")
        self.assertEqual(
            set(manifest),
            {
                "name", "version", "description", "author", "homepage",
                "repository", "license", "keywords", "skills", "mcpServers",
            },
        )
        self.assertEqual(manifest["skills"], "./skills/")
        self.assertEqual(manifest["mcpServers"], "./.mcp.json")
        self.assertTrue((plugin_root / manifest["skills"]).is_dir())
        self.assertTrue((plugin_root / manifest["mcpServers"]).is_file())
        self.assertNotIn("interface", manifest)
        self.assertEqual(
            manifest["version"],
            json.loads((plugin_root / ".claude-plugin/plugin.json").read_text(encoding="utf-8"))["version"],
        )

    def test_packager_rejects_a_missing_zcode_manifest(self) -> None:
        module = load_package_module()
        with tempfile.TemporaryDirectory() as tmp:
            plugin_root = Path(tmp) / "unica"
            for directory in (".codex-plugin", ".claude-plugin"):
                manifest = plugin_root / directory / "plugin.json"
                manifest.parent.mkdir(parents=True)
                manifest.write_text(json.dumps({"version": "0.13.0-rc.3"}), encoding="utf-8")
            for check in (module.read_release_version, module.assert_host_manifests_present):
                with self.subTest(check=check.__name__):
                    with self.assertRaisesRegex(SystemExit, "missing.*zcode manifest"):
                        check(plugin_root)

    def test_packager_rejects_a_different_zcode_version(self) -> None:
        module = load_package_module()
        with tempfile.TemporaryDirectory() as tmp:
            plugin_root = Path(tmp) / "unica"
            for directory in (".codex-plugin", ".claude-plugin", ".zcode-plugin"):
                manifest = plugin_root / directory / "plugin.json"
                manifest.parent.mkdir(parents=True)
                version = "0.13.0-rc.2" if directory == ".zcode-plugin" else "0.13.0-rc.3"
                manifest.write_text(json.dumps({"version": version}), encoding="utf-8")
            (plugin_root / "package.json").write_text(json.dumps({"version": "0.13.0-rc.3"}), encoding="utf-8")
            with self.assertRaisesRegex(SystemExit, "host manifests disagree.*zcode=0.13.0-rc.2"):
                module.read_release_version(plugin_root)

    def test_source_package_declares_the_019_meta_delivery_version(self) -> None:
        repo_root = Path(__file__).resolve().parents[2]
        plugin_root = repo_root / "plugins/unica"
        host_versions = {
            host: json.loads(
                (plugin_root / manifest / "plugin.json").read_text(encoding="utf-8")
            )["version"]
            for host, manifest in EXPECTED_HOST_MANIFEST_DIRS.items()
        }
        tools = json.loads(
            (plugin_root / "third-party/tools.lock.json").read_text(encoding="utf-8")
        )["tools"]
        unica_versions = [tool["version"] for tool in tools if tool["name"] == "unica"]

        delivered = set(host_versions.values())
        self.assertEqual(len(delivered), 1, host_versions)
        version = next(iter(delivered))
        self.assertRegex(version, r"^0\.19\.\d+(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$")
        self.assertEqual(unica_versions, [version])

    def test_claude_contracts_avoid_keys_older_clients_reject(self) -> None:
        """Pin the key sets that decide whether an older client loads Unica at all.

        Claude Code rejects an unrecognized manifest or catalog key outright on
        releases that predate it, so a key added for a newer client makes the
        plugin unloadable for everyone below that version. A current client only
        warns, which is why this is asserted here instead of via `validate`.

        rule: INV.PKG.OLDEST-CLIENT-KEYS
        """
        module = load_package_module()
        repo_root = Path(__file__).resolve().parents[2]
        allowed_manifest_keys = {
            "name",
            "version",
            "description",
            "author",
            "homepage",
            "repository",
            "license",
            "keywords",
        }
        allowed_entry_keys = allowed_manifest_keys | {"source", "category", "tags"}
        allowed_catalog_keys = {"name", "owner", "metadata", "plugins"}

        manifest = json.loads(
            (repo_root / "plugins/unica/.claude-plugin/plugin.json").read_text(encoding="utf-8")
        )
        with tempfile.TemporaryDirectory() as tmp:
            plugin_dir = Path(tmp) / "unica"
            (plugin_dir / ".claude-plugin").mkdir(parents=True)
            (plugin_dir / ".claude-plugin" / "plugin.json").write_text(
                json.dumps(manifest), encoding="utf-8"
            )
            catalog_path = Path(tmp) / "marketplace.json"
            module.write_claude_marketplace(
                plugin_dir,
                catalog_path,
                source=module.claude_plugin_source(release_tag="v0.9.1"),
            )
            catalog = json.loads(catalog_path.read_text(encoding="utf-8"))

        self.assertEqual(set(manifest) - allowed_manifest_keys, set())
        self.assertEqual(set(catalog) - allowed_catalog_keys, set())
        self.assertEqual(set(catalog["plugins"][0]) - allowed_entry_keys, set())
        # Older clients only read the description from metadata.
        self.assertIn("description", catalog["metadata"])

    def test_claude_catalog_names_the_missing_manifest_field(self) -> None:
        module = load_package_module()

        with tempfile.TemporaryDirectory() as tmp:
            plugin_dir = Path(tmp) / "unica"
            (plugin_dir / ".claude-plugin").mkdir(parents=True)
            (plugin_dir / ".claude-plugin" / "plugin.json").write_text(
                json.dumps({"name": "unica", "version": "0.9.1", "author": {"name": "n"}}),
                encoding="utf-8",
            )

            with self.assertRaises(SystemExit) as raised:
                module.write_claude_marketplace(
                    plugin_dir,
                    Path(tmp) / "marketplace.json",
                    source=module.claude_plugin_source(release_tag="v0.9.1"),
                )

        # The packaging failure has to name every missing field, not surface as a
        # KeyError from whichever line reached it first.
        message = str(raised.exception)
        for field in ("description", "homepage", "repository", "license", "keywords"):
            with self.subTest(field=field):
                self.assertIn(field, message)

    def test_claude_catalog_pins_the_release_tag(self) -> None:
        """rule: INV.PKG.CODEX-CATALOG-RELEASE-PIN"""
        module = load_package_module()

        source = module.claude_plugin_source(release_tag="v1.2.3")

        # The catalog on the marketplace default branch must keep naming a tag,
        # so staged plugin bytes are not served before a promotion moves it.
        self.assertEqual(source["ref"], "v1.2.3")
        self.assertEqual(source["path"], "plugins/unica")
        self.assertEqual(source["source"], "git-subdir")

    def test_claude_manifest_leaves_skill_discovery_to_the_default_scan(self) -> None:
        """rule: INV.PKG.OLDEST-CLIENT-KEYS"""
        repo_root = Path(__file__).resolve().parents[2]
        manifest = json.loads(
            (repo_root / "plugins/unica/.claude-plugin/plugin.json").read_text(encoding="utf-8")
        )

        # Claude Code always scans skills/, and a manifest pointer would add the
        # same directory a second time.
        self.assertNotIn("skills", manifest)
        self.assertNotIn("mcpServers", manifest)
        self.assertEqual(manifest["name"], "unica")

    @unittest.skipIf(os.name == "nt", "selector fixture uses POSIX test scripts")
    def test_launch_script_selects_git_for_windows_native_bootstrap(self) -> None:
        repo_root = Path(__file__).resolve().parents[2]
        source_launcher = repo_root / "plugins" / "unica" / "bootstrap" / "launch.sh"

        with tempfile.TemporaryDirectory() as tmp:
            plugin_root = Path(tmp) / "plugin"
            launcher = plugin_root / "bootstrap" / "launch.sh"
            launcher.parent.mkdir(parents=True)
            launcher.write_bytes(source_launcher.read_bytes())
            bootstrap = plugin_root / "bootstrap" / "bin" / "win-x64" / "unica-bootstrap.exe"
            bootstrap.parent.mkdir(parents=True)
            bootstrap.write_text("#!/bin/sh\nprintf 'native=%s\\n' \"$1\"\n", encoding="utf-8")
            bootstrap.chmod(0o755)
            env = os.environ.copy()
            env["UNICA_BOOTSTRAP_UNAME_S"] = "MINGW64_NT-10.0"
            env["UNICA_BOOTSTRAP_UNAME_M"] = "x86_64"

            result = subprocess.run(
                ["sh", str(launcher), str(plugin_root)],
                env=env,
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=False,
            )

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), f"native=run")

    def test_packaged_mcp_entrypoint_is_target_neutral(self) -> None:
        module = load_package_module()
        repo_root = Path(__file__).resolve().parents[2]

        with tempfile.TemporaryDirectory() as tmp:
            plugin_dir = Path(tmp) / "plugins" / "unica"
            plugin_dir.mkdir(parents=True)
            (plugin_dir / ".mcp.json").write_text(
                (repo_root / "plugins" / "unica" / ".mcp.json").read_text(encoding="utf-8"),
                encoding="utf-8",
            )
            module.write_packaged_mcp_launcher(
                plugin_dir,
                {
                    "unica": {
                        "binaries": {
                            "win-x64": {
                                "binaryPath": "bin/win-x64/unica.exe",
                            }
                        }
                    }
                },
            )

            mcp = json.loads((plugin_dir / ".mcp.json").read_text(encoding="utf-8"))

        server = mcp["mcpServers"]["unica"]
        self.assertEqual(server["command"], "git")
        self.assertEqual(server["args"][2], "unica-bootstrap")
        self.assertEqual(server["cwd"], ".")
        self.assertEqual(
            server["env"]["UNICA_RUNTIME_CACHE_DIR"],
            module.PACKAGED_MCP_CACHE_DIR,
        )
        self.assertNotIn("timeout", server)
        self.assertNotIn("tool_timeout_sec", server)
        self.assertNotIn("UNICA_MCP_CALL_BUDGET_SECONDS", server["env"])
        self.assertNotIn("win-x64", json.dumps(server))
        self.assertNotIn("run-unica.sh", json.dumps(server))

    def test_packaged_mcp_declares_its_own_cold_install_startup_budget(self) -> None:
        # REQ-REL-COLD-INSTALL-BUDGET. The host default is 30 seconds and it
        # kills the launcher process tree mid-download, so the first install of
        # every version has to carry a budget of its own.
        """rule: INV.PKG.COLD-INSTALL-STARTUP-BUDGET"""
        module = load_package_module()
        repo_root = Path(__file__).resolve().parents[2]

        with tempfile.TemporaryDirectory() as tmp:
            plugin_dir = Path(tmp) / "plugins" / "unica"
            plugin_dir.mkdir(parents=True)
            (plugin_dir / ".mcp.json").write_text(
                (repo_root / "plugins" / "unica" / ".mcp.json").read_text(encoding="utf-8"),
                encoding="utf-8",
            )

            module.write_packaged_mcp_launcher(plugin_dir, {})
            server = json.loads((plugin_dir / ".mcp.json").read_text(encoding="utf-8"))["mcpServers"][
                "unica"
            ]

        budget = server["startup_timeout_sec"]
        self.assertEqual(budget, module.PACKAGED_MCP_STARTUP_TIMEOUT_SEC)
        self.assertIsInstance(budget, int)
        # 100 MiB over a link that delivers well under a megabyte a second.
        self.assertGreaterEqual(budget, 600)

    def test_packaged_mcp_does_not_require_a_full_runtime_binary(self) -> None:
        module = load_package_module()
        repo_root = Path(__file__).resolve().parents[2]

        with tempfile.TemporaryDirectory() as tmp:
            plugin_dir = Path(tmp) / "plugins" / "unica"
            plugin_dir.mkdir(parents=True)
            (plugin_dir / ".mcp.json").write_text(
                (repo_root / "plugins" / "unica" / ".mcp.json").read_text(encoding="utf-8"),
                encoding="utf-8",
            )

            module.write_packaged_mcp_launcher(plugin_dir, {})
            server = json.loads((plugin_dir / ".mcp.json").read_text(encoding="utf-8"))["mcpServers"][
                "unica"
            ]

        self.assertEqual(server["command"], "git")

    def test_packaged_mcp_ignores_full_runtime_target_matrix(self) -> None:
        module = load_package_module()
        repo_root = Path(__file__).resolve().parents[2]

        with tempfile.TemporaryDirectory() as tmp:
            plugin_dir = Path(tmp) / "plugins" / "unica"
            plugin_dir.mkdir(parents=True)
            (plugin_dir / ".mcp.json").write_text(
                (repo_root / "plugins" / "unica" / ".mcp.json").read_text(encoding="utf-8"),
                encoding="utf-8",
            )

            module.write_packaged_mcp_launcher(
                plugin_dir,
                {
                    "unica": {
                        "binaries": {
                            "darwin-arm64": {"binaryPath": "bin/darwin-arm64/unica"},
                            "linux-x64": {"binaryPath": "bin/linux-x64/unica"},
                        }
                    }
                },
            )
            server = json.loads((plugin_dir / ".mcp.json").read_text(encoding="utf-8"))["mcpServers"][
                "unica"
            ]

        self.assertNotIn("darwin-arm64", json.dumps(server))
        self.assertNotIn("linux-x64", json.dumps(server))

    def test_plugin_source_copy_uses_git_tracked_files_only(self) -> None:
        module = load_package_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo_root = root / "repo"
            plugin_src = repo_root / "plugins" / "unica"
            plugin_src.mkdir(parents=True)
            (plugin_src / ".mcp.json").write_text("{}", encoding="utf-8")
            (plugin_src / "skills" / "web-test").mkdir(parents=True)
            (plugin_src / "skills" / "web-test" / "SKILL.md").write_text("tracked", encoding="utf-8")
            (plugin_src / "skills" / "web-test" / "scripts" / "node_modules" / "pkg").mkdir(parents=True)
            (plugin_src / "skills" / "web-test" / "scripts" / "node_modules" / "pkg" / "index.js").write_text(
                "untracked dependency",
                encoding="utf-8",
            )
            (plugin_src / "skills" / "web-test" / ".browser-session.json").write_text("{}", encoding="utf-8")
            (plugin_src / "skills" / "web-test" / "screenshot.png").write_bytes(b"png")
            (plugin_src / "skills" / "web-test" / "trace.mp4").write_bytes(b"mp4")

            dest = root / "dest"
            with patch.object(
                module,
                "git_tracked_plugin_files",
                return_value=[".mcp.json", "skills/web-test/SKILL.md"],
            ):
                module.copy_tracked_plugin_source(repo_root, plugin_src, dest)

            self.assertTrue((dest / ".mcp.json").is_file())
            self.assertTrue((dest / "skills" / "web-test" / "SKILL.md").is_file())
            self.assertFalse((dest / "skills" / "web-test" / "scripts" / "node_modules").exists())
            self.assertFalse((dest / "skills" / "web-test" / ".browser-session.json").exists())
            self.assertFalse((dest / "skills" / "web-test" / "screenshot.png").exists())
            self.assertFalse((dest / "skills" / "web-test" / "trace.mp4").exists())

    def test_plugin_source_copy_excludes_vendor_corpus_outside_the_plugin_root(self) -> None:
        """`docs-local` не пакуется структурно, а не потому, что скрипт знает его имя.

        Ревью Task 8: прежняя проверка искала подстроки "docs-local"/".hbk" в
        тексте `package-unica-plugin.py` — их там никогда не было, поэтому
        проверка была истинна независимо от того, работает ли заявленное
        свойство. Настоящая гарантия структурна: `git_tracked_plugin_files` и
        `copy_tracked_plugin_source` копируют только пути, отслеживаемые под
        `plugin_src`. Здесь они вызываются без подмены на настоящем
        git-репозитории с приманкой рядом с `plugin_src`, но вне его — это и
        есть форма прежней локальной документации платформы, снятой Task 8.

        rule: INV.PKG.PLATFORM-DOCUMENTATION-CORPUS
        """
        module = load_package_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo_root = root / "repo"
            plugin_src = repo_root / "plugins" / "unica"
            plugin_src.mkdir(parents=True)
            (plugin_src / ".mcp.json").write_text("{}", encoding="utf-8")
            (plugin_src / "skills" / "web-test").mkdir(parents=True)
            (plugin_src / "skills" / "web-test" / "SKILL.md").write_text("tracked", encoding="utf-8")

            # Приманка: локальный корпус вендора — брат plugin_src, не его
            # потомок. Ничего не гитигнорит его в этом изолированном
            # фикстурном репозитории, так что git отслеживает его как любой
            # другой файл; единственное, что может его исключить, — то, что
            # copy_tracked_plugin_source в принципе не смотрит за пределы
            # plugin_src.
            decoy = (
                repo_root
                / "docs-local"
                / "1ci"
                / "8.3.27"
                / "en"
                / "developer"
                / "index.md"
            )
            decoy.parent.mkdir(parents=True)
            decoy.write_text("vendor guide text, never packaged", encoding="utf-8")

            subprocess.run(["git", "init", "-q", str(repo_root)], check=True)
            subprocess.run(["git", "-C", str(repo_root), "add", "-A"], check=True)

            dest = root / "dest"
            module.copy_tracked_plugin_source(repo_root, plugin_src, dest)

            self.assertTrue((dest / ".mcp.json").is_file())
            self.assertTrue((dest / "skills" / "web-test" / "SKILL.md").is_file())
            self.assertFalse((dest / "docs-local").exists())
            packaged = [path.as_posix() for path in dest.rglob("*")]
            self.assertTrue(packaged)
            for path in packaged:
                self.assertNotIn("docs-local", path)

    def test_attribution_page_and_referenced_local_licenses_are_packaged(self) -> None:
        """rule: INV.PKG.ATTRIBUTION"""
        module = load_package_module()
        repo_root = Path(__file__).resolve().parents[2]
        plugin_src = repo_root / "plugins" / "unica"
        attribution = plugin_src / "ATTRIBUTIONS.md"

        self.assertTrue(attribution.is_file())
        local_license_links = {
            link
            for link in re.findall(r"\[[^]]+\]\(([^)]+)\)", attribution.read_text(encoding="utf-8"))
            if not link.startswith("https://") and "LICENSE" in link
        }
        self.assertTrue(local_license_links)

        with tempfile.TemporaryDirectory() as tmp:
            destination = Path(tmp) / "unica"
            module.copy_tracked_plugin_source(repo_root, plugin_src, destination)

            self.assertTrue((destination / "ATTRIBUTIONS.md").is_file())
            for link in local_license_links:
                self.assertTrue((destination / link).is_file(), link)

    def test_all_active_packaged_documentation_links_are_relative_and_resolve(self) -> None:
        """rule: INV.DOC.PACKAGED-RELATIVE-LINKS"""
        module = load_package_module()
        repo_root = Path(__file__).resolve().parents[2]
        plugin_src = repo_root / "plugins" / "unica"
        # Both ways a document points at another one: a backticked path, where
        # the slash separates a link from a bare filename mentioned as prose,
        # and a markdown link, where the target is a path either way.
        patterns = (
            re.compile(r"`([^`\s]*/[^`\s]*\.md)`"),
            re.compile(r"\]\((?!\w+:)([^)\s#]+\.md)(?:#[^)\s]*)?\)"),
        )

        with tempfile.TemporaryDirectory() as tmp:
            destination = Path(tmp) / "unica"
            module.copy_tracked_plugin_source(repo_root, plugin_src, destination)

            checked = 0
            for doc in sorted(destination.rglob("*.md")):
                relative_doc = doc.relative_to(destination)
                text = doc.read_text(encoding="utf-8")
                for link in [m for p in patterns for m in p.findall(text)]:
                    checked += 1
                    self.assertFalse(Path(link).is_absolute(), f"{relative_doc}: {link}")
                    resolved = (doc.parent / link).resolve()
                    self.assertTrue(
                        resolved.is_relative_to(destination.resolve()),
                        f"{relative_doc}: {link} escapes the package",
                    )
                    # The package has no repository root and no knowable
                    # plugin root, so a link only survives packaging when it
                    # resolves from the document that carries it.
                    self.assertTrue(
                        resolved.is_file(),
                        f"{relative_doc}: {link}",
                    )

            self.assertGreater(checked, 0)

    def test_plugin_source_copy_rejects_tracked_source_bin(self) -> None:
        """rule: INV.PKG.TRACKED-IGNORED-REJECTED"""
        module = load_package_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo_root = root / "repo"
            plugin_src = repo_root / "plugins" / "unica"
            source_bin = plugin_src / "bin" / "win-x64" / "run-tool.ps1"
            source_bin.parent.mkdir(parents=True)
            source_bin.write_text("stale wrapper", encoding="utf-8")

            with patch.object(
                module,
                "git_tracked_plugin_files",
                return_value=["bin/win-x64/run-tool.ps1"],
            ):
                with self.assertRaisesRegex(SystemExit, "source package path is generated"):
                    module.copy_tracked_plugin_source(repo_root, plugin_src, root / "dest")

    def test_plugin_source_copy_rejects_tracked_nested_ignored_dir(self) -> None:
        """rule: INV.PKG.TRACKED-IGNORED-REJECTED"""
        module = load_package_module()

        for relative in (
            "skills/web-test/__pycache__/script.pyc",
            "skills/web-test/.pytest_cache/lastfailed",
            "skills/web-test/.DS_Store",
        ):
            with self.subTest(path=relative), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                repo_root = root / "repo"
                plugin_src = repo_root / "plugins" / "unica"
                generated = plugin_src / relative
                generated.parent.mkdir(parents=True)
                generated.write_bytes(b"generated")

                with patch.object(module, "git_tracked_plugin_files", return_value=[relative]):
                    with self.assertRaisesRegex(SystemExit, "source package path is generated"):
                        module.copy_tracked_plugin_source(repo_root, plugin_src, root / "dest")

    @unittest.skipIf(os.name == "nt" or not hasattr(os, "symlink"), "symlink validation is POSIX-only")
    def test_plugin_source_copy_rejects_tracked_symlink(self) -> None:
        """rule: INV.PKG.SOURCE-SYMLINK-REJECTED"""
        module = load_package_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo_root = root / "repo"
            plugin_src = repo_root / "plugins" / "unica"
            outside = root / "outside-secret.txt"
            link = plugin_src / "skills" / "web-test" / "leak.txt"
            link.parent.mkdir(parents=True)
            outside.write_text("secret", encoding="utf-8")
            os.symlink(outside, link)

            with patch.object(
                module,
                "git_tracked_plugin_files",
                return_value=["skills/web-test/leak.txt"],
            ):
                with self.assertRaisesRegex(SystemExit, "symlink"):
                    module.copy_tracked_plugin_source(repo_root, plugin_src, root / "dest")
            self.assertFalse((root / "dest/skills/web-test/leak.txt").exists())

    def write_bundle(self, root: Path, target: str, module) -> Path:
        bundle = root / f"unica-tools-{target}"
        bin_dir = bundle / "bin" / target
        bin_dir.mkdir(parents=True)
        binary = bin_dir / "v8-runner"
        binary.write_text(f"binary for {target}", encoding="utf-8")
        target_triples = {
            "darwin-arm64": "aarch64-apple-darwin",
            "linux-x64": "x86_64-unknown-linux-gnu",
        }
        (bundle / "tools.json").write_text(
            json.dumps(
                {
                    "target": target,
                    "targetTriple": target_triples[target],
                    "tools": [
                        {
                            "name": "v8-runner",
                            "version": "0.3.0",
                            "repository": "https://example.invalid/v8-runner",
                            "upstreamUrl": "https://example.invalid/v8-runner/releases/tag/v0.3.0",
                            "sourceTag": "v0.3.0",
                            "sourceCommit": "abc",
                            "license": "MIT",
                            "targetTriple": target_triples[target],
                            "binaryPath": f"bin/{target}/v8-runner",
                            "sha256": module.sha256(binary),
                        }
                    ],
                }
            ),
            encoding="utf-8",
        )
        return bundle

    def test_load_tool_bundles_allows_current_target_only_for_local_debug_package(self) -> None:
        module = load_package_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bundle = self.write_bundle(root, "darwin-arm64", module)

            grouped, bin_roots = module.load_tool_bundles(root, self.make_lock(), allow_partial_targets=True)

        self.assertEqual(bin_roots, [bundle / "bin"])
        self.assertEqual(sorted(grouped["v8-runner"]["binaries"]), ["darwin-arm64"])

    def test_load_tool_bundles_can_filter_one_release_target(self) -> None:
        """rule: INV.PKG.DEV-PACKAGE-ISOLATED"""
        module = load_package_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            darwin_bundle = self.write_bundle(root, "darwin-arm64", module)
            self.write_bundle(root, "linux-x64", module)

            grouped, bin_roots = module.load_tool_bundles(
                root,
                self.make_lock(),
                allow_partial_targets=True,
                target="darwin-arm64",
            )

        self.assertEqual(bin_roots, [darwin_bundle / "bin"])
        self.assertEqual(sorted(grouped["v8-runner"]["binaries"]), ["darwin-arm64"])

    def test_archive_base_name_is_not_used_for_thin_marketplace(self) -> None:
        module = load_package_module()

        self.assertFalse(hasattr(module, "archive_base_name"))

    def test_write_marketplace_can_use_local_debug_name(self) -> None:
        module = load_package_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "marketplace.json"
            dest = root / "out.json"
            source.write_text(
                json.dumps(
                    {
                        "name": "unica",
                        "interface": {"displayName": "Unica"},
                        "plugins": [
                            {
                                "name": "unica",
                                "source": {"source": "local", "path": "./plugins/unica"},
                                "category": "Coding",
                            }
                        ],
                    }
                ),
                encoding="utf-8",
            )

            module.write_official_marketplace(source, dest, marketplace_name="unica-local")

            data = json.loads(dest.read_text(encoding="utf-8"))
            self.assertEqual(data["name"], "unica-local")
            self.assertEqual(data["plugins"][0]["name"], "unica")

    @unittest.skipIf(os.name == "nt", "POSIX executable bits are validated on POSIX CI")
    def test_copy_binary_tree_marks_files_executable(self) -> None:
        module = load_package_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "source"
            dest = root / "dest"
            source.mkdir()
            binary = source / "v8-runner"
            binary.write_text("binary", encoding="utf-8")
            binary.chmod(0o644)

            module.copy_binary_tree(source, dest)

            copied_mode = (dest / "v8-runner").stat().st_mode
            self.assertTrue(copied_mode & stat.S_IXUSR)

    def test_generated_marketplace_is_thin_pinned_and_target_neutral(self) -> None:
        """
        rule: INV.PKG.CODEX-CATALOG-RELEASE-PIN
        rule: INV.PKG.THIN-PACKAGE
        rule: INV.SURFACE.RUNTIME-NO-SKILL
        """
        module = load_package_module()
        repo_root = Path(__file__).resolve().parents[2]
        # Packaging requires the release tag to match the packaged version, so
        # the fixture reads it rather than pinning a literal that every release
        # would have to come back and edit.
        version = module.read_release_version(repo_root / "plugins" / "unica")
        release_tag = f"v{version}"
        target_triples = {
            "darwin-arm64": "aarch64-apple-darwin",
            "linux-x64": "x86_64-unknown-linux-gnu",
            "win-x64": "x86_64-pc-windows-msvc",
        }

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            metadata_root = root / "metadata"
            bootstrap_root = root / "bootstraps"
            metadata_root.mkdir()
            for target, target_triple in target_triples.items():
                exe = ".exe" if target == "win-x64" else ""
                bootstrap = (
                    bootstrap_root
                    / "bootstrap"
                    / "bin"
                    / target
                    / f"unica-bootstrap{exe}"
                )
                bootstrap.parent.mkdir(parents=True)
                bootstrap.write_bytes(f"bootstrap {target}".encode())
                # Ядро и один движок: манифест обязан нести оба, иначе
                # разрезанная поставка не доедет до потребителя целиком.
                (metadata_root / f"unica-runtime-{target}.json").write_text(
                    json.dumps(
                        {
                            "schemaVersion": 2,
                            "artifact": "unica",
                            "version": version,
                            "role": "core",
                            "target": target,
                            "targetTriple": target_triple,
                            "pluginVersion": version,
                            "asset": {
                                "name": f"unica-runtime-{target}.tar.gz",
                                "mediaType": "application/gzip",
                                "sha256": "1" * 64,
                            },
                            "files": [
                                {
                                    "path": f"bin/{target}/unica{exe}",
                                    "sha256": "2" * 64,
                                    "executable": True,
                                }
                            ],
                            "entrypoint": f"bin/{target}/unica{exe}",
                        }
                    ),
                    encoding="utf-8",
                )
                (metadata_root / f"bsl-analyzer-runtime-{target}.json").write_text(
                    json.dumps(
                        {
                            "schemaVersion": 2,
                            "artifact": "bsl-analyzer",
                            "version": "0.2.67",
                            "role": "engine",
                            "target": target,
                            "targetTriple": target_triple,
                            "pluginVersion": version,
                            "asset": {
                                "name": f"bsl-analyzer-{target}{exe}",
                                "mediaType": "application/octet-stream",
                                "sha256": "3" * 64,
                            },
                            "assetOrigin": {
                                "repository": TOOLCHAIN_REPOSITORY,
                                "tag": "bsl-analyzer-v0.2.67-build.1",
                            },
                            "files": [
                                {
                                    "path": f"bsl-analyzer{exe}",
                                    "sha256": "4" * 64,
                                    "executable": True,
                                }
                            ],
                        }
                    ),
                    encoding="utf-8",
                )
            out_dir = root / "out"

            argv = [
                "package-unica-plugin.py",
                "--repo-root",
                str(repo_root),
                "--runtime-metadata-root",
                str(metadata_root),
                "--bootstrap-root",
                str(bootstrap_root),
                "--release-tag",
                release_tag,
                "--source-commit",
                "a" * 40,
                "--out-dir",
                str(out_dir),
            ]
            with patch("sys.argv", argv):
                module.main()

            plugin = out_dir / "marketplace" / "plugins" / "unica"
            for directory in (".codex-plugin", ".claude-plugin", ".zcode-plugin"):
                with self.subTest(manifest=directory):
                    self.assertEqual(
                        (plugin / directory / "plugin.json").read_bytes(),
                        (repo_root / "plugins/unica" / directory / "plugin.json").read_bytes(),
                    )
            packaged_paths = {
                path.relative_to(plugin).as_posix()
                for path in plugin.rglob("*")
            }
            self.assertFalse(
                any(
                    path == "cc-1c-skills"
                    or path.startswith("cc-1c-skills/")
                    or "/cc-1c-skills/" in path
                    for path in packaged_paths
                ),
                "pristine donor scripts and cases must remain test-only",
            )
            forbidden_script_skills = {
                path
                for path in packaged_paths
                if path == "skills/img-grid"
                or path.startswith("skills/img-grid/")
                or path == "skills/web-test"
                or path.startswith("skills/web-test/")
                or path == "skills/v8-runner"
                or path.startswith("skills/v8-runner/")
            }
            self.assertEqual(forbidden_script_skills, set())
            # `package.json` в корне — манифест бандла DeepSeek Harness: DSH
            # ставит плагин как npm-пакет и находит по нему патч. Вложенный
            # манифест остаётся мусором от сборки, а замок зависимостей не
            # нужен ни одному хосту.
            self.assertFalse(
                any(
                    Path(path).name == "package-lock.json"
                    or (Path(path).name == "package.json" and path != "package.json")
                    for path in packaged_paths
                )
            )
            dsh_bundle = json.loads((plugin / "package.json").read_text(encoding="utf-8"))
            self.assertEqual(dsh_bundle["name"], "@ingvarconsulting/unica")
            self.assertEqual(
                dsh_bundle["dsh"]["bundle"]["patch"], "./dsh/cordis.patch.yml"
            )
            self.assertTrue((plugin / "dsh" / "cordis.patch.yml").is_file())
            self.assertTrue((plugin / "dsh" / "launch.mjs").is_file())
            packaged_mcp = json.loads(
                (plugin / ".mcp.json").read_text(encoding="utf-8")
            )
            self.assertEqual(sorted(packaged_mcp["mcpServers"]), ["unica"])
            self.assertEqual(packaged_mcp["mcpServers"]["unica"]["command"], "git")
            self.assertEqual(packaged_mcp["mcpServers"]["unica"]["args"][2], "unica-bootstrap")
            self.assertFalse((plugin / "bin").exists())
            for target in target_triples:
                exe = ".exe" if target == "win-x64" else ""
                self.assertTrue(
                    (plugin / "bootstrap" / "bin" / target / f"unica-bootstrap{exe}").is_file()
                )
            runtime_manifest = json.loads(
                (plugin / "runtime-manifest.json").read_text(encoding="utf-8")
            )
            self.assertFalse(runtime_manifest["development"])
            self.assertEqual(runtime_manifest["source"]["commit"], "a" * 40)
            self.assertEqual(runtime_manifest["release"]["tag"], release_tag)
            self.assertEqual(
            sorted(runtime_manifest["artifacts"]["unica"]["targets"]),
            sorted(target_triples),
        )
            self.assertEqual(
                sorted(runtime_manifest["artifacts"]),
                ["bsl-analyzer", "unica"],
                "манифест несёт и ядро, и движок",
            )
            self.assertEqual(runtime_manifest["artifacts"]["bsl-analyzer"]["version"], "0.2.67")
            self.assertEqual(runtime_manifest["artifacts"]["bsl-analyzer"]["role"], "engine")
            self.assertEqual(
                sorted(runtime_manifest["artifacts"]["bsl-analyzer"]["targets"]),
                sorted(target_triples),
                "манифест несёт движок на все цели хоста",
            )
            for target_data in runtime_manifest["artifacts"]["bsl-analyzer"]["targets"].values():
                # Движок запускает рантайм, а не bootstrap: точки входа нет.
                self.assertNotIn("entrypoint", target_data)
            for target, target_data in runtime_manifest["artifacts"]["unica"]["targets"].items():
                self.assertEqual(
                    target_data["asset"]["url"],
                    "https://github.com/IngvarConsulting/unica/releases/download/"
                    f"{release_tag}/unica-runtime-{target}.tar.gz",
                )
            # Движок едет из тулчейна по своему тегу: выпуск плагина его не
            # перепубликует, и версия движка от темпа выпусков не зависит.
            for target, target_data in runtime_manifest["artifacts"]["bsl-analyzer"][
                "targets"
            ].items():
                exe = ".exe" if target == "win-x64" else ""
                self.assertEqual(
                    target_data["asset"]["url"],
                    f"{TOOLCHAIN_REPOSITORY}/releases/download/"
                    f"bsl-analyzer-v0.2.67-build.1/bsl-analyzer-{target}{exe}",
                )
                self.assertEqual(
                    target_data["asset"]["mediaType"], "application/octet-stream"
                )

            for host, catalog_path in (
                ("codex", ".agents/plugins/marketplace.json"),
                ("claude", ".claude-plugin/marketplace.json"),
            ):
                with self.subTest(host=host):
                    catalog = json.loads(
                        (out_dir / "marketplace" / catalog_path).read_text(encoding="utf-8")
                    )
                    self.assertEqual(
                        catalog["plugins"][0]["source"],
                        {
                            "source": "git-subdir",
                            "url": "https://github.com/IngvarConsulting/unica-marketplace.git",
                            "path": "plugins/unica",
                            "ref": release_tag,
                        },
                    )
            self.assertEqual(list(out_dir.glob("*.tar.gz")), [])
            self.assertEqual(list(out_dir.glob("*.zip")), [])
            package_evidence = json.loads(
                (out_dir / "p0-package-evidence.json").read_text(encoding="utf-8")
            )
            self.assertEqual(package_evidence["schemaVersion"], 1)
            self.assertEqual(
                package_evidence["packageHashFormat"],
                "sha256-u64be-path-mode-content-v2",
            )
            self.assertEqual(package_evidence["pluginVersion"], version)
            self.assertEqual(package_evidence["sourceCommit"], "a" * 40)
            # Свидетельство пакета несёт только наблюдённое: версию, коммит и
            # дайджесты. Флаги «не бампали, не публиковали, тега нет» были
            # литералами продюсера и сняты.
            for key in ("versionBumped", "published", "tag"):
                self.assertNotIn(key, package_evidence)

            # Maintainer material stays in the source tree. The donor index and
            # the dated review records answer questions a consumer never asks,
            # and the licence obligation is discharged by ATTRIBUTIONS.md,
            # which names every upstream on its own.
            self.assertFalse((plugin / "provenance").exists())
            self.assertFalse(
                (plugin / "references" / "tooling" / "internal-package.md").exists()
            )
            self.assertIn(
                "cc-1c-skills", (plugin / "ATTRIBUTIONS.md").read_text(encoding="utf-8")
            )

    def test_zcode_local_debug_launcher_uses_an_absolute_plugin_token(self) -> None:
        module = load_package_module()
        source = Path(__file__).resolve().parents[2] / "plugins/unica/.mcp.json"
        with tempfile.TemporaryDirectory() as tmp:
            plugin_root = Path(tmp)
            for target, executable in (("linux-x64", "unica"), ("darwin-arm64", "unica"), ("win-x64", "unica.exe")):
                with self.subTest(target=target):
                    (plugin_root / ".mcp.json").write_bytes(source.read_bytes())
                    module.write_local_debug_mcp_launcher(plugin_root, target, host="zcode")
                    mcp = json.loads((plugin_root / ".mcp.json").read_text(encoding="utf-8"))
                    self.assertEqual(set(mcp["mcpServers"]), {"unica"})
                    server = mcp["mcpServers"]["unica"]
                    self.assertEqual(server["command"], f"${{CLAUDE_PLUGIN_ROOT}}/bin/{target}/{executable}")
                    self.assertEqual(server["args"], [])
                    self.assertNotIn("cwd", server)
                    self.assertNotIn("timeoutMs", server)
                    self.assertEqual(server["env"]["UNICA_HOST_CONTEXT_REQUIRED"], "1")

    def test_local_debug_mode_remains_current_host_only_and_uses_unica_dev(self) -> None:
        """rule: INV.PKG.DEV-PACKAGE-ISOLATED"""
        module = load_package_module()
        repo_root = Path(__file__).resolve().parents[2]
        lock = json.loads(
            (repo_root / "plugins/unica/third-party/tools.lock.json").read_text(encoding="utf-8")
        )
        target = "linux-x64"
        triple = lock["targets"][target]["targetTriple"]

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bundle = root / "tools" / "unica-tools-linux-x64"
            bin_dir = bundle / "bin" / target
            bin_dir.mkdir(parents=True)
            tools = []
            for locked in lock["tools"]:
                binary = bin_dir / locked["binaryName"]
                binary.write_bytes(locked["name"].encode())
                tools.append(
                    {
                        "name": locked["name"],
                        "version": locked["version"],
                        "repository": locked["repository"],
                        "upstreamUrl": f"{locked['repository']}/releases/tag/{locked['sourceTag']}",
                        "sourceTag": locked["sourceTag"],
                        "sourceCommit": locked["sourceCommit"],
                        "license": locked["license"],
                        "targetTriple": triple,
                        "binaryPath": f"bin/{target}/{locked['binaryName']}",
                        "sha256": module.sha256(binary),
                    }
                )
            (bundle / "tools.json").write_text(
                json.dumps({"target": target, "targetTriple": triple, "tools": tools}),
                encoding="utf-8",
            )
            out = root / "out"
            argv = [
                "package-unica-plugin.py",
                "--repo-root",
                str(repo_root),
                "--tools-root",
                str(root / "tools"),
                "--out-dir",
                str(out),
                "--local-debug-target",
                target,
            ]
            for host, catalog_path in (
                ("codex", ".agents/plugins/marketplace.json"),
                ("claude", ".claude-plugin/marketplace.json"),
                ("zcode", "marketplace.json"),
            ):
                with self.subTest(host=host):
                    host_args = [] if host == "codex" else ["--local-debug-host", host]
                    with patch("sys.argv", argv + host_args):
                        module.main()
                    marketplace_root = out / "marketplace"
                    marketplace = json.loads((marketplace_root / catalog_path).read_text(encoding="utf-8"))
                    plugin_root = marketplace_root / "plugins/unica"
                    server = json.loads((plugin_root / ".mcp.json").read_text(encoding="utf-8"))["mcpServers"]["unica"]
                    self.assertEqual(marketplace["name"], "unica" if host == "claude" else "unica-dev")
                    command = "./bin/linux-x64/unica" if host == "codex" else "${CLAUDE_PLUGIN_ROOT}/bin/linux-x64/unica"
                    self.assertEqual(server["command"], command)
                    self.assertEqual(server["env"]["UNICA_HOST_CONTEXT_REQUIRED"], "1")
                    self.assertFalse((plugin_root / "bootstrap/bin").exists())
                    self.assertEqual([path.name for path in (plugin_root / "bin").iterdir()], [target])
                    for directory in (".codex-plugin", ".claude-plugin", ".zcode-plugin"):
                        self.assertTrue((plugin_root / directory / "plugin.json").is_file())
                    if host == "zcode":
                        # ZCode's native local catalog resolves a string source
                        # against the catalog root, not Codex's source object.
                        self.assertEqual(set(marketplace), {"name", "plugins"})
                        entry = marketplace["plugins"][0]
                        self.assertEqual(len(marketplace["plugins"]), 1)
                        self.assertEqual(set(entry), {"name", "source", "version", "description"})
                        self.assertEqual(entry["name"], "unica")
                        self.assertEqual(entry["source"], "./plugins/unica")
                        self.assertEqual((marketplace_root / entry["source"]).resolve(), plugin_root.resolve())
                        manifest = json.loads((plugin_root / ".zcode-plugin/plugin.json").read_text(encoding="utf-8"))
                        self.assertEqual(entry["version"], manifest["version"])
                        self.assertEqual(entry["description"], manifest["description"])
                        self.assertFalse((marketplace_root / ".agents/plugins/marketplace.json").exists())
                        self.assertFalse((marketplace_root / ".claude-plugin/marketplace.json").exists())
                        with patch("sys.argv", argv + ["--local-debug-host", host, "--marketplace-name", "unica-local"]):
                            module.main()
                        custom = json.loads((marketplace_root / catalog_path).read_text(encoding="utf-8"))
                        self.assertEqual(custom["name"], "unica-local")


if __name__ == "__main__":
    unittest.main()
