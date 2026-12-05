import assert from 'node:assert/strict';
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

async function send(id, prompt) {
  await invoke('act', {
    action: {
      action: 'send',
      id,
      request: randomUUID(),
      prompt,
      skills: [],
      attachments: [],
      delivery: 'queue',
    },
  });
}

describe('Delegated question answers', () => {
  it('reads and answers another independent thread through the agent tool with attribution', async () => {
    await $('.status-bar').waitForExist();
    const target = randomUUID();
    const source = randomUUID();
    const inspector = randomUUID();
    for (const id of [target, source, inspector]) {
      await invoke('workflow', {
        threadId: id,
        operation: 'create',
        input: { title: `Delegated answers ${id}`, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
    }
    await send(target, 'question batch fixture');
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, target)).some(
        (item) => item.kind === 'question' && item.state === 'pending',
      ),
    );
    await send(inspector, `inspect thread fixture ${target}`);
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, inspector)).some(
        (item) => item.kind === 'assistant' && item.text === 'Thread inspection complete.',
      ),
    );
    const reads = (await readTranscript(invoke, inspector)).filter(
      (item) => item.tool?.name === 'read_thread',
    );
    assert.equal(reads.length, 3);
    const result = (view) =>
      JSON.parse(reads.find((item) => item.tool.arguments.view === view).tool.output);
    assert.equal(result('records').thread.id, target);
    assert.equal(result('records').thread.warp, null);
    const state = result('state');
    assert.equal(state.blockedOnQuestion, true);
    assert.notEqual(state.status, 'waiting');
    assert.equal(state.pendingQuestion.request.questions.length, 1);
    assert.deepEqual(state.children, []);
    const transcript = result('transcript');
    assert.equal(transcript.threadId, target);
    assert.ok(transcript.items.some((item) => item.kind === 'user'));
    assert.ok(transcript.items.some((item) => item.kind === 'question'));
    assert.ok(transcript.items.some((item) => item.tool?.name === 'ask_question'));
    await send(source, `delegated answer fixture ${target}`);
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, target)).some(
        (item) => item.kind === 'question' && item.state === 'resolved',
      ),
    );
    const items = await readTranscript(invoke, target);
    const question = items.find((item) => item.kind === 'question' && item.state === 'resolved');
    assert.equal(question.from, source);
    assert.equal(question.request.questions.length, 1);
    assert.ok(question.request.questions.every((entry) => entry.answer));
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, target)).some(
        (item) => item.kind === 'user' && item.answerTo === question.id,
      ),
    );
    const reply = (await readTranscript(invoke, target)).find(
      (item) => item.answerTo === question.id,
    );
    assert.equal(reply.from, source);
    assert.ok(reply.text.includes(source));
    const deliveredAnswer = (items) =>
      items.find(
        (item) =>
          item.kind === 'assistant' &&
          item.state === 'complete' &&
          item.text.startsWith('Delivered answer:\n'),
      );
    await browser.waitUntil(async () => !!deliveredAnswer(await readTranscript(invoke, target)));
    assert.equal(
      deliveredAnswer(await readTranscript(invoke, target)).text,
      `Delivered answer:\n${reply.text}`,
    );
    const threads = (await invoke('snapshot')).threads;
    assert.equal(threads.find((thread) => thread.id === target).warp, null);
    assert.equal(threads.find((thread) => thread.id === source).warp, null);
    await $(`.thread-row[data-thread="${target}"] .thread-select`).click();
    await browser.waitUntil(async () =>
      (await $(`[data-item-id="answer-${question.id}"]`).getText()).includes(source),
    );
  });
});
