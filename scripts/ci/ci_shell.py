"""Choose the interpreter for CI scripts launched by Python."""

from pathlib import Path
from shutil import which
from sys import platform


def shell_path(name: str) -> str:
    if platform != "win32":
        return name

    # A bare bash.exe can start WSL from System32 even when Git is on PATH.
    git = which("git.exe")
    if git is None:
        raise FileNotFoundError(f"Git for Windows is required for {name}: git.exe not found in PATH")
    root = Path(git).resolve().parent.parent
    if root.name.lower() in ("mingw64", "ucrt64"):
        root = root.parent
    shell = root / "bin" / f"{name}.exe"
    if not shell.is_file():
        raise FileNotFoundError(f"Git for Windows {name} not found at {shell}")
    return str(shell)
