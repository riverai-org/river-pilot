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

describe('Copy thread reference', () => {
  it('copies the mention link for the context-menu target and pastes back as a chip', async () => {
    await $('.status-bar').waitForExist();
    const selected = randomUUID();
    const target = randomUUID();
    for (const id of [selected, target]) {
      await invoke('workflow', {
        threadId: id,
        operation: 'create',
        input: { title: `Thread ${id}`, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
    }
    await $(`.thread-row[data-thread="${selected}"] .thread-select`).click();
    await browser.execute(() => {
      const original = window.fetch;
      const url = window.__TAURI_INTERNALS__.convertFileSrc('workflow', 'ipc');
      window.referenceWorkflows = [];
      window.fetch = (input, options) => {
        if (input === url) window.referenceWorkflows.push(JSON.parse(options.body).operation);
        return original(input, options);
      };
      window.restoreReferenceFetch = () => {
        window.fetch = original;
      };
    });
    let copied;
    try {
      await browser.execute((id) => {
        window.__riverPilotClipboard = undefined;
        document
          .querySelector(`.thread-row[data-thread="${id}"]`)
          .dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }));
      }, target);
      const menu = $('.context-menu');
      await menu.waitForDisplayed();
      const copyLabels = await $$('.context-menu button').map((button) => button.getText());
      assert.equal(
        copyLabels.find((label) => label.startsWith('Copy ')),
        'Copy thread reference',
      );
      await menu.$('button=Copy thread reference').click();
      await browser.waitUntil(async () => !!(await browser.execute(() => window.__riverPilotClipboard)));
      copied = await browser.execute(() => window.__riverPilotClipboard);
      assert.equal(copied, `[@Thread ${target}](thread:${target})`);
      assert.equal((await invoke('snapshot')).view.selected, selected);
      assert.equal(
        await browser.execute(() => window.referenceWorkflows.includes('export')),
        false,
      );
    } finally {
      await browser.execute(() => window.restoreReferenceFetch());
    }
    const composer = $('textarea[aria-label="Message"]');
    await composer.waitForDisplayed();
    await composer.setValue(`thread mention fixture pasted ${copied} end`);
    await $('button[aria-label="Send"]').click();
    const chip = $('.message.user button.thread-mention');
    await chip.waitForExist({ timeout: 15000 });
    assert.equal(await chip.getText(), `@Thread ${target}`);
    await browser.waitUntil(
      async () => {
        const items = await readTranscript(invoke, selected);
        return items.some((item) => item.kind === 'assistant' && item.text.includes('Model saw:'));
      },
      { timeout: 15000 },
    );
    const reply = (await readTranscript(invoke, selected)).find(
      (item) => item.kind === 'assistant' && item.text.includes('Model saw:'),
    );
    assert.ok(reply.text.includes(`Referenced thread "Thread ${target}" (${target})`));
  });
});
