// @vitest-environment jsdom
import { describe, expect, it, vi } from 'vitest';
import {
  dragSidebar,
  blockSlots,
  sidebarBlocks,
  leaveFoldedRoots,
  nextRoot,
  removeVacatedWarp,
} from '../src/sidebarDrag';
import { placeEmptyWarps } from '../src/sidebarFocus';
import { sidebarDrop } from '../src/sidebarDrop';

const quiet = JSON.stringify(['q1', 'q2', 'q3', 'q4', 'q5']);
const warps = [{ top: 40, bottom: 104, warp: 'build' }];
const member = { top: 64, bottom: 102, warp: 'build' };

describe('sidebar drop targets', () => {
  it('keeps adjacent empty warps after the same roots with idle threads folded or expanded', () => {
    const row = () => {
      const el = document.createElement('div');
      el.innerHTML = '<div data-thread="row"></div>';
      return el;
    };
    const fold = row();
    const tail = [
      row(),
      ...['b', 'a'].map((warp) => {
        const block = row();
        Object.assign(block.dataset, { warp, empty: 'true' });
        return block;
      }),
    ];
    fold.className = 'thread-fold';
    fold.dataset.foldedBefore = quiet;
    expect(blockSlots(sidebarBlocks([row(), fold, ...tail]))).toEqual({ b: 7, a: 8 });
    fold.className = 'thread-fold';
    fold.dataset.foldedBefore = '[]';
    const firstVisible = row();
    firstVisible.dataset.foldedBefore = quiet;
    expect(blockSlots(sidebarBlocks([firstVisible, ...tail.slice(1), row(), fold]))).toEqual({
      b: 6,
      a: 7,
    });
    expect(blockSlots(sidebarBlocks([...Array.from({ length: 6 }, row), fold, ...tail]))).toEqual({
      b: 7,
      a: 8,
    });
  });

  it('leaves quiet predecessors in place when their visible neighbour joins another warp', () => {
    const list = document.createElement('div');
    const [a, b, fold, empty, warp] = Array.from({ length: 5 }, () =>
      document.createElement('div'),
    );
    a.innerHTML = '<div data-thread="A"></div>';
    b.innerHTML = '<div data-thread="B"></div>';
    list.append(a, b, fold, empty, warp);
    a.dataset.foldedBefore = quiet;
    fold.className = 'thread-fold';
    fold.dataset.foldedBefore = '[]';
    Object.assign(empty.dataset, { warp: 'empty', empty: 'true' });
    leaveFoldedRoots(a);
    warp.append(a);
    expect(blockSlots(sidebarBlocks(list.children))).toEqual({ empty: 6 });
    list.append(a);
    expect(blockSlots(sidebarBlocks(list.children))).toEqual({ empty: 6 });
  });

  it('moves a populated warp above an empty one before a folded run and restores both', () => {
    const list = document.createElement('div');
    list.innerHTML = `<section data-warp="E" data-empty="true"></section>
      <div><div data-thread="A"></div></div>
      <button class="thread-fold"></button>
      <section data-warp="W"><div data-thread="worker"></div></section>`;
    const [empty, visible, , warp] = [...list.children];
    visible.setAttribute('data-folded-before', quiet);
    list.insertBefore(warp, empty);
    const blocks = [...list.children];
    const roots = ['q1', 'q2', 'q3', 'q4', 'q5', 'A'];
    const before = nextRoot(blocks, warp);
    expect(before).toBe('q1');
    roots.splice(roots.indexOf(before!), 0, 'W');
    const restored = placeEmptyWarps(
      roots.map((id) => ({ branches: [], warp: { id, name: id, color: 1 } })),
      [{ id: 'E', name: 'E', color: 1 }],
      blockSlots(sidebarBlocks(blocks)),
    );
    expect(restored.map((s) => s.warp?.id)).toEqual(['W', 'E', 'q1', 'q2', 'q3', 'q4', 'q5', 'A']);
  });

  it.each([1, 6])('restores empty slots after moving the only visible row of %i roots', (count) => {
    const list = document.createElement('div');
    list.innerHTML = `<section data-warp="S" data-root-anchors='${JSON.stringify(count === 1 ? ['A'] : ['q1', 'q2'])}'><div data-thread="A"></div></section>
      <section data-warp="E" data-empty="true"></section>
      <section data-warp="W"><div data-thread="B"></div></section>`;
    const source = list.querySelector('section')!;
    const gap = source.querySelector('div')!;
    list.lastElementChild!.append(gap);
    removeVacatedWarp(source, gap);
    const remaining = count === 1 ? ['W'] : ['S', 'W'];
    const restored = placeEmptyWarps(
      remaining.map((id) => ({ branches: [], warp: { id, name: id, color: 1 } })),
      [{ id: 'E', name: 'E', color: 1 }],
      blockSlots(sidebarBlocks(list.children)),
    );
    expect(restored.map((row) => row.warp?.id)).toEqual(count === 1 ? ['E', 'W'] : ['S', 'E', 'W']);
  });

  it('does not replace global empty positions with a filtered preview', async () => {
    const nav = document.createElement('nav');
    nav.innerHTML = `<div class="thread-list" data-filtered="true"><section class="warp" data-warp="E" data-empty="true"></section></div>`;
    document.body.append(nav);
    vi.stubGlobal('matchMedia', () => ({ matches: true }));
    vi.stubGlobal('CSS', { escape: (id: string) => id });
    nav.scrollBy = vi.fn();
    const rememberEmpty = vi.fn();
    const drop = vi.fn(async () => {});
    const drag = dragSidebar({
      event: new PointerEvent('pointerdown', { clientY: 90 }),
      source: nav.querySelector('section')!,
      kind: 'warp',
      lifted: vi.fn(),
      rememberEmpty,
      drop,
      fail: vi.fn(),
    });
    try {
      window.dispatchEvent(new PointerEvent('pointermove', { clientY: 45 }));
      window.dispatchEvent(new PointerEvent('pointerup', { clientY: 45 }));
      await vi.waitFor(() => expect(drag.active()).toBe(false));
      expect(drop).not.toHaveBeenCalled();
      expect(rememberEmpty).not.toHaveBeenCalled();
    } finally {
      drag.dispose();
      vi.unstubAllGlobals();
      nav.remove();
    }
  });

  it('drags the only shown member above its own folded group', () => {
    const nav = document.createElement('nav');
    nav.innerHTML = `<div class="thread-list">
      <section class="warp" data-warp="S" data-root-anchors='["A","q1"]'>
        <div class="thread-family" data-depth="0"><div data-thread="A"></div></div>
        <button class="thread-fold"></button>
      </section>
      <section class="warp" data-warp="W"><div class="thread-family" data-depth="0"><div data-thread="B"></div></div></section>
    </div>`;
    document.body.append(nav);
    vi.stubGlobal('matchMedia', () => ({ matches: true }));
    vi.stubGlobal('CSS', { escape: (id: string) => id });
    const boxes = vi
      .spyOn(HTMLElement.prototype, 'getBoundingClientRect')
      .mockImplementation(function (this: HTMLElement) {
        const top =
          this === nav
            ? 0
            : this.closest('[data-warp="W"]')
              ? 150
              : this.matches('.warp')
                ? 40
                : 80;
        return new DOMRect(0, top, 200, this === nav ? 500 : 40);
      });
    const drop = vi.fn(async () => {});
    const drag = dragSidebar({
      event: new PointerEvent('pointerdown', { clientY: 90 }),
      source: nav.querySelector<HTMLElement>('.thread-family')!,
      kind: 'thread',
      lifted: vi.fn(),
      rememberEmpty: vi.fn(),
      drop,
      fail: vi.fn(),
    });
    try {
      window.dispatchEvent(new PointerEvent('pointermove', { clientY: 45 }));
      expect(
        nav
          .querySelector('.sidebar-preview')
          ?.firstElementChild?.classList.contains('sidebar-drop-gap'),
      ).toBe(true);
      window.dispatchEvent(new PointerEvent('pointerup', { clientY: 45 }));
      expect(drop).toHaveBeenCalledWith(
        expect.objectContaining({ warp: null, ahead: 'q1', after: null }),
        expect.anything(),
      );
    } finally {
      drag.dispose();
      boxes.mockRestore();
      vi.unstubAllGlobals();
      nav.remove();
    }
  });

  it('drops before the first warp at its top edge, but not before a later warp', () => {
    expect(sidebarDrop(47, null, [member], warps)).toEqual({ to: 0, warp: null });
    expect(sidebarDrop(47, 'build', [member], warps)).toEqual({ to: 0, warp: null });
    expect(sidebarDrop(47, null, [{ top: 0, bottom: 36, warp: null }, member], warps)).toEqual({
      to: 2,
      warp: 'build',
    });
    expect(sidebarDrop(47, 'build', [member], warps, 'build')).toEqual({ to: 0, warp: 'build' });
  });

  it('appends on a warp header from either side of the group', () => {
    expect(sidebarDrop(50, null, [member], warps)).toEqual({ to: 1, warp: 'build' });
    expect(
      sidebarDrop(50, 'other', [{ top: 0, bottom: 38, warp: 'other' }, member], warps),
    ).toEqual({ to: 2, warp: 'build' });
  });

  it('inserts after a row in its lower half without crossing its bottom edge', () => {
    expect(sidebarDrop(90, null, [member], warps)).toEqual({ to: 1, warp: 'build' });
  });

  it('allows an explicit insertion before a row in its upper half', () => {
    expect(sidebarDrop(70, null, [member], warps)).toEqual({ to: 0, warp: 'build' });
  });

  it('appends header drops after every member, not just the first', () => {
    expect(
      sidebarDrop(
        50,
        null,
        [member, { top: 103, bottom: 141, warp: 'build' }],
        [{ top: 40, bottom: 143, warp: 'build' }],
      ),
    ).toEqual({ to: 2, warp: 'build' });
  });

  it('keeps reordering within a warp positional, including its header', () => {
    expect(sidebarDrop(50, 'build', [member], warps)).toEqual({ to: 0, warp: 'build' });
  });

  it('supports empty warps and ungrouping outside their bounds', () => {
    expect(sidebarDrop(50, null, [], warps)).toEqual({ to: 0, warp: 'build' });
    expect(sidebarDrop(120, 'build', [member], warps)).toEqual({ to: 1, warp: null });
  });

  it('clamps warp-pinned threads inside their own warp across the whole sidebar', () => {
    const allWarps = [
      { top: 0, bottom: 38, warp: 'other' },
      { top: 40, bottom: 143, warp: 'staff' },
    ];
    const allRows = [
      { top: 10, bottom: 36, warp: 'other' },
      { top: 64, bottom: 102, warp: 'staff' },
      { top: 103, bottom: 141, warp: 'staff' },
      { top: 160, bottom: 198, warp: null },
    ];
    expect(sidebarDrop(-20, 'staff', allRows, allWarps, 'staff')).toEqual({
      to: 1,
      warp: 'staff',
    });
    expect(sidebarDrop(90, 'staff', allRows, allWarps, 'staff')).toEqual({
      to: 2,
      warp: 'staff',
    });
    expect(sidebarDrop(500, 'staff', allRows, allWarps, 'staff')).toEqual({
      to: 3,
      warp: 'staff',
    });
  });
});
