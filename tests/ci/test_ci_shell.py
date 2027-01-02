"""Shell selection must not let the WSL launcher stand in for Git Bash."""

import os
from pathlib import Path
import shutil
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts/ci"))
import ci_shell  # noqa: E402


@patch.object(ci_shell, "platform", "win32")
class GitShellTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        root = Path(directory.name).resolve()
        self.git = root / "Git for Windows"
        self.system = root / "System32"
        self.executable(self.system / "bash.exe")

    @staticmethod
    def executable(path):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.touch()
        path.chmod(0o755)

    def select(self, name, git_dir):
        path = os.pathsep.join(map(str, (self.system, git_dir)))
        with patch.object(ci_shell, "which", lambda tool: shutil.which(tool, path=path)):
            return ci_shell.shell_path(name)

    def test_git_shells_win_over_system32_even_when_bin_is_not_on_path(self):
        for name in ("bash", "sh"):
            expected = self.git / "bin" / f"{name}.exe"
            self.executable(expected)
            for folder in ("cmd", "bin", "mingw64/bin", "ucrt64/bin"):
                with self.subTest(name=name, folder=folder):
                    git_dir = self.git / folder
                    self.executable(git_dir / "git.exe")
                    self.assertEqual(self.select(name, git_dir), str(expected))

    def test_missing_git_does_not_fall_back_to_system32(self):
        with self.assertRaisesRegex(FileNotFoundError, "git[.]exe.*PATH"):
            self.select("bash", self.git / "cmd")

    def test_missing_shell_names_the_expected_executable(self):
        self.executable(self.git / "cmd/git.exe")
        for name in ("bash", "sh"):
            with self.subTest(name=name):
                with self.assertRaises(FileNotFoundError) as caught:
                    self.select(name, self.git / "cmd")
                self.assertIn(str(self.git / "bin" / f"{name}.exe"), str(caught.exception))


if __name__ == "__main__":
    unittest.main()
