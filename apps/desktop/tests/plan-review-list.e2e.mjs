import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { seedThreadOnReload } from './navigation-fixture.mjs';
import { setTheme } from './theme.mjs';
import { openView } from './workspace-views.mjs';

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

const workflow = (threadId, operation, input = {}) =>
  invoke('workflow', { threadId, operation, input });

async function thread(title, host) {
  const id = randomUUID();
  await workflow(id, 'create', {
    title,
    model: 'gpt-5.5',
    ...(host ? { host } : { cwd: process.env.RIVER_PILOT_TEST_WORKSPACE }),
  });
  return id;
}

const hosts = () => invoke('backend', { method: 'hosts', params: {} });

const send = (id, prompt) =>
  invoke('act', {
    action: { action: 'send', id, prompt, skills: [], attachments: [], delivery: 'queue' },
  });

const setPaneWidth = (width) =>
  browser.execute((width) => {
    const handle = document.querySelector('[aria-label="Resize document pane"]');
    const pane = document.querySelector('.document-pane');
    const start = handle.getBoundingClientRect().left;
    const end = start + pane.getBoundingClientRect().width - width;
    handle.setPointerCapture = () => {};
    handle.hasPointerCapture = () => false;
    handle.releasePointerCapture = () => {};
    const event = (type, clientX) =>
      new PointerEvent(type, { pointerId: 1, isPrimary: true, button: 0, clientX, bubbles: true });
    handle.dispatchEvent(event('pointerdown', start));
    window.dispatchEvent(event('pointermove', end));
    window.dispatchEvent(event('pointerup', end));
    return Math.round(pane.getBoundingClientRect().width);
  }, width);

describe('Plans list in a thread acting for the user', () => {
  it('lists every thread’s plans with their stage and review controls', async () => {
    await browser.waitUntil(async () => (await hosts()).hosts[0]?.synced === true, {
      timeout: 30_000,
      timeoutMsg: 'the hub never synced the peer',
    });
    const peerName = (await hosts()).hosts[0].name;
    const chief = await thread('Chief of Staff');
    await invoke('act', { action: { action: 'set_delegate', id: chief, delegate: true } });
    const owners = [
      ['Poller batching', 'Batch PR reads into one query per tick'],
      ['Vitest workers', 'Run vitest on four workers', 'peer'],
      ['Agent worktrees', 'Return agent worktree errors to the agent'],
    ];
    const plans = [];
    for (const [title, overview, host] of owners) {
      const owner = await thread(title, host);
      plans.push(
        await workflow(owner, 'create_plan', { name: title, overview, plan: `# ${title}` }),
      );
    }
    await send(plans[0].threadId, 'question fixture');
    await workflow(plans[2].threadId, 'update_plan', {
      id: plans[2].id,
      revision: plans[2].revision,
      state: 'completed',
    });
    await browser.execute(() => window.localStorage.setItem('river-pilot-pane-right', 'shown'));
    await seedThreadOnReload(chief);
    await browser.refresh();
    await browser.setWindowSize(1440, 900);
    await openView('Plans');
    const list = $('.workspace-panel:not([hidden]) [aria-label="Plans list"]');
    await list.waitForDisplayed();
    await browser.waitUntil(async () => (await list.getText()).includes('Agent worktrees'), {
      timeoutMsg: 'The Plans list did not show every thread',
    });
    await browser.waitUntil(async () => (await list.getText()).includes('1 open question'), {
      timeout: 20_000,
      timeoutMsg: "the owner's open question never showed on its plan",
    });
    assert.ok(
      (
        await list.$(`[aria-label="${plans[1].title}"] .plan-file-title`).getAttribute('title')
      ).includes(`on ${peerName}`),
      'the peer-owned plan names the machine it is on',
    );
    const actions = (plan) => $(`button[aria-label="Actions for ${plan.title}"]`).click();
    for (const plan of plans.slice(0, 2)) {
      await actions(plan);
      await $('.action-menu').$('button=Comment…').waitForDisplayed();
      await browser.keys('Escape');
    }
    await actions(plans[2]);
    assert.equal(
      await $('.action-menu').$('button=Comment…').isExisting(),
      false,
      'a completed plan offers no revision request',
    );
    await browser.keys('Escape');
    await setPaneWidth(760);
    await actions(plans[0]);
    await $('.action-menu').$('button=Comment…').click();
    await $('.plan-comment textarea').setValue('Cap each batch at six PRs.');
    for (const theme of ['light', 'dark']) {
      await setTheme(theme);
      await browser.saveScreenshot(
        join(process.env.RIVER_PILOT_TEST_RESULTS, `plan-review-list-${theme}.png`),
      );
    }
    await $('.plan-comment').$('button=Cancel').click();
    const search = $('input[aria-label="Search plans"]');
    await search.setValue('VITEST');
    await browser.waitUntil(async () => !(await list.getText()).includes('Poller batching'), {
      timeoutMsg: 'searching did not hide the plans that do not match',
    });
    assert.ok((await list.getText()).includes(plans[1].title), 'the peer-owned plan matches');
    for (const theme of ['light', 'dark']) {
      await setTheme(theme);
      await browser.saveScreenshot(
        join(process.env.RIVER_PILOT_TEST_RESULTS, `plan-search-match-${theme}.png`),
      );
    }
    await search.setValue('quartz zebra');
    await browser.waitUntil(async () => (await list.getText()).includes('No plans match'));
    for (const theme of ['light', 'dark']) {
      await setTheme(theme);
      await browser.saveScreenshot(
        join(process.env.RIVER_PILOT_TEST_RESULTS, `plan-search-miss-${theme}.png`),
      );
    }
    await search.click();
    await browser.keys('Escape');
    await browser.waitUntil(async () => (await list.getText()).includes('Agent worktrees'), {
      timeoutMsg: 'Escape did not clear the search',
    });
  });
});
