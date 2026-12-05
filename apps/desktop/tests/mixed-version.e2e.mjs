import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readlinkSync, realpathSync } from 'node:fs';
import { browser, $, $$ } from '@wdio/globals';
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
  assert.equal(response.error, undefined, `invoke ${command}`);
  return response.result;
}

const peerLink = async () =>
  (await invoke('backend', { method: 'hosts', params: {} })).hosts.find(
    (link) => link.name === 'peer',
  );
const workflow = (threadId, operation, input = {}) =>
  invoke('workflow', { threadId, operation, input });

async function sendAndAwaitReply(threadId, text) {
  await $(`[data-thread="${threadId}"] .thread-select`).click();
  const replies = (await $$('.message.assistant')).length;
  await $('[aria-label="Message"]').setValue(text);
  await $('button[aria-label="Send"]').click();
  await browser.waitUntil(async () => (await $$('.message.assistant')).length > replies, {
    timeout: 30_000,
    timeoutMsg: `no reply to "${text}" in ${threadId}`,
  });
}

describe('a hub and a peer on different published builds', () => {
  const peerThread = randomUUID();
  const localThread = randomUUID();

  it('link, sync, and answer a send on each host', async () => {
    const hub = process.env.RIVER_PILOT_TEST_HUB_DAEMON;
    if (hub) {
      const serving = readlinkSync(`/proc/${process.env.RIVER_PILOT_TEST_DAEMON_PID}/exe`);
      assert.equal(serving, realpathSync(hub), 'the published daemon serves as the hub');
    }
    await browser.waitUntil(async () => (await peerLink())?.synced === true, {
      timeout: 60_000,
      timeoutMsg: `the hub never synced the peer: ${JSON.stringify(await peerLink())}`,
    });
    await workflow(peerThread, 'create', { title: 'On the peer', host: 'peer', model: 'gpt-5.5' });
    await workflow(localThread, 'create', {
      title: 'On the hub',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
      model: 'gpt-5.5',
    });
    await $(`[data-thread="${peerThread}"]`).waitForDisplayed();
    await sendAndAwaitReply(peerThread, 'hello from the hub');
    await sendAndAwaitReply(localThread, 'hello on the hub');
  });

  it("puts the peer's question in Needs you and the peer on the status board", async () => {
    await $(`[data-thread="${peerThread}"] .thread-select`).click();
    await $('[aria-label="Message"]').setValue('question fixture');
    await $('button[aria-label="Send"]').click();
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).needsHuman.some((need) => need.threadId === peerThread),
      { timeout: 30_000, timeoutMsg: "the peer's question never reached Needs you" },
    );
    const board = await workflow('', 'status_activity', { hosts: true });
    const { id } = await peerLink();
    assert.deepEqual(board.unreachable ?? [], [], 'the status board could not reach the peer');
    assert.ok(
      (board.peerEvents ?? []).some((event) => event.host === id),
      `the status board shows nothing from the peer: ${JSON.stringify(board.peerEvents)}`,
    );

    const seen = new Set();
    let peerRows = 0;
    let query = { hosts: true, paged: true, limit: 5 };
    for (let page = 0; page < 40; page++) {
      const paged = await workflow('', 'status_activity', query);
      assert.deepEqual(paged.unreachable ?? [], [], 'a paged page could not reach the peer');
      for (const event of [...paged.events, ...(paged.peerEvents ?? [])]) {
        assert.ok(!seen.has(event.id), `row ${event.id} arrived on two pages`);
        seen.add(event.id);
        if (event.host === id) peerRows++;
      }
      if (!paged.cursor || !paged.before) break;
      query = { hosts: true, paged: true, limit: 5, cursor: paged.cursor };
    }
    assert.ok(peerRows > 0, 'paging the status board never reached the peer');
  });
});
