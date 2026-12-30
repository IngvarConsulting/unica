"""Проверка общей части формата хеша упаковщика и доказательства релиза."""
from __future__ import annotations

import os
import tempfile
from collections.abc import Callable
from pathlib import Path
from unittest import TestCase
from unittest.mock import patch


def assert_executable_bit_changes_hash(case: TestCase, tree_hash: Callable[[Path], str]) -> None:
    root = Path(case.enterContext(tempfile.TemporaryDirectory()))
    member = root / "bin"
    member.write_bytes(b"#!/bin/sh\n")
    real_stat = Path.stat

    # На Windows chmod не меняет биты исполнения. Объявляем их только для bin.
    def digest_with_bits(bits: int) -> str:
        def declared_stat(path: Path, *, follow_symlinks: bool = True) -> os.stat_result:
            info = real_stat(path, follow_symlinks=follow_symlinks)
            if path != member:
                return info
            mode = (info.st_mode & ~0o111) | bits
            return os.stat_result((mode, *info[1:]))

        with patch.object(Path, "stat", declared_stat):
            return tree_hash(root)

    plain = digest_with_bits(0)
    executable = digest_with_bits(0o111)
    case.assertNotEqual(plain, executable)

    if os.name == "posix":
        member.chmod(0o644)
        case.assertEqual(tree_hash(root), plain)
        member.chmod(0o755)
        case.assertEqual(tree_hash(root), executable)
