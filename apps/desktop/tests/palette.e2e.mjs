import assert from 'node:assert/strict';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { browser, $, $$ } from '@wdio/globals';
import { before, describe, it } from 'mocha';

async function snapshot() {
  const response = await browser.executeAsync((done) => {
    window.__TAURI__.core.invoke('snapshot').then(
      (result) => done({ result }),
      (error) => done({ error: String(error) }),
    );
  });
  if (response.error) throw new Error(response.error);
  return response.result;
}

async function openFullPicker() {
  await $('button[aria-label="All models"]').click();
}
const search = () => $('[aria-label="Model search"]');
const threadSettings = (thread) => ({
  model: thread.model,
  effort: thread.effort,
  contextWindow: thread.contextWindow,
});

/**
 * Waits until the composer shows the thread's model as its host has it (the Model
 * button's title leads with the model's id). The message box takes typing before
 * the host has made the thread or answered a choice, and an open palette keeps
 * the model it opened with, so a case that counts or picks around the thread's
 * model opens the palette only then.
 */
async function composerShowsHostModel() {
  let model;
  await browser.waitUntil(async () => {
    model = (await snapshot()).threads[0]?.model;
    return !!model;
  });
  await browser.waitUntil(async () =>
    (await $('[aria-label="Model"]').getAttribute('title')).startsWith(`${model} `),
  );
}

describe('Model selection confirmation', () => {
  before(async () => {
    await $('.status-bar').waitForExist();
    await browser.keys(['Meta', 'n']);
    // The window with no thread open has a message box too, so wait for the thread itself.
    await $('.composer:not(.new-thread-bar) [aria-label="Message"]').waitForDisplayed();
    await composerShowsHostModel();
  });

  it('caches choices across openings while a slow first load gives immediate feedback', async () => {
    await browser.execute(() => {
      const fetch = window.fetch;
      const backendUrl = window.__TAURI_INTERNALS__.convertFileSrc('backend', 'ipc');
      window.modelRequests = 0;
      window.restoreModelFetch = () => {
        window.fetch = fetch;
      };
      const gate = new Promise((resolve) => {
        window.releaseModels = resolve;
      });
      window.fetch = async (url, options) => {
        if (url === backendUrl && JSON.parse(options.body).method === 'models') {
          window.modelRequests += 1;
          await gate;
        }
        return fetch(url, options);
      };
    });
    try {
      await $('[aria-label="Model"]').click();
      await openFullPicker();
      await search().waitForDisplayed();
      await browser.waitUntil(async () =>
        (await $('.palette [role="status"]').getText()).includes('Loading models'),
      );
      await browser.keys('Escape');
      await $('.palette').waitForExist({ reverse: true });
      await $('[aria-label="Model"]').click();
      await openFullPicker();
      await search().waitForDisplayed();
      assert.equal(await browser.execute(() => window.modelRequests), 1);
      await browser.execute(() => window.releaseModels());
      await browser.waitUntil(async () => (await $$('.palette [role="option"]')).length >= 2);
      const choices = (await $$('.palette [role="option"]')).length;
      for (let index = 0; index < 3; index++) {
        await browser.keys('Escape');
        await $('.palette').waitForExist({ reverse: true });
        await $('[aria-label="Model"]').click();
        await openFullPicker();
        await search().waitForDisplayed();
        assert.equal((await $$('.palette [role="option"]')).length, choices);
        assert.equal(await browser.execute(() => window.modelRequests), 1);
      }
      await browser.keys('Escape');
      await $('.palette').waitForExist({ reverse: true });
    } finally {
      await browser.execute(() => {
        window.releaseModels();
        window.restoreModelFetch();
        delete window.restoreModelFetch;
        delete window.releaseModels;
        delete window.modelRequests;
      });
    }
  });

  it('switches effort and models directly from the composer', async () => {
    await composerShowsHostModel();
    const initial = threadSettings((await snapshot()).threads[0]);
    const original = initial.model;
    await $('[aria-label="Model"]').click();
    await $('.quick-summary').waitForDisplayed();
    const placement = await browser.execute(() => {
      const composer = document
        .querySelector('.composer .model-button')
        .closest('.composer')
        .getBoundingClientRect();
      const menu = document.querySelector('.quick-model').getBoundingClientRect();
      return { offset: menu.left - composer.left, gap: composer.top - menu.bottom };
    });
    assert.ok(Math.abs(placement.offset) < 1, JSON.stringify(placement));
    assert.ok(Math.abs(placement.gap - 8) < 1, JSON.stringify(placement));
    // The list stays open after each choice, so an effort can follow a model: it closes on Escape.
    const thread = async () => threadSettings((await snapshot()).threads[0]);
    await $('.quick-summary button[aria-checked="false"]').click();
    await browser.waitUntil(async () => (await thread()).effort !== initial.effort);
    const changed = await thread();
    assert.deepEqual(changed, { ...initial, effort: changed.effort });
    await $('.quick-model').waitForDisplayed();
    await search().setValue('mini');
    await $('.quick-summary').$(`button=${initial.effort}`).click();
    await browser.waitUntil(async () => (await thread()).effort === initial.effort);
    assert.deepEqual(await thread(), initial);
    await search().setValue('mini');
    const row = $('.quick-model [role="option"]');
    await row.click();
    await browser.waitUntil(async () => (await thread()).model === 'openai/gpt-5.5-mini');
    await $('.quick-model').waitForDisplayed();
    await search().setValue(original);
    const previous = $('.quick-model [role="option"].active');
    await previous.click();
    await browser.waitUntil(async () => (await thread()).model === original);
    await browser.keys('Escape');
    await $('.palette').waitForExist({ reverse: true });
  });

  it('keeps settings stable while browsing and commits only through Apply', async () => {
    await composerShowsHostModel();
    const initial = (await snapshot()).threads[0];
    await $('[aria-label="Model"]').click();
    await openFullPicker();
    await search().waitForDisplayed();
    await browser.waitUntil(async () => (await $$('.palette [role="option"]')).length >= 2);
    await $('[aria-label="Reasoning effort"]').$('button=low').click();
    await $('[aria-label="Context window"]').$('button*=400K').click();
    await search().setValue('mini');
    // A search result shows the id its provider serves, beside its provider's name.
    const row = $('.palette').$('strong=GPT-5.5 Mini');
    await row.click();
    assert.equal(await $('.palette').isDisplayed(), true);
    assert.equal(
      await $('[aria-label="Reasoning effort"]').$('button=low').getAttribute('aria-checked'),
      'true',
    );
    assert.equal(
      await $('[aria-label="Context window"]').$('button*=Default ·').getAttribute('aria-checked'),
      'true',
    );
    assert.deepEqual(threadSettings((await snapshot()).threads[0]), threadSettings(initial));
    await $('.palette-actions').$('button=Apply').click();
    await $('.palette').waitForExist({ reverse: true });
    assert.deepEqual(threadSettings((await snapshot()).threads[0]), {
      model: 'openai/gpt-5.5-mini',
      effort: 'low',
      contextWindow: null,
    });
    await browser.waitUntil(() => $('[aria-label="Message"]').isFocused());
  });

  for (const key of ['/', 'Escape']) {
    it(`reports a delayed Apply failure after global ${key} closes the picker`, async () => {
      const initial = threadSettings((await snapshot()).threads[0]);
      await $('[aria-label="Model"]').click();
      await openFullPicker();
      await search().waitForDisplayed();
      await browser.execute(() => {
        const fetch = window.fetch;
        const actionUrl = window.__TAURI_INTERNALS__.convertFileSrc('act', 'ipc');
        window.restoreModelInvoke = () => {
          window.fetch = fetch;
        };
        window.fetch = (url, options) => {
          if (url === actionUrl && JSON.parse(options.body).action?.action === 'set_model') {
            return new Promise((resolve) => {
              window.failModelApply = () =>
                resolve(
                  new window.Response(JSON.stringify('Model update connection lost'), {
                    headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'error' },
                  }),
                );
            });
          }
          return fetch(url, options);
        };
      });
      try {
        await $('.palette-actions').$('button=Apply').click();
        await $('.palette[aria-busy="true"]').waitForExist();
        await browser.execute((key) => {
          document.body.dispatchEvent(
            new window.KeyboardEvent('keydown', {
              key,
              code: key === '/' ? 'Slash' : 'Escape',
              metaKey: key === '/',
              bubbles: true,
            }),
          );
        }, key);
        await $('.palette').waitForExist({ reverse: true });
        const loggedBefore = await browser.execute(
          () => (window.__riverPilotDebugLog ?? []).length,
        );
        await browser.execute(() => window.failModelApply());
        await browser.waitUntil(async () =>
          browser.execute(
            (from) =>
              (window.__riverPilotDebugLog ?? [])
                .slice(from)
                .some((entry) =>
                  /Could not apply model selection.*Model update connection lost/s.test(entry),
                ),
            loggedBefore,
          ),
        );
        assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);
        assert.deepEqual(threadSettings((await snapshot()).threads[0]), initial);
      } finally {
        await browser.execute(() => {
          window.restoreModelInvoke();
          delete window.restoreModelInvoke;
          delete window.failModelApply;
        });
      }
    });
  }

  it('persists hover stars and cycles only favorites with Command-Shift-slash', async () => {
    const initial = threadSettings((await snapshot()).threads[0]);
    await browser.keys(['Meta', 'Shift', '?']);
    assert.deepEqual(threadSettings((await snapshot()).threads[0]), initial);
    await $('[aria-label="Model"]').click();
    await openFullPicker();
    await search().waitForDisplayed();
    const star = (id) => $(`[aria-label="Favorite ${id}"]`);
    const opacity = (id) =>
      browser.execute(
        (id) =>
          window.getComputedStyle(document.querySelector(`[aria-label="Favorite ${id}"]`)).opacity,
        id,
      );
    assert.equal(await opacity('openai/gpt-5.5'), '0');
    // The test WebView stays behind other windows. Exercise its actual hover rule
    // through an equivalent pseudo-state.
    await browser.execute(() => {
      for (const sheet of document.styleSheets) {
        for (const rule of [...sheet.cssRules]) {
          if (rule.selectorText?.includes('li:hover .model-favorite')) {
            sheet.insertRule(
              rule.cssText.replaceAll(':hover', '.test-hover'),
              sheet.cssRules.length,
            );
          }
        }
      }
      document
        .querySelector('[aria-label="Favorite openai/gpt-5.5"]')
        .closest('li')
        .classList.add('test-hover');
    });
    assert.equal(await opacity('openai/gpt-5.5'), '1');
    await star('openai/gpt-5.5').click();
    await browser.execute(() =>
      document.querySelector('.test-hover')?.classList.remove('test-hover'),
    );
    assert.equal(await opacity('openai/gpt-5.5'), '1');
    assert.deepEqual(threadSettings((await snapshot()).threads[0]), initial);
    await star('openai/gpt-5.5-mini').click();
    assert.equal(await $('.palette-group').getText(), 'Favorites');
    assert.deepEqual(
      await browser.execute(() =>
        [...document.querySelectorAll('.palette [role="option"] strong')]
          .slice(0, 2)
          .map((el) => el.textContent),
      ),
      // Each favorite shows the id its provider serves, beside the provider's name.
      ['GPT-5.5', 'GPT-5.5 Mini'],
    );
    await browser.keys('Escape');
    await $('.palette').waitForExist({ reverse: true });
    await browser.refresh();
    await $('.status-bar').waitForExist();
    await $('[aria-label="Model"]').click();
    await openFullPicker();
    await search().waitForDisplayed();
    assert.equal(await star('openai/gpt-5.5').getAttribute('aria-pressed'), 'true');
    assert.equal(await star('openai/gpt-5.5-mini').getAttribute('aria-pressed'), 'true');
    await browser.keys('Escape');
    await $('.palette').waitForExist({ reverse: true });
    for (const model of ['openai/gpt-5.5', 'openai/gpt-5.5-mini', 'openai/gpt-5.5']) {
      await browser.keys(['Meta', 'Shift', '?']);
      await browser.waitUntil(async () => (await snapshot()).threads[0].model === model);
    }
    // The driver sends the shifted "?"; macOS reports the same keystroke as "/".
    await browser.execute(() => {
      document.body.dispatchEvent(
        new window.KeyboardEvent('keydown', {
          key: '/',
          code: 'Slash',
          metaKey: true,
          shiftKey: true,
          bubbles: true,
        }),
      );
    });
    await browser.waitUntil(
      async () => (await snapshot()).threads[0].model === 'openai/gpt-5.5-mini',
    );
    await $('[aria-label="Model"]').click();
    await openFullPicker();
    await search().waitForDisplayed();
    await star('openai/gpt-5.5').click();
    await star('openai/gpt-5.5-mini').click();
    await browser.keys('Escape');
    await $('.palette').waitForExist({ reverse: true });
    await browser.keys(['Meta', 'Shift', '?']);
    assert.equal((await snapshot()).threads[0].model, 'openai/gpt-5.5-mini');
  });

  it('cancels edits from a focused settings control without changing the thread', async () => {
    const initial = threadSettings((await snapshot()).threads[0]);
    await $('[aria-label="Model"]').click();
    await openFullPicker();
    await search().waitForDisplayed();
    await search().setValue('gpt-5.5');
    await $('[aria-label="Reasoning effort"]').$('button=high').click();
    await browser.keys('Escape');
    await $('.palette').waitForExist({ reverse: true });
    assert.deepEqual(threadSettings((await snapshot()).threads[0]), initial);
  });

  it('opens the picker by shortcut and click mid-turn and applies the change to the next turn', async () => {
    const gate = new globalThis.URL(
      '/test/gates/trace-activity',
      process.env.RIVER_PILOT_TEST_MODEL_URL,
    );
    await $('[aria-label="Message"]').setValue('trace activity fixture');
    await $('[aria-label="Send"]').click();
    await browser.waitUntil(async () => (await (await fetch(gate)).json()).waiting);
    const initial = (await snapshot()).threads[0];
    try {
      assert.equal(initial.status, 'running');
      await browser.keys(['Meta', '/']);
      await search().waitForDisplayed();
      await browser.keys('Escape');
      await $('.palette').waitForExist({ reverse: true });
      await $('[aria-label="Model"]').click();
      await openFullPicker();
      await search().waitForDisplayed();
      assert.deepEqual(threadSettings((await snapshot()).threads[0]), threadSettings(initial));

      assert.equal(await $('.palette').$('strong=GPT-6 Astra').isExisting(), false);
      await $('.palette .older-models').click();
      await $('.palette').$('strong=GPT-6 Astra').click();
      await $('[aria-label="Reasoning effort"]').$('button=medium').click();
      await $('.palette-actions').$('button=Apply').click();
      await $('.palette').waitForExist({ reverse: true });
      const updated = (await snapshot()).threads[0];
      assert.equal(updated.status, 'running');
      assert.equal(updated.requestId, initial.requestId);
      assert.deepEqual(threadSettings(updated), {
        model: 'openai/gpt-6-astra',
        effort: 'medium',
        contextWindow: null,
      });
    } finally {
      assert.equal((await fetch(gate, { method: 'POST' })).status, 204);
    }
    const idle = async () =>
      (await snapshot()).threads.find((thread) => thread.id === initial.id)?.status === 'idle';
    await browser.waitUntil(idle);
    await $('[aria-label="Message"]').setValue('next turn');
    await $('[aria-label="Send"]').click();
    await browser.waitUntil(
      async () =>
        (await $$('.message.assistant [aria-label="Fork from this message"]')).length === 2,
    );

    // The assistant message can finish before the daemon records the provider call.
    await browser.waitUntil(idle);
    const db = new DatabaseSync(join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'), {
      readOnly: true,
    });
    try {
      const calls = db
        .prepare(
          `SELECT json_extract(body, '$.routing.model') AS model,
                  json_extract(body, '$.routing.effort') AS effort
           FROM events WHERE thread_id = ? AND json_extract(body, '$.kind') = 'call' ORDER BY seq`,
        )
        .all(initial.id);
      assert.deepEqual(
        calls.map(({ model, effort }) => [model, effort]),
        [
          [initial.model.split('/').at(-1), initial.effort],
          ['gpt-6-astra', 'medium'],
        ],
      );
    } finally {
      db.close();
    }
  });

  it('opens Add provider in Settings from the model picker', async () => {
    await $('[aria-label="Model"]').click();
    await openFullPicker();
    await search().waitForDisplayed();
    const addButton = $('.palette-search').$('button=Add provider');
    await addButton.waitForDisplayed();
    await addButton.click();
    await $('.palette').waitForExist({ reverse: true });
    await $('.settings-window').waitForDisplayed();
    const sheet = $('dialog.add-provider');
    await sheet.waitForDisplayed();
    await sheet.$('[aria-label="Search providers"]').waitForDisplayed();
    await sheet.$('[aria-label="Close"]').click();
    await sheet.waitForExist({ reverse: true });
    await $('.provider-list').waitForDisplayed();
    await $('[aria-label="Close settings"]').click();
    await $('.settings-window').waitForExist({ reverse: true });
  });
});
