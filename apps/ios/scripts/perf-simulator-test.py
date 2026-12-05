#!/usr/bin/env python3
"""Tests of perf-simulator.py's device choice: python3 scripts/perf-simulator-test.py"""

import importlib.util
import pathlib
import unittest

spec = importlib.util.spec_from_file_location(
    "perf_simulator", pathlib.Path(__file__).with_name("perf-simulator.py")
)
sim = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sim)

RUNTIME_26 = "com.apple.CoreSimulator.SimRuntime.iOS-26-5"
RUNTIME_27 = "com.apple.CoreSimulator.SimRuntime.iOS-27-0"
IPHONE_17 = "com.apple.CoreSimulator.SimDeviceType.iPhone-17"
IPAD = "com.apple.CoreSimulator.SimDeviceType.iPad-Pro-13-inch-M5"
IPHONE_16E = "com.apple.CoreSimulator.SimDeviceType.iPhone-16e"


def device(name, udid, device_type=IPHONE_17):
    return {"name": name, "udid": udid, "isAvailable": True, "deviceTypeIdentifier": device_type}


def listing(devices_26=(), devices_27=()):
    types = [{"name": "iPhone 17", "identifier": IPHONE_17}, {"name": "iPad Pro", "identifier": IPAD}]
    return {
        "runtimes": [
            {"platform": "iOS", "isAvailable": True, "version": "26.5", "identifier": RUNTIME_26, "supportedDeviceTypes": types},
            {"platform": "iOS", "isAvailable": True, "version": "27.0", "identifier": RUNTIME_27, "supportedDeviceTypes": types},
        ],
        "devices": {RUNTIME_26: list(devices_26), RUNTIME_27: list(devices_27)},
    }


class ChooseTests(unittest.TestCase):
    def test_the_type_of_a_river_pilot_perf_device_is_used(self):
        device_type, runtime = sim.choose(listing([device("River Pilot perf", "P", IPHONE_16E)]), "26.5")
        self.assertEqual((device_type, runtime["identifier"]), (IPHONE_16E, RUNTIME_26))

    def test_river_pilot_perf_is_preferred_over_iphone_17(self):
        devices = [device("iPhone 17", "S"), device("River Pilot perf", "P", IPHONE_16E)]
        device_type, _ = sim.choose(listing(devices), "26.5")
        self.assertEqual(device_type, IPHONE_16E)

    def test_iphone_17_is_preferred_when_there_is_no_river_pilot_perf(self):
        devices = [device("iPhone 16e", "E", IPHONE_16E), device("iPhone 17", "S")]
        device_type, _ = sim.choose(listing(devices), "26.5")
        self.assertEqual(device_type, IPHONE_17)

    def test_an_ipad_is_never_chosen(self):
        device_type, _ = sim.choose(listing([device("iPad Pro", "I", IPAD)]), "26.5")
        self.assertEqual(device_type, IPHONE_17, "an iPhone the runtime supports, not the iPad")

    def test_a_runtime_with_no_iphone_gives_an_iphone_17(self):
        device_type, runtime = sim.choose(listing([]), "26.5")
        self.assertEqual((device_type, runtime["identifier"]), (IPHONE_17, RUNTIME_26))

    def test_a_runtime_that_is_not_there_fails(self):
        with self.assertRaises(SystemExit):
            sim.choose(listing([]), "25.0")

    def test_without_a_runtime_the_newest_is_used(self):
        device_type, runtime = sim.choose(listing([device("iPhone 17", "A")], [device("iPhone 16e", "B", IPHONE_16E)]), "")
        self.assertEqual((device_type, runtime["version"]), (IPHONE_16E, "27.0"))


if __name__ == "__main__":
    unittest.main()
