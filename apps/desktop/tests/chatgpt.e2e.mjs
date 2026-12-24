import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { seedThreadOnReload } from './navigation-fixture.mjs';
import { readTranscript } from './transcript.mjs';

// The desktop driver emits click without pointerdown. Exercise the same input
// modality change as a physical click, including after typing in search.
async function pointerOpen(trigger) {
  await browser.execute((element) => {
    element.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerType: 'mouse' }));
  }, trigger);
  await trigger.click();
  await $('dialog.provider-sheet[open]').waitForDisplayed();
  assert.equal(
    await browser.execute(
      () =>
        window.getComputedStyle(document.querySelector('dialog.provider-sheet[open]')).outlineStyle,
    ),
    'none',
  );
  assert.equal(
    await browser.execute(
      () => document.activeElement === document.querySelector('dialog.provider-sheet[open]'),
    ),
    true,
  );
}

async function invoke(command, args = {}) {
  const result = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI__.core.invoke(command, args).then(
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

async function emitAccount() {
  await browser.executeAsync((done) => {
    window.__TAURI__.event.emit('river-pilot-chatgpt', null).then(() => done());
  });
}

const account = 'section[aria-label="ChatGPT account"]';

describe('ChatGPT account controls', () => {
  it('lets an agent manage sign-in through native tools without exposing credentials', async () => {
    await $('.status-bar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Agent account setup', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    await $('[aria-label="Message"]').setValue('chatgpt agent setup fixture');
    await $('[aria-label="Send"]').click();
    await browser.waitUntil(async () => {
      const snapshot = await invoke('snapshot');
      const items = await readTranscript(invoke, id);
      return (
        items.some((item) => item.kind === 'assistant') &&
        snapshot.threads.find((thread) => thread.id === id).status === 'idle'
      );
    });
    const calls = (await readTranscript(invoke, id)).filter((item) => item.kind === 'tool');
    assert.equal(calls.length, 5);
    for (const call of calls) {
      assert.equal(call.tool.name, 'chatgpt');
      if (call.tool.arguments.action === 'sign_in') {
        assert.match(call.tool.output, /background mode/);
      } else {
        const status = JSON.parse(call.tool.output);
        assert.equal(status.signedIn, false);
        assert.equal(status.pending, false);
        assert.deepEqual(Object.keys(status).sort(), [
          'awaitingCode',
          'codeSignIn',
          'email',
          'error',
          'pending',
          'plan',
          'ready',
          'requiresReauth',
          'signedIn',
        ]);
      }
    }
  });
  it('shows pending work immediately, completes account changes, and preserves custom API routing', async () => {
    await $('.status-bar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Account controls', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await seedThreadOnReload(id);
    await browser.refresh();
    const route = $('button[aria-label="Model backend"]');
    await route.waitForDisplayed();
    // A route not yet known opens Settings at once; a known one opens its popover.
    await browser.waitUntil(async () => /API → /.test((await route.getAttribute('title')) ?? ''), {
      timeoutMsg: 'the model route never resolved',
    });
    await route.click();
    // The route's popover offers the providers.
    await $('.backend-menu').$('button=Manage providers…').click();
    // Settings opens on Models, whose providers are rows that open to show
    // their settings: ChatGPT's holds its account.
    const chatgpt = $('[data-provider="chatgpt"] .provider-summary');
    await chatgpt.waitForDisplayed();
    if ((await chatgpt.getAttribute('aria-expanded')) !== 'true') await chatgpt.click();
    await $(account).waitForDisplayed();
    await $(account).$('button=Sign in with ChatGPT').waitForEnabled();
    const usage = '[data-provider="chatgpt"] a[href="https://chatgpt.com/settings/usage"]';
    assert.equal(await $(usage).isExisting(), false);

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
        release: null,
      };
      window.__oauthTest = fixture;
      window.fetch = (input, options) => {
        if (input === url('chatgpt_status')) return Promise.resolve(response(fixture.status));
        if (input === url('backend') && JSON.parse(options.body).method === 'provider_limits') {
          return Promise.resolve(
            response({ accounts: ['chatgpt'], limits: fixture.usage ? [fixture.usage] : [] }),
          );
        }
        if (input === url('backend') && JSON.parse(options.body).method === 'chatgpt_resets') {
          return Promise.resolve(
            response(
              fixture.used ? [] : [{ choice: 'fixture', expiresAtMs: Date.now() + 86400000 }],
            ),
          );
        }
        if (input === url('backend') && JSON.parse(options.body).method === 'chatgpt_use_reset') {
          fixture.used = JSON.parse(options.body).params.choice;
          return Promise.resolve(response({ code: 'reset', windows_reset: 1 }));
        }
        if (input === url('chatgpt_begin') || input === url('chatgpt_sign_out')) {
          return new Promise((resolve) => {
            fixture.release = () => resolve(response(null));
          });
        }
        if (input === url('chatgpt_cancel')) {
          fixture.status.pending = false;
          return Promise.resolve(response(null));
        }
        return original(input, options);
      };
    });
    try {
      await $(account).$('button=Sign in with ChatGPT').click();
      await browser.waitUntil(async () =>
        (await $(account).$('[role="status"]').getText()).includes('Opening'),
      );
      assert.equal(await $(account).$('button=Sign in with ChatGPT').isEnabled(), false);
      await browser.execute(() => {
        window.__oauthTest.status.pending = true;
        window.__oauthTest.release();
      });
      await $(account).$('button=Cancel sign-in').waitForEnabled();
      await $(account).$('button=Cancel sign-in').click();
      await $(account).$('button=Sign in with ChatGPT').waitForEnabled();

      await browser.execute(() => {
        window.__oauthTest.status = {
          signedIn: true,
          ready: true,
          requiresReauth: false,
          email: 'engineer@example.invalid',
          plan: 'pro',
          pending: false,
          error: null,
        };
      });
      await emitAccount();
      const editor = $('[data-provider="chatgpt"]');
      await $(account).$('button=Sign out').waitForEnabled();
      assert.match(await $(account).$('[role="status"]').getText(), /engineer@example.invalid/);
      await $(usage).waitForDisplayed();
      assert.match(await $('.usage-missing').getText(), /No usage reading yet/);
      assert.equal(await $('.usage-limits-chip').isExisting(), false);
      // History is searchable inside the provider without a second usage panel.
      const search = await $('[aria-label="Search settings"]');
      await search.setValue('Credits history');
      await $('[data-provider="chatgpt"]').$('.usage-history[open]').waitForDisplayed();
      await $('[data-provider="chatgpt"]').$('p*=Credits history').waitForDisplayed();
      await search.clearValue();
      await $(account).waitForDisplayed();
      await browser.execute(() => {
        window.__oauthTest.usage = {
          name: 'ChatGPT',
          account: 'chatgpt',
          signIn: 3,
          checkedAt: new Date().toISOString(),
          credits: { balance: '19.50', hasCredits: true, unlimited: false },
          windows: [
            {
              id: 'primary',
              label: '2h',
              remainingPercent: 64,
              usedPercent: 36,
              resetsAt: new Date(Date.now() + 7200000).toISOString(),
            },
          ],
        };
      });
      await emitAccount();
      const card = $('[data-provider="chatgpt"] .provider-limits-inline');
      await card.waitForDisplayed();
      assert.match(await editor.$('.usage-credit-value').getText(), /19[.,]5/);
      await editor.$('.usage-credit-value time').waitForDisplayed();
      assert.equal(await card.getText(), '2h 64%');
      assert.match(await card.getAttribute('title'), /64% left.*resets/);
      assert.equal((await editor.$$('[role="progressbar"]')).length, 0);
      await pointerOpen(await $('.provider-help-link'));
      await $('dialog.provider-sheet[open] .provider-topic').waitForDisplayed();
      await browser.keys(['Escape']);
      await $('dialog.provider-sheet').waitForExist({ reverse: true });
      await pointerOpen(await editor.$('button=Limit reset'));
      await $('button=Use reset…').waitForDisplayed();
      await $('button=Use reset…').click();
      await $('dialog.provider-sheet').$('button=Cancel').click();
      assert.equal(await browser.execute(() => !!window.__oauthTest.used), false);
      await $('button=Use reset…').click();
      await $('button=Use 1 reset').click();
      await $('p*=No limit resets available').waitForDisplayed();
      assert.equal(await browser.execute(() => window.__oauthTest.used), 'fixture');
      await $('dialog.provider-sheet [aria-label="Close"]').click();
      await editor.$('summary=Provider settings').click();
      assert.equal(
        await editor.$('[aria-label="chatgpt base URL"]').getValue(),
        process.env.RIVER_PILOT_TEST_MODEL_URL,
      );
      assert.equal(await $('.usage-limits-chip').isExisting(), false);
      // The route still says where requests go, in its tooltip.
      assert.match(await route.getAttribute('title'), /API → 127\.0\.0\.1:/);
      assert.doesNotMatch(await route.getText(), /ChatGPT seat/);

      await browser.execute(() => {
        window.__oauthTest.status.error = 'Could not remove the saved session.';
        window.__oauthTest.status.ready = false;
      });
      await emitAccount();
      await $(account).$('[role="alert"]').waitForDisplayed();
      assert.equal(await card.isExisting(), false);
      assert.equal(await $(account).$('button=Sign in again').isExisting(), false);
      assert.equal(await $(account).$('button=Sign out').isEnabled(), true);

      await browser.execute(() => {
        window.__oauthTest.status.error = 'Sign in again.';
        window.__oauthTest.status.requiresReauth = true;
      });
      await emitAccount();
      await $(account).$('button=Sign in again').waitForEnabled();
      assert.equal(await $(usage).isExisting(), false);
      await $(account).$('button=Sign out').click();
      await browser.waitUntil(async () =>
        (await $(account).$('[role="status"]').getText()).includes('Signing out'),
      );
      await browser.execute(() => {
        window.__oauthTest.status = {
          signedIn: false,
          ready: false,
          requiresReauth: false,
          email: null,
          plan: null,
          pending: false,
          error: null,
        };
        window.__oauthTest.release();
      });
      await $(account).$('button=Sign in with ChatGPT').waitForEnabled();
      assert.equal(await $(usage).isExisting(), false);
    } finally {
      await browser.execute(() => {
        window.fetch = window.__oauthTest.original;
        delete window.__oauthTest;
      });
      await emitAccount();
    }
    await $(account).$('button=Sign in with ChatGPT').click();
    await $(account).$('[role="alert"]').waitForDisplayed();
    assert.equal(await $(account).$('pre').isDisplayed(), false);
    await $(account).$('summary').click();
    await browser.waitUntil(async () =>
      (await $(account).$('pre').getText()).includes('background mode'),
    );
    const status = await invoke('chatgpt_status');
    assert.equal(status.pending, false);
    assert.equal(status.signedIn, false);
    assert.deepEqual(Object.keys(status).sort(), [
      'awaitingCode',
      'codeSignIn',
      'email',
      'error',
      'pending',
      'plan',
      'ready',
      'requiresReauth',
      'signedIn',
    ]);
  });
});
