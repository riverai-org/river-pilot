import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { seedBusyTurn, seedLongTranscript } from './transcript-fixture.mjs';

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
  assert.equal(response.error, undefined, `invoke ${command}`);
  return response.value;
}

const act = (action) => invoke('act', { action });
const thread = async (id) => (await invoke('snapshot')).threads.find((t) => t.id === id);

async function settleFrames(count = 4) {
  await browser.executeAsync((count, done) => {
    let left = count;
    const step = () => {
      if (--left <= 0) done(null);
      else window.requestAnimationFrame(step);
    };
    window.requestAnimationFrame(step);
  }, count);
}

/**
 * Where the newest row sits: `gap` is the space between the transcript's last
 * row and the top of the message box's dock, less the scroller's own bottom
 * padding, so 0 means the newest row is just above the dock.
 */
const foot = () =>
  browser.execute(() => {
    const viewport = document.querySelector('.messages');
    const content = document.querySelector('.messages-content');
    const dock = document.querySelector('.conversation-dock');
    return {
      gap: Math.round(
        dock.getBoundingClientRect().top -
          content.getBoundingClientRect().bottom -
          Number.parseFloat(window.getComputedStyle(viewport).paddingBottom),
      ),
      overflows: viewport.scrollHeight > viewport.clientHeight,
      latestButton: document.querySelector('.latest-anchor') !== null,
      rows: content.children.length,
    };
  });

describe('Transcript tail', () => {
  it('opens a busy thread whose newest items fold into a few rows with the pane filled and its newest row on the dock', async () => {
    await $('.status-bar').waitForExist();
    const caller = randomUUID();
    const worker = randomUUID();
    for (const [id, title] of [
      [caller, 'Tail caller'],
      [worker, 'Tail worker'],
    ]) {
      await invoke('workflow', {
        threadId: id,
        operation: 'create',
        input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
    }
    seedLongTranscript(caller);
    // More tool calls in one turn than automatic loading reads, as in a
    // coordinator's long turn of watch digests: every page it loads folds into
    // the same work block.
    seedBusyTurn(caller, 700);
    await act({ action: 'create_warp', name: 'Tail', threads: [caller, worker] });
    await invoke('workflow', {
      threadId: caller,
      operation: 'warp',
      input: { op: 'send', thread: worker, kind: 'request', text: 'gated fixture tail' },
    });
    await act({
      action: 'send',
      id: caller,
      prompt: 'peer wait caller fixture',
      skills: [],
      attachments: [],
    });
    await browser.waitUntil(async () => (await thread(caller)).status === 'delegating');
    const row = $(`.thread-row[data-thread="${caller}"] .thread-select`);
    await row.waitForEnabled({ timeout: 30_000 });
    await row.click();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    await $('.status-slot [data-status-current="waits"]').waitForExist();
    await browser.waitUntil(
      () =>
        browser.execute(
          () => document.querySelector('[data-transcript-history] [role="status"]') === null,
        ),
      { timeoutMsg: 'earlier pages never finished loading' },
    );
    await settleFrames(30);
    const opened = await foot();
    assert.equal(
      opened.overflows,
      true,
      `older rows should fill the pane: ${JSON.stringify(opened)}`,
    );
    assert.equal(
      opened.gap,
      0,
      `blank space under the newest row on open: ${JSON.stringify(opened)}`,
    );
    assert.equal(opened.latestButton, false);

    const composer = $('[aria-label="Message"]');
    await composer.setValue(Array.from({ length: 8 }, (_, i) => `line ${i}`).join('\n'));
    await settleFrames(30);
    const grown = await foot();
    assert.equal(grown.gap, 0, `the dock grew over the newest row: ${JSON.stringify(grown)}`);
    await composer.clearValue();
    await settleFrames(30);
    const shrunk = await foot();
    assert.equal(shrunk.gap, 0, `the dock shrank and left a band: ${JSON.stringify(shrunk)}`);
  });
});
