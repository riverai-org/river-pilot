import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { before, describe, it } from 'mocha';
import { openView } from './workspace-views.mjs';

const VIEWS_MENU_ITEM = '[role="menu"][aria-label="Views"] [role="menuitem"]';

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
    await $('.document-view-actions [aria-label="Document view"]').waitForExist();
    await $('button[aria-label="Reveal in Finder"]').waitForExist();
    await expectChooserReachable();
  });

  it('keeps the chooser in reach beside a plan’s view switch and Build button', async () => {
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
    await $('.document-view-actions [aria-label="Document view"]').waitForExist();
    await $('.document-view-actions .plan-build').waitForExist();
    await expectChooserReachable();
  });
});

async function expectChooserReachable() {
  const chooser = $('button[aria-label="Views"]');
  await chooser.waitForExist();
  const layout = await browser.execute(() => {
    const pane = document.querySelector('.document-pane').getBoundingClientRect();
    const button = document.querySelector('button[aria-label="Views"]');
    const box = button.getBoundingClientRect();
    return {
      pane: [pane.left, pane.right],
      chooser: [box.left, box.right],
      reachable: [box.left + 2, box.right - 2].every((x) =>
        button.contains(document.elementFromPoint(x, box.top + box.height / 2)),
      ),
    };
  });
  const where = JSON.stringify(layout);
  const width = layout.pane[1] - layout.pane[0];
  assert.ok(width >= 150 && width <= 200, `the pane is not narrow: ${where}`);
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
