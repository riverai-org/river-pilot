#!/usr/bin/env python3
"""Tests for scripts/scan-secrets.sh and the allowlists in .gitleaks.toml.

Each test builds a repository holding the script and the configuration,
commits made-up secrets to it, and checks what the scan finds. The secrets
are put together at run time, so this file holds none for gitleaks to find.
They come from fixed seeds, so every run makes the same ones: gitleaks lets
some random values pass (too little entropy, or a stopword inside), and a
test that found nothing by chance would be flaky.

The tests need gitleaks on PATH, and skip without it. Naming it in
$GITLEAKS, as CI's Audit workflow does before it scans, makes a missing
gitleaks an error instead.
"""

import base64
import json
import os
import random
import shutil
import string
import subprocess
import tempfile
import unittest
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
GITLEAKS = shutil.which(os.environ.get("GITLEAKS", "gitleaks"))
if os.environ.get("GITLEAKS") and not GITLEAKS:
    raise SystemExit(f"No gitleaks at GITLEAKS={os.environ['GITLEAKS']}")
MISSING = "0" * 40

REDACT = "crates/core/src/redact.rs"
LAB_RECORDING = "apps/desktop/src/lab/fixtures/tidewatch.json"
UPDATER_KEY = "crates/installer/src/updater.pub"


def made_up(seed, length):
    """The same made-up letters and digits for `seed` on every run."""
    return "".join(random.Random(seed).choices(string.ascii_letters + string.digits, k=length))


def github_token():
    return "ghp" + "_" + made_up("github token", 36)


def jwt():
    def part(value):
        return base64.urlsafe_b64encode(json.dumps(value).encode()).decode().rstrip("=")

    header = part({"alg": "HS256", "typ": "JWT"})
    claims = part({"sub": made_up("jwt subject", 12), "name": made_up("jwt name", 8)})
    return f"{header}.{claims}.{made_up('jwt signature', 43)}"


def private_key():
    body = base64.b64encode(random.Random("private key").randbytes(120)).decode()
    return "-----BEGIN " + "PRIVATE KEY-----\n" + body + "\n-----END " + "PRIVATE KEY-----\n"


def minisign_public_key():
    return base64.b64encode(b"Ed" + random.Random("updater key").randbytes(40)).decode()


def made_up_uuid():
    return str(uuid.UUID(int=random.Random("lab item").getrandbits(128), version=4))


@unittest.skipUnless(GITLEAKS, "gitleaks is not on PATH")
class ScanSecretsTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.email", "test@example.com")
        self.git("config", "user.name", "Test")
        self.git("config", "commit.gpgsign", "false")
        (self.root / "scripts").mkdir()
        shutil.copy(ROOT / "scripts" / "scan-secrets.sh", self.root / "scripts")
        shutil.copy(ROOT / ".gitleaks.toml", self.root)
        self.write("README.md", "A repository to scan.\n")
        self.base = self.commit("base")

    def git(self, *args):
        return subprocess.run(
            ["git", *args], cwd=self.root, check=True, capture_output=True, text=True
        ).stdout.strip()

    def write(self, path, text):
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        with file.open("a") as handle:
            handle.write(text)

    def commit(self, message):
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message)
        return self.git("rev-parse", "HEAD")

    def scan(self, *args):
        result = subprocess.run(
            ["bash", "scripts/scan-secrets.sh", *args],
            cwd=self.root,
            capture_output=True,
            text=True,
            env={**os.environ, "GITLEAKS": GITLEAKS},
        )
        return result.returncode, result.stderr

    def assertScan(self, expected, *args):
        status, output = self.scan(*args)
        self.assertEqual(status, expected, output)

    def test_passes_commits_with_no_secret(self):
        self.write("src/main.rs", "fn main() {}\n")
        head = self.commit("code")
        self.assertScan(0, self.base, head)
        self.assertScan(0, head)

    def test_finds_a_secret_in_a_commit(self):
        self.write("src/config.rs", f'const TOKEN: &str = "{github_token()}";\n')
        head = self.commit("token")
        self.write("src/main.rs", "fn main() {}\n")
        later = self.commit("later")
        self.assertScan(1, self.base, later)
        self.assertScan(1, later)
        self.assertScan(0, head, later)

    def test_finds_a_secret_added_only_in_a_merge(self):
        self.git("checkout", "-q", "-b", "side")
        self.write("side.txt", "side\n")
        self.commit("side")
        self.git("checkout", "-q", "main")
        self.write("main.txt", "main\n")
        self.commit("main")
        self.git("merge", "-q", "--no-ff", "--no-commit", "side")
        self.write("src/config.rs", f'const TOKEN: &str = "{github_token()}";\n')
        merge = self.commit("merge side")
        self.assertEqual(len(self.git("rev-list", "--parents", "-1", merge).split()), 3)
        self.assertScan(1, self.base, merge)
        self.assertScan(1, merge)

    def test_fails_a_revision_the_clone_does_not_have(self):
        self.write("src/main.rs", "fn main() {}\n")
        head = self.commit("code")
        for args in ((self.base, MISSING), (MISSING, head), (MISSING,), ("no-such-branch",)):
            with self.subTest(args=args):
                status, output = self.scan(*args)
                self.assertEqual(status, 2, output)
                self.assertIn("no commit", output)
        self.assertEqual(self.scan()[0], 2)
        self.assertEqual(self.scan(self.base, head, head)[0], 2)

    def test_allows_each_fixture_only_for_its_rule_and_file(self):
        uuid_key = f'{{"key": "{made_up_uuid()}"}}\n'
        api_secret = made_up("api key", 32)
        api_key = f'{{"api_key": "{api_secret}"}}\n'
        cases = [
            (0, REDACT, f'"{jwt()}",\n'),
            (1, "crates/core/src/lib.rs", f'"{jwt()}",\n'),
            (1, REDACT, private_key()),
            (0, LAB_RECORDING, uuid_key),
            (1, LAB_RECORDING, api_key),
            (1, "apps/desktop/src/lab/fixtures/other.json", uuid_key),
            (0, UPDATER_KEY, api_key),
            (1, UPDATER_KEY, f'"{github_token()}"\n'),
            (0, "install.sh", f"updater_key={minisign_public_key()}\n"),
            (1, "install.sh", f"updater_key={minisign_public_key()}; release_key={api_secret}\n"),
            (1, "install.sh", f"updater_key={minisign_public_key()} # api_key={api_secret}\n"),
            (1, "install.sh", f"release_key={minisign_public_key()}\n"),
            (1, "scripts/release.sh", f"updater_key={minisign_public_key()}\n"),
            (0, "install.ps1", f'$updater_key = "{minisign_public_key()}"\n'),
            (
                1,
                "install.ps1",
                f'$updater_key = "{minisign_public_key()}"; $release_key = "{api_secret}"\n',
            ),
            (
                1,
                "install.ps1",
                f'$updater_key = "{minisign_public_key()}" # api_key={api_secret}\n',
            ),
            (1, "install.ps1", f'$release_key = "{minisign_public_key()}"\n'),
            (
                1,
                "scripts/build-windows-app.ps1",
                f'$updater_key = "{minisign_public_key()}"\n',
            ),
        ]
        for expected, path, text in cases:
            with self.subTest(path=path, text=text[:12]):
                self.write(path, text)
                head = self.commit("fixture")
                self.assertScan(expected, self.base, head)
                self.git("reset", "-q", "--hard", self.base)

    def test_a_fingerprint_allows_only_its_one_finding(self):
        self.write("tests/keys.rs", private_key())
        added = self.commit("key")
        self.assertScan(1, added)
        self.write(".gitleaksignore", f"\n{added}:tests/keys.rs:private-key:1\n")
        head = self.commit("allow it")
        self.assertScan(0, head)
        for path in ("tests/keys.rs", "tests/other.rs"):
            with self.subTest(path=path):
                self.write(path, private_key())
                again = self.commit("the key again")
                self.assertScan(1, again)
                self.git("reset", "-q", "--hard", head)


class GitleaksIgnoreTests(unittest.TestCase):
    def test_every_entry_is_one_whole_fingerprint(self):
        ignore_file = ROOT / ".gitleaksignore"
        if not ignore_file.exists():
            return
        lines = ignore_file.read_text().splitlines()
        entries = [line for line in lines if line.strip() and not line.startswith("#")]
        for entry in entries:
            with self.subTest(entry=entry):
                self.assertRegex(entry, r"^[0-9a-f]{40}:[^:*]+:[a-z0-9-]+:[0-9]+$")


if __name__ == "__main__":
    unittest.main()
