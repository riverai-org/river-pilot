import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { settleAnimations } from './theme.mjs';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI__.core.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(response.error, undefined);
  return response.value;
}

const ids = [randomUUID(), randomUUID()];
const snapshot = () => invoke('snapshot');
const warp = async () => (await snapshot()).warps.find((warp) => warp.name === 'Night shift');
const statuses = async () => {
  const { threads } = await snapshot();
  return ids.map((id) => threads.find((thread) => thread.id === id).status);
};
const shot = async (name) => {
  await settleAnimations();
  await browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, `${name}.png`));
};

async function setBudget(tokens) {
  await browser.execute(() => {
    const header = document.querySelector('.warp-header');
    const box = header.getBoundingClientRect();
    header.dispatchEvent(
      new MouseEvent('contextmenu', {
        bubbles: true,
        clientX: box.left + 20,
        clientY: box.top + 10,
      }),
    );
  });
  await $('button=Edit warp…').click();
  await $('.warp-budget input').waitForDisplayed();
  await $('.warp-budget input').setValue(String(tokens));
  await shot(`warp-budget-dialog-${tokens}`);
  await $('.warp-dialog button[type="submit"]').click();
  await $('.warp-dialog').waitForExist({ reverse: true });
}

describe('Warp token budget', () => {
  it('stops every thread at the limit, says so once, and goes on when the user raises it', async () => {
    for (const [index, title] of ['Fix the flaky tests', 'Port the parser'].entries()) {
      await invoke('workflow', {
        threadId: ids[index],
        operation: 'create',
        input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
    }
    await invoke('act', {
      action: { action: 'create_warp', name: 'Night shift', threads: ids },
    });
    await $('.warp-header').waitForDisplayed();
    // The first run's setup hint covers the sidebar.
    if (await $('button=Not now').isExisting()) await $('button=Not now').click();
    await setBudget(10_000);
    assert.deepEqual((await warp()).budget, { limit: 10_000, used: 0 });

    for (const id of ids)
      await invoke('act', { action: { action: 'send', id, prompt: 'warp budget fixture' } });
    await $('.warp-budget-used[data-spent]').waitForDisplayed({ timeout: 20_000 });
    await browser.waitUntil(
      async () => (await statuses()).every((status) => status !== 'running'),
      {
        timeout: 10_000,
        timeoutMsg: 'a thread ran on past its warp budget',
      },
    );
    const { budget } = await warp();
    // Each thread may finish the one request it had under way.
    assert.ok(budget.used >= 10_000 && budget.used <= 10_000 + 2 * 1280, `used ${budget.used}`);
    await browser.waitUntil(
      async () =>
        browser.execute(() =>
          document.body.textContent.includes('Warp budget used up: Night shift'),
        ),
      { timeout: 10_000, timeoutMsg: 'no Needs you card names the warp' },
    );
    assert.deepEqual((await snapshot()).needsHuman, []);
    await shot('warp-budget-stopped');

    await setBudget(30_000);
    await browser.waitUntil(async () => (await warp()).budget.used >= 20_000, {
      timeout: 20_000,
      timeoutMsg: 'the threads did not go on after the raise',
    });
    await shot('warp-budget-raised');
    for (const id of ids) await invoke('act', { action: { action: 'stop', id } });
  });
});
