#!/usr/bin/env python3
"""Render the acceptance scenario registry for contributors.

The corpus (`tests/fixtures/acceptance/`, loaded by
`scripts/ci/acceptance_corpus.py`) is the source of truth; the registry is its
rendered view.  It is not committed: its counts and coverage lists change with
every added scenario, so a committed copy would make any two such changes
conflict.  The site build publishes it as `acceptance-scenarios.html`.

Besides the catalogue itself the document cross-references the closed `apply`
registry (`crates/unica-domain/src/apply.rs`) and the `check` profiles so
that a contributor can see which operations no scenario exercises yet and
propose the missing developer task.

    python scripts/ci/render-acceptance-registry.py                  # Markdown to stdout
    python scripts/ci/render-acceptance-registry.py --out registry.md
    python scripts/ci/render-acceptance-registry.py --html --out registry.html
"""

from __future__ import annotations

import argparse
import html
import importlib.util
import json
import re
import sys
from collections import Counter, OrderedDict
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
CORPUS_STORAGE = REPO_ROOT / "scripts/ci/acceptance_corpus.py"
APPLY_REGISTRY = REPO_ROOT / "crates/unica-domain/src/apply.rs"
CHECK_PROFILES = REPO_ROOT / "crates/unica-application/src/application/v13/check.rs"
PAGE_NAME = "acceptance-scenarios.html"

# Composition fixes registration order; each physical family owns the literal
# table from which its enum and descriptor bindings are generated.
TYPED_FAMILIES = {
    "Role": "RoleOperation", "Support": "SupportOperation",
    "Metadata": "unica_metadata::apply_operations::MetadataOperation", "Form": "FormOperation",
    "Mxl": "MxlOperation", "Event": "EventOperation", "Dcs": "Primitive",
    "Properties": "PropertiesOperation", "Xdto": "XdtoOperation",
    "Code": "CodeOperation", "Subsystem": "SubsystemOperation",
    "Interface": "InterfaceOperation",
}
FAMILY_SOURCES = {
    "Role": REPO_ROOT / "crates/unica-roles/src/operations.rs",
    "Support": REPO_ROOT / "crates/unica-metadata/src/support.rs",
    "Metadata": REPO_ROOT / "crates/unica-metadata/src/apply_operations.rs",
    "Form": REPO_ROOT / "crates/unica-forms/src/operations.rs",
    "Mxl": REPO_ROOT / "crates/unica-templates/src/operations.rs",
    "Event": REPO_ROOT / "crates/unica-metadata/src/event.rs",
    "Dcs": REPO_ROOT / "crates/unica-dcs/src/operations.rs",
    "Properties": REPO_ROOT / "crates/unica-metadata/src/descriptor_operations.rs",
    "Xdto": REPO_ROOT / "crates/unica-xdto/src/operations.rs",
    "Code": REPO_ROOT / "crates/unica-bsl/src/operations.rs",
    "Subsystem": REPO_ROOT / "crates/unica-metadata/src/subsystem_operations.rs",
    "Interface": REPO_ROOT / "crates/unica-metadata/src/interface_operations.rs",
}

CLASS_TITLES = {
    "ok": "результат",
    "task": "длинная задача",
    "provider": "провайдер недоступен",
    "refused": "умышленный типизированный отказ",
    "unsupported": "закрытый список",
    "cancelled": "задача отменена",
    "failed": "задача завершилась ошибкой",
    "gap": "задокументированный пробел",
}

FAMILY_TITLES = OrderedDict(
    [
        ("Metadata", "Метаданные: объекты и коллекции"),
        ("Properties", "Свойства"),
        ("Form", "Формы"),
        ("Role", "Роли и права"),
        ("Dcs", "Схемы компоновки данных"),
        ("Mxl", "Табличные документы"),
        ("Xdto", "Пакеты XDTO"),
        ("Subsystem", "Подсистемы"),
        ("Support", "Поддержка поставщика"),
        ("Code", "Код BSL"),
        ("Event", "События"),
    ]
)

ARGS_TITLES = {
    "Values": "`values`",
    "Items": "`items`",
    "Text": "`text`",
    "Target": "без аргументов; цель задаёт `at` вызова",
}


def load_storage():
    spec = importlib.util.spec_from_file_location("acceptance_corpus", CORPUS_STORAGE)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


storage = load_storage()


def load_corpus() -> dict:
    return storage.load()


def _metadata_source(source: str, *, mask_strings: bool = False) -> str:
    """Ignore comments and literal decoys while locating a metadata table."""
    tokens = re.compile(r'''//[^\n]*|/\*|\b(?:br|cr|r)(?P<hashes>\#*)"|'(?:\\.|[^'\\])'|"''')
    ordinary_string = re.compile(r'"(?:\\.|[^"\\])*"', re.S)
    parts = []
    position = 0
    while match := tokens.search(source, position):
        parts.append(source[position:match.start()])
        token = match[0]
        is_string = token != "/*" and not token.startswith("//")
        end = match.end()
        if token == "/*":
            depth = 1
            while depth:
                boundary = re.search(r"/\*|\*/", source[end:])
                if boundary is None:
                    raise RuntimeError("unterminated metadata comment")
                depth += 1 if boundary[0] == "/*" else -1
                end += boundary.end()
        elif match["hashes"] is not None:
            closing = '"' + match["hashes"]
            end = source.find(closing, end)
            if end < 0:
                raise RuntimeError("unterminated metadata raw string")
            end += len(closing)
        elif token == '"':
            literal = ordinary_string.match(source, match.start())
            if literal is None:
                raise RuntimeError("unterminated metadata string")
            end = literal.end()
        parts.append(" " * (end - match.start()) if mask_strings or not is_string else source[match.start():end])
        position = end
    parts.append(source[position:])
    return "".join(parts)


def _literal_table(source: str, name: str) -> str:
    syntax = _metadata_source(source, mask_strings=True)
    tables = list(re.finditer(rf"\b{re.escape(name)}\s*!\s*\(", syntax))
    if len(tables) != 1:
        raise RuntimeError(f"exactly one {name} metadata table is required")
    start = tables[0].end()
    closing = re.search(r"\)\s*;", syntax[start:])
    if closing is None:
        raise RuntimeError(f"the {name} metadata table is incomplete")
    return _metadata_source(source[start:start + closing.start()])


def _registration_metadata(family: str) -> dict[str, tuple[str, str, str, str]]:
    stem = family.lower()
    path = FAMILY_SOURCES[family]
    try:
        source = path.read_text(encoding="utf-8")
    except OSError as error:
        raise RuntimeError(f"typed {family} metadata is unavailable: {path}") from error
    table_name = f"{stem}_operations"
    table = _literal_table(source, table_name)
    payload = (
        r'\s*,\s*(?:\(\s*\)|[A-Za-z_]\w*(?:\s*<\s*[A-Za-z_]\w*\s*>)?)'
        if family == "Dcs" else ""
    )
    row = re.compile(
        r'\s*([A-Za-z_]\w*)\s*=>\s*\(\s*"([A-Za-z]+\.[A-Za-z]+)"\s*,'
        r'\s*([A-Za-z_]\w*)\s*,\s*([A-Za-z_]\w*)'
        + payload + r'\s*\)\s*(?:,|$)'
    )
    entries = {}
    names = set()
    position = 0
    while table[position:].strip():
        match = row.match(table, position)
        if match is None:
            raise RuntimeError(f"unsupported or incomplete {table_name} metadata row")
        variant, name, applicability, skeleton = match.groups()
        if variant in entries or name in names:
            raise RuntimeError(f"{table_name} variants and names must be unique")
        entries[variant] = (name, family, applicability, skeleton)
        names.add(name)
        position = match.end()
    if not entries:
        raise RuntimeError(f"the {table_name} metadata table is empty")
    return entries


def load_apply_registry() -> tuple[list[tuple[str, str, str, str]], set[str]]:
    """Read raw descriptors and literal typed metadata without skipping entries."""
    source = APPLY_REGISTRY.read_text(encoding="utf-8")
    table = _literal_table(source, "operation_descriptors")
    pattern = re.compile(
        r'\(\s*(?:"([A-Za-z]+\.[A-Za-z]+)"\s*,\s*(\w+)\s*,\s*(\w+)\s*,\s*(\w+)'
        r'|([A-Za-z_]\w*(?:::[A-Za-z_]\w*)*)::([A-Za-z_]\w*))\s*\)'
    )
    entries = []
    typed = {operation_type: _registration_metadata(family) for family, operation_type in TYPED_FAMILIES.items()}
    typed_names = {(entry[1], entry[0]) for metadata in typed.values() for entry in metadata.values()}
    registered = {operation_type: [] for operation_type in typed}
    position = 0
    for match in pattern.finditer(table):
        if table[position:match.start()].strip(" \t\r\n,"):
            raise RuntimeError("unsupported apply registration; no entry may be skipped")
        if operation_type := match[5]:
            variant = match[6]
            if operation_type not in typed or variant not in typed[operation_type]:
                raise RuntimeError(f"unknown typed registration: {operation_type}::{variant}")
            registered[operation_type].append(variant)
            entries.append(typed[operation_type][variant])
        else:
            entry = match.group(1, 2, 3, 4)
            if entry[1] in TYPED_FAMILIES or (entry[1], entry[0]) in typed_names:
                raise RuntimeError(f"{entry[1]} registrations must use their typed operation")
            entries.append(entry)
        position = match.end()
    if table[position:].strip(" \t\r\n,"):
        raise RuntimeError("unsupported apply registration; no entry may be skipped")
    if not entries:
        raise RuntimeError("the apply registry table was not found in domain/apply.rs")
    for family, operation_type in TYPED_FAMILIES.items():
        if (
            len(registered[operation_type]) != len(typed[operation_type])
            or set(registered[operation_type]) != set(typed[operation_type])
        ):
            raise RuntimeError(f"typed {family} registrations must name every variant exactly once")
    # Every registered operation is implemented: the registry is the dictionary.
    implemented = {entry[0] for entry in entries}
    return entries, implemented


def load_check_validators() -> list[str]:
    source = CHECK_PROFILES.read_text(encoding="utf-8")
    start = source.index("const NATIVE_VALIDATORS: &[CheckValidator] = &[")
    end = source.index("];", start)
    names = re.findall(r"CheckValidator::(\w+)", source[start:end])
    validators = [name.lower() for name in names]
    # `meta` runs through the typed metadata validator, outside CheckValidator.
    validators.append("meta")
    return validators


def step_wire(step: dict) -> str:
    tool = step["tool"].replace("unica.", "")
    args = step["args"]
    parts = [f"`{tool}`"]
    ops = [op.get("op", "?") for op in (args.get("ops") or [])]
    if ops:
        parts.append(" ".join(f"`{op}`" for op in ops))
    if step.get("validators"):
        parts.append("валидаторы " + ", ".join(f"`{name}`" for name in step["validators"]))
    if tool == "apply":
        parts.append("(применение)" if "executionToken" in args else "(предпросмотр)")
    elif args.get("dryRun"):
        parts.append("(предпросмотр)")
    if step.get("form"):
        parts.append("(как форма клиента)")
    return " ".join(parts)


def step_classes(step: dict) -> str:
    if "knownGap" in step:
        gap = step["knownGap"]
        return f"`gap`: известный ошибочный `{gap['observedClass']}` (#{gap['issue']})"
    return " / ".join(f"`{name}`" for name in step["expect"])


def scenario_ops(scenario: dict) -> set[str]:
    ops = set()
    for step in scenario["wire"]:
        for op in step["args"].get("ops") or []:
            if op.get("op"):
                ops.add(op["op"])
    return ops


def scenario_validators(scenario: dict) -> set[str]:
    validators = set()
    for step in scenario["wire"]:
        if step["tool"] == "unica.check":
            validators.update(step.get("validators") or [])
    return validators


def cell(text: str) -> str:
    return text.replace("|", "\\|").replace("\n", " ")


def render(corpus: dict, registry: list[tuple[str, str, str, str]], implemented: set[str], profiles: list[str]) -> str:
    scenarios = corpus["scenarios"]
    steps = [step for scenario in scenarios for step in scenario["wire"]]
    class_counts: dict[str, int] = {}
    for step in steps:
        key = " / ".join(step["expect"])
        class_counts[key] = class_counts.get(key, 0) + 1
    gaps = [scenario["id"] for scenario in scenarios if any("gap" in step["expect"] for step in scenario["wire"])]
    gap_steps = [(scenario["id"], step) for scenario in scenarios for step in scenario["wire"] if "gap" in step["expect"]]

    op_scenarios: dict[str, list[str]] = {}
    for scenario in scenarios:
        for op in scenario_ops(scenario):
            op_scenarios.setdefault(op, []).append(scenario["id"])
    profile_scenarios: dict[str, list[str]] = {}
    for scenario in scenarios:
        for profile in scenario_validators(scenario):
            profile_scenarios.setdefault(profile, []).append(scenario["id"])
    tool_scenarios: dict[str, list[str]] = {}
    for scenario in scenarios:
        for tool in {step["tool"] for step in scenario["wire"]}:
            tool_scenarios.setdefault(tool, []).append(scenario["id"])

    uncovered = [op for op, _, _, _ in registry if op not in op_scenarios]

    lines: list[str] = []
    out = lines.append
    out("# Реестр приёмочных сценариев Unica")
    out("")
    out("<!-- Сгенерировано scripts/ci/render-acceptance-registry.py из корпуса")
    out("     tests/fixtures/acceptance/. Документ не хранится в репозитории:")
    out("     его публикует сборка сайта. -->")
    out("")
    counts = Counter(storage.kind(s) for s in scenarios)
    manual = sorted((REPO_ROOT / "tests/fixtures/acceptance/designer").glob("*.md"))
    out(f"В корпусе **{len(scenarios)} сценариев** и **{len(steps)} шагов**. "
        "У каждой записи один основной вид. Для вывода о прохождении нужен результат запуска на конкретной версии.")
    out("")
    out("| Вид проверки | Количество | Что проверяем |")
    out("| --- | --- | --- |")
    notes = {
        "agent": "Вызовы, которые сделал бы агент по запросу разработчика.",
        "designer": "Вызовы редактора при действии пользователя.",
        "technical": "Отдельные контракты, отказы и изменения файлов.",
        "smoke": "Задача для настоящего Codex и проверка проекта после его работы.",
        "research": "Эксперименты в отдельном окружении.",
    }
    for key, label in storage.KINDS.items():
        out(f"| {label} | {counts[key]} | {notes[key]} |")
    out("")
    out("В CI профиль `source` воспроизводит действия обоих клиентов через собранную Unica. "
        "Модель и интерфейс не запускаются. Шаги за пределами указанного диапазона проверяют отдельные контракты.")
    for key in ("agent", "designer"):
        out("")
        out("## " + storage.KINDS[key])
        out("")
        out("| Сценарий | Запрос или действие | Ожидаемый результат | Шаги |")
        out("| --- | --- | --- |")
        for scenario in scenarios:
            if storage.kind(scenario) == key:
                route = scenario["journey"]
                out(f"| `{scenario['id']}` | {cell(route['request'])} | {cell(route['outcome'])} "
                    f"| {route.get('first', 1)}–{route['last']} |")
    out("")
    out("## Ручная проверка перед выпуском")
    out("")
    out("Для Codex запустите задачу из `tests/agent_evaluation/`. Сверьте ответ, вызовы и состояние проекта. "
        "В таблице шагов приведены проверки проекта после работы Codex.")
    out("")
    for scenario in scenarios:
        if storage.kind(scenario) == "smoke":
            out(f"- `{scenario['id']}` — {scenario['task']}")
    out("")
    out(f"Отдельно от JSON-корпуса описаны действия в самом Дизайнере ({len(manual)}).")
    out("")
    for path in manual:
        out(path.read_text(encoding="utf-8").strip())
        out("")
    out("## Технические проверки")
    out("")
    execution_counts = Counter(s.get("profile", "source") for s in scenarios if storage.kind(s) == "technical")
    out("Количество по профилям — " + ", ".join(
        f"`{name}` — {count}" for name, count in sorted(execution_counts.items())) + ".")
    out("")
    out("Профиль `source` проверяет собранную Unica на копиях проектов. "
        "Профиль `delivery` проверяет поставку, `fault-injection` воспроизводит отказы. "
        "Успешный предпросмотр не подтверждает запись. Проверка XML не заменяет открытие формы в Дизайнере.")
    out("")
    out("## Классы ответа шага")
    out("")
    out("| Класс | Что означает | Шагов |")
    out("| --- | --- | ---: |")
    for key in sorted(class_counts, key=lambda item: (-class_counts[item], item)):
        names = key.split(" / ")
        meaning = "; ".join(CLASS_TITLES.get(name, name) for name in names)
        if len(names) > 1:
            meaning = "любой из: " + meaning
        out(f"| {' / '.join(f'`{name}`' for name in names)} | {meaning} | {class_counts[key]} |")
    out("")
    out(
        "Провод проходной, когда каждый его шаг отвечает результатом или типизированным отказом своего "
        "класса. Сырой транспортный сбой и незадокументированный типизированный отказ роняют прогон. "
        f"Шагов с пробелом (`gap`) сейчас: **{len(gap_steps)}** в **{len(gaps)} сценариях**"
        + (f" ({', '.join(gaps)})." if gaps else ".")
    )
    out("")
    out("### Известные пробелы")
    out("")
    out("Потолок корпуса — три gap-шага. Известный ошибочный вердикт остаётся дефектом и не означает поддержку сценария.")
    out("")
    out("| Сценарий | Наблюдение | Причина |")
    out("| --- | --- | --- |")
    for identifier, step in gap_steps:
        reason = step["gap"].replace("|", "\\|").replace("\n", " ")
        out(f"| {identifier} | {step_classes(step)} | {reason} |")
    out("")
    out("## Как предложить сценарий или операцию")
    out("")
    out("Для задачи клиента заполните `journey` по образцу из README корпуса. "
        "Укажите запрос или действие, проверяемый результат и шаги клиента. "
        "Отдельные технические проверки оставьте без `journey`.")
    out("")
    out("### Исполняемый сценарий")
    out("")
    out("1. Если нужна новая операция, опишите задачу разработчика 1С в "
        "[issue](https://github.com/IngvarConsulting/unica/issues/new?template=new_operation.yml).")
    out("2. Сохраните сценарий в `tests/fixtures/acceptance/scenarios/<id>.json`. "
        "Для нового идентификатора `S-<issue>-<slug>` используйте номер задачи и короткое имя латиницей. "
        "Номера `S001`–`S440` закреплены за прежними сценариями. "
        "Укажите область, задачу и шаги с полями `tool`, `args` и `expect`.")
    out("3. Зафиксируйте шаги командой `python scripts/ci/acceptance_corpus.py --freeze <id>`. "
        "Тест сверит их с манифестом `tests/fixtures/acceptance/scenario-manifest/<id>.steps`.")
    out("4. Запустите соответствующий профиль по инструкции в `CONTRIBUTING.md`. "
        "Проверяйте содержательный результат. Для отказа укажите точную причину в `refusal`, "
        "для проверки `check` с профилем укажите `status` (`passed` или `failed`). "
        "У каждого пробела должна быть причина в `gap` и задача на исправление. "
        "В корпусе допускается не более трёх пробелов.")
    out("")
    example = next((s for s in scenarios if s["id"] == "S133"), None)
    if example:
        out("Пример технической проверки предпросмотра команды из S133.")
        out("")
        out("```json")
        out(json.dumps(example, ensure_ascii=False, indent=2))
        out("```")
        out("")
    out("Состав проекта описан в `tests/fixtures/acceptance/README.md`.")
    out("")
    out("## Покрытие реестра `apply`")
    out("")
    def operations(count: int) -> str:
        """Число с винительным падежом слова «операция»: 1 операцию, 2 операции, 5 операций."""
        if count % 10 == 1 and count % 100 != 11:
            word = "операцию"
        elif count % 10 in (2, 3, 4) and count % 100 not in (12, 13, 14):
            word = "операции"
        else:
            word = "операций"
        return f"**{count}** {word}"

    covered_count = len(registry) - len(uncovered)
    out(
        f"Закрытый реестр содержит {operations(len(registry))}; сценарии покрывают "
        f"{operations(covered_count)}. "
        "Операция без сценария — первая кандидатура для новой задачи."
    )
    out("")
    families: dict[str, list[tuple[str, str, str, str]]] = OrderedDict()
    for entry in registry:
        families.setdefault(entry[1], []).append(entry)
    for family, entries in families.items():
        out(f"### {FAMILY_TITLES.get(family, family)}")
        out("")
        out("| Операция | Аргументы | Сценарии |")
        out("| --- | --- | --- |")
        for op, _, _, args in entries:
            ids = op_scenarios.get(op, [])
            covered = ", ".join(ids) if ids else "**не покрыто — предложите задачу**"
            out(
                f"| `{op}` | {ARGS_TITLES.get(args, f'`{args}`')} | {covered} |"
            )
        out("")
    out("## Покрытие профилей `check`")
    out("")
    out("| Профиль | Сценарии |")
    out("| --- | --- |")
    for profile in profiles:
        ids = profile_scenarios.get(profile, [])
        out(f"| `{profile}` | {', '.join(ids) if ids else '**не покрыто — предложите задачу**'} |")
    out("")
    out("## Инструменты в проводах")
    out("")
    out("| Инструмент | Сценариев |")
    out("| --- | ---: |")
    for tool in sorted(tool_scenarios, key=lambda name: (-len(tool_scenarios[name]), name)):
        out(f"| `{tool}` | {len(tool_scenarios[tool])} |")
    out("")
    out("## Каталог сценариев")
    out("")
    areas: dict[str, list[dict]] = OrderedDict()
    for scenario in scenarios:
        areas.setdefault(scenario["area"], []).append(scenario)
    out("Области: " + " · ".join(f"{name} ({len(items)})" for name, items in areas.items()))
    out("")
    for name, items in areas.items():
        out(f"### {name}")
        out("")
        out("| № | Вид | Задача | Профиль | Вызовы | Классы шагов |")
        out("| --- | --- | --- | --- | --- | --- |")
        for scenario in items:
            wire = "<br>".join(step_wire(step) for step in scenario["wire"])
            classes = "<br>".join(step_classes(step) for step in scenario["wire"])
            task = scenario["task"].replace("|", "\\|")
            execution = scenario.get("profile", "source")
            if scenario.get("driver"):
                execution += "/" + scenario["driver"]
            kind = storage.KINDS[storage.kind(scenario)]
            out(f"| {scenario['id']} | {kind} | {task} | `{execution}` | {wire} | {classes} |")
        out("")
    return "\n".join(line.rstrip() for line in lines).rstrip("\n") + "\n"


def render_document() -> str:
    registry, implemented = load_apply_registry()
    return render(load_corpus(), registry, implemented, load_check_validators())


INLINE = re.compile(r"`([^`]+)`|\*\*(.+?)\*\*|\[([^\]]+)\]\(([^)\s]+)\)|<br>")
SCENARIO_ROW = re.compile(r"S[0-9]{3}|S-[1-9][0-9]*-[a-z0-9-]+")


def inline_html(text: str) -> str:
    """The inline Markdown the renderer emits: code, bold, links and `<br>`."""
    parts, position = [], 0
    for match in INLINE.finditer(text):
        parts.append(html.escape(text[position:match.start()], quote=False))
        code, bold, label, url = match.groups()
        if code is not None:
            parts.append(f"<code>{html.escape(code, quote=False)}</code>")
        elif bold is not None:
            parts.append(f"<strong>{inline_html(bold)}</strong>")
        elif label is not None:
            parts.append(f'<a href="{html.escape(url)}">{inline_html(label)}</a>')
        else:
            parts.append("<br>")
        position = match.end()
    parts.append(html.escape(text[position:], quote=False))
    return "".join(parts)


def table_cells(line: str) -> list[str]:
    return [cell.strip().replace("\\|", "|") for cell in re.split(r"(?<!\\)\|", line.strip())[1:-1]]


def render_html(markdown: str, stylesheet: str = "") -> str:
    """Render the registry Markdown as a standalone page.

    Only the subset `render` emits is understood: headings, paragraphs,
    pipe tables, ordered lists, fenced code and the leading comment.  A row
    of the catalogue carries its scenario id as an anchor, so
    `acceptance-scenarios.html#S047` points at the scenario."""
    lines = markdown.split("\n")
    body: list[str] = []
    index = 0
    title = ""
    while index < len(lines):
        line = lines[index]
        if not line.strip():
            index += 1
        elif line.startswith("<!--"):
            while "-->" not in lines[index]:
                index += 1
            index += 1
        elif line.startswith("```"):
            index += 1
            code = []
            while not lines[index].startswith("```"):
                code.append(lines[index])
                index += 1
            index += 1
            body.append("<pre><code>" + html.escape("\n".join(code), quote=False) + "</code></pre>")
        elif line.startswith("#"):
            level = len(line) - len(line.lstrip("#"))
            text = line[level:].strip()
            title = title or text
            body.append(f"<h{level}>{inline_html(text)}</h{level}>")
            index += 1
        elif line.startswith("|"):
            header = table_cells(line)
            index += 2
            rows = []
            while index < len(lines) and lines[index].startswith("|"):
                cells = table_cells(lines[index])
                anchor = f' id="{cells[0]}"' if header[0] == "№" and SCENARIO_ROW.fullmatch(cells[0]) else ""
                rows.append(f"<tr{anchor}>" + "".join(f"<td>{inline_html(cell)}</td>" for cell in cells) + "</tr>")
                index += 1
            body.append(
                "<table><thead><tr>" + "".join(f"<th>{inline_html(cell)}</th>" for cell in header)
                + "</tr></thead><tbody>" + "".join(rows) + "</tbody></table>"
            )
        elif re.match(r"[0-9]+\. ", line):
            items = []
            while index < len(lines) and re.match(r"[0-9]+\. ", lines[index]):
                item = [lines[index].split(". ", 1)[1]]
                index += 1
                while index < len(lines) and lines[index].startswith("   "):
                    item.append(lines[index].strip())
                    index += 1
                items.append("<li>" + inline_html(" ".join(item)) + "</li>")
            body.append("<ol>" + "".join(items) + "</ol>")
        else:
            paragraph = [line]
            index += 1
            # A continuation line may start with inline code; only a block
            # opener ends the paragraph.
            while index < len(lines) and lines[index].strip() and not re.match(
                r"#|\||```|<!--|[0-9]+\. ", lines[index]
            ):
                paragraph.append(lines[index])
                index += 1
            body.append("<p>" + inline_html(" ".join(paragraph)) + "</p>")
    style = stylesheet + """
  .registry { max-width: var(--content, 1080px); margin: 0 auto; padding: 24px 16px 64px; }
  .registry table { border-collapse: collapse; width: 100%; margin: 12px 0 24px; font-size: 14px; }
  .registry th, .registry td { border: 1px solid var(--line, #D8DEE8); padding: 6px 8px; vertical-align: top; text-align: left; }
  .registry .scroll { overflow-x: auto; }
  .registry tr:target { background: var(--accent, #93C5FD); }
  .registry pre { overflow-x: auto; }
"""
    tables = "\n".join(
        f'<div class="scroll">{block}</div>' if block.startswith("<table") else block for block in body
    )
    return (
        "<!doctype html>\n<html lang=\"ru\">\n<head>\n<meta charset=\"utf-8\">\n"
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n"
        f"<title>{html.escape(title)}</title>\n<style>{style}</style>\n</head>\n"
        f"<body>\n<main class=\"registry\">\n{tables}\n</main>\n</body>\n</html>\n"
    )


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--html", action="store_true", help="render the standalone HTML page")
    parser.add_argument("--out", type=Path, help="where to write; stdout by default")
    args = parser.parse_args(argv)
    rendered = render_document()
    if args.html:
        rendered = render_html(rendered)
    if args.out:
        args.out.write_text(rendered, encoding="utf-8")
        print(f"wrote {args.out}")
        return 0
    sys.stdout.write(rendered)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
