import assert from 'node:assert/strict';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { readTranscript } from './transcript.mjs';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI_INTERNALS__.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  if (response.error) throw new Error(response.error);
  return response.value;
}

describe('Chief of Staff setup', () => {
  it('starts a thread that acts for the user from the first icon, listed as a standard row', async () => {
    await $('.status-bar').waitForExist();
    const before = new Set((await invoke('snapshot')).threads.map((thread) => thread.id));
    // With no thread acting for the user, the first icon offers to start one.
    const mark = $('.sidebar-actions .chief-icon > button');
    await mark.waitForDisplayed();
    assert.equal(await mark.getAttribute('aria-label'), 'Set up a Chief of Staff');
    await mark.click();

    let id;
    await browser.waitUntil(
      async () => {
        const snapshot = await invoke('snapshot');
        id = snapshot.threads.find((thread) => !before.has(thread.id) && thread.delegate)?.id;
        return !!id;
      },
      { timeoutMsg: 'No new thread acts for the user' },
    );
    // A standard row in the list, and the icon opens it, after a reload too.
    const row = $(`.thread-list .thread-row[data-thread="${id}"]`);
    await row.waitForExist({ timeoutMsg: 'The new Chief of Staff has no row in the list' });
    await browser.refresh();
    await row.waitForExist({ timeoutMsg: 'The row left after a reload' });
    await $('.sidebar-actions .chief-icon > button').click();
    await browser.waitUntil(async () => (await row.getAttribute('class')).includes('selected'), {
      timeoutMsg: 'The first icon did not open the Chief of Staff',
    });

    let started;
    await browser.waitUntil(
      async () => {
        const snapshot = await invoke('snapshot');
        started = snapshot.threads.find((thread) => thread.id === id);
        return !!started?.delegate;
      },
      { timeoutMsg: 'The host never recorded the thread as acting for the user' },
    );
    await browser.waitUntil(
      async () => {
        const items = await readTranscript(invoke, id);
        return items.some((item) => item.kind === 'user' && item.text.includes('/chief-of-staff'));
      },
      { timeoutMsg: 'The setup message was never sent' },
    );
  });
});
