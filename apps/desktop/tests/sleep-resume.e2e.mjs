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

const act = (action) => invoke('act', { action });
const workflow = (threadId, operation, input = {}) =>
  invoke('workflow', { threadId, operation, input });
const create = (id, title) =>
  workflow(id, 'create', { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE });
const threadById = async (id) => (await invoke('snapshot')).threads.find((t) => t.id === id);
const activeRequests = async (id) =>
  (await workflow(id, 'details', { view: 'full' })).requests.filter(
    (request) => request.state !== 'completed',
  );

describe('River Pilot sleep resume', () => {
  it('resumes a worker that sleeps on its open request: the reminder arrives as a scheduled request and the turn completes it', async () => {
    await $('.status-bar').waitForExist();
    const parent = randomUUID();
    await create(parent, 'Sleep resume parent');
    await act({ action: 'create_warp', name: 'Sleep resume', threads: [parent] });
    const child = await workflow(parent, 'warp', {
      op: 'spawn',
      relationship: 'top_level',
      title: 'Sleep resume child',
      prompt: 'sleep resume fixture',
    });

    await browser.waitUntil(
      async () => {
        const thread = await threadById(child.id);
        return thread?.status === 'idle' && thread.sleep && !thread.sleep.pending;
      },
      { timeout: 30000 },
    );
    const sleeping = await threadById(child.id);
    assert.equal(sleeping.sleep.reminder, 'sleep resume fixture reminder');
    assert.equal(sleeping.nudge, undefined);
    assert.equal((await activeRequests(child.id)).length, 1);
    assert.ok(
      !(await readTranscript(invoke, parent)).some(
        (item) => item.kind === 'peer' && item.peer?.kind === 'result',
      ),
    );

    await browser.waitUntil(
      async () =>
        (await readTranscript(invoke, child.id)).some(
          (item) =>
            item.kind === 'user' &&
            item.scheduled &&
            item.text === 'Reminder: sleep resume fixture reminder',
        ),
      { timeout: 30000 },
    );
    await browser.waitUntil(
      async () => {
        const thread = await threadById(child.id);
        return (
          thread.status === 'idle' && !thread.sleep && (await activeRequests(child.id)).length === 0
        );
      },
      { timeout: 60000 },
    );
    const items = await readTranscript(invoke, child.id);
    assert.equal(items.filter((item) => item.kind === 'system').length, 0);
    assert.equal(items.filter((item) => item.kind === 'user' && item.scheduled).length, 1);
    assert.equal((await activeRequests(child.id)).length, 0);
    const results = (await readTranscript(invoke, parent)).filter(
      (item) => item.kind === 'peer' && item.peer?.kind === 'result',
    );
    assert.equal(results.length, 1);
    assert.equal(results[0].text, 'Woke on the reminder; done.');
  });
});
