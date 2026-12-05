import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { startDecisionFixture } from './needs-decision-fixture.mjs';
import { resizeWindow } from './pane-width.mjs';
import { readTranscript } from './transcript.mjs';
import { setTheme } from './theme.mjs';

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

const prompts = [
  [
    'Release channel',
    'Which release channel should receive this build?',
    ['Canary', 'Stable', 'Keep in staging'],
  ],
  [
    'Review scope',
    'Should the review cover the API changes as well?',
    ['Include the API', 'UI only'],
  ],
  [
    'Screenshot coverage',
    'Which window sizes should the screenshots cover?',
    ['Compact and wide', 'Current window only'],
  ],
  [
    'Migration timing',
    'When should the migration run?',
    ['Before rollout', 'During maintenance', 'After validation'],
  ],
  [
    'Validation depth',
    'How much validation should run before release?',
    ['Focused checks', 'Full suite'],
  ],
  [
    'Rollout order',
    'Which environment should receive the update first?',
    ['Staging', 'Internal preview', 'Production canary'],
  ],
];

const ROW = '.conversation .decision-dock [data-decision]';

/** Unfolds the dock so its rows show. */
async function unfold() {
  const heading = $('.conversation .decision-dock .dock-heading');
  await heading.waitForDisplayed();
  if ((await heading.getAttribute('aria-expanded')) === 'false') await heading.click();
}

async function capture(name) {
  await browser.waitUntil(
    () =>
      browser.execute(() =>
        [...document.querySelectorAll('.thread-row .thread-label strong')].every(
          (element) => element.getAnimations().length === 0,
        ),
      ),
    { timeoutMsg: 'Sidebar title colors did not settle before the screenshot' },
  );
  await browser.executeAsync((done) =>
    window.requestAnimationFrame(() => window.requestAnimationFrame(() => done())),
  );
  await browser.saveScreenshot(`${process.env.RIVER_PILOT_TEST_RESULTS}/${name}.png`);
}

describe('Decision dock appearance', () => {
  it('shows one, two and six independent decisions in the dock in both themes', async () => {
    await $('.status-bar').waitForExist();
    await resizeWindow(1200, 900);
    for (const count of [1, 2, 6]) {
      const owner = randomUUID();
      await invoke('workflow', {
        threadId: owner,
        operation: 'create',
        input: {
          title: `Release review · ${count} ${count === 1 ? 'ask' : 'asks'}`,
          cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
        },
      });
      await $(`.thread-row[data-thread="${owner}"] .thread-select`).click();
      const finish = await startDecisionFixture(
        invoke,
        owner,
        prompts.slice(0, count).map(([title, question, options]) => ({
          kind: 'decision',
          title,
          question,
          options,
          blocked_on: 'Choose an approach to finish the release review.',
          url: `thread:${owner}`,
        })),
      );
      try {
        await unfold();
        await browser.waitUntil(async () => (await $$(ROW)).length === count);
        for (const theme of ['light', 'dark']) {
          if ((await $('html').getAttribute('data-theme')) !== theme) await setTheme(theme);
          await browser.waitUntil(
            async () => (await $('html').getAttribute('data-theme')) === theme,
          );
          await capture(`decisions-${count}-${theme}`);
          // A decision does not pause its thread: none takes the box over the composer.
          assert.equal((await $$('.conversation .question-panel')).length, 0);
          assert.equal(
            (await $$('.conversation .decision-dock .question-card form')).length,
            count === 1 ? 1 : 0,
            'A lone decision shows its form; several show as rows',
          );
        }
        const box = await browser.execute(() => {
          const composer = document.querySelector('.composer').getBoundingClientRect();
          return { bottom: composer.bottom, viewport: window.innerHeight };
        });
        assert.ok(box.bottom <= box.viewport, JSON.stringify(box));
        if (count === 6) {
          const composerTop = () =>
            browser.execute(() => document.querySelector('.composer').getBoundingClientRect().top);
          const before = await composerTop();
          const item = (await readTranscript(invoke, owner)).find(
            (item) => item.kind === 'question' && item.state === 'pending',
          );
          await invoke('workflow', {
            threadId: owner,
            operation: 'answer_question',
            input: {
              id: item.id,
              answers: Object.fromEntries(
                item.request.questions.map((question) => [
                  question.id,
                  { selected: [], text: '', skipped: true },
                ]),
              ),
            },
          });
          await browser.waitUntil(async () => (await $$(ROW)).length === 5);
          assert.equal(
            await composerTop(),
            before,
            'Answering a decision must not move the composer',
          );
          await browser.refresh();
          await unfold();
          await browser.waitUntil(async () => (await $$(ROW)).length === 5);
        }
      } finally {
        await finish();
      }
    }
  });
});
