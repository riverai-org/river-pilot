import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { resizeWindow } from './pane-width.mjs';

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

async function create(title) {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title, model: 'gpt-5.5', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
  await $(`.thread-row[data-thread="${id}"]`).waitForExist({ timeout: 15_000 });
  await browser.waitUntil(
    async () => !(await invoke('snapshot')).threads.find((thread) => thread.id === id)?.setup,
    { timeoutMsg: `${title} never finished its workspace setup` },
  );
  return id;
}

const shot = (name) =>
  process.env.RIVER_PILOT_TEST_RESULTS &&
  browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, `${name}.png`));

/**
 * Presses a thread row and moves the pointer onto `to`: its middle opens the
 * two side by side, its top edge reorders. Each step aims at the row where
 * the drag preview shows it now, since reordering moves rows under the
 * pointer. Returns the pointer's last position; `release` drops there.
 */
function dragOnto(from, to, where, pill = false) {
  return browser.execute(
    (from, to, where, pill) => {
      const row = (id, scope = document) =>
        scope.querySelector(
          `.thread-row[data-thread="${window.CSS.escape(id)}"]:not(.split-away):not(.split-pair)`,
        );
      // A pill of a split's row, or the thread's own row.
      const source = pill
        ? document.querySelector(`.split-pill[data-pill-thread="${window.CSS.escape(from)}"]`)
        : row(from);
      const start = source.getBoundingClientRect();
      // WebKitGTK's mouse uses id 1. A native move between dragOnto and release
      // must not move this synthetic drag off the highlighted row.
      const pointerId = 2;
      const pointer = (type, y, node) =>
        node.dispatchEvent(
          new PointerEvent(type, {
            bubbles: true,
            button: 0,
            clientX: start.left + 20,
            clientY: y,
            pointerId,
          }),
        );
      const aim = () => {
        const target = (
          row(to, document.querySelector('.sidebar-preview') ?? document) ?? row(to)
        ).getBoundingClientRect();
        return where === 'middle'
          ? target.top + target.height / 2
          : where === 'bottom'
            ? target.bottom - 3
            : target.top + 3;
      };
      let y = start.top + start.height / 2;
      pointer('pointerdown', y, source.querySelector('.thread-select'));
      // The first step lifts the row, which ends a split for a pill.
      y += 6;
      pointer('pointermove', y, window);
      for (let step = 1; step <= 8; step++) {
        y += (aim() - y) / (9 - step);
        pointer('pointermove', y, window);
      }
      y = aim();
      pointer('pointermove', y, window);
      return { pointerId, clientY: y };
    },
    from,
    to,
    where,
    pill,
  );
}

/**
 * Shows what hovering `selector` shows. WebDriver's pointer does not reach
 * :hover in a background webview, so the page's own :hover rule for
 * `rule` is copied to a class and that class is set.
 */
function hover(rule, selector) {
  return browser.execute(
    (rule, selector) => {
      const found = [...document.styleSheets]
        .flatMap((sheet) => [...sheet.cssRules])
        .find((each) => each.selectorText?.includes(rule));
      found.parentStyleSheet.insertRule(
        found.cssText.replaceAll(':hover', '.test-hover'),
        found.parentStyleSheet.cssRules.length,
      );
      document.querySelector(selector).classList.add('test-hover');
    },
    rule,
    selector,
  );
}

function release(pointer) {
  return browser.execute(
    (pointer) =>
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, button: 0, ...pointer })),
    pointer,
  );
}

/** The panes as shown: left to right, with which one is focused and its width. */
function panes() {
  return browser.execute(() =>
    [...document.querySelectorAll('.thread-pane')]
      .map((pane) => ({
        thread: pane.dataset.paneThread,
        side: pane.dataset.side,
        focused: pane.dataset.focused === 'true',
        left: pane.getBoundingClientRect().left,
        width: pane.getBoundingClientRect().width,
      }))
      .sort((a, b) => a.left - b.left),
  );
}

async function expectSplit(left, right, focused) {
  await browser.waitUntil(
    async () => {
      const shown = await panes();
      return (
        shown.length === 2 &&
        shown[0].thread === left &&
        shown[1].thread === right &&
        shown.find((pane) => pane.focused)?.thread === focused
      );
    },
    { timeoutMsg: `the split never showed ${left} | ${right}: ${JSON.stringify(await panes())}` },
  );
  // The sidebar shows the pair as one row of two pills, the focused one lit,
  // and keeps the other thread's own row in the list with no height.
  const sidebar = await browser.execute(() => {
    const rows = [...document.querySelectorAll('.thread-row.split-pair')];
    return {
      rows: rows.length,
      pills: [...(rows[0]?.querySelectorAll('.split-pill') ?? [])].map((pill) => ({
        thread: pill.dataset.pillThread,
        focused: pill.dataset.focused === 'true',
      })),
      away: [...document.querySelectorAll('.thread-row.split-away')].map((row) => ({
        thread: row.dataset.thread,
        height: row.getBoundingClientRect().height,
      })),
    };
  });
  assert.deepEqual(sidebar.rows, 1, 'one sidebar row holds the pair');
  assert.deepEqual(sidebar.pills, [
    { thread: left, focused: focused === left },
    { thread: right, focused: focused === right },
  ]);
  assert.equal(sidebar.away.length, 1);
  assert.equal(sidebar.away[0].height, 0);
  await browser.waitUntil(async () => (await invoke('snapshot')).view.selected === focused, {
    timeoutMsg: 'the host was never told the focused pane’s thread is selected',
  });
}

const leftShare = async () => {
  const [left, right] = await panes();
  return left.width / (left.width + right.width);
};

function pane(id) {
  return $(`.thread-pane[data-pane-thread="${id}"]`);
}

async function sendIn(id, text) {
  const box = pane(id).$('textarea[aria-label="Message"]');
  await box.click();
  await box.setValue(text);
  const button = pane(id).$('button[aria-label="Send"]');
  await button.waitForEnabled({ timeoutMsg: `Send stayed disabled in ${id}` });
  await button.click();
  await browser.waitUntil(async () => (await box.getValue()) === '', {
    timeoutMsg: `the message never left ${id}'s composer`,
  });
}

function dragDivider(share) {
  return browser.execute((share) => {
    const handle = document.querySelector('.split-divider');
    const row = document.querySelector('.thread-panes').getBoundingClientRect();
    // WebDriver emits MouseEvents; synthetic PointerEvents need a capture target.
    handle.setPointerCapture = () => {};
    handle.hasPointerCapture = () => false;
    handle.releasePointerCapture = () => {};
    const event = (type, clientX) =>
      new PointerEvent(type, { pointerId: 1, isPrimary: true, button: 0, clientX, bubbles: true });
    const start = handle.getBoundingClientRect().left;
    const end = row.left + row.width * share;
    handle.dispatchEvent(event('pointerdown', start));
    window.dispatchEvent(event('pointermove', end));
    window.dispatchEvent(event('pointerup', end));
  }, share);
}

function press(key, code) {
  return browser.execute(
    (key, code) =>
      window.dispatchEvent(
        new window.KeyboardEvent('keydown', {
          key,
          code,
          metaKey: navigator.platform.toLowerCase().includes('mac'),
          ctrlKey: !navigator.platform.toLowerCase().includes('mac'),
          altKey: true,
          bubbles: true,
          cancelable: true,
        }),
      ),
    key,
    code,
  );
}

describe('Split view', () => {
  it('opens a thread dropped on another side by side, keeps both live, and restores the split', async () => {
    await $('.status-bar').waitForExist();
    const alpha = await create('Alpha');
    const beta = await create('Beta');
    const gamma = await create('Gamma');
    await $(`.thread-row[data-thread="${alpha}"] .thread-select`).click();
    await $('.thread-pane[data-focused] .messages[data-history-loaded="true"]').waitForExist();
    if (await $('[aria-label="Hide right pane"]').isExisting())
      await $('[aria-label="Hide right pane"]').click();

    // Near a row's top edge the drag still reorders: no split.
    const orderBefore = (await invoke('snapshot')).threads.map((thread) => thread.id);
    const edge = await dragOnto(gamma, alpha, 'top');
    await $('.sidebar-preview').waitForExist();
    assert.equal(await $('.sidebar-preview .split-target').isExisting(), false);
    await release(edge);
    await $('.sidebar-preview').waitForExist({ reverse: true });
    await browser.waitUntil(
      async () => {
        const order = (await invoke('snapshot')).threads
          .filter((thread) => [alpha, beta, gamma].includes(thread.id))
          .map((thread) => thread.id);
        return order.indexOf(gamma) === order.indexOf(alpha) - 1;
      },
      { timeoutMsg: `the edge drop never moved Gamma above Alpha (before: ${orderBefore})` },
    );
    assert.equal((await panes()).length, 1, 'an edge drop never opens a split');

    // On a row's middle it highlights "Open side by side" and opens the split.
    // Start from Alpha's message box: the opened pane, not it, keeps the keyboard.
    await $('.thread-pane[data-focused] textarea[aria-label="Message"]').click();
    const middle = await dragOnto(beta, alpha, 'middle');
    await $(`.sidebar-preview .thread-row.split-target[data-thread="${alpha}"]`).waitForExist({
      timeoutMsg: 'the middle of the row never offered to open side by side',
    });
    await shot('split-drop-target');
    await release(middle);
    await $('.sidebar-preview').waitForExist({ reverse: true });
    await expectSplit(alpha, beta, beta);
    assert.equal(await $('.title-bar h1').getText(), 'Beta');
    const focusedPane = () =>
      browser.execute(() => document.activeElement?.closest('.thread-pane')?.dataset.paneThread);
    await browser.waitUntil(async () => (await focusedPane()) === beta, {
      timeoutMsg: `the opened pane never took the keyboard focus: ${await focusedPane()}`,
    });
    await expectSplit(alpha, beta, beta);

    // Each pane is a full chat: its own composer and transcript.
    // Moving the focus between panes keeps both chats mounted: a mark on each
    // transcript survives until the end of this block.
    await browser.execute(() =>
      document.querySelectorAll('.thread-pane .messages').forEach((list) => {
        list.dataset.probe = 'kept';
      }),
    );
    await sendIn(alpha, 'First message for Alpha');
    await expectSplit(alpha, beta, alpha);
    assert.equal(await $('.title-bar h1').getText(), 'Alpha');
    await sendIn(beta, 'Second message for Beta');
    await expectSplit(alpha, beta, beta);
    for (const [id, text] of [
      [alpha, 'First message for Alpha'],
      [beta, 'Second message for Beta'],
    ]) {
      await browser.waitUntil(async () => (await pane(id).$$('.message.assistant')).length === 1, {
        timeoutMsg: `${id} never showed its reply`,
      });
      const users = await pane(id).$$('.message.user');
      assert.equal(users.length, 1);
      assert.match(await users[0].getText(), new RegExp(text));
    }
    // Reads follow the focus: the focused pane's thread reads as its reply
    // lands, and the other pane shows its own unread mark until focused.
    const unread = async (id) =>
      (await invoke('snapshot')).threads.find((thread) => thread.id === id).unread;
    await browser.waitUntil(async () => !(await unread(beta)), {
      timeoutMsg: 'the focused pane’s reply stayed unread',
    });
    await invoke('act', { action: { action: 'set_unread', id: alpha, unread: true } });
    await pane(alpha).$('.split-pane-unread').waitForExist({
      timeoutMsg: 'the unfocused pane never showed its thread unread',
    });
    assert.equal(await pane(beta).$('.split-pane-unread').isExisting(), false);
    await pane(alpha).$('.split-pane-title').click();
    await expectSplit(alpha, beta, alpha);
    await browser.waitUntil(async () => !(await unread(alpha)), {
      timeoutMsg: 'focusing the pane never read its thread',
    });
    await pane(beta).$('.split-pane-title').click();
    await expectSplit(alpha, beta, beta);
    // Tabbing to a control in the other pane focuses that pane and keeps the control.
    const tabbed = await browser.execute(() => {
      const button = document.querySelector(
        '.thread-pane:not([data-focused]) .messages .message.user .copy-message',
      );
      // The focus moves during a Tab press, as the user's Tab moves it.
      document.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Tab', bubbles: true }));
      button.focus();
      return button.getAttribute('aria-label');
    });
    await expectSplit(alpha, beta, alpha);
    assert.deepEqual(
      await browser.execute(() => ({
        pane: document.activeElement?.closest('.thread-pane')?.dataset.paneThread,
        text: document.activeElement?.getAttribute('aria-label'),
      })),
      { pane: alpha, text: tabbed },
      'the control reached with Tab keeps the keyboard focus',
    );
    await pane(beta).$('.split-pane-title').click();
    await expectSplit(alpha, beta, beta);

    await sendIn(beta, 'question fixture');
    const heading = pane(beta).$('.decision-dock .dock-heading');
    await heading.waitForDisplayed();
    if ((await heading.getAttribute('aria-expanded')) === 'false') await heading.click();
    await pane(beta).$('.decision-dock .question-card form').waitForDisplayed();
    await pane(alpha).$('.split-pane-title').click();
    await expectSplit(alpha, beta, alpha);
    await browser.waitUntil(async () => (await focusedPane()) === alpha, {
      timeoutMsg: `the focused pane never took the keyboard: ${await focusedPane()}`,
    });
    const control = await browser.execute(() => {
      const button = document.querySelector(
        '.thread-pane:not([data-focused]) .messages .message.user .copy-message',
      );
      // The focus moves during a Tab press, as the user's Tab moves it.
      document.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Tab', bubbles: true }));
      button.focus();
      return button.getAttribute('aria-label');
    });
    await expectSplit(alpha, beta, beta);
    assert.deepEqual(
      await browser.execute(() => ({
        pane: document.activeElement?.closest('.thread-pane')?.dataset.paneThread,
        text: document.activeElement?.getAttribute('aria-label'),
      })),
      { pane: beta, text: control },
      'the open question leaves the control reached with Tab focused',
    );
    assert.equal(
      await browser.execute(
        () => document.querySelectorAll('.thread-pane .messages[data-probe="kept"]').length,
      ),
      2,
      'changing the focused pane never remounted a chat',
    );
    await shot('split-view');

    // The divider resizes, double-click shares evenly, and the panes swap.
    await dragDivider(0.3);
    await browser.waitUntil(async () => Math.abs((await leftShare()) - 0.3) < 0.03, {
      timeoutMsg: `the divider never moved: ${await leftShare()}`,
    });
    // WebDriver here clicks without a native double-click; send the event itself.
    await browser.execute(() =>
      document
        .querySelector('.split-divider')
        .dispatchEvent(new window.MouseEvent('dblclick', { bubbles: true, detail: 2 })),
    );
    await browser.waitUntil(async () => Math.abs((await leftShare()) - 0.5) < 0.02);
    await pane(alpha).$('button[aria-label="Swap sides"]').click();
    await expectSplit(beta, alpha, beta);
    await dragDivider(0.35);
    await browser.waitUntil(async () => Math.abs((await leftShare()) - 0.35) < 0.03);

    // Opening another thread from the sidebar replaces the focused pane.
    await $(`.thread-row[data-thread="${gamma}"] .thread-select`).click();
    await expectSplit(gamma, alpha, gamma);
    await pane(alpha).click();
    await expectSplit(gamma, alpha, alpha);

    // The workspace pane stays on the right and follows the focused pane.
    await $('[aria-label="Show right pane"]').click();
    await $('.document-pane').waitForDisplayed();
    const layout = await browser.execute(() => ({
      panes: document.querySelector('.thread-panes').getBoundingClientRect().right,
      workspace: document.querySelector('.document-pane').getBoundingClientRect().left,
    }));
    assert.ok(layout.workspace >= layout.panes, 'the workspace pane sits right of both chats');
    await shot('split-with-workspace-pane');

    // A path a chat asks the workspace pane to open resolves only for the
    // focused pane's thread; one from the other pane (the focus moved while
    // it was checked) is dropped, not opened in the focused thread's workspace.
    await browser.execute(
      (stale, live) => {
        const open = (document, threadId) =>
          window.dispatchEvent(
            new window.CustomEvent('river-pilot-open-workspace-document', {
              detail: { document, threadId },
            }),
          );
        open('stale-from-other-pane.md', stale);
        open('README.md', live);
      },
      gamma,
      alpha,
    );
    await $('.file-preview').waitForDisplayed({
      timeoutMsg: 'the focused pane’s file never opened',
    });
    assert.doesNotMatch(
      await $('.status-bar').getText(),
      /stale-from-other-pane/,
      'the other pane’s request was dropped',
    );

    // A narrow window squeezes both chats rather than pushing one off screen.
    const size = await browser.getWindowSize();
    await resizeWindow(560, size.height);
    const fits = await browser.execute(() => {
      const width = document.querySelector('.app').clientWidth;
      return [...document.querySelectorAll('.thread-pane')].every((element) => {
        const box = element.getBoundingClientRect();
        const close = element.querySelector('[aria-label="Close pane"]').getBoundingClientRect();
        return box.width > 0 && box.right <= width + 1 && close.right <= width + 1;
      });
    });
    assert.equal(fits, true, 'both panes and their controls stay inside a narrow window');
    await resizeWindow(size.width, size.height);

    // The split survives a restart of the window.
    await browser.refresh();
    await $('.thread-pane[data-focused] .messages[data-history-loaded="true"]').waitForExist();
    await expectSplit(gamma, alpha, alpha);
    assert.ok(Math.abs((await leftShare()) - 0.35) < 0.03, 'the divider kept its place');

    // Shortcuts: focus a pane, close the focused pane, open the last thread beside.
    await press('ArrowLeft', 'ArrowLeft');
    await expectSplit(gamma, alpha, gamma);
    await press('w', 'KeyW');
    await browser.waitUntil(async () => (await panes()).length === 1);
    assert.equal((await panes())[0].thread, alpha);
    await press('v', 'KeyV');
    await browser.waitUntil(async () => (await panes()).length === 2);
    const reopened = await panes();
    assert.equal(reopened[1].thread, alpha, 'the thread on screen stays focused on the right');
    assert.equal(reopened[1].focused, true);
    assert.equal(
      await browser.execute(
        () => !document.activeElement?.closest('.thread-pane:not([data-focused])'),
      ),
      true,
      'the pane that opened beside takes no keyboard focus',
    );
    // Focus moving into the other pane, as Tab moves it, focuses that pane.
    assert.equal(
      await $('.thread-pane:not([data-focused]) textarea[aria-label="Message"]').isDisplayed(),
      true,
      'an open decision leaves the composer in the pane beside',
    );
    await browser.execute(() => {
      document.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Tab', bubbles: true }));
      document
        .querySelector('.thread-pane:not([data-focused]) textarea[aria-label="Message"]')
        .focus();
    });
    await expectSplit(reopened[0].thread, alpha, reopened[0].thread);
    await press('ArrowRight', 'ArrowRight');
    await expectSplit(reopened[0].thread, alpha, alpha);

    // Closing a pane with its button leaves the other as the single view.
    await pane(alpha).$('button[aria-label="Close pane"]').click();
    await browser.waitUntil(async () => (await panes()).length === 1);
    assert.equal((await panes())[0].thread, reopened[0].thread);
    assert.equal(await $('.split-divider').isExisting(), false);

    // A retired thread ends the split; the other one stays on screen.
    const middleAgain = await dragOnto(beta, gamma, 'middle');
    await $(`.sidebar-preview .thread-row.split-target[data-thread="${gamma}"]`).waitForExist();
    await release(middleAgain);
    await $('.sidebar-preview').waitForExist({ reverse: true });
    await expectSplit(gamma, beta, beta);
    await invoke('act', { action: { action: 'set_placement', id: gamma, placement: 'retired' } });
    await browser.waitUntil(async () => (await panes()).length === 1);
    assert.equal((await panes())[0].thread, beta);
    assert.equal(await $('.thread-row.split-pair').isExisting(), false);
    await browser.refresh();
    await $('.thread-pane[data-focused] .messages[data-history-loaded="true"]').waitForExist();
    assert.equal((await $$('.thread-pane')).length, 1, 'the ended split stays ended');
  });

  it('shows a split as one sidebar row of two pills, with controls that end it', async () => {
    const one = await create('One');
    const two = await create('Two');
    const three = await create('Three');
    const mine = [one, two, three];
    // The host's order of these three threads; a split never changes it.
    const order = async () =>
      (await invoke('snapshot')).threads
        .filter((thread) => mine.includes(thread.id))
        .map((thread) => thread.id);
    // The sidebar's rows of these threads, top to bottom, as a person sees them.
    const rows = () =>
      browser.execute(
        (mine) =>
          [...document.querySelectorAll('.thread-row:not(.split-away)')]
            .map((row) =>
              row.classList.contains('split-pair')
                ? [...row.querySelectorAll('.split-pill')]
                    .map((pill) => pill.dataset.pillThread)
                    .join('|')
                : row.dataset.thread,
            )
            .filter((id) => mine.some((thread) => id.includes(thread))),
        mine,
      );
    const split = async (target, dragged) => {
      await $(`.thread-row[data-thread="${target}"] .thread-select`).click();
      const at = await dragOnto(dragged, target, 'middle');
      await $(`.sidebar-preview .thread-row.split-target[data-thread="${target}"]`).waitForExist();
      await release(at);
      await $('.sidebar-preview').waitForExist({ reverse: true });
      await expectSplit(target, dragged, dragged);
    };
    const single = async (thread) => {
      await browser.waitUntil(async () => (await panes()).length === 1, {
        timeoutMsg: 'the split never ended',
      });
      assert.equal((await panes())[0].thread, thread);
      assert.equal(await $('.thread-row.split-pair').isExisting(), false);
    };
    const before = await order();
    const shownBefore = await rows();
    assert.deepEqual(shownBefore, before);
    const [first, middle, last] = before;

    // Dropping the last thread on the first makes one row of two pills where
    // the first thread was; the last thread's own row leaves the list.
    await split(first, last);
    assert.deepEqual(await rows(), [`${first}|${last}`, middle]);
    assert.deepEqual(await order(), before, 'a split never reorders the sidebar');
    await shot('split-pair-row');

    // Clicking a pill focuses its pane.
    await $(`.split-pill[data-pill-thread="${first}"] .thread-select`).click();
    await expectSplit(first, last, first);

    // The row's hover control unsplits and keeps both threads where they were.
    await hover('.thread-row.split-pair:hover .split-unsplit', '.thread-row.split-pair');
    const unsplit = $('.thread-row.split-pair .split-unsplit');
    await browser.waitUntil(async () => (await unsplit.getCSSProperty('opacity')).value === 1, {
      timeoutMsg: 'hovering the pair row never showed its unsplit control',
    });
    await shot('split-hover-unsplit');
    await unsplit.click();
    await single(first);
    assert.deepEqual(await rows(), shownBefore, 'unsplit puts both rows back where they were');

    // A pill's own close drops that thread; the other stays on its own.
    await split(first, last);
    await hover('.split-pill:hover .split-pill-close', `.split-pill[data-pill-thread="${first}"]`);
    const close = $(`.split-pill[data-pill-thread="${first}"] .split-pill-close`);
    await browser.waitUntil(async () => (await close.getCSSProperty('opacity')).value === 1, {
      timeoutMsg: 'hovering a pill never showed its close control',
    });
    await shot('split-pill-close');
    await close.click();
    await single(last);
    assert.deepEqual(await rows(), shownBefore);

    // Right-click on the pair row: Swap sides, then Unsplit.
    await split(first, last);
    const pairMenu = async () => {
      await browser.execute(() => {
        const row = document.querySelector('.thread-row.split-pair');
        const box = row.getBoundingClientRect();
        row.dispatchEvent(
          new MouseEvent('contextmenu', {
            bubbles: true,
            clientX: box.x + 30,
            clientY: box.y + box.height / 2,
          }),
        );
      });
      await $('[role="menu"]').waitForDisplayed();
    };
    await pairMenu();
    await shot('split-context-menu');
    await $('[role="menuitem"]=Swap sides').click();
    await expectSplit(last, first, last);
    await pairMenu();
    await $('[role="menuitem"]=Unsplit').click();
    await single(last);
    assert.deepEqual(await order(), before);

    // Dragging the right pill out ends the split; it lands where it drops,
    // and the left thread keeps the pair's place.
    await split(first, last);
    const out = await dragOnto(last, middle, 'top', true);
    await $('.sidebar-preview').waitForExist();
    assert.equal(await $('.thread-row.split-pair').isExisting(), false);
    await shot('split-drag-out');
    await release(out);
    await $('.sidebar-preview').waitForExist({ reverse: true });
    await browser.waitUntil(async () => (await order()).join() === [first, last, middle].join(), {
      timeoutMsg: `the dragged pill never landed above ${middle}: ${await order()}`,
    });
    assert.equal((await panes()).length, 1);
    assert.deepEqual(await rows(), [first, last, middle]);

    // Dragging the left pill out: the right thread takes the pair's place.
    // Order now first, last, middle; split [first | middle] sits at first.
    await split(first, middle);
    assert.deepEqual(await rows(), [`${first}|${middle}`, last]);
    const outLeft = await dragOnto(first, last, 'bottom', true);
    await $('.sidebar-preview').waitForExist();
    await release(outLeft);
    await $('.sidebar-preview').waitForExist({ reverse: true });
    await browser.waitUntil(async () => (await order()).join() === [middle, last, first].join(), {
      timeoutMsg: `the right thread never took the pair's place: ${await order()}`,
    });
    assert.equal(await $('.thread-row.split-pair').isExisting(), false);
  });

  it('drags a split pill out of a folded warp without unfolding it', async () => {
    const left = await create('Left outside');
    const right = await create('Right in warp');
    const sibling = await create('Stays folded');
    const destination = await create('Drop here');
    const group = await invoke('act', {
      action: { action: 'create_warp', name: 'Folded source', threads: [right, sibling] },
    });
    const warp = `.warp[data-warp="${group.id}"]`;
    await $(`${warp} [data-thread="${right}"]`).waitForExist();
    await $(`.thread-row[data-thread="${left}"] .thread-select`).click();
    const split = await dragOnto(right, left, 'middle');
    await release(split);
    await $('.sidebar-preview').waitForExist({ reverse: true });
    await expectSplit(left, right, right);
    await $(`${warp} .warp-toggle`).click();
    await $(`${warp}[data-collapsed="true"]`).waitForExist();
    const out = await dragOnto(right, destination, 'top', true);
    await $('.sidebar-preview').waitForExist();
    await release(out);
    await $('.sidebar-preview').waitForExist({ reverse: true });
    await browser.waitUntil(async () => {
      const { threads } = await invoke('snapshot');
      const index = threads.findIndex((t) => t.id === right);
      return index >= 0 && !threads[index].warp && threads[index + 1]?.id === destination;
    });
    assert.equal(await $(`${warp}[data-collapsed="true"]`).isExisting(), true);
  });

  it('keeps an unused new thread while its pill is dragged out, and discards it once left', async () => {
    const fresh = randomUUID();
    await invoke('workflow', {
      threadId: fresh,
      operation: 'create',
      input: {
        title: 'New thread',
        untitled: true,
        model: 'gpt-5.5',
        cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
      },
    });
    await $(`.thread-row[data-thread="${fresh}"]`).waitForExist({ timeout: 15_000 });
    const beside = await create('Beside the new one');
    const elsewhere = await create('Elsewhere');
    await $(`.thread-row[data-thread="${fresh}"] .thread-select`).click();
    const at = await dragOnto(beside, fresh, 'middle');
    await $(`.sidebar-preview .thread-row.split-target[data-thread="${fresh}"]`).waitForExist();
    await release(at);
    await $('.sidebar-preview').waitForExist({ reverse: true });
    await expectSplit(fresh, beside, beside);
    await browser.waitUntil(async () => (await invoke('views')).closable.includes(fresh));

    // Dragging the unfocused pill out ends the split, but the thread is in
    // hand: dropped on another thread it opens there, kept.
    const out = await dragOnto(fresh, elsewhere, 'middle', true);
    await $(`.sidebar-preview .thread-row.split-target[data-thread="${elsewhere}"]`).waitForExist();
    await release(out);
    await $('.sidebar-preview').waitForExist({ reverse: true });
    await expectSplit(elsewhere, fresh, fresh);
    const exists = async () =>
      (await invoke('snapshot')).threads.some((thread) => thread.id === fresh);
    assert.equal(await exists(), true, 'the dragged thread was kept');

    // Selecting a thread outside the split leaves it, unused: it goes.
    await $(`.thread-row[data-thread="${beside}"] .thread-select`).click();
    await browser.waitUntil(async () => !(await exists()), {
      timeoutMsg: 'the unused thread stayed after it was left',
    });
  });
});
