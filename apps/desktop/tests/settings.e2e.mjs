import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile, writeFile } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) =>
      window.__TAURI__.core.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      ),
    command,
    args,
  );
  assert.equal(response.error, undefined);
  return response.value;
}
const snapshot = () => invoke('snapshot');
const table = [
  '| First column | Second column | Third column | Fourth column | Fifth column |',
  '| --- | --- | --- | --- | --- |',
  '| A longer value | Another longer value | More values to compare | A fourth long value | Last value |',
].join('\n');

async function openSettings() {
  await browser.executeAsync((done) =>
    window.__TAURI__.event.emit('river-pilot-open-settings', null).then(done),
  );
  await $('.settings-window').waitForDisplayed();
}

// The text and editor settings are on Appearance.
async function openAppearance() {
  await openSettings();
  await $('.settings-nav').$('button=Appearance').click();
}

// Done stores the change and closes Settings. Callers go on reading Settings, so it reopens.
async function setFont(kind, size) {
  const label = kind === 'chat' ? 'Chat base font size' : 'Editor font size';
  await $('.settings-nav').$('button=Appearance').click();
  await $(`[aria-label="${label}"]`).setValue(String(size));
  await $('.settings-footer').$('button=Done').click();
  await $('.settings-window').waitForExist({ reverse: true });
  await browser.waitUntil(async () => (await snapshot()).config[kind].fontSize === size);
  await openAppearance();
}

async function selectEditorFont(family) {
  // Embedded WebDriver calls option.click(), which does not change a native select.
  await browser.execute((family) => {
    const select = document.querySelector('[aria-label="Editor font"]');
    select.value = family;
    if (select.value !== family) throw new Error(`Font is not offered: ${family}`);
    select.dispatchEvent(new Event('change', { bubbles: true }));
  }, family);
}

async function fonts() {
  return browser.execute(() => {
    const selectors = {
      root: 'html',
      input: '[aria-label="Message"]',
      mention: '.composer .mention-overlay',
      user: '.message.user .user-text p',
      assistant: '.message.assistant .markdown p',
      heading: '.message.user h1',
      subheading: '.message.user h2',
      minorHeading: '.message.user h3',
      code: '.message.user pre code',
      table: '.message.user table',
      caption: '.message.user .message-meta',
      sidebar: '.thread-row.selected .thread-label strong',
      sidebarBase: '.sidebar',
      editor: '.workspace-panel:not([hidden]) .cm-scroller',
      gutter: '.workspace-panel:not([hidden]) .cm-gutters',
      tab: '.editor-tab.active [role="tab"]',
      toolbar: '.composer .model-button',
      header: '.thread-header .header-offline',
      settings: '.settings-window h2',
      status: '.status-bar',
      statusPath: '.status-bar .property',
    };
    return Object.fromEntries(
      Object.entries(selectors).map(([name, selector]) => {
        const element = document.querySelector(selector);
        if (!element) throw new Error(`Missing typography surface: ${selector}`);
        return [name, parseFloat(window.getComputedStyle(element).fontSize)];
      }),
    );
  });
}

describe('Settings persistence', () => {
  it('opens the Models dialog and returns to the same expanded provider', async () => {
    await $('.status-bar').waitForExist();
    await openSettings();
    await $('.settings-nav').$('button=Providers').click();
    const row = $('[data-provider="openai"]');
    const status = row.$('.provider-status');
    await browser.waitUntil(async () => /\d+ models?$/.test(await status.getText()));
    const count = Number((await status.getText()).match(/(\d+) models?$/)[1]);
    // The embedded driver calls HTMLElement.click(), which WebKit's SVG lacks.
    await browser.execute((arrow) => {
      arrow.scrollIntoView({ block: 'center' });
      const rect = arrow.getBoundingClientRect();
      const target = document.elementFromPoint(
        rect.left + rect.width / 2,
        rect.top + rect.height / 2,
      );
      target.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    }, await row.$('.provider-chevron'));
    const models = row.$('.provider-models');
    await models.waitForDisplayed();
    const trigger = models.$('button[aria-haspopup="dialog"]');
    const remove = row.$('[aria-label="Remove openai"]');
    const options = row.$('.provider-options summary');
    assert.equal(await remove.isDisplayed(), false);
    await options.click();
    await remove.waitForDisplayed();
    await options.click();
    await remove.waitForDisplayed({ reverse: true });
    assert.equal(await trigger.getText(), 'View models');
    assert.equal(await models.$('dialog').isExisting(), false);
    await browser.execute((button) => {
      button.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerType: 'mouse' }));
    }, await trigger);
    await trigger.click();
    const dialog = models.$('dialog.provider-sheet[open]');
    await dialog.waitForDisplayed();
    assert.equal(await dialog.$('h2').getText(), 'OpenAI models');
    assert.ok(await browser.execute((sheet) => document.activeElement === sheet, await dialog));
    await browser.saveScreenshot('test-results/provider-models.png');
    assert.equal((await dialog.$$('li')).length, count);
    assert.ok((await dialog.$('li').getAttribute('title')).startsWith('openai/'));
    assert.equal(await dialog.$('.provider-sheet-body :is(input, button)').isExisting(), false);
    const focusReturned = () =>
      browser.execute(
        () => document.activeElement === document.querySelector('.provider-models > button'),
      );
    await dialog.$('[aria-label="Close"]').click();
    await dialog.waitForExist({ reverse: true });
    await browser.waitUntil(focusReturned);
    await trigger.click();
    await models.$('dialog[open]').waitForDisplayed();
    await browser.keys('Escape');
    await models.$('dialog').waitForExist({ reverse: true });
    await browser.waitUntil(focusReturned);
    assert.equal(await row.$('.provider-summary').getAttribute('aria-expanded'), 'true');
    await row.$('.provider-summary').click();
    await models.waitForExist({ reverse: true });
    const help = $('.provider-help-link');
    assert.ok(
      await browser.execute((link) => {
        const color = window.getComputedStyle(link).color;
        return (
          color === window.getComputedStyle(document.querySelector('.provider-name')).color &&
          [...link.querySelectorAll('svg')].every((icon) => window.getComputedStyle(icon).color === color)
        );
      }, await help),
    );
    await browser.saveScreenshot('test-results/provider-help.png');
    await $('.settings-footer').$('button=Done').click();
    await $('.settings-window').waitForExist({ reverse: true });
  });

  it('scales chat independently from editors without resizing the surrounding UI', async () => {
    await $('.status-bar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Typography fixture', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    await $('[aria-label="Message"]').setValue(
      '# Heading\n\nNormal text.\n\n## Subheading\n\n### Minor heading\n\n```js\nconst value = 1;\n```\n\n' +
        table,
    );
    await $('.composer .send').click();
    await $('.message.assistant .markdown p').waitForExist();
    await browser.waitUntil(async () => {
      const thread = (await snapshot()).threads.find((thread) => thread.id === id);
      return thread.status === 'idle' && !thread.activeTurn;
    });
    const path = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'typography.md');
    await writeFile(
      path,
      '# Preview heading\n\nFirst line\nSecond line\n\n' +
        table +
        '\n\n' +
        Array.from({ length: 100 }, (_, index) => `Font preview line ${index}`).join('\n'),
    );
    await invoke('workflow', {
      threadId: id,
      operation: 'ui',
      input: { action: 'open_document', document: path },
    });
    await $('button.document-view-toggle=Editor').click();
    await $('.workspace-panel:not([hidden]) .cm-content').waitForExist();
    await $('[aria-label="Message"]').setValue(`[@Typography fixture](thread:${id})`);
    await $('.composer .mention-overlay mark').waitForExist();
    await browser.execute(() => {
      const input = document.querySelector('[aria-label="Message"]');
      // The box sizes itself to its text; its limits pin it at one size.
      Object.assign(input.style, {
        width: '200px',
        minHeight: '150px',
        maxHeight: '150px',
      });
      document.querySelector('.workspace-panel:not([hidden]) .cm-content').dataset.typography =
        'mounted';
    });
    await openAppearance();
    const previewSurfaces = await browser.execute(() => {
      const root = document.documentElement;
      const originalTheme = root.dataset.theme;
      try {
        return ['light', 'dark'].map((theme) => {
          root.dataset.theme = theme;
          const preview = window.getComputedStyle(
            document.querySelector('[aria-label="Editor font preview"]'),
          );
          const editor = window.getComputedStyle(
            document.querySelector('.workspace-panel:not([hidden]) .cm-editor'),
          );
          return {
            theme,
            background: preview.backgroundColor,
            editorBackground: editor.backgroundColor,
            border: preview.borderTopStyle,
            borderWidth: parseFloat(preview.borderTopWidth),
            radius: parseFloat(preview.borderTopLeftRadius),
            padding: [preview.paddingTop, preview.paddingRight].map(parseFloat),
          };
        });
      } finally {
        if (originalTheme === undefined) delete root.dataset.theme;
        else root.dataset.theme = originalTheme;
      }
    });
    for (const surface of previewSurfaces) {
      assert.equal(surface.background, surface.editorBackground, surface.theme);
      assert.equal(surface.border, 'solid');
      assert.ok(surface.borderWidth > 0 && surface.radius > 0);
      assert.ok(surface.padding.every((padding) => padding > 0));
    }
    assert.notEqual(previewSurfaces[0].background, previewSurfaces[1].background);
    const baseline = await fonts();
    assert.equal(baseline.editor, 11);
    assert.equal(baseline.user, 14);
    assert.equal(baseline.heading, 24);
    assert.equal(baseline.sidebar, 13);
    const chat = new Set([
      'input',
      'mention',
      'user',
      'assistant',
      'heading',
      'subheading',
      'minorHeading',
      'code',
      'table',
      'caption',
    ]);
    for (const size of [16.5, 8, 32, 18]) {
      await setFont('chat', size);
      // The save acknowledgement precedes the rendered font changes in WebKit.
      await browser.waitUntil(async () => {
        const current = await fonts();
        for (const [name, before] of Object.entries(baseline)) {
          const expected = chat.has(name) ? (before * size) / 14 : before;
          assert.ok(
            Math.abs(current[name] - expected) < 0.02,
            `${name} at chat ${size}: expected ${expected}, got ${current[name]}`,
          );
        }
        return true;
      });
      const layout = await browser.execute(() => {
        const input = document.querySelector('[aria-label="Message"]');
        const mirror = document.querySelector('.composer .mention-overlay');
        const rect = input.getBoundingClientRect();
        return {
          width: rect.width,
          height: rect.height,
          inputLine: window.getComputedStyle(input).lineHeight,
          mirrorLine: window.getComputedStyle(mirror).lineHeight,
        };
      });
      assert.equal(layout.width, 200);
      assert.equal(layout.height, 150);
      assert.equal(layout.inputLine, layout.mirrorLine, 'mention overlay updates without a resize');
    }
    const beforeEditor = await fonts();
    await setFont('editor', 16);
    // Saving confirms persistence; CodeMirror applies its measurement on a later frame.
    await browser.waitUntil(async () => {
      const current = await fonts();
      return current.editor === 16 && current.gutter === 16;
    });
    const afterEditor = await fonts();
    for (const name of Object.keys(baseline)) {
      assert.equal(
        afterEditor[name],
        ['editor', 'gutter'].includes(name) ? 16 : beforeEditor[name],
        name,
      );
    }
    assert.equal(
      await $('.workspace-panel:not([hidden]) .cm-content').getAttribute('data-typography'),
      'mounted',
    );
    await browser.waitUntil(() =>
      browser.execute(() => {
        const line = document.querySelector('.workspace-panel:not([hidden]) .cm-line');
        return Math.abs(line.getBoundingClientRect().height - 16 * 1.1) < 1;
      }),
    );
    const installedFonts = await invoke('installed_font_families');
    assert.ok(installedFonts.includes('Menlo'), 'enumerates fonts installed on the test Mac');
    assert.equal(new Set(installedFonts).size, installedFonts.length);
    const family = installedFonts.find((font) => font !== 'Menlo' && /mono|courier/i.test(font));
    assert.ok(family, 'offers another installed code font');
    const fontFamilies = () =>
      browser.execute(() => {
        const font = (selector) =>
          window.getComputedStyle(document.querySelector(selector)).fontFamily;
        return {
          editor: font('.workspace-panel:not([hidden]) .cm-scroller'),
          gutter: font('.workspace-panel:not([hidden]) .cm-gutters'),
          chat: font('.message.user .user-text p'),
          sidebar: font('.sidebar'),
        };
      });
    const beforeFamily = await fontFamilies();
    const visibleLine = () =>
      browser.execute(() => {
        const scroller = document.querySelector('.workspace-panel:not([hidden]) .cm-scroller');
        const top = scroller.getBoundingClientRect().top;
        const line = [...scroller.querySelectorAll('.cm-line')].find(
          (line) => line.getBoundingClientRect().bottom > top,
        );
        return { text: line.textContent, offset: line.getBoundingClientRect().top - top };
      });
    await browser.executeAsync((done) => {
      document.querySelector('.workspace-panel:not([hidden]) .cm-scroller').scrollTop = 500;
      window.requestAnimationFrame(() => window.requestAnimationFrame(() => done()));
    });
    const beforeScroll = await visibleLine();
    assert.match(beforeScroll.text, /Font preview line/);
    await selectEditorFont(family);
    await browser.waitUntil(async () => {
      const current = await fontFamilies();
      assert.ok(
        current.editor.includes(family),
        JSON.stringify({
          family,
          current,
          selected: await $('[aria-label="Editor font"]').getValue(),
          saved: await browser.execute(() => window.localStorage.getItem('river-pilot-editor-font')),
        }),
      );
      return true;
    });
    await browser.waitUntil(async () => {
      const current = await visibleLine();
      return (
        current.text === beforeScroll.text && Math.abs(current.offset - beforeScroll.offset) < 1
      );
    });
    const afterFamily = await fontFamilies();
    assert.equal(afterFamily.gutter, afterFamily.editor);
    assert.equal(afterFamily.chat, beforeFamily.chat);
    assert.equal(afterFamily.sidebar, beforeFamily.sidebar);
    assert.equal(
      await $('.workspace-panel:not([hidden]) .cm-content').getAttribute('data-typography'),
      'mounted',
      'changing font keeps the editor mounted',
    );
    assert.equal(
      await browser.execute(() => window.localStorage.getItem('river-pilot-editor-font')),
      family,
    );
    assert.equal(
      (await snapshot()).config.editor.fontFamily,
      undefined,
      'font stays desktop-local',
    );
    const configPath = (await snapshot()).configPath;
    const configText = await readFile(configPath, 'utf8');
    assert.ok(
      !configText.includes('[chat]'),
      'new settings stay out of the old strict config schema',
    );
    assert.match(await readFile(join(dirname(configPath), 'chat.toml'), 'utf8'), /fontSize = 18/);
    // File-watcher reload, not just the set_config response, applies the preference.
    await writeFile(join(dirname(configPath), 'chat.toml'), 'fontSize = 20.0\n');
    await browser.waitUntil(async () => (await fonts()).user === 20);
    await $('[aria-label="Close settings"]').click();
    await browser.refresh();
    await $('.workspace-panel:not([hidden]) .cm-scroller').waitForExist();
    await openAppearance();
    assert.equal(await $('[aria-label="Editor font size"]').getValue(), '16');
    assert.equal(await $('[aria-label="Editor font"]').getValue(), family);
    assert.ok((await fontFamilies()).editor.includes(family));
    await selectEditorFont('');
    await browser.waitUntil(async () => (await fontFamilies()).editor === beforeFamily.editor);
    assert.equal(
      await browser.execute(() => window.localStorage.getItem('river-pilot-editor-font')),
      null,
    );
    assert.equal(await $('[aria-label="Chat base font size"]').getValue(), '20');
    const restored = await fonts();
    assert.equal(restored.user, 20);
    assert.equal(restored.editor, 16);
    assert.equal(restored.sidebar, 13);
    assert.equal(restored.root, 13);
    await $('[aria-label="Close settings"]').click();
    await $('button.document-view-toggle=Preview').click();
    await $('.workspace-panel:not([hidden]) .markdown h1').waitForExist();
    const previewFonts = () =>
      browser.execute(() => {
        const preview = document.querySelector('.workspace-panel:not([hidden]) .markdown');
        return [
          window.getComputedStyle(preview).fontSize,
          window.getComputedStyle(preview.querySelector('h1')).fontSize,
        ];
      });
    assert.deepEqual(await previewFonts(), ['14px', '24px']);
    await openAppearance();
    await setFont('chat', 32);
    await setFont('editor', 24);
    assert.deepEqual(await previewFonts(), ['14px', '24px']);
    await $('[aria-label="Close settings"]').click();
    const expandedFont = () =>
      browser.execute(() =>
        parseFloat(
          window.getComputedStyle(document.querySelector('.table-lightbox-content table')).fontSize,
        ),
      );
    await $('.file-preview .expand-table').click();
    await $('.table-lightbox-content table').waitForDisplayed();
    assert.equal(await expandedFont(), 12, 'expanded document tables retain their original size');
    await $('[aria-label="Close table"]').click();
    await $('.message.user .expand-table').click();
    await $('.table-lightbox-content table').waitForDisplayed();
    assert.ok(Math.abs((await expandedFont()) - (12 * 32) / 14) < 0.02);
    await invoke('act', { action: { action: 'set_config', patch: { chat: { fontSize: 18 } } } });
    await browser.waitUntil(async () => Math.abs((await expandedFont()) - (12 * 18) / 14) < 0.02);
    await $('[aria-label="Close table"]').click();
    await openAppearance();
    await setFont('chat', 14);
    await setFont('editor', 11);
    await $('[aria-label="Close settings"]').click();
  });
  it('keeps rejected font edits visible across sections until corrected', async () => {
    await $('.status-bar').waitForExist();
    await browser.executeAsync((done) =>
      window.__TAURI__.event.emit('river-pilot-open-settings', null).then(done),
    );
    await $('.settings-window').waitForDisplayed();
    await $('.settings-nav').$('button=Appearance').click();
    await $('[aria-label="Editor font size"]').setValue('7');
    await $('.settings-footer').$('button=Done').click();
    await browser.waitUntil(async () =>
      (await $('.settings-footer [role="status"]').getText()).includes('Couldn’t save'),
    );
    await $('.settings-nav').$('button=Keyboard').click();
    await $('.settings-nav').$('button=Appearance').click();
    assert.equal(await $('[aria-label="Editor font size"]').getValue(), '7');
    await $('[aria-label="Editor font size"]').setValue('14');
    await $('.settings-footer').$('button=Done').click();
    // A Done that failed kept Settings open; one that stored everything closes it.
    await $('.settings-window').waitForExist({ reverse: true });
    assert.equal((await snapshot()).config.editor.fontSize, 14);
  });
  it('searches every page and opens a result on its own page', async () => {
    await $('.status-bar').waitForExist();
    await openSettings();
    const box = await $('[aria-label="Search settings"]');
    assert.equal(await box.isFocused(), true);
    await browser.keys([...'mirror']);
    await $('.settings-result-count').waitForDisplayed();
    const dialog = await $('.settings-window');
    assert.equal(await dialog.$('[aria-label="Thread list"]').isDisplayed(), true);
    assert.equal(await dialog.$('label*=Mirror layout').isDisplayed(), true);
    assert.equal(await dialog.$('label*=Model for new threads').isDisplayed(), false);
    assert.equal(await $('.settings-nav').$('button*=Agent').isEnabled(), false);
    const marked = await browser.execute(
      () => window.CSS.highlights.get('settings-search')?.size ?? 0,
    );
    assert.ok(marked > 0, 'marks the matching text');
    await browser.saveScreenshot('test-results/settings-search.png');
    await browser.keys('Escape');
    assert.equal(await box.getValue(), '');
    assert.equal(await dialog.isDisplayed(), true);
    assert.equal(await dialog.$('label*=Default working folder').isDisplayed(), true);

    // Find focuses the search box from anywhere in Settings.
    await $('.settings-nav').$('button=Keyboard').click();
    await browser.keys(['Meta', 'f']);
    assert.equal(await box.isFocused(), true);
    await browser.keys([...'warpStyling']);
    const heading = await $('.settings-group[data-group="Sidebar"] .settings-heading button');
    await heading.waitForDisplayed();
    await heading.click();
    assert.equal(await box.getValue(), '');
    assert.equal(await $('.settings-nav').$('button=Agent').getAttribute('aria-pressed'), 'true');
    const shown = await browser.execute(() => {
      const body = document.querySelector('.settings-body').getBoundingClientRect();
      const group = document
        .querySelector('.settings-group[data-group="Sidebar"]')
        .getBoundingClientRect();
      return group.top >= body.top - 1 && group.top < body.bottom;
    });
    assert.equal(shown, true, 'scrolls the opened group into view');
    await browser.keys('Escape');
    await dialog.waitForExist({ reverse: true });
  });
  it('records pressed shortcuts without running them and persists the binding', async () => {
    await $('.status-bar').waitForExist();
    await browser.executeAsync((done) => {
      window.__TAURI__.event.emit('river-pilot-open-settings', null).then(done);
    });
    await $('.settings-window').waitForDisplayed();
    await $('.settings-nav').$('button=Keyboard').click();
    const context = await $('.settings-window').$('label*=Cycle context length').$('input');
    assert.equal(await context.getValue(), "⌘'");
    assert.equal((await snapshot()).config.keys.cycle_context, "mod+'");
    await context.click();
    await browser.keys('Escape');
    assert.equal(await $('.settings-window').isDisplayed(), true);
    assert.equal(await context.getValue(), "⌘'");
    const before = (await snapshot()).threads.length;
    await context.click();
    await browser.keys(['Meta', 'n']);
    assert.equal(await context.getValue(), '⌘N');
    assert.equal((await snapshot()).threads.length, before);
    await browser.keys('Escape');
    assert.equal(await context.getValue(), "⌘'");
    assert.equal((await snapshot()).config.keys.cycle_context, "mod+'");
    await context.click();
    await browser.keys('Backspace');
    assert.equal(await context.getValue(), 'Not set');
    await browser.keys('Escape');
    assert.equal(await context.getValue(), "⌘'");
    await $('.settings-footer').$('button=Done').click();
    await $('.settings-window').waitForExist({ reverse: true });
    assert.equal((await snapshot()).config.keys.cycle_context, "mod+'");
    await openSettings();
    await $('.settings-nav').$('button=Keyboard').click();
    const reopened = await $('.settings-window').$('label*=Cycle context length').$('input');
    await reopened.click();
    await browser.keys(['Meta', 'w']);
    assert.equal(await reopened.getValue(), '⌘W');
    await reopened.click();
    await browser.keys(['Meta', 'k']);
    assert.equal(await reopened.getValue(), '⌘K');
    await $('.settings-footer').$('button=Done').click();
    await $('.settings-window').waitForExist({ reverse: true });
    assert.equal((await snapshot()).config.keys.cycle_context, 'mod+k');
    await browser.refresh();
    await $('.status-bar').waitForExist();
    assert.equal((await snapshot()).config.keys.cycle_context, 'mod+k');
  });

  it('persists Send message mode and controls when Enter inserts a new line vs sends', async () => {
    await $('.status-bar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Send message fixture', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    const composer = $('[aria-label="Message"]');
    await composer.waitForDisplayed();
    await $('.messages[data-history-loaded="true"]').waitForExist();

    const setSendMode = async (mode) => {
      await openSettings();
      await $('.settings-nav').$('button=Agent').click();
      await $('[aria-label="Send message"]').waitForDisplayed();
      await browser.execute((value) => {
        const select = document.querySelector('[aria-label="Send message"]');
        select.value = value;
        if (select.value !== value) throw new Error(`Send mode not offered: ${value}`);
        select.dispatchEvent(new Event('change', { bubbles: true }));
      }, mode);
      await $('[aria-label="Close settings"]').click();
      await $('.settings-window').waitForExist({ reverse: true });
    };

    const setDraft = async (value) => {
      await browser.execute((text) => {
        const input = document.querySelector('[aria-label="Message"]');
        input.focus();
        Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value').set.call(
          input,
          text,
        );
        input.setSelectionRange(text.length, text.length);
        input.dispatchEvent(new Event('input', { bubbles: true }));
        input.setSelectionRange(text.length, text.length);
      }, value);
    };

    // The embedded WebDriver (tauri-plugin-wdio-webdriver 1.4.0) dispatches
    // Enter synthetically without modifier flags or default textarea edits, so
    // exercise Enter and Cmd/Ctrl+Enter through a cancelable keydown event and
    // apply the browser's text edit only when the handler allows a new line.
    const pressComposerEnter = async ({ meta = false, ctrl = false } = {}) =>
      browser.execute(
        ({ meta, ctrl }) => {
          const input = document.querySelector('[aria-label="Message"]');
          input.focus();
          const event = new window.KeyboardEvent('keydown', {
            key: 'Enter',
            metaKey: meta,
            ctrlKey: ctrl,
            bubbles: true,
            cancelable: true,
          });
          input.dispatchEvent(event);
          if (!event.defaultPrevented) {
            document.execCommand('insertText', false, '\n');
          }
          return { prevented: event.defaultPrevented, value: input.value };
        },
        { meta, ctrl },
      );

    const modKey =
      process.platform === 'darwin' ? { meta: true, ctrl: false } : { meta: false, ctrl: true };

    // Default is Enter; switching to mod_enter persists across reload.
    await openSettings();
    await $('.settings-nav').$('button=Agent').click();
    assert.equal(await $('[aria-label="Send message"]').getValue(), 'enter');
    await $('[aria-label="Close settings"]').click();
    await $('.settings-window').waitForExist({ reverse: true });

    await setSendMode('mod_enter');
    await browser.refresh();
    await $(`[data-thread="${id}"] .thread-select`).click();
    await composer.waitForDisplayed();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    assert.equal(
      await browser.execute(() => window.localStorage.getItem('river-pilot-send-message')),
      'mod_enter',
    );

    // In mod_enter mode: simulated Enter allows a new line and Cmd/Ctrl+Enter sends.
    await setDraft('first line');
    const afterModEnterNewline = await pressComposerEnter();
    assert.equal(afterModEnterNewline.prevented, false);
    assert.equal(afterModEnterNewline.value, 'first line\n');
    assert.equal(await $('.message.user').isExisting(), false);
    const modSend = await pressComposerEnter(modKey);
    assert.equal(modSend.prevented, true);
    await $('.message.user .user-text').waitForDisplayed();
    await browser.waitUntil(async () => {
      const thread = (await snapshot()).threads.find((thread) => thread.id === id);
      return thread.status === 'idle' && !thread.activeTurn;
    });

    // In multiline mode: multiline Enter allows a new line; single-line Enter sends.
    await setSendMode('multiline');
    await setDraft('alpha\nbeta');
    const afterMultiNewline = await pressComposerEnter();
    assert.equal(afterMultiNewline.prevented, false);
    assert.equal(afterMultiNewline.value, 'alpha\nbeta\n');
    assert.equal((await $$('.message.user')).length, 1);

    await setDraft('single line');
    const singleSend = await pressComposerEnter();
    assert.equal(singleSend.prevented, true);
    await browser.waitUntil(async () => (await $$('.message.user')).length === 2);

    // Restore default so later checks start clean.
    await setSendMode('enter');
  });
});
