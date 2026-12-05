import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

async function invoke(command, args = {}) {
  const result = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI__.core.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(result.error, undefined);
  return result.value;
}
const moving = randomUUID();
const other = randomUUID();
let destination;
let replacement;

describe('Vacated warps', () => {
  it('dissolves the old warp when a thread creates a new warp and assigns itself', async () => {
    for (const threadId of [moving, other])
      await invoke('workflow', {
        threadId,
        operation: 'create',
        input: {
          title: threadId === moving ? 'Moving thread' : 'Other thread',
          cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
        },
      });
    const source = await invoke('act', {
      action: { action: 'create_warp', name: 'Original', threads: [moving] },
    });
    const pending = await invoke('workflow', {
      threadId: moving,
      operation: 'warp',
      input: { op: 'create', name: 'Not assigned yet' },
    });
    destination = await invoke('workflow', {
      threadId: moving,
      operation: 'warp',
      input: { op: 'create', name: 'Destination' },
    });
    await $(`[data-warp="${source.id}"]`).waitForDisplayed();
    await $(`[data-warp="${destination.id}"]`).waitForDisplayed();
    await invoke('workflow', {
      threadId: moving,
      operation: 'warp',
      input: { op: 'assign', warp: destination.id },
    });
    await $(`[data-warp="${source.id}"]`).waitForExist({ reverse: true });
    await $(`[data-warp="${destination.id}"] [data-thread="${moving}"]`).waitForDisplayed();
    const snapshot = await invoke('snapshot');
    assert.ok(!snapshot.warps.some((warp) => warp.id === source.id));
    assert.ok(snapshot.warps.some((warp) => warp.id === pending.id));
    assert.ok(snapshot.warps.some((warp) => warp.id === destination.id));
  });

  it('also dissolves the source through the sidebar’s New warp action', async () => {
    replacement = await invoke('act', {
      action: { action: 'create_warp', name: 'Replacement', threads: [moving] },
    });
    await $(`[data-warp="${destination.id}"]`).waitForExist({ reverse: true });
    await $(`[data-warp="${replacement.id}"] [data-thread="${moving}"]`).waitForDisplayed();
  });

  it('dissolves a warp when its last member leaves through Assign warp', async () => {
    await invoke('act', { action: { action: 'assign_warp', id: moving, warp: null } });
    await $(`[data-warp="${replacement.id}"]`).waitForExist({ reverse: true });
    replacement = await invoke('act', {
      action: { action: 'create_warp', name: 'Replacement', threads: [moving] },
    });
    await $(`[data-warp="${replacement.id}"] [data-thread="${moving}"]`).waitForDisplayed();
  });

  it('removes the orphan from the drag preview and persists its dissolution on release', async () => {
    const y = await browser.execute((moving) => {
      const source = document.querySelector(`[data-thread="${moving}"]`);
      const box = source.getBoundingClientRect();
      const y = source.closest('.thread-list').getBoundingClientRect().bottom + 12;
      source.querySelector('.thread-select').dispatchEvent(
        new PointerEvent('pointerdown', {
          bubbles: true,
          pointerId: 1,
          button: 0,
          clientX: box.left + 20,
          clientY: box.top + box.height / 2,
        }),
      );
      window.dispatchEvent(
        new PointerEvent('pointermove', {
          bubbles: true,
          pointerId: 1,
          clientX: box.left + 20,
          clientY: y,
        }),
      );
      return y;
    }, moving);
    await $('.sidebar-preview').waitForExist();
    assert.equal(await $(`.sidebar-preview [data-warp="${replacement.id}"]`).isExisting(), false);
    await browser.execute(
      (clientY) =>
        window.dispatchEvent(
          new PointerEvent('pointerup', { bubbles: true, pointerId: 1, clientY }),
        ),
      y,
    );
    await $('.sidebar-preview').waitForExist({ reverse: true });
    await $(`[data-warp="${replacement.id}"]`).waitForExist({ reverse: true });
    let snapshot = await invoke('snapshot');
    assert.equal(snapshot.threads.find((thread) => thread.id === moving).warp, null);
    assert.ok(!snapshot.warps.some((warp) => warp.id === replacement.id));
    await browser.refresh();
    await $(`[data-thread="${moving}"]`).waitForDisplayed();
    snapshot = await invoke('snapshot');
    assert.ok(!snapshot.warps.some((warp) => warp.id === replacement.id));
  });
});
