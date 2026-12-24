import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

async function call(command, args = {}) {
  return browser.executeAsync(
    (command, args, done) => {
      window.__TAURI_INTERNALS__.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ failure: String(error) }),
      );
    },
    command,
    args,
  );
}

async function snapshot() {
  const result = await call('snapshot');
  assert.equal(result.failure, undefined);
  return result.value;
}

const field = () => $('input[aria-label="Default working folder"]');

describe('First working folder', () => {
  it('creates a dedicated folder without asking, persists it, and uses it for new threads', async () => {
    const workspace = join(process.env.RIVER_PILOT_TEST_WORKSPACE, '..', 'home', 'River Pilot');
    await $('[aria-label="Appearance setup"]').waitForDisplayed();
    await browser.waitUntil(async () => (await snapshot()).config.defaultWorkspace === workspace);
    assert.equal(await $('.working-folder').isExisting(), false);
    assert.equal(await $('.status-dock, [aria-label="Workspace menu"]').isExisting(), false);
    assert.ok(
      await browser.execute(() => {
        const left = (selector) => document.querySelector(selector).getBoundingClientRect().left;
        return Math.abs(left('.setup-appearance button.primary') - left('.theme-preview')) < 1;
      }),
    );
    const preview = $('.setup-appearance .theme-preview');
    await preview.waitForDisplayed();
    const original = await $('html').getAttribute('data-palette');
    const sakura = '.setup-appearance .theme-tile:has([data-palette="sakura"])';
    const shots = new Map();
    for (const theme of ['mac', 'river-pilot', 'clearwater', 'sortie', 'sakura']) {
      await browser.execute((id) => {
        document.querySelector(`.setup-appearance .theme-tile:has([data-palette="${id}"])`).focus();
      }, theme);
      await browser.waitUntil(async () => (await preview.getAttribute('data-palette')) === theme);
      assert.equal(await $('html').getAttribute('data-palette'), original);
      shots.set(
        theme,
        await browser.execute(() => {
          const { backgroundColor, backgroundImage, filter } = window.getComputedStyle(
            document.querySelector('.toy-shot'),
          );
          return { backgroundColor, backgroundImage, filter };
        }),
      );
      await browser.saveScreenshot(
        join(process.env.RIVER_PILOT_TEST_RESULTS, `theme-${theme}.png`),
      );
    }
    const genesis = shots.get('sortie');
    shots.delete('sortie');
    const rapids = [...shots.values()];
    const pilot = shots.get('river-pilot');
    assert.equal(pilot.filter, 'none');
    assert.deepEqual(shots.get('mac'), pilot);
    assert.deepEqual(shots.get('clearwater'), pilot);
    assert.equal(genesis.filter, 'none');
    assert.notEqual(shots.get('river-pilot').backgroundColor, shots.get('sakura').backgroundColor);
    assert.ok(rapids.every((shot) => shot.backgroundImage !== genesis.backgroundImage));
    await $(sakura).click();
    assert.equal(await $('html').getAttribute('data-palette'), 'sakura');
    await $('.setup-appearance .theme-tile:has([data-palette="mac"])').click();
    await browser.waitUntil(async () => (await $('html').getAttribute('data-palette')) === 'mac');
    assert.equal((await snapshot()).threads.length, 0);
    assert.equal((await call('prepare_default_workspace')).value, workspace);
    const refused = await call('act', {
      action: { action: 'set_config', patch: { defaultWorkspace: '/' } },
    });
    assert.ok(refused.failure);
    assert.equal((await snapshot()).config.defaultWorkspace, workspace);
    assert.equal((await snapshot()).threads.length, 0);
    const continueButton = () => $('.setup-appearance button.primary');
    await continueButton().waitForEnabled();
    await continueButton().click();
    await $('.setup-appearance').waitForExist({ reverse: true });
    const choices = () => $('.setup-choices');
    await choices().waitForDisplayed();
    assert.equal(await $('.status-dock, [aria-label="Workspace menu"]').isExisting(), false);
    assert.ok(
      await browser.execute(() => {
        const [start, sessions] = [...document.querySelectorAll('.setup-choices label')].map(
          (label) => label.getBoundingClientRect(),
        );
        const action = document
          .querySelector('.setup-import button.primary')
          .getBoundingClientRect();
        return start.right <= sessions.left && Math.abs(start.left - action.left) < 1;
      }),
    );
    await browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, 'first-thread.png'));
    await $('.setup-choices label:last-child').click();
    await $('.setup-import li').waitForDisplayed();
    await browser.waitUntil(() =>
      browser.execute(
        () => document.querySelector('.setup-session-panel').getAnimations().length === 0,
      ),
    );
    await browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, 'import.png'));
    await $('.setup-choices label:first-child').click();
    await browser.waitUntil(() =>
      browser.execute(() => {
        const panel = document.querySelector('.setup-session-panel');
        return panel.inert && panel.getBoundingClientRect().height === 0;
      }),
    );
    const back = $('.title-bar button[aria-label="Back"]');
    await back.click();
    await continueButton().waitForDisplayed();
    await back.click();
    const resume = $('.welcome-setup .row').$('button=Continue');
    await resume.waitForDisplayed();
    await browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, 'connect.png'));
    await resume.click();
    await continueButton().waitForDisplayed();
    await continueButton().click();
    await choices().waitForDisplayed();
    await $('.setup-import button.primary').click();
    await $('.status-bar').waitForDisplayed();
    await $('[aria-label="Workspace menu"]').waitForDisplayed();
    await browser.refresh();
    await browser.waitUntil(async () =>
      browser.execute(
        () => window.performance.getEntriesByName('river-pilot-startup-committed').length > 0,
      ),
    );
    await $('.status-bar').waitForDisplayed();
    assert.equal(await $('.first-run').isExisting(), false);
    await browser.waitUntil(async () => (await snapshot()).threads.length === 1);
    const initial = (await snapshot()).threads[0];
    assert.equal(initial.cwd, workspace);

    const nextFolder = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'another-folder');
    await mkdir(nextFolder);
    await browser.executeAsync((done) =>
      window.__TAURI__.event.emit('river-pilot-open-settings', null).then(done),
    );
    await $('.settings-window').waitForDisplayed();
    await field().setValue(nextFolder);
    await browser.execute(() =>
      document.querySelector('input[aria-label="Default working folder"]').blur(),
    );
    await browser.waitUntil(async () => (await snapshot()).config.defaultWorkspace === nextFolder);
    assert.equal((await snapshot()).threads[0].cwd, initial.cwd);
    await browser.keys('Escape');
    await browser.keys(['Meta', 'n']);
    // Leaving the first thread unused discards it, so only the new one may remain.
    let next;
    await browser.waitUntil(
      async () => (next = (await snapshot()).threads.find((thread) => thread.id !== initial.id)),
    );
    assert.equal(next.cwd, nextFolder);
    const created = await call('workflow', {
      threadId: randomUUID(),
      operation: 'create',
      input: { title: 'Configured default' },
    });
    assert.equal(created.failure, undefined);
    assert.equal(created.value.cwd, nextFolder);
  });
});
