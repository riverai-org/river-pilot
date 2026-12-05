import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it, vi } from 'vitest';
import { runGuarded } from '../scripts/focus-guard.mjs';

const ready = `process.stdout.write('{"ready":true}\\n'); setInterval(() => {}, 1000);`;
const options = (source: string, timeout = 3000) => ({
  env: process.env,
  timeout,
  monitor: { command: process.execPath, args: ['-e', source] },
});

describe('desktop focus guard', () => {
  it('preserves the test command exit status', async () => {
    expect(await runGuarded(process.execPath, ['-e', 'process.exit(7)'], options(ready))).toBe(7);
  });

  it('stops the running test process on a transient activation', async () => {
    const directory = await mkdtemp(join(tmpdir(), 'river-pilot-focus-guard-'));
    const marker = join(directory, 'runner');
    const kill = vi.spyOn(process, 'kill');
    try {
      const monitor = `
        const fs = require('node:fs');
        process.stdout.write('{"ready":true}\\n');
        setInterval(() => {
          if (fs.existsSync(${JSON.stringify(marker)})) {
            process.stdout.write('{"violation":"Test app activated","pid":123}\\n'.repeat(3));
          }
        }, 10);
      `;
      const runner = `const fs = require('node:fs'); fs.writeFileSync(${JSON.stringify(marker)} + '.tmp', String(process.pid)); fs.renameSync(${JSON.stringify(marker)} + '.tmp', ${JSON.stringify(marker)}); setInterval(() => {}, 1000);`;
      await expect(runGuarded(process.execPath, ['-e', runner], options(monitor))).rejects.toThrow(
        'Test app activated',
      );
      const pid = Number(await readFile(marker, 'utf8'));
      expect(() => process.kill(pid, 0)).toThrow();
      expect(kill.mock.calls.filter(([target]) => target === -pid)).toHaveLength(1);
    } finally {
      kill.mockRestore();
      await rm(directory, { recursive: true, force: true });
    }
  });

  it('refuses to run without a ready monitor', async () => {
    await expect(
      runGuarded(
        process.execPath,
        ['-e', 'process.exit(0)'],
        options('setInterval(() => {}, 1000)', 50),
      ),
    ).rejects.toThrow('did not start');
  });

  it('fails if the monitor exits', async () => {
    await expect(
      runGuarded(
        process.execPath,
        ['-e', 'setInterval(() => {}, 1000)'],
        options('process.exit(0)'),
      ),
    ).rejects.toThrow('monitor exited');
  });

  it('fails if the monitor cannot launch', async () => {
    await expect(
      runGuarded(process.execPath, ['-e', 'process.exit(0)'], {
        ...options(ready),
        monitor: { command: '/nonexistent/river-pilot-focus-monitor', args: [] },
      }),
    ).rejects.toThrow('Starting desktop focus monitor');
  });
});
