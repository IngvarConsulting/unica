from __future__ import annotations

import hashlib
import importlib.util
import json
import subprocess
import tempfile
import unittest
from pathlib import Path


def load_attribution_module():
    module_path = Path(__file__).resolve().parents[2] / "scripts" / "ci" / "check-attributions.py"
    spec = importlib.util.spec_from_file_location("check_attributions", module_path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"failed to load {module_path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class AttributionTests(unittest.TestCase):
    def repo_root(self) -> Path:
        return Path(__file__).resolve().parents[2]

    def make_fixture_repo(self, root: Path) -> None:
        plugin = root / "plugins" / "unica"
        (plugin / ".codex-plugin").mkdir(parents=True)
        (plugin / "third-party").mkdir()
        (root / "docs" / "provenance").mkdir(parents=True)
        (plugin / ".codex-plugin" / "plugin.json").write_text(
            json.dumps(
                {
                    "name": "unica",
                    "repository": "https://example.invalid/unica",
                    "author": {"name": "Unica Author", "url": "https://example.invalid/author"},
                    "license": "LGPL-3.0-or-later",
                }
            ),
            encoding="utf-8",
        )
        (plugin / "third-party" / "tools.lock.json").write_text(
            json.dumps(
                {
                    "tools": [
                        {
                            "name": "unica",
                            "repository": "https://example.invalid/unica",
                            "license": "LGPL-3.0-or-later",
                        },
                        {
                            "name": "demo",
                            "repository": "https://example.invalid/demo",
                            "license": "MIT",
                        },
                        {
                            "name": "other",
                            "repository": "https://example.invalid/other",
                            "license": "MIT",
                        },
                    ]
                }
            ),
            encoding="utf-8",
        )
        (plugin / "third-party" / "manifest.json").write_text(
            json.dumps({"internalAdapters": []}), encoding="utf-8"
        )
        (root / "docs" / "provenance" / "skill-upstreams.json").write_text(
            json.dumps({"upstreams": []}), encoding="utf-8"
        )
        (plugin / "LICENSE").write_text("license", encoding="utf-8")

    def test_expected_markers_follow_package_inventories(self) -> None:
        module = load_attribution_module()

        self.assertEqual(
            module.expected_markers(self.repo_root()),
            {
                ("project", "unica"),
                ("tool", "bsl-analyzer"),
                ("tool", "v8-runner"),
                ("adapter", "v8std"),
                ("upstream", "cc-1c-skills"),
                ("upstream", "ai-rules-1c"),
                ("upstream", "1c-design-guide"),
                ("upstream", "templates-new-object-1c"),
                ("upstream", "v8-runner-rust"),
            },
        )

    def test_design_guide_attribution_references_packaged_license(self) -> None:
        module = load_attribution_module()
        attribution = self.repo_root() / "plugins" / "unica" / "ATTRIBUTIONS.md"

        sections = module.parse_sections(attribution.read_text(encoding="utf-8"))

        self.assertIn(
            "[MIT](third-party/licenses/1c-design-guide/LICENSE)",
            sections.get(("upstream", "1c-design-guide"), ""),
        )

    def test_bsl_analyzer_packages_the_complete_upstream_license_set(self) -> None:
        root = self.repo_root()
        license_dir = root / "plugins/unica/third-party/licenses/bsl-analyzer"
        # Since 0.4 the whole bsl-analyzer workspace is MIT: LICENSE-MIT is
        # the only license text it publishes.
        expected_hashes = {
            "LICENSE-MIT": "eabf424905be03c7e86b9ba3905ee0935936f85ad98afce697716f3d046ac838",
        }

        self.assertEqual(
            {path.name for path in license_dir.iterdir() if path.name.startswith("LICENSE-")},
            set(expected_hashes),
            "the package must carry the license texts published with bsl-analyzer",
        )
        for name, expected_hash in expected_hashes.items():
            actual_hash = hashlib.sha256((license_dir / name).read_bytes()).hexdigest()
            self.assertEqual(actual_hash, expected_hash, name)

        section = load_attribution_module().parse_sections(
            (root / "plugins/unica/ATTRIBUTIONS.md").read_text(encoding="utf-8")
        )[("tool", "bsl-analyzer")]
        for name in expected_hashes:
            self.assertIn(f"third-party/licenses/bsl-analyzer/{name}", section)

    def test_bsl_analyzer_license_survives_checkout_in_both_autocrlf_modes(self) -> None:
        root = self.repo_root()
        license_path = Path("plugins/unica/third-party/licenses/bsl-analyzer/LICENSE-MIT")
        license_bytes = (root / license_path).read_bytes()
        with tempfile.TemporaryDirectory(prefix="license-checkout-") as temporary:
            base = Path(temporary)
            repo = base / "source"
            repo.mkdir()
            empty_attributes = base / "empty-attributes"
            empty_attributes.touch()

            def git(*arguments: str, autocrlf: str = "false") -> None:
                subprocess.run(
                    [
                        "git", "-c", f"core.autocrlf={autocrlf}",
                        "-c", f"core.attributesFile={empty_attributes}", *arguments,
                    ],
                    cwd=repo,
                    check=True,
                    capture_output=True,
                )

            git("init", "--quiet")
            (repo / ".gitattributes").write_bytes((root / ".gitattributes").read_bytes())
            target = repo / license_path
            target.parent.mkdir(parents=True)
            target.write_bytes(license_bytes)
            (repo / "conversion-control.txt").write_bytes(b"first\nsecond\n")
            git("add", "--all")
            for autocrlf, expected in (("true", b"first\r\nsecond\r\n"), ("false", b"first\nsecond\n")):
                with self.subTest(autocrlf=autocrlf):
                    checkout = base / f"checkout-{autocrlf}"
                    git("checkout-index", "--all", f"--prefix={checkout.as_posix()}/", autocrlf=autocrlf)
                    self.assertEqual((checkout / "conversion-control.txt").read_bytes(), expected)
                    self.assertEqual((checkout / license_path).read_bytes(), license_bytes)

    def test_bsl_analyzer_attribution_and_notice_match_current_contract(self) -> None:
        root = self.repo_root()
        lock = json.loads(
            (root / "plugins/unica/third-party/tools.lock.json").read_text(encoding="utf-8")
        )
        analyzer = next(tool for tool in lock["tools"] if tool["name"] == "bsl-analyzer")
        attribution = (root / "plugins/unica/ATTRIBUTIONS.md").read_text(encoding="utf-8")
        section = load_attribution_module().parse_sections(attribution)[("tool", "bsl-analyzer")]
        notice = (
            root / "plugins/unica/third-party/licenses/bsl-analyzer/NOTICE"
        ).read_text(encoding="utf-8")

        self.assertIn(f"`{analyzer['version']}`", section)
        self.assertIn(analyzer["sourceCommit"], section)
        for disclosure in (
            "Derivation notice for the SDBL and BSL grammar layers",
            "Notice for crates written with a copyleft reference open",
            "crates/bsl-metadata",
            "mdclasses",
        ):
            self.assertIn(disclosure, notice)

    def test_v8_runner_attribution_matches_current_tool_lock(self) -> None:
        root = self.repo_root()
        lock = json.loads(
            (root / "plugins/unica/third-party/tools.lock.json").read_text(encoding="utf-8")
        )
        runner = next(tool for tool in lock["tools"] if tool["name"] == "v8-runner")
        section = load_attribution_module().parse_sections(
            (root / "plugins/unica/ATTRIBUTIONS.md").read_text(encoding="utf-8")
        )[("tool", "v8-runner")]

        self.assertIn(runner["repository"], section)
        self.assertIn(f"`{runner['version']}`", section)
        self.assertIn(runner["sourceTag"], section)
        self.assertIn(runner["sourceCommit"], section)
        self.assertIn(runner["assetTag"], section)

    def test_parse_sections_maps_grouped_markers_to_one_section(self) -> None:
        module = load_attribution_module()

        sections = module.parse_sections(
            "## Archive\n"
            "<!-- unica-attribution: tool archive-tool-server -->\n"
            "<!-- unica-attribution: tool archive-tool-index -->\n"
            "Общий текст.\n"
        )

        self.assertEqual(sections[("tool", "archive-tool-server")], sections[("tool", "archive-tool-index")])
        self.assertIn("Общий текст", sections[("tool", "archive-tool-server")])

    def test_parse_sections_rejects_duplicate_markers(self) -> None:
        module = load_attribution_module()

        with self.assertRaisesRegex(ValueError, "duplicate attribution marker: tool demo"):
            module.parse_sections(
                "## One\n<!-- unica-attribution: tool demo -->\nA\n"
                "## Two\n<!-- unica-attribution: tool demo -->\nB\n"
            )

    def test_validation_reports_missing_unknown_and_invalid_repository_links(self) -> None:
        """rule: INV.PKG.ATTRIBUTION"""
        module = load_attribution_module()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.make_fixture_repo(root)
            attribution = root / "plugins" / "unica" / "ATTRIBUTIONS.md"
            attribution.write_text(
                "## Unica\n"
                "<!-- unica-attribution: project unica -->\n"
                "- Репозиторий: [Unica](https://example.invalid/unica)\n"
                "- Автор: [Author](https://example.invalid/author)\n"
                "- Лицензия: [LGPL](LICENSE)\n\n"
                "## Other\n"
                "<!-- unica-attribution: tool other -->\n"
                "- Репозиторий: [Other](http://example.invalid/other)\n"
                "- Автор: [Author](https://example.invalid/author)\n"
                "- Лицензия: [Apache](https://example.invalid/license)\n\n"
                "## Ghost\n"
                "<!-- unica-attribution: tool ghost -->\n",
                encoding="utf-8",
            )

            errors = module.validate_attributions(root, attribution)

        self.assertIn("missing attribution: tool demo", errors)
        self.assertIn("unknown attribution: tool ghost", errors)
        self.assertIn("tool other: repository link must match https://example.invalid/other", errors)
        self.assertIn("tool other: declared license MIT must appear in the section", errors)
        self.assertIn("tool other: license link must point to a packaged file", errors)

    def test_repository_attribution_page_is_complete_and_linked(self) -> None:
        """rule: INV.PKG.ATTRIBUTION"""
        module = load_attribution_module()
        repo_root = self.repo_root()

        self.assertEqual(module.validate_attributions(repo_root), [])


if __name__ == "__main__":
    unittest.main()
