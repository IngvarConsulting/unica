"""Create platform test fixtures, skipping only unsupported filesystem operations."""

import errno
import os
import unittest
from pathlib import Path


_UNSUPPORTED = {errno.ENOSYS, errno.ENOTSUP, errno.EOPNOTSUPP}


def symlink_or_skip(link: Path, target: Path, *, target_is_directory: bool = False) -> None:
    if not hasattr(os, "symlink"):
        raise unittest.SkipTest("host capability symlink: os.symlink is unavailable")
    try:
        link.symlink_to(target, target_is_directory=target_is_directory)
    except OSError as error:
        if getattr(error, "winerror", None) == 1314:
            raise unittest.SkipTest("host capability symlink: missing Windows privilege (WinError 1314)") from error
        if error.errno in _UNSUPPORTED:
            raise unittest.SkipTest(f"host capability symlink: {error.strerror}") from error
        raise


def fifo_or_skip(path: Path) -> None:
    if not hasattr(os, "mkfifo"):
        raise unittest.SkipTest("host capability fifo: os.mkfifo is unavailable")
    try:
        os.mkfifo(path)
    except OSError as error:
        if error.errno in _UNSUPPORTED:
            raise unittest.SkipTest(f"host capability fifo: {error.strerror}") from error
        raise
