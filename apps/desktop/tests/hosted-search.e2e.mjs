import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';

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
  assert.equal(response.error, undefined);
  return response.value;
}

describe('provider-hosted web search', () => {
  it('shows the search as a tool row and the citation as a link', async () => {
    await $('.status-bar').waitForExist();
    const threadId = randomUUID();
    await invoke('workflow', {
      threadId,
      operation: 'create',
      input: { title: 'Web search', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`.thread-row[data-thread="${threadId}"] .thread-select`).click();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    await $('[aria-label="Message"]').setValue('hosted search fixture');
    await $('[aria-label="Send"]').click();

    const source = 'https://blog.rust-lang.org/2026/10/15/Rust-1.99.1/';
    const link = await $(`.messages a[href="${source}"]`);
    await link.waitForExist({ timeoutMsg: 'The cited source did not render as a link' });
    assert.equal(await link.getText(), 'Announcing Rust 1.99.1');
    // The turn's tool rows fold into a span; wait for the turn to finish, then open it.
    await $('.collapsed-updates:not([data-active])').waitForExist({
      timeoutMsg: 'The turn did not finish',
    });
    for (const summary of await $$('.collapsed-updates:not([open]) > summary')) {
      await summary.click();
    }
    await browser.waitUntil(
      async () =>
        (await $('.messages').getText()).includes('Searched the web') &&
        (await $('.messages').getText()).includes('latest stable rust release'),
      { timeoutMsg: 'The search did not render as a completed tool row' },
    );
  });
});
