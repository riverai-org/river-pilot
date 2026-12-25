import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { existsSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { openView } from './workspace-views.mjs';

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
  assert.equal(response.error, undefined);
  return response.value;
}

async function localDraft(id) {
  const { drafts } = await invoke('compose_load');
  return drafts.find((draft) => draft.threadId === id)?.text;
}

async function create() {
  try {
    await $('.status-bar').waitForExist();
  } catch (error) {
    throw new Error(`${error}\n${await browser.execute(() => document.body.innerText)}`, {
      cause: error,
    });
  }
  const before = new Set((await invoke('snapshot')).threads.map((thread) => thread.id));
  await $('[aria-label="New thread"]').click();
  let created;
  await browser.waitUntil(async () => {
    const snapshot = await invoke('snapshot');
    created = snapshot.threads.find((thread) => !before.has(thread.id));
    return created && snapshot.view.selected === created.id;
  });
  await $('.messages[data-history-loaded="true"]').waitForExist();
  return created.id;
}

async function expectUnsaved(action) {
  const result = await action();
  const card = $('.sidebar .placement-undo');
  await card.waitForDisplayed();
  assert.match(await card.getText(), /unsaved work/);
  assert.equal(await card.$('.undo-foot').isExisting(), false);
  await card.$('[aria-label="Dismiss thread moves"]').click();
  return result;
}

async function undoClose(id) {
  const current = async () => (await invoke('snapshot')).threads.find((t) => t.id === id);
  await browser.waitUntil(async () => (await current())?.placement === 'retired');
  await $('.sidebar .placement-undo .undo-foot button').click();
  await browser.waitUntil(async () => (await current())?.placement === 'active');
  await $(`.thread-row[data-thread="${id}"]`).waitForExist();
  return current();
}

/** Clicks the row's Close button, which shows only on hover. */
async function closeRow(id) {
  const selector = `.thread-row[data-thread="${id}"] [aria-label="Close New thread"]`;
  await $(selector).waitForExist();
  await browser.execute((selector) => document.querySelector(selector).click(), selector);
}

async function menu(id) {
  await browser.execute((id) => {
    const row = document.querySelector(`.thread-row[data-thread="${id}"]`);
    const rect = row.getBoundingClientRect();
    row.dispatchEvent(
      new MouseEvent('contextmenu', {
        bubbles: true,
        clientX: rect.x + 20,
        clientY: rect.y + 10,
      }),
    );
  }, id);
}

const gateUrl = (name) =>
  new globalThis.URL(`/test/gates/${name}`, process.env.RIVER_PILOT_TEST_MODEL_URL);

async function gateWaiting(name) {
  const response = await fetch(gateUrl(name), { signal: globalThis.AbortSignal.timeout(3000) });
  return (await response.json()).waiting;
}

async function releaseGate(name) {
  const released = await fetch(gateUrl(name), {
    method: 'POST',
    signal: globalThis.AbortSignal.timeout(3000),
  });
  assert.equal(released.status, 204);
}

/** Waits for the host to delete thread `id`: a closed row hides on the click, before that. */
async function deletedOnHost(id) {
  await browser.waitUntil(
    async () => !(await invoke('snapshot')).threads.some((thread) => thread.id === id),
  );
}

function assertDeleted(id) {
  const db = new DatabaseSync(join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'), {
    readOnly: true,
  });
  try {
    for (const table of ['threads', 'events', 'journal', 'workspaces']) {
      const key = table === 'threads' ? 'id' : 'thread_id';
      const { count } = db.prepare(`SELECT count(*) AS count FROM ${table} WHERE ${key}=?`).get(id);
      assert.equal(count, 0, table);
    }
  } finally {
    db.close();
  }
}

describe('Close unused threads', () => {
  it('keeps exported records while Close is reversible and restores selection', async () => {
    const id = await create();
    const exported = await invoke('workflow', { threadId: id, operation: 'export' });
    assert.ok(existsSync(exported.transcript));
    const row = $(`.thread-row[data-thread="${id}"]`);
    await closeRow(id);
    await row.waitForExist({ reverse: true });
    await browser.waitUntil(async () => (await invoke('snapshot')).view.selected === null);
    assert.equal(existsSync(dirname(exported.transcript)), true);
    await undoClose(id);
    await browser.waitUntil(async () => (await invoke('snapshot')).view.selected === id);
    assert.equal(existsSync(exported.transcript), true);
    assert.equal(existsSync(process.env.RIVER_PILOT_TEST_WORKSPACE), true);
  });

  it('reserves editing shortcuts for the composer, then restores the dismissed batch from the sidebar', async () => {
    const id = await create();
    const other = randomUUID();
    await invoke('workflow', {
      threadId: other,
      operation: 'create',
      input: { title: 'Undo destination', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    const placement = async () =>
      (await invoke('snapshot')).threads.find((thread) => thread.id === id)?.placement;
    await closeRow(id);
    await browser.waitUntil(async () => (await placement()) === 'retired');
    await $('.placement-undo [aria-label="Dismiss thread moves"]').click();
    await $(`.thread-row[data-thread="${other}"] .thread-select`).click();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    const editor = $('[aria-label="Message"]');
    await editor.click();
    const undo = () => browser.keys([process.platform === 'darwin' ? 'Meta' : 'Control', 'z']);
    await undo();
    assert.equal(await placement(), 'retired');
    if (process.platform === 'linux' || process.platform === 'win32') {
      await browser.execute(() => document.execCommand('insertText', false, 'a'));
      assert.equal(await editor.getValue(), 'a');
      await $('.custom-menu-trigger=Edit').click();
      await browser.keys('ArrowDown');
      await browser.keys('Enter');
      await browser.waitUntil(async () => (await editor.getValue()) === '', {
        timeoutMsg: 'Edit → Undo should undo typing even when the menu has focus',
      });
      assert.equal(await placement(), 'retired');
    }
    await browser.execute(() =>
      document.querySelector('.sidebar nav[aria-label="Threads"]').focus(),
    );
    await undo();
    await browser.waitUntil(async () => (await placement()) === 'active', {
      timeoutMsg: 'Undo from the sidebar should work even after dismissing the card',
    });
    assert.equal((await invoke('snapshot')).view.selected, other);
  });

  it('expands a burst of moves within the sidebar, scrolls just the rows, then undoes the batch', async () => {
    const ids = Array.from({ length: 24 }, () => randomUUID());
    for (const id of ids)
      await invoke('workflow', {
        threadId: id,
        operation: 'create',
        input: { title: `Recent ${id}`, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
    await $(`[aria-label="Backlog Recent ${ids.at(-1)}"]`).waitForExist();
    const selection = (await invoke('snapshot')).view.selected;
    await browser.execute((ids) => {
      for (const id of ids) document.querySelector(`[aria-label="Backlog Recent ${id}"]`).click();
    }, ids);
    const allAt = async (placement) => {
      const { threads } = await invoke('snapshot');
      return ids.every((id) => threads.find((t) => t.id === id)?.placement === placement);
    };
    await browser.waitUntil(() => allAt('backlog'));
    const expand = $('.placement-undo [aria-label="Show moves"]');
    await expand.click();
    const layout = await browser.execute(() => {
      const rows = document.querySelector('.undo-rows');
      rows.scrollTop = 100;
      const rect = (selector) => document.querySelector(selector).getBoundingClientRect();
      return {
        top: rect('.placement-undo').top - rect('.sidebar-top').bottom,
        bottom: rect('.sidebar').bottom - rect('.placement-undo').bottom,
        head: rect('.undo-head').bottom <= rect('.undo-rows').top,
        foot: rect('.undo-foot').top >= rect('.undo-rows').bottom,
        scroll: rows.scrollTop,
      };
    });
    assert.ok(layout.top >= 0 && layout.top < 24 && layout.bottom >= 0, JSON.stringify(layout));
    assert.ok(layout.head && layout.foot && layout.scroll > 0, JSON.stringify(layout));
    await $('[aria-label="Collapse moves"]').click();
    await expand.click();
    assert.equal(
      await browser.execute(() => document.querySelector('.undo-rows').scrollTop),
      layout.scroll,
    );
    await $('.undo-all').click();
    await browser.waitUntil(() => allAt('active'));
    await $('.placement-undo').waitForExist({ reverse: true });
    assert.equal((await invoke('snapshot')).view.selected, selection);
  });

  it('closes an empty thread created in a watched warp on a shared workspace', async () => {
    const captain = randomUUID();
    await invoke('workflow', {
      threadId: captain,
      operation: 'create',
      input: { title: 'Captain', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    const warp = (input) => invoke('workflow', { threadId: captain, operation: 'warp', input });
    const group = await warp({ op: 'create', name: 'Harness' });
    await warp({ op: 'assign', warp: group.id });
    await invoke('workflow', {
      threadId: captain,
      operation: 'watch',
      input: { op: 'subscribe', scope: 'warp' },
    });
    const captainRow = $(`.thread-row[data-thread="${captain}"]`);
    await captainRow.$('[aria-label="Retire Captain"]').waitForExist();
    assert.equal(await captainRow.$('[aria-label="Close Captain"]').isExisting(), false);

    const before = new Set((await invoke('snapshot')).threads.map((thread) => thread.id));
    await $('[aria-label="New thread in Harness"]').click();
    let created;
    await browser.waitUntil(async () => {
      created = (await invoke('snapshot')).threads.find((thread) => !before.has(thread.id));
      return created?.warp === group.id;
    });
    assert.equal(
      created.cwd,
      (await invoke('snapshot')).threads.find((thread) => thread.id === captain).cwd,
    );
    assert.equal(created.closable, true);
    const row = $(`.thread-row[data-thread="${created.id}"]`);
    await closeRow(created.id);
    await row.waitForExist({ reverse: true });
    const banner = $('[aria-label="Reported error"]');
    assert.equal(await banner.isExisting(), false);
    const restored = await undoClose(created.id);
    assert.equal(restored.warp, group.id);
    assert.equal(restored.cwd, created.cwd);
  });

  it('offers Close once for an unused thread and keeps Delete behind confirmation', async () => {
    const id = await create();
    await invoke('act', { action: { action: 'set_title', id, title: 'Unused named thread' } });
    await menu(id);
    await $('[role="menuitem"]=Close unused thread').click();
    await $(`.thread-row[data-thread="${id}"]`).waitForExist({ reverse: true });

    const retired = $('button.section-toggle*=Retired');
    await retired.click();
    await $(`.thread-list[data-placement="retired"] [data-thread="${id}"]`).waitForExist();
    await menu(id);
    const remove = $('[role="menuitem"]=Delete…');
    await remove.waitForDisplayed();
    assert.equal(await $('[role="menuitem"]=Close unused thread').isExisting(), false);
    await remove.click();
    await $('.delete-dialog').$('button=Cancel').click();
    await retired.click();
    const restored = await undoClose(id);
    assert.equal(restored.title, 'Unused named thread');
  });

  it('discards a new thread left unused, and keeps one with a draft or a name', async () => {
    const other = randomUUID();
    await invoke('workflow', {
      threadId: other,
      operation: 'create',
      input: { title: 'Somewhere else', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    const leave = async () => {
      await $(`.thread-row[data-thread="${other}"] .thread-select`).click();
      await $(`.thread-row.selected[data-thread="${other}"]`).waitForExist();
    };
    const discarded = async (id) => {
      await $(`.thread-row[data-thread="${id}"]`).waitForExist({ reverse: true });
      await deletedOnHost(id);
      assertDeleted(id);
    };

    const unused = await create();
    await leave();
    await discarded(unused);
    const banner = $('[aria-label="Reported error"]');
    assert.equal(await banner.isExisting(), false);

    const drafted = await create();
    await $('[aria-label="Message"]').setValue('Not sent yet');
    await leave();
    const named = await create();
    await invoke('act', { action: { action: 'set_title', id: named, title: 'Kept for later' } });
    await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === 'Kept for later');
    await leave();

    // A sent message leaves the thread untitled until its title is made; the
    // host keeps it, and its row never leaves the list meanwhile.
    const used = await create();
    await $('[aria-label="Message"]').setValue('gated title fixture kept');
    await $('button[aria-label="Send"]').waitForEnabled();
    await $('button[aria-label="Send"]').click();
    await $('.message.user').waitForExist();
    await browser.waitUntil(() => gateWaiting('title-kept'), {
      timeoutMsg: 'the title request never reached its gate',
    });
    assert.equal(
      (await invoke('snapshot')).threads.find((thread) => thread.id === used).untitled,
      true,
    );
    await browser.execute((id) => {
      const row = () => document.querySelector(`.thread-row[data-thread="${id}"]`);
      window.__usedRowLeft = false;
      window.__usedRowObserver = new window.MutationObserver(() => {
        if (!row()) window.__usedRowLeft = true;
      });
      window.__usedRowObserver.observe(document.body, { subtree: true, childList: true });
    }, used);
    await leave();

    // Leaves are handled in order, so a later discard means all were weighed.
    const later = await create();
    await leave();
    await discarded(later);
    for (const id of [drafted, named, used])
      assert.ok(
        (await invoke('snapshot')).threads.some((thread) => thread.id === id),
        `thread ${id} was kept`,
      );
    assert.equal(await localDraft(drafted), 'Not sent yet');
    assert.equal(
      await browser.execute(() => {
        window.__usedRowObserver.disconnect();
        return window.__usedRowLeft;
      }),
      false,
      'the row of a thread in use stayed in the list',
    );
    assert.equal(await banner.isExisting(), false);
    await releaseGate('title-kept');
  });

  it('keeps a new thread you return to before the check of it answers', async () => {
    const other = randomUUID();
    await invoke('workflow', {
      threadId: other,
      operation: 'create',
      input: { title: 'Back and forth', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    const select = async (id) => {
      await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
      await $(`.thread-row.selected[data-thread="${id}"]`).waitForExist();
    };
    const fresh = await create();
    // Holds every `views` read until released.
    await browser.execute(() => {
      const fetch = window.fetch;
      const viewsUrl = window.__TAURI_INTERNALS__.convertFileSrc('views', 'ipc');
      window.heldViews = [];
      window.releaseViews = () => {
        window.fetch = fetch;
        for (const release of window.heldViews.splice(0)) release();
      };
      window.fetch = async (url, options) => {
        if (url === viewsUrl) await new Promise((resolve) => window.heldViews.push(resolve));
        return fetch(url, options);
      };
    });
    try {
      await select(other);
      await browser.waitUntil(() => browser.execute(() => window.heldViews.length > 0), {
        timeoutMsg: 'leaving the new thread never asked whether it is unused',
      });
      await select(fresh);
      await $('[aria-label="Message"]').setValue('Came back to write this');
    } finally {
      await browser.execute(() => window.releaseViews());
    }
    // Leaves are handled in order: a later unused thread's discard means the
    // held check has been weighed.
    await select(other);
    const later = await create();
    await select(other);
    await $(`.thread-row[data-thread="${later}"]`).waitForExist({ reverse: true });
    assert.ok(
      (await invoke('snapshot')).threads.some((thread) => thread.id === fresh),
      'the thread returned to was kept',
    );
    await browser.waitUntil(async () => (await localDraft(fresh)) === 'Came back to write this');
  });

  it('offers only retirement for an unopened thread with a saved draft', async () => {
    const id = randomUUID();
    const draft = 'Saved before restarting';
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Unopened draft', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await invoke('act', { action: { action: 'save_draft', id, draft } });
    assert.notEqual((await invoke('snapshot')).view.selected, id);
    await $(`.thread-row[data-thread="${id}"] [aria-label="Retire Unopened draft"]`).waitForExist();
    assert.equal(
      await $(`.thread-row[data-thread="${id}"] [aria-label="Close Unopened draft"]`).isExisting(),
      false,
    );
    await menu(id);
    await $('[role="menuitem"]=Retire').waitForDisplayed();
    assert.equal(await $('[role="menuitem"]=Close unused thread').isExisting(), false);
    await browser.keys('Escape');
    await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    await browser.waitUntil(async () => (await $('[aria-label="Message"]').getValue()) === draft);
    assert.equal(
      (await invoke('snapshot')).threads.find((thread) => thread.id === id).draft,
      draft,
    );
  });

  for (const label of ['Instructions', 'Scratchpad']) {
    it(`preserves an unsaved ${label} draft opened from the workspace`, async () => {
      const id = await create();
      const noun = label.toLowerCase();
      const text = 'Keep this local editor work';
      await openView(label);
      await $(`.thread-${noun}`).$('button=Editor').click();
      const input = $(`.thread-${noun} textarea`);
      await input.setValue(text);
      assert.equal(
        (await invoke('snapshot')).threads.find((thread) => thread.id === id).document,
        '',
      );
      const close = $(`.thread-row[data-thread="${id}"] [aria-label="Close New thread"]`);
      await expectUnsaved(() => closeRow(id));
      assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);
      await browser.waitUntil(async () => await close.isEnabled());
      const thread = (await invoke('snapshot')).threads.find((thread) => thread.id === id);
      assert.equal(thread.placement, 'active');
      assert.equal(await input.getValue(), text);
      const stored = await browser.execute(
        (key) => window.localStorage.getItem(key),
        `river-pilot-${noun}-draft-${id}`,
      );
      assert.equal(JSON.parse(stored).text, text);
    });
  }

  it('preserves a new plan before its debounced save and after switching threads', async () => {
    const id = await create();
    const text = 'Keep this pending plan content';
    const key = `river-pilot-plan-draft-${id}-new`;
    await openView('Plans');
    await $('[aria-label="New plan"]').click();
    await $('[aria-label="Plan Markdown"]').waitForDisplayed();
    const before = await expectUnsaved(() =>
      browser.executeAsync(
        (id, key, text, done) => {
          const input = document.querySelector('[aria-label="Plan Markdown"]');
          input.focus();
          document.execCommand('insertText', false, text);
          // The editor reads the edit in a mutation-observer microtask; the debounced save is a timer.
          window.queueMicrotask(() => {
            const stored = window.localStorage.getItem(key);
            const persisted = stored && JSON.parse(stored).plan.includes(text);
            document
              .querySelector(`.thread-row[data-thread="${id}"] [aria-label="Close New thread"]`)
              .click();
            done({ persisted: Boolean(persisted) });
          });
        },
        id,
        key,
        text,
      ),
    );
    assert.equal(before.persisted, false, 'Close must happen before the edited plan is persisted');
    assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);
    assert.ok((await invoke('snapshot')).threads.some((thread) => thread.id === id));
    assert.ok((await $('[aria-label="Plan Markdown"]').getText()).includes(text));
    assert.ok(
      JSON.parse(
        await browser.execute((key) => window.localStorage.getItem(key), key),
      ).plan.includes(text),
    );
    await create();
    await expectUnsaved(async () => {
      await menu(id);
      await $('[role="menuitem"]=Close unused thread').click();
    });
    assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);
    await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
    await $('[aria-label="Plan Markdown"]').waitForDisplayed();
    assert.ok((await $('[aria-label="Plan Markdown"]').getText()).includes(text));
    assert.ok((await invoke('snapshot')).threads.some((thread) => thread.id === id));
  });

  it('preserves a typed draft when closed before its debounced save', async () => {
    const id = await create();
    await expectUnsaved(async () => {
      await menu(id);
      await browser.execute(() => {
        const input = document.querySelector('[aria-label="Message"]');
        Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value').set.call(
          input,
          'Keep this unsent work',
        );
        input.dispatchEvent(new Event('input', { bubbles: true }));
        [...document.querySelectorAll('[role="menuitem"]')]
          .find((button) => button.textContent === 'Close unused thread')
          .click();
      });
    });
    assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);
    const thread = (await invoke('snapshot')).threads.find((thread) => thread.id === id);
    assert.equal(thread.placement, 'active');
    await browser.waitUntil(async () => (await localDraft(id)) === 'Keep this unsent work');
    assert.equal(await $('[aria-label="Message"]').getValue(), 'Keep this unsent work');
  });

  it('offers unsaved Instructions back when another client discards the thread', async () => {
    const id = await create();
    const text = 'Report every result before moving on.';
    await openView('Instructions');
    await $('.thread-instructions').$('button=Editor').click();
    await $('.thread-instructions textarea').setValue(text);
    // Another client leaves the same new thread; its owner sees nothing in
    // use, since this text is only on this machine, and deletes it.
    assert.equal(
      await invoke('act', { action: { action: 'close_thread', id, ifUntitled: true } }),
      null,
    );
    await browser.waitUntil(
      async () => !(await invoke('snapshot')).threads.some((thread) => thread.id === id),
    );
    // The window draws the deletion a frame after the host has it; until then
    // the pane is the deleted thread's, and Show right pane would act on it.
    await $(`.thread-row[data-thread="${id}"]`).waitForExist({ reverse: true });
    await openView('Status board');
    const card = $(`.orphan-draft[data-kind="instructions"][data-thread-id="${id}"]`);
    await card.waitForDisplayed();
    assert.match(await card.getText(), /Report every result before moving on\./);
    await card.$('button=Copy').click();
    assert.equal(await browser.execute(() => window.__riverPilotClipboard), text);
    await card.$('button=Dismiss').click();
    await card.waitForExist({ reverse: true });
    assert.equal(
      await browser.execute(
        (key) => window.localStorage.getItem(key),
        `river-pilot-instructions-draft-${id}`,
      ),
      null,
    );
  });

  it('offers back a new plan when another client discards the thread', async () => {
    const id = await create();
    const key = `river-pilot-plan-draft-${id}-new`;
    await openView('Plans');
    await $('[aria-label="New plan"]').click();
    await $('[aria-label="Plan Markdown"]').waitForDisplayed();
    await browser.execute(() => {
      document.querySelector('[aria-label="Plan Markdown"]').focus();
      document.execCommand('insertText', false, 'Plan typed on this machine only');
    });
    await browser.waitUntil(async () =>
      String(await browser.execute((key) => window.localStorage.getItem(key), key)).includes(
        'Plan typed on this machine only',
      ),
    );
    assert.equal(
      await invoke('act', { action: { action: 'close_thread', id, ifUntitled: true } }),
      null,
    );
    await deletedOnHost(id);
    await $(`.thread-row[data-thread="${id}"]`).waitForExist({ reverse: true });
    await openView('Status board');
    const card = $(`.orphan-draft[data-kind="plan"][data-thread-id="${id}"]`);
    await card.waitForDisplayed();
    assert.match(await card.getText(), /Plan typed on this machine only/);
    await card.$('button=Dismiss').click();
    await card.waitForExist({ reverse: true });
    assert.equal(await browser.execute((key) => window.localStorage.getItem(key), key), null);
  });

  it('offers back editor text for a thread deleted while this window was closed', async () => {
    const gone = randomUUID();
    await browser.execute(
      (key) =>
        window.localStorage.setItem(
          key,
          JSON.stringify({ previous: '', text: 'Written before the restart.' }),
        ),
      `river-pilot-scratchpad-draft-${gone}`,
    );
    await browser.refresh();
    await $('.status-bar').waitForExist();
    await openView('Status board');
    const card = $(`.orphan-draft[data-kind="scratchpad"][data-thread-id="${gone}"]`);
    await card.waitForDisplayed();
    assert.match(await card.getText(), /Written before the restart\./);
    await card.$('button=Dismiss').click();
    await card.waitForExist({ reverse: true });
    assert.equal(
      await browser.execute(
        (key) => window.localStorage.getItem(key),
        `river-pilot-scratchpad-draft-${gone}`,
      ),
      null,
    );
  });

  it('offers a draft for recovery when another client closes its unused thread', async () => {
    const id = await create();
    await $('[aria-label="Message"]').setValue('Draft another client orphaned');
    await browser.waitUntil(async () => (await localDraft(id)) === 'Draft another client orphaned');
    // Another attached client sees an empty host draft and closes the thread on the daemon.
    await invoke('act', { action: { action: 'close_thread', id } });
    await browser.waitUntil(
      async () => !(await invoke('snapshot')).threads.some((thread) => thread.id === id),
    );
    await $(`.thread-row[data-thread="${id}"]`).waitForExist({ reverse: true });
    await openView('Status board');
    const card = $(`.orphan-draft[data-kind="draft"][data-thread-id="${id}"]`);
    await card.waitForDisplayed();
    assert.match(await card.getText(), /Draft another client orphaned/);
    assert.equal(await localDraft(id), 'Draft another client orphaned', 'still on disk');

    const before = new Set((await invoke('snapshot')).threads.map((thread) => thread.id));
    await card.$('button=Restore into a new thread').click();
    let restored;
    await browser.waitUntil(async () => {
      const snapshot = await invoke('snapshot');
      restored = snapshot.threads.find((thread) => !before.has(thread.id));
      return restored && snapshot.view.selected === restored.id;
    });
    await browser.waitUntil(
      async () =>
        (await $('[aria-label="Message"]').getValue()) === 'Draft another client orphaned',
    );
    await browser.waitUntil(
      async () => (await localDraft(restored.id)) === 'Draft another client orphaned',
    );
    await browser.waitUntil(async () => (await localDraft(id)) === undefined);
    assert.equal(await card.isExisting(), false);
  });
});
