import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile, rename, writeFile } from 'node:fs/promises';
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
const indicator = (id) => $(`[data-thread="${id}"] .thread-indicator`);
async function visibleFamily(id) {
  await $(`[aria-label="Delegated threads for ${id}"]`).waitForDisplayed();
}

const pending = (number) => ({
  id: `PR_${number}`,
  url: `https://github.com/river-pilot/repo/pull/${number}`,
  number,
  title: `Change ${number}`,
  state: 'OPEN',
  isDraft: false,
  headRefName: `work/${number}`,
  headRefOid: `commit-${number}`,
  baseRefName: 'trunk',
  reviewDecision: 'REVIEW_REQUIRED',
  mergeable: 'MERGEABLE',
  mergedAt: null,
  statusCheckRollup: [
    {
      name: 'test',
      status: 'IN_PROGRESS',
      conclusion: '',
      detailsUrl: `https://github.com/river-pilot/repo/actions/runs/${number}/job/1`,
    },
  ],
});
const passed = (number) => ({
  ...pending(number),
  statusCheckRollup: [{ name: 'test', status: 'COMPLETED', conclusion: 'SUCCESS' }],
});

async function setForge(update) {
  const path = process.env.RIVER_PILOT_TEST_FORGE;
  const forge = JSON.parse(await readFile(path, 'utf8'));
  for (const pr of update) forge[pr.url] = pr;
  const temporary = `${path}.${randomUUID()}.tmp`;
  await writeFile(temporary, JSON.stringify(forge));
  await rename(temporary, path);
}

describe('River Pilot open-task nudge', () => {
  const parent = randomUUID();

  it('shows a child that idles with its PR still checking as idle with an open task, nudges it, and completes the request on its next turn', async () => {
    await $('.status-bar').waitForExist();
    await act({ action: 'set_config', patch: { nudge: { afterMinutes: 0.05 } } });
    await setForge([pending(61), passed(62)]);
    await create(parent, 'Open task parent');
    await act({ action: 'create_warp', name: 'Nudge', threads: [parent] });
    const child = await workflow(parent, 'warp', {
      op: 'spawn',
      title: 'Open task child',
      prompt: `open task fixture ${pending(61).url}`,
    });

    await browser.waitUntil(
      async () => {
        const thread = await threadById(child.id);
        return thread?.status === 'idle' && thread.nudge?.task;
      },
      { timeout: 30000 },
    );
    const idle = await threadById(child.id);
    assert.equal(
      idle.nudge.task,
      `request from Open task parent (${child.requestId}): open task fixture ${pending(61).url} / PR #61: checks pending`,
    );
    assert.ok(idle.nudge.due);
    assert.equal(idle.nudge.count ?? 0, 0);
    assert.equal(idle.delegation, 'working');
    assert.equal((await activeRequests(child.id)).length, 1);
    await visibleFamily('Open task parent');
    await indicator(child.id).$('[data-indicator="open-task"]').waitForExist();
    assert.ok((await indicator(child.id).getAttribute('class')).includes('open-task'));
    assert.ok(
      (await indicator(child.id).getAttribute('aria-label')).startsWith(
        'Idle with open task · request from Open task parent',
      ),
    );

    await setForge([passed(61)]);
    await browser.waitUntil(
      async () =>
        (await readTranscript(invoke, child.id)).some(
          (item) =>
            item.kind === 'user' &&
            item.scheduled &&
            item.text.startsWith('You went idle with an open task:'),
        ),
      { timeout: 30000 },
    );
    const nudge = (await readTranscript(invoke, child.id)).find(
      (item) => item.kind === 'user' && item.scheduled,
    );
    assert.equal(
      nudge.text,
      `You went idle with an open task: ${idle.nudge.task}. Either finish it, wait on it explicitly (watch_pr, warp wait, sleep_thread, ask_question), or reply to the caller saying what blocks you. Do not end a turn with the task open.`,
    );
    await browser.waitUntil(
      async () => {
        const thread = await threadById(child.id);
        return thread.status === 'idle' && !thread.nudge && thread.delegation === 'result_ready';
      },
      { timeout: 60000 },
    );
    assert.equal((await activeRequests(child.id)).length, 0);
    const results = (await readTranscript(invoke, parent)).filter(
      (item) => item.kind === 'peer' && item.peer?.kind === 'result',
    );
    assert.equal(results.length, 1);
    assert.equal(results[0].text, 'PR checks passed; done.');
    assert.equal(await indicator(child.id).$('[data-indicator="open-task"]').isExisting(), false);
  });

  it('shows an idle thread with a pull request to merge as waiting, until it merges, and never wakes it', async () => {
    const id = randomUUID();
    await create(id, 'Holding a merge');
    const url = passed(63).url;
    await setForge([passed(63)]);
    await workflow(id, 'attach_pr', { url });
    const ring = indicator(id).$('[data-indicator="wait"]');
    await ring.waitForExist();
    assert.equal(await indicator(id).getAttribute('data-shape'), 'dashed-ring');
    assert.equal(await indicator(id).getAttribute('aria-label'), 'Waiting to merge PR #63');
    const waiting = await threadById(id);
    assert.equal(waiting.status, 'idle');
    assert.equal(waiting.nudge, undefined);

    await setForge([{ ...passed(63), state: 'MERGED', mergedAt: '2026-01-01T00:00:00Z' }]);
    await workflow(id, 'refresh_prs');
    await ring.waitForExist({ reverse: true });
    assert.equal(await indicator(id).getAttribute('data-shape'), 'ring');
    assert.deepEqual(await readTranscript(invoke, id), []);
  });

  it('leaves a child that waits with watch_pr alone: no glyph, no nudge', async () => {
    const child = await workflow(parent, 'warp', {
      op: 'spawn',
      title: 'Watching child',
      prompt: `open task watch fixture ${passed(62).url}`,
    });
    await browser.waitUntil(
      async () => {
        const thread = await threadById(child.id);
        return thread?.status === 'idle' && thread.delegation === 'result_ready';
      },
      { timeout: 60000 },
    );
    const items = await readTranscript(invoke, child.id);
    assert.ok(items.some((item) => item.tool?.name === 'watch_pr'));
    assert.ok(!items.some((item) => item.kind === 'user' && item.scheduled));
    assert.equal((await threadById(child.id)).nudge, undefined);
    assert.equal((await activeRequests(child.id)).length, 0);
    assert.equal(await indicator(child.id).$('[data-indicator="open-task"]').isExisting(), false);
    assert.ok(!(await indicator(child.id).getAttribute('class')).includes('open-task'));
    await browser.pause(4000);
    assert.ok(
      !(await readTranscript(invoke, child.id)).some(
        (item) => item.kind === 'user' && item.scheduled,
      ),
    );
  });
});
