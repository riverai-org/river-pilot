#!/usr/bin/env python3
"""The required "Linux checks": seven parts run at once as a matrix, the first
to fail cancels the others, and the check passes only when every part did. A
push to main runs neither the parts nor the check: its merge queue group ran
them on the same commit.

Reads river-pilot.yml with a YAML parser, and runs the gate's own script, with bash
and jq as the runner has them, against each result its needs can have;
mutations show each rule is checked.
"""

import copy
import json
import os
import subprocess
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parent.parent
RIVER_PILOT = ROOT / ".github" / "workflows" / "river-pilot.yml"
PARTS = {"rust", "clippy", "no-signin", "frontend-1", "frontend-2", "notices", "scripts"}
# Neither the parts nor the gate run for a push to main.
NOT_ON_MAIN = "!(github.event_name == 'push' && github.ref == 'refs/heads/main')"
# What `needs` holds for each way the parts can end, and whether the gate
# must pass: only the one matrix, succeeded.
OUTCOMES = [
    ({"linux-part": {"result": "success"}}, True),
    ({"linux-part": {"result": "failure"}}, False),
    ({"linux-part": {"result": "cancelled"}}, False),
    ({"linux-part": {"result": "skipped"}}, False),
    ({}, False),
    ({"linux-part": {"result": "success"}, "other": {"result": "success"}}, False),
    ({"other": {"result": "success"}}, False),
]


def load():
    return yaml.safe_load(RIVER_PILOT.read_text())


def gate_passes(step, needs):
    """Whether the gate's step, run as the runner runs it (`bash -e`), passes
    with `needs` as the parts left it."""
    env = {key: str(value) for key, value in (step.get("env") or {}).items()}
    env = {**os.environ, **{key: value for key, value in env.items() if "${{" not in value}}
    env["RESULTS"] = json.dumps(needs)
    ran = subprocess.run(
        ["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", step.get("run", "")],
        env=env,
        capture_output=True,
        text=True,
    )
    return ran.returncode == 0


def problems(data):
    """Why the Linux checks would not fail fast or not gate soundly."""
    found = []
    jobs = data.get("jobs") or {}
    part = jobs.get("linux-part") or {}
    strategy = part.get("strategy") or {}
    if strategy.get("fail-fast") is not True:
        found.append("the parts do not fail fast")
    include = (strategy.get("matrix") or {}).get("include") or []
    if {entry.get("part") for entry in include} != PARTS or len(include) != len(PARTS):
        found.append(f"the parts are not exactly {sorted(PARTS)}")
    if any(not entry.get("runner") for entry in include):
        found.append("a part names no runner")
    if part.get("runs-on") != "${{ matrix.runner }}":
        found.append("the parts do not run on the runner each names")
    if part.get("if") != "${{ " + NOT_ON_MAIN + " }}":
        found.append("the parts run for a push to main, or skip for something else")
    gate = jobs.get("linux") or {}
    if gate.get("name") != "Linux checks":
        found.append("the gate is not named Linux checks")
    if gate.get("needs") != ["linux-part"]:
        found.append("the gate does not need the parts alone")
    if gate.get("if") != "${{ always() && " + NOT_ON_MAIN + " }}":
        found.append("the gate does not run whatever the parts ended with, or runs for a push to main")
    steps = gate.get("steps") or []
    if len(steps) != 1:
        found.append("the gate is not one step")
    for step in steps:
        if "if" in step:
            found.append("the gate's step can be skipped")
        if "continue-on-error" in step:
            found.append("the gate's step continues on error")
        env = step.get("env") or {}
        if env.get("RESULTS") != "${{ toJSON(needs) }}":
            found.append("the gate does not read the parts' results")
        for needs, passes in OUTCOMES:
            if gate_passes(step, needs) != passes:
                found.append(f"the gate {'fails' if passes else 'passes'} with needs {needs}")
    for job in ("linux-part", "linux"):
        if "continue-on-error" in (jobs.get(job) or {}):
            found.append(f"{job} continues on error")
    return found


class LinuxChecksTests(unittest.TestCase):
    def test_the_parts_fail_fast_behind_one_gate(self):
        self.assertEqual(problems(load()), [])

    def test_each_rule_is_checked(self):
        river_pilot = load()

        def part(data):
            return data["jobs"]["linux-part"]

        mutations = {
            "fail-fast off": lambda d: part(d)["strategy"].update({"fail-fast": False}),
            "fail-fast gone": lambda d: part(d)["strategy"].pop("fail-fast"),
            "a part dropped": lambda d: part(d)["strategy"]["matrix"]["include"].pop(),
            "a part doubled": lambda d: part(d)["strategy"]["matrix"]["include"].append({"part": "rust", "name": "again"}),
            "the gate renamed": lambda d: d["jobs"]["linux"].update({"name": "Linux"}),
            "the gate needs more": lambda d: d["jobs"]["linux"].update({"needs": ["linux-part", "macos-check"]}),
            "the gate skipped on failure": lambda d: d["jobs"]["linux"].pop("if"),
            "the gate skipped on failure, still not on main": lambda d: d["jobs"]["linux"].update(
                {"if": "${{ " + NOT_ON_MAIN + " }}"}
            ),
            "the gate runs on main": lambda d: d["jobs"]["linux"].update({"if": "${{ always() }}"}),
            "the parts run on main": lambda d: part(d).pop("if"),
            "a part on no runner": lambda d: part(d)["strategy"]["matrix"]["include"][0].pop("runner"),
            "the parts on one runner": lambda d: part(d).update({"runs-on": "ubuntu-latest"}),
            "the gate counts nothing": lambda d: d["jobs"]["linux"]["steps"][0].update({"run": "true"}),
            "the gate commented out": lambda d: d["jobs"]["linux"]["steps"][0].update(
                {"run": "\n".join("# " + line for line in d["jobs"]["linux"]["steps"][0]["run"].splitlines())}
            ),
            "the gate names no need": lambda d: d["jobs"]["linux"]["steps"][0].update(
                {"run": d["jobs"]["linux"]["steps"][0]["run"].replace('keys == ["linux-part"] and ', "")}
            ),
            "the gate checks any need's result": lambda d: d["jobs"]["linux"]["steps"][0].update(
                {"run": d["jobs"]["linux"]["steps"][0]["run"].replace(
                    'keys == ["linux-part"] and .["linux-part"].result == "success"',
                    'length == 1 and all(.[]; .result == "success")',
                )}
            ),
            "the gate's step continues on error": lambda d: d["jobs"]["linux"]["steps"][0].update({"continue-on-error": True}),
            "the gate's step skippable": lambda d: d["jobs"]["linux"]["steps"][0].update({"if": "success()"}),
            "the gate reads nothing": lambda d: d["jobs"]["linux"]["steps"][0]["env"].update({"RESULTS": "{}"}),
            "a part allowed to fail": lambda d: part(d).update({"continue-on-error": True}),
        }
        for what, change in mutations.items():
            with self.subTest(mutation=what):
                data = copy.deepcopy(river_pilot)
                change(data)
                self.assertTrue(problems(data), what)


if __name__ == "__main__":
    unittest.main()
