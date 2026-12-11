#!/usr/bin/env python3
"""Only the runs a workflow names save a cache: every step that saves one
waits on that workflow's CACHE_SAVE flag, and nothing else saves.

The repository has 10 GB of cache space. Caches saved by pull requests and
merge queue groups, under refs that are soon gone, evicted main's, and a
publish then rebuilt from a cold cache. So each workflow that saves caches
defines CACHE_SAVE once, at the top, as one exact expression (FLAGS), and
each saving step carries exactly SAVE, or SAVE_UNLESS_HIT naming the
restore step it pairs with. The workflows are read with a YAML parser and
compared as data: no condition is evaluated, so none can be written to
look safe and save anyway.
"""

import copy
import re
import tempfile
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"
ACTIONS = ROOT / ".github" / "actions"

# Each workflow that saves caches, and the one definition its CACHE_SAVE has.
FLAGS = {
    # A push to main: a pull request and a merge queue's group save none.
    "river-pilot.yml": "${{ github.event_name == 'push' && github.ref == 'refs/heads/main' }}",
    # A dispatch on main: the runs of a release-* tag, or of a dispatch
    # elsewhere, restore what it saved.
    "river-pilot-ios.yml": "${{ github.ref == 'refs/heads/main' }}",
    "river-pilot-ios-e2e.yml": "${{ github.ref == 'refs/heads/main' }}",
    "river-pilot-ios-perf.yml": "${{ github.ref == 'refs/heads/main' }}",
    # A push to main or a dispatch on main: runs of a release-* tag restore what it saved.
    "river-pilot-android.yml": "${{ github.ref == 'refs/heads/main' }}",
}
SAVE = "${{ env.CACHE_SAVE == 'true' }}"
SAVE_UNLESS_HIT = re.compile(r"\$\{\{ env\.CACHE_SAVE == 'true' && steps\.([A-Za-z0-9_-]+)\.outputs\.cache-hit != 'true' \}\}")
# Savers with no switch of their own, each named: any other fails.
KNOWN_SAVERS = {
    ("river-pilot-ios.yml", "ruby/setup-ruby@", "bundler-cache"),
    ("river-pilot-ios-profiles.yml", "ruby/setup-ruby@", "bundler-cache"),
}
# Local actions that are not composite, whose code this test cannot read,
# each reviewed by hand: none.
REVIEWED_LOCAL_ACTIONS = set()
FLAG = "CACHE_SAVE"


def load(path):
    return yaml.safe_load(Path(path).read_text())


def workflow_files(folder=None):
    """Every workflow GitHub runs: `.yml` and `.yaml` alike."""
    folder = folder or WORKFLOWS
    return sorted([*folder.glob("*.yml"), *folder.glob("*.yaml")])


def read_action(uses):
    """A local action's metadata, by its `uses:`; None when it has none."""
    folder = ROOT / uses.removeprefix("./")
    for name in ("action.yml", "action.yaml"):
        if (folder / name).is_file():
            return load(folder / name)
    return None


def action_name(uses):
    """A `uses:` with its owner and repository in lower case, as GitHub
    matches them; the path inside the repository keeps its case."""
    path, at, ref = str(uses).partition("@")
    parts = path.split("/")
    if len(parts) >= 2 and not path.startswith(("./", "docker://")):
        parts[0], parts[1] = parts[0].lower(), parts[1].lower()
    return "/".join(parts) + at + ref


def mentions(value, path=()):
    """(path, text) for every key and string under `value` that names the flag."""
    if isinstance(value, dict):
        for key, item in value.items():
            if FLAG in str(key):
                yield path + (key,), str(key)
            yield from mentions(item, path + (key,))
    elif isinstance(value, list):
        for index, item in enumerate(value):
            yield from mentions(item, path + (index,))
    elif isinstance(value, str) and FLAG in value:
        yield path, value


def step_problems(steps, workflow, where, read=read_action):
    """(problems, whether any step saves) for a list of steps, a local
    composite action's steps included."""
    problems, saves = [], False
    by_id = {step.get("id"): step for step in steps if isinstance(step, dict) and step.get("id")}
    for number, step in enumerate(steps, 1):
        at = f"{where} step {number} ({step.get('name') or step.get('uses') or step.get('run', '')[:30]})" if isinstance(step, dict) else f"{where} step {number}"
        if not isinstance(step, dict):
            problems.append(f"{at}: not a mapping")
            continue
        uses = action_name(step.get("uses", ""))
        inputs = step.get("with") or {}
        condition = step.get("if")
        # The flag is named only where a save is held back by it: anywhere
        # else (an env value, a script, an input) it could be set for the
        # steps after, through GITHUB_ENV.
        allowed = set()
        if uses.startswith(("actions/cache/save@",)) and (condition == SAVE or SAVE_UNLESS_HIT.fullmatch(str(condition))):
            allowed.add(("if",))
        if uses.startswith("Swatinem/rust-cache@".lower()) or uses.startswith("swatinem/rust-cache@"):
            if inputs.get("save-if") == SAVE:
                allowed.add(("with", "save-if"))
        for path, _text in mentions(step):
            if path not in allowed:
                problems.append(f"{at}: names {FLAG} at {'.'.join(map(str, path))}, where it could be set for the steps after")
        if uses.startswith("./"):
            action = read(uses)
            runs = (action or {}).get("runs") or {}
            if runs.get("using") == "composite":
                # Its prose (name, description) runs nothing.
                for path, _text in mentions({k: v for k, v in (action or {}).items() if k not in ("runs", "name", "description", "author", "branding")}):
                    problems.append(f"{at} → {uses}: names {FLAG} at {'.'.join(map(str, path))}")
                inner, inner_saves = step_problems(runs.get("steps") or [], workflow, f"{at} → {uses}", read)
                problems += inner
                saves = saves or inner_saves
            elif uses.split("@")[0] not in REVIEWED_LOCAL_ACTIONS:
                problems.append(f"{at}: {uses} is a local action this test cannot read ({runs.get('using') or 'no action.yml'}); review it and name it in REVIEWED_LOCAL_ACTIONS")
            continue
        if uses.startswith("actions/cache@"):
            problems.append(f"{at}: actions/cache saves in its post step, which nothing can hold back; use actions/cache/restore and actions/cache/save")
        elif uses.startswith("actions/cache/save@"):
            saves = True
            paired = SAVE_UNLESS_HIT.fullmatch(str(condition)) if condition is not None else None
            if condition == SAVE:
                pass
            elif paired:
                restore = by_id.get(paired[1])
                if restore is None or not str(restore.get("uses", "")).startswith("actions/cache/restore@"):
                    problems.append(f"{at}: its condition names {paired[1]}, which is not an actions/cache/restore step here")
                else:
                    restored = restore.get("with") or {}
                    if inputs.get("path") != restored.get("path"):
                        problems.append(f"{at}: saves another path than {paired[1]} restores")
                    if inputs.get("key") not in (restored.get("key"), f"${{{{ steps.{paired[1]}.outputs.cache-primary-key }}}}"):
                        problems.append(f"{at}: saves under another key than {paired[1]} restores")
            else:
                problems.append(f"{at}: saves unless its if is exactly {SAVE} or {SAVE_UNLESS_HIT.pattern}")
        elif uses.startswith("actions/cache/restore@"):
            pass
        elif uses.startswith("swatinem/rust-cache@"):
            # save-if false restores another job's cache and never saves;
            # any other value but the flag could save. A lookup restores
            # nothing, so one that saved would save an empty target.
            if inputs.get("lookup-only") not in (None, False) and inputs.get("save-if") is not False:
                problems.append(f"{at}: a lookup-only rust-cache saves unless its save-if is false")
            if inputs.get("save-if") is False:
                pass
            else:
                saves = True
                if inputs.get("save-if") != SAVE:
                    problems.append(f"{at}: saves unless its save-if is exactly {SAVE} or false")
        else:
            cached = sorted(key for key, value in inputs.items() if "cache" in str(key) and value not in (False, "false", "", None))
            named = "cache" in uses.split("@")[0].lower()
            if cached or named:
                known = any(workflow == w and uses.startswith(u) and key in cached for w, u, key in KNOWN_SAVERS)
                if not known:
                    problems.append(f"{at}: {uses} may save a cache ({', '.join(cached) or 'its name'}); give it CACHE_SAVE or name it in KNOWN_SAVERS")
    return problems, saves


def workflow_problems(name, data, read=read_action):
    """Every way a workflow's caches could be saved outside the runs its
    CACHE_SAVE names."""
    problems, saves = [], False
    env = data.get("env") or {}
    for job_name, job in (data.get("jobs") or {}).items():
        where = f"{name} job {job_name}"
        if not isinstance(job, dict):
            problems.append(f"{where}: not a mapping")
            continue
        if "uses" in job:
            problems.append(f"{where}: calls a reusable workflow, which this test does not read")
            continue
        for path, _text in mentions({key: value for key, value in job.items() if key != "steps"}):
            problems.append(f"{where}: names {FLAG} at {'.'.join(map(str, path))}")
        job_problems, job_saves = step_problems(job.get("steps") or [], name, where, read)
        problems += job_problems
        saves = saves or job_saves
    outside_jobs = {key: value for key, value in data.items() if key != "jobs"}
    for path, _text in mentions(outside_jobs):
        if path != ("env", FLAG):
            problems.append(f"{name}: names {FLAG} at {'.'.join(map(str, path))}")
    if name in FLAGS:
        if env.get("CACHE_SAVE") != FLAGS[name]:
            problems.append(f"{name}: CACHE_SAVE must be exactly {FLAGS[name]}")
    elif saves:
        problems.append(f"{name}: saves caches but has no CACHE_SAVE in FLAGS")
    elif "CACHE_SAVE" in env:
        problems.append(f"{name}: defines CACHE_SAVE but saves nothing; add it to FLAGS or drop it")
    return problems


class CacheSaveTests(unittest.TestCase):
    def test_every_workflow_saves_only_when_its_flag_says(self):
        for path in workflow_files():
            with self.subTest(workflow=path.name):
                self.assertEqual(workflow_problems(path.name, load(path)), [])

    def test_the_flags_are_these(self):
        for name, flag in FLAGS.items():
            with self.subTest(workflow=name):
                self.assertEqual(load(WORKFLOWS / name)["env"]["CACHE_SAVE"], flag)

    def test_a_pull_request_and_a_merge_group_save_no_cargo_cache_in_river_pilot_yml(self):
        """river-pilot.yml's flag holds for a push to main alone. The checks a pull
        request or a group runs restore the Cargo caches and never save
        them (save-if false); the jobs that save them run for a push to main
        alone, and save under the flag."""
        data = load(WORKFLOWS / "river-pilot.yml")
        self.assertEqual(data["env"]["CACHE_SAVE"], "${{ github.event_name == 'push' && github.ref == 'refs/heads/main' }}")
        for job in ("linux-part", "macos-check"):
            with self.subTest(job=job):
                caches = [s for s in data["jobs"][job]["steps"] if str(s.get("uses", "")).startswith("Swatinem/rust-cache@")]
                self.assertTrue(caches)
                for cache in caches:
                    self.assertIs(cache["with"]["save-if"], False)
        for job, checks in (("cargo-cache-linux", "linux-part"), ("cargo-cache-macos-check", "macos-check")):
            with self.subTest(job=job):
                self.assertEqual(data["jobs"][job]["if"], "github.event_name == 'push' && github.ref == 'refs/heads/main'")
                _problems, saves = step_problems(data["jobs"][job]["steps"], "river-pilot.yml", job)
                self.assertTrue(saves)
                # It saves the cache the checks restore: the same key.
                restored = next(s for s in data["jobs"][checks]["steps"] if str(s.get("uses", "")).startswith("Swatinem/rust-cache@"))["with"]
                for step in data["jobs"][job]["steps"]:
                    if str(step.get("uses", "")).startswith("Swatinem/rust-cache@"):
                        same = {k: v for k, v in step["with"].items() if k not in ("save-if", "lookup-only")}
                        self.assertEqual(same, {k: v for k, v in restored.items() if k != "save-if"})

    def test_a_save_outside_the_flag_is_caught(self):
        river_pilot = load(WORKFLOWS / "river-pilot.yml")
        local = ("./.github/actions/cargo-about", "./.github/actions/zig-tools")

        def step(data, job, uses_prefix, name=None):
            return next(s for s in data["jobs"][job]["steps"] if str(s.get("uses", "")).startswith(uses_prefix) and (name is None or s.get("name") == name))

        def mutate(change):
            data = copy.deepcopy(river_pilot)
            actions = {uses: copy.deepcopy(read_action(uses)) for uses in local}
            change(data, actions)
            return workflow_problems("river-pilot.yml", data, lambda uses: actions[uses] if uses in actions else read_action(uses))

        def zig(actions):
            return next(s for s in actions["./.github/actions/zig-tools"]["runs"]["steps"] if str(s.get("uses", "")).startswith("actions/cache/save@"))

        def about_save(actions):
            return next(s for s in actions["./.github/actions/cargo-about"]["runs"]["steps"] if str(s.get("uses", "")).startswith("actions/cache/save@"))

        mutations = {
            "rust-cache without save-if": lambda d, a: step(d, "cargo-cache-linux", "Swatinem/rust-cache@", "Restore the Cargo cache, and save it")["with"].pop("save-if"),
            "a restore-only rust-cache that saves": lambda d, a: step(d, "linux-part", "Swatinem/rust-cache@", "Restore the Cargo cache, saved on main")["with"].update({"save-if": True}),
            "a restore-only rust-cache saving on another condition": lambda d, a: step(d, "linux-part", "Swatinem/rust-cache@", "Restore the Cargo cache, saved on main")["with"].update({"save-if": "${{ github.event_name == 'push' }}"}),
            "a restore-only rust-cache without save-if": lambda d, a: step(d, "linux-part", "Swatinem/rust-cache@", "Restore the Cargo cache, saved on main")["with"].pop("save-if"),
            "rust-cache saving in a pull request": lambda d, a: step(d, "macos-check", "Swatinem/rust-cache@")["with"].update({"save-if": "${{ github.event_name != 'merge_group' }}"}),
            "a lookup that saves under the flag": lambda d, a: step(d, "cargo-cache-linux", "Swatinem/rust-cache@", "Look up the Cargo cache")["with"].update({"save-if": "${{ env.CACHE_SAVE == 'true' }}"}),
            "a lookup without save-if": lambda d, a: step(d, "cargo-cache-macos-check", "Swatinem/rust-cache@", "Look up the Cargo cache")["with"].pop("save-if"),
            "a save with no condition": lambda d, a: zig(a).pop("if"),
            "a save whose condition also says || true": lambda d, a: zig(a).update({"if": "${{ env.CACHE_SAVE == 'true' || true }}"}),
            "a save paired with no restore step": lambda d, a: zig(a).update({"if": "${{ env.CACHE_SAVE == 'true' && steps.nothing.outputs.cache-hit != 'true' }}"}),
            "a save of another path": lambda d, a: zig(a)["with"].update({"path": "~"}),
            "a save under another key": lambda d, a: zig(a)["with"].update({"key": "anything"}),
            "actions/cache, which saves in its post step": lambda d, a: d["jobs"]["linux-part"]["steps"].append({"uses": "actions/cache@55cc8345863c7cc4c66a329aec7e433d2d1c52a9", "with": {"path": "x", "key": "y"}}),
            "a job that sets CACHE_SAVE": lambda d, a: d["jobs"]["linux-part"].setdefault("env", {}).update({"CACHE_SAVE": "true"}),
            "a step that sets CACHE_SAVE": lambda d, a: step(d, "macos-check", "Swatinem/rust-cache@").setdefault("env", {}).update({"CACHE_SAVE": "true"}),
            "a composite save step that sets CACHE_SAVE": lambda d, a: zig(a).setdefault("env", {}).update({"CACHE_SAVE": "true"}),
            "a script that sets CACHE_SAVE for the steps after": lambda d, a: d["jobs"]["linux-part"]["steps"].insert(1, {"run": 'echo "CACHE_SAVE=true" >> "$GITHUB_ENV"'}),
            "the flag changed": lambda d, a: d["env"].update({"CACHE_SAVE": "${{ github.ref == 'refs/heads/main' }}"}),
            "the flag gone": lambda d, a: d["env"].pop("CACHE_SAVE"),
            "a setup action that caches": lambda d, a: d["jobs"]["linux-part"]["steps"].append({"uses": "actions/setup-node@v4", "with": {"cache": "pnpm"}}),
            "cargo-about saving outside the flag": lambda d, a: about_save(a).update({"if": "steps.archive.outputs.cache-hit != 'true'"}),
            "cargo-about saving with actions/cache": lambda d, a: a["./.github/actions/cargo-about"]["runs"]["steps"].append({"uses": "actions/cache@55cc8345863c7cc4c66a329aec7e433d2d1c52a9", "with": {"path": "x", "key": "y"}}),
            "an env value that sets the flag through GITHUB_ENV": lambda d, a: d["jobs"]["linux-part"]["steps"].insert(
                1, {"env": {"EXPORTS": "CACHE_SAVE=true"}, "run": 'printf "%s\\n" "$EXPORTS" >> "$GITHUB_ENV"'}
            ),
            "a script input that exports the flag": lambda d, a: d["jobs"]["linux-part"]["steps"].insert(
                1, {"uses": "actions/github-script@v7", "with": {"script": "core.exportVariable('CACHE_SAVE', 'true')"}}
            ),
            "a workflow env value naming the flag": lambda d, a: d["env"].update({"OTHER": "CACHE_SAVE=true"}),
            "a composite step that names the flag": lambda d, a: a["./.github/actions/cargo-about"]["runs"]["steps"].insert(0, {"run": 'echo "CACHE_SAVE=true" >> "$GITHUB_ENV"', "shell": "bash"}),
            "an unguarded save spelled in another case": lambda d, a: d["jobs"]["linux-part"]["steps"].append(
                {"uses": "Actions/Cache/save@55cc8345863c7cc4c66a329aec7e433d2d1c52a9", "with": {"path": "x", "key": "y"}}
            ),
        }
        for what, change in mutations.items():
            with self.subTest(mutation=what):
                self.assertTrue(mutate(change), what)

    def test_a_yaml_workflow_is_read_too(self):
        with tempfile.TemporaryDirectory() as folder:
            folder = Path(folder)
            (folder / "a.yml").write_text("jobs: {}\n")
            (folder / "extra.yaml").write_text(
                "on: merge_group\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n"
                "      - uses: actions/cache/save@v4\n        with: {path: x, key: y}\n"
            )
            files = workflow_files(folder)
            self.assertEqual([path.name for path in files], ["a.yml", "extra.yaml"])
            found = workflow_problems("extra.yaml", load(folder / "extra.yaml"))
            self.assertTrue(any("saves unless its if" in why for why in found), found)

    def test_a_local_action_this_test_cannot_read_fails(self):
        data = {"jobs": {"build": {"steps": [{"uses": "./.github/actions/node-thing"}]}}}
        for runs in ({"using": "node24", "main": "index.js"}, {"using": "docker", "image": "Dockerfile"}, None):
            with self.subTest(runs=runs):
                found = workflow_problems("other.yml", data, lambda _uses: {"runs": runs} if runs else None)
                self.assertTrue(any("a local action this test cannot read" in why for why in found), found)

    def test_another_workflow_that_saves_needs_a_flag(self):
        data = {"jobs": {"build": {"steps": [{"uses": "Swatinem/rust-cache@v2", "with": {"save-if": SAVE}}]}}}
        self.assertIn("other.yml: saves caches but has no CACHE_SAVE in FLAGS", workflow_problems("other.yml", data))


if __name__ == "__main__":
    unittest.main()
