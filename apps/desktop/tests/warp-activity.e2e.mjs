import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { hostRows } from './host-rows.mjs';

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
  assert.equal(response.error, undefined);
  return response.value;
}

/**
 * Waits for each sidebar status transition on `ids` to finish. WebKitGTK keeps
 * a finished transition in getAnimations(), so the wait is on each one's
 * `finished` promise, and an endless animation fails at once.
 */
async function settleSidebarStatus(ids) {
  const running = await browser.executeAsync((ids, done) => {
    const animations = ids.flatMap((id) =>
      [
        ...document.querySelectorAll(
          `.thread-row[data-thread="${id}"] .thread-indicator, .thread-row[data-thread="${id}"] .thread-label strong`,
        ),
      ].flatMap((element) => element.getAnimations()),
    );
    const endless = animations.filter(
      (animation) => animation.effect?.getTiming().iterations === Infinity,
    );
    if (endless.length) return done(endless.map((animation) => animation.constructor.name));
    void Promise.all(animations.map((animation) => animation.finished)).then(
      () => done([]),
      () => done([]),
    );
  }, ids);
  assert.deepEqual(running, [], `sidebar status keeps animating: ${JSON.stringify(running)}`);
}

describe('Warp activity', () => {
  it('counts nested work through collapse, search, and live status changes', async () => {
    const ids = Array.from({ length: 5 }, () => randomUUID());
    for (const [index, title] of [
      'Coordinator',
      'Review',
      'Implementation',
      'Tests',
      'Decision',
    ].entries()) {
      await invoke('workflow', {
        threadId: ids[index],
        operation: 'create',
        input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
    }
    await invoke('act', {
      action: { action: 'create_warp', name: 'Release cleanup', threads: ids },
    });
    const snapshot = await invoke('snapshot');
    const threads = ids.map((id) => snapshot.threads.find((thread) => thread.id === id));
    const warp = threads[0].warp;
    const group = () => $(`.warp[data-warp="${warp}"]`);
    // The host's own rows for the new warp land first, so none of them
    // replaces an injected status below.
    await browser.waitUntil(async () => (await group().$$('[data-thread]').length) === ids.length, {
      timeoutMsg: 'the new warp never drew every thread',
    });
    const update = (index, patch) =>
      invoke(
        'plugin:event|emit',
        hostRows({
          kind: 'thread',
          threadId: ids[index],
          thread: { ...threads[index], ...patch },
        }),
      );
    const activity = async (text) =>
      browser.waitUntil(
        async () => (await group().$('.warp-activity').getAttribute('aria-label')) === text,
        {
          timeoutMsg: `Warp did not show ${text}`,
        },
      );
    try {
      await update(0, { status: 'delegating' });
      await update(1, { status: 'running', unread: true });
      await update(2, { status: 'running', parent: ids[0], delegation: 'working' });
      await update(3, { status: 'running', parent: ids[2], delegation: 'working' });
      await update(4, { status: 'waiting', parent: ids[0], delegation: 'working' });
      await activity('1 needs you · 3 working');
      const unreadGeometry = await browser.execute((id) => {
        const indicator = document.querySelector(`[data-thread="${id}"] .thread-indicator`);
        const dot = indicator.querySelector('.thread-unread-dot');
        const arc = indicator.querySelector('.thread-spinner-arc circle');
        return {
          centered:
            dot.cx.baseVal.value === arc.cx.baseVal.value &&
            dot.cy.baseVal.value === arc.cy.baseVal.value,
          radius: dot.r.baseVal.value,
          gap:
            arc.r.baseVal.value -
            Number.parseFloat(window.getComputedStyle(arc).strokeWidth) / 2 -
            dot.r.baseVal.value,
          stroke: window.getComputedStyle(dot).stroke,
          distinct: window.getComputedStyle(dot).fill !== window.getComputedStyle(arc).stroke,
        };
      }, ids[1]);
      assert.equal(unreadGeometry.centered, true);
      assert.ok(unreadGeometry.radius > 2.5);
      assert.ok(unreadGeometry.gap >= 1);
      assert.equal(unreadGeometry.stroke, 'none');
      assert.equal(unreadGeometry.distinct, true);
      await settleSidebarStatus([ids[0], ids[1]]);
      const statusMotion = await browser.execute((ids) => {
        const moving = (element) =>
          element.getAnimations().filter((animation) => animation.playState !== 'finished').length;
        const row = document.querySelector(`[data-thread="${ids[1]}"]`);
        const status = row.querySelector('.thread-indicator');
        const warp = document.querySelector('.warp-activity');
        return {
          label: status.getAttribute('aria-label'),
          statusAnimations: moving(status),
          warpAnimations: moving(warp),
          titleAnimations: moving(row.querySelector('strong')),
          waitingAnimations: moving(
            document.querySelector(`[data-thread="${ids[0]}"] .thread-indicator`),
          ),
        };
      }, ids);
      assert.deepEqual(statusMotion, {
        label: 'Working · Unread',
        statusAnimations: 0,
        warpAnimations: 0,
        titleAnimations: 0,
        waitingAnimations: 0,
      });
      assert.equal(
        await group().$('.warp-activity').getAttribute('aria-label'),
        '1 needs you · 3 working',
      );
      assert.equal(await group().$('.warp-summary [role="img"]').isExisting(), false);
      assert.equal(await group().$('.warp-header .count').isExisting(), false);
      await group().$('.warp-toggle').click();
      await browser.waitUntil(
        async () => (await group().getAttribute('data-collapsed')) === 'true',
      );
      assert.equal(await group().$('.thread-row').isDisplayed(), false);
      assert.equal(await group().$('.warp-activity').isDisplayed(), true);
      const layout = await browser.execute((warp) => {
        const header = document.querySelector(`[data-warp="${warp}"] .warp-header`);
        const name = header.querySelector('.warp-name').getBoundingClientRect();
        const summary = header.querySelector('.warp-summary').getBoundingClientRect();
        return {
          overlaps: name.right > summary.left,
          overflow: header.scrollWidth > header.clientWidth,
          spinner: !!header.querySelector('.thread-indicator'),
          animated: header
            .querySelector('.warp-activity')
            .getAnimations({ subtree: true })
            .some((animation) => animation.playState !== 'finished'),
        };
      }, warp);
      assert.deepEqual(layout, {
        overlaps: false,
        overflow: false,
        spinner: false,
        animated: false,
      });
      await browser.saveScreenshot('test-results/warp-activity-collapsed.png');
      await $('[aria-label="Search threads"]').setValue('Coordinator');
      await $(`[data-match-thread="${ids[0]}"]`).waitForDisplayed();
      // Search hides the sidebar without unmounting the collapsed warp.
      assert.equal(await group().isExisting(), true);
      assert.equal(await group().isDisplayed(), false);
      await $('[aria-label="Search threads"]').setValue('');
      await group().$('.warp-activity').waitForDisplayed();
      await activity('1 needs you · 3 working');
      assert.equal(await group().getAttribute('data-collapsed'), 'true');
      assert.equal(await group().$('.thread-row').isDisplayed(), false);
      await update(3, { status: 'idle', parent: ids[2], delegation: 'result_ready' });
      await activity('1 needs you · 2 working');
      await group().$('.warp-toggle').click();
      await activity('1 needs you · 2 working');
      await update(1, { status: 'idle' });
      await update(2, { status: 'delegating', parent: ids[0], delegation: 'working' });
      await activity('1 needs you');
      await update(0, { status: 'idle' });
      await update(2, { status: 'idle', parent: ids[0], delegation: 'result_ready' });
      await activity('1 needs you');
      await settleSidebarStatus([ids[1]]);
      assert.equal(
        await browser.execute(
          (id) =>
            document
              .querySelector(`[data-thread="${id}"] .thread-indicator`)
              .getAnimations()
              .filter((animation) => animation.playState !== 'finished').length,
          ids[1],
        ),
        0,
      );
      assert.equal(await group().$('.warp-activity').getAttribute('aria-label'), '1 needs you');
      assert.equal(await group().$('.warp-summary [role="img"]').isExisting(), false);
      await update(4, { status: 'idle', parent: ids[0], delegation: 'result_ready' });
      // With nothing working and nothing waiting on the user, the header says nothing.
      await group().$('.warp-activity').waitForExist({ reverse: true });
      assert.equal(await group().$('.warp-header .count').isExisting(), false);
    } finally {
      for (let index = 0; index < threads.length; index++) await update(index, {});
    }
  });

  it('keeps nested failures visible without expanding and clears on recovery', async () => {
    const ids = Array.from({ length: 3 }, () => randomUUID());
    for (const [index, title] of [
      'Attention parent',
      'Attention child',
      'Failed descendant',
    ].entries()) {
      await invoke('workflow', {
        threadId: ids[index],
        operation: 'create',
        input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
    }
    const snapshot = await invoke('snapshot');
    const threads = ids.map((id) => snapshot.threads.find((thread) => thread.id === id));
    const update = (index, patch) =>
      invoke(
        'plugin:event|emit',
        hostRows({
          kind: 'thread',
          threadId: ids[index],
          thread: { ...threads[index], ...patch },
        }),
      );
    const nested = () => $(`[data-thread="${ids[2]}"]`);
    const indicator = (state) => $(`[data-thread="${ids[2]}"] .thread-indicator.${state}`);
    const failed = { parent: ids[1], delegation: 'working', status: 'failed', unread: true };
    try {
      await update(1, { parent: ids[0], delegation: 'working' });
      await update(2, failed);
      await $(`[data-thread="${ids[0]}"] .thread-select`).click();
      await indicator('failed').waitForDisplayed();
      assert.equal(await $('.thread-branch-toggle').isExisting(), false);
      await update(2, { ...failed, status: 'running', unread: false });
      await indicator('running').waitForDisplayed();
      assert.equal(await indicator('failed').isExisting(), false);
      await update(2, failed);
      await indicator('failed').waitForDisplayed();
      await update(2, { ...failed, delegation: 'finished' });
      await nested().waitForExist({ reverse: true });
    } finally {
      for (let index = 0; index < threads.length; index++) await update(index, {});
    }
  });
});
