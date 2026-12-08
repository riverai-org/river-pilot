import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { after, describe, it } from 'mocha';
import { startDecisionFixture } from './needs-decision-fixture.mjs';
import { answers, differences, manifestPath, positionDifferences, readStore } from './upgrade-from-release.mjs';

const root = process.env.RIVER_PILOT_TEST_ROOT;
const manifest = JSON.parse(readFileSync(manifestPath(root), 'utf8'));
const stores = {
  hub: [process.env.RIVER_PILOT_DATA_DIR, process.env.RIVER_PILOT_CONFIG_DIR],
  peer: [join(root, 'peer', 'data'), join(root, 'peer', 'config', 'river-pilot')],
};
const lost = () =>
  Object.entries(stores).flatMap(([name, dirs]) =>
    // The peer caches the hub's threads and warps once the hub links to it.
    differences(manifest[name], readStore(...dirs), name === 'peer').map(
      (line) => `${name} ${line}`,
    ),
  );

const active = Object.entries(manifest.hub.threads)
  .filter(([, shown]) => JSON.parse(shown).placement === 'active')
  .map(([id]) => id);

const sidebar = () =>
  browser.execute(() =>
    [...document.querySelectorAll('.thread-row[data-thread]')].map((row) => row.dataset.thread),
  );

async function opensWithEveryThread() {
  // Threads idle for over an hour sit behind a fold row; open each to count every thread.
  const unfold = () =>
    browser.execute(() => {
      for (const fold of document.querySelectorAll('.thread-fold[aria-expanded="false"]'))
        fold.click();
    });
  await browser.waitUntil(
    async () => {
      await unfold();
      return (await sidebar()).length >= active.length;
    },
    {
      timeout: 60_000,
      timeoutMsg: `the sidebar never showed the ${active.length} active threads the published build had`,
    },
  );
  assert.equal(await $('[aria-label$=" setup"]').isExisting(), false, 'the window opened on setup');
  const shown = (await sidebar()).filter((id) => active.includes(id));
  assert.deepEqual(shown, active, 'the sidebar lost or reordered the active threads');
}

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI__.core.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(response.error, undefined, `${command} failed`);
  return response.value;
}
const workflow = (threadId, operation, input = {}) =>
  invoke('workflow', { threadId, operation, input });

async function stopDaemon(child, what) {
  if (!child || child.exitCode !== null) return;
  const exited = once(child, 'exit');
  child.kill('SIGTERM');
  await Promise.race([
    exited,
    new Promise((_, fail) => setTimeout(() => fail(new Error(`${what} did not stop`)), 30_000)),
  ]);
}

const candidate = [process.env.RIVER_PILOT_TEST_BINARY, 'daemon'];
const published = [process.env.RIVER_PILOT_TEST_RELEASED_DAEMON];
let restarted;
let rolledBack;
let postUpgrade;

describe('Upgrade from the published build', () => {
  after(async () => {
    await stopDaemon(restarted, 'the candidate daemon');
    await stopDaemon(rolledBack, 'the published daemon');
  });

  it('keeps every thread, item, PR, decision, warp, journal row and setting', async () => {
    await opensWithEveryThread();
    const peer = { ...process.env, XDG_RUNTIME_DIR: join(root, 'p') };
    await browser.waitUntil(() => answers(candidate, peer));
    assert.deepEqual(lost(), []);
    postUpgrade = Object.fromEntries(
      Object.entries(stores).map(([name, dirs]) => [name, readStore(...dirs)]),
    );
  });

  it('opens the upgraded store a second time without change', async () => {
    const pid = Number(process.env.RIVER_PILOT_TEST_DAEMON_PID);
    process.kill(pid, 'SIGTERM');
    // The runner blocks in spawnSync and cannot reap the daemon, so an exited one stays a zombie.
    const stat = `/proc/${pid}/stat`;
    const exited = () => !existsSync(stat) || readFileSync(stat, 'utf8').split(') ')[1][0] === 'Z';
    await browser.waitUntil(exited, { timeout: 30_000, timeoutMsg: 'the daemon did not stop' });
    restarted = spawn(candidate[0], ['daemon', 'run'], { env: process.env, stdio: 'inherit' });
    await browser.waitUntil(() => answers(candidate, process.env), {
      timeout: 60_000,
      timeoutMsg: 'the candidate daemon did not reopen its store',
    });
    assert.deepEqual(lost(), []);
    const positionChanges = Object.entries(stores).flatMap(([name, dirs]) =>
      positionDifferences(postUpgrade[name], readStore(...dirs)).map((line) => `${name} ${line}`),
    );
    assert.deepEqual(positionChanges, [], 'positions must be stable across reopen');
    await browser.refresh();
    await opensWithEveryThread();
  });

  it('leaves a store the published build reads after a rollback', async () => {
    const id = randomUUID();
    await workflow(id, 'create', {
      title: 'Written by the candidate',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
    });
    await invoke('act', { action: { action: 'set_delegate', id, delegate: true } });
    await workflow(id, 'attach_pr', { url: 'https://github.com/river-pilot/repo/pull/41' });
    const finish = await startDecisionFixture(invoke, id, [
      {
        kind: 'decision',
        url: `thread:${id}`,
        title: 'Roll back',
        question: 'Roll back to the published build?',
        blocked_on: 'The rollback is not decided.',
      },
    ]);
    await finish();
    const written = readStore(...stores.hub);
    const rows = (table) =>
      Object.entries(written[table]).filter(([k, v]) => `${k} ${v}`.includes(id));
    for (const table of ['threads', 'items', 'prs', 'human_decisions'])
      assert.ok(rows(table).length > 0, `the candidate wrote no ${table} row for its thread`);
    await stopDaemon(restarted, 'the candidate daemon');
    rolledBack = spawn(published[0], ['run'], { env: process.env, stdio: 'inherit' });
    await browser.waitUntil(() => answers(published, process.env), {
      timeout: 60_000,
      timeoutMsg: 'the published daemon did not open the store the candidate wrote',
    });
    await browser.refresh();
    await browser.waitUntil(async () => (await sidebar()).includes(id), {
      timeout: 60_000,
      timeoutMsg: 'the published daemon did not list the thread the candidate wrote',
    });
    await opensWithEveryThread();
    assert.ok(
      (await invoke('snapshot')).needsHuman.some((need) => need.title === 'Roll back'),
      'the published daemon did not list the decision the candidate wrote',
    );
    await workflow(id, 'state');
    await stopDaemon(rolledBack, 'the published daemon');
    const afterRollback = readStore(...stores.hub);
    assert.deepEqual(differences(written, afterRollback), []);
    assert.deepEqual(
      positionDifferences(written, afterRollback),
      [],
      'positions must be stable across rollback',
    );
  });
});
