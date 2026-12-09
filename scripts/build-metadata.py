import argparse
import json
import shutil
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Print River Pilot build metadata for checkout HEAD."
    )
    parser.add_argument(
        "--repo", type=Path, default=Path(__file__).resolve().parents[1]
    )
    parser.add_argument("--channel", choices=("release", "main"), default="release")
    args = parser.parse_args()
    git = shutil.which("git")
    if git is None:
        parser.exit(1, "Reading build metadata requires git on PATH\n")
    result = subprocess.run(  # noqa: S603 - fixed command; --repo is one -C argument.
        [
            git,
            "-C",
            str(args.repo),
            "log",
            "-1",
            "--no-walk",
            "--no-patch",
            "--no-notes",
            "--no-show-signature",
            "--format=%H%n%ct%n%P",
            "HEAD",
        ],
        capture_output=True,
        check=False,
        text=True,
        timeout=10,
    )
    if result.returncode:
        parser.exit(
            1, f"Reading HEAD build metadata in {args.repo}: {result.stderr.strip()}\n"
        )
    lines = result.stdout.splitlines()
    commit_sha, timestamp = lines[0], lines[1]
    parents = lines[2].split() if len(lines) > 2 else []
    build_timestamp = int(timestamp)
    if build_timestamp <= 0:
        parser.exit(
            1, f"HEAD commit timestamp in {args.repo} must be positive: {build_timestamp}\n"
        )
    # Enforce monotonic commit timestamps across every reachable ancestor commit
    # (including skipped ancestors and merge parents) so no rollback target can
    # carry a later timestamp than a published descendant. Root commits and
    # fetch-depth=1 shallow clones have no reachable parent commits.
    if parents:
        ancestors = subprocess.run(  # noqa: S603 - fixed command; parent SHAs come from git HEAD.
            [
                git,
                "-C",
                str(args.repo),
                "log",
                "--no-patch",
                "--no-notes",
                "--no-show-signature",
                "--format=%ct",
                *parents,
            ],
            capture_output=True,
            check=False,
            text=True,
            timeout=30,
        )
        if ancestors.returncode:
            parser.exit(
                1,
                f"Reading ancestor commit timestamps in {args.repo}: {ancestors.stderr.strip()}\n",
            )
        ancestor_timestamps = [
            int(line) for line in ancestors.stdout.splitlines() if line
        ]
        if ancestor_timestamps:
            max_ancestor = max(ancestor_timestamps)
            if build_timestamp < max_ancestor:
                parser.exit(
                    1,
                    f"HEAD commit timestamp ({build_timestamp}) precedes an ancestor "
                    f"commit timestamp ({max_ancestor}); refusing non-monotonic build metadata\n",
                )
    date = datetime.fromtimestamp(build_timestamp, timezone.utc)
    build_id = f"{date:%y%m%d}-{commit_sha[:8]}"
    sys.stdout.write(
        json.dumps(
            {
                "build_id": build_id,
                "version": f"0.0.0+{build_id}"
                + (".main" if args.channel == "main" else ""),
                "channel": args.channel,
                "bundle_version": f"{date.year}.{date.month}.{date.day}",
                "commit_sha": commit_sha,
                "build_timestamp": build_timestamp,
            }
        )
        + "\n"
    )


if __name__ == "__main__":
    main()
