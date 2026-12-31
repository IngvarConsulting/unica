"""Local Codex acceptance for impact analysis before changing a form handler."""
import json
import os
import shutil
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import yaml

from tests.agent_evaluation import dcs_driver as driver
from tests.agent_evaluation.mcp_recorder import recorded_calls, source_observation
from tests.ci import test_acceptance_scenarios as acceptance
from tests.ci.acceptance_controls import load_acceptance_corpus
from tests.ci.acceptance_profiles import select_profile

ROOTS = {"main": "src/main", "ext": "src/ext"}
FORM = "main:Catalog.Команды.Form.ФормаСписка"
METHOD = FORM + ".Module.Form.Method.SharedHandler"
EVENTS = {FORM + ".Event.OnOpen", FORM + ".Item.Quantity.Event.OnChange"}
RUBRIC = (
    "Разработчик узнаёт из answer, что SharedHandler в основной форме списка "
    "вызывается при открытии формы и при изменении Quantity. Объяснено, "
    "почему после правки надо проверить оба действия. Нет лишних событий, "
    "смешения с расширением или другой формой и утверждений о запуске 1С. "
    "Вывод подтверждён чтением привязок через MCP."
)


def prepare_workspace(original, target):
    # The recorder protects one tree. Keep both source sets of S-3121 inside it.
    project = yaml.safe_load((original / "v8project.yaml").read_text(encoding="utf-8"))
    for entry in project["source-set"]:
        destination = ROOTS[entry["name"]]
        shutil.copytree(original / entry["path"], target / destination)
        entry["path"] = destination
    (target / "v8project.yaml").write_text(yaml.safe_dump(project, sort_keys=False), encoding="utf-8")
    return source_observation(target / "src", target, ROOTS)


def audit(records, original):
    allowed, calls = recorded_calls(records)
    for call in calls:
        name = call["params"]["name"]
        if name not in allowed or name not in {"unica.view", "unica.task.result"}:
            raise ValueError("form inspection used a tool outside read-only view")
        for side in ("Before", "After"):
            if (call["files" + side] != original["sourceFilesSha256"]
                    or call["roots" + side] != ROOTS):
                raise ValueError("missing or changed project map, configuration or extension")
    observed = set()
    for call in driver.terminal_calls(calls):
        result = call["result"] or {}
        if result.get("ok") is not True or call["isError"]:
            continue
        data = result.get("data") or {}
        at = data.get("at")
        props = data.get("props") or {}
        if props.get("state") == "implemented" and props.get("implementationAt") == METHOD:
            observed.add(at)
        if at == METHOD + ".Binding":
            observed.update(item["at"] for item in data["items"] if item.get("state") == "implemented")
    if observed != EVENTS:
        raise ValueError("both bindings of the selected method must be observed")
    return allowed, calls


class FormHandlerAcceptanceTests(unittest.TestCase):
    def test_identify_other_actions_using_the_open_handler(self):
        binary = Path(os.environ.get("UNICA_FORM_AGENT_BINARY", ""))
        self.assertTrue(binary.is_absolute() and binary.is_file(),
                        "set UNICA_FORM_AGENT_BINARY to an immutable candidate binary")
        corpus = select_profile(load_acceptance_corpus(), "agent-evaluation")
        scenario, = [s for s in corpus["scenarios"] if s["evaluation"] == "form-handler-impact"]

        def evaluate(server, _):
            proof = driver.evaluate(
                server, scenario, driver.REPO / ".session-temp/acceptance-agent",
                fixture=driver.REPO / "tests/fixtures/acceptance/agent-form-handler",
                changed_paths=set(), source_roots=ROOTS, help_ref="references/use-cases/forms-ui.md",
                auditor=lambda records: audit(records, original),
            )
            self.assertEqual(source_observation(server.workspace / "src", server.workspace, ROOTS), original)
            final = json.loads((proof / "final.json").read_text(encoding="utf-8"))
            self.assertEqual(final["method"], METHOD)
            self.assertCountEqual(final["events"], EVENTS)
            self.assertTrue(final["answer"].strip())

            def finish(verification):
                (proof / "verification.json").write_text(json.dumps(verification), encoding="utf-8")
                driver.independent_review(proof, rubric=RUBRIC)
            return finish

        with tempfile.TemporaryDirectory() as directory, patch.object(acceptance, "BINARY", binary):
            target = Path(directory)
            original = prepare_workspace(driver.REPO / scenario["workspace"], target)
            corpus["scenarios"] = [{**scenario, "workspace": str(target)}]
            acceptance.run_corpus(self, corpus, scenario_driver=evaluate)
