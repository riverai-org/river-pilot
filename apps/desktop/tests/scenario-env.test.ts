import { spawnSync } from 'node:child_process';
import { globSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { expect, it } from 'vitest';
import {
  DAEMON_TEST_VARIABLES,
  HARNESS_INPUTS,
  scenarioEnvironment,
} from '../scripts/scenario-env.mjs';
import { throwawayHosts } from './throwaway-host.mjs';

it('keeps nothing of the inherited environment that could reach real state', () => {
  const kept = scenarioEnvironment({
    PATH: '/usr/bin',
    DISPLAY: ':99',
    RIVER_PILOT_HOME: '/home/someone/.river-pilot-profile',
    RIVER_PILOT_THREAD_ID: 'a-thread',
    RIVER_PILOT_TOOL_PARENT_ARGC: '2',
    RIVER_PILOT_DEV: '1',
    RIVER_PILOT_HUB_COMMAND: '["river-pilot-daemon","link"]',
    RIVER_PILOT_DATA_DIR: '/home/someone/.local/share/river-pilot',
    RIVER_PILOT_CONFIG_DIR: '/home/someone/.config/river-pilot',
    RIVER_PILOT_CONFIG_POLICY__SHELL: 'auto',
    RIVER_PILOT_DAEMON_DIR: '/opt/river-pilot',
    RIVER_PILOT_TEST_USER_RUNTIME_DIR: '/run/user/1000',
    GIT_DIR: '/home/someone/repo/.git',
    RIVER_PILOT_TEST_RESULTS: '/tmp/results',
    RIVER_PILOT_TEST_BAD_WIFI: '1',
  });
  expect(kept).toEqual({
    PATH: '/usr/bin',
    DISPLAY: ':99',
    RIVER_PILOT_TEST_RESULTS: '/tmp/results',
    RIVER_PILOT_TEST_BAD_WIFI: '1',
  });
});

// The files that run in a scenario's environment: its spec, the helpers and
// fixtures the spec and the runner start, and WebdriverIO's configuration.
const scenarioFiles = [...globSync('tests/**/*.mjs'), 'wdio.conf.mjs'];

/**
 * The `RIVER_PILOT_*` names `source` reads from `process.env`, or from an `env`
 * it was handed (a helper's parameter, or `const env = process.env`).
 */
function riverPilotReads(source: string) {
  const names = [
    ...source.matchAll(/\b(?:process\.env|env)\.(RIVER_PILOT_[A-Z0-9_]+)/g),
    ...source.matchAll(/\b(?:process\.env|env)\[\s*['"`](RIVER_PILOT_[A-Z0-9_]+)['"`]\s*\]/g),
  ].map((match) => match[1]);
  for (const [, fields] of source.matchAll(/\{([^{}]*)\}\s*=\s*process\.env\b/g)) {
    names.push(...(fields.match(/RIVER_PILOT_[A-Z0-9_]+/g) ?? []));
  }
  return names;
}

/** Whether `source` keeps `process.env` under a name `riverPilotReads` does not follow. */
function aliasesTheEnvironment(source: string) {
  return /\b(?:const|let|var)\s+(?!env\b)[A-Za-z_$][\w$]*\s*=\s*process\.env\b(?!\s*[.[])/.test(
    source,
  );
}

const read = new Set(scenarioFiles.flatMap((file) => riverPilotReads(readFileSync(file, 'utf8'))));
const runner = readFileSync('scripts/desktop-scenario.mjs', 'utf8');
const setByRunner = new Set([
  ...Object.keys(DAEMON_TEST_VARIABLES),
  ...[...runner.matchAll(/(?:^|[\s{,])(RIVER_PILOT_[A-Z0-9_]+)\s*:/gm)].map((match) => match[1]),
  ...[...runner.matchAll(/\benv\.(RIVER_PILOT_[A-Z0-9_]+)\s*(?:\?\?)?=(?!=)/g)].map((match) => match[1]),
]);

it('passes every RIVER_PILOT_ variable a scenario reads that the runner does not set', () => {
  const missing = [...read].filter((name) => !setByRunner.has(name) && !HARNESS_INPUTS.has(name));
  expect(missing).toEqual([]);
});

it('finds a RIVER_PILOT_ variable read by name, by key, by destructuring or from an env', () => {
  expect(
    riverPilotReads(
      "process.env.RIVER_PILOT_A; process.env['RIVER_PILOT_B']; const { RIVER_PILOT_C, PATH: path } = process.env; env.RIVER_PILOT_D;",
    ),
  ).toEqual(['RIVER_PILOT_A', 'RIVER_PILOT_D', 'RIVER_PILOT_B', 'RIVER_PILOT_C']);
  expect(aliasesTheEnvironment('const vars = process.env; vars.RIVER_PILOT_E;')).toBe(true);
  expect(
    aliasesTheEnvironment(
      "const env = process.env; spawn(cmd, { env: process.env }); const peer = { ...process.env, A: '1' };",
    ),
  ).toBe(false);
});

it('reads process.env only in ways the check above follows', () => {
  expect(scenarioFiles.filter((file) => aliasesTheEnvironment(readFileSync(file, 'utf8')))).toEqual(
    [],
  );
});

it('passes only RIVER_PILOT_ variables a scenario reads', () => {
  expect([...HARNESS_INPUTS].filter((name) => !read.has(name))).toEqual([]);
});

it('names the machine by its fixture name in every daemon a scenario starts', () => {
  expect(DAEMON_TEST_VARIABLES).toEqual({ RIVER_PILOT_TEST_MODE: '1', RIVER_PILOT_TEST_HOST_NAME: 'devbox' });
  // The runner gives its own daemons the whole list.
  for (const name of Object.keys(DAEMON_TEST_VARIABLES)) {
    expect(runner).not.toMatch(new RegExp(`\\b${name}\\s*:`));
  }
  expect(runner).toMatch(/\.\.\.DAEMON_TEST_VARIABLES,/);
});

it("restores the test variables in a throwaway host's sealed session, and nothing else of the scenario's", async () => {
  const root = mkdtempSync(join(tmpdir(), 'river-pilot-throwaway-'));
  try {
    const { ssh } = await throwawayHosts(root, '/bin/false');
    // The scenario's daemon runs the stand-in with the scenario's environment.
    const session = spawnSync(ssh, ['box', 'env'], {
      encoding: 'utf8',
      env: { PATH: process.env.PATH, RIVER_PILOT_TEST_HOST_NAME: 'leaked', RIVER_PILOT_TEST_ROOT: root },
    });
    expect(session.status).toBe(0);
    const seen = Object.fromEntries(
      session.stdout
        .trim()
        .split('\n')
        .map((line) => [line.slice(0, line.indexOf('=')), line.slice(line.indexOf('=') + 1)]),
    );
    const riverPilot = Object.fromEntries(
      Object.entries(seen).filter(
        ([name]) => name.startsWith('RIVER_PILOT_TEST_') && name !== 'RIVER_PILOT_TEST_USER_RUNTIME_DIR',
      ),
    );
    expect(riverPilot).toEqual(DAEMON_TEST_VARIABLES);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
