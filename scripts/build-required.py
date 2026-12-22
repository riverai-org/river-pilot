#!/usr/bin/env python3
"""Whether a push to main needs a new main-channel build: build=true|false.

A push to main publishes the main channel (scripts/release-mode.sh), which
takes a macOS run. Nothing is built when nothing a build is made from
changed since the build `river-pilot/main` publishes: the push touched only the
phone apps, the documentation, or workflows and files no desktop or daemon
build reads (NOT_BUILD_INPUTS). Every other path counts, so a file nobody
listed is never left out of a release. Neither is a push that is not a
descendant of the published build's commit: that is an error.

Anything but a push (a dispatch, which says what it wants, or a release-*
tag) always builds, as does a main channel with nothing published yet, or
whose build is promoted but not mirrored.

Reads GITHUB_EVENT_NAME, GITHUB_SHA, GITHUB_REPOSITORY and GH_TOKEN, runs in
a checkout holding the history of both commits, and appends the answer to
GITHUB_OUTPUT. scripts/test_build_required.py tests every case.
"""

import json
import os
import re
import subprocess
from contextlib import closing
from http.client import HTTPSConnection
from pathlib import Path
from urllib.parse import quote

CHANNEL_TAG = "river-pilot/main"

# Paths whose changes alone need no new desktop or daemon build. A
# directory ends in a slash; anything else is a file at that path.
NOT_BUILD_INPUTS = (
    "apps/android/",
    "apps/ios/",
    "docs/",
    ".github/ISSUE_TEMPLATE/",
    ".github/actions/desktop-scenarios/",
    ".github/workflows/audit.yml",
    ".github/workflows/codeql.yml",
    ".github/workflows/river-pilot-android.yml",
    ".github/workflows/river-pilot-ios.yml",
    ".github/workflows/river-pilot-ios-e2e.yml",
    ".github/workflows/river-pilot-ios-perf.yml",
    ".github/workflows/river-pilot-ios-profiles.yml",
    ".github/workflows/desktop-scenarios.yml",
    ".github/workflows/network-tests.yml",
    ".github/workflows/reuse.yml",
    ".github/workflows/river-pilot-cdn-reconcile.yml",
    "AGENTS.md",
    "CLAUDE.md",
    "CONTRIBUTING.md",
    "README.md",
    "SECURITY.md",
)


def main() -> None:
    build = os.environ["GITHUB_EVENT_NAME"] != "push" or build_required()
    with Path(os.environ["GITHUB_OUTPUT"]).open("a") as output:
        output.write(f"build={str(build).lower()}\n")


def build_required() -> bool:
    channel = release(CHANNEL_TAG)
    if channel is None:
        print(f"No {CHANNEL_TAG} release yet; building the first main build.")
        return True
    descriptor = json.loads(channel["body"])
    build_id = descriptor.get("build_id")
    if not isinstance(build_id, str) or not re.fullmatch(r"[0-9]{6}-[0-9a-f]{8}", build_id):
        raise ValueError(f"{CHANNEL_TAG} has an invalid build_id")
    published = release(f"river-pilot/main-{build_id}")
    if published is None or published["draft"]:
        raise ValueError(f"River Pilot main build {build_id} has no published release")
    base = published["target_commitish"]
    if not isinstance(base, str) or not re.fullmatch(r"[0-9a-f]{40}", base):
        raise ValueError(f"River Pilot main build {build_id} has no immutable commit SHA")
    if descriptor.get("mirrored") is False:
        print(f"River Pilot main build {build_id} is promoted but not mirrored; finishing its publication.")
        return True
    head = os.environ["GITHUB_SHA"]
    if git_succeeds("merge-base", "--is-ancestor", head, base):
        print(f"Nothing to build: {head} is already in published build {build_id} ({base}).")
        return False
    if not git_succeeds("merge-base", "--is-ancestor", base, head):
        raise ValueError(f"Published River Pilot commit {base} is not an ancestor of {head}")
    changed = changed_build_inputs(base, head)
    if changed:
        print(f"Build inputs changed since {build_id} ({base}), for example {changed[0]}.")
        return True
    print(f"Nothing to build: no build input changed since {build_id} ({base}).")
    return False


def changed_build_inputs(base: str, head: str) -> list:
    excludes = [f":(exclude,top){path.rstrip('/')}" for path in NOT_BUILD_INPUTS]
    diff = subprocess.run(
        ["git", "diff", "--name-only", "--no-renames", base, head, "--", ".", *excludes],
        check=True,
        stdout=subprocess.PIPE,
        text=True,
        timeout=60,
    )
    return diff.stdout.split()


def release(tag: str):
    path = f"/repos/{os.environ['GITHUB_REPOSITORY']}/releases/tags/{quote(tag, safe='')}"
    with closing(HTTPSConnection("api.github.com", timeout=30)) as connection:
        connection.request(
            "GET",
            path,
            headers={
                "Accept": "application/vnd.github+json",
                "Authorization": f"Bearer {os.environ['GH_TOKEN']}",
                "User-Agent": "river-pilot-build-required",
                "X-GitHub-Api-Version": "2022-11-28",
            },
        )
        response = connection.getresponse()
        if response.status == 404:
            return None
        if response.status != 200:
            raise RuntimeError(f"Reading {path}: HTTP {response.status}: {response.read().decode()}")
        return json.load(response)


def git_succeeds(*args: str) -> bool:
    result = subprocess.run(["git", *args], check=False, timeout=60)
    if result.returncode not in (0, 1):
        result.check_returncode()
    return result.returncode == 0


if __name__ == "__main__":
    main()
