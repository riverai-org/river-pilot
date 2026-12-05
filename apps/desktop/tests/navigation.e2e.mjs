import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { startDecisionFixture } from './needs-decision-fixture.mjs';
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
  if (response.error) throw new Error(response.error);
  return response.value;
}
const workflow = (threadId, operation, input = {}) =>
  invoke('workflow', { threadId, operation, input });
const current = () =>
  browser.execute(() => JSON.parse(window.sessionStorage.getItem('river-pilot-navigation')));
/** Whether the workspace pane shows beside the chat. */
const pane = () => browser.execute(() => document.querySelector('.app').dataset.right);
async function title(expected) {
  await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === expected);
}
async function restored(target) {
  await browser
    .waitUntil(async () =>
      browser.execute(
        (top) => Math.abs(document.querySelector('.status-history').scrollTop - top) <= 1,
        target,
      ),
    )
    .catch(async (error) => {
      const state = await browser.execute(() => {
        const history = document.querySelector('.status-history');
        return {
          scrollTop: history?.scrollTop,
          scrollHeight: history?.scrollHeight,
          clientHeight: history?.clientHeight,
          rows: history?.querySelectorAll('[data-status-id]').length,
          first: history?.querySelector('[data-status-id]')?.getAttribute('data-status-id'),
          navigation: JSON.parse(window.sessionStorage.getItem('river-pilot-navigation') ?? 'null')
            ?.current,
        };
      });
      throw new Error(
        `the status board did not restore scrollTop ${target}: ${JSON.stringify(state)}`,
        {
          cause: error,
        },
      );
    });
}
async function select(id) {
  const button = $(`.thread-row[data-thread="${id}"] .thread-select`);
  await button.scrollIntoView();
  await button.click();
}
async function pointer(button) {
  await browser.execute((button) => {
    const target = document.elementFromPoint(10, 10) ?? document.body;
    for (const type of ['mousedown', 'mouseup']) {
      const event = new MouseEvent(type, {
        view: window,
        button,
        buttons: 0,
        bubbles: true,
        cancelable: true,
        composed: true,
        clientX: 10,
        clientY: 10,
      });
      target.dispatchEvent(event);
      if (type === 'mouseup' && !event.defaultPrevented) {
        if (button === 3) window.history.back();
        if (button === 4) window.history.forward();
      }
    }
  }, button);
}
async function aligned() {
  const { index, expected } = await browser.execute(() => {
    const state = JSON.parse(window.sessionStorage.getItem('river-pilot-navigation'));
    return { index: window.history.state?.riverPilot, expected: (state.base ?? 0) + state.back.length };
  });
  assert.equal(index, expected);
}
async function key(key) {
  assert.equal(
    await browser.execute(
      (key) =>
        document.activeElement.dispatchEvent(
          new window.KeyboardEvent('keydown', {
            key,
            metaKey: true,
            bubbles: true,
            cancelable: true,
          }),
        ),
      key,
    ),
    false,
  );
}

describe('Navigation history', () => {
  it('restores status-board scroll and follows buttons, mouse, keys, documents, filters and reload', async () => {
    await $('.status-bar').waitForExist();
    const observer = randomUUID();
    const ids = Array.from({ length: 36 }, () => randomUUID());
    await workflow(observer, 'create', {
      title: 'Navigation board',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
    });
    for (const [index, id] of ids.entries())
      await workflow(id, 'create', {
        title: `Navigation target ${index}`,
        cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
      });
    await select(observer);
    await workflow(observer, 'ui', { action: 'open_document', document: 'status' });
    await $('#panel-needs:not([hidden]) .status-history').waitForDisplayed();
    await browser.waitUntil(
      async () => (await current()).current.location.document?.kind === 'needs',
    );
    await $(
      `#panel-needs .status-history [data-link-kind="thread"][data-link-id="${ids.at(-1)}"]`,
    ).waitForExist();
    const target = await browser.execute(() => {
      const history = document.querySelector('.status-history');
      history.scrollTop = 320;
      history.dispatchEvent(new Event('scroll', { bubbles: true }));
      return history.scrollTop;
    });
    assert.equal(target, 320);
    const chip = await browser.execute(() => {
      const history = document.querySelector('.status-history');
      const top = history.getBoundingClientRect().top;
      const row = [...history.querySelectorAll('[data-status-id]')].find(
        (row) => row.getBoundingClientRect().top > top + 64,
      );
      return row.querySelector('[data-link-kind="thread"]').getAttribute('data-link-id');
    });
    await browser.execute(
      (id) =>
        document
          .querySelector(`#panel-needs [data-link-kind="thread"][data-link-id="${id}"]`)
          .click(),
      chip,
    );
    const destinationTitle = `Navigation target ${ids.indexOf(chip)}`;
    await title(destinationTitle);
    const opened = (await current()).current.location;
    assert.equal(opened.document?.kind, 'needs');
    assert.ok(opened.statusEvent);
    assert.ok((await $('[aria-label="Back"]').getAttribute('title')).includes('Status board'));
    await $('[aria-label="Back"]').click();
    await title('Navigation board');
    await restored(target);
    await $('[aria-label="Forward"]').click();
    await title(destinationTitle);
    await pointer(3);
    await title('Navigation board');
    await pointer(4);
    await title(destinationTitle);
    await key('[');
    await title('Navigation board');
    await key(']');
    await title(destinationTitle);
    await key('[');
    await title('Navigation board');
    const beforeReload = await current();
    await browser.refresh();
    await title('Navigation board');
    await $('#panel-needs:not([hidden]) .status-history').waitForDisplayed();
    assert.equal((await current()).back.length, beforeReload.back.length);
    assert.equal((await current()).forward.length, beforeReload.forward.length);
    await aligned();
    await restored(target);
    await key(']');
    await title(destinationTitle);
    await aligned();
    await openView('Instructions');
    await $('#panel-instructions:not([hidden])').waitForDisplayed();
    const documentHistory = await current();
    await openView('Instructions');
    assert.equal((await current()).back.length, documentHistory.back.length);
    await key('[');
    await $('#panel-needs:not([hidden])').waitForDisplayed();
    await key(']');
    await $('#panel-instructions:not([hidden])').waitForDisplayed();
    const warp = await workflow(chip, 'warp', { op: 'create', name: 'Navigation warp' });
    await workflow(chip, 'warp', { op: 'assign', warp: warp.id });
    await openView('Status board');
    await $('#panel-needs:not([hidden]) .status-history').waitForDisplayed();
    await browser.execute(() => {
      const history = document.querySelector('#panel-needs .status-history');
      history.scrollTop = history.scrollHeight;
      history.dispatchEvent(new Event('scroll', { bubbles: true }));
    });
    const warpChip = $(`#panel-needs [data-link-kind="warp"][data-link-id="${warp.id}"]`);
    await warpChip.waitForExist();
    await warpChip.scrollIntoView();
    await warpChip.click();
    await $(`[data-warp-filter="${warp.id}"]`).waitForDisplayed();
    await key('[');
    await $('[data-warp-filter]').waitForExist({ reverse: true });
    await key(']');
    await $(`[data-warp-filter="${warp.id}"]`).waitForDisplayed();
    await $('[aria-label="Clear warp filter"]').click();
    await $('[data-warp-filter]').waitForExist({ reverse: true });
    const beforeAgentOpen = (await current()).back.length;
    await workflow(chip, 'ui', { action: 'open_document', document: 'scratchpad' });
    await $('#panel-scratchpad:not([hidden])').waitForDisplayed();
    assert.equal((await current()).back.length, beforeAgentOpen + 1);
    await key('[');
    await $('#panel-needs:not([hidden])').waitForDisplayed();
    assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);
  });

  it('shows the status board only on the thread that opened it', async () => {
    const observer = randomUUID();
    const empty = randomUUID();
    const owner = randomUUID();
    for (const [id, name] of [
      [observer, 'Global board'],
      [empty, 'Empty workspace'],
      [owner, 'Question owner'],
    ])
      await workflow(id, 'create', { title: name, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE });
    await invoke('act', { action: { action: 'set_delegate', id: owner, delegate: true } });
    const finish = await startDecisionFixture(invoke, owner, [
      {
        kind: 'decision',
        title: 'Choose scope',
        question: 'Which scope should I use?',
        blocked_on: 'Scope needs confirmation.',
        options: ['Narrow', 'Wide'],
        url: `thread:${owner}`,
      },
    ]);
    try {
      await select(observer);
      await workflow(observer, 'ui', { action: 'open_document', document: 'status' });
      await browser.waitUntil(
        async () => {
          for (const row of await $$(
            '#panel-needs:not([hidden]) .status-events li[data-status-kind="question"]',
          ))
            if (
              (await row.getText()).includes('Which scope should I use?') &&
              (await row.isDisplayed())
            )
              return true;
          return false;
        },
        { timeoutMsg: "The status board never showed the owner's question in its live history" },
      );
      await select(empty);
      await title('Empty workspace');
      await $('.workspace-panel:not([hidden])').waitForExist({ reverse: true });
      assert.equal((await current()).current.location.document, undefined);
      // Going back from an empty thread to a thread that left its pane open restores its pane.
      await select(observer);
      await title('Global board');
      assert.equal(await pane(), 'shown');
      await $('#panel-needs:not([hidden])').waitForDisplayed();
      const decision = (await invoke('snapshot')).needsHuman.find(
        (need) => need.threadId === owner,
      );
      assert.ok(decision?.question);
      const link = $(
        `#panel-needs [data-need-id="${decision.id}"] .need-declaration .status-link-thread`,
      );
      await link.scrollIntoView();
      await link.click();
      await title('Question owner');
      await $('.workspace-panel:not([hidden])').waitForExist({ reverse: true });
      await browser.waitUntil(async () => {
        const location = (await current()).current.location;
        return (
          location.thread === owner &&
          location.item === decision.question.id &&
          location.need === decision.id
        );
      });
      await browser.waitUntil(async () =>
        browser.execute(() => !!document.activeElement?.closest('.conversation .question-card')),
      );
      await openView('Instructions');
      await $('#panel-instructions:not([hidden])').waitForDisplayed();
      await select(empty);
      await $('.workspace-panel:not([hidden])').waitForExist({ reverse: true });
      await select(owner);
      await title('Question owner');
      assert.equal(await pane(), 'shown');
      await $('#panel-instructions:not([hidden])').waitForDisplayed();
      await select(observer);
      await $('#panel-needs:not([hidden])').waitForDisplayed();
      await $('[aria-label="Back"]').click();
      await title('Question owner');
      await $('#panel-instructions:not([hidden])').waitForDisplayed();
      assert.equal(await $('#panel-needs').isExisting(), false);
      await $('[aria-label="Forward"]').click();
      await title('Global board');
      await $('#panel-needs:not([hidden])').waitForDisplayed();
      await browser.refresh();
      await title('Global board');
      await $('#panel-needs:not([hidden])').waitForDisplayed();
    } finally {
      await finish();
    }
  });

  it('reveals repeated backend requests for selected documents from All work', async () => {
    if (await $('[aria-label="Clear warp filter"]').isExisting())
      await $('[aria-label="Clear warp filter"]').click();
    await $('[data-warp-filter]').waitForExist({ reverse: true });
    const id = randomUUID();
    await workflow(id, 'create', {
      title: 'Repeated document requests',
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
    });
    await $(`.thread-row[data-thread="${id}"] .thread-select`).waitForExist();
    await select(id);
    const plan = await workflow(id, 'create_plan', {
      name: 'Repeated open plan',
      overview: 'Check document navigation.',
      plan: '# Plan\n\nOpen the selected document again.',
      todos: [],
    });
    for (const [document, tab] of [
      ['scratchpad', 'scratchpad'],
      [`artifact:${plan.id}`, `plan:${plan.id}`],
    ]) {
      await workflow(id, 'ui', { action: 'open_document', document });
      const panel = $(`[role="tabpanel"][aria-labelledby="tab-${tab}"]`);
      await panel.waitForDisplayed();
      await invoke('plugin:event|emit', { event: 'river-pilot-all-work' });
      await browser.waitUntil(
        async () => (await current()).current.location.destination === 'history',
      );
      await panel.waitForDisplayed({ reverse: true });
      const allWork = await current();
      await workflow(id, 'ui', { action: 'open_document', document });
      await browser.waitUntil(async () => !(await current()).current.location.destination);
      await panel.waitForDisplayed();
      const opened = await current();
      assert.equal(opened.current.location.document.id, tab);
      assert.equal(opened.back.length, allWork.back.length + 1);
      assert.deepEqual(opened.back.at(-1).location, allWork.current.location);
      assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);
    }
  });
});
