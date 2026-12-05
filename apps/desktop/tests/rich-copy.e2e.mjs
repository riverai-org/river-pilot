import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { browser, $ } from '@wdio/globals';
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

async function copySelected(selector, mode) {
  return browser.execute(
    (selector, mode) => {
      const root = document.querySelector(selector);
      if (!root) throw new Error(`Missing element for ${selector}`);

      const selection = window.getSelection();
      selection.removeAllRanges();
      const range = document.createRange();

      if (mode.kind === 'all') {
        range.selectNodeContents(root);
      } else if (mode.kind === 'phrase') {
        const walker = document.createTreeWalker(root, window.NodeFilter.SHOW_TEXT);
        let node = walker.nextNode();
        while (node && !node.data.includes(mode.phrase)) node = walker.nextNode();
        if (!node) throw new Error(`No text node contains "${mode.phrase}" under ${selector}`);
        const start = node.data.indexOf(mode.phrase);
        range.setStart(node, start);
        range.setEnd(node, start + mode.phrase.length);
      } else if (mode.kind === 'span') {
        const find = (phrase) => {
          const walker = document.createTreeWalker(root, window.NodeFilter.SHOW_TEXT);
          let node = walker.nextNode();
          while (node && !node.data.includes(phrase)) node = walker.nextNode();
          if (!node) throw new Error(`No text node contains "${phrase}" under ${selector}`);
          return node;
        };
        const a = find(mode.from);
        const b = find(mode.to);
        range.setStart(a, a.data.indexOf(mode.from));
        range.setEnd(b, b.data.indexOf(mode.to) + mode.to.length);
      }

      selection.addRange(range);
      const data = new window.DataTransfer();
      const event = new window.ClipboardEvent('copy', {
        bubbles: true,
        cancelable: true,
        clipboardData: data,
      });
      const target =
        range.commonAncestorContainer instanceof window.Element
          ? range.commonAncestorContainer
          : range.commonAncestorContainer.parentElement;
      target.dispatchEvent(event);
      return {
        prevented: event.defaultPrevented,
        plain: data.getData('text/plain'),
        html: data.getData('text/html'),
      };
    },
    selector,
    mode,
  );
}

describe('Rich-text copy', () => {
  it('copies clean semantic text/html alongside clean text/plain from chat, message button, and Markdown previews in WebKitGTK', async () => {
    await $('.status-bar').waitForExist();
    fs.writeFileSync(
      path.join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'demo.rs'),
      'fn main() {}\n',
    );

    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Rich copy test', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
    const composer = $('textarea[aria-label="Message"]');
    await composer.waitForDisplayed();

    const codeSource = 'export const retries = 3;';
    const emailDraft = [
      '## Release Plan',
      '',
      'Hi team — **bold** and *italic* with ~~old~~, `inline_flag`, and [Tokio docs](https://docs.rs/tokio) plus [Support](mailto:team@example.com).',
      '',
      '- Bullet one',
      '  1. Nested step **one**',
      '  2. Nested step two',
      '- File ref [demo.rs](demo.rs#L1)',
      '',
      '> Please reply inline if anything looks off.',
      '',
      '| Field | Value |',
      '| --- | --- |',
      '| Source | `repository` |',
      '| Rate | $x^2$ |',
      '',
      '```ts',
      codeSource,
      '```',
    ].join('\n');

    await composer.setValue(emailDraft);
    await $('button[aria-label="Send"]').click();

    await $('.message.user .markdown table').waitForExist({ timeout: 15000 });
    await $('.message.user .markdown .markdown-code-block').waitForExist({ timeout: 15000 });
    await $('.message.assistant .markdown').waitForExist({ timeout: 15000 });

    // Test under dark mode to verify dark-mode inline styles never leak into text/html.
    await setTheme('dark');
    await settleAnimations();

    // 1. Full selection copy in chat writes both clean semantic text/html and clean text/plain.
    const full = await copySelected('.message.user .markdown', { kind: 'all' });
    assert.equal(full.prevented, true);
    assert.ok(full.html.includes('<h2>Release Plan</h2>'), full.html);
    assert.ok(full.html.includes('<strong>bold</strong>'), full.html);
    assert.ok(full.html.includes('<em>italic</em>'), full.html);
    assert.ok(full.html.includes('<del>old</del>'), full.html);
    assert.ok(full.html.includes('<code>inline_flag</code>'), full.html);
    assert.ok(full.html.includes('<a href="https://docs.rs/tokio">Tokio docs</a>'), full.html);
    assert.ok(full.html.includes('<a href="mailto:team@example.com">Support</a>'), full.html);
    assert.ok(full.html.includes('<ul>'), full.html);
    assert.ok(full.html.includes('<ol>'), full.html);
    assert.ok(
      full.html.includes(
        '<blockquote><p>Please reply inline if anything looks off.</p></blockquote>',
      ),
      full.html,
    );
    assert.ok(full.html.includes('<table>'), full.html);
    assert.ok(full.html.includes('x<sup>2</sup>'), full.html);
    assert.ok(full.html.includes('<pre><code>export const retries = 3;\n</code></pre>'), full.html);
    assert.ok(!/\bstyle=|\bclass=|\bdata-/i.test(full.html), full.html);
    assert.ok(!full.html.includes('<button'), full.html);
    assert.ok(!full.html.includes('<svg'), full.html);
    assert.ok(!full.html.includes('<annotation'), full.html);
    assert.ok(!/href="[^"]*demo\.rs/i.test(full.html), full.html);
    assert.ok(full.plain.includes('Field\tValue'), full.plain);
    assert.ok(full.plain.includes('Source\trepository'), full.plain);
    assert.ok(!full.plain.includes('Copy table'), full.plain);
    assert.ok(!full.plain.includes('x^2'), full.plain);

    // 2. Partial selections preserve semantic wrappers.
    const partialBold = await copySelected('.message.user .markdown', {
      kind: 'phrase',
      phrase: 'bol',
    });
    assert.equal(partialBold.html, '<strong>bol</strong>');
    assert.equal(partialBold.plain, 'bol');

    const partialLink = await copySelected('.message.user .markdown', {
      kind: 'phrase',
      phrase: 'Tokio',
    });
    assert.equal(partialLink.html, '<a href="https://docs.rs/tokio">Tokio</a>');

    const partialQuote = await copySelected('.message.user .markdown', {
      kind: 'phrase',
      phrase: 'reply inline',
    });
    assert.equal(partialQuote.html, '<blockquote><p>reply inline</p></blockquote>');

    const partialList = await copySelected('.message.user .markdown', {
      kind: 'phrase',
      phrase: 'Bullet one',
    });
    assert.equal(partialList.html, '<ul><li>Bullet one</li></ul>');

    // 3. Multi-cell table selection writes both TSV text/plain and clean <table> text/html.
    const tableCopy = await copySelected('.message.user .markdown table', {
      kind: 'span',
      from: 'Source',
      to: 'repository',
    });
    assert.equal(tableCopy.plain, 'Source\trepository');
    assert.equal(
      tableCopy.html,
      '<table><tbody><tr><td>Source</td><td><code>repository</code></td></tr></tbody></table>',
    );

    // 4. Selection inside fenced code block stays clean plain text (no text/html).
    const codeCopy = await copySelected('.message.user .markdown-code-block pre code', {
      kind: 'span',
      from: 'export',
      to: 'retries',
    });
    assert.equal(codeCopy.prevented, true);
    assert.equal(codeCopy.plain, 'export const retries');
    assert.equal(codeCopy.html, '');

    // 5. Message hover-toolbar Copy button writes both clean text/html and raw Markdown text/plain.
    await browser.execute(() => {
      document.querySelector('.message.user .copy-message').click();
    });
    await browser.waitUntil(
      async () => (await browser.execute(() => window.__riverPilotClipboard)) === emailDraft,
      { timeoutMsg: 'Message Copy button did not write raw Markdown text/plain' },
    );
    const msgHtml = await browser.execute(() => window.__riverPilotClipboardHtml ?? '');
    assert.ok(msgHtml.includes('<h2>Release Plan</h2>'), msgHtml);
    assert.ok(msgHtml.includes('<strong>bold</strong>'), msgHtml);
    assert.ok(msgHtml.includes('<a href="https://docs.rs/tokio">Tokio docs</a>'), msgHtml);
    assert.ok(!/\bstyle=|\bclass=|\bdata-/i.test(msgHtml), msgHtml);
    assert.ok(!/href="[^"]*demo\.rs/i.test(msgHtml), msgHtml);

    // 6. Copy code button stays pure text/plain (clears HTML).
    await browser.execute(() => {
      document.querySelector('.message.user .copy-code').click();
    });
    await browser.waitUntil(
      async () => (await browser.execute(() => window.__riverPilotClipboard)) === `${codeSource}\n`,
      { timeoutMsg: 'Copy code button did not write code source' },
    );
    assert.equal(await browser.execute(() => window.__riverPilotClipboardHtml === undefined), true);

    // 7. Rendered Markdown file preview writes clean semantic text/html on native copy.
    fs.writeFileSync(
      path.join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'notes.md'),
      '# Notes\n\nShip **formatted** [links](https://example.com/guide) cleanly.\n',
    );
    await invoke('workflow', {
      threadId: id,
      operation: 'ui',
      input: { action: 'open_document', document: 'notes.md' },
    });
    const filePreview = '.workspace-panel:not([hidden]) .file-preview .markdown';
    await browser.waitUntil(
      async () => (await $(filePreview).getText()).includes('Ship formatted'),
      { timeoutMsg: 'Markdown file preview did not render' },
    );
    const previewCopy = await copySelected(filePreview, { kind: 'all' });
    assert.equal(previewCopy.prevented, true);
    assert.ok(previewCopy.html.includes('<h1>Notes</h1>'), previewCopy.html);
    assert.ok(previewCopy.html.includes('<strong>formatted</strong>'), previewCopy.html);
    assert.ok(
      previewCopy.html.includes('<a href="https://example.com/guide">links</a>'),
      previewCopy.html,
    );
    assert.ok(!/\bstyle=|\bclass=|\bdata-/i.test(previewCopy.html), previewCopy.html);

    // Zero direct navigator.clipboard violations.
    const violations = await browser.execute(() => window.__riverPilotClipboardViolations ?? []);
    assert.deepEqual(violations, []);
  });
});
