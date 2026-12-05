import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { hostRows } from './host-rows.mjs';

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

async function sampleFrames(distance, updates) {
  return browser.executeAsync(
    (distance, updates, done) => {
      const viewport = document.querySelector('.messages');
      const content = document.querySelector('.messages-content');
      const floor = document.querySelector('.messages-floor');
      viewport.scrollTop = viewport.scrollHeight - viewport.clientHeight - distance;
      viewport.dispatchEvent(new Event('scroll'));
      const samples = [];
      const sample = async () => {
        samples.push({
          scroll: viewport.scrollTop,
          contentTop: content.getBoundingClientRect().top,
          contentHeight: content.getBoundingClientRect().height,
          floor: floor.style.minHeight,
          client: viewport.clientHeight,
          scrollHeight: viewport.scrollHeight,
          last: content.lastElementChild.getBoundingClientRect().top,
        });
        if (samples.length % 3 === 0 && updates.length) {
          const update = updates.shift();
          await window.__TAURI__.event.emit(update.event, update.payload);
        }
        if (samples.length < 60) window.requestAnimationFrame(sample);
        else done(samples);
      };
      sample();
    },
    distance,
    updates,
  );
}

describe('Transcript scroll stability', () => {
  it('holds long table replies still at native page zoom', async () => {
    await $('.status-bar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Scroll stability fixture', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    const table = [
      '| Topic | Finding | Evidence |',
      '| --- | --- | --- |',
      ...Array.from(
        { length: 12 },
        (_row, i) =>
          `| Measurement ${i} | ${'A measured result with **details** and a required argument in `code`. '.repeat(3)} | A local fixture |`,
      ),
    ].join('\n');
    for (let i = 0; i < 15; i++) {
      await invoke(
        'plugin:event|emit',
        hostRows({
          threadId: id,
          item: {
            id: `reply-${i}`,
            threadId: id,
            kind: 'assistant',
            state: 'complete',
            text: `Reply ${i}\n\n${table}`,
          },
        }),
      );
    }
    await $('[data-item-id="reply-14"]').waitForExist();
    // Cover neighboring native-pixel rounding phases, not just one scroll offset.
    const failures = [];
    for (const zoom of [0.9, 1, 1.1, 1.2, 1.3, 1.5]) {
      await invoke('plugin:webview|set_webview_zoom', { label: 'main', value: zoom });
      await browser.executeAsync((done) =>
        window.requestAnimationFrame(() => window.requestAnimationFrame(() => done(null))),
      );
      for (const distance of [1500, 1501, 1502, 1503, 1504, 1505]) {
        const updates = Array.from({ length: 20 }, (_update, index) =>
          hostRows({
            threadId: id,
            item: {
              id: 'reply-14',
              threadId: id,
              kind: 'assistant',
              state: 'running',
              text: `Reply 14\n\n${table}\n\nProgress ${index}`,
            },
          }),
        );
        const samples = await sampleFrames(distance, updates);
        await writeFile(
          join(process.env.RIVER_PILOT_TEST_RESULTS, `motion-${zoom}-${distance}.json`),
          JSON.stringify(samples, null, 2),
        );
        const range =
          Math.max(...samples.map((s) => s.scroll)) - Math.min(...samples.map((s) => s.scroll));
        const movement =
          Math.max(...samples.map((s) => s.contentTop)) -
          Math.min(...samples.map((s) => s.contentTop));
        process.stdout.write(
          `Scroll samples zoom=${zoom} distance=${distance} range=${range}: ${JSON.stringify(samples.filter((sample, i) => i === 0 || sample.scroll !== samples[i - 1].scroll))}\n`,
        );
        if (range >= 1 || movement >= 1 / 64)
          failures.push({ zoom, distance, range, movement, samples });
      }
    }
    assert.deepEqual(failures, []);
  });

  it('keeps transcript scroll stable when typing in a multi-line composer', async () => {
    await $('.status-bar').waitForExist();
    await invoke('plugin:webview|set_webview_zoom', { label: 'main', value: 1 });
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Composer scroll stability', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    for (let i = 0; i < 30; i++) {
      await invoke(
        'plugin:event|emit',
        hostRows({
          threadId: id,
          item: {
            id: `msg-${i}`,
            threadId: id,
            kind: 'assistant',
            state: 'complete',
            text: `Message ${i}: ${'Lorem ipsum dolor sit amet consectetur adipiscing elit. '.repeat(3)}`,
          },
        }),
      );
    }
    await $('[data-item-id="msg-29"]').waitForExist();

    const composer = await $('.composer:not(.new-thread-bar) [aria-label="Message"]');
    const multiline = Array.from({ length: 10 }, (_, i) => `Draft line ${i}`).join('\n');
    await composer.setValue(multiline);
    await browser.executeAsync((done) =>
      window.requestAnimationFrame(() =>
        window.requestAnimationFrame(() => {
          const messages = document.querySelector('.messages');
          messages.scrollTop = messages.scrollHeight - messages.clientHeight;
          messages.dispatchEvent(new Event('scroll'));
          window.requestAnimationFrame(() => done(null));
        }),
      ),
    );

    const before = await browser.execute(() => {
      const messages = document.querySelector('.messages');
      const dock = document.querySelector('.conversation-dock');
      const input = document.querySelector('.composer:not(.new-thread-bar) [aria-label="Message"]');
      return {
        scrollTop: messages.scrollTop,
        clientHeight: messages.clientHeight,
        dockMarginTop: dock.style.marginTop,
        composerHeight: Math.round(input.getBoundingClientRect().height),
      };
    });
    assert.equal(before.dockMarginTop, '', 'dock should not rely on inline negative marginTop');
    assert.ok(before.composerHeight > 120, `expected tall composer: ${before.composerHeight}`);

    // Track any intermediate scroll or clientHeight shifts across real keystrokes.
    await browser.execute(() => {
      const messages = document.querySelector('.messages');
      window.__composerScrollWatch = {
        scrollEvents: 0,
        minScroll: messages.scrollTop,
        maxScroll: messages.scrollTop,
        minClientHeight: messages.clientHeight,
        maxClientHeight: messages.clientHeight,
      };
      const record = () => {
        const w = window.__composerScrollWatch;
        w.minScroll = Math.min(w.minScroll, messages.scrollTop);
        w.maxScroll = Math.max(w.maxScroll, messages.scrollTop);
        w.minClientHeight = Math.min(w.minClientHeight, messages.clientHeight);
        w.maxClientHeight = Math.max(w.maxClientHeight, messages.clientHeight);
      };
      window.__composerScrollListener = () => {
        window.__composerScrollWatch.scrollEvents += 1;
        record();
      };
      messages.addEventListener('scroll', window.__composerScrollListener);
      window.__composerResizeObserver = new window.ResizeObserver(record);
      window.__composerResizeObserver.observe(messages);
    });

    await composer.click();
    await browser.keys('abcde');
    await browser.executeAsync((done) =>
      window.requestAnimationFrame(() => window.requestAnimationFrame(() => done(null))),
    );

    const after = await browser.execute(() => {
      const messages = document.querySelector('.messages');
      messages.removeEventListener('scroll', window.__composerScrollListener);
      window.__composerResizeObserver?.disconnect();
      const latestButton = document.querySelector('[aria-label="Scroll to latest"]');
      return {
        watch: window.__composerScrollWatch,
        scrollTop: messages.scrollTop,
        clientHeight: messages.clientHeight,
        showLatest: latestButton !== null,
      };
    });
    assert.equal(after.watch.scrollEvents, 0, JSON.stringify(after));
    assert.ok(
      Math.abs(after.scrollTop - before.scrollTop) < 1,
      `transcript scrollTop shifted: before=${before.scrollTop} after=${after.scrollTop}`,
    );
    assert.equal(after.clientHeight, before.clientHeight, 'transcript viewport resized on typing');
    assert.equal(after.watch.minClientHeight, before.clientHeight);
    assert.equal(after.watch.maxClientHeight, before.clientHeight);
    assert.equal(after.showLatest, false, 'Scroll to latest button must not appear while typing');

    // Fractional zoom: non-overflowing multi-line draft should not develop 1px scroll jitter.
    await invoke('plugin:webview|set_webview_zoom', { label: 'main', value: 1.2 });
    try {
      await composer.setValue('Line 1\nLine 2\nLine 3\nLine 4');
      await browser.executeAsync((done) =>
        window.requestAnimationFrame(() => window.requestAnimationFrame(() => done(null))),
      );
      const zoomed = await browser.execute(() => {
        const input = document.querySelector(
          '.composer:not(.new-thread-bar) [aria-label="Message"]',
        );
        return { clientHeight: input.clientHeight, scrollHeight: input.scrollHeight };
      });
      assert.ok(
        zoomed.scrollHeight <= zoomed.clientHeight,
        `unexpected zoom overflow: ${JSON.stringify(zoomed)}`,
      );
    } finally {
      await invoke('plugin:webview|set_webview_zoom', { label: 'main', value: 1 });
    }
  });
});
