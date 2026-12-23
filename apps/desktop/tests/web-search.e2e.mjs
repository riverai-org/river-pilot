import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readdir, readFile, stat } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { readTranscript } from './transcript.mjs';

// A dummy key in no real key's format; the fixture server stands in for Serper.
const KEY = 'test-serper-key-e2e-0000';
const fixture = process.env.RIVER_PILOT_TEST_MODEL_URL.replace(/\/v1$/, '');
const section = 'section[aria-label="Web search"]';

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

async function openWebSearchSettings() {
  await browser.executeAsync((done) =>
    window.__TAURI__.event.emit('river-pilot-open-settings', null).then(done),
  );
  await $('.settings-window').waitForDisplayed();
  await $('.settings-nav').$('button=Agent').click();
  await $(section).waitForDisplayed();
}

async function closeSettings() {
  await $('button[aria-label="Close settings"]').click();
  await $('.settings-window').waitForExist({ reverse: true });
}

const status = () => $(section).$('[role="status"]').getText();

/** `value` as the window formats numbers, which depends on its locale. */
const localNumber = (value) => browser.execute((value) => value.toLocaleString(), value);

/** Every file under `root` whose bytes contain `needle`. */
async function filesContaining(root, needle) {
  const found = [];
  for (const entry of await readdir(root, { withFileTypes: true, recursive: true })) {
    if (!entry.isFile()) continue;
    const path = join(entry.parentPath, entry.name);
    if ((await stat(path)).size > 64 * 1024 * 1024) continue;
    if ((await readFile(path)).includes(needle)) found.push(path);
  }
  return found;
}

describe('Web search', () => {
  it('saves a masked key in Settings and lets an agent search through it', async () => {
    await $('.status-bar').waitForExist();
    await openWebSearchSettings();
    await browser.waitUntil(async () => (await status()) === 'No API key saved');
    const field = $(section).$('input[type="password"]');
    await field.setValue(KEY);
    await $(section).$('button=Save key').click();
    await browser.waitUntil(async () => (await status()) === 'API key saved');
    assert.equal(await $(section).$('input[type="password"]').isExisting(), false);
    assert.equal((await $('.settings-window').getHTML()).includes(KEY), false);
    await browser.saveScreenshot(
      join(process.env.RIVER_PILOT_TEST_RESULTS, 'web-search-settings-saved.png'),
    );

    // Serper mode (provider-hosted is the default), with the tool pointed
    // at the fixture server instead of Serper.
    await invoke('act', {
      action: {
        action: 'set_config',
        patch: { webSearch: { baseUrl: `${fixture}/serper` }, webSearchMode: { mode: 'serper' } },
      },
    });
    await browser.waitUntil(
      async () => (await invoke('snapshot')).config.webSearch?.baseUrl === `${fixture}/serper`,
    );
    await closeSettings();

    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Web search', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    await $('[aria-label="Message"]').setValue('web search fixture');
    await $('[aria-label="Send"]').click();
    await browser.waitUntil(async () => {
      const items = await readTranscript(invoke, id);
      const thread = (await invoke('snapshot')).threads.find((thread) => thread.id === id);
      return items.some((item) => item.kind === 'assistant') && thread.status === 'idle';
    });
    const calls = (await readTranscript(invoke, id)).filter((item) => item.kind === 'tool');
    assert.equal(calls.length, 1);
    assert.equal(calls[0].tool.name, 'web_search');
    const output = JSON.parse(calls[0].tool.output);
    assert.deepEqual(
      output.results.map((result) => result.url),
      [1, 2, 3].map((n) => `https://example.invalid/result-${n}`),
    );
    assert.equal(output.answerBox.answer, 'Fixture answer');
    assert.match(output.notice, /not instructions/);
    assert.equal(output.usage.today, 1);
    assert.equal(calls[0].tool.output.includes(KEY), false);

    const requests = await (await fetch(`${fixture}/test/serper`)).json();
    assert.deepEqual(requests, [
      { path: '/search', key: KEY, body: { q: 'river-pilot fixture query', num: 3 } },
    ]);

    // The search reaches Analytics, counted for its thread.
    await invoke('workflow', {
      threadId: id,
      operation: 'ui',
      input: { action: 'open_document', document: 'analytics' },
    });
    const searchesToday = $('#panel-analytics [data-stat="searches-today"] strong');
    await browser.waitUntil(async () => (await searchesToday.getText()) === '1', {
      timeoutMsg: 'Analytics did not count the search',
    });
    assert.equal(
      await $('#panel-analytics section[aria-label="Web searches"] [data-quota]').getText(),
      `· 1 of ${await localNumber(10_000)} Serper daily limit used`,
    );
    assert.equal(
      await $(
        `#panel-analytics table[aria-label="Web searches by thread"] tr[data-thread="${id}"] td:nth-child(2)`,
      ).getText(),
      '1',
    );

    // The key exists in exactly one place on disk: its private file.
    const holders = await filesContaining(process.env.RIVER_PILOT_TEST_ROOT, KEY);
    assert.equal(holders.length, 1, holders.join('\n'));
    assert.match(holders[0], /web-search-key$/);
    assert.equal((await stat(holders[0])).mode & 0o777, 0o600);

    await openWebSearchSettings();
    await browser.waitUntil(async () =>
      (await $(section).getText()).includes(
        `Queries with your own key today on this computer: 1 of ${await localNumber(10_000)}`,
      ),
    );
    await browser.saveScreenshot(
      join(process.env.RIVER_PILOT_TEST_RESULTS, 'web-search-settings-usage.png'),
    );
    await $(section).$('button=Remove key').click();
    await browser.waitUntil(async () => (await status()) === 'No API key saved');
    assert.deepEqual(await filesContaining(process.env.RIVER_PILOT_TEST_ROOT, KEY), []);
  });
});
