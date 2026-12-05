#!/usr/bin/env python3
"""Generate the root-kind coverage matrix (read / creation / address / check).

Example: generate-kind-coverage.py --address-report .session-temp/addresses.json
The address input is produced by generate-address-coverage.py --native-only.
Without that input, address cells retain no evidence. --check validates a saved
slice against current declarations and its evidence inputs. This measures the
selected corpus contracts. --markdown renders the table published in docs.
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import re
import runpy
import sys
import xml.etree.ElementTree as ET

REPO = Path(__file__).resolve().parents[2]
KIND_REGISTRY = runpy.run_path(str(REPO / "scripts/ci/check-kind-lists.py"))
DECLARATIONS = KIND_REGISTRY["declared"]
ADDRESS = runpy.run_path(str(REPO / "scripts/dev/generate-address-coverage.py"))
PUBLICATION = runpy.run_path(str(REPO / "scripts/dev/kind_coverage_publication.py"))
SCENARIOS = tuple(f"S-2994-{name}-create" for name in (
    "configurator-kinds", "declared-kinds", "descriptor-kinds", "queue",
)) + ("S-3244-external-data-source-writer", "S-3386-approval-objects-create")
READ_SELECTIONS = (
    ("S-1568-identity-metadata-facts", "CommonPicture", 8, "/data/props/Synonym"),
    ("S-1568-identity-metadata-facts", "FilterCriterion", 12, "/data/props/Type"),
    ("S-1568-identity-metadata-facts", "IntegrationService", 28, "/data/props/Synonym"),
    ("S-3097-role-comment-subsystem-help", "Role", 2, "/data/props/Comment"),
    ("S-3097-role-comment-subsystem-help", "Subsystem", 8, "/data/props/IncludeHelpInContents"),
    ("S-3098-xdto-synonym", "XDTOPackage", 1, "/data/props/Synonym"),
)
CHECK_SELECTIONS = (
    ("S-1507-nested-subsystem-check", "Subsystem", 3,
     "main:Subsystem.Parent", "subsystem", "passed", {"/data/at": "main:Subsystem.Parent"}),
    ("S347", "DocumentJournal", 2, "main:DocumentJournal.WarningJournal", "meta", "warning", {}),
    ("S-1370-legacy-inline-warning", "Catalog", 2, "main:Catalog.Editable", "meta", "warning",
     {"/data/status": "passed", "/data/diagnosticCount": 2}),
    ("S-1627-constant-family-typeset", "Constant", 33, "main:Constant.ForeignFamily", "meta", "failed",
     {"/data/diagnostics/0/code": "validation_failed", "/data/diagnostics/0/severity": "error",
      "/data/diagnostics/0/field": "details.type"}),
    ("S-1663-metadata-edit-type", "InformationRegister", 31,
     "main:InformationRegister.History", "meta", "passed", {"/data/diagnosticCount": 1}),
)
WIRE_CHECKS = (
    ("S-1603-turnover-standard-attributes", "AccumulationRegister", 2, "main:AccumulationRegister.Остатки", "meta"),
    ("S339", "CommonModule", 1, "main:CommonModule.Пример", "bsl"),
    ("S222", "Document", 2, "main:Document.АктОбУничтоженииПерсональныхДанных", "meta"),
    ("S-1721-properties-publication", "Enum", 20, "main:Enum.LanguageAware", "meta"),
    ("S-1413-event-source-order", "EventSubscription", 18, "main:EventSubscription.CorpusEventSubscription", "meta"),
    ("S264", "Report", 1, "main:Report.АнализВерсийОбъектов", "meta"),
    ("S-1860-role-local-eol", "Role", 8, "main:Role.Reader", "role"),
    ("S-1721-xdto-agent", "XDTOPackage", 8, "main:XDTOPackage.EnterpriseData_1_17_3", "xdto"),
)
OBJECT_CHECKS = (
    ("S-3387-application-object-check", "AccountingRegister", 1, "main:AccountingRegister.Бухгалтерский",
     "meta", "passed",
     {"/data/diagnosticCount": 1,
      "/data/diagnostics/0/metadataPath": "AccountingRegister.Бухгалтерский",
      "/data/diagnostics/0/validator": "meta",
      "/data/diagnostics/0/code": "validation_warning",
      "/data/diagnostics/0/severity": "warning",
      "/data/diagnostics/0/field": "properties"}),
    ("S-3387-application-object-check", "BusinessProcess", 2, "main:BusinessProcess.Approval",
     "meta", "passed",
     {"/data/diagnosticCount": 0}),
    ("S-3387-application-object-check", "CalculationRegister", 3, "main:CalculationRegister.Начисления",
     "meta", "passed",
     {"/data/diagnosticCount": 1,
      "/data/diagnostics/0/metadataPath": "CalculationRegister.Начисления",
      "/data/diagnostics/0/validator": "meta",
      "/data/diagnostics/0/code": "validation_warning",
      "/data/diagnostics/0/severity": "warning",
      "/data/diagnostics/0/field": "properties"}),
    ("S-3387-application-object-check", "ChartOfAccounts", 4, "main:ChartOfAccounts.Хозрасчетный",
     "meta", "passed",
     {"/data/diagnosticCount": 0}),
    ("S-3387-application-object-check", "ChartOfCalculationTypes", 5, "main:ChartOfCalculationTypes.ВидыРасчета",
     "meta", "passed",
     {"/data/diagnosticCount": 0}),
    ("S-3387-application-object-check", "ChartOfCharacteristicTypes", 6, "main:ChartOfCharacteristicTypes.Codes",
     "meta", "passed",
     {"/data/diagnosticCount": 0}),
    ("S-3387-application-object-check", "DataProcessor", 7, "main:DataProcessor.Обработка",
     "meta", "passed",
     {"/data/diagnosticCount": 0}),
    ("S-3387-application-object-check", "DocumentNumerator", 8, "main:DocumentNumerator.Sales",
     None, "readable",
     {"/data/diagnosticCount": 0}),
    ("S-3387-application-object-check", "ExchangePlan", 9, "main:ExchangePlan.Codes",
     "meta", "passed",
     {"/data/diagnosticCount": 1,
      "/data/diagnostics/0/metadataPath": "ExchangePlan.Codes",
      "/data/diagnostics/0/validator": "meta",
      "/data/diagnostics/0/code": "validation_warning",
      "/data/diagnostics/0/severity": "warning",
      "/data/diagnostics/0/field": "standardAttributes"}),
    ("S-3387-application-object-check", "ExternalDataSource", 10, "main:ExternalDataSource.AllKindsExternalSource",
     None, "readable",
     {"/data/diagnosticCount": 0}),
    ("S-3387-application-object-check", "FilterCriterion", 11, "main:FilterCriterion.Probe",
     None, "readable",
     {"/data/diagnosticCount": 0}),
    ("S-3387-application-object-check", "Sequence", 12, "main:Sequence.Probe",
     None, "readable",
     {"/data/diagnosticCount": 0}),
    ("S-3387-application-object-check", "Task", 13, "main:Task.Work",
     "meta", "passed",
     {"/data/diagnosticCount": 0}),
    ("S-3388-addressed-common-kinds", "Bot", 1, "main:Bot.AllKindsBot",
     None, "readable",
     {"/data/diagnosticCount": 0}),
    ("S-3388-addressed-common-kinds", "CommandGroup", 2, "main:CommandGroup.Probe",
     "meta", "passed",
     {"/data/diagnosticCount": 0}),
    ("S-3388-addressed-common-kinds", "CommonAttribute", 3, "main:CommonAttribute.Probe",
     None, "readable",
     {"/data/diagnosticCount": 0}),
    ("S-3388-addressed-common-kinds", "CommonCommand", 4, "main:CommonCommand.Probe",
     None, "readable",
     {"/data/diagnosticCount": 0}),
    ("S-3388-addressed-common-kinds", "CommonForm", 5, "main:CommonForm.MainA",
     "form", "passed",
     {"/data/diagnosticCount": 0}),
    ("S-3388-addressed-common-kinds", "CommonPicture", 6, "main:CommonPicture.Probe",
     None, "readable",
     {"/data/diagnosticCount": 0}),
    ("S-1566-common-template-read-check", "CommonTemplate", 9, "main:CommonTemplate.Print",
     "mxl", "passed",
     {"/data/diagnosticCount": 0}),
    ("S-3388-addressed-common-kinds", "DefinedType", 7, "main:DefinedType.Inner",
     "meta", "passed",
     {"/data/diagnosticCount": 0}),
    ("S-3388-addressed-common-kinds", "FunctionalOption", 8, "main:FunctionalOption.ByConstant",
     None, "readable",
     {"/data/diagnosticCount": 0}),
    ("S-3388-addressed-common-kinds", "FunctionalOptionsParameter", 9, "main:FunctionalOptionsParameter.Probe",
     None, "readable",
     {"/data/diagnosticCount": 0}),
    ("S-3388-addressed-common-kinds", "HTTPService", 10, "main:HTTPService.ПроверкаСвязи",
     "meta", "passed",
     {"/data/diagnosticCount": 0}),
    ("S-3388-addressed-common-kinds", "IntegrationService", 11, "main:IntegrationService.Probe",
     None, "readable",
     {"/data/diagnosticCount": 0}),
    ("S-3388-addressed-common-kinds", "Language", 12, "main:Language.Русский",
     None, "readable",
     {"/data/diagnosticCount": 0}),
    ("S-3388-palette-color-check", "PaletteColor", 1, "main:PaletteColor.Probe",
     None, "readable",
     {"/data/diagnosticCount": 0}),
    ("S-3388-queue-check", "Queue", 1, "main:Queue.Probe",
     None, "readable",
     {"/data/diagnosticCount": 0}),
    ("S-3388-addressed-common-kinds", "ScheduledJob", 13, "main:ScheduledJob.KeyProbe",
     "meta", "passed",
     {"/data/diagnosticCount": 0}),
    ("S-3388-addressed-common-kinds", "SessionParameter", 14, "main:SessionParameter.SessionProbe",
     None, "readable",
     {"/data/diagnosticCount": 0}),
    ("S-3388-addressed-common-kinds", "SettingsStorage", 15, "main:SettingsStorage.Probe",
     None, "readable",
     {"/data/diagnosticCount": 0}),
    ("S-3388-addressed-common-kinds", "Style", 16, "main:Style.Probe",
     None, "readable",
     {"/data/diagnosticCount": 0}),
    ("S-3388-addressed-common-kinds", "StyleItem", 17, "main:StyleItem.Probe",
     None, "readable",
     {"/data/diagnosticCount": 0}),
    ("S-1662-wsreference-location-url", "WSReference", 10, "main:WSReference.Probe",
     None, "readable",
     {}),
    ("S-3388-addressed-common-kinds", "WebService", 18, "main:WebService.ОбменДанными",
     "meta", "passed",
     {"/data/diagnosticCount": 0}),
    ("S-3388-addressed-common-kinds", "WebSocketClient", 19, "main:WebSocketClient.AllKindsWebSocketClient",
     None, "readable",
     {"/data/diagnosticCount": 0}),
)
SCENARIO_DIR = Path("tests/fixtures/acceptance/scenarios")
MANIFEST_DIR = Path("tests/fixtures/acceptance/scenario-manifest")
ROOT_TEST = "native_configuration_root_address_table_matches_published_branches"
ROOT_TEST_FILE = "crates/unica-coder/src/infrastructure/v13_read/tests/address_coverage.rs"
COLUMNS = ("read", "write", "address", "check")


def canonical(value: object) -> str:
    return json.dumps(value, ensure_ascii=False, sort_keys=True)


def root_kinds(repo: Path) -> list[str]:
    kinds, errors = DECLARATIONS(repo)
    if errors:
        raise ValueError("; ".join(errors))
    roots = sorted(kind.tag for kind in kinds if kind.root)
    if not roots:
        raise ValueError("root-kind registry is empty")
    return roots


def root_object_address(at: str, kind: str) -> re.Match | None:
    if not isinstance(at, str):
        return None
    return re.fullmatch(rf"([^:\r\n]+):{re.escape(kind)}\.([^.\\\r\n]+)", at)


def confirms_object_read(assertions: list[dict], kind: str, at: str) -> bool:
    for assertion in assertions:
        pointer = assertion.get("pointer", "")
        if (pointer == "/data/kind" and assertion.get("eq") == kind
                or pointer == "/data/at" and assertion.get("eq") == at
                or pointer.startswith("/data/props/") and pointer != "/data/props/"
                and "eq" in assertion and assertion["eq"] is not None):
            return True
    return False


def load_scenario(repo: Path, scenario: str) -> tuple[Path, dict]:
    path = SCENARIO_DIR / f"{scenario}.json"
    data = json.loads((repo / path).read_text(encoding="utf-8"))
    manifest = (repo / MANIFEST_DIR / f"{scenario}.steps").read_text().splitlines()
    if data["id"] != scenario or [step["tool"] for step in data["wire"]] != manifest:
        raise ValueError(f"invalid scenario/step manifest: {path}")
    return path, data


def creation_evidence(repo: Path, roots: list[str], scenarios: tuple[str, ...]) -> dict:
    evidence = {kind: [] for kind in roots}
    for scenario in scenarios:
        path, data = load_scenario(repo, scenario)
        wire = data["wire"]
        found = False
        for prepare, step in enumerate(wire):
            if step["tool"] != "unica.apply" or step.get("expect") != ["ok"]:
                continue
            args = step.get("args", {})
            ops = args.get("ops", [])
            creates = [(i, op) for i, op in enumerate(ops) if op.get("op") == "object.create"]
            if not creates:
                continue
            owner = args.get("at", "")
            captures = [name for name, value in step.get("captures", {}).items()
                        if value == {"pointer": "/data/executionToken"}]
            if not re.fullmatch(r"[^:]+:Configuration", owner) or len(captures) != 1:
                raise ValueError(f"object.create lacks a root/token witness: {path}:{prepare + 1}")
            capture = captures[0]
            execute = None
            for index in range(prepare + 1, len(wire)):
                candidate = wire[index]
                if capture in candidate.get("captures", {}):
                    break
                if (candidate["tool"] == "unica.apply"
                        and candidate.get("args") == {"executionToken": f"$capture.{capture}"}
                        and candidate.get("expect") == ["ok"]):
                    execute = index
                    break
            if execute is None:
                raise ValueError(f"object.create is only prepared, not executed: {path}:{prepare + 1}")
            for operation, op in creates:
                values = op["args"]["values"]
                kind, name = values["kind"], values["name"]
                if kind not in evidence:
                    raise ValueError(f"unregistered root kind {kind!r} in {path}")
                escaped = name.replace("\\", "\\\\").replace(".", "\\.")
                at = f"{owner.split(':')[0]}:{kind}.{escaped}"
                views = [index for index in range(execute + 1, len(wire))
                         if wire[index]["tool"] == "unica.view"
                         and wire[index].get("args", {}).get("at") == at
                         and wire[index].get("expect") == ["ok"]
                         and confirms_object_read(wire[index].get("assertions", []), kind, at)]
                if not views:
                    raise ValueError(f"no asserted view after object.create: {path}:{at}")
                for view in views:
                    for assertion in wire[view]["assertions"]:
                        expected = {"/data/kind": kind, "/data/at": at}
                        if (assertion.get("pointer") in expected
                                and assertion.get("eq") != expected[assertion["pointer"]]):
                            raise ValueError(f"view asserts another object: {path}:{view + 1}")
                    evidence[kind].append({
                        "scenario": path.as_posix(), "declared_formats": data["formats"],
                        "workspace": data["workspace"], "at": at,
                        "prepare_step": prepare + 1, "operation_index": operation + 1,
                        "execute_step": execute + 1, "view_step": view + 1,
                    })
                    found = True
        if not found:
            raise ValueError(f"scenario has no executed creation/read evidence: {path}")
    return evidence


def read_evidence(repo: Path, roots: list[str], selections: tuple) -> dict:
    evidence = {kind: [] for kind in roots}
    for scenario, kind, view_step, pointer in selections:
        if kind not in evidence:
            raise ValueError(f"unregistered read kind: {kind}")
        path, data = load_scenario(repo, scenario)
        wire = data["wire"]
        if not 1 <= view_step <= len(wire):
            raise ValueError(f"invalid read step: {path}:{view_step}")
        view = wire[view_step - 1]
        if view["tool"] != "unica.view" or view.get("expect") != ["ok"]:
            raise ValueError(f"read witness is not a successful view: {path}:{view_step}")
        at = view.get("args", {}).get("at", "")
        capture = None
        producer = None
        if at.startswith("$capture."):
            name = at.removeprefix("$capture.")
            # The most recent binding wins, including a malformed binding.
            for index in range(view_step - 2, -1, -1):
                if name in wire[index].get("captures", {}):
                    producer = wire[index]
                    binding = producer["captures"][name]
                    address_pointer = binding.get("pointer")
                    assertions = [a for a in producer.get("assertions", [])
                                  if a.get("pointer") == address_pointer and "eq" in a]
                    if (producer["tool"] != "unica.view" or producer.get("expect") != ["ok"]
                            or not isinstance(address_pointer, str)
                            or not re.fullmatch(r"/data/items/(0|[1-9]\d*)/at", address_pointer)
                            or len(assertions) != 1 or not isinstance(assertions[0]["eq"], str)):
                        raise ValueError(f"capture has no asserted list address: {path}:{name}")
                    at = assertions[0]["eq"]
                    capture = {"name": name, "producer_step": index + 1,
                               "pointer": address_pointer, "assertion": assertions[0]}
                    break
            if capture is None:
                raise ValueError(f"unresolved read address capture: {path}:{name}")
        address = root_object_address(at, kind)
        if address is None:
            raise ValueError(f"read address is not a root object of {kind}: {path}:{at}")
        if producer is not None and producer.get("args", {}).get("at") != f"{address[1]}:{kind}":
            raise ValueError(f"capture belongs to another list: {path}:{at}")
        assertions = view.get("assertions", [])
        fields = [a for a in assertions if a.get("pointer") == pointer and "eq" in a]
        if not pointer.startswith("/data/props/") or len(fields) != 1:
            raise ValueError(f"read has no confirming data assertion: {path}:{view_step}:{pointer}")
        if any(a.get("pointer") == "/data/kind" and a.get("eq") != kind for a in assertions):
            raise ValueError(f"read asserts another kind: {path}:{view_step}")
        evidence[kind].append({
            "scenario": path.as_posix(), "declared_formats": data.get("formats"),
            "workspace": data["workspace"], "at": at, "view_step": view_step,
            "assertion": fields[0], "address_capture": capture,
        })
    return evidence


def require_result_assertions(assertions: list[dict], required: dict, label: Path) -> None:
    for pointer, value in required.items():
        actual = [a for a in assertions if a.get("pointer") == pointer]
        # JSON equality also distinguishes an integer diagnostic count from true.
        if canonical(actual) != canonical([{"pointer": pointer, "eq": value}]):
            raise ValueError(f"check has no exact result/validator assertion: {label}:{pointer}")


def check_evidence(repo: Path, roots: list[str], selections: tuple, *, wire_contract: bool = False) -> dict:
    evidence = {kind: [] for kind in roots}
    for scenario, kind, check_step, at, validator, outcome, extra_assertions in selections:
        if kind not in evidence or root_object_address(at, kind) is None:
            raise ValueError(f"check target is not a registered root object of {kind}: {at}")
        path, data = load_scenario(repo, scenario)
        if not 1 <= check_step <= len(data["wire"]):
            raise ValueError(f"invalid check step: {path}:{check_step}")
        step = data["wire"][check_step - 1]
        args = step.get("args", {})
        requested = args.get("at")
        capture = re.fullmatch(r"\$capture\.([\w-]+)", requested) if isinstance(requested, str) else None
        producer = next((earlier for earlier in reversed(data["wire"][:check_step - 1])
                         if capture[1] in earlier.get("captures", {})), None) if capture else None
        binding = producer["captures"][capture[1]].get("pointer") if producer else None
        captured_address = (isinstance(binding, str)
                            and re.fullmatch(r"/data(?:/items/(0|[1-9]\d*))?/at", binding)
                            and producer["tool"] == "unica.view" and producer.get("expect") == ["ok"])
        if (step["tool"] != "unica.check" or step.get("expect") != ["ok"] or set(args) != {"at"}
                or (requested != at and not captured_address)):
            raise ValueError(f"check witness must target the exact object: {path}:{check_step}")
        if outcome not in {"passed", "failed", "warning", "readable"}:
            raise ValueError(f"unsupported check outcome: {outcome}")
        if (outcome == "readable") != (validator is None):
            raise ValueError(f"validator does not match check outcome: {path}:{check_step}")
        status = "passed" if outcome == "warning" else outcome
        validators = [] if validator is None else [validator]
        assertions = step.get("assertions", [])
        for metadata, pointer, expected in (("status", "/data/status", status),
                                            ("validators", "/data/validators", validators)):
            if metadata in step and canonical(step[metadata]) != canonical(expected):
                raise ValueError(f"conflicting check {metadata}: {path}:{check_step}")
            asserted = any(a.get("pointer") == pointer for a in assertions)
            if asserted:
                require_result_assertions(assertions, {pointer: expected}, path)
            if wire_contract and metadata not in step:
                raise ValueError(f"missing wire check {metadata}: {path}:{check_step}")
            if outcome == "warning" and metadata not in step and not asserted:
                raise ValueError(f"unconfirmed warning {metadata}: {path}:{check_step}")
        required_assertions = dict(extra_assertions)
        if outcome in {"passed", "failed", "readable"} and not wire_contract:
            required_assertions.update({"/data/status": outcome, "/data/validators": validators})
        # Exact named requests bind the direct cases. A response address, when
        # asserted, must agree; Subsystem separately requires its presence.
        if captured_address or any(a.get("pointer") == "/data/at" for a in assertions):
            required_assertions["/data/at"] = at
        require_result_assertions(assertions, required_assertions, path)
        if outcome == "warning":
            required = {"metadataPath": at.split(":", 1)[1], "validator": validator,
                        "code": "validation_warning", "severity": "warning"}
            diagnostics = [a for a in assertions if a.get("pointer") == "/data/diagnostics"
                           and ("contains" in a or "eq" in a)]
            if not diagnostics:
                raise ValueError(f"check has no asserted warning: {path}:{check_step}")
            observed = set()
            for assertion in diagnostics:
                values = [assertion["contains"]] if "contains" in assertion else assertion["eq"]
                matching = []
                if isinstance(values, list):
                    matching = [item for item in values if isinstance(item, dict)
                                and all(item.get(k) == v for k, v in required.items())]
                if not matching:
                    raise ValueError(f"check warning has another object/validator/result: {path}:{check_step}")
                observed.update(canonical(item) for item in matching)
            count = extra_assertions.get("/data/diagnosticCount")
            if count is not None and len(observed) != count:
                raise ValueError(f"check warning count lacks distinct diagnostic assertions: {path}:{check_step}")
        evidence[kind].append({
            "scenario": path.as_posix(), "workspace": data.get("workspace"),
            "declared_formats": data.get("formats"), "at": at, "check_step": check_step,
            "validator": validator, "outcome": outcome, "assertions": assertions,
        })
    return evidence


def repository_file(repo: Path, relative: str) -> None:
    path = Path(relative)
    if path.is_absolute() or ".." in path.parts or not (repo / path).is_file():
        raise ValueError(f"invalid evidence source: {relative!r}")


def described_lines(repo: Path) -> list[str]:
    source = (repo / "crates/unica-source-contract/src/format_identity.rs").read_text()
    table = re.search(r"pub const DESCRIBED_PLATFORM_LINES\s*:[^=]+?=\s*&\[(.*?)\];", source, re.S)
    if table is None:
        raise ValueError("canonical DESCRIBED_PLATFORM_LINES is missing")
    entry = re.compile(r'\(\s*PlatformLine::new\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)\s*\)\s*,\s*"([^"]+)"\s*\)')
    entries = entry.findall(table[1])
    if not entries or entry.sub("", table[1]).strip(" \r\n\t,"):
        raise ValueError("unsupported DESCRIBED_PLATFORM_LINES declaration")
    lines = []
    for major, minor, release, label in entries:
        if ADDRESS["line_number"](label) != tuple(map(int, (major, minor, release))) or label in lines:
            raise ValueError("invalid canonical platform line")
        lines.append(label)
    return lines


def root_requirements(repo: Path, roots: list[str]) -> dict:
    since = {}
    for path in sorted((repo / KIND_REGISTRY["DECLARATIONS"]).glob("*.rs")):
        text = path.read_text()
        tag = KIND_REGISTRY["TAG"].search(text)[1]
        if tag not in roots:
            continue
        introduction = re.search(r"\bsince\s*:\s*Some\(\s*\[\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)\s*,?\s*\]\s*\)", text)
        if introduction:
            since[tag] = ".".join(introduction.groups())
        elif re.search(r"\bsince\s*:", text) and not re.search(r"\bsince\s*:\s*None\b", text):
            raise ValueError(f"unsupported introduction declaration: {path}")
        else:
            since[tag] = None
    requirements = {}
    for line in described_lines(repo):
        for kind in roots:
            key = {"line": line, "source_kind": "configuration", "role": None, "branch": kind,
                   "owner_shape": [{"kind": "Configuration", "named": False, "role": None}]}
            introduced = since[kind]
            requirement = {"kind": "address"}
            if introduced and ADDRESS["line_number"](line) < ADDRESS["line_number"](introduced):
                requirement = {"kind": "introduced_in", "line": introduced}
            record = {"schema_version": 1, "record_type": "required", "key": key, "requirement": requirement}
            ADDRESS["validate_required_record"](record, ADDRESS["ROOT_KEYS_SHARD"])
            requirements[ADDRESS["structural_key"](key)] = (ADDRESS["ROOT_KEYS_SHARD"], record)
    return requirements


def registered_root_address(repo: Path, kind: str, at: str, origin: str) -> None:
    if at == f"main:{kind}":
        return
    address = root_object_address(at, kind)
    if address is None or address[1] != "main":
        raise ValueError(f"root evidence addresses a descendant or another kind: {at}")
    name = address[2]
    for directory in (repo / origin).parents:
        if directory == repo.parent:
            break
        configuration = directory / "Configuration.xml"
        if not configuration.is_file():
            continue
        root = ET.parse(configuration).getroot()
        owners = [root] if root.tag.rsplit("}", 1)[-1] == "Configuration" else [
            node for node in root if node.tag.rsplit("}", 1)[-1] == "Configuration"]
        if not owners:
            continue
        if len(owners) != 1:
            raise ValueError(f"ambiguous Configuration owner: {configuration}")
        namespace = owners[0].tag.removesuffix("Configuration")
        children = owners[0].find(f"{namespace}ChildObjects")
        registrations = [] if children is None else children.findall(f"{namespace}{kind}")
        if sum((node.text or "").strip() == name for node in registrations) != 1:
            raise ValueError(f"root object is not uniquely registered: {at} in {configuration}")
        return
    raise ValueError(f"root evidence has no containing Configuration registration: {at}")


def address_evidence(repo: Path, roots: list[str], report: dict | None) -> tuple[dict, dict]:
    positive = {kind: [] for kind in roots}
    observations = {kind: [] for kind in roots}
    if report is None:
        return positive, observations
    if type(report.get("schema_version")) is not int or report["schema_version"] != 1:
        raise ValueError("unsupported address report schema")
    requirements = root_requirements(repo, roots)
    groups = {}
    producers = {}
    test_root = repo / "crates/unica-coder/src/infrastructure/v13_read/tests"
    for path in sorted(test_root.rglob("*.rs")):
        for name in re.findall(r"\bfn\s+(\w+)\s*\(", path.read_text()):
            if name in ADDRESS["NATIVE_SHARDS"]:
                if name in producers:
                    raise ValueError(f"ambiguous address evidence test: {name}")
                producers[name] = path.relative_to(repo).as_posix()
    seen = set()
    present = set()
    for row in report["rows"]:
        key = row["key"]
        if (key["source_kind"] != "configuration" or key["role"] is not None
                or key["owner_shape"] != [{"kind": "Configuration", "named": False, "role": None}]
                or key["branch"] not in positive):
            continue
        structural = ADDRESS["structural_key"](key)
        if structural in seen:
            raise ValueError("duplicate root address row")
        seen.add(structural)
        kind = key["branch"]
        if structural not in requirements:
            raise ValueError(f"root address is outside the described line/kind pairs: {key}")
        groups[structural] = row
        requirement = requirements[structural][1]["requirement"]
        expected_reason = None if requirement["kind"] == "address" else requirement
        if not row["witnesses"]:
            raise ValueError(f"root address row has no witness: {kind}")
        for witness in row["witnesses"]:
            # Reuse the address map's native producers, while keeping only
            # Configuration-root keys. Child/extension evidence stays out.
            producer = witness["test_case"]
            if producer not in producers:
                raise ValueError(f"invalid root address evidence test: {producer}")
            ADDRESS["validate_record"]({"schema_version": 1, "record_type": "evidence",
                                        "key": key, "witness": witness}, producer)
            repository_file(repo, witness["origin"])
            if witness["owner"] != "main:Configuration":
                raise ValueError("root address witness has another owner")
            if canonical(witness["reason"]) != canonical(expected_reason):
                raise ValueError(f"root witness contradicts the line/kind requirement: {key}")
            if witness["reason"] is None:
                registered_root_address(repo, kind, witness["at"], witness["origin"])
            item = {"key": key, "witness": witness, "test_file": producers[producer]}
            target = observations if witness["reason"] is not None else positive
            target[kind].append(item)
        present.add(kind)
    if missing := set(roots) - present:
        raise ValueError(f"address report lacks root rows: {', '.join(sorted(missing))}")
    ADDRESS["check_required_keys"](requirements, groups, native_only=True)
    return positive, observations


def cell(evidence: list[dict]) -> dict:
    return {"status": "evidenced" if evidence else "no_evidence",
            "evidence": sorted(evidence, key=canonical)}


def named_root_reads(kind: str, addresses: list[dict]) -> list[dict]:
    return [item for item in addresses if item["witness"]["test_case"] == ROOT_TEST
            and item["witness"]["level"] == "roundtrip" and root_object_address(item["witness"]["at"], kind)]


def generate_report(repo: Path = REPO, address_report: dict | None = None,
                    scenarios: tuple[str, ...] = SCENARIOS,
                    read_selections: tuple = READ_SELECTIONS,
                    check_selections: tuple = CHECK_SELECTIONS) -> dict:
    roots = root_kinds(repo)
    creations = creation_evidence(repo, roots, scenarios)
    reads = read_evidence(repo, roots, read_selections)
    checks = check_evidence(repo, roots, check_selections)
    addresses, observations = address_evidence(repo, roots, address_report)
    rows = [{"kind": kind, "read": cell(creations[kind] + reads[kind]), "write": cell(creations[kind]),
             "address": {**cell(addresses[kind]), "absence_observations": sorted(
                 observations[kind], key=canonical)}, "check": cell(checks[kind])} for kind in roots]
    return {
        "schema_version": 1,
        "scope": {
            "write_operation": "object.create", "scenarios": list(scenarios),
            "read_only_scenarios": sorted({selection[0] for selection in read_selections}),
            "check_scenarios": sorted({selection[0] for selection in check_selections}),
            "corpus_evidence": "References to existing asserted corpus steps; no new execution implied.",
            "declared_formats": "Scenario admission, not evidence of execution on every format.",
            "address": None if address_report is None else {
                field: address_report[field] for field in ("revision", "dirty", "scope")},
            "address_boundary": "Configuration roots only; preserve line, owner and read/roundtrip level.",
            "no_evidence": "No witness in this slice; neither unsupported nor unplanned.",
            "complete": False,
        },
        "rows": rows,
    }


def repository_report(address_report: dict | None) -> dict:
    report = generate_report(address_report=address_report)
    kinds = [row["kind"] for row in report["rows"]]
    wire_checks = tuple((*selection, "passed", {}) for selection in WIRE_CHECKS) + OBJECT_CHECKS
    checks = check_evidence(REPO, kinds, wire_checks, wire_contract=True)
    writes = PUBLICATION["creation_tests"](REPO, kinds)
    writes.update(PUBLICATION["published_creations"](lambda name: load_scenario(REPO, name)))
    for row in report["rows"]:
        kind = row["kind"]
        named = named_root_reads(kind, row["address"]["evidence"])
        row["read"] = cell(row["read"]["evidence"] + named)
        row["write"] = cell(row["write"]["evidence"] + writes.get(kind, []))
        row["check"] = cell(row["check"]["evidence"] + checks[kind])
    report["scope"]["write_operations"] = ["object.create", "role.create", "subsystem.create"]
    del report["scope"]["write_operation"]
    report["scope"]["check_scenarios"] = sorted(set(report["scope"]["check_scenarios"])
                                                | {selection[0] for selection in wire_checks})
    PUBLICATION["assign_gaps"](report["rows"], complete=address_report is not None)
    del report["scope"]["complete"]
    report["scope"]["matrix_complete"] = address_report is not None
    report["scope"]["measurement"] = (
        "All registered roots and four axes are inventoried with a native address report. "
        "Each positive cell certifies the linked case only. Each remaining cell has a follow-up issue."
        if address_report is not None else
        "Partial inventory without native named-object reads and addresses."
    )
    return report


def check_published_inventory(table: str) -> None:
    report = repository_report(None)
    current = root_requirements(REPO, [row["kind"] for row in report["rows"]])
    PUBLICATION["check_inventory"](REPO, table, report, current, ROOT_TEST_FILE, ROOT_TEST)


def validate_report(report: dict, expected: dict) -> None:
    if (type(report.get("schema_version")) is not int or report["schema_version"] != 1
            or canonical(report.get("scope")) != canonical(expected["scope"])):
        raise ValueError("invalid kind coverage schema or scope")
    rows = {}
    for row in report["rows"]:
        kind = row["kind"]
        if kind in rows:
            raise ValueError(f"duplicate kind row: {kind}")
        rows[kind] = row
    expected_rows = {row["kind"]: row for row in expected["rows"]}
    if missing := expected_rows.keys() - rows.keys():
        raise ValueError(f"missing registered kind row: {', '.join(sorted(missing))}")
    if extra := rows.keys() - expected_rows.keys():
        raise ValueError(f"unregistered kind row: {', '.join(sorted(extra))}")
    for kind, row in rows.items():
        if set(row) != {"kind", *COLUMNS}:
            raise ValueError(f"invalid columns: {kind}")
        for column in COLUMNS:
            if canonical(row[column]) != canonical(expected_rows[kind][column]):
                raise ValueError(f"invalid or missing evidence: {kind}.{column}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--address-report", type=Path, help="JSON from generate-address-coverage.py")
    parser.add_argument("--check", type=Path, help="validate a saved JSON or Markdown report")
    parser.add_argument("--markdown", action="store_true", help="render the published Markdown matrix")
    args = parser.parse_args()
    try:
        markdown = args.markdown or (args.check and args.check.suffix == ".md")
        if markdown and not args.address_report:
            if args.check:
                check_published_inventory(args.check.read_text(encoding="utf-8"))
                return 0
            raise ValueError("publishing the matrix requires --address-report from the native address tests")
        addresses = json.loads(args.address_report.read_text(encoding="utf-8")) if args.address_report else None
        expected = repository_report(addresses)
        if markdown:
            table = PUBLICATION["markdown"](REPO, expected)
            if args.check:
                if args.check.read_text(encoding="utf-8") != table:
                    raise ValueError(f"the saved matrix differs from the measured evidence: {args.check}")
            else:
                sys.stdout.write(table)
        elif args.check:
            validate_report(json.loads(args.check.read_text(encoding="utf-8")), expected)
        else:
            print(json.dumps(expected, ensure_ascii=False, sort_keys=True, indent=2))
    except (OSError, ValueError, KeyError, TypeError, ET.ParseError) as error:
        parser.exit(1, f"{parser.prog}: {error}\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
