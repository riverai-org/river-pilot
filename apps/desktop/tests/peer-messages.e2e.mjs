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
  if (response.error) throw new Error(response.error);
  return response.result;
}

const warp = (threadId, input) => invoke('workflow', { threadId, operation: 'warp', input });

describe('Incoming thread messages', () => {
  it('shows parent requests and events while held, links the sender, and retains one copy after delivery and reload', async () => {
    await $('.status-bar').waitForExist();
    const parent = randomUUID();
    await invoke('workflow', {
      threadId: parent,
      operation: 'create',
      input: { title: 'Message coordinator', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    const group = await warp(parent, { op: 'create', name: 'Message visibility' });
    await warp(parent, { op: 'assign', warp: group.id });
    const child = await warp(parent, {
      op: 'spawn',
      title: 'Message recipient',
      prompt: 'question batch fixture',
    });
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, child.id)).some(
        (item) => item.kind === 'question' && item.state === 'pending',
      ),
    );
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.find((thread) => thread.id === child.id).status ===
        'idle',
    );
    await invoke('act', { action: { action: 'set_hold', id: child.id, hold: 'Reading later' } });
    await $('[aria-label="Delegated threads for Message coordinator"]').waitForDisplayed();
    await $(`[data-thread="${child.id}"] .thread-select`).click();
    // The parent's request and its events fold into spans; open them to read the rows.
    const shown = (selector) =>
      browser.waitUntil(
        async () => {
          await openSpans();
          return $(selector).isDisplayed();
        },
        { timeoutMsg: `${selector} never showed in an opened span` },
      );
    await shown('.message.peer .message-reference');
    assert.equal(await $('.message.peer .message-reference').getText(), 'Message coordinator');
    const listener = await browser.executeAsync((child, done) => {
      window.peerPublications = [];
      const handler = window.__TAURI_INTERNALS__.transformCallback(({ payload }) => {
        for (const entry of payload.entries) {
          const item = entry.tbl === 'items' ? entry.row?.body : undefined;
          if (item?.kind === 'peer' && item.threadId === child)
            if (!window.peerPublications.includes(item.id)) window.peerPublications.push(item.id);
        }
      });
      window.__TAURI_INTERNALS__
        .invoke('plugin:event|listen', {
          event: 'river-pilot-rows',
          target: { kind: 'Any' },
          handler,
        })
        .then(done);
    }, child.id);
    const text =
      '**Additional context** from the coordinator.\n\n確認してください。\n\n```ts\nconst answer = 42;\n```\n\n- First\n- Second\n\n' +
      'More context.\n\n'.repeat(20);
    const sent = await warp(parent, { op: 'send', thread: child.id, text });
    const selector = `.message.peer[data-item-id="${sent.event}"]`;
    await shown(selector);
    assert.equal(await $(`${selector} .peer-kind`).getText(), 'message');
    const excerpt = await $(`${selector} .tool-subject`).getText();
    assert.ok(
      excerpt.startsWith('**Additional context** from the coordinator. 確認してください。'),
      excerpt,
    );
    assert.ok(excerpt.endsWith('…') && excerpt.length <= 81, excerpt);
    assert.equal(await $(`${selector} .user-text`).isExisting(), false);
    await $(`${selector} summary`).click();
    await $(`${selector} .user-text`).waitForDisplayed();
    assert.equal(await $(`${selector} strong`).getText(), 'Additional context');
    assert.equal(await $(`${selector} pre code`).getText(), 'const answer = 42;\n');
    await $(`${selector} .tok-keyword`).waitForExist();
    assert.equal(
      await browser.execute(
        (selector) => document.querySelectorAll(`${selector} li`).length,
        selector,
      ),
      2,
    );
    await $(`${selector} .copy-code`).click();
    assert.equal(await browser.execute(() => window.__riverPilotClipboard), 'const answer = 42;\n');
    await $(`${selector} .copy-message`).click();
    assert.equal(await browser.execute(() => window.__riverPilotClipboard), text);
    const geometry = await browser.execute((selector) => {
      const message = document.querySelector(selector);
      const bubble = message.querySelector('.bubble');
      return {
        left: Math.abs(message.getBoundingClientRect().left - bubble.getBoundingClientRect().left),
        background: window.getComputedStyle(bubble).backgroundColor,
        radius: window.getComputedStyle(bubble).borderBottomLeftRadius,
      };
    }, selector);
    assert.ok(geometry.left < 1);
    assert.notEqual(geometry.background, 'rgba(0, 0, 0, 0)');
    assert.equal(geometry.radius, '3px');
    const sentIds = [sent.event];
    for (let index = 0; index < 8; index += 1) {
      const update = await warp(parent, { op: 'send', thread: child.id, text: `Context ${index}` });
      sentIds.push(update.event);
      await shown(`.message.peer[data-item-id="${update.event}"]`);
    }
    assert.deepEqual(await browser.execute(() => window.peerPublications), sentIds);
    await invoke('plugin:event|unlisten', { event: 'river-pilot-rows', eventId: listener });
    const state = await invoke('workflow', {
      threadId: child.id,
      operation: 'details',
      input: { view: 'full' },
    });
    assert.equal(state.thread.status, 'idle');
    assert.equal(state.peerInbox.length, sentIds.length);
    assert.equal(state.peerInbox[0].consumed, 0);
    await $(`${selector} .message-reference`).click();
    await browser.waitUntil(
      async () => (await $('.title-bar h1').getText()) === 'Message coordinator',
    );
    const delivered = await warp(child.id, { op: 'wait', threads: [parent], timeout_minutes: 0 });
    assert.equal(delivered.events[0].id, sent.event);
    await $(`[data-thread="${child.id}"] .thread-select`).click();
    await shown(selector);
    await browser.refresh();
    await shown(selector);
    const retained = (await readTranscript(invoke, child.id)).filter(
      (item) => item.id === sent.event,
    );
    assert.equal(retained.length, 1);
    assert.equal(retained[0].from, parent);
    assert.equal(retained[0].text, text);
  });

  it('delivers events and requests to a thread in another warp without moving either thread', async () => {
    await $('.status-bar').waitForExist();
    const sender = randomUUID();
    const recipient = randomUUID();
    const groups = {};
    for (const [id, title] of [
      [sender, 'Experiment runner'],
      [recipient, 'SDK owner'],
    ]) {
      await invoke('workflow', {
        threadId: id,
        operation: 'create',
        input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
      groups[id] = (await warp(id, { op: 'create', name: `${title} warp` })).id;
      await warp(id, { op: 'assign', warp: groups[id] });
    }
    const event = await warp(sender, {
      op: 'send',
      thread: recipient,
      text: 'Context from another warp',
    });
    const request = await warp(sender, {
      op: 'send',
      thread: recipient,
      kind: 'request',
      text: 'Scope a fix from another warp',
    });
    assert.ok(request.requestId);
    await assert.rejects(warp(sender, { op: 'send', thread: sender, text: 'Note to self' }));
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, sender)).some(
        (item) => item.kind === 'peer' && item.from === recipient,
      ),
    );
    assert.ok(
      (await readTranscript(invoke, recipient)).some(
        (item) => item.id === event.event && item.from === sender,
      ),
    );
    const snapshot = await invoke('snapshot');
    for (const id of [sender, recipient]) {
      assert.equal(snapshot.threads.find((thread) => thread.id === id).warp, groups[id]);
    }
  });
});
