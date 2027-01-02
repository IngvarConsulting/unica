#!/usr/bin/env python3
"""Прогон набора `unittest` с записью результатов в формате Allure.

Замена `python -m unittest discover` один в один: тот же поиск, тот же код выхода.
В GitHub Actions подслучаи выводятся на уровне метода. Сверх того — свой класс результата,
который пишет `{uuid}-result.json` на каждый тест, когда указан `--results`.
Без него набор идёт как раньше и ничего не пишет.

JUnit здесь не нужен: `unittest` принимает свой класс результата, он в
процессе и знает про тест всё.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
import tempfile
import time
import traceback
import unittest
from pathlib import Path

# `python -m unittest` ставит текущий каталог первым в `sys.path`, и модули
# тестов импортируют `scripts.ci.*` от корня. Скрипт по умолчанию ставит
# свой каталог, а не корень, — восстанавливаем то, что было у `-m`.
REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO_ROOT))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import allure_results  # noqa: E402
import python_sizes  # noqa: E402


class Sizes:
    """Размер теста по объявлениям модулей набора (`scripts/ci/python_sizes.py`).

    Имя — `модуль.Класс` или `модуль.Класс.тест`; побеждает самое длинное
    подходящее. Без объявления размер — размер набора.
    """

    def __init__(self, medium: list[str], default: str = "small"):
        self.medium = sorted(medium, key=len, reverse=True)
        self.default = default

    @classmethod
    def declared(cls, directory: Path, default: str = "small") -> "Sizes":
        """Размеры, объявленные модулями каталога набора."""
        return cls(python_sizes.suite_medium(directory), default)

    def size_of(self, test_id: str) -> str:
        for entry in self.medium:
            if test_id == entry or test_id.startswith(entry + "."):
                return "medium"
        return self.default


class TempLedger:
    """Своё TEMP на прогон и учёт того, что каждый тест в нём оставил.

    Прогон получает пустой каталог и ставит его в `TEMP`/`TMP`/`TMPDIR`:
    туда пишут и тесты, и запущенные ими процессы, а соседние прогоны — нет.
    После теста новые записи в нём — оставленное этим тестом; их имена
    называют тест в выводе. В конце каталог удаляется с повтором: на Windows
    файл держит процесс, который ещё не вышел.
    """

    def __init__(self) -> None:
        self.root = Path(tempfile.mkdtemp(prefix="unittest-run-"))
        self.left: dict[str, list[str]] = {}
        # A test may run a whole suite in-process: the outer TEMP comes back on close.
        self.saved = ({name: os.environ.get(name) for name in ("TEMP", "TMP", "TMPDIR")}, tempfile.tempdir)
        for name in ("TEMP", "TMP", "TMPDIR"):
            os.environ[name] = str(self.root)
        tempfile.tempdir = str(self.root)

    def entries(self) -> set[str]:
        try:
            return {entry.name for entry in self.root.iterdir()}
        except OSError:
            return set()

    def record(self, test_id: str, before: set[str]) -> list[str]:
        new = sorted(self.entries() - before)
        if new:
            self.left[test_id] = new
        return new

    def close(self, stream) -> None:
        environment, tempfile.tempdir = self.saved
        for name, value in environment.items():
            if value is None:
                os.environ.pop(name, None)
            else:
                os.environ[name] = value
        for test_id, names in self.left.items():
            print(f"временные каталоги не убраны: {test_id}: {', '.join(names)}", file=stream)
        for _ in range(5):
            shutil.rmtree(self.root, ignore_errors=True)
            if not self.root.exists():
                return
            time.sleep(1)
        print(f"временный каталог прогона не удалён (занят процессом): {self.root}", file=stream)


class AllureResult(unittest.TextTestResult):
    """Сопоставляет результат метода с планом Allure."""

    out: Path | None = None
    runner_name = "local"
    profile = "all"
    suite_name = ""
    sizes = Sizes([])
    temp: TempLedger | None = None
    _started = (None, None)
    public_report = os.environ.get("GITHUB_ACTIONS") == "true"

    def startTest(self, test):
        if self.public_report:
            # Подробный режим unittest печатает параметры ещё до stopTest.
            self.showAll = False
            self._before = len(self.errors), len(self.failures)
            self._public_subtest = False
        super().startTest(test)
        self._started = (test, allure_results.now_ms())
        self._pending: list[tuple[str, str, str | None]] = []
        self._has_subtest_result = False
        self._temp_before = self.temp.entries() if self.temp is not None else set()

    def stopTest(self, test):
        super().stopTest(test)
        # Даже после сбоя или пропуска метода может упасть subTest в очистке.
        # Две записи одного метода Allure примет за повтор и может скрыть сбой.
        if self.public_report and self._public_subtest:
            # В конце прогона unittest печатает эти записи даже без --results.
            # Сохраняем счётчики, включая ошибки метода при очистке.
            errors, failures = self._before
            status = "skipped"
            if len(self.failures) > failures:
                status = "failed"
            if len(self.errors) > errors:
                status = "broken"
            for entries, start in ((self.errors, errors), (self.failures, failures)):
                entries[start:] = [(test, "")] * (len(entries) - start)
            self._emit(test, status)
        elif self._has_subtest_result:
            messages = [msg for kind, msg, _ in self._pending if kind != "skipped"]
            skips = [msg for kind, msg, _ in self._pending if kind == "skipped"]
            if messages:
                status = "broken" if any(kind == "broken" for kind, _, _ in self._pending) else "failed"
                messages.extend(f"skipped: {msg}" for msg in skips)
                traces = [trace for _, _, trace in self._pending if trace]
                self._emit(test, status, "\n".join(messages), "\n".join(traces))
            else:
                self._emit(test, "skipped", "\n".join(skips))
        else:
            for status, message, trace in self._pending:
                self._emit(test, status, message, trace)
        if self.temp is not None:
            left = self.temp.record(test.id(), getattr(self, "_temp_before", set()))
            if left:
                self.stream.writeln(f"\nоставил во временном каталоге: {test.id()}: {', '.join(left)}")

    def _emit(self, test, status, message=None, trace=None, *, scope_skip=False):
        if self.out is None:
            return
        cls = test.__class__
        method_name = getattr(test, "_testMethodName", None)
        test_id = test.id()
        if method_name is not None:
            full_name = f"{cls.__module__}.{cls.__qualname__}.{method_name}"
            # Пометка `rule: <ID>` в docstring называет правило, а не тест.
            doc = [
                line.strip()
                for line in (getattr(test, "_testMethodDoc", None) or "").strip().splitlines()
                if line.strip() and not line.strip().startswith("rule:")
            ]
            name = doc[0] if doc else method_name
            sub_suite = cls.__qualname__
            size_id = test_id
        else:
            # unittest reports class/module fixtures as synthetic test ids,
            # without TestCase method attributes or a startTest callback.
            full_name = name = test_id
            sub_suite = size_id = test_id
            for hook in ("setUpClass", "tearDownClass", "setUpModule", "tearDownModule"):
                prefix = f"{hook} ("
                if test_id.startswith(prefix) and test_id.endswith(")"):
                    sub_suite = size_id = test_id[len(prefix):-1]
                    break
        stop = allure_results.now_ms()
        started_test, started_at = self._started
        start = started_at if started_test is test else stop
        allure_results.write(
            self.out,
            allure_results.record(
                name=name,
                full_name=full_name,
                status=status,
                runner=self.runner_name,
                labels={
                    "language": "python",
                    "framework": "unittest",
                    "parentSuite": "python",
                    "suite": self.suite_name,
                    "subSuite": sub_suite,
                    "profile": self.profile,
                    "size": self.sizes.size_of(size_id),
                    **({"scope_skip": "docs_only"} if scope_skip else {}),
                },
                tags=(self.profile, "docs-only") if scope_skip else (self.profile,),
                message=message,
                trace=trace,
                start=start,
                stop=stop,
            ),
        )

    def addSuccess(self, test):
        super().addSuccess(test)
        self._emit(test, "passed")

    def _record(self, test, status, message, trace=None):
        if self._started[0] is test:
            self._pending.append((status, message, trace))
        else:
            # Фикстуры класса и модуля не получают свой stopTest.
            self._emit(test, status, message, trace)

    def addSubTest(self, test, subtest, err):
        super().addSubTest(test, subtest, err)
        if self.public_report and err is not None:
            self._public_subtest = True
            return
        if err is None or self.out is None:
            return
        self._has_subtest_result = True
        status = "failed" if issubclass(err[0], test.failureException) else "broken"
        context = subtest.id()
        reason = "".join(traceback.format_exception_only(*err[:2])).rstrip()
        trace = "".join(traceback.format_exception(*err))
        self._record(test, status, f"{context}: {reason}", f"{context}\n{trace}")

    def addFailure(self, test, err):
        super().addFailure(test, err)
        self._record(test, "failed", str(err[1]), "".join(traceback.format_exception(*err)))

    def addError(self, test, err):
        super().addError(test, err)
        self._record(test, "broken", f"{err[0].__name__}: {err[1]}", "".join(traceback.format_exception(*err)))

    def addSkip(self, test, reason):
        method = self._started[0]
        is_subtest = method is not None and getattr(test, "test_case", None) is method
        if self.public_report and is_subtest:
            self._public_subtest = True
            super().addSkip(method, "")
            return
        super().addSkip(test, reason)
        if is_subtest:
            self._has_subtest_result = True
            test = method
        self._record(test, "skipped", reason)

    def addExpectedFailure(self, test, err):
        super().addExpectedFailure(test, err)
        self._emit(test, "passed", "ожидаемое падение")

    def addUnexpectedSuccess(self, test):
        super().addUnexpectedSuccess(test)
        self._emit(test, "failed", "неожиданный успех")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("-s", "--start-directory", required=True)
    parser.add_argument("--durations", type=int, default=None)
    parser.add_argument("--results", type=Path, default=None, help="каталог allure-results")
    parser.add_argument("--runner", default="local")
    parser.add_argument("--profile", default="all")
    parser.add_argument("--size", default="small", help="размер набора: умолчание для тестов без объявления в модуле")
    parser.add_argument("--admit", default="", help="какие размеры гонять, через запятую; пусто — все")
    parser.add_argument("--plan-only", action="store_true", help="перечислить тесты и выйти")
    parser.add_argument("--lane", default="", help="полоса размера этой джобы: идёт в план, чтобы сайт нашёл её джобу")
    parser.add_argument("--scope-skip-medium", action="store_true",
                        help="queue docs-only: сохранить обнаруженные medium как намеренно пропущенные")
    args = parser.parse_args(argv)

    sizes = Sizes.declared(Path(args.start_directory), args.size)
    admitted = {size.strip() for size in args.admit.split(",") if size.strip()}
    if args.scope_skip_medium and (args.profile != "queue" or admitted != {"small"} or args.lane != "small"):
        parser.error("--scope-skip-medium требует --profile queue --admit small --lane small")
    loader = unittest.TestLoader()
    suite = loader.discover(args.start_directory)
    cases = list(iter_cases(suite))
    if args.scope_skip_medium and (loader.errors or any(isinstance(case, unittest.loader._FailedTest) for case in cases)):
        # _FailedTest — ошибка импорта, а не обнаруженный тест. Такой план
        # не даёт права объявить состав пропущенным и скрыть ошибку discovery.
        print("\n".join(loader.errors) or "discovery returned _FailedTest", file=sys.stderr)
        return 1
    skipped = [case for case in cases if sizes.size_of(case.id()) == "medium"] if args.scope_skip_medium else []
    # Не допущенный воротами тест — не в этом плане: его результат в отчёте
    # линии даёт другой профиль, а не пропуск от этого.
    if admitted:
        suite = unittest.TestSuite(case for case in cases if sizes.size_of(case.id()) in admitted)
    if args.plan_only:
        planned = list(iter_cases(suite))
        for case in [*planned, *skipped]:
            print(case.id())
        if args.results is not None:
            write_python_plan(args.results, [*planned, *skipped], args.start_directory, sizes, args.lane,
                              scope_skipped={case.id() for case in skipped})
        return 0

    AllureResult.out = args.results
    AllureResult.runner_name = args.runner
    AllureResult.profile = args.profile
    AllureResult.suite_name = args.start_directory
    AllureResult.sizes = sizes
    scope_result = AllureResult(sys.stderr, True, 1)
    for case in skipped:
        scope_result._emit(case, "skipped", "docs-only: Python medium пропущен по области изменения",
                           scope_skip=True)
    options = {"resultclass": AllureResult, "verbosity": 1}
    if args.durations is not None:
        options["durations"] = args.durations
    AllureResult.temp = TempLedger()
    try:
        result = unittest.TextTestRunner(**options).run(suite)
    finally:
        AllureResult.temp.close(sys.stderr)
    return 0 if result.wasSuccessful() else 1


def write_python_plan(out: Path, cases, suite_name: str, sizes: Sizes, lane: str = "", *,
                      scope_skipped: set[str] | None = None) -> Path:
    """Состав набора до запуска: джоба, умершая на середине, оставляет список.

    Записи идут с той же подписью, что и результаты; сайт дописывает
    недошедшие тесты `skipped`. Планы нескольких наборов в одном каталоге
    складываются, а не затирают друг друга; свой набор переписывается.
    """
    out.mkdir(parents=True, exist_ok=True)
    path = out / "plan.json"
    entries = json.loads(path.read_text(encoding="utf-8")) if path.is_file() else []
    entries = [
        entry for entry in entries
        if not (entry.get("ecosystem") == "python" and entry.get("suite") == suite_name and entry.get("lane", "") == lane)
    ]
    for case in cases:
        doc = (getattr(case, "_testMethodDoc", None) or "").strip().splitlines()
        entries.append(
            {
                "ecosystem": "python",
                "id": case.id(),
                "name": doc[0] if doc else getattr(case, "_testMethodName", case.id()),
                "suite": suite_name,
                "lane": lane,
                "subSuite": case.__class__.__qualname__,
                "size": sizes.size_of(case.id()),
                **({"scope_skip": {"reason": "docs_only"}} if case.id() in (scope_skipped or ()) else {}),
            }
        )
    path.write_text(json.dumps(entries, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
    return path


def iter_cases(suite):
    for item in suite:
        if isinstance(item, unittest.TestSuite):
            yield from iter_cases(item)
        else:
            yield item


if __name__ == "__main__":
    sys.exit(main())
