import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { seedLongTranscript } from './transcript-fixture.mjs';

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
  assert.equal(response.error, undefined, `invoke ${command}`);
  return response.value;
}

const act = (action) => invoke('act', { action });
const thread = async (id) => (await invoke('snapshot')).threads.find((t) => t.id === id);
const linkControl = (name, value) =>
  writeFileSync(join(process.env.RIVER_PILOT_TEST_LINK_CONTROL, name), value);

/** Waits for `count` animation frames so pending paints settle before measuring. */
async function settleFrames(count = 4) {
  await browser.executeAsync((count, done) => {
    let left = count;
    const step = () => {
      if (--left <= 0) done(null);
      else window.requestAnimationFrame(step);
    };
    window.requestAnimationFrame(step);
  }, count);
}

/**
 * Presses Enter in the composer and samples the last transcript row on every
 * following frame until `window.statusSlotStop()`.
 * `layout` is the distance from that row to the bottom of the transcript, so it
 * changes only when something under the row changes height; `view` is the
 * distance to the bottom of the viewport, so it also moves with scrolling.
 */
async function sendAndSample() {
  await browser.execute(() => {
    const frames = [];
    let running = true;
    const sample = () => {
      if (!running) return;
      const viewport = document.querySelector('.messages');
      const content = document.querySelector('.messages-content');
      const last = [...content.children].findLast((row) =>
        row.matches('[data-item-id], [data-pending-id]'),
      );
      const bottom = last.getBoundingClientRect().bottom;
      // The message box is docked over the transcript, so the visible bottom is the dock's top.
      const dock = document.querySelector('.conversation-dock');
      const floor = dock?.getBoundingClientRect().top ?? viewport.getBoundingClientRect().bottom;
      frames.push({
        t: window.performance.now() - window.statusSlotSent,
        last: last.dataset.pendingId ?? last.dataset.itemId,
        layout: content.getBoundingClientRect().bottom - bottom,
        view: floor - bottom,
        status:
          document.querySelector('.status-slot [data-status-current]')?.dataset.statusCurrent ??
          'none',
      });
      window.requestAnimationFrame(sample);
    };
    const composer = document.querySelector('[aria-label="Message"]');
    window.statusSlotSent = window.performance.now();
    composer.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    composer.blur();
    window.requestAnimationFrame(sample);
    window.statusSlotStop = () => {
      running = false;
      return frames;
    };
  });
}

/** Frame-to-frame changes of at least half a pixel while the same row is last. */
function moves(frames, key) {
  return frames.slice(1).flatMap((after, index) => {
    const before = frames[index];
    const px = Math.round((after[key] - before[key]) * 10) / 10;
    return before.last === after.last && Math.abs(px) >= 0.5
      ? [{ at: Math.round(after.t), px, status: `${before.status}→${after.status}` }]
      : [];
  });
}

describe('Status slot', () => {
  it('keeps the last message still across a send, Working, the reply, and Waiting on', async () => {
    await browser.waitUntil(
      async () => (await invoke('backend', { method: 'attach', params: {} })).state === 'connected',
      { timeout: 30_000 },
    );
    const caller = randomUUID();
    const worker = randomUUID();
    for (const [id, title] of [
      [caller, 'Slot caller'],
      [worker, 'Slot worker'],
    ]) {
      await invoke('workflow', {
        threadId: id,
        operation: 'create',
        input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
    }
    seedLongTranscript(caller);
    await act({ action: 'create_warp', name: 'Slot', threads: [caller, worker] });
    await invoke('workflow', {
      threadId: caller,
      operation: 'warp',
      input: { op: 'send', thread: worker, kind: 'request', text: 'gated fixture slot' },
    });
    await act({
      action: 'send',
      id: caller,
      prompt: 'peer wait caller fixture',
      skills: [],
      attachments: [],
    });
    await browser.waitUntil(async () => (await thread(caller)).status === 'delegating');
    const row = $(`.thread-row[data-thread="${caller}"] .thread-select`);
    await row.waitForEnabled({ timeout: 30_000 });
    await row.click();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    await $('.status-slot [data-status-current="waits"]').waitForExist();
    await $('[aria-label="Message"]').setValue('peer wait caller fixture again');
    // Let the opened thread's initial WebKitGTK software-composited paint settle
    // before pressing Enter; otherwise the compositor stall outlasts the 650 ms
    // fixture round trip and the first sampled rAF fires after the turn finishes.
    await settleFrames(4);

    linkControl('delay-ms', '325');
    try {
      await sendAndSample();
      await browser.waitUntil(
        () =>
          browser.execute(
            () =>
              [...document.querySelectorAll('.messages-content .message.assistant')].filter((row) =>
                row.textContent.includes('Caller turn finished.'),
              ).length === 2 &&
              document.querySelector('.status-slot [data-status-current="waits"]') !== null,
          ),
        { timeout: 30_000, timeoutMsg: 'the reply never settled back to Waiting on' },
      );
      await settleFrames(2);
      await browser.pause(500);
      await settleFrames(2);
    } finally {
      linkControl('delay-ms', '0');
    }
    const frames = await browser.execute(() => window.statusSlotStop());
    const statuses = frames
      .filter((frame, index) => index === 0 || frame.status !== frames[index - 1].status)
      .map((frame) => `${Math.round(frame.t)}ms ${frame.status}`);
    const layout = moves(frames, 'layout');
    process.stdout.write(
      `Status slot over ${frames.length} frames at 650 ms round trip: ${statuses.join(', ')}\n` +
        `Status slot layout shifts: ${JSON.stringify(layout)}\n` +
        `Status slot viewport moves: ${JSON.stringify(moves(frames, 'view'))}\n`,
    );
    assert.equal(frames[0].status, 'working', 'Working shows in the first frame after Enter');
    assert.deepEqual(layout, [], 'the last message moved within the transcript');
    assert.ok(
      Math.abs(frames.at(-1).view - frames[0].view) < 1,
      `the transcript did not settle at the bottom: ${frames[0].view} → ${frames.at(-1).view}`,
    );
  });
});
