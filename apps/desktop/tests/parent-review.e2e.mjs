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

const act = (action) => invoke('act', { action });

describe('Parent review completion guard', () => {
  it('surfaces an unread failure instead of silently waiting on a consumed child result', async () => {
    await $('.status-bar').waitForExist();
    const parent = randomUUID();
    const observer = randomUUID();
    for (const [id, title] of [
      [parent, 'Review parent'],
      [observer, 'Observer'],
    ]) {
      await invoke('workflow', {
        threadId: id,
        operation: 'create',
        input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
    }
    await act({ action: 'create_warp', name: 'Review guard', threads: [parent] });
    await $(`.thread-row[data-thread="${observer}"] .thread-select`).waitForExist();
    await $(`.thread-row[data-thread="${observer}"] .thread-select`).click();
    await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === 'Observer');
    await act({
      action: 'send',
      id: parent,
      prompt: 'delegation lifecycle fixture',
      skills: [],
      attachments: [],
    });
    await browser.waitUntil(
      async () => {
        const { threads } = await invoke('snapshot');
        return threads.find((thread) => thread.id === parent)?.status === 'failed';
      },
      { timeout: 20_000, timeoutMsg: 'The parent did not surface its unresolved child review' },
    );
    const snapshot = await invoke('snapshot');
    const owner = snapshot.threads.find((thread) => thread.id === parent);
    const child = snapshot.threads.find((thread) => thread.parent === parent);
    assert.equal(owner.queuePaused, true);
    assert.equal(owner.unread, true);
    assert.equal(owner.activeTurn, false);
    assert.equal(child.status, 'idle');
    assert.equal(child.delegation, 'result_ready');
    assert.equal(child.placement, 'active', 'the guard must not accept or retire the child');
    assert.ok(
      (await readTranscript(invoke, parent)).some(
        (item) => item.threadId === parent && item.kind === 'error' && item.text.includes(child.id),
      ),
    );
    await $(`.thread-row[data-thread="${parent}"] .thread-indicator.failed.unread`).waitForExist();
    await $(`.thread-row[data-thread="${parent}"] .thread-unread-dot`).waitForExist();
    await browser.refresh();
    await $(`.thread-row[data-thread="${parent}"] .thread-indicator.failed.unread`).waitForExist();
  });
});
