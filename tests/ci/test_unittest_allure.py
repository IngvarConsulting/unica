"""Allure preserves unittest failures without interrupting later tests."""

from __future__ import annotations

import contextlib
import importlib.util
import io
import itertools
import json
import sys
import tempfile
import types
import unittest
from pathlib import Path
from unittest import mock


RUNNER = Path(__file__).resolve().parents[2] / "scripts" / "ci" / "run-unittest.py"


def load_runner():
    spec = importlib.util.spec_from_file_location("unittest_allure_runner", RUNNER)
    module = importlib.util.module_from_spec(spec)
    with mock.patch.object(sys, "path", list(sys.path)):
        spec.loader.exec_module(module)
    return module


class UnittestAllureTests(unittest.TestCase):
    def setUp(self):
        self.runner = load_runner()
        self.runner.AllureResult.public_report = False
        self.directory = tempfile.TemporaryDirectory(prefix="unittest-allure-")
        self.addCleanup(self.directory.cleanup)
        self.out = Path(self.directory.name) / "results"
        self.runner.AllureResult.out = self.out
        self.runner.AllureResult.runner_name = "fixture-runner"
        self.runner.AllureResult.profile = "queue"
        self.runner.AllureResult.suite_name = "tests/fixture"

    def records(self):
        return {
            entry["fullName"]: entry
            for path in self.out.glob("*-result.json")
            for entry in [json.loads(path.read_text(encoding="utf-8"))]
        }

    def run_fixture(self, hook, exception):
        self.out = Path(self.directory.name) / f"results-{hook}-{exception.__name__}"
        self.runner.AllureResult.out = self.out
        source = types.ModuleType("allure_fixture_source")
        following = types.ModuleType("allure_fixture_following")
        events = []
        marker = f"original {hook} failure"

        def fail_fixture(_class=None):
            raise exception(marker)

        def case(name, module):
            def test_body(_self):
                events.append(name)

            result = type(name, (unittest.TestCase,), {
                "__module__": module.__name__, "test_body": test_body,
            })
            setattr(module, name, result)
            return result

        affected = case("Affected", source)
        case("FollowingClass", source)
        case("FollowingModule", following)
        if hook.endswith("Class"):
            setattr(affected, hook, classmethod(fail_fixture))
            owner = "allure_fixture_source.Affected"
        else:
            setattr(source, hook, fail_fixture)
            owner = "allure_fixture_source"
        self.runner.AllureResult.sizes = self.runner.Sizes([owner])
        suite = unittest.TestSuite(
            unittest.TestLoader().loadTestsFromModule(module)
            for module in (source, following)
        )
        output = io.StringIO()
        with mock.patch.dict(sys.modules, {
            source.__name__: source, following.__name__: following,
        }), mock.patch.object(self.runner.allure_results, "now_ms", side_effect=itertools.count(100)):
            result = unittest.TextTestRunner(
                stream=output, resultclass=self.runner.AllureResult,
            ).run(suite)
        return result, self.records(), events, owner, marker, output.getvalue()

    def check_fixture(self, hook, exception):
        result, records, events, owner, marker, output = self.run_fixture(hook, exception)
        fixture = records[f"{hook} ({owner})"]
        skipped = exception is unittest.SkipTest
        self.assertEqual(fixture["status"], "skipped" if skipped else "broken")
        self.assertIn(marker, fixture["statusDetails"]["message"])
        if not skipped:
            trace = fixture["statusDetails"]["trace"]
            self.assertIn("RuntimeError: " + marker, trace)
            self.assertIn("in fail_fixture", trace)
            self.assertIn(marker, output)
        self.assertNotIn("_testMethodName", output)
        self.assertNotIn("_testMethodDoc", output)
        self.assertEqual(fixture["start"], fixture["stop"])
        labels = {label["name"]: label["value"] for label in fixture["labels"]}
        self.assertEqual(labels["subSuite"], owner)
        self.assertEqual(labels["size"], "medium")
        self.assertEqual(labels["suite"], "tests/fixture")
        self.assertEqual(labels["profile"], "queue")
        self.assertEqual(fixture["parameters"], [{"name": "runner", "value": "fixture-runner"}])
        self.assertEqual(len(result.errors), 0 if skipped else 1)
        self.assertEqual(len(result.skipped), 1 if skipped else 0)
        self.assertEqual(len(result.failures), 0)
        self.assertEqual(result.wasSuccessful(), skipped)
        expected = ["Affected", "FollowingClass", "FollowingModule"]
        if hook == "setUpClass":
            expected.remove("Affected")
        elif hook == "setUpModule":
            expected = ["FollowingModule"]
        self.assertEqual(events, expected)
        self.assertEqual(result.testsRun, len(expected))
        self.assertEqual(len(records), len(expected) + 1)
        self.assertEqual(records["allure_fixture_following.FollowingModule.test_body"]["status"], "passed")

    def test_class_and_module_fixture_errors_keep_traceback_and_continue(self):
        for hook in ("setUpClass", "tearDownClass", "setUpModule", "tearDownModule"):
            with self.subTest(hook=hook):
                self.check_fixture(hook, RuntimeError)

    def test_class_and_module_fixture_skips_preserve_unittest_counts(self):
        for hook in ("setUpClass", "tearDownClass", "setUpModule", "tearDownModule"):
            with self.subTest(hook=hook):
                self.check_fixture(hook, unittest.SkipTest)

    def test_subtest_skips_match_the_planned_methods_and_reasons(self):
        class Demo(unittest.TestCase):
            def test_a(self):
                with self.subTest(case="alpha"):
                    self.skipTest("reason a")

            def test_b(self):
                with self.subTest(case="beta"), self.subTest(part=1):
                    self.skipTest("reason b")

            @unittest.skip("whole method")
            def test_whole(self):
                pass

        suite = unittest.TestLoader().loadTestsFromTestCase(Demo)
        sizes = self.runner.Sizes([Demo("test_b").id()])
        self.runner.AllureResult.sizes = sizes
        plan = self.runner.write_python_plan(self.out, suite, "tests/fixture", sizes)
        planned = json.loads(plan.read_text(encoding="utf-8"))
        result = unittest.TextTestRunner(
            stream=io.StringIO(), resultclass=self.runner.AllureResult,
        ).run(suite)

        self.assertTrue(result.wasSuccessful())
        self.assertEqual((result.testsRun, len(result.skipped)), (3, 3))
        self.assertEqual(len(list(self.out.glob("*-result.json"))), 3)
        records = self.records()
        self.assertCountEqual(records, [case["id"] for case in planned])
        reasons = {"test_a": "reason a", "test_b": "reason b", "test_whole": "whole method"}
        for case in planned:
            entry = records[case["id"]]
            self.assertEqual(entry["name"], case["name"])
            self.assertEqual(entry["status"], "skipped")
            self.assertEqual(entry["statusDetails"]["message"], reasons[case["name"]])
            for label in ("subSuite", "size"):
                self.assertIn({"name": label, "value": case[label]}, entry["labels"])

    def test_subtest_skips_keep_all_reasons_without_hiding_a_method_failure(self):
        class Mixed(unittest.TestCase):
            def skip_in_cleanup(self):
                with self.subTest(part="cleanup"):
                    self.skipTest("cleanup skip")

            def test_skipped(self):
                self.addCleanup(self.skip_in_cleanup)
                for part in ("first", "second"):
                    with self.subTest(part=part):
                        self.skipTest(part)
                self.skipTest("final")

            def test_failed(self):
                self.addCleanup(self.skip_in_cleanup)
                with self.subTest(part=1):
                    self.skipTest("unavailable")
                self.fail("method failure")

            def test_broken(self):
                with self.subTest(part=1):
                    self.skipTest("before error")
                with self.subTest(part=2):
                    raise ValueError("subtest error")
                with self.subTest(part=3):
                    self.skipTest("after error")

        result = unittest.TextTestRunner(
            stream=io.StringIO(), resultclass=self.runner.AllureResult,
        ).run(unittest.TestLoader().loadTestsFromTestCase(Mixed))
        self.assertEqual((result.testsRun, len(result.skipped), len(result.failures)), (3, 8, 1))
        self.assertEqual(len(result.errors), 1)
        self.assertEqual(len(list(self.out.glob("*-result.json"))), 3)
        records = self.records()
        skipped = records[Mixed("test_skipped").id()]
        self.assertEqual(skipped["status"], "skipped")
        self.assertCountEqual(
            skipped["statusDetails"]["message"].splitlines(), ["first", "second", "final", "cleanup skip"],
        )
        failed = records[Mixed("test_failed").id()]
        self.assertEqual(failed["status"], "failed")
        self.assertIn("method failure", failed["statusDetails"]["message"])
        self.assertIn("unavailable", failed["statusDetails"]["message"])
        self.assertIn("cleanup skip", failed["statusDetails"]["message"])
        broken = records[Mixed("test_broken").id()]
        self.assertEqual(broken["status"], "broken")
        self.assertIn("subtest error", broken["statusDetails"]["trace"])
        for cause in ("before error", "subtest error", "after error"):
            self.assertIn(cause, broken["statusDetails"]["message"])

    def test_ordinary_results_keep_names_statuses_and_labels(self):
        class Ordinary(unittest.TestCase):
            def test_passed(self):
                """Existing caption.

                Longer description is not the caption.
                """

            def test_failed(self):
                self.fail("ordinary assertion")

            def test_broken(self):
                raise RuntimeError("ordinary error")

            @unittest.skip("ordinary skip")
            def test_skipped(self):
                pass

            @unittest.expectedFailure
            def test_expected(self):
                self.fail("expected")

            @unittest.expectedFailure
            def test_unexpected(self):
                pass

        prefix = f"{Ordinary.__module__}.{Ordinary.__qualname__}"
        self.runner.AllureResult.sizes = self.runner.Sizes([prefix + ".test_passed"])
        with mock.patch.object(self.runner.allure_results, "now_ms", side_effect=itertools.count(100)):
            result = unittest.TextTestRunner(
                stream=io.StringIO(), resultclass=self.runner.AllureResult,
            ).run(unittest.TestLoader().loadTestsFromTestCase(Ordinary))
        self.assertEqual(result.testsRun, 6)
        records = self.records()
        expected = {
            "test_passed": "passed", "test_failed": "failed", "test_broken": "broken",
            "test_skipped": "skipped", "test_expected": "passed", "test_unexpected": "failed",
        }
        self.assertEqual(set(records), {f"{prefix}.{name}" for name in expected})
        for method, status in expected.items():
            entry = records[f"{prefix}.{method}"]
            self.assertLess(entry["start"], entry["stop"])
            self.assertEqual(entry["status"], status)
            self.assertEqual(entry["name"], "Existing caption." if method == "test_passed" else method)
            self.assertEqual({label["name"]: label["value"] for label in entry["labels"]}, {
                "language": "python", "framework": "unittest", "parentSuite": "python",
                "suite": "tests/fixture", "subSuite": Ordinary.__qualname__, "profile": "queue",
                "size": "medium" if method == "test_passed" else "small",
                "host": "fixture-runner", "tag": "queue",
            })

    def test_subtest_failures_match_the_plan_and_do_not_stop_the_run(self):
        root = Path(self.directory.name) / "suite"
        root.mkdir()
        (root / "test_allure_subtests.py").write_text(
            "import unittest\n"
            "class Demo(unittest.TestCase):\n"
            "    def test_bad_value(self):\n"
            "        with self.subTest(case='alpha'):\n"
            "            self.assertEqual(1, 2)\n"
            "    def test_exception(self):\n"
            "        with self.subTest(case='beta'):\n"
            "            raise ValueError('boom')\n"
            "    def test_ok(self):\n"
            "        with self.subTest(case='gamma'):\n"
            "            self.assertTrue(True)\n",
            encoding="utf-8",
        )
        args = ["-s", str(root), "--results", str(self.out)]
        output = io.StringIO()
        with mock.patch.object(sys, "path", list(sys.path)), mock.patch.dict(sys.modules), \
                contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(output):
            self.assertEqual(self.runner.main([*args, "--plan-only"]), 0)
            self.assertEqual(self.runner.main(args), 1)
        self.assertIn("Ran 3 tests", output.getvalue())
        self.assertIn("failures=1, errors=1", output.getvalue())
        plan = json.loads((self.out / "plan.json").read_text(encoding="utf-8"))
        self.assertEqual(len(list(self.out.glob("*-result.json"))), 3)
        records = self.records()
        self.assertCountEqual(records, [case["id"] for case in plan])
        prefix = "test_allure_subtests.Demo."
        for method, status, case, reason in (
            ("test_bad_value", "failed", "alpha", "1 != 2"),
            ("test_exception", "broken", "beta", "ValueError: boom"),
        ):
            entry = records[prefix + method]
            self.assertEqual(entry["status"], status)
            self.assertEqual(entry["name"], method)
            self.assertIn({"name": "subSuite", "value": "Demo"}, entry["labels"])
            self.assertIn(case, entry["statusDetails"]["message"])
            self.assertIn(reason, entry["statusDetails"]["message"])
            self.assertIn("in " + method, entry["statusDetails"]["trace"])
        self.assertEqual(records[prefix + "test_ok"]["status"], "passed")

    def test_actions_reports_only_the_planned_method_and_outcome(self):
        class Demo(unittest.TestCase):
            def skipped(self):
                with self.subTest(case="private-skip"):
                    self.skipTest("private-reason")

            def test_skipped(self):
                self.skipped()

            def test_before(self):
                self.skipped()
                with self.subTest(case="private-comparison"):
                    self.fail("private-value")

            def test_after(self):
                with self.subTest(case="private-exception"):
                    raise ValueError("private-value")
                self.skipped()

            def test_mixed(self):
                self.addCleanup(self.skipped)
                with self.subTest(case="private-mixed"):
                    self.fail("private-value")
                raise ValueError("private-cleanup")

            def test_ok(self):
                with self.subTest(case="private-success"):
                    pass

        result_class = self.runner.AllureResult
        result_class.public_report = True
        for destination in (None, self.out):
            result_class.out = destination
            output = io.StringIO()
            result = unittest.TextTestRunner(stream=output, resultclass=result_class).run(
                unittest.defaultTestLoader.loadTestsFromTestCase(Demo)
            )
            self.assertFalse(result.wasSuccessful())
            self.assertEqual((result.testsRun, len(result.failures), len(result.errors)), (5, 2, 2))
            self.assertEqual(len(result.skipped), 4)
            self.assertNotIn("private-", output.getvalue())
            self.assertNotIn("Traceback", output.getvalue())
        records = self.records()
        self.assertEqual(len(list(self.out.glob("*-result.json"))), 5)
        for method, status in (
            ("test_skipped", "skipped"),
            ("test_before", "failed"), ("test_after", "broken"),
            ("test_mixed", "broken"), ("test_ok", "passed"),
        ):
            entry = records[f"{Demo.__module__}.{Demo.__qualname__}.{method}"]
            self.assertEqual(entry["status"], status)
            self.assertEqual(entry["statusDetails"], {})
        self.assertNotIn("private-", json.dumps(records))

    def test_multiple_problems_keep_one_result_and_all_causes_per_method(self):
        class Mixed(unittest.TestCase):
            failureException = RuntimeError

            def test_custom_failure(self):
                with self.subTest(case="custom"):
                    self.fail("custom failure")

            def test_multiple(self):
                with self.subTest(case="first"):
                    raise ValueError("first error")
                with self.subTest(case="second"):
                    self.fail("second failure")

            def cleanup(self):
                with self.subTest(case="cleanup"):
                    raise ValueError("cleanup error")

            def test_late_error(self):
                self.addCleanup(self.cleanup)
                self.fail("method failure")

            def test_skip_before_error(self):
                self.addCleanup(self.cleanup)
                self.skipTest("early skip")

            def test_skip_after_failure(self):
                with self.subTest(case="body"):
                    self.fail("body failure")
                self.skipTest("late skip")

        result = unittest.TextTestRunner(
            stream=io.StringIO(), resultclass=self.runner.AllureResult,
        ).run(unittest.TestLoader().loadTestsFromTestCase(Mixed))
        self.assertEqual((len(result.failures), len(result.errors), len(result.skipped)), (4, 3, 2))
        self.assertEqual(len(list(self.out.glob("*-result.json"))), 5)
        records = self.records()
        prefix = f"{Mixed.__module__}.{Mixed.__qualname__}."
        self.assertEqual(records[prefix + "test_custom_failure"]["status"], "failed")
        for method, status, causes, skip in (
            ("test_multiple", "broken", ("first error", "second failure"), None),
            ("test_late_error", "broken", ("method failure", "cleanup error"), None),
            ("test_skip_before_error", "broken", ("cleanup error",), "early skip"),
            ("test_skip_after_failure", "failed", ("body failure",), "late skip"),
        ):
            entry = records[prefix + method]
            self.assertEqual(entry["status"], status)
            if skip:
                self.assertIn(skip, entry["statusDetails"]["message"])
            for reason in causes:
                self.assertIn(reason, entry["statusDetails"]["message"])
                self.assertIn(reason, entry["statusDetails"]["trace"])

    def test_main_returns_nonzero_and_records_later_module_after_setup_error(self):
        root = Path(self.directory.name) / "suite"
        root.mkdir()
        (root / "test_allure_init_failure.py").write_text(
            "import unittest\n"
            "class Broken(unittest.TestCase):\n"
            "    @classmethod\n"
            "    def setUpClass(cls):\n"
            "        raise RuntimeError('original initialization traceback')\n"
            "    def test_never_runs(self):\n"
            "        self.fail('setup did not run')\n",
            encoding="utf-8",
        )
        (root / "test_allure_z_following.py").write_text(
            "import unittest\n"
            "class Later(unittest.TestCase):\n"
            "    def test_runs(self):\n"
            "        pass\n",
            encoding="utf-8",
        )
        output = io.StringIO()
        with mock.patch.object(sys, "path", list(sys.path)), mock.patch.dict(sys.modules), \
                mock.patch.object(unittest, "defaultTestLoader", unittest.TestLoader()), \
                contextlib.redirect_stderr(output):
            code = self.runner.main(["-s", str(root), "--results", str(self.out)])
        self.assertEqual(code, 1)
        self.assertIn("RuntimeError: original initialization traceback", output.getvalue())
        records = self.records()
        self.assertEqual(records["setUpClass (test_allure_init_failure.Broken)"]["status"], "broken")
        self.assertEqual(records["test_allure_z_following.Later.test_runs"]["status"], "passed")
        self.assertEqual(len(records), 2)


if __name__ == "__main__":
    unittest.main()
