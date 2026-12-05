import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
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

async function openEditor(id) {
  await browser.execute((id) => {
    document
      .querySelector(`.thread-row[data-thread="${id}"]`)
      .dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }));
  }, id);
  await $('.context-menu').$('button=Thread instructions…').click();
  await $('.thread-instructions .instruction-preview').waitForDisplayed();
  assert.equal(await $('.thread-instructions textarea').isExisting(), false);
  await $('.thread-instructions').$('button=Editor').click();
  await $('.thread-instructions textarea').waitForDisplayed();
}

async function createThread() {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: {
      title: 'Thread instructions regression',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
    },
  });
  await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
  return id;
}

const saved = async (id) =>
  (await invoke('snapshot')).threads.find((thread) => thread.id === id).instructions;

describe('Persistent thread instructions', () => {
  it('saves, cancels, clears, and protects a draft from concurrent updates', async () => {
    await $('.status-bar').waitForExist();
    const id = await createThread();
    const instructions = '# Workflow\n\n- Report validation results after each request.';
    await openEditor(id);
    await $('.thread-instructions textarea').setValue(instructions);
    await $('.thread-instructions').$('button=Save instructions').click();
    await browser.waitUntil(async () => (await saved(id)) === instructions);
    await browser.refresh();
    await $('.thread-instructions .instruction-preview h1').waitForDisplayed();
    assert.equal(await $('.thread-instructions .instruction-preview li').isDisplayed(), true);
    assert.equal(await $('.thread-instructions textarea').isExisting(), false);
    await openEditor(id);
    await $('.thread-instructions textarea').setValue('Unsaved draft');
    await $('.thread-instructions').$('button=Cancel').click();
    assert.equal(await saved(id), instructions);
    await openEditor(id);
    await $('.thread-instructions textarea').setValue('Local edit');
    await invoke('workflow', {
      threadId: id,
      operation: 'set_thread_instructions',
      input: {
        previous: instructions,
        instructions: 'Newer saved instructions',
      },
    });
    await browser.waitUntil(
      async () => !(await $('.thread-instructions').$('button=Save instructions').isEnabled()),
    );
    assert.equal(await $('.thread-instructions textarea').getValue(), 'Local edit');
    await $('.thread-instructions').$('button=Load saved instructions').click();
    assert.equal(await $('.thread-instructions textarea').getValue(), 'Newer saved instructions');
    await $('.thread-instructions textarea').setValue('');
    await $('.thread-instructions').$('button=Save instructions').click();
    await browser.waitUntil(async () => (await saved(id)) === '');
  });

  it('lets the agent save instructions that enter the next model call', async () => {
    const id = await createThread();
    await invoke('act', {
      action: { action: 'send', id, prompt: 'thread instructions fixture' },
    });
    await browser.waitUntil(
      async () => {
        const snapshot = await invoke('snapshot');
        return (
          snapshot.threads.find((thread) => thread.id === id)?.status === 'idle' &&
          (await readTranscript(invoke, id)).some(
            (item) =>
              item.threadId === id &&
              item.text?.includes('"instructionsInContext":true') &&
              item.text?.includes('"inSystem":false'),
          )
        );
      },
      { timeout: 15000, timeoutMsg: 'Agent tool saves instructions before the next model call' },
    );
    assert.ok((await saved(id)).length > 0);
    await openEditor(id);
    assert.equal(await $('.thread-instructions textarea').getValue(), await saved(id));
    await $('.thread-instructions').$('button=Cancel').click();
  });
});
