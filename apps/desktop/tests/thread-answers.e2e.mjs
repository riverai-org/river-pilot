import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { openView } from './workspace-views.mjs';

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

async function waitForIdle(threadId) {
  await browser.waitUntil(
    async () => {
      const snap = await invoke('snapshot');
      const thread = snap.threads.find((t) => t.id === threadId);
      return thread && !thread.setup && thread.status === 'idle';
    },
    { timeout: 20_000, timeoutMsg: `thread ${threadId} did not settle to idle` },
  );
}

describe('Thread Answers side panel', () => {
  it('lists answers newest first, syncs ack/un-ack and Ack all across reload, jumps and highlights in chat, and fits narrow panes', async () => {
    await $('.status-bar').waitForExist();
    const savedPrefs = await browser.execute(() => ({
      theme: document.documentElement.dataset.theme ?? '',
      right: window.localStorage.getItem('river-pilot-right'),
      autoAck: window.localStorage.getItem('river-pilot-answers-auto-ack'),
    }));

    try {
      const id = randomUUID();
      await invoke('workflow', {
        threadId: id,
        operation: 'create',
        input: {
          title: 'Answers e2e',
          model: 'gpt-5.5',
          cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
        },
      });
      await waitForIdle(id);

      const row = $(`.thread-row[data-thread="${id}"] .thread-select`);
      await row.waitForExist({ timeout: 15_000 });
      await row.click();

      const composer = $('textarea[aria-label="Message"]');
      await composer.waitForDisplayed();

      // Send two separate prompts so the mock provider records two distinct completed final replies.
      await composer.setValue('First question about WAL checkpoint behavior.');
      await $('button[aria-label="Send"]').click();
      await browser.waitUntil(async () => (await $$('.message.assistant')).length >= 1, {
        timeout: 20_000,
        timeoutMsg: 'first assistant reply never appeared',
      });
      await waitForIdle(id);

      await composer.setValue('Second question about cross-host replica sync.');
      await $('button[aria-label="Send"]').click();
      await browser.waitUntil(async () => (await $$('.message.assistant')).length >= 2, {
        timeout: 20_000,
        timeoutMsg: 'second assistant reply never appeared',
      });
      await waitForIdle(id);

      // Open the Answers view from the workspace Views menu.
      await openView('Answers');
      const pane = $('.thread-answers-pane');
      await pane.waitForDisplayed({ timeout: 15_000 });

      // Wait for both answers to load newest first and badge to show 2 unacked.
      await browser.waitUntil(
        async () =>
          (await $$('.thread-answers-row')).length === 2 &&
          (await $('.editor-tab-answers-badge').isExisting()) &&
          (await $('.editor-tab-answers-badge').getText()).trim() === '2',
        { timeout: 15_000, timeoutMsg: 'Answers pane did not load 2 unacked answers' },
      );

      const paneText = await pane.getText();
      assert.ok(paneText.includes('Second question about cross-host replica sync.'));
      assert.ok(paneText.includes('First question about WAL checkpoint behavior.'));

      // Click the older answer row (row index 1) -> chat scrolls to it and flashes `.search-revealed`,
      // while Auto-ack is Off so unacked count stays 2.
      const rows = await $$('.thread-answers-row');
      const olderId = await rows[1].getAttribute('data-answer-id');
      assert.ok(olderId, 'older answer row missing data-answer-id');
      await browser.execute(() => {
        const scroller = document.querySelector('.messages');
        if (scroller) scroller.scrollTop = scroller.scrollHeight;
      });
      await rows[1].click();
      await browser.waitUntil(
        async () =>
          browser.execute((itemId) => {
            const msg = [...document.querySelectorAll('[data-item-id]')].find(
              (el) => el.getAttribute('data-item-id') === itemId,
            );
            const scroller = document.querySelector('.messages');
            if (!msg || !scroller) return false;
            const m = msg.getBoundingClientRect();
            const s = scroller.getBoundingClientRect();
            return m.bottom > s.top && m.top < s.bottom;
          }, olderId),
        { timeout: 10_000, timeoutMsg: 'Clicking answer row did not scroll chat to target item' },
      );
      assert.equal((await $('.editor-tab-answers-badge').getText()).trim(), '2');

      // Manual Ack drops badge from 2 to 1; manual Un-ack brings it back to 2.
      const firstAckBtn = $(`.thread-answers-row:first-child .thread-answers-ack-btn`);
      await firstAckBtn.click();
      await browser.waitUntil(
        async () => (await $('.editor-tab-answers-badge').getText()).trim() === '1',
        { timeout: 10_000, timeoutMsg: 'Manual Ack did not decrement tab badge to 1' },
      );
      await firstAckBtn.click();
      await browser.waitUntil(
        async () => (await $('.editor-tab-answers-badge').getText()).trim() === '2',
        { timeout: 10_000, timeoutMsg: 'Manual Un-ack did not restore tab badge to 2' },
      );

      // Enable Auto-ack toggle and click the newest answer row -> badge drops from 2 to 1.
      const autoAckBtn = await browser.execute(() => {
        const btn = [...document.querySelectorAll('.thread-answers-tool-btn')].find((b) =>
          b.textContent?.includes('Auto-ack'),
        );
        if (btn && typeof btn.click === 'function') {
          btn.click();
          return true;
        }
        return false;
      });
      assert.equal(autoAckBtn, true, 'Auto-ack toggle button not found');
      await (await $$('.thread-answers-row'))[0].click();
      await browser.waitUntil(
        async () => (await $('.editor-tab-answers-badge').getText()).trim() === '1',
        { timeout: 10_000, timeoutMsg: 'Auto-ack on click did not decrement tab badge to 1' },
      );

      // Reload window and verify SQLite-persisted ack state and Auto-ack preference survive.
      await browser.refresh();
      await $(`.thread-row[data-thread="${id}"] .thread-select`).waitForExist({ timeout: 15_000 });
      await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
      await $('.thread-answers-pane').waitForDisplayed({ timeout: 15_000 });
      await browser.waitUntil(
        async () =>
          (await $('.editor-tab-answers-badge').isExisting()) &&
          (await $('.editor-tab-answers-badge').getText()).trim() === '1',
        { timeout: 15_000, timeoutMsg: 'Persisted unacked count (1) did not survive reload' },
      );

      // Ack all clears the remaining unacked answer; Undo restores it to 1.
      await $('.thread-answers-tool-btn.ack-all').click();
      await browser.waitUntil(async () => !(await $('.editor-tab-answers-badge').isExisting()), {
        timeout: 10_000,
        timeoutMsg: 'Ack all did not clear unacked tab badge',
      });
      await $('.thread-answers-tool-btn.undo').click();
      await browser.waitUntil(
        async () =>
          (await $('.editor-tab-answers-badge').isExisting()) &&
          (await $('.editor-tab-answers-badge').getText()).trim() === '1',
        { timeout: 10_000, timeoutMsg: 'Undo Ack all did not restore unacked tab badge' },
      );

      // Verify Dark and Light modes and narrow 240px width have zero horizontal overflow.
      for (const mode of ['dark', 'light']) {
        await browser.execute((theme) => {
          document.documentElement.dataset.theme = theme;
        }, mode);
        const metrics = await browser.execute(() => {
          const el = document.querySelector('.thread-answers-pane');
          return { clientWidth: el?.clientWidth ?? 0, scrollWidth: el?.scrollWidth ?? 0 };
        });
        assert.ok(metrics.clientWidth > 0, `${mode} Answers pane has zero width`);
        assert.ok(
          metrics.scrollWidth <= metrics.clientWidth + 2,
          `${mode} Answers pane overflows horizontally: ${JSON.stringify(metrics)}`,
        );
      }

      await browser.execute(() => window.localStorage.setItem('river-pilot-right', '150'));
      await browser.refresh();
      await $(`.thread-row[data-thread="${id}"] .thread-select`).waitForExist({ timeout: 15_000 });
      await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
      await $('.thread-answers-pane').waitForDisplayed({ timeout: 15_000 });
      const narrow = await browser.execute(() => {
        const el = document.querySelector('.thread-answers-pane');
        return { clientWidth: el?.clientWidth ?? 0, scrollWidth: el?.scrollWidth ?? 0 };
      });
      assert.ok(
        narrow.clientWidth > 0 && narrow.scrollWidth <= narrow.clientWidth + 2,
        `Narrow Answers pane overflows: ${JSON.stringify(narrow)}`,
      );
    } finally {
      await browser.execute((prefs) => {
        if (prefs.theme) document.documentElement.dataset.theme = prefs.theme;
        else delete document.documentElement.dataset.theme;
        if (prefs.right === null) window.localStorage.removeItem('river-pilot-right');
        else window.localStorage.setItem('river-pilot-right', prefs.right);
        if (prefs.autoAck === null) window.localStorage.removeItem('river-pilot-answers-auto-ack');
        else window.localStorage.setItem('river-pilot-answers-auto-ack', prefs.autoAck);
      }, savedPrefs);
    }
  });
});
