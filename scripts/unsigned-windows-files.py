#!/usr/bin/env python3
"""Prints each Windows program or installer that carries no Authenticode signature.

    scripts/unsigned-windows-files.py FILE...

Looks at .exe and .msi files and at the programs inside .zip and .tar.gz ones, and
exits 1 when it prints any. scripts/release.sh runs it on macOS, so it only sees that
a signature is there: scripts/verify-windows-signatures.ps1 checks whose it is.
"""

import struct
import sys
import tarfile
import zipfile
from pathlib import Path


def program_signed(data: bytes) -> bool:
    """Whether a PE file's certificate table, where the signature lives, has a size."""
    try:
        optional_header = struct.unpack_from("<I", data, 0x3C)[0] + 24
        pe32_plus = struct.unpack_from("<H", data, optional_header)[0] == 0x20B
        certificate_table = optional_header + (112 if pe32_plus else 96) + 4 * 8
        return struct.unpack_from("<II", data, certificate_table)[1] > 0
    except struct.error:
        return False


def unsigned(path: Path) -> list[str]:
    if path.suffix == ".exe":
        return [] if program_signed(path.read_bytes()) else [path.name]
    if path.suffix == ".msi":
        # An installer database keeps its signature in a stream of this name.
        signed = "\x05DigitalSignature".encode("utf-16-le") in path.read_bytes()
        return [] if signed else [path.name]
    if path.suffix == ".zip":
        with zipfile.ZipFile(path) as archive:
            programs = {n: archive.read(n) for n in archive.namelist() if n.endswith(".exe")}
    else:
        with tarfile.open(path) as archive:
            programs = {
                m.name: archive.extractfile(m).read()
                for m in archive
                if m.isfile() and m.name.endswith(".exe")
            }
    if not programs:
        return [f"{path.name} (no programs)"]
    return [f"{path.name}: {name}" for name, data in programs.items() if not program_signed(data)]


if __name__ == "__main__":
    found = [name for argument in sys.argv[1:] for name in unsigned(Path(argument))]
    print("\n".join(found))
    sys.exit(1 if found else 0)
