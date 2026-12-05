import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { resizeWindow } from './pane-width.mjs';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI_INTERNALS__.invoke(command, args).then(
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

async function capture(name) {
  await browser.executeAsync((done) =>
    window.requestAnimationFrame(() => window.requestAnimationFrame(done)),
  );
  await browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, `${name}.png`));
}

const geometry = () =>
  browser.execute(() => {
    const timing = document.querySelector('.activity-timing');
    // The height an element takes in the column with its margins; none while it is not shown.
    const outer = (element) =>
      element && element.getClientRects().length > 0
        ? element.getBoundingClientRect().height +
          parseFloat(window.getComputedStyle(element).marginTop) +
          parseFloat(window.getComputedStyle(element).marginBottom)
        : 0;
    return {
      top: timing.getBoundingClientRect().top,
      dock: outer(document.querySelector('.decision-dock')),
      composer: outer(document.querySelector('.composer')),
      same: timing === window.timingNode,
    };
  });

const alignment = () =>
  browser.execute(() => {
    const box = (selector) => document.querySelector(selector).getBoundingClientRect();
    const [pane, row, timing, composer] = [
      '.conversation',
      // The timing shares the message box's foot with the hint; the foot spans the box.
      '.composer-foot',
      '.activity-timing',
      '.composer',
    ].map(box);
    return {
      pane: Math.round(pane.width),
      row: [row.left, row.right],
      timing: [timing.left, timing.right],
      composer: [composer.left, composer.right],
    };
  });

/** Sizes the window so the conversation pane is about `width` wide. */
async function setConversationWidth(width) {
  const { pane } = await alignment();
  const size = await browser.getWindowSize();
  await resizeWindow(size.width + width - pane, size.height);
}

async function send(text) {
  await $('[aria-label="Message"]').setValue(text);
  await $('button[aria-label="Send"]').click();
}

async function idle(id) {
  await browser.waitUntil(
    async () =>
      (await invoke('snapshot')).threads.find((thread) => thread.id === id)?.status === 'idle',
    { timeout: 30_000 },
  );
}

describe('Decision dock and pinned timing', () => {
  it('keeps timing fixed through messages and through a decision opening and folding above the composer', async () => {
    await $('.status-bar').waitForExist();
    await resizeWindow(1200, 900);
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: {
        title: 'Collapsed questions and fixed timing',
        cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
      },
    });
    await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
    await send('Timing baseline');
    await idle(id);
    await $('.activity-timing').waitForDisplayed();
    await browser.execute(() => {
      window.timingNode = document.querySelector('.activity-timing');
      window.timingFrames = [];
      window.timingSampling = true;
      const sample = () => {
        const node = document.querySelector('.activity-timing');
        window.timingFrames.push({
          same: node === window.timingNode,
          top: node?.getBoundingClientRect().top,
        });
        if (window.timingSampling) window.requestAnimationFrame(sample);
      };
      sample();
    });
    const before = await geometry();
    await capture('timing-before-send');
    await send('Timing after another streamed reply');
    await idle(id);
    await capture('timing-after-send');
    const frames = await browser.execute(() => {
      window.timingSampling = false;
      return window.timingFrames;
    });
    assert.ok(frames.length > 2);
    assert.ok(
      frames.every((frame) => frame.same && Math.abs(frame.top - before.top) < 0.5),
      JSON.stringify(frames),
    );
    await send('question scroll fixture');
    await $('.decision-dock .dock-heading').waitForDisplayed();
    assert.equal(await $('.decision-dock .dock-heading').getAttribute('aria-expanded'), 'false');
    assert.equal(await $('.composer').isDisplayed(), true);
    const collapsed = await geometry();
    assert.ok(collapsed.same);
    // The timing sits under the message box, so a bar above the box leaves it where it was.
    assert.ok(collapsed.dock > 0, JSON.stringify({ before, collapsed }));
    assert.ok(Math.abs(before.top - collapsed.top) < 1, JSON.stringify({ before, collapsed }));
    await capture('startup-collapsed');
    await $('.decision-dock .dock-heading').click();
    await $('.decision-dock .question-card form').waitForDisplayed();
    const expanded = await geometry();
    assert.ok(expanded.same);
    assert.ok(expanded.composer > 0);
    assert.ok(expanded.dock > collapsed.dock, JSON.stringify({ collapsed, expanded }));
    await capture('startup-open');
    assert.ok(Math.abs(collapsed.top - expanded.top) < 1, JSON.stringify({ collapsed, expanded }));
    for (const [width, name] of [
      [480, 'timing-aligned-narrow'],
      [1440, 'timing-aligned-wide'],
    ]) {
      await setConversationWidth(width);
      const aligned = await alignment();
      assert.ok(
        Math.abs(aligned.pane - width) <= 2,
        `the conversation pane is ${width} px wide: ${JSON.stringify(aligned)}`,
      );
      assert.ok(
        Math.abs(aligned.row[0] - aligned.composer[0]) < 1 &&
          Math.abs(aligned.row[1] - aligned.composer[1]) < 1 &&
          aligned.timing[0] >= aligned.composer[0] - 0.5 &&
          aligned.timing[1] <= aligned.composer[1] + 0.5,
        `the timing row lies on the composer's horizontal box at a ${width} px pane: ${JSON.stringify(aligned)}`,
      );
      await capture(name);
    }
    await resizeWindow(1200, 900);
    const closed = await geometry();
    assert.ok(closed.same);
    assert.ok(Math.abs(closed.top - collapsed.top) < 1, JSON.stringify({ collapsed, closed }));
  });
});
