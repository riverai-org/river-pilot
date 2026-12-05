import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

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

/** Selects `phrase` in the element `selector` names the way a pointer drag does: press, select, release. */
async function selectText(selector, phrase) {
  await browser.execute(
    (selector, phrase) => {
      const body = document.querySelector(selector);
      const walker = document.createTreeWalker(body, window.NodeFilter.SHOW_TEXT);
      let node = walker.nextNode();
      while (node && !node.data.includes(phrase)) node = walker.nextNode();
      const range = document.createRange();
      range.setStart(node, node.data.indexOf(phrase));
      range.setEnd(node, node.data.indexOf(phrase) + phrase.length);
      // Pressing in the text takes the focus from the composer.
      document.activeElement?.blur();
      body.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true }));
      window.getSelection().removeAllRanges();
      window.getSelection().addRange(range);
      window.dispatchEvent(new window.PointerEvent('pointerup'));
    },
    selector,
    phrase,
  );
}

const selectProbe = () => selectText('.message.assistant .markdown', 'Probe received');

/** Where the quote button sits against the selection and the element `view` names. */
function quoteLayout(view) {
  return browser.execute((view) => {
    const selected = window.getSelection().getRangeAt(0).getBoundingClientRect();
    const quote = [...document.querySelectorAll('button[aria-label="Quote in message"]')]
      .find((button) => button.offsetParent)
      .getBoundingClientRect();
    const box = document.querySelector(view).getBoundingClientRect();
    return {
      start: selected.left,
      top: selected.top,
      center: quote.left + quote.width / 2,
      bottom: quote.bottom,
      inside: quote.top >= box.top && quote.bottom <= box.bottom,
    };
  }, view);
}

/** Above the start of the selection, centred on it, inside `view`. */
async function assertAboveSelection(view) {
  const layout = await quoteLayout(view);
  assert.ok(Math.abs(layout.center - layout.start) <= 2, JSON.stringify(layout));
  assert.ok(layout.bottom < layout.top && layout.top - layout.bottom <= 10, JSON.stringify(layout));
  assert.ok(layout.inside, JSON.stringify(layout));
}

describe('Quote selection', () => {
  it('quotes text selected in a reply into the composer', async () => {
    await $('.sidebar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Quote fixture', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    const composer = $('[aria-label="Message"]');
    await composer.waitForDisplayed();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    await browser.execute(() => {
      const input = document.querySelector('[aria-label="Message"]');
      Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value').set.call(
        input,
        'send probe',
      );
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await composer.click();
    await browser.keys('Enter');
    const reply = $('.message.assistant .markdown');
    await browser.waitUntil(async () => (await reply.getText()).includes('Probe received'), {
      timeoutMsg: 'the probe reply never appeared',
    });
    await browser.waitUntil(async () => (await composer.getValue()) === '', {
      timeoutMsg: 'the sent draft never cleared',
    });

    await selectProbe();
    const button = $('button[aria-label="Quote in message"]');
    await button.waitForDisplayed({ timeoutMsg: 'no quote button appeared beside the selection' });
    await assertAboveSelection('.messages');

    await button.click();
    await browser.waitUntil(async () => (await composer.getValue()) === '> Probe received\n\n', {
      timeoutMsg: 'the selection never reached the composer as a quote',
    });
    assert.equal(await button.isExisting(), false);
    assert.equal(await browser.execute(() => window.getSelection()?.toString()), '');
    // The composer takes focus, with the caret after the quote, on the frame after the quote lands.
    await browser.waitUntil(
      () =>
        browser.execute(() => {
          const input = document.activeElement;
          return (
            input?.getAttribute('aria-label') === 'Message' &&
            input.selectionStart === input.value.length
          );
        }),
      { timeoutMsg: 'the composer never took focus after the quote' },
    );
    // The quote went through the browser's own edit, so undo takes it back out.
    await browser.execute(() =>
      document.querySelector('[aria-label="Message"]').dispatchEvent(
        new window.KeyboardEvent('keydown', {
          key: 'z',
          metaKey: true,
          bubbles: true,
          cancelable: true,
        }),
      ),
    );
    await browser.waitUntil(async () => (await composer.getValue()) === '', {
      timeoutMsg: 'undo did not take the quote back out of the composer',
    });

    // The quote_selection shortcut quotes the selection the same way.
    await selectProbe();
    const again = $('button[aria-label="Quote in message"]');
    await again.waitForDisplayed({
      timeoutMsg: 'no quote button appeared for the second selection',
    });
    await browser.keys(['Meta', 'e']);
    await browser.waitUntil(async () => (await composer.getValue()) === '> Probe received\n\n', {
      timeoutMsg: 'the shortcut never quoted the selection into the composer',
    });
    assert.equal(await again.isExisting(), false);
    assert.equal(await browser.execute(() => window.getSelection()?.toString()), '');
  });

  it('quotes text selected in a Markdown file preview and a plan preview into the composer', async () => {
    await $('.sidebar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Document quote fixture', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    const composer = $('[aria-label="Message"]');
    await composer.waitForDisplayed();

    await writeFile(
      join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'quote-notes.md'),
      '# Notes\n\nShip the fix today.\n',
    );
    await invoke('workflow', {
      threadId: id,
      operation: 'ui',
      input: { action: 'open_document', document: 'quote-notes.md' },
    });
    const file = '.workspace-panel:not([hidden]) .file-preview';
    await browser.waitUntil(
      async () => (await $(`${file} .markdown`).getText()).includes('Ship the fix today'),
      { timeoutMsg: 'the Markdown file preview never showed' },
    );
    await selectText(`${file} .markdown`, 'fix today');
    const fromFile = $('.workspace-panel:not([hidden]) button[aria-label="Quote in message"]');
    await fromFile.waitForDisplayed({ timeoutMsg: 'no quote button appeared in the file preview' });
    await assertAboveSelection(file);
    await fromFile.click();
    await browser.waitUntil(async () => (await composer.getValue()) === '> fix today\n\n', {
      timeoutMsg: 'the file selection never reached the composer as a quote',
    });
    assert.equal(await fromFile.isExisting(), false);

    await invoke('workflow', {
      threadId: id,
      operation: 'create_plan',
      input: {
        name: 'Quote plan',
        overview: 'Retry in the loop',
        plan: '# Quote plan\n\nMove the retry into the scheduler loop.\n',
      },
    });
    const plan = '.workspace-panel:not([hidden]) .plan-preview';
    await browser.waitUntil(
      async () => (await $(`${plan} .markdown`).getText()).includes('scheduler loop'),
      { timeoutMsg: 'the plan preview never showed' },
    );
    await selectText(`${plan} .markdown`, 'retry into the scheduler');
    const fromPlan = $('.workspace-panel:not([hidden]) button[aria-label="Quote in message"]');
    await fromPlan.waitForDisplayed({ timeoutMsg: 'no quote button appeared in the plan preview' });
    await browser.keys(['Meta', 'e']);
    await browser.waitUntil(
      async () => (await composer.getValue()) === '> fix today\n\n> retry into the scheduler\n\n',
      { timeoutMsg: 'the shortcut never quoted the plan selection into the composer' },
    );
    assert.equal(await fromPlan.isExisting(), false);
  });
});
