import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { setTheme } from './theme.mjs';
import { readTranscript } from './transcript.mjs';

// The hub, this window's daemon, has the fixture's Anthropic provider; the
// peer, a linked host, has OpenAI's and Google's alone (desktop-scenario.mjs). A thread
// on the peer set to an Anthropic model is the one a Mac's ChatGPT model
// makes on a VM without the ChatGPT sign-in.

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI_INTERNALS__.invoke(command, args).then(
        (result) => done({ result }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(response.error, undefined, `invoke ${command}`);
  return response.result;
}

const CLAUDE = 'anthropic/claude-fable-5-1';
const peerLink = async () =>
  (await invoke('backend', { method: 'hosts', params: {} })).hosts.find(
    (link) => link.name === 'peer',
  );

async function shot(name) {
  if (!process.env.RIVER_PILOT_TEST_RESULTS) return;
  for (const theme of ['light', 'dark']) {
    await setTheme(theme);
    await browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, `${name}-${theme}.png`));
  }
  await setTheme('light');
}

/** Each row of the open model picker: its reference, text and whether it is disabled. */
const rows = () =>
  browser.execute(() =>
    [...document.querySelectorAll('.palette [role="option"]')].map((row) => ({
      id: row
        .querySelector('.model-favorite')
        ?.getAttribute('aria-label')
        ?.replace(/^Favorite /, ''),
      text: row.textContent ?? '',
      disabled: row.getAttribute('aria-disabled') === 'true',
      selected: row.getAttribute('aria-selected') === 'true',
    })),
  );

describe('A thread on a linked host', () => {
  it('is offered and checked against that host’s models, not this computer’s', async () => {
    await browser.waitUntil(async () => (await peerLink())?.synced === true, {
      timeout: 60_000,
      timeoutMsg: `the hub never synced the peer: ${JSON.stringify(await peerLink())}`,
    });
    // This computer serves the model; the peer has no Anthropic provider.
    const here = await invoke('backend', {
      method: 'model_availability',
      params: { model: CLAUDE },
    });
    assert.equal(here.available, true, JSON.stringify(here));

    // A turn the peer starts anyway says the peer has no such provider.
    const direct = randomUUID();
    await invoke('workflow', {
      threadId: direct,
      operation: 'create',
      input: { title: 'Sent straight to the peer', host: 'peer', model: CLAUDE },
    });
    await invoke('act', { action: { action: 'send', id: direct, prompt: 'hello from the hub' } });
    let failure;
    await browser.waitUntil(
      async () => {
        failure = (await readTranscript(invoke, direct)).find((item) => item.kind === 'error');
        return !!failure;
      },
      { timeout: 30_000, timeoutMsg: 'the peer never failed the turn' },
    );
    assert.match(failure.text, /No provider "anthropic" is configured on /, failure.text);
    assert.doesNotMatch(failure.text, /<provider>/, failure.text);

    // The composer marks the model before anything is sent.
    const threadId = randomUUID();
    await invoke('workflow', {
      threadId,
      operation: 'create',
      input: { title: 'Claude on the peer', host: 'peer', model: CLAUDE },
    });
    await $(`[data-thread="${threadId}"] .thread-select`).click();
    const chip = $('.composer .model-button');
    await browser.waitUntil(
      async () => (await chip.getAttribute('class')).includes('unavailable'),
      {
        timeout: 30_000,
        timeoutMsg: 'the model chip never read unavailable on the peer',
      },
    );
    const message = $('.composer:not(.new-thread-bar) [aria-label="Message"]');
    await message.setValue('carry on over there');
    await browser.keys('Enter');
    const notice = $('.model-unavailable-notice');
    await notice.waitForDisplayed({ timeout: 10_000 });
    const said = await notice.getText();
    assert.match(said, /isn’t served by any provider on peer\./, said);
    assert.equal(await message.getValue(), 'carry on over there');
    assert.ok(
      !(await readTranscript(invoke, threadId)).some((item) => item.kind === 'user'),
      'nothing was sent',
    );
    // The status bar's route is the peer's too: it has no Anthropic provider.
    const route = $('button[aria-label="Model backend"]');
    await browser.waitUntil(async () => (await route.getText()) === 'Route unavailable', {
      timeout: 15_000,
      timeoutMsg: 'the status bar named this computer’s route for the peer’s thread',
    });
    assert.match(await route.getAttribute('title'), /No provider "anthropic" is configured on /);
    await shot('linked-host-model-unavailable');

    // The picker lists the peer's models; the Anthropic one stays, dimmed,
    // with why, and cannot be applied.
    await $('button=Choose model…').click();
    await $('[aria-label="Model search"]').waitForDisplayed();
    let listed;
    await browser.waitUntil(
      async () => {
        listed = await rows();
        return listed.some((row) => row.id?.startsWith('openai/'));
      },
      { timeout: 30_000, timeoutMsg: 'the picker never listed the peer’s models' },
    );
    const claude = listed.find((row) => row.id === CLAUDE);
    assert.ok(claude, JSON.stringify(listed));
    assert.equal(claude.disabled, true);
    assert.match(claude.text, /Anthropic isn’t set up on peer/);
    assert.ok(
      listed.every((row) => row.id === CLAUDE || /^(openai|google)\//.test(row.id ?? '')),
      JSON.stringify(listed),
    );
    assert.equal(await $('.palette-actions').$('button=Apply').isEnabled(), false);
    await shot('linked-host-model-picker');
    await $('[aria-label="Model search"]').setValue('gpt-5.5-mini');
    await browser.waitUntil(async () =>
      (await rows()).some((row) => row.selected && row.id === 'openai/gpt-5.5-mini'),
    );
    await $('.palette-actions').$('button=Apply').click();
    await $('.palette').waitForExist({ reverse: true });
    await browser.waitUntil(
      async () => !(await chip.getAttribute('class')).includes('unavailable'),
      { timeout: 15_000, timeoutMsg: 'the chip still read unavailable after choosing a model' },
    );
    const model = async () =>
      (await invoke('snapshot')).threads.find((each) => each.id === threadId)?.model;
    await browser.waitUntil(async () => (await model()) === 'openai/gpt-5.5-mini', {
      timeout: 15_000,
      timeoutMsg: 'the thread never took the model chosen for it',
    });
    assert.equal((await $$('.model-unavailable-notice')).length, 0);
  });
});
