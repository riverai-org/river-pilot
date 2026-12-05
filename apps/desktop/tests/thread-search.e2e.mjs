import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { seedThreadOnReload } from './navigation-fixture.mjs';
import { seedLongTranscript } from './transcript-fixture.mjs';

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
  assert.equal(response.error, undefined);
  return response.result;
}

/** A finished turn whose two file reads fold into one exploration group. */
function seedExploration(threadId) {
  const db = new DatabaseSync(join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'));
  try {
    db.exec('PRAGMA busy_timeout=5000; BEGIN IMMEDIATE');
    const insert = db.prepare('INSERT INTO items(thread_id,id,body,seq) VALUES(?,?,?,?)');
    const at = (offset) => new Date(1800000000000 + offset * 1000).toISOString();
    const items = [
      { id: 'explore-user', kind: 'user', text: 'Find the settings file' },
      {
        id: 'explore-read-1',
        kind: 'tool',
        tool: { name: 'read_file', arguments: { path: 'src/alpha.rs' }, output: 'fn alpha() {}' },
      },
      {
        id: 'explore-read-2',
        kind: 'tool',
        tool: {
          name: 'read_file',
          arguments: { path: 'src/needle_settings.rs' },
          output: 'fn settings() {}',
        },
      },
      { id: 'explore-reply', kind: 'assistant', text: 'The settings live in one file.' },
    ];
    items.forEach((item, index) =>
      insert.run(
        threadId,
        item.id,
        JSON.stringify({
          text: '',
          ...item,
          threadId,
          state: 'complete',
          at: at(index),
          doneAt: at(index),
        }),
        90000 + index,
      ),
    );
    db.exec('COMMIT');
  } finally {
    db.close();
  }
}

async function visible(itemId, attribute = 'data-item-id') {
  return browser.execute(
    (itemId, attribute) => {
      const viewport = document.querySelector('.messages');
      const row = viewport?.querySelector(`[${attribute}="${window.CSS.escape(itemId)}"]`);
      if (!row) return false;
      const a = row.getBoundingClientRect();
      const b = viewport.getBoundingClientRect();
      return a.bottom > b.top && a.top < b.bottom;
    },
    itemId,
    attribute,
  );
}

/** Opens the context menu of a thread's title row in the search results. */
async function titleMenu(threadId) {
  // The embedded driver does not deliver secondary clicks as contextmenu events.
  await browser.execute((threadId) => {
    const row = document.querySelector(`[data-match-thread="${threadId}"]`);
    const rect = row.getBoundingClientRect();
    row.dispatchEvent(
      new MouseEvent('contextmenu', {
        bubbles: true,
        clientX: rect.left + 20,
        clientY: rect.top + 10,
      }),
    );
  }, threadId);
  await $('.context-menu').waitForDisplayed();
}

/** Clicks one of a thread's hover actions beside its title row in the search results. */
async function titleAction(threadId, label) {
  await browser.execute((threadId) => {
    const rule = [...document.styleSheets]
      .flatMap((sheet) => [...sheet.cssRules])
      .find((rule) =>
        rule.selectorText?.includes('.search-thread-row:focus-within .thread-actions'),
      );
    // Background WebViews skip :hover and :focus-within, so emulate them via CSSOM.
    const sheet = rule.parentStyleSheet;
    sheet.insertRule(
      rule.cssText.replaceAll(':focus-within', '.test-row-focus'),
      sheet.cssRules.length,
    );
    document
      .querySelector(`[data-match-thread="${threadId}"]`)
      .closest('.search-thread-row')
      .classList.add('test-row-focus');
  }, threadId);
  await $(`.search-thread-row [aria-label="${label}"]`).click();
}

async function placement(threadId) {
  return (await invoke('snapshot')).threads.find((thread) => thread.id === threadId).placement;
}

/** Makes `threadId` a retired subthread of `parent` whose delegation finished. */
function finishSubthread(threadId, parent) {
  const db = new DatabaseSync(join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'));
  try {
    db.exec('PRAGMA busy_timeout=5000');
    db.prepare(
      "UPDATE threads SET body=json_set(body,'$.parent',?,'$.delegation','finished','$.placement','retired') WHERE id=?",
    ).run(parent, threadId);
  } finally {
    db.close();
  }
}

function searchBoxState() {
  return browser.execute(() => {
    const box = document.querySelector('input[aria-label="Search threads"]');
    return {
      focused: document.activeElement === box,
      selected: box.selectionStart === 0 && box.selectionEnd === box.value.length,
      value: box.value,
    };
  });
}

describe('Sidebar search', () => {
  it('finds titles and messages from one box, opens them, and keeps the results', async () => {
    await $('.status-bar').waitForExist();
    const id = randomUUID();
    const other = randomUUID();
    for (const [threadId, title] of [
      [id, 'Long history'],
      [other, 'Recent thread'],
    ]) {
      await invoke('workflow', {
        threadId,
        operation: 'create',
        input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
    }
    // 2,400 items; "Inspect result 3" sits about 23 pages back from the end.
    seedLongTranscript(id);
    seedExploration(other);
    await seedThreadOnReload(other);
    await browser.refresh();
    await $('.status-bar').waitForExist();

    await $('nav[aria-label="Threads"]').waitForDisplayed();
    await $('textarea[aria-label="Message"]').click();
    await browser.keys(['Meta', 'Shift', 'f']);
    const box = $('input[aria-label="Search threads"]');
    await browser.waitUntil(async () => (await searchBoxState()).focused, {
      timeoutMsg: '⌘⇧F did not focus the search box',
    });

    // A title match shows at once and opens its thread.
    await box.setValue('long HIST');
    const title = $(`section[aria-label="Threads"] [data-match-thread="${id}"]`);
    await title.waitForDisplayed();
    assert.equal(await $('nav[aria-label="Threads"]').isExisting(), false);
    await title.click();
    await browser.waitUntil(async () => (await invoke('snapshot')).view.selected === id);
    assert.equal(await title.getAttribute('aria-current'), 'true');
    await $('[aria-label="Back"]').click();
    await browser.waitUntil(async () => (await invoke('snapshot')).view.selected === other);
    await $('[aria-label="Forward"]').click();
    await browser.waitUntil(async () => (await invoke('snapshot')).view.selected === id);
    assert.equal(await box.getValue(), 'long HIST');

    await box.setValue('"Inspect result 3" from:user');
    await browser.waitUntil(async () => (await $$('.search-hit').length) > 0, {
      timeoutMsg: 'search returned no matches',
    });
    const group = await $('.search-group-title').getText();
    assert.equal(group, 'Long history');
    assert.match(await $('.search-explain').getText(), /Inspect result 3/);
    assert.equal(await $('.search-hit mark').getText(), 'Inspect result 3');

    await browser.execute(() => {
      window.searchHighlights = new Set();
      window.searchHighlightObserver = new window.MutationObserver((records) => {
        for (const { target: row } of records) {
          const id = row.dataset.itemId ?? row.dataset.callId;
          if (!id || !row.classList.contains('search-revealed')) continue;
          const viewport = row.closest('.messages')?.getBoundingClientRect();
          const bounds = row.getBoundingClientRect();
          if (viewport && bounds.bottom > viewport.top && bounds.top < viewport.bottom)
            window.searchHighlights.add(id);
        }
      });
      window.searchHighlightObserver.observe(document.body, {
        attributes: true,
        attributeFilter: ['class'],
        subtree: true,
      });
    });
    await $$('.search-hit')[0].click();
    await browser.waitUntil(() => visible('history-3-0'), {
      timeout: 15000,
      timeoutMsg: 'the matched message was never scrolled into view',
    });
    assert.equal(await browser.execute(() => window.searchHighlights.has('history-3-0')), true);
    assert.equal((await invoke('snapshot')).view.selected, id);

    // The pane and its results stay; another query opens a second match.
    assert.equal(await $('.search-pane').isDisplayed(), true);
    assert.equal(await $('.search-hit[aria-current="true"]').isExisting(), true);
    await box.setValue('"Inspect result 150" from:user');
    await browser.waitUntil(
      async () =>
        (await $('.search-hit mark')
          .getText()
          .catch(() => '')) === 'Inspect result 150',
    );
    await $$('.search-hit')[0].click();
    await browser.waitUntil(() => visible('history-150-0'), { timeout: 15000 });
    assert.equal(await $('.search-pane').isDisplayed(), true);

    // A call folded inside a finished turn's exploration group opens and shows.
    await box.setValue('needle tool:read_file');
    await browser.waitUntil(
      async () =>
        (await $('.search-group-title')
          .getText()
          .catch(() => '')) === 'Recent thread',
      { timeoutMsg: 'the tool call was not found' },
    );
    await $$('.search-hit')[0].click();
    await browser.waitUntil(() => visible('explore-read-2', 'data-call-id'), {
      timeout: 15000,
      timeoutMsg: 'the matched call was never shown',
    });
    assert.deepEqual(
      await browser.execute(() => {
        const call = document.querySelector('.messages [data-call-id="explore-read-2"]');
        return {
          revealed: window.searchHighlights.has('explore-read-2'),
          open: call.open,
          group: call.closest('.tool-group')?.open,
        };
      }),
      { revealed: true, open: true, group: true },
    );
    await browser.execute(() => window.searchHighlightObserver.disconnect());
    await $('[aria-label="Back"]').click();
    await browser.waitUntil(async () => (await invoke('snapshot')).view.selected === id);
    await browser.waitUntil(() => visible('history-150-0'), { timeout: 15000 });
    await $('[aria-label="Forward"]').click();
    await browser.waitUntil(async () => (await invoke('snapshot')).view.selected === other);
    await browser.waitUntil(() => visible('explore-read-2', 'data-call-id'), { timeout: 15000 });
    assert.equal(await box.getValue(), 'needle tool:read_file');

    // The query survives a restart.
    await browser.refresh();
    await $('.status-bar').waitForExist();
    await $('.search-pane').waitForDisplayed();
    assert.equal(await box.getValue(), 'needle tool:read_file');

    // ⌘⇧F focuses and selects the box from anywhere.
    await $('textarea[aria-label="Message"]').click();
    await browser.keys(['Meta', 'Shift', 'f']);
    await browser.waitUntil(async () => (await searchBoxState()).focused);
    assert.deepEqual(await searchBoxState(), {
      focused: true,
      selected: true,
      value: 'needle tool:read_file',
    });

    // Esc clears the box and brings back the thread list; a second Esc leaves it.
    await browser.keys('Escape');
    await $('.search-pane').waitForExist({ reverse: true });
    await $('nav[aria-label="Threads"]').waitForDisplayed();
    assert.deepEqual(await searchBoxState(), { focused: true, selected: true, value: '' });
    await browser.keys('Escape');
    assert.equal((await searchBoxState()).focused, false);
  });

  it('offers a found thread the menu and actions of its sidebar row', async () => {
    await $('.status-bar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Shelved migration', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    // Saved content makes it a thread to retire rather than an unused one to close.
    await invoke('workflow', {
      threadId: id,
      operation: 'set_thread_instructions',
      input: { previous: '', instructions: 'Keep this thread.' },
    });
    await browser.waitUntil(async () => !(await invoke('views')).closable.includes(id), {
      timeoutMsg: 'the thread still reads as unused after it got instructions',
    });

    const box = $('input[aria-label="Search threads"]');
    await box.setValue('shelved');
    const title = `[data-match-thread="${id}"]`;
    await $(title).waitForDisplayed();
    const row = `.search-thread-row:has(> ${title})`;

    // An active thread retires from its row's hover action, as in the sidebar.
    await titleAction(id, 'Retire Shelved migration');
    await browser.waitUntil(async () => (await placement(id)) === 'retired', {
      timeoutMsg: 'the hover action did not retire the thread',
    });
    await browser.waitUntil(
      async () =>
        (await $(`${row} .search-placement`)
          .getText()
          .catch(() => '')) === 'Retired',
    );

    // A retired thread's menu offers what its Retired row's menu does.
    await titleMenu(id);
    const menu = $('.context-menu');
    await menu.$('button=Move to Active').waitForDisplayed();
    assert.equal(await menu.$('button=Move to Backlog').isExisting(), true);
    assert.equal(await menu.$('button=Retire').isExisting(), false);
    await menu.$('button=Move to Active').click();
    await browser.waitUntil(async () => (await placement(id)) === 'active', {
      timeoutMsg: 'Move to Active did not restore the retired thread',
    });
    await $(`${row} .search-placement`).waitForExist({ reverse: true });

    // Rename… renames in the search row the menu opened from.
    await titleMenu(id);
    await $('.context-menu').$('button=Rename…').click();
    const field = $(`${row} input[aria-label="Thread name"]`);
    await field.waitForDisplayed();
    await field.setValue('Shelved migration plan');
    await browser.keys('Enter');
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.find((thread) => thread.id === id).title ===
        'Shelved migration plan',
      { timeoutMsg: 'the rename from the search row was not saved' },
    );
    await browser.waitUntil(async () => (await $(title).getText()) === 'Shelved migration plan');
    assert.equal(await box.getValue(), 'shelved');
  });

  it('restores a finished subthread found by search as an independent thread', async () => {
    await $('.status-bar').waitForExist();
    const lead = randomUUID();
    const helper = randomUUID();
    for (const [threadId, title] of [
      [lead, 'Delegating lead'],
      [helper, 'Finished helper task'],
    ]) {
      await invoke('workflow', {
        threadId,
        operation: 'create',
        input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
    }
    // The sidebar shows no row for it; search is where it shows as retired.
    finishSubthread(helper, lead);
    await browser.refresh();
    await $('.status-bar').waitForExist();
    const box = $('input[aria-label="Search threads"]');
    await box.setValue('finished helper');
    const title = `[data-match-thread="${helper}"]`;
    await $(title).waitForDisplayed();
    const row = `.search-thread-row:has(> ${title})`;
    assert.equal(await $(`${row} .search-placement`).getText(), 'Retired');

    // Its menu offers a retired thread's moves.
    await titleMenu(helper);
    const menu = $('.context-menu');
    await menu.$('button=Move to Active').waitForDisplayed();
    assert.equal(await menu.$('button=Move to Backlog').isExisting(), true);
    assert.equal(await menu.$('button=Retire').isExisting(), false);
    // A click closes the menu; Escape would also clear the search box.
    await box.click();
    await menu.waitForExist({ reverse: true });

    // Its hover action moves it, leaving its parent first as the host requires.
    await titleAction(helper, 'Backlog Finished helper task');
    await browser.waitUntil(
      async () => {
        const thread = (await invoke('snapshot')).threads.find((entry) => entry.id === helper);
        return thread.placement === 'backlog' && !thread.parent && !thread.delegation;
      },
      { timeoutMsg: 'the finished subthread was not restored as an independent thread' },
    );
    await browser.waitUntil(
      async () =>
        (await $(`${row} .search-placement`)
          .getText()
          .catch(() => '')) === 'Backlog',
    );
  });
});
