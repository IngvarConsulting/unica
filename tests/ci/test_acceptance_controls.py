"""Counterexamples to accepting a correct class with incorrect contents."""
from copy import deepcopy
import hashlib
import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

from tests.ci.acceptance_controls import (
    FORM_AT, FORM_FILE, KNOWN_GAP, MODULE_FILE, capture_values, corpus_storage,
    content_mismatches, load_corpus, matches_step, substitute_capture, tool_result,
    validate_controls,
)
from tests.ci.symlink_fixture import symlink_or_skip


class AwaitTaskControlTests(unittest.TestCase):
    def test_only_explicit_terminal_apply_steps_can_await_a_task(self):
        step = {"tool": "unica.apply", "args": {}, "expect": ["ok"], "awaitTask": True}
        validate_controls(step)
        validate_controls({**step, "expect": ["provider"]})
        for change in [{"expect": ["ok", "provider"]}, {"expect": ["task"]},
                       {"awaitTask": 1}, {"awaitTask": "true"},
                       {"tool": "unica.view"}, {"expect": ["ok", "task"]}]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                validate_controls({**step, **change})


class ContentAssertionTests(unittest.TestCase):
    def test_source_text_answer_is_read_only_from_a_successful_envelope(self):
        def answer(first, is_error=False):
            return {"result": {"isError": is_error, "content": [
                {"type": "text", "text": first}, {"type": "text", "text": "Процедура А()\r\n"}]}}

        self.assertEqual(tool_result(answer('{"ok": true, "summary": "s"}')),
                         {"ok": True, "summary": "s", "sourceText": "Процедура А()\r\n"})
        self.assertIsNone(tool_result(answer("not json")))
        self.assertIsNone(tool_result(answer('{"ok": true}', is_error=True)))
        self.assertIsNone(tool_result(answer('{"ok": false}')))
        self.assertEqual(tool_result({"result": {"structuredContent": {"ok": False}}}), {"ok": False})

    def test_successful_class_with_wrong_comment_fails(self):
        step = {"assertions": [{"pointer": "/data/props/Comment", "eq": "published"}]}
        result = {"ok": True, "data": {"props": {"Comment": "unchanged"}}}
        self.assertTrue(content_mismatches(step, result, "ok", ""),
                        "ok:true alone must not accept an unpublished comment")

    def check(self, assertion, data):
        return content_mismatches({"assertions": [assertion]}, {"ok": True, "data": data}, "ok", "")

    def test_pointer_escapes_arrays_and_root(self):
        for assertion in [{"pointer": "/data/a~1b/~0/0", "eq": "value"},
                          {"pointer": "", "eq": {"ok": True, "data": {"a/b": {"~": ["value"]}}}}]:
            self.assertEqual(self.check(assertion, {"a/b": {"~": ["value"]}}), [])

    def test_missing_is_not_null_and_not_an_inequality_success(self):
        for assertion in [{"pointer": "/data/missing", "eq": None},
                          {"pointer": "/data/missing", "notEq": "something"},
                          {"pointer": "/data/missing/child", "absent": True},
                          {"pointer": "/data/value", "absent": True}]:
            with self.subTest(assertion=assertion):
                self.assertTrue(self.check(assertion, {"value": None}))
        self.assertEqual(self.check({"pointer": "/data/missing", "absent": True}, {}), [])
        self.assertEqual(self.check({"pointer": "/data/value", "eq": None}, {"value": None}), [])

    def test_json_types_are_preserved_in_nested_equality_and_contains(self):
        for actual, expected in [(True, 1), ([True], [1]), ({"x": True}, {"x": 1})]:
            self.assertTrue(self.check({"pointer": "/data/value", "eq": expected}, {"value": actual}))
            self.assertTrue(self.check({"pointer": "/data/value", "contains": expected}, {"value": [actual]}))
        self.assertEqual(self.check({"pointer": "/data/value", "eq": 1.0}, {"value": 1}), [])

    def test_none_matches_refuses_any_element_with_all_named_fields(self):
        pattern = {"code": "E", "focus": {"range": {"startLine": 18}}}
        hit = {"code": "E", "focus": {"kind": "r", "range": {"startLine": 18, "endLine": 18}}}
        miss = {"code": "E", "focus": {"kind": "r", "range": {"startLine": 8, "endLine": 8}}}
        self.assertEqual(self.check({"pointer": "/data/value", "noneMatches": pattern}, {"value": [miss]}), [])
        self.assertEqual(self.check({"pointer": "/data/value", "noneMatches": pattern}, {"value": []}), [])
        self.assertTrue(self.check({"pointer": "/data/value", "noneMatches": pattern}, {"value": [miss, hit]}))
        self.assertEqual(self.check({"pointer": "/data/value", "noneMatches": {"code": True}}, {"value": [{"code": 1}]}), [])
        self.assertTrue(self.check({"pointer": "/data/value", "noneMatches": pattern}, {"value": "E"}))
        self.assertTrue(self.check({"pointer": "/data/missing", "noneMatches": pattern}, {"value": []}))
        with self.assertRaises(ValueError):
            validate_controls({"tool": "unica.check", "args": {}, "expect": ["ok"],
                               "assertions": [{"pointer": "/data/value", "noneMatches": "E"}]})

    def test_contains_is_substring_or_exact_array_element(self):
        self.assertEqual(self.check({"pointer": "/data/value", "contains": "слово"}, {"value": "два слова и слово"}), [])
        self.assertEqual(self.check({"pointer": "/data/value", "contains": {"at": "main:X"}}, {"value": [{"at": "main:X"}]}), [])
        self.assertTrue(self.check({"pointer": "/data/value", "contains": {"at": "main:X"}}, {"value": [{"at": "main:X", "extra": 1}]}))
        self.assertTrue(self.check({"pointer": "/data/value", "contains": {"x": 1}}, {"value": {"x": 1}}))

    def test_same_items_ignores_order_but_counts_each_element(self):
        assertion = {"pointer": "/data/value", "sameItems": ["a", "b", "a"]}
        self.assertEqual(self.check(assertion, {"value": ["b", "a", "a"]}), [])
        for actual in (["a", "b"], ["a", "b", "b"], ["a", "b", "a", "c"], "aba", None):
            with self.subTest(actual=actual):
                self.assertTrue(self.check(assertion, {"value": actual}))

    def test_controls_reject_invalid_pointer_operator_and_extra_fields(self):
        for assertion in [{"pointer": "data/x", "eq": 1}, {"pointer": "/~2", "eq": 1},
                          {"pointer": "/x", "eq": 1, "notEq": 2}, {"pointer": "/x", "absent": False},
                          {"pointer": "/x", "eq": 1, "script": "anything"}]:
            with self.subTest(assertion=assertion), self.assertRaises(ValueError):
                validate_controls({"assertions": [assertion]})
        self.assertTrue(self.check({"pointer": "/data/array/01", "eq": 1}, {"array": [0, 1]}))
        with self.assertRaises(ValueError):
            validate_controls({"assertion": [{"pointer": "/data/value", "eq": 1}]})

    def test_exact_refusal_status_validators_and_diagnostic_remain_checked(self):
        self.assertTrue(content_mismatches({"refusal": "bad_value: exact"}, {}, "refused", "bad_value: different"))
        for field, expected in [("status", "passed"), ("validators", ["meta"]), ("diagnostic", "expected")]:
            self.assertTrue(content_mismatches({field: expected}, {"data": {}}, "ok", ""))


class FileFixtureTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.workspace = Path(self.temporary.name)


class FileAndCaptureTests(FileFixtureTests):
    def test_template_presence_tracks_creation_and_requires_boolean(self):
        assertion = {"kind": "exists", "path": "new/Template.xml", "eq": False}
        validate_controls({"fileAssertions": [assertion]})
        self.assertEqual(self.check_file(assertion), [])
        template = self.workspace / assertion["path"]
        template.parent.mkdir()
        template.write_text("<document/>")
        self.assertTrue(self.check_file(assertion), "publication must invalidate the missing-file observation")
        self.assertEqual(self.check_file({**assertion, "eq": True}), [])
        for expected in (0, 1, "false"):
            with self.subTest(expected=expected), self.assertRaises(ValueError):
                validate_controls({"fileAssertions": [{**assertion, "eq": expected}]})

    def test_new_template_presence_distinguishes_missing_file_created_file_and_symlink(self):
        """Ссылка без цели не подтверждает ни отсутствие, ни наличие шаблона."""
        path = "new/Template.xml"
        template = self.workspace / path
        template.parent.mkdir()
        symlink_or_skip(template, self.workspace / "missing-target")
        for expected in (False, True):
            with self.subTest(expected=expected):
                failures = self.check_file({"kind": "exists", "path": path, "eq": expected})
                self.assertIn("symlink", " ".join(failures))

    def test_typed_file_inequality_rejects_incompatible_operands_after_capture(self):
        (self.workspace / "module.bsl").write_bytes(b"same bytes")
        context = {"captures": {"address": "main:Module.Body"}}
        sha = {"path": "module.bsl", "kind": "sha256", "notEq": "$capture.address"}
        validate_controls({"fileAssertions": [sha]}, {"address"})
        self.assertTrue(self.check_file(sha, context))
        (self.workspace / "data.xml").write_text("<r><x>actual</x></r>")
        xml = {"path": "data.xml", "kind": "xml", "select": ".//x", "notEq": "actual"}
        with self.assertRaises(ValueError):
            validate_controls({"fileAssertions": [xml]})
        self.assertTrue(self.check_file(xml))
        for op, value in [("eq", [1]), ("contains", ["actual"])]:
            assertion = {"path": "data.xml", "kind": "xml", "select": ".//x", op: value}
            with self.subTest(op=op), self.assertRaises(ValueError):
                validate_controls({"fileAssertions": [assertion]})

    def test_duplicate_capture_keys_and_non_json_numbers_are_rejected(self):
        path = self.workspace / "corpus.json"
        for text in ['{"captures":{"hit":{"pointer":"/a"},"hit":{"pointer":"/b"}}}',
                     '{"eq":NaN}', '{"eq":1e400}', '{"eq":-1e400}']:
            path.write_text(text)
            with self.subTest(text=text), self.assertRaises(ValueError):
                load_corpus(path)
    def check_file(self, assertion, context=None):
        return content_mismatches({"fileAssertions": [assertion]}, {"ok": True}, "ok", "", self.workspace, context)

    def test_hash_before_preview_detects_a_single_changed_byte(self):
        source = self.workspace / "module.bsl"
        source.write_bytes(b"original\r\n")
        context = {"captures": capture_values({"captures": {"before": {"file": "module.bsl", "kind": "sha256"}}}, {}, self.workspace, {})}
        assertion = {"path": "module.bsl", "kind": "sha256", "eq": "$capture.before"}
        self.assertEqual(self.check_file(assertion, context), [])
        source.write_bytes(b"modified\r\n")
        self.assertTrue(self.check_file(assertion, context))

    def test_xml_capture_compares_selected_text_across_publication(self):
        source = self.workspace / "before.xml"
        source.write_text('<r xmlns="urn:test"><id>original</id></r>')
        selector = "./{urn:test}id"
        descriptor = {"file": "before.xml", "kind": "xml", "select": selector}
        step = {"captures": {"typeId": descriptor}}
        validate_controls(step)
        context = {"captures": capture_values(step, {}, self.workspace, {})}

        destination = self.workspace / "after.xml"
        destination.write_text('<r xmlns="urn:test"><id>original</id></r>')
        assertion = {"path": "after.xml", "kind": "xml", "select": selector, "eq": "$capture.typeId"}
        self.assertEqual(self.check_file(assertion, context), [])
        destination.write_text('<r xmlns="urn:test"><id>changed</id></r>')
        self.assertTrue(self.check_file(assertion, context))

        for invalid in [{**descriptor, "file": "../outside.xml"}, {**descriptor, "select": ".//["}]:
            with self.subTest(descriptor=invalid), self.assertRaises(ValueError):
                validate_controls({"captures": {"typeId": invalid}})
        source.write_text('<r xmlns="urn:test"/>')
        with self.assertRaisesRegex(ValueError, "points at missing data"):
            capture_values(step, {}, self.workspace, {})
        source.unlink()
        with self.assertRaises(FileNotFoundError):
            capture_values(step, {}, self.workspace, {})

    def test_xml_preserves_order_duplicates_and_whitespace(self):
        (self.workspace / "data.xml").write_text('<r xmlns="urn:test"><x> first </x><x>second</x><x>second</x></r>')
        assertion = {"path": "data.xml", "kind": "xml", "select": ".//{urn:test}x", "eq": [" first ", "second", "second"]}
        self.assertEqual(self.check_file(assertion), [])
        for value in [["first", "second", "second"], [" first ", "second"], ["second", " first ", "second"]]:
            self.assertTrue(self.check_file({**assertion, "eq": value}))

    def test_xml_tags_observe_element_order_across_kinds(self):
        (self.workspace / "data.xml").write_text('<r xmlns="urn:test"><a>x</a><b>x</b><a>y</a></r>')
        assertion = {"path": "data.xml", "kind": "xmlTags", "select": "./*", "eq": ["a", "b", "a"]}
        self.assertEqual(self.check_file(assertion), [])
        for value in [["a", "a", "b"], ["x", "x", "y"], ["a", "b"]]:
            self.assertTrue(self.check_file({**assertion, "eq": value}))
        for invalid in [{**assertion, "eq": "a"}, {"path": "data.xml", "kind": "xmlTags", "select": "./*", "contains": "a"}]:
            with self.subTest(assertion=invalid), self.assertRaises(ValueError):
                validate_controls({"fileAssertions": [invalid]})

    def test_file_controls_refuse_missing_and_nonportable_paths(self):
        assertion = {"kind": "sha256", "eq": hashlib.sha256(b"data").hexdigest()}
        (self.workspace / "real").write_bytes(b"data")
        self.assertEqual(self.check_file({**assertion, "path": "real"}), [])
        self.assertTrue(self.check_file({**assertion, "path": "missing"}))
        for path in ["../outside", "/absolute", "C:/outside"]:
            with self.subTest(path=path):
                invalid = {**assertion, "path": path}
                with self.assertRaises(ValueError):
                    validate_controls({"fileAssertions": [invalid]})
                self.assertIn("file path", " ".join(self.check_file(invalid)))

    def test_file_controls_refuse_missing_paths_traversal_and_symlinks(self):
        """Совпадение хеша не разрешает читать файл по ссылке."""
        real = self.workspace / "real"
        real.write_bytes(b"data")
        symlink_or_skip(self.workspace / "link", real)
        failures = self.check_file({"path": "link", "kind": "sha256", "eq": hashlib.sha256(b"data").hexdigest()})
        self.assertIn("symlink", " ".join(failures))

    def test_xml_rejects_malformed_documents_selectors_and_entities(self):
        assertion = {"path": "data.xml", "kind": "xml", "select": ".//x", "eq": []}
        for raw in [b"<r>", b'<!DOCTYPE r [<!ENTITY x "expanded">]><r>&x;</r>',
                    '<!DOCTYPE r [<!ENTITY x "expanded">]><r>&x;</r>'.encode("utf-16")]:
            (self.workspace / "data.xml").write_bytes(raw)
            self.assertTrue(self.check_file(assertion))
        with self.assertRaises(ValueError):
            validate_controls({"fileAssertions": [{**assertion, "select": ".//["}]})

    def test_capture_extracts_address_and_missing_or_overwrite_fails(self):
        step = {"captures": {"hitAt": {"pointer": "/data/items/0/at"}}}
        context = {"captures": capture_values(step, {"data": {"items": [{"at": "main:Module.Body"}]}}, self.workspace, {})}
        self.assertEqual(substitute_capture({"at": "$capture.hitAt"}, context), {"at": "main:Module.Body"})
        with self.assertRaises(ValueError):
            capture_values(step, {"data": {"items": [{}]}}, self.workspace, {})
        with self.assertRaises(ValueError):
            capture_values(step, {}, self.workspace, context)
        self.assertEqual(context["captures"], {"hitAt": "main:Module.Body"})
        with self.assertRaises(ValueError):
            substitute_capture("$capture.unset", context)

    def test_capture_schema_rejects_future_reserved_duplicate_and_mixed_sources(self):
        for step in [{"args": {"at": "$capture.future"}},
                     {"captures": {"rev": {"pointer": "/rev"}}},
                     {"captures": {"old": {"pointer": "/data"}}},
                     {"captures": {"value": {"pointer": "/data", "file": "x", "kind": "sha256"}}}]:
            with self.subTest(step=step), self.assertRaises(ValueError):
                validate_controls(step, {"old"})


class KnownGapTests(FileFixtureTests):
    def step(self):
        return {"tool": "unica.check", "args": {"at": FORM_AT}, "expect": ["gap"],
                "gap": "#791: событие имеет три параметра вместо пяти", "status": "passed", "validators": ["form"],
                "knownGap": {"name": KNOWN_GAP, "observedClass": "ok", "issue": 791}}

    def witness(self, correct=False):
        form = self.workspace / FORM_FILE
        form.parent.mkdir(parents=True)
        form.write_text('<Form xmlns="http://v8.1c.ru/8.3/xcf/logform"><InputField name="ПолеНаименование"><Events><Event name="ChoiceProcessing">ПолеНаименованиеОбработкаВыбора</Event></Events></InputField></Form>')
        module = self.workspace / MODULE_FILE
        module.parent.mkdir()
        params = "Элемент, ВыбранноеЗначение, СтандартнаяОбработка"
        if correct:
            params = "Элемент, ВыбранноеЗначение, ДополнительныеДанные, ВыборДобавлением, СтандартнаяОбработка"
        module.write_text(f"&НаКлиенте\nПроцедура ПолеНаименованиеОбработкаВыбора({params})\nКонецПроцедуры\n")

    def test_only_the_witnessed_incorrect_verdict_matches(self):
        self.witness()
        step = self.step()
        validate_controls(step)
        result = {"ok": True, "data": {"status": "passed", "validators": ["form"]}}
        self.assertTrue(matches_step(step, "ok"))
        self.assertEqual(content_mismatches(step, result, "ok", "", self.workspace), [])
        for change in [{"ok": "false"}, {"data": {"status": "failed", "validators": ["form"]}},
                       {"data": {"status": "passed", "validators": ["meta"]}}]:
            self.assertTrue(content_mismatches(step, {**result, **change}, "ok", "", self.workspace))
        self.assertFalse(matches_step(step, "failed"))
        self.assertFalse(matches_step(step, "provider"))

    def test_healthy_or_missing_fixture_cannot_be_a_known_gap(self):
        result = {"ok": True, "data": {"status": "passed", "validators": ["form"]}}
        self.assertTrue(content_mismatches(self.step(), result, "ok", "", self.workspace))
        self.witness(correct=True)
        self.assertTrue(content_mismatches(self.step(), result, "ok", "", self.workspace))

    def test_unregistered_issue_target_or_observation_is_rejected(self):
        for key, value in [("issue", 790), ("issue", 791.0), ("name", "any-ok"), ("observedClass", "provider")]:
            step = self.step()
            step["knownGap"][key] = value
            with self.subTest(key=key, value=value), self.assertRaises(ValueError):
                validate_controls(step)
        step = self.step()
        step["args"] = {"at": "main:Catalog.Другой.Form.Форма"}
        with self.assertRaises(ValueError):
            validate_controls(step)


class JourneyReviewTests(unittest.TestCase):
    """The fast PR suite must check the same corpus as the queue, without a product."""
    @classmethod
    def setUpClass(cls):
        cls.storage = corpus_storage()
        cls.corpus = cls.storage.load()
        cls.cases = {s["id"]: s for s in cls.corpus["scenarios"]}

    def test_manifest_and_every_chain_are_checked_before_product_execution(self):
        self.assertEqual(self.storage.manifest_problems(self.corpus, self.storage.read_manifest()), [])
        for case in self.cases.values():
            declared = set()
            wire = case["wire"]
            self.assertTrue(wire, case["id"])
            for step in wire:
                validate_controls(step, declared)
            if case.get("profile", "source") == "source" and all(step["expect"] == ["ok"] for step in wire):
                self.assertTrue(any(step.get("assertions") or step.get("fileAssertions") or
                                    (step["tool"] == "unica.check" and step.get("status"))
                                    for step in wire), f"{case['id']}: no check beyond the response class")

    def test_public_example_cannot_be_a_wire_instruction(self):
        for field, value in (("request", "Вызови unica.view с $capture.owner"),
                             ("outcome", "Получен /data/props/Comment"),
                             ("request", "mxl.set на макете отказывает без записи"),
                             ("outcome", "Вернулся executionToken")):
            case = deepcopy(self.cases["S433"])
            case["journey"][field] = value
            with self.subTest(field=field, value=value), self.assertRaises(self.storage.CorpusError):
                self.storage.validate_journey(case)

    def test_client_cannot_use_an_address_from_setup_or_a_file(self):
        for source in ("setup", "file"):
            case = deepcopy(self.cases["S001"])
            case["journey"]["client"] = "designer"
            discovery, result = case["wire"]
            navigate = {"tool": "unica.view", "args": {"at": "$capture.owner"}, "expect": ["ok"],
                        "captures": {"external": {"file": "src/a.xml", "kind": "sha256"}}}
            result["args"]["at"] = "$capture.external"
            if source == "setup":
                setup = {"tool": "unica.view", "args": {}, "expect": ["ok"],
                         "captures": {"external": {"pointer": "/data/at"}}}
                del navigate["captures"]
                case["wire"] = [setup, discovery, navigate, result]
                case["journey"].update(first=2, last=4)
            else:
                case["wire"] = [discovery, navigate, result]
                case["journey"]["last"] = 3
            with self.subTest(source=source), self.assertRaises(self.storage.CorpusError):
                self.storage.validate_journey(case)

    def test_navigation_and_a_type_alone_do_not_answer_a_question(self):
        case = deepcopy(self.cases["S001"])
        case["wire"][-1]["assertions"] = [{"pointer": "/data/kind", "eq": "Catalog"}]
        with self.assertRaises(self.storage.CorpusError):
            self.storage.validate_journey(case)

    def test_a_write_needs_a_real_result_after_execution(self):
        for broken in ("second-preview", "type-only", "no-address", "execution-only",
                       "empty-contains", "stale-token"):
            case = deepcopy(self.cases["S038"])
            steps = case["wire"]
            if broken == "second-preview":
                steps.insert(-2, steps[-3])
                case["journey"]["last"] += 1
            elif broken == "empty-contains":
                steps[-1]["assertions"] = [{"pointer": "/data/props/Comment", "contains": ""}]
            elif broken == "stale-token":
                steps.insert(1, {"tool": "unica.diff", "args": {"executionToken": "$executionToken"},
                                 "expect": ["ok"]})
                case["journey"]["last"] += 1
            elif broken == "type-only":
                steps[-1]["assertions"] = [{"pointer": "/data/kind", "eq": "Catalog"}]
            elif broken == "no-address":
                steps[-1]["args"]["at"] = "main:Catalog.Валюты"
            else:
                case["journey"]["last"] -= 1
            with self.subTest(broken=broken), self.assertRaises(self.storage.CorpusError):
                self.storage.validate_journey(case)


class GapPresentationTests(unittest.TestCase):
    def test_catalog_distinguishes_preview_refusal_and_execution(self):
        path = Path(__file__).resolve().parents[2] / "scripts/ci/scenario-status.py"
        spec = importlib.util.spec_from_file_location("status", path)
        status = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(status)
        plan = {"tool": "unica.apply", "args": {"ops": []}, "expect": ["ok"]}
        execute = {**plan, "args": {"executionToken": "$executionToken"}}
        self.assertEqual(status.scenario_mode({"wire": [plan]}), "plan")
        self.assertEqual(status.scenario_mode({"wire": [plan, execute]}), "write")
        self.assertEqual(status.scenario_mode({"wire": [plan, {**execute, "expect": ["refused"]}]}), "reject")
        mixed = {"wire": [{"tool": "unica.view", "expect": ["ok"]}] * 2 +
                          [{**plan, "expect": ["refused"]}], "journey": {"last": 2}}
        self.assertEqual(status.scenario_mode(mixed), "read")
        cases = json.loads(status.build(status.load_corpus())["scenarios_json"])
        for case in cases:
            if case["journey"]:
                self.assertEqual(case["kind"], case["journey"]["client"])
                self.assertEqual(case["task"], case["journey"]["request"])
            elif case["profile"] == "agent-evaluation":
                self.assertEqual(case["kind"], "smoke")

    def test_site_and_registry_preserve_gap_evidence_and_count_steps(self):
        root = Path(__file__).resolve().parents[2]
        modules = []
        for name in ["scenario-status", "render-acceptance-registry"]:
            spec = importlib.util.spec_from_file_location(name, root / "scripts/ci" / f"{name}.py")
            module = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(module)
            modules.append(module)
        status, registry = modules
        known = {"tool": "unica.check", "args": {"at": FORM_AT}, "expect": ["gap"],
                 "gap": "known incorrect verdict", "status": "passed", "validators": ["form"],
                 "knownGap": {"name": KNOWN_GAP, "observedClass": "ok", "issue": 791}}
        corpus = {"scenarios": [{"id": "S001", "area": "Forms", "task": "Witness the defect", "wire": [known, {"tool": "unica.view", "args": {}, "expect": ["gap"], "gap": "other defect"}]}]}
        view = status.build(corpus)
        detailed = json.loads(view["scenarios_json"])
        self.assertEqual(detailed[0]["wire"][0]["knownGap"], known["knownGap"])
        self.assertEqual(detailed[0]["wire"][0]["gap"], known["gap"])
        self.assertEqual(view["gap_steps_total"], "2")
        self.assertEqual(view["gap_scenarios_total"], "1")
        rendered = registry.render(corpus, [], set(), [])
        self.assertIn("known incorrect verdict", rendered)
        self.assertIn("(#791)", rendered)
        self.assertIn("**2** в **1 сценариях**", rendered)


if __name__ == "__main__":
    unittest.main()
