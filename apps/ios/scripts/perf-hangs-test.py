#!/usr/bin/env python3
"""Tests of perf-hangs.py's stack folding and stall kinds: python3 scripts/perf-hangs-test.py"""

import importlib.util
import pathlib
import unittest

spec = importlib.util.spec_from_file_location(
    "perf_hangs", pathlib.Path(__file__).with_name("perf-hangs.py")
)
hangs = importlib.util.module_from_spec(spec)
spec.loader.exec_module(hangs)

APP = "RiverPilot.debug.dylib"
MAIN = (("start", "dyld"), ("static RiverPilotApp.$main()", APP))
BODY = (*MAIN, ("ThreadView.body.getter", APP), ("swift_retain", "libswiftCore"))
AX = (*MAIN, ("-[UIApplication _accessibilityInit]", "UIKitCore"), ("dlopen", "dyld"))


class KindTests(unittest.TestCase):
    def test_app_work_on_the_main_thread_is_app(self):
        self.assertEqual(hangs.kind_of([BODY] * 300, 300, True), "app")

    def test_the_ui_tests_accessibility_work_is_harness(self):
        self.assertEqual(hangs.kind_of([AX] * 300, 300, True), "harness")

    def test_a_sparsely_sampled_stall_stays_off_cpu_whatever_its_samples_show(self):
        self.assertEqual(hangs.kind_of([AX] * 20, 5000, True), "off-cpu")

    def test_a_stall_mostly_in_app_work_is_app_though_its_heaviest_path_is_harness(
        self,
    ):
        other = (*MAIN, ("MessageView.body.getter", APP))
        stacks = [AX] * 200 + [BODY] * 150 + [other] * 150
        self.assertEqual(
            hangs.heaviest(stacks)[2][0], "-[UIApplication _accessibilityInit]"
        )
        self.assertEqual(hangs.kind_of(stacks, 500, True), "app")

    def test_a_stall_no_profile_covers_is_unknown(self):
        self.assertEqual(hangs.kind_of([], 500, False), "unknown")

    def test_coverage_needs_samples_on_both_sides(self):
        samples = [(10.0, BODY), (20.0, BODY)]
        self.assertTrue(hangs.profiled(samples, 11.0, 12.0))
        self.assertFalse(hangs.profiled(samples, 19.5, 21.0))
        self.assertFalse(hangs.profiled([], 11.0, 12.0))


class SettledTests(unittest.TestCase):
    def test_a_completed_record_wins_over_open_ones_however_long(self):
        records = [
            {"start": 1.0, "ms": 1000, "open": True},
            {"start": 1.0, "ms": 2000, "open": True},
            {"start": 1.0, "ms": 1999},
            {"start": 5.0, "ms": 1000, "open": True},
            {"start": 5.0, "ms": 1000},
        ]
        settled = {stall["start"]: stall for stall in hangs.settled(records)}
        self.assertEqual(settled[1.0], {"start": 1.0, "ms": 1999})
        self.assertEqual(settled[5.0], {"start": 5.0, "ms": 1000})

    def test_a_dropped_stall_withdraws_its_open_records(self):
        records = [
            {"start": 1.0, "ms": 1000, "open": True},
            {"start": 1.0, "ms": 0, "dropped": True},
            {"start": 5.0, "ms": 300},
        ]
        self.assertEqual(hangs.settled(records), [{"start": 5.0, "ms": 300}])

    def test_a_stall_never_completed_keeps_its_longest_open_record(self):
        records = [
            {"start": 1.0, "ms": 1000, "open": True},
            {"start": 1.0, "ms": 3000, "open": True},
        ]
        self.assertEqual(
            hangs.settled(records), [{"start": 1.0, "ms": 3000, "open": True}]
        )


class StackTests(unittest.TestCase):
    def test_the_heaviest_path_takes_the_most_samples_at_each_fork(self):
        self.assertEqual(hangs.heaviest([BODY, BODY, AX]), list(BODY))

    def test_app_frames_skip_the_entry_point(self):
        self.assertEqual(
            hangs.app_frames([BODY, BODY, AX]), [("ThreadView.body.getter", 2 / 3)]
        )

    def test_sample_output_gives_the_main_threads_heaviest_path_leaf_first(self):
        text = """Call graph:
    2310 Thread_812   DispatchQueue_1: com.apple.main-thread  (serial)
    + 2310 start  (in dyld) + 6076  [0x18a2]
    +   2300 UIApplicationMain  (in UIKitCore) + 100  [0x1aa]
    +   ! 2290 ThreadView.body.getter  (in RiverPilot.debug.dylib) + 44  [0x1ee]
    +   ! 10 other  (in X)
    +   10 something
    2310 Thread_813
"""
        path = hangs.sampled_main_path(text)
        self.assertEqual(
            path[0], "`ThreadView.body.getter  (in RiverPilot.debug.dylib) + 44`"
        )
        self.assertEqual(path[-1], "`start  (in dyld) + 6076`")
        self.assertEqual(len(path), 3)


if __name__ == "__main__":
    unittest.main()
