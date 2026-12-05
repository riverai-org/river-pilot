import assert from 'node:assert/strict';
import { browser } from '@wdio/globals';
import { hostRows } from './host-rows.mjs';

export async function verifySidebarTransition(thread) {
  const result = await browser.executeAsync(
    async (thread, host, done) => {
      const row = document.querySelector(`[data-thread="${thread.id}"]`);
      const title = row.querySelector('strong');
      const spinner = row.querySelector('[data-indicator="spinner"]');
      const idle = row.querySelector('[data-indicator="idle"]');
      const sample = () => ({
        color: window.getComputedStyle(title).color,
        weight: window.getComputedStyle(title).fontWeight,
        spinner: Number(window.getComputedStyle(spinner).opacity),
        idle: Number(window.getComputedStyle(idle).opacity),
        transitions: row
          .getAnimations({ subtree: true })
          .filter((animation) => animation instanceof window.CSSTransition).length,
      });
      try {
        const before = sample();
        // Samples in the commit that marks the row idle, before any frame could animate it.
        const committed = new Promise((resolve) => {
          const observer = new window.MutationObserver(() => {
            if (row.dataset.status !== 'idle') return;
            observer.disconnect();
            resolve(sample());
          });
          observer.observe(row, { attributes: true, attributeFilter: ['data-status'] });
        });
        await window.__TAURI_INTERNALS__.invoke('plugin:event|emit', host);
        const after = await Promise.race([
          committed,
          new Promise((resolve) => window.setTimeout(resolve, 5000)),
        ]);
        if (!after) throw new Error('Sidebar idle event did not arrive');
        const durations = [row, title, row.querySelector('.thread-indicator'), spinner, idle].map(
          (element) => window.getComputedStyle(element).transitionDuration,
        );
        done({
          before,
          after,
          durations,
          sameSpinner: spinner === row.querySelector('[data-indicator="spinner"]'),
          sameIdle: idle === row.querySelector('[data-indicator="idle"]'),
          sameTitle: title === row.querySelector('strong'),
        });
      } catch (error) {
        done({ error: String(error) });
      }
    },
    thread,
    hostRows({ kind: 'thread', threadId: thread.id, thread: { ...thread, status: 'idle' } }),
  );
  assert.equal(result.error, undefined);
  assert.equal(result.sameSpinner, true);
  assert.equal(result.sameIdle, true);
  assert.equal(result.sameTitle, true);
  assert.equal(result.before.spinner, 1);
  assert.equal(result.before.idle, 0);
  assert.equal(result.after.spinner, 0, JSON.stringify(result));
  assert.equal(result.after.idle, 1, JSON.stringify(result));
  assert.equal(result.after.transitions, 0, JSON.stringify(result));
  assert.notEqual(result.before.color, result.after.color);
  assert.equal(result.before.weight, result.after.weight);
  assert.ok(
    result.durations.every((duration) => duration.split(', ').every((value) => value === '0s')),
    JSON.stringify(result.durations),
  );
}
