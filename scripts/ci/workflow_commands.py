"""Чужой вывод в логе задания: раннер GitHub не исполняет команды из него.

Раннер читает строки `::error::…`, `::endgroup::` и другие команды из всего вывода шага.
Тест, который проверяет скрипт с такой командой, печатает её как обычный текст, и прогон
получает аннотацию о поломке, которой нет. `stopped` выключает разбор команд
на время вывода тестов; сам вывод остаётся в логе целиком.
"""

from __future__ import annotations

import os
import secrets
from collections.abc import Iterator
from contextlib import contextmanager


@contextmanager
def stopped() -> Iterator[None]:
    if os.environ.get("GITHUB_ACTIONS") != "true":
        yield
        return
    # Случайное слово: печатаемый текст не может включить разбор раньше времени.
    token = secrets.token_hex(16)
    print(f"::stop-commands::{token}", flush=True)
    try:
        yield
    finally:
        # Вывод теста может кончиться без перевода строки, а команда читается с начала строки.
        print(f"\n::{token}::", flush=True)
