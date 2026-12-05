import { dockRows, openDecision } from './question-panel.mjs';
import assert from 'node:assert/strict';
import { Buffer } from 'node:buffer';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { readTranscript } from './transcript.mjs';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI_INTERNALS__.invoke(command, args).then(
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

/** A one-pixel PNG. */
const png =
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==';

const status = async (id) =>
  (await invoke('snapshot')).threads.find((thread) => thread.id === id).status;

/** Asks the three questions of the batch fixture; each becomes its own decision in the dock. */
async function askBatch(title) {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
  await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
  await $('[aria-label="Message"]').setValue('question batch fixture');
  await $('button[aria-label="Send"]').click();
  await dockRows(3);
  await browser.waitUntil(async () => (await status(id)) === 'idle');
  const decisions = (await readTranscript(invoke, id)).filter(
    (item) => item.kind === 'question' && item.state === 'pending',
  );
  assert.equal(decisions.length, 3);
  return { id, decisions };
}

/** The answer the thread read for `question`, once it read it. */
async function delivered(id, question) {
  let message;
  await browser.waitUntil(async () => {
    message = (await readTranscript(invoke, id)).find(
      (item) => item.kind === 'user' && item.answerTo === question.id,
    );
    return !!message;
  });
  const resolved = (await readTranscript(invoke, id)).find((item) => item.id === question.id);
  assert.equal(resolved.state, 'resolved');
  return { message, answer: resolved.request.questions[0].answer };
}

describe('Decisions', () => {
  it('answers each of several decisions on its own, in any order, and never pauses the thread', async () => {
    const { id, decisions } = await askBatch('Decision batch');
    const [direction, checks, details] = decisions;
    assert.notEqual(await status(id), 'waiting');
    assert.equal(await $('[aria-label="Message"]').isDisplayed(), true);

    const card = await openDecision(details.id);
    const reply = card.$('textarea');
    await reply.setValue('All three answered');
    await card.$('button[type="submit"]').click();
    assert.equal((await delivered(id, details)).answer.text, 'All three answered');
    await dockRows(2);

    const multi = await openDecision(checks.id);
    await multi.$('.question-option').click();
    await browser.keys('b');
    assert.deepEqual(
      await multi
        .$$('.question-option[aria-pressed="true"] span')
        .map((option) => option.getText()),
      ['Unit', 'Native'],
    );
    await multi.$('button[type="submit"]').click();
    assert.deepEqual((await delivered(id, checks)).answer.selected.sort(), ['Native', 'Unit']);
    await dockRows(1);

    const single = await openDecision(direction.id);
    await single.$('.question-option').click();
    await single.$('button[type="submit"]').click();
    assert.deepEqual((await delivered(id, direction)).answer.selected, ['First']);
    await $('.decision-dock').waitForExist({ reverse: true });

    for (const question of decisions) {
      await $(`[data-item-id="answer-${question.id}"] .answer-chip`).waitForExist();
      assert.equal(await $(`#message-${question.id}`).isExisting(), false);
    }
    await browser.refresh();
    for (const question of decisions) {
      await $(`[data-item-id="answer-${question.id}"] .answer-chip`).waitForExist();
    }
  });

  it('sends a picture pasted into a decision’s answer to the thread with the answer', async () => {
    const { id, decisions } = await askBatch('Pictured decision');
    const [question] = decisions;
    const card = await openDecision(question.id);
    const taken = await browser.execute(
      (question, bytes) => {
        const input = document.querySelector(
          `.decision-dock [data-decision="${question}"] textarea`,
        );
        input.focus();
        const files = new DataTransfer();
        files.items.add(
          new window.File([new Uint8Array(bytes)], 'sketch.png', { type: 'image/png' }),
        );
        const event = new window.ClipboardEvent('paste', {
          bubbles: true,
          cancelable: true,
          clipboardData: files,
        });
        input.dispatchEvent(event);
        return event.defaultPrevented;
      },
      question.id,
      [...Buffer.from(png, 'base64')],
    );
    assert.equal(taken, true, 'the answer box takes a pasted picture');
    await card.$('.tray > li:not([aria-busy])').waitForExist({
      timeoutMsg: 'the pasted picture never landed in the answer',
    });
    // The picture alone is the answer.
    const submit = card.$('button[type="submit"]');
    await submit.waitForEnabled();
    await submit.click();

    const { message, answer } = await delivered(id, question);
    assert.equal(answer.attachments.length, 1);
    assert.equal(answer.attachments[0].name, 'sketch.png');
    assert.equal(answer.attachments[0].mediaType, 'image/png');
    assert.deepEqual(message.attachments, answer.attachments);
    await $(`[data-item-id="answer-${question.id}"] .message-attachments`).waitForExist();
    assert.ok(!(await $('[aria-label="Reported error"]').isExisting()));
  });

  it('runs a typed message past an open decision and leaves the decision open', async () => {
    const { id, decisions } = await askBatch('Typed past a decision');
    await $('[aria-label="Message"]').setValue('Continue without those choices');
    await browser.keys('Enter');
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, id)).some(
        (item) => item.kind === 'user' && item.text === 'Continue without those choices',
      ),
    );
    await browser.waitUntil(async () => (await status(id)) === 'idle');
    const items = await readTranscript(invoke, id);
    assert.ok(
      decisions.every(
        (question) => items.find((item) => item.id === question.id).state === 'pending',
      ),
    );
    await dockRows(3);
    const needs = (await invoke('snapshot')).needsHuman;
    assert.ok(decisions.every((question) => needs.some((need) => need.itemId === question.id)));
  });

  it('tells the thread a decision was skipped with × on its row', async () => {
    const { id, decisions } = await askBatch('Skipped decision');
    const rows = await dockRows(3);
    await rows[0].$('.dock-ignore').click();
    const { message, answer } = await delivered(id, decisions[0]);
    assert.deepEqual(answer, { selected: [], text: '', skipped: true });
    assert.match(message.text, /"skipped": true/);
    await dockRows(2);
  });

  it('skips a decision with Enter on Ignore, the button beside Send, without sending a draft', async () => {
    const { id, decisions } = await askBatch('Ignored decision');
    const card = await openDecision(decisions[0].id);
    await card.$('.question-option').click();
    assert.equal(await card.$('.question-skip-all').getText(), 'Ignore');
    await browser.execute(() =>
      document.querySelector('.decision-dock .question-card .question-skip-all').focus(),
    );
    await browser.keys('Enter');
    const { answer } = await delivered(id, decisions[0]);
    assert.deepEqual(answer, { selected: [], text: '', skipped: true });
  });

  it('leaves a retired thread’s decision on Needs you', async () => {
    const { id, decisions } = await askBatch('Retired with decisions');
    await invoke('act', { action: { action: 'set_placement', id, placement: 'retired' } });
    await browser.waitUntil(async () => {
      const thread = (await invoke('snapshot')).threads.find((thread) => thread.id === id);
      return thread.placement === 'retired' && thread.status === 'idle';
    });
    const needs = (await invoke('snapshot')).needsHuman.filter((need) => need.threadId === id);
    assert.equal(needs.length, 3);
    assert.ok(needs.every((need) => need.retired));
    const items = await readTranscript(invoke, id);
    assert.ok(
      decisions.every(
        (question) => items.find((item) => item.id === question.id).state === 'pending',
      ),
    );
    assert.ok(!(await $('[aria-label="Reported error"]').isExisting()));
  });
});
