import { beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import {
  dismissSubmission,
  followOutbox,
  loadOutbox,
  oneSendAtATime,
  outboxSnapshot,
  pendingSends,
  submissionSettled,
  submit,
} from '../src/outbox';

import { NotCreated, confirm, forget, hold, refuse } from '../src/provisional';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }));

type Handler = (event: { payload: unknown }) => void;
let publish: Handler = () => {};

const stored = (
  id: string,
  threadId: string,
  state: 'waiting' | 'delivering' | 'failed' = 'waiting',
) => ({
  id,
  host: 'vm',
  threadId,
  prompt: `message ${id}`,
  skills: [],
  attachments: [],
  delivery: 'queue' as const,
  createdAt: '2026-11-01T22:40:00.000Z',
  state,
});

beforeEach(() => {
  vi.mocked(invoke).mockReset();
  vi.mocked(listen).mockImplementation(async (_event, handler) => {
    publish = handler as Handler;
    return () => {};
  });
});

describe('outbox', () => {
  it('lets a change published while the snapshot was read supersede the snapshot', async () => {
    const thread = crypto.randomUUID();
    await followOutbox();
    publish({ payload: { kind: 'outbox', pending: [] } });
    loadOutbox([stored('stale', thread)]);
    expect(outboxSnapshot(thread)).toEqual([]);
    publish({ payload: { kind: 'outbox', pending: [stored('fresh', thread, 'delivering')] } });
    expect(outboxSnapshot(thread).map((send) => [send.item.id, send.state])).toEqual([
      ['fresh', 'delivering'],
    ]);
  });

  it('drops the optimistic row when the outbox cannot take a message', async () => {
    const threadId = crypto.randomUUID();
    const submission = {
      id: crypto.randomUUID(),
      threadId,
      prompt: 'still in the composer',
      skills: [],
      attachments: [],
      delivery: 'queue' as const,
    };
    vi.mocked(invoke).mockRejectedValueOnce(new Error('disk full'));
    const pending = submit(submission, 7);
    expect(outboxSnapshot(threadId).map((send) => send.state)).toEqual(['saving']);
    await expect(pending).rejects.toThrow('disk full');
    expect(outboxSnapshot(threadId)).toEqual([]);
  });

  it('shows a message for a thread its host has not confirmed at once, and saves it once confirmed', async () => {
    const threadId = crypto.randomUUID();
    hold(threadId);
    vi.mocked(invoke).mockResolvedValue(undefined);
    const pending = submit(
      { id: 'early', threadId, prompt: 'first', skills: [], attachments: [], delivery: 'steer' },
      3,
    );
    await Promise.resolve();
    expect(outboxSnapshot(threadId).map((send) => send.state)).toEqual(['saving']);
    expect(invoke).not.toHaveBeenCalled();
    confirm(threadId);
    await pending;
    expect(invoke).toHaveBeenCalledWith('compose_send', {
      message: expect.objectContaining({ id: 'early', threadId }),
      clearedRev: 3,
    });
  });

  it('never saves a message for a thread its host refused to create', async () => {
    const threadId = crypto.randomUUID();
    hold(threadId);
    const pending = submit(
      { id: 'lost', threadId, prompt: 'kept', skills: [], attachments: [], delivery: 'steer' },
      4,
    );
    refuse(threadId, new Error('no such folder'));
    await expect(pending).rejects.toBeInstanceOf(NotCreated);
    expect(invoke).not.toHaveBeenCalled();
    expect(outboxSnapshot(threadId)).toEqual([]);
    // A later send fails the same way, until the window forgets the thread.
    await expect(
      submit(
        { id: 'again', threadId, prompt: 'kept', skills: [], attachments: [], delivery: 'steer' },
        5,
      ),
    ).rejects.toBeInstanceOf(NotCreated);
    forget(threadId);
  });

  it('dismisses a failed message through the store', async () => {
    vi.mocked(invoke).mockResolvedValueOnce(null);
    await dismissSubmission('m');
    expect(invoke).toHaveBeenCalledWith('compose_dismiss', { id: 'm' });
  });
});

describe('send order', () => {
  const at = (id: string, createdAt: string) => ({ ...stored(id, thread), createdAt });
  const thread = crypto.randomUUID();
  const ids = (sends: { item: { id: string } }[]) => sends.map((send) => send.item.id);

  it('keeps a send the outbox dropped before its delivered event arrived', async () => {
    await followOutbox();
    const own = crypto.randomUUID();
    const one = {
      ...at('raced', '2026-11-05T21:00:01.000Z'),
      threadId: own,
      state: 'delivering' as const,
    };
    const two = {
      ...at('later', '2026-11-05T21:00:02.000Z'),
      threadId: own,
      state: 'delivering' as const,
    };
    publish({ payload: { kind: 'outbox', pending: [one, two] } });
    publish({ payload: { kind: 'outbox', pending: [two] } });
    expect(outboxSnapshot(own).map((send) => [send.item.id, send.state])).toEqual([
      ['raced', 'delivered'],
      ['later', 'delivering'],
    ]);
    publish({ payload: { kind: 'delivered', id: 'raced', threadId: own } });
    expect(ids(outboxSnapshot(own))).toEqual(['raced', 'later']);
  });

  it('keeps a delivered message ahead of a later one still delivering', async () => {
    await followOutbox();
    publish({
      payload: {
        kind: 'outbox',
        pending: [
          { ...at('one', '2026-11-05T21:00:01.000Z'), state: 'delivering' },
          { ...at('two', '2026-11-05T21:00:02.000Z'), state: 'delivering' },
        ],
      },
    });
    publish({ payload: { kind: 'delivered', id: 'one', threadId: thread } });
    expect(ids(outboxSnapshot(thread))).toEqual(['one', 'two']);
  });

  const queue = (id: string) => ({
    id,
    threadId: thread,
    prompt: id,
    skills: [],
    attachments: [],
    state: 'queued' as const,
  });
  const sent = (id: string, state: 'delivering' | 'delivered' = 'delivered') => ({
    item: { id, threadId: thread, kind: 'user' as const, state: 'complete' as const, text: id },
    state,
    delivery: 'queue' as const,
  });
  const none = new Set<string>();

  it('draws a send the host lists from its queue row, once, in the host order', () => {
    const swapped = pendingSends([queue('one'), queue('two')], [sent('one', 'delivering')], none);
    expect(ids(swapped)).toEqual(['one', 'two']);
    expect(ids(pendingSends([queue('one')], [sent('one')], none))).toEqual(['one']);
  });

  it('keeps a message that bypassed the outbox in the host order', () => {
    const host = [queue('composer'), queue('plan comment')];
    expect(ids(pendingSends(host, [sent('composer')], none))).toEqual(['composer', 'plan comment']);
  });

  it('keeps a send that left the queue before its item arrived in its place among the queue rows', async () => {
    await followOutbox();
    publish({
      payload: {
        kind: 'outbox',
        pending: [
          { ...at('first', '2026-11-05T22:00:01.000Z'), state: 'delivering' },
          { ...at('second', '2026-11-05T22:00:02.000Z'), state: 'delivering' },
        ],
      },
    });
    // The host took the first off its queue and still lists the second.
    expect(ids(pendingSends([queue('second')], [sent('first'), sent('second')], none))).toEqual([
      'first',
      'second',
    ]);
    // A row the window did not send keeps the host's order.
    expect(ids(pendingSends([queue('other'), queue('second')], [sent('first')], none))).toEqual([
      'other',
      'first',
      'second',
    ]);
  });

  it('puts sends the host does not list yet after its queue', () => {
    const later = pendingSends([queue('listed')], [sent('later', 'delivering')], none);
    expect(ids(later)).toEqual(['listed', 'later']);
    expect(ids(pendingSends([queue('done')], [sent('done')], new Set(['done'])))).toEqual([]);
  });
});

describe('oneSendAtATime', () => {
  /** A composer and a send that, like submitComposer, saves its text and then clears it. */
  const composer = (text: string) => {
    const state = { text, sent: [] as string[], saves: [] as (() => void)[], fail: false };
    const send = async () => {
      const prompt = state.text;
      if (!prompt) return;
      await new Promise<void>((resolve, reject) =>
        state.saves.push(() => (state.fail ? reject(new Error('disk full')) : resolve())),
      );
      state.sent.push(prompt);
      if (state.text === prompt) state.text = '';
    };
    return { state, send };
  };
  const flush = () => new Promise((resolve) => setTimeout(resolve));

  it('sends text entered while the previous send was saving, once that save lands', async () => {
    const thread = crypto.randomUUID();
    const { state, send } = composer('queued feature A');
    const first = oneSendAtATime(thread, send);
    state.text = 'queued feature B';
    const second = oneSendAtATime(thread, send);
    await flush();
    expect(state.saves).toHaveLength(1);
    state.saves.shift()!();
    await first;
    await flush();
    expect(state.saves).toHaveLength(1);
    state.saves.shift()!();
    await second;
    expect(state.sent).toEqual(['queued feature A', 'queued feature B']);
    expect(state.text).toBe('');
  });

  it('never sends the same text twice when Send is pressed again during the save', async () => {
    const thread = crypto.randomUUID();
    const { state, send } = composer('once');
    const presses = [oneSendAtATime(thread, send), oneSendAtATime(thread, send)];
    presses.push(oneSendAtATime(thread, send));
    await flush();
    state.saves.shift()!();
    await Promise.all(presses);
    expect(state.sent).toEqual(['once']);
    expect(state.saves).toHaveLength(0);
  });

  it('holds a file attached while a Send waits behind another until that Send is done', async () => {
    const thread = crypto.randomUUID();
    const { state, send } = composer('first');
    const first = oneSendAtATime(thread, send);
    state.text = 'second';
    const second = oneSendAtATime(thread, send);
    let attached = false;
    const attaching = submissionSettled(thread).then(() => (attached = true));
    await flush();
    state.saves.shift()!();
    await first;
    await flush();
    expect(attached).toBe(false);
    state.saves.shift()!();
    await second;
    await attaching;
    expect(attached).toBe(true);
    expect(state.sent).toEqual(['first', 'second']);
  });

  it('runs no follow-up after a failed save, so the failure stays on screen with its text', async () => {
    const thread = crypto.randomUUID();
    const { state, send } = composer('unsaved');
    state.fail = true;
    const first = oneSendAtATime(thread, send);
    const second = oneSendAtATime(thread, send);
    await flush();
    state.saves.shift()!();
    await expect(first).rejects.toThrow('disk full');
    await second;
    expect(state.saves).toHaveLength(0);
    expect(state.text).toBe('unsaved');
  });
});
