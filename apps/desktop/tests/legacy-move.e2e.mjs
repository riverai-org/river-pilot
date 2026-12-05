import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { launchAgent, legacyDirectory, legacyManifest } from './legacy-store.mjs';

const old = legacyDirectory(process.env.HOME);
const moved = join(process.env.XDG_DATA_HOME, 'river-pilot');
const manifest = JSON.parse(readFileSync(legacyManifest(process.env.RIVER_PILOT_TEST_ROOT), 'utf8'));
const progressFile = join(old, 'store.migration.json');

const committed = () =>
  browser.execute(() => window.performance.getEntriesByName('river-pilot-startup-committed').length > 0);
const showsMove = () =>
  browser.execute(() => document.querySelector('.startup-migration progress') !== null);

async function until(ok, ms, what) {
  for (const end = Date.now() + ms; !(await ok());) {
    assert.ok(Date.now() < end, what);
    await new Promise((done) => setTimeout(done, 100));
  }
  return Date.now();
}

describe('Moving the Mac store from before the daemon', () => {
  it('shows the move while the daemon copies, then opens on the moved store', async () => {
    const progress = JSON.parse(readFileSync(progressFile, 'utf8'));
    await until(showsMove, 60_000, 'the window never showed the move while the copy was held');
    const released = Date.now();
    writeFileSync(process.env.RIVER_PILOT_TEST_LEGACY_GATE, 'release');
    const copied = await until(
      () => !existsSync(progressFile),
      240_000,
      'the copy did not finish within 240 s of its release',
    );
    const opened = await until(committed, 60_000, 'River Pilot did not open after the move');
    process.stdout.write(
      `legacy copy: ${progress.files_total} files, ${progress.bytes_total} bytes; copied ${copied - released} ms and window open ${opened - released} ms after release\n`,
    );
    await $(`.thread-row[data-thread="${manifest.thread}"]`).waitForExist({
      timeout: 30_000,
      timeoutMsg: 'the sidebar does not list the thread from the old store',
    });
  });

  it('started no other daemon while the copy ran', () => {
    assert.ok(
      !existsSync(launchAgent(process.env.HOME)),
      'the app wrote a LaunchAgent while the daemon copied the old store',
    );
    const status = spawnSync(process.env.RIVER_PILOT_TEST_BINARY, ['daemon', 'status'], {
      env: process.env,
      encoding: 'utf8',
      timeout: 10_000,
    });
    assert.equal(
      JSON.parse(status.stdout).pid,
      Number(process.env.RIVER_PILOT_TEST_DAEMON_PID),
      'the daemon that copied the store is not the one serving',
    );
  });

  it('copies the whole store and leaves the old one in place', () => {
    for (const [path, size] of manifest.files) {
      assert.equal(statSync(join(moved, path)).size, size, `copy of ${path}`);
      assert.equal(statSync(join(old, path)).size, size, `original of ${path}`);
    }
    assert.ok(existsSync(join(moved, 'threads.sqlite')), 'the moved store has no database');
    assert.equal(statSync(join(old, 'threads.sqlite')).size, manifest.database);
    assert.ok(
      existsSync(join(old, 'moved-to-river-pilot-daemon.txt')),
      'the old store has no moved marker',
    );
    assert.ok(!existsSync(join(moved, '.mac-copy')), 'the copy left its staging directory');
  });
});
