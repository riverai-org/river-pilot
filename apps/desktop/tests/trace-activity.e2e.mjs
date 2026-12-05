import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { URL } from 'node:url';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { hostRows } from './host-rows.mjs';
import { openSpans } from './transcript.mjs';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI__.core.invoke(command, args).then(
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

async function emit(threadId, payload) {
  await invoke('plugin:event|emit', hostRows({ threadId, ...payload }));
}

async function gate(method = 'GET') {
  const response = await fetch(
    new URL('/test/gates/trace-activity', process.env.RIVER_PILOT_TEST_MODEL_URL),
    { method, signal: globalThis.AbortSignal.timeout(3000) },
  );
  assert.equal(response.status, method === 'POST' ? 204 : 200);
  return method === 'GET' ? (await response.json()).waiting : undefined;
}

async function create(title) {
  await $('.status-bar').waitForExist();
  const threadId = randomUUID();
  await invoke('workflow', {
    threadId,
    operation: 'create',
    input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
  await $(`.thread-row[data-thread="${threadId}"] .thread-select`).click();
  await $('.messages[data-history-loaded="true"]').waitForExist();
  await $('[aria-label="Message"]').setValue('trace activity fixture');
  await $('[aria-label="Send"]').click();
  await browser.waitUntil(() => gate(), { timeoutMsg: 'Activity fixture did not reach its gate' });
  return threadId;
}

async function put(threadId, id, name, state) {
  await emit(threadId, {
    kind: 'item',
    item: {
      threadId,
      id,
      kind: 'tool',
      state,
      text: '',
      tool: {
        name,
        arguments: {
          path: `${id}.ts`,
          command: 'printf result',
          url: 'https://github.com/source/project/pull/1',
        },
        ...(state === 'complete' ? { output: 'Result received' } : {}),
      },
    },
  });
  // The reader opens the live span; it stays open as more calls join it.
  const call = `[data-call-id="${id}"][aria-busy="${state !== 'complete'}"]`;
  await browser.waitUntil(
    async () => {
      await openSpans();
      return $(call).isExisting();
    },
    { timeoutMsg: `${call} never showed in the opened span` },
  );
}

async function headline(selector, text, active) {
  await browser.waitUntil(
    async () => {
      const element = await $(selector);
      return (
        (await element.isExisting()) &&
        (await element.getText()) === text &&
        ((await element.getAttribute('class')) ?? '').split(' ').includes('shimmer') === active
      );
    },
    { timeoutMsg: `Expected ${text} with shimmer=${active}` },
  );
}

async function settle(threadId) {
  await gate('POST');
  await browser.waitUntil(
    async () =>
      (await invoke('snapshot')).threads.find((thread) => thread.id === threadId)?.status ===
      'idle',
  );
  await $('.collapsed-updates:not([data-active])').waitForExist();
  await openSpans();
  await $('.collapsed-updates > .work-content').waitForExist();
  assert.equal(await $('.work-content .shimmer').isExisting(), false);
}

describe('Tool activity completion', () => {
  for (const [name, active, done] of [
    ['read_file', 'Exploring', 'Explored'],
    ['edit_file', 'Editing', 'Edited'],
  ]) {
    it(`keeps ${active} live through partial results and a gap before more files`, async () => {
      const threadId = await create(`${active} accounting`);
      const summary = '.tool-group > summary strong span';
      await put(threadId, 'first', name, 'running');
      await put(threadId, 'second', name, 'running');
      await headline(summary, active, true);
      await put(threadId, 'second', name, 'complete');
      await headline(summary, active, true);
      await put(threadId, 'first', name, 'complete');
      await headline(summary, active, true);
      await put(threadId, 'third', name, 'pending');
      await headline(summary, active, true);
      await put(threadId, 'third', name, 'complete');
      await headline(summary, active, true);
      await put(threadId, 'command', 'bash', 'running');
      await headline(summary, done, false);
      await $('.run-title.shimmer').waitForExist();
      await put(threadId, 'command', 'bash', 'complete');
      await settle(threadId);
    });
  }

  it('settles individual verbs and reasoning independently of other live calls', async () => {
    const threadId = await create('Independent verbs');
    for (const [id, name, active, done, selector] of [
      ['read', 'read_file', 'Reading', 'Read', 'summary strong span'],
      ['plan', 'update_plan', 'Updating', 'Updated', 'summary strong span'],
      ['pr', 'watch_pr', 'Watching', 'Watched', '.pr-tool-toggle span'],
    ]) {
      await put(threadId, id, name, 'running');
      await headline(`[data-call-id="${id}"] ${selector}`, active, true);
      await put(threadId, id, name, 'complete');
      await headline(`[data-call-id="${id}"] ${selector}`, done, false);
    }
    const thought = (id, state) =>
      emit(threadId, {
        kind: 'item',
        item: { id, threadId, kind: 'reasoning', state, text: '' },
      });
    await thought('thought-one', 'running');
    await thought('thought-two', 'running');
    await headline('.reasoning-trace summary strong span', 'Thinking', true);
    await thought('thought-two', 'complete');
    await headline('.reasoning-trace summary strong span', 'Thinking', true);
    await thought('thought-one', 'complete');
    await headline('.reasoning-trace summary strong span', 'Thought', false);
    await settle(threadId);
  });
});
