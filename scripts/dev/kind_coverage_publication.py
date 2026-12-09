"""Evidence and presentation of the published configuration-root coverage table."""
import json
from pathlib import Path
import re


DAEMON = "crates/unica-daemon/src/infrastructure/daemon"
CREATION_TESTS = {
    "metadata_can_tests/declared_kind_creation.rs": {
        "PaletteColor": "a_palette_color_is_created_as_the_platform_exports_it",
        "FilterCriterion": "filter_criterion_create_matches_native_descriptors_in_each_writable_format",
        "IntegrationService": "an_empty_integration_service_matches_the_platform_descriptor",
    },
    "metadata_can_tests/common_form_creation.rs": {
        "CommonForm": "common_form_creation_and_first_insert_preserve_the_native_shape",
    },
    "metadata_can_tests/common_picture_creation.rs": {
        "CommonPicture": "create_an_empty_common_picture_preserves_the_existing_png",
    },
    "metadata_can_tests/common_template_creation.rs": {
        "CommonTemplate": "create_an_empty_common_binary_template_and_remove_it",
    },
    "metadata_can_tests/xdto_package_creation.rs": {
        "XDTOPackage": "xdto_package_creation_publishes_native_files_and_allows_first_type",
    },
    "server/new_xml_tests.rs": {
        "Catalog": "canonical_object_create_publishes_native_catalog_descriptor_bytes",
        "ChartOfAccounts": "canonical_object_create_publishes_native_chart_of_accounts_descriptor_bytes",
    },
    "server/medium_actor_capacity_tests.rs": {
        "Constant": "canonical_apply_constant_type_create_edit_view_and_atomic_refusal",
        "ScheduledJob": "canonical_scheduled_job_defaulted_handler_saved_plan_round_trips_cf_and_cfe",
    },
}


def rust_test_line(path: Path, name: str) -> int:
    lines = path.read_text(encoding="utf-8").splitlines()
    found = [i for i, line in enumerate(lines) if re.fullmatch(rf"\s*fn {re.escape(name)}\(\) \{{", line)]
    if len(found) != 1 or found[0] == 0 or lines[found[0] - 1].strip() != "#[test]":
        raise ValueError(f"missing executable Rust test {path}::{name}")
    return found[0] + 1


def creation_tests(repo: Path, roots: list[str]) -> dict:
    proofs = {}
    for filename, kinds in CREATION_TESTS.items():
        source = f"{DAEMON}/{filename}"
        for kind, test in kinds.items():
            if kind not in roots or kind in proofs:
                raise ValueError(f"invalid creation test kind {kind}: {source}")
            proofs[kind] = [{"test_file": source, "test": test, "operation": "object.create",
                             "line": rust_test_line(repo / source, test)}]
    return proofs


FILE_CREATIONS = (
    # scenario, kind, operation, plan step, named source set, descriptor, confirming step
    ("S105", "Enum", "object.create", 1, "main", "src/Enums/СтатусыЗаказа.xml", 2),
    ("S107", "CommonModule", "object.create", 1, "main", "src/CommonModules/РаботаСЗаказами.xml", 2),
    ("S108", "Report", "object.create", 1, "main", "src/Reports/ПродажиЗаПериод.xml", 2),
    ("S109", "DataProcessor", "object.create", 1, "main", "src/DataProcessors/ЗагрузкаПрайса.xml", 2),
    ("S119", "ChartOfCharacteristicTypes", "object.create", 1, "main",
     "src/ChartsOfCharacteristicTypes/СвойстваОбъектов.xml", 2),
    ("S120", "ExchangePlan", "object.create", 1, "main", "src/ExchangePlans/ОбменССайтом.xml", 2),
    ("S124", "DefinedType", "object.create", 1, "main", "src/DefinedTypes/ТипВладельца.xml", 2),
    ("S-1541-creation-name-scope", "Role", "role.create", 1, "main", "src/Roles/Читатель.xml", 2),
    ("S-1541-creation-name-scope", "Subsystem", "subsystem.create", 3, "other", "other/Subsystems/Показатели.xml", 4),
    ("S355", "AccumulationRegister", "object.create", 1, "main", "src/AccumulationRegisters/CorpusTurnovers.xml", 2),
    ("S-2060-command-group-surface", "CommandGroup", "object.create", 4, "main", "src/CommandGroups/Новая.xml", 5),
    ("S391", "Document", "object.create", 1, "main", "src/Documents/Реализация.xml", 4),
    ("S391", "ChartOfCalculationTypes", "object.create", 1, "main",
     "src/ChartsOfCalculationTypes/ВидыРасчётов.xml", 2),
    ("S391", "CalculationRegister", "object.create", 5, "main", "src/CalculationRegisters/Начисления.xml", 6),
    ("S391", "DocumentJournal", "object.create", 7, "main", "src/DocumentJournals/ЖурналПродаж.xml", 8),
    ("S-931-final-object-composition", "InformationRegister", "object.create", 4, "main",
     "src/InformationRegisters/CorpusRequired.xml", 5),
    ("S-931-final-object-composition", "WebService", "object.create", 4, "main",
     "src/WebServices/CorpusRequiredService.xml", 5),
)


def published_creations(load_scenario, selections=FILE_CREATIONS) -> dict:
    """A successful saved plan and its asserted output on the named configuration."""
    result = {}
    for scenario_id, kind, op, prepared, alias, filename, confirmed in selections:
        source, scenario = load_scenario(scenario_id)
        plan, execute = scenario["wire"][prepared - 1:prepared + 1]
        name = Path(filename).stem
        candidates = [item for item in plan["args"]["ops"] if item["op"] == op
                      and item["args"]["values"]["name"].strip() == name
                      and (op != "object.create" or item["args"]["values"]["kind"] == kind)]
        tokens = {"$executionToken"} | {f"$capture.{key}" for key, value in plan.get("captures", {}).items()
                                        if value == {"pointer": "/data/executionToken"}}
        if (plan["tool"] != "unica.apply" or plan["expect"] != ["ok"] or len(candidates) != 1
                or plan["args"]["at"] != f"{alias}:Configuration"
                or execute["tool"] != "unica.apply" or execute["expect"] != ["ok"]
                or set(execute["args"]) != {"executionToken"} or execute["args"]["executionToken"] not in tokens):
            raise ValueError(f"missing confirmed {op} plan: {source}:{prepared}")
        if confirmed < prepared + 1:
            raise ValueError(f"file observed before execution: {source}:{confirmed}")
        following = scenario["wire"][prepared + 1:confirmed]
        for step in following:
            for item in step.get("args", {}).get("ops", []):
                data = item.get("args", {}).get("values", {})
                if item["op"] == op and data.get("name", "").strip() == name:
                    raise ValueError(f"a second plan creates {name} before observation: {source}")
        proof = scenario["wire"][confirmed - 1]
        assertions = [a for a in proof.get("fileAssertions", []) if a["path"] == filename]
        contents = any(a["kind"] == "xml" and a.get("select") and (a.get("eq") or a.get("sameItems"))
                       for a in assertions)
        if not contents:
            existed = {"kind": "exists", "path": filename, "eq": False} in plan.get("fileAssertions", [])
            created = {"kind": "exists", "path": filename, "eq": True} in assertions
            if not (existed and created):
                raise ValueError(f"missing publication of {kind} in {filename}: {source}")
        if proof.get("expect") != ["ok"]:
            raise ValueError(f"file observation is not a successful step: {source}:{confirmed}")
        result[kind] = [{"scenario": source.as_posix(), "prepare_step": prepared, "execute_step": prepared + 1,
                         "file_step": confirmed, "file": filename, "operation": op, "at": f"{alias}:{kind}.{name}"}]
    return result


# Each missing cell has a follow-up until there is evidence.
GAPS: dict[tuple[str, int], list[str]] = {}


def assign_gaps(rows: list[dict], *, complete: bool, groups=GAPS) -> None:
    cells = {}
    for (axis, issue), kinds in groups.items():
        for kind in kinds:
            if (kind, axis) in cells:
                raise ValueError(f"duplicate follow-up for {kind}.{axis}")
            cells[kind, axis] = issue
    for row in rows:
        for axis in ("read", "write", "address", "check"):
            kind = row["kind"]
            cell = row[axis]
            issue = cells.pop((kind, axis), None)
            if issue and cell["status"] != "no_evidence":
                raise ValueError(f"obsolete gap #{issue} for measured {kind}.{axis}")
            if issue:
                cell["issue"] = f"https://github.com/IngvarConsulting/unica/issues/{issue}"
            elif complete and cell["status"] == "no_evidence":
                raise ValueError(f"missing follow-up for {kind}.{axis}")
    if cells:
        raise ValueError(f"unregistered follow-up cells: {sorted(cells)}")


def step_linker(repo: Path):
    scenario_lines = {}

    def link(item: dict, step: int) -> str:
        path = item["scenario"]
        if path not in scenario_lines:
            source = (repo / path).read_text(encoding="utf-8")
            tools = [step["tool"] for step in json.loads(source)["wire"]]
            candidates = [(len(found[1]), n, found[2]) for n, line in enumerate(source.splitlines(), 1)
                          if (found := re.match(r'^(\s*)"tool":\s*"([^"]+)"', line))]
            depth = min((indent for indent, _, _ in candidates), default=0)
            declarations = [(n, tool) for indent, n, tool in candidates if indent == depth]
            if [tool for _, tool in declarations] != tools:
                raise ValueError(f"cannot locate the wire steps in {path}")
            scenario_lines[path] = [number for number, _ in declarations]
        return f"[{Path(path).stem}, шаг {step}](../{path}#L{scenario_lines[path][step - 1]})"

    return link


def row_cells(row: dict, lines, named_lines, link) -> dict:
    def cell_label(axis: str) -> str:
        cell = row[axis]
        if axis == "address":
            labels = [line if line in named_lines else f"{line} (коллекция)" for line in sorted(lines)]
            return f"[{', '.join(labels)}][native]"
        if axis == "read":
            details = next((item for item in cell["evidence"] if "scenario" in item), None)
            links = ["[Адрес и вид][native]"] if named_lines else []
            if details:
                links.append(link(details, details["view_step"]))
            return " · ".join(links)
        if cell["status"] == "no_evidence":
            url = cell["issue"]
            return f"[Пробел #{url.rsplit('/', 1)[-1]}]({url})"
        item = cell["evidence"][0]
        if axis == "check":
            item = next((proof for proof in cell["evidence"] if proof["outcome"] != "readable"), item)
            label = link(item, item["check_step"])
            if formats := item["declared_formats"]:
                label += f" · XML {', '.join(formats)}"
            if item["outcome"] == "readable":
                label += " · `readable`, валидаторов нет"
            return label
        if "test" in item:
            return f"[Проверка Rust](../{item['test_file']}#L{item['line']})"
        step = item.get("file_step") or item.get("view_step") or item["execute_step"]
        return link(item, step)

    return {axis: cell_label(axis) for axis in ("read", "write", "address", "check")}


def check_inventory(repo: Path, table: str, report: dict, requirements: dict, native_file: str, native_test: str) -> None:
    """Check the saved cells against the declarations and linked tests without re-running Rust."""
    definition = f"[native]: ../{native_file}#L{rust_test_line(repo / native_file, native_test)}"
    text = table.splitlines()
    if [line for line in text if line.startswith("[native]:")] != [definition]:
        raise ValueError("incorrect native evidence link")
    saved = [line[2:-2].split(" | ") for line in text if line.startswith("| ") and line.endswith(" |")][1:]
    if [row[0] for row in saved] != [row["kind"] for row in report["rows"]]:
        raise ValueError("the published matrix has missing, duplicate or unregistered kinds")
    lines = {row["kind"]: set() for row in report["rows"]}
    for _, required in requirements.values():
        if required["requirement"]["kind"] == "address":
            lines[required["key"]["branch"]].add(required["key"]["line"])
    link = step_linker(repo)
    for columns, row in zip(saved, report["rows"]):
        kind = row["kind"]
        if len(columns) != 5:
            raise ValueError(f"incorrect number of published cells: {kind}")
        # The native test checks the named registrations of each admitted kind on each line.
        expected = row_cells(row, lines[kind], lines[kind], link)
        for actual, (axis, label) in zip(columns[1:], expected.items()):
            if actual != label:
                raise ValueError(f"incorrect published cell: {kind}.{axis}")


def markdown(repo: Path, report: dict) -> str:
    if not report["scope"]["matrix_complete"]:
        raise ValueError("a published matrix needs observations for the supported platform lines")
    root_witness = next(item for row in report["rows"] for item in row["read"]["evidence"] if "witness" in item)
    root_test = root_witness["test_file"]
    root_line = rust_test_line(repo / root_test, root_witness["witness"]["test_case"])
    link = step_linker(repo)
    counts = {axis: sum(row[axis]["status"] == "evidenced" for row in report["rows"])
              for axis in ("read", "write", "address", "check")}
    reads_without_validators = sum(
        row["check"]["status"] == "evidenced"
        and all(item["outcome"] == "readable" for item in row["check"]["evidence"])
        for row in report["rows"]
    )
    absences = {}
    for row in report["rows"]:
        for item in row["address"]["absence_observations"]:
            absences.setdefault(item["key"]["line"], set()).add(row["kind"])
    limitations = " ".join(f"В версии {line} ещё нет {', '.join(sorted(kinds))}."
                           for line, kinds in sorted(absences.items()))
    lines = [
        "# Покрытие корневых видов основной конфигурации",
        "",
        f"В реестре {len(report['rows'])} видов. Чтение по имени подтверждено для {counts['read']}, "
        f"создание — для {counts['write']}, адрес — для {counts['address']}. "
        f"Ответ адресного `unica.check` подтверждён для {counts['check']} видов, "
        f"из них {reads_without_validators} возвращают `readable` с пустым набором валидаторов.",
        "",
        "- **Чтение** подтверждает адрес и вид в ответе на запрос именованного объекта. Дополнительная ссылка "
        "показывает конкретные поля, проверяемые через MCP. Для общей формы публичный вид объекта — `Form`, "
        "для общего модуля — `Module`.",
        "- **Создание** подтверждает конкретный пример публикации объекта в исходниках после исполнения. Для роли "
        "и подсистемы используются `role.create` и `subsystem.create`, для остальных видов — `object.create`. "
        "Изменение свойств, прав и модулей существующего объекта и круговой прогон кодека требуют отдельных проверок.",
        "- **Адрес** перечисляет линии 1С, в которых нативная проверка сверила регистрацию, прямой путь и обратное "
        f"разрешение именованного объекта. {limitations}".rstrip(),
        "- **Проверка** ссылается на шаг `unica.check` по адресу именованного объекта с проверяемым исходом "
        "и набором валидаторов. Отметка `XML` перечисляет форматы, явно указанные для этой проверки. "
        "В остальных строках форматы заданы фикстурой сценария.",
        "",
        "«Пробел» означает, что для ячейки предстоит найти или добавить проверяемый пример. Ссылка ведёт в задачу "
        "с перечнем видов. Подтверждённые ограничения платформы перечислены по версиям в описании адресов.",
        "",
        "| Вид | Чтение | Создание | Адрес | Проверка |",
        "|---|---|---|---|---|",
    ]
    for row in report["rows"]:
        observed = {item["key"]["line"] for item in row["address"]["evidence"]}
        names = {item["key"]["line"] for item in row["read"]["evidence"] if "witness" in item}
        cells = row_cells(row, observed, names, link)
        lines.append("| " + " | ".join([row["kind"], *cells.values()]) + " |")
    lines += [
        "", f"[native]: ../{root_test}#L{root_line}", "",
        "Быстрая проверка сверяет все ячейки, ссылки и заявленные линии с исходниками.",
        "", "```sh", "python scripts/dev/generate-kind-coverage.py --check docs/metadata-kind-coverage.md", "```", "",
        "Для воспроизведения измерений передайте генератору нативный отчёт со своего дерева.",
        "", "```sh", "python scripts/dev/generate-address-coverage.py --native-only > addresses.json",
        "python scripts/dev/generate-kind-coverage.py --address-report addresses.json --check docs/metadata-kind-coverage.md",
        "```", "",
    ]
    return "\n".join(lines)
