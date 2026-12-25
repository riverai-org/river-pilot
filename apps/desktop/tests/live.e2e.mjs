import assert from 'node:assert/strict';
import { readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';

const workspace = process.env.RIVER_PILOT_TEST_WORKSPACE;
const sentinel = join(workspace, 'sentinel.txt');
const message = () => $('[aria-label="Message"]');
const turnTimeout = 180_000;

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI__.core.invoke(command, args).then(
        (result) => done({ result }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  if (response.error) throw new Error(response.error);
  return response.result;
}

async function contextMenu(selector) {
  await $(selector).waitForExist();
  await browser.execute((selector) => {
    document
      .querySelector(selector)
      .dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 20, clientY: 20 }));
  }, selector);
}

async function choose(label, value) {
  await browser.execute(
    (label, value) => {
      const element = document.querySelector(`[aria-label="${label}"]`);
      element.value = value;
      element.dispatchEvent(new Event('change', { bubbles: true }));
    },
    label,
    value,
  );
  await browser.waitUntil(async () => (await $(`[aria-label="${label}"]`).getValue()) === value);
}

async function thread(title) {
  return (await invoke('snapshot')).threads.find((t) => t.title === title);
}

async function turn(title, text) {
  await message().setValue(text);
  const before = (await $$('.message.assistant')).length;
  await $('button[aria-label="Send"]').click();
  await browser.waitUntil(
    async () => {
      const current = await thread(title);
      if (current.status === 'waiting') {
        const allow = await $('button=Allow once');
        if (await allow.isExisting()) await allow.click();
      }
      if (['failed', 'disconnected', 'killed'].includes(current.status))
        throw new Error(`${title}: turn ${current.status}`);
      return current.status === 'idle' && (await $$('.message.assistant')).length > before;
    },
    { timeout: turnTimeout, timeoutMsg: `${title}: turn did not finish` },
  );
  const replies = await $$('.message.assistant');
  return replies[replies.length - 1].getText();
}

const models = (process.env.RIVER_PILOT_LIVE_MODELS ?? 'gpt-5.5,claude-sonnet-5').split(',');

describe('River Pilot live smoke', () => {
  for (const model of models) {
    it(`${model}: reads, saves a plan without editing, and implements on request`, async function () {
      this.timeout(4 * turnTimeout);
      await writeFile(sentinel, 'river-pilot-sentinel-42');
      const title = `Live ${model}`;
      await $('button.new-thread').waitForDisplayed();
      await contextMenu('button.new-thread');
      await $('[aria-label="Thread name"]').setValue(title);
      await $('[aria-label="Project"]').setValue(workspace);
      await $('[aria-label="Workspace"]').waitForExist();
      await browser.waitUntil(async () =>
        (await $('[aria-label="Workspace"]').getText()).includes('primary'),
      );
      await choose('Workspace', workspace);
      await $('button=Create thread').click();
      await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === title);
      await $('button[aria-label="Model"]').click();
      await $('button[aria-label="All models"]').click();
      await $('[aria-label="Model search"]').waitForDisplayed();
      await browser.waitUntil(async () => (await $$('.palette [role="option"]')).length > 0, {
        timeoutMsg: 'model list did not load from the live endpoints',
      });
      await $('[aria-label="Model search"]').setValue(model);
      await browser.waitUntil(
        async () =>
          (await $('.palette [role="option"].active strong').getAttribute('title')) === model,
        { timeoutMsg: `${model} is not the top palette match` },
      );
      await browser.keys('Enter');
      await browser.waitUntil(async () => (await thread(title)).model === model);
      const first = await turn(
        title,
        'Read ./sentinel.txt in the working directory and reply with its exact contents. Do not search elsewhere and do not modify any file.',
      );
      assert.match(first, /river-pilot-sentinel-42/);
      const second = await turn(
        title,
        'Plan changing sentinel.txt to say revised. Use the River Pilot create_plan tool to save a short Markdown plan outside the repository. Do not implement it.',
      );
      assert.ok(second.trim(), `${model}: missing plan response`);
      const planned = await thread(title);
      const details = await invoke('workflow', {
        threadId: planned.id,
        operation: 'details',
        input: { view: 'full' },
      });
      assert.ok(details.artifacts.length >= 1, `${model}: native Record tool was not invoked`);
      assert.equal(await readFile(sentinel, 'utf8'), 'river-pilot-sentinel-42');
      await turn(
        title,
        'Implement the plan now. Change sentinel.txt to exactly river-pilot-edited-42. This file edit is authorized.',
      );
      assert.equal((await readFile(sentinel, 'utf8')).trim(), 'river-pilot-edited-42');
      const after = await invoke('workflow', {
        threadId: planned.id,
        operation: 'details',
        input: { view: 'full' },
      });
      assert.ok(
        after.stats.edits >= 1 || after.stats.commands >= 1,
        `${model}: no edit or command recorded`,
      );
      assert.ok(after.stats.usage?.window > 0, `${model}: no usage recorded`);
      await browser.saveScreenshot(`test-results/live-${model}.png`);
    });
  }
});
