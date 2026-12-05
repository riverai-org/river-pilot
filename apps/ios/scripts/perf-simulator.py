#!/usr/bin/env python3
"""Prints the device type and runtime of the perf tier's simulator.

Reads `xcrun simctl list --json` on stdin and prints `<device type> <runtime>`.
`scripts/ios-test.sh perf` creates a simulator of its own from them, which it
deletes afterwards, so it never changes the simulators it finds.

The runtime is the iOS runtime $RIVER_PILOT_IOS_PERF_RUNTIME names (such as 26.5),
or the newest. The device type is that of an existing iPhone on that runtime,
the one named "River Pilot perf" first, then iPhone 17, then any iPhone, so the
scenario runs on the phone a developer already tests with. A runtime with no
iPhone yet gives an iPhone 17, or the last iPhone it supports.
"""

import json
import os
import sys

PERF_NAME = "River Pilot perf"


def version(text):
    return tuple(int(part) for part in text.split("."))


def is_iphone(device_type):
    return ".SimDeviceType.iPhone" in device_type


def choose(listing, wanted):
    """(device type identifier, runtime); exits with a reason when there is none."""
    ios = [r for r in listing["runtimes"] if r["platform"] == "iOS" and r["isAvailable"]]
    runtimes = sorted(
        (r for r in ios if not wanted or r["version"] == wanted),
        key=lambda r: version(r["version"]),
        reverse=True,
    )
    if not runtimes:
        sys.exit("no iOS runtime %s for the perf simulator; available: %s" % (wanted, [r["version"] for r in ios]))
    runtime = runtimes[0]
    phones = [
        d
        for d in listing["devices"].get(runtime["identifier"], [])
        if d["isAvailable"] and is_iphone(d.get("deviceTypeIdentifier", ""))
    ]
    for name in (PERF_NAME, "iPhone 17"):
        named = [d for d in phones if d["name"] == name]
        if named:
            return named[0]["deviceTypeIdentifier"], runtime
    if phones:
        return phones[0]["deviceTypeIdentifier"], runtime
    types = [t for t in runtime.get("supportedDeviceTypes", []) if is_iphone(t["identifier"])]
    if not types:
        sys.exit("iOS %s supports no iPhone" % runtime["version"])
    return next((t for t in types if t["name"] == "iPhone 17"), types[-1])["identifier"], runtime


def main():
    device_type, runtime = choose(json.load(sys.stdin), os.environ.get("RIVER_PILOT_IOS_PERF_RUNTIME", ""))
    print("==> perf: a new %s on iOS %s" % (device_type.rsplit(".", 1)[-1], runtime["version"]), file=sys.stderr)
    print(device_type, runtime["identifier"])


if __name__ == "__main__":
    main()
