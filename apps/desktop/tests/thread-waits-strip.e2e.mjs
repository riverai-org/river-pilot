import assert from 'node:assert/strict';
import { isDeepStrictEqual } from 'node:util';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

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
  await browser.waitUntil(() => gateWaiting(name));
  const released = await fetch(gateUrl(name), {
    method: 'POST',
    signal: globalThis.AbortSignal.timeout(3000),
  });
  assert.equal(released.status, 204);
}

const chips = () =>
  browser.execute(() =>
    [...document.querySelectorAll('.thread-waits .thread-wait-chip')].map((chip) => ({
      thread: chip.dataset.thread,
      state: chip.dataset.state,
      text: chip.textContent,
      attention: chip.querySelector('.thread-branch-attention') !== null,
    })),
  );

const requestRows = () =>
  browser.execute(() =>
    [...document.querySelectorAll('.thread-waits .thread-wait')].map(
      (row) => row.dataset.requestId,
    ),
  );

describe('Waiting-on strip', () => {
  it('shows one chip per thread with counts, expands to requests, flags questions, and drops finished threads', async () => {
    await $('.status-bar').waitForExist();
    const caller = randomUUID();
    const a = randomUUID();
    const b = randomUUID();
    const titleA = 'Worker A: implement the feature and complete every validation before reporting';
    const titleB = 'Worker B: review the feature and investigate regressions before reporting';
    for (const [id, title] of [
      [caller, 'Chief'],
      [a, titleA],
      [b, titleB],
    ]) {
      await invoke('workflow', {
        threadId: id,
        operation: 'create',
        input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
    }
    await act({ action: 'create_warp', name: 'Strip', threads: [caller, a, b] });
    const send = (thread, text) => warp(caller, { op: 'send', thread, kind: 'request', text });
    const a1 = await send(a, 'gated fixture a1');
    const b1 = await send(b, 'gated fixture b1');
    await browser.waitUntil(() => gateWaiting('a1'));
    await browser.waitUntil(() => gateWaiting('b1'));
    const a2 = await send(a, 'steered request a2');
    const a3 = await send(a, 'gated fixture a3');
    await browser.waitUntil(async () => {
      const { outstandingRequests } = await invoke('snapshot');
      return [a2, a3].every(
        (sent) =>
          outstandingRequests.find((request) => request.id === sent.requestId)?.state === 'active',
      );
    });
    await act({
      action: 'send',
      id: caller,
      prompt: 'peer wait caller fixture',
      skills: [],
      attachments: [],
    });
    await $(`.thread-row[data-thread="${caller}"] .thread-select`).click();
    await $('.thread-waits').waitForExist();
    const active = [
      { thread: a, state: 'active', text: `${titleA}×3`, attention: false },
      { thread: b, state: 'active', text: titleB, attention: false },
    ];
    let listed;
    await browser
      .waitUntil(async () => isDeepStrictEqual((listed = await chips()), active))
      .catch(() => {
        throw new Error(
          `the waiting-on strip never showed A's three requests and B's one: ${JSON.stringify(listed)}`,
        );
      });
    assert.deepEqual(await chips(), active);
    for (const maxWidth of ['240px', '280px', '']) {
      const strip = await browser.execute((maxWidth) => {
        const strip = document.querySelector('.thread-waits');
        strip.style.maxWidth = maxWidth;
        return {
          open: strip.open,
          height: strip.getBoundingClientRect().height,
          width: strip.getBoundingClientRect().width,
          clientWidth: strip.clientWidth,
          scrollWidth: strip.scrollWidth,
          layout: [...strip.querySelectorAll('.thread-wait-chip')].map((chip) => {
            const label = chip.querySelector('span');
            const rect = chip.getBoundingClientRect();
            const style = window.getComputedStyle(chip);
            return {
              top: rect.top,
              width: rect.width,
              maxWidth: Number.parseFloat(style.maxWidth),
              truncated: label.scrollWidth > label.clientWidth,
              ellipsis: window.getComputedStyle(label).textOverflow,
            };
          }),
        };
      }, maxWidth);
      assert.equal(strip.open, false);
      assert.ok(strip.height < 60, JSON.stringify(strip));
      assert.ok(strip.scrollWidth <= strip.clientWidth + 1, JSON.stringify(strip));
      assert.equal(strip.layout[0].top, strip.layout[1].top, 'long-title chips share a row');
      for (const chip of strip.layout) {
        assert.ok(chip.width <= chip.maxWidth + 1, JSON.stringify(chip));
        assert.ok(chip.truncated);
        assert.equal(chip.ellipsis, 'ellipsis');
      }
    }
    assert.deepEqual(await requestRows(), []);
    await browser.execute(
      (chip) => chip.dispatchEvent(new MouseEvent('mouseover', { bubbles: true })),
      await $(`.thread-wait-chip[data-thread="${a}"]`),
    );
    await browser.waitUntil(() =>
      browser.execute(() => document.querySelector('.thread-tooltip:popover-open') !== null),
    );
    const tooltip = await browser.execute(() => {
      const tooltip = document.querySelector('.thread-tooltip:popover-open');
      return { title: tooltip.querySelector('strong').textContent, text: tooltip.textContent };
    });
    assert.equal(tooltip.title, titleA);
    assert.ok(tooltip.text.includes(a1.requestId));
    await $('.thread-waits > summary').click();
    await browser.waitUntil(async () => (await requestRows()).length === 4);
    assert.deepEqual(await requestRows(), [a1.requestId, a2.requestId, a3.requestId, b1.requestId]);
    await browser.refresh();
    await $('.thread-waits[open]').waitForExist();
    assert.deepEqual((await requestRows()).length, 4);
    await $(`.thread-wait-chip[data-thread="${b}"]`).click();
    await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === titleB);
    await $(`.thread-row[data-thread="${caller}"] .thread-select`).click();
    await $('.thread-waits').waitForExist();

    await release('b1');
    await release('b1');
    await browser.waitUntil(async () => (await chips()).length === 1);
    assert.equal((await chips())[0].thread, a);
    await browser.waitUntil(async () => (await requestRows()).length === 3);

    await release('a1');
    await release('a3');
    await browser.waitUntil(async () => (await chips()).length === 0);

    await send(a, 'question fixture');
    await act({
      action: 'send',
      id: caller,
      prompt: 'peer wait caller fixture',
      skills: [],
      attachments: [],
    });
    await $('.thread-waits').waitForExist();
    const question = [{ thread: a, state: 'question', text: `${titleA}!`, attention: true }];
    let shown;
    await browser
      .waitUntil(async () => isDeepStrictEqual((shown = await chips()), question))
      .catch(() => {
        throw new Error(
          `the waiting-on strip never showed one question chip: ${JSON.stringify(shown)}`,
        );
      });
    assert.deepEqual(await chips(), question);
    const snapshot = await invoke('snapshot');
    assert.notEqual(snapshot.threads.find((thread) => thread.id === a).status, 'running');
    assert.equal(snapshot.threads.find((thread) => thread.id === caller).status, 'delegating');
  });
});
