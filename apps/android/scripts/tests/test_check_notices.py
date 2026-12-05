"""check-notices.sh against APKs that do and do not carry the notices."""

import shutil
import subprocess
import tempfile
import unittest
import zipfile
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parents[1]


class CheckNoticesTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="river-pilot check-notices-")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        (self.root / "scripts").mkdir()
        shutil.copy(SCRIPTS / "check-notices.sh", self.root / "scripts")
        self.notices = self.root / "app/build/generated/third-party-notices/THIRD-PARTY-NOTICES.txt"
        self.notices.parent.mkdir(parents=True)
        self.notices.write_text("PART 1. JAVA AND KOTLIN LIBRARIES\n")

    def apk(self, entries):
        path = self.root / "app.apk"
        with zipfile.ZipFile(path, "w") as archive:
            for name, data in entries.items():
                archive.writestr(name, data)
        return path

    def check(self, apk):
        return subprocess.run(
            ["bash", str(self.root / "scripts/check-notices.sh"), str(apk)],
            capture_output=True, text=True, check=False,
        )

    def test_passes_an_apk_that_carries_the_notices_its_build_wrote(self):
        result = self.check(self.apk({"assets/THIRD-PARTY-NOTICES.txt": self.notices.read_bytes()}))
        assert result.returncode == 0, result.stderr

    def test_fails_an_apk_without_them_or_with_others(self):
        for entries in ({"classes.dex": b""}, {"assets/THIRD-PARTY-NOTICES.txt": b"other\n"}):
            result = self.check(self.apk(entries))
            assert result.returncode == 1, entries
            assert "does not carry" in result.stderr

    def test_fails_when_the_build_wrote_none(self):
        self.notices.unlink()
        result = self.check(self.apk({"assets/THIRD-PARTY-NOTICES.txt": b"x"}))
        assert result.returncode == 1
        assert "missing or empty" in result.stderr


if __name__ == "__main__":
    unittest.main()
