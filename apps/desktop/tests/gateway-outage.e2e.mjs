import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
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

const thread = async (id) => (await invoke('snapshot')).threads.find((t) => t.id === id);

describe('Model gateway outage', () => {
  it('keeps the turn running through a short outage with one live retry line, then completes', async () => {
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Gateway outage', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    await browser.executeAsync((id, done) => {
      window.__retryEvents = [];
      window.__TAURI__.event
        .listen('river-pilot-rows', ({ payload }) => {
          for (const entry of payload.entries)
            if (entry.tbl === 'threads' && entry.key === id && entry.row?.body?.retry)
              window.__retryEvents.push({ retry: entry.row.body.retry });
        })
        .then(() => done());
    }, id);
    const outage = new URL('/test/outage?seconds=4', process.env.RIVER_PILOT_TEST_MODEL_URL);
    const response = await fetch(outage, {
      method: 'POST',
      signal: globalThis.AbortSignal.timeout(3000),
    });
    assert.equal(response.status, 204);
    await $('[aria-label="Message"]').setValue('gateway outage fixture');
    await $('[aria-label="Send"]').click();
    await $('.retry-status').waitForDisplayed();
    assert.match(
      await $('.retry-status').getText(),
      /Model service unavailable since \d\d:\d\d:\d\d · retrying/,
    );
    assert.match(await $('.retry-status').getText(), /Stop to cancel or switch models/);
    assert.doesNotMatch(await $('.retry-status').getText(), / of \d/);
    const retry = (await thread(id)).retry;
    assert.ok(retry.unreachableSince);
    assert.equal(retry.maxAttempts, 0);
    assert.equal((await thread(id)).status, 'running');
    await browser.waitUntil(
      async () =>
        (await browser.execute(() => window.__retryEvents)).some((e) => e.retry?.attempt >= 3),
      { timeout: 15_000, timeoutMsg: 'The retry line did not advance past attempt 2' },
    );
    assert.equal(await browser.execute(() => document.querySelectorAll('.retry-status').length), 1);
    await browser.waitUntil(async () => (await thread(id)).status === 'idle', { timeout: 60_000 });
    await $('.retry-status').waitForExist({ reverse: true });
    const items = await readTranscript(invoke, id);
    assert.ok(!items.some((item) => item.kind === 'error'), JSON.stringify(items));
    assert.ok(
      items.some((item) => item.kind === 'assistant' && item.text.includes('Agent completed')),
    );
    const attempts = (await browser.execute(() => window.__retryEvents)).flatMap((event) =>
      event.retry ? [event.retry] : [],
    );
    assert.ok(attempts.length >= 2);
    assert.ok(attempts.every((retry) => retry.unreachableSince === attempts[0].unreachableSince));
  });

  it('retries a turn whose retry window ran out, at once, from its error', async () => {
    // A window of about a second, so the turn fails while the outage goes on.
    await invoke('act', {
      action: { action: 'set_config', patch: { harness: { connectRetryMinutes: 0.02 } } },
    });
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Retry after an outage', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    const model = process.env.RIVER_PILOT_TEST_MODEL_URL;
    await fetch(new URL('/test/outage?seconds=8', model), {
      method: 'POST',
      signal: globalThis.AbortSignal.timeout(3000),
    });
    await $('[aria-label="Message"]').setValue('gateway outage fixture');
    await $('[aria-label="Send"]').click();
    const retry = $('.message.error .retry-turn');
    await retry.waitForDisplayed({ timeout: 20_000 });
    assert.equal((await thread(id)).failedOn.kind, 'gateway');
    await browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, 'retry-turn.png'));
    await browser.waitUntil(
      () =>
        fetch(new URL('/test/next-message', model)).then(
          () => true,
          () => false,
        ),
      { timeout: 20_000, timeoutMsg: 'The model gateway did not come back' },
    );
    // River Pilot's own probe first asks a minute after the failure.
    await retry.click();
    await browser.waitUntil(async () => (await thread(id)).status === 'idle', { timeout: 30_000 });
    await retry.waitForExist({ reverse: true });
    assert.ok(
      (await readTranscript(invoke, id)).some(
        (item) => item.kind === 'assistant' && item.text.includes('Agent completed'),
      ),
    );
  });
});
