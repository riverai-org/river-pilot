// What a desktop scenario keeps of the environment it was started from.
//
// A scenario's app and daemons must see only what the runner gives them: a
// `RIVER_PILOT_*` variable the shell running the tests happens to have can point
// them at real state instead (`RIVER_PILOT_HOME` names a profile that outranks every
// directory the runner sets; `RIVER_PILOT_THREAD_ID` marks a thread's tool process;
// `RIVER_PILOT_HUB_COMMAND` names the program a window links through). So of the
// inherited `RIVER_PILOT_*` variables only the harness's own inputs pass: the ones a
// spec, its helpers or WebdriverIO read and the runner does not set. A new one
// goes here; `scenario-env.test.ts` fails on one missing, or on one nothing
// reads. No inherited `GIT_*` passes either: the runner gives Git a
// configuration of its own.

/**
 * The test variables that cross into every River Pilot process a scenario starts:
 * the app, its daemons, and a daemon started in a sealed environment (a
 * throwaway host's `env -i`, `tests/throwaway-host.mjs`), which restores
 * exactly these. `RIVER_PILOT_TEST_MODE` marks a test run; under it,
 * `RIVER_PILOT_TEST_HOST_NAME` is the name the machine shows, so no screenshot
 * carries the name of the machine that ran it (`docs/building.md`).
 */
export const DAEMON_TEST_VARIABLES = Object.freeze({
  RIVER_PILOT_TEST_MODE: '1',
  RIVER_PILOT_TEST_HOST_NAME: 'devbox',
});

/** The inherited `RIVER_PILOT_*` variables a scenario keeps. */
export const HARNESS_INPUTS = new Set([
  'RIVER_PILOT_FIXTURE_PKG',
  'RIVER_PILOT_LIVE_MODELS',
  'RIVER_PILOT_SIDEBAR_PROOF',
  'RIVER_PILOT_STARTUP_FAILURE',
  'RIVER_PILOT_STARTUP_SCENARIO',
  'RIVER_PILOT_STATUS_EMPTY_SCREENSHOT',
  'RIVER_PILOT_STATUS_FIXTURE',
  'RIVER_PILOT_STATUS_SCREENSHOT',
  'RIVER_PILOT_STREAM_THREADS',
  'RIVER_PILOT_TEST_ANDROID_APK',
  'RIVER_PILOT_TEST_ANDROID_AVD',
  'RIVER_PILOT_TEST_BAD_WIFI',
  'RIVER_PILOT_TEST_BAD_WIFI_MS',
  'RIVER_PILOT_TEST_BAD_WIFI_SEED',
  'RIVER_PILOT_TEST_BUILD_ID',
  'RIVER_PILOT_TEST_HUB_DAEMON',
  'RIVER_PILOT_TEST_RECEIPT',
  'RIVER_PILOT_TEST_RELEASED_DAEMON',
  'RIVER_PILOT_TEST_RESULTS',
  'RIVER_PILOT_TEST_SPEC',
  'RIVER_PILOT_TEST_STALL',
  'RIVER_PILOT_TEST_TIMEOUT_MS',
]);

/** `inherited` without what could reach real state: see above. */
export function scenarioEnvironment(inherited) {
  return Object.fromEntries(
    Object.entries(inherited).filter(
      ([key]) => !key.startsWith('GIT_') && (!key.startsWith('RIVER_PILOT_') || HARNESS_INPUTS.has(key)),
    ),
  );
}
