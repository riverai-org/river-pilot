import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { DatabaseSync } from 'node:sqlite';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { seedThreadOnReload } from './navigation-fixture.mjs';
import { readTranscript } from './transcript.mjs';

async function invoke(command, args = {}) {
  const result = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI_INTERNALS__.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(result.error, undefined);
  return result.value;
}

const setup = () => $('[aria-label="Welcome setup"]');

async function unfinishedSetup() {
  await $('.status-bar').waitForExist();
  const id = randomUUID();
  const temporary = randomUUID();
  for (const threadId of [id, temporary])
    await invoke('workflow', {
      threadId,
      operation: 'create',
      input: { title: 'Setup fixture', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
  const db = new DatabaseSync(join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'));
  try {
    db.exec('PRAGMA busy_timeout=5000');
    db.prepare('UPDATE welcome SET thread_id=?, initialized=1, dismissed=0').run(id);
  } finally {
    db.close();
  }
  await seedThreadOnReload(temporary);
  await browser.refresh();
  await $('.messages[data-history-loaded="true"]').waitForExist();
  assert.equal(await setup().isExisting(), false);
  return { id, temporary };
}

async function installProviderFailure() {
  await browser.execute(() => {
    const original = window.fetch;
    const url = (command) => window.__TAURI_INTERNALS__.convertFileSrc(command, 'ipc');
    const response = (body, error = false) =>
      new window.Response(JSON.stringify(body), {
        headers: { 'Content-Type': 'application/json', 'Tauri-Response': error ? 'error' : 'ok' },
      });
    const fixture = {
      original,
      checks: 0,
      unreachable: true,
      status: {
        signedIn: false,
        ready: false,
        requiresReauth: false,
        email: null,
        plan: null,
        pending: false,
        error: null,
      },
    };
    window.welcomeFixture = fixture;
    window.fetch = (input, options) => {
      // The first-run sign-in's account, played here: no browser opens.
      if (input === url('sign_in_status')) return Promise.resolve(response(fixture.status));
      if (input === url('sign_in_begin')) {
        fixture.begun = (fixture.begun ?? 0) + 1;
        fixture.status.pending = true;
        return Promise.resolve(response(null));
      }
      if (input === url('backend') && JSON.parse(options.body).method === 'welcome_connectivity') {
        fixture.checks++;
        if (fixture.unreachable)
          return Promise.resolve(response('OpenAI provider: gateway unreachable', true));
      }
      return original(input, options);
    };
  });
}

async function restoreProvider() {
  await browser.execute(() => {
    window.fetch = window.welcomeFixture.original;
  });
}

async function showSetup() {
  const { id, temporary } = await unfinishedSetup();
  await installProviderFailure();
  await invoke('act', { action: { action: 'close_thread', id: temporary } });
  await setup().waitForDisplayed();
  await setup().$('summary').waitForExist();
  assert.equal(await $('.messages').isExisting(), false);
  assert.equal(await $('textarea[aria-label="Message"]').isExisting(), false);
  assert.equal(await $('main > [aria-label="Welcome setup"]').isExisting(), true);
  return id;
}

describe('Welcome setup', () => {
  it('offers the first-run sign-in and your own providers, and keeps setup until a provider answers', async () => {
    await showSetup();
    try {
      const choices = await browser.execute(() =>
        [...document.querySelectorAll('[aria-label="Welcome setup"] button')].map((button) => ({
          text: button.textContent,
          className: button.className,
        })),
      );
      assert.equal(choices.length, 2, JSON.stringify(choices));
      assert.match(choices[0].text, /^Sign in to \S/);
      assert.equal(choices[1].text, 'Use your own providers');
      for (const choice of choices) assert.equal(choice.className, '', 'neither is chosen for you');
      assert.equal(
        await browser.execute(() => !!document.activeElement?.closest('.welcome-setup')),
        false,
      );
      await setup().$('summary').click();
      assert.match(await setup().$('pre').getText(), /OpenAI/);
      await setup().$('button*=Sign in to').click();
      await browser.waitUntil(async () => (await setup().$('h2').getText()).includes('browser'));
      assert.equal(await browser.execute(() => window.welcomeFixture.begun), 1);
      // Signing in added the preset's providers, ahead of the others.
      const config = (await invoke('snapshot')).config;
      const signIn = Object.keys(config.signIns ?? {});
      assert.equal(signIn.length, 1, signIn.join(', '));
      assert.equal(config.providers[0].credential, `session:${signIn[0]}`);
      const before = await browser.execute(() => window.welcomeFixture.checks);
      await browser.executeAsync((done) => {
        Object.assign(window.welcomeFixture.status, {
          signedIn: true,
          ready: true,
          pending: false,
          email: 'fixture@example.invalid',
        });
        window.__TAURI__.event.emit('river-pilot-sign-in', null).then(() => done());
      });
      await setup().$('button=Try again').waitForEnabled();
      assert.ok((await browser.execute(() => window.welcomeFixture.checks)) > before);
      assert.equal((await invoke('snapshot')).welcome.dismissed, false);
      await browser.execute(() => {
        window.welcomeFixture.unreachable = false;
      });
      await setup().$('button=Try again').click();
      await setup().waitForExist({ reverse: true });
      assert.equal((await invoke('snapshot')).welcome.dismissed, true);
    } finally {
      await restoreProvider();
    }
    await browser.refresh();
    await $('.status-bar').waitForExist();
    assert.equal(await setup().isExisting(), false);
  });

  it('keeps a failed setup panel out of a selected thread and clears its flag on a successful response', async () => {
    const id = await showSetup();
    try {
      await setup().$('button=Use your own providers').click();
      await $('button[aria-label="Close settings"]').click();
      await setup().$('button=Try again').click();
      await browser.waitUntil(
        async () => (await browser.execute(() => window.welcomeFixture.checks)) === 2,
      );
      await setup().$('button=Try again').waitForEnabled();
      assert.equal((await invoke('snapshot')).welcome.dismissed, false);
      await $(`[data-thread="${id}"] .thread-select`).click();
      await $('.messages[data-history-loaded="true"]').waitForExist();
      assert.equal(await setup().isExisting(), false);
      await $('[aria-label="Message"]').setValue('welcome recovery fixture');
      await $('[aria-label="Send"]').click();
      await browser.waitUntil(async () => {
        const snapshot = await invoke('snapshot');
        const items = await readTranscript(invoke, id);
        return (
          snapshot.threads.find((thread) => thread.id === id)?.status === 'idle' &&
          items.some((item) => item.kind === 'assistant' && item.state === 'complete')
        );
      });
      assert.equal((await invoke('snapshot')).welcome.dismissed, true);
      assert.equal(await setup().isExisting(), false);
    } finally {
      await restoreProvider();
    }
    await browser.refresh();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    assert.equal(await setup().isExisting(), false);
    assert.equal((await invoke('snapshot')).welcome.dismissed, true);
  });
});
