"""Closed execution profiles for the common acceptance corpus."""
from __future__ import annotations

import importlib.util
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import time
from pathlib import Path

from tests.ci.acceptance_controls import load_corpus, tool_result

REPO = Path(__file__).resolve().parents[2]
SYMBOL_WORKSPACE = "tests/fixtures/acceptance/workspace-symbol"
DIAGNOSTICS_WORKSPACE = "tests/fixtures/acceptance/workspace-diagnostics"
FORM_FINDINGS = "form-findings"
FAULT_CASES = {FORM_FINDINGS, "empty", "invalid-event", "unknown-severity", "exit-failure", "missing-engine", "checksum-mismatch"}
DIAGNOSTIC_CASES = {"plain", "authors-toml", "authors-json", "diff-base", "precedence"}
# The fixture names an analyzer without a binary or release manifest.
DELIVERY_FAILURE_METHOD = "main:CommonModule.Пример.Method.ОбработатьПример"
DELIVERY_FAILURE_ADDRESSES = (
    DELIVERY_FAILURE_METHOD,
    f"{DELIVERY_FAILURE_METHOD}.Caller",
    f"{DELIVERY_FAILURE_METHOD}.Callee",
)
DCS_WORKSPACE = "tests/fixtures/acceptance/workspace-dcs"
MXL_WORKSPACE = "tests/fixtures/acceptance/workspace-mxl"
EXTERNAL_WORKSPACE = "tests/fixtures/acceptance/workspace-external"
EXTERNAL_CHECK_ADDRESSES = {
    None,
    "epf:ExternalDataProcessor.Import.Module.Object",
    "epf:ExternalDataProcessor.Import.Form.Main.Module.Form",
    "erf:ExternalReport.Sales.Module.Object",
}
AGENT_EVALUATIONS = {"event-data-visibility": "tests/fixtures/acceptance/workspace-event-data-visibility",
                     "form-handler-impact": "tests/fixtures/acceptance/workspace-form-handler-binding",
                     "dcs-contract": DCS_WORKSPACE, "mxl-contract": MXL_WORKSPACE,
                     "props-contract": "tests/fixtures/acceptance/workspace",
                     "xdto-contract": "tests/fixtures/acceptance/workspace-xdto-contract"}
ACCEPTANCE_ROOT = REPO / "tests/fixtures/acceptance"
SOURCE_PROFILE_DIR = "source-profiles"
SOURCE_RUNNER_PROBES = {"cfe-import"}
HOST_CONTEXT_MISSING_WORKSPACE = "tests/fixtures/acceptance/workspace-host-context-missing"


def load_source_workspace_profiles(root: Path = ACCEPTANCE_ROOT) -> dict[str, dict]:
    """Explicit source-fixture registrations, one file per sibling workspace.

    Adding a fixture does not edit a shared Python set. Declarations stay
    outside the workspaces copied into the product by the acceptance runner.
    """
    root = Path(root)
    directory = root / SOURCE_PROFILE_DIR
    if directory.is_symlink() or not directory.is_dir():
        raise ValueError(f"{directory}: source profiles need a regular directory")
    workspaces = {}
    for declaration in sorted(directory.iterdir()):
        if declaration.name.startswith("."):
            continue
        if (declaration.suffix != ".json" or declaration.stem in {".", ".."}
                or declaration.is_symlink() or not declaration.is_file()):
            raise ValueError(f"{declaration}: expected a regular <workspace>.json declaration")
        profile = load_corpus(declaration)
        if (not isinstance(profile, dict) or profile.get("profile") != "source"
                or set(profile) - {"profile", "git", "formats", "emptyDirectories", "runnerProbe"}
                or ("git" in profile and type(profile["git"]) is not bool)):
            raise ValueError(f"{declaration}: expected a source profile with optional boolean git")
        workspace = root / declaration.stem
        if workspace.is_symlink() or not workspace.is_dir():
            raise ValueError(f"{declaration}: source fixture must be a regular sibling directory")
        if "formats" in profile:
            validate_format_axis(declaration, profile["formats"], root, workspace)
        if "runnerProbe" in profile and (
            not isinstance(profile["runnerProbe"], str)
            or profile["runnerProbe"] not in SOURCE_RUNNER_PROBES
        ):
            raise ValueError(f"{declaration}: unknown source runner probe")
        directories = profile.get("emptyDirectories", [])
        if (not isinstance(directories, list)
                or not all(isinstance(path, str) and re.fullmatch(r"[A-Za-z0-9_-]+(?:/[A-Za-z0-9_-]+)*", path)
                           for path in directories)
                or len(set(directories)) != len(directories)):
            raise ValueError(f"{declaration}: emptyDirectories must be distinct relative fixture directories")
        workspaces[f"tests/fixtures/acceptance/{workspace.name}"] = profile
    return workspaces


def platform_corpus(root: Path = ACCEPTANCE_ROOT) -> Path:
    """The platform reference exports beside the acceptance corpus."""
    return Path(root).parent / "formats/platform_xml"


def reference_tree(root: Path, export_format: str) -> Path:
    """The pristine `all_kinds` export a platform wrote in `export_format`."""
    return platform_corpus(root) / export_format / "all_kinds"


def validate_format_axis(declaration: Path, formats, root: Path, workspace: Path) -> None:
    """A format axis names export formats with an `all_kinds` reference each.

    The fixture holds the project file only: each run takes `src` from the
    reference export of its format, so one wire meets every format as the
    platform itself wrote it."""
    if (not isinstance(formats, list) or not formats
            or not all(isinstance(item, str) and re.fullmatch(r"2\.[0-9]+", item) for item in formats)
            or len(set(formats)) != len(formats)):
        raise ValueError(f"{declaration}: formats must be distinct export formats such as \"2.20\"")
    for export_format in formats:
        source = reference_tree(root, export_format) / "src"
        if source.is_symlink() or not source.is_dir():
            raise ValueError(f"{declaration}: format {export_format} has no all_kinds reference at {source}")
    if (workspace / "src").exists():
        raise ValueError(f"{declaration}: a format-axis fixture takes src from the reference export")


def load_source_workspaces(root: Path = ACCEPTANCE_ROOT) -> set[str]:
    return set(load_source_workspace_profiles(root))


SOURCE_WORKSPACE_PROFILES = load_source_workspace_profiles()
SOURCE_WORKSPACES = set(SOURCE_WORKSPACE_PROFILES)


def materialize_format(workspace: Path, export_format: str | None, root: Path = ACCEPTANCE_ROOT) -> None:
    """Give a format-axis copy the reference `src` of the format it runs in."""
    if export_format is None:
        return
    shutil.copytree(reference_tree(root, export_format) / "src", workspace / "src")


def expand_format_axis(scenarios, default_workspace, profiles=None):
    """One run per declared format of every scenario on a format-axis fixture.

    A run is the scenario with `@<format>` added to its id and `format` set;
    `formats` of the scenario narrows the fixture's list. The runs of one
    fixture stay together, format by format, where its first scenario stood,
    so one server serves neighbouring scenarios of one format."""
    profiles = SOURCE_WORKSPACE_PROFILES if profiles is None else profiles
    expanded, groups = [], {}
    for scenario in scenarios:
        workspace = scenario.get("workspace", default_workspace)
        axis = (profiles.get(workspace) or {}).get("formats")
        if axis is None:
            if "formats" in scenario:
                raise ValueError(f"{scenario['id']}: formats need a format-axis fixture")
            expanded.append(scenario)
            continue
        narrowed = scenario.get("formats", axis)
        if (not isinstance(narrowed, list) or not narrowed or len(set(narrowed)) != len(narrowed)
                or any(item not in axis for item in narrowed)):
            raise ValueError(f"{scenario['id']}: formats must be distinct formats of {workspace}")
        if workspace not in groups:
            groups[workspace] = []
            expanded.append(groups[workspace])
        groups[workspace].append((scenario, narrowed))
    result = []
    for entry in expanded:
        if isinstance(entry, dict):
            result.append(entry)
            continue
        workspace = entry[0][0].get("workspace", default_workspace)
        for export_format in profiles[workspace]["formats"]:
            for scenario, narrowed in entry:
                if export_format in narrowed:
                    run = {key: value for key, value in scenario.items() if key != "formats"}
                    result.append({**run, "id": f"{scenario['id']}@{export_format}", "format": export_format})
    return result


def prepare_source_workspace(workspace: Path, profile: dict) -> None:
    """Materialize the fixture's prepared directories and optional test provider."""
    for relative in profile.get("emptyDirectories", ()):
        workspace.joinpath(relative).mkdir(parents=True)
    if "runnerProbe" in profile:
        stage_source_runner_probe(workspace, profile["runnerProbe"])
    if not profile.get("git", False):
        return
    try:
        (workspace / ".git").lstat()
    except FileNotFoundError:
        pass
    else:
        raise ValueError(f"{workspace}: Git initialization refuses an existing .git entry")
    environment = {
        **{key: value for key, value in os.environ.items() if not key.startswith("GIT_")},
        "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1",
    }
    git = ["git", "-c", "init.templateDir=", "-c", "core.autocrlf=false"]
    for arguments in (["init", "--quiet"], ["add", "--all", "--", "."]):
        subprocess.run([*git, *arguments], cwd=workspace, env=environment,
                       check=True, capture_output=True)


def stage_source_runner_probe(workspace: Path, probe: str) -> None:
    """Build the closed synthetic runner fixture in the disposable workspace."""
    if probe not in SOURCE_RUNNER_PROBES:
        raise ValueError(f"unsupported source runner probe {probe!r}")
    lock = tools_builder().load_lock(REPO / "plugins/unica/third-party/tools.lock.json")
    target = host_target(lock, platform.system(), platform.machine())
    version = next(tool["version"] for tool in lock["tools"] if tool["name"] == "v8-runner")
    plugin = workspace / "plugins/unica"
    relative = Path("bin") / target / ("v8-runner" + lock["targets"][target]["exe"])
    binary = plugin / relative
    binary.parent.mkdir(parents=True)
    (plugin / "skills").mkdir()
    (plugin / "third-party").mkdir()
    source = ACCEPTANCE_ROOT / "runner-probes" / f"{probe}.rs"
    subprocess.run([os.environ.get("RUSTC", "rustc"), "--edition=2021", str(source), "-o", str(binary)],
                   check=True, capture_output=True, timeout=60)
    sha256 = hashlib.sha256(binary.read_bytes()).hexdigest()
    manifest = {"sourceManifest": True, "tools": [{
        "name": "v8-runner", "version": version,
        "binaries": {target: {"binaryPath": relative.as_posix(), "sha256": sha256}},
    }]}
    (plugin / "third-party/manifest.json").write_text(json.dumps(manifest), encoding="utf-8")



def helper_invalidation_step(step):
    arguments = step["args"]
    if step["tool"] == "unica.search":
        return (set(arguments) == {"query", "role"}
                and isinstance(arguments["query"], str)
                and arguments["role"] == "symbol")
    if step["tool"] != "unica.apply":
        return False
    if arguments == {"executionToken": "$executionToken"}:
        return True
    if set(arguments) != {"at", "ops"} or arguments["at"] != "main:CommonModule.SearchProbe":
        return False
    operations = arguments["ops"]
    if not isinstance(operations, list) or len(operations) != 1:
        return False
    operation = operations[0]
    return (isinstance(operation, dict) and set(operation) == {"op", "args"}
            and operation["op"] == "code.replace"
            and isinstance(operation["args"], dict)
            and set(operation["args"]) == {"at", "text"}
            and operation["args"]["at"] == "main:CommonModule.SearchProbe.Body"
            and isinstance(operation["args"]["text"], str))


DBGS_PROFILE = "research-dbgs"
WEB_DEBUG_PROFILE = "research-web-debug"


def select_profile(corpus, profile):
    if profile not in {"source", "delivery", "agent-evaluation", "fault-injection", DBGS_PROFILE, WEB_DEBUG_PROFILE}:
        raise ValueError(f"profile {profile!r} has no executable driver")
    selected = []
    for scenario in corpus["scenarios"]:
        current = scenario.get("profile", "source")
        workspace = scenario.get("workspace", corpus["workspace"])
        driver = scenario.get("driver")
        if not scenario["wire"]:
            raise ValueError(f"{scenario['id']}: executable wire is empty")
        if current == "source":
            if "driver" in scenario or workspace not in SOURCE_WORKSPACES:
                raise ValueError(f"{scenario['id']}: invalid source driver or fixture")
            if any(step["tool"] in {"unica.dependencies.install", "unica.run", "unica.task.get", "unica.task.result", "unica.task.cancel"}
                   for step in scenario["wire"]):
                raise ValueError(f"{scenario['id']}: runtime operations need an executable runtime driver")
        elif current == "delivery":
            if driver == "bsl-analyzer-external-navigation" and workspace == EXTERNAL_WORKSPACE:
                if "evaluation" in scenario or any(
                    (step["tool"] == "unica.search" and step["args"].get("role") != "symbol")
                    or step["tool"] not in {"unica.search", "unica.view"}
                    for step in scenario["wire"]
                ):
                    raise ValueError(f"{scenario['id']}: invalid external navigation call")
            elif driver == "bsl-analyzer-external" and workspace == EXTERNAL_WORKSPACE:
                if "evaluation" in scenario or any(
                    step["tool"] != "unica.check"
                    or step["args"].get("at") not in EXTERNAL_CHECK_ADDRESSES
                    or step["args"] != ({} if step["args"].get("at") is None
                                        else {"at": step["args"]["at"]})
                    for step in scenario["wire"]
                ):
                    raise ValueError(f"{scenario['id']}: invalid external check or arguments")
            elif driver == "bsl-analyzer" and workspace == SYMBOL_WORKSPACE:
                if any(step["tool"] != "unica.search" or step["args"].get("role") != "symbol"
                       for step in scenario["wire"]):
                    raise ValueError(f"{scenario['id']}: analyzer driver supports symbol search only")
            elif driver == "bsl-analyzer-invalidation" and workspace == SYMBOL_WORKSPACE:
                if "evaluation" in scenario or not all(helper_invalidation_step(step) for step in scenario["wire"]):
                    raise ValueError(f"{scenario['id']}: invalid analyzer invalidation wire")
            elif driver == "bsl-analyzer-form-diagnostics":
                from tests.ci.form_runtime_diagnostics import valid_scenario
                if not valid_scenario(scenario):
                    raise ValueError(f"{scenario['id']}: invalid runtime form diagnostic case")
            elif driver == "bsl-analyzer-diagnostics" and workspace == DIAGNOSTICS_WORKSPACE:
                if scenario.get("evaluation") not in DIAGNOSTIC_CASES or any(
                    step["tool"] != "unica.check" or step["args"] != {"at": "main:CommonModule.Пример"}
                    for step in scenario["wire"]
                ):
                    raise ValueError(f"{scenario['id']}: invalid diagnostic case or wire")
            else:
                raise ValueError(f"{scenario['id']}: invalid delivery driver or fixture")
        elif current == "fault-injection":
            if driver == "analyzer-delivery-failure":
                expected = [("unica.view", {"at": at}) for at in DELIVERY_FAILURE_ADDRESSES]
                expected.append(("unica.dependencies.install", {"components": ["bsl-analyzer"]}))
                calls = [(step["tool"], step["args"]) for step in scenario["wire"]]
                if workspace != DIAGNOSTICS_WORKSPACE or "evaluation" in scenario or calls != expected:
                    raise ValueError(f"{scenario['id']}: invalid analyzer delivery failure wire")
            elif scenario.get("evaluation") == FORM_FINDINGS:
                from tests.ci.form_runtime_diagnostics import AT, WORKSPACE
                calls = [(step["tool"], step["args"]) for step in scenario["wire"]]
                if (driver != "analyzer-jsonl-fault" or workspace != WORKSPACE
                        or calls != [("unica.check", {"at": AT, "limit": 50})]):
                    raise ValueError(f"{scenario['id']}: invalid controlled form findings wire")
            elif driver != "analyzer-jsonl-fault" or workspace != DIAGNOSTICS_WORKSPACE or scenario.get("evaluation") not in FAULT_CASES or any(
                step["tool"] != "unica.check" or step["args"] != {"at": "main:CommonModule.Пример"}
                for step in scenario["wire"]
            ):
                raise ValueError(f"{scenario['id']}: invalid controlled JSONL driver, case or wire")
        elif current == "agent-evaluation":
            if driver != "codex" or AGENT_EVALUATIONS.get(scenario.get("evaluation")) != workspace:
                raise ValueError(f"{scenario['id']}: invalid agent driver, evaluation or fixture")
            if any(step["tool"] not in {"unica.view", "unica.check"} for step in scenario["wire"]):
                raise ValueError(f"{scenario['id']}: agent post-image wire must be read-only")
        elif current == WEB_DEBUG_PROFILE:
            if (scenario["id"] != "S-3252-web-debug" or driver != "external-web-debug-route"
                    or workspace != "tests/fixtures/acceptance/workspace-xdto-rename"
                    or any(step["tool"] != "unica.run" for step in scenario["wire"])):
                raise ValueError(f"{scenario['id']}: invalid web debug publication case")
        elif current == DBGS_PROFILE:
            expected = [
                {},
                {"op": "debug-server.start", "args": {"ownerPid": "$dbgsOwnerPid"}, "dryRun": True},
                {"op": "debug-server.start", "args": {"ownerPid": "$dbgsOwnerPid"}, "dryRun": False},
            ]
            if (
                scenario["id"] != "S-3250-debug-server" or driver != "native-windows-dbgs"
                or workspace != "tests/fixtures/acceptance/workspace-xdto-rename"
                or "evaluation" in scenario or "formats" in scenario
                or any(step["tool"] != "unica.run" for step in scenario["wire"])
                or [step["args"] for step in scenario["wire"]] != expected
                or [step["expect"] for step in scenario["wire"]] != [["ok"], ["ok"], ["ok"]]
            ):
                raise ValueError(f"{scenario['id']}: invalid native Windows DBGS case")
        else:
            raise ValueError(f"{scenario['id']}: profile {current!r} has no executable driver")
        if current == profile:
            selected.append(scenario)
    if profile == "source":
        # The runs of a format axis exist only in a run of the corpus; the
        # selection keeps the scenarios themselves, as the registry names them.
        expand_format_axis(selected, corpus["workspace"])
    elif any("formats" in scenario for scenario in selected):
        raise ValueError(f"profile {profile!r} has no format axis")
    return {**corpus, "scenarios": selected}


def tools_builder():
    path = REPO / "scripts/ci/build-unica-tools.py"
    spec = importlib.util.spec_from_file_location("acceptance_tools_builder", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def host_target(lock, system, machine):
    matches = [name for name, target in lock["targets"].items()
               if target["hostSystem"] == system
               and machine.lower() in [value.lower() for value in target["hostMachines"]]]
    if len(matches) != 1:
        raise ValueError(f"no unique pinned analyzer target for {system}/{machine}")
    return matches[0]


def stage_analyzer(plugin, *, builder=None, system=None, machine=None):
    """Provision the exact published analyzer, without changing an installed plugin."""
    return stage_tools(plugin, ("bsl-analyzer",), builder=builder, system=system, machine=machine)


def prepare_external_navigation(workspace):
    """Provide one resolved edge per object and a distinct symbol per registered form."""
    for source_set, name in (("epf", "Import"), ("erf", "Sales")):
        owner = workspace / source_set / name
        modules = {
            "Ext/ObjectModule.bsl": (
                f"Процедура Выполнить{name}() Экспорт\n"
                f"\tНайтиОбъект{name}();\nКонецПроцедуры\n\n"
                f"Процедура НайтиОбъект{name}()\n\tСообщить(\"контроль\");\nКонецПроцедуры\n"
            ),
            "Forms/Main/Ext/Form/Module.bsl": (
                "&НаКлиенте\nПроцедура ПриОткрытии(Отказ)\n"
                f"\tНайтиФорму{name}();\nКонецПроцедуры\n\n"
                f"&НаКлиенте\nПроцедура НайтиФорму{name}()\n\tСообщить(\"контроль\");\nКонецПроцедуры\n"
            ),
        }
        for relative, content in modules.items():
            path = owner / relative
            expected = content.encode("utf-8")
            if path.read_bytes() != expected:
                path.write_bytes(expected)


def stage_tools(plugin, names, *, builder=None, system=None, machine=None):
    """Provision the exact published engines named, without changing an installed plugin.

    A bare asset lands under its binary name; a publisher's archive is unpacked
    whole, the way the packaged plugin carries it.
    """
    builder = builder or tools_builder()
    lock_path = REPO / "plugins/unica/third-party/tools.lock.json"
    lock = builder.load_lock(lock_path)
    target = host_target(lock, system or platform.system(), machine or platform.machine())
    config = lock["targets"][target]
    entries = []
    for name in names:
        tool = next(tool for tool in lock["tools"] if tool["name"] == name)
        asset = tool["assets"][target]
        # Три попытки по 25 с укладываются в 90 с, которые приёмка даёт подготовке.
        if tool["assetStrategy"] == "upstream-archive-release-asset":
            archive = plugin.parent / f"{plugin.name}-downloads" / asset["assetName"]
            builder.fetch_verified_asset(builder.release_asset_url(tool, asset), archive, asset,
                                         tool_name=name, target=target, timeout=25)
            members = builder.read_upstream_archive(archive, asset_name=asset["assetName"],
                                                    binary=asset["archiveBinary"])
            for member, payload, executable in members:
                destination = plugin.joinpath("bin", target, *member.split("/"))
                destination.parent.mkdir(parents=True, exist_ok=True)
                destination.write_bytes(payload)
                builder.set_file_mode(destination, executable=executable)
            binary = plugin.joinpath("bin", target, *asset["archiveBinary"].split("/"))
        else:
            binary = plugin / "bin" / target / (tool["binaryName"] + config["exe"])
            builder.fetch_verified_asset(builder.release_asset_url(tool, asset), binary, asset,
                                         tool_name=name, target=target, timeout=25)
            builder.set_file_mode(binary, executable=True)
        entries.append(builder.tool_entry(
            target=target, target_triple=config["targetTriple"], name=name,
            version=tool["version"], repository=tool["repository"], tag=tool["sourceTag"],
            commit=tool["sourceCommit"], license_id=tool["license"], binary=binary,
            relative_binary=binary.relative_to(plugin).as_posix(),
            delivered_binary=binary.relative_to(plugin).as_posix(), artifact=name,
        ))
    (plugin / "third-party").mkdir(parents=True)
    shutil.copyfile(lock_path, plugin / "third-party/tools.lock.json")
    (plugin / "third-party/manifest.json").write_text(json.dumps({
        "tools": entries, "targetTriple": config["targetTriple"],
    }), encoding="utf-8")
    return plugin


def isolated_environment(plugin, state):
    environment = dict(os.environ)
    # These channels must not choose another project, runtime or analyzer.
    contract = json.loads((REPO / "tests/fixtures/mcp/host-workspace-context.json").read_text())
    for key in [*contract["projectEnvironment"], "UNICA_RUNTIME_MANIFEST",
                "UNICA_HOST_CONTEXT_REQUIRED", "UNICA_TEST_WORKSPACE_SERVICE_EXE",
                "EMBEDDING_URL", "EMBEDDING_API_KEY"]:
        environment.pop(key, None)
    environment["BSL_MCP_IDLE_TTL_SECS"] = "1"
    environment["BSL_MCP_ORPHAN_GRACE_SECS"] = "1"
    environment["UNICA_PLUGIN_ROOT"] = str(plugin)
    environment["UNICA_ARTIFACT_CACHE"] = str(state / "empty-artifact-cache")
    return environment



def missing_host_context_environment(environment=None):
    """Start the controlled refusal case without any captured project alias."""
    values = dict(os.environ if environment is None else environment)
    contract = json.loads((REPO / "tests/fixtures/mcp/host-workspace-context.json").read_text())
    for key in [*contract["projectEnvironment"], "UNICA_RUNTIME_MANIFEST"]:
        values.pop(key, None)
    values["UNICA_HOST_CONTEXT_REQUIRED"] = "1"
    return values


def completed_delivery_call(server, tool, arguments, label, *, retry_pending_index=True):
    """Observe Task identity; retry only the provider's typed pending index."""
    deadline = time.monotonic() + 120
    def invoke(next_tool, next_args):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError(f"{label}: analyzer did not reach a terminal result")
        return server.call(next_tool, next_args, label, timeout=remaining)
    response = invoke(tool, arguments)
    task_id = None
    for poll in range(20):
        result = tool_result(response) or {}
        task = (result.get("data") or {}).get("task")
        if result.get("ok") is True and task:
            if task.get("status") not in {"queued", "working", "completed"}:
                raise ValueError(f"unexpected Task state: {task.get('status')}")
            current = task.get("taskId")
            if not isinstance(current, str) or not current or (task_id and task_id != current):
                raise ValueError("Task identity is missing or changed")
            task_id = current
            next_tool, next_args = "unica.task.result", {"taskId": task_id, "waitMs": 7000}
        else:
            if not retry_pending_index:
                return response
            sections = (result.get("data") or {}).get("matches") or []
            symbol_pending = (
                result.get("ok") is False and len(sections) == 1
                and sections[0].get("role") == "symbol"
                and sections[0].get("provider") == "bsl-analyzer"
                and (sections[0].get("termination") or {}).get("code") == "dependencyPending"
                and (sections[0].get("termination") or {}).get("retryable") is True
            )
            data = result.get("data") or {}
            graph_pending = (
                tool == "unica.view" and result.get("ok") is True
                and data.get("kind") in {"Caller", "Callee"}
                and (data.get("props") or {}).get("callGraph") == "indexing"
            )
            if not (symbol_pending or graph_pending):
                return response
            task_id = None
            next_tool, next_args = tool, arguments
            # The provider promised a different answer later, not at once.
            time.sleep(.25)
        if time.monotonic() >= deadline or poll == 19:
            raise TimeoutError(f"{label}: analyzer did not reach a terminal result")
        response = invoke(next_tool, next_args)
    raise AssertionError("unfinished delivery must fail")


if __name__ == "__main__":
    import argparse
    parser = argparse.ArgumentParser()
    parser.add_argument("--stage-analyzer", type=Path, required=True)
    stage_analyzer(parser.parse_args().stage_analyzer)
