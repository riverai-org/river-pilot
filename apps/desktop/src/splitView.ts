import type { NavigationEntry } from './navigation';
import type { Thread } from './types';

/**
 * Two threads side by side in the main area. The focused pane always holds
 * the selected thread, so the sidebar selection, the title bar, the status
 * bar and the workspace pane follow it; the other pane stays live beside it.
 */
export interface SplitView {
  left: string;
  right: string;
  /** The left pane's share of the width, 0–1. */
  ratio: number;
  focus: SplitSide;
}

export type SplitSide = 'left' | 'right';

/**
 * A key no older build reads, so the split never changes what an older
 * build restores: `river-pilot-selected` still names the focused thread.
 */
export const SPLIT_KEY = 'river-pilot-split';
export const SPLIT_PANE_MIN = 240;
export const SPLIT_DIVIDER = 1;

export const otherSide = (side: SplitSide): SplitSide => (side === 'left' ? 'right' : 'left');

const clampRatio = (ratio: number) =>
  Number.isFinite(ratio) ? Math.min(0.9, Math.max(0.1, ratio)) : 0.5;

export function parseSplit(text: string | null): SplitView | undefined {
  if (!text) return undefined;
  try {
    const value = JSON.parse(text) as Partial<SplitView> | null;
    if (
      !value ||
      typeof value.left !== 'string' ||
      typeof value.right !== 'string' ||
      !value.left ||
      !value.right ||
      value.left === value.right
    )
      return undefined;
    return {
      left: value.left,
      right: value.right,
      ratio: clampRatio(Number(value.ratio)),
      focus: value.focus === 'left' ? 'left' : 'right',
    };
  } catch {
    return undefined;
  }
}

/**
 * The split after the selection moved to `selected`: a thread already in a
 * pane takes the focus there, any other thread replaces the focused pane.
 * A retired thread opens on its own, as a split holds only live threads.
 */
export function followSelection(
  split: SplitView | undefined,
  selected: string,
  retired = false,
): SplitView | undefined {
  if (!split || !selected) return split;
  if (split[split.focus] === selected) return retired ? undefined : split;
  if (retired) return undefined;
  const other = otherSide(split.focus);
  if (split[other] === selected) return { ...split, focus: other };
  return { ...split, [split.focus]: selected };
}

/**
 * Opens `thread` beside `target`, focused. A target already in a pane keeps
 * its side and `thread` takes the other one; otherwise the target goes on
 * the left and `thread` on the right, replacing any split.
 */
export function openBeside(
  split: SplitView | undefined,
  target: string,
  thread: string,
): SplitView | undefined {
  if (!target || !thread || target === thread) return split;
  const ratio = split?.ratio ?? 0.5;
  if (split?.left === target) return { left: target, right: thread, ratio, focus: 'right' };
  if (split?.right === target) return { left: thread, right: target, ratio, focus: 'left' };
  return { left: target, right: thread, ratio, focus: 'right' };
}

/** The threads on screen: `selected`, and the thread beside it when a split holds it. */
export function shownThreads(split: SplitView | undefined, selected: string): string[] {
  if (!selected) return [];
  if (split && (split.left === selected || split.right === selected))
    return [split.left, split.right];
  return [selected];
}

/** Swaps the panes; the focus stays with its thread. */
export function swapSplit(split: SplitView): SplitView {
  return { ...split, left: split.right, right: split.left, focus: otherSide(split.focus) };
}

/** The thread left on its own when the pane on `side` closes. */
export function closePane(split: SplitView, side: SplitSide): string {
  return split[otherSide(side)];
}

/**
 * The divider position for a pointer at `x` pixels into a `width`-pixel
 * row of panes, keeping each pane at least `SPLIT_PANE_MIN` wide when the
 * row has room for both.
 */
export function dividerRatio(x: number, width: number): number {
  if (width <= 0) return 0.5;
  const usable = width - SPLIT_DIVIDER;
  if (usable < SPLIT_PANE_MIN * 2) return 0.5;
  const left = Math.min(usable - SPLIT_PANE_MIN, Math.max(SPLIT_PANE_MIN, x));
  return left / usable;
}

/**
 * The split once deleted and retired threads leave it: either one ends it.
 * When the focused thread left, the other one is selected in its place.
 * Without any threads yet (startup, a failed first read) nothing changes.
 */
export function pruneSplit(
  split: SplitView | undefined,
  threads: readonly Pick<Thread, 'id' | 'placement'>[],
): { split: SplitView | undefined; select?: string } {
  if (!split || !threads.length) return { split };
  const live = (id: string) =>
    threads.some((thread) => thread.id === id && thread.placement !== 'retired');
  const focused = split[split.focus];
  const other = split[otherSide(split.focus)];
  if (live(focused) && live(other)) return { split };
  return { split: undefined, select: !live(focused) && live(other) ? other : undefined };
}

/**
 * The thread to open beside `current` with the split shortcut: the most
 * recent other live thread in this window's history, else the next live
 * thread in sidebar order, else the previous one.
 */
export function companionThread(
  current: string,
  back: readonly NavigationEntry[],
  ordered: readonly Pick<Thread, 'id' | 'placement'>[],
): string | undefined {
  const live = new Set(
    ordered.filter((thread) => thread.placement !== 'retired').map((thread) => thread.id),
  );
  for (let index = back.length - 1; index >= 0; index--) {
    const id = back[index].location.thread;
    if (id && id !== current && live.has(id)) return id;
  }
  const candidates = ordered.filter((thread) => thread.placement === 'active');
  const at = candidates.findIndex((thread) => thread.id === current);
  return (candidates[at + 1] ?? candidates[at - 1] ?? candidates.find((t) => t.id !== current))?.id;
}

/**
 * The split for this window, kept in local storage. The app follows the
 * selection into it on every navigation, so it is a plain store rather than
 * React state: a split and the selection that focuses it change together.
 */
export function createSplitStore(storage: Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>) {
  let split = parseSplit(storage.getItem(SPLIT_KEY));
  const listeners = new Set<() => void>();
  const set = (next: SplitView | undefined) => {
    if (
      next === split ||
      (next &&
        split &&
        next.left === split.left &&
        next.right === split.right &&
        next.ratio === split.ratio &&
        next.focus === split.focus)
    )
      return;
    split = next;
    if (split) storage.setItem(SPLIT_KEY, JSON.stringify(split));
    else storage.removeItem(SPLIT_KEY);
    listeners.forEach((listener) => listener());
  };
  return {
    get: () => split,
    set,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
  };
}

export type SplitStore = ReturnType<typeof createSplitStore>;

/**
 * Where a split's other thread goes when the pill whose row holds the pair
 * is dragged out: just before the first root that followed the host in
 * `order` (top-level threads of the host's placement, in sidebar order),
 * other than the other thread itself; `null` for last. `undefined` when the
 * other thread does not need to move: it is not a root of that placement.
 */
export function pairPlace(
  order: readonly string[],
  host: string,
  partner: string,
): string | null | undefined {
  const at = order.indexOf(host);
  if (at < 0 || !order.includes(partner)) return undefined;
  return order.slice(at + 1).find((id) => id !== partner) ?? null;
}

/** A transcript item a chat opened at, from a search match, Needs you or the latest reply. */
export interface PaneReveal {
  threadId: string;
  itemId?: string;
  needId?: string;
  nonce: string;
}

/**
 * The reveal each shown chat keeps. A reveal belongs to the selected
 * navigation entry, so focusing the other pane of a split drops it from the
 * location; the chat that showed it keeps it, and with it its identity and
 * reading position, until it leaves the screen or reveals something else.
 * Returns `kept` itself when nothing changed.
 */
export function keepReveals(
  kept: Readonly<Record<string, PaneReveal>>,
  reveal: PaneReveal | undefined,
  shown: readonly string[],
): Readonly<Record<string, PaneReveal>> {
  const next: Record<string, PaneReveal> = Object.fromEntries(
    Object.entries(kept).filter(([id]) => shown.includes(id)),
  );
  if (reveal && shown.includes(reveal.threadId) && next[reveal.threadId]?.nonce !== reveal.nonce)
    next[reveal.threadId] = reveal;
  const keys = Object.keys(next);
  return keys.length === Object.keys(kept).length && keys.every((id) => kept[id] === next[id])
    ? kept
    : next;
}

/** The message box of the focused pane, or the only one. */
export function focusedComposer(): HTMLTextAreaElement | null {
  return (
    document.querySelector<HTMLTextAreaElement>(
      '.thread-pane[data-focused] textarea[aria-label="Message"]',
    ) ?? document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')
  );
}

/**
 * Whether the keyboard focus is on a control elsewhere in the split pane
 * that holds `own`: a pane that just took the focus because the user moved
 * into it (such as with Tab) keeps that control rather than moving the
 * focus to its message box or a question. Outside a split, never.
 */
export function focusElsewhereInPane(own: Element): boolean {
  const pane = own.closest('.thread-panes[data-split] > .thread-pane');
  const active = document.activeElement;
  return !!pane && !!active && pane.contains(active) && !own.contains(active);
}
