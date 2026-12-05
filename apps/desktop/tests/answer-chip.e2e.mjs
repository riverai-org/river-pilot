import { openDecision } from './question-panel.mjs';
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
  if (response.error) throw new Error(response.error);
  return response.result;
}

const thread = async (id) => (await invoke('snapshot')).threads.find((entry) => entry.id === id);

describe('Answered question', () => {
  it('renders at the foot of the transcript, keeps the prompt in the transcript, and scrolls freely', async () => {
    await $('.status-bar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Answer chip', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
    await $('[aria-label="Message"]').setValue('question scroll fixture');
    await $('button[aria-label="Send"]').click();
    const card = await openDecision();
    const pending = (await readTranscript(invoke, id)).find((item) => item.kind === 'question');
    await card.$('.question-option').click();
    await card.$('button[type="submit"]').click();
    await $('.decision-dock').waitForExist({ reverse: true });
    await browser.waitUntil(async () => (await thread(id)).status === 'idle', { timeout: 30000 });

    const chip = $(`[data-item-id="answer-${pending.id}"] .answer-chip`);
    await chip.waitForExist();
    const text = await chip.getText();
    assert.ok(text.includes('Which lines should the scroll fixture print?'), text);
    assert.ok(text.includes('Numbered lines'), text);
    assert.ok(!text.includes('"selected"'), text);
    assert.ok(!text.includes('Answers to your questions'), text);
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, id)).some((item) => item.id === `answer-${pending.id}`),
    );
    assert.equal(await $(`#message-${pending.id}`).isExisting(), false);
    assert.equal(
      await browser.execute(
        () => document.querySelectorAll('.question-card, [aria-label="Agent question"]').length,
      ),
      0,
    );

    await browser.waitUntil(async () => (await $$('.message.assistant .markdown pre')).length > 0, {
      timeoutMsg: 'the long reply after the answer did not render',
    });
    await browser.execute(() => {
      const messages = document.querySelector('.messages');
      messages.scrollTop = messages.scrollHeight;
    });
    await browser.waitUntil(
      async () =>
        browser.execute(() => {
          const viewport = document.querySelector('.messages').getBoundingClientRect();
          const prompt = document
            .querySelector('.message.user:not(.answer) .user-text')
            .getBoundingClientRect();
          return prompt.bottom <= viewport.top;
        }),
      { timeoutMsg: 'the prompt never scrolled out of view' },
    );
    await browser.execute(() => {
      document.querySelector('.messages').scrollTop = 0;
    });
    const layout = await browser.execute((id) => {
      const viewport = document.querySelector('.messages').getBoundingClientRect();
      const prompt = document
        .querySelector('.message.user:not(.answer) .user-text')
        .getBoundingClientRect();
      const chip = document.querySelector(`[data-item-id="answer-${id}"]`).getBoundingClientRect();
      return {
        promptVisible: prompt.top >= viewport.top && prompt.bottom <= viewport.bottom,
        promptAboveChip: prompt.bottom <= chip.top,
        sticky: [...document.querySelectorAll('.transcript-scroll *')].filter((element) => {
          const position = window.getComputedStyle(element).position;
          return (
            (position === 'sticky' || position === 'fixed') && !element.closest('.chat-scrollbar')
          );
        }).length,
      };
    }, pending.id);
    assert.deepEqual(layout, { promptVisible: true, promptAboveChip: true, sticky: 0 });
  });
});
