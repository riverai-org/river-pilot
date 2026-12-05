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

async function openSettings() {
  await browser.executeAsync((done) =>
    window.__TAURI__.event.emit('river-pilot-open-settings', null).then(done),
  );
  await $('.settings-window').waitForDisplayed();
}

/** Opens About in Settings and returns whether a loading line ever showed there. */
async function openAbout() {
  await openSettings();
  await browser.execute(() => {
    window.__licensesLoading = false;
    window.__licensesObserver = new window.MutationObserver(() => {
      if (document.querySelector('.settings-body')?.textContent.includes('Reading the licenses'))
        window.__licensesLoading = true;
    });
    window.__licensesObserver.observe(document.body, {
      childList: true,
      subtree: true,
      characterData: true,
    });
  });
  await $('.settings-nav').$('button=About').click();
  assert.equal(await $('.settings-head h3').getText(), 'About');
  assert.equal(await $('.settings-nav').$('button=About').getAttribute('aria-pressed'), 'true');
  assert.equal(await $('.settings-nav').$('button=General').getAttribute('aria-pressed'), 'false');
  const group = await $('.settings-group[data-group="Third-party licenses"]');
  await group.$('p*=carries no THIRD-PARTY-NOTICES.txt').waitForDisplayed();
  return browser.execute(() => {
    window.__licensesObserver.disconnect();
    return window.__licensesLoading;
  });
}

async function closeSettings() {
  await browser.keys('Escape');
  await $('.settings-window').waitForExist({ reverse: true });
}

describe('Third-party licenses', () => {
  it('shows on About what the build carries, at once when it opens again', async () => {
    await $('.status-bar').waitForExist();
    // A test build, like any development build, carries no notices: no
    // bundled file, and none embedded.
    assert.equal(await invoke('third_party_notices'), null);
    await openAbout();
    await browser.saveScreenshot('test-results/third-party-licenses.png');
    await closeSettings();
    // Read once per window: opened again, the page never shows it reading.
    assert.equal(await openAbout(), false);
    await closeSettings();
  });
});
