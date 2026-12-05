import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { before, describe, it } from 'mocha';
import { setTheme } from './theme.mjs';
import { openView } from './workspace-views.mjs';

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
  assert.equal(response.error, undefined, `invoke ${command}: ${response.error}`);
  return response.value;
}

const TITLE = 'Tab strip beside the thread list';
const PALETTES = ['clearwater', 'mac', 'river-pilot', 'sakura'];
// A window that keeps the thread list beside the chat at its default width, where New is its
// plus alone, and a wide one with a list wide enough for New's word.
const WINDOWS = [
  { width: 900, left: 260 },
  { width: 1440, left: 380 },
];
// Every control at the top of the thread list, the split New button among them.
const SIDEBAR = {
  'New thread': '.sidebar-actions .new-thread-row',
  'New thread with options': '.sidebar-actions .new-thread-options',
  'Chief of Staff': '.sidebar-actions .chief-icon > button',
  Destination: '.sidebar-actions .destination',
};
// The strip's pills and the square buttons beside them.
const STRIP = {
  'Chat tab': '.workspace-header .chat-tab',
  'Document tab': '.workspace-header .editor-tab',
  Views: '.workspace-header .view-menu > .pane-menu-toggle',
  'Strip tool': '.workspace-header .strip-tool',
};
// Rounding a rect to the device's pixels leaves at most this between two edges that line up.
const TOLERANCE = 0.5;

function boxes(groups) {
  return browser.execute((groups) => {
    const measured = {};
    for (const [group, selectors] of Object.entries(groups))
      for (const [name, selector] of Object.entries(selectors)) {
        const element = document.querySelector(selector);
        const rect = element?.getBoundingClientRect();
        measured[name] = rect
          ? { group, top: rect.top, bottom: rect.bottom, height: rect.height }
          : { group, missing: selector };
      }
    return measured;
  }, groups);
}

/** Opens the window at `width` with the thread list `left` wide, in `palette`. */
async function openIn(palette, { width, left }) {
  await browser.execute(
    (palette, left) => {
      window.localStorage.setItem('river-pilot-palette', palette);
      window.localStorage.setItem('river-pilot-left', String(left));
      // The pane as tabs in the chat's place, as it starts outside the tests: its strip heads
      // the conversation, beside the thread list.
      window.localStorage.setItem('river-pilot-pane-start', 'takeover');
      // The one-time cards under the Chief of Staff's mark and the strip's + have been seen.
      window.localStorage.setItem('river-pilot-chief-hint', 'seen');
      window.localStorage.setItem('river-pilot-strip-hint', 'seen');
    },
    palette,
    left,
  );
  await browser.setWindowSize(width, 800);
  await browser.waitUntil(async () => (await browser.execute(() => window.innerWidth)) === width, {
    timeoutMsg: `the window never became ${width}px wide`,
  });
  await browser.refresh();
  await browser.waitUntil(
    () =>
      browser.execute(
        (palette) =>
          (document.documentElement.dataset.palette ?? 'river-pilot') === palette &&
          !!document.querySelector('.sidebar-actions .new-thread-row'),
        palette,
      ),
    { timeoutMsg: `the window never came up in ${palette}` },
  );
  await browser.waitUntil(
    () =>
      browser.execute(
        () =>
          !!document.querySelector('.workspace-header .chat-tab') &&
          !!document.querySelector('.workspace-header .editor-tab'),
      ),
    { timeoutMsg: `the tab strip never came up in ${palette} at ${width}px` },
  );
}

describe('Tab strip beside the thread list', () => {
  const id = randomUUID();

  before(async () => {
    await $('.status-bar').waitForExist();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: TITLE, model: 'gpt-5.5', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await browser.waitUntil(
      async () => !(await invoke('snapshot')).threads.find((thread) => thread.id === id)?.setup,
      { timeoutMsg: 'the thread never finished its workspace setup' },
    );
    const row = $(`.thread-row[data-thread="${id}"] .thread-select`);
    await row.waitForExist({ timeout: 15_000 });
    await row.click();
    await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === TITLE, {
      timeoutMsg: 'the thread never opened',
    });
    // A document's tab beside the chat's; the thread keeps it across reloads.
    await openView('Work Log');
    await $('.workspace-header .editor-tab').waitForExist();
  });

  it("lines Clearwater's tabs up with New, and keeps every other theme's strip as it was", async () => {
    const failures = [];
    let checked = 0;
    for (const size of WINDOWS)
      for (const palette of PALETTES) {
        await openIn(palette, size);
        for (const mode of ['light', 'dark']) {
          await setTheme(mode);
          const measured = await boxes({ sidebar: SIDEBAR, strip: STRIP });
          const where = `${palette} ${mode} at ${size.width}px`;
          if (process.env.RIVER_PILOT_TEST_RESULTS && ['clearwater', 'mac'].includes(palette))
            await browser.saveScreenshot(
              join(process.env.RIVER_PILOT_TEST_RESULTS, `${palette}-${mode}-${size.width}.png`),
            );
          const missing = Object.entries(measured).filter(([, box]) => box.missing);
          for (const [name, box] of missing)
            failures.push(`${where}: ${name} (${box.missing}) is missing`);
          if (missing.length) continue;
          checked += 1;
          const anchor = measured['New thread'];
          const off = (a, b) => Math.abs(a - b) > TOLERANCE;
          // Every control at the top of the thread list is one height, on one line.
          for (const [name, box] of Object.entries(measured)) {
            if (box.group !== 'sidebar') continue;
            if (off(box.top, anchor.top) || off(box.bottom, anchor.bottom))
              failures.push(
                `${where}: ${name} spans ${box.top}–${box.bottom}, New ${anchor.top}–${anchor.bottom}`,
              );
          }
          for (const [name, box] of Object.entries(measured)) {
            if (box.group !== 'strip') continue;
            if (palette === 'clearwater') {
              // One ground across the seam: its tabs stand level with New, edge for edge.
              if (
                off(box.height, anchor.height) ||
                off(box.top, anchor.top) ||
                off(box.bottom, anchor.bottom)
              )
                failures.push(
                  `${where}: ${name} spans ${box.top}–${box.bottom} (${box.height}px), New ${anchor.top}–${anchor.bottom} (${anchor.height}px)`,
                );
            } else if (off(box.height, 28) || off(box.top, anchor.top) || off(anchor.height, 30)) {
              // A strip drawn as a bar of its own: 28px tabs in it, their tops on New's 30px.
              failures.push(
                `${where}: ${name} is ${box.height}px from ${box.top}, New ${anchor.height}px from ${anchor.top}; expected 28px and 30px from one top`,
              );
            }
          }
        }
      }
    assert.deepEqual(failures, []);
    assert.equal(checked, WINDOWS.length * PALETTES.length * 2);
  });
});
