import { EventEmitter } from 'node:events';
import { execFileSync, spawn } from 'node:child_process';
import { existsSync, globSync, readFileSync, statSync } from 'node:fs';
import { resolve } from 'node:path';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { requireDesktopTests } from '../scripts/desktop-results.mjs';
import { ownDisplay } from '../scripts/desktop-display.mjs';

vi.mock('node:child_process', async (original) => ({
  ...(await original<typeof import('node:child_process')>()),
  execFileSync: vi.fn(),
  spawn: vi.fn(),
}));
vi.mock('node:fs', async (original) => ({
  ...(await original<typeof import('node:fs')>()),
  existsSync: vi.fn(() => false),
  globSync: vi.fn(),
  mkdirSync: vi.fn(),
  closeSync: vi.fn(),
  openSync: vi.fn(() => 3),
  readFileSync: vi.fn(() => ''),
  statSync: vi.fn(),
}));
vi.mock('../scripts/desktop-results.mjs', () => ({
  requireDesktopTests: vi.fn(() => 1),
}));
vi.mock('../scripts/desktop-display.mjs', () => ({
  ownDisplay: vi.fn(async () => undefined),
}));

const originalArgv = process.argv;
const specs = ['tests/first.e2e.mjs', 'tests/second.e2e.mjs', 'tests/startup-latency.e2e.mjs'];
let running: number;
let peakRunning: number;
let exitCode: number;

function fakeScenario() {
  running += 1;
  peakRunning = Math.max(peakRunning, running);
  const child = Object.assign(new EventEmitter(), { kill: vi.fn() });
  setTimeout(() => {
    running -= 1;
    child.emit('close', exitCode, null);
  }, 5);
  return child as unknown as ReturnType<typeof spawn>;
}

beforeEach(() => {
  vi.resetModules();
  vi.clearAllMocks();
  running = 0;
  peakRunning = 0;
  exitCode = 0;
  vi.stubEnv('RIVER_PILOT_TEST_BINARY', undefined);
  vi.stubEnv('RIVER_PILOT_TEST_REMOTE_BINARY', undefined);
  vi.stubEnv('RIVER_PILOT_TEST_SPEC', undefined);
  vi.stubEnv('RIVER_PILOT_TEST_JOBS', '2');
  vi.stubEnv('RIVER_PILOT_TEST_SHARD', undefined);
  vi.stubEnv('RIVER_PILOT_TEST_SCENARIOS', undefined);
  vi.spyOn(console, 'log').mockImplementation(() => {});
  vi.spyOn(process, 'exit').mockImplementation(() => undefined as never);
  process.argv = [process.execPath, 'scripts/desktop-test.mjs'];
  vi.mocked(globSync).mockReturnValue(specs);
  vi.mocked(statSync).mockReturnValue({ isFile: () => true } as ReturnType<typeof statSync>);
  vi.mocked(execFileSync).mockReturnValue(
    JSON.stringify({ target_directory: '/tmp/cargo-output' }),
  );
  vi.mocked(spawn).mockImplementation(fakeScenario);
});

afterEach(() => {
  process.argv = originalArgv;
  vi.unstubAllEnvs();
  vi.restoreAllMocks();
});

it('runs each scenario on a display of its own and stops it once the scenario ends', async () => {
  vi.stubEnv('RIVER_PILOT_TEST_BINARY', '/bazel/river_pilot_desktop_test_bin');
  const stops: ReturnType<typeof vi.fn>[] = [];
  vi.mocked(ownDisplay).mockImplementation(async () => {
    const stop = vi.fn();
    stops.push(stop);
    return { display: `:${40 + stops.length}`, stop };
  });

  await import('../scripts/desktop-test.mjs');

  expect(spawn).toHaveBeenCalledTimes(specs.length);
  const displays = vi.mocked(spawn).mock.calls.map(([, , options]) => options?.env?.DISPLAY);
  expect(new Set(displays).size).toBe(specs.length);
  expect(displays.every((display) => /^:4\d$/.test(String(display)))).toBe(true);
  expect(stops).toHaveLength(specs.length);
  for (const stop of stops) expect(stop).toHaveBeenCalledTimes(1);
});

it.each([false, true])('uses supplied binaries without Cargo (--no-build=%s)', async (noBuild) => {
  vi.stubEnv('RIVER_PILOT_TEST_BINARY', '/bazel/river_pilot_desktop_test_bin');
  if (noBuild) process.argv.push('--no-build');

  await import('../scripts/desktop-test.mjs');

  expect(execFileSync).not.toHaveBeenCalled();
  expect(spawn).toHaveBeenCalledTimes(specs.length);
  for (const spec of specs) {
    expect(spawn).toHaveBeenCalledWith(
      process.execPath,
      ['scripts/desktop-scenario.mjs'],
      expect.objectContaining({
        env: expect.objectContaining({
          RIVER_PILOT_TEST_BINARY: '/bazel/river_pilot_desktop_test_bin',
          RIVER_PILOT_TEST_SPEC: resolve(spec),
        }),
      }),
    );
    expect(requireDesktopTests).toHaveBeenCalledWith(expect.any(String), resolve(spec));
  }
  expect(process.exit).not.toHaveBeenCalled();
});

it('runs scenarios concurrently up to RIVER_PILOT_TEST_JOBS and latency scenarios alone', async () => {
  vi.stubEnv('RIVER_PILOT_TEST_BINARY', '/bazel/river_pilot_desktop_test_bin');
  const order: string[] = [];
  vi.mocked(spawn).mockImplementation((...call) => {
    order.push((call[2] as { env: Record<string, string> }).env.RIVER_PILOT_TEST_SPEC);
    return fakeScenario();
  });

  await import('../scripts/desktop-test.mjs');

  expect(peakRunning).toBe(2);
  expect(order.at(-1)).toBe(resolve('tests/startup-latency.e2e.mjs'));
});

it('reports every failed scenario and exits non-zero after running all of them', async () => {
  vi.stubEnv('RIVER_PILOT_TEST_BINARY', '/bazel/river_pilot_desktop_test_bin');
  exitCode = 1;

  await import('../scripts/desktop-test.mjs');

  expect(spawn).toHaveBeenCalledTimes(specs.length);
  expect(requireDesktopTests).not.toHaveBeenCalled();
  expect(process.exit).toHaveBeenCalledWith(1);
  expect(readFileSync).toHaveBeenCalledTimes(specs.length);
});

it('balances shards by expected duration, heaviest scenarios first', async () => {
  vi.stubEnv('RIVER_PILOT_TEST_BINARY', '/bazel/river_pilot_desktop_test_bin');
  vi.mocked(globSync).mockReturnValue([
    'tests/first.e2e.mjs',
    'tests/desktop.e2e.mjs',
    'tests/second.e2e.mjs',
    'tests/attach.e2e.mjs',
  ]);
  const shardSpecs = async (shard: string) => {
    vi.resetModules();
    vi.mocked(spawn).mockClear();
    vi.stubEnv('RIVER_PILOT_TEST_SHARD', shard);
    await import('../scripts/desktop-test.mjs');
    return vi.mocked(spawn).mock.calls.map(([, , options]) => options?.env?.RIVER_PILOT_TEST_SPEC);
  };

  expect(await shardSpecs('1/2')).toEqual([resolve('tests/desktop.e2e.mjs')]);
  expect(await shardSpecs('2/2')).toEqual([
    resolve('tests/attach.e2e.mjs'),
    resolve('tests/first.e2e.mjs'),
    resolve('tests/second.e2e.mjs'),
  ]);
});

it.each([
  ['macos', ['tests/startup-latency.e2e.mjs']],
  ['portable', ['tests/first.e2e.mjs', 'tests/second.e2e.mjs']],
  ['all', specs],
])('RIVER_PILOT_TEST_SCENARIOS=%s selects its scenarios before sharding', async (set, expected) => {
  vi.stubEnv('RIVER_PILOT_TEST_BINARY', '/bazel/river_pilot_desktop_test_bin');
  vi.stubEnv('RIVER_PILOT_TEST_SCENARIOS', set);

  await import('../scripts/desktop-test.mjs');

  const ran = vi.mocked(spawn).mock.calls.map(([, , options]) => options?.env?.RIVER_PILOT_TEST_SPEC);
  expect(ran.toSorted()).toEqual(expected.map((spec) => resolve(spec)).toSorted());
});

it('runs an explicit --spec whatever RIVER_PILOT_TEST_SCENARIOS selects', async () => {
  vi.stubEnv('RIVER_PILOT_TEST_BINARY', '/bazel/river_pilot_desktop_test_bin');
  vi.stubEnv('RIVER_PILOT_TEST_SCENARIOS', 'portable');
  vi.mocked(globSync).mockReturnValue(['tests/startup-latency.e2e.mjs']);
  process.argv.push('--spec', 'tests/startup-latency.e2e.mjs');

  await import('../scripts/desktop-test.mjs');

  expect(spawn).toHaveBeenCalledTimes(1);
});

it('rejects an unknown RIVER_PILOT_TEST_SCENARIOS value', async () => {
  vi.stubEnv('RIVER_PILOT_TEST_BINARY', '/bazel/river_pilot_desktop_test_bin');
  vi.stubEnv('RIVER_PILOT_TEST_SCENARIOS', 'linux');

  await expect(import('../scripts/desktop-test.mjs')).rejects.toThrow(/RIVER_PILOT_TEST_SCENARIOS/);

  expect(spawn).not.toHaveBeenCalled();
});

it('rejects a RIVER_PILOT_TEST_SHARD value that is not index/count', async () => {
  vi.stubEnv('RIVER_PILOT_TEST_BINARY', '/bazel/river_pilot_desktop_test_bin');
  vi.stubEnv('RIVER_PILOT_TEST_SHARD', '3/2');

  await expect(import('../scripts/desktop-test.mjs')).rejects.toThrow(/RIVER_PILOT_TEST_SHARD/);

  expect(spawn).not.toHaveBeenCalled();
});

it('rejects a RIVER_PILOT_TEST_JOBS value that is not a positive integer', async () => {
  vi.stubEnv('RIVER_PILOT_TEST_BINARY', '/bazel/river_pilot_desktop_test_bin');
  vi.stubEnv('RIVER_PILOT_TEST_JOBS', 'auto');

  await expect(import('../scripts/desktop-test.mjs')).rejects.toThrow(/RIVER_PILOT_TEST_JOBS/);

  expect(spawn).not.toHaveBeenCalled();
});

it('counts a scenario without a valid receipt as failed and keeps running the rest', async () => {
  vi.stubEnv('RIVER_PILOT_TEST_BINARY', '/bazel/river_pilot_desktop_test_bin');
  vi.mocked(requireDesktopTests).mockImplementationOnce(() => {
    throw new Error('no receipt');
  });

  await import('../scripts/desktop-test.mjs');

  expect(spawn).toHaveBeenCalledTimes(specs.length);
  expect(process.exit).toHaveBeenCalledWith(1);
  expect(console.log).toHaveBeenCalledWith(expect.stringContaining('FAILED (no receipt)'));
});

it('gives every scenario a profile of its own and fails one that wrote to it', async () => {
  vi.stubEnv('RIVER_PILOT_TEST_BINARY', '/bazel/river_pilot_desktop_test_bin');
  vi.stubEnv('RIVER_PILOT_HOME', '/home/someone/.river-pilot-profile');
  const profiles = new Map<string, { profile: string; results: string }>();
  vi.mocked(spawn).mockImplementation((_command, _args, options) => {
    const env = (options as { env: Record<string, string> }).env;
    profiles.set(env.RIVER_PILOT_TEST_SPEC, { profile: env.RIVER_PILOT_HOME, results: env.RIVER_PILOT_TEST_RESULTS });
    return fakeScenario();
  });
  vi.mocked(existsSync).mockImplementation(
    (path) => path === profiles.get(resolve('tests/second.e2e.mjs'))?.profile,
  );

  await import('../scripts/desktop-test.mjs');

  expect(profiles.size).toBe(specs.length);
  for (const { profile, results } of profiles.values()) {
    expect(profile).toBe(resolve(results, 'inherited-profile'));
  }
  expect(requireDesktopTests).toHaveBeenCalledTimes(specs.length - 1);
  expect(process.exit).toHaveBeenCalledWith(1);
  expect(console.log).toHaveBeenCalledWith(
    expect.stringMatching(
      /FAILED \(it wrote to \S+inherited-profile, the RIVER_PILOT_HOME it inherited\).*second\.e2e\.mjs/,
    ),
  );
});

it('records a scenario that fails to start and still runs the others', async () => {
  vi.stubEnv('RIVER_PILOT_TEST_BINARY', '/bazel/river_pilot_desktop_test_bin');
  vi.mocked(spawn).mockImplementationOnce(() => {
    const child = Object.assign(new EventEmitter(), { kill: vi.fn() });
    setTimeout(() => child.emit('error', new Error('EAGAIN')), 5);
    return child as unknown as ReturnType<typeof spawn>;
  });

  await import('../scripts/desktop-test.mjs');

  expect(spawn).toHaveBeenCalledTimes(specs.length);
  expect(requireDesktopTests).toHaveBeenCalledTimes(specs.length - 1);
  expect(process.exit).toHaveBeenCalledWith(1);
});

it('builds the local test binary once before running any scenarios', async () => {
  await import('../scripts/desktop-test.mjs');

  expect(vi.mocked(execFileSync).mock.calls.map(([command, args]) => [command, args])).toEqual([
    ['cargo', ['metadata', '--no-deps', '--format-version', '1']],
    ['pnpm', ['run', 'build']],
    [
      'pnpm',
      [
        'exec',
        'tauri',
        'build',
        '--debug',
        '--no-bundle',
        '--features',
        'desktop-test',
        '--config',
        'src-tauri/tauri.test.conf.json',
      ],
    ],
  ]);
  expect(Math.max(...vi.mocked(execFileSync).mock.invocationCallOrder)).toBeLessThan(
    Math.min(...vi.mocked(spawn).mock.invocationCallOrder),
  );
  for (const call of vi.mocked(spawn).mock.calls) {
    expect(call[2]).toMatchObject({
      env: {
        RIVER_PILOT_TEST_BINARY: '/tmp/cargo-output/river-pilot-desktop-tests/debug/river-pilot',
      },
    });
  }
});

it('keeps local --no-build lookup without rebuilding the binary', async () => {
  process.argv.push('--no-build');

  await import('../scripts/desktop-test.mjs');

  expect(vi.mocked(execFileSync).mock.calls.map(([command, args]) => [command, args])).toEqual([
    ['cargo', ['metadata', '--no-deps', '--format-version', '1']],
  ]);
  expect(spawn).toHaveBeenCalledTimes(specs.length);
});
