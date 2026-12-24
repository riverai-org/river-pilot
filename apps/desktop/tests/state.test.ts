import { describe, expect, it } from 'vitest';
import {
  applyEvent,
  applyIntent,
  shareMoveOrder,
  applyQueuedMove,
  shareWarpOrder,
  refuseMoveOrder,
  settledMoveOrder,
  applyMetadataEvent,
  COMMAND_FOR_MS,
  commandOf,
  hideClosing,
  hideDismissedAlerts,
  pruneDismissedAlerts,
  type Intent,
  isRepeated,
  isLocalAction,
  loadDeferred,
  newlyUnconfirmed,
  reapplyPending,
  receiveAnswer,
  receiveRow,
  refusalNote,
  refuse,
  repeatable,
  resendable,
  revertIntent,
  rowIncludes,
  saveDeferred,
  sendsCommand,
  settleWithoutHubRev,
  showingHost,
  unansweredThreads,
  unconfirmedThreads,
  writtenRev,
} from '../src/state';
import type { Item, RuntimeEvent, Snapshot, Thread } from '../src/types';

const thread = (id: string): Thread => ({
  id,
  title: id,
  cwd: '/tmp',
  model: '',
  effort: '',
  window: 0,
  contextWindow: null,
  instructions: '',
  placement: 'active',
  hold: '',
  unread: false,
  untitled: false,
  queuePaused: false,
  warp: null,
  position: 0,
  draft: '',
  document: '',
  scroll: 0,
  status: 'running',
});

describe('active tool metadata', () => {
  const tool = (threadId: string, state: Item['state'] = 'pending'): Item => ({
    id: 'call',
    seq: 1,
    threadId,
    kind: 'tool',
    state,
    text: '',
    at: '2026-10-02T07:00:00Z',
    tool: { name: 'bash', arguments: { command: 'build' } },
  });
  const initial = (): Snapshot => ({
    alerts: {},
    activity: {},
    queued: [],
    threads: [thread('a'), thread('b')],
    items: [],
  });

  it('retains pending and running background calls but releases completed bodies per thread', () => {
    let state = initial();
    for (const threadId of ['a', 'b'])
      state = applyMetadataEvent(state, { kind: 'item', threadId, item: tool(threadId) });
    expect(state.items).toEqual([tool('a'), tool('b')]);
    state = applyMetadataEvent(state, {
      kind: 'item',
      threadId: 'a',
      item: { ...tool('a', 'running'), at: '2026-10-02T07:01:00Z' },
    });
    expect(state.items[0]).toEqual(tool('a', 'running'));
    const completed = {
      kind: 'item' as const,
      threadId: 'a',
      item: { ...tool('a', 'complete'), text: 'x'.repeat(10_000) },
    };
    state = applyMetadataEvent(state, completed);
    expect(state.items).toEqual([tool('b')]);
    expect(applyMetadataEvent(state, completed)).toBe(state);
    expect(
      applyMetadataEvent(state, {
        ...completed,
        item: { ...completed.item, id: 'ordinary', kind: 'assistant' },
      }),
    ).toBe(state);
    expect(state.alerts).toEqual({});
  });

  it('filters bulk thread transcripts to controls and active tools', () => {
    const state = initial();
    state.items = [tool('b')];
    const active = [tool('a'), { ...tool('a', 'running'), id: 'running' }];
    const control: Item = { ...tool('a'), id: 'question', kind: 'question' };
    const next = applyMetadataEvent(state, {
      kind: 'thread',
      threadId: 'a',
      thread: thread('a'),
      items: [
        ...active,
        control,
        ...Array.from({ length: 200 }, (_, index) => ({
          ...tool('a', 'complete'),
          id: `done-${index}`,
        })),
      ],
    });
    expect(next.items).toEqual([tool('b'), ...active, control]);
  });

  it.each(['idle', 'failed', 'disconnected', 'killed'] as const)(
    'clears running tool controls on %s status and thread updates without inventing tool completion',
    (status) => {
      const state = initial();
      state.threads[0] = { ...thread('a'), runningTools: ['call'], waitingOnTools: true };
      const pending = tool('a');
      const running = { ...tool('a', 'running'), id: 'running' };
      const other = tool('b', 'running');
      state.items = [pending, running, other];
      for (const event of [
        { kind: 'status' as const, threadId: 'a', status },
        { kind: 'thread' as const, threadId: 'a', thread: { ...thread('a'), status } },
      ]) {
        const next = applyMetadataEvent(state, event);
        expect(next.items).toEqual([pending, running, other]);
        expect(next.items[2]).toBe(other);
        expect(next.threads[0].runningTools ?? []).toEqual([]);
        expect(next.threads[0].waitingOnTools ?? false).toBe(false);
        const resumed = applyMetadataEvent(next, {
          kind: 'status',
          threadId: 'a',
          status: 'running',
        });
        expect(resumed.threads[0].runningTools ?? []).toEqual([]);
        const completed = applyMetadataEvent(resumed, {
          kind: 'item',
          threadId: 'a',
          item: { ...running, state: 'complete' },
        });
        expect(completed.items).toEqual([pending, other]);
      }
      expect(state.items).toEqual([pending, running, other]);
    },
  );

  it('keeps active tools through waiting, delegating, tool lists and retries until completion or deletion', () => {
    let state = initial();
    state.items = [tool('a', 'running'), tool('b')];
    const items = state.items;
    for (const status of ['waiting', 'delegating', 'running'] as const) {
      state = applyMetadataEvent(state, { kind: 'status', threadId: 'a', status });
      expect(state.items).toBe(items);
    }
    state = applyMetadataEvent(state, {
      kind: 'tools',
      threadId: 'a',
      running: ['call'],
      waiting: true,
    });
    expect(state.threads[0].runningTools).toEqual(['call']);
    expect(state.items).toBe(items);
    state = applyMetadataEvent(state, {
      kind: 'retry',
      threadId: 'a',
      retry: null,
      discarded: ['partial-reply'],
    });
    expect(state.items).toEqual(items);
    state = applyMetadataEvent(state, { kind: 'threadDeleted', threadId: 'a' });
    expect(state.items).toEqual([tool('b')]);
  });
});

describe('event routing', () => {
  it('installs a fork transcript in one event without replacing its source or duplicating a replay', () => {
    const source = thread('source');
    const fork = { ...thread('fork'), status: 'idle' as const };
    const item = {
      id: 'message',
      threadId: source.id,
      kind: 'user' as const,
      text: 'Context',
      state: 'complete' as const,
    };
    const state: Snapshot = {
      threads: [source],
      items: [item],
      queued: [],
      activity: {},
      alerts: {},
    };
    const event = {
      kind: 'thread' as const,
      threadId: fork.id,
      thread: fork,
      items: [{ ...item, threadId: fork.id, originThreadId: source.id }],
    };
    const next = applyEvent(state, event);
    expect(next.threads).toContain(source);
    expect(next.items).toEqual([item, ...event.items]);
    expect(applyEvent(next, event)).toEqual(next);
    expect(next.queued).toBe(state.queued);
    expect(next.activity).toBe(state.activity);
  });
  it('tracks compaction per thread and clears it on completion or terminal status', () => {
    const initial: Snapshot = {
      alerts: {},
      activity: {},
      queued: [],
      items: [],
      threads: [thread('a'), thread('b')],
    };
    const active = applyEvent(initial, { kind: 'compacting', threadId: 'a', compacting: true });
    expect(active.threads[0].compacting).toBe(true);
    expect(active.threads[1]).toBe(initial.threads[1]);
    expect(
      applyEvent(active, { kind: 'compacting', threadId: 'a', compacting: false }).threads[0]
        .compacting,
    ).toBe(false);
    for (const status of ['idle', 'failed', 'disconnected', 'killed'] as const) {
      expect(
        applyEvent(active, { kind: 'status', threadId: 'a', status }).threads[0].compacting,
      ).toBe(false);
    }
  });
  it('counts alerts across threads until explicit dismissal, not selection or ordinary messages', () => {
    let state: Snapshot = {
      alerts: {},
      activity: {},
      queued: [],
      items: [],
      threads: [thread('a'), thread('b')],
    };
    const alert = {
      id: 'reminder',
      threadId: 'a',
      kind: 'system' as const,
      text: '检查进度',
      state: 'complete' as const,
    };
    const incoming = { kind: 'item' as const, threadId: 'a', item: alert };
    state = applyEvent(state, incoming);
    expect(state.alerts).toEqual({ a: 1 });
    expect(applyEvent(state, incoming).alerts).toBe(state.alerts);
    state = applyEvent(state, { kind: 'item', threadId: 'b', item: { ...alert, threadId: 'b' } });
    state = applyEvent(state, { kind: 'item', threadId: 'a', item: { ...alert, id: 'second' } });
    expect(state.alerts).toEqual({ a: 2, b: 1 });
    state = applyEvent(state, {
      kind: 'thread',
      threadId: 'a',
      thread: { ...state.threads[0], unread: false },
    });
    expect(state.alerts).toEqual({ a: 2, b: 1 });
    const ordinary = applyEvent(state, {
      kind: 'item',
      threadId: 'a',
      item: { ...alert, id: 'reply', kind: 'assistant' },
    });
    expect(ordinary.alerts).toBe(state.alerts);
    const dismissal = { ...incoming, item: { ...alert, state: 'resolved' as const } };
    state = applyEvent(state, dismissal);
    expect(state.alerts).toEqual({ a: 1, b: 1 });
    expect(applyEvent(state, dismissal)).toBe(state);
    expect(applyEvent(state, incoming)).toBe(state);
    state = applyEvent(state, { ...dismissal, item: { ...dismissal.item, id: 'second' } });
    expect(state.alerts).toEqual({ b: 1 });
    expect(applyEvent(state, { kind: 'threadDeleted', threadId: 'b' }).alerts).toEqual({});
    expect(state.items.find((item) => item.id === alert.id && item.threadId === 'a')?.text).toBe(
      alert.text,
    );
  });
  it('retries only the failed attempt and preserves other threads and running tools', () => {
    const state: Snapshot = {
      alerts: {},
      activity: {},
      queued: [],
      threads: [thread('a'), thread('b')],
      items: [
        { id: 'partial', threadId: 'a', kind: 'assistant', text: 'Unfinished', state: 'running' },
        { id: 'partial', threadId: 'b', kind: 'assistant', text: 'Keep', state: 'running' },
        { id: 'tool', threadId: 'a', kind: 'tool', text: 'Already running', state: 'running' },
        { id: 'user', threadId: 'a', kind: 'user', text: 'Request', state: 'complete' },
      ],
    };
    const retry = {
      attempt: 2,
      maxAttempts: 4,
      retryAt: '2026-09-29T07:00:00Z',
      reason: 'Stream ended before completion',
    };
    const next = applyEvent(state, { threadId: 'a', kind: 'retry', retry, discarded: ['partial'] });
    expect(next.threads[0].retry).toEqual(retry);
    expect(next.threads[0].status).toBe('running');
    expect(next.threads[1]).toBe(state.threads[1]);
    expect(next.items).toEqual(state.items.slice(1));
    expect(state.items).toHaveLength(4);
    expect(
      applyEvent(next, { threadId: 'a', kind: 'retry', retry, discarded: ['partial'] }),
    ).toEqual(next);
    const cleared = applyEvent(next, { threadId: 'a', kind: 'retry', retry: null, discarded: [] });
    expect(cleared.threads[0].retry).toBeNull();
    expect(cleared.items).toEqual(next.items);
    expect(cleared.queued).toBe(state.queued);
  });

  it('takes absolute edit totals without double-counting or replaying stale startup events', () => {
    const activity = { edits: 2, added: 8, removed: 3, files: ['a.ts'] };
    const state: Snapshot = {
      alerts: {},
      threads: [thread('a'), thread('b')],
      items: [],
      queued: [],
      activity: { a: activity },
    };
    const event = { threadId: 'a', kind: 'edit' as const, activity };
    expect(applyEvent(state, event)).toBe(state);
    expect(applyEvent(state, { ...event, activity: { ...activity, edits: 1 } })).toBe(state);
    const next = applyEvent(state, {
      ...event,
      activity: { edits: 3, added: 10, removed: 3, files: ['a.ts', 'b.ts'] },
    });
    expect(next.activity.a.edits).toBe(3);
    expect(next.activity.a.files).toHaveLength(2);
    expect(next.threads).toBe(state.threads);
    expect(next.activity.b).toBeUndefined();
    expect(applyEvent(next, { threadId: 'a', kind: 'threadDeleted' }).activity.a).toBeUndefined();
  });

  it('removes a deleted thread without changing other threads', () => {
    const state: Snapshot = {
      alerts: {},
      activity: {},
      threads: [thread('a'), thread('b')],
      items: ['a', 'b'].map((threadId) => ({
        id: 'item',
        threadId,
        kind: 'user',
        text: 'Request',
        state: 'complete',
      })),
      queued: ['a', 'b'].map((threadId) => ({
        id: threadId,
        threadId,
        prompt: 'Next',
        skills: [],
        attachments: [],
        state: 'queued',
      })),
    };
    const next = applyEvent(state, { threadId: 'a', kind: 'threadDeleted' });
    expect(next.threads.map((thread) => thread.id)).toEqual(['b']);
    expect(next.items.map((item) => item.threadId)).toEqual(['b']);
    expect(next.queued.map((message) => message.threadId)).toEqual(['b']);
    expect(applyEvent(next, { threadId: 'a', kind: 'threadDeleted' })).toEqual(next);
  });

  it('never shows a deleted thread again, whatever arrives after its tombstone', () => {
    const empty: Snapshot = { alerts: {}, activity: {}, threads: [], items: [], queued: [] };
    const item = (threadId: string) => ({
      id: 'late',
      threadId,
      kind: 'user' as const,
      text: 'Stale',
      state: 'complete' as const,
    });
    const tombstones: [string, RuntimeEvent][] = [
      ['body', { kind: 'thread', threadId: 'body', thread: { ...thread('body'), deleted: true } }],
      ['flag', { kind: 'threadDeleted', threadId: 'flag', deleted: true }],
    ];
    for (const [id, tombstone] of tombstones) {
      let state = applyEvent(empty, { kind: 'thread', threadId: id, thread: thread(id) });
      state = applyEvent(state, tombstone);
      expect(state.threads).toEqual([]);
      state = applyEvent(state, {
        kind: 'thread',
        threadId: id,
        thread: thread(id),
        items: [item(id)],
        outstandingRequests: [],
      });
      state = applyEvent(state, { kind: 'item', threadId: id, item: item(id) });
      state = applyEvent(state, { kind: 'status', threadId: id, status: 'running' });
      expect(state.threads).toEqual([]);
      expect(state.items).toEqual([]);
      expect(state.outstandingRequests).toEqual([]);
    }
    let dropped = applyEvent(empty, { kind: 'threadDeleted', threadId: 'replica' });
    dropped = applyEvent(dropped, {
      kind: 'thread',
      threadId: 'replica',
      thread: thread('replica'),
    });
    expect(dropped.threads.map((thread) => thread.id)).toEqual(['replica']);
  });

  it('isolates equal provider item IDs in different threads and replaces streamed text', () => {
    let state: Snapshot = {
      alerts: {},
      threads: [thread('a'), thread('b')],
      items: [],
      queued: [],
      activity: {},
    };
    for (const [threadId, text] of [
      ['a', 'first'],
      ['b', 'second'],
      ['a', 'finished'],
    ])
      state = applyEvent(state, {
        threadId,
        kind: 'item',
        item: { id: 'same', threadId, kind: 'assistant', text, state: 'complete' },
      });
    expect(state.items.map((item) => item.text)).toEqual(['finished', 'second']);
  });

  it.each(['idle', 'failed', 'disconnected', 'killed'] as const)(
    'settles interrupted reasoning and replies on %s without reactivating them next turn',
    (status) => {
      const state: Snapshot = {
        alerts: {},
        threads: [thread('a'), thread('b')],
        items: ['a', 'b'].flatMap((threadId) =>
          (['reasoning', 'assistant'] as const).map((kind) => ({
            id: kind,
            threadId,
            kind,
            text: '',
            state: 'running' as const,
          })),
        ),
        queued: [],
        activity: {},
      };
      const settled = applyEvent(state, { threadId: 'a', kind: 'status', status });
      const next = applyEvent(settled, { threadId: 'a', kind: 'status', status: 'running' });
      expect(next.items.map((item) => item.state)).toEqual([
        'complete',
        'complete',
        'running',
        'running',
      ]);
      expect(next.items[2]).toBe(state.items[2]);
      expect(next.items[3]).toBe(state.items[3]);
      expect(state.items[0].state).toBe('running');
    },
  );

  it('invalidates only the stopped thread’s pending approvals', () => {
    const state: Snapshot = {
      alerts: {},
      activity: {},
      queued: [],
      threads: [thread('a'), thread('b')],
      items: ['a', 'b'].map((threadId) => ({
        id: 'approval',
        threadId,
        kind: 'approval',
        text: '',
        state: 'pending',
      })),
    };
    const next = applyEvent(state, { threadId: 'a', kind: 'status', status: 'disconnected' });
    expect(next.items.map((item) => item.state)).toEqual(['resolved', 'pending']);
    expect(next.threads.map((thread) => thread.status)).toEqual(['disconnected', 'running']);
  });
});

const patched = (id: string, patch: Partial<Thread> = {}): Thread => ({
  id,
  title: id,
  cwd: '/tmp',
  model: 'gpt',
  effort: 'high',
  window: 0,
  contextWindow: null,
  instructions: '',
  placement: 'active',
  hold: '',
  unread: false,
  untitled: false,
  queuePaused: false,
  warp: null,
  position: 0,
  draft: '',
  document: '',
  scroll: 0,
  status: 'idle',
  ...patch,
});

const snapshot = (threads: Thread[], items: Item[] = []): Snapshot => ({
  threads,
  items,
  queued: [],
  activity: {},
  alerts: {},
});
const rename = (title: string) => ({ action: 'set_title', id: 'a', title }) as const;
/** A rename of thread `a` to `title`, made `at`. */
const renaming = (id: string, at: number, title: string): Intent => ({
  id,
  threadId: 'a',
  action: rename(title),
  at,
});
describe('local-first intents', () => {
  it('holds an answered edit until a row with the revision its answer wrote', () => {
    const retire = { action: 'set_placement', id: 'a', placement: 'retired' } as const;
    const rev = writtenRev({ ...thread('a'), placement: 'retired', rev: 3 }, 'a');
    expect(rev).toBe(3);
    const intent: Intent = { id: 'i', threadId: 'a', action: retire, at: 0, rev };
    expect(rowIncludes(intent, { ...thread('a'), rev: 2 }), 'a row from before the write').toBe(
      false,
    );
    expect(rowIncludes(intent, { ...thread('a'), placement: 'retired', rev: 3 })).toBe(true);
    expect(rowIncludes(intent, { ...thread('a'), rev: 4 })).toBe(true);
    expect(rowIncludes(intent, thread('a')), 'a row from an owner before rev').toBe(false);
  });

  it('settles on the answer for an owner that names no revision', () => {
    expect(writtenRev(thread('a'), 'a')).toBeUndefined();
    expect(writtenRev({ ...thread('b'), rev: 5 }, 'a'), "another thread's row").toBeUndefined();
    expect(writtenRev(null, 'a')).toBeUndefined();
    expect(writtenRev({ dismissed: 'need' }, 'a')).toBeUndefined();
    const held = new Map<string, Thread>();
    const pending = new Map<string, Intent>();
    const intent = renaming('i', 0, 'B');
    const move: Intent = {
      id: 'move',
      threadId: 'a',
      action: { action: 'move_thread', id: 'a', position: 0, warp: 'w' },
      at: 1,
    };
    pending.set(intent.id, intent).set(move.id, move);
    receiveAnswer(held, pending, intent, { ...thread('a'), title: 'B' });
    receiveAnswer(held, pending, move, [{ ...thread('a'), warp: 'w', rev: 4 }]);
    expect([...pending.keys()], 'a 1.0 owner, and a move from a host before hubRev').toEqual([]);
  });

  it('settles A to B to C on C alone when the row with B never arrives', () => {
    const held = new Map<string, Thread>();
    const pending = new Map<string, Intent>();
    receiveRow(held, pending, { ...thread('a'), rev: 1 });
    for (const [rev, title] of [
      [2, 'B'],
      [3, 'C'],
    ] as const) {
      const intent = renaming(title, rev, title);
      pending.set(intent.id, intent);
      receiveAnswer(held, pending, intent, { ...thread('a'), title, rev });
    }
    receiveRow(held, pending, { ...thread('a'), title: 'C', rev: 3 });
    expect([...pending.keys()]).toEqual([]);
  });

  it.each([true, false])(
    'restores a refused family move with pending edits (host rows: %s)',
    (hasRows) => {
      const rows = [
        { ...thread('a'), warp: 'source' },
        { ...thread('b'), parent: 'a', warp: 'source' },
        { ...thread('c'), parent: 'b', warp: 'source' },
      ];
      const held = new Map<string, Thread>();
      if (hasRows) for (const row of rows) held.set(row.id, row);
      const move: Intent = {
        id: 'move',
        threadId: 'a',
        at: 1,
        before: { warp: 'source' },
        action: { action: 'move_thread', id: 'a', warp: 'target', position: 0 },
      };
      const rename: Intent = {
        id: 'edit',
        threadId: 'b',
        at: 2,
        action: { action: 'set_title', id: 'b', title: 'Edited' },
      };
      const pending = new Map([move, rename].map((i) => [i.id, i]));
      const shown = reapplyPending(snapshot(rows), pending.values());
      expect(shown.threads.map((t) => t.warp)).toEqual(['target', 'target', 'target']);
      if (hasRows) {
        const edited = refuse(shown, held, new Map(pending), rename);
        expect(edited.threads.map((t) => t.warp)).toEqual(['target', 'target', 'target']);
      }
      const after = refuse(shown, held, pending, move);
      expect(after.threads.map((t) => t.warp)).toEqual(['source', 'source', 'source']);
      expect(after.threads.find((t) => t.id === 'b')?.title).toBe('Edited');
    },
  );

  it.each([
    ['adb', 'dba'],
    ['nadb', 'ndba'],
    ['adnb', 'dnba'],
  ])(
    'keeps earlier moves at their original indices when membership changes to %s',
    (ids, expected) => {
      const rows = (order: string) =>
        [...order].map((id, position) => ({ ...thread(id), position }));
      const pending = new Map<string, Intent>();
      const move = (order: string, id: string, position: number) => {
        const intent: Intent = {
          id,
          threadId: id,
          at: pending.size,
          action: { action: 'move_thread', id, position, warp: null },
        };
        pending.set(id, intent);
        return applyQueuedMove(snapshot(rows(order)), pending, intent, new Set(['c']));
      };
      move('cabd', 'd', 2);
      const streamed = snapshot(rows(ids));
      const shown = move(ids, 'a', ids.length - 1);
      expect(shown.threads.map((t) => t.id).join('')).toBe(expected);
      const replay = JSON.parse(JSON.stringify([...pending.values()])) as Intent[];
      expect(
        reapplyPending(streamed, replay)
          .threads.map((t) => t.id)
          .join(''),
      ).toBe(expected);
      expect(
        refuse(shown, new Map(streamed.threads.map((t) => [t.id, t])), pending, pending.get('a')!)
          .threads.map((t) => t.id)
          .join(''),
      ).toBe(ids);
    },
  );

  it.each([
    ['s', 'w', 'adbc', null],
    ['w', 's', 'dbac', null],
    ['s', 'w', 'dcab', 'b'],
  ] as const)(
    'rebases warp drag after refused assignment from %s to %s (%s)',
    (source, target, expected, before) => {
      const rows = (order: string) =>
        [...order].map((id, position) => ({
          ...thread(id),
          position,
          warp: id === 'a' || id === before ? source : id === 'c' ? 'w' : null,
        }));
      const pending = new Map<string, Intent>();
      let shown = snapshot(rows(before ? 'abcd' : 'acbd'));
      for (const [id, position, warp] of [
        ['a', before ? 2 : 0, target],
        ['d', before ? 0 : 2, null],
      ] as const) {
        const edit: Intent = {
          id,
          threadId: id,
          at: pending.size,
          action: { action: 'move_thread', id, position, warp },
        };
        pending.set(id, edit);
        shown = applyQueuedMove(shown, pending, edit, new Set());
      }
      shareWarpOrder(
        shown.threads,
        pending,
        { action: 'move_warp', placement: 'active', warp: 'w', before },
        'warp',
      );
      const replay = new Map<string, Intent>(JSON.parse(JSON.stringify([...pending])));
      const host = snapshot(rows(expected));
      const streamed = reapplyPending(host, replay.values());
      const restored = refuse(
        streamed,
        new Map(host.threads.map((t) => [t.id, t])),
        replay,
        replay.get('a')!,
      );
      expect(restored.threads.map((t) => t.id)).toEqual([...expected]);
    },
  );

  it('keeps a parent and its child together when a splice lands between them', () => {
    const rows = [...'abc'].map((id, position) => ({
      ...thread(id),
      position,
      parent: id === 'b' ? 'a' : null,
      warp: null,
    }));
    const edit: Intent = {
      id: 'move',
      threadId: 'c',
      at: 1,
      action: { action: 'move_thread', id: 'c', position: 1, warp: null },
    };
    const pending = new Map([[edit.id, edit]]);
    const shown = applyQueuedMove(snapshot(rows), pending, edit, new Set());
    expect(shown.threads.map((t) => t.id)).toEqual([...'abc']);
    expect(edit.moveOrder).toEqual([...'abc']);
  });

  it('groups rebased warps before computing the next drop position', () => {
    const rows = (order: string, b: string) => {
      const warps = new Map(Object.entries({ a: 's', b, c: 'x', d: 'w' }));
      return [...order].map((id, position) => ({
        ...thread(id),
        position,
        warp: warps.get(id) ?? null,
      }));
    };
    const pending = new Map<string, Intent>();
    let shown = snapshot(rows('abcdf', 'x'));
    for (const [id, position] of [
      ['a', 3],
      ['b', 1],
    ] as const) {
      const edit: Intent = {
        id,
        threadId: id,
        at: pending.size,
        action: { action: 'move_thread', id, position, warp: 'w' },
      };
      pending.set(id, edit);
      shown = applyQueuedMove(shown, pending, edit, new Set());
    }
    const host = snapshot(rows('abdcf', 'w'));
    const streamed = reapplyPending(host, pending.values());
    const restored = refuse(
      streamed,
      new Map(host.threads.map((t) => [t.id, t])),
      pending,
      pending.get('a')!,
    );
    expect(restored.threads.map((t) => t.id)).toEqual([...'abdcf']);
    const position = restored.threads.findIndex((t) => t.id === 'c') + 1;
    const edit: Intent = {
      id: 'f',
      threadId: 'f',
      at: 3,
      action: { action: 'move_thread', id: 'f', position, warp: 'x' },
    };
    pending.set(edit.id, edit);
    const next = applyQueuedMove(restored, pending, edit, new Set());
    expect(
      reapplyPending(next, pending.values())
        .threads.filter((t) => t.warp === 'x')
        .map((t) => t.id),
    ).toEqual(['c', 'f']);
  });

  it('preserves a populated warp dragged while a thread reorder awaits its reply', () => {
    const rows = (order: string) =>
      [...order].map((id, position) => ({
        ...thread(id),
        position,
        warp: id === 'c' ? 'w' : null,
      }));
    const intent: Intent = {
      id: 'first',
      threadId: 'a',
      action: { action: 'move_thread', id: 'a', position: 1, warp: null },
      at: 1,
    };
    const pending = new Map([[intent.id, intent]]);
    const shown = applyQueuedMove(snapshot(rows('abc')), pending, intent, new Set());
    shareWarpOrder(
      shown.threads,
      pending,
      { action: 'move_warp', placement: 'active', warp: 'w', before: 'b' },
      'second',
    );
    const streamed = reapplyPending(snapshot(rows('cba')), pending.values());
    expect(streamed.threads.map((t) => t.id)).toEqual(['c', 'b', 'a']);
    refuseMoveOrder(pending, 'second');
    expect(reapplyPending(streamed, pending.values()).threads.map((t) => t.id)).toEqual([
      'b',
      'a',
      'c',
    ]);
  });

  it('counts a hidden closing thread before and after streamed move rows arrive', () => {
    const rows = (ids: string) =>
      [...ids].map((id, position) => ({ ...thread(id), position, hubRev: 3, rev: 1 }));
    const closing = new Set(['c']);
    const intent: Intent = {
      id: 'move',
      threadId: 'd',
      at: 1,
      action: { action: 'move_thread', id: 'd', position: 2, warp: null },
    };
    const pending = new Map([[intent.id, intent]]);
    const shown = applyQueuedMove(snapshot(rows('cabd')), pending, intent, closing);
    expect(shown.threads.map((t) => t.id)).toEqual(['a', 'd', 'b']);
    const landed = rows('cadb');
    const held = new Map<string, Thread>();
    for (const row of landed) receiveRow(held, pending, row);
    const streamed = hideClosing(reapplyPending(snapshot(landed), pending.values()), closing);
    expect(streamed.threads.map((t) => t.id)).toEqual(['a', 'd', 'b']);
    receiveAnswer(held, pending, intent, landed);
    expect(settledMoveOrder(streamed, held, pending, intent).threads.map((t) => t.id)).toEqual([
      'a',
      'd',
      'b',
    ]);
  });

  it.each([0, 1, 2])('keeps landed moves when gesture %i is refused before replies', (refused) => {
    const rows = (ids: string) =>
      [...ids].map((id, position) => ({
        ...thread(id),
        position,
        warp: id === 'x' ? 'shared' : id === 'y' ? 'personal' : null,
      }));
    const held = new Map<string, Thread>();
    const pending = new Map<string, Intent>();
    let shown = snapshot(rows('abcdxy'));
    const moves: [string, number][] = [
      ['a', 2],
      ['d', 1],
    ];
    moves.splice(refused, 0, ['x', 5]);
    for (const [id, position] of moves) {
      const action = {
        action: 'move_thread',
        id,
        position,
        warp: id === 'x' ? 'personal' : null,
      } as const;
      const intent: Intent = { id, threadId: id, action, at: pending.size };
      pending.set(id, intent);
      shareMoveOrder(shown, pending, intent);
      shown = applyIntent(shown, action);
    }
    const landed = rows('bdcaxy');
    for (const row of landed) receiveRow(held, pending, row);
    shown = reapplyPending(snapshot(landed), pending.values());
    const restored = refuse(shown, held, pending, pending.get('x')!);
    expect(restored.threads.map((t) => t.id).join('')).toBe('bdcaxy');
    expect(restored.threads[4].warp).toBe('shared');
    expect(
      reapplyPending(snapshot(landed), pending.values())
        .threads.map((t) => t.id)
        .join(''),
    ).toBe('bdcaxy');
  });

  it.each([true, false])(
    'does not splice landed moves twice when rows beat replies (reverse: %s)',
    (reverse) => {
      const rows = (ids: string) =>
        [...ids].map((id, position) => ({ ...thread(id), position, rev: 1, hubRev: 3 }));
      const held = new Map<string, Thread>();
      const pending = new Map<string, Intent>();
      let shown = snapshot(rows('abcd'));
      for (const [id, position] of [
        ['a', 2],
        ['d', 1],
      ] as const) {
        const action = { action: 'move_thread', id, position, warp: null } as const;
        const intent: Intent = { id, threadId: id, action, at: pending.size };
        pending.set(id, intent);
        shareMoveOrder(shown, pending, intent);
        shown = applyIntent(shown, action);
      }
      const landed = rows('bdca');
      for (const row of landed) receiveRow(held, pending, row);
      const replies = [...pending.values()];
      if (reverse) replies.reverse();
      for (const intent of replies) {
        const restored = JSON.parse(JSON.stringify([...pending.values()])) as Intent[];
        expect(
          reapplyPending(snapshot(landed), restored)
            .threads.map((t) => t.id)
            .join(''),
        ).toBe('bdca');
        receiveAnswer(held, pending, intent, landed);
        shown = settledMoveOrder(shown, held, pending, intent);
        expect(shown.threads.map((t) => t.id).join('')).toBe('bdca');
      }
      expect(pending.size).toBe(0);
    },
  );

  it('falls back to an accepted earlier edit when the newer one is refused', () => {
    const held = new Map<string, Thread>();
    const pending = new Map<string, Intent>();
    receiveRow(held, pending, { ...thread('a'), rev: 1 });
    const [b, c] = [renaming('b', 1, 'B'), renaming('c', 2, 'C')];
    pending.set(b.id, b).set(c.id, c);
    receiveAnswer(held, pending, b, { ...thread('a'), title: 'B', rev: 2 });
    const shown = reapplyPending(snapshot([thread('a')]), [b, c]);
    expect(shown.threads[0].title).toBe('C');
    const after = refuse(shown, held, pending, c);
    expect(after.threads[0].title, "C was refused; B's row has not arrived").toBe('B');
    expect([...pending.keys()]).toEqual(['b']);
  });

  it('renames A to B to A and settles each only on the row with its revision', () => {
    const held = new Map<string, Thread>();
    const pending = new Map<string, Intent>();
    const row = (title: string, rev: number, hold = '') => ({ ...thread('a'), title, rev, hold });
    receiveRow(held, pending, row('A', 1));
    const [b, back] = [renaming('b', 1, 'B'), renaming('back', 2, 'A')];
    const hold: Intent = {
      id: 'hold',
      threadId: 'a',
      action: { action: 'set_hold', id: 'a', hold: 'x' },
      at: 3,
    };
    pending.set(b.id, b).set(back.id, back).set(hold.id, hold);
    receiveAnswer(held, pending, b, row('B', 2));
    receiveAnswer(held, pending, back, row('A', 3));
    receiveRow(held, pending, thread('z'));
    receiveAnswer(held, pending, hold, row('A', 4, 'x'));
    expect([...pending.keys()], 'the held A settles nothing').toEqual(['b', 'back', 'hold']);
    receiveRow(held, pending, row('B', 2));
    expect([...pending.keys()], "B's row arrives late").toEqual(['back', 'hold']);
    const shown = reapplyPending(snapshot([row('B', 2)]), [...pending.values()]);
    expect(shown.threads[0].title).toBe('A');
    receiveRow(held, pending, row('A', 4, 'x'));
    expect([...pending.keys()]).toEqual([]);
  });

  describe('a move, whose answer names rev and hubRev', () => {
    const row = (warp: string | null, rev: number, hubRev: number) => ({
      ...thread('a'),
      warp,
      rev,
      hubRev,
    });
    const moving = (id: string, at: number, warp: string): Intent => ({
      id,
      threadId: 'a',
      action: { action: 'move_thread', id: 'a', position: 0, warp },
      at,
    });
    const start = (...moves: Intent[]) => {
      const held = new Map<string, Thread>();
      const pending = new Map<string, Intent>();
      receiveRow(held, pending, row(null, 2, 4));
      for (const move of moves) pending.set(move.id, move);
      return { held, pending };
    };

    it("settles only on a row with both, not this hub's or the owner's older one", () => {
      const move = moving('move', 1, 'w');
      const { held, pending } = start(move);
      receiveAnswer(held, pending, move, [row('w', 3, 5), thread('b')]);
      receiveRow(held, pending, row('w', 2, 5));
      expect([...pending.keys()], "this hub's row, before the owner's").toEqual(['move']);
      receiveRow(held, pending, row(null, 2, 5));
      expect([...pending.keys()], 'an owner row from before the move').toEqual(['move']);
      receiveRow(held, pending, row('w', 3, 5));
      expect([...pending.keys()]).toEqual([]);
    });

    it('settles at its answer on a row that arrived first, or that a dissolve replaced', () => {
      const [first, dissolved] = [moving('first', 1, 'w'), moving('dissolved', 2, 'v')];
      const { held, pending } = start(first, dissolved);
      receiveRow(held, pending, row('w', 3, 5));
      receiveAnswer(held, pending, first, [row('w', 3, 5)]);
      expect([...pending.keys()], 'its row came before its answer').toEqual(['dissolved']);
      receiveAnswer(held, pending, dissolved, [row('v', 4, 6)]);
      receiveRow(held, pending, row(null, 4, 6));
      expect([...pending.keys()], 'its warp was dissolved before its row came').toEqual([]);
    });

    it('holds a reorder after a warp change until the owner row with the warp', () => {
      const [assign, reorder] = [moving('assign', 1, 'b'), moving('reorder', 2, 'b')];
      const { held, pending } = start(assign, reorder);
      receiveAnswer(held, pending, assign, [row('b', 3, 5)]);
      receiveRow(held, pending, row('b', 2, 5));
      receiveAnswer(held, pending, reorder, [row('b', 2, 6)]);
      receiveRow(held, pending, row('b', 2, 6));
      expect([...pending.keys()], "this hub's reorder row").toEqual(['assign', 'reorder']);
      receiveRow(held, pending, row(null, 2, 6));
      const shown = reapplyPending(snapshot([row(null, 2, 6)]), [...pending.values()]);
      expect(shown.threads[0].warp, 'a delayed owner row from before the move').toBe('b');
      receiveRow(held, pending, row('b', 3, 6));
      expect([...pending.keys()]).toEqual([]);
    });

    it('settles on a hub rolled back to before hubRev, whose rows never name it', () => {
      const [first, second] = [moving('first', 1, 'b'), moving('second', 2, 'c')];
      const { held, pending } = start(first, second);
      receiveAnswer(held, pending, first, [row('b', 3, 5)]);
      const settled = settleWithoutHubRev(pending);
      expect(settled, "its row was missed; the old hub's rows name none").toEqual(new Set(['a']));
      expect([...pending.keys()]).toEqual(['second']);
      pending.set(first.id, first);
      receiveAnswer(held, pending, second, [{ ...thread('a'), warp: 'c' }]);
      expect([...pending.keys()], "an old hub's answer settles what it supersedes").toEqual([]);
    });

    it('leaves renames alone on a rolled-back hub, which never waited on hubRev', () => {
      const [b, c] = [renaming('b', 1, 'B'), renaming('c', 2, 'C')];
      const { held, pending } = start(b, c);
      receiveAnswer(held, pending, b, { ...thread('a'), title: 'B', rev: 3 });
      receiveAnswer(held, pending, c, { ...thread('a'), title: 'C', rev: 4 });
      receiveRow(held, pending, { ...row(null, 3, 4), title: 'B' });
      expect(settleWithoutHubRev(pending)).toEqual(new Set());
      expect([...pending.keys()], 'C waits on its own row still').toEqual(['c']);
    });

    it('keeps C over a delayed row of B, from A to B to C', () => {
      const [b, c] = [moving('b', 1, 'b'), moving('c', 2, 'c')];
      const { held, pending } = start(b, c);
      receiveAnswer(held, pending, b, [row('b', 3, 5)]);
      receiveAnswer(held, pending, c, [row('c', 4, 6)]);
      receiveRow(held, pending, row('b', 3, 5));
      expect([...pending.keys()]).toEqual(['c']);
      const shown = reapplyPending(snapshot([row('b', 3, 5)]), [c]);
      expect(shown.threads[0].warp).toBe('c');
      receiveRow(held, pending, row('c', 4, 6));
      expect([...pending.keys()]).toEqual([]);
    });
  });

  it('says an edit sent 30 s ago is not confirmed, but not one still waiting its turn', () => {
    const sent: Intent = { ...renaming('sent', 0, 'B'), sentAt: 1_000 };
    const queued: Intent = { ...renaming('queued', 1, 'C'), threadId: 'b' };
    expect(unconfirmedThreads([sent, queued], 31_000)).toEqual(new Set(['a']));
    expect(unconfirmedThreads([sent, queued], 999), 'sent under 30 s ago').toEqual(new Set());
  });

  it('announces only an edit its host has not answered, and each once', () => {
    const unanswered: Intent = { ...renaming('unanswered', 0, 'B'), sentAt: 1_000 };
    const answered: Intent = { ...renaming('answered', 1, 'C'), sentAt: 1_000, rev: 7 };
    expect(newlyUnconfirmed([unanswered, answered], 31_000, new Set())).toEqual([unanswered]);
    expect(newlyUnconfirmed([unanswered], 31_000, new Set(['unanswered']))).toEqual([]);
  });

  it('tells an unanswered edit from one answered and waiting for its row', () => {
    const unanswered: Intent = { ...renaming('unanswered', 0, 'B'), sentAt: 1_000 };
    const answered: Intent = {
      ...renaming('answered', 1, 'C'),
      threadId: 'b',
      sentAt: 1_000,
      rev: 7,
    };
    expect(unconfirmedThreads([unanswered, answered], 31_000)).toEqual(new Set(['a', 'b']));
    expect(unansweredThreads([unanswered, answered], 31_000)).toEqual(new Set(['a']));
  });

  it('sends a value edit again after a refused repeat, never a move or persistence', () => {
    expect(resendable(rename('B'))).toBe(true);
    expect(resendable({ action: 'move_thread', id: 'a', position: 0, warp: null })).toBe(false);
    expect(resendable({ action: 'assign_warp', id: 'a', warp: 'w' })).toBe(false);
    expect(resendable({ action: 'set_persistent', id: 'a', persistent: null })).toBe(false);
  });

  it('renames as a command only on the daemon that owns the thread and lists it', () => {
    const lists = ['hub_rev', 'command_set_title'];
    const now = 1_700_000_000_000;
    const edit = renaming('r', now, 'B');
    expect(sendsCommand(edit, undefined, 'mac', lists, now)).toBe(true);
    expect(sendsCommand(edit, 'mac', 'mac', lists, now)).toBe(true);
    expect(sendsCommand(edit, 'vm', 'mac', lists, now), 'a peer thread, until a hub forwards').toBe(
      false,
    );
    expect(sendsCommand(edit, undefined, 'mac', ['hub_rev'], now), 'an older daemon').toBe(false);
    const retire: Intent = {
      id: 'p',
      threadId: 'a',
      action: { action: 'set_placement', id: 'a', placement: 'retired' },
      at: now,
    };
    expect(sendsCommand(retire, undefined, 'mac', lists, now), 'a daemon with renames only').toBe(
      false,
    );
    expect(sendsCommand(retire, undefined, 'mac', [...lists, 'command_set_placement'], now)).toBe(
      true,
    );
    const move: Intent = {
      id: 'm',
      threadId: 'a',
      action: { action: 'move_thread', id: 'a', position: 0, warp: null },
      at: now,
    };
    expect(sendsCommand(move, undefined, 'mac', lists, now), 'not yet a command').toBe(false);
    const later = now + COMMAND_FOR_MS;
    expect(sendsCommand(edit, undefined, 'mac', lists, later - 1)).toBe(true);
    expect(sendsCommand(edit, undefined, 'mac', lists, later), 'one its owner would refuse').toBe(
      false,
    );
  });

  it('repeats a command with its id and time, across a restart', () => {
    const store = new Map<string, string>();
    const storage = {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => void store.set(key, value),
      removeItem: (key: string) => void store.delete(key),
    } as unknown as Storage;
    const sent: Intent = { ...renaming('r1', 1_700_000_000_000, 'B'), command: true };
    saveDeferred(storage, 'hub', [sent]);
    const [again] = loadDeferred(storage, 'hub');
    expect(commandOf(again)).toEqual({ id: 'r1', at: 1_700_000_000_000 });
    expect(commandOf(again)).toEqual(commandOf(sent));
    expect(commandOf(renaming('r2', 2, 'C')), 'a bare edit names none').toBeUndefined();
  });

  it("holds a repeated rename until a row as new as the host's revision shows", () => {
    const held = new Map<string, Thread>();
    const pending = new Map<string, Intent>();
    const sent: Intent = { ...renaming('r', 1, 'B'), command: true };
    pending.set(sent.id, sent);
    receiveRow(held, pending, { ...patched('a'), title: 'A', rev: 4 });
    let state = applyIntent(snapshot([patched('a')]), rename('B'));
    const reply = { repeated: true, id: 'a', rev: 5 };
    expect(isRepeated(reply)).toBe(true);
    expect(isRepeated({ ...thread('a'), rev: 3 })).toBe(false);
    receiveAnswer(held, pending, sent, reply);
    state = showingHost(state, held, pending, 'a');
    expect(state.threads[0].title, 'the row with B has not come yet').toBe('B');
    receiveRow(held, pending, { ...patched('a'), title: 'B', rev: 5 });
    expect(pending.size).toBe(0);
  });

  it('settles a repeated retire of a thread its host deleted', () => {
    const held = new Map<string, Thread>();
    const pending = new Map<string, Intent>();
    const sent: Intent = {
      id: 'p',
      threadId: 'a',
      action: { action: 'set_placement', id: 'a', placement: 'retired' },
      at: 1,
      command: true,
    };
    pending.set(sent.id, sent);
    receiveAnswer(held, pending, sent, { repeated: true, id: 'a', rev: 0 });
    expect(pending.size).toBe(0);
  });

  it("shows the host's row once a repeated command settles the edit over it", () => {
    const held = new Map<string, Thread>();
    const pending = new Map<string, Intent>();
    const sent: Intent = { ...renaming('r', 1, 'B'), command: true };
    pending.set(sent.id, sent);
    let state = applyIntent(snapshot([patched('a')]), rename('B'));
    receiveRow(held, pending, { ...patched('a'), title: 'C', rev: 9 });
    state = showingHost(state, held, pending, 'a');
    expect(state.threads[0].title, 'the edit still shows until it is answered').toBe('B');
    receiveAnswer(held, pending, sent, { repeated: true, id: 'a', rev: 9 });
    expect(pending.size).toBe(0);
    state = showingHost(state, held, pending, 'a');
    expect(state.threads[0].title, "another window's later rename").toBe('C');
  });

  it('sends a command again after a lost answer, whatever it wraps', () => {
    const move = { action: 'move_thread', id: 'a', position: 0, warp: null } as const;
    const bare: Intent = { id: 'm', threadId: 'a', action: move, at: 1 };
    expect(repeatable(bare)).toBe(false);
    expect(repeatable({ ...bare, command: true })).toBe(true);
    expect(repeatable(renaming('r', 1, 'B'))).toBe(true);
  });

  it('applies field edits to the thread on the spot and leaves other threads alone', () => {
    const a = patched('a');
    const b = patched('b');
    const next = applyIntent(snapshot([a, b]), { action: 'set_title', id: 'a', title: 'Renamed' });
    expect(next.threads[0]).toMatchObject({ title: 'Renamed', untitled: false });
    expect(next.threads[1]).toBe(b);
    const same = applyIntent(next, { action: 'set_title', id: 'a', title: 'Renamed' });
    expect(same).toBe(next);
  });

  it('covers model, placement, hold, warp, position, persistence and unread', () => {
    let state = snapshot([patched('a')]);
    state = applyIntent(state, {
      action: 'set_model',
      id: 'a',
      model: 'claude',
      effort: 'low',
      contextWindow: 200000,
    });
    state = applyIntent(state, { action: 'set_placement', id: 'a', placement: 'backlog' });
    state = applyIntent(state, { action: 'set_hold', id: 'a', hold: 'Wait' });
    state = applyIntent(state, { action: 'move_thread', id: 'a', position: 7, warp: 'w' });
    state = applyIntent(state, { action: 'set_persistent', id: 'a', persistent: { tickSecs: 60 } });
    state = applyIntent(state, { action: 'set_unread', id: 'a', unread: true });
    expect(state.threads[0]).toMatchObject({
      model: 'claude',
      effort: 'low',
      contextWindow: 200000,
      placement: 'backlog',
      hold: 'Wait',
      position: 7,
      warp: 'w',
      persistent: { tickSecs: 60 },
      unread: true,
    });
  });

  it('dismisses a system alert and lowers the alert count', () => {
    const alert: Item = {
      id: 'sys-1',
      seq: 3,
      threadId: 'a',
      kind: 'system',
      state: 'complete',
      text: 'Something happened',
    };
    const state = { ...snapshot([patched('a')], [alert]), alerts: { a: 1 } };
    const next = applyIntent(state, { action: 'dismiss_alert', id: 'a', item: 'sys-1' });
    expect(next.items).toEqual([]);
    expect(next.alerts).toEqual({});
  });

  it('lays pending edits back over the host echo so an early confirmation cannot undo a later edit', () => {
    const pending: Intent[] = [
      { id: '1', threadId: 'a', action: { action: 'set_hold', id: 'a', hold: 'Later' }, at: 1 },
    ];
    const echoed = snapshot([patched('a', { title: 'Renamed', hold: '' })]);
    const next = reapplyPending(echoed, pending);
    expect(next.threads[0]).toMatchObject({ title: 'Renamed', hold: 'Later' });
  });

  it('reverts only the fields a refused intent touched', () => {
    const before = patched('a', { title: 'Old', hold: '' });
    let state = snapshot([before]);
    const rename: Intent = {
      id: '1',
      threadId: 'a',
      action: { action: 'set_title', id: 'a', title: 'New' },
      at: 1,
    };
    state = applyIntent(state, rename.action as never);
    state = applyIntent(state, { action: 'set_hold', id: 'a', hold: 'Keep' });
    const reverted = revertIntent(state, rename, before);
    expect(reverted.threads[0]).toMatchObject({ title: 'Old', hold: 'Keep' });
  });

  it('persists deferred intents for replay and reads them back', () => {
    const store = new Map<string, string>();
    const storage = {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => void store.set(key, value),
      removeItem: (key: string) => void store.delete(key),
    } as unknown as Storage;
    const intents: Intent[] = [
      { id: '1', threadId: 'a', action: { action: 'set_title', id: 'a', title: 'x' }, at: 1 },
    ];
    saveDeferred(storage, 'vm-ada', intents);
    expect(loadDeferred(storage, 'vm-ada')).toEqual(intents);
    saveDeferred(storage, 'vm-ada', []);
    expect(loadDeferred(storage, 'vm-ada')).toEqual([]);
    store.set('river-pilot-pending-intents', 'not json');
    expect(loadDeferred(storage, 'vm-ada')).toEqual([]);
  });

  it('detaches a subthread ahead of the host and puts it back if the host refuses', () => {
    const child = patched('a', { parent: 'p', delegation: 'finished', placement: 'retired' });
    const detach = { action: 'make_independent', id: 'a' } as const;
    const move = { action: 'set_placement', id: 'a', placement: 'backlog' } as const;
    expect(isLocalAction(detach)).toBe(true);
    expect(resendable(detach)).toBe(true);
    // Queued in order, the detach and the move show at once, as the host will apply them.
    const shown = applyIntent(applyIntent(snapshot([child]), detach), move);
    expect(shown.threads[0]).toMatchObject({
      parent: null,
      delegation: null,
      placement: 'backlog',
    });
    const free = snapshot([patched('a')]);
    expect(applyIntent(free, detach)).toBe(free);

    const intent: Intent = {
      id: 'detach',
      threadId: 'a',
      action: detach,
      at: 1,
      before: { parent: 'p', delegation: 'finished' },
    };
    const reverted = revertIntent(shown, intent, intent.before);
    expect(reverted.threads[0]).toMatchObject({
      parent: 'p',
      delegation: 'finished',
      placement: 'backlog',
    });
    expect(refusalNote(detach, 'Published')).toMatch(/refused the move out of its parent/);
  });

  it('keeps a detach shown until a row shows it, though its owner counts no revision', () => {
    const child = patched('a', { parent: 'p', delegation: 'finished', rev: 7 });
    const detach = { action: 'make_independent', id: 'a' } as const;
    for (const reply of [
      { ...child, parent: null, delegation: null },
      { ...child, parent: null, delegation: null, rev: undefined },
    ]) {
      const held = new Map([['a', child]]);
      const intent: Intent = { id: 'detach', threadId: 'a', action: detach, at: 1 };
      const pending = new Map([[intent.id, intent]]);
      // The answer comes first and names the revision the held row already has.
      receiveAnswer(held, pending, intent, reply);
      expect(pending.has('detach')).toBe(true);
      const shown = showingHost(snapshot([child]), held, pending, 'a');
      expect(shown.threads[0]).toMatchObject({ parent: null, delegation: null });
      // Another row from before the detach settles nothing.
      receiveRow(held, pending, { ...child, unread: true });
      expect(pending.has('detach')).toBe(true);
      receiveRow(held, pending, { ...child, parent: null, delegation: null });
      expect(pending.size).toBe(0);
    }
  });

  it('knows which actions are local and words a refusal', () => {
    expect(isLocalAction({ action: 'set_title', id: 'a', title: 't' })).toBe(true);
    expect(isLocalAction({ action: 'stop', id: 'a' })).toBe(false);
    expect(
      refusalNote({ action: 'set_title', id: 'a', title: 't' }, 'Stop the active turn first'),
    ).toMatch(/refused the rename: Stop the active turn first/);
  });
});

describe('a close', () => {
  it('hides the thread until its host deletes it, whatever rows arrive meanwhile', () => {
    const closing = new Set(['a']);
    const shown = hideClosing(snapshot([thread('a'), thread('b')]), closing);
    expect(shown.threads.map((t) => t.id)).toEqual(['b']);
    const untouched = snapshot([thread('b')]);
    expect(hideClosing(untouched, closing)).toBe(untouched);
  });

  it('keeps a thread closed before its creation reply hidden when the reply lands', () => {
    const created = applyMetadataEvent(snapshot([thread('b')]), {
      kind: 'thread',
      threadId: 'a',
      thread: thread('a'),
    });
    expect(hideClosing(created, new Set(['a'])).threads.map((t) => t.id)).toEqual(['b']);
  });
});

describe('confirmed alert dismissals', () => {
  it('hides confirmed dismissed alerts across stale snapshots and prunes cleanly once rows catch up', () => {
    const first: Item = {
      id: 'sys-1',
      seq: 3,
      threadId: 'a',
      kind: 'system',
      state: 'complete',
      text: 'First alert',
    };
    const second: Item = {
      id: 'sys-2',
      seq: 4,
      threadId: 'a',
      kind: 'system',
      state: 'complete',
      text: 'Second alert',
    };
    const dismissed = new Map<string, boolean>([['a\0sys-1', true]]);

    // Stale showRows arrives before replication delivers the resolved row: alert stays hidden.
    const stale = { ...snapshot([patched('a')], [first, second]), alerts: { a: 2 } };
    pruneDismissedAlerts(dismissed, stale.items);
    expect(dismissed.has('a\0sys-1')).toBe(true);
    const hidden = hideDismissedAlerts(stale, new Set(dismissed.keys()));
    expect(hidden.items.map((item) => item.id)).toEqual(['sys-2']);
    expect(hidden.alerts).toEqual({ a: 1 });

    // Once the resolved row arrives and `first` leaves open items, the key is pruned cleanly.
    const caughtUp = { ...snapshot([patched('a')], [second]), alerts: { a: 1 } };
    pruneDismissedAlerts(dismissed, caughtUp.items, [{ ...first, state: 'resolved' }]);
    expect(dismissed.size).toBe(0);
    expect(hideDismissedAlerts(caughtUp, new Set(dismissed.keys()))).toBe(caughtUp);

    // Confirm arriving before the alert's creation row stays held until creation + resolution arrive.
    const early = new Map<string, boolean>([['a\0sys-2', false]]);
    pruneDismissedAlerts(early, []);
    expect(early.get('a\0sys-2')).toBe(false);
    pruneDismissedAlerts(early, [second]);
    expect(early.get('a\0sys-2')).toBe(true);
    expect(hideDismissedAlerts(caughtUp, new Set(early.keys())).alerts).toEqual({});
    pruneDismissedAlerts(early, []);
    expect(early.size).toBe(0);

    // A full bootstrap reset clears any confirmed key whose alert is absent from the fresh snapshot.
    const onReset = new Map<string, boolean>([['a\0sys-2', false]]);
    pruneDismissedAlerts(onReset, [], [], true);
    expect(onReset.size).toBe(0);
  });

  it('does not double-decrement alerts when a resolved peer event arrives before the dismiss RPC confirms', () => {
    const first: Item = {
      id: 'sys-1',
      seq: 3,
      threadId: 'p',
      kind: 'system',
      state: 'complete',
      text: 'First peer alert',
    };
    const second: Item = {
      id: 'sys-2',
      seq: 4,
      threadId: 'p',
      kind: 'system',
      state: 'complete',
      text: 'Second peer alert',
    };
    const initial = { ...snapshot([patched('p')], [first, second]), alerts: { p: 2 } };
    const afterEvent = applyMetadataEvent(initial, {
      kind: 'item',
      threadId: 'p',
      item: { ...first, state: 'resolved' },
    });
    expect(afterEvent.alerts).toEqual({ p: 1 });
    expect(afterEvent.items.find((item) => item.id === 'sys-1')?.state).toBe('resolved');

    // Confirming the RPC after the event arrived must be a no-op and keep `p: 1` for `sys-2`.
    const afterConfirm = applyIntent(afterEvent, {
      action: 'dismiss_alert',
      id: 'p',
      item: 'sys-1',
    });
    expect(afterConfirm).toBe(afterEvent);
    expect(afterConfirm.alerts).toEqual({ p: 1 });
    expect(hideDismissedAlerts(afterEvent, new Set(['p\0sys-1']))).toBe(afterEvent);
  });
});
