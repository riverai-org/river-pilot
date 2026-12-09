import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { before, describe, it } from 'mocha';
import { setTheme } from './theme.mjs';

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

async function assertColors() {
  const settled = await browser.executeAsync((done) => {
    let frame;
    const timeout = setTimeout(() => {
      window.cancelAnimationFrame(frame);
      done(false);
    }, 1000);
    const check = () => {
      if (
        [...document.querySelectorAll('.thread-row .thread-label strong')].every(
          (element) => element.getAnimations().length === 0,
        )
      ) {
        clearTimeout(timeout);
        done(true);
      } else {
        frame = window.requestAnimationFrame(check);
      }
    };
    check();
  });
  assert.ok(settled, 'Sidebar text colors did not settle');
  const colors = await browser.execute(() => {
    const probe = document.createElement('span');
    document.body.append(probe);
    const token = (name, property = 'color') => {
      probe.style[property] = `var(--${name})`;
      return window.getComputedStyle(probe)[property];
    };
    const primary = token('text');
    const muted = token('muted');
    const canvas = token('canvas', 'backgroundColor');
    probe.style.color = 'color-mix(in srgb, var(--text) 78%, var(--sidebar))';
    const idle = window.getComputedStyle(probe).color;
    probe.remove();
    const primarySelectors = [
      'html',
      'body',
      '.thread-row.selected .thread-label strong',
      '[aria-label="Message"]',
      '.message.user .user-text',
      '.message.assistant .markdown p',
      '.message.assistant .markdown li',
      '.file-preview .markdown p',
      '.file-preview .markdown li',
    ];
    return {
      primary,
      muted,
      canvas,
      // Where the window blurs the desktop behind its chrome, the root gives
      // way to it and the conversation carries the canvas.
      background: window.getComputedStyle(
        'vibrancy' in document.documentElement.dataset
          ? document.querySelector('main.conversation')
          : document.documentElement,
      ).backgroundColor,
      primarySurfaces: primarySelectors.map((selector) => ({
        selector,
        colors: [...document.querySelectorAll(selector)].map(
          (element) => window.getComputedStyle(element).color,
        ),
      })),
      idle,
      secondary: [
        ...document.querySelectorAll(
          '.thread-row[data-status="idle"]:not(.selected):not([data-unread]) .thread-label strong',
        ),
      ].map((element) => window.getComputedStyle(element).color),
    };
  });
  assert.equal(
    colors.background,
    colors.canvas,
    'Startup background must not override the app canvas',
  );
  assert.notEqual(colors.primary, colors.muted);
  for (const { selector, colors: actual } of colors.primarySurfaces) {
    assert.ok(actual.length, `Missing primary text surface: ${selector}`);
    assert.deepEqual(
      actual,
      actual.map(() => colors.primary),
      `${selector} must use the primary text token`,
    );
  }
  assert.ok(colors.secondary.length);
  assert.deepEqual(
    colors.secondary,
    colors.secondary.map(() => colors.idle),
  );
}

async function assertSyntaxColors(threadId, path) {
  const expected = await browser.execute(() => {
    const probe = document.createElement('span');
    document.body.append(probe);
    const colors = {};
    for (const name of ['keyword', 'name', 'literal', 'string']) {
      probe.style.color = `var(--syntax-${name})`;
      colors[name] = window.getComputedStyle(probe).color;
    }
    probe.remove();
    return colors;
  });
  for (const [mode, selector] of [
    ['Preview', '.file-preview pre code'],
    ['Editor', '.file-editor .cm-content'],
  ]) {
    const toggle = $('button.document-view-toggle');
    if ((await toggle.getText()) === mode) await toggle.click();
    await $(`${selector} .tok-function`).waitForExist();
    const tokens = await browser.execute((selector) => {
      const code = document.querySelector(selector);
      return [...code.querySelectorAll('[class*="tok-"]')].map((element) => ({
        text: element.textContent,
        color: window.getComputedStyle(element).color,
      }));
    }, selector);
    for (const [text, color] of [
      ['pub', expected.keyword],
      ['fn', expected.keyword],
      ['attention', expected.name],
      ['finish', expected.name],
      ['42', expected.literal],
      ['"hello"', expected.string],
    ]) {
      assert.equal(tokens.find((token) => token.text === text)?.color, color, `${mode}: ${text}`);
    }
  }
  await invoke('workflow', {
    threadId,
    operation: 'ui',
    input: { action: 'open_document', document: `${path}#L16C2` },
  });
  await $('.file-editor .cm-content').waitForDisplayed();
  await browser.waitUntil(() =>
    browser.execute(
      () =>
        window.getSelection()?.anchorNode?.parentElement?.closest('.cm-line')?.textContent === '<',
    ),
  );
  await browser.execute(() => {
    document.querySelector('.file-editor .cm-content').dispatchEvent(
      new window.KeyboardEvent('keydown', {
        key: ' ',
        code: 'Space',
        ctrlKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
  });
  await $('.cm-tooltip-autocomplete li:not([aria-selected])').waitForDisplayed();
  const completion = await browser.execute(() => {
    const tooltip = document.querySelector('.cm-tooltip-autocomplete');
    const entry = tooltip.querySelector('li:not([aria-selected])');
    const selected = tooltip.querySelector('li[aria-selected="true"]');
    const probe = document.createElement('span');
    document.body.append(probe);
    probe.style.color = 'var(--text)';
    probe.style.backgroundColor = 'var(--panel)';
    const primary = window.getComputedStyle(probe).color;
    const panel = window.getComputedStyle(probe).backgroundColor;
    probe.style.backgroundColor = 'var(--selected)';
    const selection = window.getComputedStyle(probe).backgroundColor;
    probe.remove();
    return {
      primary,
      panel,
      selection,
      entry: window.getComputedStyle(entry).color,
      background: window.getComputedStyle(tooltip).backgroundColor,
      selectedText: window.getComputedStyle(selected).color,
      selectedBackground: window.getComputedStyle(selected).backgroundColor,
    };
  });
  assert.equal(completion.entry, completion.primary);
  assert.equal(completion.background, completion.panel);
  assert.equal(completion.selectedText, completion.primary);
  assert.equal(completion.selectedBackground, completion.selection);
  await browser.keys('Escape');
  await $('button.document-view-toggle=Preview').click();
}

describe('Theme text colors', () => {
  const id = randomUUID();
  const path = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'theme.md');
  before(async () => {
    await $('.sidebar').waitForExist();
    for (const [threadId, title] of [
      [id, 'Primary thread title'],
      [randomUUID(), 'Other thread title'],
    ]) {
      await invoke('workflow', {
        threadId,
        operation: 'create',
        input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
    }
    await invoke('act', {
      action: { action: 'create_warp', name: 'Theme fixture', threads: [id] },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    await $('[aria-label="Message"]').setValue('Check primary text colors');
    await $('[aria-label="Send"]').click();
    await $('.message.assistant .markdown p').waitForExist();
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.find((thread) => thread.id === id).status === 'idle',
    );
    await $('[aria-label="Message"]').setValue('A readable draft');
    await writeFile(
      path,
      '# Document\n\nReadable paragraph.\n\n- Readable list item\n\n```rust\npub fn attention(value: &mut Graph) {\n    let count = 42;\n    let label = "hello";\n    value.finish();\n}\n```\n\n```html\n<\n```\n',
    );
    await invoke('workflow', {
      threadId: id,
      operation: 'ui',
      input: { action: 'open_document', document: path },
    });
    await $('.file-preview .markdown p').waitForExist();
  });

  for (const theme of ['dark', 'light']) {
    it(`keeps primary text distinct after ${theme} startup and a live theme switch`, async () => {
      await browser.execute((theme) => window.localStorage.setItem('river-pilot-theme', theme), theme);
      await browser.refresh();
      await $('.file-preview .markdown p').waitForExist();
      await $('.message.assistant .markdown p').waitForExist();
      await assertColors();
      await assertSyntaxColors(id, path);
      const next = theme === 'dark' ? 'light' : 'dark';
      await setTheme(next);
      await browser.waitUntil(async () => (await $('html').getAttribute('data-theme')) === next);
      await assertColors();
      await assertSyntaxColors(id, path);
    });
  }
});
