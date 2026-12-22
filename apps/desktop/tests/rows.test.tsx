// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import {
  type Batch,
  type Entry,
  HELD_MAX_ENTRIES,
  SETTLE_MS,
  applyBatch,
  emptyPeers,
  emptyRows,
  liveThreadsOf,
  peersOf,
  retiredThreadsOf,
  rowsStore,
  shownOf,
  snapshotOf,
  threadStructureVersionOf,
  useInvalidated,
} from '../src/rows';
import { applyMetadataEvent } from '../src/state';
import type { Thread } from '../src/types';

const thread = (id: string, position: number, patch: object = {}) => ({
  tbl: 'threads',
  key: id,
  thread: id,
  seq: 1,
  row: { id, body: { id, position, title: id, unread: false, ...patch } },
});
const item = (threadId: string, id: string, body: object, seq = 1): Entry => ({
  tbl: 'items',
  key: JSON.stringify([threadId, id]),
  thread: threadId,
  seq,
  row: { thread_id: threadId, id, seq, body: { id, threadId, text: '', ...body } },
});
const batch = (entries: Entry[], through = 1): Batch => ({ entries, through });

afterEach(() => vi.useRealTimers());

describe('applyBatch', () => {
  it('derives the sidebar and open items from rows, and a thread tombstone takes its rows with it', () => {
    const { rows } = applyBatch(
      emptyRows,
      batch([
        thread('b', 2),
        thread('a', 1),
        item('a', 'ask', { kind: 'question', state: 'pending' }, 3),
        item('a', 'alert', { kind: 'system', state: 'complete' }, 2),
        item('a', 'said', { kind: 'assistant', state: 'complete' }, 1),
        {
          tbl: 'queued_messages',
          key: 'q1',
          thread: 'a',
          seq: 1,
          row: { id: 'q1', thread_id: 'a', body: { id: 'q1', threadId: 'a', prompt: 'next' } },
        },
        {
          tbl: 'queued_messages',
          key: 'q2',
          thread: 'a',
          seq: 1,
          row: { id: 'q2', thread_id: 'a', body: { id: 'q2', threadId: 'a', answerTo: 'x' } },
        },
        {
          tbl: 'peer_inbox',
          key: '7',
          thread: 'b',
          seq: 1,
          row: { seq: 7, recipient: 'b', consumed: 0, body: {} },
        },
      ]),
    );
    const snapshot = snapshotOf(rows);
    expect(snapshot.threads.map((t) => t.id)).toEqual(['a', 'b']);
    expect(snapshot.items.map((i) => i.id)).toEqual(['alert', 'ask']);
    expect(snapshot.alerts).toEqual({ a: 1 });
    expect(snapshot.queued.map((q) => q.id)).toEqual(['q1']);
    expect(snapshot.inboxPending).toEqual({ b: 1 });
    expect(snapshotOf(rows).threads).toBe(snapshot.threads);

    const { rows: after, changes } = applyBatch(
      rows,
      batch(
        [
          item('a', 'ask', { kind: 'question', state: 'resolved' }, 3),
          { tbl: 'threads', key: 'b', thread: 'b', seq: 2, row: null },
          { tbl: 'peer_inbox', key: '7', thread: 'b', seq: 2, row: null },
        ],
        2,
      ),
    );
    expect(snapshotOf(after).items.map((i) => i.id)).toEqual(['alert']);
    expect(snapshotOf(after).threads.map((t) => t.id)).toEqual(['a']);
    expect(snapshotOf(after).inboxPending).toEqual({});
    expect(changes.deletedThreads).toEqual(['b']);
    expect(changes.items.map((i) => [i.id, i.state])).toEqual([['ask', 'resolved']]);
    expect([...changes.touched.keys()]).toEqual(['items', 'threads', 'peer_inbox']);
    expect(after.queued).toBe(rows.queued);
    expect(after.through).toBe(2);
  });
});

describe('deleted threads', () => {
  it('a deleted row is a tombstone, whether it arrives live or at a bootstrap', () => {
    const { rows } = applyBatch(
      emptyRows,
      batch([
        thread('kept', 1),
        thread('gone', 2),
        item('gone', 'ask', { kind: 'question', state: 'pending' }),
      ]),
    );
    const { rows: after, changes } = applyBatch(
      rows,
      batch([{ ...thread('gone', 2, { deleted: true }), seq: 2 }], 2),
    );
    expect(snapshotOf(after).threads.map((t) => t.id)).toEqual(['kept']);
    expect(snapshotOf(after).items).toEqual([]);
    expect(changes.deletedThreads).toEqual(['gone']);
    expect(changes.threads).toEqual([]);
    const { rows: stale } = applyBatch(after, batch([{ ...thread('gone', 2), seq: 3 }], 3));
    expect(snapshotOf(stale).threads.map((t) => t.id)).toEqual(['kept']);

    const { rows: booted } = applyBatch(
      emptyRows,
      batch([thread('kept', 1), thread('gone', 2, { deleted: true })]),
    );
    expect(snapshotOf(booted).threads.map((t) => t.id)).toEqual(['kept']);
  });

  it('a peer snapshot and a peer event leave a deleted thread out', () => {
    const live = { id: 'deleted-peer', position: 1, title: 'peer', host: 'other' } as Thread;
    let peers = peersOf(
      {
        threads: [live, { ...live, id: 'gone', deleted: true }],
        items: [],
        queued: [],
        alerts: {},
        inboxPending: {},
      },
      'me',
      emptyPeers,
    );
    expect(peers.threads.map((t) => t.id)).toEqual(['deleted-peer']);
    peers = applyMetadataEvent(peers, {
      kind: 'thread',
      threadId: 'deleted-peer',
      thread: { ...live, deleted: true },
    });
    expect(peers.threads).toEqual([]);
    peers = applyMetadataEvent(peers, { kind: 'thread', threadId: 'deleted-peer', thread: live });
    expect(peers.threads).toEqual([]);
    const reloaded = peersOf(
      { threads: [live], items: [], queued: [], alerts: {}, inboxPending: {} },
      'me',
      emptyPeers,
    );
    expect(reloaded.threads).toEqual([]);
  });
});

describe('what the daemon sends a client about a deleted thread', () => {
  it('removes the thread through the paths an older client already has', () => {
    const { rows } = applyBatch(
      emptyRows,
      batch([
        thread('kept', 1),
        thread('old-gone', 2),
        item('old-gone', 'ask', { kind: 'question', state: 'pending' }),
      ]),
    );
    const { rows: after } = applyBatch(
      rows,
      batch(
        [
          { tbl: 'threads', key: 'old-gone', thread: 'old-gone', seq: 2, row: null },
          {
            tbl: 'items',
            key: JSON.stringify(['old-gone', 'ask']),
            thread: 'old-gone',
            seq: 2,
            row: null,
          },
        ],
        2,
      ),
    );
    expect(snapshotOf(after).threads.map((t) => t.id)).toEqual(['kept']);
    expect(snapshotOf(after).items).toEqual([]);

    const { rows: booted } = applyBatch(
      emptyRows,
      batch([
        thread('kept', 1),
        { tbl: 'threads', key: 'old-gone', thread: 'old-gone', seq: 1, row: null },
      ]),
    );
    expect(snapshotOf(booted).threads.map((t) => t.id)).toEqual(['kept']);

    const peer = { id: 'old-peer-gone', position: 1, title: 'peer', host: 'other' } as Thread;
    let peers = peersOf(
      { threads: [peer], items: [], queued: [], alerts: {}, inboxPending: {} },
      'me',
      emptyPeers,
    );
    peers = applyMetadataEvent(peers, { kind: 'threadDeleted', threadId: 'old-peer-gone' });
    expect(peers.threads).toEqual([]);
  });
});

describe('peer threads', () => {
  it('shows a peer thread from the snapshot and its events beside this host rows, which win', () => {
    const { rows } = applyBatch(emptyRows, batch([thread('local', 2)]));
    const peerThread = { id: 'peer', position: 1, title: 'peer', host: 'other' } as Thread;
    const stale = { ...peerThread, id: 'local', title: 'snapshot copy', host: 'me' } as Thread;
    const deleted = { ...stale, id: 'deleted-here' } as Thread;
    let peers = peersOf(
      {
        threads: [peerThread, stale, deleted],
        items: [{ id: 'ask', threadId: 'peer', kind: 'approval', state: 'pending' } as never],
        queued: [],
        alerts: { peer: 1, local: 9 },
        inboxPending: { peer: 2, local: 7 },
      },
      'me',
      { ...emptyPeers, activity: { peer: { edits: 2 } as never } },
    );
    peers = applyMetadataEvent(peers, {
      kind: 'thread',
      threadId: 'peer',
      thread: { ...peerThread, title: 'renamed' },
    });
    const shown = shownOf(rows, peers, { local: { edits: 1 } as never });
    expect(shown.threads.map((t) => [t.id, t.title])).toEqual([
      ['peer', 'renamed'],
      ['local', 'local'],
    ]);
    expect(shown.items.map((item) => item.id)).toEqual(['ask']);
    expect(shown.alerts).toEqual({ peer: 1 });
    expect(shown.inboxPending).toEqual({ peer: 2 });
    expect(shown.activity).toEqual({ local: { edits: 1 }, peer: { edits: 2 } });
    expect(peers.threads.map((t) => t.id)).toEqual(['peer']);
  });

  it("refreshes the waiting-on views for a peer thread's own changes, not its streaming", () => {
    const seen: string[][] = [];
    const stop = rowsStore.onChanges((changes) => seen.push([...changes.touched.keys()].sort()));
    try {
      rowsStore.peer({ threadId: 'peer', event: { kind: 'usage', threadId: 'peer' } as never });
      rowsStore.peer({
        threadId: 'peer',
        event: { kind: 'queued', threadId: 'peer', queued: [] } as never,
      });
      rowsStore.peersLoaded(['peer']);
    } finally {
      stop();
    }
    expect(seen).toEqual([
      ['events'],
      ['events', 'queued_messages', 'requests', 'threads'],
      ['queued_messages', 'requests', 'threads'],
    ]);
  });
});

describe('queued messages', () => {
  it('lists them in the order the daemon queued them, however the log coalesced them', () => {
    const queued = (id: string, rowid: number, seq: number): Entry => ({
      tbl: 'queued_messages',
      key: id,
      thread: 'a',
      seq,
      row: { id, thread_id: 'a', rowid, body: { id, threadId: 'a', prompt: id, state: 'queued' } },
    });
    const { rows } = applyBatch(
      emptyRows,
      batch([queued('second', 2, 4), queued('first', 1, 5)], 5),
    );
    expect(snapshotOf(rows).queued.map((message) => message.id)).toEqual(['first', 'second']);
  });
});

describe('rowsStore', () => {
  it('skips an entry no newer than the one it holds for that row', () => {
    rowsStore.reset(batch([thread('a', 5)]));
    const title = (title: string, seq: number): Entry => ({
      tbl: 'threads',
      key: 'a',
      thread: 'a',
      seq,
      row: { id: 'a', body: { ...rowsStore.get().threads.get('a')!, title } },
    });
    rowsStore.apply(batch([title('newer', 9)]));
    rowsStore.apply(batch([title('replayed', 7)]));
    expect(rowsStore.get().threads.get('a')?.title).toBe('newer');
    rowsStore.apply(batch([title('newest', 10)]));
    expect(rowsStore.get().threads.get('a')?.title).toBe('newest');
  });
});

describe('turns', () => {
  const turn = (threadId: string, seq: number, at: number, text: string | null): Entry => ({
    tbl: 'turns',
    key: JSON.stringify([threadId, seq]),
    seq: at,
    row:
      text === null
        ? null
        : {
            thread_id: threadId,
            seq,
            body: { entries: [{ kind: 'assistant', id: `${seq}`, seq, text, state: 'complete' }] },
          },
  });
  const text = (threadId: string, seq: number) =>
    (rowsStore.get().turns.get(threadId)?.get(seq)?.[0] as { text?: string } | undefined)?.text;

  it("holds a held thread's rows, the newest copy of each, and none of a thread not held", () => {
    rowsStore.reset(batch([thread('a', 1), thread('b', 2)]));
    rowsStore.apply(batch([turn('a', 1, 5, 'before the hold')], 5));
    rowsStore.holdTurns('a');
    expect(rowsStore.get().turns.get('a')?.size).toBe(0);
    rowsStore.apply(batch([turn('a', 1, 8, 'from the tail'), turn('b', 1, 8, 'not held')], 8));
    rowsStore.apply(
      batch([turn('a', 1, 7, 'a page read before'), turn('a', 2, 7, 'older row')], 8),
    );
    expect(text('a', 1)).toBe('from the tail');
    expect(text('a', 2)).toBe('older row');
    expect(rowsStore.get().turns.has('b')).toBe(false);
    rowsStore.apply(batch([turn('a', 2, 9, null)], 9));
    expect(rowsStore.get().turns.get('a')?.has(2)).toBe(false);
    rowsStore.releaseTurns('a');
    expect(rowsStore.get().turns.has('a')).toBe(false);
  });

  it('drops every held row at a bootstrap, which a reader of turns reads again after', () => {
    rowsStore.reset(batch([thread('a', 1)]));
    rowsStore.holdTurns('a');
    rowsStore.apply(batch([turn('a', 1, 2, 'said')], 2));
    const before = rowsStore.resets();
    rowsStore.reset(batch([thread('a', 1)]));
    expect(rowsStore.resets()).toBe(before + 1);
    expect(rowsStore.get().turns.has('a')).toBe(false);
  });

  it('takes the same rows again after a release', () => {
    rowsStore.reset(batch([thread('a', 1)]));
    rowsStore.holdTurns('a');
    rowsStore.apply(batch([turn('a', 1, 4, 'said')], 4));
    rowsStore.releaseTurns('a');
    rowsStore.holdTurns('a');
    rowsStore.apply(batch([turn('a', 1, 4, 'said')], 4));
    expect(text('a', 1)).toBe('said');
  });

  it("drops a deleted thread's rows", () => {
    rowsStore.reset(batch([thread('a', 1)]));
    rowsStore.holdTurns('a');
    rowsStore.apply(batch([turn('a', 1, 2, 'said')], 2));
    rowsStore.apply(batch([{ tbl: 'threads', key: 'a', thread: 'a', seq: 3, row: null }], 3));
    expect(rowsStore.get().turns.has('a')).toBe(false);
  });
});

describe('useInvalidated', () => {
  it('refetches once per quiet window, never two at once, only for its table and thread, and after missed events', async () => {
    vi.useFakeTimers();
    let release!: () => void;
    const load = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          release = resolve;
        }),
    );
    Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
    const Probe = () => {
      useInvalidated(['prs'], 'a', load);
      return null;
    };
    const root = createRoot(document.createElement('div'));
    await act(async () => root.render(<Probe />));
    let seq = 100;
    const pr = (threadId: string): Entry => ({
      tbl: 'prs',
      key: `pr-${threadId}`,
      thread: threadId,
      seq: ++seq,
      row: { id: `pr-${threadId}`, thread_id: threadId, body: {} },
    });
    for (let n = 0; n < 50; n++) rowsStore.apply(batch([pr('a')]));
    rowsStore.apply(batch([pr('b'), thread('a', 1)]));
    await vi.advanceTimersByTimeAsync(SETTLE_MS);
    expect(load).toHaveBeenCalledTimes(1);
    rowsStore.apply(batch([pr('a')]));
    await vi.advanceTimersByTimeAsync(SETTLE_MS * 4);
    expect(load).toHaveBeenCalledTimes(1);
    release();
    await vi.advanceTimersByTimeAsync(SETTLE_MS);
    expect(load).toHaveBeenCalledTimes(2);
    release();
    rowsStore.invalidate();
    await vi.advanceTimersByTimeAsync(SETTLE_MS);
    expect(load).toHaveBeenCalledTimes(3);
    await act(async () => root.unmount());
  });
});

describe('held row-seq pruning', () => {
  it('prunes old non-live and retired entries past maxHeld while preserving active rows and held turns', () => {
    expect(HELD_MAX_ENTRIES).toBe(8_192);
    const held = new Map<string, number>();
    let rows = emptyRows;

    // Seed an active thread, a retired thread, an open question item, and a held turn.
    ({ rows } = applyBatch(
      rows,
      batch(
        [
          thread('active', 1, { placement: 'active' }),
          thread('retired', 2, { placement: 'retired' }),
          item('active', 'open-q', { kind: 'question', state: 'pending' }, 3),
        ],
        3,
      ),
      held,
      10,
    ));
    rows = { ...rows, turns: new Map([['active', new Map()]]) };
    ({ rows } = applyBatch(
      rows,
      batch(
        [
          {
            tbl: 'turns',
            key: JSON.stringify(['active', 1]),
            seq: 4,
            row: {
              thread_id: 'active',
              seq: 1,
              body: {
                entries: [{ kind: 'assistant', id: '1', seq: 1, text: 'hi', state: 'complete' }],
              },
            },
          },
        ],
        4,
      ),
      held,
      10,
    ));

    // Stream 20 closed items and non-Row table entries (exceeding maxHeld = 10).
    for (let i = 5; i <= 24; i++) {
      ({ rows } = applyBatch(
        rows,
        batch(
          [
            item('active', `closed-${i}`, { kind: 'assistant', state: 'complete' }, i),
            { tbl: 'prs', key: `pr-${i}`, thread: 'active', seq: i, row: { body: {} } },
          ],
          i,
        ),
        held,
        10,
      ));
    }

    // Held stays bounded, and retired/old closed entries were pruned.
    expect(held.size).toBeLessThanOrEqual(10);
    expect(held.has('threads\0retired')).toBe(false);
    expect(held.has(`items\0${JSON.stringify(['active', 'closed-5'])}`)).toBe(false);

    // Live entries (active thread, open item, held turn) are never evicted and still skip replays.
    expect(held.has('threads\0active')).toBe(true);
    expect(held.has(`items\0${JSON.stringify(['active', 'open-q'])}`)).toBe(true);
    expect(held.has(`turns\0${JSON.stringify(['active', 1])}`)).toBe(true);

    const replay = applyBatch(
      rows,
      batch(
        [
          { ...thread('active', 1, { title: 'stale', placement: 'active' }), seq: 1 },
          {
            tbl: 'turns',
            key: JSON.stringify(['active', 1]),
            seq: 2,
            row: {
              thread_id: 'active',
              seq: 1,
              body: {
                entries: [{ kind: 'assistant', id: '1', seq: 1, text: 'stale', state: 'complete' }],
              },
            },
          },
        ],
        25,
      ),
      held,
      10,
    );
    expect(replay.rows.threads.get('active')?.title).toBe('active');
    expect(
      (replay.rows.turns.get('active')?.get(1)?.[0] as { text?: string } | undefined)?.text,
    ).toBe('hi');

    // Deleting a thread immediately purges its turns and items entries from held.
    applyBatch(
      rows,
      batch([{ tbl: 'threads', key: 'active', thread: 'active', seq: 30, row: null }], 30),
      held,
      10,
    );
    expect(held.has(`turns\0${JSON.stringify(['active', 1])}`)).toBe(false);
    expect(held.has(`items\0${JSON.stringify(['active', 'open-q'])}`)).toBe(false);
  });
});

describe('cached thread ordering and no-op batch filtering', () => {
  it('does not re-sort ~1,750 threads on background tools/status updates and keeps retired threads untouched', () => {
    const entries: Entry[] = [];
    for (let i = 0; i < 150; i++) {
      entries.push(
        thread(`active-${String(i).padStart(4, '0')}`, i * 2, {
          placement: i < 135 ? 'active' : 'backlog',
          status: 'idle',
          runningTools: [],
        }),
      );
    }
    for (let i = 0; i < 1600; i++) {
      entries.push(
        thread(`retired-${String(i).padStart(4, '0')}`, i * 2 + 1, {
          placement: 'retired',
          status: 'idle',
        }),
      );
    }
    let { rows } = applyBatch(emptyRows, batch(entries, 1));
    const initialSnapshot = snapshotOf(rows);
    expect(initialSnapshot.threads).toHaveLength(1750);
    const initialRetired = retiredThreadsOf(rows);
    const initialStructure = threadStructureVersionOf(rows);

    const peers = {
      ...emptyPeers,
      threads: [
        {
          id: 'peer-1',
          position: 5,
          title: 'peer-1',
          placement: 'active',
          status: 'idle',
        } as Thread,
      ],
    };
    const initialShown = shownOf(rows, peers, {});
    expect(initialShown.threads).toHaveLength(1751);

    const sortSpy = vi.spyOn(Array.prototype, 'sort');
    const compareSpy = vi.spyOn(String.prototype, 'localeCompare');
    try {
      for (let tick = 0; tick < 20; tick++) {
        const running = tick % 2 === 0;
        ({ rows } = applyBatch(
          rows,
          batch(
            [
              {
                ...thread('active-0010', 20, {
                  placement: 'active',
                  status: running ? 'running' : 'idle',
                  runningTools: running ? ['bash'] : [],
                  waitingOnTools: running,
                  unread: running,
                }),
                seq: tick + 2,
              },
            ],
            tick + 2,
          ),
        ));
        const snap = snapshotOf(rows);
        const shown = shownOf(rows, peers, {});
        expect(retiredThreadsOf(rows)).toBe(initialRetired);
        expect(threadStructureVersionOf(rows)).toBe(initialStructure);
        expect(snap.threads.find((t) => t.id === 'active-0010')?.status).toBe(
          running ? 'running' : 'idle',
        );
        expect(shown.threads.find((t) => t.id === 'active-0010')?.runningTools).toEqual(
          running ? ['bash'] : [],
        );
      }
      expect(sortSpy).not.toHaveBeenCalled();
      expect(compareSpy).not.toHaveBeenCalled();

      // Moving an active thread's position only sorts live threads, leaving retired untouched.
      ({ rows } = applyBatch(
        rows,
        batch([{ ...thread('active-0010', -1, { placement: 'active' }), seq: 50 }], 50),
      ));
      expect(retiredThreadsOf(rows)).toBe(initialRetired);
      expect(threadStructureVersionOf(rows)).toBeGreaterThan(initialStructure);
      expect(liveThreadsOf(rows)[0].id).toBe('active-0010');
      expect(snapshotOf(rows).threads[0].id).toBe('active-0010');
      // Only the 150-element live bucket was sorted (never the 1,600 retired threads or full 1,750 list).
      expect(sortSpy).toHaveBeenCalledTimes(1);
    } finally {
      sortSpy.mockRestore();
      compareSpy.mockRestore();
    }
  });

  it('keeps map references unchanged when a batch carries only closed items or consumed inbox rows', () => {
    const { rows } = applyBatch(emptyRows, batch([thread('a', 1, { placement: 'active' })], 1));
    const { rows: after } = applyBatch(
      rows,
      batch(
        [
          item('a', 'msg-1', { kind: 'assistant', state: 'complete' }, 2),
          item('a', 'tool-done', { kind: 'tool', state: 'complete' }, 3),
          {
            tbl: 'peer_inbox',
            key: 'consumed-1',
            thread: 'a',
            seq: 4,
            row: { seq: 4, recipient: 'a', consumed: 1, body: {} },
          },
          { tbl: 'queued_messages', key: 'missing-q', thread: 'a', seq: 5, row: null },
          { tbl: 'warps', key: 'missing-w', seq: 6, row: null },
        ],
        6,
      ),
    );
    expect(after.threads).toBe(rows.threads);
    expect(after.items).toBe(rows.items);
    expect(after.inbox).toBe(rows.inbox);
    expect(after.queued).toBe(rows.queued);
    expect(after.warps).toBe(rows.warps);
  });
});
