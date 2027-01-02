import base64
import hashlib
import io
import json
import os
import plistlib
import re
import shutil
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path

# Run directly, the scripts folder is on the path; imported as
# scripts.test_distribution (python3 -m unittest from the root), it is a package.
if __package__:
    from .distribution_mock import REPO, SHA, TEAM
else:
    from distribution_mock import REPO, SHA, TEAM

SCRIPTS = Path(__file__).resolve().parent
BUILD_ID = "260929-aaaaaaaa"
BUILD_TIMESTAMP = 1790677800
VERSION = f"0.0.0+{BUILD_ID}"
BUNDLE_VERSION = "2026.9.29"
TAG = f"river-pilot/{BUILD_ID}"
TEAM_SHA256 = hashlib.sha256(TEAM.encode()).hexdigest()


# Stands in for river-pilot-installer: places the verified bundle the way the real
# one does, through the mocked mv so FAIL_INSTALL still applies.
FAKE_INSTALLER = """#!/bin/sh
set -eu
if [ "$1" = supports ] && [ "${2:-}" = direct-https ]; then
  exit 0
fi
[ "$1" = install ]
shift
bundle=
while [ "$#" -gt 0 ]; do
  [ "$1" = --bundle ] && bundle=$2
  shift 2
done
app="$(dirname "$(dirname "$(dirname "$bundle")")")/River Pilot.app"
rm -rf "$app.update"
mkdir "$app.update"
mv "$bundle" "$app.update/River Pilot.app"
if [ -d "$app" ]; then mv "$app" "$app.update/previous.app"; fi
mv "$app.update/River Pilot.app" "$app"
"""

# Stands in for the linux-aarch64 river-pilot-installer: records how it was run and
# starts the daemon unless FAKE_DAEMON_FAILS.
FAKE_LINUX_INSTALLER = """#!/bin/sh
if [ "$1" = supports ] && [ "${2:-}" = direct-https ]; then
  exit 0
fi
if [ "$1" = status ]; then
  cat "$HOME/installer-status.json" 2>/dev/null || echo '{}'
  exit
fi
printf '%s\\n' "$*" > "$HOME/linux-installer-args"
[ -n "${FAKE_DAEMON_FAILS:-}" ] || touch "$HOME/daemon-active"
"""


def windows_program(*, signed):
    """A PE32+ header, its certificate table given a size as signtool leaves it."""
    program = bytearray(b"windows app executable".ljust(512, b"\0"))
    if signed:
        struct.pack_into("<I", program, 0x3C, 64)
        struct.pack_into("<H", program, 64 + 24, 0x20B)
        struct.pack_into("<II", program, 64 + 24 + 112 + 4 * 8, 480, 32)
    return bytes(program)


class DistributionTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        # Each command is a link to this launcher, which imports the light
        # mock module from its cached bytecode: a Python process per call,
        # without compiling this whole file again for each, and without
        # `site` (-S), as the mocks use the standard library alone.
        runner = self.bin / "mock.py"
        runner.write_text(
            f"#!{sys.executable} -S\n"
            f"import sys\nsys.path.insert(0, {str(SCRIPTS)!r})\n"
            "from distribution_mock import MockCommand\nMockCommand().run()\n"
        )
        runner.chmod(0o755)
        for command in (
            "curl",
            "gh",
            "security",
            "uuidgen",
            "ditto",
            "xcrun",
            "codesign",
            "spctl",
            "hdiutil",
            "SetFile",
            "sleep",
            "pnpm",
            "minisign",
            "git",
            "plutil",
            "uname",
            "sw_vers",
            "lipo",
            "pgrep",
            "mv",
            "systemctl",
        ):
            (self.bin / command).symlink_to(runner)
        self.state_path = self.root / "state.json"
        self.save({"calls": [], "releases": {}, "next_asset": 0})
        self.home = self.root / "home"
        self.home.mkdir()
        self.applications = self.root / "Applications"
        self.applications.mkdir()
        self.app = self.applications / "River Pilot.app"
        self.app.mkdir()
        (self.app / "previous").write_text("existing app")
        self.built = self.root / "built" / "River Pilot.app"
        (self.built / "Contents" / "MacOS").mkdir(parents=True)
        (self.built / "Contents" / "MacOS" / "river-pilot").write_bytes(b"app executable")
        installer = self.built / "Contents" / "MacOS" / "river-pilot-installer"
        installer.write_text(FAKE_INSTALLER)
        installer.chmod(0o755)
        self.write_plist(BUILD_ID)
        self.built_main = self.root / "built-main" / "River Pilot.app"
        shutil.copytree(self.built, self.built_main)
        self.write_plist(BUILD_ID, version=VERSION + ".main", app=self.built_main)
        self.script_root = self.root / "checkout"
        (self.script_root / "scripts").mkdir(parents=True)
        icons = self.script_root / "apps" / "desktop" / "src-tauri" / "icons"
        icons.mkdir(parents=True)
        (icons / "icon.icns").write_bytes(b"icns")
        shutil.copytree(SCRIPTS / "dmg", self.script_root / "scripts" / "dmg")
        for name in ("release.sh", "unsigned-windows-files.py"):
            shutil.copyfile(SCRIPTS / name, self.script_root / "scripts" / name)
        wire = self.script_root / "crates" / "core" / "src" / "link" / "wire.rs"
        wire.parent.mkdir(parents=True)
        shutil.copyfile(SCRIPTS.parent / "crates" / "core" / "src" / "link" / "wire.rs", wire)
        source = (SCRIPTS.parent / "install.sh").read_text()
        embedded_key = next(
            line.strip()
            for line in source.splitlines()
            if line.strip().startswith("updater_key=")
        )
        embedded_team = next(
            line.strip()
            for line in source.splitlines()
            if line.strip().startswith("team_sha256=")
        )
        (self.script_root / "install.sh").write_text(
            source.replace("/Applications/", f"{self.applications}/")
            .replace(embedded_key, "updater_key=fixture-key")
            .replace(embedded_team, f"team_sha256={TEAM_SHA256}")
        )
        ps1_source = (SCRIPTS.parent / "install.ps1").read_text()
        ps1_key = next(
            line.strip()
            for line in ps1_source.splitlines()
            if line.strip().startswith("$updater_key = ")
        )
        (self.script_root / "install.ps1").write_text(
            ps1_source.replace(ps1_key, '$updater_key = "fixture-key"')
        )
        self.linux_assets = self.root / "linux"
        self.linux_assets.mkdir()
        for arch in ("aarch64", "x86_64"):
            daemon = self.root / f"river-pilot-daemon-{arch}"
            daemon.write_bytes(f"daemon executable {arch}".encode())
            with tarfile.open(
                self.linux_assets / f"river-pilot-daemon-linux-{arch}.tar.gz", "w:gz"
            ) as archive:
                archive.add(daemon, arcname="river-pilot-daemon")
            linux_installer = self.linux_assets / f"river-pilot-installer-linux-{arch}"
            linux_installer.write_text(f"{FAKE_LINUX_INSTALLER}# arch={arch}\n")
            linux_installer.chmod(0o755)
        metadata = {
            "build_id": BUILD_ID,
            "version": VERSION,
            "bundle_version": BUNDLE_VERSION,
            "commit_sha": SHA,
            "build_timestamp": BUILD_TIMESTAMP,
        }
        (self.script_root / "scripts" / "build-metadata.py").write_text(
            "import argparse, json\n"
            "parser = argparse.ArgumentParser()\n"
            "parser.add_argument('--channel', choices=('release', 'main'), default='release')\n"
            "args = parser.parse_args()\n"
            f"metadata = {metadata!r}\n"
            "metadata['channel'] = args.channel\n"
            "if args.channel == 'main': metadata['version'] += '.main'\n"
            "print(json.dumps(metadata))\n"
        )
        (self.script_root / "crates" / "installer" / "src").mkdir(parents=True)
        (self.script_root / "crates" / "installer" / "src" / "updater.pub").write_text(
            base64.b64encode(
                b"untrusted comment: minisign public key: FIXTURE\nfixture-key\n"
            ).decode()
            + "\n"
        )
        # The scripts read XDG_*, RIVER_PILOT_*, AUTO_RELEASE_MAIN, and WINDOWS_SIGNING; a runner's own
        # (including river-pilot.yml's workflow env) must not leak into these tests.
        inherited = {
            key: value
            for key, value in os.environ.items()
            if not key.startswith(("XDG_", "RIVER_PILOT_"))
            and key not in ("AUTO_RELEASE_MAIN", "WINDOWS_SIGNING", "GH_TOKEN", "GITHUB_TOKEN")
        }
        self.env = {
            **inherited,
            "PATH": f"{self.bin}:{os.environ['PATH']}",
            "HOME": str(self.home),
            "MOCK_ROOT": str(self.root),
            "APP": str(self.built.relative_to(self.root)),
            "LINUX_ASSETS": str(self.linux_assets),
            "RIVER_PILOT_CHANNEL": "release",
            "RIVER_PILOT_VERSION": VERSION,
            "RIVER_PILOT_BUILD_ID": BUILD_ID,
            "RIVER_PILOT_BUILD_TIMESTAMP": str(BUILD_TIMESTAMP),
            "RIVER_PILOT_BUNDLE_VERSION": BUNDLE_VERSION,
            "RIVER_PILOT_COMMIT_SHA": SHA,
            "RIVER_PILOT_GH_RETRY_BASE_SECS": "0",
            "GH_TOKEN": "fixture",
            "GITHUB_REPOSITORY": REPO,
            "GITHUB_SHA": "b" * 40,
            "GITHUB_REF": "refs/heads/main",
            "GITHUB_EVENT_NAME": "workflow_dispatch",
            "RUNNER_TEMP": str(self.root),
            "GITHUB_ENV": str(self.root / "github-env"),
            "APPLE_CERTIFICATE_P12_BASE64": "ZmFrZQ==",
            "APPLE_CERTIFICATE_PASSWORD": "fixture",
            "APPLE_NOTARY_ID": "fixture",
            "APPLE_NOTARY_PASSWORD": "fixture",
            "APPLE_TEAM_ID": TEAM,
            "APPLE_SIGNING_IDENTITY": f"Developer ID Application: Example Org ({TEAM})",
            "TAURI_SIGNING_PRIVATE_KEY": "fixture",
        }

    def state(self):
        return json.loads(self.state_path.read_text())

    def save(self, state):
        self.state_path.write_text(json.dumps(state))

    def write_plist(self, build_id, version=None, app=None, build_timestamp=BUILD_TIMESTAMP):
        target = app or self.built
        (target / "Contents" / "Info.plist").write_bytes(
            plistlib.dumps(
                {
                    "CFBundleShortVersionString": "0.0.0",
                    "CFBundleVersion": BUNDLE_VERSION,
                    "RiverPilotBuildID": build_id,
                    "RiverPilotBuildTimestamp": str(build_timestamp),
                    "RiverPilotVersion": version or f"0.0.0+{build_id}",
                    "CFBundleIdentifier": "ai.river.pilot",
                }
            )
        )

    def run_script(self, script, expected=0, *, piped=False, mode="publish", **env):
        script_path = self.script_root / script
        command = (
            ["sh"]
            if piped
            else ["bash" if script == "scripts/release.sh" else "sh", str(script_path)]
        )
        if script == "scripts/release.sh" and mode is not None:
            command.append(mode)
        result = subprocess.run(
            command,
            input=script_path.read_text() if piped else None,
            cwd=self.root,
            env={**self.env, **env},
            check=False,
            capture_output=True,
            text=True,
            timeout=30,
        )
        assert result.returncode == expected, result.stdout + result.stderr
        return result

    def asset_bytes(self, name, tag=TAG):
        asset = next(
            asset
            for asset in self.state()["releases"][tag]["assets"]
            if asset["name"] == name
        )
        return (self.root / f"asset-{asset['id']}").read_bytes()

    def seed_channel(
        self,
        build_id="260928-cccccccc",
        tag="river-pilot/latest",
        seed_target=False,
        build_timestamp=None,
    ):
        state = self.state()
        body = {
            "build_id": build_id,
            "manifest_url": f"https://api.github.com/repos/{REPO}/releases/assets/999",
        }
        if build_timestamp is not None:
            body["build_timestamp"] = build_timestamp
        state["releases"][tag] = {
            "id": len(state["releases"]) + 99,
            "body": json.dumps(body),
            "draft": False,
            "assets": [],
        }
        if tag == "river-pilot/main":
            state["releases"][f"river-pilot/main-{build_id}"] = {
                "id": len(state["releases"]) + 99,
                "target_commitish": "c" * 40,
                "draft": False,
                "assets": [],
            }
        elif seed_target:
            state["releases"][f"river-pilot/{build_id}"] = {
                "id": len(state["releases"]) + 99,
                "target_commitish": "c" * 40,
                "draft": False,
                "assets": [],
            }
        self.save(state)

    def publish_main(self, expected=0, **env):
        env.setdefault("APP", str(self.built_main.relative_to(self.root)))
        return self.run_script(
            "scripts/release.sh",
            expected=expected,
            RIVER_PILOT_CHANNEL="main",
            RIVER_PILOT_VERSION=VERSION + ".main",
            **env,
        )

    def publish_auto_release(self, expected=0, **env):
        return self.run_script(
            "scripts/release.sh",
            expected=expected,
            RIVER_PILOT_CHANNEL="release",
            RIVER_PILOT_VERSION=VERSION,
            GITHUB_EVENT_NAME="push",
            GITHUB_REF="refs/heads/main",
            AUTO_RELEASE_MAIN="true",
            **env,
        )

    def test_missing_signing_configuration_fails_without_promoting(self):
        self.seed_channel(tag="river-pilot/main")
        pointer = self.state()["releases"]["river-pilot/main"]
        for name in (
            "APPLE_CERTIFICATE_P12_BASE64",
            "APPLE_CERTIFICATE_PASSWORD",
            "APPLE_NOTARY_ID",
            "APPLE_NOTARY_PASSWORD",
            "APPLE_TEAM_ID",
            "TAURI_SIGNING_PRIVATE_KEY",
        ):
            with self.subTest(name=name):
                result = self.publish_main(expected=1, **{name: ""})
                assert name in result.stderr
                assert self.state()["releases"]["river-pilot/main"] == pointer
                release = self.state()["releases"][f"river-pilot/main-{BUILD_ID}"]
                assert release["draft"]
                assert not release["assets"]
        self.publish_main()
        assert (
            json.loads(self.state()["releases"]["river-pilot/main"]["body"])["build_id"]
            == BUILD_ID
        )

    def test_default_validation_signs_feature_build_without_github_changes(self):
        self.seed_channel()
        releases = self.state()["releases"]
        self.run_script(
            "scripts/release.sh",
            mode=None,
            GITHUB_REF="refs/heads/feature",
            GH_TOKEN="",
        )
        assert self.state()["releases"] == releases
        calls = self.state()["calls"]
        assert not any(call[0] == "gh" for call in calls)
        assert any(call[:2] == ["codesign", "--force"] for call in calls)
        assert any(call[:3] == ["xcrun", "notarytool", "submit"] for call in calls)
        assert any(
            call[:5] == ["pnpm", "exec", "tauri", "signer", "sign"] for call in calls
        )
        out = next(self.root.glob("river-pilot-release.*"))
        manifest = json.loads((out / "latest.json").read_text())
        assert manifest["version"] == VERSION
        assert manifest["build_id"] == BUILD_ID
        assert (
            manifest["platforms"]["darwin-aarch64"]["url"]
            == (out / "River-Pilot.app.tar.gz").as_uri()
        )
        assert (
            manifest["platforms"]["linux-aarch64"]["url"]
            == (out / "river-pilot-daemon-linux-aarch64.tar.gz").as_uri()
        )
        assert (
            manifest["platforms"]["linux-x86_64"]["url"]
            == (out / "river-pilot-daemon-linux-x86_64.tar.gz").as_uri()
        )
        for name in (
            "River-Pilot.app.tar.gz",
            "river-pilot-daemon-linux-aarch64.tar.gz",
            "river-pilot-daemon-linux-x86_64.tar.gz",
            "river-pilot-installer-linux-aarch64",
            "river-pilot-installer-linux-x86_64",
            "SHA256SUMS",
        ):
            assert (out / f"{name}.sig").is_file(), name
        checksum_lines = (out / "SHA256SUMS").read_text().splitlines()
        checksum_map = dict(line.split("  ", 1)[::-1] for line in checksum_lines)
        assert set(checksum_map) == {
            "River-Pilot-macOS.zip",
            "River-Pilot.app.tar.gz",
            "River-Pilot.dmg",
            "river-pilot-daemon-linux-aarch64.tar.gz",
            "river-pilot-daemon-linux-x86_64.tar.gz",
            "river-pilot-installer-linux-aarch64",
            "river-pilot-installer-linux-x86_64",
            "latest.json",
        }
        for name, digest in checksum_map.items():
            assert digest == hashlib.sha256((out / name).read_bytes()).hexdigest(), name
        assert (
            json.loads((out / "notarization.json").read_text())["status"] == "Accepted"
        )
        assert (out / "River-Pilot.dmg").is_file()
        assert (out / "River-Pilot-macOS.zip").is_file()
        dmg = str(out / "River-Pilot.dmg")
        assert any(call[0] == "codesign" and call[-1] == dmg for call in calls)
        assert ["xcrun", "notarytool", "submit", dmg] == next(
            call[:4] for call in calls if call[:3] == ["xcrun", "notarytool", "submit"] and dmg in call
        )
        assert ["xcrun", "stapler", "staple", dmg] in calls
        assert any(call[:3] == ["spctl", "--assess", "--type"] and call[-1] == dmg for call in calls)

    def test_publication_offers_a_disk_image_and_a_zip_of_the_stapled_app(self):
        self.run_script("scripts/release.sh")
        state = self.state()
        names = {asset["name"] for asset in state["releases"][TAG]["assets"]}
        assert {"River-Pilot.dmg", "River-Pilot-macOS.zip"} <= names
        # Drag-to-install: the app beside a link to /Applications, in a laid
        # out window with a background and the app's icon on the volume.
        assert state["image"] == {
            "volume": "River Pilot",
            "entries": [
                " ",
                ".DS_Store",
                ".VolumeIcon.icns",
                ".background",
                "River Pilot.app",
            ],
            "applications": "/Applications",
            "app_build": BUILD_ID,
        }
        assert state["volume_icon"] is True
        assert "mounted" not in state, "the writable image is detached"
        calls = state["calls"]
        staple_app = next(
            i for i, call in enumerate(calls)
            if call[:3] == ["xcrun", "stapler", "staple"] and call[-1].endswith("River Pilot.app")
        )
        zip_call = next(
            i for i, call in enumerate(calls)
            if call[0] == "ditto" and call[-1].endswith("River-Pilot-macOS.zip")
        )
        assert staple_app < zip_call, "the zip holds the stapled app"
        # The manifest and the pointer are as before.
        manifest = json.loads(self.asset_bytes("latest.json"))
        assert manifest["build_id"] == BUILD_ID
        assert "River-Pilot.dmg" not in json.dumps(manifest)

    def test_dmg_size_guard_warns_above_50_mib_without_failing(self):
        # At or below 50 MiB (52,428,800 B): logs size with no warning.
        under = self.run_script("scripts/release.sh", mode="validate", MOCK_HDIUTIL_DMG_SIZE="52428800")
        assert "River-Pilot.dmg size: 52428800 bytes" in under.stdout
        assert "::warning title=River-Pilot.dmg exceeds 50 MiB::" not in under.stdout

        # Above 50 MiB: emits an advisory warning without failing publication.
        over = self.run_script("scripts/release.sh", mode="validate", MOCK_HDIUTIL_DMG_SIZE="52428801")
        assert "River-Pilot.dmg size: 52428801 bytes" in over.stdout
        assert "::warning title=River-Pilot.dmg exceeds 50 MiB::" in over.stdout

    def test_the_release_channel_build_is_the_latest_release_and_main_is_not(self):
        self.add_all_desktops()
        self.run_script("scripts/release.sh")
        assert self.state()["latest"] == TAG
        state = self.state()
        del state["latest"]
        self.save(state)
        self.publish_main()
        assert "latest" not in self.state()

    def test_a_retry_of_a_draft_packages_the_downloads_from_the_published_archive(self):
        self.run_script("scripts/release.sh", expected=1, FAIL_SIGNATURE_UPLOAD="1")
        names = {asset["name"] for asset in self.state()["releases"][TAG]["assets"]}
        assert "River-Pilot.dmg" not in names
        state = self.state()
        state["calls"] = []
        self.save(state)
        self.run_script("scripts/release.sh", APP="")
        state = self.state()
        names = {asset["name"] for asset in state["releases"][TAG]["assets"]}
        assert {"River-Pilot.dmg", "River-Pilot-macOS.zip"} <= names
        assert state["image"]["app_build"] == BUILD_ID
        assert not any(
            call[:2] == ["codesign", "--force"] for call in state["calls"]
        ), "the app is not signed again"

    def test_a_busy_hdiutil_is_tried_again(self):
        self.run_script("scripts/release.sh", MOCK_HDIUTIL_BUSY="2")
        assert self.state()["hdiutil_tries"] == 3
        names = {asset["name"] for asset in self.state()["releases"][TAG]["assets"]}
        assert "River-Pilot.dmg" in names

    def test_transient_codesign_timestamp_failure_retries_and_recovers(self):
        result = self.run_script(
            "scripts/release.sh",
            MOCK_CODESIGN_FAILS="2",
            MOCK_CODESIGN_FAIL_SUFFIX="River-Pilot.dmg",
        )
        assert self.state()["codesign_timestamp_tries"] == 3
        calls = self.state()["calls"]
        assert ["sleep", "5"] in calls and ["sleep", "10"] in calls
        assert "retrying in 5s" in result.stderr
        assert "retrying in 10s" in result.stderr
        names = {asset["name"] for asset in self.state()["releases"][TAG]["assets"]}
        assert "River-Pilot.dmg" in names

    def test_persistent_codesign_timestamp_failure_fails_loudly_after_three_attempts(self):
        self.seed_channel()
        channel = self.state()["releases"]["river-pilot/latest"]
        result = self.run_script(
            "scripts/release.sh",
            expected=1,
            MOCK_CODESIGN_FAILS="5",
            MOCK_CODESIGN_FAIL_SUFFIX="River Pilot.app",
        )
        assert self.state()["codesign_timestamp_tries"] == 3
        assert "failed after 3 attempts" in result.stderr
        assert self.state()["releases"]["river-pilot/latest"] == channel

    def test_transient_notarytool_failure_retries_and_recovers(self):
        result = self.run_script(
            "scripts/release.sh",
            mode="validate",
            MOCK_NOTARY_FAILS="2",
        )
        # 3 attempts for River Pilot.app (2 transient failures + 1 success) plus 1 for River-Pilot.dmg.
        assert self.state()["notary_tries"] == 4
        calls = self.state()["calls"]
        assert (
            sum(
                call[:3] == ["xcrun", "notarytool", "submit"]
                and call[3].endswith("notarize.zip")
                for call in calls
            )
            == 3
        )
        assert (
            sum(
                call[:3] == ["xcrun", "notarytool", "submit"]
                and call[3].endswith("River-Pilot.dmg")
                for call in calls
            )
            == 1
        )
        assert ["sleep", "5"] in calls and ["sleep", "10"] in calls
        assert "notarization failed (attempt 1/3" in result.stderr
        assert "notarization failed (attempt 2/3" in result.stderr

    def test_persistent_notarytool_failure_fails_loudly_after_three_attempts(self):
        result = self.run_script(
            "scripts/release.sh",
            expected=1,
            mode="validate",
            MOCK_NOTARY_FAILS="5",
        )
        assert self.state()["notary_tries"] == 3
        assert "notarization failed after 3 attempts" in result.stderr

    def test_rejected_notarization_fails_immediately_without_retrying(self):
        result = self.run_script(
            "scripts/release.sh",
            expected=1,
            mode="validate",
            MOCK_NOTARY_STATUS="Invalid",
        )
        assert self.state()["notary_tries"] == 1
        assert not any(call[0] == "sleep" for call in self.state()["calls"])
        assert "notarization rejected" in result.stderr

    def test_malformed_notarytool_output_logs_output_and_retries(self):
        result = self.run_script(
            "scripts/release.sh",
            mode="validate",
            MOCK_NOTARY_BAD_JSON_FAILS="2",
        )
        assert self.state()["notary_tries"] == 4
        assert "truncated non-json response" in result.stderr
        assert "notarization failed (attempt 1/3" in result.stderr
        assert "notarization failed (attempt 2/3" in result.stderr

    def test_a_published_release_without_downloads_is_not_made_latest(self):
        self.add_all_desktops()
        self.run_script("scripts/release.sh")
        state = self.state()
        state["releases"][TAG]["assets"] = [
            asset
            for asset in state["releases"][TAG]["assets"]
            if asset["name"] not in ("River-Pilot.dmg", "River-Pilot-macOS.zip", "SHA256SUMS", "SHA256SUMS.sig")
        ]
        state.pop("latest", None)
        self.save(state)
        result = self.run_script("scripts/release.sh", APP="", TAURI_SIGNING_PRIVATE_KEY="")
        assert "latest" not in self.state()
        assert "is missing River-Pilot.dmg" in result.stdout

    def seed_complete_release(self, tag, sha, *, make_latest=False):
        state = self.state()
        state["releases"][tag] = {
            "id": len(state["releases"]) + 1,
            "tag_name": tag,
            "target_commitish": sha,
            "draft": False,
            "prerelease": False,
            "body": f"River Pilot {tag}",
            "assets": [
                {
                    "id": 900 + idx,
                    "name": name,
                    "state": "uploaded",
                    "url": f"https://api.github.com/repos/{REPO}/releases/assets/{900 + idx}",
                }
                for idx, name in enumerate(
                    (
                        "River-Pilot.dmg",
                        "River-Pilot-linux-desktop-x86_64.tar.gz",
                        "River-Pilot-linux-desktop-aarch64.tar.gz",
                        "River-Pilot-windows-x86_64-setup.exe",
                    )
                )
            ],
        }
        if make_latest:
            state["latest"] = tag
        self.save(state)

    def test_a_partial_desktop_release_does_not_overwrite_latest(self):
        for missing in (
            "River-Pilot-linux-desktop-x86_64.tar.gz",
            "River-Pilot-linux-desktop-aarch64.tar.gz",
            "River-Pilot-windows-x86_64-setup.exe",
        ):
            with self.subTest(missing=missing):
                self.save({"calls": [], "releases": {}, "next_asset": 0})
                self.seed_complete_release(
                    "river-pilot/260928-00000000", "c" * 40, make_latest=True
                )
                for arch in ("x86_64", "aarch64"):
                    (self.linux_assets / f"River-Pilot-linux-desktop-{arch}.tar.gz").unlink(missing_ok=True)
                self.env.pop("WINDOWS_ASSETS", None)
                if missing != "River-Pilot-linux-desktop-x86_64.tar.gz":
                    self.add_linux_desktop("x86_64")
                if missing != "River-Pilot-linux-desktop-aarch64.tar.gz":
                    self.add_linux_desktop("aarch64")
                if missing != "River-Pilot-windows-x86_64-setup.exe":
                    self.add_windows_desktop()
                result = self.run_script("scripts/release.sh")
                # Auto-updater pointer release still promotes; GitHub's --latest stays on the last complete release.
                assert json.loads(self.state()["releases"]["river-pilot/latest"]["body"])["build_id"] == BUILD_ID
                assert self.state()["latest"] == "river-pilot/260928-00000000"
                assert f"is missing {missing}" in result.stdout

    def test_rollback_to_partial_release_replaces_withdrawn_latest_with_closest_complete_ancestor(
        self,
    ):
        # Complete ancestors Y (5 commits behind A) and Z (2 commits behind A),
        # plus newer withdrawn complete release B (ahead of A, so compare B...A is behind).
        # Rolling back to partial release A (missing Windows) moves river-pilot/latest to A
        # and moves GitHub's --latest from withdrawn B back to closest complete ancestor Z.
        self.save({"calls": [], "releases": {}, "next_asset": 0})
        self.seed_complete_release("river-pilot/260926-11111111", "d" * 40)
        self.seed_complete_release("river-pilot/260928-22222222", "c" * 40)
        self.seed_complete_release(
            "river-pilot/260930-bbbbbbbb", "b" * 40, make_latest=True
        )
        self.seed_channel(
            build_id="260930-bbbbbbbb", tag="river-pilot/latest", seed_target=False
        )
        self.env.pop("WINDOWS_ASSETS", None)
        self.add_linux_desktop("x86_64")
        self.add_linux_desktop("aarch64")
        result = self.run_script(
            "scripts/release.sh",
            MOCK_COMPARISONS=json.dumps(
                {"b" * 40: "behind", "c" * 40: "ahead", "d" * 40: "ahead"}
            ),
            MOCK_AHEAD_BY=json.dumps({"c" * 40: 2, "d" * 40: 5}),
        )
        assert (
            json.loads(self.state()["releases"]["river-pilot/latest"]["body"])["build_id"]
            == BUILD_ID
        )
        assert self.state()["latest"] == "river-pilot/260928-22222222"
        assert "moving latest release from withdrawn river-pilot/260930-bbbbbbbb back to complete ancestor river-pilot/260928-22222222" in result.stdout

    def test_windows_signing_never_moves_latest_to_an_unsigned_ancestor(self):
        self.env.pop("WINDOWS_ASSETS", None)
        self.add_linux_desktop("x86_64")
        self.add_linux_desktop("aarch64")
        for signed in (False, True):
            with self.subTest(signed=signed):
                self.save({"calls": [], "releases": {}, "next_asset": 0})
                self.seed_complete_release("river-pilot/260928-22222222", "c" * 40)
                self.seed_complete_release(
                    "river-pilot/260930-bbbbbbbb", "b" * 40, make_latest=True
                )
                installer = next(
                    asset["id"]
                    for asset in self.state()["releases"]["river-pilot/260928-22222222"]["assets"]
                    if asset["name"] == "River-Pilot-windows-x86_64-setup.exe"
                )
                (self.root / f"asset-{installer}").write_bytes(windows_program(signed=signed))
                result = self.run_script(
                    "scripts/release.sh",
                    expected=0 if signed else 1,
                    WINDOWS_SIGNING="true",
                    MOCK_COMPARISONS=json.dumps({"b" * 40: "behind", "c" * 40: "ahead"}),
                    MOCK_AHEAD_BY=json.dumps({"c" * 40: 2}),
                )
                if signed:
                    assert self.state()["latest"] == "river-pilot/260928-22222222"
                else:
                    assert self.state()["latest"] == "river-pilot/260930-bbbbbbbb"
                    assert "its installer is not signed" in result.stderr

    def test_rollback_to_partial_release_fails_if_no_complete_ancestor_can_replace_withdrawn_latest(
        self,
    ):
        self.save({"calls": [], "releases": {}, "next_asset": 0})
        self.seed_complete_release(
            "river-pilot/260930-bbbbbbbb", "b" * 40, make_latest=True
        )
        self.env.pop("WINDOWS_ASSETS", None)
        self.add_linux_desktop("x86_64")
        self.add_linux_desktop("aarch64")
        result = self.run_script(
            "scripts/release.sh",
            expected=1,
            MOCK_COMPARISONS=json.dumps({"b" * 40: "behind"}),
        )
        # Pointer release still rolled back to A; script fails loudly rather than silently leaving B as latest.
        assert (
            json.loads(self.state()["releases"]["river-pilot/latest"]["body"])["build_id"]
            == BUILD_ID
        )
        assert "Refusing to leave withdrawn release river-pilot/260930-bbbbbbbb" in result.stderr

    def test_missing_windows_release_keeps_latest_while_installers_advance(self):
        # Simulate a failed advisory Windows build when macOS + Linux succeed:
        # GitHub's --latest stays on the prior complete release so README
        # /releases/latest/download/... links never 404, while install.sh
        # (macOS, Linux desktop, Linux daemon) follows river-pilot/latest
        # directly to the new build.
        self.save({"calls": [], "releases": {}, "next_asset": 0})
        self.seed_complete_release(
            "river-pilot/260928-00000000", "c" * 40, make_latest=True
        )
        self.env.pop("WINDOWS_ASSETS", None)
        self.add_linux_desktop("x86_64")
        self.add_linux_desktop("aarch64")
        result = self.run_script("scripts/release.sh")
        assert "is missing River-Pilot-windows-x86_64-setup.exe" in result.stdout
        assert self.state()["latest"] == "river-pilot/260928-00000000"
        assert (
            json.loads(self.state()["releases"]["river-pilot/latest"]["body"])["build_id"]
            == BUILD_ID
        )
        # Clear publish calls so assertions below inspect only install.sh calls.
        state = self.state()
        state["calls"] = []
        self.save(state)
        # Fresh macOS install via install.sh gets the new build.
        self.run_script("install.sh")
        with (self.app / "Contents" / "Info.plist").open("rb") as plist_file:
            installed_plist = plistlib.load(plist_file)
        assert installed_plist["RiverPilotBuildID"] == BUILD_ID
        # Fresh Linux desktop installs (x86_64 and aarch64) via install.sh get the new build.
        for arch in ("x86_64", "aarch64"):
            (self.home / "desktop-installer-args").unlink(missing_ok=True)
            self.run_script(
                "install.sh", MOCK_KERNEL="Linux", MOCK_ARCH=arch, DISPLAY=":0"
            )
            desktop_args = (self.home / "desktop-installer-args").read_text().splitlines()
            assert desktop_args[:4] == ["install", "--channel", "release", "--bundle"]
        # Fresh headless Linux daemon install via install.sh downloads the new build's
        # installer asset and runs `install --daemon --channel release` without ever
        # consulting GitHub's `/releases/latest` marker.
        self.run_script(
            "install.sh", MOCK_KERNEL="Linux", MOCK_ARCH="x86_64", DISPLAY=""
        )
        assert (self.home / "linux-installer-args").read_text() == (
            "install --daemon --channel release\n"
        )
        assert (self.home / ".local" / "bin" / "river-pilot-installer").read_bytes() == (
            self.asset_bytes("river-pilot-installer-linux-x86_64")
        )
        assert not any(
            "/releases/latest" in arg
            for call in self.state()["calls"]
            for arg in call
        )

    def test_a_published_release_without_downloads_stays_as_it_was(self):
        self.run_script("scripts/release.sh")
        state = self.state()
        state["releases"][TAG]["assets"] = [
            asset
            for asset in state["releases"][TAG]["assets"]
            if asset["name"] not in ("River-Pilot.dmg", "River-Pilot-macOS.zip", "SHA256SUMS", "SHA256SUMS.sig")
        ]
        state["calls"] = []
        self.save(state)
        self.run_script("scripts/release.sh", APP="", TAURI_SIGNING_PRIVATE_KEY="")
        after = self.state()
        assert after["releases"][TAG]["assets"] == state["releases"][TAG]["assets"]
        assert not any(call[0] == "hdiutil" for call in after["calls"])

    def test_validation_of_published_build_still_signs_without_reusing_or_mutating_it(
        self,
    ):
        self.run_script("scripts/release.sh")
        state = self.state()
        state["calls"] = []
        self.save(state)
        self.run_script("scripts/release.sh", mode="validate")
        assert self.state()["releases"] == state["releases"]
        calls = self.state()["calls"]
        assert not any(call[0] == "gh" for call in calls)
        assert any(call[:2] == ["codesign", "--force"] for call in calls)

    def test_validation_rejects_wrong_updater_signing_key_without_github_changes(self):
        self.seed_channel()
        releases = self.state()["releases"]
        self.run_script(
            "scripts/release.sh",
            expected=1,
            mode="validate",
            MOCK_SIGNING_KEY="wrong-key",
        )
        assert self.state()["releases"] == releases
        assert not any(call[0] == "gh" for call in self.state()["calls"])

    def test_wrong_updater_signing_key_does_not_poison_draft_retry(self):
        self.run_script("scripts/release.sh", expected=1, MOCK_SIGNING_KEY="wrong-key")
        archive = self.asset_bytes("River-Pilot.app.tar.gz")
        release = self.state()["releases"][TAG]
        assert release["draft"]
        assert not any(asset["name"].endswith(".sig") for asset in release["assets"])
        self.run_script("scripts/release.sh", APP="")
        assert self.asset_bytes("River-Pilot.app.tar.gz") == archive
        assert not self.state()["releases"][TAG]["draft"]

    def test_missing_signing_secret_fails_publication(self):
        self.seed_channel()
        channel = self.state()["releases"]["river-pilot/latest"]
        result = self.run_script(
            "scripts/release.sh", expected=1, APPLE_CERTIFICATE_P12_BASE64=""
        )
        assert "Missing Apple Developer ID certificate" in result.stderr
        assert self.state()["releases"][TAG]["draft"]
        assert self.state()["releases"]["river-pilot/latest"] == channel
        assert not any(call[0] == "codesign" for call in self.state()["calls"])

    def test_reused_archive_is_verified_before_promoting(self):
        self.run_script("scripts/release.sh")
        self.seed_channel()
        state = self.state()
        asset = next(
            asset
            for asset in state["releases"][TAG]["assets"]
            if asset["name"] == "River-Pilot.app.tar.gz"
        )
        (self.root / f"asset-{asset['id']}").write_bytes(b"corrupt archive")
        state["calls"] = []
        self.save(state)
        self.run_script(
            "scripts/release.sh", expected=1, APP="", TAURI_SIGNING_PRIVATE_KEY=""
        )
        assert self.state()["releases"] == state["releases"]
        assert not any(
            call[0] in ("security", "codesign", "pnpm")
            for call in self.state()["calls"]
        )

    def test_signing_validation_failure_leaves_releases_untouched(self):
        self.seed_channel()
        releases = self.state()["releases"]
        self.run_script(
            "scripts/release.sh", expected=1, mode="validate", FAIL_SPCTL="1"
        )
        assert self.state()["releases"] == releases
        assert not any(call[0] == "gh" for call in self.state()["calls"])

    def test_push_and_pull_request_cannot_sign_or_publish_release_channel(self):
        for event in ("push", "pull_request"):
            for mode in (None, "validate", "publish"):
                with self.subTest(event=event, mode=mode):
                    self.run_script(
                        "scripts/release.sh",
                        expected=1,
                        mode=mode,
                        GITHUB_EVENT_NAME=event,
                    )
                    assert self.state()["calls"] == []
                    assert self.state()["releases"] == {}

    def test_main_publication_keeps_release_channel_and_reuses_signed_archive(self):
        self.run_script("scripts/release.sh")
        stable = self.state()["releases"]
        main_tag = f"river-pilot/main-{BUILD_ID}"
        main_env = {
            "RIVER_PILOT_CHANNEL": "main",
            "RIVER_PILOT_VERSION": VERSION + ".main",
            "GITHUB_EVENT_NAME": "push",
        }
        self.run_script(
            "scripts/release.sh",
            APP=str(self.built_main.relative_to(self.root)),
            **main_env,
        )
        main_archive = self.asset_bytes("River-Pilot.app.tar.gz", tag=main_tag)
        self.run_script(
            "scripts/release.sh", APP="", TAURI_SIGNING_PRIVATE_KEY="", **main_env
        )
        releases = self.state()["releases"]
        assert {tag: releases[tag] for tag in stable} == stable
        assert set(releases) == {*stable, main_tag, "river-pilot/main"}
        refs = self.root / "release-refs.git"
        subprocess.run(
            ["git", "init", "--bare", str(refs)], check=True, capture_output=True
        )
        target = subprocess.run(
            ["git", "-C", str(refs), "hash-object", "-w", "--stdin"],
            input="",
            text=True,
            check=True,
            capture_output=True,
        ).stdout.strip()
        for tag in releases:
            subprocess.run(
                ["git", "-C", str(refs), "update-ref", f"refs/tags/{tag}", target],
                check=True,
                capture_output=True,
            )
        assert releases[main_tag]["prerelease"]
        assert not releases[TAG]["prerelease"]
        descriptor = json.loads(releases["river-pilot/main"]["body"])
        manifest = json.loads(self.asset_bytes("latest.json", tag=main_tag))
        assert descriptor["build_id"] == BUILD_ID
        assert manifest["version"] == VERSION + ".main"
        assert manifest["build_id"] == BUILD_ID
        assert self.asset_bytes("River-Pilot.app.tar.gz", tag=main_tag) == main_archive
        assert (
            sum(call[:2] == ["codesign", "--force"] for call in self.state()["calls"])
            == 2
        )

    def test_main_dispatch_validation_has_no_remote_reads_or_writes(self):
        self.run_script(
            "scripts/release.sh",
            mode="validate",
            APP=str(self.built_main.relative_to(self.root)),
            RIVER_PILOT_CHANNEL="main",
            RIVER_PILOT_VERSION=VERSION + ".main",
            GITHUB_REF="refs/heads/feature",
            GH_TOKEN="",
        )
        assert self.state()["releases"] == {}
        assert not any(call[0] == "gh" for call in self.state()["calls"])

    def test_main_channel_rejects_pull_requests_and_feature_pushes(self):
        for env in (
            {"GITHUB_EVENT_NAME": "pull_request"},
            {"GITHUB_EVENT_NAME": "push", "GITHUB_REF": "refs/heads/feature"},
        ):
            with self.subTest(env=env):
                self.run_script(
                    "scripts/release.sh",
                    expected=1,
                    RIVER_PILOT_CHANNEL="main",
                    RIVER_PILOT_VERSION=VERSION + ".main",
                    **env,
                )
                assert self.state()["calls"] == []

    def test_main_publication_allows_main_to_advance_before_build(self):
        self.publish_main(MOCK_MAIN_SHA="b" * 40)
        releases = self.state()["releases"]
        assert json.loads(releases["river-pilot/main"]["body"])["build_id"] == BUILD_ID
        assert [
            "git",
            "merge-base",
            "--is-ancestor",
            "HEAD",
            "origin/main",
        ] in self.state()["calls"]

    def test_main_advance_during_signing_does_not_block_forward_promotion(self):
        self.seed_channel()
        self.seed_channel(tag="river-pilot/main")
        previous = self.state()["releases"]
        self.publish_main(MOCK_MAIN_SHA_AT_PROMOTION="b" * 40)
        releases = self.state()["releases"]
        assert releases["river-pilot/latest"] == previous["river-pilot/latest"]
        assert json.loads(releases["river-pilot/main"]["body"])["build_id"] == BUILD_ID
        comparisons = [
            call
            for call in self.state()["calls"]
            if any("/compare/" in arg for arg in call)
        ]
        assert len(comparisons) == 2
        assert all(
            f"repos/{REPO}/compare/{'c' * 40}...{SHA}" in call for call in comparisons
        )

    def test_main_push_skips_when_superseded_and_publishes_when_tip(self):
        newer = "b" * 40
        self.seed_channel(tag="river-pilot/main")
        self.seed_channel(tag="river-pilot/latest", seed_target=True)
        previous = self.state()["releases"]

        # Superseded push on main skips cleanly before any remote write.
        (self.root / "github-env").write_text("")
        result = self.publish_main(
            GITHUB_EVENT_NAME="push",
            GITHUB_REF="refs/heads/main",
            MOCK_MAIN_SHA=newer,
        )
        assert f"superseded by {newer}; its changes ship with the newer run" in result.stdout
        assert "RELEASE_SKIPPED=true" in (self.root / "github-env").read_text().splitlines()
        assert self.state()["releases"] == previous
        assert not any(
            call[0] in ("codesign", "security") or "POST" in call
            for call in self.state()["calls"]
        )

        # Superseded push with an existing unfinished draft skips without
        # mutating the draft or its uploaded assets.
        state = self.state()
        draft_tag = f"river-pilot/main-{BUILD_ID}"
        draft_release = {
            "id": 777,
            "tag_name": draft_tag,
            "target_commitish": SHA,
            "draft": True,
            "prerelease": True,
            "body": "partial",
            "assets": [{"id": 1, "name": "River-Pilot.app.tar.gz", "state": "uploaded"}],
        }
        state["releases"][draft_tag] = draft_release
        self.save(state)
        (self.root / "github-env").write_text("")
        calls_before = len(self.state()["calls"])
        draft_res = self.publish_main(
            GITHUB_EVENT_NAME="push",
            GITHUB_REF="refs/heads/main",
            MOCK_MAIN_SHA=newer,
        )
        assert f"superseded by {newer}; its changes ship with the newer run" in draft_res.stdout
        assert "RELEASE_SKIPPED=true" in (self.root / "github-env").read_text().splitlines()
        assert self.state()["releases"][draft_tag] == draft_release
        assert not any(
            call[0] in ("codesign", "security") or "POST" in call or "DELETE" in call
            for call in self.state()["calls"][calls_before:]
        )
        state = self.state()
        del state["releases"][draft_tag]
        self.save(state)

        # Errors resolving refs/heads/main fail loudly instead of silently skipping.
        for env in (
            {"MOCK_MAIN_SHA": "not-a-sha"},
            {
                "MOCK_GH_FAILURES": json.dumps(
                    [{"match": "git/ref/heads/main", "status": 500}] * 3
                )
            },
        ):
            (self.root / "github-env").write_text("")
            self.publish_main(
                expected=1,
                GITHUB_EVENT_NAME="push",
                GITHUB_REF="refs/heads/main",
                **env,
            )
            assert "RELEASE_SKIPPED=true" not in (self.root / "github-env").read_text().splitlines()
            assert self.state()["releases"] == previous

        # A push on main whose commit is still the tip publishes normally, and
        # the paired auto-release step still creates and publishes the release
        # channel even if a newer push (such as docs-only) lands during signing.
        (self.root / "github-env").write_text("")
        self.publish_main(
            GITHUB_EVENT_NAME="push",
            GITHUB_REF="refs/heads/main",
            MOCK_MAIN_SHA=SHA,
        )
        assert "RELEASE_SKIPPED=true" not in (self.root / "github-env").read_text().splitlines()
        assert json.loads(self.state()["releases"]["river-pilot/main"]["body"])["build_id"] == BUILD_ID

        (self.root / "github-env").write_text("")
        assert TAG not in self.state()["releases"]
        self.publish_auto_release(MOCK_MAIN_SHA=newer)
        assert "RELEASE_SKIPPED=true" not in (self.root / "github-env").read_text().splitlines()
        assert not self.state()["releases"][TAG]["draft"]
        assert json.loads(self.state()["releases"]["river-pilot/latest"]["body"])["build_id"] == BUILD_ID

        # A release-* tag push is unchanged even when main has moved ahead.
        state = self.state()
        del state["releases"][TAG]
        self.save(state)
        self.run_script(
            "scripts/release.sh",
            GITHUB_EVENT_NAME="push",
            GITHUB_REF="refs/tags/release-2026.11",
            MOCK_MAIN_SHA=newer,
        )
        assert not self.state()["releases"][TAG]["draft"]

        # Retrying an already-published release after main advances still recovers
        # RELEASE_CHECKSUMS so provenance attestation can complete.
        (self.root / "github-env").write_text("")
        calls_before = len(self.state()["calls"])
        self.publish_main(
            GITHUB_EVENT_NAME="push",
            GITHUB_REF="refs/heads/main",
            MOCK_MAIN_SHA=newer,
            APP="",
            TAURI_SIGNING_PRIVATE_KEY="",
        )
        env_lines = dict(
            line.split("=", 1)
            for line in (self.root / "github-env").read_text().splitlines()
            if "=" in line
        )
        assert env_lines.get("RELEASE_SKIPPED") != "true"
        assert Path(env_lines["RELEASE_CHECKSUMS"]).is_file()
        assert not any(
            "POST" in call for call in self.state()["calls"][calls_before:]
        )

    def test_main_older_rerun_skips_before_signing_or_remote_writes(self):
        self.seed_channel(tag="river-pilot/main")
        previous = self.state()["releases"]
        result = self.publish_main(MOCK_COMPARISONS=json.dumps({"c" * 40: "behind"}))
        assert "Skipping" in result.stdout
        assert "RELEASE_SKIPPED=true" in (self.root / "github-env").read_text().splitlines()
        assert self.state()["releases"] == previous
        assert not any(
            call[0] in ("codesign", "security")
            for call in self.state()["calls"]
        )

    def test_main_rechecks_published_commit_before_pointer_promotion(self):
        self.seed_channel(tag="river-pilot/main")
        self.publish_main(
            MOCK_NEWER_PUBLICATION="1",
            MOCK_COMPARISONS=json.dumps({"d" * 40: "behind"}),
        )
        releases = self.state()["releases"]
        assert (
            json.loads(releases["river-pilot/main"]["body"])["build_id"] == "260929-dddddddd"
        )
        assert not releases[f"river-pilot/main-{BUILD_ID}"]["draft"]

    def test_main_diverged_or_unknown_comparison_fails_without_writes(self):
        self.seed_channel(tag="river-pilot/main")
        previous = self.state()["releases"]
        for status in ("diverged", "unknown", ""):
            with self.subTest(status=status):
                self.publish_main(
                    expected=1, MOCK_COMPARISONS=json.dumps({"c" * 40: status})
                )
                assert self.state()["releases"] == previous

    def test_main_comparison_api_failure_preserves_published_pointer(self):
        self.seed_channel(tag="river-pilot/main")
        previous = self.state()["releases"]
        self.publish_main(expected=1, FAIL_COMPARE="1")
        assert self.state()["releases"] == previous

    def test_non_monotonic_descendant_and_skewed_rollback_are_refused(self):
        # Forward promotion on main with build_timestamp <= published_ts is refused.
        self.seed_channel(
            build_id="260929-cccccccc",
            tag="river-pilot/main",
            build_timestamp=BUILD_TIMESTAMP + 60,
        )
        previous = self.state()["releases"]
        res = self.publish_main(
            expected=1, MOCK_COMPARISONS=json.dumps({"c" * 40: "ahead"})
        )
        assert "not strictly monotonic" in res.stderr, res.stderr
        assert self.state()["releases"] == previous

        # Manual release rollback whose ancestor timestamp >= published_ts is refused.
        self.save({"calls": [], "releases": {}, "next_asset": 0})
        self.seed_channel(
            build_id="260929-cccccccc",
            tag="river-pilot/latest",
            seed_target=True,
            build_timestamp=BUILD_TIMESTAMP - 60,
        )
        previous = self.state()["releases"]
        res = self.run_script(
            "scripts/release.sh",
            expected=1,
            MOCK_COMPARISONS=json.dumps({"c" * 40: "behind"}),
        )
        assert "ancestor build_timestamp must precede" in res.stderr, res.stderr
        assert self.state()["releases"] == previous

    def test_main_invalid_published_identity_fails_without_writes(self):
        self.seed_channel(tag="river-pilot/main")
        original = self.state()
        for invalid in ("missing_release", "draft", "invalid_sha", "invalid_body"):
            with self.subTest(invalid=invalid):
                state = json.loads(json.dumps(original))
                tag = "river-pilot/main-260928-cccccccc"
                if invalid == "missing_release":
                    del state["releases"][tag]
                elif invalid == "draft":
                    state["releases"][tag]["draft"] = True
                elif invalid == "invalid_sha":
                    state["releases"][tag]["target_commitish"] = "main"
                else:
                    state["releases"]["river-pilot/main"]["body"] = "not JSON"
                self.save(state)
                self.publish_main(expected=1)
                assert self.state()["releases"] == state["releases"]

    def test_main_rejects_commits_outside_main_before_remote_writes(self):
        self.publish_main(expected=1, MOCK_NOT_MAIN_ANCESTOR="1")
        assert self.state()["releases"] == {}
        assert not any(call[0] == "gh" for call in self.state()["calls"])

    def test_a_release_tag_push_publishes_the_release_channel(self):
        self.run_script(
            "scripts/release.sh",
            GITHUB_EVENT_NAME="push",
            GITHUB_REF="refs/tags/release-2026.11",
        )
        channel = json.loads(self.state()["releases"]["river-pilot/latest"]["body"])
        assert channel["build_id"] == BUILD_ID
        assert not self.state()["releases"][TAG]["draft"]

    def test_a_branch_push_cannot_publish_the_release_channel(self):
        for ref, extra in (
            ("refs/heads/release-2026.11", {}),
            ("refs/heads/release-2026.11", {"AUTO_RELEASE_MAIN": "true"}),
            ("refs/heads/feature", {"AUTO_RELEASE_MAIN": "true"}),
            ("refs/heads/main", {"AUTO_RELEASE_MAIN": "false"}),
        ):
            with self.subTest(ref=ref, extra=extra):
                result = self.run_script(
                    "scripts/release.sh",
                    expected=1,
                    GITHUB_EVENT_NAME="push",
                    GITHUB_REF=ref,
                    **extra,
                )
                assert "release-* tag" in result.stderr
                assert self.state()["releases"] == {}

    def test_auto_release_main_publishes_release_channel_with_forward_guard(self):
        self.add_all_desktops()
        self.seed_channel(tag="river-pilot/main")
        self.seed_channel(tag="river-pilot/latest", seed_target=True)
        self.publish_main(GITHUB_EVENT_NAME="push", AUTO_RELEASE_MAIN="true")
        assert "RELEASE_SKIPPED=true" not in (self.root / "github-env").read_text().splitlines()
        # A retry on the same published commit (identical) must also not set RELEASE_SKIPPED.
        (self.root / "github-env").write_text("")
        self.publish_main(
            GITHUB_EVENT_NAME="push",
            AUTO_RELEASE_MAIN="true",
            APP="",
            TAURI_SIGNING_PRIVATE_KEY="",
        )
        assert "RELEASE_SKIPPED=true" not in (self.root / "github-env").read_text().splitlines()
        self.publish_auto_release()
        releases = self.state()["releases"]
        main_tag = f"river-pilot/main-{BUILD_ID}"
        assert json.loads(releases["river-pilot/main"]["body"])["build_id"] == BUILD_ID
        assert json.loads(releases["river-pilot/latest"]["body"])["build_id"] == BUILD_ID
        assert releases[main_tag]["prerelease"]
        assert not releases[TAG]["prerelease"]
        assert self.state()["latest"] == TAG
        assert json.loads(self.asset_bytes("latest.json", tag=main_tag))["version"] == VERSION + ".main"
        assert json.loads(self.asset_bytes("latest.json", tag=TAG))["version"] == VERSION
        comparisons = [
            call
            for call in self.state()["calls"]
            if any(f"repos/{REPO}/compare/{'c' * 40}...{SHA}" in arg for arg in call)
        ]
        # Twice for main (pre-sign + pre-promote) and twice for release.
        assert len(comparisons) == 4
        identical_comparisons = [
            call
            for call in self.state()["calls"]
            if any(f"repos/{REPO}/compare/{SHA}...{SHA}" in arg for arg in call)
        ]
        assert len(identical_comparisons) == 2

    def test_auto_release_main_rejects_validate_and_pull_request(self):
        for event, mode in (("push", "validate"), ("push", None), ("pull_request", "publish")):
            with self.subTest(event=event, mode=mode):
                self.run_script(
                    "scripts/release.sh",
                    expected=1,
                    mode=mode,
                    GITHUB_EVENT_NAME=event,
                    GITHUB_REF="refs/heads/main",
                    AUTO_RELEASE_MAIN="true",
                )
                assert self.state()["calls"] == []
                assert self.state()["releases"] == {}

    def test_auto_release_main_older_rerun_skips_before_signing_or_remote_writes(self):
        self.seed_channel(tag="river-pilot/latest", seed_target=True)
        previous = self.state()["releases"]
        result = self.publish_auto_release(
            MOCK_COMPARISONS=json.dumps({"c" * 40: "behind"})
        )
        assert "Skipping" in result.stdout
        assert "Release already publishes newer build" in result.stdout
        assert "RELEASE_SKIPPED=true" in (self.root / "github-env").read_text().splitlines()
        assert self.state()["releases"] == previous
        assert "latest" not in self.state()
        assert not any(
            call[0] in ("codesign", "security") for call in self.state()["calls"]
        )

    def test_auto_release_main_rechecks_published_commit_before_promoting_latest(self):
        self.seed_channel(tag="river-pilot/latest", seed_target=True)
        result = self.publish_auto_release(
            MOCK_NEWER_PUBLICATION="release",
            MOCK_COMPARISONS=json.dumps({"d" * 40: "behind"}),
        )
        assert "Skipping" in result.stdout
        releases = self.state()["releases"]
        assert (
            json.loads(releases["river-pilot/latest"]["body"])["build_id"]
            == "260929-dddddddd"
        )
        assert "latest" not in self.state()
        assert not releases[TAG]["draft"]

    def test_auto_release_main_diverged_or_invalid_published_release_fails_without_writes(self):
        self.seed_channel(tag="river-pilot/latest", seed_target=True)
        previous = self.state()["releases"]
        for status in ("diverged", "unknown", ""):
            with self.subTest(status=status):
                self.publish_auto_release(
                    expected=1, MOCK_COMPARISONS=json.dumps({"c" * 40: status})
                )
                assert self.state()["releases"] == previous
        original = self.state()
        for invalid in ("missing_release", "draft", "invalid_sha", "invalid_body"):
            with self.subTest(invalid=invalid):
                state = json.loads(json.dumps(original))
                tag = "river-pilot/260928-cccccccc"
                if invalid == "missing_release":
                    del state["releases"][tag]
                elif invalid == "draft":
                    state["releases"][tag]["draft"] = True
                elif invalid == "invalid_sha":
                    state["releases"][tag]["target_commitish"] = "main"
                else:
                    state["releases"]["river-pilot/latest"]["body"] = "not JSON"
                self.save(state)
                self.publish_auto_release(expected=1)
                assert self.state()["releases"] == state["releases"]

    def test_manual_release_tag_and_dispatch_roll_back_even_with_auto_release_enabled(self):
        self.add_all_desktops()
        for event, ref in (
            ("push", "refs/tags/release-2026-12-01"),
            ("workflow_dispatch", "refs/heads/main"),
        ):
            with self.subTest(event=event, ref=ref):
                self.save({"calls": [], "releases": {}, "next_asset": 0})
                self.seed_channel(tag="river-pilot/latest", seed_target=True)
                self.run_script(
                    "scripts/release.sh",
                    GITHUB_EVENT_NAME=event,
                    GITHUB_REF=ref,
                    AUTO_RELEASE_MAIN="true",
                    MOCK_COMPARISONS=json.dumps({"c" * 40: "behind"}),
                )
                assert (
                    json.loads(self.state()["releases"]["river-pilot/latest"]["body"])["build_id"]
                    == BUILD_ID
                )
                assert self.state()["latest"] == TAG
                assert not any(
                    any("/compare/" in arg for arg in call)
                    for call in self.state()["calls"]
                )

    def test_release_rejects_app_bundle_with_wrong_channel_version(self):
        # Passing a main-channel River Pilot.app to a release publish must fail before signing.
        self.run_script(
            "scripts/release.sh",
            expected=1,
            mode="validate",
            APP=str(self.built_main.relative_to(self.root)),
            RIVER_PILOT_CHANNEL="release",
            RIVER_PILOT_VERSION=VERSION,
        )
        assert not any(call[0] == "codesign" for call in self.state()["calls"])
        # Passing a release-channel River Pilot.app to a main publish must fail before signing.
        self.save({"calls": [], "releases": {}, "next_asset": 0})
        self.run_script(
            "scripts/release.sh",
            expected=1,
            mode="validate",
            APP=str(self.built.relative_to(self.root)),
            RIVER_PILOT_CHANNEL="main",
            RIVER_PILOT_VERSION=VERSION + ".main",
        )
        assert not any(call[0] == "codesign" for call in self.state()["calls"])

    def test_build_macos_app_reuses_linux_assets_and_checks_channel_version(self):
        repo = self.root / "macbuild"
        (repo / "scripts").mkdir(parents=True)
        (repo / "apps" / "desktop" / "src-tauri" / "icons").mkdir(parents=True)
        shutil.copy2(SCRIPTS / "build-macos-app.sh", repo / "scripts" / "build-macos-app.sh")
        shutil.copy2(
            SCRIPTS.parent / "apps" / "desktop" / "src-tauri" / "Info.plist.tpl",
            repo / "apps" / "desktop" / "src-tauri" / "Info.plist.tpl",
        )
        (repo / "apps" / "desktop" / "src-tauri" / "icons" / "icon.icns").write_bytes(b"icns")
        shutil.copytree(
            SCRIPTS.parent / "apps" / "desktop" / "src-tauri" / "icons" / "Pilot.icon",
            repo / "apps" / "desktop" / "src-tauri" / "icons" / "Pilot.icon",
        )
        (repo / "apps" / "desktop" / "package.json").write_text(
            json.dumps({"packageManager": "pnpm@10.0.0"})
        )
        # Fail loudly if build-linux-assets.sh is invoked when --linux-assets is supplied.
        linux_script = repo / "scripts" / "build-linux-assets.sh"
        linux_script.write_text("#!/bin/sh\necho 'build-linux-assets must not run' >&2\nexit 99\n")
        linux_script.chmod(0o755)

        linux_dir = self.root / "prebuilt-linux"
        for plat in ("linux-aarch64", "linux-x86_64"):
            d = linux_dir / "daemon" / plat
            d.mkdir(parents=True)
            exe = d / "river-pilot-daemon"
            exe.write_bytes(b"daemon THIRD-PARTY SOFTWARE IN THIS BUILD")
            exe.chmod(0o755)
        (linux_dir / "THIRD-PARTY-NOTICES.txt").write_text("THIRD-PARTY SOFTWARE IN THIS BUILD\n")

        target_dir = self.root / "target"
        (target_dir / "release").mkdir(parents=True)
        inst = target_dir / "release" / "river-pilot-installer"
        inst.write_bytes(b"installer THIRD-PARTY SOFTWARE IN THIS BUILD")
        inst.chmod(0o755)

        stub_bin = self.root / "macbin"
        stub_bin.mkdir()
        (stub_bin / "cargo").write_text(
            f"#!/bin/sh\nif [ \"$1\" = metadata ]; then printf '{{\"target_directory\": \"{target_dir}\"}}\\n'; fi\n"
        )
        (stub_bin / "cargo").chmod(0o755)
        (stub_bin / "node").write_text("#!/bin/sh\necho pnpm@10.0.0\n")
        (stub_bin / "node").chmod(0o755)
        (stub_bin / "npx").write_text(
            f"#!/usr/bin/env python3\n"
            f"import json, os, shutil, sys\n"
            f"from pathlib import Path\n"
            f"if 'tauri' in sys.argv:\n"
            f"    cfg = json.loads(sys.argv[sys.argv.index('--config') + 1])\n"
            f"    assert 'resources' not in cfg.get('bundle', {{}}), f'macOS app must not bundle daemon resources: {{cfg}}'\n"
            f"    assert os.environ.get('CARGO_PROFILE_RELEASE_OPT_LEVEL') == 's', os.environ.get('CARGO_PROFILE_RELEASE_OPT_LEVEL')\n"
            f"    app = Path({str(target_dir)!r}) / 'release' / 'bundle' / 'macos' / 'River Pilot.app'\n"
            f"    shutil.rmtree(app, ignore_errors=True)\n"
            f"    (app / 'Contents' / 'MacOS').mkdir(parents=True)\n"
            f"    (app / 'Contents' / 'Resources').mkdir(parents=True)\n"
            f"    if os.environ.get('STUB_BUNDLED_DAEMON') == '1':\n"
            f"        shutil.copytree({str(linux_dir / 'daemon')!r}, app / 'Contents' / 'Resources' / 'daemon')\n"
            f"    embedded = os.environ.get('STUB_EMBED_VERSION', cfg['version'])\n"
            f"    exe = app / 'Contents' / 'MacOS' / 'river-pilot'\n"
            f"    exe.write_bytes(f'THIRD-PARTY SOFTWARE IN THIS BUILD {{embedded}}'.encode())\n"
            f"    exe.chmod(0o755)\n"
        )
        (stub_bin / "npx").chmod(0o755)
        for cmd in ("uname", "plutil", "ditto", "xcrun"):
            (stub_bin / cmd).symlink_to(self.bin / cmd)

        base_env = {
            **self.env,
            "PATH": f"{stub_bin}:{os.environ['PATH']}",
            "MOCK_KERNEL": "Darwin",
            "MOCK_ARCH": "arm64",
            "RIVER_PILOT_CHANNEL": "release",
            "RIVER_PILOT_BUILD_ID": BUILD_ID,
            "RIVER_PILOT_VERSION": VERSION,
            "RIVER_PILOT_BUNDLE_VERSION": BUNDLE_VERSION,
        }
        out_dir = self.root / "out-release"
        ran = subprocess.run(
            ["bash", str(repo / "scripts" / "build-macos-app.sh"), "--linux-assets", str(linux_dir), str(out_dir)],
            env=base_env,
            capture_output=True,
            text=True,
            check=False,
        )
        assert ran.returncode == 0, ran.stdout + ran.stderr
        plist = plistlib.loads((out_dir / "River Pilot.app" / "Contents" / "Info.plist").read_bytes())
        assert plist["RiverPilotBuildID"] == BUILD_ID
        assert plist["RiverPilotBuildTimestamp"] == str(BUILD_TIMESTAMP)
        assert plist["RiverPilotVersion"] == VERSION
        assert plist["RiverPilotCapabilities"] == [
            "bg_verify_sweep",
            "migration_recovery",
            "river_pilot_events",
        ]
        assert plist["NSAppTransportSecurity"] == {"NSAllowsArbitraryLoadsInWebContent": True}

        assert plist["CFBundleIconName"] == "Pilot"
        resources = out_dir / "River Pilot.app" / "Contents" / "Resources"
        assert (resources / "Assets.car").read_bytes() == b"native icon catalog"
        assert (resources / plist["CFBundleIconFile"]).read_bytes() == b"icns"
        assert not (resources / "daemon").exists(), "macOS app bundle must not embed Linux daemons"

        # A stray bundled daemon directory must be refused.
        bundled_daemon = subprocess.run(
            ["bash", str(repo / "scripts" / "build-macos-app.sh"), "--linux-assets", str(linux_dir), str(out_dir)],
            env={**base_env, "STUB_BUNDLED_DAEMON": "1"},
            capture_output=True,
            text=True,
            check=False,
        )
        assert bundled_daemon.returncode != 0
        assert "must not bundle remote Linux daemons" in bundled_daemon.stderr

        # Channel/version mismatch in env must be refused.
        bad_env = subprocess.run(
            ["bash", str(repo / "scripts" / "build-macos-app.sh"), "--linux-assets", str(linux_dir), str(out_dir)],
            env={**base_env, "RIVER_PILOT_VERSION": VERSION + ".main"},
            capture_output=True,
            text=True,
            check=False,
        )
        assert bad_env.returncode != 0
        assert "does not match RIVER_PILOT_CHANNEL" in bad_env.stderr

        # A stale binary still embedding .main on a release build must be caught.
        stale_bin = subprocess.run(
            ["bash", str(repo / "scripts" / "build-macos-app.sh"), "--linux-assets", str(linux_dir), str(out_dir)],
            env={**base_env, "STUB_EMBED_VERSION": VERSION + ".main"},
            capture_output=True,
            text=True,
            check=False,
        )
        assert stale_bin.returncode != 0
        assert "instead of" in stale_bin.stderr

    def test_publish_requires_main_dispatch_and_main_ancestor(self):
        for env in (
            {"GITHUB_REF": "refs/heads/feature"},
            {"MOCK_NOT_MAIN_ANCESTOR": "1"},
        ):
            with self.subTest(env=env):
                self.run_script("scripts/release.sh", expected=1, **env)
                assert self.state()["releases"] == {}
                assert not any(
                    call[0] in ("gh", "codesign", "security")
                    for call in self.state()["calls"]
                )

    def test_release_rejects_metadata_that_does_not_match_selected_commit(self):
        for env in (
            {"RIVER_PILOT_BUILD_ID": "260928-cccccccc"},
            {"RIVER_PILOT_COMMIT_SHA": "c" * 40},
            {"RIVER_PILOT_VERSION": "0.0.0+260928-cccccccc"},
        ):
            with self.subTest(env=env):
                self.run_script(
                    "scripts/release.sh", expected=1, mode="validate", **env
                )
                assert self.state()["calls"] == []

    def test_published_descriptor_uses_build_id_and_manifest_keeps_transport_version(
        self,
    ):
        self.run_script("scripts/release.sh")
        descriptor = json.loads(self.state()["releases"]["river-pilot/latest"]["body"])
        assert set(descriptor) == {"build_id", "build_timestamp", "manifest_url", "mirrored"}
        assert descriptor["build_id"] == BUILD_ID
        assert descriptor["build_timestamp"] == BUILD_TIMESTAMP
        assert descriptor["mirrored"] is True
        manifest = json.loads(self.asset_bytes("latest.json"))
        assert manifest["build_id"] == BUILD_ID
        assert manifest["build_timestamp"] == BUILD_TIMESTAMP
        assert manifest["version"] == VERSION
        assert self.state()["releases"][TAG]["target_commitish"] == SHA

    def test_retry_after_promotion_failure_reuses_published_archive(self):
        self.seed_channel()
        previous_channel = self.state()["releases"]["river-pilot/latest"]["body"]
        self.run_script("scripts/release.sh", expected=1, FAIL_PROMOTION="1")
        assert self.state()["releases"]["river-pilot/latest"]["body"] == previous_channel
        assert not self.state()["releases"][TAG]["draft"]
        archive = self.asset_bytes("River-Pilot.app.tar.gz")
        signature = self.asset_bytes("River-Pilot.app.tar.gz.sig")
        self.run_script("scripts/release.sh", APP="", TAURI_SIGNING_PRIVATE_KEY="")
        assert self.asset_bytes("River-Pilot.app.tar.gz") == archive
        assert self.asset_bytes("River-Pilot.app.tar.gz.sig") == signature
        calls = self.state()["calls"]
        assert sum(call[:2] == ["codesign", "--force"] for call in calls) == 1
        assert not any(call[:3] == ["gh", "release", "delete"] for call in calls)
        assert (
            json.loads(self.state()["releases"]["river-pilot/latest"]["body"])["build_id"]
            == BUILD_ID
        )

    def test_retry_partial_draft_reuses_archive(self):
        self.run_script("scripts/release.sh", expected=1, FAIL_SIGNATURE_UPLOAD="1")
        archive = self.asset_bytes("River-Pilot.app.tar.gz")
        assert self.state()["releases"][TAG]["draft"]
        assert "river-pilot/latest" not in self.state()["releases"]
        self.run_script("scripts/release.sh", APP="")
        assert self.asset_bytes("River-Pilot.app.tar.gz") == archive
        assert not self.state()["releases"][TAG]["draft"]

    def test_windows_signing_refuses_unsigned_files_fresh_or_left_in_a_draft(self):
        self.add_windows_desktop()
        fresh = self.run_script("scripts/release.sh", expected=1, WINDOWS_SIGNING="true")
        # A retry that built no Windows files finds the first attempt's in the draft.
        self.env.pop("WINDOWS_ASSETS")
        retry = self.run_script("scripts/release.sh", expected=1, WINDOWS_SIGNING="true")
        for result in (fresh, retry):
            for name in ("-setup.exe", ".msi", ".zip", ".tar.gz: River Pilot/river-pilot.exe"):
                assert f"River-Pilot-windows-x86_64{name}" in result.stderr
        assert self.state()["releases"][TAG]["draft"]
        assert "river-pilot/latest" not in self.state()["releases"]

    def test_windows_signing_refuses_to_promote_an_unsigned_public_release(self):
        self.seed_channel()
        channel = self.state()["releases"]["river-pilot/latest"]["body"]
        self.add_windows_desktop()
        self.run_script("scripts/release.sh", expected=1, FAIL_PROMOTION="1")
        assert not self.state()["releases"][TAG]["draft"]
        # Even when the retry brings a signed build: the public files stay as they are.
        self.add_windows_desktop(signed=True)
        refused = self.run_script("scripts/release.sh", expected=1, WINDOWS_SIGNING="true")
        assert "switch Windows signing off first" in refused.stderr
        assert self.state()["releases"]["river-pilot/latest"]["body"] == channel
        # Switched off, a rollback to such a build goes through.
        self.run_script("scripts/release.sh")
        promoted = json.loads(self.state()["releases"]["river-pilot/latest"]["body"])
        assert promoted["build_id"] == BUILD_ID

    def test_windows_signing_publishes_signed_files(self):
        self.add_windows_desktop(signed=True)
        self.run_script("scripts/release.sh", WINDOWS_SIGNING="true")
        assert not self.state()["releases"][TAG]["draft"]
        assert "windows-x86_64" in json.loads(self.asset_bytes("latest.json"))["platforms"]

    def test_publish_can_deliberately_promote_an_older_commit(self):
        self.seed_channel("991231-ffffffff")
        self.run_script("scripts/release.sh")
        assert (
            json.loads(self.state()["releases"]["river-pilot/latest"]["body"])["build_id"]
            == BUILD_ID
        )

    def test_retry_refuses_another_commit(self):
        self.run_script("scripts/release.sh")
        archive = self.asset_bytes("River-Pilot.app.tar.gz")
        state = self.state()
        state["releases"][TAG]["target_commitish"] = "b" * 40
        self.save(state)
        self.run_script("scripts/release.sh", expected=1)
        assert self.asset_bytes("River-Pilot.app.tar.gz") == archive

    def test_release_api_failure_does_not_create_or_change_releases(self):
        self.seed_channel()
        releases = self.state()["releases"]
        self.run_script("scripts/release.sh", expected=1, FAIL_API="1")
        assert self.state()["releases"] == releases

    def test_published_release_with_missing_asset_is_not_rewritten(self):
        self.run_script("scripts/release.sh")
        state = self.state()
        state["releases"][TAG]["assets"] = [
            asset
            for asset in state["releases"][TAG]["assets"]
            if asset["name"] != "latest.json"
        ]
        self.save(state)
        self.run_script("scripts/release.sh", expected=1)
        assert self.state()["releases"] == state["releases"]

    def test_publication_carries_signed_linux_assets_in_the_manifest(self):
        self.run_script("scripts/release.sh")
        release = self.state()["releases"][TAG]
        names = {asset["name"] for asset in release["assets"]}
        for name in (
            "river-pilot-daemon-linux-aarch64.tar.gz",
            "river-pilot-daemon-linux-x86_64.tar.gz",
            "river-pilot-installer-linux-aarch64",
            "river-pilot-installer-linux-x86_64",
            "SHA256SUMS",
        ):
            assert {name, f"{name}.sig"} <= names, name
        manifest = json.loads(self.asset_bytes("latest.json"))
        for arch in ("aarch64", "x86_64"):
            archive_name = f"river-pilot-daemon-linux-{arch}.tar.gz"
            daemon = next(
                asset
                for asset in release["assets"]
                if asset["name"] == archive_name
            )
            assert manifest["platforms"][f"linux-{arch}"] == {
                "url": daemon["url"],
                "signature": self.asset_bytes(f"{archive_name}.sig")
                .decode()
                .rstrip("\n"),
            }
            assert self.asset_bytes(archive_name) == (
                self.linux_assets / archive_name
            ).read_bytes()

    def test_publication_writes_signed_sha256sums_covering_every_release_artifact(self):
        self.add_linux_desktop("x86_64")
        gh_env = self.root / "github-env"
        gh_env.write_text("")
        self.run_script("scripts/release.sh", GITHUB_ENV=str(gh_env))
        env_lines = dict(
            line.split("=", 1) for line in gh_env.read_text().splitlines() if "=" in line
        )
        checksums_path = Path(env_lines["RELEASE_CHECKSUMS"])
        assert checksums_path.is_file()
        published_checksums = self.asset_bytes("SHA256SUMS").decode()
        assert checksums_path.read_text() == published_checksums
        lines = published_checksums.splitlines()
        assert lines == sorted(lines, key=lambda line: line.split("  ", 1)[1])
        checksum_map = dict(line.split("  ", 1)[::-1] for line in lines)
        assert set(checksum_map) == {
            "River-Pilot-linux-desktop-x86_64.tar.gz",
            "River-Pilot-macOS.zip",
            "River-Pilot.app.tar.gz",
            "River-Pilot.dmg",
            "river-pilot-daemon-linux-aarch64.tar.gz",
            "river-pilot-daemon-linux-x86_64.tar.gz",
            "river-pilot-installer-linux-aarch64",
            "river-pilot-installer-linux-x86_64",
            "latest.json",
        }
        for name, digest in checksum_map.items():
            assert digest == hashlib.sha256(self.asset_bytes(name)).hexdigest(), name

    def test_retry_of_draft_with_existing_dmg_preserves_dmg_digest_in_sha256sums(self):
        self.run_script("scripts/release.sh")
        state = self.state()
        release = state["releases"][TAG]
        release["draft"] = True
        dmg_asset = next(a for a in release["assets"] if a["name"] == "River-Pilot.dmg")
        original_dmg = b"already uploaded disk image bytes"
        (self.root / f"asset-{dmg_asset['id']}").write_bytes(original_dmg)
        release["assets"] = [
            a
            for a in release["assets"]
            if a["name"] not in ("River-Pilot-macOS.zip", "SHA256SUMS", "SHA256SUMS.sig")
        ]
        state["calls"] = []
        self.save(state)
        self.run_script("scripts/release.sh", APP="")
        assert not any(call[0] == "hdiutil" for call in self.state()["calls"])
        assert self.asset_bytes("River-Pilot.dmg") == original_dmg
        checksum_map = dict(
            line.split("  ", 1)[::-1]
            for line in self.asset_bytes("SHA256SUMS").decode().splitlines()
        )
        assert checksum_map["River-Pilot.dmg"] == hashlib.sha256(original_dmg).hexdigest()

    def test_retry_of_published_release_rejects_tampered_or_unsigned_sha256sums(self):
        self.run_script("scripts/release.sh")
        # Tampering with River-Pilot.dmg after SHA256SUMS was published fails closed.
        state = self.state()
        dmg_asset = next(
            a for a in state["releases"][TAG]["assets"] if a["name"] == "River-Pilot.dmg"
        )
        (self.root / f"asset-{dmg_asset['id']}").write_bytes(b"tampered dmg")
        self.run_script(
            "scripts/release.sh", expected=1, APP="", TAURI_SIGNING_PRIVATE_KEY=""
        )
        # Missing SHA256SUMS.sig on a published release with SHA256SUMS fails closed.
        self.save({"calls": [], "releases": {}, "next_asset": 0})
        self.run_script("scripts/release.sh")
        state = self.state()
        state["releases"][TAG]["assets"] = [
            a for a in state["releases"][TAG]["assets"] if a["name"] != "SHA256SUMS.sig"
        ]
        self.save(state)
        result = self.run_script(
            "scripts/release.sh", expected=1, APP="", TAURI_SIGNING_PRIVATE_KEY=""
        )
        assert "missing SHA256SUMS.sig" in result.stderr

    def test_superseded_promotion_still_exports_checksums_for_published_release(self):
        self.seed_channel(tag="river-pilot/main")
        gh_env = self.root / "github-env-superseded"
        gh_env.write_text("")
        self.publish_main(
            GITHUB_ENV=str(gh_env),
            MOCK_NEWER_PUBLICATION="main",
            MOCK_COMPARISONS=json.dumps({"d" * 40: "behind"}),
        )
        env_lines = dict(
            line.split("=", 1) for line in gh_env.read_text().splitlines() if "=" in line
        )
        assert env_lines.get("RELEASE_SKIPPED") == "true"
        assert Path(env_lines["RELEASE_CHECKSUMS"]).is_file()
        assert not self.state()["releases"][f"river-pilot/main-{BUILD_ID}"]["draft"]

    def add_linux_desktop(self, arch):
        bundle = self.root / f"desktop-{arch}" / "River Pilot"
        if bundle.exists():
            shutil.rmtree(bundle)
        bundle.mkdir(parents=True)
        (bundle / "bundle.json").write_text(
            json.dumps({"CFBundleIdentifier": "ai.river.pilot", "RiverPilotBuildID": BUILD_ID})
        )
        installer = bundle / "river-pilot-installer"
        installer.write_text(
            '#!/bin/sh\n'
            'if [ "$1" = supports ] && [ "${2:-}" = direct-https ]; then exit 0; fi\n'
            'printf "%s\\n" "$@" > "$HOME/desktop-installer-args"\n'
            '[ -f "$5/bundle.json" ]\n'
        )
        installer.chmod(0o755)
        with tarfile.open(
            self.linux_assets / f"River-Pilot-linux-desktop-{arch}.tar.gz", "w:gz"
        ) as archive:
            archive.add(bundle, arcname="River Pilot")

    def add_windows_desktop(self, *, signed=False):
        program = windows_program(signed=signed)
        installer_signature = "\x05DigitalSignature".encode("utf-16-le") if signed else b""
        windows_assets = self.root / "windows"
        if windows_assets.exists():
            shutil.rmtree(windows_assets)
        windows_assets.mkdir(parents=True)
        bundle = self.root / "desktop-windows" / "River Pilot"
        if bundle.exists():
            shutil.rmtree(bundle)
        bundle.mkdir(parents=True)
        (bundle / "river-pilot.exe").write_bytes(program)
        with tarfile.open(
            windows_assets / "River-Pilot-windows-x86_64.tar.gz", "w:gz"
        ) as archive:
            archive.add(bundle, arcname="River Pilot")
        (windows_assets / "River-Pilot-windows-x86_64-setup.exe").write_bytes(program)
        (windows_assets / "River-Pilot-windows-x86_64.msi").write_bytes(
            b"windows asset msi" + installer_signature
        )
        with zipfile.ZipFile(windows_assets / "River-Pilot-windows-x86_64.zip", "w") as archive:
            archive.writestr("River Pilot/river-pilot.exe", program)
        self.env["WINDOWS_ASSETS"] = str(windows_assets)

    def add_all_desktops(self):
        self.add_linux_desktop("x86_64")
        self.add_linux_desktop("aarch64")
        self.add_windows_desktop()

    def test_linux_desktops_publish_and_install_from_the_manifest(self):
        self.add_linux_desktop("x86_64")
        self.run_script("scripts/release.sh")
        manifest = json.loads(self.asset_bytes("latest.json"))
        desktops = {
            key for key in manifest["platforms"] if key.startswith("linux-desktop-")
        }
        assert desktops == {"linux-desktop-x86_64"}, "only the built architecture"
        assert manifest["platforms"]["linux-desktop-x86_64"]["signature"] == (
            self.asset_bytes("River-Pilot-linux-desktop-x86_64.tar.gz.sig").decode().rstrip("\n")
        )
        self.run_script(
            "install.sh", MOCK_KERNEL="Linux", MOCK_ARCH="x86_64", DISPLAY=":0"
        )
        args = (self.home / "desktop-installer-args").read_text().split("\n")
        assert args[:4] == ["install", "--channel", "release", "--bundle"]
        assert args[4].startswith(str(self.home / ".local" / "lib" / "river-pilot" / ".install."))
        assert list((self.home / ".local" / "lib" / "river-pilot").glob(".install.*")) == []

    def test_a_linux_desktop_without_a_build_for_its_architecture_is_refused(self):
        self.add_linux_desktop("x86_64")
        self.run_script("scripts/release.sh")
        result = self.run_script(
            "install.sh", expected=1, MOCK_KERNEL="Linux", MOCK_ARCH="aarch64", DISPLAY=":0"
        )
        assert "no linux-desktop-aarch64 build" in result.stderr
        assert not (self.home / "desktop-installer-args").exists()

    def desktop_platforms(self):
        manifest = json.loads(self.asset_bytes("latest.json"))
        return {key for key in manifest["platforms"] if key.startswith("linux-desktop-")}

    def test_a_retry_keeps_a_linux_desktop_whose_build_this_run_lacks(self):
        self.seed_channel()
        self.add_linux_desktop("x86_64")
        self.run_script("scripts/release.sh", expected=1, FAIL_PROMOTION="1")
        bundle = self.asset_bytes("River-Pilot-linux-desktop-x86_64.tar.gz")
        (self.linux_assets / "River-Pilot-linux-desktop-x86_64.tar.gz").unlink()
        self.run_script("scripts/release.sh", APP="", TAURI_SIGNING_PRIVATE_KEY="")
        assert self.desktop_platforms() == {"linux-desktop-x86_64"}
        assert self.asset_bytes("River-Pilot-linux-desktop-x86_64.tar.gz") == bundle

    def test_a_retry_adds_no_linux_desktop_to_a_published_manifest(self):
        self.seed_channel()
        self.run_script("scripts/release.sh", expected=1, FAIL_PROMOTION="1")
        self.add_linux_desktop("aarch64")
        self.run_script("scripts/release.sh", APP="", TAURI_SIGNING_PRIVATE_KEY="")
        assert self.desktop_platforms() == set()
        names = {asset["name"] for asset in self.state()["releases"][TAG]["assets"]}
        assert "River-Pilot-linux-desktop-aarch64.tar.gz" not in names

    def add_linux_packages(self, arch, *, deb=True, rpm=True):
        if deb:
            (self.linux_assets / f"River-Pilot-linux-{arch}.deb").write_bytes(
                f"deb package {arch}".encode()
            )
        if rpm:
            (self.linux_assets / f"River-Pilot-linux-{arch}.rpm").write_bytes(
                f"rpm package {arch}".encode()
            )

    def test_linux_deb_and_rpm_packages_are_signed_checksummed_and_published(self):
        for arch in ("x86_64", "aarch64"):
            self.add_linux_desktop(arch)
            self.add_linux_packages(arch)
        self.run_script("scripts/release.sh")
        names = {asset["name"] for asset in self.state()["releases"][TAG]["assets"]}
        expected_pkgs = {
            "River-Pilot-linux-x86_64.deb",
            "River-Pilot-linux-x86_64.rpm",
            "River-Pilot-linux-aarch64.deb",
            "River-Pilot-linux-aarch64.rpm",
        }
        for pkg in expected_pkgs:
            assert pkg in names, f"missing {pkg}"
            assert f"{pkg}.sig" in names, f"missing {pkg}.sig"
        manifest = json.loads(self.asset_bytes("latest.json"))
        for key in manifest["platforms"]:
            assert not key.endswith((".deb", ".rpm")), f"packages do not belong in latest.json: {key}"
        checksums = self.asset_bytes("SHA256SUMS").decode().splitlines()
        checksum_map = dict(line.split("  ", 1)[::-1] for line in checksums)
        for pkg in expected_pkgs:
            assert pkg in checksum_map, f"missing {pkg} in SHA256SUMS"
            assert checksum_map[pkg] == hashlib.sha256(self.asset_bytes(pkg)).hexdigest()

    def test_release_rejects_partial_linux_deb_rpm_packages(self):
        # .deb without .rpm
        self.add_linux_desktop("x86_64")
        self.add_linux_packages("x86_64", deb=True, rpm=False)
        res = self.run_script("scripts/release.sh", expected=1, mode="validate")
        assert "Incomplete Linux packages for x86_64" in res.stderr
        assert not any(call[0] == "gh" for call in self.state()["calls"])

        # .rpm without .deb
        (self.linux_assets / "River-Pilot-linux-x86_64.deb").unlink()
        self.add_linux_packages("x86_64", deb=False, rpm=True)
        res = self.run_script("scripts/release.sh", expected=1, mode="validate")
        assert "Incomplete Linux packages for x86_64" in res.stderr

        # packages without companion desktop tarball
        (self.linux_assets / "River-Pilot-linux-desktop-x86_64.tar.gz").unlink()
        self.add_linux_packages("x86_64", deb=True, rpm=True)
        res = self.run_script("scripts/release.sh", expected=1, mode="validate")
        assert "require River-Pilot-linux-desktop-x86_64.tar.gz" in res.stderr

    def test_a_retry_recovers_and_verifies_linux_deb_and_rpm_packages(self):
        self.seed_channel()
        self.add_linux_desktop("x86_64")
        self.add_linux_packages("x86_64")
        self.run_script("scripts/release.sh", expected=1, FAIL_PROMOTION="1")
        deb_bytes = self.asset_bytes("River-Pilot-linux-x86_64.deb")
        rpm_bytes = self.asset_bytes("River-Pilot-linux-x86_64.rpm")
        for name in (
            "River-Pilot-linux-desktop-x86_64.tar.gz",
            "River-Pilot-linux-x86_64.deb",
            "River-Pilot-linux-x86_64.rpm",
        ):
            (self.linux_assets / name).unlink()
        self.run_script("scripts/release.sh", APP="", TAURI_SIGNING_PRIVATE_KEY="")
        assert self.asset_bytes("River-Pilot-linux-x86_64.deb") == deb_bytes
        assert self.asset_bytes("River-Pilot-linux-x86_64.rpm") == rpm_bytes

    def test_linux_bundles_package_both_channels_versions(self):
        script = SCRIPTS / "linux-bundle.sh"
        for binary in ("river-pilot", "river-pilot-installer"):
            (self.root / binary).write_text("#!/bin/sh\n")
        notices = self.root / "THIRD-PARTY-NOTICES.txt"
        notices.write_text("PART 1. RUST CRATES\n")
        for version, ok in (
            (VERSION, True),
            (VERSION + ".main", True),
            (VERSION + ".release", False),
            ("0.0.0-dev", False),
        ):
            out = self.root / "bundle.tar.gz"
            result = subprocess.run(
                [
                    "bash", str(script), "--river-pilot", str(self.root / "river-pilot"),
                    "--installer", str(self.root / "river-pilot-installer"),
                    "--version", version, "--notices", str(notices), "--out", str(out),
                ],
                cwd=self.root, env={**self.env, "PATH": os.environ["PATH"]},
                capture_output=True, text=True, check=False,
            )
            assert (result.returncode == 0) == ok, (version, result.stderr)
            if ok:
                with tarfile.open(out) as archive:
                    info = json.load(archive.extractfile("River Pilot/bundle.json"))
                    carried = archive.extractfile("River Pilot/THIRD-PARTY-NOTICES.txt").read()
                assert info["RiverPilotBuildID"] == BUILD_ID
                assert info["RiverPilotBuildTimestamp"] == str(BUILD_TIMESTAMP)
                assert info["RiverPilotVersion"] == version
                assert info["RiverPilotCapabilities"] == [
                    "bg_verify_sweep",
                    "migration_recovery",
                    "river_pilot_events",
                ]
                assert carried == notices.read_bytes()

    def test_linux_bundles_require_the_notices(self):
        script = SCRIPTS / "linux-bundle.sh"
        for binary in ("river-pilot", "river-pilot-installer"):
            (self.root / binary).write_text("#!/bin/sh\n")
        empty = self.root / "empty.txt"
        empty.write_text("")
        for notices in ([], ["--notices", str(empty)], ["--notices", str(self.root / "missing.txt")]):
            result = subprocess.run(
                [
                    "bash", str(script), "--river-pilot", str(self.root / "river-pilot"),
                    "--installer", str(self.root / "river-pilot-installer"),
                    "--version", VERSION, *notices, "--out", str(self.root / "bundle.tar.gz"),
                ],
                cwd=self.root, env={**self.env, "PATH": os.environ["PATH"]},
                capture_output=True, text=True, check=False,
            )
            assert result.returncode != 0, notices
            assert "notices" in result.stderr, result.stderr
            assert not (self.root / "bundle.tar.gz").exists()

    def test_release_rejects_an_install_script_with_another_updater_key(self):
        install = self.script_root / "install.sh"
        install.write_text(
            install.read_text().replace(
                "updater_key=fixture-key", "updater_key=other-key"
            )
        )
        result = self.run_script("scripts/release.sh", expected=1, mode="validate")
        assert "does not embed the updater public key" in result.stderr
        assert not any(call[0] == "gh" for call in self.state()["calls"])

    def test_release_rejects_install_ps1_with_another_updater_key(self):
        install_ps1 = self.script_root / "install.ps1"
        install_ps1.write_text(
            install_ps1.read_text().replace(
                '$updater_key = "fixture-key"', '$updater_key = "other-key"'
            )
        )
        result = self.run_script("scripts/release.sh", expected=1, mode="validate")
        assert "install.ps1 does not embed the updater public key" in result.stderr
        assert not any(call[0] == "gh" for call in self.state()["calls"])

    def promotions(self):
        return sum(
            1
            for call in self.state()["calls"]
            if call[:3] == ["gh", "api", "--method"] and "PATCH" in call
        )

    def install_linux(self, expected=0, arch="aarch64", **env):
        return self.run_script(
            "install.sh",
            expected=expected,
            MOCK_KERNEL="Linux",
            MOCK_ARCH=arch,
            **env,
        )

    def test_linux_install_verifies_then_runs_the_daemon_installer(self):
        self.run_script("scripts/release.sh")
        for arch in ("aarch64", "x86_64"):
            with self.subTest(arch=arch):
                state = self.state()
                state["calls"] = []
                self.save(state)
                config = self.home / ".config" / "river-pilot" / "config.toml"
                config.unlink(missing_ok=True)
                self.install_linux(arch=arch)
                installer = self.home / ".local" / "bin" / "river-pilot-installer"
                assert installer.read_bytes() == self.asset_bytes(
                    f"river-pilot-installer-linux-{arch}"
                )
                assert (self.home / "linux-installer-args").read_text() == (
                    "install --daemon --channel release\n"
                )
                assert (self.app / "previous").read_text() == "existing app"
                calls = self.state()["calls"]
                assert not any(call[0] == "gh" for call in calls), (
                    f"public install must not invoke gh: {calls}"
                )
                curl_urls = [call[-1] for call in calls if call[0] == "curl"]
                assert curl_urls == [
                    f"https://api.github.com/repos/{REPO}/releases/tags/river-pilot/latest",
                    f"https://github.com/{REPO}/releases/download/{TAG}/river-pilot-installer-linux-{arch}",
                    f"https://github.com/{REPO}/releases/download/{TAG}/river-pilot-installer-linux-{arch}.sig",
                ], curl_urls
                assert config.read_text() == "[remoteControl]\nenabled = true\n"
                config.write_text("[remoteControl]\nenabled = false\n")
                self.install_linux(arch=arch)
                assert config.read_text() == "[remoteControl]\nenabled = false\n"

    def test_linux_install_follows_the_channel_pointer(self):
        self.publish_main()
        state = self.state()
        state["calls"] = []
        self.save(state)
        self.install_linux(RIVER_PILOT_CHANNEL="main")
        assert (self.home / "linux-installer-args").read_text() == (
            "install --daemon --channel main\n"
        )
        assert not any(call[0] == "gh" for call in self.state()["calls"])
        curl_urls = [call[-1] for call in self.state()["calls"] if call[0] == "curl"]
        assert any(
            f"/releases/download/river-pilot/main-{BUILD_ID}/river-pilot-installer-linux-" in url
            for url in curl_urls
        ), curl_urls

    def test_linux_install_rejects_a_tampered_installer(self):
        self.run_script("scripts/release.sh")
        for arch in ("aarch64", "x86_64"):
            with self.subTest(arch=arch):
                (self.home / ".local" / "bin" / "river-pilot-installer").unlink(missing_ok=True)
                (self.home / "linux-installer-args").unlink(missing_ok=True)
                release = self.state()["releases"][TAG]
                asset = next(
                    asset
                    for asset in release["assets"]
                    if asset["name"] == f"river-pilot-installer-linux-{arch}"
                )
                (self.root / f"asset-{asset['id']}").write_text(
                    "#!/bin/sh\ntouch \"$HOME/linux-installer-args\"\n"
                )
                result = self.install_linux(expected=1, arch=arch)
                assert "does not carry a valid River Pilot updater signature" in result.stderr
                assert not (self.home / ".local" / "bin" / "river-pilot-installer").exists()
                assert not (self.home / "linux-installer-args").exists()

    def test_linux_install_fails_when_the_channel_has_no_pointer(self):
        self.run_script("scripts/release.sh")
        result = self.install_linux(expected=1, RIVER_PILOT_CHANNEL="main")
        assert "Cannot read the river-pilot/main release" in result.stderr
        assert not (self.home / ".local" / "bin" / "river-pilot-installer").exists()

    @unittest.skipIf(
        shutil.which("minisign", path="/usr/bin:/bin"),
        "a system minisign is on /usr/bin:/bin, which the test keeps on PATH",
    )
    def test_linux_install_requires_minisign(self):
        self.run_script("scripts/release.sh")
        (self.bin / "minisign").unlink()
        result = self.install_linux(expected=1, PATH=f"{self.bin}:/usr/bin:/bin")
        assert "sudo apt-get install -y minisign" in result.stderr
        assert not (self.home / ".local" / "bin" / "river-pilot-installer").exists()

    def test_install_rejects_other_platforms(self):
        result = self.run_script(
            "install.sh", expected=1, MOCK_KERNEL="Linux", MOCK_ARCH="armv7l"
        )
        assert "Linux armv7l" in result.stderr
        assert {call[0] for call in self.state()["calls"]} == {"uname"}

    def test_install_verifies_then_replaces(self):
        self.run_script("scripts/release.sh")
        self.run_script("install.sh")
        assert (self.app / "Contents" / "MacOS" / "river-pilot").is_file()
        assert not (self.app / "previous").exists()
        assert (self.home / ".local" / "bin" / "river-pilot").is_file()
        assert list(self.applications.glob(".river-pilot-install.*")) == []
        # The running check looks for this app's own executable only.
        pattern = re.sub(
            r"([\[\]\\.*^$+?(){}|])",
            r"\\\1",
            f"{self.app}/Contents/MacOS/river-pilot",
        )
        checks = [call for call in self.state()["calls"] if call[0] == "pgrep"]
        assert checks and all(
            call == ["pgrep", "-f", f"^{pattern}( |$)"] for call in checks
        ), checks

    def other_app(self, path):
        """Another app beside River Pilot: a bundle under another identifier."""
        (path / "Contents" / "MacOS").mkdir(parents=True)
        (path / "Contents" / "MacOS" / "river-pilot").write_text("other app")
        (path / "Contents" / "Info.plist").write_bytes(
            plistlib.dumps({"CFBundleIdentifier": "org.example.other"})
        )

    def test_install_never_replaces_another_app_at_the_install_path(self):
        self.run_script("scripts/release.sh")
        shutil.rmtree(self.app)
        self.other_app(self.app)
        result = self.run_script("install.sh", expected=1)
        assert "is another app (org.example.other)" in result.stderr
        assert (self.app / "Contents" / "MacOS" / "river-pilot").read_text() == "other app"
        assert list(self.applications.glob(".river-pilot-install.*")) == []

    def test_install_leaves_another_apps_launcher_alone(self):
        self.run_script("scripts/release.sh")
        other = self.root / "Other" / "River Pilot.app"
        self.other_app(other)
        launcher = self.home / ".local" / "bin" / "river-pilot"
        launcher.parent.mkdir(parents=True)
        # As install.sh quotes it, and as the installer does.
        for quote in ('"', "'"):
            with self.subTest(quote=quote):
                theirs = (
                    "#!/bin/sh\nset -eu\n"
                    f'case "${{1:-}}" in daemon|move) exec {quote}{other}/Contents/MacOS/river-pilot{quote} "$@";; esac\n'
                )
                launcher.write_text(theirs)
                result = self.run_script("install.sh")
                assert launcher.read_text() == theirs
                assert (
                    f"Left {launcher} as it is: it opens {other}, not {self.app}."
                    in result.stdout
                )
                assert (self.app / "Contents" / "MacOS" / "river-pilot").is_file()
                assert list((self.home / ".local" / "bin").glob(".river-pilot.*")) == []

    def test_install_replaces_its_own_launcher_and_no_other(self):
        self.run_script("scripts/release.sh")
        self.run_script("install.sh")
        launcher = self.home / ".local" / "bin" / "river-pilot"
        ours = launcher.read_text()
        assert f'exec "{self.app}/Contents/MacOS/river-pilot"' in ours
        launcher.write_text(ours.replace("startup log", "old startup log"))
        self.run_script("install.sh")
        assert launcher.read_text() == ours, "this app's own launcher is kept current"
        # A launcher whose app this script cannot tell stays.
        for theirs in (
            "#!/bin/sh\nexec /src/target/debug/river-pilot \"$@\"\n",
            '#!/bin/sh\nexec "/Applications/Other.app/Contents/MacOS/river-pilot" "$@"\n',
        ):
            with self.subTest(theirs=theirs):
                launcher.write_text(theirs)
                result = self.run_script("install.sh")
                assert launcher.read_text() == theirs
                assert f"Left {launcher} as it is" in result.stdout

    def sign_mock_bytes(self, data, key="fixture-key"):
        payload = json.dumps(
            {
                "public_key": key,
                "digest": hashlib.sha256(data).hexdigest(),
            }
        )
        return base64.b64encode(payload.encode()).decode()

    def replace_macos_archive(self, archive_path, *, resign=True, key="fixture-key"):
        assets = self.state()["releases"][TAG]["assets"]
        archive_asset = next(asset for asset in assets if asset["name"] == "River-Pilot.app.tar.gz")
        target = self.root / f"asset-{archive_asset['id']}"
        shutil.copyfile(archive_path, target)
        if resign:
            manifest_asset = next(asset for asset in assets if asset["name"] == "latest.json")
            manifest_path = self.root / f"asset-{manifest_asset['id']}"
            manifest = json.loads(manifest_path.read_text())
            manifest["platforms"]["darwin-aarch64"]["signature"] = self.sign_mock_bytes(
                target.read_bytes(), key=key
            )
            manifest_path.write_text(json.dumps(manifest))

    def install_tar_spy(self):
        """Wraps real tar to record invocations (and tmp directory mode) in tar-calls.log."""
        real_tar = shutil.which("tar")
        assert real_tar, "tar is required on PATH"
        log = self.root / "tar-calls.log"
        spy_bin = self.root / "spy-bin"
        spy_bin.mkdir(exist_ok=True)
        spy = spy_bin / "tar"
        spy.write_text(
            f"#!{sys.executable}\n"
            "import json, os, stat, subprocess, sys\n"
            f"log = {str(log)!r}\n"
            "args = sys.argv[1:]\n"
            "parent_mode = None\n"
            "if '-C' in args:\n"
            "    stage = args[args.index('-C') + 1]\n"
            "    tmp_dir = os.path.dirname(stage)\n"
            "    parent_mode = stat.S_IMODE(os.stat(tmp_dir).st_mode)\n"
            "with open(log, 'a') as fh:\n"
            "    fh.write(json.dumps({'args': args, 'tmp_mode': parent_mode}) + '\\n')\n"
            f"sys.exit(subprocess.call([{real_tar!r}, *args]))\n"
        )
        spy.chmod(0o755)
        return spy_bin, log

    def test_install_without_a_bundled_installer_replaces_directly(self):
        self.run_script("scripts/release.sh")
        with tarfile.open(self.root / "legacy.tar.gz", "w:gz") as archive:
            legacy = self.root / "legacy" / "River Pilot.app"
            shutil.copytree(self.built, legacy)
            (legacy / "Contents" / "MacOS" / "river-pilot-installer").unlink()
            archive.add(legacy, arcname="River Pilot.app")
        self.replace_macos_archive(self.root / "legacy.tar.gz", resign=True)
        self.run_script("install.sh")
        assert (self.app / "Contents" / "MacOS" / "river-pilot").is_file()
        assert not (self.app / "Contents" / "MacOS" / "river-pilot-installer").exists()
        assert not (self.app / "previous").exists()
        assert list(self.applications.glob(".river-pilot-install.*")) == []

    def test_installer_can_bootstrap_main_without_a_release_channel(self):
        self.run_script(
            "scripts/release.sh",
            APP=str(self.built_main.relative_to(self.root)),
            RIVER_PILOT_CHANNEL="main",
            RIVER_PILOT_VERSION=VERSION + ".main",
            GITHUB_EVENT_NAME="push",
        )
        assert "river-pilot/latest" not in self.state()["releases"]
        self.run_script("install.sh", piped=True, RIVER_PILOT_CHANNEL="main")
        assert (self.app / "Contents" / "MacOS" / "river-pilot").is_file()
        assert not (self.app / "previous").exists()

    def test_installer_rejects_unknown_channel_before_changing_app(self):
        self.run_script("install.sh", expected=1, RIVER_PILOT_CHANNEL="unknown")
        assert self.state()["calls"] == []
        assert (self.app / "previous").read_text() == "existing app"

    def test_piped_installer_keeps_script_stdin_out_of_commands(self):
        self.run_script("scripts/release.sh")
        self.run_script("install.sh", piped=True, MOCK_READ_STDIN="1")
        assert (self.app / "Contents" / "MacOS" / "river-pilot").is_file()
        assert not (self.app / "previous").exists()
        assert (self.home / ".local" / "bin" / "river-pilot").is_file()

    def test_install_validation_failures_preserve_previous_app(self):
        self.run_script("scripts/release.sh")
        for env in (
            {"MOCK_ARCH": "x86_64"},
            {"MOCK_OS": "13.6"},
            {"MOCK_APP_ARCH": "x86_64"},
            {"FAIL_ASSET_DOWNLOAD": "1"},
            {"FAIL_CODESIGN": "1"},
            {"MOCK_APP_TEAM": "OTHER12345"},
            {"MOCK_APP_TEAM": ""},
            {"FAIL_NOTARIZATION": "1"},
            {"FAIL_SPCTL": "1"},
            {"MOCK_RUNNING": "yes"},
            {"MOCK_RUNNING": "late"},
            {"FAIL_INSTALL": "1"},
        ):
            with self.subTest(env=env):
                state = self.state()
                state["calls"] = []
                self.save(state)
                self.run_script("install.sh", expected=1, **env)
                assert (self.app / "previous").read_text() == "existing app"
                assert list(self.applications.glob(".river-pilot-install.*")) == []

    def test_install_checks_the_signing_team_against_its_pin(self):
        self.run_script("scripts/release.sh")
        state = self.state()
        state["calls"] = []
        self.save(state)
        result = self.run_script("install.sh", expected=1, MOCK_APP_TEAM="OTHER12345")
        assert "signed by another Apple team (OTHER12345)" in result.stderr
        assert not any(
            call[0] == "codesign" and "--verify" in call
            for call in self.state()["calls"]
        )
        result = self.run_script("install.sh", expected=1, MOCK_APP_TEAM="")
        assert "not signed by an Apple Developer ID team" in result.stderr
        self.run_script("install.sh")
        requirement = next(
            call[call.index("--test-requirement") + 1]
            for call in self.state()["calls"]
            if call[0] == "codesign" and "--test-requirement" in call
        )
        assert f'certificate leaf[subject.OU] = "{TEAM}"' in requirement

    def test_install_refuses_without_release_identities(self):
        install = self.script_root / "install.sh"
        install.write_text(
            install.read_text().replace(
                "updater_key=fixture-key", "updater_key=UPDATER_PUBLIC_KEY_PLACEHOLDER"
            )
        )
        result = self.run_script("install.sh", expected=1)
        assert "no release identities yet" in result.stderr
        assert self.state()["calls"] == []
        assert (self.app / "previous").read_text() == "existing app"

    def test_release_rejects_an_install_script_pinning_another_team(self):
        install = self.script_root / "install.sh"
        other = hashlib.sha256(b"OTHER12345").hexdigest()
        install.write_text(
            install.read_text().replace(f"team_sha256={TEAM_SHA256}", f"team_sha256={other}")
        )
        result = self.run_script("scripts/release.sh", expected=1, mode="validate")
        assert "does not pin the Apple signing team" in result.stderr
        assert not any(call[0] == "gh" for call in self.state()["calls"])

    def test_committed_install_script_pins_a_team_hash(self):
        source = (SCRIPTS.parent / "install.sh").read_text()
        pins = [line for line in source.splitlines() if line.startswith("team_sha256=")]
        assert len(pins) == 1, pins
        value = pins[0].removeprefix("team_sha256=")
        assert value == "APPLE_TEAM_ID_SHA256_PLACEHOLDER" or (
            len(value) == 64 and all(c in "0123456789abcdef" for c in value)
        ), value

    def test_install_rejects_mismatched_app_build_id(self):
        self.write_plist("260928-cccccccc")
        state = self.state()
        state["releases"][TAG] = {"assets": [{"name": "River-Pilot.app.tar.gz", "id": 1}]}
        self.save(state)
        with tarfile.open(self.root / "asset-1", "w:gz") as archive:
            archive.add(self.built, arcname="River Pilot.app")
        self.seed_channel()
        state = self.state()
        state["releases"]["river-pilot/latest"]["body"] = json.dumps(
            {
                "build_id": BUILD_ID,
                "manifest_url": f"https://api.github.com/repos/{REPO}/releases/assets/2",
            }
        )
        self.save(state)
        (self.root / "asset-2").write_text(
            json.dumps(
                {
                    "build_id": BUILD_ID,
                    "platforms": {
                        "darwin-aarch64": {
                            "url": f"https://api.github.com/repos/{REPO}/releases/assets/1",
                            "signature": self.sign_mock_bytes(
                                (self.root / "asset-1").read_bytes()
                            ),
                        }
                    },
                }
            )
        )
        result = self.run_script("install.sh", expected=1)
        assert "Downloaded app build ID does not match" in result.stderr
        assert (self.app / "previous").is_file()

    def test_install_rejects_malformed_public_build_id(self):
        for build_id in ("0.1.42", BUILD_ID + "\nextra", "260929-not-a-sha"):
            with self.subTest(build_id=build_id):
                self.seed_channel(build_id)
                result = self.run_script("install.sh", expected=1)
                assert "Invalid build ID" in result.stderr
                assert (self.app / "previous").is_file()

    def test_install_rejects_asset_url_outside_repository(self):
        self.seed_channel()
        state = self.state()
        state["releases"]["river-pilot/latest"]["body"] = json.dumps(
            {"build_id": BUILD_ID, "manifest_url": "https://attacker.invalid/manifest"}
        )
        state["calls"] = []
        self.save(state)
        self.run_script("install.sh", expected=1, GH_TOKEN="")
        assert (self.app / "previous").is_file()
        assert not any(call[0] == "gh" for call in self.state()["calls"])
        curl_urls = [call[-1] for call in self.state()["calls"] if call[0] == "curl"]
        assert all("attacker.invalid" not in url for url in curl_urls), curl_urls
        assert not any("latest.json" in url for url in curl_urls), curl_urls

    def test_macos_install_verifies_minisign_before_extraction(self):
        self.run_script("scripts/release.sh")
        tampered = self.root / "tampered.tar.gz"
        with tarfile.open(tampered, "w:gz") as archive:
            archive.add(self.built, arcname="River Pilot.app")
            extra = tarfile.TarInfo("River Pilot.app/tampered")
            extra.size = 4
            archive.addfile(extra, io.BytesIO(b"evil"))
        self.replace_macos_archive(tampered, resign=False)
        spy_bin, tar_log = self.install_tar_spy()
        state = self.state()
        state["calls"] = []
        self.save(state)
        result = self.run_script(
            "install.sh",
            expected=1,
            PATH=f"{spy_bin}:{self.env['PATH']}",
        )
        assert "does not carry a valid River Pilot updater signature" in result.stderr
        assert not tar_log.exists(), "tar must never run before signature verification"
        calls = self.state()["calls"]
        assert any(call[0] == "minisign" for call in calls), calls
        assert not any(
            call[:3] == ["gh", "attestation", "verify"] for call in calls
        ), "bad minisign signature must not fall back to attestation"
        assert not any(call[0] == "codesign" for call in calls)
        assert (self.app / "previous").read_text() == "existing app"
        assert list(self.applications.glob(".river-pilot-install.*")) == []

    def path_without_minisign(self, extra_bins=()):
        """A PATH containing our mocks and real system tools, excluding minisign."""
        filtered = self.root / "sys-no-minisign"
        filtered.mkdir(exist_ok=True)
        for directory in ("/usr/bin", "/bin"):
            dir_path = Path(directory)
            if not dir_path.is_dir():
                continue
            for entry in dir_path.iterdir():
                if entry.name == "minisign":
                    continue
                target = filtered / entry.name
                if not target.exists() and not target.is_symlink():
                    target.symlink_to(entry)
        parts = [str(p) for p in extra_bins] + [str(self.bin), str(filtered)]
        return ":".join(parts)

    def test_macos_install_uses_gh_attestation_when_minisign_is_absent(self):
        self.run_script("scripts/release.sh")
        (self.bin / "minisign").unlink()
        spy_bin, tar_log = self.install_tar_spy()
        path_without_minisign = self.path_without_minisign(extra_bins=(spy_bin,))

        # When gh attestation verify fails, installation fails before tar runs.
        state = self.state()
        state["calls"] = []
        self.save(state)
        result = self.run_script(
            "install.sh",
            expected=1,
            PATH=path_without_minisign,
            FAIL_ATTESTATION="1",
        )
        assert "Cannot verify River Pilot" in result.stderr
        assert not tar_log.exists(), "tar must never run when attestation fails"
        assert any(
            call[:3] == ["gh", "attestation", "verify"]
            and "--repo" in call
            and "--signer-workflow" in call
            and f"{REPO}/.github/workflows/river-pilot.yml" in call
            for call in self.state()["calls"]
        )
        assert (self.app / "previous").read_text() == "existing app"

        # Tampered archive fails attestation digest check before tar runs.
        tampered = self.root / "tampered-attest.tar.gz"
        with tarfile.open(tampered, "w:gz") as archive:
            archive.add(self.built, arcname="River Pilot.app")
            extra = tarfile.TarInfo("River Pilot.app/tampered")
            extra.size = 4
            archive.addfile(extra, io.BytesIO(b"evil"))
        original = self.asset_bytes("River-Pilot.app.tar.gz")
        self.replace_macos_archive(tampered, resign=False)
        result = self.run_script(
            "install.sh", expected=1, PATH=path_without_minisign
        )
        assert "Cannot verify River Pilot" in result.stderr
        assert not tar_log.exists()

        # Restoring the attested archive succeeds via gh attestation verify.
        restored = self.root / "restored.tar.gz"
        restored.write_bytes(original)
        self.replace_macos_archive(restored, resign=False)
        state = self.state()
        state["calls"] = []
        self.save(state)
        self.run_script("install.sh", PATH=path_without_minisign)
        assert any(
            call[:3] == ["gh", "attestation", "verify"]
            and "--signer-workflow" in call
            and f"{REPO}/.github/workflows/river-pilot.yml" in call
            for call in self.state()["calls"]
        )
        assert (self.app / "Contents" / "MacOS" / "river-pilot").is_file()

    def test_macos_install_rejects_missing_or_empty_manifest_signature(self):
        self.run_script("scripts/release.sh")
        spy_bin, tar_log = self.install_tar_spy()
        assets = self.state()["releases"][TAG]["assets"]
        manifest_asset = next(a for a in assets if a["name"] == "latest.json")
        manifest_path = self.root / f"asset-{manifest_asset['id']}"
        for sig_value in (None, ""):
            with self.subTest(sig_value=sig_value):
                manifest = json.loads(manifest_path.read_text())
                if sig_value is None:
                    manifest["platforms"]["darwin-aarch64"].pop("signature", None)
                else:
                    manifest["platforms"]["darwin-aarch64"]["signature"] = sig_value
                manifest_path.write_text(json.dumps(manifest))
                result = self.run_script(
                    "install.sh",
                    expected=1,
                    PATH=f"{spy_bin}:{self.env['PATH']}",
                )
                assert "signature" in result.stderr.lower(), result.stderr
                assert not tar_log.exists()
                assert (self.app / "previous").read_text() == "existing app"

    def test_macos_install_rejects_malicious_archive_entries_before_extraction(self):
        self.run_script("scripts/release.sh")
        spy_bin, tar_log = self.install_tar_spy()

        def make_archive(name, entries):
            path = self.root / f"malicious-{name}.tar.gz"
            with tarfile.open(path, "w:gz") as archive:
                for info, body in entries:
                    if body is not None:
                        info.size = len(body)
                        archive.addfile(info, io.BytesIO(body))
                    else:
                        archive.addfile(info)
            return path

        def base_app_entries():
            entries = []
            app_dir = tarfile.TarInfo("River Pilot.app")
            app_dir.type = tarfile.DIRTYPE
            app_dir.mode = 0o755
            entries.append((app_dir, None))
            return entries

        def file_entry(path, body=b"x"):
            info = tarfile.TarInfo(path)
            info.mode = 0o644
            return (info, body)

        def symlink_entry(path, target):
            info = tarfile.TarInfo(path)
            info.type = tarfile.SYMTYPE
            info.linkname = target
            return (info, None)

        def hardlink_entry(path, target):
            info = tarfile.TarInfo(path)
            info.type = tarfile.LNKTYPE
            info.linkname = target
            return (info, None)

        fifo = tarfile.TarInfo("River Pilot.app/Contents/pipe")
        fifo.type = tarfile.FIFOTYPE

        cases = {
            "absolute_path": base_app_entries() + [file_entry("/etc/passwd")],
            "dotdot_traversal": base_app_entries()
            + [file_entry("River Pilot.app/../escape")],
            "outside_app": base_app_entries() + [file_entry("Other.app/evil")],
            "absolute_symlink": base_app_entries()
            + [symlink_entry("River Pilot.app/Contents/link", "/etc/passwd")],
            "escaping_symlink": base_app_entries()
            + [symlink_entry("River Pilot.app/Contents/link", "../../outside")],
            "symlink_chain_escape": base_app_entries()
            + [
                symlink_entry("River Pilot.app/a/b/up", "../.."),
                symlink_entry("River Pilot.app/a/b/up/esc", ".."),
            ],
            "mixed_case_symlink_chain": base_app_entries()
            + [
                symlink_entry("River Pilot.app/a/b/s1", "../.."),
                symlink_entry("River Pilot.app/a/b/S1/escape", ".."),
            ],
            "mixed_case_symlink_conflict": base_app_entries()
            + [
                symlink_entry("River Pilot.app/Contents/dir", ".."),
                file_entry("River Pilot.app/Contents/Dir/file"),
            ],
            "absolute_hardlink": base_app_entries()
            + [hardlink_entry("River Pilot.app/Contents/hl", "/etc/passwd")],
            "escaping_hardlink": base_app_entries()
            + [hardlink_entry("River Pilot.app/Contents/hl", "../outside")],
            "prefixed_absolute_hardlink": base_app_entries()
            + [hardlink_entry("River Pilot.app/Contents/hl", "/River Pilot.app/Contents/a")],
            "fifo_entry": base_app_entries() + [(fifo, None)],
            "top_level_app_symlink": [symlink_entry("River Pilot.app", "/Applications")],
            "appledouble_symlink": base_app_entries()
            + [symlink_entry("._River Pilot.app", "/etc/passwd")],
        }
        for name, entries in cases.items():
            with self.subTest(case=name):
                tar_log.unlink(missing_ok=True)
                archive = make_archive(name, entries)
                # Sign the malicious archive so we specifically test pre-extract
                # archive inspection rather than signature rejection.
                self.replace_macos_archive(archive, resign=True)
                result = self.run_script(
                    "install.sh",
                    expected=1,
                    PATH=f"{spy_bin}:{self.env['PATH']}",
                )
                assert "unsafe archive entry" in result.stderr, result.stderr
                invocations = [
                    json.loads(line)["args"]
                    for line in tar_log.read_text().splitlines()
                ]
                assert not any(
                    any("x" in arg and arg.startswith("-") and not arg.startswith("--") for arg in args)
                    for args in invocations
                ), f"tar extracted malicious archive {name}: {invocations}"
                assert (self.app / "previous").read_text() == "existing app"

    def test_macos_install_accepts_internal_symlinks_appledouble_and_locks_tmp_mode(self):
        self.run_script("scripts/release.sh")
        archive_path = self.root / "valid-extras.tar.gz"
        with tarfile.open(archive_path, "w:gz") as archive:
            ad = tarfile.TarInfo("./._River Pilot.app")
            ad_bytes = b"appledouble"
            ad.size = len(ad_bytes)
            ad.mode = 0o644
            archive.addfile(ad, io.BytesIO(ad_bytes))
            archive.add(self.built, arcname="River Pilot.app")
            # Internal relative symlink (as macOS frameworks use).
            fw = tarfile.TarInfo("River Pilot.app/Contents/Frameworks/Foo.framework/Versions/A/Foo")
            fw_bytes = b"framework"
            fw.size = len(fw_bytes)
            fw.mode = 0o4755
            archive.addfile(fw, io.BytesIO(fw_bytes))
            link = tarfile.TarInfo("River Pilot.app/Contents/Frameworks/Foo.framework/Versions/Current")
            link.type = tarfile.SYMTYPE
            link.linkname = "A"
            archive.addfile(link)
        self.replace_macos_archive(archive_path, resign=True)
        spy_bin, tar_log = self.install_tar_spy()
        self.run_script("install.sh", PATH=f"{spy_bin}:{self.env['PATH']}")
        extract_calls = [
            json.loads(line)
            for line in tar_log.read_text().splitlines()
            if "--no-same-permissions" in json.loads(line)["args"]
        ]
        assert len(extract_calls) == 1, tar_log.read_text()
        assert extract_calls[0]["tmp_mode"] == 0o700, extract_calls
        installed_fw = (
            self.app / "Contents/Frameworks/Foo.framework/Versions/A/Foo"
        )
        assert installed_fw.is_file()
        assert stat.S_IMODE(installed_fw.stat().st_mode) & stat.S_ISUID == 0
        assert (
            self.app / "Contents/Frameworks/Foo.framework/Versions/Current"
        ).is_symlink()

    def path_without_tools(self, excluded, extra_bins=(), mock_excluded=()):
        """A PATH containing our mocks and real system tools, excluding `excluded`."""
        mock_skip = set(excluded) | set(mock_excluded)
        sys_skip = set(excluded)
        filtered_mock = self.root / f"mock-no-{'-'.join(sorted(mock_skip))}"
        filtered_mock.mkdir(exist_ok=True)
        for entry in self.bin.iterdir():
            if entry.name in mock_skip:
                continue
            target = filtered_mock / entry.name
            if not target.exists() and not target.is_symlink():
                target.symlink_to(entry)
        filtered_sys = self.root / f"sys-no-{'-'.join(sorted(sys_skip))}"
        filtered_sys.mkdir(exist_ok=True)
        for directory in ("/usr/bin", "/bin"):
            dir_path = Path(directory)
            if not dir_path.is_dir():
                continue
            for entry in dir_path.iterdir():
                if entry.name in sys_skip:
                    continue
                target = filtered_sys / entry.name
                if not target.exists() and not target.is_symlink():
                    target.symlink_to(entry)
        parts = [str(p) for p in extra_bins] + [str(filtered_mock), str(filtered_sys)]
        return ":".join(parts)

    def test_install_follows_rollback_when_releases_latest_is_unchanged(self):
        self.run_script("scripts/release.sh")
        # Simulate a DMG-less rollback where `.body` names BUILD_ID while
        # `/releases/latest` stayed on a newer withdrawn build.
        state = self.state()
        state["latest"] = "river-pilot/261099-deadbeef"
        state["calls"] = []
        self.save(state)
        clean_path = self.path_without_tools({"gh"})
        self.run_script("install.sh", PATH=clean_path, GH_TOKEN="")
        assert (self.app / "Contents" / "MacOS" / "river-pilot").is_file()
        assert not any(call[0] == "gh" for call in self.state()["calls"])

    def test_install_fails_closed_on_rate_limit_instead_of_serving_stale_latest(self):
        self.run_script("scripts/release.sh")
        # Even if `/releases/latest` points at a withdrawn build while the
        # authoritative pointer API is rate-limited, install.sh must fail
        # closed instead of substituting `/releases/latest`.
        state = self.state()
        state["latest"] = "river-pilot/261099-deadbeef"
        state["calls"] = []
        self.save(state)
        clean_path = self.path_without_tools({"gh"})
        result = self.run_script(
            "install.sh",
            expected=1,
            PATH=clean_path,
            GH_TOKEN="",
            MOCK_API_RATE_LIMIT="1",
        )
        assert "rate limit" in result.stderr.lower(), result.stderr
        assert (self.app / "previous").is_file()
        assert not any(
            call[0] == "curl" and call[-1].endswith("/releases/latest")
            for call in self.state()["calls"]
        )

    def test_desktop_installs_refuse_older_updater_without_gh_before_mutating_install(self):
        old_mac_installer = (
            "#!/bin/sh\n"
            "set -eu\n"
            "if [ \"$1\" = supports ]; then exit 1; fi\n"
            "[ -z \"${GH_TOKEN:-}\" ] && [ -z \"${GITHUB_TOKEN:-}\" ]\n"
            "[ \"$1\" = install ]"
            + FAKE_INSTALLER.split("[ \"$1\" = install ]", 1)[1]
        )
        installer = self.built / "Contents" / "MacOS" / "river-pilot-installer"
        installer.write_text(old_mac_installer)
        installer.chmod(0o755)
        self.add_linux_desktop("x86_64")
        linux_installer = self.root / "desktop-x86_64" / "River Pilot" / "river-pilot-installer"
        linux_installer.write_text(
            "#!/bin/sh\n"
            "set -eu\n"
            "if [ \"$1\" = supports ]; then exit 1; fi\n"
            "[ -z \"${GH_TOKEN:-}\" ] && [ -z \"${GITHUB_TOKEN:-}\" ]\n"
            "printf \"%s\\n\" \"$@\" > \"$HOME/desktop-installer-args\"\n"
            "[ -f \"$5/bundle.json\" ]\n"
        )
        linux_installer.chmod(0o755)
        with tarfile.open(
            self.linux_assets / "River-Pilot-linux-desktop-x86_64.tar.gz", "w:gz"
        ) as archive:
            archive.add(self.root / "desktop-x86_64" / "River Pilot", arcname="River Pilot")
        self.run_script("scripts/release.sh")

        clean_path = self.path_without_tools({"gh"})
        # macOS without `gh`: fails cleanly before touching $app or $bin.
        mac_res = self.run_script("install.sh", expected=1, PATH=clean_path, GH_TOKEN="")
        assert BUILD_ID in mac_res.stderr and "gh" in mac_res.stderr, mac_res.stderr
        assert (self.app / "previous").is_file()
        assert not (self.home / ".local" / "bin" / "river-pilot").exists()

        # Linux desktop without `gh`: fails cleanly before running the installer.
        linux_res = self.run_script(
            "install.sh",
            expected=1,
            MOCK_KERNEL="Linux",
            MOCK_ARCH="x86_64",
            DISPLAY=":0",
            PATH=clean_path,
            GH_TOKEN="",
        )
        assert BUILD_ID in linux_res.stderr and "gh" in linux_res.stderr, linux_res.stderr
        assert not (self.home / "desktop-installer-args").exists()

        # Installed but signed-out `gh` must ALSO be refused before mutating $app.
        signed_out_dir = self.root / "signed-out-gh"
        signed_out_dir.mkdir(exist_ok=True)
        signed_out_gh = signed_out_dir / "gh"
        signed_out_gh.write_text("#!/bin/sh\necho 'not logged in' >&2\nexit 4\n")
        signed_out_gh.chmod(0o755)
        signed_out_path = self.path_without_tools({"gh"}, extra_bins=(signed_out_dir,))
        mac_so = self.run_script("install.sh", expected=1, PATH=signed_out_path, GH_TOKEN="")
        assert BUILD_ID in mac_so.stderr and "gh" in mac_so.stderr, mac_so.stderr
        assert (self.app / "previous").is_file()

        # With authenticated `gh` installed, both legacy desktop bundles install
        # cleanly even when expired GH_TOKEN/GITHUB_TOKEN are exported in env.
        self.run_script("install.sh", GH_TOKEN="expired-tok", GITHUB_TOKEN="expired-tok")
        assert (self.app / "Contents" / "MacOS" / "river-pilot").is_file()
        self.run_script(
            "install.sh",
            MOCK_KERNEL="Linux",
            MOCK_ARCH="x86_64",
            DISPLAY=":0",
            GH_TOKEN="expired-tok",
            GITHUB_TOKEN="expired-tok",
        )
        assert (self.home / "desktop-installer-args").is_file()

    def test_linux_daemon_install_refuses_older_installer_without_gh_before_replacing_helper(self):
        # Publish a build carrying a pre-change installer that does not
        # advertise `supports direct-https` (still requires `gh`) and fails if
        # expired GH_TOKEN/GITHUB_TOKEN leak into its environment.
        old_installer = (
            "#!/bin/sh\n"
            "set -eu\n"
            "if [ \"$1\" = supports ]; then exit 1; fi\n"
            "[ -z \"${GH_TOKEN:-}\" ] && [ -z \"${GITHUB_TOKEN:-}\" ]\n"
            "printf '%s\\n' \"$*\" > \"$HOME/linux-installer-args\"\n"
        )
        (self.linux_assets / "river-pilot-installer-linux-x86_64").write_text(old_installer)
        self.run_script("scripts/release.sh")

        existing = self.home / ".local" / "bin" / "river-pilot-installer"
        existing.parent.mkdir(parents=True, exist_ok=True)
        existing.write_text("#!/bin/sh\necho previous-helper\n")
        existing.chmod(0o755)

        clean_path = self.path_without_tools({"gh"})
        result = self.run_script(
            "install.sh",
            expected=1,
            MOCK_KERNEL="Linux",
            MOCK_ARCH="x86_64",
            PATH=clean_path,
            GH_TOKEN="",
        )
        assert BUILD_ID in result.stderr and "gh" in result.stderr, result.stderr
        assert existing.read_text() == "#!/bin/sh\necho previous-helper\n", (
            "existing helper must not be overwritten before transport capability check"
        )
        assert [p.name for p in existing.parent.iterdir()] == ["river-pilot-installer"], (
            "staged temporary helper must be removed on capability-check failure"
        )
        assert not (self.home / "linux-installer-args").exists()

        # Installed but signed-out `gh` must ALSO be refused without overwriting
        # helper, even if a transient GITHUB_TOKEN is exported in the caller shell.
        signed_out_dir = self.root / "signed-out-gh-daemon"
        signed_out_dir.mkdir(exist_ok=True)
        signed_out_gh = signed_out_dir / "gh"
        signed_out_gh.write_text(
            "#!/bin/sh\n"
            "if [ -n \"${GH_TOKEN:-}${GITHUB_TOKEN:-}\" ]; then exit 0; fi\n"
            "echo 'gh: Bad credentials (HTTP 401)' >&2\n"
            "exit 1\n"
        )
        signed_out_gh.chmod(0o755)
        signed_out_path = self.path_without_tools({"gh"}, extra_bins=(signed_out_dir,))
        so_res = self.run_script(
            "install.sh",
            expected=1,
            MOCK_KERNEL="Linux",
            MOCK_ARCH="x86_64",
            PATH=signed_out_path,
            GH_TOKEN="",
            GITHUB_TOKEN="tok-transient",
        )
        assert BUILD_ID in so_res.stderr and "gh" in so_res.stderr, so_res.stderr
        assert existing.read_text() == "#!/bin/sh\necho previous-helper\n"
        assert [p.name for p in existing.parent.iterdir()] == ["river-pilot-installer"]

        # When authenticated `gh` IS installed, the older installer runs cleanly
        # with expired GH_TOKEN/GITHUB_TOKEN cleared to match the probed creds.
        self.install_linux(
            arch="x86_64",
            GH_TOKEN="expired-tok",
            GITHUB_TOKEN="expired-tok",
        )
        assert (self.home / "linux-installer-args").read_text() == (
            "install --daemon --channel release\n"
        )

    def test_linux_daemon_install_without_gh_jq_plutil_or_python3(self):
        self.run_script("scripts/release.sh")
        minimal_path = self.path_without_tools({"gh", "jq", "plutil", "python3", "python"})

        # 1. Public release with zero JSON CLI tools and zero `gh`.
        state = self.state()
        state["calls"] = []
        self.save(state)
        self.install_linux(arch="x86_64", PATH=minimal_path, GH_TOKEN="")
        assert (self.home / "linux-installer-args").read_text() == (
            "install --daemon --channel release\n"
        )
        assert not any(call[0] == "gh" for call in self.state()["calls"])

        # 2. Private repository with GITHUB_TOKEN and zero JSON CLI tools.
        (self.home / "linux-installer-args").unlink()
        self.install_linux(
            arch="x86_64",
            PATH=minimal_path,
            MOCK_PRIVATE_REPO="1",
            MOCK_TOKEN="tok-minimal",
            GH_TOKEN="",
            GITHUB_TOKEN="tok-minimal",
        )
        assert (self.home / "linux-installer-args").read_text() == (
            "install --daemon --channel release\n"
        )
        assert not any(call[0] == "gh" for call in self.state()["calls"])

        # 3. Linux host with an incompatible Swift-style `plutil` (no `-extract`)
        # and no `jq`/`python3`/`gh` must still succeed via awk/sed fallbacks.
        (self.home / "linux-installer-args").unlink()
        bad_plutil_dir = self.root / "bad-plutil"
        bad_plutil_dir.mkdir(exist_ok=True)
        bad_plutil = bad_plutil_dir / "plutil"
        bad_plutil.write_text("#!/bin/sh\necho 'unrecognized option -extract' >&2\nexit 1\n")
        bad_plutil.chmod(0o755)
        plutil_path = self.path_without_tools(
            {"gh", "jq", "plutil", "python3", "python"}, extra_bins=(bad_plutil_dir,)
        )
        self.install_linux(arch="x86_64", PATH=plutil_path, GH_TOKEN="")
        assert (self.home / "linux-installer-args").read_text() == (
            "install --daemon --channel release\n"
        )

    def test_install_succeeds_without_gh_binary_on_all_platforms(self):
        self.add_linux_desktop("x86_64")
        self.run_script("scripts/release.sh")
        clean_path = self.path_without_tools({"gh"})

        # macOS desktop
        state = self.state()
        state["calls"] = []
        self.save(state)
        self.run_script("install.sh", PATH=clean_path, GH_TOKEN="")
        assert (self.app / "Contents" / "MacOS" / "river-pilot").is_file()
        assert not any(call[0] == "gh" for call in self.state()["calls"])
        assert not any(
            call[0] == "curl" and "api.github.com/repos/" in call[-1] and "/assets/" in call[-1]
            for call in self.state()["calls"]
        ), self.state()["calls"]

        # Linux daemon (both arches)
        for arch in ("aarch64", "x86_64"):
            state = self.state()
            state["calls"] = []
            self.save(state)
            self.install_linux(arch=arch, PATH=clean_path, GH_TOKEN="")
            assert not any(call[0] == "gh" for call in self.state()["calls"])
            assert not any(
                call[0] == "curl"
                and "api.github.com/repos/" in call[-1]
                and "/assets/" in call[-1]
                for call in self.state()["calls"]
            ), self.state()["calls"]

        # Linux desktop
        state = self.state()
        state["calls"] = []
        self.save(state)
        self.run_script(
            "install.sh",
            MOCK_KERNEL="Linux",
            MOCK_ARCH="x86_64",
            DISPLAY=":0",
            PATH=clean_path,
            GH_TOKEN="",
        )
        assert (self.home / "desktop-installer-args").is_file()
        assert not any(call[0] == "gh" for call in self.state()["calls"])
        assert not any(
            call[0] == "curl" and "api.github.com/repos/" in call[-1] and "/assets/" in call[-1]
            for call in self.state()["calls"]
        ), self.state()["calls"]

    def test_install_private_repo_falls_back_to_github_token_without_gh(self):
        self.add_linux_desktop("x86_64")
        self.run_script("scripts/release.sh")
        clean_path = self.path_without_tools({"gh"})
        self.run_script(
            "install.sh",
            PATH=clean_path,
            MOCK_PRIVATE_REPO="1",
            MOCK_TOKEN="tok-private",
            GH_TOKEN="",
            GITHUB_TOKEN="tok-private",
        )
        assert (self.app / "Contents" / "MacOS" / "river-pilot").is_file()
        self.install_linux(
            arch="x86_64",
            PATH=clean_path,
            MOCK_PRIVATE_REPO="1",
            MOCK_TOKEN="tok-private",
            GH_TOKEN="",
            GITHUB_TOKEN="tok-private",
        )
        assert (self.home / "linux-installer-args").is_file()

    def test_install_private_repo_falls_back_to_gh_when_present(self):
        self.run_script("scripts/release.sh")
        state = self.state()
        state["calls"] = []
        self.save(state)
        self.run_script("install.sh", MOCK_PRIVATE_REPO="1", GH_TOKEN="")
        assert (self.app / "Contents" / "MacOS" / "river-pilot").is_file()
        assert any(call[0] == "gh" for call in self.state()["calls"])

    def test_macos_install_without_minisign_or_gh_fails_cleanly_before_extraction(self):
        self.run_script("scripts/release.sh")
        spy_bin, tar_log = self.install_tar_spy()
        clean_path = self.path_without_tools({"gh", "minisign"}, extra_bins=(spy_bin,))
        result = self.run_script("install.sh", expected=1, PATH=clean_path, GH_TOKEN="")
        assert "brew install minisign" in result.stderr, result.stderr
        assert "River-Pilot.dmg" in result.stderr, result.stderr
        assert "command not found" not in result.stderr, result.stderr
        assert not tar_log.exists(), "tar must never run before signature verification"

    def test_linux_daemon_install_with_real_curl_local_http_server_and_no_gh(self):
        import http.server
        import threading

        self.run_script("scripts/release.sh")
        releases = self.state()["releases"]
        root = self.root

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_HEAD(self):
                if self.path == f"/{REPO}/releases/latest":
                    self.send_response(302)
                    self.send_header("Location", f"http://127.0.0.1:{port}/{REPO}/releases/tag/{TAG}")
                    self.end_headers()
                    return
                self.send_response(404)
                self.end_headers()

            def do_GET(self):
                api_prefix = f"/api/repos/{REPO}/releases/tags/"
                if self.path.startswith(api_prefix):
                    tag = self.path[len(api_prefix) :]
                    rel = releases.get(tag)
                    if rel and not rel.get("draft"):
                        data = json.dumps(rel).encode()
                        self.send_response(200)
                        self.send_header("Content-Length", str(len(data)))
                        self.end_headers()
                        self.wfile.write(data)
                        return
                dl_prefix = f"/{REPO}/releases/download/"
                if self.path.startswith(dl_prefix):
                    tag, filename = self.path[len(dl_prefix) :].rsplit("/", 1)
                    rel = releases.get(tag)
                    if rel and not rel.get("draft"):
                        asset = next(
                            (a for a in rel["assets"] if a["name"] == filename), None
                        )
                        if asset:
                            data = (root / f"asset-{asset['id']}").read_bytes()
                            self.send_response(200)
                            self.send_header("Content-Length", str(len(data)))
                            self.end_headers()
                            self.wfile.write(data)
                            return
                self.send_response(404)
                self.end_headers()

            def log_message(self, format, *args):
                pass

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        port = server.server_address[1]
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(server.shutdown)
        self.addCleanup(server.server_close)

        # Patch only the scratch copy's base URL & curl protocol flags so REAL
        # system `/usr/bin/curl` talks to the local loopback server with ZERO
        # `gh` anywhere on PATH.
        scratch_install = self.script_root / "install-real-curl.sh"
        original = (self.script_root / "install.sh").read_text()
        scratch_install.write_text(
            original.replace("github_base=https://github.com", f"github_base=http://127.0.0.1:{port}")
            .replace("github_api_base=https://api.github.com", f"github_api_base=http://127.0.0.1:{port}/api")
            .replace("--proto '=https' --proto-redir '=https' --tlsv1.2", "--proto '=http'")
        )
        # Keep mocked uname/minisign/systemctl/mv, exclude mock curl (so real
        # system `/usr/bin/curl` runs) and exclude `gh` from both mock and system PATH.
        real_curl_path = self.path_without_tools({"gh"}, mock_excluded={"curl"})
        (self.home / ".local" / "bin" / "river-pilot-installer").unlink(missing_ok=True)
        (self.home / "linux-installer-args").unlink(missing_ok=True)
        self.run_script(
            "install-real-curl.sh",
            MOCK_KERNEL="Linux",
            MOCK_ARCH="x86_64",
            PATH=real_curl_path,
            GH_TOKEN="",
        )
        assert (self.home / ".local" / "bin" / "river-pilot-installer").is_file()
        assert (self.home / "linux-installer-args").read_text() == (
            "install --daemon --channel release\n"
        )

    def test_release_fetch_by_tag_bounded_draft_scan_and_retry_gh(self):
        # Seed 105 drafts (pages 1-2) and 250 published releases (pages 2-4)
        # alongside the published main channel pointer.
        self.seed_channel(tag="river-pilot/main")
        state = self.state()
        for i in range(105):
            state["releases"][f"old-draft-{i:04d}"] = {
                "id": 1000 + i,
                "target_commitish": "c" * 40,
                "draft": True,
                "prerelease": True,
                "body": "{}",
                "assets": [],
            }
        for i in range(250):
            state["releases"][f"old-pub-{i:04d}"] = {
                "id": 2000 + i,
                "target_commitish": "d" * 40,
                "draft": False,
                "prerelease": False,
                "body": "{}",
                "assets": [],
            }
        state["calls"] = []
        self.save(state)

        secret_token = "ghs_oss_secret_token_never_logged"
        failures = [
            {
                "match": "/releases/tags/river-pilot/main",
                "method": "GET",
                "status": 200,
                "body": '{"tag_name":',
                "message": "read tcp 10.0.0.1: connection reset by peer",
                "req_id": "OSS-200-RST:1234",
                "rl_rem": "4201",
            },
            {
                "match": "/releases",
                "method": "POST",
                "status": 403,
                "message": "Resource not accessible by integration",
                "body": '{"message":"Resource not accessible by integration"}',
                "req_id": "OSS-403:BEEF",
                "rl_rem": "4200",
            },
            {
                "match": "/releases",
                "method": "POST",
                "status": 201,
                "body": '{"id":',
                "message": "read tcp 10.0.0.1: connection reset by peer",
                "commit_before_fail": True,
                "req_id": "OSS-201-RST:FEED",
                "rl_rem": "4199",
            },
        ]
        res = self.publish_main(
            GH_TOKEN=secret_token,
            MOCK_GH_FAILURES=json.dumps(failures),
        )
        assert secret_token not in res.stderr and secret_token not in res.stdout
        assert "status=200" in res.stderr and "x-github-request-id=OSS-200-RST:1234" in res.stderr, res.stderr
        assert "status=403" in res.stderr and "x-github-request-id=OSS-403:BEEF" in res.stderr and "x-ratelimit-remaining=4200" in res.stderr, res.stderr
        assert "status=201" in res.stderr and "x-github-request-id=OSS-201-RST:FEED" in res.stderr and "x-ratelimit-remaining=4199" in res.stderr, res.stderr
        assert f"Found existing release for river-pilot/main-{BUILD_ID} after retryable POST failure" in res.stderr, res.stderr

        calls = self.state()["calls"]
        # Draft scan for absent tag never reached page 3+.
        list_pages = [
            next(a for a in c if a.startswith("repos/"))
            for c in calls
            if c[:2] == ["gh", "api"] and any("releases?per_page=100&page=" in a for a in c)
        ]
        assert list_pages, calls
        assert all(ep.endswith(("page=1", "page=2")) for ep in list_pages), list_pages
        # Published channel pointer lookup used /releases/tags/ directly.
        assert any(
            c[:2] == ["gh", "api"] and f"repos/{REPO}/releases/tags/river-pilot/main" in c
            for c in calls
        )
        # Re-check before attempt 3 reused the draft committed during attempt 2 (only 2 POSTs).
        post_calls = [
            c for c in calls
            if c[:2] == ["gh", "api"] and "POST" in c and f"repos/{REPO}/releases" in c
        ]
        assert len(post_calls) == 2, post_calls

    def test_release_retry_gh_never_retries_401_422_or_non_integration_403(self):
        secret_token = "ghs_oss_no_retry_secret"
        for status, msg, req_id in [
            (401, "Unauthorized", "OSS-401:1111"),
            (422, "Validation Failed", "OSS-422:2222"),
            (403, "Forbidden", "OSS-403:3333"),
        ]:
            with self.subTest(status=status, msg=msg):
                self.seed_channel(tag="river-pilot/main")
                state = self.state()
                state["releases"].pop(f"river-pilot/main-{BUILD_ID}", None)
                state["calls"] = []
                state.pop("gh_failures", None)
                self.save(state)
                res = self.publish_main(
                    expected=1,
                    GH_TOKEN=secret_token,
                    MOCK_GH_FAILURES=json.dumps(
                        [
                            {
                                "match": "/releases",
                                "method": "POST",
                                "status": status,
                                "message": msg,
                                "req_id": req_id,
                                "rl_rem": "4900",
                            }
                        ]
                    ),
                )
                post_calls = [
                    c for c in self.state()["calls"]
                    if c[:2] == ["gh", "api"] and "POST" in c and f"repos/{REPO}/releases" in c
                ]
                assert len(post_calls) == 1, post_calls
                assert f"status={status}" in res.stderr
                assert f"x-github-request-id={req_id}" in res.stderr
                assert "x-ratelimit-remaining=4900" in res.stderr
                assert secret_token not in res.stderr

    def test_release_cmd_retries_real_gh_http_formats_and_reconciles_partial_transfers(self):
        # 1. Fresh publish: exercise real `gh release` error formats (HTTP 403 integration,
        #    HTTP 502 with starter cleanup, connection reset after upload commit, HTTP 503 on
        #    edit, and HTTP 503 after channel release create commit).
        rel_failures = [
            {
                "subcmd": "upload",
                "match": "River-Pilot.app.tar.gz",
                "message": "HTTP 403: Resource not accessible by integration (https://uploads.github.com/repos/riverai-org/river-pilot/releases/1/assets)",
            },
            {
                "subcmd": "upload",
                "match": "River-Pilot.app.tar.gz.sig",
                "message": "HTTP 502: Bad Gateway (https://uploads.github.com/repos/riverai-org/river-pilot/releases/1/assets)",
                "starter_before_fail": True,
            },
            {
                "subcmd": "upload",
                "match": "latest.json",
                "message": "read tcp 10.0.0.1: connection reset by peer",
                "commit_before_fail": True,
            },
            {
                "subcmd": "edit",
                "match": f"river-pilot/main-{BUILD_ID}",
                "message": "HTTP 503 (https://api.github.com/repos/riverai-org/river-pilot/releases/1)",
            },
            {
                "subcmd": "create",
                "match": "river-pilot/main",
                "message": "HTTP 503: Service Unavailable (https://api.github.com/repos/riverai-org/river-pilot/releases)",
                "commit_before_fail": True,
            },
        ]
        res = self.publish_main(MOCK_GH_RELEASE_FAILURES=json.dumps(rel_failures))
        assert "status=403" in res.stderr, res.stderr
        assert "Cleaning incomplete starter asset River-Pilot.app.tar.gz.sig" in res.stderr, res.stderr
        assert "Upload of latest.json already committed" in res.stderr, res.stderr
        assert "status=503" in res.stderr, res.stderr

        # 2. Retry against the already-published release: fail the two-file
        #    `SHA256SUMS` + `SHA256SUMS.sig` download mid-transfer after writing
        #    the first file; retry must succeed cleanly without "already exists".
        state = self.state()
        state["releases"].pop("river-pilot/main", None)
        state["calls"] = []
        state.pop("gh_release_failures", None)
        self.save(state)
        dl_failures = [
            {
                "subcmd": "download",
                "match": "SHA256SUMS,SHA256SUMS.sig",
                "message": "HTTP 502: Bad Gateway (https://api.github.com/repos/riverai-org/river-pilot/releases/assets/99)",
                "partial_download_before_fail": True,
            }
        ]
        res2 = self.publish_main(MOCK_GH_RELEASE_FAILURES=json.dumps(dl_failures))
        assert "status=502" in res2.stderr, res2.stderr
        dl_calls = [
            c for c in self.state()["calls"]
            if c[:3] == ["gh", "release", "download"] and "SHA256SUMS" in c and "SHA256SUMS.sig" in c
        ]
        assert len(dl_calls) == 2, dl_calls

        # 3. Non-retryable HTTP 422 on `gh release upload` never retries (1 call only).
        state = self.state()
        state["releases"] = {}
        state["calls"] = []
        state.pop("gh_release_failures", None)
        self.save(state)
        res3 = self.publish_main(
            expected=1,
            MOCK_GH_RELEASE_FAILURES=json.dumps(
                [
                    {
                        "subcmd": "upload",
                        "match": "River-Pilot.app.tar.gz",
                        "message": "HTTP 422: Validation Failed (https://uploads.github.com/repos/riverai-org/river-pilot/releases/1/assets)",
                    }
                ]
            ),
        )
        assert "status=422" in res3.stderr, res3.stderr
        up_calls = [
            c for c in self.state()["calls"]
            if c[:3] == ["gh", "release", "upload"] and c[-1].endswith("River-Pilot.app.tar.gz")
        ]
        assert len(up_calls) == 1, up_calls

    def test_upload_resend_finding_its_own_asset_keeps_a_match_and_replaces_a_partial_draft_asset(
        self,
    ):
        # gh resends an upload after a 5xx or a dropped connection, so the resend
        # can get 422 "already exists" for the asset its first request committed.
        already_exists = (
            "HTTP 422: Validation Failed (https://uploads.github.com/repos/riverai-org/river-pilot/releases/1/assets)\n"
            "ReleaseAsset.name already exists"
        )
        res = self.publish_main(
            MOCK_GH_RELEASE_FAILURES=json.dumps(
                [
                    {
                        "subcmd": "upload",
                        "match": "/River-Pilot.app.tar.gz",
                        "message": already_exists,
                        "commit_before_fail": True,
                    },
                    {
                        "subcmd": "upload",
                        "match": "/latest.json",
                        "message": already_exists,
                        "commit_before_fail": True,
                        "partial_commit": True,
                    },
                ]
            )
        )
        assert "Upload of River-Pilot.app.tar.gz already committed" in res.stderr, res.stderr
        assert "Removing mismatched draft asset latest.json" in res.stderr, res.stderr
        state = self.state()
        tag = f"river-pilot/main-{BUILD_ID}"
        assert state["releases"][tag]["draft"] is False
        uploads = [
            Path(c[-1])
            for c in state["calls"]
            if c[:4] == ["gh", "release", "upload", tag]
        ]
        assert [p.name for p in uploads].count("River-Pilot.app.tar.gz") == 1, uploads
        latest_uploads = [p for p in uploads if p.name == "latest.json"]
        assert len(latest_uploads) == 2, uploads
        [asset] = [a for a in state["releases"][tag]["assets"] if a["name"] == "latest.json"]
        assert asset["digest"] == "sha256:" + hashlib.sha256(latest_uploads[-1].read_bytes()).hexdigest()

    def test_upload_reconcile_aborts_on_refresh_failure_and_isolates_binary_verify_and_delete_404(
        self,
    ):
        # 1. Regression for P1: if `refresh_release` fails all 3 attempts during upload
        #    reconciliation, publish MUST abort immediately without clobbering release.json
        #    or skipping DMG/ZIP packaging to publish an incomplete release.
        res = self.publish_main(
            expected=1,
            MOCK_GH_RELEASE_FAILURES=json.dumps(
                [
                    {
                        "subcmd": "upload",
                        "match": "River-Pilot.app.tar.gz",
                        "message": "HTTP 502: Bad Gateway (https://uploads.github.com/repos/riverai-org/river-pilot/releases/1/assets)",
                    }
                ]
            ),
            MOCK_GH_FAILURES=json.dumps(
                [
                    {
                        "match": "/releases/1",
                        "method": "GET",
                        "status": 502,
                        "message": "Bad Gateway",
                    }
                    for _ in range(3)
                ]
            ),
        )
        rel = self.state()["releases"][f"river-pilot/main-{BUILD_ID}"]
        assert rel["draft"] is True, "failed reconcile refresh must never publish incomplete release"
        assert "river-pilot/main" not in self.state()["releases"]
        assert "status=502" in res.stderr, res.stderr

        # 2. Regression for P2 + delete 404 + OSS 404 never-retry:
        #    - starter cleanup DELETE fails with 502 AFTER deleting on server -> retry gets 404
        #      and treats the asset as already deleted;
        #    - committed upload with omitted `.digest` triggers binary download verification;
        #      attempt 1 writes partial bytes before connection reset, attempt 2 succeeds into
        #      an isolated temp file so SHA-256 matches and committed upload is reused without
        #      re-uploading.
        state = self.state()
        state["releases"] = {}
        state["calls"] = []
        state.pop("gh_failures", None)
        state.pop("gh_release_failures", None)
        self.save(state)
        res2 = self.publish_main(
            MOCK_OMIT_ASSET_DIGEST="1",
            MOCK_GH_RELEASE_FAILURES=json.dumps(
                [
                    {
                        "subcmd": "upload",
                        "match": "River-Pilot.app.tar.gz.sig",
                        "message": "HTTP 502: Bad Gateway (https://uploads.github.com/repos/riverai-org/river-pilot/releases/1/assets)",
                        "starter_before_fail": True,
                    },
                    {
                        "subcmd": "upload",
                        "match": "latest.json",
                        "message": "read tcp 10.0.0.1: connection reset by peer",
                        "commit_before_fail": True,
                    },
                ]
            ),
            MOCK_GH_FAILURES=json.dumps(
                [
                    {
                        "match": "/releases/assets/",
                        "method": "DELETE",
                        "status": 502,
                        "message": "Bad Gateway",
                        "commit_before_fail": True,
                    },
                    {
                        "match": "/releases/assets/",
                        "method": "GET",
                        "status": None,
                        "message": "read tcp 10.0.0.1: connection reset by peer",
                        "commit_before_fail": True,
                    },
                ]
            ),
        )
        assert "Upload of latest.json already committed" in res2.stderr, res2.stderr
        # latest.json was verified via isolated binary retry and reused (only 1 upload call).
        latest_uploads = [
            c
            for c in self.state()["calls"]
            if c[:3] == ["gh", "release", "upload"] and c[-1].endswith("latest.json")
        ]
        assert len(latest_uploads) == 1, latest_uploads
        # Confirm HTTP 404 on /releases/tags/ was never retried (1 tag call for absent tag).
        tag_calls = [
            c
            for c in self.state()["calls"]
            if c[:2] == ["gh", "api"]
            and f"repos/{REPO}/releases/tags/river-pilot/main-{BUILD_ID}" in c
        ]
        assert len(tag_calls) == 1, tag_calls


if __name__ == "__main__":
    unittest.main()
