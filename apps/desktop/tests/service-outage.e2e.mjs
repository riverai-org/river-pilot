import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { URL } from 'node:url';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { readTranscript } from './transcript.mjs';

// The scenario runs the daemon's retry clock 300 times faster
// (`RIVER_PILOT_TEST_CLOCK_SCALE`), so each real second is five minutes.
const SCALE = 300;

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
const model = (path) => new URL(path, process.env.RIVER_PILOT_TEST_MODEL_URL);
const tries = async () => (await fetch(model('/test/unavailable'))).json();

async function down(minutes) {
  const seconds = (minutes * 60) / SCALE;
  const response = await fetch(model(`/test/unavailable?seconds=${seconds}&status=503`), {
    method: 'POST',
    signal: globalThis.AbortSignal.timeout(3000),
  });
  assert.equal(response.status, 204);
}

async function start(title) {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
  await $(`[data-thread="${id}"] .thread-select`).click();
  return id;
}

describe('Model service outage', () => {
  it('rides out a twenty-minute outage, saying so, and finishes the turn', async () => {
    const id = await start('Service outage');
    const before = (await tries()).length;
    const began = Date.now();
    await down(20);
    await $('[aria-label="Message"]').setValue('service outage fixture');
    await $('[aria-label="Send"]').click();
    const status = $('.retry-status');
    await status.waitForDisplayed();
    assert.match(await status.getText(), /Model service unavailable since \d\d:\d\d:\d\d/);
    assert.match(await status.getText(), /Stop to cancel or switch models/);
    assert.equal((await thread(id)).status, 'running');
    await browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, 'service-outage.png'));
    await browser.waitUntil(async () => (await thread(id)).status === 'idle', {
      timeout: 60_000,
      timeoutMsg: 'The turn did not finish once the service came back',
    });
    await status.waitForExist({ reverse: true });
    const items = await readTranscript(invoke, id);
    assert.ok(!items.some((item) => item.kind === 'error'), JSON.stringify(items));
    assert.ok(
      items.some((item) => item.kind === 'assistant' && item.text.includes('Agent completed')),
    );
    const log = (await tries()).slice(before);
    const refused = log.filter((entry) => entry.status === 503);
    const answered = log.filter((entry) => entry.status === 200);
    assert.ok(refused.length >= 10, JSON.stringify(log));
    // Twenty minutes on the retry clock from the outage to the answer.
    assert.ok((answered[0].at - began) * SCALE >= 20 * 60 * 1000, JSON.stringify(log));
    // The first try is no retry; every retry says it is one, and none says
    // it is the last.
    assert.equal(log[0].retry, null, JSON.stringify(log));
    assert.ok(
      log.slice(1).every((entry) => entry.retry === 'outage'),
      JSON.stringify(log),
    );
    // Retries spread out instead of hammering: on average well over a second
    // of the retry clock apart.
    const span = (refused.at(-1).at - refused[0].at) * SCALE;
    assert.ok(span / refused.length > 5_000, JSON.stringify(log));
  });

  it('ends the wait at once on Stop', async () => {
    const id = await start('Stop during an outage');
    await down(60);
    await $('[aria-label="Message"]').setValue('service outage fixture');
    await $('[aria-label="Send"]').click();
    await $('.retry-status').waitForDisplayed();
    const stopped = Date.now();
    await $('button[aria-label="Stop"]').click();
    await browser.waitUntil(async () => (await thread(id)).status !== 'running', {
      timeout: 5_000,
      timeoutMsg: 'Stop did not end the wait',
    });
    assert.ok(Date.now() - stopped < 5_000);
    await $('.retry-status').waitForExist({ reverse: true });
    const after = (await tries()).length;
    await browser.pause(1_000);
    assert.equal((await tries()).length, after, 'A stopped thread kept retrying');
  });
});
