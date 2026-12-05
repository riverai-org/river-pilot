import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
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

const act = (action) => invoke('act', { action });
const warp = (threadId, input) => invoke('workflow', { threadId, operation: 'warp', input });

const gateUrl = (name) =>
  new globalThis.URL(`/test/gates/${name}`, process.env.RIVER_PILOT_TEST_MODEL_URL);

async function gateWaiting(name) {
  const response = await fetch(gateUrl(name), { signal: globalThis.AbortSignal.timeout(3000) });
  return (await response.json()).waiting;
}

async function release(name) {
  await browser.waitUntil(() => gateWaiting(name), { timeoutMsg: `gate ${name} never waited` });
  const released = await fetch(gateUrl(name), {
    method: 'POST',
    signal: globalThis.AbortSignal.timeout(3000),
  });
  assert.equal(released.status, 204);
}

const peerRows = () =>
  browser.execute(() =>
    [...document.querySelectorAll('.message.peer')].map((row) => ({
      id: row.dataset.itemId,
      items: row.dataset.scrollItems?.split(' ') ?? [],
      open: row.querySelector('details')?.open ?? null,
      count: row.querySelector('.peer-count')?.textContent ?? '',
      kind: row.querySelector('.peer-kind')?.textContent ?? '',
      excerpt: row.querySelector('.tool-subject')?.textContent ?? '',
      bodies: row.querySelectorAll('.user-text').length,
    })),
  );

describe('Peer rows', () => {
  it('collapses peer messages to one line and folds a result and its digest into one row', async () => {
    await $('.status-bar').waitForExist();
    const parent = randomUUID();
    await invoke('workflow', {
      threadId: parent,
      operation: 'create',
      input: { title: 'Coordinator', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    const group = await warp(parent, { op: 'create', name: 'Peer rows' });
    await warp(parent, { op: 'assign', warp: group.id });
    const child = await invoke('workflow', {
      threadId: randomUUID(),
      operation: 'create',
      input: { title: 'Worker', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await warp(child.id, { op: 'assign', warp: group.id });
    await act({
      action: 'send',
      id: parent,
      prompt: `watch fixture ${child.id}`,
      skills: [],
      attachments: [],
    });
    await browser.waitUntil(async () => {
      const snapshot = await invoke('snapshot');
      return snapshot.threads.find((thread) => thread.id === parent).status === 'idle';
    });
    const first = await warp(parent, {
      op: 'send',
      thread: child.id,
      kind: 'request',
      text: 'gated fixture x',
    });
    await browser.waitUntil(() => gateWaiting('x'));
    const second = await warp(parent, {
      op: 'send',
      thread: child.id,
      kind: 'request',
      text: 'gated fixture y',
    });
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, child.id)).some(
        (item) => item.kind === 'user' && item.id === second.requestId,
      ),
    );
    await release('x');
    await release('y');
    await browser.waitUntil(async () => {
      const snapshot = await invoke('snapshot');
      return (
        snapshot.threads.find((thread) => thread.id === child.id).status === 'idle' &&
        snapshot.outstandingRequests.length === 0
      );
    });
    const items = (await readTranscript(invoke, parent)).filter((item) => item.kind === 'peer');
    const result = items.find((item) => item.peer.kind === 'result');
    assert.ok(
      [first.requestId, second.requestId].includes(result?.peer.requestId),
      'one reply that answers both requests reaches the coordinator once',
    );
    assert.deepEqual(
      items.map((item) => item.peer).sort((a, b) => a.kind.localeCompare(b.kind)),
      [{ kind: 'result', requestId: result.peer.requestId }, { kind: 'watch' }],
    );
    await $(`.thread-row[data-thread="${parent}"] .thread-select`).click();
    // Peer events fold into a span; the reader opens it to see the row.
    const opened = async () => {
      await openSpans();
      return (await peerRows())[0]?.count === '×2';
    };
    await browser.waitUntil(opened);
    const rows = await peerRows();
    assert.equal(rows.length, 1);
    assert.deepEqual(rows[0].items.sort(), items.map((item) => item.id).sort());
    assert.equal(rows[0].open, false);
    assert.equal(rows[0].bodies, 0);
    assert.equal(rows[0].kind, 'result + digest');
    assert.equal(rows[0].excerpt, 'Gated fixture y finished.');
    assert.equal(await $('.message.peer .message-reference').getText(), 'Worker');
    await $('.message.peer summary').click();
    await $('.message.peer .user-text').waitForDisplayed();
    const expanded = await peerRows();
    assert.equal(expanded[0].bodies, 1);
    assert.equal(await $('.message.peer .user-text').getText(), 'Gated fixture y finished.');
    const arrivals = await browser.execute(() =>
      [...document.querySelectorAll('.message.peer .peer-arrivals li')].map((li) => li.textContent),
    );
    assert.deepEqual(
      arrivals.sort(),
      [`result · request ${result.peer.requestId}`, 'digest'].sort(),
    );
    await browser.refresh();
    await browser.waitUntil(opened);
    assert.equal((await peerRows()).length, 1);
  });
});
