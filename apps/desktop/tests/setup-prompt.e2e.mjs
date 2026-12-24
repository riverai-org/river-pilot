import assert from 'node:assert/strict';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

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

const act = (action) => invoke('act', { action });
const prompt = () => $('[aria-label="Set up a model provider"]');

/** Plays a first-run sign-in's account in the window: no browser opens. */
async function fakeSignIn() {
  await browser.execute(() => {
    const original = window.fetch;
    const url = (command) => window.__TAURI_INTERNALS__.convertFileSrc(command, 'ipc');
    const response = (body) =>
      new window.Response(JSON.stringify(body), {
        headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'ok' },
      });
    const fixture = {
      original,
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
    window.setupFixture = fixture;
    window.fetch = (input, options) => {
      if (input === url('sign_in_status')) return Promise.resolve(response(fixture.status));
      if (input === url('sign_in_begin')) {
        fixture.begun = (fixture.begun ?? 0) + 1;
        fixture.status.pending = true;
        return Promise.resolve(response(null));
      }
      return original(input, options);
    };
  });
}

describe('Provider setup after first run', () => {
  it('prompts at launch while no provider is set up, comes back after a reload, and signs in in one click', async () => {
    await $('.status-bar').waitForExist();
    // First run is over, as for a store an older build kept.
    await invoke('backend', { method: 'dismiss_welcome', params: {} });
    await browser.refresh();
    await $('.status-bar').waitForExist();
    const { config, welcome } = await invoke('snapshot');
    assert.equal(welcome.dismissed, true);
    // Set up, as the fixture is: no prompt.
    await browser.pause(500);
    assert.equal(await prompt().isExisting(), false);
    try {
      // Nothing set up, as after installing over an older build.
      await act({ action: 'set_config', patch: { providers: [] } });
      await prompt().waitForDisplayed();
      const choices = await prompt()
        .$$('.setup-choices button')
        .map((button) => button.getText());
      const presets = await invoke('backend', { method: 'provider_presets', params: {} });
      const primary = presets.find((preset) => preset.firstRun && preset.connect === 'sign-in');
      assert.deepEqual(choices, [`Continue with ${primary.name}`, 'Use other providers']);
      assert.equal(await prompt().$('.primary svg').isExisting(), false);
      // It never blocks: the window answers underneath it.
      assert.equal(await $('.modal').isExisting(), false);
      // Settings, where one's own providers go, has the window to itself:
      // the card waits for it to close, and nothing covers its controls.
      await prompt().$('button=Use other providers').click();
      await $('[role="dialog"][aria-label="Settings"]').waitForDisplayed();
      await prompt().waitForExist({ reverse: true });
      await browser.keys('Escape');
      await $('[role="dialog"][aria-label="Settings"]').waitForExist({ reverse: true });
      await prompt().waitForDisplayed();
      await prompt().$('button[aria-label="Not now"]').click();
      await prompt().waitForExist({ reverse: true });
      // The next launch asks again while nothing is set up.
      await browser.refresh();
      await $('.status-bar').waitForExist();
      await prompt().waitForDisplayed();
      // One click sets the preset up and opens its sign-in.
      await fakeSignIn();
      await prompt().$('button*=Continue with').click();
      // The card says so at once; the sign-in begins once the account's
      // first state is read, which a loaded machine can take a while to do.
      await browser.waitUntil(async () => (await prompt().getText()).includes('in your browser'));
      await browser.waitUntil(() => browser.execute(() => window.setupFixture.begun !== undefined));
      assert.equal(await browser.execute(() => window.setupFixture.begun), 1);
      const signIns = Object.keys((await invoke('snapshot')).config.signIns ?? {});
      assert.equal(signIns.length, 1, signIns.join(', '));
    } finally {
      await browser.execute(() => {
        if (window.setupFixture) window.fetch = window.setupFixture.original;
      });
      await act({ action: 'set_config', patch: { providers: config.providers } });
    }
    // A sign-in begun in the card keeps it, set up as River Pilot now is, until
    // that sign-in is done or the card is put away.
    await browser.pause(500);
    assert.equal(await prompt().isDisplayed(), true);
    await prompt().$('button[aria-label="Not now"]').click();
    await prompt().waitForExist({ reverse: true });
    // Set up, it does not come back.
    await browser.refresh();
    await $('.status-bar').waitForExist();
    await browser.pause(1000);
    assert.equal(await prompt().isExisting(), false);
  });
});
