import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { verifySidebarTransition } from './sidebar-transition.mjs';
import { hostRows } from './host-rows.mjs';
import { setTheme } from './theme.mjs';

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
  assert.equal(response.error, undefined);
  return response.value;
}
const emit = (payload) => invoke('plugin:event|emit', hostRows(payload));

const examples = [
  ['Staff', 'Chief of Staff', { delegate: true }],
  ['Staff', 'Daily brief', {}],
  ['Atlas', 'Pool scheduling', { status: 'running' }],
  ['Atlas', 'Review scheduler', { parent: 2, delegation: 'result_ready' }],
  ['Atlas', 'Placement policy', { parent: 2, status: 'waiting', delegation: 'working' }],
  ['Atlas', 'Autoscaler backoff', {}],
  ['Atlas', 'Capacity dashboard', { unread: true }],
  ['Meridian', 'Inference throughput', { status: 'running' }],
  [
    'Meridian',
    'Profile attention kernels',
    { parent: 7, status: 'running', delegation: 'working' },
  ],
  ['Meridian', 'Fix collective timeout', { status: 'failed', unread: true }],
  ['Meridian', 'Training checkpoint replay', {}],
  ['Meridian', 'Weight cache health', {}],
  ['River Pilot', 'Sidebar thread list polish', { status: 'running' }],
  ['River Pilot', 'Visual hierarchy review', { parent: 12, delegation: 'result_ready' }],
  ['River Pilot', 'Keyboard navigation', { parent: 12, status: 'running', delegation: 'working' }],
  [
    'River Pilot',
    'Keep very long thread titles readable without crowding the PR chip or changing the row height',
    {},
  ],
  ['River Pilot', 'Thread history', {}],
  ['River Pilot', 'Unread attention', { unread: true }],
  ['River Pilot', 'Workspace defaults', { hold: 'Waiting for design review' }],
];

describe('Sidebar density', () => {
  it('renders a busy workspace in one-line rows with visible children', async () => {
    await $('.status-bar').waitForExist();
    if ((await $('html').getAttribute('data-theme')) !== 'dark') await setTheme('dark');
    await browser.waitUntil(async () => (await $('html').getAttribute('data-theme')) === 'dark');
    const ids = examples.map(() => randomUUID());
    for (const [index, [, title]] of examples.entries())
      await invoke('workflow', {
        threadId: ids[index],
        operation: 'create',
        input: {
          title,
          cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
        },
      });
    for (const name of new Set(examples.map(([name]) => name)))
      await invoke('act', {
        action: {
          action: 'create_warp',
          name,
          threads: ids.filter((id, index) => examples[index][0] === name),
        },
      });
    await invoke('workflow', {
      threadId: ids[12],
      operation: 'attach_pr',
      input: {
        url: 'https://github.com/river-pilot/repo/pull/41',
      },
    });
    await invoke('workflow', {
      threadId: ids[0],
      operation: 'ask_question',
      input: { questions: [{ question: 'Approve the staffing plan?' }] },
    });
    await invoke('workflow', {
      threadId: ids[12],
      operation: 'ask_question',
      input: { questions: [{ question: 'Ship the sidebar polish?' }] },
    });
    await invoke('act', { action: { action: 'set_delegate', id: ids[0], delegate: true } });
    await $(`[data-thread="${ids[0]}"] .thread-select`).click();
    await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === 'Chief of Staff');
    const snapshot = await invoke('snapshot');
    for (const [index, [, , patch]] of examples.entries()) {
      const thread = snapshot.threads.find((thread) => thread.id === ids[index]);
      await emit({
        kind: 'thread',
        threadId: thread.id,
        thread: {
          ...thread,
          ...patch,
          parent: Number.isInteger(patch.parent) ? ids[patch.parent] : null,
        },
      });
    }
    await emit({
      kind: 'activity',
      threadId: ids[12],
      activity: {
        edits: 8,
        added: 1102,
        removed: 537,
        files: [
          'App.tsx',
          'style.css',
          'ThreadFamily.tsx',
          'ThreadIndicator.tsx',
          'sidebar-density.e2e.mjs',
        ],
      },
    });
    await $(`[data-thread="${ids[0]}"] .thread-needs-human`).waitForExist();
    await $(`[data-thread="${ids[12]}"] .thread-prs`).waitForExist();
    await $(`[data-thread="${ids[12]}"] .thread-needs-human`).waitForExist();
    // The window draws what it was sent above a moment after it gets it: the last row and the edit
    // totals are waited for, and the marks checked below.
    await browser.waitUntil(
      () =>
        browser.execute(
          (last, hold, edited) => {
            const tooltip = (id) => document.getElementById(`thread-tooltip-${id}`).textContent;
            return tooltip(last).includes(hold) && tooltip(edited).includes('recorded edits');
          },
          ids[18],
          examples[18][2].hold,
          ids[12],
        ),
      { timeoutMsg: 'the window never drew the rows and edit totals it was sent' },
    );
    await $(`[data-thread="${ids[3]}"] [data-indicator="review-wait"]`).waitForExist();
    await $(`[data-thread="${ids[4]}"] .thread-indicator.waiting`).waitForExist();
    await $(`[data-thread="${ids[9]}"] .thread-indicator.failed`).waitForExist();
    await browser.execute(() => {
      document.querySelector('nav').scrollTop = 0;
      document.activeElement?.blur();
    });
    const geometry = await browser.execute(() => ({
      rows: [...document.querySelectorAll('.thread-list[data-placement="active"] .thread-row')].map(
        (row) => ({
          title: row.querySelector('strong').textContent,
          height: row.getBoundingClientRect().height,
          titleHeight: row.querySelector('strong').getBoundingClientRect().height,
          statusLine: !!row.querySelector('.thread-status'),
        }),
      ),
      listHeight: document
        .querySelector('.thread-list[data-placement="active"]')
        .getBoundingClientRect().height,
    }));
    const output = process.env.RIVER_PILOT_SIDEBAR_PROOF ?? process.env.RIVER_PILOT_TEST_RESULTS;
    mkdirSync(output, { recursive: true });
    writeFileSync(join(output, 'geometry.json'), JSON.stringify(geometry, null, 2));
    await browser.saveScreenshot(join(output, 'sidebar.png'));
    assert.equal(geometry.rows.length, 19);
    assert.ok(
      geometry.rows.every((row) => row.height === 28 && !row.statusLine),
      JSON.stringify(geometry),
    );
    assert.ok(await $(`[data-thread="${ids[3]}"] [data-indicator="review-wait"]`).isExisting());
    assert.ok(await $(`[data-thread="${ids[4]}"] .thread-indicator.waiting`).isExisting());
    assert.ok(await $(`[data-thread="${ids[9]}"] .thread-indicator.failed`).isExisting());
    assert.ok(!(await $('.thread-branch-toggle').isExisting()));
    await verifySidebarTransition({
      ...snapshot.threads.find((thread) => thread.id === ids[8]),
      parent: ids[7],
      delegation: 'working',
      status: 'running',
      unread: false,
    });
    const tooltipText = (id) =>
      browser.execute((id) => {
        const row = document.querySelector(`[data-thread="${id}"] .thread-select`);
        return document.getElementById(row.getAttribute('aria-describedby')).textContent;
      }, id);
    // WebKit and the Node test driver can have different default locales.
    const [added, removed, files] = await browser.execute(() =>
      [1102, 537, 5].map((n) => n.toLocaleString()),
    );
    const tooltip = await tooltipText(ids[12]);
    assert.ok(tooltip.includes(`+${added} −${removed} · ${files} files`), tooltip);
    const restingRow = await browser.execute((id) => {
      const row = document.querySelector(`[data-thread="${id}"]`);
      const tooltip = row.querySelector('[role="tooltip"]');
      return {
        text: row.innerText,
        tooltipOpen: tooltip.matches(':popover-open'),
        tooltipHeight: tooltip.getBoundingClientRect().height,
      };
    }, ids[12]);
    assert.equal(restingRow.text.includes(`+${added}`), false);
    assert.equal(restingRow.tooltipOpen, false);
    assert.equal(restingRow.tooltipHeight, 0);
    assert.ok((await tooltipText(ids[15])).startsWith(examples[15][1]));
    const layout = await browser.execute((ids) => {
      const chief = document.querySelector(`[data-thread="${ids[0]}"]`);
      const title = chief.querySelector('.thread-label strong');
      const marker = chief.querySelector('.thread-delegate').getBoundingClientRect();
      const needs = chief.querySelector('.thread-needs-human').getBoundingClientRect();
      const actions = chief.querySelector('.thread-actions').getBoundingClientRect();
      const prRow = document.querySelector(`[data-thread="${ids[12]}"]`);
      const prChip = prRow.querySelector('.thread-prs').getBoundingClientRect();
      const prNeeds = prRow.querySelector('.thread-needs-human').getBoundingClientRect();
      const longTitle = document.querySelector(`[data-thread="${ids[15]}"] strong`);
      return {
        titleFits:
          title.textContent === 'Chief of Staff' &&
          title.clientWidth > 0 &&
          title.scrollWidth <= title.clientWidth &&
          title.getBoundingClientRect().right <= marker.left,
        // The Needs-you badge keeps the row's right edge; the actions
        // appear to its left, so nothing under the pointer moves on hover.
        controlsFit:
          marker.right <= actions.left &&
          actions.right <= needs.left &&
          needs.right <= chief.getBoundingClientRect().right &&
          prChip.right <= prNeeds.left &&
          prNeeds.right <= prRow.getBoundingClientRect().right,
        truncated:
          longTitle.scrollWidth > longTitle.clientWidth &&
          window.getComputedStyle(longTitle).textOverflow === 'ellipsis',
        horizontalOverflow:
          document.querySelector('nav').scrollWidth > document.querySelector('nav').clientWidth,
      };
    }, ids);
    assert.deepEqual(layout, {
      titleFits: true,
      controlsFit: true,
      truncated: true,
      horizontalOverflow: false,
    });
    // The blocks down the list share one pair of edges in every theme, light and dark: the search
    // field and each warp. The themes are read from the
    // stylesheet, so a new one is held to this too.
    const edges = await browser.execute(() => {
      const root = document.documentElement;
      const { palette: worn, theme: mode } = root.dataset;
      const palettes = new Set([undefined]);
      for (const sheet of document.styleSheets)
        for (const rule of sheet.cssRules)
          for (const [, name] of (rule.selectorText ?? '').matchAll(/\[data-palette="([\w-]+)"\]/g))
            palettes.add(name);
      const edge = (element) => {
        const { left, right } = element.getBoundingClientRect();
        return [left, right];
      };
      const seen = {};
      for (const palette of palettes)
        for (const theme of ['light', 'dark']) {
          if (palette) root.dataset.palette = palette;
          else delete root.dataset.palette;
          root.dataset.theme = theme;
          seen[`${palette ?? 'river-pilot'} ${theme}`] = {
            search: edge(document.querySelector('.sidebar-top .thread-search')),
            warps: [...document.querySelectorAll('.thread-list .warp')].map(edge),
          };
        }
      if (worn) root.dataset.palette = worn;
      else delete root.dataset.palette;
      root.dataset.theme = mode;
      return seen;
    });
    assert.ok('clearwater light' in edges, `No Clearwater among ${Object.keys(edges)}`);
    for (const [theme, { search, warps }] of Object.entries(edges)) {
      assert.ok(warps.length > 0, theme);
      assert.deepEqual(
        warps,
        warps.map(() => search),
        theme,
      );
    }
    // Wait for the updated config event to reach the window and commit before firing shortcuts.
    await browser.executeAsync((done) => {
      window.__selectThreadReady = false;
      window.__TAURI__.event
        .listen('river-pilot-config', ({ payload }) => {
          if (payload?.keybindings?.chords?.select_thread?.includes('cmd+{n}')) {
            window.requestAnimationFrame(() =>
              window.requestAnimationFrame(() => {
                window.__selectThreadReady = true;
              }),
            );
          }
        })
        .then((stop) => {
          window.__stopSelectThreadReady = stop;
          done(null);
        })
        .catch((error) => done(String(error)));
    });
    try {
      await invoke('act', {
        action: { action: 'set_config', patch: { keys: { select_thread: 'mod+{n}' } } },
      });
      await browser.waitUntil(() => browser.execute(() => Boolean(window.__selectThreadReady)), {
        timeoutMsg: 'updated select_thread keybinding never reached the window',
      });
    } finally {
      await browser.execute(() => {
        window.__stopSelectThreadReady?.();
        delete window.__stopSelectThreadReady;
        delete window.__selectThreadReady;
      });
    }
    const shortcut = (n) =>
      browser.execute(
        (n) =>
          window.dispatchEvent(
            new window.KeyboardEvent('keydown', {
              key: String(n),
              code: `Digit${n}`,
              metaKey: true,
              bubbles: true,
              cancelable: true,
            }),
          ),
        n,
      );
    await shortcut(4);
    await $(`[data-thread="${ids[5]}"].selected`).waitForExist();
    const atlas = snapshot.threads.find((thread) => thread.id === ids[2]).warp;
    await $(`[data-warp="${atlas}"] .warp-toggle`).click();
    await browser.waitUntil(
      async () => (await $(`[data-warp="${atlas}"]`).getAttribute('data-collapsed')) === 'true',
    );
    await shortcut(3);
    await $(`[data-thread="${ids[2]}"].selected`).waitForExist();
    await $(`[data-thread="${ids[4]}"]`).waitForDisplayed();
    await setTheme('light');
    await browser.waitUntil(async () => (await $('html').getAttribute('data-theme')) === 'light');
    await browser.execute(() => {
      document.querySelector('nav').scrollTop = 0;
      document.activeElement?.blur();
    });
    await browser.saveScreenshot(join(output, 'sidebar-light.png'));
  });
});
