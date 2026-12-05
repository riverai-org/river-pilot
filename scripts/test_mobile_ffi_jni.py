#!/usr/bin/env python3
"""The mobile library carries the Android hook only where it belongs.

`river-pilot-mobile-ffi` exports `JNI_OnLoad` (which binds
`MobileCore.installAndroidContext` with `RegisterNatives`) on Android, and in
a desktop build with the `jvm-host` feature, which the Android kit's host
tests load on a JVM. A default build, the one the iPhone app links, must
export no JNI symbol at all.

This builds the library's shared form twice for the machine it runs on,
without the feature and with it, and reads each one's exported symbols with
`nm`. Run it after a workspace build, so only the library itself builds.
"""

import json
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PACKAGE = "river-pilot-mobile-ffi"
HOOK = "JNI_OnLoad"


def target_dir() -> Path:
    metadata = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--no-deps"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    return Path(json.loads(metadata)["target_directory"])


def library() -> Path:
    name = "libriver_pilot_mobile_ffi"
    suffix = ".dylib" if sys.platform == "darwin" else ".so"
    return target_dir() / "debug" / f"{name}{suffix}"


def build(features: list[str]) -> Path:
    command = ["cargo", "build", "--locked", "-p", PACKAGE, "--lib"]
    if features:
        command += ["--features", ",".join(features)]
    subprocess.run(command, cwd=ROOT, check=True)
    return library()


def exported(path: Path) -> set[str]:
    """The names of the functions and data `path` defines and exports."""
    if sys.platform == "darwin":
        command = ["nm", "-gU", str(path)]
    else:
        command = ["nm", "-D", "--defined-only", str(path)]
    listing = subprocess.run(
        command, check=True, capture_output=True, text=True
    ).stdout
    names = set()
    for line in listing.splitlines():
        fields = line.split()
        if not fields:
            continue
        name = fields[-1]
        # Mach-O names carry a leading underscore.
        if sys.platform == "darwin" and name.startswith("_"):
            name = name[1:]
        names.add(name)
    return names


class TheJniHook(unittest.TestCase):
    def test_a_default_build_exports_no_jni_symbol(self) -> None:
        names = exported(build([]))
        self.assertNotIn(HOOK, names)
        self.assertEqual(
            [name for name in names if name.startswith("Java_")], [],
            "no JNI method is exported by name",
        )
        # The library is the one the binding reads: its UniFFI entry points
        # are there.
        self.assertTrue(
            any(name.startswith("uniffi_river_pilot_mobile_ffi_") for name in names)
        )

    def test_the_jvm_host_build_exports_the_hook(self) -> None:
        names = exported(build(["jvm-host"]))
        self.assertIn(HOOK, names)
        self.assertEqual(
            [name for name in names if name.startswith("Java_")], [],
            "the method is bound with RegisterNatives, never exported by name",
        )


if __name__ == "__main__":
    unittest.main()
