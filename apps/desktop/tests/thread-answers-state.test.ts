// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { setHostsForTest } from '../src/hosts';
import { report } from '../src/report';
import type { Changes } from '../src/rows';
import {
  autoAckAnswersOnJump,
  clearAckAllResume,
  clearThreadAnswersForTest,
  effectiveAnswerAcked,
  effectiveUnackedCount,
  hasConversationalItemChange,
  pendingAckAllResumeCursor,
  refreshThreadAnswers,
  setAnswerAcks,
  threadAnswersSnapshot,
  type ThreadAnswersReply,
} from '../src/threadAnswers';

vi.mock('../src/api', () => ({
  workflow: vi.fn(async () => ({})),
  isLinkError: () => false,
}));
vi.mock('../src/report', () => ({
  report: vi.fn(),
}));

const mockedWorkflow = vi.mocked(workflow);
const mockedReport = vi.mocked(report);

function deferred<T = unknown>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function sampleReply(): ThreadAnswersReply {
  return {
    entries: [
      {
        id: 'a2',
        seq: 20,
        kind: 'answer',
        source: 'notify_user',
        at: '2026-12-16T10:00:00Z',
        questionItemId: 'u2',
        question: 'Does migration require restart?',
        answer: 'No restart needed.',
        ackable: true,
        acked: false,
        rawUnacked: true,
      },
      {
        id: 'a1',
        seq: 10,
        kind: 'answer',
        source: 'reply',
        at: '2026-12-16T09:50:00Z',
        questionItemId: 'u1',
        question: 'Pre-upgrade Q',
        answer: 'Pre-upgrade A',
        ackable: true,
        acked: true,
        rawUnacked: null,
      },
    ],
    totalAnswers: 2,
    unackedCount: 1,
    totalQuestions: 2,
    hasMore: false,
  };
}

beforeEach(() => {
  localStorage.clear();
  setHostsForTest({ self: { id: 'host-local', name: 'local' }, hosts: [] });
  clearThreadAnswersForTest();
  mockedWorkflow.mockReset();
  mockedReport.mockReset();
});

afterEach(() => {
  clearThreadAnswersForTest();
});

describe('threadAnswers store', () => {
  it('serializes overlapping ack toggles per thread so latest user intent always wins', async () => {
    const first = deferred<{
      updated: Array<{ id: string; acked: boolean; rawUnacked: boolean }>;
    }>();
    const second = deferred<{
      updated: Array<{ id: string; acked: boolean; rawUnacked: boolean }>;
    }>();
    const calls: unknown[] = [];
    mockedWorkflow.mockImplementation((_tid, op, input) => {
      if (op === 'thread_answers') return Promise.resolve(sampleReply());
      calls.push(input);
      return calls.length === 1 ? first.promise : second.promise;
    });

    refreshThreadAnswers('t1');
    await Promise.resolve();
    const reply = sampleReply();
    const a2 = reply.entries[0];

    const p1 = setAnswerAcks('t1', undefined, [{ id: 'a2', acked: true }]);
    expect(effectiveAnswerAcked('t1', undefined, a2)).toBe(true);
    expect(effectiveUnackedCount('t1', undefined, reply)).toBe(0);

    const p2 = setAnswerAcks('t1', undefined, [{ id: 'a2', acked: false }]);
    expect(effectiveAnswerAcked('t1', undefined, a2)).toBe(false);
    expect(effectiveUnackedCount('t1', undefined, reply)).toBe(1);
    expect(calls).toHaveLength(1);

    first.resolve({ updated: [{ id: 'a2', acked: true, rawUnacked: false }] });
    await p1;
    await Promise.resolve();
    expect(calls).toHaveLength(2);
    expect(effectiveAnswerAcked('t1', undefined, { ...a2, acked: true, rawUnacked: false })).toBe(
      false,
    );

    second.resolve({ updated: [{ id: 'a2', acked: false, rawUnacked: true }] });
    await p2;
    expect(effectiveAnswerAcked('t1', undefined, { ...a2, acked: false, rawUnacked: true })).toBe(
      false,
    );
  });

  it('persists per-host localStorage fallback on older peers and auto-retires after peer upgrade', async () => {
    const reply = sampleReply();
    mockedWorkflow.mockImplementation(async (_tid, op) => {
      if (op === 'thread_answers') return reply;
      return { updated: [], unsupported: ['a2'], unsupportedAll: false, failed: [] };
    });

    refreshThreadAnswers('t-peer');
    await Promise.resolve();

    const { updatedIds } = await setAnswerAcks('t-peer', 'peer-old', [{ id: 'a2', acked: true }]);
    expect(updatedIds).toEqual(['a2']);
    expect(effectiveAnswerAcked('t-peer', 'peer-old', reply.entries[0])).toBe(true);
    expect(effectiveUnackedCount('t-peer', 'peer-old', reply)).toBe(0);
    expect(localStorage.getItem('river-pilot-answer-ack:peer-old')).toContain('t-peer\\u0000a2');

    // Once the peer upgrades and mutates `rawUnacked` away from the saved baseline (`true` -> `false`),
    // fallback retires automatically and daemon state becomes authoritative again.
    const upgraded = { ...reply.entries[0], acked: false, rawUnacked: false };
    expect(effectiveAnswerAcked('t-peer', 'peer-old', upgraded)).toBe(false);
    await Promise.resolve();
    expect(localStorage.getItem('river-pilot-answer-ack:peer-old')).toBeNull();
  });

  it('falls back cleanly when an older daemon rejects set_answer_acks as an unknown operation', async () => {
    const reply = sampleReply();
    mockedWorkflow.mockImplementation(async (_tid, op) => {
      if (op === 'thread_answers') return reply;
      throw new Error('Unknown River Pilot operation: set_answer_acks');
    });

    refreshThreadAnswers('t-legacy');
    await Promise.resolve();

    const { updatedIds } = await setAnswerAcks('t-legacy', 'legacy-host', [
      { id: 'a2', acked: true },
    ]);
    expect(updatedIds).toEqual(['a2']);
    expect(effectiveAnswerAcked('t-legacy', 'legacy-host', reply.entries[0])).toBe(true);
    expect(mockedReport).not.toHaveBeenCalled();
  });

  it('rolls back optimistic state and reports unexpected write failures without tossing', async () => {
    const reply = sampleReply();
    mockedWorkflow.mockImplementation(async (_tid, op) => {
      if (op === 'thread_answers') return reply;
      throw new Error('database is locked');
    });

    refreshThreadAnswers('t-err');
    await Promise.resolve();

    await setAnswerAcks('t-err', undefined, [{ id: 'a2', acked: true }]);
    expect(effectiveAnswerAcked('t-err', undefined, reply.entries[0])).toBe(false);
    expect(mockedReport).toHaveBeenCalledTimes(1);
  });

  it('ignores non-conversational tool and reasoning item bursts in rowsStore change detection', () => {
    const emptyChanges = (): Changes => ({
      threads: [],
      deletedThreads: [],
      items: [],
      deletedItems: [],
      queued: [],
      events: [],
      touched: new Map(),
    });

    const toolBurst = emptyChanges();
    toolBurst.touched.set('items', new Set(['t1']));
    toolBurst.items.push({
      id: 'tool-1',
      threadId: 't1',
      kind: 'tool',
      text: '',
      state: 'running',
    });
    expect(hasConversationalItemChange(toolBurst, 't1')).toBe(false);

    const otherThreadReply = emptyChanges();
    otherThreadReply.touched.set('items', new Set(['t2']));
    otherThreadReply.items.push({
      id: 'a-other',
      threadId: 't2',
      kind: 'assistant',
      text: 'hi',
      state: 'complete',
    });
    expect(hasConversationalItemChange(otherThreadReply, 't1')).toBe(false);

    const ownReply = emptyChanges();
    ownReply.touched.set('items', new Set(['t1']));
    ownReply.items.push({
      id: 'a-own',
      threadId: 't1',
      kind: 'assistant',
      text: 'Done',
      state: 'complete',
    });
    expect(hasConversationalItemChange(ownReply, 't1')).toBe(true);
  });

  it('zeros thread-wide unackedCount immediately on ackAll even when unacked answers exist past page 1', async () => {
    const reply: ThreadAnswersReply = {
      ...sampleReply(),
      totalAnswers: 60,
      unackedCount: 12,
      hasMore: true,
      nextBeforeSeq: 10,
    };
    const refreshDeferred = deferred<ThreadAnswersReply>();
    let readCalls = 0;
    mockedWorkflow.mockImplementation((_tid, op) => {
      if (op === 'thread_answers') {
        readCalls++;
        return readCalls === 1 ? Promise.resolve(reply) : refreshDeferred.promise;
      }
      return Promise.resolve({
        updated: [
          { id: 'a2', acked: true, rawUnacked: false },
          { id: 'off-page-1', acked: true, rawUnacked: false },
        ],
        unsupported: [],
        unsupportedAll: false,
        failed: [],
      });
    });

    refreshThreadAnswers('t-paged');
    await Promise.resolve();

    const { updatedIds } = await setAnswerAcks('t-paged', undefined, [], { ackAll: true });
    expect(updatedIds).toEqual(['a2', 'off-page-1']);
    // Even before the background refresh resolves, cached unackedCount is 0 (no flicker back to 11).
    expect(
      effectiveUnackedCount('t-paged', undefined, {
        ...reply,
        unackedCount: 0,
        entries: reply.entries.map((e) => ({ ...e, acked: true })),
      }),
    ).toBe(0);
    refreshDeferred.resolve({
      ...reply,
      unackedCount: 0,
      entries: reply.entries.map((e) => ({ ...e, acked: true })),
    });
    await Promise.resolve();
  });

  it('detects read-through peer events and changed notifications while ignoring peer tool/delta noise', () => {
    const emptyChanges = (): Changes => ({
      threads: [],
      deletedThreads: [],
      items: [],
      deletedItems: [],
      queued: [],
      events: [],
      touched: new Map(),
    });

    const peerCompleteItem = emptyChanges();
    peerCompleteItem.events.push({
      threadId: 't-peer',
      body: { kind: 'item', item: { id: 'a1', kind: 'assistant', state: 'complete', reply: true } },
    });
    expect(hasConversationalItemChange(peerCompleteItem, 't-peer')).toBe(true);
    expect(hasConversationalItemChange(peerCompleteItem, 't-other')).toBe(false);

    const peerStreamingDelta = emptyChanges();
    peerStreamingDelta.events.push({
      threadId: 't-peer',
      body: { kind: 'item', item: { id: 'a1', kind: 'assistant', state: 'running' } },
    });
    expect(hasConversationalItemChange(peerStreamingDelta, 't-peer')).toBe(false);

    const peerTool = emptyChanges();
    peerTool.events.push({
      threadId: 't-peer',
      body: { kind: 'item', item: { id: 'tool-1', kind: 'tool', state: 'complete' } },
    });
    expect(hasConversationalItemChange(peerTool, 't-peer')).toBe(false);

    const peerReplyEvent = emptyChanges();
    peerReplyEvent.events.push({ threadId: 't-peer', body: { kind: 'reply', itemId: 'a1' } });
    expect(hasConversationalItemChange(peerReplyEvent, 't-peer')).toBe(true);

    const peerStale = emptyChanges();
    peerStale.events.push({ threadId: 't-peer', body: { kind: 'transcriptStale' } });
    expect(hasConversationalItemChange(peerStale, 't-peer')).toBe(true);

    const peerChangedRecord = emptyChanges();
    peerChangedRecord.touched.set('requests', new Set(['t-peer']));
    expect(hasConversationalItemChange(peerChangedRecord, 't-peer')).toBe(true);
  });

  it('preserves loaded older pages across non-append refreshes instead of collapsing to page 1', async () => {
    const page1: ThreadAnswersReply = {
      entries: [
        {
          id: 'a3',
          seq: 30,
          kind: 'answer',
          source: 'reply',
          answer: 'Third',
          ackable: true,
          acked: false,
          rawUnacked: true,
        },
        {
          id: 'a2',
          seq: 20,
          kind: 'answer',
          source: 'reply',
          answer: 'Second',
          ackable: true,
          acked: false,
          rawUnacked: true,
        },
      ],
      totalAnswers: 3,
      unackedCount: 3,
      totalQuestions: 0,
      hasMore: true,
      nextBeforeSeq: 20,
    };
    const page2: ThreadAnswersReply = {
      entries: [
        {
          id: 'a1',
          seq: 10,
          kind: 'answer',
          source: 'reply',
          answer: 'First',
          ackable: true,
          acked: false,
          rawUnacked: true,
        },
      ],
      totalAnswers: 3,
      unackedCount: 3,
      totalQuestions: 0,
      hasMore: false,
    };
    const seenInputs: Array<{ limit?: number; beforeSeq?: number }> = [];
    mockedWorkflow.mockImplementation(async (_tid, _op, input) => {
      const req = (input ?? {}) as { limit?: number; beforeSeq?: number };
      seenInputs.push(req);
      if (req.beforeSeq === 20) return page2;
      if ((req.limit ?? 0) >= 3) {
        return {
          ...page1,
          entries: [...page1.entries, ...page2.entries],
          hasMore: false,
          nextBeforeSeq: undefined,
        };
      }
      return page1;
    });

    refreshThreadAnswers('t-extent', { limit: 2 });
    await Promise.resolve();
    await Promise.resolve();
    refreshThreadAnswers('t-extent', { limit: 2, beforeSeq: 20, append: true });
    await Promise.resolve();
    await Promise.resolve();
    // Non-append refresh with default limit 2 must still request at least the 3 loaded entries.
    refreshThreadAnswers('t-extent', { limit: 2 });
    await Promise.resolve();
    await Promise.resolve();

    expect(seenInputs).toEqual([{ limit: 2 }, { limit: 2, beforeSeq: 20 }, { limit: 3 }]);
  });

  it('restores off-page unacked counts accurately on Undo of Ack all (2 -> 0 -> 2)', async () => {
    const page1: ThreadAnswersReply = {
      entries: [
        {
          id: 'a2',
          seq: 20,
          kind: 'answer',
          source: 'reply',
          answer: 'Newest',
          ackable: true,
          acked: false,
          rawUnacked: true,
        },
      ],
      totalAnswers: 2,
      unackedCount: 2,
      totalQuestions: 0,
      hasMore: true,
      nextBeforeSeq: 20,
    };
    const undoDeferred = deferred<{
      updated: Array<{ id: string; acked: boolean; rawUnacked: boolean }>;
      totalAnswers: number;
      unackedCount: number;
    }>();
    let ackCalls = 0;
    mockedWorkflow.mockImplementation((_tid, op) => {
      if (op === 'thread_answers') return Promise.resolve(page1);
      ackCalls++;
      if (ackCalls === 1) {
        return Promise.resolve({
          updated: [
            { id: 'a2', acked: true, rawUnacked: false },
            { id: 'a1', acked: true, rawUnacked: false },
          ],
          unsupported: [],
          unsupportedAll: false,
          failed: [],
          totalAnswers: 2,
          unackedCount: 0,
        });
      }
      return undoDeferred.promise;
    });

    refreshThreadAnswers('t-undo', { limit: 1 });
    await Promise.resolve();
    await Promise.resolve();

    const { updatedIds } = await setAnswerAcks('t-undo', undefined, [], { ackAll: true });
    expect(updatedIds).toEqual(['a2', 'a1']);

    const afterAckAll: ThreadAnswersReply = {
      ...page1,
      entries: [{ ...page1.entries[0], acked: true, rawUnacked: false }],
      unackedCount: 0,
    };
    expect(effectiveUnackedCount('t-undo', undefined, afterAckAll)).toBe(0);

    // Undo restores BOTH in-page 'a2' and off-page 'a1' optimistically (0 -> 2) before IPC resolves.
    const undoPromise = setAnswerAcks(
      't-undo',
      undefined,
      updatedIds.map((id) => ({ id, acked: false })),
    );
    expect(effectiveUnackedCount('t-undo', undefined, afterAckAll)).toBe(2);

    undoDeferred.resolve({
      updated: [
        { id: 'a2', acked: false, rawUnacked: true },
        { id: 'a1', acked: false, rawUnacked: true },
      ],
      totalAnswers: 2,
      unackedCount: 2,
    });
    await undoPromise;
    expect(effectiveUnackedCount('t-undo', undefined, page1)).toBe(2);
  });

  it('preserves loaded older history through oldestLoadedSeq when new answers arrive before refresh', async () => {
    const makeEntry = (seq: number) => ({
      id: `a-${seq}`,
      seq,
      kind: 'answer' as const,
      source: 'reply' as const,
      answer: `Answer ${seq}`,
      ackable: true,
      acked: false,
      rawUnacked: true,
    });
    // Start with 60 answers (seq 60..1); load page 1 (50) + page 2 (10).
    let newestSeq = 60;
    const seenInputs: Array<{ limit?: number; beforeSeq?: number }> = [];
    mockedWorkflow.mockImplementation(async (_tid, _op, input) => {
      const req = (input ?? {}) as { limit?: number; beforeSeq?: number };
      seenInputs.push(req);
      const limit = req.limit ?? 50;
      const start = req.beforeSeq !== undefined ? req.beforeSeq - 1 : newestSeq;
      const entries = [];
      for (let s = start; s >= 1 && entries.length < limit; s--) {
        entries.push(makeEntry(s));
      }
      const oldest = entries[entries.length - 1]?.seq;
      const hasMore = oldest !== undefined && oldest > 1;
      return {
        entries,
        totalAnswers: newestSeq,
        unackedCount: newestSeq,
        totalQuestions: 0,
        hasMore,
        ...(hasMore ? { nextBeforeSeq: oldest } : {}),
      };
    });

    refreshThreadAnswers('t-boundary', { limit: 50 });
    await Promise.resolve();
    await Promise.resolve();
    refreshThreadAnswers('t-boundary', { limit: 10, beforeSeq: 11, append: true });
    await Promise.resolve();
    await Promise.resolve();

    // Answer 61 arrives at the top; refresh must walk through oldestLoadedSeq (1)
    // so answer `a-1` is NOT displaced off the bottom.
    newestSeq = 61;
    refreshThreadAnswers('t-boundary', { limit: 50 });
    for (let i = 0; i < 6; i++) await Promise.resolve();

    // First refresh call fetches limit=60 (seq 61..2); because oldest fetched (2) > oldestLoadedSeq (1),
    // fetchExtent fetches the next page (beforeSeq: 2) to retain `a-1`.
    expect(seenInputs).toEqual([
      { limit: 50 },
      { limit: 10, beforeSeq: 11 },
      { limit: 60 },
      { limit: 50, beforeSeq: 2 },
    ]);
    const finalEntries = threadAnswersSnapshot('t-boundary').data!.entries;
    expect(finalEntries).toHaveLength(61);
    expect(finalEntries[0].id).toBe('a-61');
    expect(finalEntries[finalEntries.length - 1].id).toBe('a-1');
  });

  it('accumulates legacy partial pagination counts monotonically without regressing across pages', async () => {
    const p1: ThreadAnswersReply = {
      entries: Array.from({ length: 50 }, (_, idx) => ({
        id: `a-${120 - idx}`,
        seq: 120 - idx,
        kind: 'answer',
        source: 'reply',
        answer: `Answer ${120 - idx}`,
        ackable: true,
        acked: false,
        rawUnacked: true,
      })),
      totalAnswers: 100,
      unackedCount: 100,
      totalQuestions: 0,
      hasMore: true,
      nextBeforeSeq: 71,
      countsPartial: true,
    };
    const p2: ThreadAnswersReply = {
      entries: Array.from({ length: 70 }, (_, idx) => ({
        id: `a-${70 - idx}`,
        seq: 70 - idx,
        kind: 'answer',
        source: 'reply',
        answer: `Answer ${70 - idx}`,
        ackable: true,
        acked: false,
        rawUnacked: true,
      })),
      totalAnswers: 70,
      unackedCount: 70,
      totalQuestions: 0,
      hasMore: false,
      countsPartial: true,
    };
    mockedWorkflow.mockImplementation(async (_tid, _op, input) => {
      const req = (input ?? {}) as { beforeSeq?: number };
      return req.beforeSeq ? p2 : p1;
    });

    refreshThreadAnswers('t-legacy-pages');
    for (let i = 0; i < 4; i++) await Promise.resolve();
    refreshThreadAnswers('t-legacy-pages', { beforeSeq: 71, append: true });
    for (let i = 0; i < 4; i++) await Promise.resolve();

    // After appending page 2 (reaching `!hasMore`), merged counts cover all 120 answers
    // instead of regressing 100 -> 70, and `countsPartial` clears once all pages are loaded.
    const merged = threadAnswersSnapshot('t-legacy-pages').data!;
    expect(merged.entries).toHaveLength(120);
    expect(merged.totalAnswers).toBe(120);
    expect(merged.unackedCount).toBe(120);
    expect(merged.countsPartial).toBeUndefined();
  });

  it('preserves and reconciles tail history beyond MAX_REFRESH_PAGES (4,001 loaded answers)', async () => {
    const total = 4001;
    const makeEntry = (seq: number) => ({
      id: `a-${seq}`,
      seq,
      kind: 'answer' as const,
      source: 'reply' as const,
      answer: `Answer ${seq}`,
      ackable: true,
      acked: false,
      rawUnacked: true,
    });
    mockedWorkflow.mockImplementation(async (_tid, _op, input) => {
      const req = (input ?? {}) as { limit?: number; beforeSeq?: number };
      const limit = Math.min(200, req.limit ?? 50);
      const start = req.beforeSeq !== undefined ? req.beforeSeq - 1 : total;
      const entries = [];
      for (let s = start; s >= 1 && entries.length < limit; s--) {
        entries.push(makeEntry(s));
      }
      const oldest = entries[entries.length - 1]?.seq;
      const hasMore = oldest !== undefined && oldest > 1;
      return {
        entries,
        totalAnswers: total,
        unackedCount: total,
        totalQuestions: 0,
        hasMore,
        ...(hasMore ? { nextBeforeSeq: oldest } : {}),
      };
    });

    // Load all 4,001 answers (21 pages of <=200).
    refreshThreadAnswers('t-4001', { limit: 200 });
    for (let i = 0; i < 4; i++) await Promise.resolve();
    while (threadAnswersSnapshot('t-4001').data?.hasMore) {
      const cursor = threadAnswersSnapshot('t-4001').data!.nextBeforeSeq!;
      refreshThreadAnswers('t-4001', { limit: 200, beforeSeq: cursor, append: true });
      for (let i = 0; i < 4; i++) await Promise.resolve();
    }
    expect(threadAnswersSnapshot('t-4001').data!.entries).toHaveLength(4001);

    // Refresh without underlying changes: must keep all 4,001 answers (never drop a-1 at 4,000)
    // and reconcile the tail in bounded background continuation batches.
    refreshThreadAnswers('t-4001');
    for (let i = 0; i < 80; i++) await Promise.resolve();

    const after = threadAnswersSnapshot('t-4001').data!.entries;
    expect(after).toHaveLength(4001);
    expect(after[0].id).toBe('a-4001');
    expect(after[after.length - 1].id).toBe('a-1');
  });

  it('counts and clears persisted off-page legacy localStorage overrides after reload', async () => {
    const page1Only: ThreadAnswersReply = {
      entries: [
        {
          id: 'a-page1',
          seq: 20,
          kind: 'answer',
          source: 'reply',
          question: 'Recent Q',
          answer: 'Recent A',
          ackable: true,
          acked: true,
          rawUnacked: null,
        },
      ],
      totalAnswers: 2,
      unackedCount: 0,
      totalQuestions: 2,
      hasMore: true,
      nextBeforeSeq: 20,
    };
    mockedWorkflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'thread_answers') return page1Only;
      const body = input as { updates?: Array<{ id: string; acked: boolean }>; ackAll?: boolean };
      return {
        updated: [],
        unsupported: (body.updates ?? []).map((u) => u.id),
        unsupportedAll: Boolean(body.ackAll),
        failed: [],
      };
    });

    // User previously un-acked an older page-2 pre-upgrade answer on a legacy peer.
    await setAnswerAcks('t-legacy-reload', 'peer-legacy', [{ id: 'a-page2-old', acked: false }]);

    // Simulate reload: clear in-memory cache while preserving localStorage, load page 1 only.
    clearThreadAnswersForTest();
    refreshThreadAnswers('t-legacy-reload');
    for (let i = 0; i < 4; i++) await Promise.resolve();

    // Badge count must include the persisted off-page un-ack (`1`, not `0`).
    const loadedPage1 = threadAnswersSnapshot('t-legacy-reload').data!;
    expect(effectiveUnackedCount('t-legacy-reload', 'peer-legacy', loadedPage1)).toBe(1);

    // Ack all on legacy peer must also clear the off-page persisted override and return it for Undo.
    const { updatedIds } = await setAnswerAcks('t-legacy-reload', 'peer-legacy', [], {
      ackAll: true,
    });
    expect(updatedIds).toEqual(['a-page2-old']);
    expect(effectiveUnackedCount('t-legacy-reload', 'peer-legacy', loadedPage1)).toBe(0);

    // Undo restores the off-page un-ack back to 1.
    await setAnswerAcks(
      't-legacy-reload',
      'peer-legacy',
      updatedIds.map((id) => ({ id, acked: false })),
    );
    expect(effectiveUnackedCount('t-legacy-reload', 'peer-legacy', loadedPage1)).toBe(1);
  });

  it('reconciles legacy localStorage overrides on upgraded-peer Ack all while preserving Undo', async () => {
    const historicalReply: ThreadAnswersReply = {
      entries: [
        {
          id: 'a-hist',
          seq: 10,
          kind: 'answer',
          source: 'reply',
          question: 'Historical Q',
          answer: 'Historical A',
          ackable: true,
          acked: true,
          rawUnacked: null,
        },
      ],
      totalAnswers: 1,
      unackedCount: 0,
      totalQuestions: 1,
      hasMore: false,
    };

    // Phase 1: pre-capability peer — user un-acks `a-hist`, saved in localStorage.
    mockedWorkflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'thread_answers') return historicalReply;
      const body = input as { updates?: Array<{ id: string; acked: boolean }> };
      return {
        updated: [],
        unsupported: (body.updates ?? []).map((u) => u.id),
        unsupportedAll: false,
        failed: [],
      };
    });
    refreshThreadAnswers('t-upgrade');
    for (let i = 0; i < 4; i++) await Promise.resolve();
    await setAnswerAcks('t-upgrade', 'peer-upgrading', [{ id: 'a-hist', acked: false }]);
    expect(effectiveUnackedCount('t-upgrade', 'peer-upgrading', historicalReply)).toBe(1);

    // Phase 2: peer upgrades — Ack all now succeeds on the daemon, returning `updated: []`
    // because `a-hist` still lacks `unacked: true` in SQLite. Legacy override must clear so
    // the badge stays 0, and `updatedIds` must retain `a-hist` for Undo.
    const upgradedCalls: unknown[] = [];
    mockedWorkflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'thread_answers') return historicalReply;
      upgradedCalls.push(input);
      const body = input as { updates?: Array<{ id: string; acked: boolean }>; ackAll?: boolean };
      if (body.ackAll) {
        return {
          updated: [],
          unsupported: [],
          unsupportedAll: false,
          failed: [],
          totalAnswers: 1,
          unackedCount: 0,
        };
      }
      return {
        updated: (body.updates ?? []).map((u) => ({
          id: u.id,
          acked: u.acked,
          rawUnacked: !u.acked,
        })),
        unsupported: [],
        unsupportedAll: false,
        failed: [],
        totalAnswers: 1,
        unackedCount: 1,
      };
    });

    const { updatedIds } = await setAnswerAcks('t-upgrade', 'peer-upgrading', [], {
      ackAll: true,
    });
    expect(updatedIds).toEqual(['a-hist']);
    expect(effectiveUnackedCount('t-upgrade', 'peer-upgrading', historicalReply)).toBe(0);
    expect(localStorage.getItem('river-pilot-answer-ack:peer-upgrading')).toBeNull();

    // Undo persists the un-ack directly onto the upgraded daemon.
    await setAnswerAcks(
      't-upgrade',
      'peer-upgrading',
      updatedIds.map((id) => ({ id, acked: false })),
    );
    expect(upgradedCalls).toContainEqual({
      updates: [{ id: 'a-hist', acked: false }],
      ackAll: false,
    });
    expect(
      effectiveUnackedCount(
        't-upgrade',
        'peer-upgrading',
        threadAnswersSnapshot('t-upgrade').data!,
      ),
    ).toBe(1);
  });

  it('preserves persisted off-page unread overrides when bounded legacy window is empty (countsPartial)', async () => {
    const emptyPartialWindow: ThreadAnswersReply = {
      entries: [],
      totalAnswers: 0,
      unackedCount: 0,
      totalQuestions: 0,
      hasMore: true,
      nextBeforeSeq: 500,
      countsPartial: true,
    };
    const fallbackKey = 'river-pilot-answer-ack:peer-empty-partial';
    localStorage.setItem(
      fallbackKey,
      JSON.stringify({
        't-empty-partial\0a-old-99': { acked: false, baseRawUnacked: null },
      }),
    );

    mockedWorkflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'thread_answers') return emptyPartialWindow;
      const body = (input ?? {}) as { updates?: Array<{ id: string }>; ackAll?: boolean };
      return {
        updated: [],
        unsupported: body.ackAll ? [] : (body.updates ?? []).map((u) => u.id),
        unsupportedAll: Boolean(body.ackAll),
        failed: [],
      };
    });

    refreshThreadAnswers('t-empty-partial');
    for (let i = 0; i < 4; i++) await Promise.resolve();

    const loaded = threadAnswersSnapshot('t-empty-partial').data!;
    expect(effectiveUnackedCount('t-empty-partial', 'peer-empty-partial', loaded)).toBe(1);

    // Ack all clears the off-page override and returns its ID for Undo.
    const { updatedIds } = await setAnswerAcks('t-empty-partial', 'peer-empty-partial', [], {
      ackAll: true,
    });
    expect(updatedIds).toEqual(['a-old-99']);
    expect(effectiveUnackedCount('t-empty-partial', 'peer-empty-partial', loaded)).toBe(0);

    // Undo restores the persisted off-page unread override.
    await setAnswerAcks(
      't-empty-partial',
      'peer-empty-partial',
      updatedIds.map((id) => ({ id, acked: false })),
    );
    expect(effectiveUnackedCount('t-empty-partial', 'peer-empty-partial', loaded)).toBe(1);
  });

  it('does not subtract unscanned off-page acked legacy overrides from partial counts', async () => {
    // Rolled-back pre-capability peer: an older unscanned answer `a-old-rolledback`
    // retained `unacked: true` and was acked locally (`{acked: true, baseRawUnacked: true}`),
    // while the current bounded partial window contains a newer unread answer `a-new`.
    const partialPage1: ThreadAnswersReply = {
      entries: [
        {
          id: 'a-new',
          seq: 800,
          kind: 'answer',
          source: 'reply',
          question: 'New Q',
          answer: 'New unread answer',
          ackable: true,
          acked: false,
          rawUnacked: true,
        },
      ],
      totalAnswers: 1,
      unackedCount: 1,
      totalQuestions: 1,
      hasMore: true,
      nextBeforeSeq: 800,
      countsPartial: true,
    };
    const partialPage2: ThreadAnswersReply = {
      entries: [
        {
          id: 'a-old-rolledback',
          seq: 100,
          kind: 'answer',
          source: 'reply',
          question: 'Old Q',
          answer: 'Old answer acked locally',
          ackable: true,
          acked: false,
          rawUnacked: true,
        },
      ],
      totalAnswers: 1,
      unackedCount: 1,
      totalQuestions: 1,
      hasMore: false,
      countsPartial: true,
    };
    localStorage.setItem(
      'river-pilot-answer-ack:peer-rollback',
      JSON.stringify({
        't-rollback\0a-old-rolledback': { acked: true, baseRawUnacked: true },
      }),
    );

    mockedWorkflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'thread_answers') {
        const req = (input ?? {}) as { beforeSeq?: number };
        return req.beforeSeq ? partialPage2 : partialPage1;
      }
      const body = (input ?? {}) as { updates?: Array<{ id: string }>; ackAll?: boolean };
      return {
        updated: [],
        unsupported: body.ackAll ? [] : (body.updates ?? []).map((u) => u.id),
        unsupportedAll: Boolean(body.ackAll),
        failed: [],
      };
    });

    refreshThreadAnswers('t-rollback');
    for (let i = 0; i < 4; i++) await Promise.resolve();

    // Unscanned off-page acked override must NOT subtract from `a-new`'s unread count.
    const page1 = threadAnswersSnapshot('t-rollback').data!;
    expect(effectiveUnackedCount('t-rollback', 'peer-rollback', page1)).toBe(1);

    // Once page 2 loads `a-old-rolledback` into `entries`, its override applies cleanly
    // against the accumulated count (2 raw unread - 1 acked `a-old-rolledback` = 1).
    refreshThreadAnswers('t-rollback', { beforeSeq: 800, append: true });
    for (let i = 0; i < 4; i++) await Promise.resolve();
    const merged = threadAnswersSnapshot('t-rollback').data!;
    expect(effectiveUnackedCount('t-rollback', 'peer-rollback', merged)).toBe(1);

    // Ack all acknowledges `a-new` and drops effective count to 0.
    const { updatedIds } = await setAnswerAcks('t-rollback', 'peer-rollback', [], {
      ackAll: true,
    });
    expect(updatedIds).toEqual(['a-new']);
    expect(effectiveUnackedCount('t-rollback', 'peer-rollback', merged)).toBe(0);
  });

  it('preserves Ack -> Undo -> reload off-page unread overrides matching baseRawUnacked without double-counting', async () => {
    const olderWithRawUnacked: ThreadAnswersReply = {
      entries: [
        {
          id: 'a-rolled-old',
          seq: 100,
          kind: 'answer',
          source: 'reply',
          question: 'Old Q',
          answer: 'Old answer retaining unacked: true',
          ackable: true,
          acked: false,
          rawUnacked: true,
        },
      ],
      totalAnswers: 1,
      unackedCount: 1,
      totalQuestions: 1,
      hasMore: false,
    };
    const partialAckedWindow: ThreadAnswersReply = {
      entries: [
        {
          id: 'a-recent-acked',
          seq: 900,
          kind: 'answer',
          source: 'reply',
          question: 'Recent Q',
          answer: 'Recent acknowledged answer',
          ackable: true,
          acked: true,
          rawUnacked: null,
        },
      ],
      totalAnswers: 1,
      unackedCount: 0,
      totalQuestions: 1,
      hasMore: true,
      nextBeforeSeq: 900,
      countsPartial: true,
    };
    const authoritativeFullTotals: ThreadAnswersReply = {
      entries: partialAckedWindow.entries,
      totalAnswers: 2,
      unackedCount: 1, // already includes `a-rolled-old`
      totalQuestions: 2,
      hasMore: true,
      nextBeforeSeq: 900,
    };

    let currentReply = olderWithRawUnacked;
    mockedWorkflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'thread_answers') return currentReply;
      const body = (input ?? {}) as { updates?: Array<{ id: string }>; ackAll?: boolean };
      return {
        updated: [],
        unsupported: body.ackAll ? [] : (body.updates ?? []).map((u) => u.id),
        unsupportedAll: Boolean(body.ackAll),
        failed: [],
      };
    });

    // 1. Load `a-rolled-old`, Ack it, then Undo (persists `{acked: false, baseRawUnacked: true}`).
    refreshThreadAnswers('t-ack-undo-reload');
    for (let i = 0; i < 4; i++) await Promise.resolve();
    await setAnswerAcks('t-ack-undo-reload', 'peer-ack-undo', [
      { id: 'a-rolled-old', acked: true },
    ]);
    await setAnswerAcks('t-ack-undo-reload', 'peer-ack-undo', [
      { id: 'a-rolled-old', acked: false },
    ]);

    // 2. Simulate reload into a partial bounded window excluding `a-rolled-old` where
    //    every scanned answer is already acknowledged.
    clearThreadAnswersForTest();
    currentReply = partialAckedWindow;
    refreshThreadAnswers('t-ack-undo-reload');
    for (let i = 0; i < 4; i++) await Promise.resolve();

    const reloadedPartial = threadAnswersSnapshot('t-ack-undo-reload').data!;
    expect(effectiveUnackedCount('t-ack-undo-reload', 'peer-ack-undo', reloadedPartial)).toBe(1);

    // 3. Authoritative non-partial total (already counting `a-rolled-old`) must NOT double-count (stays 1, not 2).
    expect(
      effectiveUnackedCount('t-ack-undo-reload', 'peer-ack-undo', authoritativeFullTotals),
    ).toBe(1);

    // 4. Ack all clears the known off-page unread override and drops count to 0.
    const { updatedIds } = await setAnswerAcks('t-ack-undo-reload', 'peer-ack-undo', [], {
      ackAll: true,
    });
    expect(updatedIds).toEqual(['a-rolled-old']);
    expect(effectiveUnackedCount('t-ack-undo-reload', 'peer-ack-undo', reloadedPartial)).toBe(0);
  });

  it('reloads a fully locally-acknowledged 120-answer rolled-back legacy thread with 0 unread (no phantom 50+ badge)', async () => {
    const allEntries = Array.from({ length: 120 }, (_, idx) => ({
      id: `a-${120 - idx}`,
      seq: 120 - idx,
      kind: 'answer' as const,
      source: 'reply' as const,
      answer: `Answer ${120 - idx}`,
      ackable: true,
      acked: false,
      rawUnacked: true,
    }));
    // Simulate a partial page-1 reply returning 50 entries (even if an older hub
    // reported 100 scanned answers in `unackedCount`).
    const page1Partial: ThreadAnswersReply = {
      entries: allEntries.slice(0, 50),
      totalAnswers: 100,
      unackedCount: 100,
      totalQuestions: 0,
      hasMore: true,
      nextBeforeSeq: 71,
      countsPartial: true,
    };
    const page2Partial: ThreadAnswersReply = {
      entries: allEntries.slice(50, 120),
      totalAnswers: 70,
      unackedCount: 70,
      totalQuestions: 0,
      hasMore: false,
      countsPartial: true,
    };

    mockedWorkflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'thread_answers') {
        const req = (input ?? {}) as { beforeSeq?: number };
        return req.beforeSeq ? page2Partial : page1Partial;
      }
      const body = (input ?? {}) as { updates?: Array<{ id: string }>; ackAll?: boolean };
      return {
        updated: [],
        unsupported: body.ackAll ? [] : (body.updates ?? []).map((u) => u.id),
        unsupportedAll: Boolean(body.ackAll),
        failed: [],
      };
    });

    // 1. Load all 120 answers and Ack all locally.
    refreshThreadAnswers('t-120-acked');
    for (let i = 0; i < 4; i++) await Promise.resolve();
    refreshThreadAnswers('t-120-acked', { beforeSeq: 71, append: true });
    for (let i = 0; i < 4; i++) await Promise.resolve();
    expect(threadAnswersSnapshot('t-120-acked').data!.entries).toHaveLength(120);

    const { updatedIds } = await setAnswerAcks('t-120-acked', 'peer-120', [], { ackAll: true });
    expect(updatedIds).toHaveLength(120);
    expect(
      effectiveUnackedCount('t-120-acked', 'peer-120', threadAnswersSnapshot('t-120-acked').data!),
    ).toBe(0);

    // 2. Reload into partial page 1 (50 entries, `countsPartial: true`):
    //    must show 0 unread instead of a phantom 50+ badge that Ack all cannot clear.
    clearThreadAnswersForTest();
    refreshThreadAnswers('t-120-acked');
    for (let i = 0; i < 4; i++) await Promise.resolve();
    const reloaded = threadAnswersSnapshot('t-120-acked').data!;
    expect(reloaded.entries).toHaveLength(50);
    expect(effectiveUnackedCount('t-120-acked', 'peer-120', reloaded)).toBe(0);

    // 3. Un-acking one off-page answer outside page 1 still surfaces 1 unread and lets Ack all clear it.
    const saved = JSON.parse(localStorage.getItem('river-pilot-answer-ack:peer-120')!) as Record<
      string,
      { acked: boolean; baseRawUnacked: boolean | null }
    >;
    saved['t-120-acked\0a-10'] = { acked: false, baseRawUnacked: true };
    localStorage.setItem('river-pilot-answer-ack:peer-120', JSON.stringify(saved));
    clearThreadAnswersForTest();
    refreshThreadAnswers('t-120-acked');
    for (let i = 0; i < 4; i++) await Promise.resolve();
    const withOneOffPageUnread = threadAnswersSnapshot('t-120-acked').data!;
    expect(effectiveUnackedCount('t-120-acked', 'peer-120', withOneOffPageUnread)).toBe(1);
    const cleared = await setAnswerAcks('t-120-acked', 'peer-120', [], { ackAll: true });
    expect(cleared.updatedIds).toEqual(['a-10']);
    expect(effectiveUnackedCount('t-120-acked', 'peer-120', withOneOffPageUnread)).toBe(0);
  });

  it('fetches unloaded legacy pages during Ack all so 80 unread answers clear completely without preloading', async () => {
    const all80 = Array.from({ length: 80 }, (_, idx) => ({
      id: `n-${80 - idx}`,
      seq: 80 - idx,
      kind: 'answer' as const,
      source: 'notify_user' as const,
      answer: `Notification ${80 - idx}`,
      ackable: true,
      acked: false,
      rawUnacked: true,
    }));
    const page1Of80: ThreadAnswersReply = {
      entries: all80.slice(0, 50),
      totalAnswers: 80,
      unackedCount: 80,
      totalQuestions: 0,
      hasMore: true,
      nextBeforeSeq: 31,
    };
    const page2Of80: ThreadAnswersReply = {
      entries: all80.slice(50, 80),
      totalAnswers: 30,
      unackedCount: 30,
      totalQuestions: 0,
      hasMore: false,
      countsPartial: true,
    };

    mockedWorkflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'thread_answers') {
        const req = (input ?? {}) as { beforeSeq?: number };
        return req.beforeSeq === 31 ? page2Of80 : page1Of80;
      }
      const body = (input ?? {}) as { updates?: Array<{ id: string }>; ackAll?: boolean };
      return {
        updated: [],
        unsupported: body.ackAll ? [] : (body.updates ?? []).map((u) => u.id),
        unsupportedAll: Boolean(body.ackAll),
        failed: [],
      };
    });

    // Load page 1 only (50 of 80 unread notifications) — do NOT manually load page 2.
    refreshThreadAnswers('t-legacy-80');
    for (let i = 0; i < 4; i++) await Promise.resolve();
    const initial = threadAnswersSnapshot('t-legacy-80').data!;
    expect(initial.entries).toHaveLength(50);
    expect(effectiveUnackedCount('t-legacy-80', 'peer-80', initial)).toBe(80);

    // Ack all fetches the remaining 30 unloaded answers in a bounded batch and clears all 80.
    const { updatedIds } = await setAnswerAcks('t-legacy-80', 'peer-80', [], { ackAll: true });
    expect(updatedIds).toHaveLength(80);
    expect(effectiveUnackedCount('t-legacy-80', 'peer-80', initial)).toBe(0);

    // Reloading into page 1 only must keep the unread count at 0 (no stuck 30 badge).
    clearThreadAnswersForTest();
    refreshThreadAnswers('t-legacy-80');
    for (let i = 0; i < 4; i++) await Promise.resolve();
    const reloaded = threadAnswersSnapshot('t-legacy-80').data!;
    expect(reloaded.entries).toHaveLength(50);
    expect(effectiveUnackedCount('t-legacy-80', 'peer-80', reloaded)).toBe(0);

    // Undo restores all 80 answers (50 loaded + 30 off-page).
    await setAnswerAcks(
      't-legacy-80',
      'peer-80',
      updatedIds.map((id) => ({ id, acked: false })),
    );
    expect(effectiveUnackedCount('t-legacy-80', 'peer-80', reloaded)).toBe(80);
  });

  it('continues legacy Ack all across >20 pages (4,051 unread answers) and preserves full Undo', async () => {
    const total = 4051;
    const makeEntry = (seq: number) => ({
      id: `a-${seq}`,
      seq,
      kind: 'answer' as const,
      source: 'reply' as const,
      answer: `Answer ${seq}`,
      ackable: true,
      acked: false,
      rawUnacked: true,
    });

    mockedWorkflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'thread_answers') {
        const req = (input ?? {}) as { limit?: number; beforeSeq?: number };
        const limit = Math.min(200, req.limit ?? 50);
        const start = req.beforeSeq !== undefined ? req.beforeSeq - 1 : total;
        const entries = [];
        for (let s = start; s >= 1 && entries.length < limit; s--) {
          entries.push(makeEntry(s));
        }
        const oldest = entries[entries.length - 1]?.seq;
        const hasMore = oldest !== undefined && oldest > 1;
        return {
          entries,
          totalAnswers: entries.length,
          unackedCount: entries.length,
          totalQuestions: 0,
          hasMore,
          ...(hasMore ? { nextBeforeSeq: oldest } : {}),
          countsPartial: true,
        };
      }
      const body = (input ?? {}) as { updates?: Array<{ id: string }>; ackAll?: boolean };
      return {
        updated: [],
        unsupported: body.ackAll ? [] : (body.updates ?? []).map((u) => u.id),
        unsupportedAll: Boolean(body.ackAll),
        failed: [],
      };
    });

    // Load only page 1 (50 of 4,051 unread answers -> 4,001 remaining across 21 pages).
    refreshThreadAnswers('t-legacy-4051');
    for (let i = 0; i < 4; i++) await Promise.resolve();
    const page1 = threadAnswersSnapshot('t-legacy-4051').data!;
    expect(page1.entries).toHaveLength(50);
    expect(effectiveUnackedCount('t-legacy-4051', 'peer-4051', page1)).toBe(50);

    // Ack all continues in bounded batches past the 20-page mark and clears all 4,051 answers including a-1.
    const { updatedIds } = await setAnswerAcks('t-legacy-4051', 'peer-4051', [], { ackAll: true });
    expect(updatedIds).toHaveLength(total);
    expect(updatedIds).toContain('a-4051');
    expect(updatedIds).toContain('a-1');
    expect(effectiveUnackedCount('t-legacy-4051', 'peer-4051', page1)).toBe(0);
    expect(effectiveAnswerAcked('t-legacy-4051', 'peer-4051', makeEntry(1))).toBe(true);

    // Reloading page 1 still reports 0 unread.
    clearThreadAnswersForTest();
    refreshThreadAnswers('t-legacy-4051');
    for (let i = 0; i < 4; i++) await Promise.resolve();
    const reloaded = threadAnswersSnapshot('t-legacy-4051').data!;
    expect(effectiveUnackedCount('t-legacy-4051', 'peer-4051', reloaded)).toBe(0);

    // Undo restores all 4,051 answers (50 loaded + 4,001 off-page, including a-1).
    await setAnswerAcks(
      't-legacy-4051',
      'peer-4051',
      updatedIds.map((id) => ({ id, acked: false })),
    );
    expect(effectiveUnackedCount('t-legacy-4051', 'peer-4051', reloaded)).toBe(total);
    expect(effectiveAnswerAcked('t-legacy-4051', 'peer-4051', makeEntry(1))).toBe(false);
  });

  it('persists resumable continuation progress when legacy Ack all disconnects mid-pagination', async () => {
    const all120 = Array.from({ length: 120 }, (_, idx) => ({
      id: `a-${120 - idx}`,
      seq: 120 - idx,
      kind: 'answer' as const,
      source: 'reply' as const,
      answer: `Answer ${120 - idx}`,
      ackable: true,
      acked: false,
      rawUnacked: true,
    }));
    const page1: ThreadAnswersReply = {
      entries: all120.slice(0, 50),
      totalAnswers: 50,
      unackedCount: 50,
      totalQuestions: 0,
      hasMore: true,
      nextBeforeSeq: 71,
      countsPartial: true,
    };
    const page2: ThreadAnswersReply = {
      entries: all120.slice(50, 120),
      totalAnswers: 70,
      unackedCount: 70,
      totalQuestions: 0,
      hasMore: false,
      countsPartial: true,
    };

    let disconnected = true;
    const requestedBeforeSeqs: Array<number | undefined> = [];
    mockedWorkflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'thread_answers') {
        const req = (input ?? {}) as { beforeSeq?: number };
        requestedBeforeSeqs.push(req.beforeSeq);
        if (req.beforeSeq === 71) {
          if (disconnected) throw new Error('peer disconnected');
          return page2;
        }
        return page1;
      }
      const body = (input ?? {}) as { updates?: Array<{ id: string }>; ackAll?: boolean };
      return {
        updated: [],
        unsupported: body.ackAll ? [] : (body.updates ?? []).map((u) => u.id),
        unsupportedAll: Boolean(body.ackAll),
        failed: [],
      };
    });

    // 1. Load page 1 (50 of 120) and click Ack all while page 2 disconnects.
    refreshThreadAnswers('t-legacy-disconnect');
    for (let i = 0; i < 4; i++) await Promise.resolve();

    const partial = await setAnswerAcks('t-legacy-disconnect', 'peer-disc', [], { ackAll: true });
    expect(partial.incomplete).toBe(true);
    expect(partial.nextBeforeSeq).toBe(71);
    expect(partial.updatedIds).toHaveLength(50);
    expect(mockedReport).toHaveBeenCalledTimes(1);
    expect(pendingAckAllResumeCursor('t-legacy-disconnect', 'peer-disc')).toBe(71);

    // 2. Simulate reload — persisted resume cursor survives so Retry Ack all remains available.
    clearThreadAnswersForTest();
    refreshThreadAnswers('t-legacy-disconnect');
    for (let i = 0; i < 4; i++) await Promise.resolve();
    expect(pendingAckAllResumeCursor('t-legacy-disconnect', 'peer-disc')).toBe(71);

    // 3. Reconnect and resume Ack all — picks up at beforeSeq 71, commits remaining 70, clears cursor.
    disconnected = false;
    requestedBeforeSeqs.length = 0;
    const resumed = await setAnswerAcks('t-legacy-disconnect', 'peer-disc', [], { ackAll: true });
    expect(resumed.incomplete).toBeUndefined();
    expect(resumed.updatedIds).toHaveLength(70);
    expect(requestedBeforeSeqs).toEqual([71]);
    expect(pendingAckAllResumeCursor('t-legacy-disconnect', 'peer-disc')).toBeUndefined();
    expect(effectiveAnswerAcked('t-legacy-disconnect', 'peer-disc', all120[119])).toBe(true);

    // 4. Undo reverses all 120 committed IDs (50 from attempt 1 + 70 from resumed attempt 2).
    const allCommitted = [...partial.updatedIds, ...resumed.updatedIds];
    expect(allCommitted).toHaveLength(120);
    await setAnswerAcks(
      't-legacy-disconnect',
      'peer-disc',
      allCommitted.map((id) => ({ id, acked: false })),
    );
    expect(effectiveAnswerAcked('t-legacy-disconnect', 'peer-disc', all120[0])).toBe(false);
    expect(effectiveAnswerAcked('t-legacy-disconnect', 'peer-disc', all120[119])).toBe(false);
    clearAckAllResume('t-legacy-disconnect', 'peer-disc');
  });

  it('rolls back without persisting localStorage fallback when a capable owner is offline, then succeeds on reconnect', async () => {
    const cachedReply: ThreadAnswersReply = {
      entries: [
        {
          id: 'a-cap-1',
          seq: 10,
          kind: 'answer',
          source: 'reply',
          question: 'Q',
          answer: 'Cached answer on capable peer',
          ackable: true,
          acked: false,
          rawUnacked: true,
        },
      ],
      totalAnswers: 1,
      unackedCount: 1,
      totalQuestions: 1,
      hasMore: false,
    };

    let online = false;
    mockedWorkflow.mockImplementation(async (_tid, op) => {
      if (op === 'thread_answers') return cachedReply;
      if (!online) {
        return {
          updated: [],
          unsupported: [],
          unsupportedAll: false,
          failed: [{ id: 'a-cap-1', error: 'peer is offline' }],
        };
      }
      return {
        updated: [{ id: 'a-cap-1', acked: true }],
        unsupported: [],
        unsupportedAll: false,
        failed: [],
        totalAnswers: 1,
        unackedCount: 0,
      };
    });

    refreshThreadAnswers('t-cap-offline');
    for (let i = 0; i < 4; i++) await Promise.resolve();
    const loaded = threadAnswersSnapshot('t-cap-offline').data!;
    expect(effectiveUnackedCount('t-cap-offline', 'peer-cap', loaded)).toBe(1);

    // Offline Ack fails without writing localStorage fallback and rolls back optimistic state.
    const offlineResult = await setAnswerAcks('t-cap-offline', 'peer-cap', [
      { id: 'a-cap-1', acked: true },
    ]);
    expect(offlineResult.updatedIds).toEqual([]);
    expect(mockedReport).toHaveBeenCalledTimes(1);
    expect(localStorage.getItem('river-pilot-answer-ack:peer-cap')).toBeNull();
    expect(effectiveAnswerAcked('t-cap-offline', 'peer-cap', loaded.entries[0])).toBe(false);
    expect(effectiveUnackedCount('t-cap-offline', 'peer-cap', loaded)).toBe(1);

    // Reconnecting persists cleanly on the owner and updates authoritative counts.
    online = true;
    const onlineResult = await setAnswerAcks('t-cap-offline', 'peer-cap', [
      { id: 'a-cap-1', acked: true },
    ]);
    expect(onlineResult.updatedIds).toEqual(['a-cap-1']);
    expect(localStorage.getItem('river-pilot-answer-ack:peer-cap')).toBeNull();
    const updated = threadAnswersSnapshot('t-cap-offline').data!;
    expect(effectiveAnswerAcked('t-cap-offline', 'peer-cap', updated.entries[0])).toBe(true);
    expect(effectiveUnackedCount('t-cap-offline', 'peer-cap', updated)).toBe(0);
  });

  it('never drops a queued full refresh behind an in-flight or queued append read', async () => {
    const makeReply = (ids: number[]): ThreadAnswersReply => ({
      entries: ids.map((seq) => ({
        id: `a-${seq}`,
        seq,
        kind: 'answer',
        source: 'reply',
        answer: `Answer ${seq}`,
        ackable: true,
        acked: false,
        rawUnacked: true,
      })),
      totalAnswers: ids.length,
      unackedCount: ids.length,
      totalQuestions: 0,
      hasMore: false,
    });

    const deferreds: Array<{
      input: { beforeSeq?: number; limit?: number };
      resolve: (reply: ThreadAnswersReply) => void;
    }> = [];
    mockedWorkflow.mockImplementation(
      (_tid, _op, input) =>
        new Promise<ThreadAnswersReply>((resolve) => {
          deferreds.push({
            input: (input ?? {}) as { beforeSeq?: number; limit?: number },
            resolve,
          });
        }),
    );

    // Initial load: [a-10]
    refreshThreadAnswers('t-coalesce');
    expect(deferreds).toHaveLength(1);
    deferreds.shift()!.resolve(makeReply([10]));
    for (let i = 0; i < 4; i++) await Promise.resolve();

    // Case A: in-flight append(beforeSeq: 10), then queued append(beforeSeq: 5), then full refresh.
    // Neither append nor full refresh may be dropped.
    refreshThreadAnswers('t-coalesce', { beforeSeq: 10, append: true });
    refreshThreadAnswers('t-coalesce', { beforeSeq: 5, append: true });
    refreshThreadAnswers('t-coalesce');
    expect(deferreds).toHaveLength(1);
    expect(deferreds[0].input.beforeSeq).toBe(10);

    // Resolve in-flight append -> drains queued append(beforeSeq: 5).
    deferreds.shift()!.resolve(makeReply([8]));
    for (let i = 0; i < 4; i++) await Promise.resolve();
    expect(deferreds).toHaveLength(1);
    expect(deferreds[0].input.beforeSeq).toBe(5);

    // Resolve queued append -> drains queued full refresh (no beforeSeq).
    deferreds.shift()!.resolve(makeReply([3]));
    for (let i = 0; i < 4; i++) await Promise.resolve();
    expect(deferreds).toHaveLength(1);
    expect(deferreds[0].input.beforeSeq).toBeUndefined();

    // Resolve full refresh -> new top item a-20 lands alongside older pages.
    deferreds.shift()!.resolve(makeReply([20, 10, 8, 3]));
    for (let i = 0; i < 4; i++) await Promise.resolve();
    expect(threadAnswersSnapshot('t-coalesce').data!.entries.map((e) => e.id)).toEqual([
      'a-20',
      'a-10',
      'a-8',
      'a-3',
    ]);

    // Case B: reverse arrival order — in-flight append, then queued full refresh, then append.
    refreshThreadAnswers('t-coalesce', { beforeSeq: 3, append: true });
    refreshThreadAnswers('t-coalesce');
    refreshThreadAnswers('t-coalesce', { beforeSeq: 2, append: true });
    expect(deferreds).toHaveLength(1);
    deferreds.shift()!.resolve(makeReply([2]));
    for (let i = 0; i < 4; i++) await Promise.resolve();
    // Drains queued append(beforeSeq: 2), keeping queued full refresh intact.
    expect(deferreds).toHaveLength(1);
    expect(deferreds[0].input.beforeSeq).toBe(2);
    deferreds.shift()!.resolve(makeReply([1]));
    for (let i = 0; i < 4; i++) await Promise.resolve();
    // Then drains the full refresh so top item a-25 arrives.
    expect(deferreds).toHaveLength(1);
    expect(deferreds[0].input.beforeSeq).toBeUndefined();
    deferreds.shift()!.resolve(makeReply([25, 20, 10, 8, 3, 2, 1]));
    for (let i = 0; i < 4; i++) await Promise.resolve();
    expect(threadAnswersSnapshot('t-coalesce').data!.entries[0].id).toBe('a-25');
  });

  it('persists autoAckAnswersOnJump preference cleanly', () => {
    expect(autoAckAnswersOnJump.get()).toBe('off');
    autoAckAnswersOnJump.set('on');
    expect(autoAckAnswersOnJump.get()).toBe('on');
    autoAckAnswersOnJump.set('off');
    expect(autoAckAnswersOnJump.get()).toBe('off');
  });
});
