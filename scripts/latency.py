#!/usr/bin/env python3
"""Where the time goes in a thread: one line per model call from the `call`
events River Pilot records (transport included), plus the gap before each call,
which is tool execution and harness work. Usage: scripts/latency.py [thread-title-substring] [--db PATH]"""
import argparse
import json
import os
import sqlite3
import statistics
from datetime import datetime

parser = argparse.ArgumentParser()
parser.add_argument("thread", nargs="?", default="")
parser.add_argument("--db", default=os.path.expanduser("~/Library/Application Support/ai.river.pilot/threads.sqlite"))
parser.add_argument("--last", type=int, default=40)
args = parser.parse_args()

db = sqlite3.connect(f"file:{args.db}?mode=ro", uri=True)
threads = {
    row[0]: json.loads(row[1])["title"]
    for row in db.execute("SELECT id, body FROM threads")
    if args.thread.lower() in json.loads(row[1])["title"].lower()
}
if not threads:
    raise SystemExit("no thread matches")


def parse(stamp):
    return datetime.fromisoformat(stamp.replace("Z", "+00:00"))


for thread_id, title in threads.items():
    calls = [
        json.loads(row[0])
        for row in db.execute(
            "SELECT body FROM events WHERE thread_id=? AND json_extract(body,'$.kind')='call' ORDER BY seq",
            (thread_id,),
        )
    ]
    if not calls:
        continue
    print(f"\n{title}  ({len(calls)} calls)")
    print(f"{'gap':>6} {'ttfi':>6} {'dur':>7} {'tok/s':>5} {'reason':>7} {'out':>6} {'in':>7} {'cached':>6}")
    previous_end = None
    rows = []
    for call in calls:
        start, end = parse(call["startedAt"]), parse(call["completedAt"])
        first = parse(call["firstItemAt"]) if call.get("firstItemAt") else None
        usage = call["usage"]
        duration = (end - start).total_seconds()
        rows.append(
            {
                "gap": (start - previous_end).total_seconds() if previous_end else 0.0,
                "ttfi": (first - start).total_seconds() if first else 0.0,
                "dur": duration,
                "rate": usage["output_tokens"] / duration if duration > 0 else 0.0,
                "reason": usage["reasoning_output_tokens"],
                "out": usage["output_tokens"],
                "in": usage["input_tokens"],
                "cached": usage["cached_input_tokens"] / usage["input_tokens"] if usage["input_tokens"] else 0.0,
            }
        )
        previous_end = end
    for row in rows[-args.last :]:
        print(
            f"{row['gap']:6.1f} {row['ttfi']:6.1f} {row['dur']:7.1f} {row['rate']:5.0f} {row['reason']:7d} {row['out']:6d} {row['in']:7d} {row['cached']:6.0%}"
        )
    model = sum(r["dur"] for r in rows)
    gaps = sum(r["gap"] for r in rows)
    big = [r["rate"] for r in rows if r["out"] >= 500]
    print(
        f"model {model:.0f}s ({model / (model + gaps):.0%}) · between calls {gaps:.0f}s (median {statistics.median(r['gap'] for r in rows):.1f}s)"
        f" · median ttfi {statistics.median(r['ttfi'] for r in rows):.1f}s"
        + (f" · {statistics.median(big):.0f} tok/s on long outputs" if big else "")
    )
