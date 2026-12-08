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

describe('Chat, document, and diff context menu', () => {
  it('opens the native OS context menu on unselected and selected content while keeping LinkContextMenu, copy buttons, and app chrome suppression', async () => {
    await $('.status-bar').waitForExist();
    const workspace = process.env.RIVER_PILOT_TEST_WORKSPACE;
    const demoPath = path.join(workspace, 'demo.rs');
    fs.writeFileSync(demoPath, 'fn main() {\n    println!("before");\n}\n');
    execFileSync('git', ['add', 'demo.rs'], { cwd: workspace });
    execFileSync('git', ['commit', '-m', 'Add demo.rs'], { cwd: workspace });
    fs.writeFileSync(demoPath, 'fn main() {\n    println!("native menu check");\n}\n');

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
      `Inspect the scheduler retry loop in [demo.rs](demo.rs#L1), [Tokio docs](https://docs.rs/tokio), [#42](https://github.com/acme/app/pull/42), and [Linked rollout plan](plan:${linkedPlan.id}).`,
      '',
      '```ts',
      codeSource,
      '```',
    ].join('\n');

    await composer.setValue(messageText);
    await $('button[aria-label="Send"]').click();

    await $('.message.user .markdown .markdown-code-block').waitForExist({ timeout: 15000 });
    await $('.message.assistant .markdown').waitForExist({ timeout: 15000 });

    // 1. Unselected AND selected chat prose and code blocks yield to the native OS context menu
    //    (defaultPrevented === false, no custom JS menu), while QuoteSelection stays usable.
    await setClearwater('light');
    await browser.execute(() => window.getSelection()?.removeAllRanges());
    assert.equal(await rightClickSelector('.message.user .markdown p'), false);
    assert.equal(await rightClickSelector('.message.user .markdown-code-block pre code'), false);
    assert.equal(await rightClickSelector('.message.assistant .markdown'), false);
    assert.equal(await $('[role="menu"]').isExisting(), false);

    const spot = await selectPhrase('.message.user .markdown p', 'scheduler retry loop');
    await $('button[aria-label="Quote in message"]').waitForDisplayed({ timeout: 5000 });
    assert.equal(await rightClickSelector('.message.user .markdown p', spot), false);
    assert.equal(await $('[role="menu"]').isExisting(), false);
    assert.equal(
      await browser.execute(() => window.getSelection()?.toString()),
      'scheduler retry loop',
    );
    assert.equal(await $('button[aria-label="Quote in message"]').isDisplayed(), true);

    const codeSpot = await selectPhrase('.message.user .markdown-code-block pre code', 'retryLoop');
    assert.equal(
      await rightClickSelector('.message.user .markdown-code-block pre code', codeSpot),
      false,
    );
    assert.equal(await $('[role="menu"]').isExisting(), false);

    // 2. LinkContextMenu stays intact on unselected links (including real WebKitGTK
    //    `Selection.modify` normalized word selection and unselected remainders of partially
    //    selected links) and yields to native OS menu when a selection spans a link
    //    (web, file, PR, and plan references).
    await browser.execute(() => {
      const p = document.querySelector('.message.user .markdown p');
      const planChip = p.querySelector('button.plan-reference');
      const walker = document.createTreeWalker(p, window.NodeFilter.SHOW_TEXT);
      const firstText = walker.nextNode();
      const range = document.createRange();
      range.setStart(firstText, 0);
      range.setEndAfter(planChip);
      window.getSelection().removeAllRanges();
      window.getSelection().addRange(range);
    });
    assert.equal(await rightClickSelector('.message.user a.web-link'), false);
    assert.equal(await rightClickSelector('.message.user a.file-reference'), false);
    assert.equal(await rightClickSelector('.message.user a.pr-reference'), false);
    assert.equal(await rightClickSelector('.message.user button.plan-reference'), false);
    assert.equal(await $('[role="menu"]').isExisting(), false);

    // Partial spanning selection on `Tokio docs`: select preceding prose + "Tokio" only,
    // leaving "docs" unselected -> clicking "Tokio" yields to native menu, clicking "docs" opens LinkContextMenu.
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

      const selectedWord = document.createRange();
      selectedWord.setStart(linkText, 0);
      selectedWord.setEnd(linkText, 'Tokio'.length);
      const selRect = selectedWord.getBoundingClientRect();

      const unselectedWord = document.createRange();
      unselectedWord.setStart(linkText, 'Tokio '.length);
      unselectedWord.setEnd(linkText, 'Tokio docs'.length);
      const unselRect = unselectedWord.getBoundingClientRect();
      return {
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
    assert.equal(
      await rightClickSelector('.message.user a.web-link', partialSpots.selected),
      false,
    );
    assert.equal(await $('[role="menu"]').isExisting(), false);
    assert.equal(
      await rightClickSelector('.message.user a.web-link', partialSpots.unselected),
      true,
    );
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    assert.ok((await menuLabels()).includes('Copy URL'));
    await dismissMenu();

    // Real WebKitGTK Selection.modify('extend', 'forward', 'word') on the first word of a link
    // (which WebKit normalizes to start at the trailing offset of the preceding text node)
    // MUST still open LinkContextMenu cleanly!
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
    const webLabels = await menuLabels();
    assert.ok(webLabels.includes('Copy URL'), JSON.stringify(webLabels));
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

    // 3. Existing Copy message and Copy code buttons still work cleanly.
    await browser.execute(() => {
      window.__riverPilotClipboard = undefined;
      document.querySelector('.message.user .copy-code').click();
    });
    await browser.waitUntil(
      async () => (await browser.execute(() => window.__riverPilotClipboard)) === `${codeSource}\n`,
      { timeoutMsg: 'Copy code button did not write code source' },
    );

    await browser.execute(() => {
      window.__riverPilotClipboard = undefined;
      document.querySelector('.message.user .copy-message').click();
    });
    await browser.waitUntil(
      async () => (await browser.execute(() => window.__riverPilotClipboard)) === messageText,
      { timeoutMsg: 'Copy message button did not write message source' },
    );

    // 4. Composer textarea keeps native context menu; app chrome stays prevented.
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

    // 5. File Viewer — CodeMirror source editor (`demo.rs`): unselected and selected text
    //    (and `.cm-selectionBackground`) allow native OS menu; tab chrome stays suppressed.
    await invoke('workflow', {
      threadId: id,
      operation: 'ui',
      input: { action: 'open_document', document: 'demo.rs' },
    });
    await $('.workspace-panel:not([hidden]) .cm-content').waitForDisplayed({ timeout: 10000 });
    assert.equal(await rightClickSelector('.workspace-panel:not([hidden]) .cm-line'), false);
    assert.equal(await $('[role="menu"]').isExisting(), false);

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

    // Editor tab keeps its custom tab context menu (and suppresses browser Reload).
    assert.equal(await rightClickSelector('.editor-tab.active'), true);
    await $('[role="menu"]').waitForDisplayed({ timeout: 5000 });
    await dismissMenu();

    // 6. File Viewer — Rendered Markdown preview (`notes.md`): unselected & selected prose and code
    //    blocks yield to native OS menu.
    fs.writeFileSync(
      path.join(workspace, 'notes.md'),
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
    await browser.execute(() => window.getSelection()?.removeAllRanges());
    assert.equal(await rightClickSelector(`${filePreview} .markdown p`), false);
    assert.equal(await rightClickSelector(`${filePreview} .markdown-code-block pre code`), false);
    assert.equal(await $('[role="menu"]').isExisting(), false);

    const fileSpot = await selectPhrase(`${filePreview} .markdown p`, 'context menu cleanly');
    assert.equal(await rightClickSelector(`${filePreview} .markdown p`, fileSpot), false);
    assert.equal(await $('[role="menu"]').isExisting(), false);

    // 7. Rendered plan preview: unselected & selected prose and code blocks yield to native OS menu.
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
    await browser.execute(() => window.getSelection()?.removeAllRanges());
    assert.equal(await rightClickSelector(`${planPreview} .markdown p`), false);
    assert.equal(await rightClickSelector(`${planPreview} .markdown-code-block pre code`), false);
    assert.equal(await $('[role="menu"]').isExisting(), false);

    const planSpot = await selectPhrase(`${planPreview} .markdown p`, 'plan preview menu');
    assert.equal(await rightClickSelector(`${planPreview} .markdown p`, planSpot), false);
    assert.equal(await $('[role="menu"]').isExisting(), false);

    // 8. Changes diff viewer: unselected & selected diff lines yield to native OS menu;
    //    changed-file nav buttons stay suppressed.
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
      false,
    );
    const diffSpot = await selectPhrase(
      '.workspace-panel:not([hidden]) .changes-diff',
      'native menu check',
    );
    assert.equal(
      await rightClickSelector('.workspace-panel:not([hidden]) .changes-diff', diffSpot),
      false,
    );
    assert.equal(
      await rightClickSelector('.workspace-panel:not([hidden]) .changes-files button'),
      true,
    );
    assert.equal(await $('[role="menu"]').isExisting(), false);
  });
});
