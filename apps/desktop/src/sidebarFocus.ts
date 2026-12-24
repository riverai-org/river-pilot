import type { ThreadBranch } from './threadTree';
import { isRunning } from './threadStatus';
import type { Thread, Warp } from './types';

/** What the thread list shows: everything, or only what waits on the user. */
export type SidebarFocus = 'all' | 'needs';

export const FOCUSES: { focus: SidebarFocus; label: string }[] = [
  { focus: 'all', label: 'All' },
  { focus: 'needs', label: 'Needs you' },
];

/**
 * How much a thread asks of the user, lowest first: it needs them, it failed,
 * it has an unread reply, it is working, it holds something pending, or it is quiet.
 */
export const Attention = {
  NeedsYou: 0,
  Failed: 1,
  Unread: 2,
  Working: 3,
  Pending: 4,
  Quiet: 5,
} as const;
export type Attention = (typeof Attention)[keyof typeof Attention];

/** A group folds its quiet threads once it has more of them than this. */
export const FOLD_AFTER = 4;

/** A quiet thread folds away only once it has gone this long unused. */
export const FOLD_IDLE_MS = 60 * 60_000;

export interface AttentionContext {
  alerts: Record<string, number>;
  /** Open in-thread decisions, questions, and approvals per thread id. */
  needs?: ReadonlyMap<string, number>;
  unread(thread: Thread): boolean;
  /** Quiet threads last used before this time fold away; absent, every quiet thread does. */
  settledBefore?: number;
}

export function attention(thread: Thread, context: AttentionContext): Attention {
  if (
    thread.status === 'waiting' ||
    context.alerts[thread.id] ||
    (context.needs?.get(thread.id) ?? 0) > 0
  )
    return Attention.NeedsYou;
  if (thread.status === 'failed' || thread.status === 'disconnected') return Attention.Failed;
  if (context.unread(thread)) return Attention.Unread;
  if (isRunning(thread.status) || thread.status === 'delegating') return Attention.Working;
  if (
    thread.sleep ||
    thread.persistent ||
    thread.nudge ||
    thread.waitingFor ||
    thread.draft ||
    thread.queuePaused ||
    thread.status === 'killed' ||
    thread.delegation === 'result_ready'
  )
    return Attention.Pending;
  return Attention.Quiet;
}

/**
 * A family asks as much as its most pressing thread. A retired thread still
 * listed under a parent that is not retired asks nothing: retiring stops it,
 * so how it ended is history, and its family would otherwise wait on the user
 * for good.
 */
export function familyAttention(branch: ThreadBranch, context: AttentionContext): Attention {
  return branch.children.reduce<Attention>(
    (most, child) => {
      if (child.thread.placement === 'retired' && branch.thread.placement !== 'retired')
        return most;
      const own = familyAttention(child, context);
      return own < most ? own : most;
    },
    attention(branch.thread, context),
  );
}

/** Whether any thread of the family was used at or after `since`. */
function usedSince(branch: ThreadBranch, since: number | undefined): boolean {
  if (since === undefined) return false;
  return (
    Date.parse(branch.thread.lastUsedAt ?? '') >= since ||
    branch.children.some((child) => usedSince(child, since))
  );
}

function holds(branch: ThreadBranch, id: string | null | undefined): boolean {
  return branch.thread.id === id || branch.children.some((child) => holds(child, id));
}

export interface Arranged {
  /**
   * The families drawn: in the user's order under All, the most pressing first
   * under Needs you, where the user's order holds within each level.
   */
  shown: ThreadBranch[];
  /** How many quiet families the fold row stands for, shown or folded away. */
  quiet: number;
  /** The quiet families are out of sight behind the fold row. */
  folded: boolean;
}

/**
 * One group's families in the order and number the list draws them. The
 * families of the `held` threads (the open one, or every one on screen) are
 * always drawn, so selecting a thread never hides it.
 */
export function arrange(
  branches: ThreadBranch[],
  context: AttentionContext,
  focus: SidebarFocus,
  unfolded: boolean,
  held: string | null | undefined | readonly (string | null | undefined)[],
  foldIdle = true,
): Arranged {
  const keep = [held].flat();
  const ranked = branches.map((branch) => ({ branch, rank: familyAttention(branch, context) }));
  // All keeps the user's own order, so a row stays where they drag it.
  if (focus !== 'all') ranked.sort((a, b) => a.rank - b.rank);
  // A quiet thread used within the hour stays in the list.
  const folds = ({ branch, rank }: (typeof ranked)[number]) =>
    rank === Attention.Quiet && !usedSince(branch, context.settledBefore);
  const quiet = foldIdle ? ranked.filter(folds).length : 0;
  // A group of nothing but quiet threads stays open: folding it would leave it empty.
  const folded = foldIdle && !unfolded && quiet > FOLD_AFTER && quiet < ranked.length;
  const drawn = (entry: (typeof ranked)[number]) =>
    focus === 'needs' ? entry.rank <= Attention.Failed : !(folded && folds(entry));
  return {
    shown: ranked
      .filter((entry) => drawn(entry) || keep.some((id) => holds(entry.branch, id)))
      .map(({ branch }) => branch),
    quiet,
    folded: focus !== 'needs' && folded,
  };
}

/** How many families wait on the user: what the Needs you tab lists. */
export function needsCount(branches: ThreadBranch[], context: AttentionContext): number {
  return branches.filter((branch) => familyAttention(branch, context) <= Attention.Failed).length;
}

/**
 * Where a dropped family lands among `others`, its siblings in the user's order
 * without it: right after `after`, else right before `ahead`, else last. The
 * list on screen can hide or reorder rows, so a drop is placed by its
 * neighbours, never by its index there.
 */
export function dropPosition(
  others: readonly string[],
  after: string | null,
  ahead: string | null,
): number {
  const above = after ? others.indexOf(after) : -1;
  if (above >= 0) return above + 1;
  const below = ahead ? others.indexOf(ahead) : -1;
  return below >= 0 ? below : others.length;
}

/** Segments with each run of threads outside any warp joined into one group, so the run folds as one. */
export function joinLoose<S extends { warp?: Warp; branches: ThreadBranch[] }>(segments: S[]): S[] {
  const joined: S[] = [];
  for (const segment of segments) {
    const last = joined.at(-1);
    if (last && !last.warp && !segment.warp)
      joined[joined.length - 1] = { ...last, branches: [...last.branches, ...segment.branches] };
    else joined.push(segment);
  }
  return joined;
}

// The host orders threads. Empty groups have no thread position, so remember their
// slots in this sidebar until the first thread gives them a host position.
export const EMPTY_SLOTS = 'river-pilot-empty-warp-slots';
export function savedEmptySlots(): Record<string, number> {
  try {
    const slots = JSON.parse(localStorage.getItem(EMPTY_SLOTS) ?? '{}');
    return Object.fromEntries(
      Object.entries(slots).filter(
        ([, slot]) => typeof slot === 'number' && Number.isSafeInteger(slot) && slot >= 0,
      ),
    ) as Record<string, number>;
  } catch {
    return {};
  }
}

export function placeEmptyWarps(
  segments: { warp?: Warp; branches: ThreadBranch[] }[],
  empty: Warp[],
  slots: Record<string, number>,
) {
  if (!empty.length) return segments;
  const result = [...segments];
  const slot = (warp: Warp) => slots[warp.id] ?? Infinity;
  for (const warp of [...empty].sort((a, b) => slot(a) - slot(b))) {
    result.splice(slot(warp), 0, { warp, branches: [] });
  }
  return result;
}

const FOCUS_KEY = 'river-pilot-sidebar-focus';

export function savedFocus(): SidebarFocus {
  try {
    const saved = localStorage.getItem(FOCUS_KEY);
    return FOCUSES.find(({ focus }) => focus === saved)?.focus ?? 'all';
  } catch {
    return 'all';
  }
}

export function saveFocus(focus: SidebarFocus) {
  try {
    localStorage.setItem(FOCUS_KEY, focus);
  } catch {
    // The choice then lasts only as long as the window.
  }
}
