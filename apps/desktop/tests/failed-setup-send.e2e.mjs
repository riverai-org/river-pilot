import { openDecision } from './question-panel.mjs';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { dirname, join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { readTranscript } from './transcript.mjs';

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

async function thread(id) {
  return (await invoke('snapshot')).threads.find((thread) => thread.id === id);
}

async function queued(id) {
  return (await invoke('snapshot')).queued.filter((message) => message.threadId === id);
}

const workspace = process.env.RIVER_PILOT_TEST_WORKSPACE;
const git = (...args) =>
  execFileSync('git', ['-C', workspace, ...args], { encoding: 'utf8' }).trim();

async function create() {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title: 'Failed workspace recovery', cwd: workspace, model: 'gpt-5.5' },
  });
  await $(`[data-thread="${id}"] .thread-select`).click();
  await $('[aria-label="Message"]').waitForDisplayed();
  return id;
}

async function failSetup(id) {
  const origin = git('remote', 'get-url', 'origin');
  git('remote', 'set-url', 'origin', join(workspace, 'missing-remote'));
  const destination = join(dirname(workspace), `recovered-${id}`);
  try {
    await invoke('workflow', {
      threadId: id,
      operation: 'create_worktree',
      input: { branch: `test/recovery-${id}`, destination },
    });
    await browser.waitUntil(async () => (await thread(id)).setup?.state === 'failed');
  } finally {
    git('remote', 'set-url', 'origin', origin);
  }
  return destination;
}

async function completed(id, destination, users = 1) {
  await browser.waitUntil(
    async () => {
      const current = await thread(id);
      return (
        current.cwd === destination &&
        !current.setup &&
        current.status === 'idle' &&
        (await queued(id)).length === 0
      );
    },
    { timeout: 30_000, timeoutMsg: 'The request did not recover its failed workspace setup' },
  );
  const items = await readTranscript(invoke, id);
  assert.equal(items.filter((item) => item.kind === 'user').length, users);
  assert.ok(items.some((item) => item.kind === 'assistant'));
  assert.equal(
    new Set(items.filter((item) => item.kind === 'user').map((item) => item.id)).size,
    users,
  );
}

describe('Sending after failed workspace setup', () => {
  it('delivers a question answer after retrying the failed workspace setup', async () => {
    const id = await create();
    await $('[aria-label="Message"]').setValue('question fixture');
    await $('[aria-label="Send"]').click();
    await openDecision();
    const destination = await failSetup(id);
    await $('[aria-label="Your answer"]').setValue('Continue after recovering the workspace');
    await $('.question-card button[type="submit"]').click();
    await completed(id, destination, 2);
    const items = await readTranscript(invoke, id);
    const question = items.find((item) => item.kind === 'question');
    assert.equal(question.state, 'resolved');
    assert.equal(items.filter((item) => item.answerTo === question.id).length, 1);
  });

  it('retries the saved worktree setup on a normal send', async () => {
    const id = await create();
    const destination = await failSetup(id);
    await $('[aria-label="Message"]').setValue('Continue in the requested worktree');
    await $('[aria-label="Send"]').click();
    await completed(id, destination);
  });

  it('holds a send that setup failed and delivers it ahead of the next one', async () => {
    const id = await create();
    const destination = await failSetup(id);
    const origin = git('remote', 'get-url', 'origin');
    git('remote', 'set-url', 'origin', join(workspace, 'still-missing-remote'));
    try {
      await $('[aria-label="Message"]').setValue('Keep this request until setup succeeds');
      await $('[aria-label="Send"]').click();
      await browser.waitUntil(async () => {
        const current = await thread(id);
        return current.status === 'failed' && current.queuePaused;
      });
      const messages = await queued(id);
      assert.equal(messages.length, 1);
      assert.equal(messages[0].state, 'queued');
      assert.equal(
        (await readTranscript(invoke, id)).filter((item) => item.kind === 'user').length,
        0,
      );
      await browser.waitUntil(async () =>
        (await $('.pending-submission').getText()).includes('Keep this request'),
      );
      assert.equal(await $('[aria-label="Sent after this turn"]').isExisting(), false);
    } finally {
      git('remote', 'set-url', 'origin', origin);
    }
    const [message] = await queued(id);
    await $('[aria-label="Message"]').setValue('Try the worktree again');
    await $('[aria-label="Send"]').click();
    await completed(id, destination, 2);
    const users = (await readTranscript(invoke, id)).filter((item) => item.kind === 'user');
    assert.equal(users.filter((item) => item.id === message.id).length, 1);
    assert.equal(users[0].id, message.id);
  });
});
