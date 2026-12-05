import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { readTranscript } from './transcript.mjs';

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

const workflow = (threadId, operation, input = {}) =>
  invoke('workflow', { threadId, operation, input });
const act = (action) => invoke('act', { action });
async function history(id) {
  const paths = await workflow(id, 'export');
  return readFile(`${paths.directory}/history.jsonl`, 'utf8');
}

async function menu(id) {
  await browser.execute((id) => {
    const row = document.querySelector(`[data-thread="${id}"]`);
    const rect = row.getBoundingClientRect();
    row.dispatchEvent(
      new MouseEvent('contextmenu', { bubbles: true, clientX: rect.x + 20, clientY: rect.y + 10 }),
    );
  }, id);
  await $('[role="menu"]').waitForDisplayed();
}

async function send(id, prompt) {
  const completed = (await workflow(id, 'details', { view: 'full' })).requests.filter(
    (request) => request.state === 'completed',
  ).length;
  await act({ action: 'send', id, prompt });
  await browser.waitUntil(
    async () => {
      const details = await workflow(id, 'details', { view: 'full' });
      return (
        details.thread.status === 'idle' &&
        details.requests.filter((request) => request.state === 'completed').length > completed
      );
    },
    { timeout: 15000 },
  );
}

describe('Thread forks', () => {
  it('forks at an earlier chat message from the small control beside Copy', async () => {
    const source = randomUUID();
    await workflow(source, 'create', {
      title: 'Message fork source',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
    });
    await $(`[data-thread="${source}"] .thread-select`).click();
    await send(source, 'First exchange');
    const firstHistory = await history(source);
    const firstReply = (await readTranscript(invoke, source)).find(
      (item) => item.threadId === source && item.kind === 'assistant',
    );
    assert.ok(firstReply);
    await send(source, 'Second exchange');
    const sourceHistory = await history(source);
    const button = $(`#message-${firstReply.id} .fork-message`);
    await button.waitForExist();
    const metadata = await browser.execute((id) => {
      const button = document.querySelector(`#message-${id} .fork-message`);
      button.focus();
      return {
        previous: button.previousElementSibling.getAttribute('aria-label'),
        size: button.querySelector('svg').getAttribute('width'),
      };
    }, firstReply.id);
    assert.equal(metadata.previous, 'Copy message');
    assert.equal(metadata.size, '12');
    await button.click();
    await $('[role="menu"][aria-label="Fork to"]').waitForDisplayed();
    await browser.keys('Enter');
    let fork;
    await browser.waitUntil(async () => {
      fork = (await invoke('snapshot')).threads.find(
        (thread) => thread.forkedFrom?.threadId === source,
      );
      return Boolean(fork) && !fork.setup;
    });
    assert.equal(await history(fork.id), firstHistory);
    assert.equal(await history(source), sourceHistory);
    assert.equal(fork.cwd, process.env.RIVER_PILOT_TEST_WORKSPACE);
    assert.equal(fork.status, 'idle');
    assert.equal(fork.activeTurn, false);
    assert.deepEqual((await workflow(fork.id, 'details', { view: 'full' })).requests, []);
    const copied = await readTranscript(invoke, fork.id);
    assert.equal(copied.filter((item) => item.kind === 'assistant').length, 1);
    for (let reload = 0; reload < 20; reload++) {
      const previous = await browser.execute(() => window.performance.timeOrigin);
      await browser.refresh();
      assert.notEqual(await browser.execute(() => window.performance.timeOrigin), previous);
      await $(`[data-thread="${fork.id}"] .thread-select[aria-current="page"]`).waitForDisplayed();
      assert.equal(await history(fork.id), firstHistory);
    }
  });
  it('forks from the menu, retains context across reload, and continues independently in the same worktree', async () => {
    const source = randomUUID();
    await workflow(source, 'create', {
      title: 'Fork source',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
    });
    const warp = await act({ action: 'create_warp', name: 'Fork fixtures', threads: [source] });
    await $(`[data-thread="${source}"] .thread-select`).click();
    await send(source, 'Explain the workspace');
    await workflow(source, 'create_plan', {
      name: 'Source plan',
      overview: 'Source work',
      plan: 'Inspect the workspace',
    });
    const originalHistory = await history(source);
    const original = (await workflow(source, 'details', { view: 'full' })).thread;
    await menu(source);
    await $('button=Fork thread…').click();
    await $('[role="menu"][aria-label="Fork to"] [role="menuitem"]').click();
    let fork;
    await browser.waitUntil(async () => {
      fork = (await invoke('snapshot')).threads.find(
        (thread) => thread.forkedFrom?.threadId === source,
      );
      return Boolean(fork) && !fork.setup;
    });
    assert.equal(fork.cwd, original.cwd);
    assert.equal(fork.warp, warp.id);
    assert.equal(fork.model, original.model);
    assert.equal(fork.parent, null);
    assert.equal(fork.status, 'idle');
    assert.equal(await history(fork.id), originalHistory);
    for (const field of ['artifacts', 'prs', 'milestones', 'requests', 'queued']) {
      assert.deepEqual((await workflow(fork.id, 'details', { view: 'full' }))[field], []);
    }
    await browser.waitUntil(
      async () =>
        (await $(`[data-thread="${fork.id}"] .thread-select`).getAttribute('aria-current')) ===
        'page',
    );
    const copied = await readTranscript(invoke, fork.id);
    assert.ok(copied.some((item) => item.kind === 'assistant'));
    assert.ok(copied.every((item) => item.originThreadId === source));
    await browser.refresh();
    await $(`[data-thread="${fork.id}"]`).waitForDisplayed();
    assert.equal(await history(fork.id), originalHistory);
    await send(fork.id, 'Continue in the fork');
    assert.equal(await history(source), originalHistory);
    assert.notEqual(await history(fork.id), originalHistory);
    await menu(fork.id);
    await $('button=Open fork source').click();
  });
});
