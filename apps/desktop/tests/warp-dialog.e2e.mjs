import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { setTheme } from './theme.mjs';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI__.core.invoke(command, args).then(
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

async function context(selector) {
  await browser.execute((selector) => {
    const element = document.querySelector(selector);
    const box = element.getBoundingClientRect();
    element.dispatchEvent(
      new MouseEvent('contextmenu', {
        bubbles: true,
        clientX: box.left + 20,
        clientY: box.top + 10,
      }),
    );
  }, selector);
}

const source = randomUUID();
const other = randomUUID();
const dialog = () => $('.warp-dialog');
const name = () => $('.warp-dialog input:not([type="radio"])');
const snapshot = () => invoke('snapshot');
let warp;

async function open() {
  await context(`[data-thread="${source}"] .thread-select`);
  await $('button=Create warp…').click();
  await dialog().waitForDisplayed();
}

async function save() {
  await $('.warp-dialog button[type="submit"]').click();
  await dialog().waitForExist({ reverse: true });
}

describe('Warp creation dialog', () => {
  it('opens centered with a blank focused name, and cancellation leaves the thread ungrouped', async () => {
    for (const [threadId, title] of [
      [source, 'Name this warp separately'],
      [other, 'Selected elsewhere'],
    ]) {
      await invoke('workflow', {
        threadId,
        operation: 'create',
        input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
    }
    await $(`[data-thread="${other}"] .thread-select`).click();
    for (const theme of ['light', 'dark']) {
      if ((await $('html').getAttribute('data-theme')) !== theme) {
        await setTheme(theme);
      }
      await open();
      assert.equal(await name().getValue(), '');
      assert.equal(await $('.warp-dialog button[type="submit"]').isEnabled(), false);
      const layout = await browser.execute(() => {
        const dialog = document.querySelector('.warp-dialog');
        const box = dialog.getBoundingClientRect();
        return {
          focused: document.activeElement === dialog.querySelector('input'),
          centeredX: Math.abs(box.left + box.width / 2 - window.innerWidth / 2),
          centeredY: Math.abs(box.top + box.height / 2 - window.innerHeight / 2),
          colors: [...dialog.querySelectorAll('[type="radio"]')].map(
            (input) => window.getComputedStyle(input).backgroundColor,
          ),
        };
      });
      assert.ok(layout.focused);
      assert.ok(layout.centeredX < 2 && layout.centeredY < 2, JSON.stringify(layout));
      assert.ok(layout.colors.length > 8);
      assert.equal(new Set(layout.colors).size, layout.colors.length);
      assert.ok(layout.colors.every((color) => color !== 'rgba(0, 0, 0, 0)'));
      await name().setValue('Discard this name');
      const threads = (await snapshot()).threads.map((thread) => thread.id).sort();
      await browser.keys(['Meta', 'n']);
      await browser.keys(['Meta', 'Shift', 'n']);
      assert.equal(await name().isFocused(), true);
      assert.equal(await $('.new-thread-form').isExisting(), false);
      assert.deepEqual((await snapshot()).threads.map((thread) => thread.id).sort(), threads);
      if (theme === 'light') await browser.keys('Escape');
      else await dialog().$('button=Cancel').click();
      await dialog().waitForExist({ reverse: true });
      const state = await snapshot();
      assert.equal(state.threads.find((thread) => thread.id === source).warp, null);
      assert.equal(state.warps.length, 0);
    }
  });

  it('creates the named warp with its chosen purple and keeps both after reload', async () => {
    await open();
    await name().setValue('  Release review  ');
    await $('[aria-label="Purple"]').click();
    const color = Number(await $('[aria-label="Purple"]').getValue());
    assert.ok(color >= 8);
    await save();
    const state = await snapshot();
    warp = state.warps.find((warp) => warp.name === 'Release review');
    assert.ok(warp);
    assert.equal(warp.color, color);
    assert.equal(state.threads.find((thread) => thread.id === source).warp, warp.id);
    assert.equal(state.threads.find((thread) => thread.id === other).warp, null);
    await $(`[data-warp="${warp.id}"] [data-thread="${source}"]`).waitForDisplayed();
    await browser.refresh();
    await $(`[data-warp="${warp.id}"] .warp-name`).waitForDisplayed();
    const restored = (await snapshot()).warps.find((entry) => entry.id === warp.id);
    assert.equal(restored.name, warp.name);
    assert.equal(restored.color, color);
  });

  it('offers one edit action and saves the name and color together', async () => {
    await context(`[data-warp="${warp.id}"] .warp-header`);
    const actions = await browser.execute(() =>
      [...document.querySelectorAll('.context-menu [role="menuitem"]')].map((item) =>
        item.textContent.trim(),
      ),
    );
    assert.deepEqual(actions, ['Edit warp…', 'Dissolve']);
    await $('button=Edit warp…').click();
    await dialog().waitForDisplayed();
    assert.equal(await name().getValue(), warp.name);
    await name().setValue('Release follow-up');
    await $('[aria-label="Teal"]').click();
    const selected = Number(await $('[aria-label="Teal"]').getValue());
    await save();
    warp = (await snapshot()).warps.find((entry) => entry.id === warp.id);
    assert.equal(warp.name, 'Release follow-up');
    assert.equal(warp.color, selected);
    await $(`[data-warp="${warp.id}"] .warp-name`).waitForDisplayed();
    assert.equal(await $(`[data-warp="${warp.id}"] .warp-name`).getText(), warp.name);
  });

  for (const color of ['Pink', 'Red']) {
    it(`selects ${color.toLowerCase()} directly for an existing warp`, async () => {
      await context(`[data-warp="${warp.id}"] .warp-header`);
      await $('button=Edit warp…').click();
      await dialog().waitForDisplayed();
      assert.equal(await name().getValue(), warp.name);
      await $(`[aria-label="${color}"]`).click();
      const selected = Number(await $(`[aria-label="${color}"]`).getValue());
      await save();
      const state = await snapshot();
      assert.equal(state.warps.find((entry) => entry.id === warp.id).color, selected);
      assert.equal(state.warps.length, 1);
      assert.equal(state.threads.find((thread) => thread.id === source).warp, warp.id);
    });
  }
});
