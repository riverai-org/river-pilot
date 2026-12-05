import assert from 'node:assert/strict';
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

describe('Chat and file viewer context menu', () => {
  it('allows native OS context menu on selected text in chat and file viewer while keeping unselected custom menus and chrome suppression', async () => {
    await $('.status-bar').waitForExist();
    fs.writeFileSync(
      path.join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'demo.rs'),
      'fn main() {\n    println!("native menu check");\n}\n',
    );

    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Chat context menu', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
    const composer = $('textarea[aria-label="Message"]');
    await composer.waitForDisplayed();

    const codeSource = [
      'export async function retryLoop(attempts: number) {',
      '  return Math.max(1, attempts);',
      '}',
    ].join('\n');
    const messageText = [
      'Inspect the scheduler retry loop in [demo.rs](demo.rs#L1) and [Tokio docs](https://docs.rs/tokio).',
      '',
      '```ts',
      codeSource,
      '```',
    ].join('\n');

    await composer.setValue(messageText);
    await $('button[aria-label="Send"]').click();

    await $('.message.user .markdown .markdown-code-block').waitForExist({ timeout: 15000 });
    await $('.message.assistant .markdown').waitForExist({ timeout: 15000 });

    // 1. Selected text in chat yields to native OS context menu (defaultPrevented === false,
    //    no custom JS menu) while keeping QuoteSelection's floating button usable.
    await setClearwater('light');
    const spot = await selectPhrase('.message.user .markdown p', 'scheduler retry loop');
    await $('button[aria-label="Quote in message"]').waitForDisplayed({ timeout: 5000 });
    await browser.execute((spot) => {
      const p = document.querySelector('.message.user .markdown p');
      p.dispatchEvent(
        new window.PointerEvent('pointerdown', {
          bubbles: true,
          button: 2,
          clientX: spot.x,
          clientY: spot.y,
        }),
      );
    }, spot);
    const selectedPrevented = await rightClickSelector('.message.user .markdown p', spot);
    assert.equal(selectedPrevented, false);
    assert.equal(await $('[role="menu"]').isExisting(), false);
    assert.equal(
      await browser.execute(() => window.getSelection()?.toString()),
      'scheduler retry loop',
    );
    assert.equal(await $('button[aria-label="Quote in message"]').isDisplayed(), true);

    // Clicking an unselected word in the SAME paragraph (outside selection rects) opens Copy message.
    const unselectedWordSpot = await browser.execute(() => {
      const p = document.querySelector('.message.user .markdown p');
      const node = p.firstChild;
      const range = document.createRange();
      range.setStart(node, 0);
      range.setEnd(node, 'Inspect'.length);
      const rect = range.getBoundingClientRect();
      return {
        x: Math.round(rect.left + rect.width / 2),
        y: Math.round(rect.top + rect.height / 2),
      };
    });
    const sameParaPrevented = await rightClickSelector(
      '.message.user .markdown p',
      unselectedWordSpot,
    );
    assert.equal(sameParaPrevented, true);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(await menuLabels(), ['Copy message']);
    await dismissMenu();

    // 2. Selected text inside a link yields to native OS menu; unselected link opens LinkContextMenu.
    const linkSpot = await selectPhrase('.message.user a.web-link', 'Tokio docs');
    const selectedLinkPrevented = await rightClickSelector('.message.user a.web-link', linkSpot);
    assert.equal(selectedLinkPrevented, false);
    assert.equal(await $('[role="menu"]').isExisting(), false);

    // While Tokio docs is selected, right-clicking the UNSELECTED file link opens LinkContextMenu.
    const fileLinkPrevented = await rightClickSelector('.message.user a.file-reference');
    assert.equal(fileLinkPrevented, true);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.equal((await $$('[role="menu"]')).length, 1);
    const fileLabels = await menuLabels();
    assert.ok(fileLabels.includes('Copy path'), JSON.stringify(fileLabels));
    assert.ok(!fileLabels.includes('Copy message'), JSON.stringify(fileLabels));
    await dismissMenu();

    // Clear selection and verify macOS contextual word auto-selection (pointerdown -> word selected
    // before contextmenu) STILL opens unselected Copy message & LinkContextMenu cleanly!
    await browser.execute(() => window.getSelection()?.removeAllRanges());
    const macAutoSelectPrevented = await browser.execute(() => {
      const p = document.querySelector('.message.user .markdown p');
      const node = p.firstChild;
      const range = document.createRange();
      range.setStart(node, 0);
      range.setEnd(node, 'Inspect'.length);
      const rect = range.getBoundingClientRect();
      const x = Math.round(rect.left + rect.width / 2);
      const y = Math.round(rect.top + rect.height / 2);
      p.dispatchEvent(
        new window.PointerEvent('pointerdown', {
          bubbles: true,
          button: 2,
          clientX: x,
          clientY: y,
        }),
      );
      p.dispatchEvent(
        new window.MouseEvent('mousedown', { bubbles: true, button: 2, clientX: x, clientY: y }),
      );
      window.getSelection().removeAllRanges();
      window.getSelection().addRange(range);
      const ctx = new window.MouseEvent('contextmenu', {
        bubbles: true,
        cancelable: true,
        button: 2,
        clientX: x,
        clientY: y,
      });
      p.dispatchEvent(ctx);
      return ctx.defaultPrevented;
    });
    assert.equal(macAutoSelectPrevented, true);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(await menuLabels(), ['Copy message']);
    await dismissMenu();

    // Clear selection and check unselected web link opens LinkContextMenu.
    await browser.execute(() => window.getSelection()?.removeAllRanges());
    await rightClickSelector('.message.user a.web-link');
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.equal((await $$('[role="menu"]')).length, 1);
    const webLabels = await menuLabels();
    assert.ok(webLabels.includes('Copy URL'), JSON.stringify(webLabels));
    assert.ok(!webLabels.includes('Copy message'), JSON.stringify(webLabels));
    await dismissMenu();

    // 3. Keyboard navigation & composer history/draft isolation on unselected ContentContextMenu
    //    while an unrelated selection exists in another message.
    const assistantPhrase = await browser.execute(() => {
      const text =
        document.querySelector('.message.assistant .markdown')?.textContent?.trim() ?? '';
      return text.split(/\s+/)[0] || text.slice(0, 6);
    });
    assert.ok(assistantPhrase.length > 0, 'assistant reply was empty');
    await selectPhrase('.message.assistant .markdown', assistantPhrase);
    await browser.execute(() => {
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
    assert.equal(await composer.getValue(), '');
    assert.equal(
      await browser.execute(() => document.activeElement?.getAttribute('aria-label') === 'Message'),
      true,
    );

    // Nonempty focused composer draft must never be submitted by Enter while context menu is open.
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

    // 4. Unselected fenced code block: Copy code + Copy message; unselected prose: Copy message.
    await browser.execute(() => window.getSelection()?.removeAllRanges());
    await rightClickSelector('.message.user .markdown-code-block pre code');
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(await menuLabels(), ['Copy code', 'Copy message']);
    await $('[role="menu"] [role="menuitem"]').click();
    await $('[role="menu"]').waitForExist({ reverse: true, timeout: 5000 });
    assert.equal(await browser.execute(() => window.__riverPilotClipboard), `${codeSource}\n`);

    await rightClickSelector('.message.user .markdown p');
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(await menuLabels(), ['Copy message']);
    await $('[role="menu"] [role="menuitem"]').click();
    await $('[role="menu"]').waitForExist({ reverse: true, timeout: 5000 });
    assert.equal(await browser.execute(() => window.__riverPilotClipboard), messageText);

    // 5. Composer textarea keeps native context menu; app chrome stays prevented even with selection.
    await selectPhrase('.message.user .markdown p', 'scheduler retry loop');
    assert.equal(await rightClickSelector('textarea[aria-label="Message"]'), false);
    assert.equal(await rightClickSelector('.sidebar'), true);
    assert.equal(await rightClickSelector('.messages-spacer'), true);
    assert.equal(await $('[role="menu"]').isExisting(), false);

    // 6. File Viewer — CodeMirror source editor (`demo.rs`): right-clicking selected text
    //    (both `.cm-line` text and `.cm-selectionBackground`) yields to native OS menu.
    await invoke('workflow', {
      threadId: id,
      operation: 'ui',
      input: { action: 'open_document', document: 'demo.rs' },
    });
    await $('.workspace-panel:not([hidden]) .cm-content').waitForDisplayed({ timeout: 10000 });
    const cmResult = await browser.execute(() => {
      const content = document.querySelector('.workspace-panel:not([hidden]) .cm-content');
      const walker = document.createTreeWalker(content, window.NodeFilter.SHOW_TEXT);
      let node = walker.nextNode();
      while (node && !node.data.includes('native menu check')) node = walker.nextNode();
      if (!node) throw new Error('Missing demo.rs text in CodeMirror');
      const start = node.data.indexOf('native menu check');
      const range = document.createRange();
      range.setStart(node, start);
      range.setEnd(node, start + 'native menu check'.length);
      content.focus();
      window.getSelection().removeAllRanges();
      window.getSelection().addRange(range);
      const rect = range.getBoundingClientRect();
      const x = Math.round(rect.left + rect.width / 2);
      const y = Math.round(rect.top + rect.height / 2);
      const textEvent = new window.MouseEvent('contextmenu', {
        bubbles: true,
        cancelable: true,
        button: 2,
        clientX: x,
        clientY: y,
      });
      node.dispatchEvent(textEvent);

      // Also test targeting `.cm-selectionBackground` (sibling outside `.cm-content`).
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

    // 7. File Viewer — Rendered Markdown preview (`notes.md`): unselected code block keeps
    //    Copy code; selected text yields to native OS menu.
    fs.writeFileSync(
      path.join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'notes.md'),
      '# Notes\n\nShip the context menu cleanly.\n\n```sh\necho ready\n```\n',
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
    await rightClickSelector(`${filePreview} .markdown-code-block pre code`);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(await menuLabels(), ['Copy code']);
    await $('[role="menu"] [role="menuitem"]').click();
    assert.equal(await browser.execute(() => window.__riverPilotClipboard), 'echo ready\n');

    const fileSpot = await selectPhrase(`${filePreview} .markdown p`, 'context menu cleanly');
    const fileSelPrevented = await rightClickSelector(`${filePreview} .markdown p`, fileSpot);
    assert.equal(fileSelPrevented, false);
    assert.equal(await $('[role="menu"]').isExisting(), false);

    // 8. Rendered plan preview: unselected code block keeps Copy code; selected text yields
    //    to native OS menu.
    await invoke('workflow', {
      threadId: id,
      operation: 'create_plan',
      input: {
        name: 'Context menu plan',
        overview: 'Plan preview right-click actions',
        plan: '# Plan\n\nVerify plan preview menu.\n\n```sh\necho plan-ok\n```\n',
      },
    });
    const planPreview = '.workspace-panel:not([hidden]) .plan-preview';
    await browser.waitUntil(
      async () => (await $(`${planPreview} .markdown`).getText()).includes('Verify plan preview'),
      { timeoutMsg: 'Plan preview did not render' },
    );
    await rightClickSelector(`${planPreview} .markdown-code-block pre code`);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.deepEqual(await menuLabels(), ['Copy code']);
    await $('[role="menu"] [role="menuitem"]').click();
    assert.equal(await browser.execute(() => window.__riverPilotClipboard), 'echo plan-ok\n');

    const planSpot = await selectPhrase(`${planPreview} .markdown p`, 'plan preview menu');
    const planSelPrevented = await rightClickSelector(`${planPreview} .markdown p`, planSpot);
    assert.equal(planSelPrevented, false);
    assert.equal(await $('[role="menu"]').isExisting(), false);
  });
});
