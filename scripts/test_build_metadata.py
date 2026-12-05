import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("build-metadata.py")


class BuildMetadataTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix="river-pilot build metadata-")
        self.addCleanup(self.directory.cleanup)
        self.repo = Path(self.directory.name)
        self.env = {
            **os.environ,
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_AUTHOR_NAME": "River Pilot Test",
            "GIT_AUTHOR_EMAIL": "test@example.invalid",
            "GIT_COMMITTER_NAME": "River Pilot Test",
            "GIT_COMMITTER_EMAIL": "test@example.invalid",
            "GIT_AUTHOR_DATE": "2030-01-01T12:00:00+00:00",
            "GIT_COMMITTER_DATE": "2026-09-29T00:30:00+14:00",
        }
        self.git("init", "--initial-branch=main")
        self.git("config", "core.abbrev", "4")
        self.git("config", "commit.gpgsign", "false")

    def git(self, *args):
        return subprocess.run(
            ["git", "-C", str(self.repo), *args],
            env=self.env,
            check=True,
            capture_output=True,
            text=True,
            timeout=10,
        ).stdout.strip()

    def commit(self, content):
        (self.repo / "input.txt").write_text(content)
        self.git("add", "input.txt")
        self.git("commit", "--message", content)
        return self.git("rev-parse", "HEAD")

    def metadata(self, timezone="UTC", channel=None):
        command = [sys.executable, str(SCRIPT), "--repo", str(self.repo)]
        if channel is not None:
            command.extend(["--channel", channel])
        output = subprocess.run(
            command,
            env={**self.env, "TZ": timezone},
            check=True,
            capture_output=True,
            text=True,
            timeout=10,
        )
        return json.loads(output.stdout)

    def test_uses_utc_committer_date_and_exact_eight_character_sha(self):
        sha = self.commit("first")
        build_id = f"260928-{sha[:8]}"
        assert self.metadata() == {
            "build_id": build_id,
            "version": f"0.0.0+{build_id}",
            "channel": "release",
            "bundle_version": "2026.9.28",
            "commit_sha": sha,
        }

    def test_main_channel_changes_version_without_changing_build_identity(self):
        self.commit("first")
        release = self.metadata()
        assert self.metadata(channel="release") == release
        assert self.metadata(channel="main") == {
            **release,
            "version": release["version"] + ".main",
            "channel": "main",
        }

    def test_unknown_channel_fails_without_metadata(self):
        self.commit("first")
        result = subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--repo",
                str(self.repo),
                "--channel",
                "other",
            ],
            env=self.env,
            capture_output=True,
            check=False,
            text=True,
            timeout=10,
        )
        assert result.returncode != 0
        assert result.stdout == ""

    def test_metadata_is_independent_of_timezone_and_dirty_files(self):
        self.commit("first")
        expected = self.metadata("Pacific/Honolulu")
        (self.repo / "input.txt").write_text("staged but not committed")
        self.git("add", "input.txt")
        (self.repo / "untracked.txt").write_text("not part of HEAD")
        assert self.metadata("Asia/Tokyo") == expected
        assert self.metadata("America/Los_Angeles") == expected

    def test_selected_detached_commit_controls_metadata(self):
        first_sha = self.commit("first")
        first = self.metadata()
        second_sha = self.commit("second")
        second = self.metadata()
        assert first["build_id"] != second["build_id"]
        assert second["commit_sha"] == second_sha
        self.git("checkout", "--detach", first_sha)
        assert self.metadata() == first

    def test_default_repository_comes_from_script_location_not_working_directory(self):
        self.commit("first")
        helper = self.repo / "apps" / "river-pilot" / "scripts" / SCRIPT.name
        helper.parent.mkdir(parents=True)
        helper.write_bytes(SCRIPT.read_bytes())
        result = subprocess.run(
            [sys.executable, str(helper)],
            cwd=self.repo.parent,
            env=self.env,
            check=True,
            capture_output=True,
            text=True,
            timeout=10,
        )
        assert json.loads(result.stdout) == self.metadata()

    def test_merge_metadata_does_not_require_historical_blobs(self):
        self.commit("base")
        self.git("checkout", "-b", "feature")
        self.commit("feature")
        self.git("checkout", "main")
        self.git("mv", "input.txt", "renamed.txt")
        self.git("commit", "--message", "rename")
        self.git("merge", "--no-ff", "feature", "--message", "merge")
        expected = self.metadata()
        blob = self.git("rev-parse", "feature:input.txt")
        (self.repo / ".git" / "objects" / blob[:2] / blob[2:]).unlink()
        assert self.metadata() == expected

    def test_empty_checkout_fails_without_metadata(self):
        result = subprocess.run(
            [sys.executable, str(SCRIPT), "--repo", str(self.repo)],
            env=self.env,
            capture_output=True,
            check=False,
            text=True,
            timeout=10,
        )
        assert result.returncode != 0
        assert result.stdout == ""
        assert str(self.repo) in result.stderr
        assert "HEAD" in result.stderr


if __name__ == "__main__":
    unittest.main()
