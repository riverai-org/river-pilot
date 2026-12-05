import { describe, expect, it } from 'vitest';
import { sidebarDrop, splitDrop } from '../src/sidebarDrop';
import {
  SPLIT_KEY,
  SPLIT_PANE_MIN,
  closePane,
  companionThread,
  createSplitStore,
  dividerRatio,
  followSelection,
  keepReveals,
  openBeside,
  pairPlace,
  parseSplit,
  pruneSplit,
  shownThreads,
  swapSplit,
  type SplitView,
} from '../src/splitView';
import type { NavigationEntry } from '../src/navigation';

const split: SplitView = { left: 'a', right: 'b', ratio: 0.5, focus: 'right' };

function memoryStorage(initial: Record<string, string> = {}) {
  const values = new Map(Object.entries(initial));
  return {
    values,
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => void values.set(key, value),
    removeItem: (key: string) => void values.delete(key),
  };
}

describe('split view model', () => {
  it('opens the dragged thread beside the target, focused', () => {
    expect(openBeside(undefined, 'a', 'b')).toEqual(split);
    expect(openBeside(undefined, 'a', 'a')).toBeUndefined();
  });

  it('keeps a target already in a pane on its side and replaces the other pane', () => {
    expect(openBeside({ ...split, ratio: 0.3 }, 'a', 'c')).toEqual({
      left: 'a',
      right: 'c',
      ratio: 0.3,
      focus: 'right',
    });
    expect(openBeside(split, 'b', 'c')).toEqual({
      left: 'c',
      right: 'b',
      ratio: 0.5,
      focus: 'left',
    });
    expect(openBeside(split, 'x', 'y')).toEqual({
      left: 'x',
      right: 'y',
      ratio: 0.5,
      focus: 'right',
    });
  });

  it('moves the focus to a pane whose thread is selected and replaces the focused pane otherwise', () => {
    expect(followSelection(split, 'b')).toBe(split);
    expect(followSelection(split, 'a')).toEqual({ ...split, focus: 'left' });
    expect(followSelection(split, 'c')).toEqual({ ...split, right: 'c' });
    expect(followSelection({ ...split, focus: 'left' }, 'c')).toEqual({
      ...split,
      left: 'c',
      focus: 'left',
    });
    expect(followSelection(split, '')).toBe(split);
    expect(followSelection(undefined, 'c')).toBeUndefined();
  });

  it('opens a retired thread on its own', () => {
    expect(followSelection(split, 'c', true)).toBeUndefined();
    expect(followSelection(split, 'b', true)).toBeUndefined();
  });

  it('swaps sides with the focus staying on its thread', () => {
    expect(swapSplit(split)).toEqual({ left: 'b', right: 'a', ratio: 0.5, focus: 'left' });
    expect(swapSplit(swapSplit(split))).toEqual(split);
  });

  it('leaves the other thread when a pane closes', () => {
    expect(closePane(split, 'left')).toBe('b');
    expect(closePane(split, 'right')).toBe('a');
  });

  it('shows both panes only while the split holds the selection', () => {
    expect(shownThreads(split, 'b')).toEqual(['a', 'b']);
    expect(shownThreads(split, 'a')).toEqual(['a', 'b']);
    expect(shownThreads(split, 'c')).toEqual(['c']);
    expect(shownThreads(undefined, 'c')).toEqual(['c']);
    expect(shownThreads(split, '')).toEqual([]);
  });

  it('keeps each pane at least the minimum width when the divider moves', () => {
    const width = 1001;
    expect(dividerRatio(500, width)).toBe(0.5);
    expect(dividerRatio(10, width)).toBeCloseTo(SPLIT_PANE_MIN / 1000);
    expect(dividerRatio(990, width)).toBeCloseTo(1 - SPLIT_PANE_MIN / 1000);
    expect(dividerRatio(100, 300)).toBe(0.5);
  });

  it('ends the split when a thread is deleted or retired, selecting the survivor if it was focused', () => {
    const live = [
      { id: 'a', placement: 'active' as const },
      { id: 'b', placement: 'backlog' as const },
    ];
    expect(pruneSplit(split, live)).toEqual({ split });
    expect(pruneSplit(split, [live[0]])).toEqual({ split: undefined, select: 'a' });
    expect(pruneSplit(split, [live[0], { id: 'b', placement: 'retired' }])).toEqual({
      split: undefined,
      select: 'a',
    });
    expect(pruneSplit(split, [live[1]])).toEqual({ split: undefined, select: undefined });
    // No threads yet (startup, a failed first read) keeps the split.
    expect(pruneSplit(split, [])).toEqual({ split });
  });

  it('persists the split and reads back only a valid one', () => {
    const storage = memoryStorage();
    const store = createSplitStore(storage);
    let changes = 0;
    store.subscribe(() => changes++);
    store.set(split);
    store.set({ ...split });
    expect(changes).toBe(1);
    expect(createSplitStore(storage).get()).toEqual(split);
    store.set({ ...split, ratio: 0.7, focus: 'left' });
    expect(createSplitStore(storage).get()).toEqual({ ...split, ratio: 0.7, focus: 'left' });
    store.set(undefined);
    expect(storage.values.has(SPLIT_KEY)).toBe(false);
    expect(createSplitStore(storage).get()).toBeUndefined();
    for (const text of ['', 'nope', 'null', '{"left":"a","right":"a"}', '{"left":"a"}'])
      expect(parseSplit(text)).toBeUndefined();
    expect(parseSplit('{"left":"a","right":"b","ratio":7}')).toEqual({
      left: 'a',
      right: 'b',
      ratio: 0.9,
      focus: 'right',
    });
  });

  it('picks the last other live thread from history for the split shortcut', () => {
    const entry = (thread?: string): NavigationEntry => ({ location: { thread } });
    const threads = [
      { id: 'a', placement: 'active' as const },
      { id: 'b', placement: 'active' as const },
      { id: 'c', placement: 'active' as const },
      { id: 'r', placement: 'retired' as const },
    ];
    expect(companionThread('b', [entry('c'), entry('r'), entry('b'), entry()], threads)).toBe('c');
    expect(companionThread('b', [], threads)).toBe('c');
    expect(companionThread('c', [], threads)).toBe('b');
    expect(companionThread('a', [], [threads[0]])).toBeUndefined();
  });
});

describe('the pair row after a pill is dragged out', () => {
  it('puts the other thread where the pair was when the left pill leaves', () => {
    // Order a, L, b, R, c: the pair row sits at L.
    expect(pairPlace(['a', 'L', 'b', 'R', 'c'], 'L', 'R')).toBe('b');
    expect(pairPlace(['a', 'L', 'R'], 'L', 'R')).toBeNull();
    expect(pairPlace(['R', 'a', 'L'], 'L', 'R')).toBeNull();
  });

  it('leaves the other thread in place when it is not a root of that list', () => {
    expect(pairPlace(['a', 'L', 'b'], 'L', 'backlogged')).toBeUndefined();
    expect(pairPlace(['a', 'b'], 'L', 'R')).toBeUndefined();
  });
});

describe('reveals kept per pane', () => {
  const found = { threadId: 'a', itemId: 'x', nonce: 'x::false:0' };

  it('keeps a chat at the item it opened at after the focus moves to the other pane', () => {
    const kept = keepReveals({}, found, ['a', 'b']);
    expect(kept).toEqual({ a: found });
    expect(keepReveals(kept, undefined, ['b', 'a'])).toBe(kept);
    expect(keepReveals(kept, { ...found }, ['a', 'b'])).toBe(kept);
  });

  it('takes a new reveal and forgets chats that left the screen', () => {
    const kept = keepReveals({}, found, ['a']);
    const again = { ...found, nonce: 'x::false:1' };
    expect(keepReveals(kept, again, ['a'])).toEqual({ a: again });
    expect(keepReveals(kept, undefined, ['b'])).toEqual({});
    expect(keepReveals({}, found, ['b'])).toEqual({});
  });
});

describe('split drop target', () => {
  const rows = [
    { top: 0, bottom: 30, thread: 'a' },
    { top: 30, bottom: 60, thread: 'b' },
  ];

  it('opens side by side only in the middle band of a row', () => {
    expect(splitDrop(15, rows)).toBe('a');
    expect(splitDrop(45, rows)).toBe('b');
    expect(splitDrop(40, rows)).toBe('b');
    expect(splitDrop(50, rows)).toBe('b');
  });

  it('leaves the edges of a row to reordering', () => {
    for (const y of [2, 8, 28, 32, 38, 52, 58]) expect(splitDrop(y, rows)).toBeNull();
    expect(splitDrop(70, rows)).toBeNull();
    expect(splitDrop(5, [{ top: 5, bottom: 5, thread: 'empty' }])).toBeNull();
  });

  it('keeps reorder and move-to-warp drops where the split band does not reach', () => {
    const warps = [{ top: 0, bottom: 100, warp: 'build' }];
    const members = [
      { top: 20, bottom: 50, warp: 'build' },
      { top: 50, bottom: 80, warp: 'build' },
    ];
    const targets = members.map((row, index) => ({ ...row, thread: `t${index}` }));
    // The header of a warp moves the thread into it.
    expect(splitDrop(10, targets)).toBeNull();
    expect(sidebarDrop(10, null, members, warps)).toEqual({ to: 2, warp: 'build' });
    // Upper edge: before the row; lower edge: after it.
    expect(splitDrop(23, targets)).toBeNull();
    expect(sidebarDrop(23, null, members, warps)).toEqual({ to: 0, warp: 'build' });
    expect(splitDrop(47, targets)).toBeNull();
    expect(sidebarDrop(47, null, members, warps)).toEqual({ to: 1, warp: 'build' });
    // The middle: side by side.
    expect(splitDrop(35, targets)).toBe('t0');
  });
});
