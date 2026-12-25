import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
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

const id = randomUUID();
const sender = randomUUID();
const row = () => $(`[data-thread="${id}"]`);
const act = (action) => invoke('act', { action: { id, ...action } });
const create = (threadId, title) =>
  invoke('workflow', {
    threadId,
    operation: 'create',
    input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
async function thread(threadId = id) {
  return (await invoke('snapshot')).threads.find((thread) => thread.id === threadId);
}
async function menu(threadId = id) {
  await browser.execute((threadId) => {
    const row = document.querySelector(`[data-thread="${threadId}"]`);
    const rect = row.getBoundingClientRect();
    row.dispatchEvent(
      new MouseEvent('contextmenu', { bubbles: true, clientX: rect.x + 20, clientY: rect.y + 10 }),
    );
  }, threadId);
  await $('[role="menu"]').waitForDisplayed();
}
const ticks = async () =>
  (await readTranscript(invoke, id)).filter(
    (item) => item.kind === 'user' && item.text.startsWith('Tick:'),
  );
const sidebarOrder = () =>
  browser.execute(() =>
    [...document.querySelectorAll('.thread-row')].map((row) => row.dataset.thread),
  );

describe('River Pilot persistent thread', () => {
  it('arms from the context menu and a short tick starts a turn', async () => {
    await create(id, 'Standing watch');
    await row().$('.thread-select').click();
    await menu();
    await $('button=Persist').click();
    await row().$('.thread-indicator.armed').waitForDisplayed();
    await row().$('[data-indicator="armed"]').waitForExist();
    const armed = await thread();
    assert.equal(armed.persistent.tickSecs, 3600);
    assert.equal(armed.sleep.tick, true);
    assert.equal(armed.status, 'idle');
    const armedLabel = await row().$('.thread-indicator').getAttribute('aria-label');
    assert.ok(armedLabel?.startsWith('Persistent · armed · next tick '), armedLabel);
    await act({ action: 'set_persistent', persistent: { tickSecs: 2 } });
    await browser.waitUntil(async () => (await ticks()).length >= 1, { timeout: 20000 });
    const [tick] = await ticks();
    assert.ok(tick.text.startsWith('Tick: no event woke you for 1 minutes.'));
    assert.equal(
      (await readTranscript(invoke, id)).filter((item) => item.kind === 'system').length,
      0,
    );
    await browser.waitUntil(
      async () => (await thread()).status === 'idle' && (await thread()).sleep,
    );
    const rearmed = await thread();
    assert.equal(rearmed.unread, false);
    assert.equal(rearmed.sleep.tick, true);
    assert.equal(rearmed.persistent.tickSecs, 2);
  });

  it('wakes on a peer event without a tick and clears the armed deadline', async () => {
    await act({ action: 'set_persistent', persistent: { tickSecs: 600 } });
    await browser.waitUntil(async () => {
      const current = await thread();
      return current.status === 'idle' && current.sleep?.tick;
    });
    const before = (await ticks()).length;
    const armedUntil = (await thread()).sleep.until;
    await create(sender, 'Peer sender');
    const warp = await invoke('act', {
      action: { action: 'create_warp', name: 'Watch', threads: [id, sender] },
    });
    assert.equal((await thread()).warp, warp.id);
    await invoke('workflow', {
      threadId: sender,
      operation: 'warp',
      input: { op: 'send', thread: id, text: 'The rollout finished.' },
    });
    await browser.waitUntil(async () => {
      const current = await thread();
      return current.status === 'idle' && current.sleep?.tick && current.sleep.until !== armedUntil;
    });
    assert.equal((await ticks()).length, before);
    const items = await readTranscript(invoke, id);
    const peer = items.findIndex(
      (item) => item.kind === 'peer' && item.text.includes('The rollout finished.'),
    );
    assert.ok(peer >= 0);
    assert.ok(items.slice(peer).some((item) => item.kind === 'assistant'));
    const rearmed = Date.parse((await thread()).sleep.until) - Date.now();
    assert.ok(rearmed > 590000 && rearmed <= 1200000, String(rearmed));
  });

  it('pauses on Stop with a stopped square and keeps its sidebar place', async () => {
    await act({ action: 'stop' });
    await row().$('.thread-indicator.persistent-paused').waitForDisplayed();
    const paused = await thread();
    assert.equal(paused.queuePaused, true);
    assert.equal(paused.sleep, undefined);
    assert.equal(paused.persistent.tickSecs, 600);
    assert.equal(await row().$('[data-indicator="armed"]').isExisting(), false);
    assert.equal(
      await row().$('.thread-indicator').getAttribute('aria-label'),
      'Persistent · paused',
    );
    const other = randomUUID();
    await create(other, 'Unpinned work');
    await browser.waitUntil(async () => (await sidebarOrder()).includes(other));
    assert.deepEqual(await sidebarOrder(), [id, sender, other]);
    await menu();
    await $('button=Stop persisting').click();
    await browser.waitUntil(async () => !(await thread()).persistent);
    await row().$('.thread-indicator[aria-label="Idle"]').waitForDisplayed();
  });

  it('holds a reminder while a child runs, and the reminder turn completes before the child does', async () => {
    const gate = new globalThis.URL(
      '/test/gates/persistent-reminder',
      process.env.RIVER_PILOT_TEST_MODEL_URL,
    );
    const gateWaiting = async () =>
      (await (await fetch(gate, { signal: globalThis.AbortSignal.timeout(3000) })).json()).waiting;
    await act({ action: 'set_persistent', persistent: { tickSecs: 600 } });
    const child = await invoke('workflow', {
      threadId: id,
      operation: 'warp',
      input: { op: 'spawn', title: 'Reminder child', prompt: 'gated fixture persistent-reminder' },
    });
    await browser.waitUntil(gateWaiting, { timeout: 30000 });
    await invoke('act', { action: { action: 'send', id, prompt: 'Note the child is running.' } });
    await browser.waitUntil(async () => (await thread()).status === 'delegating', {
      timeout: 30000,
    });
    assert.equal((await thread()).sleep, undefined);

    const until = new Date(Date.now() + 3000).toISOString();
    const set = await invoke('workflow', {
      threadId: id,
      operation: 'sleep_thread',
      input: { until, reminder: 'persistent reminder fixture' },
    });
    assert.deepEqual(set.reminder, { until, text: 'persistent reminder fixture' });
    assert.equal(set.status, 'delegating');
    await menu();
    // The window draws a thread's row change on the next frame, so the menu
    // may open before it holds the reminder the host already set.
    await $('button=Cancel reminder').waitForExist();
    await browser.keys('Escape');

    await browser.waitUntil(
      async () =>
        (await readTranscript(invoke, id)).some(
          (item) =>
            item.kind === 'user' &&
            item.scheduled &&
            item.text === 'Reminder: persistent reminder fixture',
        ),
      { timeout: 30000 },
    );
    await browser.waitUntil(
      async () => {
        const current = await thread();
        return current.status === 'delegating' && !current.reminder;
      },
      { timeout: 30000 },
    );
    assert.equal(await gateWaiting(), true);
    assert.equal((await thread(child.id)).status, 'running');
    const items = await readTranscript(invoke, id);
    const reminder = items.findIndex((item) => item.kind === 'user' && item.scheduled);
    assert.ok(items.slice(reminder).some((item) => item.kind === 'assistant'));
    assert.equal(items.filter((item) => item.kind === 'system').length, 0);

    await browser.waitUntil(
      async () => {
        if ((await thread(child.id)).status === 'idle') return true;
        if (await gateWaiting()) await fetch(gate, { method: 'POST' });
        return false;
      },
      { timeout: 30000 },
    );
  });
});
