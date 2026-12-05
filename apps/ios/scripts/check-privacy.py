#!/usr/bin/env python3
"""Checks a built RiverPilot.app against Apple's required-reason API rules.

The app must carry PrivacyInfo.xcprivacy, and every required-reason API
category whose functions its executable imports (the river-pilot-mobile-ffi
static library, through the RiverPilotSync package, is linked into it) must be
declared there. App Store Connect
rejects an upload that misses one (ITMS-91053).

Usage: scripts/check-privacy.py path/to/RiverPilot.app
"""

import plistlib
import subprocess
import sys
from pathlib import Path

# Apple's required-reason APIs a C or Rust library can import, by category:
# https://developer.apple.com/documentation/bundleresources/describing-use-of-required-reason-api
CATEGORIES = {
    "NSPrivacyAccessedAPICategoryFileTimestamp": {
        "_stat", "_fstat", "_fstatat", "_lstat",
        "_getattrlist", "_fgetattrlist", "_getattrlistat", "_getattrlistbulk",
    },
    "NSPrivacyAccessedAPICategorySystemBootTime": {"_mach_absolute_time"},
    "NSPrivacyAccessedAPICategoryDiskSpace": {"_statfs", "_statvfs", "_fstatfs", "_fstatvfs"},
    "NSPrivacyAccessedAPICategoryUserDefaults": {"_OBJC_CLASS_$_NSUserDefaults"},
}


def main() -> None:
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    app = Path(sys.argv[1])
    manifest = app / "PrivacyInfo.xcprivacy"
    if not manifest.is_file():
        sys.exit(f"{manifest} is missing: the app target does not bundle RiverPilot/PrivacyInfo.xcprivacy")
    declared = {
        entry["NSPrivacyAccessedAPIType"]: entry.get("NSPrivacyAccessedAPITypeReasons", [])
        for entry in plistlib.loads(manifest.read_bytes()).get("NSPrivacyAccessedAPITypes", [])
    }
    executable = app / plistlib.loads((app / "Info.plist").read_bytes())["CFBundleExecutable"]
    imported = set(subprocess.run(
        ["nm", "-u", "-j", str(executable)], check=True, capture_output=True, text=True,
    ).stdout.split())

    missing = []
    for category, functions in sorted(CATEGORIES.items()):
        used = sorted(functions & imported)
        reasons = declared.get(category)
        state = f"declared {reasons}" if reasons else "not declared"
        print(f"{category}: imports {used or 'none'}; {state}")
        if used and not reasons:
            missing.append(category)
    if missing:
        sys.exit(f"{executable} imports required-reason APIs PrivacyInfo.xcprivacy does not declare: {missing}")


if __name__ == "__main__":
    main()
