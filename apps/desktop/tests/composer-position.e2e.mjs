import assert from 'node:assert/strict';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

// The window with no thread open has a message box too; this is the open thread's.
const message = () => $('.composer:not(.new-thread-bar) [aria-label="Message"]');
const selected = () => $('.thread-row.selected').getAttribute('data-thread');
const text = (prefix) =>
  Array.from({ length: 100 }, (_, index) => `${prefix} line ${index}`).join('\n');

async function position() {
  return browser.execute(() => {
    const input = document.querySelector('textarea[aria-label="Message"]');
    return {
      start: input.selectionStart,
      end: input.selectionEnd,
      direction: input.selectionDirection,
      top: input.scrollTop,
    };
  });
}

async function switchTo(id) {
  await $(`.thread-row[data-thread="${id}"] button.thread-select`).click();
  await browser.waitUntil(async () => (await selected()) === id && (await message().isFocused()));
}

describe('Composer position across threads', () => {
  it('restores independent draft scroll and selection positions without moving the caret', async () => {
    await $('.status-bar').waitForExist();
    await browser.keys(['Meta', 'n']);
    await message().waitForDisplayed();
    const first = await selected();
    const firstText = text('First');
    await message().setValue(firstText);
    await browser.execute(() => {
      const input = document.querySelector('textarea[aria-label="Message"]');
      input.setSelectionRange(input.value.length, input.value.length);
      input.scrollTop = input.scrollHeight;
    });
    const firstPosition = await position();
    assert.ok(firstPosition.top > 0, 'long prompt must overflow the composer');

    await browser.keys(['Meta', 'n']);
    await browser.waitUntil(async () => (await selected()) !== first);
    const second = await selected();
    await message().setValue(text('Second'));
    await browser.execute(() => {
      const input = document.querySelector('textarea[aria-label="Message"]');
      input.setSelectionRange(40, 60, 'backward');
      input.scrollTop = 120;
    });
    const secondPosition = await position();

    await switchTo(first);
    assert.equal(await message().getValue(), firstText);
    assert.deepEqual(await position(), firstPosition);
    await browser.keys('z');
    assert.equal(await message().getValue(), `${firstText}z`);
    await switchTo(second);
    assert.deepEqual(await position(), secondPosition);
  });
});
