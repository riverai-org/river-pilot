import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { URL } from 'node:url';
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

async function gate(name, method = 'GET') {
  const response = await fetch(
    new URL(`/test/gates/reply-attention-${name}`, process.env.RIVER_PILOT_TEST_MODEL_URL),
    { method, signal: globalThis.AbortSignal.timeout(3000) },
  );
  assert.equal(response.status, method === 'POST' ? 204 : 200);
  return method === 'GET' ? (await response.json()).waiting : undefined;
}

const waiting = (name) =>
  browser.waitUntil(() => gate(name), {
    timeoutMsg: `Reply attention fixture did not reach the ${name} gate`,
  });

const notifications = () =>
  browser.execute(() =>
    window.__replyAttentionEvents.filter(
      (event) => event.kind === 'notification' || event.completionReplyId,
    ),
  );

const completedRequest = () =>
  browser.waitUntil(() =>
    browser.execute(() =>
      window.__replyAttentionEvents.some(
        (event) => event.kind === 'status' && event.status === 'idle',
      ),
    ),
  );

async function listen(id) {
  await browser.executeAsync((id, done) => {
    window.__replyAttentionEvents = [];
    window.__replyAttentionSeen = new Set();
    window.__replyAttentionReply = undefined;
    window.__replyAttentionStatus = 'idle';
    window.__replyAttentionUnread = false;
    window.__TAURI__.event
      .listen('river-pilot-rows', ({ payload }) => {
        // A completion alerts when the host marks the final reply and the
        // same write takes the thread to idle and turns unread on.
        for (const entry of payload.entries) {
          if (entry.thread !== id || !entry.row) continue;
          const body = entry.row.body;
          if (
            entry.tbl === 'items' &&
            body.notification &&
            !window.__replyAttentionSeen.has(body.id)
          ) {
            window.__replyAttentionSeen.add(body.id);
            window.__replyAttentionEvents.push({ kind: 'notification', item: body });
          }
          if (entry.tbl === 'items' && body.reply && !window.__replyAttentionSeen.has(body.id)) {
            window.__replyAttentionSeen.add(body.id);
            window.__replyAttentionReply = body.id;
          }
          if (entry.tbl === 'threads') {
            const reply = window.__replyAttentionReply;
            const attention =
              body.status === 'idle' &&
              body.unread &&
              !window.__replyAttentionUnread &&
              reply !== undefined;
            if (body.status !== window.__replyAttentionStatus || attention)
              window.__replyAttentionEvents.push({
                kind: 'status',
                status: body.status,
                attention,
                completionReplyId: attention ? reply : undefined,
              });
            if (attention) window.__replyAttentionReply = undefined;
            window.__replyAttentionStatus = body.status;
            window.__replyAttentionUnread = body.unread;
          }
        }
      })
      .then((unlisten) => {
        window.__replyAttentionUnlisten = unlisten;
        done();
      });
  }, id);
}

async function publishedNotification(id) {
  const events = (await notifications()).filter((event) => event.kind === 'notification');
  assert.equal(events.length, 1);
  const item = events[0].item;
  assert.equal(item.threadId, id);
  assert.equal(item.kind, 'assistant');
  assert.equal(item.state, 'complete');
  assert.ok(item.text.trim());
  await browser.waitUntil(async () =>
    (await readTranscript(invoke, id)).some(
      (item) =>
        item.kind === 'tool' && item.tool?.name === 'notify_user' && item.state === 'complete',
    ),
  );
  const items = await readTranscript(invoke, id);
  const tools = items.filter((item) => item.kind === 'tool' && item.tool?.name === 'notify_user');
  assert.equal(tools.length, 1);
  assert.equal(tools[0].state, 'complete');
  assert.equal(tools[0].tool.arguments.message, item.text);
  const output = JSON.parse(tools[0].tool.output);
  assert.equal(output.id, item.id);
  assert.equal(output.status, 'published');
  assert.ok(output.instruction.trim());
  const copies = items.filter(
    (candidate) => candidate.kind === 'assistant' && candidate.text === item.text,
  );
  assert.equal(copies.length, 1);
  assert.equal(copies[0].id, item.id);
  assert.equal(copies[0].state, 'complete');
  return item;
}

async function select(id) {
  await $(`[data-thread="${id}"] .thread-select`).click();
  await browser.waitUntil(async () => (await invoke('snapshot')).view.selected === id);
}

describe('Reply attention', () => {
  for (const readBeforeIdle of [false, true]) {
    it(
      readBeforeIdle
        ? 'does not alert again for a completed pending reply read before tools finish'
        : 'alerts once for an unviewed final reply only after tools finish and the request reaches idle',
      async () => {
        const id = randomUUID();
        const observer = randomUUID();
        for (const [threadId, title] of [
          [id, 'Completion attention fixture'],
          [observer, 'Completion observer'],
        ]) {
          await invoke('workflow', {
            threadId,
            operation: 'create',
            input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
          });
        }
        const thread = async () =>
          (await invoke('snapshot')).threads.find((thread) => thread.id === id);
        const row = () => $(`[data-thread="${id}"]`);
        const items = () => readTranscript(invoke, id);
        await select(id);
        await listen(id);
        try {
          await $('[aria-label="Message"]').setValue('completion attention fixture');
          await $('[aria-label="Send"]').click();
          await $('button=Allow once').waitForDisplayed();
          await $('button=Allow once').click();
          await waiting('pending-tool');
          await waiting('pending-final');
          await select(observer);
          await gate('pending-final', 'POST');
          await waiting('pending-completion');
          await browser.waitUntil(async () =>
            (await items()).some((item) => item.kind === 'assistant' && item.state === 'complete'),
          );
          const reply = (await items()).find((item) => item.kind === 'assistant');
          assert.ok(reply.text.trim());
          assert.equal((await thread()).unread, false);
          assert.equal((await notifications()).length, 0);
          await gate('pending-completion', 'POST');
          await browser.waitUntil(async () => (await thread()).waitingOnTools);
          assert.equal((await thread()).status, 'running');
          assert.equal((await thread()).runningTools.length, 1);
          assert.equal((await thread()).unread, false);
          assert.equal(await row().$('.thread-unread-dot').isExisting(), false);
          assert.equal((await notifications()).length, 0);
          if (readBeforeIdle) {
            await select(id);
            await $(`[data-item-id="${reply.id}"]`).waitForDisplayed();
            await select(observer);
          }
          await gate('pending-tool', 'POST');
          await waiting('pending-late');
          assert.equal((await thread()).unread, false);
          assert.equal((await notifications()).length, 0);
          await gate('pending-late', 'POST');
          await completedRequest();
          assert.equal((await thread()).status, 'idle');
          assert.deepEqual((await thread()).runningTools ?? [], []);
          assert.equal((await thread()).unread, !readBeforeIdle);
          if (!readBeforeIdle) {
            await browser.waitUntil(async () => (await notifications()).length === 1);
            const [event] = await notifications();
            assert.equal(event.kind, 'status');
            assert.equal(event.status, 'idle');
            assert.equal(event.completionReplyId, reply.id);
            assert.equal(event.item, undefined);
            await row().$('.thread-indicator[aria-label="Unread"]').waitForDisplayed();
            await select(id);
            await browser.waitUntil(async () => !(await thread()).unread);
          }
          assert.equal((await notifications()).length, readBeforeIdle ? 0 : 1);
          const transcript = await items();
          assert.deepEqual(
            transcript.filter((item) => item.kind === 'assistant').map((item) => item.id),
            [reply.id],
          );
          assert.equal(
            transcript.some((item) => item.kind === 'error'),
            false,
          );
          assert.equal(
            transcript.some((item) => item.kind === 'tool' && item.tool?.name === 'notify_user'),
            false,
          );
        } finally {
          await invoke('act', { action: { action: 'stop', id } });
          await browser.execute(() => window.__replyAttentionUnlisten?.());
        }
      },
    );
  }

  for (const laterFinal of [false, true]) {
    it(
      laterFinal
        ? 'alerts for a new final reply after an earlier explicit milestone'
        : 'notifies with an older tool running and stays read after silent cleanup',
      async () => {
        const id = randomUUID();
        const observer = randomUUID();
        for (const [threadId, title] of [
          [id, 'Reply attention fixture'],
          [observer, 'Reply observer'],
        ]) {
          await invoke('workflow', {
            threadId,
            operation: 'create',
            input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
          });
        }
        const thread = async () =>
          (await invoke('snapshot')).threads.find((thread) => thread.id === id);
        const row = () => $(`[data-thread="${id}"]`);
        const items = () => readTranscript(invoke, id);
        await select(id);
        await listen(id);
        try {
          await $('[aria-label="Message"]').setValue(
            laterFinal ? 'reply attention later final fixture' : 'reply attention fixture',
          );
          await $('[aria-label="Send"]').click();
          await $('button=Allow once').waitForDisplayed();
          await $('button=Allow once').click();
          await waiting('tool');
          await waiting('progress');
          await select(observer);
          await gate('progress', 'POST');
          await waiting('final');
          await browser.waitUntil(async () =>
            (await items()).some(
              (item) =>
                item.kind === 'tool' &&
                item.tool?.name === 'read_thread' &&
                item.state === 'complete',
            ),
          );
          const progress = (await items()).filter((item) => item.kind === 'assistant');
          assert.equal(progress.length, 1);
          assert.equal(progress[0].state, 'complete');
          assert.ok(progress[0].text.trim());
          assert.equal((await thread()).unread, false);
          assert.equal(await row().$('.thread-unread-dot').isExisting(), false);
          assert.equal((await notifications()).length, 0);

          await gate('final', 'POST');
          await waiting('completion');
          await browser.waitUntil(async () =>
            (await items()).some(
              (item) =>
                item.kind === 'assistant' &&
                item.id !== progress[0].id &&
                item.state === 'complete' &&
                item.text.trim(),
            ),
          );
          assert.equal(
            (await thread()).unread,
            false,
            'streamed reply is not a completed response',
          );
          assert.equal(await row().$('.thread-unread-dot').isExisting(), false);
          assert.equal((await notifications()).length, 0);

          await gate('completion', 'POST');
          await waiting('notify');
          await browser.waitUntil(
            async () =>
              (await items()).filter(
                (item) =>
                  item.kind === 'tool' &&
                  item.tool?.name === 'read_thread' &&
                  item.state === 'complete',
              ).length === 2 && (await thread()).runningTools.length === 1,
          );
          assert.equal((await thread()).unread, false, 'completed final_answer stays quiet');
          assert.equal(await row().$('.thread-unread-dot').isExisting(), false);
          assert.equal((await notifications()).length, 0);
          assert.equal((await thread()).status, 'running');
          const runningTools = (await thread()).runningTools;
          assert.equal(runningTools.length, 1);
          assert.equal(await gate('tool'), true);

          await gate('notify', 'POST');
          await waiting('notified');
          await browser.waitUntil(async () => (await thread()).unread);
          await row().$('.thread-unread-dot').waitForExist();
          await browser.waitUntil(async () => (await notifications()).length === 1);
          const notification = await publishedNotification(id);
          assert.equal((await thread()).status, 'running');
          assert.equal((await thread()).activeTurn, true);
          assert.deepEqual((await thread()).runningTools, runningTools);
          assert.equal(await gate('tool'), true);
          await gate('notified', 'POST');
          await browser.waitUntil(async () => (await thread()).waitingOnTools);

          await select(id);
          await browser.waitUntil(async () => !(await thread()).unread);
          await row().$('.thread-unread-dot').waitForExist({ reverse: true });
          await $(`[data-item-id="${notification.id}"]`).waitForDisplayed();
          assert.equal(
            await browser.execute(
              (text) =>
                [...document.querySelectorAll('.message.assistant')].filter((item) =>
                  item.textContent.includes(text),
                ).length,
              notification.text,
            ),
            1,
          );
          assert.equal((await thread()).status, 'running');
          await select(observer);
          await gate('tool', 'POST');
          await waiting('late');
          assert.equal((await thread()).unread, false);
          await gate('late', 'POST');
          await completedRequest();
          assert.equal((await thread()).status, 'idle');
          await row()
            .$(`.thread-indicator[aria-label="${laterFinal ? 'Unread' : 'Idle'}"]`)
            .waitForDisplayed();
          assert.equal((await thread()).unread, laterFinal);
          assert.deepEqual((await thread()).runningTools ?? [], []);
          assert.equal((await publishedNotification(id)).id, notification.id);
          const replies = (await items()).filter((item) => item.kind === 'assistant');
          assert.equal(replies.length, laterFinal ? 4 : 3);
          if (laterFinal) {
            await browser.waitUntil(async () => (await notifications()).length === 2);
            const completion = (await notifications()).find((event) => event.kind === 'status');
            assert.equal(completion.status, 'idle');
            assert.equal(completion.completionReplyId, replies.at(-1).id);
            assert.notEqual(completion.completionReplyId, notification.id);
            assert.equal(completion.item, undefined);
          }
          assert.equal((await notifications()).length, laterFinal ? 2 : 1);
          assert.equal(
            (await items()).some((item) => item.kind === 'error'),
            false,
          );
        } finally {
          await invoke('act', { action: { action: 'stop', id } });
          await browser.execute(() => window.__replyAttentionUnlisten?.());
        }
      },
    );
  }

  for (const sameResponseFinal of [false, true]) {
    it(
      sameResponseFinal
        ? 'does not re-alert for a final reply in the same response as notify_user'
        : 'ends silently after notify_user without a duplicate final response',
      async () => {
        const id = randomUUID();
        const observer = randomUUID();
        for (const [threadId, title] of [
          [id, 'Notification only fixture'],
          [observer, 'Notification observer'],
        ]) {
          await invoke('workflow', {
            threadId,
            operation: 'create',
            input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
          });
        }
        const thread = async () =>
          (await invoke('snapshot')).threads.find((thread) => thread.id === id);
        await select(id);
        await listen(id);
        try {
          await $('[aria-label="Message"]').setValue(
            sameResponseFinal ? 'notification and final fixture' : 'notification only fixture',
          );
          await $('[aria-label="Send"]').click();
          await waiting('only-notify');
          await select(observer);
          assert.equal((await thread()).unread, false);
          assert.equal((await notifications()).length, 0);
          await gate('only-notify', 'POST');
          await waiting('only-completion');
          await browser.waitUntil(async () => (await thread()).unread);
          await browser.waitUntil(async () => (await notifications()).length === 1);
          const notification = await publishedNotification(id);
          assert.equal((await thread()).status, 'running');
          if (!sameResponseFinal) {
            await select(id);
            await browser.waitUntil(async () => !(await thread()).unread);
            await select(observer);
          }
          await gate('only-completion', 'POST');
          await completedRequest();
          assert.equal((await thread()).status, 'idle');
          assert.equal((await thread()).unread, sameResponseFinal);
          assert.equal((await publishedNotification(id)).id, notification.id);
          const items = await readTranscript(invoke, id);
          assert.equal(
            items.filter((item) => item.kind === 'assistant').length,
            sameResponseFinal ? 2 : 1,
          );
          assert.equal((await notifications()).length, 1);
          assert.equal(
            items.some((item) => item.kind === 'error'),
            false,
          );
        } finally {
          await invoke('act', { action: { action: 'stop', id } });
          await browser.execute(() => window.__replyAttentionUnlisten?.());
        }
      },
    );
  }
});
