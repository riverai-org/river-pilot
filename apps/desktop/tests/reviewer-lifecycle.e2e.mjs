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
  if (response.error) throw new Error(response.error);
  return response.result;
}

const warp = (threadId, input) => invoke('workflow', { threadId, operation: 'warp', input });
const threadById = async (id) => (await invoke('snapshot')).threads.find((t) => t.id === id);
const gate = new globalThis.URL(
  '/test/gates/peer-wait-recipient',
  process.env.RIVER_PILOT_TEST_MODEL_URL,
);
const gateWaiting = async () =>
  (await (await fetch(gate, { signal: globalThis.AbortSignal.timeout(3000) })).json()).waiting;
const releaseGate = async () => {
  const released = await fetch(gate, {
    method: 'POST',
    signal: globalThis.AbortSignal.timeout(3000),
  });
  assert.equal(released.status, 204);
};

const activeRows = () =>
  browser.execute(() =>
    [...document.querySelectorAll('.thread-list[data-placement="active"] .thread-family')].map(
      (family) => ({
        depth: family.dataset.depth,
        thread: family.querySelector(':scope > .thread-row')?.dataset.thread,
        children: family.querySelectorAll(':scope > .delegated-threads > .thread-family').length,
      }),
    ),
  );

describe('Reviewer lifecycle', () => {
  it('nests a running reviewer under its author, retires it once its report lands, and reactivates it for a re-review', async () => {
    await $('.status-bar').waitForExist();
    const author = randomUUID();
    await invoke('workflow', {
      threadId: author,
      operation: 'create',
      input: { title: 'Worker', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    const group = await warp(author, { op: 'create', name: 'Project' });
    await warp(author, { op: 'assign', warp: group.id });

    const spawned = await warp(author, {
      op: 'spawn',
      relationship: 'top_level',
      role: 'reviewer',
      model: 'gpt-5.5',
      title: 'Review: ada/branch',
      prompt: 'peer wait recipient fixture',
    });
    const reviewer = spawned.id;
    assert.equal(spawned.parent, null);
    assert.deepEqual(spawned.role, { kind: 'reviewer', author });
    assert.deepEqual((await threadById(reviewer)).role, { kind: 'reviewer', author });

    await browser.waitUntil(gateWaiting, { timeoutMsg: 'the reviewer never reached its gate' });
    assert.equal((await threadById(reviewer)).status, 'running');
    await browser.waitUntil(async () =>
      (await activeRows()).some((row) => row.thread === author && row.children === 1),
    );
    await $(`.delegated-threads [data-thread="${reviewer}"]`).waitForDisplayed();
    const rows = await activeRows();
    assert.equal(rows.find((row) => row.thread === reviewer)?.depth, '1', JSON.stringify(rows));

    await releaseGate();
    await browser.waitUntil(async () => (await threadById(reviewer)).placement === 'retired');
    const retired = await threadById(reviewer);
    assert.equal(retired.status, 'idle');
    assert.equal(retired.delegation, null);
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, author)).some(
        (item) =>
          item.kind === 'peer' && item.from === reviewer && item.text === 'Peer request finished.',
      ),
    );
    const report = (await readTranscript(invoke, author)).find(
      (item) => item.kind === 'peer' && item.from === reviewer,
    );
    assert.equal(report.peer.kind, 'result');
    assert.equal(report.peer.requestId, spawned.requestId);
    const retiredSection = $('button.section-toggle*=Retired');
    if ((await retiredSection.getAttribute('aria-expanded')) !== 'true')
      await retiredSection.click();
    await $(`.thread-list[data-placement="retired"] [data-thread="${reviewer}"]`).waitForExist();
    await browser.waitUntil(async () =>
      (await activeRows()).every((row) => row.thread !== reviewer && row.children === 0),
    );
    await browser.waitUntil(async () => (await threadById(author)).status === 'idle');

    const again = await warp(author, {
      op: 'send',
      kind: 'request',
      thread: reviewer,
      text: 'peer wait recipient fixture',
    });
    assert.equal(again.delivery, 'request');
    await browser.waitUntil(async () => (await threadById(reviewer)).placement === 'active');
    await browser.waitUntil(gateWaiting, { timeoutMsg: 'the re-review never reached its gate' });
    await browser.waitUntil(async () =>
      (await activeRows()).some((row) => row.thread === author && row.children === 1),
    );
    await $(`.thread-list[data-placement="retired"] [data-thread="${reviewer}"]`).waitForExist({
      reverse: true,
    });

    await releaseGate();
    await browser.waitUntil(async () => (await threadById(reviewer)).placement === 'retired');
    await browser.waitUntil(
      async () =>
        (await readTranscript(invoke, author)).filter(
          (item) => item.kind === 'peer' && item.from === reviewer && item.peer?.kind === 'result',
        ).length === 2,
    );
    const second = (await readTranscript(invoke, author))
      .filter((item) => item.kind === 'peer' && item.from === reviewer)
      .at(-1);
    assert.equal(second.peer.requestId, again.requestId);
    await $(`.thread-list[data-placement="retired"] [data-thread="${reviewer}"]`).waitForExist();
  });
});
