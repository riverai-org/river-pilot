import { beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { act, backend, saveThread, workflow } from '../src/api';
import {
  Cancelled,
  NotCreated,
  actionFailure,
  cancelled,
  confirm,
  confirmed,
  confirmedAction,
  confirmedAll,
  confirmedLatest,
  forget,
  hold,
  hostInvoke,
  notCreated,
  refuse,
  waitCount,
} from '../src/provisional';

import type { Action } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => ({})) }));

const sent = () => vi.mocked(invoke).mock.calls.map(([command]) => command);

beforeEach(() => vi.mocked(invoke).mockClear());

/** The owner of the waits these tests start that nothing gives up. */
const owner = new AbortController().signal;

it('sends nothing naming a thread its host has not confirmed, however the call names it', async () => {
  const id = crypto.randomUUID();
  hold(id);
  const calls = [
    act({ action: 'select_thread', id }),
    saveThread({ id, scroll: 120 }),
    act({ action: 'memory', op: { op: 'preview', thread: id } }),
    workflow(id, 'details'),
    workflow(id, 'export'),
    backend('daily_moments', { thread: id }),
    backend('context', { threadId: id }),
    hostInvoke('transcript_page', { threadId: id }),
    hostInvoke('pull', { call: 'turns', args: { threadId: id, limitRows: 20 } }),
    hostInvoke('pull', { call: 'turns', args: { threadIds: ['other', id], limitRows: 20 } }),
    hostInvoke('compose_send', { message: { id: 'm', threadId: id }, clearedRev: 1 }),
  ];
  for (const call of calls) await expect(call).rejects.toBeInstanceOf(NotCreated);
  expect(sent()).toEqual([]);
  // Its create, its draft on this machine, and calls for other threads go.
  await workflow(id, 'create', { title: 'New thread' });
  await hostInvoke('compose_save_draft', { draft: { threadId: id, text: 'typed', rev: 1 } });
  await act({ action: 'select_thread', id: 'confirmed-thread' });
  expect(sent()).toEqual(['workflow', 'compose_save_draft', 'act']);

  confirm(id);
  await act({ action: 'select_thread', id });
  expect(sent()).toHaveLength(4);
});

it('keeps a thread its host refused, or the window dropped, dead until its host confirms it', async () => {
  const refused = crypto.randomUUID();
  const dropped = crypto.randomUUID();
  hold(refused);
  hold(dropped);
  const waiting = confirmed(dropped, owner);
  refuse(refused, new Error('no such folder'));
  forget(dropped);
  // Forgetting a refused thread, as Discard does, leaves it dead too.
  forget(refused);
  await expect(waiting).rejects.toBeInstanceOf(NotCreated);
  await expect(confirmed(refused, owner)).rejects.toBeInstanceOf(NotCreated);
  await expect(saveThread({ id: refused, scroll: 1 })).rejects.toBeInstanceOf(NotCreated);
  await expect(saveThread({ id: dropped, scroll: 1 })).rejects.toBeInstanceOf(NotCreated);
  expect(sent()).toEqual([]);
  // A row its host sends later for the dropped one is an ordinary thread.
  confirm(dropped);
  await expect(confirmed(dropped, owner)).resolves.toBeUndefined();
  await saveThread({ id: dropped, scroll: 1 });
  expect(sent()).toEqual(['act']);
});

it('tells a dropped call from a failure, however it is wrapped', () => {
  const dropped = new NotCreated('t');
  expect(notCreated(dropped)).toBe(true);
  expect(notCreated(new Error('Could not copy', { cause: dropped }))).toBe(true);
  expect(notCreated(new Error('no such folder'))).toBe(false);
  expect(notCreated('Thread t was not created')).toBe(false);
});

it('refuses a warp created with a thread its host has not confirmed', async () => {
  const id = crypto.randomUUID();
  hold(id);
  await expect(
    act({ action: 'create_warp', name: 'new warp', threads: [id] }),
  ).rejects.toBeInstanceOf(NotCreated);
  expect(sent()).toEqual([]);
});

it('refuses a warp moved before a thread its host has not confirmed', async () => {
  const id = crypto.randomUUID();
  hold(id);
  await expect(
    act({ action: 'move_warp', warp: 'existing-warp', placement: 'active', before: id }),
  ).rejects.toBeInstanceOf(NotCreated);
  expect(sent()).toEqual([]);
});

it('reads only the fields that name threads, never free text', async () => {
  const id = crypto.randomUUID();
  hold(id);
  // A message, a setting or a title that holds a thread's id names no thread.
  const message = { id: 'm', threadId: 'other', prompt: `Look at ${id}`, delivery: 'steer' };
  await hostInvoke('compose_send', { message, clearedRev: 1 });
  await act({ action: 'set_config', patch: { pinned: [id] } });
  await act({ action: 'set_title', id: 'other', title: id });
  expect(sent()).toEqual(['compose_send', 'act', 'act']);
  // The fields that do are read wherever the registry puts them.
  await expect(
    workflow('other', 'create', { title: 'New thread', projectOf: id }),
  ).rejects.toBeInstanceOf(NotCreated);
  await expect(
    act({ action: 'memory', op: { op: 'approve', sourceThread: id, text: 'x', kind: 'rule' } }),
  ).rejects.toBeInstanceOf(NotCreated);
  await expect(
    hostInvoke('act', { action: { action: 'set_reports_to', id: 'other', thread: id } }),
  ).rejects.toBeInstanceOf(NotCreated);
  expect(sent()).toEqual(['compose_send', 'act', 'act']);
  confirm(id);
});

it('sends a large message that names no unconfirmed thread whole', async () => {
  const id = crypto.randomUUID();
  hold(id);
  const prompt = 'x'.repeat(1 << 20);
  const attachments = Array.from({ length: 5_000 }, (_, index) => ({
    path: `/tmp/file-${index}.png`,
    name: `file-${index}.png`,
  }));
  const message = { id: 'm', threadId: 'other', prompt, attachments, delivery: 'steer' };
  await hostInvoke('compose_send', { message, clearedRev: 1 });
  expect(vi.mocked(invoke)).toHaveBeenCalledWith('compose_send', { message, clearedRev: 1 });
  confirm(id);
});

it('holds an action the user asked for until the host has every thread it names', async () => {
  const first = crypto.randomUUID();
  const second = crypto.randomUUID();
  hold(first);
  hold(second);
  const move: Action = { action: 'move_warp', warp: 'w', placement: 'active', before: first };
  const create: Action = { action: 'create_warp', name: 'pair', threads: [first, second] };
  const moved = confirmedAction(move, owner).then(() => act(move));
  const created = confirmedAction(create, owner).then(() => act(create));
  await Promise.resolve();
  expect(sent()).toEqual([]);
  confirm(first);
  await moved;
  expect(sent()).toEqual(['act']);
  // The new warp waits for its second thread too.
  await Promise.resolve();
  expect(sent()).toEqual(['act']);
  confirm(second);
  await created;
  expect(
    vi
      .mocked(invoke)
      .mock.calls.map(([, args]) => (args as { action: { action: string } }).action.action),
  ).toEqual(['move_warp', 'create_warp']);
  // Naming nothing unconfirmed, it goes at once.
  await expect(
    confirmedAction({ action: 'select_thread', id: 'confirmed' }, owner),
  ).resolves.toBeUndefined();
});

it('says in words why an action on a thread its host refused cannot be done', async () => {
  const id = crypto.randomUUID();
  hold(id);
  refuse(id, new Error('no such folder'));
  const failure = await confirmedAll([id], owner).catch((error: unknown) => error);
  expect(failure).toBeInstanceOf(NotCreated);
  expect(actionFailure(failure)).toBe(
    'River Pilot couldn’t create this thread, so this can’t be done for it.',
  );
  expect(actionFailure(new Error('disk full'))).toBe('Error: disk full');
});

it('drops a wait whose owner gives up, and keeps the create for the rest', async () => {
  const id = crypto.randomUUID();
  hold(id);
  const giver = new AbortController();
  const dropped = confirmed(id, giver.signal);
  const kept = confirmed(id, new AbortController().signal);
  expect(waitCount()).toBe(2);
  giver.abort();
  expect(waitCount()).toBe(1);
  const failure = await dropped.catch((error: unknown) => error);
  expect(failure).toBeInstanceOf(Cancelled);
  expect(cancelled(failure)).toBe(true);
  expect(notCreated(failure)).toBe(false);
  // An owner that has given up already waits for nothing.
  await expect(confirmed(id, giver.signal)).rejects.toBeInstanceOf(Cancelled);
  expect(waitCount()).toBe(1);
  confirm(id);
  await expect(kept).resolves.toBeUndefined();
  expect(waitCount()).toBe(0);
});

it('settles every wait when the thread is discarded, leaving none', async () => {
  const id = crypto.randomUUID();
  hold(id);
  const waits = [confirmed(id, owner), confirmed(id, new AbortController().signal)];
  expect(waitCount()).toBe(2);
  forget(id);
  expect(waitCount()).toBe(0);
  for (const wait of waits) await expect(wait).rejects.toBeInstanceOf(NotCreated);
});

it('takes no wait without an owner', () => {
  // Each call below fails to type-check: a wait without an owner's signal is
  // a wait nothing ends. If one compiles, tsc fails on its unused directive.
  const never = () => {
    // @ts-expect-error A wait needs its owner's signal.
    void confirmed('thread');
    // @ts-expect-error Not even a null one.
    void confirmed('thread', null);
    // @ts-expect-error Waiting for several threads needs an owner too.
    void confirmedAll(['thread']);
    // @ts-expect-error So does an action's wait.
    void confirmedAction({ action: 'select_thread', id: 'thread' });
    // @ts-expect-error And a one-shot action's.
    void confirmedLatest('copy', ['thread']);
  };
  expect(never).toBeTypeOf('function');
});
