import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { startDecisionFixture } from './needs-decision-fixture.mjs';
import { openDecision } from './question-panel.mjs';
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

/**
 * Opens `link` as the system hands one to River Pilot (`links::open`); unannounced,
 * it is only kept, as one that comes before the window has loaded.
 */
const open = (link, announce = true) => invoke('test_open_link', { link, announce });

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

/** The question card that holds keyboard focus, if any. */
const focusedQuestion = () =>
  browser.execute(() => document.activeElement?.closest('.question-card')?.dataset.question);

async function focusedOn(questionId) {
  await browser.waitUntil(async () => (await focusedQuestion()) === questionId, {
    timeoutMsg: `The answer box of ${questionId} never took focus: ${await focusedQuestion()}`,
  });
}

/** The status bar's notice line. */
async function notice(pattern) {
  const line = $('.status-reported[data-notice] .status-reported-text');
  await line.waitForDisplayed({ timeoutMsg: 'No notice showed' });
  await browser.waitUntil(async () => pattern.test(await line.getText()), {
    timeoutMsg: `The notice never matched ${pattern}: ${await line.getText()}`,
  });
  return line.getText();
}

const dismissNotice = async () => {
  const button = $('.status-reported[data-notice] button');
  if (await button.isExisting()) await button.click();
};

describe('river-pilot:// links', () => {
  it('opens a question at its card, open in its dock, with its answer box focused', async () => {
    await $('.status-bar').waitForExist();
    const asker = await create('Asks through a link');
    const elsewhere = await create('Open before the link');
    await select(elsewhere);
    await send(asker, 'question fixture');
    const question = await pendingQuestion(asker);
    assert.equal(await $(`.thread-row.selected[data-thread="${elsewhere}"]`).isExisting(), true);

    await open(`river-pilot://thread/${asker}?question=${question.id}`);
    await $(`.thread-row.selected[data-thread="${asker}"]`).waitForExist({
      timeoutMsg: 'The link did not select its thread',
    });
    await $(
      `.conversation .decision-dock .question-card[data-question="${question.id}"] form`,
    ).waitForDisplayed({ timeoutMsg: 'The question is not open in the dock' });
    await focusedOn(question.id);
    assert.equal((await location()).item, question.id);
    // Nothing went differently, so nothing is said, and nothing is typed.
    assert.equal(await $('.status-reported[data-notice]').isExisting(), false);
    const text = await browser.execute(
      (id) => document.querySelector(`.question-card[data-question="${id}"] textarea`)?.value ?? '',
      question.id,
    );
    assert.equal(text, '');
    const [item] = (await readTranscript(invoke, asker)).filter((each) => each.id === question.id);
    assert.equal(item.state, 'pending', 'Opening a link must not answer the question');
  });

  it('opens a decision by its Needs-you id in the dock of the thread that acts for the user, focused', async () => {
    await $('.status-bar').waitForExist();
    const owner = await create('Declares a linked decision');
    const elsewhere = await create('Unrelated to the decision');
    await invoke('act', { action: { action: 'set_delegate', id: owner, delegate: true } });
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
      let decision;
      await browser.waitUntil(async () => {
        decision = (await invoke('snapshot')).needsHuman.find(
          (need) => need.threadId === owner && need.question,
        );
        return !!decision;
      });
      // Its id holds colons and the question's text, so the link encodes it.
      await open(`river-pilot://thread/${owner}?need=${encodeURIComponent(decision.id)}`);
      await $(`.thread-row.selected[data-thread="${owner}"]`).waitForExist({
        timeoutMsg: 'The link did not open the thread that declared the decision',
      });
      await $(
        `.conversation .decision-dock .question-card[data-question="${decision.question.id}"] form`,
      ).waitForDisplayed({ timeoutMsg: 'The decision is not open in the dock' });
      await focusedOn(decision.question.id);
      const opened = await location();
      assert.equal(opened.item, decision.question.id);
      assert.equal(opened.need, decision.id);
    } finally {
      await finish();
    }
  });

  it('opens a link that came before the window loaded once the store has', async () => {
    await $('.status-bar').waitForExist();
    const target = await create('Linked before load');
    const elsewhere = await create('Open at reload');
    await select(elsewhere);

    await open(`river-pilot://thread/${target}`, false);
    await browser.refresh();
    await $(`.thread-row.selected[data-thread="${target}"]`).waitForExist({
      timeoutMsg: 'The reloaded window did not open the link it missed',
    });
  });

  it('opens the thread at a question already answered, and says so', async () => {
    await $('.status-bar').waitForExist();
    const asker = await create('Answered before the link');
    await select(asker);
    await send(asker, 'question fixture');
    const question = await pendingQuestion(asker);
    const card = await openDecision(question.id);
    await card.$('.question-option').click();
    await card.$('button[type="submit"]').click();
    await browser.waitUntil(
      async () =>
        (await readTranscript(invoke, asker)).find((item) => item.id === question.id)?.state ===
        'resolved',
      { timeoutMsg: 'The answer never resolved the question' },
    );
    const elsewhere = await create('Away from the answer');
    await select(elsewhere);
    await dismissNotice();

    await open(`river-pilot://thread/${asker}?question=${question.id}`);
    await $(`.thread-row.selected[data-thread="${asker}"]`).waitForExist({
      timeoutMsg: 'The link did not open the thread of the answered question',
    });
    assert.equal(await notice(/already answered/), 'That question was already answered.');
    await browser.waitUntil(async () => (await location()).item === question.id, {
      timeoutMsg: 'The link did not go to the answered question',
    });
  });

  it('opens the thread, and says so, for a question it does not have', async () => {
    await $('.status-bar').waitForExist();
    const target = await create('Has no such question');
    const elsewhere = await create('Before the missing question');
    await select(elsewhere);
    await dismissNotice();

    await open(`river-pilot://thread/${target}?question=no-such-question`);
    await $(`.thread-row.selected[data-thread="${target}"]`).waitForExist({
      timeoutMsg: 'The link did not open its thread',
    });
    await notice(/has no question with that id/);
    assert.equal((await location()).item, undefined);
  });

  it('opens the Status board, and says so, for a thread River Pilot does not have', async () => {
    await $('.status-bar').waitForExist();
    await dismissNotice();
    const missing = randomUUID();
    await open(`river-pilot://thread/${missing}?question=q`);
    await notice(/thread isn't here/);
    await $('#panel-needs .status-board').waitForDisplayed({
      timeoutMsg: 'The Status board did not open',
    });
    assert.match(await $('[role="tab"][aria-selected="true"]').getText(), /Status board/);
  });

  it('opens a retired thread and says it is retired', async () => {
    await $('.status-bar').waitForExist();
    const retired = await create('Retired before the link');
    // A thread that never ran is removed, not retired.
    await send(retired, 'hello before retiring');
    await browser.waitUntil(
      async () =>
        (await readTranscript(invoke, retired)).some(
          (item) => item.kind === 'assistant' && item.state === 'complete',
        ),
      { timeoutMsg: 'The thread never replied' },
    );
    const elsewhere = await create('Open beside the retired thread');
    await select(elsewhere);
    await invoke('act', { action: { action: 'set_placement', id: retired, placement: 'retired' } });
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.find((thread) => thread.id === retired)?.placement ===
        'retired',
      { timeoutMsg: 'The thread never retired' },
    );
    await dismissNotice();

    await open(`river-pilot://thread/${retired}`);
    await $(`.thread-row.selected[data-thread="${retired}"]`).waitForExist({
      timeoutMsg: 'The link did not open the retired thread',
    });
    await notice(/This thread is retired/);
  });

  it('says what is wrong with a malformed link and goes nowhere', async () => {
    await $('.status-bar').waitForExist();
    const shown = await create('Shown before the bad link');
    await select(shown);
    await dismissNotice();
    const before = await location();

    await open('river-pilot://thread/');
    await notice(/Not a thread link/);
    assert.deepEqual(await location(), before);
  });
});
