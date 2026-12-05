import assert from 'node:assert/strict';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

// The window with no thread open has a message box too; this is the open thread's.
const message = () => $('.composer:not(.new-thread-bar) [aria-label="Message"]');

describe('Slash completion in a new thread', () => {
  it('completes workspace skills right after ⌘N on this machine', async () => {
    await $('.status-bar').waitForExist();
    await browser.keys(['Meta', 'n']);
    await message().waitForDisplayed();
    await message().setValue('/demo-r');
    await browser.waitUntil(
      async () =>
        /\/demo-release/.test(
          await $('[aria-label="Skill completions"]')
            .getText()
            .catch(() => ''),
        ),
      {
        timeout: 10_000,
        timeoutMsg: 'no slash completion in a new thread on this machine',
      },
    );
    await browser.keys('Tab');
    assert.equal(await message().getValue(), '/demo-release ');
  });
});
