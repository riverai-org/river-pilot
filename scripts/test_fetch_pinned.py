#!/usr/bin/env python3
"""Tests for scripts/fetch-pinned.sh, and the macOS check's use of it.

Each test serves the download from a file:// URL in a throwaway folder, so
a URL that names no file stands for the network being down.
"""

import hashlib
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "fetch-pinned.sh"
WORKFLOW = ROOT / ".github" / "workflows" / "river-pilot.yml"
ZIG_TOOLS = ROOT / ".github" / "actions" / "zig-tools" / "action.yml"

CONTENT = b"the pinned archive\n"
SHA256 = hashlib.sha256(CONTENT).hexdigest()


class FetchPinnedTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.upstream = self.root / "upstream" / "tool.tar.xz"
        self.upstream.parent.mkdir()
        self.upstream.write_bytes(CONTENT)
        self.url = self.upstream.as_uri()
        self.down = (self.root / "upstream" / "missing.tar.xz").as_uri()
        self.file = self.root / "cache" / "tool.tar.xz"

    def fetch(self, file=None, sha256=SHA256, url=None):
        return subprocess.run(
            [str(SCRIPT), str(file or self.file), sha256, url or self.url],
            capture_output=True,
            text=True,
        )

    def leftovers(self):
        return sorted(path.name for path in self.file.parent.iterdir()) if self.file.parent.exists() else []

    def test_a_miss_downloads_and_checks_it(self):
        result = self.fetch()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("downloaded; its SHA-256 matches", result.stdout)
        self.assertEqual(self.file.read_bytes(), CONTENT)
        self.assertEqual(self.leftovers(), ["tool.tar.xz"])

    def test_a_hit_downloads_nothing(self):
        self.file.parent.mkdir()
        self.file.write_bytes(CONTENT)
        # The network is down: a download would fail the run.
        result = self.fetch(url=self.down)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("kept; its SHA-256 matches", result.stdout)
        self.assertEqual(self.file.read_bytes(), CONTENT)

    def test_a_cached_file_that_does_not_match_is_downloaded_again(self):
        self.file.parent.mkdir()
        self.file.write_bytes(b"a corrupted or tampered cache\n")
        result = self.fetch()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("does not match; downloading it again", result.stdout)
        self.assertEqual(self.file.read_bytes(), CONTENT)

    def test_a_cached_file_that_does_not_match_is_not_used_when_the_network_is_down(self):
        self.file.parent.mkdir()
        self.file.write_bytes(b"a corrupted or tampered cache\n")
        result = self.fetch(url=self.down)
        self.assertEqual(result.returncode, 1)
        self.assertIn("could not download", result.stderr)
        self.assertEqual(self.leftovers(), [])

    def test_a_download_that_does_not_match_fails_and_leaves_nothing(self):
        self.upstream.write_bytes(b"something else published under the same name\n")
        result = self.fetch()
        self.assertEqual(result.returncode, 1)
        self.assertIn(f"does not have the SHA-256 {SHA256}", result.stderr)
        self.assertEqual(self.leftovers(), [])

    def test_a_failed_download_fails_and_leaves_nothing(self):
        result = self.fetch(url=self.down)
        self.assertEqual(result.returncode, 1)
        self.assertIn("could not download", result.stderr)
        self.assertEqual(self.leftovers(), [])

    def test_a_folder_in_its_place_is_not_taken_for_the_file(self):
        self.file.mkdir(parents=True)
        result = self.fetch()
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue(self.file.is_dir())

    def test_bad_arguments_fail(self):
        for args in ((), ("only-a-file",), (str(self.file), SHA256), (str(self.file), SHA256, self.url, "extra")):
            with self.subTest(args=args):
                result = subprocess.run([str(SCRIPT), *args], capture_output=True, text=True)
                self.assertEqual(result.returncode, 64)
                self.assertIn("usage:", result.stderr)
        for sha256 in ("", "abc", SHA256.upper(), SHA256 + "0", SHA256[:-1] + "g"):
            with self.subTest(sha256=sha256):
                result = self.fetch(sha256=sha256)
                self.assertEqual(result.returncode, 64)
                self.assertFalse(self.file.exists())


class MacosCheckTests(unittest.TestCase):
    """The macOS check takes Zig and cargo-zigbuild from the cache, checked,
    and downloads them only on a miss: through the zig-tools action, which
    the check and the job that keeps its cache warm both use."""

    def setUp(self):
        self.action = ZIG_TOOLS.read_text()
        text = WORKFLOW.read_text()
        self.jobs = {}
        for job, after in (("macos-check", "cargo-cache-linux"), ("cargo-cache-macos-check", "release-mode")):
            start = text.index(f"\n  {job}:\n")
            self.jobs[job] = text[start : text.index(f"\n  {after}:\n", start)]

    def test_the_jobs_take_them_from_the_action_under_the_pins(self):
        for job, text in self.jobs.items():
            with self.subTest(job=job):
                self.assertIn("uses: ./.github/actions/zig-tools", text)
                for pin in ("ZIG_VERSION", "ZIG_SHA256", "CARGO_ZIGBUILD_VERSION", "CARGO_ZIGBUILD_SHA256"):
                    self.assertEqual(len(re.findall(rf"(?m)^      {pin}: \S+$", text)), 1, pin)
                self.assertNotRegex(text, r"\b(curl|wget)\b")
        pins = [re.findall(r"(?m)^      (\w+): (\S+)$", text) for text in self.jobs.values()]
        self.assertEqual(pins[0], pins[1])

    def test_it_restores_them_under_a_key_of_every_pin(self):
        self.assertIn("uses: actions/cache/restore@55cc8345863c7cc4c66a329aec7e433d2d1c52a9 # v6.1.0", self.action)
        self.assertIn(
            "key: zig-tools-${{ env.ZIG_VERSION }}-${{ env.ZIG_SHA256 }}-${{ env.CARGO_ZIGBUILD_VERSION }}-${{ env.CARGO_ZIGBUILD_SHA256 }}",
            self.action,
        )

    def test_it_checks_each_through_the_script_and_downloads_nothing_itself(self):
        self.assertIn('fetch="$GITHUB_WORKSPACE/scripts/fetch-pinned.sh"', self.action)
        self.assertEqual(self.action.count('"$fetch" "$cache/'), 2)
        self.assertIn('"$ZIG_SHA256"', self.action)
        self.assertIn('"$CARGO_ZIGBUILD_SHA256"', self.action)
        self.assertNotRegex(self.action, r"\b(curl|wget)\b")

    def test_it_saves_them_on_a_miss_before_clippy(self):
        for job, text in self.jobs.items():
            with self.subTest(job=job):
                self.assertLess(text.index("uses: ./.github/actions/zig-tools"), text.index("scripts/check-macos.sh"))
        self.assertIn("uses: actions/cache/save@55cc8345863c7cc4c66a329aec7e433d2d1c52a9 # v6.1.0", self.action)
        self.assertIn("if: ${{ env.CACHE_SAVE == 'true' && steps.zig-tools.outputs.cache-hit != 'true' }}", self.action)
        self.assertIn("key: ${{ steps.zig-tools.outputs.cache-primary-key }}", self.action)
        paths = re.findall(r"(?m)^\s+path: (\S+)$", self.action)
        self.assertEqual(paths, ["~/.cache/river-pilot-zig-tools", "~/.cache/river-pilot-zig-tools"])
        self.assertIn('cache="$HOME/.cache/river-pilot-zig-tools"', self.action)

    def test_the_script_tests_run_in_ci(self):
        self.assertIn("python3 scripts/test_fetch_pinned.py", WORKFLOW.read_text())


if __name__ == "__main__":
    unittest.main()
