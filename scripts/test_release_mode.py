#!/usr/bin/env python3
"""Every trigger, input and ref against what scripts/release-mode.sh decides.

A dispatch is decided by the input it was given alone, whatever ref it runs
on. Without one, a push of a release-* tag or a push to main publishes (the
release or main channel for River Pilot, and the signed APK for Android).
Before this rule, a Build only or Validate only dispatch of River Pilot, or an
Android dispatch without release, on a release-* tag published.
"""

import itertools
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "release-mode.sh"
WORKFLOWS = ROOT / ".github" / "workflows"

EVENTS = ("push", "pull_request", "merge_group", "workflow_dispatch", "schedule")
REFS = (
    "refs/heads/main",
    "refs/heads/topic",
    "refs/tags/release-2026-11-23",
    "refs/tags/v1",
    "refs/pull/7/merge",
    "refs/heads/gh-readonly-queue/main/pr-7-0123456789abcdef0123456789abcdef01234567",
)
RIVER_PILOT_ACTIONS = ("Build only", "Validate only", "Publish")
ANDROID_RELEASE = ("false", "true")


def mode(*args):
    result = subprocess.run(
        [str(SCRIPT), *args], capture_output=True, text=True, check=False
    )
    return result.returncode, result.stdout.strip(), result.stderr


def expected_river_pilot(event, ref, action):
    if event == "workflow_dispatch":
        return {"Build only": "unsigned", "Validate only": "validate", "Publish": "publish"}[action]
    if event == "push" and (ref.startswith("refs/tags/release-") or ref == "refs/heads/main"):
        return "publish"
    return "unsigned"


def expected_android(event, ref, release):
    if event == "workflow_dispatch":
        return "release" if release == "true" and ref == "refs/heads/main" else "none"
    if event == "push" and (ref.startswith("refs/tags/release-") or ref == "refs/heads/main"):
        return "release"
    return "none"


class ReleaseModeTests(unittest.TestCase):
    def test_every_river_pilot_trigger_action_and_ref(self):
        for event, ref, action in itertools.product(EVENTS, REFS, RIVER_PILOT_ACTIONS):
            with self.subTest(event=event, ref=ref, action=action):
                # Only a dispatch has an action; the others pass the empty input.
                given = action if event == "workflow_dispatch" else ""
                if event != "workflow_dispatch" and action != RIVER_PILOT_ACTIONS[0]:
                    continue
                code, out, err = mode("river-pilot", event, ref, given)
                self.assertEqual(code, 0, err)
                self.assertEqual(out, expected_river_pilot(event, ref, given))

    def test_every_android_trigger_input_and_ref(self):
        for event, ref, release in itertools.product(EVENTS, REFS, ANDROID_RELEASE):
            with self.subTest(event=event, ref=ref, release=release):
                code, out, err = mode("android", event, ref, release)
                self.assertEqual(code, 0, err)
                self.assertEqual(out, expected_android(event, ref, release))

    def test_a_dispatch_on_a_release_tag_does_only_what_it_was_asked(self):
        tag = "refs/tags/release-2026-11-23"
        self.assertEqual(mode("river-pilot", "workflow_dispatch", tag, "Build only")[1], "unsigned")
        self.assertEqual(mode("river-pilot", "workflow_dispatch", tag, "Validate only")[1], "validate")
        self.assertEqual(mode("river-pilot", "workflow_dispatch", tag, "Publish")[1], "publish")
        self.assertEqual(mode("android", "workflow_dispatch", tag, "false")[1], "none")
        self.assertEqual(mode("android", "workflow_dispatch", tag, "true")[1], "none")
        self.assertEqual(mode("river-pilot", "push", tag, "")[1], "publish")
        self.assertEqual(mode("android", "push", tag, "")[1], "release")

    def test_a_push_to_main_publishes_river_pilot_and_android_releases(self):
        self.assertEqual(mode("river-pilot", "push", "refs/heads/main", "")[1], "publish")
        self.assertEqual(mode("river-pilot", "push", "refs/heads/topic", "")[1], "unsigned")
        self.assertEqual(mode("river-pilot", "pull_request", "refs/heads/main", "")[1], "unsigned")
        self.assertEqual(mode("android", "push", "refs/heads/main", "")[1], "release")
        self.assertEqual(mode("android", "push", "refs/heads/main", "false")[1], "release")
        self.assertEqual(mode("android", "push", "refs/heads/topic", "")[1], "none")
        self.assertEqual(mode("android", "pull_request", "refs/heads/main", "")[1], "none")

    def test_a_merge_group_builds_unsigned_whatever_ref_it_names(self):
        # The merge queue's check of pull requests on top of main: never
        # signed or published, even with a ref that would publish on a push.
        for ref in REFS:
            with self.subTest(ref=ref):
                self.assertEqual(mode("river-pilot", "merge_group", ref, "")[1], "unsigned")
                self.assertEqual(mode("river-pilot", "merge_group", ref, "Publish")[1], "unsigned")
                self.assertEqual(mode("android", "merge_group", ref, "true")[1], "none")

    def test_an_unknown_input_or_workflow_fails(self):
        self.assertEqual(mode("river-pilot", "workflow_dispatch", "refs/heads/main", "Ship it")[0], 64)
        self.assertEqual(mode("android", "workflow_dispatch", "refs/heads/main", "yes")[0], 64)
        self.assertEqual(mode("ios", "push", "refs/heads/main", "")[0], 64)
        self.assertEqual(mode("river-pilot", "push")[0], 64)

    def test_the_workflows_decide_with_the_script(self):
        river_pilot = (WORKFLOWS / "river-pilot.yml").read_text()
        self.assertIn("scripts/release-mode.sh river-pilot", river_pilot)
        self.assertIn("RELEASE_MODE: ${{ needs.release-mode.outputs.mode }}", river_pilot)
        self.assertIn("needs.release-mode.outputs.mode != 'unsigned'", river_pilot)
        android = (WORKFLOWS / "river-pilot-android.yml").read_text()
        self.assertIn("scripts/release-mode.sh android", android)
        self.assertIn("needs.test.outputs.release == 'release'", android)
        # A push to main publishes the main channel, in the main channel's
        # publication group, unless it changed nothing a build reads, when
        # the release jobs skip.
        self.assertIn("github.ref == 'refs/heads/main'))", river_pilot)
        self.assertIn("(github.ref == 'refs/heads/main' && 'main')", river_pilot)
        self.assertIn(
            "RIVER_PILOT_CHANNEL: ${{ inputs.channel || (github.event_name == 'push' && github.ref == 'refs/heads/main' && 'main') || 'release' }}",
            river_pilot,
        )
        self.assertIn("scripts/build-required.py", river_pilot)
        self.assertIn("mode=skip", river_pilot)
        self.assertIn("needs.release-mode.outputs.mode != 'skip'", river_pilot)
        self.assertIn(
            "if: needs.release-mode.outputs.mode == 'publish' || needs.release-mode.outputs.mode == 'validate'",
            river_pilot,
        )
        self.assertIn("python3 scripts/test_build_required.py", river_pilot)
        # A merge queue's group runs the pull request's checks alone: the
        # release-mode job, which every release job needs, runs for a push
        # or a dispatch only, and the group never joins a publication.
        self.assertRegex(river_pilot, r"(?m)^  merge_group:\n    types: \[checks_requested\]\n")
        self.assertIn(
            "    if: github.event_name == 'workflow_dispatch' || (github.event_name == 'push' && (startsWith(github.ref, 'refs/tags/release-') || github.ref == 'refs/heads/main'))\n",
            river_pilot,
        )
        self.assertIn("    needs: release-mode\n", river_pilot)
        # The macOS build and tests need the release mode alone; only the
        # release job, which bundles and signs, waits for the Linux and Windows
        # desktop builds too, and for the macOS build to pass.
        self.assertIn(
            "    needs: [release-mode, macos, linux-desktop-release, windows-desktop-release, windows-signed-check]\n",
            river_pilot,
        )
        self.assertIn("needs.release-mode.result == 'success'", river_pilot)
        self.assertIn("needs.macos.result == 'success'", river_pilot)
        self.assertIn("|| format('river-pilot-{0}-{1}', github.event_name, github.ref) }}", river_pilot)
        self.assertIn("cancel-in-progress: ${{ github.event_name == 'pull_request' }}", river_pilot)
        self.assertNotIn("merge_group", river_pilot.split("\njobs:\n", 1)[1])
        # A ref alone no longer decides: every release-* check is a push's.
        for name, text in (("river-pilot.yml", river_pilot), ("river-pilot-android.yml", android)):
            for line in text.splitlines():
                if "startsWith(github.ref, 'refs/tags/release-')" in line:
                    with self.subTest(workflow=name, line=line.strip()):
                        self.assertIn("github.event_name == 'push'", line)

    def test_unsigned_windows_files_cannot_reach_a_release_once_signing_is_on(self):
        jobs = yaml.safe_load((WORKFLOWS / "river-pilot.yml").read_text())["jobs"]
        signing = "needs.release-mode.outputs.windows_signing"

        def uploads(job):
            return {
                step["with"]["name"]: step.get("if")
                for step in jobs[job].get("steps", [])
                if step.get("uses", "").startswith("actions/upload-artifact@")
            }

        fetch = next(
            step
            for step in jobs["macos-release"]["steps"]
            if step.get("name") == "Fetch the Windows desktop build"
        )
        unsigned = "river-pilot-desktop-windows-x86_64"
        # The release job reads the signed name, and only after this run's check:
        # a re-run still holds what the attempts before it uploaded.
        self.assertEqual(
            fetch["with"]["name"],
            f"{unsigned}${{{{ env.WINDOWS_SIGNING == 'true' && '-signed' || '' }}}}",
        )
        self.assertIn(
            "(env.WINDOWS_SIGNING != 'true' || needs.windows-signed-check.result == 'success')",
            fetch["if"],
        )
        # Re-run alone, the release job must see signing as it is now, not the
        # release-mode job's answer from an earlier attempt.
        self.assertNotIn("WINDOWS_SIGNING", jobs["macos-release"]["env"])
        self.assertNotIn(signing, str(jobs["macos-release"]))
        self.assertEqual(uploads("windows-desktop-release")[unsigned], f"{signing} != 'true'")
        self.assertIn(f"{unsigned}-signed", uploads("windows-signed-check"))
        for job in jobs:
            if job != "windows-signed-check":
                self.assertNotIn(f"{unsigned}-signed", uploads(job))
        self.assertIn(f"{signing} == 'true'", jobs["windows-signing-environment"]["if"])
        self.assertIn(
            "needs.windows-signing-environment.result == 'success'", jobs["windows-sign"]["if"]
        )
        for job in ("windows-signing-environment", "windows-sign", "windows-signed-check"):
            self.assertNotIn("continue-on-error", jobs[job])

    def test_only_the_windows_signing_job_can_sign(self):
        workflow = yaml.safe_load((WORKFLOWS / "river-pilot.yml").read_text())
        jobs = workflow["jobs"]
        # Azure trusts the environment, whichever job or workflow names it.
        self.assertEqual(
            [
                (path.name, name)
                for path in sorted(WORKFLOWS.glob("*.yml"))
                for name, job in yaml.safe_load(path.read_text())["jobs"].items()
                if "windows-signing" in str(job.get("environment"))
            ],
            [("river-pilot.yml", "windows-sign")],
        )
        self.assertEqual(
            jobs["windows-sign"]["permissions"], {"contents": "read", "id-token": "write"}
        )
        # The signing job compiles nothing and runs no install scripts.
        commands = "\n".join(step.get("run", "") for step in jobs["windows-sign"]["steps"])
        self.assertNotIn("build-windows-app.ps1", commands)
        self.assertIn("install --frozen-lockfile --ignore-scripts", commands)

    def test_windows_signing_names_every_missing_setting_before_it_signs(self):
        jobs = yaml.safe_load((WORKFLOWS / "river-pilot.yml").read_text())["jobs"]
        step, _ = jobs["windows-signing-environment"]["steps"]
        names = [
            f"WINDOWS_AZURE_SIGN_{name}"
            for name in ("PUBLISHER", "TENANT_ID", "CLIENT_ID", "ENDPOINT", "ACCOUNT", "PROFILE")
        ]
        self.assertEqual(step["env"], {name: f"${{{{ vars.{name} }}}}" for name in names})
        # Nothing the signing jobs read may escape this check.
        used = set(re.findall(r"vars\.(\w+)", f"{jobs['windows-sign']} {jobs['windows-signed-check']}"))
        self.assertEqual(used, set(names))
        for absent in ([], *([name] for name in names), names[1:3], names):
            with self.subTest(absent=absent):
                ran = subprocess.run(
                    ["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", step["run"]],
                    env={**os.environ, **{name: " " if name in absent else "set" for name in names}},
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(ran.returncode, 1 if absent else 0, ran.stdout + ran.stderr)
                self.assertEqual([name for name in names if name in ran.stdout], absent)

    def test_windows_signing_takes_exactly_the_builds_of_this_release(self):
        # A repository of its own: the version comes from its one commit.
        repo = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (repo / "scripts").mkdir()
        for name in ("windows-release-builds.py", "build-metadata.py"):
            shutil.copy(ROOT / "scripts" / name, repo / "scripts")
        identity = ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"]
        subprocess.run(["git", "init", "-q", repo], check=True)
        subprocess.run(
            ["git", "-C", repo, *identity, "commit", "-q", "--allow-empty", "-m", "t"], check=True
        )
        script = repo / "scripts" / "windows-release-builds.py"

        def metadata(channel):
            printed = subprocess.run(
                [sys.executable, repo / "scripts" / "build-metadata.py", "--channel", channel],
                capture_output=True,
                check=True,
                text=True,
            )
            return json.loads(printed.stdout)

        known = {channel: metadata(channel) for channel in ("main", "release")}

        def write(root, stage, channels):
            for name, channel in channels.items():
                build, meta = root / name, known[channel]
                build.mkdir(parents=True)
                if stage == "payload":
                    files = [
                        "river-pilot.exe",
                        "river-pilot-daemon.exe",
                        "river-pilot-installer.exe",
                        "THIRD-PARTY-NOTICES.txt",
                        "packaging.json",
                    ]
                    source = "bundle.json"
                    identity = {"commit_sha": meta["commit_sha"], "RiverPilotVersion": meta["version"]}
                else:
                    files = [
                        f"River-Pilot-windows-x86_64{end}"
                        for end in ("-setup.exe", ".msi", ".zip", ".tar.gz")
                    ]
                    source = "build.json"
                    identity = {"commit": meta["commit_sha"], "version": meta["version"]}
                for file in files:
                    (build / file).write_text("x")
                (build / source).write_text(json.dumps(identity))

        def edit(file, key, value):
            file.write_text(json.dumps({**json.loads(file.read_text()), key: value}))

        both = {"primary": "main", "release": "release"}
        # What to spoil in a push to main's two builds, and what the refusal must name.
        cases = [
            ("untouched", lambda root: root, None),
            ("no release build", lambda root: shutil.rmtree(root / "release"), "missing release"),
            ("no builds", lambda root: [shutil.rmtree(root / name) for name in both], "missing primary, release"),
            ("an extra build", lambda root: (root / "other").mkdir(), "unexpected other"),
            ("a stray file", lambda root: (root / "other.exe").write_text("x"), "unexpected other.exe"),
            ("an extra program", lambda root: (root / "release" / "other.exe").write_text("x"), "unexpected other.exe"),
            ("an extra folder in a build", lambda root: (root / "primary" / "more").mkdir(), "unexpected more"),
            ("builds swapped", lambda root: [
                (root / "primary").rename(root / "tmp"),
                (root / "release").rename(root / "primary"),
                (root / "tmp").rename(root / "release"),
            ], "The primary build is"),
        ]
        for stage, program, source, commit_key in (
            ("payload", "river-pilot-daemon.exe", "bundle.json", "commit_sha"),
            ("signed", "River-Pilot-windows-x86_64.msi", "build.json", "commit"),
        ):
            for name, spoil, refusal in [
                *cases,
                ("a missing file", lambda root, file=program: (root / "primary" / file).unlink(), f"missing {program}"),
                ("another commit", lambda root, file=source, key=commit_key: edit(root / "release" / file, key, "0" * 40), "0" * 40),
            ]:
                with self.subTest(stage=stage, case=name), tempfile.TemporaryDirectory() as tmp:
                    root = Path(tmp) / "builds"
                    write(root, stage, both)
                    spoil(root)
                    ran = subprocess.run(
                        [sys.executable, script, root, stage, "--channel", "main", "--auto-release", "true"],
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    if refusal:
                        self.assertEqual((ran.returncode, ran.stdout), (1, ""), ran.stderr)
                        self.assertIn(refusal, ran.stderr)
                    else:
                        self.assertEqual(ran.returncode, 0, ran.stderr)
                        self.assertEqual(
                            [(build["name"], build["version"]) for build in json.loads(ran.stdout)],
                            [(name, known[channel]["version"]) for name, channel in both.items()],
                        )
            # A tag or a dispatch publishes one channel: a second build is one too many.
            for channels, expected in (({"primary": "release"}, 0), (both, 1)):
                with self.subTest(stage=stage, channels=channels), tempfile.TemporaryDirectory() as tmp:
                    write(Path(tmp), stage, channels)
                    ran = subprocess.run(
                        [sys.executable, script, tmp, stage, "--channel", "release", "--auto-release", "false"],
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    self.assertEqual(ran.returncode, expected, ran.stderr)
        # Both jobs that touch signed files ask it, and look at nothing else.
        jobs = yaml.safe_load((WORKFLOWS / "river-pilot.yml").read_text())["jobs"]
        for job, stage in (("windows-sign", "payload"), ("windows-signed-check", "signed")):
            commands = "\n".join(step.get("run", "") for step in jobs[job]["steps"])
            self.assertRegex(commands, rf"windows-release-builds\.py \S+ {stage} ")
            self.assertNotIn("Get-ChildItem", commands)

    def test_windows_signing_needs_its_environment_limited_to_main_and_release_tags(self):
        jobs = yaml.safe_load((WORKFLOWS / "river-pilot.yml").read_text())["jobs"]
        _, step = jobs["windows-signing-environment"]["steps"]
        main, tags = {"type": "branch", "name": "main"}, {"type": "tag", "name": "release-*"}
        cases = [
            ("limited", True, [tags, main], 0),
            ("no limits", None, [], 1),
            ("limits off", False, [main, tags], 1),
            ("another branch", True, [main, {"type": "branch", "name": "*"}, tags], 1),
            ("a branch named like the tags", True, [main, {**tags, "type": "branch"}], 1),
            ("missing", None, None, 1),
        ]
        for name, limited, policies, expected in cases:
            with self.subTest(name), tempfile.TemporaryDirectory() as tmp:
                gh = Path(tmp) / "gh"
                environment = {"deployment_branch_policy": None if limited is None else {"custom_branch_policies": limited}}
                (Path(tmp) / "environment").write_text(json.dumps(environment))
                (Path(tmp) / "policies").write_text(json.dumps({"branch_policies": policies}))
                gh.write_text(
                    "#!/usr/bin/env bash\n"
                    f"[ {int(policies is None)} = 0 ] || {{ echo 'gh: Not Found (HTTP 404)' >&2; exit 1; }}\n"
                    f"file={tmp}/environment; case $2 in */deployment-branch-policies) file={tmp}/policies ;; esac\n"
                    'jq -r "$4" "$file"\n'
                )
                gh.chmod(0o755)
                ran = subprocess.run(
                    ["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", step["run"]],
                    env={**os.environ, "PATH": f"{tmp}:{os.environ['PATH']}", "GITHUB_REPOSITORY": "o/r"},
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(ran.returncode, expected, ran.stdout + ran.stderr)

    def test_auto_release_main_knob_and_release_mode_outputs(self):
        workflow = yaml.safe_load((WORKFLOWS / "river-pilot.yml").read_text())
        self.assertIn(workflow["env"]["AUTO_RELEASE_MAIN"], ("true", "false"))

        # iOS stays on release-* tags and dispatches only (paid macOS runners);
        # Android publishes automatically on main pushes as well as release-* tags.
        ios = yaml.safe_load((WORKFLOWS / "river-pilot-ios.yml").read_text())
        self.assertEqual(ios[True]["push"], {"tags": ["release-*"]})
        android_wf = yaml.safe_load((WORKFLOWS / "river-pilot-android.yml").read_text())
        self.assertEqual(
            android_wf[True]["push"],
            {"branches": ["main"], "tags": ["release-*"]},
        )
        self.assertNotIn("pull_request", android_wf[True])
        self.assertNotIn("merge_group", android_wf[True])

        # macos-release serializes every release-channel publication on a
        # distinct job-level concurrency slot without cancelling pending jobs.
        release_job = workflow["jobs"]["macos-release"]
        self.assertEqual(
            release_job["concurrency"],
            {
                "group": "${{ needs.release-mode.outputs.publishes_release == 'true' && 'river-pilot-publish-release-slot' || format('river-pilot-release-job-{0}', github.run_id) }}",
                "cancel-in-progress": False,
            },
        )
        self.assertEqual(
            release_job["env"]["AUTO_RELEASE"],
            "${{ needs.release-mode.outputs.auto_release }}",
        )

        # Warm builds reuse Linux assets and compiled dependencies rather than
        # duplicating tests or cross-building Linux daemons.
        macos_steps = {
            step["name"]: step
            for step in workflow["jobs"]["macos"]["steps"]
            if "name" in step
        }
        self.assertIn(
            "--linux-assets \"$RUNNER_TEMP/river-pilot-build/linux\"",
            macos_steps["Build the app and the Linux assets"]["run"],
        )
        linux_steps = {
            step["name"]: step
            for step in workflow["jobs"]["linux-desktop-release"]["steps"]
            if "name" in step
        }
        self.assertIn(
            "river-pilot-desktop-linux-$ARCH-release.tar.gz",
            linux_steps["Build the window and installer"]["run"],
        )
        self.assertEqual(
            linux_steps["Share the build with the release job"]["with"]["path"],
            "${{ runner.temp }}/river-pilot-desktop-linux-${{ matrix.arch }}*.tar.gz",
        )

        # macos-release publishes main before release (skipping release when
        # main skipped an older commit) and retains both sets of signed
        # artifacts separately.
        release_steps_by_name = {
            step["name"]: step for step in release_job["steps"] if "name" in step
        }
        release_step_names = list(release_steps_by_name)
        self.assertLess(
            release_step_names.index("Sign, notarize and validate or publish"),
            release_step_names.index("Sign, notarize and publish release channel"),
        )
        self.assertEqual(
            release_steps_by_name["Sign, notarize and publish release channel"]["if"],
            "env.RELEASE_MODE == 'publish' && env.AUTO_RELEASE == 'true' && env.RELEASE_SKIPPED != 'true'",
        )
        self.assertIn("Retain the release-channel app and manifest", release_step_names)

        # Run the actual release-mode step script across every trigger and knob state.
        mode_job = workflow["jobs"]["release-mode"]
        outputs = dict(mode_job["outputs"])
        self.assertEqual(outputs.pop("windows_signing"), "${{ env.WINDOWS_SIGNING }}")
        # One variable switches Windows signing, whatever the others hold.
        self.assertEqual(workflow["env"]["WINDOWS_SIGNING"], "${{ vars.WINDOWS_SIGNING == 'on' }}")
        self.assertEqual(
            outputs,
            {
                "mode": "${{ steps.mode.outputs.mode }}",
                "auto_release": "${{ steps.mode.outputs.auto_release }}",
                "publishes_release": "${{ steps.mode.outputs.publishes_release }}",
            },
        )
        step = next(s for s in mode_job["steps"] if s.get("id") == "mode")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            scripts_dir = root / "scripts"
            scripts_dir.mkdir()
            shutil.copy2(SCRIPT, scripts_dir / "release-mode.sh")
            stub = scripts_dir / "build-required.py"
            stub.write_text(
                "#!/usr/bin/env python3\n"
                "import os\n"
                "from pathlib import Path\n"
                "with Path(os.environ['GITHUB_OUTPUT']).open('a') as f:\n"
                "    f.write(f\"build={os.environ['STUB_BUILD_REQUIRED']}\\n\")\n"
            )
            stub.chmod(0o755)

            cases = [
                # (event, ref, action, channel, knob, build_required) -> expected outputs
                ("push", "refs/heads/main", "", "main", "true", "true", {"mode": "publish", "auto_release": "true", "publishes_release": "true"}),
                ("push", "refs/heads/main", "", "main", "false", "true", {"mode": "publish", "auto_release": "false", "publishes_release": "false"}),
                ("push", "refs/heads/main", "", "main", "true", "false", {"mode": "skip", "auto_release": "false", "publishes_release": "false"}),
                ("push", "refs/tags/release-2026-12-01", "", "release", "true", "true", {"mode": "publish", "auto_release": "false", "publishes_release": "true"}),
                ("workflow_dispatch", "refs/heads/main", "Publish", "main", "true", "true", {"mode": "publish", "auto_release": "false", "publishes_release": "false"}),
                ("workflow_dispatch", "refs/heads/main", "Publish", "release", "true", "true", {"mode": "publish", "auto_release": "false", "publishes_release": "true"}),
                ("workflow_dispatch", "refs/heads/main", "Validate only", "release", "true", "true", {"mode": "validate", "auto_release": "false", "publishes_release": "false"}),
                ("workflow_dispatch", "refs/heads/main", "Build only", "release", "true", "true", {"mode": "unsigned", "auto_release": "false", "publishes_release": "false"}),
                ("workflow_dispatch", "refs/heads/main", "Validate only", "main", "true", "true", {"mode": "validate", "auto_release": "false", "publishes_release": "false"}),
                ("workflow_dispatch", "refs/heads/main", "Build only", "main", "true", "true", {"mode": "unsigned", "auto_release": "false", "publishes_release": "false"}),
            ]
            for event, ref, action, channel, knob, required, expected in cases:
                with self.subTest(event=event, ref=ref, action=action, channel=channel, knob=knob, required=required):
                    runner_temp = root / "temp"
                    shutil.rmtree(runner_temp, ignore_errors=True)
                    runner_temp.mkdir()
                    gh_out = runner_temp / "github-output"
                    gh_out.write_text("")
                    env = {
                        **os.environ,
                        "EVENT": event,
                        "GITHUB_REF": ref,
                        "ACTION": action,
                        "RIVER_PILOT_CHANNEL": channel,
                        "AUTO_RELEASE_MAIN": knob,
                        "STUB_BUILD_REQUIRED": required,
                        "RUNNER_TEMP": str(runner_temp),
                        "GITHUB_OUTPUT": str(gh_out),
                    }
                    ran = subprocess.run(
                        ["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", step["run"]],
                        cwd=root,
                        env=env,
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    self.assertEqual(ran.returncode, 0, ran.stderr)
                    outputs = dict(
                        line.split("=", 1)
                        for line in gh_out.read_text().splitlines()
                        if "=" in line
                    )
                    self.assertEqual(outputs, expected)

    def test_provenance_attestations_are_pinned_scoped_and_publish_only(self):
        pin = "actions/attest@1e69f48acb82d1966a394da916b4c1698aa569d6"
        river_pilot = yaml.safe_load((WORKFLOWS / "river-pilot.yml").read_text())
        for name, job in river_pilot["jobs"].items():
            perms = job.get("permissions", {})
            if name == "macos-release":
                self.assertEqual(perms.get("id-token"), "write")
                self.assertEqual(perms.get("attestations"), "write")
            else:
                # The Windows signing job's token signs in to Azure; it attests nothing.
                if name != "windows-sign":
                    self.assertNotIn("id-token", perms, name)
                self.assertNotIn("attestations", perms, name)
        release_steps = river_pilot["jobs"]["macos-release"]["steps"]
        by_name = {step["name"]: step for step in release_steps if "name" in step}
        names = [step["name"] for step in release_steps if "name" in step]
        self.assertEqual(by_name["Attest build provenance"]["uses"], pin)
        self.assertEqual(
            by_name["Attest build provenance"]["if"],
            "env.RELEASE_MODE == 'publish' && env.RELEASE_CHECKSUMS != ''",
        )
        self.assertEqual(
            by_name["Attest build provenance"]["with"]["subject-checksums"],
            "${{ env.RELEASE_CHECKSUMS }}",
        )
        self.assertLess(
            names.index("Sign, notarize and validate or publish"),
            names.index("Attest build provenance"),
        )
        self.assertEqual(by_name["Attest release-channel build provenance"]["uses"], pin)
        self.assertEqual(
            by_name["Attest release-channel build provenance"]["if"],
            "env.RELEASE_MODE == 'publish' && env.AUTO_RELEASE == 'true' && env.RELEASE_SKIPPED != 'true' && env.AUTO_RELEASE_CHECKSUMS != ''",
        )
        self.assertEqual(
            by_name["Attest release-channel build provenance"]["with"]["subject-checksums"],
            "${{ env.AUTO_RELEASE_CHECKSUMS }}",
        )
        self.assertLess(
            names.index("Sign, notarize and publish release channel"),
            names.index("Attest release-channel build provenance"),
        )

        android = yaml.safe_load((WORKFLOWS / "river-pilot-android.yml").read_text())
        for name, job in android["jobs"].items():
            perms = job.get("permissions", {})
            if name == "release":
                self.assertEqual(perms.get("id-token"), "write")
                self.assertEqual(perms.get("attestations"), "write")
            else:
                self.assertNotIn("id-token", perms, name)
                self.assertNotIn("attestations", perms, name)
        android_steps = android["jobs"]["release"]["steps"]
        android_by_name = {step["name"]: step for step in android_steps if "name" in step}
        android_names = [step["name"] for step in android_steps if "name" in step]
        self.assertEqual(android_by_name["Attest build provenance"]["uses"], pin)
        self.assertEqual(
            android_by_name["Attest build provenance"]["with"]["subject-checksums"],
            "${{ runner.temp }}/android-SHA256SUMS",
        )
        self.assertLess(
            android_names.index("Publish"),
            android_names.index("Attest build provenance"),
        )

    def test_android_release_job_fails_closed_and_reuses_prebuilt_rust(self):
        android = yaml.safe_load((WORKFLOWS / "river-pilot-android.yml").read_text())
        release_job = android["jobs"]["release"]
        self.assertEqual(release_job["environment"], "mobile-release")
        assert release_job["if"] == (
            "needs.test.outputs.release == 'release' || "
            "(needs.options.outputs.mode == 'play' && github.ref == 'refs/heads/main')"
        )
        assert release_job["needs"] == ["options", "test", "native", "apk"]
        self.assertEqual(
            release_job["concurrency"],
            {"group": "river-pilot-android-release", "cancel-in-progress": False},
        )
        steps = release_job["steps"]
        by_name = {step["name"]: step for step in steps if "name" in step}
        names = [step["name"] for step in steps if "name" in step]
        self.assertEqual(steps[0].get("name"), "Check the signing secrets")
        self.assertLess(names.index("Check the signing secrets"), names.index("Decode the signing keystore"))
        self.assertLess(names.index("Decode the signing keystore"), names.index("Build and sign"))
        self.assertLess(names.index("Build and sign"), names.index("Publish"))
        self.assertEqual(by_name["Remove the signing keystore"]["if"], "always()")
        # A signed Play artifact must never advance the public GitHub release,
        # and a superseded main push skips attestation when Publish skipped.
        assert by_name["Publish"]["if"] == "needs.options.outputs.mode != 'play'"
        assert (
            by_name["Attest build provenance"]["if"]
            == "needs.options.outputs.mode != 'play' && env.RELEASE_SKIPPED != 'true'"
        )
        assert (
            by_name["Upload the Google Play bundle"]["if"]
            == "needs.options.outputs.mode == 'play'"
        )
        self.assertEqual(
            by_name["Build and sign"]["env"]["RIVER_PILOT_RUST_LIBRARIES"],
            "${{ runner.temp }}/rust-libraries",
        )
        self.assertEqual(
            by_name["Build and sign"]["env"]["RIVER_PILOT_KOTLIN_BINDING"],
            "${{ runner.temp }}/kotlin-binding",
        )
        # Only the signed step receives the same optional project as iOS and desktop.
        setting = "RIVER_PILOT_MIXPANEL_TOKEN"
        supplied = by_name["Build and sign"]["env"].pop(setting)
        assert supplied == "${{ vars." + setting + " }}"
        assert setting not in str(android)
        assert "RIVER_PILOT_ANDROID_MIXPANEL_TOKEN" not in str(android)
        # Never skip signing silently or fall back to an unsigned/debug APK.
        secret_names = (
            "RIVER_PILOT_ANDROID_KEYSTORE_BASE64",
            "RIVER_PILOT_ANDROID_KEYSTORE_PASSWORD",
            "RIVER_PILOT_ANDROID_KEY_ALIAS",
            "RIVER_PILOT_ANDROID_KEY_PASSWORD",
        )
        check_script = by_name["Check the signing secrets"]["run"]
        full_secrets = {name: f"secret-value-{idx}" for idx, name in enumerate(secret_names)}
        ok = subprocess.run(
            ["bash", "--noprofile", "--norc", "-c", check_script],
            env={**os.environ, **full_secrets},
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(ok.returncode, 0, ok.stderr)
        for missing_name in secret_names:
            with self.subTest(missing=missing_name):
                env = {**os.environ, **full_secrets, missing_name: ""}
                res = subprocess.run(
                    ["bash", "--noprofile", "--norc", "-c", check_script],
                    env=env,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertNotEqual(res.returncode, 0)
                combined = res.stdout + res.stderr
                self.assertIn(missing_name, combined)
                for secret_val in full_secrets.values():
                    self.assertNotIn(secret_val, combined)

        # Decode fails closed on empty payload and writes keystore with 0600 mode.
        decode_script = by_name["Decode the signing keystore"]["run"]
        with tempfile.TemporaryDirectory() as tmp:
            runner_temp = Path(tmp)
            gh_env = runner_temp / "gh-env"
            gh_env.write_text("")
            res_ok = subprocess.run(
                ["bash", "--noprofile", "--norc", "-c", decode_script],
                env={
                    **os.environ,
                    "RUNNER_TEMP": str(runner_temp),
                    "GITHUB_ENV": str(gh_env),
                    "RIVER_PILOT_ANDROID_KEYSTORE_BASE64": "a2V5c3RvcmU=",
                },
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(res_ok.returncode, 0, res_ok.stderr)
            ks = runner_temp / "river-pilot-android-release.jks"
            self.assertEqual(ks.read_bytes(), b"keystore")
            self.assertEqual(ks.stat().st_mode & 0o777, 0o600)

            ks.unlink()
            res_empty = subprocess.run(
                ["bash", "--noprofile", "--norc", "-c", decode_script],
                env={
                    **os.environ,
                    "RUNNER_TEMP": str(runner_temp),
                    "GITHUB_ENV": str(gh_env),
                    "RIVER_PILOT_ANDROID_KEYSTORE_BASE64": "",
                },
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(res_empty.returncode, 0)

    def test_android_release_script_prebuilt_inputs_and_apksigner_fail_closed(self):
        release_script = ROOT / "apps" / "android" / "scripts" / "android-release.sh"
        env_script = ROOT / "apps" / "android" / "scripts" / "env.sh"
        with tempfile.TemporaryDirectory() as tmp:
            android_dir = Path(tmp) / "android"
            scripts_dir = android_dir / "scripts"
            scripts_dir.mkdir(parents=True)
            shutil.copy2(release_script, scripts_dir / "android-release.sh")
            shutil.copy2(env_script, scripts_dir / "env.sh")

            # Stub check scripts so only android-release.sh logic is exercised.
            check_notices = scripts_dir / "check-notices.sh"
            check_notices.write_text("#!/usr/bin/env bash\nexit 0\n")
            check_notices.chmod(0o755)
            for helper in ("check-native-libs.py", "check-r8-keeps.py"):
                stub = scripts_dir / helper
                stub.write_text("#!/usr/bin/env python3\nimport sys\nsys.exit(0)\n")
                stub.chmod(0o755)

            gradle_log = Path(tmp) / "gradle-args.txt"
            gradlew = android_dir / "gradlew"
            gradlew.write_text(
                "#!/usr/bin/env bash\n"
                "set -euo pipefail\n"
                f'printf "%s\\n" "$@" > "{gradle_log}"\n'
                "mkdir -p app/build/outputs/apk/release app/build/outputs/mapping/release\n"
                'printf "signed-apk-bytes" > app/build/outputs/apk/release/app-release.apk\n'
                ": > app/build/outputs/mapping/release/mapping.txt\n"
                ": > app/build/outputs/mapping/release/usage.txt\n"
            )
            gradlew.chmod(0o755)

            sdk = Path(tmp) / "sdk"
            apksigner = sdk / "build-tools" / "36.0.0" / "apksigner"
            apksigner.parent.mkdir(parents=True)
            cert_hex = "a" * 64
            apksigner.write_text(
                "#!/usr/bin/env bash\n"
                'case "${STUB_APKSIGNER_MODE:-ok}" in\n'
                f'  ok) echo "Signer #1 certificate SHA-256 digest: {cert_hex}" ;;\n'
                '  fail) echo "DOES NOT VERIFY" >&2; exit 1 ;;\n'
                '  none) echo "Verified without digest" ;;\n'
                '  two) echo "Signer #1 certificate SHA-256 digest: ' + "a" * 64 + '"; '
                'echo "Signer #2 certificate SHA-256 digest: ' + "b" * 64 + '" ;;\n'
                "esac\n"
            )
            apksigner.chmod(0o755)

            keystore = Path(tmp) / "release.jks"
            keystore.write_bytes(b"jks")
            rust_libs = Path(tmp) / "rust-libs"
            rust_libs.mkdir()
            kotlin_binding = Path(tmp) / "kotlin-binding"
            kotlin_binding.mkdir()

            base_env = {
                **os.environ,
                "ANDROID_HOME": str(sdk),
                "RIVER_PILOT_ANDROID_KEYSTORE_PATH": str(keystore),
                "RIVER_PILOT_ANDROID_KEYSTORE_PASSWORD": "kspw",
                "RIVER_PILOT_ANDROID_KEY_ALIAS": "river-pilot",
                "RIVER_PILOT_ANDROID_KEY_PASSWORD": "kpw",
            }

            usage = "RIVER_PILOT_MIXPANEL_TOKEN"
            base_env[usage] = ""
            for bad in ("zz" * 16, "a" * 31, "a" * 33, "a" * 16 + "\n" + "b" * 16):
                refused = subprocess.run(
                    [str(scripts_dir / "android-release.sh"), "42"],
                    env={**base_env, usage: bad},
                    capture_output=True,
                    text=True,
                    check=False,
                )
                assert refused.returncode == 2
                assert usage in refused.stderr
                assert bad not in refused.stderr
                assert not gradle_log.exists()

            # Local mode (no prebuilt dirs): passes only version code.
            res = subprocess.run(
                [str(scripts_dir / "android-release.sh"), "42"],
                env=base_env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertEqual(
                gradle_log.read_text().splitlines(),
                ["--console=plain", "-PriverPilot.android.version.code=42", ":app:assembleRelease"],
            )
            self.assertIn("version_code=42", res.stdout)
            self.assertIn(f"certificate_sha256={cert_hex}", res.stdout)

            # CI mode (prebuilt dirs): passes both Gradle properties.
            ci_env = {
                **base_env,
                usage: " " + "aF" * 16 + "\n",
                "RIVER_PILOT_RUST_LIBRARIES": str(rust_libs),
                "RIVER_PILOT_KOTLIN_BINDING": str(kotlin_binding),
            }
            res_ci = subprocess.run(
                [str(scripts_dir / "android-release.sh"), "43"],
                env=ci_env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(res_ci.returncode, 0, res_ci.stderr)
            self.assertEqual(
                gradle_log.read_text().splitlines(),
                [
                    "--console=plain",
                    "-PriverPilot.android.version.code=43",
                    f"-PriverPilot.rustLibrariesDir={rust_libs}",
                    f"-PriverPilot.kotlinBindingDir={kotlin_binding}",
                    ":app:assembleRelease",
                ],
            )

            # Invalid or relative prebuilt paths fail closed before Gradle runs.
            for var, bad in (
                ("RIVER_PILOT_RUST_LIBRARIES", str(Path(tmp) / "missing-libs")),
                ("RIVER_PILOT_RUST_LIBRARIES", "relative/libs"),
                ("RIVER_PILOT_KOTLIN_BINDING", str(Path(tmp) / "missing-binding")),
                ("RIVER_PILOT_KOTLIN_BINDING", "relative/binding"),
            ):
                with self.subTest(var=var, bad=bad):
                    gradle_log.unlink(missing_ok=True)
                    bad_env = {**base_env, var: bad}
                    if bad.startswith("relative/"):
                        (android_dir / bad).mkdir(parents=True, exist_ok=True)
                    failed = subprocess.run(
                        [str(scripts_dir / "android-release.sh"), "44"],
                        env=bad_env,
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    self.assertNotEqual(failed.returncode, 0)
                    self.assertFalse(gradle_log.exists())

            # Unsigned/bad/ambiguous apksigner verification fails closed.
            for signer_mode in ("fail", "none", "two"):
                with self.subTest(apksigner_mode=signer_mode):
                    failed = subprocess.run(
                        [str(scripts_dir / "android-release.sh"), "45"],
                        env={**ci_env, "STUB_APKSIGNER_MODE": signer_mode},
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    self.assertNotEqual(failed.returncode, 0)


class ScriptModeTests(unittest.TestCase):
    def test_every_shell_script_with_a_shebang_is_executable(self):
        # The release workflow runs these directly. One imported without its
        # executable bit (scripts/linux-bundle.sh) left the Linux desktops
        # out of a release, which took it for an older revision.
        listing = subprocess.run(
            ["git", "ls-files", "-s", "--", "*.sh"],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=True,
        ).stdout
        not_executable = []
        for line in listing.splitlines():
            meta, path = line.split("\t", 1)
            mode = meta.split()[0]
            with open(ROOT / path, "rb") as script:
                has_shebang = script.read(2) == b"#!"
            if has_shebang and mode != "100755":
                not_executable.append(path)
        self.assertEqual(not_executable, [])


class DispatchOptionsTests(unittest.TestCase):
    def test_each_dispatch_combination_and_ref(self):
        workflow = yaml.safe_load((WORKFLOWS / "river-pilot-android.yml").read_text())
        script = workflow["jobs"]["options"]["steps"][0]["run"]
        for (
            event,
            main,
            release,
            play,
            export,
            snippet,
            certificate,
        ) in itertools.product(
            ("push", "workflow_dispatch"),
            (False, True),
            (False, True),
            (False, True),
            (False, True),
            (False, True),
            (False, True),
        ):
            with (
                self.subTest(
                    event=event,
                    main=main,
                    release=release,
                    play=play,
                    export=export,
                    snippet=snippet,
                    certificate=certificate,
                ),
                tempfile.TemporaryDirectory() as directory,
            ):
                output = Path(directory) / "output"
                env = {
                    "PATH": os.environ["PATH"],
                    "EVENT": event,
                    "GITHUB_REF": "refs/heads/main"
                    if main
                    else "refs/tags/release-test",
                    "RELEASE": str(release).lower(),
                    "PLAY_BUNDLE": str(play).lower(),
                    "EXPORT_PLAY_SIGNING_KEY": str(export).lower(),
                    "OWNERSHIP_SNIPPET": "SYNTHETIC_REGISTRATION_SNIPPET"
                    if snippet
                    else "",
                    "OWNERSHIP_CERTIFICATE": "ab" * 32 if certificate else "",
                    "GITHUB_OUTPUT": str(output),
                }
                result = subprocess.run(
                    ["bash", "-c", script],
                    env=env,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                invalid = event == "workflow_dispatch" and (
                    (export and (release or play or snippet or certificate))
                    or snippet != certificate
                    or (snippet and (release or play))
                    or (play and release)
                    or ((snippet or play or export) and not main)
                )
                if invalid:
                    assert result.returncode != 0
                    assert not output.exists()
                else:
                    mode = "app"
                    if event == "workflow_dispatch":
                        if export:
                            mode = "key-export"
                        elif snippet:
                            mode = "ownership"
                        elif play:
                            mode = "play"
                    assert result.returncode == 0, result.stderr
                    assert output.read_text().strip() == f"mode={mode}"


if __name__ == "__main__":
    unittest.main()
