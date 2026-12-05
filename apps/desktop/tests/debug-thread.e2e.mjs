import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { browser, $ } from '@wdio/globals';
import { after, describe, it } from 'mocha';

const control = process.env.RIVER_PILOT_TEST_PEER_LINK_CONTROL;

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
const rows = () =>
  browser.execute(() =>
    [...document.querySelectorAll('.thread-row[data-thread]')].map((row) => ({
      id: row.dataset.thread,
      title: row.querySelector('.thread-title')?.textContent ?? row.textContent,
      selected: row.classList.contains('selected'),
    })),
  );

describe('New debug thread', () => {
  after(async () => {
    await rm(join(control, 'blackhole'), { force: true });
  });

  it('opens on this machine at once with every peer down and the store busy', async () => {
    await $('.status-bar').waitForExist();
    await browser.waitUntil(
      async () => (await hosts()).hosts.some((h) => h.state === 'connected'),
      {
        timeout: 60_000,
        timeoutMsg: 'the peer never linked',
      },
    );
    const remote = randomUUID();
    await invoke('workflow', {
      threadId: remote,
      operation: 'create',
      input: { title: 'On the peer', host: 'peer', model: 'gpt-5.5' },
    });
    await $(`.thread-row[data-thread="${remote}"] .thread-select`).click();
    await $(`.thread-row[data-thread="${remote}"].selected`).waitForDisplayed();

    await writeFile(join(control, 'blackhole'), '');
    await browser.waitUntil(
      async () => (await hosts()).hosts.every((h) => h.state !== 'connected'),
      {
        timeout: 60_000,
        timeoutMsg: 'the peer link never dropped',
      },
    );
    const store = new DatabaseSync(join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'));
    store.exec('BEGIN IMMEDIATE');
    let shown;
    let rowMs;
    try {
      const before = new Set((await rows()).map((row) => row.id));
      const pressed = Date.now();
      await browser.keys(['Meta', 'Shift', 'd']);
      await browser.waitUntil(
        async () => (shown = (await rows()).find((row) => !before.has(row.id))) !== undefined,
        {
          timeout: 1_000,
          interval: 50,
          timeoutMsg: 'no new thread row within 1 s of the shortcut',
        },
      );
      rowMs = Date.now() - pressed;
      assert.match(shown.title, /Debug/, `the new row is titled ${shown.title}`);
      await browser.pause(Math.max(0, 3_000 - (Date.now() - pressed)));
    } finally {
      store.exec('COMMIT');
      store.close();
    }

    await $(`.thread-row[data-thread="${shown.id}"].selected`).waitForDisplayed({
      timeout: 10_000,
      timeoutMsg: 'the debug thread was never selected after the store freed',
    });
    let thread;
    await browser.waitUntil(
      async () =>
        (thread = (await invoke('snapshot')).threads.find((t) => t.id === shown.id)) !== undefined,
      {
        timeout: 10_000,
        timeoutMsg: 'the debug thread never persisted to the store after the lock freed',
      },
    );
    const self = (await hosts()).self;
    assert.ok(!thread.host || thread.host === self.id, `the debug thread runs on ${thread.host}`);
    assert.equal(
      thread.setup ?? null,
      null,
      `the debug thread has setup ${JSON.stringify(thread.setup)}`,
    );
    assert.equal(thread.warp ?? null, null);
    assert.equal(thread.cwd, process.env.RIVER_PILOT_TEST_WORKSPACE);
    assert.equal(await $('[aria-label="Host"] .host-button-name').getText(), self.name);
    const message = $('textarea[aria-label="Message"]');
    await message.waitForEnabled({ timeout: 5_000 });
    process.stdout.write(`debug thread row ${rowMs} ms after the shortcut\n`);
  });
});
