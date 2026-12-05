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
            "--format=%H%n%ct",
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
    commit_sha, timestamp = result.stdout.splitlines()
    date = datetime.fromtimestamp(int(timestamp), timezone.utc)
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
            }
        )
        + "\n"
    )


if __name__ == "__main__":
    main()
