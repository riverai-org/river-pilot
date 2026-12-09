import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { before, describe, it } from 'mocha';
import { openView } from './workspace-views.mjs';

const VIEWS_MENU_ITEM = '[role="menu"][aria-label="Views"] [role="menuitem"]';
const TOOLS_MENU_ITEM = '[role="menu"][aria-label="Workspace tools"] [role="menuitem"]';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI_INTERNALS__.invoke(command, args).then(
        (result) => done({ result }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(response.error, undefined, `invoke ${command}: ${response.error}`);
  return response.result;
}

describe('Workspace view menu', () => {
  const id = randomUUID();

  before(async () => {
    await $('.status-bar').waitForExist();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Narrow', model: 'gpt-5.5', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await browser.waitUntil(
      async () => !(await invoke('snapshot')).threads.find((thread) => thread.id === id)?.setup,
      { timeoutMsg: 'the thread never finished its workspace setup' },
    );
    // The pane's stored width, read when the window starts: narrower than the menu, too.
    await browser.execute(() => window.localStorage.setItem('river-pilot-right', '150'));
    await browser.refresh();
    const row = $(`.thread-row[data-thread="${id}"] .thread-select`);
    await row.waitForExist({ timeout: 15_000 });
    await row.click();
    await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === 'Narrow', {
      timeoutMsg: 'the thread never opened',
    });
    const show = $('button[aria-label="Show right pane"]');
    if (await show.isExisting()) {
      await show.click();
      await $('.document-pane[data-sliding]').waitForExist({
        reverse: true,
        timeoutMsg: 'the workspace pane never finished sliding into place',
      });
    }
  });

  it('keeps the chooser and its whole menu in reach with Scratchpad active', async () => {
    await openView('Scratchpad');
    await expectChooserReachable();
  });

  it('opens a view from the chevron menu and marks it current', async () => {
    assert.equal(await $('.workspace-header [aria-label="Work Log"]').isExisting(), false);
    const chooser = $('button[aria-label="Views"]');
    await chooser.click();
    const labels = () =>
      browser.execute(
        (selector) =>
          [...document.querySelectorAll(selector)].map((item) => [
            item.textContent,
            item.getAttribute('aria-current'),
          ]),
        VIEWS_MENU_ITEM,
      );
    const rows = await labels();
    for (const view of ['Instructions', 'Scratchpad', 'Work Log', 'Plans', 'Status board'])
      assert.ok(
        rows.some(([text]) => text.startsWith(view)),
        `${view} is missing: ${JSON.stringify(rows)}`,
      );
    await browser.execute(
      (selector) =>
        [...document.querySelectorAll(selector)]
          .find((item) => item.textContent.startsWith('Work Log'))
          .click(),
      VIEWS_MENU_ITEM,
    );
    await browser.waitUntil(
      async () => (await $('[role="tab"][aria-selected="true"]').getText()) === 'Work Log',
      { timeoutMsg: 'Work Log never opened' },
    );
    await chooser.click();
    const current = (await labels()).filter(([, mark]) => mark === 'true');
    assert.equal(current.length, 1, JSON.stringify(current));
    assert.ok(current[0][0].startsWith('Work Log'), JSON.stringify(current));
    await browser.keys('Escape');
    await $(VIEWS_MENU_ITEM).waitForExist({ reverse: true });
  });

  it('keeps the chooser in reach beside Markdown view and file controls', async () => {
    const path = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'narrow.md');
    await writeFile(path, '# Narrow pane\n');
    await invoke('workflow', {
      threadId: id,
      operation: 'ui',
      input: { action: 'open_document', document: path },
    });
    await $('.workspace-panel:not([hidden]) .file-preview').waitForDisplayed();
    await $('.document-view-actions .document-view-toggle').waitForExist();
    await $('button[aria-label="Reveal in Finder"]').waitForExist();
    await expectChooserReachable();
  });

  it('keeps the chooser in reach beside a plan’s view toggle and Build button', async () => {
    await invoke('workflow', {
      threadId: id,
      operation: 'create_plan',
      input: {
        name: 'Narrow plan',
        overview: 'Check the header',
        plan: '# Narrow plan',
        todos: [],
      },
    });
    await $('.workspace-panel:not([hidden]) .plan-preview').waitForDisplayed();
    await $('.document-view-actions .document-view-toggle').waitForExist();
    await $('.document-view-actions .plan-build').waitForExist();
    await expectChooserReachable();
  });

  it('keeps secondary strip tools reachable by mouse through the narrow-pane overflow menu', async () => {
    const overflow = $('button[aria-label="More workspace tools"]');
    await overflow.waitForDisplayed();
    const state = await browser.execute(() => {
      const secondary = [
        ...document.querySelectorAll('.workspace-header .strip-tool-secondary'),
      ].map((el) => {
        const box = el.getBoundingClientRect();
        return { label: el.getAttribute('aria-label'), width: box.width };
      });
      const button = document.querySelector('button[aria-label="More workspace tools"]');
      const box = button.getBoundingClientRect();
      return {
        secondary,
        reachable: [box.left + 2, box.right - 2].every((x) =>
          button.contains(document.elementFromPoint(x, box.top + box.height / 2)),
        ),
      };
    });
    assert.ok(
      state.secondary.every((tool) => tool.width === 0),
      `secondary strip tools stayed inline in narrow pane: ${JSON.stringify(state.secondary)}`,
    );
    assert.equal(state.reachable, true, 'overflow trigger is clipped or covered');

    await overflow.click();
    await $(TOOLS_MENU_ITEM).waitForDisplayed();
    const labels = await browser.execute(
      (selector) =>
        [...document.querySelectorAll(selector)].map((item) => {
          const box = item.getBoundingClientRect();
          const y = box.top + box.height / 2;
          return {
            text: item.textContent,
            reachable: [box.left + 2, box.right - 2].every((x) =>
              item.contains(document.elementFromPoint(x, y)),
            ),
          };
        }),
      TOOLS_MENU_ITEM,
    );
    for (const tool of ['Search tabs', 'Find in pane', 'Quick Open']) {
      const row = labels.find((entry) => entry.text.startsWith(tool));
      assert.ok(row, `${tool} missing from narrow overflow menu: ${JSON.stringify(labels)}`);
      assert.equal(row.reachable, true, `${tool} clipped in narrow overflow menu`);
    }

    const pick = async (label) => {
      await browser.execute(
        (selector, name) =>
          [...document.querySelectorAll(selector)]
            .find((item) => item.textContent.startsWith(name))
            .click(),
        TOOLS_MENU_ITEM,
        label,
      );
    };

    await pick('Search tabs');
    await $('.tab-search').waitForDisplayed();
    await browser.keys('Escape');
    await $('.tab-search').waitForExist({ reverse: true });

    await overflow.click();
    await $(TOOLS_MENU_ITEM).waitForDisplayed();
    await pick('Find in pane');
    await $('.document-pane .chat-find').waitForDisplayed();
    await browser.keys('Escape');
    await $('.document-pane .chat-find').waitForExist({ reverse: true });

    await overflow.click();
    await $(TOOLS_MENU_ITEM).waitForDisplayed();
    await pick('Quick Open');
    await $('.file-picker').waitForDisplayed();
    await browser.keys('Escape');
    await $('.file-picker').waitForExist({ reverse: true });
  });

  it('keeps Views reachable at the 64px minimum width with pinned tabs', async () => {
    await openView('Scratchpad');
    await openView('Work Log');
    for (const tabId of ['scratchpad', 'work']) {
      await browser.execute((target) => {
        const tab = document.querySelector(`.editor-tab[data-tab="${target}"]`);
        const box = tab.getBoundingClientRect();
        tab.dispatchEvent(
          new window.MouseEvent('contextmenu', {
            bubbles: true,
            cancelable: true,
            clientX: box.left + 4,
            clientY: box.top + 4,
          }),
        );
      }, tabId);
      await $('.editor-tab-menu [role="menuitem"]').waitForDisplayed();
      await browser.execute(() => {
        [...document.querySelectorAll('.editor-tab-menu [role="menuitem"]')]
          .find((item) => item.textContent.trim() === 'Pin tab')
          .click();
      });
      await $(`.editor-tabs-pinned .editor-tab[data-tab="${tabId}"]`).waitForExist();
    }
    await browser.execute(() => window.localStorage.setItem('river-pilot-right', '64'));
    await browser.refresh();
    const row = $(`.thread-row[data-thread="${id}"] .thread-select`);
    await row.waitForExist({ timeout: 15_000 });
    await row.click();
    await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === 'Narrow', {
      timeoutMsg: 'the thread never opened at 64px',
    });
    const show = $('button[aria-label="Show right pane"]');
    if (await show.isExisting()) {
      await show.click();
      await $('.document-pane[data-sliding]').waitForExist({
        reverse: true,
        timeoutMsg: 'the 64px workspace pane never finished sliding into place',
      });
    }
    await $('.editor-tabs-pinned .editor-tab[data-tab="work"]').waitForExist();
    await expectChooserReachable({ minWidth: 64, maxWidth: 72 });
  });

  it('keeps Views and strip tools reachable in a narrow 280px takeover column with a long thread title', async () => {
    const longId = randomUUID();
    const longTitle = 'A very long thread title that fills the chat tab width in takeover mode';
    await invoke('workflow', {
      threadId: longId,
      operation: 'create',
      input: {
        title: longTitle,
        model: 'gpt-5.5',
        cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
      },
    });
    await browser.waitUntil(
      async () => !(await invoke('snapshot')).threads.find((thread) => thread.id === longId)?.setup,
      { timeoutMsg: 'the takeover thread never finished its workspace setup' },
    );
    await browser.execute(() => {
      window.localStorage.setItem('river-pilot-pane-start', 'takeover');
      window.localStorage.setItem('river-pilot-left', '1158');
    });
    await browser.refresh();
    const row = $(`.thread-row[data-thread="${longId}"] .thread-select`);
    await row.waitForExist({ timeout: 15_000 });
    await row.click();
    await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === longTitle, {
      timeoutMsg: 'the takeover thread never opened',
    });
    await $('.workspace-header .chat-tab').waitForExist();
    await openView('Scratchpad');
    const layout = await browser.execute(() => {
      const pane = document.querySelector('.document-pane').getBoundingClientRect();
      const hit = (selector) => {
        const el = document.querySelector(selector);
        if (!el) return null;
        const box = el.getBoundingClientRect();
        return {
          box: [box.left, box.right],
          inside: box.width > 0 && box.left >= pane.left - 1 && box.right <= pane.right + 1,
          reachable:
            box.width > 0 &&
            [box.left + 2, box.right - 2].every((x) =>
              el.contains(document.elementFromPoint(x, box.top + box.height / 2)),
            ),
        };
      };
      return {
        pane: [pane.left, pane.right],
        chatTab: hit('.workspace-header .chat-tab'),
        views: hit('button[aria-label="Views"]'),
        searchTabs: hit('.strip-tools button[aria-label="Search tabs"]'),
        findInPane: hit('.strip-tools button[aria-label="Find in pane"]'),
        quickOpen: hit('.strip-tools button[aria-label="Quick Open"]'),
        sidebarToggle: hit('.strip-tools button[aria-label="Show tabs in a sidebar"]'),
      };
    });
    const width = layout.pane[1] - layout.pane[0];
    const where = JSON.stringify(layout);
    assert.ok(width >= 270 && width <= 295, `expected ~280px takeover column: ${where}`);
    for (const key of [
      'chatTab',
      'views',
      'searchTabs',
      'findInPane',
      'quickOpen',
      'sidebarToggle',
    ]) {
      assert.ok(layout[key]?.inside, `${key} overflowed the 280px takeover pane: ${where}`);
      assert.ok(layout[key]?.reachable, `${key} is clipped or covered in takeover mode: ${where}`);
    }
    await $('.strip-tools button[aria-label="Search tabs"]').click();
    await $('.tab-search').waitForDisplayed();
    await browser.keys('Escape');
    await $('.tab-search').waitForExist({ reverse: true });
  });
});

async function expectChooserReachable({ minWidth = 150, maxWidth = 200 } = {}) {
  const chooser = $('button[aria-label="Views"]');
  await chooser.waitForExist();
  const layout = await browser.execute(() => {
    const pane = document.querySelector('.document-pane').getBoundingClientRect();
    const header = document.querySelector('.workspace-header').getBoundingClientRect();
    const button = document.querySelector('button[aria-label="Views"]');
    const box = button.getBoundingClientRect();
    return {
      pane: [pane.left, pane.right],
      header: [header.left, header.right],
      chooser: [box.left, box.right],
      reachable: [box.left + 2, box.right - 2].every((x) =>
        button.contains(document.elementFromPoint(x, box.top + box.height / 2)),
      ),
    };
  });
  const where = JSON.stringify(layout);
  const width = layout.pane[1] - layout.pane[0];
  assert.ok(width >= minWidth && width <= maxWidth, `the pane is not narrow: ${where}`);
  assert.ok(
    layout.header[0] >= layout.pane[0] - 1,
    `the header scrolled left of the pane: ${where}`,
  );
  assert.ok(
    layout.chooser[0] >= layout.pane[0] && layout.chooser[1] <= layout.pane[1],
    `the chooser is outside the pane: ${where}`,
  );
  assert.ok(layout.reachable, `the chooser is clipped or covered: ${where}`);
  await chooser.click();
  await $(VIEWS_MENU_ITEM).waitForDisplayed();
  // Every row shows whole, its icon at the left edge and its shortcut at the right: nothing clips it.
  const clipped = await browser.execute(
    (selector) =>
      [...document.querySelectorAll(selector)]
        .filter((item) => {
          const box = item.getBoundingClientRect();
          const y = box.top + box.height / 2;
          return [box.left + 2, box.right - 2].some(
            (x) => !item.contains(document.elementFromPoint(x, y)),
          );
        })
        .map((item) => item.textContent),
    VIEWS_MENU_ITEM,
  );
  assert.deepEqual(clipped, [], 'menu rows the pane cuts off');
  await chooser.click();
  await $(VIEWS_MENU_ITEM).waitForExist({ reverse: true });
}
