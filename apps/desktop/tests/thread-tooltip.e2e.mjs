import assert from 'node:assert/strict';
import console from 'node:console';
import { randomUUID } from 'node:crypto';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { hostRows } from './host-rows.mjs';

async function invoke(command, args) {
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
  assert.equal(response.error, undefined);
  return response.value;
}

async function hover(id, previous) {
  return browser.executeAsync(
    (id, previous, done) => {
      const row = document.querySelector(`[data-thread="${id}"] .thread-select`);
      const from = previous && document.querySelector(`[data-thread="${previous}"] .thread-select`);
      if (from)
        from.dispatchEvent(new MouseEvent('mouseout', { bubbles: true, relatedTarget: row }));
      const describes = row.getAttribute('aria-describedby');
      const openBeforeHover = document.getElementById(describes).matches(':popover-open');
      let opened;
      let openedBy;
      let firing;
      const start = window.performance.now();
      // Records which timer's delay opened the tooltip, so the check never depends on scheduler latency.
      const setTimeout = window.setTimeout;
      window.setTimeout = (callback, delay, ...args) =>
        setTimeout(() => {
          firing = delay ?? 0;
          try {
            callback(...args);
          } finally {
            firing = undefined;
          }
        }, delay);
      const record = (event) => {
        if (event.target.id !== describes || event.newState !== 'open') return;
        opened ??= window.performance.now() - start;
        openedBy ??= firing ?? 0;
      };
      const shown = (event) => {
        if (event.target.id === describes && event.newState === 'open') finish();
      };
      document.addEventListener('beforetoggle', record, true);
      document.addEventListener('toggle', shown, true);
      const giveUp = setTimeout(finish, 5000);
      row.dispatchEvent(
        new MouseEvent('mouseover', { bubbles: true, relatedTarget: from || null }),
      );
      function finish() {
        window.clearTimeout(giveUp);
        window.setTimeout = setTimeout;
        document.removeEventListener('toggle', shown, true);
        document.removeEventListener('beforetoggle', record, true);
        const elapsed = window.performance.now() - start;
        const tooltip = document.getElementById(describes);
        const visible =
          tooltip?.matches(':popover-open') && tooltip.getBoundingClientRect().height > 0;
        const rect = tooltip?.getBoundingClientRect();
        const sidebar = document.querySelector('.sidebar').getBoundingClientRect();
        const anchor = row.getBoundingClientRect();
        const style = tooltip && window.getComputedStyle(tooltip);
        done({
          opened,
          openedBy,
          elapsed,
          visible,
          hiddenBefore150: !openBeforeHover && openedBy >= 150,
          sidebarOffset: rect && rect.left - sidebar.right,
          besideRow: !!rect && (rect.left >= anchor.right || rect.right <= anchor.left),
          rowCentered:
            !!rect &&
            Math.abs(
              rect.top -
                Math.max(
                  8,
                  Math.min(
                    anchor.top + (anchor.height - rect.height) / 2,
                    window.innerHeight - rect.height - 8,
                  ),
                ),
            ) < 1,
          width: rect?.width,
          insideViewport:
            !!rect &&
            rect.top >= 8 &&
            rect.bottom <= window.innerHeight - 8 &&
            rect.left >= 8 &&
            rect.right <= window.innerWidth - 8,
          lines: tooltip && [...tooltip.children].map((line) => line.textContent),
          nativeTitles:
            row.querySelectorAll('[title], title').length + Number(row.hasAttribute('title')),
          animation: style?.animationName,
          transition: style?.transitionDuration,
        });
      }
    },
    id,
    previous,
  );
}

async function dismiss(type, id) {
  return browser.execute(
    (type, id) => {
      const row = document.querySelector(`[data-thread="${id}"] .thread-select`);
      if (type === 'mouseout') row.dispatchEvent(new MouseEvent(type, { bubbles: true }));
      else if (type === 'scroll') document.querySelector('nav').dispatchEvent(new Event(type));
      else window.dispatchEvent(new window.KeyboardEvent(type, { key: 'Escape', bubbles: true }));
      return !document.querySelector('.thread-tooltip:popover-open');
    },
    type,
    id,
  );
}

describe('Thread hover tooltip', () => {
  it('opens between 150 and 400 ms, stays warm between rows, and sits beside the sidebar', async () => {
    await $('.status-bar').waitForExist();
    const ids = [randomUUID(), randomUUID()];
    for (const [index, id] of ids.entries()) {
      await invoke('workflow', {
        threadId: id,
        operation: 'create',
        input: { title: `Tooltip thread ${index + 1}`, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
      await $(`[data-thread="${id}"] .thread-select`).waitForExist();
    }
    const snapshot = await invoke('snapshot', {});
    const thread = snapshot.threads.find((thread) => thread.id === ids[0]);
    await invoke(
      'plugin:event|emit',
      hostRows({
        kind: 'thread',
        threadId: ids[0],
        thread: { ...thread, nudge: { task: 'Pending review' } },
      }),
    );
    await $(`[data-thread="${ids[0]}"] .thread-indicator.open-task`).waitForExist();
    const samples = [];
    for (let sample = 0; sample < 5; sample++) {
      assert.ok(await dismiss('keydown', ids[0]));
      const result = await hover(ids[0], null);
      samples.push(result);
      assert.ok(
        result.visible && result.openedBy >= 150 && result.openedBy <= 400,
        JSON.stringify(result),
      );
      assert.ok(result.hiddenBefore150, JSON.stringify(result));
      assert.ok(
        result.besideRow && result.rowCentered && result.insideViewport,
        JSON.stringify(result),
      );
      assert.equal(result.sidebarOffset, 8, JSON.stringify(result));
      assert.ok(result.width > 0 && result.width <= 320, JSON.stringify(result));
      assert.equal(result.nativeTitles, 0);
      assert.equal(result.animation, 'none');
      assert.equal(result.transition, '0s');
      assert.equal(result.lines[0], 'Tooltip thread 1');
      assert.ok(result.lines.includes('Idle with open task · Pending review'));
    }
    const warm = await hover(ids[1], ids[0]);
    assert.ok(warm.visible && warm.openedBy < 150, JSON.stringify(warm));
    assert.equal(warm.lines[0], 'Tooltip thread 2');
    assert.ok(await dismiss('mouseout', ids[1]));
    await hover(ids[0], null);
    assert.ok(await dismiss('scroll', ids[0]));
    await hover(ids[0], null);
    assert.ok(await dismiss('keydown', ids[0]));
    const evidence = { coldMs: samples.map((sample) => sample.opened), warmMs: warm.opened };
    console.log('Thread tooltip hover timing:', JSON.stringify(evidence));
    writeFileSync(
      join(process.env.RIVER_PILOT_TEST_RESULTS, 'tooltip-timing.json'),
      JSON.stringify(evidence, null, 2),
    );
  });
});
