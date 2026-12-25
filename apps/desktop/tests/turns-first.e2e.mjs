import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

const control = process.env.RIVER_PILOT_TEST_LINK_CONTROL;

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
  assert.equal(response.error, undefined, `invoke ${command}`);
  return response.result;
}

/** Whether an element matching `selector` that contains `text` is on screen. */
const shown = (selector, text) =>
  browser.execute(
    (selector, text) =>
      [...document.querySelectorAll(selector)].some(
        (element) => element.textContent.includes(text) && element.getClientRects().length > 0,
      ),
    selector,
    text,
  );

const idle = async (id) => {
  const snapshot = await invoke('snapshot');
  return snapshot.threads.find((thread) => thread.id === id)?.status === 'idle';
};

describe('a thread opens from its turns with no item read', () => {
  const id = randomUUID();

  it('paints the prompt, the work and the whole reply with the data lane held, and reads the work when it opens', async () => {
    assert.ok(control, 'the scenario runner provides the link control directory');
    await $('.status-bar').waitForExist();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      // A model the fixture serves: a thread made before the host has listed its
      // providers' models keeps the configured default, which the fixture does not.
      input: {
        title: 'Turns first',
        cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
        model: 'gpt-5.5',
      },
    });
    await invoke('act', { action: { action: 'send', id, prompt: 'bad wifi fixture turns-1' } });
    await browser.waitUntil(() => idle(id), {
      timeout: 30_000,
      timeoutMsg: 'the fixture turn never finished',
    });
    await $(`.thread-row[data-thread="${id}"]`).waitForDisplayed();

    // The turn can go idle before the background fold includes its final reply.
    // Establish the cached preview before blocking delivery of subsequent rows.
    await browser.waitUntil(
      async () => {
        const page = await invoke('pull', { call: 'turns', args: { threadId: id } });
        return page.entries.some(({ row }) =>
          row.body.entries.some((item) => item.kind === 'assistant' && item.state === 'complete'),
        );
      },
      { timeout: 30_000, timeoutMsg: 'the reply never reached the cached turns' },
    );
    await writeFile(join(control, 'stall-data'), '');
    try {
      await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
      await browser.waitUntil(() => shown('.message.assistant', 'Reply to turns-1.'), {
        timeout: 10_000,
        timeoutMsg: 'the reply never painted from the turns while the data lane was held',
      });
      assert.ok(
        await shown('.message.user', 'bad wifi fixture turns-1'),
        'the prompt paints from the turns',
      );
      assert.ok(await $('.collapsed-updates').isDisplayed(), "the turn's work paints as a summary");
      assert.equal(
        await $('.messages').getAttribute('data-history-loaded'),
        'true',
        'the turns are the transcript: nothing waits on the items',
      );
      await $('.collapsed-updates > summary').click();
      assert.ok(
        await shown('.collapsed-updates[open] [role="status"]', 'Loading events'),
        "the turn's work waits on the held data lane",
      );
      assert.equal(
        await shown('p[role="status"]', 'Loading messages'),
        false,
        'no loading line over the turns',
      );
      await $('[aria-label="Message"]').setValue('while items are still held');
      assert.equal(
        await $('button[aria-label="Send"]').isEnabled(),
        true,
        'Send stays enabled from the daemon turn state while items are held',
      );
      await $('[aria-label="Message"]').setValue('');
    } finally {
      await rm(join(control, 'stall-data'), { force: true });
    }

    await browser.waitUntil(
      () =>
        browser.execute(
          () =>
            document.querySelector(
              '.collapsed-updates[open] .work-content > :not([role="status"])',
            ) !== null,
        ),
      { timeout: 30_000, timeoutMsg: "the turn's work never loaded once the link let it through" },
    );
    assert.ok(await shown('.message.assistant', 'Reply to turns-1.'));
  });
});
