import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { readTranscript } from './transcript.mjs';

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
  assert.equal(response.error, undefined);
  return response.result;
}

async function send(id, prompt) {
  await invoke('act', { action: { action: 'send', id, prompt } });
  await browser.waitUntil(
    async () => {
      const snapshot = await invoke('snapshot');
      const thread = snapshot.threads.find((thread) => thread.id === id);
      return (
        thread.status === 'idle' && !snapshot.queued.some((message) => message.threadId === id)
      );
    },
    { timeout: 15000 },
  );
}

async function create() {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: {
      title: 'Manual compaction',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
    },
  });
  return id;
}

describe('On-demand compaction', () => {
  it('offers /compact as a built-in skill', async () => {
    await $('.status-bar').waitForExist();
    const { skills } = await invoke('backend', {
      method: 'context',
      params: { threadId: await create() },
    });
    assert.ok(
      skills.some((skill) => skill.name === 'compact' && skill.path === 'river-pilot://skills/compact'),
    );
  });

  it('compacts eligible history below the automatic threshold and keeps the transcript', async () => {
    const id = await create();
    await send(id, 'on-demand compaction history fixture');
    const before = await readTranscript(invoke, id);
    assert.ok(before.some((item) => item.kind === 'assistant' && item.text.length > 10000));
    assert.equal(
      before.some((item) => item.kind === 'compaction'),
      false,
    );
    await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
    await $('textarea[aria-label="Message"]').waitForDisplayed();
    await $('textarea[aria-label="Message"]').setValue('/comp');
    await $('.slash-completer li').waitForExist();
    await browser.execute(() => {
      document
        .querySelector('textarea[aria-label="Message"]')
        .dispatchEvent(
          new window.KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }),
        );
    });
    assert.equal((await $('textarea[aria-label="Message"]').getValue()).trim(), '/compact');
    await $('button[aria-label="Send"]').click();
    await browser.waitUntil(
      async () => {
        const items = await readTranscript(invoke, id);
        return items.some((item) => item.kind === 'compaction');
      },
      { timeout: 15000 },
    );
    const after = await readTranscript(invoke, id);
    assert.equal(after.filter((item) => item.kind === 'compaction').length, 1);
    const details = await invoke('workflow', {
      threadId: id,
      operation: 'details',
      input: { view: 'full' },
    });
    assert.equal(details.stats.compactions, 1);
    assert.ok(before.every((item) => after.some((next) => next.id === item.id)));
    const tool = after.find((item) => item.tool?.name === 'compact');
    assert.equal(JSON.parse(tool.tool.output).requested, true);
    assert.equal(after.filter((item) => item.kind === 'user').length, 2);
  });

  it('reports a no-op without claiming compaction for a fresh thread', async () => {
    const id = await create();
    await send(id, '/compact');
    const items = await readTranscript(invoke, id);
    assert.equal(
      items.some((item) => item.kind === 'compaction'),
      false,
    );
    const tool = items.find((item) => item.tool?.name === 'compact');
    const result = JSON.parse(tool.tool.output);
    assert.equal(result.requested, false);
    assert.equal(result.status, 'no_eligible_history');
    const details = await invoke('workflow', {
      threadId: id,
      operation: 'details',
      input: { view: 'full' },
    });
    assert.equal(details.stats.compactions, 0);
  });
});
