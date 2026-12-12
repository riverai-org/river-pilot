#!/usr/bin/env python3
"""Unit tests for `bench-android-simulator.py` Markdown scorecard formatting."""

from __future__ import annotations

import importlib.util
import unittest
from pathlib import Path


def load_bench_module():
    script_path = Path(__file__).resolve().parent / "bench-android-simulator.py"
    spec = importlib.util.spec_from_file_location("bench_android_simulator", script_path)
    assert spec is not None
    assert spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class BenchReportFormattingTests(unittest.TestCase):
    def test_equal_bytes_and_partial_unicode_never_claim_improvement_or_full_success(self) -> None:
        mod = load_bench_module()
        micro = {
            "m1_read_150_node_screen": {
                "before_screenshot": {
                    "latency_ms": {"p50": 50.0, "p95": 60.0, "mean": 52.0},
                    "measured_bytes_p50": 10000,
                    "estimated_tokens_p50": 500,
                },
                "after_cold_first_inspect_ms": 400.0,
                "after_warm_inspect": {
                    "latency_ms": {"p50": 50.0, "p95": 60.0, "mean": 52.0},
                    "measured_bytes_p50": 10000,
                    "estimated_tokens_p50": 500,
                },
                "after_diff_inspect": {
                    "latency_ms": {"p50": 50.0, "p95": 60.0, "mean": 52.0},
                    "measured_bytes_p50": 10000,
                    "estimated_tokens_p50": 500,
                },
            },
            "m2_act_and_verify_step_ms": {
                "before_screenshot_tap_screenshot": {"p50": 100.0, "p95": 110.0, "mean": 102.0},
                "after_selector_tap_plus_diff": {"p50": 200.0, "p95": 220.0, "mean": 205.0},
            },
            "m3_typing": {
                "before_ascii_64_ms": {"p50": 10.0, "p95": 12.0, "mean": 10.5},
                "after_ascii_64_ms": {"p50": 11.0, "p95": 13.0, "mean": 11.5},
                "before_unicode_pass_rate": "0/15",
                "after_unicode_paste_ms": {"p50": 95.0, "p95": 110.0, "mean": 98.0},
                "after_unicode_verified_rate": "2/15",
            },
            "m4_uiautomation_slot_release": {
                "release_a11y_ms": {"p50": 3.0, "p95": 4.0, "mean": 3.2},
                "post_release_uiautomator_conflicts": "1/10",
            },
        }
        empty_task = {
            "measured_pass_rate": "1/3",
            "measured_tool_ms_p50": 80.0,
            "measured_wall_ms_p50": 100.0,
            "measured_calls_mean": 5.0,
            "measured_bytes_mean": 5000,
            "estimated_turns_mean": 6.0,
            "estimated_tokens_mean": 400,
        }
        tasks = {
            "trials_per_task": 3,
            "before_summary": {
                "measured_passed": 5,
                "total": 15,
                "measured_tool_ms_mean": 80.0,
                "measured_wall_ms_mean": 100.0,
                "measured_calls_5task_sum": 25.0,
                "measured_bytes_5task_sum": 25000,
                "estimated_turns_5task_sum": 30.0,
                "estimated_tokens_5task_sum": 2000,
                "per_task": {k: dict(empty_task) for k in ("t1", "t2", "t3", "t4", "t5")},
            },
            "after_summary": {
                "measured_passed": 5,
                "total": 15,
                "measured_tool_ms_mean": 80.0,
                "measured_wall_ms_mean": 100.0,
                "measured_calls_5task_sum": 25.0,
                "measured_bytes_5task_sum": 25000,
                "estimated_turns_5task_sum": 30.0,
                "estimated_tokens_5task_sum": 2000,
                "per_task": {k: dict(empty_task) for k in ("t1", "t2", "t3", "t4", "t5")},
            },
        }

        md = mod.format_markdown_report(
            "android:Pixel_10", "emulator-5554", "bb4214d60596d88ce6837e8c5679044fe0bf3dc1", micro, tasks
        )
        self.assertIn("Diff bytes `0.0%`", md)
        self.assertIn("est. tok `0.0%`", md)
        self.assertIn("`0.50x` speed ratio (`+100.0%`)", md)
        self.assertIn("UTF-8 `0/15 -> 2/15`", md)
        self.assertIn("Conflicts: `1/10`", md)
        self.assertNotIn("99.8%", md)
        self.assertNotIn("-88%", md)
        self.assertNotIn("15/15", md)


if __name__ == "__main__":
    unittest.main()
