import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { startDecisionFixture } from './needs-decision-fixture.mjs';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI_INTERNALS__.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  if (response.error) throw new Error(response.error);
  return response.value;
}

const decision = (owner, index) => ({
  kind: 'decision',
  title: `Decision ${index}`,
  question: `Question ${index}: which rollout should the stack use? ${'Long context. '.repeat(12)}`,
  blocked_on: `Rollout ${index} needs a choice.`,
  options: ['Canary first', 'Full rollout', 'Hold until Monday', 'Roll back'],
  url: `thread:${owner}`,
});

const ROW = '.conversation .decision-dock [data-decision]';

function layout() {
  return browser.execute(() => {
    const box = (selector) => {
      const element = document.querySelector(selector);
      if (!element) return null;
      const { top, bottom, height } = element.getBoundingClientRect();
      return { top, bottom, height };
    };
    return {
      viewport: window.innerHeight,
      dock: box('.conversation .decision-dock'),
      stack: box('.conversation .question-panel'),
      composer: box('.conversation .composer'),
      statusBar: box('.status-bar'),
    };
  });
}

/** The row of decision `index` (1-based) in the dock, by its question. */
async function row(index) {
  const rows = await $$(ROW);
  for (const each of rows) if ((await each.getText()).includes(`Question ${index}:`)) return each;
  throw new Error(`No dock row asks question ${index}`);
}

async function open(index) {
  const target = await row(index);
  if ((await target.getAttribute('data-open')) === null) await target.$('.dock-question').click();
  await target.$('.question-card form').waitForDisplayed();
  return target;
}

describe('Pending decisions', () => {
  it('keeps several pending decisions in the dock with the composer on screen, and keeps what was typed', async () => {
    await $('.status-bar').waitForExist();
    await browser.setWindowSize(1000, 600);
    const owner = randomUUID();
    await invoke('workflow', {
      threadId: owner,
      operation: 'create',
      input: { title: 'Question stack', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`.thread-row[data-thread="${owner}"] .thread-select`).click();
    const finish = await startDecisionFixture(
      invoke,
      owner,
      [1, 2, 3].map((index) => decision(owner, index)),
    );
    try {
      const heading = $('.conversation .decision-dock .dock-heading');
      await heading.waitForDisplayed();
      if ((await heading.getAttribute('aria-expanded')) === 'false') await heading.click();
      await browser.waitUntil(async () => (await $$(ROW)).length === 3);
      await browser.saveScreenshot(`${process.env.RIVER_PILOT_TEST_RESULTS}/decision-cards.png`);
      const before = await layout();
      const detail = JSON.stringify(before);
      assert.ok(before.composer.bottom <= before.viewport, `Composer off screen: ${detail}`);
      assert.ok(before.statusBar.bottom <= before.viewport, `Status bar off screen: ${detail}`);
      assert.equal(before.stack, null, detail);
      assert.equal((await $$('.conversation .messages .message.question')).length, 0);

      // Opening a decision from Needs you opens its row in the dock.
      await invoke('workflow', {
        threadId: owner,
        operation: 'ui',
        input: { action: 'open_document', document: 'status' },
      });
      await $('#panel-needs:not([hidden])').waitForDisplayed();
      const third = (await invoke('snapshot')).needsHuman.find(
        (need) => need.threadId === owner && need.title === 'Decision 3',
      );
      const link = $(
        `#panel-needs [data-need-id="${third.id}"] .need-declaration .status-link-thread`,
      );
      await link.scrollIntoView();
      await link.click();
      await browser
        .waitUntil(async () => (await (await row(3)).getAttribute('data-open')) !== null)
        .catch(() => {
          throw new Error('The revealed third decision did not open in the dock');
        });

      const second = await open(2);
      await second.$('textarea').setValue('Typed in the second question');
      const draft = `river-pilot:question:${owner}:${await second.getAttribute('data-decision')}`;
      await browser.waitUntil(
        () =>
          browser.execute(
            (key) =>
              window.localStorage.getItem(key)?.includes('Typed in the second question') ?? false,
            draft,
          ),
        { timeoutMsg: `The second decision's draft was never saved under ${draft}` },
      );
      const first = await open(1);
      await first.$('.question-option').click();
      const opened = await layout();
      assert.ok(opened.composer.bottom <= opened.viewport, JSON.stringify(opened));
      await first.$('button[type="submit"]').click();
      await browser.waitUntil(async () => (await $$(ROW)).length === 2);
      await $('.conversation .messages .answer-chip').waitForExist();
      assert.equal(await (await open(2)).$('textarea').getValue(), 'Typed in the second question');
      const remaining = await layout();
      assert.ok(remaining.composer.bottom <= remaining.viewport, JSON.stringify(remaining));
    } finally {
      await finish();
    }
  });
});
