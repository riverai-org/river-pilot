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
  it('requires a saved folder, persists it, and uses it for new threads', async () => {
    await $('[aria-label="Workspace setup"]').waitForDisplayed();
    assert.equal((await snapshot()).threads.length, 0);
    assert.equal(await $('textarea[aria-label="Message"]').isExisting(), false);
    await browser.keys(['Meta', 'n']);
    assert.equal((await snapshot()).threads.length, 0);
    const rejected = await call('workflow', {
      threadId: randomUUID(),
      operation: 'create',
      input: { title: 'No implicit workspace' },
    });
    assert.ok(rejected.failure);
    assert.equal((await snapshot()).threads.length, 0);
    // Setup asks for the folder in the system's dialog, which a test cannot drive: the folder
    // is saved as the dialog's answer would be, and setup shows it with the way on.
    assert.equal(await $('.working-folder input').isExisting(), false);
    assert.equal(await $('button=Continue').isExisting(), false);
    const refused = await call('act', {
      action: { action: 'set_config', patch: { defaultWorkspace: '/' } },
    });
    assert.ok(refused.failure);
    assert.equal((await snapshot()).config.defaultWorkspace, '');
    assert.equal((await snapshot()).threads.length, 0);
    const saved = await call('act', {
      action: {
        action: 'set_config',
        patch: { defaultWorkspace: process.env.RIVER_PILOT_TEST_WORKSPACE },
      },
    });
    assert.equal(saved.failure, undefined);
    await browser.waitUntil(async () => !!(await snapshot()).config.defaultWorkspace);
    await $('.chosen-folder').waitForDisplayed();
    assert.equal(await $('button=Continue').isDisplayed(), true);
    await browser.refresh();
    await browser.waitUntil(async () =>
      browser.execute(
        () => window.performance.getEntriesByName('river-pilot-startup-committed').length > 0,
      ),
    );
    await $('.status-bar').waitForDisplayed();
    await browser.waitUntil(async () => !(await $('[aria-label="Workspace setup"]').isExisting()));
    await browser.keys(['Meta', 'n']);
    await browser.waitUntil(async () => (await snapshot()).threads.length === 1);
    const initial = (await snapshot()).threads[0];
    assert.equal(initial.cwd, process.env.RIVER_PILOT_TEST_WORKSPACE);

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
