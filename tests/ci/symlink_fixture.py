import unittest
from pathlib import Path


def symlink_or_skip(link: Path, target: Path) -> None:
    try:
        link.symlink_to(target)
    except OSError as error:
        if getattr(error, "winerror", None) != 1314:
            raise
        raise unittest.SkipTest("host capability symlink: missing Windows privilege (WinError 1314)") from error
