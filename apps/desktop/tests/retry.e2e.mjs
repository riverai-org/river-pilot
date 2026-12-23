import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { URL } from 'node:url';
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

async function start(prompt) {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title: prompt, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
  await $(`[data-thread="${id}"] .thread-select`).click();
  await browser.executeAsync((id, done) => {
    window.__retryUnlisten?.();
    window.__retryEvents = [];
    window.__TAURI__.event
      .listen('river-pilot-rows', ({ payload }) => {
        for (const entry of payload.entries) {
          if (entry.thread !== id) continue;
          if (entry.tbl === 'items' && !entry.row)
            window.__retryEvents.push({ discarded: [JSON.parse(entry.key)[1]] });
          const retry = entry.tbl === 'threads' ? entry.row?.body?.retry : undefined;
          if (
            retry &&
            retry.attempt !== window.__retryEvents.findLast((e) => e.retry)?.retry.attempt
          )
            window.__retryEvents.push({ retry, discarded: [] });
        }
      })
      .then((unlisten) => {
        window.__retryUnlisten = unlisten;
        done();
      });
  }, id);
  await $('[aria-label="Message"]').setValue(prompt);
  await $('[aria-label="Send"]').click();
  return id;
}

async function thread(id) {
  return (await invoke('snapshot')).threads.find((thread) => thread.id === id);
}

async function items(id) {
  return readTranscript(invoke, id);
}

const retryEvents = () => browser.execute(() => window.__retryEvents);

async function gateWaiting(url) {
  const response = await fetch(url, { signal: globalThis.AbortSignal.timeout(3000) });
  assert.equal(response.status, 200);
  return (await response.json()).waiting;
}

async function release(url) {
  const response = await fetch(url, {
    method: 'POST',
    signal: globalThis.AbortSignal.timeout(3000),
  });
  assert.equal(response.status, 204);
}

const burstGate = (name) =>
  new URL(`/test/gates/burst-${name}`, process.env.RIVER_PILOT_TEST_MODEL_URL);
const summaries = () =>
  $$('.messages-content .collapsed-updates > summary').map((row) => row.getText());

async function triggerRecovery(scenario) {
  const prompt = `empty reasoning fixture ${scenario}`;
  const followup = `${prompt} follow-up`;
  const id = await start(prompt);
  const gate = burstGate(scenario);
  await browser.waitUntil(() => gateWaiting(gate), { timeoutMsg: 'Burst never reached item 256' });
  // The provider writing frames is not a barrier for the desktop processing them.
  await browser.waitUntil(
    async () => {
      const thoughts = (await items(id)).filter((item) => item.kind === 'reasoning');
      return thoughts.filter((item) => item.state === 'complete').length === 255;
    },
    { timeoutMsg: 'Expected 255 completed thoughts before steering' },
  );
  await $('.collapsed-updates[data-active] > summary .shimmer').waitForDisplayed();
  const active = await summaries();
  assert.equal(active.length, 1);
  assert.match(active[0], /Thinking/);
  assert.doesNotMatch(active[0], /\d+ events?\b/);

  const request = randomUUID();
  await invoke('act', {
    action: { action: 'send', id, request, delivery: 'steer', prompt: followup },
  });
  await browser.waitUntil(
    async () => (await items(id)).some((item) => item.kind === 'user' && item.id === request),
    { timeoutMsg: 'The running turn never accepted the follow-up' },
  );
  await release(gate);
  await browser.waitUntil(async () => !(await gateWaiting(burstGate(`${scenario}-disconnect`))), {
    timeoutMsg: 'The client did not close the stalled stream',
  });
  const checkRequests = async () => {
    const url = new URL(`/test/burst/${scenario}`, process.env.RIVER_PILOT_TEST_MODEL_URL);
    const response = await fetch(url, { signal: globalThis.AbortSignal.timeout(3000) });
    assert.equal(response.status, 200);
    assert.deepEqual(await response.json(), [[prompt], [prompt, followup]]);
  };
  return { id, checkRequests };
}

async function checkReply(id) {
  await $('.messages[data-history-loaded="true"] .message.assistant').waitForDisplayed();
  const transcript = await items(id);
  assert.ok(!transcript.some((item) => item.kind === 'error' || item.state === 'running'));
  assert.equal(transcript.filter((item) => item.kind === 'reasoning').length, 1);
  const replies = transcript.filter((item) => item.kind === 'assistant');
  assert.equal(replies.length, 1);
  assert.ok(replies[0].reply);
  const rendered = await $$('.messages-content .message.assistant').map((row) => row.getText());
  assert.equal(rendered.length, 1);
  assert.match(rendered[0], /Recovered after empty reasoning/);
  // Only the replacement's visible reasoning summary counts.
  const work = await summaries();
  assert.equal(work.length, 1);
  assert.match(work[0], /^1 event\b/);
}

describe('Stream retries', () => {
  it('disconnects a repeating answer without committing a reply or retrying', async () => {
    const id = await start('repeating response fixture');
    await browser.waitUntil(async () => (await thread(id)).status === 'failed');
    const gate = new URL(
      '/test/gates/repeating-disconnect',
      process.env.RIVER_PILOT_TEST_MODEL_URL,
    );
    await browser.waitUntil(async () => !(await gateWaiting(gate)));
    assert.ok(!(await retryEvents()).some((event) => event.retry));
    const transcript = await items(id);
    assert.ok(!transcript.some((item) => item.kind === 'assistant' || item.state === 'running'));
  });

  it('rejects a terminal-only loop before saving, running a tool or continuing', async () => {
    const id = await start('terminal-only loop fixture');
    await browser.waitUntil(async () => (await thread(id)).status === 'failed');
    const transcript = await items(id);
    assert.ok(transcript.some((item) => item.kind === 'error' && /repeating/.test(item.text)));
    assert.ok(!transcript.some((item) => item.kind === 'assistant' || item.kind === 'tool'));
    const url = new URL('/test/burst/terminal', process.env.RIVER_PILOT_TEST_MODEL_URL);
    assert.equal((await (await fetch(url)).json()).length, 1);
  });

  it('recovers once from hidden reasoning with the accepted follow-up and reopens the reply', async () => {
    const { id, checkRequests } = await triggerRecovery('recover');
    await browser.waitUntil(async () => (await thread(id)).status === 'idle');
    await checkReply(id);
    await browser.refresh();
    await $(`[data-thread="${id}"] .thread-indicator.idle`).waitForExist();
    await checkReply(id);
    await checkRequests();
  });

  it('closes the replacement stream on Stop without another call or reply', async () => {
    const { id, checkRequests } = await triggerRecovery('stop');
    const gate = burstGate('stop-replacement');
    await browser.waitUntil(() => gateWaiting(gate), { timeoutMsg: 'No replacement call to stop' });
    await $('button[aria-label="Stop"]').click();
    await browser.waitUntil(async () => (await thread(id)).status === 'idle');
    await browser.waitUntil(async () => !(await gateWaiting(gate)), {
      timeoutMsg: 'Stop left the replacement request open',
    });
    assert.equal((await thread(id)).queuePaused, true);
    assert.ok(
      !(await items(id)).some((item) => item.kind === 'assistant' || item.kind === 'error'),
    );
    await checkRequests();
  });

  it('shows retry progress through reconnect and reload, discards partial output, and runs tools once', async () => {
    const id = await start('retry interrupted stream fixture');
    const gate = new URL('/test/gates/retry-reconnected', process.env.RIVER_PILOT_TEST_MODEL_URL);
    await browser.waitUntil(() => gateWaiting(gate), {
      timeoutMsg: 'Retry reconnect did not reach the provider gate',
    });
    let discarded;
    try {
      await $('.retry-status').waitForDisplayed();
      const retry = (await thread(id)).retry;
      assert.equal(retry.attempt, 2);
      assert.equal(retry.maxAttempts, 4);
      assert.ok(retry.reason);
      assert.ok(Number.isFinite(Date.parse(retry.retryAt)));
      assert.match(await $('.retry-status').getText(), /attempt 2 of 4/);
      assert.ok(await $('.retry-status .shimmer').isExisting());
      discarded = (await retryEvents()).flatMap((event) => event.discarded);
      assert.ok(discarded.length >= 2);
      assert.ok(!(await items(id)).some((item) => discarded.includes(item.id)));
      await browser.waitUntil(async () => !(await $('.retry-status').getText()).includes(' · in '));
      await browser.refresh();
      await $('.retry-status').waitForDisplayed();
      assert.equal((await thread(id)).retry.attempt, 2);
    } finally {
      await release(gate);
    }
    await $('button=Allow once').waitForDisplayed();
    assert.equal((await items(id)).filter((item) => item.kind === 'approval').length, 1);
    await $('button=Allow once').click();
    await browser.waitUntil(async () => (await thread(id)).status === 'idle');
    await $('.retry-status').waitForExist({ reverse: true });
    assert.ok(!(await thread(id)).retry);
    assert.ok(!(await items(id)).some((item) => discarded.includes(item.id)));
    assert.equal(
      await readFile(join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'retry-side-effect'), 'utf8'),
      'x',
    );
    assert.equal(
      (await items(id)).filter((item) => item.kind === 'tool' && item.tool?.name === 'bash').length,
      1,
    );
    assert.ok(
      (await items(id)).some((item) => item.kind === 'assistant' && /Recovered/.test(item.text)),
    );
  });

  it('reports exhaustion after four attempts without a second hidden retry budget', async () => {
    const id = await start('retry exhaustion fixture');
    await browser.waitUntil(async () => (await thread(id)).status === 'failed');
    assert.ok(!(await thread(id)).retry);
    await $('.retry-status').waitForExist({ reverse: true });
    assert.deepEqual(
      (await retryEvents()).flatMap((event) => (event.retry ? [event.retry.attempt] : [])),
      [2, 3, 4],
    );
    const errors = (await items(id)).filter((item) => item.kind === 'error');
    assert.equal(errors.length, 1);
    assert.match(errors[0].text, /4 attempts/);
    assert.match(errors[0].text, /502|unavailable/);
    const error = $('.message.error details');
    await error.waitForExist();
    assert.equal(await error.getAttribute('open'), null);
    assert.equal(await error.$('.error-detail').isExisting(), false);
    await error.$('summary span').click();
    await error.$('.error-detail').waitForDisplayed();
    assert.match(await error.$('.error-detail').getText(), /4 attempts/);
    assert.equal(await $('.message.error > .message-meta .copy-message').isExisting(), true);
  });

  it('cancels a held reconnect on Kill and closes the provider request', async () => {
    const id = await start('retry cancellation fixture');
    const gate = new URL('/test/gates/retry-cancellation', process.env.RIVER_PILOT_TEST_MODEL_URL);
    await browser.waitUntil(() => gateWaiting(gate), {
      timeoutMsg: 'Retry cancellation did not reach the provider gate',
    });
    try {
      await $('.retry-status').waitForDisplayed();
      assert.equal((await thread(id)).retry.attempt, 2);
      await browser.keys(['Meta', '\\']);
      await $('dialog.kill-dialog').$('button=Kill thread').click();
      await browser.waitUntil(async () => (await thread(id)).status === 'killed');
      assert.ok(!(await thread(id)).retry);
      await $('.retry-status').waitForExist({ reverse: true });
      await browser.waitUntil(async () => !(await gateWaiting(gate)), {
        timeoutMsg: 'Stop did not close the held provider request',
      });
      assert.deepEqual(
        (await retryEvents()).flatMap((event) => (event.retry ? [event.retry.attempt] : [])),
        [2],
      );
      assert.equal((await thread(id)).status, 'killed');
      assert.ok(!(await items(id)).some((item) => item.kind === 'error'));
    } finally {
      await invoke('act', { action: { action: 'stop', id } });
    }
  });

  it('dismisses a permanent error without sending a message or deleting the error', async () => {
    const id = await start('retry permanent failure fixture');
    await browser.waitUntil(async () => (await thread(id)).status === 'failed');
    assert.ok(!(await retryEvents()).some((event) => event.retry));
    assert.ok(!(await $('.retry-status').isExisting()));
    const before = await items(id);
    assert.match(before.find((item) => item.kind === 'error').text, /401|credential/);
    const error = $('.message.error details');
    await error.waitForExist();
    assert.equal(await error.getAttribute('open'), null);
    assert.equal(await error.$('.error-detail').isExisting(), false);
    await error.$('summary span').click();
    await error.$('.error-detail').waitForDisplayed();
    assert.match(await error.$('.error-detail').getText(), /401|credential/);
    await error.$('summary span').click();
    await error.$('.error-detail').waitForExist({ reverse: true });
    const dismiss = $('.message.error [aria-label="Dismiss error"]');
    await dismiss.waitForDisplayed();
    await dismiss.click();
    await browser.waitUntil(async () => (await thread(id)).status === 'idle');
    await $(`[data-thread="${id}"] .thread-indicator.idle`).waitForExist();
    await dismiss.waitForExist({ reverse: true });
    assert.deepEqual(await items(id), before);
    assert.equal((await thread(id)).queuePaused, true);
    await browser.refresh();
    await $(`[data-thread="${id}"] .thread-indicator.idle`).waitForExist();
    assert.deepEqual(await items(id), before);
    assert.equal(await $('.message.error [aria-label="Dismiss error"]').isExisting(), false);
    await $('[aria-label="Message"]').setValue('retry permanent failure fixture');
    await $('[aria-label="Send"]').click();
    await browser.waitUntil(async () => (await thread(id)).status === 'failed');
    await $('.message.error [aria-label="Dismiss error"]').waitForDisplayed();
    const buttons = await browser.execute(
      () => document.querySelectorAll('.message.error [aria-label="Dismiss error"]').length,
    );
    assert.equal(buttons, 1);
  });
});
