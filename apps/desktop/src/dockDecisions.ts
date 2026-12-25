import { createContext, useMemo } from 'react';
import { linkedThread } from './needNavigation';
import { byUrgency } from './needOrder';
import type { Item, NeedsHuman, Thread, Warp } from './types';

/** The warps and each thread's warp, for naming the warp a decision is about. */
export interface WarpDirectory {
  warps: readonly Warp[];
  warpOf: Readonly<Record<string, string>>;
}
export const WarpDirectory = createContext<WarpDirectory>({ warps: [], warpOf: {} });

/** `threads` as a `WarpDirectory`, the same object while no thread changes warp. */
export function useWarpDirectory(threads: Thread[], warps: Warp[]) {
  const placed = threads
    .filter((thread) => thread.warp && !thread.deleted)
    .map((thread) => `${thread.id} ${thread.warp}`)
    .join('\n');
  return useMemo<WarpDirectory>(
    () => ({
      warps,
      warpOf: Object.fromEntries(
        placed
          .split('\n')
          .filter(Boolean)
          .map((line) => line.split(' ') as [string, string]),
      ),
    }),
    [placed, warps],
  );
}

/** An open decision the dock holds: its question and what its thread said about it. */
export interface DockDecision {
  item: Item;
  need?: NeedsHuman;
  /** The warp of the thread the decision names, when it names another thread in a warp. */
  warp?: Warp;
}

/**
 * A thread's open decisions, most urgent first (`byUrgency`), then oldest
 * first: each question that does not pause the thread and still waits, from
 * the transcript or, for one asked before the loaded pages, from Needs you.
 * `held` are answered on this Mac already.
 */
export function openDecisions(
  threadId: string,
  items: readonly Item[],
  briefs: ReadonlyMap<string, NeedsHuman>,
  held: ReadonlySet<string>,
  directory: WarpDirectory,
): DockDecision[] {
  const open = new Map<string, Item>();
  for (const need of briefs.values())
    if (need.threadId === threadId && need.question?.state === 'pending')
      open.set(need.question.id, need.question);
  for (const item of items)
    if (item.kind === 'question') {
      if (item.state === 'pending') open.set(item.id, item);
      else open.delete(item.id);
    }
  return [...open.values()]
    .filter((item) => !held.has(item.id))
    .map((item) => ({ item, need: briefs.get(item.id) }))
    .sort(
      (a, b) =>
        byUrgency(a.need, b.need) ||
        (a.item.seq ?? 0) - (b.item.seq ?? 0) ||
        (a.item.at ?? '').localeCompare(b.item.at ?? ''),
    )
    .map(({ item, need }) => {
      const about = need && linkedThread(need.url);
      const warp =
        about && about !== threadId && Object.hasOwn(directory.warpOf, about)
          ? directory.warps.find((each) => each.id === directory.warpOf[about])
          : undefined;
      return { item, need, warp };
    });
}
