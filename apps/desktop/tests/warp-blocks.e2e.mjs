import assert from 'node:assert/strict';
import { isDeepStrictEqual } from 'node:util';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { forgetHostRows, hostRows } from './host-rows.mjs';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI__.core.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  if (response.error) throw new Error(response.error);
  return response.value;
}

const act = (action) => invoke('act', { action });
const warp = (threadId, input) => invoke('workflow', { threadId, operation: 'warp', input });
const create = (threadId, title) =>
  invoke('workflow', {
    threadId,
    operation: 'create',
    input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
const threadById = async (id) => (await invoke('snapshot')).threads.find((t) => t.id === id);
const emitThread = (thread) =>
  invoke('plugin:event|emit', hostRows({ kind: 'thread', threadId: thread.id, thread }));

const sidebar = () =>
  browser.execute(() =>
    [...document.querySelectorAll('.thread-list[data-placement="active"] .warp')].map((block) => ({
      warp: block.dataset.warp,
      rows: [...block.querySelectorAll('[data-thread]')].map((row) => row.dataset.thread),
    })),
  );

async function blocksBecome(expected) {
  let blocks;
  await browser
    .waitUntil(async () => isDeepStrictEqual((blocks = await sidebar()), expected))
    .catch(() => {
      throw new Error(
        `warp blocks never became ${JSON.stringify(expected)}; drawn ${JSON.stringify(blocks)}`,
      );
    });
  assert.deepEqual(await assertUniqueBlocks(), expected);
}

async function assertUniqueBlocks() {
  const blocks = await sidebar();
  const seen = new Map();
  for (const block of blocks) seen.set(block.warp, (seen.get(block.warp) ?? 0) + 1);
  assert.deepEqual(
    [...seen.values()],
    [...seen.keys()].map(() => 1),
    `warp blocks drawn more than once: ${JSON.stringify(blocks)}`,
  );
  const rows = blocks.flatMap((block) => block.rows);
  assert.deepEqual(
    [...new Set(rows)].sort(),
    [...rows].sort(),
    `thread rows drawn more than once: ${JSON.stringify(blocks)}`,
  );
  return blocks;
}

// The window draws a batch of rows on the next frame, so the sidebar may trail
// the host by one: wait for each thread to reach its warp, then check that no
// block or row is drawn twice.
async function assertOneBlockPerWarp(ids) {
  const snapshot = await invoke('snapshot');
  const wrong = (blocks) =>
    ids
      .map((id) => snapshot.threads.find((t) => t.id === id))
      .find(
        (thread) =>
          blocks.find((block) => block.rows.includes(thread.id))?.warp !==
          (thread.warp ?? undefined),
      );
  let blocks;
  await browser
    .waitUntil(async () => !wrong((blocks = await sidebar())))
    .catch((error) => {
      if (!blocks) throw error;
      assert.fail(`${wrong(blocks)?.title} drawn in the wrong warp: ${JSON.stringify(blocks)}`);
    });
  await assertUniqueBlocks();
}

const chief = randomUUID();
const janitor = randomUUID();
const worker = randomUUID();
const reviewer = randomUUID();
const ids = [chief, janitor, worker, reviewer];
let inception;
let staff;

describe('Warp blocks in the sidebar', () => {
  it('draws one block per warp while a reorder arrives one thread at a time', async () => {
    await $('.status-bar').waitForExist();
    await create(chief, 'Chief of staff');
    await create(janitor, 'Janitor');
    await create(worker, 'Worker');
    await create(reviewer, 'Reviewer');
    inception = await act({
      action: 'create_warp',
      name: 'River Pilot CoS inception',
      threads: [chief, janitor],
    });
    staff = await act({ action: 'create_warp', name: 'Staff', threads: [worker, reviewer] });
    await browser.waitUntil(async () => (await sidebar()).length === 2);
    const before = await Promise.all(ids.map(threadById));
    assert.deepEqual(
      before.map((thread) => thread.position),
      [0, 1, 2, 3],
    );
    try {
      await emitThread({ ...before[1], position: 4 });
      await blocksBecome([
        { warp: inception.id, rows: [chief, janitor] },
        { warp: staff.id, rows: [worker, reviewer] },
      ]);
      await emitThread({ ...before[1], position: 4, warp: staff.id });
      await blocksBecome([
        { warp: inception.id, rows: [chief] },
        { warp: staff.id, rows: [worker, reviewer, janitor] },
      ]);
      await emitThread({ ...before[1], position: 1, warp: inception.id });
      await assertOneBlockPerWarp(ids);
    } finally {
      await invoke('plugin:event|emit', forgetHostRows);
    }
    await blocksBecome([
      { warp: inception.id, rows: [chief, janitor] },
      { warp: staff.id, rows: [worker, reviewer] },
    ]);
  });

  it('keeps one block per warp through a cross-warp assign and status changes', async () => {
    await warp(chief, { op: 'assign', thread: janitor, warp: staff.id });
    await browser.waitUntil(async () => (await threadById(janitor)).warp === staff.id);
    await browser.waitUntil(async () =>
      (await sidebar()).some((block) => block.rows.includes(janitor) && block.warp === staff.id),
    );
    await assertOneBlockPerWarp(ids);
    const gate = new globalThis.URL(
      `/test/gates/${encodeURIComponent('slow flap fixture')}`,
      process.env.RIVER_PILOT_TEST_MODEL_URL,
    );
    for (let flap = 0; flap < 2; flap++) {
      await act({
        action: 'send',
        id: chief,
        request: randomUUID(),
        prompt: 'slow flap fixture',
        skills: [],
        attachments: [],
        delivery: 'queue',
      });
      await browser.waitUntil(async () => (await threadById(chief)).status === 'running');
      await browser.waitUntil(
        async () =>
          (await (await fetch(gate, { signal: globalThis.AbortSignal.timeout(3000) })).json())
            .waiting,
      );
      await assertOneBlockPerWarp(ids);
      const released = await fetch(gate, {
        method: 'POST',
        signal: globalThis.AbortSignal.timeout(3000),
      });
      assert.equal(released.status, 204);
      await browser.waitUntil(async () => (await threadById(chief)).status === 'idle');
      await assertOneBlockPerWarp(ids);
    }
    assert.deepEqual(await sidebar(), [
      { warp: inception.id, rows: [chief] },
      { warp: staff.id, rows: [worker, reviewer, janitor] },
    ]);
  });

  async function drag(from, selector, edge = false) {
    await $('.sidebar-preview').waitForExist({ reverse: true });
    await browser.execute(
      (from, selector, edge) => {
        const source =
          document.querySelector(`[data-thread="${from}"]`) ??
          document.querySelector(`[data-warp="${from}"] .warp-header`);
        const target = document.querySelector(selector);
        const start = source.getBoundingClientRect();
        const end = target.getBoundingClientRect();
        const startY = start.top + start.height / 2;
        const endY = end.top + (target.matches('.warp-header') && !edge ? end.height / 2 : 4);
        const pointer = (type, y, node) =>
          node.dispatchEvent(
            new PointerEvent(type, {
              bubbles: true,
              button: 0,
              clientX: start.left + 20,
              clientY: y,
              pointerId: 1,
            }),
          );
        pointer('pointerdown', startY, source.querySelector('.thread-select') ?? source);
        for (let step = 1; step <= 6; step++)
          pointer('pointermove', startY + ((endY - startY) * step) / 6, window);
        pointer('pointerup', endY, window);
      },
      from,
      selector,
      edge,
    );
    await $('.sidebar-preview').waitForExist({ reverse: true });
  }

  it('still drags a thread row to a new place in its warp', async () => {
    await drag(janitor, `[data-thread="${worker}"]`);
    await browser.waitUntil(
      async () => (await threadById(janitor)).position < (await threadById(worker)).position,
    );
    await assertOneBlockPerWarp(ids);
    assert.deepEqual(await sidebar(), [
      { warp: inception.id, rows: [chief] },
      { warp: staff.id, rows: [janitor, worker, reviewer] },
    ]);
  });

  it('drops onto a folded warp after the last hidden root without unfolding it', async () => {
    const group = `.warp[data-warp="${inception.id}"]`;
    await $(`${group} .warp-toggle`).click();
    await $(`${group}[data-collapsed="true"]`).waitForExist();
    assert.equal(await $(`${group} .thread-row`).isDisplayed(), false);
    await drag(worker, `${group} .warp-header`);
    await browser.waitUntil(async () => (await threadById(worker)).warp === inception.id);
    await $(`${group} .warp-toggle`).click();
    await blocksBecome([
      { warp: inception.id, rows: [chief, worker] },
      { warp: staff.id, rows: [janitor, reviewer] },
    ]);
  });

  it('drops a thread above the first warp without joining it', async () => {
    await drag(reviewer, `.warp[data-warp="${inception.id}"] .warp-header`, true);
    await browser.waitUntil(async () => {
      const first = await $('.thread-list[data-placement="active"] > :first-child [data-thread]');
      return (await first.getAttribute('data-thread')) === reviewer;
    });
    assert.equal((await threadById(reviewer)).warp, null);
  });

  it('moves empty warps past one another and populated warps and keeps the order on reload', async () => {
    const first = await act({ action: 'create_warp', name: 'First empty', threads: [] });
    const second = await act({ action: 'create_warp', name: 'Second empty', threads: [] });
    await browser.waitUntil(async () => (await sidebar()).length === 4);
    const blocks = await sidebar();
    const [a, b] = blocks.slice(-2);
    assert.deepEqual(new Set([a.warp, b.warp]), new Set([first.id, second.id]));
    await drag(b.warp, `[data-warp="${a.warp}"] .warp-header`, true);
    await blocksBecome([blocks[0], blocks[1], b, a]);
    await drag(a.warp, `[data-warp="${blocks[0].warp}"] .warp-header`, true);
    const expected = [a, blocks[0], blocks[1], b];
    await blocksBecome(expected);
    await browser.refresh();
    await blocksBecome(expected);
    await drag(a.warp, `[data-thread="${reviewer}"]`, true);
    const firstBlock = $('.thread-list[data-placement="active"] > :first-child');
    await browser.waitUntil(async () => (await firstBlock.getAttribute('data-warp')) === a.warp);
    await drag(worker, `[data-warp="${a.warp}"] .warp-header`, true);
    await browser.waitUntil(
      async () =>
        (await $('.thread-list[data-placement="active"] > :first-child [data-thread]').getAttribute(
          'data-thread',
        )) === worker,
    );
    assert.equal((await threadById(worker)).warp, null);
  });
});
