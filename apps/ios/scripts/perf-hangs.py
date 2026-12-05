#!/usr/bin/env python3
"""Joins the hang watchdog's stalls to the main-thread stacks of an xctrace
Time Profiler recording, and writes them as a Markdown table.

    perf-hangs.py --trace scenario.trace --marks marks.json --stalls stalls.jsonl --out hangs.md

`stalls.jsonl` holds the app's `{"start": <seconds since 1970>, "ms": <duration>}`
lines, `marks.json` the scenario steps' `{"name", "at"}` starts from the fake
host. For each stall the main thread's samples in its window are folded into
one tree, and the heaviest path through it is the stall's dominant stack.
Writes `hangs.json` next to `--out` with every stall and its stack.
"""

import argparse
import bisect
import collections
import datetime
import json
import pathlib
import re
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET

APP = "RiverPilot"
FRAMES = 8
FRAME_CHARS = 110
APP_ENTRY = ("$main", "main_executable_dylib_entry_point")
HARNESS = (
    "XCTAutomationSupport",
    "XCTElementQuery",
    "__XCTPerformOnMainRunLoop",
    "_accessibilityInit",
    "_accessibilityBundlePrincipalClass",
)
SAMPLE_MS = 1


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--trace", type=pathlib.Path, required=True)
    parser.add_argument("--marks", type=pathlib.Path, required=True)
    parser.add_argument("--stalls", type=pathlib.Path, required=True)
    parser.add_argument("--out", type=pathlib.Path, required=True)
    parser.add_argument("--threshold-ms", type=int, default=100)
    parser.add_argument(
        "--dsym",
        type=pathlib.Path,
        help="folder of the build's .dSYM bundles, for app frames xctrace left raw",
    )
    args = parser.parse_args()

    marks = sorted(json.loads(args.marks.read_text()), key=lambda mark: mark["at"])
    steps = [mark for mark in marks if not mark["name"].startswith("paged-")]
    pages = next(
        (
            mark["name"].removeprefix("paged-")
            for mark in marks
            if mark["name"].startswith("paged-")
        ),
        "?",
    )
    stalls = [
        json.loads(line)
        for line in args.stalls.read_text().splitlines()
        if line.strip()
    ]
    stalls = [stall for stall in settled(stalls) if stall["ms"] >= args.threshold_ms]
    origin = steps[0]["at"] if steps else (stalls[0]["start"] if stalls else 0)

    notes = []
    samples, start = [], None
    try:
        toc = export(args.trace, toc=True)
        start = trace_start(toc)
        schemas = table_schemas(toc)
        notes.append(f"trace tables: {', '.join(sorted(set(schemas)))}")
        if "time-profile" in schemas:
            samples = main_thread_samples(args.trace, start, args.dsym, notes)
            notes.append(f"{len(samples)} main-thread samples of {APP}")
        else:
            notes.append("the trace has no time-profile table; stacks are empty")
        hang_tables = [schema for schema in schemas if "hang" in schema]
    except (subprocess.CalledProcessError, ET.ParseError, FileNotFoundError) as error:
        notes.append(f"could not read the trace: {error}")
        hang_tables = []

    if samples and steps:
        launch = next(
            (mark["at"] for mark in steps if mark["name"] == "cold-launch"), None
        )
        if launch is not None:
            notes.append(
                f"first {APP} main-thread sample {samples[0][0] - launch:+.2f} s after the cold-launch mark"
            )

    rows = []
    for stall in stalls:
        begin, end = stall["start"], stall["start"] + stall["ms"] / 1000
        inside = [stack for at, stack in samples if begin <= at <= end]
        path = heaviest(inside)
        rows.append(
            {
                "step": step_of(steps, begin),
                "start": begin,
                "offset": begin - origin,
                "ms": stall["ms"],
                "open": stall.get("open", False),
                "samples": len(inside),
                "kind": kind_of(inside, stall["ms"], profiled(samples, begin, end)),
                "app": app_frames(inside),
                "stack": path,
            }
        )
    rows.sort(key=lambda row: -row["ms"])
    counted = [row for row in rows if row["kind"] != "harness"]

    out = []
    out.append("# Main-thread stalls over 100 ms\n")
    out.append(
        f"{len(counted)} stalls, {sum(row['ms'] for row in counted)} ms in all, "
        f"besides {len(rows) - len(counted)} the UI test's own queries caused. "
        f"Load earlier pages: {pages}."
    )
    out.append(
        "Stall start is seconds after the cold-launch mark; a duration ending in + "
        "was still going when the app ended. Kind: `app` ran on the main thread, "
        "`off-cpu` had under a quarter of its time in samples (the main thread was "
        "blocked or descheduled), `harness` is XCUITest's accessibility work, left "
        "out of the totals, `unknown` has no profile covering it. App frames are the leaf-most app frame of each sample, "
        "by share of the stall's samples. Top frames are the dominant main-thread "
        "stack's, leaf first.\n"
    )
    for note in notes:
        out.append(f"- {note}")
    out.append("")
    out.append("## By step\n")
    out.append(
        "Main thread busy is the share of the step's time the main thread spent "
        "in Time Profiler samples.\n"
    )
    out.append("| step | seconds | main thread busy | stalls | total ms | longest ms |")
    out.append("|---|---|---|---|---|---|")
    by_step = collections.defaultdict(list)
    for row in counted:
        by_step[row["step"]].append(row["ms"])
    times = [at for at, _ in samples]
    for mark, after in zip(steps, steps[1:]):
        seconds = after["at"] - mark["at"]
        busy = bisect.bisect_left(times, after["at"]) - bisect.bisect_left(
            times, mark["at"]
        )
        busy = (
            f"{busy * SAMPLE_MS / 1000 / seconds:.0%}"
            if samples and seconds > 0
            else "-"
        )
        durations = by_step.get(mark["name"], [])
        out.append(
            f"| {mark['name']} | {seconds:.1f} | {busy} | {len(durations)} "
            f"| {sum(durations)} | {max(durations, default=0)} |"
        )
    out.append("")
    out.append("## Stalls, longest first\n")
    out.append(
        "| scenario step | stall start (s) | duration ms | samples | kind "
        "| app frames | top frames of the main-thread stack |"
    )
    out.append("|---|---|---|---|---|---|---|")
    for row in rows:
        duration = f"{row['ms']}{'+' if row['open'] else ''}"
        app = "; ".join(f"{short(name, APP)} {share:.0%}" for name, share in row["app"])
        app = app.replace("|", "\\|") or "-"
        out.append(
            f"| {row['step']} | {row['offset']:.2f} | {duration} | {row['samples']} "
            f"| {row['kind']} | {app} | {frames_cell(row['stack'])} |"
        )
    for path in sorted(args.stalls.parent.glob("freeze-*.txt")):
        out.append(
            f"\n## `sample` during the stall from {path.stem.removeprefix('freeze-')}\n"
        )
        out.append("The heaviest path of the main thread, leaf first:\n")
        out.extend(f"- {frame}" for frame in sampled_main_path(path.read_text()))
    for schema in hang_tables:
        out.append(f"\n## xctrace `{schema}`\n")
        out.extend(hang_rows(args.trace, schema, start, origin))
    args.out.write_text("\n".join(out) + "\n")
    args.out.with_name("hangs.json").write_text(json.dumps(rows, indent=1))
    print(f"{len(rows)} stalls -> {args.out}")


def settled(stalls):
    """One record per stall: its completed one when the watchdog wrote it,
    else the longest of the open ones it wrote while the stall went on. A
    stall the watchdog dropped, as one that spanned the app's suspension, is
    none."""
    dropped = {stall["start"] for stall in stalls if stall.get("dropped")}
    best = {}
    for stall in stalls:
        if stall["start"] in dropped:
            continue
        kept = best.get(stall["start"])
        if kept is None or (
            kept.get("open") and (not stall.get("open") or stall["ms"] > kept["ms"])
        ):
            best[stall["start"]] = stall
    return list(best.values())


def export(trace, toc=False, xpath=None):
    with tempfile.NamedTemporaryFile(suffix=".xml", delete=False) as handle:
        output = pathlib.Path(handle.name)
    command = [
        "xcrun",
        "xctrace",
        "export",
        "--input",
        str(trace),
        "--output",
        str(output),
    ]
    command += ["--toc"] if toc else ["--xpath", xpath]
    subprocess.run(command, check=True, stdout=subprocess.DEVNULL)
    return output


def trace_start(toc):
    root = ET.parse(toc).getroot()
    text = root.findtext(".//run[@number='1']/info/summary/start-date")
    if not text:
        sys.exit(f"{toc} names no start-date for run 1")
    return datetime.datetime.fromisoformat(text.replace("Z", "+00:00")).timestamp()


def table_schemas(toc):
    root = ET.parse(toc).getroot()
    return [
        table.get("schema") for table in root.iterfind(".//run[@number='1']/data/table")
    ]


def main_thread_samples(trace, start, dsym, notes):
    """Every sample of the app's main thread: (seconds since 1970, frames root first),
    with app addresses xctrace left raw resolved by atos from the dSYMs under `dsym`."""
    path = export(
        trace, xpath="/trace-toc/run[@number='1']/data/table[@schema='time-profile']"
    )
    known = {}
    loads = {}
    samples = []

    def value(element):
        key = element.get("ref") or element.get("id")
        return known.get(key)

    for _, element in ET.iterparse(path, events=("end",)):
        tag = element.tag
        if tag == "row":
            at = thread = stack = None
            for child in element:
                if child.tag == "sample-time":
                    at = value(child)
                elif child.tag == "thread":
                    thread = value(child)
                elif "backtrace" in child.tag:
                    stack = value(child)
            if at is not None and thread and thread[0] and stack:
                samples.append((start + at / 1e9, stack))
            element.clear()
            continue
        if element.get("id") is None:
            continue
        if tag == "sample-time":
            known[element.get("id")] = int(element.text or 0)
        elif tag == "process":
            known[element.get("id")] = element.get("fmt") or ""
        elif tag == "thread":
            process = (
                next((value(child) for child in element if child.tag == "process"), "")
                or ""
            )
            fmt = element.get("fmt") or ""
            main = fmt.startswith("Main Thread") and (
                process.startswith(f"{APP} (") or f"({APP}," in fmt
            )
            known[element.get("id")] = (main, fmt)
        elif tag == "binary":
            known[element.get("id")] = element.get("name") or ""
            if element.get("load-addr"):
                loads[element.get("name") or ""] = element.get("load-addr")
        elif tag == "frame":
            binary = (
                next((value(child) for child in element if child.tag == "binary"), "")
                or ""
            )
            known[element.get("id")] = (
                element.get("name") or element.get("addr") or "?",
                binary,
            )
        elif "backtrace" in tag:
            frames = [value(child) for child in element if child.tag == "frame"]
            known[element.get("id")] = tuple(
                reversed([frame for frame in frames if frame])
            )
    path.unlink()
    samples.sort(key=lambda sample: sample[0])
    names = resolve(samples, loads, dsym, notes)
    if not names:
        return samples
    stacks = {}
    for index, (at, stack) in enumerate(samples):
        if stack not in stacks:
            stacks[stack] = tuple(
                (names.get(frame, frame[0]), frame[1]) for frame in stack
            )
        samples[index] = (at, stacks[stack])
    return samples


def resolve(samples, loads, dsym, notes):
    """Names for the app frames xctrace left as raw addresses, keyed by (address, binary)."""
    raw = collections.defaultdict(set)
    for _, stack in samples:
        for name, binary in stack:
            if binary.startswith(APP) and name.startswith("0x"):
                raw[binary].add(name)
    names = {}
    for binary, addresses in raw.items():
        dwarf = (
            next(dsym.glob(f"*.dSYM/Contents/Resources/DWARF/{binary}"), None)
            if dsym
            else None
        )
        if binary not in loads or dwarf is None:
            notes.append(
                f"{len(addresses)} {binary} addresses stay raw: "
                f"load address {loads.get(binary, 'unknown')}, dSYM {dwarf or 'not found'}"
            )
            continue
        ordered = sorted(addresses)
        result = subprocess.run(
            ["xcrun", "atos", "-o", str(dwarf), "-l", loads[binary], *ordered],
            check=True,
            capture_output=True,
            text=True,
        )
        for address, line in zip(ordered, result.stdout.splitlines()):
            names[(address, binary)] = line.replace(f" (in {binary})", "").strip()
        notes.append(f"resolved {len(ordered)} {binary} addresses with atos")
    return names


def sampled_main_path(text, frames=FRAMES + 4):
    """The main thread's heaviest path in `sample` output, leaf first: from its
    thread line, each next line one level deeper, since `sample` lists the
    heaviest child of a frame first."""
    lines = text.splitlines()
    begin = next(
        (i for i, line in enumerate(lines) if "com.apple.main-thread" in line), None
    )
    if begin is None:
        return ["(no main thread in the sample)"]
    path, depth = [], None
    for line in lines[begin + 1 :]:
        found = re.search(r"\d+ (.*)", line)
        if not found:
            break
        level = found.start()
        if depth is not None and level <= depth:
            break
        depth = level
        frame = re.sub(r"\s*\[0x[0-9a-f]+(,0x[0-9a-f]+)*\]", "", found.group(1)).strip()
        path.append(f"`{frame[:FRAME_CHARS]}`")
    return list(reversed(path))[:frames]


def heaviest(stacks):
    """The path from the root that takes the most samples at every fork, root first."""
    path = []
    while True:
        depth = len(path)
        children = collections.Counter(
            stack[depth] for stack in stacks if len(stack) > depth
        )
        if not children:
            return path
        frame, _ = children.most_common(1)[0]
        path.append(frame)
        stacks = [
            stack for stack in stacks if len(stack) > depth and stack[depth] == frame
        ]


def step_of(steps, at):
    current = "before-first-mark"
    for mark in steps:
        if mark["at"] <= at:
            current = mark["name"]
    return current


def profiled(samples, begin, end):
    """Whether the main thread's samples cover the window: a trace that failed
    to export, or ended before the stall, says nothing about it."""
    return bool(samples) and samples[0][0] <= begin and end <= samples[-1][0]


def kind_of(stacks, ms, covered):
    """What a stall was. A stall its samples barely cover stays in the totals
    whatever those samples show: they cannot say what took the rest. It is
    the UI test's own work only when most of its samples are."""
    if not covered:
        return "unknown"
    if len(stacks) * SAMPLE_MS < ms / 4:
        return "off-cpu"
    harness = sum(1 for stack in stacks if any(is_harness(frame) for frame in stack))
    return "harness" if harness * 2 > len(stacks) else "app"


def is_harness(frame):
    name, binary = frame
    return any(mark in name or mark in binary for mark in HARNESS)


def is_app(frame):
    name, binary = frame
    return binary.startswith(APP) and not any(entry in name for entry in APP_ENTRY)


def app_frames(stacks, top=3):
    """The leaf-most app frame of each sample, as (name, share of samples)."""
    if not stacks:
        return []
    leaves = collections.Counter()
    for stack in stacks:
        frame = next((frame for frame in reversed(stack) if is_app(frame)), None)
        if frame:
            leaves[frame[0]] += 1
    return [(name, count / len(stacks)) for name, count in leaves.most_common(top)]


def frames_cell(path):
    if not path:
        return "(no samples)"
    leaf_first = list(reversed(path))
    shown = [short(name, binary) for name, binary in leaf_first[:FRAMES]]
    return " ← ".join(shown).replace("|", "\\|")


def short(name, binary):
    name = re.sub(r"\s+", " ", name)
    if len(name) > FRAME_CHARS:
        name = name[: FRAME_CHARS - 1] + "…"
    return f"`{name}`" + (" (app)" if binary.startswith(APP) else "")


def hang_rows(trace, schema, start, origin):
    path = export(
        trace, xpath=f"/trace-toc/run[@number='1']/data/table[@schema='{schema}']"
    )
    root = ET.parse(path).getroot()
    path.unlink()
    known = {
        element.get("id"): element.get("fmt") or (element.text or "")
        for element in root.iter()
        if element.get("id")
    }
    columns = [col.findtext("mnemonic") for col in root.iter("col")]
    lines = ["| " + " | ".join(columns) + " |", "|" + "---|" * len(columns)]
    for row in root.iter("row"):
        cells = []
        for child in row:
            text = (
                child.get("fmt")
                or known.get(child.get("ref"), "")
                or (child.text or "")
            )
            cells.append(str(text).replace("|", "\\|")[:FRAME_CHARS])
        lines.append("| " + " | ".join(cells) + " |")
    if start is not None:
        lines.append(
            f"\nTimes are from the trace start, {start - origin:+.2f} s from the cold-launch mark."
        )
    return lines


if __name__ == "__main__":
    main()
