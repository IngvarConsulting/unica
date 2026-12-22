"""The generated ledger must describe the canonical v0.13 surface that ships."""

from __future__ import annotations

from scripts.ci.prepared_binary import binary_path, ensure_binary
from scripts.ci.temp_tree import temp_tree

import collections
import importlib.util
import json
import re
import subprocess
import sys
import unittest
from pathlib import Path

# Размер тестов модуля (scripts/ci/python_sizes.py).
# Реестр поверхности инструментов: продукт через `ensure_binary`.
MEDIUM = ("ToolSurfaceLedgerTests",)
# Очередь исполняет при выборе тестов: снимок контракта.
QUEUE_KEEPS_MEDIUM = ("ToolSurfaceLedgerTests",)

REPO_ROOT = Path(__file__).resolve().parents[2]
GENERATOR = REPO_ROOT / "scripts/ci/generate-tool-surface.py"
LEDGER = REPO_ROOT / "docs/tool-surface.md"
REVIEW = REPO_ROOT / "tests/fixtures/v013/tool-surface-review.json"
BINARY = binary_path(REPO_ROOT)

NATIVE_V13 = [
    "unica.view",
    "unica.apply",
    "unica.resolve",
    "unica.search",
    "unica.check",
    "unica.diff",
    "unica.run",
    "unica.docs",
    "unica.dependencies.install",
]
TASK_COMPATIBILITY = ["unica.task.get", "unica.task.result", "unica.task.cancel"]
BOOTSTRAP_VERIFICATION = REPO_ROOT / "crates/unica-bootstrap/src/verification.rs"
LEDGER_TOOL_HEADING = re.compile(r"^### `(unica\.[a-z0-9.]+)`$", re.M)


def load_generator():
    spec = importlib.util.spec_from_file_location("unica_tool_surface", GENERATOR)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def resolve_schema_base(root, schema):
    """Resolve root-local definitions and the shared base of an allOf profile."""
    resolution_limit = len(root.get("$defs", {})) + 2
    for _ in range(resolution_limit):
        reference = schema.get("$ref")
        if reference is not None:
            assert reference.startswith("#/$defs/")
            schema = root["$defs"][reference.removeprefix("#/$defs/")]
            continue
        all_of = schema.get("allOf")
        if all_of:
            schema = all_of[0]
            continue
        return schema
    raise AssertionError(
        f"schema base resolution exceeded {resolution_limit} local steps"
    )


def schema_property_names(schema):
    """Yield each property name and the schema object that declares it."""
    if not isinstance(schema, dict):
        return
    for name, child in schema.get("properties", {}).items():
        yield schema, name
        yield from schema_property_names(child)
    for keyword in ("$defs", "definitions", "patternProperties", "dependentSchemas"):
        for child in schema.get(keyword, {}).values():
            yield from schema_property_names(child)
    for keyword in ("allOf", "anyOf", "oneOf", "prefixItems"):
        for child in schema.get(keyword, []):
            yield from schema_property_names(child)
    for keyword in ("additionalProperties", "items", "contains", "not", "if", "then", "else",
                    "unevaluatedProperties", "unevaluatedItems", "propertyNames"):
        yield from schema_property_names(schema.get(keyword))


class ToolSurfaceLedgerTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        ensure_binary(REPO_ROOT)
        cls.module = load_generator()
        cls.tools = cls.module.read_registry(BINARY)
        cls.review = json.loads(REVIEW.read_text(encoding="utf-8"))

    def test_plugin_examples_pass_only_published_arguments(self) -> None:
        # A skill example is copied by the agent as is: an argument the
        # schema does not publish is refused as unknown (`cwd`).
        # The server checks top-level `properties` only (`validate_hidden_v13_request`).
        published = {tool["name"]: set(tool["inputSchema"].get("properties", {})) for tool in self.tools}
        examples = 0
        for path in sorted((REPO_ROOT / "plugins/unica").rglob("*.md")):
            text = path.read_text(encoding="utf-8")
            for block in re.findall(r"```jsonc?\n(.*?)\n```", text, flags=re.S):
                if '"tools/call"' not in block:
                    continue
                call = json.loads(re.sub(r"^\s*//.*$", "", block, flags=re.M))
                name, arguments = call["params"]["name"], call["params"].get("arguments", {})
                with self.subTest(path=str(path.relative_to(REPO_ROOT)), tool=name, arguments=sorted(arguments)):
                    self.assertIn(name, published)
                    self.assertLessEqual(set(arguments), published[name])
                examples += 1
        self.assertGreater(examples, 0)

    def test_a_branch_only_argument_is_not_published_as_freely_optional(self) -> None:
        schema = {
            "type": "object",
            "properties": {
                "SubsystemPath": {"type": "string"},
                "sourceSet": {"type": "string"},
                "metadataPath": {"type": "string"},
                "cwd": {"type": "string"},
            },
            "required": [],
            "oneOf": [
                {"required": ["sourceSet"], "not": {"required": ["SubsystemPath"]}},
                {
                    "required": ["SubsystemPath"],
                    "not": {
                        "anyOf": [
                            {"required": ["sourceSet"]},
                            {"required": ["metadataPath"]},
                        ]
                    },
                },
            ],
        }
        rendered = "\n".join(self.module.render_arguments({"inputSchema": schema}))

        def row(argument: str) -> str:
            return next(
                line
                for line in rendered.splitlines()
                if line.startswith(f"| `{argument}`")
            )

        self.assertIn(" только в ветви |", row("metadataPath"))
        self.assertIn(" по ветви |", row("sourceSet"))
        self.assertIn(" по ветви |", row("SubsystemPath"))
        self.assertIn(" нет |", row("cwd"))

    def test_nullable_argument_types_render_as_alternatives(self) -> None:
        # The live surface publishes one type per argument; the
        # renderer still names a type array honestly if one ever appears.
        schema = {
            "type": "object",
            "properties": {"cursor": {"type": ["string", "null"]}},
            "required": [],
        }
        rendered = "\n".join(self.module.render_arguments({"inputSchema": schema}))
        self.assertIn("| `cursor` | string or null | нет |", rendered)

    def test_apply_ledger_keeps_both_closed_call_forms_branch_required(self) -> None:
        apply = next(tool for tool in self.tools if tool["name"] == "unica.apply")
        rendered = "\n".join(self.module.render_arguments(apply))
        for name, kind in [("at", "string"), ("ops", "array"), ("executionToken", "string")]:
            self.assertIn(f"| `{name}` | {kind} | по ветви |", rendered)

    def test_discriminated_object_branches_render_their_argument_union(self) -> None:
        schema = {
            "type": "object",
            "additionalProperties": False,
            "properties": {
                "action": {"type": "string"},
                "sourceSet": {"type": "string"},
                "timeoutSeconds": {"type": "integer"},
                "metadataPath": {"type": "string"},
            },
            "required": [],
            "oneOf": [
                {
                    "type": "object",
                    "additionalProperties": False,
                    "properties": {
                        "action": {"type": "string", "const": "analyze"},
                        "sourceSet": {"type": "string"},
                        "timeoutSeconds": {"type": "integer"},
                    },
                    "required": ["action", "sourceSet"],
                },
                {
                    "type": "object",
                    "additionalProperties": False,
                    "properties": {
                        "action": {"type": "string", "const": "findings"},
                        "sourceSet": {"type": "string"},
                        "metadataPath": {"type": "string"},
                    },
                    "required": ["action", "sourceSet", "metadataPath"],
                },
            ],
        }
        rendered = "\n".join(self.module.render_arguments({"inputSchema": schema}))
        self.assertIn("| `action` | string | да |", rendered)
        self.assertIn("| `sourceSet` | string | да |", rendered)
        self.assertIn("| `metadataPath` | string | по ветви |", rendered)
        self.assertIn("| `timeoutSeconds` | integer | только в ветви |", rendered)

    def test_schema_base_resolution_is_bounded(self) -> None:
        root = {"$defs": {"cycle": {"$ref": "#/$defs/cycle"}}}
        with self.assertRaisesRegex(AssertionError, "resolution exceeded"):
            resolve_schema_base(root, root["$defs"]["cycle"])

    def test_published_patterns_stay_inside_the_ecmascript_dialect(self) -> None:
        offenders = []

        def walk(node: object, path: str) -> None:
            if isinstance(node, dict):
                for key, value in node.items():
                    if key == "pattern" and isinstance(value, str) and "\\p{" in value:
                        offenders.append(f"{path}: {value}")
                    walk(value, f"{path}.{key}")
            elif isinstance(node, list):
                for index, value in enumerate(node):
                    walk(value, f"{path}[{index}]")

        for tool in self.tools:
            walk(tool.get("inputSchema"), f"{tool['name']}.inputSchema")
            walk(tool.get("outputSchema"), f"{tool['name']}.outputSchema")
        self.assertEqual(offenders, [])

    def test_registry_is_exactly_the_v13_compatibility_surface(self) -> None:
        names = [tool["name"] for tool in self.tools]
        self.assertEqual(names, NATIVE_V13 + TASK_COMPATIBILITY)
        self.assertEqual(len(names), len(set(names)), "duplicate public tool definition")
        self.assertFalse(
            set(names)
            & {
                "unica.project.status",
                "unica.standards.search",
                "unica.standards.explain",
            }
        )

    def test_canonical_subject_schemas_have_only_logical_inputs(self) -> None:
        """rule: CTR.WIRE.PROVIDER-INDEPENDENT-SURFACE"""
        tools = {tool["name"]: tool for tool in self.tools}
        expected_properties = {
            "unica.view": {"at", "limit", "cursor", "offset", "from", "drafts", "edit"},
            "unica.apply": {"at", "ops", "executionToken"},
            # Единственный инструмент, которому путь на входе разрешён:
            # аварийный мост затем и заведён, чтобы путь не просачивался
            # в частые ответы. `paths` — пакет тех же путей со строками.
            "unica.resolve": {"at", "path", "paths"},
            # `corpus` выбирает свод — текст модулей или имена метаданных, —
            # а `kind` сужает поиск по именам до одного вида узла. Оба входа
            # логические: ни один не называет файл.
            "unica.search": {"at", "query", "corpus", "match", "kind", "role", "scope", "regex", "ignoreCase", "limit", "cursor"},
            "unica.check": {"at", "limit", "cursor"},
            # Курсор есть только у чтения сохранённого плана; сравнение
            # left/right по-прежнему не публикует продолжение.
            "unica.diff": {"left", "right", "limit", "executionToken", "cursor"},
            "unica.run": {"op", "args", "dryRun", "infobase"},
            "unica.docs": {"query", "source", "limit", "cursor"},
            "unica.dependencies.install": {"components", "version"},
        }
        for name, properties in expected_properties.items():
            with self.subTest(tool=name):
                schema = tools[name]["inputSchema"]
                self.assertEqual(schema["type"], "object")
                self.assertFalse(schema["additionalProperties"])
                self.assertEqual(set(schema["properties"]), properties)
        edit = tools["unica.view"]["inputSchema"]["properties"]["edit"]
        self.assertFalse(edit["additionalProperties"])
        self.assertEqual(set(edit["required"]), {"ifControlRev", "text"})
        self.assertEqual(set(edit["properties"]), set(edit["required"]))
        for field in edit["properties"].values():
            self.assertEqual(field["type"], "string")
        # Check every registered tool, including future tools and nested
        # properties declared by the schema. Free-form operation arguments
        # and the meaning of their values require operation-specific checks.
        for name, tool in tools.items():
            with self.subTest(tool=name):
                root = tool["inputSchema"]
                for owner, field in schema_property_names(root):
                    self.assertNotIn(field, {"cwd", "sourceDir", "workdir"})
                    if name != "unica.resolve" or owner is not root:
                        self.assertNotIn(field, {"path", "paths"})

    def test_every_published_tool_has_exactly_one_review_entry(self) -> None:
        names = [tool["name"] for tool in self.tools]
        self.assertEqual(set(names), set(self.review))
        self.assertEqual(len(names), len(self.review))

    def test_every_review_entry_states_a_typed_in_scope_contract(self) -> None:
        for name, entry in sorted(self.review.items()):
            with self.subTest(tool=name):
                self.assertEqual(entry["scope"], "in")
                self.assertEqual(entry["result"]["contract"], "typed")
                self.assertTrue(entry["result"]["now"].strip())
                self.assertTrue(entry["result"]["target"].strip())
                self.assertGreaterEqual(len(entry["scenarios"]), 1)
                self.assertTrue(all(scenario.strip() for scenario in entry["scenarios"]))

    def test_published_run_operation_names_belong_to_the_dictionary(self) -> None:
        """JSON-примеры называют реализованные операции публичного словаря."""
        from tests.ci.test_acceptance_scenarios import AcceptanceServer
        from tests.ci.test_unica_skills import collect_runtime_guidance

        plugin = REPO_ROOT / "plugins/unica"
        documents = sorted(
            list((plugin / "skills").rglob("*.md"))
            + list((plugin / "references").rglob("*.md"))
        )
        _, examples, failures = collect_runtime_guidance(
            [(document, document.read_text(encoding="utf-8")) for document in documents]
        )
        self.assertEqual(failures, [])
        self.assertTrue(examples, "no published runtime JSON examples were checked")

        with temp_tree("unica-run-dictionary-") as temporary:
            root = Path(temporary).resolve()
            workspace = root / "workspace"
            state = root / "state"
            workspace.mkdir()
            state.mkdir()
            server = AcceptanceServer(workspace, state, "2025-11-25")
            try:
                response = server.call("unica.run", {})
            finally:
                server.close()

        self.assertIsNotNone(response)
        result = response["result"]["structuredContent"]
        self.assertTrue(result["ok"], result)
        self.assertNotIn("rev", result)
        operations = {operation["op"]: operation for operation in result["data"]["operations"]}
        self.assertIn("launch", operations)
        self.assertEqual("debug-server.start" in operations, "debug-server.stop" in operations)
        self.assertNotIn("debug-server.prepare", operations)
        if "debug-server.start" in operations:
            start = operations["debug-server.start"]
            self.assertEqual(start["contractVersion"], 2)
            self.assertEqual(set(start["argsSchema"]["properties"]), {"ownerPid"})
        terminal_operations = {"launch", "debug-server.start", "debug-server.stop", "extension.check"}
        for name, contract in operations.items():
            with self.subTest(operation=name, contract="execution mode"):
                self.assertEqual(contract["execution"], "terminal" if name in terminal_operations else "previewApply")
                self.assertIs(contract["previewRequired"], False)
                self.assertIs(contract["dryRunRequired"], name not in terminal_operations)
                self.assertNotIn("ifRevRequiredOnApply", contract)
        for document, arguments in examples:
            operation = arguments.get("op")
            with self.subTest(path=document.relative_to(REPO_ROOT), operation=operation):
                self.assertIn(operation, operations)
                self.assertNotIn("implemented", operations[operation])

    def test_ledger_matches_the_live_registry(self) -> None:
        result = subprocess.run(
            [sys.executable, str(GENERATOR), "--check", "--binary", str(BINARY)],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
        )
        self.assertEqual(result.returncode, 0, result.stderr + result.stdout)

    def test_ledger_counts_the_migration_it_tracks(self) -> None:
        text = LEDGER.read_text(encoding="utf-8")
        self.assertIn(f"- Инструментов: **{len(self.tools)}**", text)
        states = collections.Counter(
            entry["result"]["contract"] for entry in self.review.values()
        )
        self.assertEqual(sum(states.values()), len(self.tools))
        for state, title in self.module.CONTRACT_STATES.items():
            self.assertIn(f"- {title}: **{states[state]}**", text)
        self.assertIn("в границах работы: **0**", text)


class SurfaceCopiesAgreeTests(unittest.TestCase):
    """Копии имён поверхности вне check контракта обязаны совпадать с ведомостью.

    Ведомость порождается из бинаря, и её сверяет test_ledger_matches_the_live_registry.
    Остальные списки — ожидание этого теста и константа бутстрапа — не
    проверки контракта, а его потребители; расхождение обязано ломаться здесь,
    одним сообщением, называющим оба места (#699).
    """

    def test_ledger_names_the_expected_compatibility_surface(self) -> None:
        ledger = LEDGER_TOOL_HEADING.findall(LEDGER.read_text(encoding="utf-8"))
        self.assertEqual(sorted(ledger), sorted(NATIVE_V13 + TASK_COMPATIBILITY), str(LEDGER))
        self.assertEqual(len(ledger), len(set(ledger)), f"дубли заголовков в {LEDGER}")

    def test_bootstrap_verification_copy_matches_the_ledger(self) -> None:
        source = BOOTSTRAP_VERIFICATION.read_text(encoding="utf-8")
        block = re.search(
            r"EXPECTED_COMPATIBILITY_TOOLS: \[&str; (\d+)\] = \[(.*?)\];", source, re.S
        )
        self.assertIsNotNone(block, f"нет EXPECTED_COMPATIBILITY_TOOLS в {BOOTSTRAP_VERIFICATION}")
        names = re.findall(r'"(unica\.[a-z0-9.]+)"', block.group(2))
        self.assertEqual(int(block.group(1)), len(names))
        ledger = LEDGER_TOOL_HEADING.findall(LEDGER.read_text(encoding="utf-8"))
        self.assertEqual(
            sorted(names),
            sorted(ledger),
            f"{BOOTSTRAP_VERIFICATION} расходится с {LEDGER}",
        )

    def test_bootstrap_task_helpers_match_the_catalog_without_native_tasks(self) -> None:
        # rule: CTR.WIRE.CANONICAL-TOOL-PROFILES
        # Именно эти имена отличают каталог без Tasks от восьми основных.
        source = BOOTSTRAP_VERIFICATION.read_text(encoding="utf-8")
        block = re.search(
            r"COMPATIBILITY_TASK_TOOLS: \[&str; (\d+)\] =\s*\[(.*?)\];", source, re.S
        )
        self.assertIsNotNone(block, f"нет COMPATIBILITY_TASK_TOOLS в {BOOTSTRAP_VERIFICATION}")
        names = re.findall(r'"(unica\.[a-z0-9.]+)"', block.group(2))
        self.assertEqual(int(block.group(1)), len(names))
        self.assertEqual(sorted(names), sorted(TASK_COMPATIBILITY), str(BOOTSTRAP_VERIFICATION))


# Имя инструмента в тексте: `unica.view`, `unica.task.get`. Перед ним не стоит
# часть другого имени (`run-unica.sh`, `.unica.x`), а имя с расширением файла —
# это файл (`unica.toml`), не инструмент.
GUIDANCE_TOOL_NAME = re.compile(r"(?<![\w./-])unica(?:\.[a-z][a-z0-9_]*)+")
FILE_SUFFIXES = {"toml", "sh", "ps1", "json", "yaml", "yml", "md", "exe", "log"}
GUIDANCE_ROOTS = ("plugins/unica/skills", "plugins/unica/references")


def guidance_tool_names(text: str) -> list[str]:
    return [name for name in GUIDANCE_TOOL_NAME.findall(text) if name.rsplit(".", 1)[-1] not in FILE_SUFFIXES]


class GuidanceNamesPublishedToolsTests(unittest.TestCase):
    """Скил и справочник называют только опубликованные инструменты.

    Агент зовёт названный инструмент как есть: имя, которого поверхность не
    публикует, ведёт к отказу. Опубликованные имена — заголовки ведомости,
    которую сверяет с бинарём `test_ledger_matches_the_live_registry`.
    """

    def test_every_tool_name_in_skills_and_references_is_published(self) -> None:
        published = set(LEDGER_TOOL_HEADING.findall(LEDGER.read_text(encoding="utf-8")))
        self.assertTrue(published)
        offenders = collections.defaultdict(set)
        scanned = 0
        for root in GUIDANCE_ROOTS:
            for path in sorted((REPO_ROOT / root).rglob("*.md")):
                scanned += 1
                for name in guidance_tool_names(path.read_text(encoding="utf-8")):
                    if name not in published:
                        offenders[path.relative_to(REPO_ROOT).as_posix()].add(name)
        self.assertGreater(scanned, 0)
        self.assertEqual({path: sorted(names) for path, names in offenders.items()}, {})

    def test_a_name_is_a_tool_unless_it_is_part_of_a_file_name(self) -> None:
        text = (
            "`unica.view` и `unica.task.get`, снятый `unica.form.compile` и семейство `unica.meta.*`; "
            "файлы `run-unica.sh`, `unica.toml`, `unica.local.toml`, `.unica.cache`"
        )
        self.assertEqual(
            guidance_tool_names(text),
            ["unica.view", "unica.task.get", "unica.form.compile", "unica.meta"],
        )


class ArchitectureRunSurfaceTests(unittest.TestCase):
    def test_architecture_uses_live_run_dictionary_and_does_not_promise_absent_tools(self) -> None:
        page = (REPO_ROOT / "docs/pages/architecture.html").read_text(encoding="utf-8")
        ledger = LEDGER.read_text(encoding="utf-8")

        run_row = next(
            line for line in page.splitlines()
            if '<span class="tool">unica.run</span>' in line
        )
        self.assertNotIn("двенадцати операций", page)
        self.assertNotIn("10 исполнимых операций", ledger)
        self.assertIn("актуальный словарь операций", run_row)
        self.assertIn("отметкой о поддержке закреплённым адаптером", run_row)

        for tool in ("unica.test", "unica.feature", "unica.log"):
            with self.subTest(tool=tool):
                row = next(
                    line for line in page.splitlines()
                    if f'<span class="tool">{tool}</span>' in line
                )
                self.assertIn("Не входит в опубликованную поверхность инструментов", row)
                self.assertNotIn("Планируется в версии", row)


if __name__ == "__main__":
    unittest.main()
