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

describe('Outstanding peer requests', () => {
  it('names the sibling, links its wait row, survives reload, and clears on completion', async () => {
    await $('.status-bar').waitForExist();
    const caller = randomUUID();
    const peer = randomUUID();
    for (const [id, title] of [
      [caller, 'Cluster setup'],
      [peer, 'Image mirror'],
    ]) {
      await invoke('workflow', {
        threadId: id,
        operation: 'create',
        input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
    }
    await act({ action: 'create_warp', name: 'Peer wait', threads: [caller, peer] });
    const sent = await invoke('workflow', {
      threadId: caller,
      operation: 'warp',
      input: { op: 'send', thread: peer, kind: 'request', text: 'peer wait recipient fixture' },
    });
    const gate = new globalThis.URL(
      '/test/gates/peer-wait-recipient',
      process.env.RIVER_PILOT_TEST_MODEL_URL,
    );
    await browser.waitUntil(
      async () =>
        (await (await fetch(gate, { signal: globalThis.AbortSignal.timeout(3000) })).json())
          .waiting,
    );
    await act({
      action: 'send',
      id: caller,
      prompt: 'peer wait caller fixture',
      skills: [],
      attachments: [],
    });
    const row = `.thread-row[data-thread="${caller}"]`;
    await browser.waitUntil(async () =>
      (await $(`${row} .thread-indicator`).getAttribute('aria-label')).includes('Image mirror'),
    );
    await $(`${row} [data-indicator="thread-wait"]`).waitForExist();
    await $(`${row} .thread-select`).click();
    const chip = `.thread-waits .thread-wait-chip[data-thread="${peer}"]`;
    await $(chip).waitForExist();
    assert.equal(await $(chip).getText(), 'Image mirror');
    const tooltip = await browser.execute((chip) => {
      const trigger = document.querySelector(chip);
      return document.getElementById(trigger.getAttribute('aria-describedby')).textContent;
    }, chip);
    assert.ok(tooltip.includes(`${sent.requestId} · request active`));
    const wait = `.thread-wait[data-request-id="${sent.requestId}"]`;
    await $('.thread-waits > summary').click();
    await $(`${wait} .thread-wait-summary`).waitForDisplayed();
    assert.ok(
      (await $(`${wait} .thread-wait-summary`).getText()).includes('peer wait recipient fixture'),
    );
    await $(`${wait} .message-reference`).click();
    await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === 'Image mirror');
    await $(`${row} .thread-select`).click();
    await browser.refresh();
    // After a reload the sibling is still named and its wait row linked, with no turn opened.
    await $(chip).waitForDisplayed();
    assert.equal(await $(chip).getText(), 'Image mirror');
    await $(`${wait} .message-reference`).waitForExist();
    await $('.messages .collapsed-updates').waitForExist();
    assert.equal(
      await $('.messages .collapsed-updates[open]').isExisting(),
      false,
      'no span was opened to show the wait',
    );
    const snapshot = await invoke('snapshot');
    assert.equal(snapshot.threads.find((thread) => thread.id === caller).parent, null);
    assert.equal(snapshot.threads.find((thread) => thread.id === peer).parent, null);
    assert.equal(
      snapshot.outstandingRequests.find((request) => request.id === sent.requestId).state,
      'active',
    );
    const released = await fetch(gate, {
      method: 'POST',
      signal: globalThis.AbortSignal.timeout(3000),
    });
    assert.equal(released.status, 204);
    await $('.thread-waits').waitForExist({ reverse: true });
    await browser.waitUntil(async () => {
      const current = await invoke('snapshot');
      return (
        current.threads.find((thread) => thread.id === caller).status === 'idle' &&
        current.outstandingRequests.length === 0
      );
    });
    assert.equal(await $(`${row} [data-indicator="thread-wait"]`).isExisting(), false);
    const items = (await readTranscript(invoke, caller)).filter(
      (item) => item.kind === 'peer' || item.kind === 'assistant',
    );
    const incoming = items.find((item) => item.kind === 'peer');
    assert.ok(incoming);
    assert.ok(items.some((item) => item.kind === 'assistant' && item.seq > incoming.seq));
    const visibleIds = () =>
      browser.execute(() =>
        [...document.querySelectorAll('.message.peer, .message.assistant')].map(
          (element) => element.dataset.itemId,
        ),
      );
    const expected = items.map((item) => item.id);
    // The incoming result folds into a span; open the spans to see every row in order.
    await openSpans();
    await $(`.message.peer[data-item-id="${incoming.id}"]`).waitForDisplayed();
    assert.deepEqual(await visibleIds(), expected);
    await browser.refresh();
    // Reloaded, the transcript paints from its turn rows, and a span reads its items when it
    // opens: open the spans as they paint until the incoming result shows.
    await browser.waitUntil(
      async () => {
        await openSpans();
        return $(`.message.peer[data-item-id="${incoming.id}"]`).isDisplayed();
      },
      { timeout: 15_000, timeoutMsg: 'the incoming result never showed after a reload' },
    );
    await browser.waitUntil(
      async () => JSON.stringify(await visibleIds()) === JSON.stringify(expected),
      { timeout: 10_000, timeoutMsg: 'the reloaded transcript never showed every row in order' },
    );
    assert.deepEqual(await visibleIds(), expected);
  });
});
