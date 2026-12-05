// A stand-in `Xvfb` on PATH, run for real: the runner fails fast on one that
// exits at once, and ends its own when it is itself ended.
import { spawn } from 'node:child_process';
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { afterEach, beforeEach, expect, it } from 'vitest';
import { ownDisplay } from '../scripts/desktop-display.mjs';

let dir: string;
let path: string | undefined;

function standIn(script: string) {
  const xvfb = join(dir, 'Xvfb');
  writeFileSync(xvfb, `#!/bin/sh\n${script}\n`);
  chmodSync(xvfb, 0o755);
}

function alive(pid: number) {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), 'river-pilot-xvfb-'));
  path = process.env.PATH;
  process.env.PATH = `${dir}:${path}`;
});

afterEach(() => {
  process.env.PATH = path;
  rmSync(dir, { recursive: true, force: true });
});

it.runIf(process.platform === 'linux')(
  'fails at once, with what it printed, when Xvfb exits at once',
  async () => {
    standIn('echo "(EE) Fatal server error: no screens found" >&2\nexit 1');

    await expect(ownDisplay()).rejects.toThrow(
      'Xvfb exited (1) before naming its display: (EE) Fatal server error: no screens found',
    );
  },
);

it.runIf(process.platform === 'linux')(
  'ends its Xvfb when the runner is ended by a signal',
  async () => {
    const pidFile = join(dir, 'xvfb.pid');
    standIn(`echo $$ > "${pidFile}"\necho 42 >&3\nexec 3>&-\nexec sleep 300`);
    const runner = spawn(
      process.execPath,
      [
        '--input-type=module',
        '-e',
        `const { ownDisplay } = await import(${JSON.stringify(resolve('scripts/desktop-display.mjs'))});
         const screen = await ownDisplay();
         console.log(screen.display);
         setInterval(() => {}, 1000);`,
      ],
      { env: process.env, stdio: ['ignore', 'pipe', 'inherit'] },
    );
    const display = await new Promise<string>((named) =>
      runner.stdout.once('data', (chunk) => named(String(chunk).trim())),
    );
    expect(display).toBe(':42');
    const xvfb = Number(readFileSync(pidFile, 'utf8'));
    expect(alive(xvfb)).toBe(true);

    const ended = new Promise((settle) => runner.once('exit', (_code, signal) => settle(signal)));
    runner.kill('SIGTERM');

    expect(await ended).toBe('SIGTERM');
    await expect.poll(() => alive(xvfb)).toBe(false);
  },
);
