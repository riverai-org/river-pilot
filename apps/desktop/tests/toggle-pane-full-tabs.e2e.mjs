import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { seedThreadOnReload } from './navigation-fixture.mjs';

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
  assert.equal(response.error, undefined, `invoke ${command}`);
  return response.value;
}

/**
 * A screenshot of the window as the user sees it: once a pane shown or hidden has finished
 * sliding (`layoutMotion.ts`), which takes a while on a display with no GPU, and with no control
 * left focused by the test.
 */
const shot = async (name) => {
  if (!process.env.RIVER_PILOT_TEST_RESULTS) return;
  await browser.waitUntil(
    () =>
      browser.execute(
        () =>
          !document.querySelector('[data-sliding]') &&
          ![...document.head.querySelectorAll('style')].some((style) =>
            style.textContent.startsWith('.app { grid-template-columns'),
          ),
      ),
    { timeout: 15_000, timeoutMsg: `the window was still moving a pane for ${name}` },
  );
  await browser.execute(() => document.activeElement?.blur());
  await browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, `${name}.png`));
};

/** Where the workspace pane is and whether it shows, and whether the chat takes input. */
const layout = () =>
  browser.execute(() => {
    const app = document.querySelector('.app');
    const pane = document.querySelector('.app > aside.document-pane').getBoundingClientRect();
    const chat = document.querySelector('main.conversation');
    return {
      place: app.dataset.pane,
      right: app.dataset.right,
      chat: !chat.hasAttribute('inert') && chat.getBoundingClientRect().width > 0,
      // A sidebar sits to the chat's right, past its edge.
      beside: pane.left >= chat.getBoundingClientRect().right - 1,
      front:
        document.querySelector('.document-pane [role="tab"][aria-selected="true"]')?.id ?? null,
      start: window.localStorage.getItem('river-pilot-pane-start'),
    };
  });

/** The workspace pane's shortcut, `toggle_record`: ⌘⌥B, Control where there is no Command. */
const toggleRecord = () => browser.keys(['Meta', 'Alt', 'b']);

/**
 * A thread with a reply, in Clearwater's `theme`, its pane's tabs full size in the chat's
 * place, and its own pane closed before they were.
 */
async function threadWithFullTabs(title, theme) {
  const threadId = randomUUID();
  await invoke('workflow', {
    threadId,
    operation: 'create',
    input: { title, model: 'gpt-5.5', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
  await browser.execute(
    (threadId, theme) => {
      window.localStorage.setItem('river-pilot-pane-start', 'takeover');
      window.localStorage.setItem('river-pilot-pane-left', 'shown');
      window.localStorage.setItem(`river-pilot-pane-right-${threadId}`, 'hidden');
      window.localStorage.setItem('river-pilot-palette', 'clearwater');
      window.localStorage.setItem('river-pilot-theme', theme);
      // Cards that would cover the thread list and the strip in the screenshots.
      window.localStorage.setItem('river-pilot-chief-hint', 'seen');
      window.localStorage.setItem('river-pilot-strip-hint', 'seen');
    },
    threadId,
    theme,
  );
  await seedThreadOnReload(threadId);
  await browser.refresh();
  await browser.setWindowSize(1600, 900);
  await $('[aria-label="Message"]').waitForDisplayed();
  await invoke('act', {
    action: {
      action: 'send',
      id: threadId,
      prompt: 'Summarize the rollout steps.',
      skills: [],
      attachments: [],
      delivery: 'queue',
    },
  });
  await $('.message.assistant').waitForDisplayed({ timeout: 20_000 });
  // The screenshots are Clearwater's, in `theme`.
  assert.deepEqual(
    await browser.execute(() => {
      const { palette, theme } = document.documentElement.dataset;
      return { palette, theme };
    }),
    { palette: 'clearwater', theme },
  );
  return threadId;
}

describe('The workspace shortcut with the tabs full size', () => {
  for (const theme of ['light', 'dark'])
    it(`opens a sidebar beside the chat from the chat, and from a plan in front (${theme})`, async () => {
      const threadId = await threadWithFullTabs(`Full tabs ${theme}`, theme);

      // The chat in front: the strip heads it, with no side pane.
      assert.deepEqual(await layout(), {
        place: 'takeover',
        right: 'hidden',
        chat: true,
        beside: false,
        front: null,
        start: 'takeover',
      });
      await shot(`toggle-pane-full-tabs-${theme}-chat-before`);
      await toggleRecord();
      await browser.waitUntil(async () => (await layout()).place === 'beside', {
        timeoutMsg: 'the tabs stayed full size',
      });
      const fromChat = await layout();
      assert.deepEqual(
        { ...fromChat, front: undefined },
        {
          place: 'beside',
          right: 'shown',
          chat: true,
          beside: true,
          front: undefined,
          start: 'beside',
        },
      );
      await shot(`toggle-pane-full-tabs-${theme}-chat-after`);
      // As a sidebar the shortcut hides it and shows it again, never putting the tabs back
      // full size.
      await toggleRecord();
      await browser.waitUntil(async () => (await layout()).right === 'hidden');
      assert.equal((await layout()).place, 'beside');
      await toggleRecord();
      await browser.waitUntil(async () => (await layout()).right === 'shown');
      assert.equal((await layout()).place, 'beside');

      // The strip's button puts the tabs back full size; a plan comes in front, covering the
      // chat.
      await $('button[aria-label="Show tabs above the chat"]').click();
      await $('.app[data-pane="takeover"]').waitForExist({
        timeoutMsg: 'the strip did not take the tabs back full size',
      });
      await invoke('workflow', {
        threadId,
        operation: 'create_plan',
        input: {
          name: 'Rollout',
          overview: 'Roll the change out in three steps.',
          plan: '# Rollout\n\n## Step 1\n\nShip behind a flag.\n\n## Step 2\n\nTurn it on for staff.\n\n## Step 3\n\nTurn it on for everyone.\n',
        },
      });
      await $('.workspace-panel:not([hidden]) .plan-preview h1').waitForDisplayed({
        timeout: 15_000,
      });
      const covered = await layout();
      assert.equal(covered.place, 'takeover');
      assert.equal(covered.right, 'shown');
      assert.equal(covered.chat, false, 'the plan covers the chat');
      const plan = covered.front;
      assert.match(plan ?? '', /^tab-plan:/);
      await shot(`toggle-pane-full-tabs-${theme}-plan-before`);
      // The plan's own page, to see it is the same one after the move.
      await browser.execute(() => {
        document.querySelector('.workspace-panel:not([hidden]) .plan-preview').dataset.kept = 'yes';
      });

      await toggleRecord();
      await browser.waitUntil(async () => (await layout()).place === 'beside', {
        timeoutMsg: 'the tabs stayed full size over the plan',
      });
      assert.deepEqual(await layout(), {
        place: 'beside',
        right: 'shown',
        chat: true,
        beside: true,
        front: plan,
        start: 'beside',
      });
      await $('.workspace-panel:not([hidden]) .plan-preview[data-kept="yes"] h1').waitForDisplayed({
        timeoutMsg: 'the plan was drawn anew in the sidebar',
      });
      await shot(`toggle-pane-full-tabs-${theme}-plan-after`);
    });
});
