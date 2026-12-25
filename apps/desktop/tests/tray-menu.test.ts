import { describe, expect, it } from 'vitest';
import {
  buildTrayState,
  formatTrayLabel,
  pendingTrayControlsKey,
  TRAY_LABEL_MAX_CHARS,
  TRAY_MAX_NEEDS,
  TRAY_MAX_RECENT,
  trayStateKey,
} from '../src/trayMenu';
import type { Item, NeedsHuman, Thread } from '../src/types';

function makeThread(id: string, patch: Partial<Thread> = {}): Thread {
  return {
    id,
    title: `Thread ${id}`,
    cwd: '/tmp/repo',
    model: 'gpt-5.5',
    effort: 'high',
    window: 0,
    contextWindow: null,
    instructions: '',
    placement: 'active',
    hold: '',
    position: 0,
    draft: '',
    document: '',
    scroll: 0,
    status: 'idle',
    unread: false,
    untitled: false,
    queuePaused: false,
    warp: null,
    ...patch,
  };
}

function makeNeed(id: string, patch: Partial<NeedsHuman> = {}): NeedsHuman {
  return {
    id,
    dismissed: false,
    version: 'v1',
    kind: 'decision',
    title: `Need ${id}`,
    url: 'thread:t1',
    threadId: 't1',
    threadTitle: 'Thread t1',
    since: '2026-12-09T10:00:00Z',
    ...patch,
  };
}

describe('trayMenu', () => {
  it('returns none badge and empty sections when there are no threads or needs', () => {
    const state = buildTrayState({
      threads: [],
      needsHuman: [],
      isUnread: (t) => t.unread,
    });
    expect(state).toEqual({
      badge: 'none',
      needsCount: 0,
      unreadCount: 0,
      needs: [],
      recent: [],
    });
  });

  it('orders recent threads by lastUsedAt descending and excludes deleted, retired, failed provisional, and unused untitled threads', () => {
    const threads = [
      makeThread('older', { title: 'Older', lastUsedAt: '2026-12-09T09:00:00Z' }),
      makeThread('newest', { title: 'Newest', lastUsedAt: '2026-12-09T12:00:00Z' }),
      makeThread('mid', { title: 'Middle', lastUsedAt: '2026-12-09T11:00:00Z' }),
      makeThread('fourth', { title: 'Fourth', lastUsedAt: '2026-12-09T08:00:00Z' }),
      makeThread('deleted', { deleted: true, lastUsedAt: '2026-12-09T13:00:00Z' }),
      makeThread('retired', { placement: 'retired', lastUsedAt: '2026-12-09T13:00:00Z' }),
      makeThread('failed-prov', {
        provisional: { failed: 'error' },
        lastUsedAt: '2026-12-09T13:00:00Z',
      }),
      makeThread('empty-new', {
        title: 'New thread',
        untitled: true,
        lastUsedAt: '2026-12-09T13:00:00Z',
      }),
      makeThread('used-untitled', {
        title: '   ',
        untitled: true,
        lastUsedAt: '2026-12-09T10:00:00Z',
      }),
    ];

    const state = buildTrayState({
      threads,
      needsHuman: [],
      closableIds: new Set(['empty-new']),
      isUnread: (t) => t.unread,
    });
    expect(state.badge).toBe('none');
    expect(state.recent.map((t) => t.id)).toEqual([
      'newest',
      'mid',
      'used-untitled',
      'older',
      'fourth',
    ]);
    expect(state.recent[2].label).toBe('New thread');

    // Once the untitled thread leaves `closableIds`, it appears in Recent.
    const afterUse = buildTrayState({
      threads,
      needsHuman: [],
      closableIds: new Set(),
      isUnread: (t) => t.unread,
    });
    expect(afterUse.recent[0].id).toBe('empty-new');
  });

  it('ignores non-control streaming items in pendingTrayControlsKey', () => {
    const base: Item[] = [
      { id: 'u1', threadId: 't1', kind: 'user', text: 'hi', state: 'complete' },
      { id: 'a1', threadId: 't1', kind: 'assistant', text: 'stream', state: 'running' },
    ];
    expect(pendingTrayControlsKey(base)).toBe('');
    expect(
      pendingTrayControlsKey([
        ...base,
        { id: 'a1', threadId: 't1', kind: 'assistant', text: 'stream more', state: 'running' },
      ]),
    ).toBe('');
    expect(
      pendingTrayControlsKey([
        ...base,
        { id: 'q1', threadId: 't1', kind: 'question', text: 'Continue?', state: 'pending' },
      ]),
    ).toContain('Continue?');
  });

  it('sets unread badge when unread live threads exist and no needs are open', () => {
    const threads = [
      makeThread('t1', { unread: true, lastUsedAt: '2026-12-09T12:00:00Z' }),
      makeThread('t2', { unread: true, placement: 'retired', lastUsedAt: '2026-12-09T11:00:00Z' }),
      makeThread('t3', { unread: false, lastUsedAt: '2026-12-09T10:00:00Z' }),
    ];

    const state = buildTrayState({
      threads,
      needsHuman: [],
      isUnread: (t) => t.unread,
    });
    expect(state.badge).toBe('unread');
    expect(state.unreadCount).toBe(1);
    expect(state.needsCount).toBe(0);
  });

  it('prioritizes needs_you badge over unread and orders pausing, priority, and recency', () => {
    const threads = [
      makeThread('t1', { title: 'Deploy', unread: true, lastUsedAt: '2026-12-09T12:00:00Z' }),
      makeThread('t2', { title: 'Auth', lastUsedAt: '2026-12-09T11:00:00Z' }),
    ];
    const needs: NeedsHuman[] = [
      makeNeed('d-p2', {
        kind: 'decision',
        priority: 'p2',
        title: 'Low urgency decision',
        since: '2026-12-09T12:00:00Z',
        threadId: 't1',
      }),
      makeNeed('d-p0', {
        kind: 'decision',
        priority: 'p0',
        title: 'Urgent decision',
        since: '2026-12-09T10:00:00Z',
        threadId: 't1',
      }),
      makeNeed('q1', {
        kind: 'question',
        title: 'Which region?',
        itemId: 'item-q1',
        since: '2026-12-09T09:00:00Z',
        threadId: 't2',
      }),
      makeNeed('dismissed', {
        dismissed: true,
        kind: 'question',
        title: 'Dismissed question',
        threadId: 't2',
      }),
      makeNeed('pr-failed', {
        kind: 'pr_failed',
        title: 'CI failure is not a human need',
        threadId: 't1',
      }),
    ];

    const state = buildTrayState({
      threads,
      needsHuman: needs,
      isUnread: (t) => t.unread,
    });
    expect(state.badge).toBe('needs_you');
    expect(state.needsCount).toBe(3);
    expect(state.unreadCount).toBe(1);
    expect(state.needs.map((n) => n.id)).toEqual(['q1', 'd-p0', 'd-p2']);
    expect(state.needs[0]).toEqual({
      id: 'q1',
      label: 'Which region?',
      threadId: 't2',
      itemId: 'item-q1',
    });
  });

  it('lists a decision without a priority after p3, and equally urgent ones newest first', () => {
    const needs = [
      makeNeed('none-old', { since: '2026-12-09T08:00:00Z' }),
      makeNeed('p3', { priority: 'p3', since: '2026-12-09T07:00:00Z' }),
      makeNeed('none-new', { since: '2026-12-09T09:00:00Z' }),
      makeNeed('p1-old', { priority: 'p1', since: '2026-12-09T06:00:00Z' }),
      makeNeed('p1-new', { priority: 'p1', since: '2026-12-09T10:00:00Z' }),
    ];
    const state = buildTrayState({
      threads: [makeThread('t1')],
      needsHuman: needs,
      isUnread: () => false,
    });
    expect(state.needs.map((n) => n.id)).toEqual([
      'p1-new',
      'p1-old',
      'p3',
      'none-new',
      'none-old',
    ]);
  });

  it('filters locally resolved controls and held answers and falls back to pending items', () => {
    const threads = [makeThread('t1', { title: 'Worker' })];
    const needs: NeedsHuman[] = [
      makeNeed('n-resolved', {
        kind: 'approval',
        title: 'Run rm -rf',
        threadId: 't1',
        itemId: 'a1',
      }),
      makeNeed('n-held', {
        kind: 'question',
        title: 'Ship now?',
        threadId: 't1',
        itemId: 'q1',
      }),
    ];
    const items: Item[] = [
      {
        id: 'q2',
        threadId: 't1',
        kind: 'question',
        text: 'Fallback pending question',
        state: 'pending',
        at: '2026-12-09T12:30:00Z',
      },
    ];

    const state = buildTrayState({
      threads,
      needsHuman: needs,
      items,
      resolvedControls: new Set(['t1\0approval:a1']),
      heldAnswers: new Map([['t1', new Set(['q1'])]]),
      isUnread: () => false,
    });

    expect(state.badge).toBe('needs_you');
    expect(state.needs).toEqual([
      {
        id: 'item:t1:q2',
        label: 'Fallback pending question',
        threadId: 't1',
        itemId: 'q2',
      },
    ]);
  });

  it('caps sent needs and recent lists and produces a stable serialization key', () => {
    const threads = Array.from({ length: 20 }, (_, i) =>
      makeThread(`t${i}`, {
        title: `Thread ${i}`,
        lastUsedAt: `2026-12-09T10:${String(i).padStart(2, '0')}:00Z`,
      }),
    );
    const needs = Array.from({ length: 20 }, (_, i) =>
      makeNeed(`n${i}`, {
        title: `Decision ${i}`,
        since: `2026-12-09T10:${String(i).padStart(2, '0')}:00Z`,
        threadId: 't0',
      }),
    );

    const a = buildTrayState({ threads, needsHuman: needs, isUnread: () => false });
    const b = buildTrayState({ threads, needsHuman: needs, isUnread: () => false });

    expect(a.needsCount).toBe(20);
    expect(a.needs).toHaveLength(TRAY_MAX_NEEDS);
    expect(a.recent).toHaveLength(TRAY_MAX_RECENT);
    expect(trayStateKey(a)).toBe(trayStateKey(b));
  });

  it('normalizes whitespace and truncates long labels cleanly', () => {
    expect(formatTrayLabel('  Line one\n\tline two  ', 'Fallback')).toBe('Line one line two');
    expect(formatTrayLabel('   ', 'Fallback')).toBe('Fallback');
    const long = formatTrayLabel('x'.repeat(80), 'Fallback');
    expect(Array.from(long)).toHaveLength(TRAY_LABEL_MAX_CHARS);
    expect(long.endsWith('…')).toBe(true);
  });
});
