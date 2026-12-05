import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { mkdirSync } from 'node:fs';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { openSpans, readTranscript } from './transcript.mjs';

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
const warp = (threadId, input) => invoke('workflow', { threadId, operation: 'warp', input });

async function send(id, prompt) {
  await act({
    action: 'send',
    id,
    request: randomUUID(),
    prompt,
    skills: [],
    attachments: [],
    delivery: 'queue',
  });
}

async function create(id, title) {
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
}

const threadById = async (id) => (await invoke('snapshot')).threads.find((t) => t.id === id);

describe('River Pilot watch and delegate', () => {
  it('settles and accepts a child while its parent owns a shared worktree merge', async () => {
    await $('.status-bar').waitForExist();
    const cwd = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'shared-merge');
    mkdirSync(cwd);
    const git = (...args) =>
      execFileSync(
        'git',
        ['-c', 'user.name=River Pilot Test', '-c', 'user.email=test@example.invalid', ...args],
        { cwd, stdio: 'pipe' },
      );
    git('init', '-q', '-b', 'main');
    git('commit', '-q', '--allow-empty', '-m', 'base');
    git('checkout', '-q', '-b', 'feature');
    git('commit', '-q', '--allow-empty', '-m', 'feature');
    git('checkout', '-q', 'main');
    git('merge', '--no-ff', '--no-commit', 'feature');
    const parent = randomUUID();
    await invoke('workflow', {
      threadId: parent,
      operation: 'create',
      input: { title: 'Merge owner', cwd },
    });
    const group = await warp(parent, { op: 'create', name: 'Shared merge' });
    await warp(parent, { op: 'assign', warp: group.id });
    const child = await warp(parent, {
      op: 'spawn',
      title: 'Shared worktree child',
      prompt: 'peer wait caller fixture',
    });
    await browser.waitUntil(async () => (await threadById(child.id)).status === 'idle');
    const details = await invoke('workflow', {
      threadId: child.id,
      operation: 'details',
      input: { view: 'full' },
    });
    const request = details.requests.find((request) => request.id === child.requestId);
    assert.equal(request.state, 'completed');
    assert.ok(request.completionReplyId);
    assert.equal(details.thread.delegation, 'result_ready');
    assert.equal(details.thread.nudge, undefined);
    const accepted = await warp(parent, { op: 'finish', thread: child.id });
    assert.equal(accepted.delegation, 'finished');
    assert.equal(accepted.placement, 'retired');
    assert.deepEqual(await warp(parent, { op: 'finish', thread: child.id }), accepted);
    assert.ok(git('rev-parse', '--verify', 'MERGE_HEAD').toString().trim());
  });

  it('wakes a watcher when a watched thread asks a question, spawns top-level siblings, and tags a delegate answer', async () => {
    await $('.status-bar').waitForExist();
    const watcher = randomUUID();
    const worker = randomUUID();
    const delegate = randomUUID();
    await create(watcher, 'Chief of staff');
    await create(worker, 'Watched worker');
    await create(delegate, 'Acting delegate');

    await send(watcher, `watch fixture ${worker}`);
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, watcher)).some(
        (item) => item.kind === 'assistant' && item.text === 'Watching.',
      ),
    );
    const subscription = (await readTranscript(invoke, watcher)).find(
      (item) => item.tool?.name === 'watch',
    );
    assert.equal(JSON.parse(subscription.tool.output).subscribed.target, worker);

    await send(worker, 'question fixture');
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, worker)).some(
        (item) => item.kind === 'question' && item.state === 'pending',
      ),
    );
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, watcher)).some(
        (item) => item.kind === 'assistant' && item.text.startsWith('Watch digest received:'),
      ),
    );
    const digest = (await readTranscript(invoke, watcher)).find((item) => item.kind === 'peer');
    assert.equal(digest.from, worker);
    assert.ok(digest.text.includes('"Watched worker"'), digest.text);
    assert.ok(digest.text.includes('is waiting for input'), digest.text);
    assert.ok(digest.text.includes('Should I implement these findings?'), digest.text);
    const received = (await readTranscript(invoke, watcher)).find(
      (item) => item.kind === 'assistant' && item.text.startsWith('Watch digest received:'),
    );
    assert.ok(received.text.includes('"kind":"watch"'), received.text);
    assert.ok(received.text.includes(worker), received.text);

    const group = await warp(watcher, { op: 'create', name: 'Attention' });
    await warp(watcher, { op: 'assign', warp: group.id });
    await act({
      action: 'set_model',
      id: watcher,
      model: 'gpt-5.5',
      effort: 'high',
      contextWindow: 1_000_000,
    });
    const beforeInvalid = (await invoke('snapshot')).threads.map((thread) => thread.id).sort();
    await assert.rejects(
      warp(watcher, {
        op: 'spawn',
        title: 'Invalid context window',
        prompt: 'peer wait caller fixture',
        context_window: 123456,
      }),
      (error) => error.message.includes('400000') && error.message.includes('1000000'),
    );
    assert.deepEqual(
      (await invoke('snapshot')).threads.map((thread) => thread.id).sort(),
      beforeInvalid,
    );
    // A reviewer retires once its report reaches the caller, and retirement
    // clears persistence; its turn is held so the spawned state can be read.
    const reviewerGate = new globalThis.URL(
      '/test/gates/sibling-reviewer',
      process.env.RIVER_PILOT_TEST_MODEL_URL,
    );
    const reviewerWaiting = async () =>
      (await (await fetch(reviewerGate, { signal: globalThis.AbortSignal.timeout(3000) })).json())
        .waiting;
    const sibling = await warp(watcher, {
      op: 'spawn',
      relationship: 'top_level',
      title: 'Top-level sibling',
      prompt: 'gated fixture sibling-reviewer',
      persistent: { tick_minutes: 5 },
      role: 'reviewer',
    });
    assert.equal(sibling.parent, null);
    await browser.waitUntil(reviewerWaiting, { timeout: 30000 });
    const spawned = await threadById(sibling.id);
    assert.equal(spawned.warp, group.id);
    assert.equal(spawned.parent, null);
    assert.equal(spawned.pinned, undefined);
    assert.deepEqual(spawned.persistent, { tickSecs: 300 });
    const first = (await readTranscript(invoke, sibling.id)).find((item) => item.kind === 'user');
    assert.ok(first.text.startsWith('Role: reviewer\n'), first.text);
    // Models are named by their provider and id (`provider/model`).
    assert.equal((await threadById(watcher)).model, 'openai/gpt-5.5');
    assert.equal(spawned.model, 'openai/gpt-6-astra');
    // With no reviewer effort set, the reviewer runs at the watcher's.
    assert.equal(spawned.effort, 'high');
    assert.equal(spawned.contextWindow, null);
    await browser.waitUntil(
      async () => {
        const reviewer = await threadById(sibling.id);
        if (reviewer.placement === 'retired') return true;
        if (await reviewerWaiting()) await fetch(reviewerGate, { method: 'POST' });
        return false;
      },
      { timeout: 30000, timeoutMsg: 'the reviewer never retired after its report' },
    );
    assert.equal((await threadById(sibling.id)).persistent, undefined);
    const child = await warp(watcher, {
      op: 'spawn',
      title: 'Child',
      prompt: 'peer wait caller fixture',
      context_window: 1_000_000,
    });
    assert.equal(child.parent, watcher);
    assert.equal(child.contextWindow, 1_000_000);
    assert.equal((await threadById(child.id)).contextWindow, 1_000_000);
    assert.equal((await threadById(child.id)).model, 'openai/gpt-5.5');
    await browser.waitUntil(async () => (await threadById(child.id)).status === 'idle');
    const childDetails = await invoke('workflow', {
      threadId: child.id,
      operation: 'details',
      input: { view: 'full' },
    });
    const childRequest = childDetails.requests.find((request) => request.id === child.requestId);
    assert.equal(childRequest.state, 'completed');
    assert.ok(childRequest.completionReplyId);
    assert.equal(childDetails.thread.delegation, 'result_ready');
    const accepted = await warp(watcher, { op: 'finish', thread: child.id });
    assert.equal(accepted.delegation, 'finished');
    assert.equal(accepted.placement, 'retired');
    assert.deepEqual(await warp(watcher, { op: 'finish', thread: child.id }), accepted);
    await assert.rejects(
      warp(watcher, {
        op: 'spawn',
        title: 'Nickname',
        prompt: 'peer wait caller fixture',
        model: 'gpt-5',
      }),
    );
    const nicknamed = await warp(watcher, {
      op: 'spawn',
      relationship: 'top_level',
      title: 'Nickname',
      prompt: 'peer wait caller fixture',
      model: 'astra',
      context_window: 1_000_000,
    });
    // `astra` matches gpt-6-astra and gpt-6.2-astra; the reviewer model's wins.
    assert.equal((await threadById(nicknamed.id)).model, 'openai/gpt-6-astra');
    assert.equal((await threadById(nicknamed.id)).contextWindow, 1_000_000);
    await browser.waitUntil(async () => {
      const details = await invoke('workflow', {
        threadId: nicknamed.id,
        operation: 'details',
        input: { view: 'full' },
      });
      return details.stats.usage?.window === 1_000_000;
    });

    const elsewhere = await warp(delegate, { op: 'create', name: 'Staff' });
    await warp(delegate, { op: 'assign', warp: elsewhere.id });
    const plain = await warp(worker, { op: 'send', thread: delegate, text: 'Status?' });
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, delegate)).some(
        (item) => item.id === plain.event && item.from === worker,
      ),
    );
    await assert.rejects(
      warp(worker, { op: 'wait', threads: [delegate] }),
      /not in (a|this thread's) warp/,
    );
    await act({ action: 'set_delegate', id: delegate, delegate: true });
    assert.equal((await threadById(delegate)).delegate, true);
    await assert.rejects(warp(delegate, { op: 'send', thread: delegate, text: 'Self.' }));
    const pending = (await readTranscript(invoke, worker)).find(
      (item) => item.kind === 'question' && item.state === 'pending',
    );
    const requested = await warp(delegate, {
      op: 'send',
      thread: worker,
      text: 'Requested while the decision is open.',
      kind: 'request',
    });
    assert.ok(requested.requestId);
    const queued = await warp(delegate, {
      op: 'send',
      thread: worker,
      text: 'Sent while the decision is open.',
    });
    assert.equal(queued.delivery, 'event');
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, worker)).some(
        (item) => item.id === queued.event && item.kind === 'peer',
      ),
    );
    const details = (threadId) =>
      invoke('workflow', { threadId, operation: 'details', input: { view: 'full' } });
    assert.ok(
      (await readTranscript(invoke, worker)).some(
        (item) => item.id === pending.id && item.state === 'pending',
      ),
    );
    await send(delegate, `delegated answer fixture ${worker}`);
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, worker)).some(
        (item) => item.kind === 'question' && item.state === 'resolved',
      ),
    );
    const question = (await readTranscript(invoke, worker)).find(
      (item) => item.kind === 'question',
    );
    assert.equal(question.from, delegate);
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, worker)).some(
        (item) => item.kind === 'user' && item.answerTo === question.id,
      ),
    );
    const answer = (await readTranscript(invoke, worker)).find(
      (item) => item.answerTo === question.id,
    );
    assert.equal(answer.from, delegate);
    assert.ok(answer.text.includes('(acts for you)'), answer.text);
    await browser.waitUntil(
      async () =>
        (await details(worker)).peerInbox.find((entry) => entry.event.id === queued.event)
          .consumed === 1,
    );
    await warp(delegate, { op: 'send', thread: worker, text: 'Cross-warp note from staff.' });
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, worker)).some(
        (item) => item.kind === 'peer' && item.text.includes('Cross-warp note from staff.'),
      ),
    );
    const note = (await readTranscript(invoke, worker)).find(
      (item) => item.kind === 'peer' && item.text.includes('Cross-warp note from staff.'),
    );
    assert.equal(note.from, delegate);
    await $(`.thread-row[data-thread="${delegate}"] .thread-delegate`).waitForExist();
    await $(`.thread-row[data-thread="${worker}"] .thread-select`).click();
    // The delegate's messages fold into spans; open them to read the sender.
    await browser.waitUntil(async () => {
      await openSpans();
      return $('.message.peer .message-reference').isExisting();
    });
    assert.equal(
      await $('.message.peer .message-reference').getText(),
      'Acting delegate (acts for you)',
    );
  });

  it('tells a scope-all watcher about a thread the user starts by hand and lists it as unwarped', async () => {
    await $('.status-bar').waitForExist();
    const watcher = randomUUID();
    await create(watcher, 'Chief of staff');
    await send(watcher, 'watch fixture all');
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, watcher)).some(
        (item) => item.kind === 'assistant' && item.text === 'Watching.',
      ),
    );
    const known = new Set((await invoke('snapshot')).threads.map((t) => t.id));
    await $('button.new-thread').click();
    await browser.waitUntil(async () =>
      (await invoke('snapshot')).threads.some((t) => !known.has(t.id)),
    );
    const fresh = (await invoke('snapshot')).threads.find((t) => !known.has(t.id));
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, watcher)).some(
        (item) => item.kind === 'assistant' && item.text.startsWith('Watch digest received:'),
      ),
    );
    const digest = (await readTranscript(invoke, watcher)).find((item) => item.kind === 'peer');
    assert.equal(digest.from, fresh.id);
    assert.ok(digest.text.includes('created in'), digest.text);
    assert.ok(digest.text.includes(fresh.cwd), digest.text);
    const listed = await warp(watcher, { op: 'list' });
    const unwarped = listed.unwarped.map((t) => t.id);
    assert.ok(unwarped.includes(fresh.id), JSON.stringify(listed));
    assert.ok(unwarped.includes(watcher), JSON.stringify(listed));
    const group = await warp(watcher, { op: 'create', name: 'Pickup' });
    await warp(watcher, { op: 'assign', thread: fresh.id, warp: group.id });
    const after = await warp(watcher, { op: 'list' });
    assert.ok(!after.unwarped.some((t) => t.id === fresh.id), JSON.stringify(after));
    assert.equal(after.warps.find((w) => w.id === group.id).threads[0].id, fresh.id);

    const byName = randomUUID();
    await create(byName, 'Warp watcher by name');
    await send(byName, 'watch fixture warp:pickup');
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, byName)).some(
        (item) => item.kind === 'assistant' && item.text === 'Watching.',
      ),
    );
    const named = (await readTranscript(invoke, byName)).find(
      (item) => item.tool?.name === 'watch',
    );
    assert.equal(JSON.parse(named.tool.output).subscribed.target, group.id);

    const brief = { title: 'Project worker', prompt: 'peer wait caller fixture' };
    await assert.rejects(
      warp(watcher, { op: 'spawn', relationship: 'top_level', warp: group.id, ...brief }),
      /acts for the user can spawn into another warp/,
    );
    await act({ action: 'set_delegate', id: watcher, delegate: true });
    await assert.rejects(
      warp(watcher, { op: 'spawn', warp: group.id, ...brief }),
      /relationship: top_level/,
    );
    const placed = await warp(watcher, {
      op: 'spawn',
      relationship: 'top_level',
      warp: 'Pickup',
      ...brief,
    });
    assert.equal(placed.parent, null);
    assert.equal((await threadById(placed.id)).warp, group.id);
    assert.equal((await threadById(watcher)).warp, null);
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, byName)).some(
        (item) => item.kind === 'assistant' && item.text.startsWith('Watch digest received:'),
      ),
    );
    const joined = (await readTranscript(invoke, byName)).find((item) => item.kind === 'peer');
    assert.equal(joined.from, placed.id);
    assert.ok(joined.text.includes('"Pickup"'), joined.text);
    const minted = await warp(watcher, {
      op: 'spawn',
      relationship: 'top_level',
      new_warp: 'Second project',
      ...brief,
    });
    const created = (await warp(watcher, { op: 'list' })).warps.find(
      (w) => w.name === 'Second project',
    );
    assert.ok(created, 'new_warp creates the warp');
    assert.equal((await threadById(minted.id)).warp, created.id);
    assert.deepEqual(
      created.threads.map((t) => t.id),
      [minted.id],
    );
  });

  it('offers state only to a delegate and lists a pending question and an unwarped thread', async () => {
    await $('.status-bar').waitForExist();
    const staff = randomUUID();
    const worker = randomUUID();
    const loner = randomUUID();
    await create(staff, 'Staff');
    await create(worker, 'Worker with a question');
    await create(loner, 'Unwarped thread');
    const group = await warp(staff, { op: 'create', name: 'Project' });
    await warp(staff, { op: 'assign', warp: group.id });
    await warp(staff, { op: 'assign', thread: worker, warp: group.id });

    await send(staff, 'state fixture');
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, staff)).some(
        (item) => item.kind === 'assistant' && item.text.startsWith('Tools:'),
      ),
    );
    const before = (await readTranscript(invoke, staff)).find(
      (item) => item.kind === 'assistant' && item.text.startsWith('Tools:'),
    );
    assert.ok(!before.text.split(', ').includes('state'), before.text);

    await send(worker, 'question fixture');
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, worker)).some(
        (item) => item.kind === 'question' && item.state === 'pending',
      ),
    );
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.find((thread) => thread.id === worker).status === 'idle',
    );
    await act({ action: 'set_delegate', id: staff, delegate: true });
    await send(staff, 'state fixture');
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, staff)).some(
        (item) => item.kind === 'assistant' && item.text.startsWith('State:'),
      ),
    );
    const call = (await readTranscript(invoke, staff)).find((item) => item.tool?.name === 'state');
    const state = JSON.parse(call.tool.output);
    const asking = state.threads.find((thread) => thread.id === worker);
    assert.equal(asking.warp, group.id);
    assert.equal(asking.status, 'idle');
    assert.equal(asking.queuePaused, undefined);
    assert.equal(asking.inboxPending, undefined);
    assert.equal(
      asking.pendingQuestion.questions[0].question,
      'Should I implement these findings?',
    );
    assert.deepEqual(asking.pendingQuestion.questions[0].options, [
      'Implement it',
      'Keep investigation only',
    ]);
    assert.ok(
      state.unwarped.some((thread) => thread.id === loner),
      JSON.stringify(state.unwarped),
    );
    assert.ok(!state.threads.some((thread) => thread.placement === 'retired'));
    const project = state.warps.find((entry) => entry.id === group.id);
    assert.equal(project.counts.waiting, 1);

    await send(staff, `state fixture ${JSON.stringify({ filter: { needsHuman: true } })}`);
    await browser.waitUntil(async () => {
      const calls = (await readTranscript(invoke, staff)).filter(
        (item) => item.tool?.name === 'state',
      );
      return calls.length === 2 && calls[1].tool.output !== undefined;
    });
    const narrowed = JSON.parse(
      (await readTranscript(invoke, staff)).filter((item) => item.tool?.name === 'state').at(-1)
        .tool.output,
    );
    assert.deepEqual(
      narrowed.threads.map((thread) => thread.id),
      [worker],
    );
  });

  it('loads the chief-of-staff skill from a /chief-of-staff message', async () => {
    await $('.status-bar').waitForExist();
    const id = randomUUID();
    await create(id, 'Chief of staff setup');
    const { skills } = await invoke('backend', { method: 'context', params: { threadId: id } });
    for (const name of ['chief-of-staff', 'warp-captain', 'ship']) {
      assert.ok(
        skills.some((skill) => skill.name === name && skill.path === `river-pilot://skills/${name}`),
        name,
      );
    }
    await send(id, '/chief-of-staff');
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, id)).some(
        (item) => item.kind === 'assistant' && item.text === 'Chief of staff loaded.',
      ),
    );
    const loaded = (await readTranscript(invoke, id)).find(
      (item) => item.tool?.name === 'skill_use',
    );
    assert.ok(loaded.tool.output.includes('# Chief of Staff'), loaded.tool.output);
    assert.ok(loaded.tool.output.includes('Follow the escalation policy'), loaded.tool.output);
  });
});
