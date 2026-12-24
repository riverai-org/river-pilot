import assert from 'node:assert/strict';
import { browser, $ } from '@wdio/globals';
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
const providers = async () => (await invoke('snapshot')).config.providers;

async function openProviders() {
  await browser.executeAsync((done) =>
    window.__TAURI__.event.emit('river-pilot-open-settings', null).then(done),
  );
  await $('.settings-window').waitForDisplayed();
  await $('.settings-nav').$('button=Providers').click();
  await $('.provider-list').waitForDisplayed();
}

const sheet = () => $('dialog.add-provider');

// Keys go to this window's focused element, not through the display, which
// a spec running beside this one shares (`browser.keys` would reach its
// window when it has the focus).
async function press(key) {
  await browser.execute((key) => {
    const target = document.activeElement ?? document.body;
    target.dispatchEvent(
      new window.KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }),
    );
  }, key);
}

async function addCustom(baseUrl) {
  await $('button=Add provider').click();
  await sheet().waitForDisplayed();
  const search = sheet().$('[aria-label="Search providers"]');
  await search.waitUntil(async function () {
    return (
      (await browser.execute(() => document.activeElement?.getAttribute('aria-label'))) ===
      'Search providers'
    );
  });
  await search.setValue('custom');
  await press('Enter');
  const url = sheet().$('[aria-label="Provider base URL"]');
  await url.waitForDisplayed();
  await url.setValue(baseUrl);
  await sheet().$('button[type="submit"]').click();
}

describe('Add provider', () => {
  it('checks a server by listing its models, adds it at once, and removes it', async () => {
    await openProviders();
    // The fixture's own providers say how they stand.
    await browser.waitUntil(async () =>
      /^Connected · \d+ models?$/.test(
        await $('[data-provider="openai"] .provider-status').getText(),
      ),
    );
    const before = await providers();
    // The fixture server again, under another name for its host.
    const baseUrl = process.env.RIVER_PILOT_TEST_MODEL_URL.replace('127.0.0.1', 'localhost');
    await addCustom(baseUrl);
    const done = sheet().$('.add-provider-done');
    await done.waitForDisplayed({ timeout: 30_000 });
    assert.match(await done.getText(), /is connected/);
    const [, checked] = (await done.getText()).match(/(\d+) models? in the model picker\./) ?? [];
    assert.ok(checked, await done.getText());
    const added = (await providers()).find((provider) => provider.baseUrl === baseUrl);
    assert.ok(added, 'the checked provider is saved');
    assert.equal(added.preset, 'custom');
    assert.deepEqual(
      (await providers()).slice(0, before.length).map((provider) => provider.id),
      before.map((provider) => provider.id),
    );
    await sheet().$('button=Done').click();
    await sheet().waitForExist({ reverse: true });
    // Its row is there with its models, listed at once.
    const row = $(`[data-provider="${added.id}"]`);
    await row.waitForDisplayed();
    // The row counts its models as the sheet did: one rule for both.
    await browser.waitUntil(
      async () =>
        (await row.$('.provider-status').getText()) ===
        `Connected · ${checked} ${checked === '1' ? 'model' : 'models'}`,
      { timeoutMsg: `the row does not say the ${checked} models the sheet said` },
    );
    // No thread uses it: Remove takes it away without asking.
    await row.$('.provider-options summary').click();
    await row.$(`[aria-label="Remove ${added.id}"]`).click();
    await browser.waitUntil(async () =>
      (await providers()).every((provider) => provider.id !== added.id),
    );
    await row.waitForExist({ reverse: true });
  });

  it('offers OpenRouter first among API keys and checks a pasted key against the chosen server', async () => {
    await $('button=Add provider').click();
    const first = sheet().$('h3=Use an API key').$('..').$('[role="option"]');
    await first.waitForExist();
    assert.equal(await first.$('.add-provider-option-name').getText(), 'OpenRouter');
    assert.ok(await first.$('.provider-icon svg path').isExisting());
    await first.click();
    const key = sheet().$('[aria-label="API key"]');
    await key.waitForDisplayed();
    assert.equal(await key.getAttribute('type'), 'password');
    assert.equal(
      await sheet().$('a.add-provider-link').getAttribute('href'),
      'https://openrouter.ai/keys',
    );
    await sheet().$('summary=Advanced').click();
    const env = sheet().$('label.check input');
    await env.click();
    assert.equal(
      await sheet().$('[aria-label="Key environment variable"]').getAttribute('placeholder'),
      'OPENROUTER_API_KEY',
    );
    await env.click();
    // Never submit even a fixture credential to a live provider.
    const url = sheet().$('[aria-label="Provider base URL"]');
    const fixture = process.env.RIVER_PILOT_TEST_MODEL_URL;
    await url.setValue(fixture);
    assert.equal(await url.getValue(), fixture);
    await key.setValue('fixture-key');
    await sheet().$('button[type="submit"]').click();
    await sheet().$('.add-provider-done').waitForDisplayed();
    const added = (await providers()).find((p) => p.preset === 'openrouter');
    assert.equal(added.baseUrl, fixture);
    assert.equal(added.api, 'chat');
    assert.match(added.credential, /^session:key-/);
    assert.ok(!JSON.stringify(added).includes('fixture-key'));
    await sheet().$('button=Done').click();
    await sheet().waitForExist({ reverse: true });
    await $(`[data-provider="${added.id}"] .provider-options summary`).click();
    await $(`[aria-label="Remove ${added.id}"]`).click();
    await browser.waitUntil(async () => (await providers()).every((p) => p.id !== added.id));
  });

  it('says why a server cannot be listed, saves nothing, and saves a custom one only when asked', async () => {
    await $('.settings-window').waitForDisplayed();
    const before = await providers();
    // Nothing listens on port 9 of this machine.
    await addCustom('http://127.0.0.1:9/v1');
    const alert = sheet().$('[role="alert"]');
    await alert.waitForDisplayed({ timeout: 30_000 });
    assert.equal(
      await alert.getText(),
      'Couldn’t reach 127.0.0.1:9. Check the address and your connection.',
    );
    assert.deepEqual(await providers(), before);
    await sheet().$('button=Save anyway').click();
    await sheet().$('.add-provider-done').waitForDisplayed();
    await browser.waitUntil(async () =>
      (await providers()).some((provider) => provider.baseUrl === 'http://127.0.0.1:9/v1'),
    );
    await press('Escape');
    await sheet().waitForExist({ reverse: true });
    // Escape closed the sheet, not Settings.
    assert.ok(await $('.settings-window').isDisplayed());
    const saved = (await providers()).find(
      (provider) => provider.baseUrl === 'http://127.0.0.1:9/v1',
    );
    await $(`[data-provider="${saved.id}"]`).waitForDisplayed();
  });
});
