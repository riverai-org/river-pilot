import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

async function invoke(command, args = {}) {
  const result = await browser.executeAsync(
    (command, args, done) =>
      window.__TAURI_INTERNALS__.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      ),
    command,
    args,
  );
  assert.equal(result.error, undefined);
  return result.value;
}

async function key(key, options = {}, selector = '[aria-label="Message"]') {
  return browser.execute(
    (key, options, selector) => {
      const target = document.querySelector(selector);
      target.focus();
      return !target.dispatchEvent(
        new window.KeyboardEvent('keydown', {
          key,
          metaKey: true,
          bubbles: true,
          cancelable: true,
          ...options,
        }),
      );
    },
    key,
    options,
    selector,
  );
}

async function geometry() {
  return browser.execute(() => {
    let probe = document.getElementById('zoom-font-probe');
    if (!probe) {
      probe = document.createElement('span');
      probe.id = 'zoom-font-probe';
      // At 50% this remains above even older WebKit's 9px screen-space floor.
      probe.style.cssText = 'position:fixed;visibility:hidden;font:20px monospace;white-space:pre';
      probe.textContent = 'M';
      document.body.append(probe);
    }
    const root = document.querySelector('.app');
    const line = document.querySelector('.cm-line');
    const range = document.createRange();
    range.selectNodeContents(line);
    return {
      width: window.innerWidth,
      height: window.innerHeight,
      rootWidth: root.getBoundingClientRect().width,
      rootHeight: root.getBoundingClientRect().height,
      fonts: ['.sidebar', '.composer', '.cm-content', '.status-bar'].map((selector) =>
        Number.parseFloat(window.getComputedStyle(document.querySelector(selector)).fontSize),
      ),
      fontSettings: ['--chat-font-size', '--editor-font-size'].map((property) =>
        root.style.getPropertyValue(property),
      ),
      probeWidth: probe.getBoundingClientRect().width,
      probeFont: Number.parseFloat(window.getComputedStyle(probe).fontSize),
      textWidth: range.getBoundingClientRect().width,
      textLength: line.textContent.length,
      zoom: Number(window.localStorage.getItem('river-pilot-ui-zoom')),
    };
  });
}
async function zoomed(percent, baseline) {
  await browser.waitUntil(
    async () => {
      const current = await geometry();
      return (
        current.zoom === percent &&
        Math.abs(current.width - baseline.width / (percent / 100)) <= 1 &&
        Math.abs(current.height - baseline.height / (percent / 100)) <= 1
      );
    },
    { timeoutMsg: `The native webview did not zoom to ${percent}%` },
  );
  const current = await geometry();
  // Whole-page zoom changes the CSS viewport, not individual font settings.
  assert.deepEqual(current.fontSettings, baseline.fontSettings);
  assert.equal(current.probeFont, baseline.probeFont);
  // WebKitGTK can round each glyph advance to whole screen pixels. Comparing
  // entire runs within 1 CSS pixel is invalid: at 110%, a 25-character 20px
  // probe measured 300 -> 295.45 CSS px despite its font remaining 20px.
  // Each baseline/current advance has at most half a screen pixel of rounding.
  const rounding = (fontScale) => (fontScale + 1 / (percent / 100)) / 2;
  assert.ok(
    Math.abs(current.probeWidth - baseline.probeWidth) <= rounding(1),
    JSON.stringify({ current, baseline }),
  );
  // Older WebKit clamps small text to 9 screen pixels. The app deliberately uses
  // native zoom, including that documented limit, rather than overriding fonts.
  // https://github.com/WebKit/WebKit/commit/006da4a5c5bdb70f48561d57b8574763ad72076e
  const clamped = baseline.fonts.map((font) => Math.max(font, 9 / (percent / 100)));
  assert.ok(
    [baseline.fonts, clamped].some((fonts) =>
      fonts.every((font, index) => Math.abs(current.fonts[index] - font) < 0.01),
    ),
    JSON.stringify({ current, baseline }),
  );
  // Check actual text geometry too, not only the engine's computed-style values.
  const editorScale = current.fonts[2] / baseline.fonts[2];
  assert.equal(current.textLength, baseline.textLength);
  assert.ok(
    Math.abs(current.textWidth - baseline.textWidth * editorScale) <=
      current.textLength * rounding(editorScale),
    JSON.stringify({ current, baseline }),
  );
  assert.ok(Math.abs(current.rootWidth - current.width) <= 1);
  assert.ok(Math.abs(current.rootHeight - current.height) <= 1);
}

describe('Whole UI zoom', () => {
  it('scales the native webview from the composer, editor, and dialog, then restores and resets it', async () => {
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'UI zoom fixture', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    await $('[aria-label="Message"]').setValue('Keep this draft while zooming.');
    const path = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'zoom.txt');
    await writeFile(path, 'Text editor zoom fixture\n');
    await invoke('workflow', {
      threadId: id,
      operation: 'ui',
      input: { action: 'open_document', document: path },
    });
    await $('.cm-content').waitForExist();
    const baseline = await geometry();
    assert.equal(baseline.zoom, 100);
    assert.equal(baseline.probeFont, 20);
    assert.ok(baseline.probeWidth > 0 && baseline.textWidth > 0 && baseline.textLength > 0);

    assert.equal(await key('='), true);
    await zoomed(110, baseline);
    assert.equal(await key('+', { shiftKey: true }, '.cm-content'), true);
    await zoomed(120, baseline);
    assert.equal(await $('[aria-label="Message"]').getValue(), 'Keep this draft while zooming.');
    // An empty composer shows its placeholder, which must wrap inside the box
    // rather than scroll it sideways. Scroll sizes round to whole pixels.
    await $('[aria-label="Message"]').clearValue();
    await browser.waitUntil(async () => (await $('[aria-label="Message"]').getValue()) === '');
    const composer = await browser.execute(() => {
      const textarea = document.querySelector('[aria-label="Message"]');
      return { scroll: textarea.scrollWidth, client: textarea.clientWidth };
    });
    assert.ok(composer.scroll <= composer.client + 1, JSON.stringify(composer));

    await browser.executeAsync((done) =>
      window.__TAURI__.event.emit('river-pilot-open-settings', null).then(done),
    );
    await $('.settings-window').waitForDisplayed();
    assert.equal(await key('-', {}, '.settings-window button'), true);
    await zoomed(110, baseline);
    // Shortcut recording must receive the chord rather than zooming the app.
    await $('.settings-nav').$('button=Keyboard').click();
    const recording = '[aria-label="Zoom in"]';
    assert.equal(await key('=', {}, recording), true);
    assert.equal((await geometry()).zoom, 110);
    await key('Escape', { metaKey: false }, recording);

    // A new webview starts at 100%. Reset native zoom independently of storage
    // so reload cannot pass just by retaining the old webview's zoom.
    await invoke('plugin:webview|set_webview_zoom', { label: 'main', value: 1 });
    await browser.waitUntil(async () => (await geometry()).width === baseline.width);
    assert.equal((await geometry()).zoom, 110);
    await browser.refresh();
    await $('.cm-content').waitForExist();
    await zoomed(110, baseline);
    assert.equal(await key('0'), true);
    await zoomed(100, baseline);
    assert.equal(await key('-'), true);
    await zoomed(90, baseline);
    assert.equal(await key('0'), true);
    await zoomed(100, baseline);
    for (let step = 0; step < 5; step++) assert.equal(await key('-'), true);
    await zoomed(50, baseline);
    const clearance = await browser.execute(() => ({
      left: document.querySelector('.title-side button').getBoundingClientRect().left,
      height: document.querySelector('.title-bar').getBoundingClientRect().height,
      contentTop: document.querySelector('.sidebar').getBoundingClientRect().top,
    }));
    // CSS coordinates shrink with page zoom; native window buttons do not.
    // Only macOS draws its window buttons over the title bar.
    if (process.platform === 'darwin') assert.ok(clearance.left * 0.5 >= 78);
    assert.ok(clearance.height * 0.5 >= 36);
    assert.ok(clearance.contentTop * 0.5 >= 36);
    await $('[aria-label="Hide left pane"]').click();
    await browser.waitUntil(async () => (await $('.app').getAttribute('data-left')) === 'hidden');
    await $('[aria-label="Show left pane"]').click();
    await browser.waitUntil(async () => (await $('.app').getAttribute('data-left')) === 'shown');
    assert.equal(await key('0'), true);
    await zoomed(100, baseline);
    assert.deepEqual(await browser.execute(() => window.__riverPilotErrors), []);
  });
});
