#!/usr/bin/env python3
"""scripts/build-required.py: which pushes to main build a main-channel release."""

import contextlib
import importlib.util
import io
import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parent / "build-required.py"
spec = importlib.util.spec_from_file_location("build_required", SCRIPT)
build_required = importlib.util.module_from_spec(spec)
spec.loader.exec_module(build_required)

RUN = subprocess.run
BUILD_ID = "261124-12345678"


class BuildRequiredTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.git("init", "-q")
        self.git("config", "user.name", "Test")
        self.git("config", "user.email", "test@example.com")
        self.initial = self.commit("crates/core/src/lib.rs", "published")
        self.releases = {
            "river-pilot/main": {
                "body": json.dumps({"build_id": BUILD_ID}),
                "target_commitish": "stale-channel-tag",
            },
            f"river-pilot/main-{BUILD_ID}": {
                "draft": False,
                "target_commitish": self.initial,
            },
        }

    def git(self, *args):
        return RUN(
            ["git", *args],
            cwd=self.root,
            check=True,
            capture_output=True,
            text=True,
            timeout=10,
        ).stdout.strip()

    def commit(self, path, content="changed"):
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(content)
        self.git("add", path)
        self.git("-c", "core.hooksPath=/dev/null", "commit", "-qm", path)
        return self.git("rev-parse", "HEAD")

    def publish(self, sha):
        self.releases[f"river-pilot/main-{BUILD_ID}"]["target_commitish"] = sha

    def resolve(self, event="push", sha=None):
        output = self.root / "outputs"
        output.unlink(missing_ok=True)
        with (
            patch.dict(
                os.environ,
                {
                    "GITHUB_EVENT_NAME": event,
                    "GITHUB_SHA": sha or self.git("rev-parse", "HEAD"),
                    "GITHUB_OUTPUT": str(output),
                },
            ),
            patch.object(build_required, "release", side_effect=self.releases.get) as release,
            patch.object(
                build_required.subprocess,
                "run",
                side_effect=lambda *args, **kwargs: RUN(*args, cwd=self.root, **kwargs),
            ),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            build_required.main()
            if event != "push":
                release.assert_not_called()
        return output.read_text().strip() == "build=true"

    def test_a_push_of_only_what_no_build_reads_skips_the_build(self):
        for path in (
            "apps/ios/River Pilot/App.swift",
            "apps/android/app/build.gradle.kts",
            "docs/releasing.md",
            "README.md",
            "CONTRIBUTING.md",
            ".github/ISSUE_TEMPLATE/bug_report.yml",
            ".github/workflows/codeql.yml",
            ".github/workflows/river-pilot-android.yml",
            ".github/workflows/river-pilot-ios.yml",
            ".github/workflows/desktop-scenarios.yml",
            ".github/actions/desktop-scenarios/shard/action.yml",
        ):
            with self.subTest(path=path):
                self.git("reset", "-q", "--hard", self.initial)
                self.commit(path)
                self.assertFalse(self.resolve())

    def test_every_other_path_builds(self):
        for path in (
            "crates/core/src/config.rs",
            "apps/desktop/src/App.tsx",
            "apps/desktop/README.md",
            "skills/plan/SKILL.md",
            "scripts/release.sh",
            "scripts/build-required.py",
            ".github/workflows/river-pilot.yml",
            "Cargo.lock",
            "rust-toolchain.toml",
            "LICENSE",
            "NOTICE",
            "about.toml",
            "install.sh",
            "docs.rs",
            "a-new-top-level-folder/file",
        ):
            with self.subTest(path=path):
                self.git("reset", "-q", "--hard", self.initial)
                self.commit(path)
                self.assertTrue(self.resolve())

    def test_unpublished_changes_survive_later_commits_no_build_reads(self):
        self.commit("crates/core/src/config.rs")
        self.commit("docs/releasing.md")
        self.assertTrue(self.resolve())

    def test_a_published_change_is_not_built_again(self):
        self.publish(self.commit("crates/core/src/config.rs"))
        self.commit("docs/releasing.md")
        self.assertFalse(self.resolve())

    def test_reverted_inputs_need_no_build(self):
        self.commit("crates/core/src/lib.rs")
        self.commit("crates/core/src/lib.rs", "published")
        self.assertFalse(self.resolve())

    def test_deleted_and_renamed_inputs_build(self):
        self.git("rm", "-q", "crates/core/src/lib.rs")
        self.git("-c", "core.hooksPath=/dev/null", "commit", "-qm", "delete")
        self.assertTrue(self.resolve())
        self.git("reset", "-q", "--hard", self.initial)
        (self.root / "docs").mkdir()
        self.git("mv", "crates/core/src/lib.rs", "docs/lib.rs")
        self.git("-c", "core.hooksPath=/dev/null", "commit", "-qm", "rename")
        self.assertTrue(self.resolve())

    def test_the_published_or_an_older_revision_skips_the_build(self):
        self.assertFalse(self.resolve())
        self.publish(self.commit("crates/core/src/config.rs"))
        self.assertFalse(self.resolve(sha=self.initial))

    def test_the_first_main_build_builds(self):
        del self.releases["river-pilot/main"]
        self.commit("docs/releasing.md")
        self.assertTrue(self.resolve())

    def test_a_promoted_build_not_mirrored_is_built_again(self):
        self.publish(self.commit("crates/core/src/config.rs"))
        self.releases["river-pilot/main"]["body"] = json.dumps({"build_id": BUILD_ID, "mirrored": False})
        self.assertTrue(self.resolve())
        self.releases["river-pilot/main"]["body"] = json.dumps({"build_id": BUILD_ID, "mirrored": True})
        self.assertFalse(self.resolve())

    def test_anything_but_a_push_builds_without_asking(self):
        for event in ("workflow_dispatch", "pull_request"):
            with self.subTest(event=event):
                self.assertTrue(self.resolve(event=event))

    def test_a_partial_clone_compares_without_the_blobs(self):
        self.git("config", "uploadpack.allowFilter", "true")
        for case, path, expected in (
            ("changed", "crates/core/src/lib.rs", True),
            ("docs only", "docs/releasing.md", False),
        ):
            with self.subTest(case=case):
                self.git("reset", "-q", "--hard", self.initial)
                self.commit(path)
                clone = self.root / case.replace(" ", "-")
                self.git("clone", "-q", "--filter=blob:none", "--no-checkout", self.root.as_uri(), str(clone))
                with patch.object(self, "root", clone):
                    self.git("remote", "set-url", "origin", (clone / "missing").as_uri())
                    self.assertEqual(self.resolve(), expected)

    def test_a_broken_channel_fails(self):
        self.commit("crates/core/src/config.rs")
        for broken in (
            {"river-pilot/main": {"body": json.dumps({"build_id": "latest"})}},
            {f"river-pilot/main-{BUILD_ID}": None},
            {f"river-pilot/main-{BUILD_ID}": {"draft": True, "target_commitish": self.initial}},
            {f"river-pilot/main-{BUILD_ID}": {"draft": False, "target_commitish": "main"}},
        ):
            with self.subTest(broken=broken):
                saved = dict(self.releases)
                self.releases.update(broken)
                with self.assertRaises(ValueError):
                    self.resolve()
                self.releases = saved

    def test_diverged_history_fails(self):
        self.publish(self.commit("crates/core/src/config.rs"))
        self.git("reset", "-q", "--hard", self.initial)
        self.commit("crates/core/src/lib.rs", "another")
        with self.assertRaises(ValueError):
            self.resolve()


if __name__ == "__main__":
    unittest.main()
