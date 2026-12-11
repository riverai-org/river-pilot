"""android-publish.sh against a gh that keeps releases in a file."""

import hashlib
import json
import os
import stat
import subprocess
import tempfile
import textwrap
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "android-publish.sh"
REPOSITORY = "example/repo"
SERVER = "https://github.example"
ASSET = "river-pilot-android.apk"

FAKE_GH = textwrap.dedent(
    """\
    #!/usr/bin/env python3
    import base64, json, os, sys

    state_path = os.environ["FAKE_GH_STATE"]
    with open(state_path) as handle:
        state = json.load(handle)
    args = sys.argv[1:]
    action = "list" if args[0] == "api" else args[1]
    state["calls"].append(action if action == "list" else f"{action} {args[2]}")
    count = sum(1 for call in state["calls"] if call.split()[0] == action)

    def save():
        with open(state_path, "w") as handle:
            json.dump(state, handle)

    if f"{action}:{count}" in state["fail"]:
        save()
        sys.exit(f"gh: {action} failed: HTTP 502")
    releases = state["releases"]
    if action == "list":
        assert args[1:] == ["--paginate", "repos/example/repo/releases?per_page=100"], args
        save()
        print(json.dumps(list(releases.values())))
        sys.exit()
    assert args[0] == "release", args
    tag, rest = args[2], args[3:]

    def option(name):
        return rest[rest.index(name) + 1] if name in rest else None

    if action == "create":
        if tag in releases:
            sys.exit("a release with the same tag name already exists")
        files = []
        for value in rest:
            if value.startswith("--"):
                break
            files.append(value)
        with open(option("--notes-file")) as handle:
            body = handle.read()
        asset_contents = state.setdefault("asset_contents", {})
        asset_bytes = state.setdefault("asset_bytes", {})
        assets = []
        for path in files:
            name = os.path.basename(path)
            with open(path, "rb") as handle:
                raw = handle.read()
                asset_contents[f"{tag}:{name}"] = raw.decode("utf-8", errors="replace")
                asset_bytes[f"{tag}:{name}"] = base64.b64encode(raw).decode("ascii")
            assets.append(
                {
                    "name": name,
                    "state": "uploaded",
                    "browser_download_url": f"https://github.example/example/repo/releases/download/{tag}/{name}",
                }
            )
        releases[tag] = {
            "tag_name": tag,
            "draft": False,
            "prerelease": "--prerelease" in rest,
            "latest": "--latest=false" not in rest,
            "target_commitish": option("--target"),
            "body": body,
            "assets": assets,
        }
    elif action == "download":
        target_dir = option("--dir")
        pattern = option("--pattern")
        raw_b64 = state.get("asset_bytes", {}).get(f"{tag}:{pattern}")
        if raw_b64 is not None:
            raw = base64.b64decode(raw_b64)
        else:
            content = state.get("asset_contents", {}).get(f"{tag}:{pattern}")
            if content is None:
                sys.exit(f"gh: no asset {pattern} on {tag}")
            raw = content.encode("utf-8")
        with open(os.path.join(target_dir, pattern), "wb") as handle:
            handle.write(raw)
    elif action == "edit":
        if "--latest" in rest or "--latest=true" in rest:
            releases[tag]["latest"] = True
        with open(option("--notes-file")) as handle:
            releases[tag]["body"] = handle.read()
    elif action == "delete":
        del releases[tag]
    else:
        sys.exit(f"unexpected gh release {action}")
    save()
    """
)


class AndroidPublishTest(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        root = Path(self.directory.name)
        bin_directory = root / "bin"
        bin_directory.mkdir()
        gh = bin_directory / "gh"
        gh.write_text(FAKE_GH)
        gh.chmod(gh.stat().st_mode | stat.S_IXUSR)
        self.state_path = root / "state.json"
        self.write_state({"releases": {}, "calls": [], "fail": []})
        self.apk = root / ASSET
        self.apk.write_bytes(b"apk")
        self.path = f"{bin_directory}{os.pathsep}{os.environ['PATH']}"

    def write_state(self, state):
        self.state_path.write_text(json.dumps(state))

    def state(self):
        return json.loads(self.state_path.read_text())

    def publish(self, version_code, sha="a" * 40, apk_sha256="apk-digest", checksums_out=None):
        env = {
            "PATH": self.path,
            "FAKE_GH_STATE": str(self.state_path),
            "GITHUB_REPOSITORY": REPOSITORY,
            "GITHUB_SERVER_URL": SERVER,
            "GITHUB_SHA": sha,
        }
        if checksums_out is not None:
            env["ANDROID_CHECKSUMS_OUT"] = str(checksums_out)
        return subprocess.run(
            [
                str(SCRIPT),
                str(self.apk),
                str(version_code),
                apk_sha256,
                "certificate-digest",
            ],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )

    def fail_next(self, action, nth=1):
        """Fails the nth call of this kind from now on."""
        state = self.state()
        made = sum(1 for call in state["calls"] if call.split()[0] == action)
        state["fail"].append(f"{action}:{made + nth}")
        self.write_state(state)

    def pointed_at(self):
        """The APK address the latest page links to."""
        body = self.state()["releases"]["river-pilot-android/latest"]["body"]
        return body.split("](")[1].split(")")[0]

    def apk_address(self, version_code):
        return self.state()["releases"][f"river-pilot-android/{version_code}"]["assets"][0][
            "browser_download_url"
        ]

    def test_first_release_is_published_and_latest_points_at_it(self):
        result = self.publish(7)
        assert result.returncode == 0, result.stderr
        assert self.pointed_at() == self.apk_address(7)
        assert self.state()["releases"]["river-pilot-android/latest"]["assets"] == []
        # Neither the numbered Android release nor the Android pointer may steal
        # GitHub's repository Latest release badge from the desktop release.
        assert self.state()["releases"]["river-pilot-android/7"]["latest"] is False
        assert self.state()["releases"]["river-pilot-android/latest"]["latest"] is False
        assert self.state()["releases"]["river-pilot-android/latest"]["prerelease"] is True

    def test_newer_release_moves_latest(self):
        self.publish(7)
        result = self.publish(8)
        assert result.returncode == 0, result.stderr
        assert self.pointed_at() == self.apk_address(8)
        assert self.state()["releases"]["river-pilot-android/8"]["latest"] is False
        assert self.state()["releases"]["river-pilot-android/latest"]["latest"] is False

    def test_older_release_is_published_without_moving_latest_back(self):
        self.publish(8)
        result = self.publish(7)
        assert result.returncode == 0, result.stderr
        assert "river-pilot-android/7" in self.state()["releases"]
        assert self.pointed_at() == self.apk_address(8)

    def test_rerun_keeps_the_published_apk(self):
        self.publish(7)
        before = self.state()["releases"]["river-pilot-android/7"]
        result = self.publish(7)
        assert result.returncode == 0, result.stderr
        assert self.state()["releases"]["river-pilot-android/7"] == before
        assert self.state()["calls"].count("create river-pilot-android/7") == 1
        assert "delete river-pilot-android/7" not in self.state()["calls"]

    def test_rerun_finishes_a_run_that_failed_while_moving_latest(self):
        self.publish(7)
        self.fail_next("edit")
        failed = self.publish(8)
        assert failed.returncode != 0
        assert self.pointed_at() == self.apk_address(7)

        result = self.publish(8)
        assert result.returncode == 0, result.stderr
        assert self.pointed_at() == self.apk_address(8)
        assert self.state()["calls"].count("create river-pilot-android/8") == 1

    def test_failed_lookup_stops_before_anything_changes(self):
        self.publish(7)
        before = self.state()["releases"]
        self.fail_next("list")
        result = self.publish(8)
        assert result.returncode != 0
        assert "HTTP 502" in result.stderr
        assert self.state()["releases"] == before

    def test_rerun_finishes_a_run_that_could_not_read_its_new_release(self):
        self.publish(7)
        self.fail_next("list", nth=2)
        failed = self.publish(8)
        assert failed.returncode != 0
        assert "HTTP 502" in failed.stderr
        assert self.pointed_at() == self.apk_address(7)

        result = self.publish(8)
        assert result.returncode == 0, result.stderr
        assert self.pointed_at() == self.apk_address(8)
        assert self.state()["calls"].count("create river-pilot-android/8") == 1

    def test_failed_lookup_of_latest_leaves_it_alone(self):
        self.publish(7)
        self.fail_next("list", nth=3)
        failed = self.publish(8)
        assert failed.returncode != 0
        assert "HTTP 502" in failed.stderr
        assert self.pointed_at() == self.apk_address(7)

    def test_unfinished_release_is_published_again(self):
        uploaded = {"name": ASSET, "state": "uploaded", "browser_download_url": "draft"}
        for unfinished in (
            {"draft": True, "assets": [uploaded]},
            {"draft": False, "assets": []},
        ):
            with self.subTest(unfinished=unfinished):
                release = {
                    "tag_name": "river-pilot-android/7",
                    "target_commitish": "a" * 40,
                    "body": "",
                    **unfinished,
                }
                self.write_state(
                    {"releases": {"river-pilot-android/7": release}, "calls": [], "fail": []}
                )
                result = self.publish(7)
                assert result.returncode == 0, result.stderr
                release = self.state()["releases"]["river-pilot-android/7"]
                assert not release["draft"]
                assert self.pointed_at() == release["assets"][0]["browser_download_url"]

    def test_release_of_another_commit_is_not_overwritten(self):
        self.publish(7, sha="a" * 40)
        before = self.state()["releases"]
        result = self.publish(7, sha="b" * 40)
        assert result.returncode != 0
        assert self.state()["releases"] == before

    def test_latest_without_its_version_line_is_left_alone(self):
        self.publish(7)
        state = self.state()
        state["releases"]["river-pilot-android/latest"]["body"] = "edited by hand"
        self.write_state(state)
        result = self.publish(8)
        assert result.returncode != 0
        assert (
            self.state()["releases"]["river-pilot-android/latest"]["body"] == "edited by hand"
        )

    def test_release_publishes_sha256sums_and_writes_checksums_file_for_attestation(self):
        out = Path(self.directory.name) / "android-SHA256SUMS"
        digest = hashlib.sha256(self.apk.read_bytes()).hexdigest()
        result = self.publish(7, apk_sha256=digest, checksums_out=out)
        assert result.returncode == 0, result.stderr
        names = [a["name"] for a in self.state()["releases"]["river-pilot-android/7"]["assets"]]
        assert names == ["river-pilot-android.apk", "SHA256SUMS"]
        expected = f"{digest}  river-pilot-android.apk\n"
        assert self.state()["asset_contents"]["river-pilot-android/7:SHA256SUMS"] == expected
        assert out.read_text() == expected

        # Rerun with a different local APK digest still outputs the published SHA256SUMS.
        out.unlink()
        rerun = self.publish(7, apk_sha256="f" * 64, checksums_out=out)
        assert rerun.returncode == 0, rerun.stderr
        assert out.read_text() == expected

        # Rerun of a legacy release without SHA256SUMS recovers and verifies the published digest from notes.
        state = self.state()
        state["releases"]["river-pilot-android/7"]["assets"] = [
            a for a in state["releases"]["river-pilot-android/7"]["assets"] if a["name"] != "SHA256SUMS"
        ]
        self.write_state(state)
        out.unlink()
        legacy = self.publish(7, apk_sha256="f" * 64, checksums_out=out)
        assert legacy.returncode == 0, legacy.stderr
        assert out.read_text() == expected

    def test_rerun_rejects_malformed_missing_or_mismatched_android_checksums(self):
        out = Path(self.directory.name) / "android-SHA256SUMS"
        digest = hashlib.sha256(self.apk.read_bytes()).hexdigest()
        assert self.publish(7, apk_sha256=digest, checksums_out=out).returncode == 0

        # Failed SHA256SUMS download fails closed before moving latest.
        self.fail_next("download")
        out.unlink()
        failed_dl = self.publish(7, apk_sha256=digest, checksums_out=out)
        assert failed_dl.returncode != 0
        assert not out.exists()

        # Malformed SHA256SUMS fails closed.
        state = self.state()
        state["asset_bytes"].pop("river-pilot-android/7:SHA256SUMS", None)
        state["asset_contents"]["river-pilot-android/7:SHA256SUMS"] = "not-a-digest  river-pilot-android.apk\n"
        self.write_state(state)
        malformed = self.publish(7, apk_sha256=digest, checksums_out=out)
        assert malformed.returncode != 0
        assert "malformed SHA256SUMS" in malformed.stderr
        assert not out.exists()

        # Valid-looking digest that disagrees with the published APK fails closed.
        state = self.state()
        state["asset_contents"]["river-pilot-android/7:SHA256SUMS"] = f"{'f' * 64}  river-pilot-android.apk\n"
        self.write_state(state)
        mismatch = self.publish(7, apk_sha256=digest, checksums_out=out)
        assert mismatch.returncode != 0
        assert "does not match" in mismatch.stderr
        assert not out.exists()

        # Legacy release missing both SHA256SUMS and the notes digest line fails closed.
        state = self.state()
        state["releases"]["river-pilot-android/7"]["assets"] = [
            a for a in state["releases"]["river-pilot-android/7"]["assets"] if a["name"] != "SHA256SUMS"
        ]
        state["releases"]["river-pilot-android/7"]["body"] = "Built from aaaa.\n"
        self.write_state(state)
        missing = self.publish(7, apk_sha256=digest, checksums_out=out)
        assert missing.returncode != 0
        assert "neither SHA256SUMS nor" in missing.stderr
        assert not out.exists()


if __name__ == "__main__":
    unittest.main()
