import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { setTheme, settleAnimations } from './theme.mjs';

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

async function setClearwater(mode) {
  await browser.execute(() => {
    window.localStorage.setItem('river-pilot-palette', 'clearwater');
    document.documentElement.dataset.palette = 'clearwater';
    delete document.documentElement.dataset.glass;
  });
  await setTheme(mode);
  await settleAnimations();
}

async function selectPhrase(selector, phrase) {
  return browser.execute(
    (selector, phrase) => {
      const root = document.querySelector(selector);
      if (!root) throw new Error(`Missing root for ${selector}`);
      const walker = document.createTreeWalker(root, window.NodeFilter.SHOW_TEXT);
      let node = walker.nextNode();
      while (node && !node.data.includes(phrase)) node = walker.nextNode();
      if (!node) throw new Error(`No text node contains "${phrase}" under ${selector}`);
      const start = node.data.indexOf(phrase);
      const range = document.createRange();
      range.setStart(node, start);
      range.setEnd(node, start + phrase.length);
      document.activeElement?.blur();
      root.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true, button: 0 }));
      window.getSelection().removeAllRanges();
      window.getSelection().addRange(range);
      window.dispatchEvent(new window.PointerEvent('pointerup', { button: 0 }));
      const rect = range.getBoundingClientRect();
      return {
        x: Math.round(rect.left + rect.width / 2),
        y: Math.round(rect.top + rect.height / 2),
        below: {
          x: Math.round(rect.left + rect.width * 0.7),
          y: Math.round(rect.bottom + 2),
        },
      };
    },
    selector,
    phrase,
  );
}

async function rightClickSelector(selector, offset) {
  return browser.execute(
    (selector, offset) => {
      const el = document.querySelector(selector);
      if (!el) throw new Error(`Missing element for ${selector}`);
      const rect = el.getBoundingClientRect();
      const clientX = offset?.x ?? Math.round(rect.left + Math.min(24, rect.width / 2));
      const clientY = offset?.y ?? Math.round(rect.top + Math.min(12, rect.height / 2));
      const event = new window.MouseEvent('contextmenu', {
        bubbles: true,
        cancelable: true,
        button: 2,
        clientX,
        clientY,
      });
      el.dispatchEvent(event);
      return event.defaultPrevented;
    },
    selector,
    offset,
  );
}

async function secondaryPressAndContextMenu(selector, offset, simulateAutoSelectWord) {
  const point = await browser.execute(
    (selector, offset) => {
      const el = document.querySelector(selector);
      if (!el) throw new Error(`Missing element for ${selector}`);
      const rect = el.getBoundingClientRect();
      return {
        x: offset?.x ?? Math.round(rect.left + Math.min(24, rect.width / 2)),
        y: offset?.y ?? Math.round(rect.top + Math.min(12, rect.height / 2)),
      };
    },
    selector,
    offset,
  );
  // Real WebDriver secondary-button press (pointerdown + mousedown with button: 2)
  // exercises the pre-context selection snapshot tracker before contextmenu fires.
  await browser
    .action('pointer')
    .move({ x: point.x, y: point.y })
    .down({ button: 2 })
    .perform(true);
  if (simulateAutoSelectWord) {
    await browser.execute(
      (selector, phrase) => {
        const root = document.querySelector(selector);
        const walker = document.createTreeWalker(root, window.NodeFilter.SHOW_TEXT);
        let node = walker.nextNode();
        while (node && !node.data.includes(phrase)) node = walker.nextNode();
        if (!node) throw new Error(`Missing "${phrase}" for contextual auto-select`);
        const start = node.data.indexOf(phrase);
        const range = document.createRange();
        range.setStart(node, start);
        range.setEnd(node, start + phrase.length);
        window.getSelection().removeAllRanges();
        window.getSelection().addRange(range);
      },
      selector,
      simulateAutoSelectWord,
    );
  }
  const prevented = await rightClickSelector(selector, point);
  await browser.action('pointer').up({ button: 2 }).perform();
  return prevented;
}

async function primaryPointerClickMenuItem(label) {
  const center = await browser.execute((label) => {
    const item = [...document.querySelectorAll('[role="menu"] [role="menuitem"]')].find(
      (button) =>
        [...button.childNodes]
          .filter((node) => node.nodeType === window.Node.TEXT_NODE)
          .map((node) => node.textContent)
          .join('')
          .trim() === label,
    );
    if (!item) throw new Error(`Missing menuitem with label "${label}"`);
    const rect = item.getBoundingClientRect();
    return {
      x: Math.round(rect.left + rect.width / 2),
      y: Math.round(rect.top + rect.height / 2),
    };
  }, label);
  await browser
    .action('pointer')
    .move({ x: center.x, y: center.y })
    .down({ button: 0 })
    .up({ button: 0 })
    .perform();
}

async function clickMenuItem(label) {
  const index = await browser.execute(
    (label) =>
      [...document.querySelectorAll('[role="menu"] [role="menuitem"]')].findIndex(
        (button) =>
          [...button.childNodes]
            .filter((node) => node.nodeType === window.Node.TEXT_NODE)
            .map((node) => node.textContent)
            .join('')
            .trim() === label,
      ),
    label,
  );
  assert.ok(index >= 0, `Missing menuitem with label "${label}"`);
  await $('[role="menu"]').$$('[role="menuitem"]')[index].click();
}

function lookUpMenuLabel(phrase) {
  const normalized = phrase.replace(/\s+/g, ' ').trim();
  const chars = Array.from(normalized);
  const snippet = chars.length <= 24 ? normalized : `${chars.slice(0, 24).join('').trimEnd()}…`;
  return `Look Up “${snippet}”`;
}

async function menuLabels() {
  return browser.execute(() =>
    [...document.querySelectorAll('[role="menu"] [role="menuitem"]')].map((button) =>
      [...button.childNodes]
        .filter((node) => node.nodeType === window.Node.TEXT_NODE)
        .map((node) => node.textContent)
        .join('')
        .trim(),
    ),
  );
}

async function dismissMenu() {
  await browser.keys('Escape');
  await $('[role="menu"]').waitForExist({ reverse: true, timeout: 5000 });
}

async function saveShot(name) {
  if (!process.env.RIVER_PILOT_TEST_RESULTS) return;
  await settleAnimations();
  await browser.saveScreenshot(path.join(process.env.RIVER_PILOT_TEST_RESULTS, `${name}.png`));
}

describe('Chat, document, and diff context menu', () => {
  it('opens custom ContentContextMenu on plain and selected text across chat, plans/briefs, file viewer, and diffs while keeping LinkContextMenu, editable native menus, and link-click-while-selected working', async () => {
    await $('.status-bar').waitForExist();
    const isMac = await browser.execute(() =>
      window.navigator.platform.toLowerCase().includes('mac'),
    );
    const expectedSelectionMenu = (phrase, actions) =>
      isMac ? [lookUpMenuLabel(phrase), ...actions] : actions;
    const workspace = process.env.RIVER_PILOT_TEST_WORKSPACE;
    const demoPath = path.join(workspace, 'demo.rs');
    fs.writeFileSync(demoPath, 'fn main() {\n    println!("before");\n}\n');
    execFileSync('git', ['add', 'demo.rs'], { cwd: workspace });
    execFileSync('git', ['commit', '-m', 'Add demo.rs'], { cwd: workspace });
    fs.writeFileSync(demoPath, 'fn main() {\n    println!("custom menu check");\n}\n');

    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Chat context menu', cwd: workspace },
    });
    await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
    const composer = $('textarea[aria-label="Message"]');
    await composer.waitForDisplayed();

    const codeSource = [
      'export async function retryLoop(attempts: number) {',
      '  return Math.max(1, attempts);',
      '}',
    ].join('\n');
    const linkedPlan = await invoke('workflow', {
      threadId: id,
      operation: 'create_plan',
      input: {
        name: 'Linked rollout plan',
        overview: 'Plan link target for spanning selection coverage',
        plan: '# Linked rollout plan\n\nDetails.\n',
      },
    });
    const messageText = [
      `Inspect the **scheduler retry loop** in [demo.rs](demo.rs#L1), [Tokio docs](https://docs.rs/tokio), [#42](https://github.com/acme/app/pull/42), and [Linked rollout plan](plan:${linkedPlan.id}).`,
      '',
      '```ts',
      codeSource,
      '```',
    ].join('\n');

    await composer.setValue(messageText);
    await $('button[aria-label="Send"]').click();

    await $('.message.user .markdown .markdown-code-block').waitForExist({ timeout: 15000 });
    await $('.message.assistant .markdown').waitForExist({ timeout: 15000 });

    // Dismiss any first-run Chief of Staff offer popover so screenshots stay focused on the menu.
    const notNow = $('button=Not now');
    if (await notNow.isExisting()) await notNow.click();

    // 1. Plain (unselected) chat prose: opens custom ContentContextMenu with Copy message
    //    (preserving clean semantic HTML + raw Markdown) in Clearwater light & dark.
    for (const mode of ['light', 'dark']) {
      await setClearwater(mode);
      await browser.execute(() => window.getSelection()?.removeAllRanges());
      const plainSpot = await browser.execute(() => {
        const el = document.querySelector('.message.assistant .markdown p');
        const rect = el.getBoundingClientRect();
        return { x: Math.round(rect.left + 96), y: Math.round(rect.bottom + 4) };
      });
      assert.equal(await rightClickSelector('.message.assistant .markdown p', plainSpot), true);
      await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
      assert.deepEqual(await menuLabels(), ['Copy message']);
      await saveShot(`plain-text-${mode}`);
      await dismissMenu();
    }

    await setClearwater('light');
    await browser.execute(() => {
      window.__riverPilotClipboard = undefined;
      window.__riverPilotClipboardHtml = undefined;
    });
    assert.equal(await rightClickSelector('.message.user .markdown p'), true);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    await $('[role="menu"] [role="menuitem"]').click();
    await $('[role="menu"]').waitForExist({ reverse: true, timeout: 5000 });
    await browser.waitUntil(
      async () => (await browser.execute(() => window.__riverPilotClipboard)) === messageText,
      { timeoutMsg: 'Copy message did not write raw Markdown' },
    );
    assert.ok(
      (await browser.execute(() => window.__riverPilotClipboardHtml ?? '')).includes(
        '<strong>scheduler retry loop</strong>',
      ),
    );
    await $('.toast').waitForExist({ reverse: true, timeout: 5000 });

    // 2. Selected text in chat: opens custom ContentContextMenu with Copy (rich HTML + plain text),
    //    Quote in message, and Copy message (plus Look Up “…” on macOS), preserving selection across open & Escape.
    for (const mode of ['light', 'dark']) {
      await setClearwater(mode);
      const spot = await selectPhrase('.message.user .markdown p', 'scheduler retry loop');
      await $('button[aria-label="Quote in message"]').waitForDisplayed({ timeout: 5000 });
      assert.equal(await rightClickSelector('.message.user .markdown p', spot.below), true);
      await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
      assert.deepEqual(
        await menuLabels(),
        expectedSelectionMenu('scheduler retry loop', ['Copy', 'Quote in message', 'Copy message']),
      );
      assert.equal(
        await browser.execute(() => window.getSelection()?.toString()),
        'scheduler retry loop',
      );
      await saveShot(`selected-text-${mode}`);
      await dismissMenu();
      assert.equal(
        await browser.execute(() => window.getSelection()?.toString()),
        'scheduler retry loop',
      );
    }

    // Exercise Copy (preserves rich HTML + plain text and keeps selection intact) and Quote in message.
    await setClearwater('light');
    const copySpot = await selectPhrase('.message.user .markdown p', 'scheduler retry loop');
    await browser.execute(() => {
      window.__riverPilotClipboard = undefined;
      window.__riverPilotClipboardHtml = undefined;
    });
    await rightClickSelector('.message.user .markdown p', copySpot);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    await clickMenuItem('Copy');
    await $('[role="menu"]').waitForExist({ reverse: true, timeout: 5000 });
    await browser.waitUntil(
      async () =>
        (await browser.execute(() => window.__riverPilotClipboard)) === 'scheduler retry loop',
      { timeoutMsg: 'Selection Copy did not write selected text' },
    );
    assert.equal(
      await browser.execute(() => window.__riverPilotClipboardHtml),
      '<strong>scheduler retry loop</strong>',
    );
    assert.equal(
      await browser.execute(() => window.getSelection()?.toString()),
      'scheduler retry loop',
    );

    // Real WebDriver secondary-button pointer lifecycle:
    // (a) Right-clicking a word with no prior selection where WebKit auto-selects that word
    //     keeps the word highlighted and shows selection + block actions.
    await browser.execute(() => window.getSelection()?.removeAllRanges());
    const completedSpot = await selectPhrase('.message.assistant .markdown p', 'completed');
    await browser.execute(() => window.getSelection()?.removeAllRanges());
    assert.equal(
      await secondaryPressAndContextMenu(
        '.message.assistant .markdown p',
        completedSpot,
        'completed',
      ),
      true,
    );
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(
      await menuLabels(),
      expectedSelectionMenu('completed', ['Copy', 'Quote in message', 'Copy message']),
    );
    assert.equal(await browser.execute(() => window.getSelection()?.toString()), 'completed');
    await dismissMenu();

    // (b) Right-clicking empty padding off to the right of the text: even if WebKit snaps to
    //     the last word on the line off-pointer, clear the stray highlight and show block-only menu.
    await browser.execute(() => window.getSelection()?.removeAllRanges());
    const paddingSpot = await browser.execute(() => {
      const p = document.querySelector('.message.assistant .markdown p');
      const rect = p.getBoundingClientRect();
      return { x: Math.round(rect.right - 12), y: Math.round(rect.top + rect.height / 2) };
    });
    assert.equal(
      await secondaryPressAndContextMenu(
        '.message.assistant .markdown p',
        paddingSpot,
        'completed',
      ),
      true,
    );
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(await menuLabels(), ['Copy message']);
    assert.equal(await browser.execute(() => window.getSelection()?.toString() ?? ''), '');
    await dismissMenu();

    // (c) Right-clicking a word inside a link with no prior selection still opens LinkContextMenu
    //     even if WebKit auto-selects a word inside the link.
    await browser.execute(() => window.getSelection()?.removeAllRanges());
    assert.equal(
      await secondaryPressAndContextMenu('.message.user a.web-link', undefined, 'Tokio'),
      true,
    );
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.ok((await menuLabels()).includes('Copy URL'));
    await dismissMenu();

    // (d) Right-clicking a word inside a fenced code block with contextual auto-selection keeps
    //     the word highlighted and offers Copy + Quote above Copy code / Copy message.
    await browser.execute(() => window.getSelection()?.removeAllRanges());
    const codeWordSpot = await selectPhrase(
      '.message.user .markdown .markdown-code-block pre code',
      'retryLoop',
    );
    await browser.execute(() => window.getSelection()?.removeAllRanges());
    assert.equal(
      await secondaryPressAndContextMenu(
        '.message.user .markdown .markdown-code-block pre code',
        codeWordSpot,
        'retryLoop',
      ),
      true,
    );
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(
      await menuLabels(),
      expectedSelectionMenu('retryLoop', ['Copy', 'Quote in message', 'Copy code', 'Copy message']),
    );
    assert.equal(await browser.execute(() => window.getSelection()?.toString()), 'retryLoop');
    await dismissMenu();

    // (e) Right-clicking inside an existing multi-word selection preserves/restores the full
    //     selection (never shrinks to a single word) and Copy/Escape keep it intact.
    const realSelSpot = await selectPhrase('.message.user .markdown p', 'scheduler retry loop');
    assert.equal(
      await secondaryPressAndContextMenu('.message.user .markdown p', realSelSpot, 'retry'),
      true,
    );
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(
      await menuLabels(),
      expectedSelectionMenu('scheduler retry loop', ['Copy', 'Quote in message', 'Copy message']),
    );
    assert.equal(
      await browser.execute(() => window.getSelection()?.toString()),
      'scheduler retry loop',
    );
    await dismissMenu();
    assert.equal(
      await browser.execute(() => window.getSelection()?.toString()),
      'scheduler retry loop',
    );

    await browser.execute(() => {
      window.__riverPilotClipboard = undefined;
      window.__riverPilotClipboardHtml = undefined;
    });
    assert.equal(
      await secondaryPressAndContextMenu('.message.user .markdown p', realSelSpot),
      true,
    );
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    await primaryPointerClickMenuItem('Copy');
    await $('[role="menu"]').waitForExist({ reverse: true, timeout: 5000 });
    await browser.waitUntil(
      async () =>
        (await browser.execute(() => window.__riverPilotClipboard)) === 'scheduler retry loop',
      { timeoutMsg: 'Pointer-click Copy did not write selected text' },
    );
    assert.equal(
      await browser.execute(() => window.__riverPilotClipboardHtml),
      '<strong>scheduler retry loop</strong>',
    );
    assert.equal(
      await browser.execute(() => window.getSelection()?.toString()),
      'scheduler retry loop',
    );

    // Quote in message inserts > quote into composer and clears selection.
    await rightClickSelector('.message.user .markdown p', copySpot);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    await clickMenuItem('Quote in message');
    await browser.waitUntil(
      async () => (await composer.getValue()) === '> scheduler retry loop\n\n',
      { timeoutMsg: 'Quote in message did not insert the quote into the composer' },
    );
    assert.equal(await browser.execute(() => window.getSelection()?.toString()), '');
    await $('button[aria-label="Quote in message"]').waitForExist({
      reverse: true,
      timeout: 5000,
    });
    await composer.setValue('');

    // Unselected & selected fenced code block: pure plain text copy.
    assert.equal(await rightClickSelector('.message.user .markdown-code-block pre code'), true);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(await menuLabels(), ['Copy code', 'Copy message']);
    await clickMenuItem('Copy code');
    await $('[role="menu"]').waitForExist({ reverse: true, timeout: 5000 });
    await browser.waitUntil(
      async () => (await browser.execute(() => window.__riverPilotClipboard)) === `${codeSource}\n`,
      { timeoutMsg: 'Copy code did not write code source' },
    );
    assert.equal(await browser.execute(() => window.__riverPilotClipboardHtml === undefined), true);

    const codeSpot = await selectPhrase('.message.user .markdown-code-block pre code', 'retryLoop');
    assert.equal(
      await rightClickSelector('.message.user .markdown-code-block pre code', codeSpot),
      true,
    );
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(
      await menuLabels(),
      expectedSelectionMenu('retryLoop', ['Copy', 'Quote in message', 'Copy code', 'Copy message']),
    );
    await clickMenuItem('Copy');
    await $('[role="menu"]').waitForExist({ reverse: true, timeout: 5000 });
    await browser.waitUntil(
      async () => (await browser.execute(() => window.__riverPilotClipboard)) === 'retryLoop',
      { timeoutMsg: 'Code selection Copy did not write plain text' },
    );
    assert.equal(await browser.execute(() => window.__riverPilotClipboardHtml === undefined), true);

    // 3. Keyboard navigation & composer isolation in WebKitGTK.
    await browser.execute(() => {
      window.getSelection()?.removeAllRanges();
      document.querySelector('textarea[aria-label="Message"]').focus();
    });
    await rightClickSelector('.message.user .markdown p');
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    await browser.keys('ArrowUp');
    assert.equal(await composer.getValue(), '');
    const activeMeta = await browser.execute(() => {
      const menu = document.querySelector('[role="menu"]');
      const active = document.querySelector('[role="menuitem"][data-active="true"]');
      return {
        menuFocused: document.activeElement === menu,
        activeId: active?.id ?? '',
        descendant: menu?.getAttribute('aria-activedescendant') ?? '',
        text: active?.textContent?.trim() ?? '',
      };
    });
    assert.equal(activeMeta.menuFocused, true);
    assert.ok(activeMeta.activeId.length > 0);
    assert.equal(activeMeta.descendant, activeMeta.activeId);
    assert.equal(activeMeta.text, 'Copy message');
    await dismissMenu();
    assert.equal(
      await browser.execute(() => document.activeElement?.getAttribute('aria-label') === 'Message'),
      true,
    );

    // Nonempty focused composer draft must never be submitted by Enter while menu is open.
    const userMessagesBefore = (await $$('.message.user')).length;
    await composer.setValue('Unsent draft guard');
    await browser.execute(() => {
      document.querySelector('textarea[aria-label="Message"]').focus();
    });
    await rightClickSelector('.message.user .markdown p');
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    await browser.keys('Enter');
    assert.equal(await $('[role="menu"]').isDisplayed(), true);
    assert.equal(await composer.getValue(), 'Unsent draft guard');
    assert.equal((await $$('.message.user')).length, userMessagesBefore);
    await dismissMenu();
    await composer.setValue('');

    // 4. LinkContextMenu stays intact on unselected links (including WebKitGTK normalized word
    //    selections and unselected remainders of partially selected links), while spanning
    //    selections route cleanly to ContentContextMenu.
    const spanningText = await browser.execute(() => {
      const p = document.querySelector('.message.user .markdown p');
      const planChip = p.querySelector('button.plan-reference');
      const walker = document.createTreeWalker(p, window.NodeFilter.SHOW_TEXT);
      const firstText = walker.nextNode();
      const range = document.createRange();
      range.setStart(firstText, 0);
      range.setEndAfter(planChip);
      window.getSelection().removeAllRanges();
      window.getSelection().addRange(range);
      return window.getSelection().toString();
    });
    for (const sel of [
      '.message.user a.web-link',
      '.message.user a.file-reference',
      '.message.user a.pr-reference',
      '.message.user button.plan-reference',
    ]) {
      assert.equal(await rightClickSelector(sel), true);
      await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
      assert.deepEqual(
        await menuLabels(),
        expectedSelectionMenu(spanningText, ['Copy', 'Quote in message', 'Copy message']),
      );
      await dismissMenu();
    }

    // Partial spanning selection on `Tokio docs`: selected "Tokio" opens ContentContextMenu;
    // unselected "docs" opens LinkContextMenu.
    const partialSpots = await browser.execute(() => {
      const p = document.querySelector('.message.user .markdown p');
      const link = p.querySelector('a.web-link');
      const linkText = link.firstChild;
      const beforeText = link.previousSibling;
      const selRange = document.createRange();
      selRange.setStart(beforeText, 0);
      selRange.setEnd(linkText, 'Tokio'.length);
      window.getSelection().removeAllRanges();
      window.getSelection().addRange(selRange);
      const text = window.getSelection().toString();

      const selectedWord = document.createRange();
      selectedWord.setStart(linkText, 0);
      selectedWord.setEnd(linkText, 'Tokio'.length);
      const selRect = selectedWord.getBoundingClientRect();

      const unselectedWord = document.createRange();
      unselectedWord.setStart(linkText, 'Tokio '.length);
      unselectedWord.setEnd(linkText, 'Tokio docs'.length);
      const unselRect = unselectedWord.getBoundingClientRect();
      return {
        text,
        selected: {
          x: Math.round(selRect.left + selRect.width / 2),
          y: Math.round(selRect.top + selRect.height / 2),
        },
        unselected: {
          x: Math.round(unselRect.left + unselRect.width / 2),
          y: Math.round(unselRect.top + unselRect.height / 2),
        },
      };
    });
    assert.equal(await rightClickSelector('.message.user a.web-link', partialSpots.selected), true);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(
      await menuLabels(),
      expectedSelectionMenu(partialSpots.text, ['Copy', 'Quote in message', 'Copy message']),
    );
    await dismissMenu();

    assert.equal(
      await rightClickSelector('.message.user a.web-link', partialSpots.unselected),
      true,
    );
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.ok((await menuLabels()).includes('Copy URL'));
    await dismissMenu();

    // Real WebKitGTK Selection.modify('extend', 'forward', 'word') on the first word of a link
    // MUST still open LinkContextMenu cleanly.
    const normalizedWord = await browser.execute(() => {
      const link = document.querySelector('.message.user a.web-link');
      const text = link.firstChild;
      const sel = window.getSelection();
      sel.collapse(text, 0);
      sel.modify('extend', 'forward', 'word');
      return sel.toString();
    });
    assert.equal(normalizedWord.trim(), 'Tokio');
    assert.equal(await rightClickSelector('.message.user a.web-link'), true);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.equal((await $$('[role="menu"]')).length, 1);
    assert.ok((await menuLabels()).includes('Copy URL'));
    await dismissMenu();

    await browser.execute(() => window.getSelection()?.removeAllRanges());
    assert.equal(await rightClickSelector('.message.user a.file-reference'), true);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    const fileLabels = await menuLabels();
    assert.ok(fileLabels.includes('Copy path'), JSON.stringify(fileLabels));
    assert.ok(fileLabels.includes('Open in side panel'), JSON.stringify(fileLabels));
    await dismissMenu();

    assert.equal(await rightClickSelector('.message.user a.pr-reference'), true);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.ok((await menuLabels()).includes('Copy PR URL'));
    await dismissMenu();

    assert.equal(await rightClickSelector('.message.user button.plan-reference'), true);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.ok((await menuLabels()).includes('Copy reference'));
    await dismissMenu();

    // #28220 regression: clicking a link while text is selected opens the link and clears selection.
    await selectPhrase('.message.user .markdown p', 'scheduler retry loop');
    await $('button[aria-label="Quote in message"]').waitForDisplayed({ timeout: 5000 });
    await $('.message.user a.file-reference').click();
    await $('.workspace-panel:not([hidden]) .cm-content').waitForDisplayed({ timeout: 10000 });
    assert.equal(await browser.execute(() => window.getSelection()?.toString() ?? ''), '');

    // 5. Composer textarea keeps native context menu; app chrome stays prevented.
    assert.equal(await rightClickSelector('textarea[aria-label="Message"]'), false);
    assert.equal(await rightClickSelector('.sidebar'), true);
    assert.equal(await rightClickSelector('.messages-spacer'), true);
    assert.equal(await rightClickSelector('.message.user .copy-message'), true);
    assert.equal(await rightClickSelector('.message.user .copy-code'), true);
    assert.equal(await $('[role="menu"]').isExisting(), false);

    // Sidebar thread row still opens its custom context menu.
    assert.equal(await rightClickSelector(`.thread-row[data-thread="${id}"]`), true);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    await dismissMenu();

    // 6. File Viewer — Editable CodeMirror source editor (`demo.rs`): unselected & selected text
    //    (and `.cm-selectionBackground`) keep native OS editing menu; tab chrome opens tab menu.
    assert.equal(await rightClickSelector('.workspace-panel:not([hidden]) .cm-line'), false);
    assert.equal(await $('[role="menu"]').isExisting(), false);

    const cmResult = await browser.execute(() => {
      const content = document.querySelector('.workspace-panel:not([hidden]) .cm-content');
      const walker = document.createTreeWalker(content, window.NodeFilter.SHOW_TEXT);
      let node = walker.nextNode();
      while (node && !node.data.includes('custom menu check')) node = walker.nextNode();
      if (!node) throw new Error('Missing demo.rs text in CodeMirror');
      const start = node.data.indexOf('custom menu check');
      const range = document.createRange();
      range.setStart(node, start);
      range.setEnd(node, start + 'custom menu check'.length);
      content.focus();
      window.getSelection().removeAllRanges();
      window.getSelection().addRange(range);
      const rect = range.getBoundingClientRect();
      const textEvent = new window.MouseEvent('contextmenu', {
        bubbles: true,
        cancelable: true,
        button: 2,
        clientX: Math.round(rect.left + rect.width / 2),
        clientY: Math.round(rect.top + rect.height / 2),
      });
      node.dispatchEvent(textEvent);

      const selBg = document.querySelector(
        '.workspace-panel:not([hidden]) .cm-selectionBackground',
      );
      let bgPrevented = null;
      if (selBg) {
        const bgRect = selBg.getBoundingClientRect();
        const bgEvent = new window.MouseEvent('contextmenu', {
          bubbles: true,
          cancelable: true,
          button: 2,
          clientX: Math.round(bgRect.left + bgRect.width / 2),
          clientY: Math.round(bgRect.top + bgRect.height / 2),
        });
        selBg.dispatchEvent(bgEvent);
        bgPrevented = bgEvent.defaultPrevented;
      }
      return { textPrevented: textEvent.defaultPrevented, bgPrevented };
    });
    assert.equal(cmResult.textPrevented, false);
    if (cmResult.bgPrevented !== null) assert.equal(cmResult.bgPrevented, false);
    assert.equal(await $('[role="menu"]').isExisting(), false);

    assert.equal(await rightClickSelector('.editor-tab.active'), true);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    await dismissMenu();

    // 7. File Viewer — Rendered Markdown preview (`notes.md`): plain prose -> Copy file,
    //    code block -> Copy code + Copy file, selected text -> Copy (rich HTML) + Quote + Copy file.
    fs.writeFileSync(
      path.join(workspace, 'notes.md'),
      '# Notes\n\nShip the **context menu cleanly**.\n\n```sh\necho ready\n```\n',
    );
    await invoke('workflow', {
      threadId: id,
      operation: 'ui',
      input: { action: 'open_document', document: 'notes.md' },
    });
    const filePreview = '.workspace-panel:not([hidden]) .file-preview';
    await browser.waitUntil(
      async () => (await $(`${filePreview} .markdown`).getText()).includes('Ship the context menu'),
      { timeoutMsg: 'Markdown file preview did not render' },
    );
    await browser.execute(() => window.getSelection()?.removeAllRanges());
    assert.equal(await rightClickSelector(`${filePreview} .markdown p`), true);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(await menuLabels(), ['Copy file']);
    await dismissMenu();

    assert.equal(await rightClickSelector(`${filePreview} .markdown-code-block pre code`), true);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(await menuLabels(), ['Copy code', 'Copy file']);
    await clickMenuItem('Copy code');
    await $('[role="menu"]').waitForExist({ reverse: true, timeout: 5000 });
    await browser.waitUntil(
      async () => (await browser.execute(() => window.__riverPilotClipboard)) === 'echo ready\n',
      { timeoutMsg: 'File preview Copy code did not write code source' },
    );

    const fileSpot = await selectPhrase(`${filePreview} .markdown p`, 'context menu cleanly');
    assert.equal(await rightClickSelector(`${filePreview} .markdown p`, fileSpot), true);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(
      await menuLabels(),
      expectedSelectionMenu('context menu cleanly', ['Copy', 'Quote in message', 'Copy file']),
    );
    await clickMenuItem('Copy');
    await $('[role="menu"]').waitForExist({ reverse: true, timeout: 5000 });
    await browser.waitUntil(
      async () =>
        (await browser.execute(() => window.__riverPilotClipboard)) === 'context menu cleanly',
      { timeoutMsg: 'File preview selection Copy did not write selected text' },
    );
    assert.equal(
      await browser.execute(() => window.__riverPilotClipboardHtml),
      '<strong>context menu cleanly</strong>',
    );

    // 8. Rendered plan preview: plain prose -> Copy plan, code block -> Copy code + Copy plan,
    //    selected text -> Copy (rich HTML) + Quote in message + Copy plan.
    await invoke('workflow', {
      threadId: id,
      operation: 'create_plan',
      input: {
        name: 'Context menu plan',
        overview: 'Plan preview right-click actions',
        plan: '# Plan\n\nVerify **plan preview menu**.\n\n```sh\necho plan-ok\n```\n',
      },
    });
    const planPreview = '.workspace-panel:not([hidden]) .plan-preview';
    await browser.waitUntil(
      async () => (await $(`${planPreview} .markdown`).getText()).includes('Verify plan preview'),
      { timeoutMsg: 'Plan preview did not render' },
    );
    await browser.execute(() => window.getSelection()?.removeAllRanges());
    assert.equal(await rightClickSelector(`${planPreview} .markdown p`), true);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(await menuLabels(), ['Copy plan']);
    await dismissMenu();

    assert.equal(await rightClickSelector(`${planPreview} .markdown-code-block pre code`), true);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(await menuLabels(), ['Copy code', 'Copy plan']);
    await clickMenuItem('Copy code');
    await $('[role="menu"]').waitForExist({ reverse: true, timeout: 5000 });
    await browser.waitUntil(
      async () => (await browser.execute(() => window.__riverPilotClipboard)) === 'echo plan-ok\n',
      { timeoutMsg: 'Plan preview Copy code did not write code source' },
    );

    const planSpot = await selectPhrase(`${planPreview} .markdown p`, 'plan preview menu');
    assert.equal(await rightClickSelector(`${planPreview} .markdown p`, planSpot), true);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(
      await menuLabels(),
      expectedSelectionMenu('plan preview menu', ['Copy', 'Quote in message', 'Copy plan']),
    );
    await clickMenuItem('Copy');
    await $('[role="menu"]').waitForExist({ reverse: true, timeout: 5000 });
    await browser.waitUntil(
      async () =>
        (await browser.execute(() => window.__riverPilotClipboard)) === 'plan preview menu',
      { timeoutMsg: 'Plan preview selection Copy did not write selected text' },
    );
    assert.equal(
      await browser.execute(() => window.__riverPilotClipboardHtml),
      '<strong>plan preview menu</strong>',
    );

    // 9. Changes diff viewer: plain diff line -> Copy diff, selected diff -> Copy (plain text)
    //    + Quote in message + Copy diff; changed-file nav buttons stay suppressed.
    await invoke('workflow', {
      threadId: id,
      operation: 'ui',
      input: { action: 'open_document', document: 'changes' },
    });
    await $('.workspace-panel:not([hidden]) .changes-line code').waitForDisplayed({
      timeout: 10000,
    });
    await browser.execute(() => window.getSelection()?.removeAllRanges());
    assert.equal(
      await rightClickSelector('.workspace-panel:not([hidden]) .changes-line code'),
      true,
    );
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(await menuLabels(), ['Copy diff']);
    await clickMenuItem('Copy diff');
    await $('[role="menu"]').waitForExist({ reverse: true, timeout: 5000 });
    await browser.waitUntil(
      async () =>
        (await browser.execute(() => window.__riverPilotClipboard ?? '')).includes(
          '+    println!("custom menu check");',
        ),
      { timeoutMsg: 'Copy diff did not write unified diff text' },
    );
    assert.equal(await browser.execute(() => window.__riverPilotClipboardHtml === undefined), true);

    const diffSpot = await selectPhrase(
      '.workspace-panel:not([hidden]) .changes-diff',
      'custom menu check',
    );
    assert.equal(
      await rightClickSelector('.workspace-panel:not([hidden]) .changes-diff', diffSpot),
      true,
    );
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(
      await menuLabels(),
      expectedSelectionMenu('custom menu check', ['Copy', 'Quote in message', 'Copy diff']),
    );
    await clickMenuItem('Copy');
    await $('[role="menu"]').waitForExist({ reverse: true, timeout: 5000 });
    await browser.waitUntil(
      async () =>
        (await browser.execute(() => window.__riverPilotClipboard)) === 'custom menu check',
      { timeoutMsg: 'Diff selection Copy did not write plain text' },
    );
    assert.equal(await browser.execute(() => window.__riverPilotClipboardHtml === undefined), true);

    assert.equal(
      await rightClickSelector('.workspace-panel:not([hidden]) .changes-files button'),
      true,
    );
    assert.equal(await $('[role="menu"]').isExisting(), false);
  });
});
