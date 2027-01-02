"""Print the Windows builds this release signs, or fail unless exactly those are there.

`windows-sign` gets its files from the job that ran every npm and Cargo build
script, so it takes nothing it does not expect: `primary`, plus `release` when a
push to main publishes both channels, each with exactly the files below and of
the commit and version `build-metadata.py` gives for this checkout.

Prints a JSON list of {"name", "path", "commit", "version"}.
"""

import argparse
import json
import subprocess
import sys
from pathlib import Path

ARTIFACT = "River-Pilot-windows-x86_64"
# What `build-windows-app.ps1 -PayloadOutDir` leaves, and what the signing job hands on.
FILES = {
    "payload": {
        "river-pilot.exe",
        "river-pilot-daemon.exe",
        "river-pilot-installer.exe",
        "THIRD-PARTY-NOTICES.txt",
        "bundle.json",
        "packaging.json",
    },
    "signed": {
        f"{ARTIFACT}-setup.exe",
        f"{ARTIFACT}.msi",
        f"{ARTIFACT}.zip",
        f"{ARTIFACT}.tar.gz",
        "build.json",
    },
}
# The file that names the build, and its keys for the commit and the version.
IDENTITY = {
    "payload": ("bundle.json", "commit_sha", "RiverPilotVersion"),
    "signed": ("build.json", "commit", "version"),
}


def difference(expected: set[str], found: set[str]) -> str:
    parts = [
        f"{label} {', '.join(sorted(names))}"
        for label, names in (("missing", expected - found), ("unexpected", found - expected))
        if names
    ]
    return "; ".join(parts)


def metadata(channel: str) -> dict[str, str]:
    script = Path(__file__).resolve().with_name("build-metadata.py")
    printed = subprocess.run(  # noqa: S603 - this checkout's own script.
        [sys.executable, str(script), "--channel", channel],
        capture_output=True,
        check=False,
        text=True,
    )
    if printed.returncode:
        sys.exit(printed.stderr.strip())
    return json.loads(printed.stdout)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("root", type=Path)
    parser.add_argument("stage", choices=sorted(FILES))
    parser.add_argument("--channel", choices=("release", "main"), required=True)
    parser.add_argument("--auto-release", choices=("true", "false"), required=True)
    args = parser.parse_args()

    channels = {"primary": args.channel}
    if args.auto_release == "true":
        channels["release"] = "release"
    if not args.root.is_dir():
        sys.exit(f"No Windows builds at {args.root}")
    wrong = difference(set(channels), {entry.name for entry in args.root.iterdir()})
    if wrong:
        sys.exit(f"{args.root} does not hold exactly the builds of this release: {wrong}")

    builds = []
    for name, channel in channels.items():
        path = args.root / name
        found = {file.relative_to(path).as_posix() for file in path.rglob("*")}
        wrong = difference(FILES[args.stage], found)
        if wrong:
            sys.exit(f"The {name} build does not hold exactly its files: {wrong}")
        source, commit_key, version_key = IDENTITY[args.stage]
        built = json.loads((path / source).read_text(encoding="utf-8-sig"))
        expected = metadata(channel)
        actual = (built.get(commit_key), built.get(version_key))
        if actual != (expected["commit_sha"], expected["version"]):
            sys.exit(
                f"The {name} build is {actual[1]} of {actual[0]}, "
                f"not {expected['version']} of {expected['commit_sha']}"
            )
        builds.append(
            {"name": name, "path": str(path), "commit": actual[0], "version": actual[1]}
        )
    sys.stdout.write(json.dumps(builds) + "\n")


if __name__ == "__main__":
    main()
