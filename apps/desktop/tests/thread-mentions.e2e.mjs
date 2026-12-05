import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $, $$ } from '@wdio/globals';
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

async function create(title) {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
  return id;
}

async function keydown(key) {
  await browser.execute((key) => {
    document
      .querySelector('textarea[aria-label="Message"]')
      .dispatchEvent(new window.KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
  }, key);
}

describe('Thread mentions', () => {
  it('completes @ to a thread link and sends that thread as context', async () => {
    await $('.status-bar').waitForExist();
    const other = await create('Scheduler retry policy');
    await create('Unrelated cleanup');
    const current = await create('Mention sender');
    await invoke('workflow', {
      threadId: other,
      operation: 'milestone',
      input: {
        title: 'Retry backoff capped at 5 minutes',
        kind: 'feature',
        state: 'completed',
        evidence: ['scheduler.rs'],
        area: 'scheduler',
        revision: 0,
      },
    });
    await $(`.thread-row[data-thread="${current}"] .thread-select`).click();
    const composer = $('textarea[aria-label="Message"]');
    await composer.waitForDisplayed();
    await composer.setValue('thread mention fixture @retry');
    const options = $$('.slash-completer li');
    await browser.waitUntil(async () => (await options.length) === 1);
    assert.equal(await $('.slash-completer').getAttribute('aria-label'), 'Thread completions');
    assert.equal(await $('.slash-completer li strong').getText(), '@Scheduler retry policy');
    await keydown('Tab');
    assert.equal(
      (await composer.getValue()).trim(),
      'thread mention fixture @Scheduler retry policy',
    );
    const composerChip = $('.composer-mention');
    assert.equal(await composerChip.getProperty('textContent'), '@Scheduler retry policy');
    assert.equal(await composerChip.getAttribute('data-thread-id'), other);
    await $('button[aria-label="Send"]').click();
    await browser.waitUntil(
      async () => {
        const items = await readTranscript(invoke, current);
        return items.some((item) => item.kind === 'assistant' && item.text.includes('Model saw:'));
      },
      { timeout: 15000 },
    );
    const items = await readTranscript(invoke, current);
    const user = items.find((item) => item.kind === 'user');
    assert.ok(user.text.includes(`](thread:${other})`));
    assert.ok(!user.text.includes('Referenced thread'));
    const reply = items.find(
      (item) => item.kind === 'assistant' && item.text.includes('Model saw:'),
    );
    assert.ok(reply.text.includes(`Referenced thread "Scheduler retry policy" (${other})`));
    assert.ok(reply.text.includes('- [completed] Retry backoff capped at 5 minutes'));
    assert.ok(reply.text.includes(`read_thread with id=${other}`));
    assert.ok(!reply.text.includes('Unrelated cleanup'));
    const chip = $(`.message.user button.thread-mention`);
    await chip.waitForExist();
    assert.equal(await chip.getText(), '@Scheduler retry policy');
    await chip.click();
    await browser.waitUntil(async () => (await invoke('snapshot')).view.selected === other);
  });
});
