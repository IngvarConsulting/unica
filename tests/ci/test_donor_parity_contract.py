from __future__ import annotations

import hashlib
import json
import tempfile
import unittest
from pathlib import Path

from scripts.ci import donor_parity_contract as contract
from tests.ci.symlink_fixture import symlink_or_skip


COMMIT = "1" * 40


class DonorParityFixture:
    def __init__(self, root: Path) -> None:
        self.repo_root = root
        self.snapshot_root = (
            root / "tests" / "fixtures" / "unica_mcp_script_parity" / "cc-1c-skills"
        )
        self.case_root = self.snapshot_root / "cases" / "demo"
        self.skills_root = self.snapshot_root / "skills"
        self.case_root.mkdir(parents=True)
        (self.skills_root / "demo" / "scripts").mkdir(parents=True)
        (self.skills_root / "cf-init" / "scripts").mkdir(parents=True)
        (self.skills_root / "demo-validate" / "scripts").mkdir(parents=True)
        (self.case_root / "fixtures" / "on-support").mkdir(parents=True)
        self.reviews_root = root / "docs" / "provenance" / "reviews"
        self.reviews_root.mkdir(parents=True)

        self.skill_config = self.case_root / "_skill.json"
        self.case_file = self.case_root / "basic.json"
        self.script = self.skills_root / "demo" / "scripts" / "demo.py"
        self.setup_script = self.skills_root / "cf-init" / "scripts" / "cf-init.py"
        self.validator = (
            self.skills_root / "demo-validate" / "scripts" / "demo-validate.py"
        )
        self.fixture_file = self.case_root / "fixtures" / "on-support" / "Configuration.xml"

        self.skill_config.write_text(
            json.dumps(
                {
                    "script": "demo/scripts/demo",
                    "setup": "empty-config",
                    "postValidate": {
                        "script": "demo-validate/scripts/demo-validate"
                    },
                }
            ),
            encoding="utf-8",
        )
        self.case_file.write_text(
            json.dumps(
                {
                    "name": "basic",
                    "setup": "fixture:on-support",
                    "preRun": [{"script": "cf-init/scripts/cf-init"}],
                }
            ),
            encoding="utf-8",
        )
        self.script.write_text("print('donor')\n", encoding="utf-8")
        self.setup_script.write_text("print('setup')\n", encoding="utf-8")
        self.validator.write_text("print('validate')\n", encoding="utf-8")
        self.fixture_file.write_text("<Configuration/>\n", encoding="utf-8")

    def manifest(self) -> dict:
        files = []
        for path in sorted(self.snapshot_root.rglob("*")):
            if path.is_file():
                relative = path.relative_to(self.snapshot_root).as_posix()
                files.append(
                    {
                        "scope": "demo",
                        "upstreamPath": self.upstream_path(relative),
                        "localPath": relative,
                        "acceptedCommit": COMMIT,
                        "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
                    }
                )
        digest = contract.case_content_digest(self.snapshot_root, "demo/basic")
        scopes = {
            "demo": {
                "ownerSkill": "demo",
                "caseScope": "demo",
                "acceptedCommit": COMMIT,
                "contentDigest": contract.scope_content_digest(files, "demo"),
            }
        }
        return {
            "schemaVersion": 1,
            "upstreamId": "cc-1c-skills",
            "repository": "https://example.invalid/donor.git",
            "trackingRef": "main",
            "scopes": scopes,
            "files": files,
            "cases": {"demo/basic": {"scope": "demo", "contentDigest": digest}},
        }

    def provenance(self) -> dict:
        return {
            "schemaVersion": 1,
            "upstreams": [
                {
                    "id": "cc-1c-skills",
                    "repository": "https://example.invalid/donor.git",
                    "trackingRef": "main",
                    "role": "operation-parity",
                    "baselineCommit": COMMIT,
                    "entries": [
                        {
                            "skill": "demo",
                            "baselineCommit": COMMIT,
                            "parityBaselineCommit": COMMIT,
                            "upstreamPaths": [
                                ".claude/skills/demo/**",
                                "tests/skills/cases/demo/**",
                            ],
                        }
                    ],
                }
            ],
        }

    @staticmethod
    def upstream_path(local_path: str) -> str:
        if local_path.startswith("cases/"):
            return f"tests/skills/{local_path}"
        if local_path.startswith("skills/"):
            return f".claude/{local_path}"
        raise AssertionError(local_path)


class DonorParityContractTests(unittest.TestCase):
    def test_case_execution_profile_binds_scope_specific_path_projection(
        self,
    ) -> None:
        cfe_profile = contract.case_execution_profile("cfe-borrow/catalog")
        other_profile = contract.case_execution_profile("meta-compile/catalog")

        self.assertEqual(
            cfe_profile["workspacePathProjection"],
            {"ext": "extension"},
        )
        self.assertNotIn("workspacePathProjection", other_profile)

    def fixture(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        return DonorParityFixture(Path(temporary.name))

    def test_baseline_accepts_complete_snapshot(self) -> None:
        fixture = self.fixture()

        errors = contract.validate_baseline(
            fixture.snapshot_root, fixture.manifest(), fixture.provenance()
        )

        self.assertEqual(errors, [])

    def test_baseline_detects_changed_snapshot_bytes(self) -> None:
        fixture = self.fixture()
        manifest = fixture.manifest()
        fixture.script.write_text("print('changed')\n", encoding="utf-8")

        errors = contract.validate_baseline(
            fixture.snapshot_root, manifest, fixture.provenance()
        )

        self.assertIn("sha256 mismatch", "\n".join(errors))

    def test_baseline_rejects_extra_file_and_provenance_commit_drift(self) -> None:
        fixture = self.fixture()
        manifest = fixture.manifest()
        (fixture.snapshot_root / "extra.txt").write_text("extra\n", encoding="utf-8")
        provenance = fixture.provenance()
        provenance["upstreams"][0]["entries"][0]["parityBaselineCommit"] = "9" * 40

        errors = contract.validate_baseline(
            fixture.snapshot_root, manifest, provenance
        )

        joined = "\n".join(errors)
        self.assertIn("unmanifested snapshot file", joined)
        self.assertIn("provenance commit mismatch", joined)

    def assert_rejects_invalid_paths(self, fixture: DonorParityFixture, manifest: dict) -> list[str]:
        duplicate = dict(manifest["files"][0])
        manifest["files"].append(duplicate)
        manifest["files"][0]["upstreamPath"] = "../escape.py"

        errors = contract.validate_baseline(
            fixture.snapshot_root, manifest, fixture.provenance()
        )

        joined = "\n".join(errors)
        self.assertIn("unsafe repository-relative path", joined)
        self.assertIn("duplicate localPath", joined)
        return errors

    def test_baseline_rejects_traversal_and_duplicate_without_symlink(self) -> None:
        fixture = self.fixture()
        self.assert_rejects_invalid_paths(fixture, fixture.manifest())

    def test_baseline_rejects_traversal_duplicate_and_symlink(self) -> None:
        fixture = self.fixture()
        manifest = fixture.manifest()
        symlink_or_skip(fixture.snapshot_root / "linked.py", fixture.script)
        errors = self.assert_rejects_invalid_paths(fixture, manifest)
        self.assertIn("snapshot symlink is forbidden: linked.py", errors)

    def test_changed_case_script_fixture_or_setup_changes_content_digest(self) -> None:
        for attribute in ("case_file", "script", "fixture_file", "setup_script"):
            with self.subTest(attribute=attribute):
                fixture = self.fixture()
                before = contract.case_content_digest(
                    fixture.snapshot_root, "demo/basic"
                )
                path = getattr(fixture, attribute)
                if path.suffix == ".json":
                    value = json.loads(path.read_text(encoding="utf-8"))
                    value["changed"] = True
                    path.write_text(json.dumps(value), encoding="utf-8")
                else:
                    path.write_text(path.read_text(encoding="utf-8") + "changed\n")

                after = contract.case_content_digest(
                    fixture.snapshot_root, "demo/basic"
                )

                self.assertNotEqual(before, after)


if __name__ == "__main__":
    unittest.main()
