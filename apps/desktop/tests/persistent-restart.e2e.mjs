import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { browser, $, $$ } from '@wdio/globals';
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
const row = () => $(`[data-thread="${id}"]`);
const sidebarStatus = () =>
  browser.execute((id) => {
    const trigger = document.querySelector(`[data-thread="${id}"] .thread-select`);
    return document
      .getElementById(trigger.getAttribute('aria-describedby'))
      .querySelector('.thread-tooltip-status').textContent;
  }, id);
const act = (action) => invoke('act', { action: { id, ...action } });
async function thread() {
  return (await invoke('snapshot')).threads.find((thread) => thread.id === id);
}
const userItems = async (prefix) =>
  (await readTranscript(invoke, id)).filter(
    (item) => item.kind === 'user' && item.text.startsWith(prefix),
  );
const armedIdle = async () => {
  const current = await thread();
  return current.status === 'idle' && current.sleep?.tick === true;
};

function patchThread(patch) {
  const db = new DatabaseSync(join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'));
  try {
    db.exec('PRAGMA busy_timeout=5000');
    db.prepare('UPDATE threads SET body=json_patch(body,?) WHERE id=?').run(
      JSON.stringify(patch),
      id,
    );
  } finally {
    db.close();
  }
}

async function restart() {
  await invoke('backend', { method: 'test_restart', params: {} });
  await browser.refresh();
  await $('.status-bar').waitForExist();
}

describe('River Pilot persistent thread across a restart', () => {
  const sender = randomUUID();
  it('re-arms an interrupted persistent thread and resumes it without a click', async () => {
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Standing watch', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await act({ action: 'set_persistent', persistent: { tickSecs: 2 } });
    await browser.waitUntil(async () => (await userItems('Tick:')).length >= 1, {
      timeout: 20000,
    });
    await act({ action: 'set_persistent', persistent: { tickSecs: 600 } });
    await browser.waitUntil(armedIdle);

    patchThread({ status: 'running', activeTurn: true, persistent: { tickSecs: 2 } });
    await restart();

    await browser.waitUntil(
      async () => (await userItems('River Pilot restarted at ')).length === 1,
      {
        timeout: 20000,
      },
    );
    const [notice] = await userItems('River Pilot restarted at ');
    assert.equal(notice.scheduled, true);
    assert.equal(notice.interruptedAt, undefined);
    assert.ok(notice.text.includes(`Standing watch (${id}) (this thread)`), notice.text);
    assert.ok(
      notice.text.includes(`Persistent threads: Standing watch (${id}): resumed.`),
      notice.text,
    );
    assert.ok(
      notice.text.includes(`River Pilot resumed these interrupted threads: Standing watch (${id})`),
      notice.text,
    );
    assert.ok(notice.text.endsWith('Nothing needs doing because of the restart.'), notice.text);
    assert.equal((await userItems('Interrupted ~')).length, 0);
    assert.equal(await $('.session-restore').isExisting(), false);
    assert.equal((await thread()).queuePaused, false);
    await browser.waitUntil(armedIdle, { timeout: 20000 });
    const rearmed = await thread();
    assert.equal(rearmed.persistent.failures, undefined);
    assert.equal(rearmed.activeTurn, false);
    await row().$('.thread-indicator.armed').waitForDisplayed();
    await row().$('[data-indicator="armed"]').waitForExist();
    const rearmedLabel = await row().$('.thread-indicator').getAttribute('aria-label');
    assert.ok(rearmedLabel?.startsWith('Persistent · armed · next tick '), rearmedLabel);
    assert.equal((await userItems('River Pilot restarted at ')).length, 1);
    assert.equal((await userItems('Interrupted ~')).length, 0);
    assert.equal(
      (await readTranscript(invoke, id)).filter((item) => item.kind === 'system').length,
      0,
    );

    await row().$('.thread-select').click();
    // The restart notice folds into a span, which opens to show it.
    await browser.waitUntil(async () => (await $$('.collapsed-updates')).length >= 1);
    const folded = await $('.messages-content').getText();
    assert.ok(!folded.includes('River Pilot restarted at'), folded);
    for (const summary of await $$('.collapsed-updates:not([open]) > summary'))
      await summary.click();
    await browser.waitUntil(async () =>
      (await $('.messages-content').getText()).includes('River Pilot restarted at'),
    );
  });

  it('leaves an idle non-persistent thread unpaused across a restart so a peer message wakes it', async () => {
    const idle = randomUUID();
    await invoke('workflow', {
      threadId: idle,
      operation: 'create',
      input: { title: 'Idle worker', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await invoke('workflow', {
      threadId: sender,
      operation: 'create',
      input: { title: 'Sender', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await invoke('act', { action: { action: 'set_delegate', id: sender, delegate: true } });
    const threadById = async (id) =>
      (await invoke('snapshot')).threads.find((thread) => thread.id === id);
    assert.equal((await threadById(idle)).status, 'idle');

    await restart();

    const restarted = await threadById(idle);
    assert.equal(restarted.status, 'idle');
    assert.equal(restarted.queuePaused, false);
    const sent = await invoke('workflow', {
      threadId: sender,
      operation: 'warp',
      input: { op: 'send', thread: idle, text: 'Please retire yourself.' },
    });
    assert.equal(sent.delivery, 'event');
    await browser.waitUntil(
      async () =>
        (await readTranscript(invoke, idle)).some(
          (item) => item.kind === 'peer' && item.text.includes('Please retire yourself.'),
        ),
      { timeout: 20000 },
    );
    await browser.waitUntil(
      async () =>
        (await readTranscript(invoke, idle)).some(
          (item) => item.kind === 'assistant' && item.text.startsWith('# Result'),
        ),
      { timeout: 20000 },
    );
    assert.equal((await threadById(idle)).queuePaused, false);
  });

  it('keeps a persistent thread the user stopped paused across a restart', async () => {
    await act({ action: 'set_persistent', persistent: { tickSecs: 600 } });
    await browser.waitUntil(armedIdle);
    await act({ action: 'stop' });
    await row().$('.thread-indicator.persistent-paused').waitForDisplayed();

    const noticesBefore = (await userItems('River Pilot restarted at ')).length;
    await restart();

    const stopped = await thread();
    assert.equal(stopped.status, 'idle');
    assert.equal(stopped.queuePaused, true);
    assert.equal(stopped.sleep, undefined);
    assert.equal(stopped.persistent.tickSecs, 600);
    assert.equal((await userItems('River Pilot restarted at ')).length, noticesBefore);
    await row().$('.thread-indicator.persistent-paused').waitForDisplayed();
    assert.equal(await row().$('[data-indicator="armed"]').isExisting(), false);
    assert.equal(
      await row().$('.thread-indicator').getAttribute('aria-label'),
      'Persistent · paused',
    );
    assert.equal(await sidebarStatus(), 'idle');

    const sent = await invoke('workflow', {
      threadId: sender,
      operation: 'warp',
      input: { op: 'send', thread: id, text: 'Still there?' },
    });
    assert.equal(sent.delivery, 'event');
    await browser.waitUntil(async () => (await sidebarStatus()) === 'paused · 1 waiting');
    const paused = await thread();
    assert.equal(paused.status, 'idle');
    assert.equal(paused.queuePaused, true);
    assert.equal((await invoke('snapshot')).inboxPending[id], 1);
  });
});
