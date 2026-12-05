import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI_INTERNALS__.invoke(command, args).then(
        (result) => done({ result }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(response.error, undefined, `invoke ${command}: ${response.error}`);
  return response.result;
}

const hosts = () => invoke('backend', { method: 'hosts', params: {} });

async function create(title, host) {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: {
      title,
      model: 'gpt-5.5',
      ...(host ? { host } : { cwd: process.env.RIVER_PILOT_TEST_WORKSPACE }),
    },
  });
  await $(`.thread-row[data-thread="${id}"]`).waitForExist({ timeout: 15_000 });
  return id;
}

const order = () =>
  browser.execute(() =>
    [...document.querySelectorAll('.thread-row[data-thread]')].map((row) => row.dataset.thread),
  );

const shot = (name) =>
  process.env.RIVER_PILOT_TEST_RESULTS &&
  browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, `${name}.png`));

describe('Sidebar order', () => {
  it('keeps the order chosen here for local and peer threads across the owner’s events and a reconnect', async () => {
    await browser.waitUntil(async () => (await hosts()).hosts[0]?.synced === true, {
      timeout: 30_000,
      timeoutMsg: 'the hub never synced the peer',
    });
    const localA = await create('Local A');
    const localB = await create('Local B');
    const localC = await create('Local C');
    const peerA = await create('Peer A', 'peer');
    const peerB = await create('Peer B', 'peer');
    await invoke('act', { action: { action: 'move_thread', id: peerA, position: 4, warp: null } });
    await invoke('act', { action: { action: 'move_thread', id: localA, position: 2, warp: null } });
    const chosen = [localB, localC, localA, peerB, peerA];
    await browser.waitUntil(async () => (await order()).join() === chosen.join(), {
      timeout: 10_000,
      timeoutMsg: `the sidebar never showed the chosen order: ${await order()}`,
    });
    await invoke('act', { action: { action: 'set_title', id: peerB, title: 'Peer B renamed' } });
    await invoke('act', { action: { action: 'set_title', id: peerA, title: 'Peer A renamed' } });
    await browser.waitUntil(
      () =>
        browser
          .execute(
            (id) => document.querySelector(`.thread-row[data-thread="${id}"]`)?.textContent,
            peerA,
          )
          .then((text) => text?.includes('Peer A renamed')),
      { timeout: 15_000, timeoutMsg: 'the owner’s rename never reached the hub' },
    );
    assert.deepEqual(await order(), chosen, 'the owner’s live events keep the order chosen here');
    const control = process.env.RIVER_PILOT_TEST_PEER_LINK_CONTROL;
    await writeFile(join(control, 'blackhole'), '');
    await browser.waitUntil(
      async () => (await hosts()).hosts.find((link) => link.name === 'peer')?.state !== 'connected',
      { timeout: 40_000, timeoutMsg: 'the peer link never dropped' },
    );
    await rm(join(control, 'blackhole'), { force: true });
    await invoke('backend', { method: 'reconnect_host', params: { host: 'peer' } });
    await browser.waitUntil(
      async () =>
        (await hosts()).hosts.find((link) => link.name === 'peer')?.synced === true &&
        (await hosts()).hosts.find((link) => link.name === 'peer')?.state === 'connected',
      { timeout: 30_000, timeoutMsg: 'the peer never came back and synced' },
    );
    await browser.refresh();
    await $(`.thread-row[data-thread="${peerB}"]`).waitForExist({ timeout: 15_000 });
    await browser.pause(500);
    await shot('sidebar-order');
    assert.deepEqual(await order(), chosen, 'the sidebar keeps the order chosen here');
  });
});
