import { spawn, spawnSync, type ChildProcess } from 'node:child_process';
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, expect, it } from 'vitest';
import { linuxLauncher } from '../scripts/cli-launcher.mjs';

let root: string;
let home: string;
let launcherPath: string;
/** Processes a test started, stopped after it. */
const started: ChildProcess[] = [];
let stopped = 0;

function stopWindows() {
  for (const child of started.splice(0)) {
    child.kill();
    stopped++;
  }
}

function executable(path: string, body: string) {
  mkdirSync(join(path, '..'), { recursive: true });
  writeFileSync(path, `#!/bin/sh\n${body}\n`);
  chmodSync(path, 0o755);
}

/** What the dev binary saw when the launcher started it. */
async function devRun(): Promise<{
  hub: string;
  args: string;
  config: string;
  data: string;
  daemons: string;
}> {
  const path = join(root, 'dev-ran');
  for (let waited = 0; !existsSync(path) && waited < 5000; waited += 20) {
    await new Promise((done) => setTimeout(done, 20));
  }
  const [hub, args, config, data, daemons] = readFileSync(path, 'utf8').split('\n');
  return { hub, args, config, data, daemons };
}

function launch(...args: string[]) {
  return spawnSync(launcherPath, args, {
    cwd: root,
    encoding: 'utf8',
    // The installer and its systemd unit use ~/.local/share whatever this says.
    // The launcher's pgrep is the test's own: it names only the windows a test
    // runs, never a dev River Pilot this machine happens to run meanwhile.
    env: {
      PATH: `${join(root, 'stubs')}:${process.env.PATH}`,
      HOME: home,
      XDG_DATA_HOME: join(root, 'elsewhere'),
    },
  });
}

/**
 * Runs a stand-in for a dev window: a program named `river-pilot` in another
 * checkout, which the launcher's pgrep then names. It is a copy of Node,
 * which runs as itself under any name; a multicall coreutils, as newer
 * distributions ship, would not run as `river-pilot`.
 */
async function devWindow(env: NodeJS.ProcessEnv) {
  // Each in its own checkout: a window just stopped may still be running its copy.
  const program = join(root, `other-${started.length + stopped}/target/debug/river-pilot`);
  mkdirSync(join(program, '..'), { recursive: true });
  copyFileSync(process.execPath, program);
  chmodSync(program, 0o755);
  const child = spawn(program, ['-e', 'setTimeout(() => {}, 60_000)'], { env, stdio: 'ignore' });
  started.push(child);
  await new Promise((done, failed) => child.once('spawn', done).once('error', failed));
  writeFileSync(join(root, 'windows'), `${child.pid}\n`);
}

beforeEach(() => {
  root = realpathSync(mkdtempSync(join(tmpdir(), 'river-pilot-linux-cli-')));
  home = join(root, 'home');
  mkdirSync(home);
  const bin = join(root, 'target/debug/river-pilot');
  executable(
    bin,
    `printf '%s\\n%s\\n%s\\n%s\\n%s\\n' "\${RIVER_PILOT_HUB_COMMAND:-}" "$*" "\${RIVER_PILOT_CONFIG_DIR:-}" "\${XDG_DATA_HOME:-}" "\${RIVER_PILOT_DAEMON_DIR:-}" > "${root}/dev-ran.tmp" && mv "${root}/dev-ran.tmp" "${root}/dev-ran"`,
  );
  launcherPath = join(root, 'river-pilot');
  writeFileSync(launcherPath, linuxLauncher({ bin, daemons: join(root, 'daemons') }));
  chmodSync(launcherPath, 0o755);
  executable(join(root, 'stubs/pgrep'), `cat "${root}/windows" 2>/dev/null || true`);
});

afterEach(() => {
  stopWindows();
  // Each stand-in window is a whole copy of Node.
  rmSync(root, { recursive: true, force: true });
});

it('attaches the dev window to the daemon the installer runs, with its config', async () => {
  const daemon = join(home, '.local/share/river-pilot/daemon/current/river-pilot-daemon');
  executable(daemon, 'exit 0');
  const result = launch(root);
  expect(result.status).toBe(0);
  const run = await devRun();
  expect(JSON.parse(run.hub)).toEqual([
    '/usr/bin/env',
    '-u',
    'RIVER_PILOT_DEV',
    '-u',
    'XDG_DATA_HOME',
    daemon,
    'link',
  ]);
  expect(run.args).toBe(root);
  expect(run.config).toBe(join(home, '.config/river-pilot'));
  expect(run.data).toBe(join(home, '.local/share/river-pilot-attached'));
  expect(run.daemons).toBe(join(root, 'daemons'));
});

it('runs the dev build its own daemon with no installed daemon, or on request', async () => {
  let result = launch(root);
  expect(result.status).toBe(0);
  expect(result.stderr).toContain('own daemon');
  expect((await devRun()).hub).toBe('');

  executable(join(home, '.local/share/river-pilot/daemon/current/river-pilot-daemon'), 'exit 0');
  spawnSync('rm', [join(root, 'dev-ran')]);
  result = launch('--dev-daemon', root);
  expect(result.status).toBe(0);
  const run = await devRun();
  expect(run.hub).toBe('');
  expect(run.config).toBe('');
});

// The check reads each window's /proc entry, which only Linux has.
it.runIf(process.platform === 'linux')(
  'refuses a launch on the other daemon than the dev window already running',
  async () => {
    executable(join(home, '.local/share/river-pilot/daemon/current/river-pilot-daemon'), 'exit 0');
    // A window on its own dev daemon: attaching to the installed one is refused.
    await devWindow({ PATH: process.env.PATH });
    let result = launch(root);
    expect(result.status).toBe(1);
    expect(result.stderr).toContain(
      'already running on its own dev daemon, and this launch asks for the installed daemon',
    );
    // The same daemon as the running window: the launch goes ahead.
    result = launch('--dev-daemon', root);
    expect(result.status).toBe(0);
    expect((await devRun()).hub).toBe('');

    // A window attached to the installed daemon: a dev-daemon launch is refused.
    stopWindows();
    await devWindow({ PATH: process.env.PATH, RIVER_PILOT_HUB_COMMAND: '[]' });
    result = launch('--dev-daemon', root);
    expect(result.status).toBe(1);
    expect(result.stderr).toContain(
      'already running on the installed daemon, and this launch asks for its own dev daemon',
    );
  },
);

it("sends this machine's daemon commands to the installed daemon, and other hosts' to the dev build", () => {
  const daemon = join(home, '.local/share/river-pilot/daemon/current/river-pilot-daemon');
  executable(daemon, `printf 'installed %s|%s' "$*" "\${RIVER_PILOT_CONFIG_DIR:-}"`);
  expect(launch('daemon', 'status').stdout).toBe(`installed status|${join(home, '.config/river-pilot')}`);
  expect(launch('daemon', 'send', '--thread', 't', 'hi').stdout).toBe(
    `installed send --thread t hi|${join(home, '.config/river-pilot')}`,
  );
  launch('daemon', 'status', 'vm-ada');
  expect(readFileSync(join(root, 'dev-ran'), 'utf8').split('\n')[1]).toBe('daemon status vm-ada');
});
