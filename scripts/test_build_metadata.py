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
            "build_timestamp": 1790591400,
        }

    def test_same_day_commits_carry_strictly_increasing_build_timestamps(self):
        self.env["GIT_COMMITTER_DATE"] = "2026-12-08T10:00:00+00:00"
        self.commit("morning")
        morning = self.metadata()
        self.env["GIT_COMMITTER_DATE"] = "2026-12-08T15:30:00+00:00"
        self.commit("afternoon")
        afternoon = self.metadata()
        assert morning["build_id"][:6] == afternoon["build_id"][:6] == "261208"
        assert afternoon["build_timestamp"] > morning["build_timestamp"]
        assert afternoon["build_timestamp"] - morning["build_timestamp"] == 5 * 3600 + 1800

    def test_descendant_whose_timestamp_precedes_its_parent_is_rejected(self):
        self.env["GIT_COMMITTER_DATE"] = "2026-12-08T15:30:00+00:00"
        self.commit("parent")
        self.env["GIT_COMMITTER_DATE"] = "2026-12-08T10:00:00+00:00"
        self.commit("skewed-child")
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
        assert "precedes an ancestor" in result.stderr

    def test_descendant_preceding_skipped_ancestor_timestamp_is_rejected(self):
        # A(12:00) -> B(10:00) -> C(11:00) -> D(13:00): C precedes grandparent A
        # even though C > immediate parent B, so C must be rejected while D succeeds.
        self.env["GIT_COMMITTER_DATE"] = "2026-12-08T12:00:00+00:00"
        self.commit("commit-a")
        self.env["GIT_COMMITTER_DATE"] = "2026-12-08T10:00:00+00:00"
        self.commit("commit-b")
        self.env["GIT_COMMITTER_DATE"] = "2026-12-08T11:00:00+00:00"
        self.commit("commit-c")
        res_c = subprocess.run(
            [sys.executable, str(SCRIPT), "--repo", str(self.repo)],
            env=self.env,
            capture_output=True,
            check=False,
            text=True,
            timeout=10,
        )
        assert res_c.returncode != 0
        assert res_c.stdout == ""
        assert "precedes an ancestor" in res_c.stderr

        self.env["GIT_COMMITTER_DATE"] = "2026-12-08T13:00:00+00:00"
        self.commit("commit-d")
        meta_d = self.metadata()
        assert meta_d["build_timestamp"] > 0

        # Shallow depth=1 clone still succeeds without full history.
        shallow_dir = tempfile.TemporaryDirectory(prefix="river-pilot shallow-")
        self.addCleanup(shallow_dir.cleanup)
        shallow = Path(shallow_dir.name) / "shallow"
        subprocess.run(
            ["git", "clone", "--depth", "1", f"file://{self.repo}", str(shallow)],
            env=self.env,
            check=True,
            capture_output=True,
            text=True,
        )
        meta_shallow = json.loads(
            subprocess.check_output(
                [sys.executable, str(SCRIPT), "--repo", str(shallow)],
                env=self.env,
                text=True,
            )
        )
        assert meta_shallow == meta_d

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
