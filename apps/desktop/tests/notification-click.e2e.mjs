import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { startDecisionFixture } from './needs-decision-fixture.mjs';
import { readTranscript } from './transcript.mjs';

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

const location = () =>
  browser.execute(
    () => JSON.parse(window.sessionStorage.getItem('river-pilot-navigation')).current.location,
  );

async function create(title) {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
  await $(`.thread-row[data-thread="${id}"]`).waitForExist();
  return id;
}

async function select(id) {
  const button = $(`.thread-row[data-thread="${id}"] .thread-select`);
  await button.scrollIntoView();
  await button.click();
  await $(`.thread-row.selected[data-thread="${id}"]`).waitForExist();
}

const send = (id, prompt) =>
  invoke('act', { action: { action: 'send', id, prompt, skills: [], attachments: [] } });

const notifications = async () =>
  (await invoke('backend', { method: 'test_notifications', params: {} })).shown;

/** Waits for the alert about `threadId`'s `itemId` and answers its index. */
async function alertAbout(threadId, itemId) {
  let index = -1;
  await browser.waitUntil(
    async () => {
      index = (await notifications()).findIndex(
        (shown) => shown.target?.threadId === threadId && shown.target?.itemId === itemId,
      );
      return index >= 0;
    },
    {
      timeoutMsg: `No notification opens item ${itemId} of ${threadId}: ${JSON.stringify(await notifications())}`,
    },
  );
  return index;
}

/**
 * Clicks a notification; on macOS through the delegate the app installs.
 * Unannounced, the click is only kept, as one that arrives before the
 * window has loaded.
 */
async function click(index, announce = true) {
  const clicked = await invoke('backend', {
    method: 'test_notifications',
    params: { click: index, announce },
  });
  if (clicked.delegate)
    assert.equal(clicked.presents, true, 'alerts must show while River Pilot is frontmost');
}

/** A decision shows in its thread's dock, opened to its answer form. */
async function shownInDock(questionId) {
  await $(
    `.conversation .decision-dock .question-card[data-question="${questionId}"] form`,
  ).waitForDisplayed({ timeoutMsg: `Decision ${questionId} is not open in the dock` });
}

async function pendingQuestion(threadId) {
  let question;
  await browser.waitUntil(
    async () => {
      question = (await readTranscript(invoke, threadId)).find(
        (item) => item.kind === 'question' && item.state === 'pending',
      );
      return !!question;
    },
    { timeoutMsg: `${threadId} never asked its question` },
  );
  return question;
}

/** A panel left collapsed, as the user last left it. */
const collapse = (threadId) =>
  browser.execute(
    (key) => window.localStorage.setItem(key, 'true'),
    `river-pilot:question-panel:${threadId}:collapsed`,
  );

describe('Notification click', () => {
  it('opens the thread at the question it asks, open in its dock', async () => {
    await $('.status-bar').waitForExist();
    const asker = await create('Asks for input');
    const elsewhere = await create('Somewhere else');
    await select(elsewhere);
    await send(asker, 'question fixture');
    const question = await pendingQuestion(asker);
    const index = await alertAbout(asker, question.id);
    assert.equal((await notifications())[index].body, 'Needs your input');
    assert.equal(await $(`.thread-row.selected[data-thread="${elsewhere}"]`).isExisting(), true);

    await click(index);
    await $(`.thread-row.selected[data-thread="${asker}"]`).waitForExist({
      timeoutMsg: 'The click did not open the thread that asked',
    });
    await shownInDock(question.id);
    assert.equal((await location()).item, question.id);
  });

  it('opens the question a notified decision asks, in the dock of the thread that acts for the user', async () => {
    await $('.status-bar').waitForExist();
    const owner = await create('Declares a decision');
    const elsewhere = await create('Unrelated work');
    await invoke('act', { action: { action: 'set_delegate', id: owner, delegate: true } });
    await collapse(owner);
    await select(elsewhere);
    const finish = await startDecisionFixture(invoke, owner, [
      {
        kind: 'decision',
        title: 'Release channel',
        question: 'Which release channel should receive this build?',
        options: ['Canary', 'Stable'],
        blocked_on: 'Choose a channel to finish the release.',
        url: `thread:${owner}`,
      },
    ]);
    try {
      const message = (await readTranscript(invoke, owner)).find((item) => item.notification);
      assert.ok(message, 'The decision fixture posted no notification');
      const index = await alertAbout(owner, message.id);
      assert.equal((await notifications())[index].body, message.text);
      let decision;
      await browser.waitUntil(async () => {
        decision = (await invoke('snapshot')).needsHuman.find(
          (need) => need.threadId === owner && need.question,
        );
        return !!decision;
      });

      await click(index);
      await $(`.thread-row.selected[data-thread="${owner}"]`).waitForExist({
        timeoutMsg: 'The click did not open the thread that declared the decision',
      });
      await shownInDock(decision.question.id);
      const opened = await location();
      assert.equal(opened.item, decision.question.id);
      assert.equal(opened.need, decision.id);
    } finally {
      await finish();
    }
  });

  it('opens a click that came before the window loaded once its thread loads', async () => {
    await $('.status-bar').waitForExist();
    const notifier = await create('Notified before load');
    const elsewhere = await create('Open at reload');
    await select(elsewhere);
    await send(notifier, 'background notification fixture');
    let message;
    await browser.waitUntil(
      async () => {
        message = (await readTranscript(invoke, notifier)).find((item) => item.notification);
        return !!message;
      },
      { timeoutMsg: 'The fixture never notified' },
    );
    const index = await alertAbout(notifier, message.id);

    await click(index, false);
    await browser.refresh();
    await $(`.thread-row.selected[data-thread="${notifier}"]`).waitForExist({
      timeoutMsg: 'The reloaded window did not open the click it missed',
    });
    await browser.waitUntil(async () => (await location()).item === message.id, {
      timeoutMsg: 'The reloaded window did not reveal the announced message',
    });
  });

  it('opens the thread at the message it announces', async () => {
    await $('.status-bar').waitForExist();
    const notifier = await create('Sends a message');
    const elsewhere = await create('Another thread');
    await select(elsewhere);
    await send(notifier, 'background notification fixture');
    let message;
    await browser.waitUntil(
      async () => {
        message = (await readTranscript(invoke, notifier)).find((item) => item.notification);
        return !!message;
      },
      { timeoutMsg: 'The fixture never notified' },
    );
    const index = await alertAbout(notifier, message.id);
    assert.equal((await notifications())[index].body, message.text);

    await click(index);
    await $(`.thread-row.selected[data-thread="${notifier}"]`).waitForExist({
      timeoutMsg: 'The click did not open the thread that notified',
    });
    await browser.waitUntil(async () => (await location()).item === message.id, {
      timeoutMsg: 'The click did not reveal the announced message',
    });
    await $(`.conversation [data-item-id="${message.id}"]`).waitForDisplayed({
      timeoutMsg: 'The announced message is not on screen',
    });
  });
});
