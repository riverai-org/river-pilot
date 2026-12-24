import { describe, expect, it } from 'vitest';
import {
  arrange,
  dropPosition,
  attention,
  Attention,
  needsCount,
  FOLD_AFTER,
  joinLoose,
  placeEmptyWarps,
} from '../src/sidebarFocus';
import type { ThreadBranch } from '../src/threadTree';
import type { Thread, Warp } from '../src/types';

const thread = (id: string, patch: Partial<Thread> = {}) =>
  ({ id, status: 'idle', placement: 'active', draft: '', ...patch }) as Thread;
const branch = (id: string, patch: Partial<Thread> = {}, children: ThreadBranch[] = []) => ({
  thread: thread(id, patch),
  children,
});
const context = (unread: string[] = [], alerts: Record<string, number> = {}) => ({
  alerts,
  unread: (each: Thread) => unread.includes(each.id),
});
const ids = (branches: ThreadBranch[]) => branches.map((each) => each.thread.id);

describe('sidebar focus', () => {
  it('restores empty warp slots among loose rows and leaves new groups at the end', () => {
    const empty = ['new', 'a', 'b'].map((id) => ({ id, name: id, color: 1 }));
    const segments = ['x', 'y'].map((id) => ({ branches: [branch(id)] }));
    const order = (rows: typeof segments) =>
      placeEmptyWarps(rows, empty, { b: 0, a: 2, deleted: 1 }).map(
        (item) => item.warp?.id ?? item.branches[0].thread.id,
      );
    expect(order(segments)).toEqual(['b', 'x', 'a', 'y', 'new']);
    expect(order([])).toEqual(['b', 'a', 'new']);
  });

  it('ranks a thread by what it asks of the user', () => {
    expect(attention(thread('a', { status: 'waiting' }), context())).toBe(Attention.NeedsYou);
    expect(attention(thread('a'), context([], { a: 1 }))).toBe(Attention.NeedsYou);
    expect(attention(thread('a', { status: 'failed' }), context())).toBe(Attention.Failed);
    expect(attention(thread('a'), context(['a']))).toBe(Attention.Unread);
    expect(attention(thread('a', { status: 'running' }), context())).toBe(Attention.Working);
    expect(attention(thread('a', { draft: 'Later' }), context())).toBe(Attention.Pending);
    expect(attention(thread('a'), context())).toBe(Attention.Quiet);
  });

  it('puts the most pressing families first and keeps the given order within a level', () => {
    const branches = [
      branch('quiet-1'),
      branch('working', { status: 'running' }),
      branch('quiet-2'),
      branch('parent', {}, [branch('child', { status: 'waiting' })]),
      branch('failed', { status: 'failed' }),
    ];
    expect(ids(arrange(branches, context(), 'needs', true, null).shown)).toEqual([
      'parent',
      'failed',
    ]);
  });

  it('keeps the given order under All, so a dragged row stays put', () => {
    const branches = [
      branch('quiet'),
      branch('working', { status: 'running' }),
      branch('waiting', { status: 'waiting' }),
    ];
    expect(ids(arrange(branches, context(), 'all', false, null).shown)).toEqual([
      'quiet',
      'working',
      'waiting',
    ]);
  });

  it('places a drop by its neighbours, whatever the list hides', () => {
    const others = ['a', 'hidden', 'b', 'c'];
    expect(dropPosition(others, 'a', 'b')).toBe(1);
    expect(dropPosition(others, null, 'b')).toBe(2);
    expect(dropPosition(others, null, null)).toBe(4);
    expect(dropPosition(others, 'gone', 'c')).toBe(3);
  });

  it('folds quiet threads only once a group has more than a few', () => {
    const few = Array.from({ length: FOLD_AFTER }, (_, index) => branch(`q${index}`));
    expect(arrange(few, context(), 'all', false, null)).toMatchObject({ folded: false });
    const many = [...few, branch('one-more'), branch('working', { status: 'running' })];
    const folded = arrange(many, context(), 'all', false, null);
    expect(folded).toMatchObject({ folded: true, quiet: FOLD_AFTER + 1 });
    expect(ids(folded.shown)).toEqual(['working']);
    expect(arrange(many, context(), 'all', true, null).shown).toHaveLength(many.length);
  });

  it('shows all idle threads without a fold row when idle folding is turned off', () => {
    const quiet = Array.from({ length: FOLD_AFTER + 2 }, (_, index) => branch(`q${index}`));
    const branches = [...quiet, branch('working', { status: 'running' })];
    // Turning off folding keeps every thread in user order and clears quiet/folded so no fold button renders.
    const all = arrange(branches, context(), 'all', false, null, false);
    expect(all).toMatchObject({ folded: false, quiet: 0 });
    expect(ids(all.shown)).toEqual([...quiet.map((entry) => entry.thread.id), 'working']);
    // Even if a group had been manually unfolded earlier, quiet stays 0 so "Hide idle" never renders.
    const previouslyUnfolded = arrange(branches, context(), 'all', true, null, false);
    expect(previouslyUnfolded).toMatchObject({ folded: false, quiet: 0 });
    expect(ids(previouslyUnfolded.shown)).toEqual(ids(all.shown));
  });

  it('keeps Needs you filtering intact when idle folding is turned off', () => {
    const quiet = Array.from({ length: FOLD_AFTER + 2 }, (_, index) => branch(`q${index}`));
    const branches = [
      ...quiet,
      branch('working', { status: 'running' }),
      branch('asking', { status: 'waiting' }),
      branch('failed', { status: 'failed' }),
    ];
    const needs = arrange(branches, context(), 'needs', false, null, false);
    expect(ids(needs.shown)).toEqual(['asking', 'failed']);
    expect(needs).toMatchObject({ folded: false, quiet: 0 });
    // Selected quiet thread still stays visible under Needs you.
    expect(ids(arrange(branches, context(), 'needs', false, 'q2', false).shown)).toEqual([
      'asking',
      'failed',
      'q2',
    ]);
  });

  it('keeps a quiet thread used within the hour in the list', () => {
    const now = Date.parse('2026-11-19T12:00:00Z');
    const at = (minutes: number) => ({
      lastUsedAt: new Date(now - minutes * 60_000).toISOString(),
    });
    const old = Array.from({ length: FOLD_AFTER + 1 }, (_, index) => branch(`old${index}`, at(90)));
    const branches = [...old, branch('recent', at(5)), branch('working', { status: 'running' })];
    const recently = { ...context(), settledBefore: now - 60 * 60_000 };
    const all = arrange(branches, recently, 'all', false, null);
    expect(all).toMatchObject({ folded: true, quiet: FOLD_AFTER + 1 });
    expect(ids(all.shown)).toEqual(['recent', 'working']);
  });

  it('leaves a group of nothing but quiet threads open', () => {
    const quiet = Array.from({ length: FOLD_AFTER + 3 }, (_, index) => branch(`q${index}`));
    const all = arrange(quiet, context(), 'all', false, null);
    expect(all).toMatchObject({ folded: false });
    expect(all.shown).toHaveLength(quiet.length);
  });

  it('keeps the open thread in view whatever is folded or filtered', () => {
    const quiet = Array.from({ length: FOLD_AFTER + 2 }, (_, index) => branch(`q${index}`));
    const many = [...quiet, branch('working', { status: 'running' })];
    expect(ids(arrange(many, context(), 'all', false, 'q3').shown)).toEqual(['q3', 'working']);
    expect(ids(arrange(many, context(), 'needs', false, 'q3').shown)).toEqual(['q3']);
  });

  it('keeps every held thread in view, such as both of a split, under Needs you', () => {
    const branches = [
      branch('quiet'),
      branch('parent', {}, [branch('child')]),
      branch('asking', { status: 'waiting' }),
      branch('working', { status: 'running' }),
    ];
    expect(
      ids(arrange(branches, context(), 'needs', false, ['child', undefined, 'quiet']).shown),
    ).toEqual(['asking', 'quiet', 'parent']);
    expect(ids(arrange(branches, context(), 'needs', false, []).shown)).toEqual(['asking']);
  });

  it('shows only what waits on the user under Needs you', () => {
    const branches = [
      branch('quiet'),
      branch('working', { status: 'running' }),
      branch('asking', { status: 'waiting' }),
      branch('failed', { status: 'failed' }),
    ];
    const needs = arrange(branches, context(), 'needs', false, null);
    expect(ids(needs.shown)).toEqual(['asking', 'failed']);
    expect(needs.folded).toBe(false);
  });

  it('counts the families that wait on the user', () => {
    const branches = [
      branch('quiet'),
      branch('working', { status: 'running' }),
      branch('asking', { status: 'waiting' }),
      branch('parent', {}, [branch('child', { status: 'failed' })]),
    ];
    expect(needsCount(branches, context())).toBe(2);
  });

  it('does not count a family for a retired child that ended in a failure', () => {
    const finished = { placement: 'retired', delegation: 'finished' } as const;
    const branches = [
      branch('parent', {}, [
        branch('failed', { ...finished, status: 'failed' }, [
          branch('grandchild', { ...finished, status: 'disconnected' }),
        ]),
      ]),
      branch('live', {}, [branch('failing', { status: 'failed' })]),
    ];
    expect(needsCount(branches, context())).toBe(1);
    expect(ids(arrange(branches, context(), 'needs', false, null).shown)).toEqual(['live']);
    // The retired child's alert and unread reply are history too.
    expect(needsCount(branches.slice(0, 1), context(['failed'], { failed: 1 }))).toBe(0);
    expect(ids(arrange(branches, context(['failed']), 'all', false, null).shown)).toEqual([
      'parent',
      'live',
    ]);
  });

  it('still counts a retired family by its own threads', () => {
    const retired = { placement: 'retired' } as const;
    const branches = [branch('gone', retired, [branch('child', { ...retired, status: 'failed' })])];
    expect(needsCount(branches, context())).toBe(1);
  });

  it('keeps an idle read thread with an open non-blocking decision out of the idle fold and under Needs you', () => {
    const old = '2026-01-01T00:00:00Z';
    const branches = [
      ...Array.from({ length: FOLD_AFTER + 1 }, (_, index) =>
        branch(`idle-${index}`, { lastUsedAt: old }),
      ),
      branch('working', { status: 'running' }),
    ];
    const ctx = {
      ...context(),
      settledBefore: Date.parse('2026-01-02T00:00:00Z'),
      needs: new Map([['idle-2', 1]]),
    };
    const all = arrange(branches, ctx, 'all', false, null);
    expect(ids(all.shown)).toContain('idle-2');
    expect(all.folded).toBe(false); // only FOLD_AFTER quiet threads remain once idle-2 is NeedsYou
    expect(ids(arrange(branches, ctx, 'needs', false, null).shown)).toEqual(['idle-2']);
    expect(needsCount(branches, ctx)).toBe(1);

    // Even with enough other quiet threads to trigger folding, idle-2 stays shown.
    const more = [...branches, branch('idle-extra', { lastUsedAt: old })];
    const folded = arrange(more, ctx, 'all', false, null);
    expect(folded.folded).toBe(true);
    expect(ids(folded.shown)).toEqual(['idle-2', 'working']);
  });

  it('joins each run of threads outside a warp into one group', () => {
    const warp = { id: 'w', name: 'W', color: 0 } as Warp;
    const joined = joinLoose([
      { branches: [branch('a')] },
      { branches: [branch('b')] },
      { warp, branches: [branch('c')] },
      { branches: [branch('d')] },
    ]);
    expect(joined.map((segment) => ids(segment.branches))).toEqual([['a', 'b'], ['c'], ['d']]);
  });
});
