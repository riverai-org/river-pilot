import { spawnSync } from 'node:child_process';
import { mkdtemp, mkdir, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { desktopTestBinary } from './cargo-app.mjs';
import { runGuarded } from './focus-guard.mjs';
import { childPort } from './test-port.mjs';

const root = await mkdtemp(join(tmpdir(), 'river-pilot-live-'));
const port = await childPort();
const workspace = join(root, 'workspace');
await mkdir(workspace);
await writeFile(join(workspace, 'sentinel.txt'), 'river-pilot-sentinel-42');
for (const args of [
  ['init', '-b', 'trunk'],
  ['add', 'sentinel.txt'],
  ['-c', 'user.name=River Pilot Live', '-c', 'user.email=live@example.invalid', 'commit', '-m', 'seed'],
]) {
  const result = spawnSync('git', args, { cwd: workspace, stdio: 'pipe' });
  if (result.status !== 0) throw new Error(String(result.stderr));
}
const env = {
  ...process.env,
  RIVER_PILOT_TEST_BINARY: desktopTestBinary({ build: !process.argv.includes('--no-build') }),
  RIVER_PILOT_DATA_DIR: join(root, 'data'),
  RIVER_PILOT_BACKGROUND: '1',
  RIVER_PILOT_TEST_WORKSPACE: workspace,
  RIVER_PILOT_TEST_PORT: String(port),
  RIVER_PILOT_TEST_SPEC: './tests/live.e2e.mjs',
};
delete env.RIVER_PILOT_TEST_MODE;
const args = ['exec', 'wdio', 'run', 'wdio.conf.mjs'];
const status =
  process.platform === 'darwin'
    ? await runGuarded('pnpm', args, {
        env,
        monitor: {
          command: '/usr/bin/swift',
          args: ['scripts/watch-test-focus.swift', env.RIVER_PILOT_TEST_BINARY],
        },
      })
    : (spawnSync('pnpm', args, { env, stdio: 'inherit' }).status ?? 1);
if (status !== 0) process.exit(status);
process.stdout.write(`Live smoke data: ${root}\n`);
