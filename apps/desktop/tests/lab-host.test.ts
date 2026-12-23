// @vitest-environment jsdom
import { invoke } from '@tauri-apps/api/core';
import { clearMocks } from '@tauri-apps/api/mocks';
import { afterEach, assert, expect, test } from 'vitest';
import { inboxCounts } from '../src/destinations';
import type { FileDocument, FilePreview } from '../src/fileBuffer';
import recorded from '../src/lab/fixtures/tidewatch.json';
import { installHost } from '../src/lab/host';
import { applyBatch, emptyRows, type Batch } from '../src/rows';
import { scenes } from '../src/lab/scenes';
import { PR_GROUPS, prGroup, prSegments } from '../src/prGroups';
import type { PrIndex } from '../src/prIndex';
import type { Artifact, NeedsHuman, Thread } from '../src/types';
import type { WorkReport } from '../src/workLog';

afterEach(() => clearMocks());

test('a scene answers the calls the window starts from', async () => {
  const report = installHost(scenes.threads);
  const snapshot = await invoke<{ threads: { id: string }[] }>('snapshot');
  const [first] = snapshot.threads;
  expect(snapshot.threads).toHaveLength(4);
  await expect(invoke('rows')).resolves.toMatchObject({ entries: expect.any(Array) });
  await expect(
    invoke('transcript_page', { threadId: first.id, before: null }),
  ).resolves.toMatchObject({ threadId: first.id });
  await expect(
    invoke('workflow', { threadId: first.id, operation: 'details', input: {} }),
  ).resolves.toMatchObject({ stats: expect.any(Object) });
  expect([...report.unanswered]).toEqual([]);
});

test('the composer scene answers what the plan strip and file completion read', async () => {
  const report = installHost(scenes.composer);
  const id = scenes.composer.selected;
  const details = await invoke<{ artifacts: { id: string }[] }>('workflow', {
    threadId: id,
    operation: 'details',
    input: {},
  });
  const [plan] = details.artifacts;
  await expect(
    invoke('workflow', { threadId: '', operation: 'plan', input: { id: plan.id } }),
  ).resolves.toMatchObject({ id: plan.id, threadId: id, todos: expect.any(Array) });
  await expect(invoke('list_workspace_files', { cwd: 'any' })).resolves.toEqual(
    expect.arrayContaining(['src/format.js']),
  );
  const { threads } = await invoke<{ threads: { id: string; status: string }[] }>('snapshot');
  expect(threads.find((thread) => thread.id === id)?.status).toBe('running');
  expect([...report.unanswered]).toEqual([]);
});

test('Quick Open previews, watches and saves the selected sample file', async () => {
  const report = installHost(scenes['quick-open']);
  const cwd = '/sample';
  const files = await invoke<string[]>('list_workspace_files', { cwd });
  expect(files.length).toBeGreaterThan(0);
  for (const path of files) {
    const preview = await invoke<FilePreview>('preview_document', { cwd, path });
    assert(preview.kind === 'text');
    const args = { cwd, path: `${cwd}/${path}` };
    expect(preview.document.path).toBe(args.path);
    await expect(invoke('watch_document', args)).resolves.toEqual(preview.document);
    const content = `${preview.document.content}\n`;
    const { document } = await invoke<{ document: FileDocument }>('write_document', {
      ...args,
      content,
      hash: preview.document.hash,
    });
    expect(document.hash).not.toBe(preview.document.hash);
    expect(document.content).toBe(content);
    await expect(invoke('read_document', { cwd, path })).resolves.toEqual(document);
  }
  expect([...report.unanswered]).toEqual([]);
});

test.each(['plan', 'brief'] as const)('%s edits survive later reads', async (kind) => {
  const report = installHost(scenes[kind]);
  const threadId = scenes[kind].selected;
  const read = () => invoke<Artifact>('workflow', { operation: 'plan', threadId: '' });
  const update = (previous: Artifact, changes: object) =>
    invoke<Artifact>('workflow', {
      threadId,
      operation: kind === 'plan' ? 'update_plan' : 'update_note',
      input: { id: previous.id, revision: previous.revision, ...changes },
    });
  const original = await read();
  const renamed = await update(original, { name: 'Revised comparison' });
  let latest = renamed;
  if (kind === 'plan') {
    for (const index of [0, 1]) {
      const todos = latest.todos!.map((task, i) =>
        i === index
          ? { ...task, status: task.status === 'completed' ? 'pending' : 'completed' }
          : task,
      );
      latest = await update(latest, { todos });
      expect(latest.todos).toEqual(todos);
    }
  } else {
    latest = await update(renamed, { plan: 'New observations', overview: 'New summary' });
    expect(latest).toMatchObject({ text: 'New observations', summary: 'New summary' });
  }
  expect(latest.title).toBe('Revised comparison');
  expect(latest.revision).toBe(original.revision + (kind === 'plan' ? 3 : 2));
  await expect(read()).resolves.toEqual(latest);
  await expect(invoke('workflow', { operation: 'plans', threadId: '' })).resolves.toEqual({
    plans: [latest],
  });
  await expect(invoke('workflow', { operation: 'details', threadId })).resolves.toMatchObject({
    artifacts: [latest],
  });
  expect([...report.unanswered]).toEqual([]);
});

test('the destinations scene answers what each destination reads', async () => {
  const report = installHost(scenes.destinations);
  const snapshot = await invoke<{ needsHuman: NeedsHuman[] }>('snapshot');
  expect(inboxCounts(snapshot.needsHuman)).toEqual({ waiting: 2, other: 1 });
  for (const operation of ['activity', 'status_activity', 'pr_index'])
    await expect(invoke('workflow', { threadId: '', operation, input: {} })).resolves.toEqual(
      expect.any(Object),
    );
  expect([...report.unanswered]).toEqual([]);
});

test('the inbox scene holds the open item behind each question and approval', async () => {
  installHost(scenes.inbox);
  const { needsHuman } = await invoke<{ needsHuman: NeedsHuman[] }>('snapshot');
  const { rows } = applyBatch(emptyRows, await invoke<Batch>('rows'));
  const waiting = needsHuman.filter((need) => need.kind === 'question' || need.kind === 'approval');
  expect(waiting).toHaveLength(2);
  for (const need of waiting)
    expect(rows.items.get(`${need.threadId}\0${need.itemId}`)).toMatchObject({
      kind: need.kind,
      state: 'pending',
    });
});

test('the pull requests scene shows every group and a thread in each live state', async () => {
  for (const name of ['pull-requests'] as const) {
    const report = installHost(scenes[name]);
    const index = await invoke<PrIndex>('workflow', {
      threadId: '',
      operation: 'pr_index',
      input: {},
    });
    const open = index.prs.filter((pr) => pr.state === 'OPEN');
    expect(new Set(open.map(prGroup))).toEqual(new Set(PR_GROUPS.map((group) => group.id)));
    expect(prSegments(index.prs).map((segment) => segment.state)).toEqual(['OPEN', 'MERGED']);
    const rows = await invoke<Batch>('rows');
    const statuses = rows.entries.flatMap((entry) =>
      entry.tbl === 'threads' && entry.row ? [(entry.row.body as Thread).status] : [],
    );
    expect(new Set(statuses)).toEqual(new Set(['idle', 'running', 'waiting']));
    expect([...report.unanswered]).toEqual([]);
    clearMocks();
  }
});

test("the setup scenes hold what the setup wizard's pictures show", async () => {
  // The warps: a team's fourteen threads in three, eight of them at work, and none of the
  // sample project's.
  let report = installHost(scenes['setup-warp']);
  const { threads } = await invoke<{ threads: Thread[] }>('snapshot');
  expect(threads).toHaveLength(14);
  expect(new Set(threads.map((thread) => thread.warp))).toEqual(
    new Set(['warp-pretraining', 'warp-evals', 'warp-data']),
  );
  expect(threads.filter((thread) => thread.status === 'running')).toHaveLength(8);
  expect(scenes['setup-warp'].selected).toBeNull();
  expect([...report.unanswered]).toEqual([]);
  clearMocks();
  const ids = new Set(threads.map((thread) => thread.id));

  // History: the team's own results, and one merge among them.
  report = installHost(scenes['setup-history']);
  const work = await invoke<WorkReport>('workflow', {
    threadId: '',
    operation: 'activity',
    input: {},
  });
  expect(work.outcomes).toHaveLength(6);
  expect(work.merges).toHaveLength(1);
  for (const result of [...work.outcomes, ...work.merges, ...work.planned])
    expect(ids.has(result.threadId)).toBe(true);
  expect([...report.unanswered]).toEqual([]);
  clearMocks();

  // The Inbox: the open item behind its question and its approval.
  installHost(scenes['setup-inbox']);
  const { needsHuman } = await invoke<{ needsHuman: NeedsHuman[] }>('snapshot');
  const { rows } = applyBatch(emptyRows, await invoke<Batch>('rows'));
  expect(inboxCounts(needsHuman)).toEqual({ waiting: 2, other: 5 });
  for (const need of needsHuman.filter((each) => each.kind !== 'decision' && each.itemId))
    expect(rows.items.get(`${need.threadId}\0${need.itemId}`)).toMatchObject({
      kind: need.kind,
      state: 'pending',
    });
  for (const need of needsHuman) expect(ids.has(need.threadId)).toBe(true);
  clearMocks();

  // Pull requests: one in every group, the first ready to merge with every check passed.
  report = installHost(scenes['setup-prs']);
  const index = await invoke<PrIndex>('workflow', {
    threadId: '',
    operation: 'pr_index',
    input: {},
  });
  const open = index.prs.filter((pr) => pr.state === 'OPEN');
  expect(new Set(open.map(prGroup))).toEqual(new Set(PR_GROUPS.map((group) => group.id)));
  expect(index.prs[0]).toMatchObject({ readyToMerge: true, reviewDecision: 'APPROVED' });
  expect(index.prs[0].checkDetails?.map((check) => check.state)).toEqual([
    'passed',
    'passed',
    'passed',
  ]);
  for (const pr of index.prs) expect(ids.has(pr.threadId)).toBe(true);
  expect([...report.unanswered]).toEqual([]);
});

test('the connect-choice scene has nothing set up: a first-run sign-in to offer and a check that fails', async () => {
  installHost(scenes['connect-choice']);
  const presets = await invoke<{ name: string; firstRun?: boolean; signIn?: string }[]>('backend', {
    method: 'provider_presets',
    params: {},
  });
  expect(
    presets.filter((preset) => preset.firstRun && preset.signIn).map((preset) => preset.name),
  ).toEqual(['Example']);
  const { config } = await invoke<{ config: { providers: unknown[] } }>('snapshot');
  expect(config.providers).toEqual([]);
  // A failure the scene records for a backend call is thrown again, as a thread's own is.
  await expect(invoke('backend', { method: 'welcome_connectivity', params: {} })).rejects.toThrow(
    'No provider is ready',
  );
});

test("the changes scene answers the open thread's diff from a daemon that reads one", async () => {
  const report = installHost(scenes.changes);
  const attach = await invoke<{ daemon: { capabilities: string[] } }>('backend', {
    method: 'attach',
    params: {},
  });
  expect(attach.daemon.capabilities).toContain('thread_diff');
  const { threads } = await invoke<{ threads: { id: string; document: string }[] }>('snapshot');
  const open = threads.find((thread) => thread.document === 'changes')!;
  expect(open.id).toBe(scenes.changes.selected);
  await expect(
    invoke('workflow', { threadId: open.id, operation: 'thread_diff', input: {} }),
  ).resolves.toMatchObject({ state: 'ready', files: expect.any(Array) });
  expect([...report.unanswered]).toEqual([]);
});

test('a call no scene answers is reported, not thrown', async () => {
  const report = installHost(scenes.empty);
  await expect(invoke('backend', { method: 'no_such_read', params: {} })).resolves.toBeNull();
  await expect(invoke('no_such_command')).resolves.toBeNull();
  expect([...report.unanswered.keys()]).toEqual(['backend no_such_read', 'no_such_command']);
});

test('the lab window cannot blur what is behind it, so the chrome stays solid there', async () => {
  installHost(scenes.threads);
  await expect(invoke('plugin:window|set_effects', { value: null })).rejects.toThrow();
  await expect(invoke('plugin:window|set_theme', { value: 'dark' })).resolves.toBeNull();
});

test('writes are accepted and dropped', async () => {
  const report = installHost(scenes.threads);
  await expect(
    invoke('act', { action: { action: 'select_thread', id: null } }),
  ).resolves.toBeNull();
  await expect(
    invoke('workflow', { threadId: 'any', operation: 'refresh_prs', input: {} }),
  ).resolves.toBeNull();
  expect(report.unanswered.size).toBe(0);
});

test('a failure the host recorded is thrown again', async () => {
  installHost(scenes.threads);
  const { threads } = await invoke<{ threads: { id: string }[] }>('snapshot');
  const [thread] = threads;
  await expect(
    invoke('workflow', { threadId: thread.id, operation: 'thread_instructions', input: {} }),
  ).rejects.toThrow('no instructions file');
});

test('the recording names no person, home folder, or private host', () => {
  const text = JSON.stringify(recorded);
  // Each check compares what it found, so a failure prints the leak and not the whole file.
  const found = (pattern: RegExp) => [...new Set(text.match(pattern) ?? [])];
  expect(found(/\/Users\/[^/"\\]+/g)).toEqual(['/Users/dev']);
  expect(found(/[\w.+-]+@[\w-]+\.(?:com|ai|net|org|io)\b/g)).toEqual([]);
  expect(found(/[\w.-]+\.ts\.net/g)).toEqual([]);
  expect(found(/"login":\s*"[^"]*"/g)).toEqual([]);
});

test('the phones scenes answer everything Settings → Phones reads', async () => {
  for (const name of [
    'phones',
    'phones-allow',
    'phones-leaked',
    'phones-moving',
    'phones-move-now',
  ] as const) {
    const report = installHost(scenes[name]);
    for (const method of ['phones', 'phone_addresses', 'phone_pair', 'phone_pair_state'])
      await expect(invoke('backend', { method, params: {} }), `${name} ${method}`).resolves.toEqual(
        expect.any(Object),
      );
    const { config } = await invoke<{ config: { connections?: unknown; phones?: unknown } }>(
      'snapshot',
    );
    if (name === 'phones-moving' || name === 'phones-move-now') {
      expect(config.connections, name).toBeNull();
      expect(config.phones, name).toMatchObject({ enabled: true });
      expect((config as { phonesMoving?: unknown }).phonesMoving, name).toBe(
        'sams-mac.tail1234.ts.net',
      );
    } else expect(config.connections, name).toMatchObject({ phones: true, relays: 'public' });
    expect([...report.unanswered], name).toEqual([]);
    clearMocks();
  }
});
