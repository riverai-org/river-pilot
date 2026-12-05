"""check-native-libs.py against APKs whose native libraries do and do not fit the app's ABIs."""

import struct
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parents[1]


def elf(wide: bool, alignments, symbols=()) -> bytes:
    """A minimal little-endian ELF shared object whose loadable segments have `alignments`, and
    whose dynamic symbol table defines `symbols` (a name after "?" is imported, not defined)."""
    if wide:
        header_size, entry_size = 64, 56
        header = bytearray(header_size)
        header[:6] = b"\x7fELF\x02\x01"
        struct.pack_into("<Q", header, 32, header_size)
        struct.pack_into("<HH", header, 54, entry_size, len(alignments) + 1)
    else:
        header_size, entry_size = 52, 32
        header = bytearray(header_size)
        header[:6] = b"\x7fELF\x01\x01"
        struct.pack_into("<I", header, 28, header_size)
        struct.pack_into("<HH", header, 42, entry_size, len(alignments) + 1)
    entries = bytearray()
    # A segment that is not loadable, whose alignment does not count.
    note = bytearray(entry_size)
    struct.pack_into("<I", note, 0, 4)
    entries += note
    for align in alignments:
        load = bytearray(entry_size)
        struct.pack_into("<I", load, 0, 1)
        struct.pack_into("<Q" if wide else "<I", load, 48 if wide else 28, align)
        entries += load
    body = bytearray(header + entries)
    if symbols:
        strings, offsets = bytearray(b"\0"), []
        for symbol in symbols:
            offsets.append(len(strings))
            strings += symbol.lstrip("?").encode() + b"\0"
        symbol_size = 24 if wide else 16
        table = bytearray(symbol_size)
        for symbol, offset in zip(symbols, offsets):
            entry = bytearray(symbol_size)
            struct.pack_into("<I", entry, 0, offset)
            # The section a symbol is defined in; 0 for one the library imports.
            struct.pack_into("<H", entry, 6 if wide else 14, 0 if symbol.startswith("?") else 9)
            table += entry
        strings_at = len(body)
        body += strings
        table_at = len(body)
        body += table
        section_size = 64 if wide else 40

        def section(kind, offset, size, link, entry_size):
            header = bytearray(section_size)
            struct.pack_into("<I", header, 4, kind)
            struct.pack_into("<QQ" if wide else "<II", header, 24 if wide else 16, offset, size)
            struct.pack_into("<I", header, 40 if wide else 24, link)
            struct.pack_into("<Q" if wide else "<I", header, 56 if wide else 36, entry_size)
            return header

        sections_at = len(body)
        body += bytearray(section_size) + section(11, table_at, len(table), 2, symbol_size) + section(3, strings_at, len(strings), 0, 0)
        if wide:
            struct.pack_into("<Q", body, 40, sections_at)
            struct.pack_into("<HH", body, 58, section_size, 3)
        else:
            struct.pack_into("<I", body, 32, sections_at)
            struct.pack_into("<HH", body, 46, section_size, 3)
    return bytes(body)


GOOD = {
    "arm64-v8a": elf(True, [16384, 16384]),
    "armeabi-v7a": elf(False, [4096]),
    "x86_64": elf(True, [65536]),
}
HOOKED = ["JNI_OnLoad", "uniffi_river_pilot_mobile_ffi_fn_func_new_transport_secret"]
OWN = {
    "arm64-v8a": elf(True, [16384, 16384], HOOKED),
    "armeabi-v7a": elf(False, [4096], HOOKED),
    "x86_64": elf(True, [65536], HOOKED),
}
SHIPPED = ("libriver_pilot_mobile_ffi.so", "libjnidispatch.so", "libandroidx.graphics.path.so")


def shipped():
    """Every library the app ships, for every ABI, aligned; River Pilot's with its one JNI_OnLoad."""
    return {
        f"lib/{abi}/{name}": OWN[abi] if name == "libriver_pilot_mobile_ffi.so" else data
        for abi, data in GOOD.items()
        for name in SHIPPED
    }


class CheckNativeLibsTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="river-pilot check-native-libs-")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def apk(self, libraries, stored=None):
        """An APK with `libraries` (path: bytes), deflated; with `stored`, stored uncompressed with
        their data starting `stored` bytes past a 16 KB boundary, padded as AGP's zip alignment does."""
        path = self.root / "app.apk"
        with zipfile.ZipFile(path, "w") as archive:
            archive.writestr("classes.dex", b"dex")
            for name, data in libraries.items():
                info = zipfile.ZipInfo(name)
                if stored is None:
                    info.compress_type = zipfile.ZIP_DEFLATED
                else:
                    info.compress_type = zipfile.ZIP_STORED
                    # A padding field (its id and length, then zeros) between the header and the data.
                    start = archive.fp.tell() + 30 + len(name.encode()) + 4
                    padding = (stored - start) % 16384
                    info.extra = struct.pack("<HH", 0xD935, padding) + b"\x00" * padding
                archive.writestr(info, data)
        return path

    def check(self, apk):
        return subprocess.run(
            [sys.executable, str(SCRIPTS / "check-native-libs.py"), str(apk)],
            capture_output=True, text=True, check=False,
        )

    def test_passes_the_apps_abis_with_exactly_its_libraries_aligned(self):
        for apk in (self.apk(shipped()), self.apk(shipped(), stored=0)):
            result = self.check(apk)
            assert result.returncode == 0, result.stderr

    def test_refuses_an_apk_without_native_libraries(self):
        result = self.check(self.apk({}))
        assert result.returncode == 1
        assert "no native libraries" in result.stderr

    def test_refuses_an_abi_the_app_is_not_built_for(self):
        libraries = shipped()
        libraries["lib/x86/libjnidispatch.so"] = elf(False, [4096])
        result = self.check(self.apk(libraries))
        assert result.returncode == 1
        assert "lib/x86/libjnidispatch.so: the app is not built for x86" in result.stderr

    def test_refuses_an_abi_that_lacks_a_library_the_app_ships(self):
        libraries = shipped()
        libraries.pop("lib/armeabi-v7a/libriver_pilot_mobile_ffi.so")
        libraries.pop("lib/x86_64/libriver_pilot_mobile_ffi.so")
        result = self.check(self.apk(libraries))
        assert result.returncode == 1
        assert "lib/armeabi-v7a lacks libriver_pilot_mobile_ffi.so" in result.stderr
        assert "lib/x86_64 lacks libriver_pilot_mobile_ffi.so" in result.stderr

    def test_refuses_a_library_the_app_does_not_ship(self):
        libraries = shipped()
        libraries["lib/arm64-v8a/libiroh-0123abcd.so"] = GOOD["arm64-v8a"]
        result = self.check(self.apk(libraries))
        assert result.returncode == 1
        assert "lib/arm64-v8a carries libiroh-0123abcd.so, which the app does not ship" in result.stderr

    def test_refuses_river_pilot_library_unless_it_defines_exactly_one_jni_onload(self):
        libraries = shipped()
        libraries["lib/arm64-v8a/libriver_pilot_mobile_ffi.so"] = elf(True, [16384], ["uniffi_x"])
        libraries["lib/x86_64/libriver_pilot_mobile_ffi.so"] = elf(True, [16384], ["JNI_OnLoad", "JNI_OnLoad"])
        libraries["lib/armeabi-v7a/libriver_pilot_mobile_ffi.so"] = elf(False, [4096], ["?JNI_OnLoad", "uniffi_x"])
        result = self.check(self.apk(libraries))
        assert result.returncode == 1
        assert "lib/arm64-v8a/libriver_pilot_mobile_ffi.so: defines 0 JNI_OnLoad, not exactly one" in result.stderr
        assert "lib/x86_64/libriver_pilot_mobile_ffi.so: defines 2 JNI_OnLoad, not exactly one" in result.stderr
        # Imported, not defined: Android would find no hook of its own to call.
        assert "lib/armeabi-v7a/libriver_pilot_mobile_ffi.so: defines 0 JNI_OnLoad, not exactly one" in result.stderr

    def test_refuses_a_64_bit_library_aligned_for_4_kb_pages(self):
        libraries = shipped()
        libraries["lib/x86_64/libjnidispatch.so"] = elf(True, [16384, 4096])
        result = self.check(self.apk(libraries))
        assert result.returncode == 1
        assert "lib/x86_64/libjnidispatch.so: a segment aligned to 4096 bytes, under 16384" in result.stderr

    def test_refuses_a_library_stored_off_a_page_boundary(self):
        libraries = shipped()
        result = self.check(self.apk(libraries, stored=4096))
        assert result.returncode == 1
        assert "lib/arm64-v8a/libjnidispatch.so: stored uncompressed off a 16384-byte boundary" in result.stderr
        assert "lib/x86_64/libjnidispatch.so: stored uncompressed off a 16384-byte boundary" in result.stderr
        # 4 KB past a 16 KB boundary is a 4 KB boundary, which 32-bit ARM needs.
        assert "armeabi-v7a" not in result.stderr


if __name__ == "__main__":
    unittest.main()
