import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { hostRows } from './host-rows.mjs';

// The window with no thread open has a message box too; this is the open thread's.
const message = () => $('.composer:not(.new-thread-bar) [aria-label="Message"]');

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

async function settleFrames(count = 3) {
  await browser.executeAsync((count, done) => {
    let left = count;
    const step = () => {
      if (--left <= 0) done(null);
      else window.requestAnimationFrame(step);
    };
    window.requestAnimationFrame(step);
  }, count);
}

async function snapshot() {
  return browser.execute(() => {
    const viewport = document.querySelector('.messages');
    const input = document.querySelector('.composer:not(.new-thread-bar) [aria-label="Message"]');
    const latest = document.querySelector('[aria-label="Scroll to latest"]');
    return {
      scrollTop: viewport.scrollTop,
      scrollHeight: viewport.scrollHeight,
      clientHeight: viewport.clientHeight,
      gap: viewport.scrollHeight - viewport.clientHeight - viewport.scrollTop,
      latestVisible: latest !== null,
      composerHeight: input.getBoundingClientRect().height,
      composerScrollTop: input.scrollTop,
      composerValue: input.value,
    };
  });
}

async function scrollToBottom() {
  await browser.execute(() => {
    const viewport = document.querySelector('.messages');
    viewport.scrollTop = viewport.scrollHeight;
    viewport.dispatchEvent(new Event('scroll'));
  });
  await browser.waitUntil(async () => {
    const state = await snapshot();
    return state.gap < 2 && !state.latestVisible;
  });
  await settleFrames();
}

describe('Composer scroll stability', () => {
  it('keeps the transcript scroll position steady while editing a multi-line draft', async () => {
    await $('.status-bar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Composer scroll stability', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    await $('.messages[data-history-loaded="true"]').waitForExist();

    const paragraph =
      'A sufficiently long assistant reply so the transcript overflows the viewport by several screens. '.repeat(
        6,
      );
    for (let i = 0; i < 16; i++) {
      await invoke(
        'plugin:event|emit',
        hostRows({
          threadId: id,
          item: {
            id: `reply-${i}`,
            threadId: id,
            kind: 'assistant',
            state: 'complete',
            text: `Reply ${i}\n\n${paragraph}`,
          },
        }),
      );
    }
    await $('[data-item-id="reply-15"]').waitForExist();
    await settleFrames();

    const eightLines = Array.from({ length: 8 }, (_, index) => `Draft line ${index + 1}`).join(
      '\n',
    );
    await message().click();
    await message().setValue(eightLines);
    await browser.execute(() => {
      const input = document.querySelector('.composer:not(.new-thread-bar) [aria-label="Message"]');
      input.focus();
      input.setSelectionRange(input.value.length, input.value.length);
    });
    await settleFrames();
    await scrollToBottom();

    const baseline = await snapshot();
    assert.ok(
      baseline.scrollHeight - baseline.clientHeight > 1000,
      `transcript must overflow: ${JSON.stringify(baseline)}`,
    );
    assert.ok(
      baseline.composerHeight > 150,
      `8-line composer must be multi-line: ${JSON.stringify(baseline)}`,
    );

    await browser.execute(() => {
      const viewport = document.querySelector('.messages');
      window.__composerScrollEvents = [];
      window.__composerScrollListener = () => {
        window.__composerScrollEvents.push({
          scrollTop: viewport.scrollTop,
          clientHeight: viewport.clientHeight,
          scrollHeight: viewport.scrollHeight,
        });
      };
      viewport.addEventListener('scroll', window.__composerScrollListener);
    });
    for (const ch of ['x', 'y', 'z']) {
      await browser.keys(ch);
      await settleFrames(3);
    }
    const sameLineEvents = await browser.execute(() => {
      const viewport = document.querySelector('.messages');
      viewport.removeEventListener('scroll', window.__composerScrollListener);
      return window.__composerScrollEvents;
    });
    const afterSameLine = await snapshot();
    assert.equal(
      sameLineEvents.length,
      0,
      `typing on same line must not trigger transcript scroll events: ${JSON.stringify(sameLineEvents)}`,
    );
    assert.ok(
      Math.abs(afterSameLine.scrollTop - baseline.scrollTop) < 1,
      `typing on same line jumped scrollTop: before=${baseline.scrollTop}, after=${afterSameLine.scrollTop}`,
    );
    assert.ok(
      afterSameLine.gap < 2,
      `must stay pinned at bottom: ${JSON.stringify(afterSameLine)}`,
    );
    assert.equal(
      afterSameLine.latestVisible,
      false,
      `Scroll to latest must stay hidden: ${JSON.stringify(afterSameLine)}`,
    );

    const wrapText = ' wrapping onto line nine '.repeat(6);
    await browser.keys(wrapText);
    await browser.waitUntil(
      async () => {
        const state = await snapshot();
        return state.composerHeight > afterSameLine.composerHeight + 10 && state.gap < 2;
      },
      { timeoutMsg: 'composer growth did not settle pinned at bottom' },
    );
    await settleFrames(4);
    const afterGrow = await snapshot();
    assert.ok(
      afterGrow.composerHeight > afterSameLine.composerHeight + 10,
      `composer must grow when line 8 wraps: ${JSON.stringify({ afterSameLine, afterGrow })}`,
    );
    assert.ok(afterGrow.gap < 2, `must stay pinned after grow: ${JSON.stringify(afterGrow)}`);
    assert.equal(
      afterGrow.latestVisible,
      false,
      `Scroll to latest must stay hidden after grow: ${JSON.stringify(afterGrow)}`,
    );

    await browser.keys(Array.from({ length: wrapText.length }, () => 'Backspace'));
    await browser.waitUntil(
      async () => {
        const state = await snapshot();
        return state.composerHeight <= afterSameLine.composerHeight + 1 && state.gap < 2;
      },
      { timeoutMsg: 'composer shrink did not settle pinned at bottom' },
    );
    await settleFrames(4);
    const afterShrink = await snapshot();
    assert.ok(
      afterShrink.composerHeight <= afterSameLine.composerHeight + 1,
      `composer must shrink back to 8 lines: ${JSON.stringify({ afterSameLine, afterShrink })}`,
    );
    assert.ok(afterShrink.gap < 2, `must stay pinned after shrink: ${JSON.stringify(afterShrink)}`);
    assert.equal(
      afterShrink.latestVisible,
      false,
      `Scroll to latest must stay hidden after shrink: ${JSON.stringify(afterShrink)}`,
    );

    await browser.execute(() => {
      const viewport = document.querySelector('.messages');
      viewport.scrollTop = viewport.scrollHeight - viewport.clientHeight - 80;
      viewport.dispatchEvent(new Event('scroll'));
    });
    await browser.waitUntil(async () => (await snapshot()).latestVisible);
    await settleFrames(3);
    const scrolledUpBefore = await snapshot();
    await browser.execute(() => {
      const input = document.querySelector('.composer:not(.new-thread-bar) [aria-label="Message"]');
      input.focus();
      input.setSelectionRange(input.value.length, input.value.length);
    });
    await browser.keys('!');
    await settleFrames(3);
    const scrolledUpAfter = await snapshot();
    assert.ok(
      Math.abs(scrolledUpAfter.scrollTop - scrolledUpBefore.scrollTop) < 1,
      `typing while scrolled up moved viewport: before=${scrolledUpBefore.scrollTop}, after=${scrolledUpAfter.scrollTop}`,
    );
    assert.equal(
      scrolledUpAfter.latestVisible,
      true,
      `Scroll to latest must stay visible while scrolled up: ${JSON.stringify(scrolledUpAfter)}`,
    );

    const thirtyLines = Array.from({ length: 30 }, (_, index) => `Long line ${index + 1}`).join(
      '\n',
    );
    await message().setValue(thirtyLines);
    await browser.execute(() => {
      const input = document.querySelector('.composer:not(.new-thread-bar) [aria-label="Message"]');
      input.focus();
      input.setSelectionRange(input.value.length, input.value.length);
      input.scrollTop = input.scrollHeight;
    });
    await settleFrames(3);
    await scrollToBottom();
    const cappedBefore = await snapshot();
    assert.ok(
      cappedBefore.composerScrollTop > 0,
      `30-line draft must scroll inside composer: ${JSON.stringify(cappedBefore)}`,
    );
    await browser.keys('q');
    await settleFrames(3);
    const cappedAfter = await snapshot();
    assert.ok(
      cappedAfter.gap < 2 && !cappedAfter.latestVisible,
      `typing in capped composer detached transcript: ${JSON.stringify(cappedAfter)}`,
    );
    assert.ok(
      cappedAfter.composerScrollTop > 0,
      `typing in capped composer reset textarea scrollTop: ${JSON.stringify({ cappedBefore, cappedAfter })}`,
    );
  });
});
