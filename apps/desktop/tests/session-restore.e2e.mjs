import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { openSpans, readTranscript } from './transcript.mjs';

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

const disconnected = new Set();

async function create(title, patch = {}) {
  const id = randomUUID();
  if ((patch.status ?? 'disconnected') === 'disconnected') disconnected.add(id);
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE, model: 'gpt-5.5' },
  });
  // The workspace setup that follows a create writes the row once more;
  // the patch below must land after it, not race it.
  await browser.waitUntil(async () => {
    const snapshot = await invoke('snapshot');
    const thread = snapshot.threads.find((thread) => thread.id === id);
    return thread && !thread.setup;
  });
  // Through the core's store lock: the core writes this row again after a
  // create, and a write from outside would land between its read and write.
  await invoke('backend', {
    method: 'test_patch_thread',
    params: { id, patch: { status: 'disconnected', queuePaused: true, ...patch } },
  });
  const db = new DatabaseSync(join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'));
  try {
    db.exec('PRAGMA busy_timeout=5000');
    db.prepare('INSERT INTO events(at,thread_id,body) VALUES(?,?,?)').run(
      new Date(Date.now() - 120_000).toISOString(),
      id,
      JSON.stringify({ kind: 'status', threadId: id, status: patch.status ?? 'disconnected' }),
    );
  } finally {
    db.close();
  }
  return id;
}

/** A real restart of the core: the store is reopened and the startup passes run, then the window reloads. */
async function restart() {
  // A write from the running core can land after the patch above; the
  // restart writes `disconnected` again under the lock it reopens under.
  await invoke('backend', {
    method: 'test_restart',
    params: { disconnected: [...disconnected] },
  });
  disconnected.clear();
  await browser.refresh();
  await $('.status-bar').waitForExist();
  assert.equal(await $('.session-restore').isExisting(), false, 'a restart never asks');
}

describe('Interrupted threads resume on their own after a restart', () => {
  it('keeps resumed child replies addressed to their original caller', async () => {
    await $('.status-bar').waitForExist();
    const parent = await create('Resume caller', { status: 'idle', queuePaused: false });
    const children = [];
    for (const human of [false, true]) {
      const requestId = randomUUID();
      const id = await create(human ? 'Human-directed child' : 'Parent-directed child', {
        parent,
        delegation: 'working',
        requestId,
      });
      const db = new DatabaseSync(join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'));
      try {
        db.exec('PRAGMA busy_timeout=5000');
        db.prepare('INSERT INTO requests(id,thread_id,body) VALUES(?,?,?)').run(
          requestId,
          id,
          JSON.stringify({
            id: requestId,
            threadId: id,
            caller: human ? { kind: 'user' } : { kind: 'thread', thread: parent },
            state: 'completed',
          }),
        );
      } finally {
        db.close();
      }
      children.push({ id, human });
    }
    await invoke('act', { action: { action: 'select_thread', id: parent } });
    await restart();
    await browser.waitUntil(async () => {
      const snapshot = await invoke('snapshot');
      return children.every(
        ({ id }) => snapshot.threads.find((thread) => thread.id === id)?.status === 'idle',
      );
    });
    const snapshot = await invoke('snapshot');
    const db = new DatabaseSync(join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'));
    try {
      for (const { id, human } of children) {
        const thread = snapshot.threads.find((thread) => thread.id === id);
        assert.equal(thread.unread, human, 'only human-addressed completion requests attention');
        const replies = (await readTranscript(invoke, id)).filter(
          (item) => item.kind === 'assistant',
        );
        assert.equal(replies.length, 1);
        const completions = db
          .prepare(
            `SELECT json_extract(body,'$.completionReplyId') AS reply
             FROM events WHERE thread_id=? AND json_extract(body,'$.completionReplyId') IS NOT NULL`,
          )
          .all(id);
        assert.deepEqual(
          completions.map((event) => event.reply),
          human ? [replies[0].id] : [],
        );
        const request = JSON.parse(
          db.prepare('SELECT body FROM requests WHERE id=?').get(thread.requestId).body,
        );
        assert.deepEqual(
          request.caller,
          human ? { kind: 'user' } : { kind: 'thread', thread: parent },
        );
      }
    } finally {
      db.close();
    }
  });

  it('resumes every interrupted thread, keeps drafts, and leaves stopped, held, and waiting threads alone', async () => {
    await $('.status-bar').waitForExist();
    const individual = await create('Individual interrupted thread', { draft: 'Keep my draft' });
    const first = await create('First interrupted thread');
    const second = await create('Second interrupted thread');
    await create('Stopped thread', { status: 'killed' });
    await create('Held thread', { hold: 'Wait' });
    await create('Question thread', { status: 'waiting' });
    await invoke('act', { action: { action: 'select_thread', id: individual } });
    await restart();
    // Nothing to click: each interrupted thread gets its recovery request.
    await browser.waitUntil(async () => {
      const transcripts = await Promise.all(
        [individual, first, second].map((id) => readTranscript(invoke, id)),
      );
      return transcripts.every((items) => items.some((item) => item.kind === 'user'));
    });
    await $(`.thread-row[data-thread="${individual}"] .thread-select`).click();
    await $('[aria-label="Message"]').waitForExist();
    assert.equal(await $('[aria-label="Message"]').getValue(), 'Keep my draft');
    // The recovery prompt folds into a span; open it to read the notice.
    const recovery = $('.message.recovery details');
    await browser.waitUntil(async () => {
      await openSpans();
      return recovery.isExisting();
    });
    assert.equal(await recovery.getAttribute('open'), null);
    assert.match(await recovery.$('summary').getText(), /Resumed after ~/);
    assert.equal(await recovery.$('.markdown').isExisting(), false);
    await recovery.$('summary').click();
    await recovery.$('.markdown').waitForDisplayed();
    assert.match(await recovery.$('.markdown').getText(), /Interrupted ~\d+s ago/);
    assert.equal(await $('.message.recovery > .message-meta .copy-message').isExisting(), true);
    assert.equal(await $('.message.recovery > .message-meta .fork-message').isExisting(), true);
    const layout = await browser.execute(() => {
      const card = document.querySelector('.message.recovery');
      const details = card.querySelector('details').getBoundingClientRect();
      const meta = card.querySelector('.message-meta').getBoundingClientRect();
      return { detailsBottom: details.bottom, metaTop: meta.top };
    });
    assert.ok(layout.metaTop >= layout.detailsBottom, JSON.stringify(layout));
    assert.equal(await $('[aria-label="Resume thread"]').isExisting(), false);
    await browser.waitUntil(async () => {
      const transcripts = await Promise.all(
        [individual, first, second].map((id) => readTranscript(invoke, id)),
      );
      return transcripts.every(
        (items) => items.filter((item) => item.kind === 'user').length === 1,
      );
    });
  });

  it('keeps threads stopped by Stop All across a restart until Resume Stopped Threads', async () => {
    const persistent = await create('Standing watch', {
      status: 'idle',
      queuePaused: false,
      persistent: { tickSecs: 3600 },
      sleep: { until: '2030-01-01T00:00:00Z', reminder: 'tick', pending: false, tick: true },
    });
    const interrupted = await create('Interrupted but not stopped', { queuePaused: false });
    const result = await invoke('act', { action: { action: 'stop_all', includeActing: true } });
    assert.equal(result.paused, 1, JSON.stringify(result));
    const snapshotAfterStop = await invoke('snapshot');
    const paused = snapshotAfterStop.threads.find((thread) => thread.id === persistent);
    assert.equal(paused.queuePaused, true);
    assert.equal(paused.stoppedByAll, true);
    assert.equal(paused.sleep ?? null, null, 'the tick is disarmed');
    await restart();
    const afterRestart = (await invoke('snapshot')).threads;
    assert.equal(afterRestart.find((thread) => thread.id === persistent).queuePaused, true);
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, interrupted)).some((item) => item.kind === 'user'),
    );
    assert.equal(
      (await readTranscript(invoke, persistent)).some((item) => item.kind === 'user'),
      false,
      'a thread stopped by Stop All is not resumed by a restart',
    );
    const resumed = await invoke('act', { action: { action: 'resume_all' } });
    assert.equal(resumed.resumed, 1, JSON.stringify(resumed));
    await browser.waitUntil(async () => {
      const thread = (await invoke('snapshot')).threads.find((thread) => thread.id === persistent);
      return thread.queuePaused === false && thread.sleep?.tick === true && !thread.stoppedByAll;
    });
  });
});
