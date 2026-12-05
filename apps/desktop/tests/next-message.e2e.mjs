import assert from 'node:assert/strict';
import { access, readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { URL } from 'node:url';
import { $, $$, browser } from '@wdio/globals';
import { before, describe, it } from 'mocha';
import { decodePng } from './png.mjs';

// Tab suggestions in the native app, against the fixture server: Enable Tab
// completion is on by default with no model chosen (sending nothing), then
// active once a fast model of the thread's own provider is selected, painted
// in the empty message box, inserted by Tab, restored whenever the box is
// cleared again (and not dismissed by Escape or typing), and never sent by itself.

// The window with no thread open has a message box too; this is the open thread's.
const message = () => $('.composer:not(.new-thread-bar) [aria-label="Message"]');
const toggle = 'input[aria-label="Enable Tab completion"]';
const modelSelect = 'select[data-search="nextMessage.model"]';
const preview = 'button[aria-label="Insert suggestion"]';
// The one fast model of the fixture providers: OpenAI's listing has it,
// the thread's own model is OpenAI's too.
const MODEL = 'openai/gpt-5.5-mini';
const PROMPT = 'tab-to-draft fixture';

async function previewRequests() {
  return (await fetch(new URL('/test/next-message', process.env.RIVER_PILOT_TEST_MODEL_URL))).json();
}

const setting = () => join(process.env.RIVER_PILOT_CONFIG_DIR, 'next-message.toml');

async function openModels() {
  await browser.executeAsync((done) =>
    window.__TAURI__.event.emit('river-pilot-open-settings', null).then(done),
  );
  await $('.settings-window').waitForDisplayed();
  await $('.settings-nav').$('button=Agent').click();
  await $(toggle).waitForDisplayed();
}

async function closeSettings() {
  await browser.keys('Escape');
  await $('.settings-window').waitForExist({ reverse: true });
  await message().click();
}

async function replies() {
  return (await $$('.messages-content .message.assistant')).length;
}

async function send(prompt) {
  const before = await replies();
  await message().setValue(prompt);
  await browser.keys('Enter');
  await browser.waitUntil(async () => (await replies()) > before, {
    timeoutMsg: 'the fixture never replied',
  });
}

async function previewText() {
  await $('.draft-suggestion > label').waitForDisplayed();
  await $(preview).waitForDisplayed();
  const text = await browser.execute((selector) => {
    const id = document.querySelector(selector).getAttribute('aria-describedby');
    return document.getElementById(id)?.textContent.trim();
  }, preview);
  assert.ok(text, 'the preview names its proposed message without editing the draft');
  return text;
}

async function selectModel(model) {
  // Embedded WebDriver's option.click() doesn't change a WebKit select.
  await browser.waitUntil(
    () =>
      browser.execute(
        (selector, model) => {
          const select = document.querySelector(selector);
          if (!select || ![...select.options].some((option) => option.value === model))
            return false;
          select.value = model;
          select.dispatchEvent(new Event('change', { bubbles: true }));
          return true;
        },
        modelSelect,
        model,
      ),
    { timeoutMsg: `Settings must offer ${model}` },
  );
}

/** At a narrow width the suggestion wraps inside the box, clear of the Tab hint. */
async function checkWrappedPreview(screenshot) {
  const size = await browser.getWindowSize();
  try {
    await browser.setWindowSize(780, size.height);
    await browser.waitUntil(async () => await browser.execute(() => window.innerWidth <= 780));
    const layout = await browser.execute(() => {
      const text = document.querySelector('.draft-suggestion > label');
      const range = document.createRange();
      range.selectNodeContents(text);
      const lines = [...range.getClientRects()].filter((rect) => rect.width && rect.height);
      const box = document.querySelector('.composer-input').getBoundingClientRect();
      const tab = text.nextElementSibling.getBoundingClientRect();
      const last = lines.at(-1);
      return {
        x: Math.round(last.left + last.width / 2),
        y: Math.round(last.top + last.height / 2),
        rows: new Set(lines.map((line) => Math.round(line.top))).size,
        fits: lines.every(
          (line) =>
            line.left >= box.left - 1 &&
            line.right <= box.right + 1 &&
            line.top >= box.top - 1 &&
            line.bottom <= box.bottom + 1 &&
            !(
              line.left < tab.right &&
              line.right > tab.left &&
              line.top < tab.bottom &&
              line.bottom > tab.top
            ),
        ),
      };
    });
    assert.ok(layout.rows > 1, 'the whole suggestion wraps across lines');
    assert.ok(layout.fits, 'every line fits in the box without covering the Tab hint');
    await browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, screenshot));
    const before = await message().getValue();
    await browser.performActions([
      {
        type: 'pointer',
        id: 'mouse',
        parameters: { pointerType: 'mouse' },
        actions: [
          { type: 'pointerMove', origin: 'viewport', x: layout.x, y: layout.y },
          { type: 'pointerDown', button: 0 },
          { type: 'pointerUp', button: 0 },
        ],
      },
    ]);
    await browser.releaseActions();
    assert.equal(await message().isFocused(), true, 'clicking the suggestion focuses Message');
    assert.equal(await message().getValue(), before, 'clicking the suggestion only focuses it');
  } finally {
    await browser.setWindowSize(size.width, size.height);
  }
}

/** The suggestion's words are painted in the empty box, not only its Tab hint. */
async function checkPaintedPreview() {
  const dir = process.env.RIVER_PILOT_TEST_RESULTS;
  const geometry = await browser.execute(() => {
    const span = document.querySelector('.draft-suggestion > label');
    return {
      width: window.innerWidth,
      span: span.getBoundingClientRect().toJSON(),
      button: span.nextElementSibling.getBoundingClientRect().toJSON(),
    };
  });
  await writeFile(join(dir, 'next-message-preview.json'), JSON.stringify(geometry, null, 2));
  const image = decodePng(await browser.saveScreenshot(join(dir, 'next-message-preview.png')));
  const { span, button } = geometry;
  assert.ok(span.right <= button.left || span.bottom <= button.bottom, 'text and keycap apart');
  const scale = image.width / geometry.width;
  // Read only inside the text: a caret or the keycap proves nothing. Count
  // columns that differ from the blank top of their own column.
  let inkColumns = 0;
  for (let x = Math.ceil((span.left + 4) * scale); x < Math.floor(span.right * scale); x++) {
    const top = Math.ceil(span.top * scale);
    const background = image.pixel(x, top);
    for (let y = top + 1; y < Math.floor(span.bottom * scale); y++) {
      if (image.pixel(x, y).some((value, c) => Math.abs(value - background[c]) > 24)) {
        inkColumns++;
        break;
      }
    }
  }
  assert.ok(inkColumns > 16 * scale, 'the suggestion paints its text in the empty box');
}

describe('Tab suggestions', () => {
  before(async () => {
    await $('.status-bar').waitForExist();
    await browser.keys(['Meta', 'n']);
    await message().waitForDisplayed();
  });

  it('has Enable Tab completion on by default, yet sends nothing without a chosen model', async () => {
    await openModels();
    assert.equal(await $(toggle).isSelected(), true);
    assert.equal(await $(modelSelect).getValue(), '');
    await closeSettings();
    await send(PROMPT);
    // Settle: the thread is idle and its reply shown, the moment a window
    // with a model chosen would ask.
    await $('.thread-row.selected[data-status="idle"]').waitForExist();
    assert.equal((await $$(preview)).length, 0);
    assert.deepEqual(await previewRequests(), []);
    await assert.rejects(access(setting()), { code: 'ENOENT' });
  });

  it('offers only fast models of a provider that can serve them', async () => {
    await openModels();
    await browser.waitUntil(
      async () =>
        (await browser.execute(
          (selector) => document.querySelector(selector)?.options.length ?? 0,
          modelSelect,
        )) > 1,
      { timeoutMsg: 'the model list never loaded' },
    );
    const offered = await browser.execute(
      (selector) => [...document.querySelector(selector).options].map((option) => option.value),
      modelSelect,
    );
    assert.deepEqual(offered, ['', MODEL]);
    await closeSettings();
  });

  it('suggests after a reply on the chosen model; Tab inserts it and nothing is sent', async () => {
    await openModels();
    assert.equal(await $(toggle).isSelected(), true);
    await selectModel(MODEL);
    await browser.waitUntil(
      async () => (await readFile(setting(), 'utf8').catch(() => '')).includes(MODEL),
      { timeoutMsg: 'the model must be saved in next-message.toml' },
    );
    const config = await readFile(join(process.env.RIVER_PILOT_CONFIG_DIR, 'config.toml'), 'utf8');
    assert.ok(!config.includes('nextMessage'), 'config.toml stays readable by an older build');
    await closeSettings();

    // The reply already shown is suggested for as soon as the setting is on.
    const text = await previewText();
    assert.equal(await message().getValue(), '');
    const [request] = await previewRequests();
    assert.equal(request.model, 'gpt-5.5-mini');
    assert.equal(request.store, false);
    assert.deepEqual(request.tools, []);
    assert.equal(request.max_output_tokens, 768);
    assert.equal(request.prompt_cache_key, undefined);
    const context = JSON.parse(request.input.find((item) => item.role === 'user').content[0].text);
    assert.equal(context.request, PROMPT);

    await checkPaintedPreview();
    await checkWrappedPreview('next-message-wrapped.png');

    // Enter does not send a suggestion that was never inserted.
    const users = (await $$('.message.user')).length;
    await browser.keys('Enter');
    assert.equal(await message().getValue(), '');
    await browser.keys('Tab');
    await browser.waitUntil(async () => (await message().getValue()) === text);
    assert.equal(await message().isFocused(), true);
    await $(preview).waitForExist({ reverse: true });
    assert.equal((await $$('.message.user')).length, users, 'Tab only drafts it');

    // Cleared again, the same suggestion is back, asked for once.
    await browser.execute(() => document.activeElement.select());
    await browser.keys('Backspace');
    assert.equal(await previewText(), text);
    // Escape does not dismiss or disable the suggestion.
    await browser.keys('Escape');
    assert.equal(await previewText(), text);
    // Typing hides the placeholder; deleting back to empty restores it without re-asking.
    await message().setValue('x');
    await $(preview).waitForExist({ reverse: true });
    await browser.keys('Backspace');
    assert.equal(await previewText(), text);
    assert.equal((await previewRequests()).length, 1);
    // Tab still inserts the restored suggestion cleanly.
    await browser.keys('Tab');
    await browser.waitUntil(async () => (await message().getValue()) === text);
    await $(preview).waitForExist({ reverse: true });
    await browser.execute(() => document.activeElement.select());
    await browser.keys('Backspace');
    assert.equal(await previewText(), text);
    assert.equal((await previewRequests()).length, 1);
  });

  it('turned off again, a new reply asks nothing', async () => {
    await openModels();
    await $(toggle).click();
    assert.equal(await $(toggle).isSelected(), false);
    await closeSettings();
    const asked = (await previewRequests()).length;
    await send(PROMPT);
    await $('.thread-row.selected[data-status="idle"]').waitForExist();
    assert.equal((await $$(preview)).length, 0);
    assert.equal((await previewRequests()).length, asked);
  });
});
