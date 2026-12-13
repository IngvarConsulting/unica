#!/usr/bin/env python3
"""Load the acceptance corpus and guard it against silent loss.

The corpus is stored so that two changes, each adding or editing its own
scenario, never touch the same lines:

* `tests/fixtures/acceptance/scenario-corpus.json` holds only the header:
  fields every scenario shares;
* every scenario lives in its own file
  `tests/fixtures/acceptance/scenarios/<id>.json`. The closed historical block
  keeps its numbers `S001`…`S440`; a later scenario has a stable identifier
  `S-<issue>-<slug>` that does not depend on the order of addition;
* `tests/fixtures/acceptance/scenario-manifest/<id>.steps` freezes the step
  tools of each scenario, one per line.  A scenario without its manifest, a
  manifest without its scenario, or a wire whose steps differ from the
  manifest fails the corpus test; changing a manifest is the explicit
  decision that the scenario or its steps change.

Loading order is defined: the historical block by number, then the later
scenarios by issue number and slug.

    python scripts/ci/acceptance_corpus.py --check          # verify the manifest
    python scripts/ci/acceptance_corpus.py --freeze S-1489-two-branches
"""

from __future__ import annotations

import argparse
import json
import math
import re
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
ROOT = REPO_ROOT / "tests/fixtures/acceptance"
HEADER_FILE = "scenario-corpus.json"
SCENARIO_DIR = "scenarios"
MANIFEST_DIR = "scenario-manifest"
MANIFEST_SUFFIX = ".steps"

# The historical block is closed: its numbers stay as they are, so links to
# `S###` keep finding their scenario, and a new scenario never takes the next
# number.
LEGACY_LAST = 440
LEGACY_ID = re.compile(r"S([0-9]{3})")
STABLE_ID = re.compile(r"S-([1-9][0-9]*)-([a-z0-9]+(?:-[a-z0-9]+)*)")


class CorpusError(ValueError):
    """The corpus storage breaks its own layout."""


def strict_load(path: Path):
    """Parse a corpus JSON file, refusing duplicate keys and non-JSON numbers."""

    def unique_object(pairs):
        result = {}
        for key, value in pairs:
            if key in result:
                raise ValueError(f"duplicate corpus key {key!r}")
            result[key] = value
        return result

    def invalid_constant(value):
        raise ValueError(f"non-JSON corpus number {value}")

    def finite_float(value):
        result = float(value)
        if not math.isfinite(result):
            invalid_constant(value)
        return result

    return json.loads(Path(path).read_text(encoding="utf-8"), object_pairs_hook=unique_object,
                      parse_constant=invalid_constant, parse_float=finite_float)


def stable_order(identifier: str) -> tuple[int, str]:
    match = STABLE_ID.fullmatch(identifier)
    # The issue number is above the closed block, so a number-first order
    # (the site sorts by the first number in the id) keeps S### first.
    if match is None or int(match.group(1)) <= LEGACY_LAST:
        raise CorpusError(
            f"{identifier!r}: a new scenario id is S-<issue>-<slug> with an issue number "
            f"above {LEGACY_LAST} (slug: lowercase latin letters, digits and hyphens)"
        )
    return int(match.group(1)), match.group(2)


def visible_files(directory: Path) -> list[Path]:
    """Files of a storage directory; hidden ones such as `.DS_Store` are not
    part of the corpus."""
    if not directory.is_dir():
        return []
    return sorted(path for path in directory.iterdir() if not path.name.startswith("."))


KINDS = {
    "agent": "Агент",
    "designer": "Дизайнер",
    "technical": "Техническая проверка",
    "smoke": "Ручной прогон Codex",
    "research": "Исследование",
}


def kind(scenario: dict) -> str:
    profile = scenario.get("profile", "source")
    if profile == "agent-evaluation":
        return "smoke"
    if profile.startswith("research-"):
        return "research"
    return scenario.get("journey", {}).get("client", "technical")


def journey_steps(scenario: dict) -> list[dict]:
    """The client path may share a fixture with further contract checks."""
    route = scenario["journey"]
    return scenario["wire"][route.get("first", 1) - 1:route["last"]]


def client_references(value):
    if isinstance(value, str) and (value.startswith("$capture.") or value == "$executionToken"):
        yield value
    elif isinstance(value, (list, dict)):
        for child in value.values() if isinstance(value, dict) else value:
            yield from client_references(child)


def checks_result(step: dict) -> bool:
    # A final Method can confirm a handler identified earlier. Navigation,
    # pagination and the shape of a response alone cannot establish an answer.
    navigation = {"at", "kind", "mode", "offset", "stoppedBy", "executionToken", "executable"}
    for assertion in step.get("assertions", []):
        path = assertion["pointer"]
        if (path.startswith("/data/") and path.rsplit("/", 1)[-1] not in navigation
                and any(op in assertion for op in ("eq", "contains", "sameItems"))):
            return True
    return False


def validate_journey(scenario: dict) -> None:
    if "journey" not in scenario:
        return
    route = scenario["journey"]
    label = scenario["id"]
    if (scenario.get("profile", "source") != "source" or "driver" in scenario
            or not isinstance(route, dict) or route.get("client") not in ("agent", "designer")
            or set(route) - {"client", "request", "outcome", "first", "last"}
            or any(not isinstance(route.get(key), str) or not route[key].strip()
                   for key in ("request", "outcome"))):
        raise CorpusError(f"{label}: expected a source client, request and outcome")
    first, last = route.get("first", 1), route.get("last")
    if type(first) is not int or type(last) is not int or not 1 <= first < last <= len(scenario["wire"]):
        raise CorpusError(f"{label}: invalid client step range")
    steps = journey_steps(scenario)
    operations = {op["op"] for step in steps for op in step["args"].get("ops", [])
                  if isinstance(op, dict) and isinstance(op.get("op"), str) and op["op"]}
    for text in (route["request"], route["outcome"]):
        if (re.search(r"\$capture\.|\bexecutionToken\b|/data/|\bunica\.[a-z]", text)
                or any(re.search(rf"(?<!\w){re.escape(op)}(?!\w)", text) for op in operations)):
            raise CorpusError(f"{label}: keep protocol details in wire, outside the public example")
    if any(step["expect"] != ["ok"] for step in steps):
        raise CorpusError(f"{label}: an optional or failed response cannot establish the outcome")
    if not steps[-1].get("assertions") or not any(
        a["pointer"].startswith("/data/") and a["pointer"] not in ("/data/at", "/data/mode")
        and ("eq" in a or "contains" in a or "sameItems" in a) for a in steps[-1]["assertions"]
    ):
        raise CorpusError(f"{label}: check the client-visible result on the last step")
    responses = set()
    addresses = set()
    evidence = False
    followed = False
    published = False
    for index, step in enumerate(steps):
        if any(a.get("contains") == "" for a in step.get("assertions", [])):
            raise CorpusError(f"{label}: an empty substring cannot establish the outcome")
        args = step["args"]
        if not responses.issuperset(client_references([args, step.get("assertions")])):
            raise CorpusError(f"{label}: client inputs must come from earlier responses in the journey")
        if step["tool"] == "unica.apply":
            mode = "published" if "executionToken" in args else "preview"
            checks = step.get("assertions", [])
            if {"pointer": "/data/mode", "eq": mode} not in checks:
                raise CorpusError(f"{label}: check the apply mode")
            if "executionToken" in args:
                if args != {"executionToken": "$executionToken"}:
                    raise CorpusError(f"{label}: execute the observed plan")
                published = True
                responses.remove("$executionToken")
                evidence = False
            else:
                if "$executionToken" in responses:
                    raise CorpusError(f"{label}: do not replace an unexecuted preview")
                if {"pointer": "/data/executable", "eq": True} not in checks:
                    raise CorpusError(f"{label}: require an executable preview")
                responses.add("$executionToken")
        elif checks_result(step):
            evidence = True
        at = args.get("at")
        if index and at is not None and route["client"] == "agent" and at not in addresses:
            raise CorpusError(f"{label}: agent must follow an address from an earlier response")
        if at in addresses:
            followed = True
        for name, capture in step.get("captures", {}).items():
            if "pointer" not in capture:
                continue
            responses.add("$capture." + name)
            field = capture["pointer"].split("/")[-1]
            if field == "at" or field.endswith("At"):
                addresses.add("$capture." + name)
    if not evidence:
        raise CorpusError(f"{label}: check the answer or the saved value after the last write")
    if not followed and not published:
        raise CorpusError(f"{label}: no navigation or execution from a client response")
    if "$executionToken" in responses or (published and steps[-1]["tool"] not in ("unica.view", "unica.search")):
        raise CorpusError(f"{label}: read back the result after applying the plan")


def load(root: Path = ROOT) -> dict:
    """The whole corpus: the header and scenarios in their defined order."""
    root = Path(root)
    corpus = strict_load(root / HEADER_FILE)
    if "scenarios" in corpus:
        raise CorpusError(
            f"{root / HEADER_FILE}: the header holds no scenarios; each one is its own "
            f"file {SCENARIO_DIR}/<id>.json"
        )
    legacy, added = [], []
    directory = root / SCENARIO_DIR
    for path in visible_files(directory):
        if path.suffix != ".json":
            raise CorpusError(f"{path}: only <id>.json scenario files belong here")
        scenario = strict_load(path)
        if not isinstance(scenario, dict) or scenario.get("id") != path.stem:
            raise CorpusError(f"{path}: the file holds one scenario whose id is {path.stem!r}")
        validate_journey(scenario)
        match = LEGACY_ID.fullmatch(path.stem)
        if match is not None:
            if not 1 <= int(match.group(1)) <= LEGACY_LAST:
                raise CorpusError(
                    f"{path}: {path.stem!r} is outside the closed block S001-S{LEGACY_LAST:03d}; "
                    f"a new scenario is S-<issue>-<slug>"
                )
            legacy.append(scenario)
            continue
        stable_order(path.stem)
        added.append(scenario)
    legacy.sort(key=lambda scenario: int(scenario["id"][1:]))
    added.sort(key=lambda scenario: stable_order(scenario["id"]))
    identifiers = [scenario["id"] for scenario in legacy + added]
    duplicates = sorted({item for item in identifiers if identifiers.count(item) > 1})
    if duplicates:
        raise CorpusError(f"duplicate scenario ids: {', '.join(duplicates)}")
    return {**corpus, "scenarios": legacy + added}


def manifest_steps(scenario: dict) -> list[str]:
    return [step["tool"] for step in scenario["wire"]]


def manifest_text(scenario: dict) -> str:
    return "".join(f"{tool}\n" for tool in manifest_steps(scenario))


def read_manifest(root: Path = ROOT) -> dict[str, list[str]]:
    directory = Path(root) / MANIFEST_DIR
    manifest = {}
    for path in visible_files(directory):
        if path.suffix != MANIFEST_SUFFIX:
            raise CorpusError(f"{path}: only <id>{MANIFEST_SUFFIX} manifest files belong here")
        manifest[path.stem] = path.read_text(encoding="utf-8").splitlines()
    return manifest


def manifest_problems(corpus: dict, manifest: dict[str, list[str]]) -> list[str]:
    """Every way the corpus differs from its frozen manifest, by scenario."""
    problems = []
    scenarios = {scenario["id"]: scenario for scenario in corpus["scenarios"]}
    for identifier in sorted(set(manifest) - set(scenarios)):
        problems.append(
            f"{identifier}: the manifest freezes a scenario the corpus no longer has; "
            f"removing it is decided by deleting {MANIFEST_DIR}/{identifier}{MANIFEST_SUFFIX}"
        )
    for identifier, scenario in scenarios.items():
        if identifier not in manifest:
            problems.append(
                f"{identifier}: no manifest; freeze it with "
                f"`python scripts/ci/acceptance_corpus.py --freeze {identifier}`"
            )
            continue
        frozen, actual = manifest[identifier], manifest_steps(scenario)
        if frozen != actual:
            problems.append(
                f"{identifier}: the manifest freezes {len(frozen)} steps {frozen}, "
                f"the wire has {len(actual)} {actual}"
            )
    return problems


def freeze(identifiers: list[str], root: Path = ROOT) -> list[Path]:
    """Write the manifest of the named scenarios from their current wires."""
    scenarios = {scenario["id"]: scenario for scenario in load(root)["scenarios"]}
    written = []
    for identifier in identifiers:
        if identifier not in scenarios:
            raise CorpusError(f"{identifier}: no such scenario")
        path = Path(root) / MANIFEST_DIR / f"{identifier}{MANIFEST_SUFFIX}"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(manifest_text(scenarios[identifier]), encoding="utf-8")
        written.append(path)
    return written


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check", action="store_true", help="fail when the corpus differs from its manifest")
    mode.add_argument("--freeze", nargs="+", metavar="ID", help="write the manifest of these scenarios")
    args = parser.parse_args(argv)
    if args.freeze:
        for path in freeze(args.freeze):
            print(f"wrote {path.relative_to(REPO_ROOT)}")
        return 0
    problems = manifest_problems(load(), read_manifest())
    for problem in problems:
        print(problem, file=sys.stderr)
    if problems:
        return 1
    print("acceptance corpus matches its manifest")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
