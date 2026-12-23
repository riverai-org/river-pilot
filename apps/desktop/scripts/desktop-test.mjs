import { spawn } from 'node:child_process';
import {
  closeSync,
  existsSync,
  globSync,
  mkdirSync,
  openSync,
  readFileSync,
  statSync,
} from 'node:fs';
import { availableParallelism } from 'node:os';
import { basename, resolve } from 'node:path';
import { config } from '../wdio.conf.mjs';
import { desktopTestBinary } from './cargo-app.mjs';
import { requireDesktopTests } from './desktop-results.mjs';
import { ownDisplay } from './desktop-display.mjs';

const SCENARIO_TIMEOUT_MS = 10 * 60_000;
const LONG_SCENARIOS = {
  'bad-wifi': { scenario: 30 * 60_000, test: 12 * 60_000 },
  'link-budget': { scenario: 10 * 60_000, test: 4 * 60_000 },
  'stall-paused': { scenario: SCENARIO_TIMEOUT_MS, test: 6 * 60_000 },
  'stall-frozen': { scenario: SCENARIO_TIMEOUT_MS, test: 6 * 60_000 },
  'stall-slow': { scenario: SCENARIO_TIMEOUT_MS, test: 6 * 60_000 },
  'upgrade-from-release': { scenario: 15 * 60_000, test: 5 * 60_000 },
  'legacy-move': { scenario: 10 * 60_000, test: 5 * 60_000 },
  'lost-create': { scenario: SCENARIO_TIMEOUT_MS, test: 4 * 60_000 },
};
const EXCLUSIVE_SCENARIOS = new Set([
  'chat-find',
  'startup-latency',
  'new-thread-latency',
  'thread-tooltip',
  'navigation',
  // Booting an iOS simulator takes the CI Mac's cores: a scenario beside it misses its waits.
  'simulator',
]);
// Seconds each scenario takes, start to finish, for balancing the shards:
// the mean of two Linux CI runs (Nov 2026) where one was measured, else an
// estimate. Unlisted scenarios take about the median.
const SCENARIO_SECONDS = {
  'stall-paused': 120,
  'stall-frozen': 120,
  'stall-slow': 120,
  'link-budget': 77,
  hosts: 46,
  attach: 39,
  'hosts-look': 32,
  'peer-image': 29,
  'sidebar-order': 28,
  'thread-search': 23,
  'close-thread': 22,
  'pr-ownership': 22,
  'thread-fork': 20,
  'startup-history': 20,
  'restart-mid-tool': 20,
  'plan-lifecycle': 20,
  'transcript-transitions': 20,
  'pr-lineage': 20,
  'debug-thread': 19,
  'peer-prs': 19,
  'updates-view': 18,
  'question-panel': 18,
  'split-view': 18,
  'open-task-nudge': 18,
  'watch-and-delegate': 18,
  retry: 17,
  'persistent-thread': 17,
  'retire-flicker': 130,
  'sidebar-intents': 50,
  'lost-create': 60,
  'chat-find': 45,
  desktop: 79,
  'send-feedback': 35,
  'status-board': 26,
  'reply-attention': 19,
  'startup-latency': 12,
  'gateway-outage': 12,
  'service-outage': 20,
  'new-thread-latency': 11,
  simulator: 240,
};
const DEFAULT_SCENARIO_SECONDS = 12;
const MACOS_SCENARIOS = {
  navigation: 'routes horizontal wheel gestures inside WKWebView',
  settings: 'records macOS modifier shortcuts',
  desktop: 'fails under WebKitGTK: the unsent draft marker never appears',
  'send-feedback': 'fails under WebKitGTK: submitted text times out',
  'reply-attention': 'fails under WebKitGTK: attention assertion differs',
  'sidebar-density': 'fails under WebKitGTK: diff stat text differs',
  welcome: 'fails under WebKitGTK: setup pane never displays',
  'gateway-outage': 'flaky under WebKitGTK: retry status sometimes misses its 10 s wait',
  mermaid: 'flaky under WebKitGTK: diagram image sometimes misses its 10 s wait',
  'notification-click': 'clicks through the macOS notification center delegate',
  'theme-colors': 'flaky under WebKitGTK: text colors sometimes lag a live theme switch',
  'status-board': 'speed budget measured on macOS',
  'startup-latency': 'speed budget measured on macOS',
  'new-thread-latency': 'speed budget measured on macOS',
  'legacy-move': "copies the Mac app's old store, which only a macOS daemon reads",
  'startup-failure-webview-id': 'the app keeps web storage by its webview id only on macOS',
  simulator: 'drives iOS simulators, which run only on a Mac with Xcode',
};
const SCENARIO_SETS = {
  all: () => true,
  macos: (name) => Object.hasOwn(MACOS_SCENARIOS, name),
  portable: (name) => !Object.hasOwn(MACOS_SCENARIOS, name),
};

const args = [];
const patterns = [];
for (let index = 2; index < process.argv.length; index++) {
  const arg = process.argv[index];
  if (arg === '--spec') {
    const spec = process.argv[++index];
    if (!spec || spec.startsWith('--')) throw new Error('--spec requires a file or glob');
    patterns.push(...spec.split(','));
  } else if (arg.startsWith('--spec=')) {
    patterns.push(...arg.slice('--spec='.length).split(','));
  } else if (arg !== '--no-build' && arg !== '--') {
    args.push(arg);
  }
}
const shard = (process.env.RIVER_PILOT_TEST_SHARD ?? '1/1').match(/^([1-9]\d*)\/([1-9]\d*)$/);
if (!shard || Number(shard[1]) > Number(shard[2])) {
  throw new Error(`RIVER_PILOT_TEST_SHARD must be index/count, got ${process.env.RIVER_PILOT_TEST_SHARD}`);
}
const scenarioName = (spec) => basename(spec, '.e2e.mjs');
const scenarioSet = process.env.RIVER_PILOT_TEST_SCENARIOS ?? 'all';
const inScenarioSet = SCENARIO_SETS[scenarioSet];
if (!inScenarioSet) {
  throw new Error(
    `RIVER_PILOT_TEST_SCENARIOS must be one of ${Object.keys(SCENARIO_SETS).join(', ')}, got ${scenarioSet}`,
  );
}
const unknownMacosScenarios = Object.keys(MACOS_SCENARIOS).filter(
  (name) => !config.specs.some((spec) => scenarioName(spec) === name),
);
if (unknownMacosScenarios.length > 0) {
  throw new Error(`MACOS_SCENARIOS names no desktop scenario: ${unknownMacosScenarios.join(', ')}`);
}
const scenarioSeconds = (spec) => SCENARIO_SECONDS[scenarioName(spec)] ?? DEFAULT_SCENARIO_SECONDS;
const allSpecs = [
  ...new Set(
    (patterns.length ? patterns : config.specs).flatMap((pattern) => {
      const matches = globSync(pattern).filter((path) => statSync(path).isFile());
      if (matches.length === 0) throw new Error(`No desktop scenarios match ${pattern}`);
      return matches;
    }),
  ),
];
const shardLoad = Array.from({ length: Number(shard[2]) }, () => 0);
const specs = allSpecs
  .filter((spec) => patterns.length > 0 || inScenarioSet(scenarioName(spec)))
  .toSorted((a, b) => scenarioSeconds(b) - scenarioSeconds(a))
  .filter((spec) => {
    const lightest = shardLoad.indexOf(Math.min(...shardLoad));
    shardLoad[lightest] += scenarioSeconds(spec);
    return lightest === Number(shard[1]) - 1;
  });
const binary =
  process.env.RIVER_PILOT_TEST_BINARY ??
  desktopTestBinary({ build: !process.argv.includes('--no-build') });
const jobs = process.env.RIVER_PILOT_TEST_JOBS
  ? Number(process.env.RIVER_PILOT_TEST_JOBS)
  : Math.min(2, Math.max(1, availableParallelism()));
if (!Number.isInteger(jobs) || jobs < 1) {
  throw new Error(`RIVER_PILOT_TEST_JOBS must be a positive integer, got ${process.env.RIVER_PILOT_TEST_JOBS}`);
}
const results = resolve('test-results', `desktop-${Date.now()}-${process.pid}`);
const shared = specs.filter((spec) => !EXCLUSIVE_SCENARIOS.has(scenarioName(spec)));
const exclusive = specs.filter((spec) => EXCLUSIVE_SCENARIOS.has(scenarioName(spec)));
const failed = [];
let finished = 0;

console.log(
  `Desktop scenarios (${scenarioSet}): ${specs.length} in shard ${shard[0]} (${shared.length} up to ${jobs} at a time, then ${exclusive.length} alone). Results: ${results}`,
);

async function runScenario(spec) {
  const index = specs.indexOf(spec);
  const output = resolve(results, scenarioName(spec));
  const receipt = resolve(output, `executed-tests-${index}.jsonl`);
  const logPath = resolve(output, 'scenario.log');
  // A profile as the shell running the tests may name one: a scenario gives
  // its app and daemons none of it (`scenario-env.mjs`), so nothing appears
  // here, and a scenario that wrote here fails.
  const profile = resolve(output, 'inherited-profile');
  mkdirSync(output, { recursive: true });
  const started = Date.now();
  const screen = await ownDisplay();
  const log = openSync(logPath, 'w');
  const status = await new Promise((resolveStatus, reject) => {
    const child = spawn(process.execPath, ['scripts/desktop-scenario.mjs', ...args], {
      env: {
        ...process.env,
        ...(screen && { DISPLAY: screen.display }),
        RIVER_PILOT_HOME: profile,
        RIVER_PILOT_TEST_BINARY: binary,
        RIVER_PILOT_TEST_SPEC: resolve(spec),
        RIVER_PILOT_TEST_RESULTS: output,
        RIVER_PILOT_TEST_RECEIPT: receipt,
        ...(LONG_SCENARIOS[scenarioName(spec)] && {
          RIVER_PILOT_TEST_TIMEOUT_MS: String(LONG_SCENARIOS[scenarioName(spec)].test),
        }),
      },
      stdio: ['ignore', log, log],
    });
    closeSync(log);
    const timer = setTimeout(
      () => child.kill('SIGTERM'),
      LONG_SCENARIOS[scenarioName(spec)]?.scenario ?? SCENARIO_TIMEOUT_MS,
    );
    child.once('error', (error) => {
      clearTimeout(timer);
      reject(new Error(`Running desktop scenario ${spec}`, { cause: error }));
    });
    child.once('close', (code, signal) => {
      clearTimeout(timer);
      resolveStatus(code ?? signal);
    });
  }).finally(() => screen?.stop());
  const seconds = ((Date.now() - started) / 1000).toFixed(1);
  finished += 1;
  let verdict;
  if (status !== 0) {
    failed.push(spec);
    verdict = `FAILED (exit ${status})`;
  } else if (existsSync(profile)) {
    failed.push(spec);
    verdict = `FAILED (it wrote to ${profile}, the RIVER_PILOT_HOME it inherited)`;
  } else {
    try {
      verdict = `passed (${requireDesktopTests(receipt, resolve(spec))} tests)`;
    } catch (error) {
      failed.push(spec);
      verdict = `FAILED (${error.message})`;
    }
  }
  const header = `Desktop scenario ${finished}/${specs.length} ${verdict} in ${seconds}s: ${spec}`;
  const transcript = readFileSync(logPath, 'utf8').trimEnd();
  if (process.env.GITHUB_ACTIONS) {
    console.log(`::group::${header}\n${transcript}\n::endgroup::`);
  } else {
    console.log(`${header}\n${transcript}`);
  }
}

async function runOrRecord(spec) {
  try {
    await runScenario(spec);
  } catch (error) {
    failed.push(spec);
    console.log(`Desktop scenario FAILED (${error.message}): ${spec}`);
  }
}

const queue = [...shared];
await Promise.all(
  Array.from({ length: Math.min(jobs, queue.length) }, async () => {
    while (queue.length > 0) await runOrRecord(queue.shift());
  }),
);
for (const spec of exclusive) await runOrRecord(spec);

if (failed.length > 0) {
  console.log(
    `Desktop scenarios failed: ${failed.length}/${specs.length}. Results: ${results}\n${failed.map((spec) => `  ${spec}`).join('\n')}`,
  );
  process.exit(1);
}
console.log(`Desktop scenarios passed: ${specs.length}/${specs.length}. Results: ${results}`);
