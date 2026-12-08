#!/usr/bin/env python3
"""Prompt-cache health from the `call` and `context` events River Pilot records.

Per model: how many large calls missed the provider cache, what preceded each
miss (a scratchpad or instruction edit, a workspace switch, compaction, an
idle gap past the cache TTL), time to first token for hits versus misses, and,
for builds that record `context.breakdown.prefix`, whether the harness itself
changed the request prefix before the miss and how many signed thinking
blocks that change unbound. Time to first token runs from the
request (`call.requestedAt`, else the `context` event before it) to the first
streamed item. Edit causes come from the `modelItem` rows in `events`; those
archived into `events_archive_segments` before a thread's latest compaction
are not read, so a miss before it shows no edit cause.

Usage: scripts/cache.py [--db PATH] [--since YYYY-MM-DD] [--min-input N]
"""
import argparse
import collections
import json
import os
import sqlite3
from datetime import datetime

parser = argparse.ArgumentParser()
parser.add_argument("--db", default=os.path.expanduser("~/Library/Application Support/ai.river.pilot/threads.sqlite"))
parser.add_argument("--since", default="1970-01-01")
parser.add_argument("--min-input", type=int, default=150_000, help="ignore calls with fewer input tokens")
parser.add_argument("--ttl-minutes", type=float, default=60.0, help="provider cache lifetime; a longer gap is a TTL miss")
args = parser.parse_args()

EDIT_TOOLS = ("scratchpad", "set_thread_instructions", "switch_workspace", "create_worktree")

db = sqlite3.connect(f"file:{args.db}?mode=ro", uri=True)
models = {row[0]: json.loads(row[1]).get("model") for row in db.execute("SELECT id, body FROM threads")}


def parse(stamp):
    return datetime.fromisoformat(stamp.replace("Z", "+00:00"))


def percentiles(values):
    values = sorted(values)
    if not values:
        return "n=0"
    pick = lambda q: values[min(len(values) - 1, int(q * len(values)))]
    return f"n={len(values):6} p50={pick(0.5):5.1f} p90={pick(0.9):5.1f} p99={pick(0.99):6.1f}"


rows = db.execute(
    "SELECT thread_id, at, body FROM events WHERE at > ? AND json_extract(body,'$.kind') IN ('call','context','compacted','status','modelItem','retry') ORDER BY seq",
    (args.since,),
)
pending = collections.defaultdict(lambda: {"flags": set(), "context_at": None, "prefix": None, "retries": 0, "last_call": None})
calls = []
for thread_id, at, body in rows:
    event = json.loads(body)
    kind = event["kind"]
    state = pending[thread_id]
    if kind == "compacted":
        state["flags"].add("compaction")
    elif kind == "status":
        if event.get("status") in ("idle", "failed", "disconnected"):
            state["flags"].add(f"after {event['status']}")
    elif kind == "modelItem":
        item = event["item"]
        if item.get("type") == "function_call" and item.get("name") in EDIT_TOOLS:
            state["flags"].add(f"tool:{item['name']}")
    elif kind == "context":
        state["context_at"] = at
        state["prefix"] = (event.get("breakdown") or {}).get("prefix")
        state["retries"] = 0
    elif kind == "retry":
        if event.get("retry") is not None:
            state["retries"] += 1
    elif kind == "call":
        usage = event.get("usage") or {}
        if usage:
            origin = event.get("requestedAt") or state["context_at"]
            first = event.get("firstItemAt") or event.get("startedAt")
            gap = (parse(at) - parse(state["last_call"])).total_seconds() / 60 if state["last_call"] else None
            calls.append(
                {
                    "model": models.get(thread_id),
                    "thread": thread_id,
                    "input": usage.get("input_tokens", 0),
                    "cached": usage.get("cached_input_tokens", 0),
                    "ttft": (parse(first) - parse(origin)).total_seconds() if first and origin else None,
                    "gap": gap,
                    "flags": frozenset(state["flags"]),
                    "prefix": state["prefix"],
                    "retries": state["retries"],
                }
            )
        state["last_call"] = at
        state["flags"] = set()
        state["context_at"] = None
        state["prefix"] = None
        state["retries"] = 0


def cause(call):
    flags = call["flags"]
    prefix = call["prefix"]
    if prefix and not prefix.get("first"):
        if prefix.get("systemChanged"):
            return "harness: system prompt changed"
        if prefix.get("toolsChanged"):
            return "harness: tools changed"
        if prefix.get("divergedAt") is not None:
            return f"harness: history rewritten at item {prefix['divergedAt']}" if "compaction" not in flags else "compaction"
    if call["gap"] is not None and call["gap"] > args.ttl_minutes:
        return "gap past cache TTL"
    if "compaction" in flags:
        return "compaction"
    tools = sorted(flag for flag in flags if flag.startswith("tool:"))
    if tools:
        return "|".join(tools)
    idle = sorted(flag for flag in flags if flag.startswith("after "))
    if idle:
        return "|".join(idle)
    if call["gap"] is None:
        return "first call seen"
    if prefix and not prefix.get("first"):
        return "provider: prefix unchanged, still missed"
    return "unknown (no prefix record)"


by_model = collections.defaultdict(list)
for call in calls:
    if call["input"] >= args.min_input and call["retries"] == 0:
        by_model[call["model"]].append(call)

for model, big in sorted(by_model.items(), key=lambda pair: -len(pair[1])):
    hits = [c for c in big if c["cached"] >= 0.5 * c["input"]]
    misses = [c for c in big if c["cached"] < 0.5 * c["input"]]
    partial = [c for c in misses if c["cached"] > 0.03 * c["input"]]
    after_edit = [c for c in big if any(flag.startswith("tool:") for flag in c["flags"])]
    edit_misses = [c for c in after_edit if c["cached"] < 0.5 * c["input"]]
    print(f"\n== {model}  ({len(big)} calls ≥ {args.min_input} input tokens, no retries)")
    print(f"  misses {len(misses)}/{len(big)} ({len(misses) / max(1, len(big)):.1%}); partial (3–50% cached) {len(partial)}")
    print(f"  after an edit tool: {len(edit_misses)}/{len(after_edit)} missed")
    ttft = lambda calls: percentiles([c["ttft"] for c in calls if c["ttft"] is not None])
    print(f"  TTFT hit        : {ttft(hits)}")
    print(f"  TTFT miss       : {ttft(misses)}")
    print(f"  TTFT after edit : {ttft(after_edit)}")
    causes = collections.Counter(cause(c) for c in misses)
    for name, count in causes.most_common():
        print(f"  {count:6} {name}")
    unbound = [c for c in big if (c["prefix"] or {}).get("unboundThinking")]
    if unbound:
        dropped = sum(c["prefix"]["unboundThinking"] for c in unbound)
        print(f"  thinking unbound by a prefix rewrite: {dropped} blocks across {len(unbound)} calls")
