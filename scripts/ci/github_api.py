"""Чтение API GitHub через `gh` с повтором сбоев, которые проходят сами.

Один ответ 502 на одно из сотни чтений ронял шаг, а с ним прогон. Повторяются только
5xx, 429 и обрыв сети; прочие 4xx — ответ, и вызвавший видит их сразу. Исчерпанные
повторы отдают последний отказ как есть: сбой остаётся сбоем. Команды, которые
меняют что-то на GitHub, сюда не идут: повтор мог бы выполнить их дважды.
"""

from __future__ import annotations

import re
import subprocess
import sys
import time

HTTP_STATUS = re.compile(r"\bHTTP (\d{3})\b")
NETWORK = re.compile(
    r"error connecting to|connection (?:reset|refused|timed out)|i/o timeout|TLS handshake|unexpected EOF|: EOF\b"
    r"|no such host|temporary failure in name resolution|context deadline exceeded|stream error", re.I)
# Паузы перед второй, третьей и четвёртой попытками.
PAUSES = (2.0, 5.0, 10.0)


def transient(stderr: str) -> bool:
    status = HTTP_STATUS.search(stderr)
    if status:
        return status.group(1) == "429" or status.group(1).startswith("5")
    return bool(NETWORK.search(stderr))


def read(arguments: list[str], **options) -> subprocess.CompletedProcess:
    """`gh <arguments>`; отказ возвращается кодом, как у `subprocess.run` без `check`."""
    options = {"capture_output": True, "text": True, "encoding": "utf-8", **options}
    for pause in (*PAUSES, None):
        completed = subprocess.run(["gh", *arguments], check=False, **options)
        if completed.returncode == 0 or pause is None or not transient(completed.stderr or ""):
            break
        print(f"gh {' '.join(arguments[:2])}: {completed.stderr.strip()}; повтор через {pause:g} с", file=sys.stderr, flush=True)
        time.sleep(pause)
    return completed
