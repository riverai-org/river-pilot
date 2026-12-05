#!/usr/bin/env python3
"""Checks the native libraries an Android APK carries.

    check-native-libs.py APK

- Every ABI the APK carries libraries for is one the app is built for
  (`ABIS`, the `abiFilters` of app/build.gradle.kts), and each of them
  carries exactly the libraries the app ships (`LIBRARIES`): River Pilot's own,
  JNA's, through which the app reaches it, and Compose's. A phone never
  installs an APK whose libraries it cannot load in full, and a library no
  one meant to ship (cargo-ndk also copies the shared libraries of a crate's
  dependencies) fails the check.
- River Pilot's own library defines exactly one `JNI_OnLoad` among its dynamic
  symbols, the hook through which Android hands it the Java VM.
- On the 64-bit ABIs, every loadable segment of every library is aligned to
  16 KB or more, as phones with 16 KB pages need, and a library stored
  uncompressed starts on a 16 KB boundary of the APK, so the phone can map it
  in place. On the 32-bit ABI, to 4 KB.

An APK with no native libraries fails: the app cannot reach River Pilot without
its own.
"""

import struct
import sys
import zipfile
from pathlib import PurePosixPath
from typing import Dict, List, Set

ABIS = {"arm64-v8a": 16384, "armeabi-v7a": 4096, "x86_64": 16384}
LIBRARIES = {"libriver_pilot_mobile_ffi.so", "libjnidispatch.so", "libandroidx.graphics.path.so"}
PT_LOAD = 1
SHT_DYNSYM = 11
OWN = "libriver_pilot_mobile_ffi.so"
HOOK = "JNI_OnLoad"


def load_alignments(data: bytes) -> List[int]:
    """The alignment of each loadable segment of the ELF file `data`."""
    if data[:4] != b"\x7fELF":
        raise ValueError("not an ELF file")
    wide, little = data[4] == 2, data[5] == 1
    order = "<" if little else ">"
    if wide:
        phoff, = struct.unpack_from(order + "Q", data, 32)
        phentsize, phnum = struct.unpack_from(order + "HH", data, 54)
    else:
        phoff, = struct.unpack_from(order + "I", data, 28)
        phentsize, phnum = struct.unpack_from(order + "HH", data, 42)
    alignments = []
    for index in range(phnum):
        at = phoff + index * phentsize
        kind, = struct.unpack_from(order + "I", data, at)
        if kind != PT_LOAD:
            continue
        align, = struct.unpack_from(order + ("Q" if wide else "I"), data, at + (48 if wide else 28))
        alignments.append(align)
    return alignments


def dynamic_symbols(data: bytes) -> List[str]:
    """The names of the symbols the ELF file `data` defines in its dynamic symbol table."""
    wide, little = data[4] == 2, data[5] == 1
    order = "<" if little else ">"
    word = "Q" if wide else "I"
    if wide:
        shoff, = struct.unpack_from(order + "Q", data, 40)
        shentsize, shnum = struct.unpack_from(order + "HH", data, 58)
    else:
        shoff, = struct.unpack_from(order + "I", data, 32)
        shentsize, shnum = struct.unpack_from(order + "HH", data, 46)

    def section(index):
        at = shoff + index * shentsize
        kind, = struct.unpack_from(order + "I", data, at + 4)
        offset, size = struct.unpack_from(order + word * 2, data, at + (24 if wide else 16))
        link, = struct.unpack_from(order + "I", data, at + (40 if wide else 24))
        entsize, = struct.unpack_from(order + word, data, at + (56 if wide else 36))
        return kind, offset, size, link, entsize

    names = []
    for index in range(shnum):
        kind, offset, size, link, entsize = section(index)
        if kind != SHT_DYNSYM or not entsize:
            continue
        _, strings, strings_size, _, _ = section(link)
        for at in range(offset, offset + size, entsize):
            name, = struct.unpack_from(order + "I", data, at)
            shndx, = struct.unpack_from(order + "H", data, at + (6 if wide else 14))
            if shndx == 0 or name >= strings_size:
                continue
            end = data.index(b"\0", strings + name)
            names.append(data[strings + name : end].decode("utf-8", "replace"))
    return names


def data_offset(apk: zipfile.ZipFile, path: str, entry: zipfile.ZipInfo) -> int:
    """Where `entry`'s data starts in the APK: after its local header, whose
    extra field may differ from the central directory's."""
    with open(path, "rb") as raw:
        raw.seek(entry.header_offset)
        header = raw.read(30)
    name_length, extra_length = struct.unpack_from("<HH", header, 26)
    return entry.header_offset + 30 + name_length + extra_length


def problems(path: str) -> List[str]:
    found: List[str] = []
    libraries: Dict[str, Set[str]] = {}
    with zipfile.ZipFile(path) as apk:
        for entry in apk.infolist():
            parts = PurePosixPath(entry.filename).parts
            if len(parts) != 3 or parts[0] != "lib" or not parts[2].endswith(".so"):
                continue
            abi, name = parts[1], parts[2]
            libraries.setdefault(abi, set()).add(name)
            page = ABIS.get(abi)
            if page is None:
                found.append(f"{entry.filename}: the app is not built for {abi}")
                continue
            data = apk.read(entry)
            if name == OWN:
                hooks = dynamic_symbols(data).count(HOOK)
                if hooks != 1:
                    found.append(f"{entry.filename}: defines {hooks} {HOOK}, not exactly one")
            for align in load_alignments(data):
                if align < page:
                    found.append(f"{entry.filename}: a segment aligned to {align} bytes, under {page}")
                    break
            if entry.compress_type == zipfile.ZIP_STORED and data_offset(apk, path, entry) % page:
                found.append(f"{entry.filename}: stored uncompressed off a {page}-byte boundary")
    if not libraries:
        found.append("no native libraries: the app needs River Pilot's own, libriver_pilot_mobile_ffi.so")
        return found
    for abi in sorted(ABIS):
        carried = libraries.get(abi, set())
        missing = LIBRARIES - carried
        if missing:
            found.append(f"lib/{abi} lacks {', '.join(sorted(missing))}")
        extra = carried - LIBRARIES
        if extra:
            found.append(f"lib/{abi} carries {', '.join(sorted(extra))}, which the app does not ship")
    return found


def main() -> None:
    if len(sys.argv) != 2:
        sys.exit("usage: check-native-libs.py APK")
    found = problems(sys.argv[1])
    for problem in found:
        print(problem, file=sys.stderr)
    if found:
        sys.exit(1)
    print(f"{sys.argv[1]} carries its native libraries for {', '.join(sorted(ABIS))}, aligned, each with one {HOOK}")


if __name__ == "__main__":
    main()
