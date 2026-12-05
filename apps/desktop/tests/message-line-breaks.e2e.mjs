import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { readTranscript } from './transcript.mjs';

async function invoke(command, args = {}) {
  const result = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI__.core.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(result.error, undefined);
  return result.value;
}

describe('Message line breaks', () => {
  it('shows a typed line break in the sent bubble', async () => {
    await $('.sidebar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Line break fixture', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    const composer = $('[aria-label="Message"]');
    await composer.waitForDisplayed();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    // The driver does not hold Shift during key actions, so enter the draft
    // Shift+Enter produces (a textarea newline) directly, then send it with Enter.
    await browser.execute(() => {
      const input = document.querySelector('[aria-label="Message"]');
      Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value').set.call(
        input,
        'first line\nsecond line',
      );
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    assert.equal(await composer.getValue(), 'first line\nsecond line');
    await composer.click();
    await browser.keys('Enter');

    await browser.waitUntil(() => $('.message.user .user-text').isDisplayed(), {
      timeoutMsg: 'the sent message bubble never appeared',
    });
    const layout = await browser.execute(() => {
      const text = document.querySelector('.message.user .user-text');
      const lines = [...text.querySelectorAll('p')].flatMap((paragraph) =>
        [...paragraph.childNodes].filter((node) => node.nodeType === window.Node.TEXT_NODE),
      );
      const top = (node) => {
        const range = document.createRange();
        range.selectNodeContents(node);
        return range.getBoundingClientRect().top;
      };
      const content = lines.filter((node) => node.textContent.trim());
      return {
        paragraphs: text.querySelectorAll('p').length,
        lines: content.map((node) => node.textContent.trim()),
        tops: content.map(top),
      };
    });
    assert.equal(layout.paragraphs, 1);
    assert.deepEqual(layout.lines, ['first line', 'second line']);
    assert.ok(
      layout.tops[1] > layout.tops[0],
      `both lines render on one line: ${JSON.stringify(layout.tops)}`,
    );
    let sent;
    await browser.waitUntil(
      async () => (sent = (await readTranscript(invoke, id)).find((item) => item.kind === 'user')),
      { timeoutMsg: 'The sent message never reached the transcript' },
    );
    assert.equal(sent.text, 'first line\nsecond line');
  });
});
