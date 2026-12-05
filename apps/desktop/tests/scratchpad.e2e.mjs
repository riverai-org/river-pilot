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
  await $('.context-menu').$('button=Scratchpad…').click();
  await $('.thread-scratchpad .instruction-preview').waitForDisplayed();
  assert.equal(await $('.thread-scratchpad textarea').isExisting(), false);
  await $('.thread-scratchpad').$('button=Editor').click();
  await $('.thread-scratchpad textarea').waitForDisplayed();
}

async function createThread() {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title: 'Scratchpad regression', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
  await invoke('workflow', {
    threadId: id,
    operation: 'set_thread_instructions',
    input: { previous: '', instructions: 'Report validation results.' },
  });
  await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
  return id;
}

const saved = async (id) => (await invoke('snapshot')).threads.find((thread) => thread.id === id);

describe('River Pilot scratchpad', () => {
  it('round-trips tab edits with revision checks', async () => {
    await $('.status-bar').waitForExist();
    const id = await createThread();
    const text = '## Waiting on\n\n- CI for PR #12';
    await openEditor(id);
    await $('.thread-scratchpad textarea').setValue(text);
    await $('.thread-scratchpad').$('button=Save scratchpad').click();
    await browser.waitUntil(async () => (await saved(id)).scratchpad === text);
    assert.equal((await saved(id)).scratchpadRevision, 1);
    await browser.refresh();
    await $('.thread-scratchpad .instruction-preview h2').waitForDisplayed();
    assert.equal(await $('.thread-scratchpad .instruction-preview li').isDisplayed(), true);
    await openEditor(id);
    await $('.thread-scratchpad textarea').setValue('Local edit');
    await browser.execute((id) => {
      window.__staleScratchpad = 'pending';
      window.__TAURI_INTERNALS__
        .invoke('act', {
          action: { action: 'set_scratchpad', id, text: 'stale', revision: 0 },
        })
        .then(
          () => (window.__staleScratchpad = 'saved'),
          (error) => (window.__staleScratchpad = String(error)),
        );
    }, id);
    await browser.waitUntil(
      async () => (await browser.execute(() => window.__staleScratchpad)) !== 'pending',
    );
    assert.match(await browser.execute(() => window.__staleScratchpad), /revision 1, not 0/);
    assert.equal((await saved(id)).scratchpad, text);
    await invoke('act', {
      action: { action: 'set_scratchpad', id, text: 'Newer saved scratchpad', revision: 1 },
    });
    await browser.waitUntil(
      async () => !(await $('.thread-scratchpad').$('button=Save scratchpad').isEnabled()),
    );
    assert.equal(await $('.thread-scratchpad textarea').getValue(), 'Local edit');
    await $('.thread-scratchpad').$('button=Load saved scratchpad').click();
    assert.equal(await $('.thread-scratchpad textarea').getValue(), 'Newer saved scratchpad');
    await $('.thread-scratchpad textarea').setValue('');
    await $('.thread-scratchpad').$('button=Save scratchpad').click();
    await browser.waitUntil(async () => (await saved(id)).scratchpad === '');
    assert.equal((await saved(id)).scratchpadRevision, 3);
  });

  it('lets the agent update it and sees it in the next model call', async () => {
    const id = await createThread();
    await invoke('act', { action: { action: 'send', id, prompt: 'scratchpad fixture' } });
    await browser.waitUntil(
      async () => {
        const thread = await saved(id);
        return (
          thread?.status === 'idle' &&
          (await readTranscript(invoke, id)).some(
            (item) =>
              item.threadId === id &&
              item.text?.includes('"scratchpadInContext":true') &&
              item.text?.includes('"headed":true') &&
              item.text?.includes('"inSystem":false'),
          )
        );
      },
      { timeout: 15000, timeoutMsg: 'Agent scratchpad enters the next model call' },
    );
    const thread = await saved(id);
    assert.ok(thread.scratchpad.includes('PR #12'));
    assert.equal(thread.scratchpadRevision, 1);
    await openEditor(id);
    assert.equal(await $('.thread-scratchpad textarea').getValue(), thread.scratchpad);
    await $('.thread-scratchpad').$('button=Cancel').click();
  });
});
