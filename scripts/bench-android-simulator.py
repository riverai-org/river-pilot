#!/usr/bin/env python3
"""Before-vs-After benchmark harness for River Pilot's Android simulator driver.

Compiles two real `simulator_bench_driver` binaries:
  - `before`: built from `--baseline-ref` (default `origin/main`) in a temporary
    detached git worktree so every baseline call executes the unmodified pre-change
    `river-pilot-core` implementation.
  - `after`: built from the current checkout (`HEAD` / working tree).

Installs the multi-screen ground-truth fixture APK onto a dedicated unbooted local
Android Emulator (`android:<AVD>`), runs interleaved micro-benchmarks (M1..M4) and
5 multi-step ground-truth scenarios (T1..T5), and writes JSON + Markdown scorecards
with every delta computed from measured/modeled values.
"""

from __future__ import annotations

import argparse
import collections
import contextlib
import json
import math
import os
import re
import shutil
import socket as pysock
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path
from typing import Any

UNICODE_SAMPLE = "River Pilot 🚀 café 日本語"
ASCII_64 = "RiverPilotBench_0123456789_ABCDEFGHIJKLMNOPQRSTUVWXYZ_abcdefghij"
VISION_MAX_LONG_PX = 2048.0
VISION_MAX_SHORT_PX = 768.0
VISION_TILE_PX = 512.0
M3_WARMUPS = 5
MIN_ADB_DEVICE_COLS = 2

SCENARIO_MARKERS = {
    "m1": ":id/bench_switch",
    "t1": ":id/sw_wifi",
    "t2": ":id/orders_list",
    "t3": ":id/input_name",
    "t4": ":id/unicode_input",
    "t5": ":id/archive_btn",
}


def percentile(sorted_vals: list[float], pct: float) -> float:
    if not sorted_vals:
        return 0.0
    if len(sorted_vals) == 1:
        return sorted_vals[0]
    rank = (pct / 100.0) * (len(sorted_vals) - 1)
    lo = math.floor(rank)
    hi = math.ceil(rank)
    if lo == hi:
        return sorted_vals[lo]
    weight = rank - lo
    return sorted_vals[lo] * (1.0 - weight) + sorted_vals[hi] * weight


def pct_delta(before_val: float, after_val: float) -> float:
    if before_val <= 0:
        return 0.0
    return round(((after_val - before_val) / before_val) * 100.0, 1)


def fmt_pct_delta(before_val: float, after_val: float) -> str:
    delta = pct_delta(before_val, after_val)
    sign = "+" if delta > 0 else ""
    return f"{sign}{delta:.1f}%"


def estimate_text_tokens(payload: Any) -> int:
    serialized = (
        payload if isinstance(payload, str) else json.dumps(payload, ensure_ascii=False)
    )
    return max(1, (len(serialized.encode("utf-8")) + 3) // 4)


def estimate_vision_tokens(width_px: int, height_px: int) -> int:
    """Modeled high-detail vision token estimate (512px tiles after standard resize)."""
    if width_px <= 0 or height_px <= 0:
        return 0
    w, h = float(width_px), float(height_px)
    longest = max(w, h)
    if longest > VISION_MAX_LONG_PX:
        scale = VISION_MAX_LONG_PX / longest
        w *= scale
        h *= scale
    shortest = min(w, h)
    if shortest > VISION_MAX_SHORT_PX:
        scale = VISION_MAX_SHORT_PX / shortest
        w *= scale
        h *= scale
    tiles_x = math.ceil(w / VISION_TILE_PX)
    tiles_y = math.ceil(h / VISION_TILE_PX)
    return 85 + 170 * (tiles_x * tiles_y)


class DriverClient:
    def __init__(self, binary: Path) -> None:
        self.proc = subprocess.Popen(  # noqa: S603
            [str(binary)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
        )
        self._stderr_tail: collections.deque[str] = collections.deque(maxlen=200)
        self._stderr_thread = threading.Thread(
            target=self._drain_stderr, name="bench-driver-stderr", daemon=True
        )
        self._stderr_thread.start()

    def _drain_stderr(self) -> None:
        if self.proc.stderr is None:
            return
        with contextlib.suppress(OSError, ValueError):
            for line in self.proc.stderr:
                self._stderr_tail.append(line)

    def call(self, payload: dict[str, Any]) -> dict[str, Any]:
        assert self.proc.stdin is not None
        assert self.proc.stdout is not None
        self.proc.stdin.write(json.dumps(payload, ensure_ascii=False) + "\n")
        self.proc.stdin.flush()
        line = self.proc.stdout.readline()
        if not line:
            self._stderr_thread.join(timeout=1.0)
            stderr = "".join(self._stderr_tail)
            msg = f"simulator_bench_driver exited unexpectedly: {stderr}"
            raise RuntimeError(msg)
        return json.loads(line)

    def close(self) -> None:
        if self.proc.stdin:
            with contextlib.suppress(OSError):
                self.proc.stdin.close()
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()


def find_sdk() -> Path:
    for var in ("ANDROID_HOME", "ANDROID_SDK_ROOT"):
        val = os.environ.get(var)
        if val and Path(val).is_dir():
            return Path(val)
    mac = Path.home() / "Library/Android/sdk"
    if mac.is_dir():
        return mac
    linux = Path.home() / "Android/Sdk"
    if linux.is_dir():
        return linux
    msg = "Android SDK not found; set ANDROID_HOME"
    raise RuntimeError(msg)


def adb_cmd(
    adb: Path, serial: str, *args: str, check: bool = True
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(  # noqa: S603
        [str(adb), "-s", serial, *args],
        text=True,
        capture_output=True,
        check=check,
        timeout=30,
    )


def read_ground_truth(adb: Path, serial: str, pkg: str) -> dict[str, Any]:
    res = adb_cmd(
        adb,
        serial,
        "shell",
        "run-as",
        pkg,
        "cat",
        "files/bench_state.json",
        check=False,
    )
    if res.returncode != 0 or not res.stdout.strip():
        return {"passed": False, "detail": ""}
    try:
        return json.loads(res.stdout.strip())
    except json.JSONDecodeError:
        return {"passed": False, "detail": res.stdout.strip()}


def wait_for_scenario(
    after_driver: DriverClient, udid: str, scenario: str, pkg: str
) -> None:
    after_driver.call(
        {"action": "open_url", "udid": udid, "url": f"riverbench://{scenario}"}
    )
    marker = SCENARIO_MARKERS.get(scenario, "")
    deadline = time.monotonic() + 5.0
    while time.monotonic() < deadline:
        snap = after_driver.call(
            {"action": "inspect", "udid": udid, "interactive_only": True}
        )
        if (
            snap.get("ok")
            and snap["result"].get("foregroundApp") == pkg
            and (
                not marker
                or any(
                    (e.get("resourceId") or "").endswith(marker)
                    for e in snap["result"].get("elements", [])
                )
            )
        ):
            return
        time.sleep(0.08)


def verify_live_security_and_target_guards(
    adb: Path, serial: str, after_driver: DriverClient, udid: str, pkg: str
) -> None:
    """Verifies on real ART that argv holds no secret, rogue sockets get 0 bytes, and non-editable
    or missing paste targets fail closed without mutating the currently focused field."""
    wait_for_scenario(after_driver, udid, "t4", pkg)
    snap = after_driver.call(
        {"action": "inspect", "udid": udid, "interactive_only": True}
    )
    assert snap.get("ok"), snap

    seed = after_driver.call(
        {
            "action": "type",
            "udid": udid,
            "resource_id": "unicode_input",
            "text": "KEEP_SAFE",
            "clear": True,
        }
    )
    assert seed.get("ok"), seed
    wrong_target = after_driver.call(
        {
            "action": "type",
            "udid": udid,
            "resource_id": "save_unicode_btn",
            "text": "OVERWRITE_BUG",
            "clear": True,
        }
    )
    assert not wrong_target.get("ok"), (
        f"pasting onto non-editable Button must fail: {wrong_target}"
    )
    after_check = after_driver.call(
        {"action": "inspect", "udid": udid, "interactive_only": True}
    )
    field = next(
        e
        for e in after_check["result"]["elements"]
        if e.get("resourceId", "").endswith(":id/unicode_input")
    )
    assert field.get("value") == "KEEP_SAFE", (
        f"unrelated focused field was mutated: {field}"
    )

    ps_out = adb_cmd(
        adb,
        serial,
        "shell",
        "ps -A -w -o ARGS | grep ai.river.pilot.simulator.a11y.Main",
        check=False,
    ).stdout
    assert "ai.river.pilot.simulator.a11y.Main" in ps_out, (
        f"helper not in ps: {ps_out!r}"
    )
    assert not re.findall(r"\b[0-9a-fA-F]{64}\b", ps_out), (
        f"secret leaked in argv: {ps_out!r}"
    )

    unix_out = adb_cmd(
        adb, serial, "shell", "grep '@river-pilot-a11y-' /proc/net/unix", check=False
    ).stdout
    m = re.search(r"@(river-pilot-a11y-[0-9a-f]+)", unix_out) or re.search(
        r"(river-pilot-a11y-[0-9a-f]{32})", ps_out
    )
    assert m, f"could not parse socket name from unix={unix_out!r} ps={ps_out!r}"
    sock_name = m.group(1)

    adb_port = int(os.environ.get("ANDROID_ADB_SERVER_PORT", "5037"))
    with pysock.create_connection(("127.0.0.1", adb_port), timeout=5.0) as s:
        for svc in (f"host:transport:{serial}", f"localabstract:{sock_name}"):
            b = svc.encode("utf-8")
            s.sendall(f"{len(b):04x}".encode("ascii") + b)
            status = s.recv(4)
            assert status == b"OKAY", f"ADB status {status!r} on {svc!r}"
        bad = b'{"op":"tree"}'
        s.sendall(len(bad).to_bytes(4, "big") + bad)
        leaked = s.recv(64)
        assert leaked == b"", (
            f"unauthenticated abstract socket leaked {len(leaked)} bytes!"
        )


def run_micro_benchmarks(
    before_driver: DriverClient,
    after_driver: DriverClient,
    adb: Path,
    serial: str,
    udid: str,
    pkg: str,
    warmups: int,
    iterations: int,
) -> dict[str, Any]:
    wait_for_scenario(after_driver, udid, "m1", pkg)
    after_driver.call({"action": "release_a11y", "udid": udid})

    cold_inspect = after_driver.call({"action": "inspect", "udid": udid})
    assert cold_inspect["ok"], cold_inspect
    cold_ms = cold_inspect["ms"]

    shot_ms: list[float] = []
    shot_bytes: list[int] = []
    shot_est_tokens: list[int] = []

    warm_inspect_ms: list[float] = []
    warm_inspect_bytes: list[int] = []
    warm_inspect_est_tokens: list[int] = []

    diff_inspect_ms: list[float] = []
    diff_inspect_bytes: list[int] = []
    diff_inspect_est_tokens: list[int] = []

    before_step_ms: list[float] = []
    after_step_ms: list[float] = []

    base_tree = cold_inspect["result"]
    sw_el = next(
        e
        for e in base_tree["elements"]
        if e.get("resourceId", "").endswith(":id/bench_switch")
    )
    sw_cx = sw_el["bounds"]["x"] + sw_el["bounds"]["width"] * 0.5
    sw_cy = sw_el["bounds"]["y"] + sw_el["bounds"]["height"] * 0.5

    for i in range(warmups + iterations):
        record = i >= warmups

        r_shot = before_driver.call({"action": "screenshot", "udid": udid})
        assert r_shot["ok"], r_shot
        img_path = Path(r_shot["result"]["path"])
        size_b = img_path.stat().st_size
        v_tok = estimate_vision_tokens(
            r_shot["result"]["width"], r_shot["result"]["height"]
        )
        img_path.unlink(missing_ok=True)

        r_insp = after_driver.call(
            {"action": "inspect", "udid": udid, "interactive_only": True}
        )
        assert r_insp["ok"], r_insp
        insp_json = json.dumps(r_insp["result"], ensure_ascii=False)
        ihash = r_insp["result"]["interactionHash"]

        t0 = time.perf_counter()
        r_tap_sel = after_driver.call(
            {
                "action": "tap",
                "udid": udid,
                "resource_id": "bench_switch",
                "if_interaction": ihash,
            }
        )
        assert r_tap_sel["ok"], r_tap_sel
        r_diff = after_driver.call(
            {"action": "inspect", "udid": udid, "interactive_only": True, "diff": True}
        )
        assert r_diff["ok"], r_diff
        a_step = (time.perf_counter() - t0) * 1000.0
        diff_json = json.dumps(r_diff["result"], ensure_ascii=False)

        t1 = time.perf_counter()
        s_pre = before_driver.call({"action": "screenshot", "udid": udid})
        assert s_pre["ok"], s_pre
        Path(s_pre["result"]["path"]).unlink(missing_ok=True)
        r_tap_xy = before_driver.call(
            {"action": "tap", "udid": udid, "x": sw_cx, "y": sw_cy}
        )
        assert r_tap_xy["ok"], r_tap_xy
        s_post = before_driver.call({"action": "screenshot", "udid": udid})
        assert s_post["ok"], s_post
        Path(s_post["result"]["path"]).unlink(missing_ok=True)
        b_step = (time.perf_counter() - t1) * 1000.0

        if record:
            shot_ms.append(r_shot["ms"])
            shot_bytes.append(size_b)
            shot_est_tokens.append(v_tok + estimate_text_tokens(r_shot["result"]))

            warm_inspect_ms.append(r_insp["ms"])
            warm_inspect_bytes.append(len(insp_json.encode("utf-8")))
            warm_inspect_est_tokens.append(estimate_text_tokens(insp_json))

            diff_inspect_ms.append(r_diff["ms"])
            diff_inspect_bytes.append(len(diff_json.encode("utf-8")))
            diff_inspect_est_tokens.append(estimate_text_tokens(diff_json))

            before_step_ms.append(b_step)
            after_step_ms.append(a_step)

    wait_for_scenario(after_driver, udid, "t4", pkg)
    before_ascii_ms: list[float] = []
    after_ascii_ms: list[float] = []
    before_unicode_passes = 0
    unicode_paste_ms: list[float] = []
    unicode_verified = 0
    m3_measured = 15
    for i in range(M3_WARMUPS + m3_measured):
        # Executes the genuine unmodified baseline binary for `before`!
        r_b_ascii = before_driver.call(
            {"action": "type", "udid": udid, "text": ASCII_64}
        )
        assert r_b_ascii["ok"], r_b_ascii
        r_b_uni = before_driver.call(
            {"action": "type", "udid": udid, "text": UNICODE_SAMPLE}
        )
        r_a_ascii = after_driver.call(
            {"action": "type", "udid": udid, "text": ASCII_64}
        )
        assert r_a_ascii["ok"], r_a_ascii
        r_a_uni = after_driver.call(
            {
                "action": "type",
                "udid": udid,
                "resource_id": "unicode_input",
                "text": UNICODE_SAMPLE,
                "clear": True,
            }
        )
        assert r_a_uni["ok"], r_a_uni
        if i >= M3_WARMUPS:
            before_ascii_ms.append(r_b_ascii["ms"])
            after_ascii_ms.append(r_a_ascii["ms"])
            if r_b_uni.get("ok"):
                before_unicode_passes += 1
            unicode_paste_ms.append(r_a_uni["ms"])
            if r_a_uni["result"].get("verified"):
                unicode_verified += 1

    release_ms: list[float] = []
    uiauto_conflicts = 0
    m4_runs = 10
    for _ in range(m4_runs):
        insp = after_driver.call(
            {"action": "inspect", "udid": udid, "interactive_only": True}
        )
        assert insp["ok"], insp
        rel = after_driver.call({"action": "release_a11y", "udid": udid})
        assert rel["ok"], rel
        assert rel["result"]["wasConnected"] is True, rel
        release_ms.append(rel["ms"])
        dump = adb_cmd(
            adb,
            serial,
            "shell",
            "uiautomator",
            "dump",
            "/sdcard/rp_bench_dump.xml",
            check=False,
        )
        if dump.returncode != 0 or "UI hierchary dumped" not in (
            dump.stdout + dump.stderr
        ):
            uiauto_conflicts += 1
    adb_cmd(adb, serial, "shell", "rm", "-f", "/sdcard/rp_bench_dump.xml", check=False)

    def stats(vals: list[float]) -> dict[str, float]:
        s = sorted(vals)
        return {
            "p50": round(percentile(s, 50), 2),
            "p95": round(percentile(s, 95), 2),
            "mean": round(statistics.mean(s), 2),
        }

    return {
        "m1_read_150_node_screen": {
            "before_screenshot": {
                "latency_ms": stats(shot_ms),
                "measured_bytes_p50": round(
                    percentile(sorted([float(x) for x in shot_bytes]), 50)
                ),
                "estimated_tokens_p50": round(
                    percentile(sorted([float(x) for x in shot_est_tokens]), 50)
                ),
            },
            "after_cold_first_inspect_ms": round(cold_ms, 2),
            "after_warm_inspect": {
                "latency_ms": stats(warm_inspect_ms),
                "measured_bytes_p50": round(
                    percentile(sorted([float(x) for x in warm_inspect_bytes]), 50)
                ),
                "estimated_tokens_p50": round(
                    percentile(sorted([float(x) for x in warm_inspect_est_tokens]), 50)
                ),
            },
            "after_diff_inspect": {
                "latency_ms": stats(diff_inspect_ms),
                "measured_bytes_p50": round(
                    percentile(sorted([float(x) for x in diff_inspect_bytes]), 50)
                ),
                "estimated_tokens_p50": round(
                    percentile(sorted([float(x) for x in diff_inspect_est_tokens]), 50)
                ),
            },
        },
        "m2_act_and_verify_step_ms": {
            "before_screenshot_tap_screenshot": stats(before_step_ms),
            "after_selector_tap_plus_diff": stats(after_step_ms),
        },
        "m3_typing": {
            "before_ascii_64_ms": stats(before_ascii_ms),
            "after_ascii_64_ms": stats(after_ascii_ms),
            "before_unicode_pass_rate": f"{before_unicode_passes}/{m3_measured}",
            "after_unicode_paste_ms": stats(unicode_paste_ms),
            "after_unicode_verified_rate": f"{unicode_verified}/{m3_measured}",
        },
        "m4_uiautomation_slot_release": {
            "release_a11y_ms": stats(release_ms),
            "post_release_uiautomator_conflicts": f"{uiauto_conflicts}/{m4_runs}",
        },
    }


class RunTracker:
    """Separates measured simulator tool execution metrics from modeled LLM turn/token estimates."""

    def __init__(self, driver: DriverClient, udid: str) -> None:
        self.driver = driver
        self.udid = udid
        self.measured_calls = 0
        self.measured_tool_ms = 0.0
        self.measured_bytes = 0
        self.estimated_turns = 0
        self.estimated_tokens = 0

    def screenshot_step(self) -> dict[str, Any]:
        self.measured_calls += 1
        self.estimated_turns += 2
        res = self.driver.call({"action": "screenshot", "udid": self.udid})
        self.measured_tool_ms += res["ms"]
        assert res["ok"], res
        out = res["result"]
        img_path = Path(out["path"])
        img_bytes = img_path.stat().st_size
        img_path.unlink(missing_ok=True)
        self.measured_bytes += img_bytes
        self.estimated_tokens += estimate_text_tokens(out) + estimate_vision_tokens(
            out["width"], out["height"]
        )
        return out

    def inspect_step(
        self, *, interactive_only: bool = True, diff: bool = False
    ) -> dict[str, Any]:
        self.measured_calls += 1
        self.estimated_turns += 1
        res = self.driver.call(
            {
                "action": "inspect",
                "udid": self.udid,
                "interactive_only": interactive_only,
                "diff": diff,
            }
        )
        self.measured_tool_ms += res["ms"]
        assert res["ok"], res
        raw_bytes = len(json.dumps(res["result"], ensure_ascii=False).encode("utf-8"))
        self.measured_bytes += raw_bytes
        self.estimated_tokens += estimate_text_tokens(res["result"])
        return res["result"]

    def act_step(
        self, payload: dict[str, Any], *, allow_fail: bool = False
    ) -> dict[str, Any]:
        self.measured_calls += 1
        self.estimated_turns += 1
        req = {"udid": self.udid, **payload}
        res = self.driver.call(req)
        self.measured_tool_ms += res["ms"]
        self.measured_bytes += len(json.dumps(res, ensure_ascii=False).encode("utf-8"))
        self.estimated_tokens += estimate_text_tokens(req) + estimate_text_tokens(res)
        for _ in range(3):
            if (
                res.get("ok")
                or allow_fail
                or "stale_interaction:" not in res.get("error", "")
            ):
                break
            marker = "fresh snapshot: "
            err_msg = res["error"]
            if marker not in err_msg:
                break
            time.sleep(0.12)
            fresh = json.loads(err_msg.split(marker, 1)[1])
            req["if_interaction"] = fresh["interactionHash"]
            self.measured_calls += 1
            self.estimated_turns += 1
            res = self.driver.call(req)
            self.measured_tool_ms += res["ms"]
            self.measured_bytes += len(
                json.dumps(res, ensure_ascii=False).encode("utf-8")
            )
            self.estimated_tokens += estimate_text_tokens(req) + estimate_text_tokens(
                res
            )
        if not allow_fail:
            assert res["ok"], res
        return res

    def record(self, *, passed: bool, wall_ms: float) -> dict[str, Any]:
        return {
            "passed": passed,
            "measured_wall_ms": round(wall_ms, 2),
            "measured_tool_ms": round(self.measured_tool_ms, 2),
            "measured_calls": self.measured_calls,
            "measured_bytes": self.measured_bytes,
            "estimated_turns": self.estimated_turns,
            "estimated_tokens": self.estimated_tokens,
        }


def calibrate_layout_coords(
    after_driver: DriverClient, adb: Path, serial: str, udid: str, pkg: str
) -> dict[str, Any]:
    wait_for_scenario(after_driver, udid, "t1", pkg)
    s1 = after_driver.call(
        {"action": "inspect", "udid": udid, "interactive_only": True}
    )["result"]
    wifi_b = next(
        e["bounds"]
        for e in s1["elements"]
        if e.get("resourceId", "").endswith(":id/sw_wifi")
    )
    crash_b = next(
        e["bounds"]
        for e in s1["elements"]
        if e.get("resourceId", "").endswith(":id/sw_crash")
    )

    wait_for_scenario(after_driver, udid, "t2", pkg)
    screen = after_driver.call(
        {"action": "inspect", "udid": udid, "interactive_only": True}
    )["result"]["screen"]
    w_pt, h_pt = screen["widthPt"], screen["heightPt"]
    swipes_to_28 = 0
    row28_b = None
    for n in range(1, 13):
        after_driver.call(
            {
                "action": "swipe",
                "udid": udid,
                "x1": w_pt * 0.5,
                "y1": h_pt * 0.78,
                "x2": w_pt * 0.5,
                "y2": h_pt * 0.25,
                "duration": 0.55,
            }
        )
        time.sleep(0.35)
        q = after_driver.call(
            {"action": "inspect", "udid": udid, "query": "Order #28"}
        )["result"]
        if q["elements"]:
            swipes_to_28 = n
            row28_b = q["elements"][0]["bounds"]
            break
    assert row28_b is not None, "could not calibrate Order #28 scroll offset"

    wait_for_scenario(after_driver, udid, "t3", pkg)
    s3 = after_driver.call(
        {"action": "inspect", "udid": udid, "interactive_only": True}
    )["result"]
    if s3.get("keyboardShown"):
        adb_cmd(adb, serial, "shell", "input", "keyevent", "KEYCODE_BACK", check=False)
        time.sleep(0.2)
        s3 = after_driver.call(
            {"action": "inspect", "udid": udid, "interactive_only": True}
        )["result"]
    f_name = next(
        e["bounds"]
        for e in s3["elements"]
        if e.get("resourceId", "").endswith(":id/input_name")
    )
    f_role = next(
        e["bounds"]
        for e in s3["elements"]
        if e.get("resourceId", "").endswith(":id/input_role")
    )
    f_team = next(
        e["bounds"]
        for e in s3["elements"]
        if e.get("resourceId", "").endswith(":id/input_team")
    )
    f_sub = next(
        e["bounds"]
        for e in s3["elements"]
        if e.get("resourceId", "").endswith(":id/submit_profile_btn")
    )

    wait_for_scenario(after_driver, udid, "t5", pkg)
    s5 = after_driver.call(
        {"action": "inspect", "udid": udid, "interactive_only": True}
    )["result"]
    arch_b = next(
        e["bounds"]
        for e in s5["elements"]
        if e.get("resourceId", "").endswith(":id/archive_btn")
    )
    after_driver.call(
        {
            "action": "tap",
            "udid": udid,
            "x": arch_b["x"] + arch_b["width"] * 0.5,
            "y": arch_b["y"] + arch_b["height"] * 0.5,
        }
    )
    time.sleep(0.2)
    dlg = after_driver.call(
        {"action": "inspect", "udid": udid, "query": "Confirm Archive"}
    )["result"]
    confirm_b = next(e["bounds"] for e in dlg["elements"] if e.get("role") == "button")
    # Release helper so `before` runs with zero active UiAutomation helper!
    after_driver.call({"action": "release_a11y", "udid": udid})

    return {
        "wifi_xy": (
            wifi_b["x"] + wifi_b["width"] * 0.5,
            wifi_b["y"] + wifi_b["height"] * 0.5,
        ),
        "crash_xy": (
            crash_b["x"] + crash_b["width"] * 0.5,
            crash_b["y"] + crash_b["height"] * 0.5,
        ),
        "w_pt": w_pt,
        "h_pt": h_pt,
        "swipes_to_28": swipes_to_28,
        "row28_xy": (
            row28_b["x"] + row28_b["width"] * 0.5,
            row28_b["y"] + row28_b["height"] * 0.5,
        ),
        "name_xy": (f_name["x"] + 40, f_name["y"] + f_name["height"] * 0.5),
        "role_xy": (f_role["x"] + 40, f_role["y"] + f_role["height"] * 0.5),
        "team_xy": (f_team["x"] + 40, f_team["y"] + f_team["height"] * 0.5),
        "sub_xy": (
            f_sub["x"] + f_sub["width"] * 0.5,
            f_sub["y"] + f_sub["height"] * 0.5,
        ),
        "arch_xy": (
            arch_b["x"] + arch_b["width"] * 0.5,
            arch_b["y"] + arch_b["height"] * 0.5,
        ),
        "confirm_xy": (
            confirm_b["x"] + confirm_b["width"] * 0.5,
            confirm_b["y"] + confirm_b["height"] * 0.5,
        ),
    }


def run_task_scenarios(
    before_driver: DriverClient,
    after_driver: DriverClient,
    adb: Path,
    serial: str,
    udid: str,
    pkg: str,
    trials: int,
) -> dict[str, Any]:
    coords = calibrate_layout_coords(after_driver, adb, serial, udid, pkg)
    scenarios = ["t1", "t2", "t3", "t4", "t5"]
    results: dict[str, Any] = {
        "before": {s: [] for s in scenarios},
        "after": {s: [] for s in scenarios},
    }

    for _trial in range(trials):
        # T1 Before (runs entirely on unmodified baseline binary!)
        wait_for_scenario(after_driver, udid, "t1", pkg)
        after_driver.call({"action": "release_a11y", "udid": udid})
        t0 = time.perf_counter()
        bt = RunTracker(before_driver, udid)
        bt.screenshot_step()
        bt.act_step(
            {"action": "tap", "x": coords["wifi_xy"][0], "y": coords["wifi_xy"][1]}
        )
        bt.screenshot_step()
        bt.act_step(
            {"action": "tap", "x": coords["crash_xy"][0], "y": coords["crash_xy"][1]}
        )
        bt.screenshot_step()
        results["before"]["t1"].append(
            bt.record(
                passed=bool(read_ground_truth(adb, serial, pkg).get("passed")),
                wall_ms=(time.perf_counter() - t0) * 1000.0,
            )
        )

        # T1 After
        wait_for_scenario(after_driver, udid, "t1", pkg)
        t0 = time.perf_counter()
        at = RunTracker(after_driver, udid)
        s = at.inspect_step(interactive_only=False)
        at.act_step(
            {
                "action": "tap",
                "resource_id": "sw_wifi",
                "if_interaction": s["interactionHash"],
            }
        )
        d1 = at.inspect_step(interactive_only=False, diff=True)
        at.act_step(
            {
                "action": "tap",
                "resource_id": "sw_crash",
                "if_interaction": d1["interactionHash"],
            }
        )
        at.inspect_step(interactive_only=False, diff=True)
        results["after"]["t1"].append(
            at.record(
                passed=bool(read_ground_truth(adb, serial, pkg).get("passed")),
                wall_ms=(time.perf_counter() - t0) * 1000.0,
            )
        )

        # T2 Before (baseline binary)
        wait_for_scenario(after_driver, udid, "t2", pkg)
        after_driver.call({"action": "release_a11y", "udid": udid})
        t0 = time.perf_counter()
        bt = RunTracker(before_driver, udid)
        bt.screenshot_step()
        for _ in range(coords["swipes_to_28"]):
            bt.act_step(
                {
                    "action": "swipe",
                    "x1": coords["w_pt"] * 0.5,
                    "y1": coords["h_pt"] * 0.78,
                    "x2": coords["w_pt"] * 0.5,
                    "y2": coords["h_pt"] * 0.25,
                    "duration": 0.55,
                }
            )
            time.sleep(0.35)
            bt.screenshot_step()
        bt.act_step(
            {"action": "tap", "x": coords["row28_xy"][0], "y": coords["row28_xy"][1]}
        )
        bt.screenshot_step()
        results["before"]["t2"].append(
            bt.record(
                passed=bool(read_ground_truth(adb, serial, pkg).get("passed")),
                wall_ms=(time.perf_counter() - t0) * 1000.0,
            )
        )

        # T2 After
        wait_for_scenario(after_driver, udid, "t2", pkg)
        t0 = time.perf_counter()
        at = RunTracker(after_driver, udid)
        s = at.inspect_step(interactive_only=True)
        for _ in range(12):
            if any(
                "Order #28" in (e.get("label") or "") for e in s.get("elements", [])
            ):
                at.act_step(
                    {
                        "action": "tap",
                        "target_text": "Order #28",
                        "if_interaction": s["interactionHash"],
                    }
                )
                at.inspect_step(interactive_only=False)
                break
            at.act_step(
                {
                    "action": "swipe",
                    "resource_id": "orders_list",
                    "swipe_direction": "up",
                    "duration": 0.55,
                }
            )
            time.sleep(0.35)
            s = at.inspect_step(interactive_only=True)
        results["after"]["t2"].append(
            at.record(
                passed=bool(read_ground_truth(adb, serial, pkg).get("passed")),
                wall_ms=(time.perf_counter() - t0) * 1000.0,
            )
        )

        # T3 Before (baseline binary)
        wait_for_scenario(after_driver, udid, "t3", pkg)
        after_driver.call({"action": "release_a11y", "udid": udid})
        t0 = time.perf_counter()
        bt = RunTracker(before_driver, udid)
        bt.screenshot_step()
        bt.act_step(
            {"action": "tap", "x": coords["name_xy"][0], "y": coords["name_xy"][1]}
        )
        bt.act_step({"action": "type", "text": "Alice"})
        bt.act_step(
            {"action": "tap", "x": coords["role_xy"][0], "y": coords["role_xy"][1]}
        )
        bt.act_step({"action": "type", "text": "Engineer"})
        bt.act_step(
            {"action": "tap", "x": coords["team_xy"][0], "y": coords["team_xy"][1]}
        )
        bt.act_step({"action": "type", "text": "Android"})
        bt.screenshot_step()
        bt.act_step(
            {"action": "tap", "x": coords["sub_xy"][0], "y": coords["sub_xy"][1]}
        )
        bt.screenshot_step()
        if not read_ground_truth(adb, serial, pkg).get("passed"):
            bt.act_step({"action": "button", "button": "back"})
            time.sleep(0.3)
            bt.screenshot_step()
            bt.act_step(
                {"action": "tap", "x": coords["sub_xy"][0], "y": coords["sub_xy"][1]}
            )
            bt.screenshot_step()
        results["before"]["t3"].append(
            bt.record(
                passed=bool(read_ground_truth(adb, serial, pkg).get("passed")),
                wall_ms=(time.perf_counter() - t0) * 1000.0,
            )
        )

        # T3 After
        wait_for_scenario(after_driver, udid, "t3", pkg)
        t0 = time.perf_counter()
        at = RunTracker(after_driver, udid)
        at.inspect_step(interactive_only=True)
        at.act_step(
            {
                "action": "type",
                "resource_id": "input_name",
                "text": "Alice",
                "clear": True,
            }
        )
        at.act_step(
            {
                "action": "type",
                "resource_id": "input_role",
                "text": "Engineer",
                "clear": True,
            }
        )
        at.act_step(
            {
                "action": "type",
                "resource_id": "input_team",
                "text": "Android",
                "clear": True,
            }
        )
        s2 = at.inspect_step(interactive_only=True)
        sub_el = next(
            (
                e
                for e in s2["elements"]
                if e.get("resourceId", "").endswith(":id/submit_profile_btn")
            ),
            None,
        )
        if s2.get("keyboardShown") and (sub_el is None or sub_el.get("underKeyboard")):
            at.act_step({"action": "button", "button": "back"})
            time.sleep(0.3)
        at.act_step({"action": "tap", "resource_id": "submit_profile_btn"})
        at.inspect_step(interactive_only=True, diff=True)
        results["after"]["t3"].append(
            at.record(
                passed=bool(read_ground_truth(adb, serial, pkg).get("passed")),
                wall_ms=(time.perf_counter() - t0) * 1000.0,
            )
        )

        # T4 Before: executes unmodified baseline binary's `Operation::Type` directly!
        wait_for_scenario(after_driver, udid, "t4", pkg)
        after_driver.call({"action": "release_a11y", "udid": udid})
        t0 = time.perf_counter()
        bt = RunTracker(before_driver, udid)
        bt.screenshot_step()
        bt.act_step({"action": "type", "text": UNICODE_SAMPLE}, allow_fail=True)
        results["before"]["t4"].append(
            bt.record(
                passed=bool(read_ground_truth(adb, serial, pkg).get("passed")),
                wall_ms=(time.perf_counter() - t0) * 1000.0,
            )
        )

        # T4 After
        wait_for_scenario(after_driver, udid, "t4", pkg)
        t0 = time.perf_counter()
        at = RunTracker(after_driver, udid)
        s = at.inspect_step(interactive_only=True)
        at.act_step(
            {
                "action": "type",
                "resource_id": "unicode_input",
                "text": UNICODE_SAMPLE,
                "clear": True,
                "if_interaction": s["interactionHash"],
            }
        )
        at.act_step({"action": "tap", "resource_id": "save_unicode_btn"})
        at.inspect_step(interactive_only=True, diff=True)
        results["after"]["t4"].append(
            at.record(
                passed=bool(read_ground_truth(adb, serial, pkg).get("passed")),
                wall_ms=(time.perf_counter() - t0) * 1000.0,
            )
        )

        # T5 Before (baseline binary)
        wait_for_scenario(after_driver, udid, "t5", pkg)
        after_driver.call({"action": "release_a11y", "udid": udid})
        t0 = time.perf_counter()
        bt = RunTracker(before_driver, udid)
        bt.screenshot_step()
        bt.act_step(
            {"action": "tap", "x": coords["arch_xy"][0], "y": coords["arch_xy"][1]}
        )
        time.sleep(0.2)
        bt.screenshot_step()
        bt.act_step(
            {
                "action": "tap",
                "x": coords["confirm_xy"][0],
                "y": coords["confirm_xy"][1],
            }
        )
        time.sleep(0.15)
        bt.screenshot_step()
        results["before"]["t5"].append(
            bt.record(
                passed=bool(read_ground_truth(adb, serial, pkg).get("passed")),
                wall_ms=(time.perf_counter() - t0) * 1000.0,
            )
        )

        # T5 After
        wait_for_scenario(after_driver, udid, "t5", pkg)
        t0 = time.perf_counter()
        at = RunTracker(after_driver, udid)
        s = at.inspect_step(interactive_only=True)
        at.act_step(
            {
                "action": "tap",
                "resource_id": "archive_btn",
                "if_interaction": s["interactionHash"],
            }
        )
        time.sleep(0.2)
        s_dlg = at.inspect_step(interactive_only=True)
        at.act_step(
            {
                "action": "tap",
                "target_text": "Confirm Archive",
                "exact": True,
                "if_interaction": s_dlg["interactionHash"],
            }
        )
        time.sleep(0.15)
        at.inspect_step(interactive_only=False)
        results["after"]["t5"].append(
            at.record(
                passed=bool(read_ground_truth(adb, serial, pkg).get("passed")),
                wall_ms=(time.perf_counter() - t0) * 1000.0,
            )
        )

    def summarize(mode_dict: dict[str, list[dict[str, Any]]]) -> dict[str, Any]:
        all_runs = [r for runs in mode_dict.values() for r in runs]
        passed = sum(1 for r in all_runs if r["passed"])
        wall = sorted(r["measured_wall_ms"] for r in all_runs)
        tool = sorted(r["measured_tool_ms"] for r in all_runs)
        per_task = {}
        for sc_id, runs in mode_dict.items():
            per_task[sc_id] = {
                "measured_pass_rate": f"{sum(1 for r in runs if r['passed'])}/{len(runs)}",
                "measured_tool_ms_p50": round(
                    percentile(sorted(r["measured_tool_ms"] for r in runs), 50), 1
                ),
                "measured_wall_ms_p50": round(
                    percentile(sorted(r["measured_wall_ms"] for r in runs), 50), 1
                ),
                "measured_calls_mean": round(
                    statistics.mean(r["measured_calls"] for r in runs), 1
                ),
                "measured_bytes_mean": round(
                    statistics.mean(r["measured_bytes"] for r in runs)
                ),
                "estimated_turns_mean": round(
                    statistics.mean(r["estimated_turns"] for r in runs), 1
                ),
                "estimated_tokens_mean": round(
                    statistics.mean(r["estimated_tokens"] for r in runs)
                ),
            }
        return {
            "measured_passed": passed,
            "total": len(all_runs),
            "measured_tool_ms_mean": round(statistics.mean(tool), 1),
            "measured_wall_ms_mean": round(statistics.mean(wall), 1),
            "measured_calls_5task_sum": round(
                sum(r["measured_calls"] for r in all_runs) / trials, 1
            ),
            "measured_bytes_5task_sum": round(
                sum(r["measured_bytes"] for r in all_runs) / trials
            ),
            "estimated_turns_5task_sum": round(
                sum(r["estimated_turns"] for r in all_runs) / trials, 1
            ),
            "estimated_tokens_5task_sum": round(
                sum(r["estimated_tokens"] for r in all_runs) / trials
            ),
            "per_task": per_task,
        }

    bs = summarize(results["before"])
    as_ = summarize(results["after"])
    return {
        "trials_per_task": trials,
        "before_summary": bs,
        "after_summary": as_,
        "deltas": {
            "measured_pass_rate": f"{bs['measured_passed']}/{bs['total']} -> {as_['measured_passed']}/{as_['total']}",
            "measured_tool_ms_pct_delta": pct_delta(
                bs["measured_tool_ms_mean"], as_["measured_tool_ms_mean"]
            ),
            "measured_wall_ms_pct_delta": pct_delta(
                bs["measured_wall_ms_mean"], as_["measured_wall_ms_mean"]
            ),
            "measured_bytes_pct_delta": pct_delta(
                bs["measured_bytes_5task_sum"], as_["measured_bytes_5task_sum"]
            ),
            "estimated_turns_pct_delta": pct_delta(
                bs["estimated_turns_5task_sum"], as_["estimated_turns_5task_sum"]
            ),
            "estimated_tokens_pct_delta": pct_delta(
                bs["estimated_tokens_5task_sum"], as_["estimated_tokens_5task_sum"]
            ),
        },
        "raw": results,
    }


def format_markdown_report(
    avd: str,
    serial: str,
    baseline_sha: str,
    micro: dict[str, Any],
    tasks: dict[str, Any],
) -> str:
    m1 = micro["m1_read_150_node_screen"]
    m2 = micro["m2_act_and_verify_step_ms"]
    m3 = micro["m3_typing"]
    m4 = micro["m4_uiautomation_slot_release"]
    bs = tasks["before_summary"]
    as_ = tasks["after_summary"]

    m1_shot_b = m1["before_screenshot"]["measured_bytes_p50"]
    m1_warm_b = m1["after_warm_inspect"]["measured_bytes_p50"]
    m1_diff_b = m1["after_diff_inspect"]["measured_bytes_p50"]
    m1_shot_tok = m1["before_screenshot"]["estimated_tokens_p50"]
    m1_diff_tok = m1["after_diff_inspect"]["estimated_tokens_p50"]

    m2_before_p50 = m2["before_screenshot_tap_screenshot"]["p50"]
    m2_after_p50 = m2["after_selector_tap_plus_diff"]["p50"]
    m2_ratio = round(m2_before_p50 / max(m2_after_p50, 0.01), 2)

    lines = [
        f"# Android Simulator Driver Benchmark (`{avd}` / `{serial}`, baseline `{baseline_sha[:12]}`)",
        "",
        "## Part 1: Interleaved Primitive Micro-Benchmarks (Measured Latency & Payload; Token Counts Modeled)",
        "",
        "| Operation | `before` (Baseline Binary) | `after` (Candidate Binary) | Computed Delta |",
        "| :--- | :--- | :--- | :--- |",
        (
            f"| **M1. Read 150-node screen** | "
            f"`{m1['before_screenshot']['latency_ms']['p50']} ms` p50 (`{m1_shot_b:,} B`; est. ~`{m1_shot_tok:,}` tok) | "
            f"Warm `{m1['after_warm_inspect']['latency_ms']['p50']} ms` p50 (`{m1_warm_b:,} B`)<br>"
            f"Diff `{m1['after_diff_inspect']['latency_ms']['p50']} ms` p50 (`{m1_diff_b:,} B`; est. ~`{m1_diff_tok:,}` tok)<br>"
            f"Cold 1st `{m1['after_cold_first_inspect_ms']} ms` | "
            f"Warm bytes `{fmt_pct_delta(m1_shot_b, m1_warm_b)}`; Diff bytes `{fmt_pct_delta(m1_shot_b, m1_diff_b)}` (est. tok `{fmt_pct_delta(m1_shot_tok, m1_diff_tok)}`) |"
        ),
        (
            f"| **M2. Act + verify step** | "
            f"`{m2_before_p50} ms` p50 | "
            f"`{m2_after_p50} ms` p50 | "
            f"`{m2_ratio:.2f}x` speed ratio (`{fmt_pct_delta(m2_before_p50, m2_after_p50)}`) |"
        ),
        (
            f"| **M3. Type ASCII / UTF-8** | "
            f"ASCII `{m3['before_ascii_64_ms']['p50']} ms`; UTF-8 `{m3['before_unicode_pass_rate']}` | "
            f"ASCII `{m3['after_ascii_64_ms']['p50']} ms`; UTF-8 `{m3['after_unicode_paste_ms']['p50']} ms` (`{m3['after_unicode_verified_rate']}` verified) | "
            f"UTF-8 `{m3['before_unicode_pass_rate']} -> {m3['after_unicode_verified_rate']}` |"
        ),
        (
            f"| **M4. Sync `release_a11y` -> `uiautomator`** | N/A | "
            f"`{m4['release_a11y_ms']['p50']} ms` (`{m4['post_release_uiautomator_conflicts']}` conflicts) | "
            f"Conflicts: `{m4['post_release_uiautomator_conflicts']}` |"
        ),
        "",
        f"## Part 2: 5 Ground-Truth Scenarios (`{tasks['trials_per_task']}` trials/mode; Measured vs. Modeled Labeled)",
        "",
        "| Scenario | `before` Pass | `after` Pass | `before` Tool Time (p50) | `after` Tool Time (p50) | `before` Bytes | `after` Bytes | Est. Turns (`B -> A`) | Est. Tokens (`B -> A`) |",
        "| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |",
    ]
    labels = {
        "t1": "T1. Multi-Toggle Settings",
        "t2": "T2. 40-Row Recycled List (#28)",
        "t3": "T3. Form + IME Occlusion",
        "t4": "T4. UTF-8 Unicode Submission",
        "t5": "T5. Modal Confirmation Dialog",
    }
    for sc_id, title in labels.items():
        b = bs["per_task"][sc_id]
        a = as_["per_task"][sc_id]
        lines.append(
            f"| **{title}** | `{b['measured_pass_rate']}` | `{a['measured_pass_rate']}` | "
            f"`{b['measured_tool_ms_p50']} ms` | `{a['measured_tool_ms_p50']} ms` | "
            f"`{b['measured_bytes_mean']:,} B` | `{a['measured_bytes_mean']:,} B` | "
            f"`{b['estimated_turns_mean']} -> {a['estimated_turns_mean']}` | "
            f"`{b['estimated_tokens_mean']:,} -> {a['estimated_tokens_mean']:,}` |"
        )
    lines.extend(
        [
            (
                f"| **5-Task Suite Total** | `{bs['measured_passed']}/{bs['total']}` | `{as_['measured_passed']}/{as_['total']}` | "
                f"`{bs['measured_tool_ms_mean']} ms` mean | `{as_['measured_tool_ms_mean']} ms` mean (`{fmt_pct_delta(bs['measured_tool_ms_mean'], as_['measured_tool_ms_mean'])}`) | "
                f"`{bs['measured_bytes_5task_sum']:,} B` | `{as_['measured_bytes_5task_sum']:,} B` (`{fmt_pct_delta(bs['measured_bytes_5task_sum'], as_['measured_bytes_5task_sum'])}`) | "
                f"`{bs['estimated_turns_5task_sum']} -> {as_['estimated_turns_5task_sum']}` (`{fmt_pct_delta(bs['estimated_turns_5task_sum'], as_['estimated_turns_5task_sum'])}`) | "
                f"`{bs['estimated_tokens_5task_sum']:,} -> {as_['estimated_tokens_5task_sum']:,}` (`{fmt_pct_delta(bs['estimated_tokens_5task_sum'], as_['estimated_tokens_5task_sum'])}`) |"
            ),
            "",
        ]
    )
    return "\n".join(lines)


def resolve_emulator_serial(adb: Path, avd_name: str) -> str:
    res = subprocess.run(  # noqa: S603
        [str(adb), "devices"], text=True, capture_output=True, check=True, timeout=10
    )
    for line in res.stdout.splitlines()[1:]:
        parts = line.split()
        if len(parts) < MIN_ADB_DEVICE_COLS or parts[1] != "device":
            continue
        serial = parts[0]
        if (
            not serial.startswith("emulator-")
            or not serial.removeprefix("emulator-").isdigit()
        ):
            continue
        for prop in ("ro.boot.qemu.avd_name", "ro.kernel.qemu.avd_name"):
            pr = adb_cmd(adb, serial, "shell", "getprop", prop, check=False)
            if pr.returncode == 0 and pr.stdout.strip() == avd_name:
                return serial
    msg = f"Could not find booted local emulator serial for AVD {avd_name!r}"
    raise RuntimeError(msg)


def build_baseline_driver(
    repo_root: Path, driver_example_src: Path, baseline_ref: str, shared_target: Path
) -> tuple[Path, str]:
    """Checks out `baseline_ref` into a disposable detached git worktree, copies the thin 50-line
    JSONL runner into `crates/core/examples/`, compiles against the unmodified baseline
    `river-pilot-core`, copies the compiled binary out, and removes the temporary worktree."""
    rev = subprocess.run(  # noqa: S603
        ["git", "rev-parse", "--verify", baseline_ref],  # noqa: S607
        cwd=repo_root,
        text=True,
        capture_output=True,
        check=True,
    ).stdout.strip()
    wt_dir = Path(tempfile.mkdtemp(prefix="rp-baseline-wt-"))
    bin_copy = (
        Path(tempfile.mkdtemp(prefix="rp-baseline-bin-"))
        / "simulator_bench_driver_before"
    )
    baseline_target = shared_target.parent / f"{shared_target.name}-baseline"
    try:
        subprocess.run(  # noqa: S603
            ["git", "worktree", "add", "--detach", str(wt_dir), rev],  # noqa: S607
            cwd=repo_root,
            check=True,
            capture_output=True,
        )
        baseline_pilot = wt_dir / "apps/river-pilot"
        ex_dir = baseline_pilot / "crates/core/examples"
        ex_dir.mkdir(parents=True, exist_ok=True)
        shutil.copy2(driver_example_src, ex_dir / "simulator_bench_driver.rs")
        subprocess.run(
            [
                "cargo",
                "build",
                "-p",
                "river-pilot-core",
                "--example",
                "simulator_bench_driver",
            ],  # noqa: S607
            cwd=baseline_pilot,
            env={**os.environ, "CARGO_TARGET_DIR": str(baseline_target)},
            check=True,
        )
        shutil.copy2(
            baseline_target / "debug/examples/simulator_bench_driver", bin_copy
        )
        return bin_copy, rev
    finally:
        subprocess.run(  # noqa: S603
            ["git", "worktree", "remove", "--force", str(wt_dir)],  # noqa: S607
            cwd=repo_root,
            check=False,
            capture_output=True,
        )
        shutil.rmtree(wt_dir, ignore_errors=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--avd", default="Pixel_10", help="AVD name without android: prefix"
    )
    parser.add_argument(
        "--serial", default="", help="Local emulator serial (auto-detected)"
    )
    parser.add_argument(
        "--baseline-ref",
        default="origin/main",
        help="Git ref used to compile the unmodified `before` baseline driver",
    )
    parser.add_argument(
        "--allow-running-avd",
        action="store_true",
        help="Allow benchmarking an already-booted AVD (refused by default)",
    )
    parser.add_argument("--warmups", type=int, default=5)
    parser.add_argument("--iterations", type=int, default=30)
    parser.add_argument("--trials", type=int, default=3)
    parser.add_argument(
        "--out-dir", default="", help="Output directory (defaults to mkdtemp)"
    )
    args = parser.parse_args()

    pilot_root = Path(__file__).resolve().parent.parent
    repo_root = pilot_root.parent.parent
    sdk = find_sdk()
    adb = sdk / "platform-tools/adb"
    out_dir = (
        Path(args.out_dir)
        if args.out_dir
        else Path(tempfile.mkdtemp(prefix="rp-android-bench-"))
    )
    out_dir.mkdir(parents=True, exist_ok=True)

    target_dir = Path(
        os.environ.get(
            "CARGO_TARGET_DIR",
            str(Path(tempfile.gettempdir()) / "river-pilot-a11y-target"),
        )
    )
    subprocess.run(
        [
            "cargo",
            "build",
            "-p",
            "river-pilot-core",
            "--example",
            "simulator_bench_driver",
        ],  # noqa: S607
        cwd=pilot_root,
        env={**os.environ, "CARGO_TARGET_DIR": str(target_dir)},
        check=True,
    )
    after_bin = target_dir / "debug/examples/simulator_bench_driver"
    driver_src = pilot_root / "crates/core/examples/simulator_bench_driver.rs"
    before_bin, baseline_sha = build_baseline_driver(
        repo_root, driver_src, args.baseline_ref, target_dir
    )

    apk_script = pilot_root / "apps/desktop/tests/build-android-simulator-apk.sh"
    apk_out = subprocess.run(  # noqa: S603
        ["bash", str(apk_script)],  # noqa: S607
        cwd=pilot_root,
        text=True,
        capture_output=True,
        check=True,
    )
    apk_path = Path(apk_out.stdout.strip().splitlines()[-1])
    pkg = apk_path.stem
    udid = f"android:{args.avd}"

    before_driver = DriverClient(before_bin)
    after_driver = DriverClient(after_bin)
    booted_by_bench = False
    serial = args.serial
    try:
        listed = after_driver.call({"action": "list"})
        if not listed.get("ok"):
            msg = f"simulator list failed: {listed}"
            raise RuntimeError(msg)
        matching = [d for d in listed["result"] if d.get("udid") == udid]
        if not matching:
            msg = f"{udid} not found in simulator list: {listed['result']}"
            raise RuntimeError(msg)
        if matching[0].get("state") != "Shutdown":
            if not args.allow_running_avd:
                msg = (
                    f"refusing to benchmark already-running {udid} (state={matching[0].get('state')!r}); "
                    "shut the AVD down first or pass --allow-running-avd when exclusively owned."
                )
                raise RuntimeError(msg)
        else:
            sys.stderr.write(f"Booting {udid} headlessly for benchmark...\n")
            boot_res = after_driver.call({"action": "boot", "udid": udid})
            if not boot_res.get("ok"):
                msg = f"simulator boot failed: {boot_res}"
                raise RuntimeError(msg)
            booted_by_bench = True

        if not serial:
            serial = resolve_emulator_serial(adb, args.avd)

        inst = after_driver.call(
            {"action": "install", "udid": udid, "app_path": str(apk_path)}
        )
        if not inst.get("ok"):
            msg = f"APK install failed: {inst}"
            raise RuntimeError(msg)
        verify_live_security_and_target_guards(adb, serial, after_driver, udid, pkg)
        micro = run_micro_benchmarks(
            before_driver,
            after_driver,
            adb,
            serial,
            udid,
            pkg,
            args.warmups,
            args.iterations,
        )
        tasks = run_task_scenarios(
            before_driver, after_driver, adb, serial, udid, pkg, args.trials
        )
        after_driver.call({"action": "release_a11y", "udid": udid})
        after_driver.call({"action": "button", "udid": udid, "button": "home"})
    finally:
        if serial:
            adb_cmd(adb, serial, "uninstall", pkg, check=False)
        if booted_by_bench:
            after_driver.call({"action": "shutdown", "udid": udid})
        before_driver.close()
        after_driver.close()
        shutil.rmtree(before_bin.parent, ignore_errors=True)
        shutil.rmtree(apk_path.parent, ignore_errors=True)

    report = {
        "avd": udid,
        "serial": serial,
        "baseline_sha": baseline_sha,
        "micro_benchmarks": micro,
        "task_benchmarks": tasks,
    }
    json_path = out_dir / "benchmark-report.json"
    md_path = out_dir / "benchmark-report.md"
    json_path.write_text(
        json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    md_text = format_markdown_report(udid, serial, baseline_sha, micro, tasks)
    md_path.write_text(md_text, encoding="utf-8")
    sys.stdout.write(md_text + "\n")
    sys.stdout.write(
        f"Saved JSON report: {json_path}\nSaved Markdown report: {md_path}\n"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
