import { useCallback, useSyncExternalStore } from 'react';
import { isIdle, isRunning } from './threadStatus';
import { delegatedCounts, threadTree, type ThreadBranch } from './threadTree';
import type { MentionCandidate } from './threadMentions';
import type { Item, Snapshot, Thread } from './types';

export interface ValueStore<T> {
  get(): T;
  set(next: T): void;
  subscribe(listener: () => void): () => void;
}

export function createValueStore<T>(
  initial: T,
  equals: (a: T, b: T) => boolean = Object.is,
): ValueStore<T> {
  let current = initial;
  const listeners = new Set<() => void>();
  return {
    get: () => current,
    set(next: T) {
      if (equals(current, next)) return;
      current = next;
      for (const listener of [...listeners]) listener();
    },
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
  };
}

export interface SidebarSelectionState {
  selected: string;
  activity: boolean;
  viewedId: string | undefined;
  markedUnread: string | undefined;
}

export type SidebarSelectionStore = ValueStore<SidebarSelectionState>;

function sameSidebarSelection(a: SidebarSelectionState, b: SidebarSelectionState): boolean {
  return (
    a === b ||
    (a.selected === b.selected &&
      a.activity === b.activity &&
      a.viewedId === b.viewedId &&
      a.markedUnread === b.markedUnread)
  );
}

export function createSidebarSelectionStore(initial: SidebarSelectionState): SidebarSelectionStore {
  return createValueStore(initial, sameSidebarSelection);
}

/**
 * Like `useSyncExternalStore`, but triggers React's built-in snapshot diff
 * check whenever an effect re-subscribes after React 19 `<Activity mode="hidden">`
 * becomes `"visible"` again without re-rendering memoized children.
 */
export function useActivitySafeStore<T>(
  store: { subscribe(listener: () => void): () => void },
  getSnapshot: () => T,
): T {
  const subscribe = useCallback(
    (onStoreChange: () => void) => {
      const unsubscribe = store.subscribe(onStoreChange);
      onStoreChange();
      return unsubscribe;
    },
    [store],
  );
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
}

/**
 * Per-row subscription to sidebar selection and read state.
 * Packs the 3 booleans into one primitive bitmask so clicking a thread only
 * re-renders the rows whose own bits actually flip (old selected + new selected).
 */
export function useRowSelection(
  store: SidebarSelectionStore,
  id: string,
  threadUnread: boolean,
): { current: boolean; rowSelected: boolean; unread: boolean } {
  const getMask = useCallback(() => {
    const state = store.get();
    const current = state.selected === id;
    const rowSelected = current && !state.activity;
    const unread = threadUnread && (id !== state.viewedId || id === state.markedUnread);
    return (current ? 1 : 0) | (rowSelected ? 2 : 0) | (unread ? 4 : 0);
  }, [store, id, threadUnread]);
  const mask = useActivitySafeStore(store, getMask);
  return {
    current: (mask & 1) !== 0,
    rowSelected: (mask & 2) !== 0,
    unread: (mask & 4) !== 0,
  };
}

function sameStringRecord(a: Record<string, string>, b: Record<string, string>): boolean {
  if (a === b) return true;
  const keysA = Object.keys(a);
  const keysB = Object.keys(b);
  if (keysA.length !== keysB.length) return false;
  for (const key of keysA) if (a[key] !== b[key]) return false;
  return true;
}

function sameStringSet(a: ReadonlySet<string>, b: ReadonlySet<string>): boolean {
  if (a === b) return true;
  if (a.size !== b.size) return false;
  for (const entry of a) if (!b.has(entry)) return false;
  return true;
}

function sameDirectoryEntry(a: MentionCandidate, b: Thread): boolean {
  return (
    a.id === b.id &&
    a.title === b.title &&
    a.placement === b.placement &&
    a.host === b.host &&
    a.cwd === b.cwd &&
    a.remote === b.remote &&
    a.peerOnly === b.peerOnly
  );
}

function toDirectoryEntry(thread: Thread): MentionCandidate {
  const { id, title, lastUsedAt, placement, host, cwd, remote, status, requestId, peerOnly } =
    thread;
  return { id, title, lastUsedAt, placement, host, cwd, remote, status, requestId, peerOnly };
}

function titleLabel(thread: Thread): string {
  return thread.delegate ? `${thread.title} (acts for you)` : thread.title;
}

/**
 * Incremental selector for `Record<threadId, displayTitle>` that avoids
 * rebuilding or reallocating across all threads on non-title updates.
 */
export function createTitlesSelector(): (snapshot: Snapshot) => Record<string, string> {
  let prevThreads: readonly Thread[] | undefined;
  let prevResult: Record<string, string> = {};
  return (snapshot) => {
    const threads = snapshot.threads;
    if (threads === prevThreads) return prevResult;
    if (prevThreads && prevThreads.length === threads.length) {
      let changed: Thread[] | undefined;
      let orderChanged = false;
      for (let i = 0; i < threads.length; i++) {
        const next = threads[i];
        const prev = prevThreads[i];
        if (next === prev) continue;
        if (next.id !== prev.id) {
          orderChanged = true;
          break;
        }
        if (prevResult[next.id] !== titleLabel(next)) {
          (changed ??= []).push(next);
        }
      }
      if (!orderChanged) {
        prevThreads = threads;
        if (!changed) return prevResult;
        const nextResult = { ...prevResult };
        for (const t of changed) nextResult[t.id] = titleLabel(t);
        prevResult = nextResult;
        return prevResult;
      }
    }
    const nextResult: Record<string, string> = {};
    for (const t of threads) nextResult[t.id] = titleLabel(t);
    prevThreads = threads;
    if (sameStringRecord(prevResult, nextResult)) return prevResult;
    prevResult = nextResult;
    return prevResult;
  };
}

/**
 * Incremental selector for the set of thread IDs with zero allocations on
 * in-place thread updates.
 */
export function createThreadIdsSelector(): (snapshot: Snapshot) => ReadonlySet<string> {
  let prevThreads: readonly Thread[] | undefined;
  let prevResult: ReadonlySet<string> = new Set();
  return (snapshot) => {
    const threads = snapshot.threads;
    if (threads === prevThreads) return prevResult;
    if (prevThreads && prevThreads.length === threads.length) {
      let idsChanged = false;
      for (let i = 0; i < threads.length; i++) {
        const next = threads[i];
        const prev = prevThreads[i];
        if (next === prev) continue;
        if (next.id !== prev.id) {
          idsChanged = true;
          break;
        }
      }
      if (!idsChanged) {
        prevThreads = threads;
        return prevResult;
      }
    }
    const nextResult = new Set<string>();
    for (const t of threads) nextResult.add(t.id);
    prevThreads = threads;
    if (sameStringSet(prevResult, nextResult)) return prevResult;
    prevResult = nextResult;
    return prevResult;
  };
}

/**
 * Incremental selector for `@`-mention thread directory entries that skips
 * allocating 1,901 candidate objects when only status/unread/activity ticked.
 */
export function createDirectorySelector(): (snapshot: Snapshot) => MentionCandidate[] {
  let prevThreads: readonly Thread[] | undefined;
  let prevResult: MentionCandidate[] = [];
  return (snapshot) => {
    const threads = snapshot.threads;
    if (threads === prevThreads) return prevResult;
    if (prevThreads && prevThreads.length === threads.length) {
      let changedIndices: number[] | undefined;
      for (let i = 0; i < threads.length; i++) {
        const next = threads[i];
        const prev = prevThreads[i];
        if (next === prev) continue;
        if (!sameDirectoryEntry(prevResult[i], next)) {
          (changedIndices ??= []).push(i);
        }
      }
      prevThreads = threads;
      if (!changedIndices) return prevResult;
      const nextResult = prevResult.slice();
      for (const idx of changedIndices) nextResult[idx] = toDirectoryEntry(threads[idx]);
      prevResult = nextResult;
      return prevResult;
    }
    let unchanged = prevResult.length === threads.length;
    if (unchanged) {
      for (let i = 0; i < threads.length; i++) {
        if (!sameDirectoryEntry(prevResult[i], threads[i])) {
          unchanged = false;
          break;
        }
      }
    }
    prevThreads = threads;
    if (unchanged) return prevResult;
    prevResult = threads.map(toDirectoryEntry);
    return prevResult;
  };
}

export type ChiefInfo = { id: string; title: string };

export function createChiefInfoSelector(): (snapshot: Snapshot) => ChiefInfo | undefined {
  let prevThreads: readonly Thread[] | undefined;
  let prevResult: ChiefInfo | undefined;
  return (snapshot) => {
    const threads = snapshot.threads;
    if (threads === prevThreads) return prevResult;
    prevThreads = threads;
    const found = threads.find(
      (each) => each.delegate && !each.deleted && each.placement !== 'retired',
    );
    if (!found) {
      prevResult = undefined;
      return undefined;
    }
    if (prevResult && prevResult.id === found.id && prevResult.title === found.title) {
      return prevResult;
    }
    prevResult = { id: found.id, title: found.title };
    return prevResult;
  };
}

export function createHadChiefSelector(): (snapshot: Snapshot) => boolean {
  let prevThreads: readonly Thread[] | undefined;
  let prevResult = false;
  return (snapshot) => {
    const threads = snapshot.threads;
    if (threads === prevThreads) return prevResult;
    if (prevThreads && prevResult && prevThreads.length === threads.length) {
      let delegateTouched = false;
      for (let i = 0; i < threads.length; i++) {
        const next = threads[i];
        const prev = prevThreads[i];
        if (next === prev) continue;
        if (Boolean(prev.delegate) !== Boolean(next.delegate)) {
          delegateTouched = true;
          break;
        }
      }
      if (!delegateTouched) {
        prevThreads = threads;
        return prevResult;
      }
    }
    prevThreads = threads;
    prevResult = threads.some((each) => each.delegate);
    return prevResult;
  };
}

function sameThreadRole(a: Thread['role'], b: Thread['role']): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return (
    a.kind === b.kind && (a.kind !== 'reviewer' || b.kind !== 'reviewer' || a.author === b.author)
  );
}

function sameTreeTopology(a: Thread, b: Thread): boolean {
  return (
    a.id === b.id &&
    Boolean(a.deleted) === Boolean(b.deleted) &&
    a.warp === b.warp &&
    a.placement === b.placement &&
    a.parent === b.parent &&
    a.delegation === b.delegation &&
    sameThreadRole(a.role, b.role)
  );
}

const delegatedCountsCache = new WeakMap<
  ThreadBranch,
  { working: number; ready: number; blocked: number }
>();

/** Memoized `delegatedCounts` keyed by immutable `ThreadBranch` node identity. */
export function cachedDelegatedCounts(branch: ThreadBranch): {
  working: number;
  ready: number;
  blocked: number;
} {
  let counts = delegatedCountsCache.get(branch);
  if (!counts) {
    counts = delegatedCounts(branch);
    delegatedCountsCache.set(branch, counts);
  }
  return counts;
}

const finishedDescendantCache = new WeakMap<ThreadBranch, boolean>();

/** O(1) cached check for whether `branch` has any finished-delegation descendant. */
export function hasFinishedDescendant(branch: ThreadBranch): boolean {
  let cached = finishedDescendantCache.get(branch);
  if (cached !== undefined) return cached;
  cached = false;
  for (const child of branch.children) {
    if (child.thread.delegation === 'finished' || hasFinishedDescendant(child)) {
      cached = true;
      break;
    }
  }
  finishedDescendantCache.set(branch, cached);
  return cached;
}

export interface ThreadTreeView {
  roots: ThreadBranch[];
  activeRoots: ThreadBranch[];
  backlogRoots: ThreadBranch[];
  retiredRoots: ThreadBranch[];
  retiredRootCount: number;
  /** Non-retired threads in `roots`, for `OfflineHosts` without scanning retired threads. */
  activeThreads: Thread[];
}

function reuseSubtree(
  node: ThreadBranch,
  prevNodes: ReadonlyMap<string, ThreadBranch>,
): ThreadBranch {
  if (node.children.length > 0) {
    let allMatched = true;
    for (let i = 0; i < node.children.length; i++) {
      const child = reuseSubtree(node.children[i], prevNodes);
      node.children[i] = child;
      if (child !== prevNodes.get(child.thread.id)) allMatched = false;
    }
    const prev = prevNodes.get(node.thread.id);
    if (
      allMatched &&
      prev &&
      prev.thread === node.thread &&
      prev.children.length === node.children.length &&
      prev.children.every((child, idx) => child === node.children[idx])
    ) {
      return prev;
    }
    return node;
  }
  const prev = prevNodes.get(node.thread.id);
  if (prev && prev.thread === node.thread && prev.children.length === 0) return prev;
  return node;
}

function collectActiveThreads(roots: readonly ThreadBranch[]): Thread[] {
  const active: Thread[] = [];
  const walk = (branch: ThreadBranch) => {
    if (branch.thread.placement === 'active') active.push(branch.thread);
    for (const child of branch.children) walk(child);
  };
  for (const root of roots) walk(root);
  return active;
}

/**
 * Incrementally maintains the sidebar `threadTree` with structural sharing:
 * - Non-structural updates (status, spinner, unread, title, lastUsedAt) path-copy
 *   only the changed node and its ancestor chain, preserving `===` identity for
 *   all other `ThreadBranch` roots and subtrees.
 * - Retired-root updates are deferred while `includeRetiredUpdates` is false and
 *   flushed on demand if the Retired section is opened.
 * - Structural rebuilds reuse unchanged subtrees bottom-up.
 */
export function createThreadTreeCache() {
  let prevThreads: readonly Thread[] | undefined;
  let prevWarpFilter: string | undefined;
  let nodeById = new Map<string, ThreadBranch>();
  let parentById = new Map<string, string | undefined>();
  let rootIndexById = new Map<string, number>();
  let placementIndexById = new Map<string, { placement: Thread['placement']; index: number }>();
  let rootOfId = new Map<string, string>();
  const staleRetiredUpdates = new Map<string, Thread>();
  let view: ThreadTreeView = {
    roots: [],
    activeRoots: [],
    backlogRoots: [],
    retiredRoots: [],
    retiredRootCount: 0,
    activeThreads: [],
  };

  function indexTree(roots: ThreadBranch[], prevNodes: ReadonlyMap<string, ThreadBranch>) {
    const reusedRoots = roots.map((root) => reuseSubtree(root, prevNodes));
    const nextNodes = new Map<string, ThreadBranch>();
    const nextParent = new Map<string, string | undefined>();
    const nextRootIndex = new Map<string, number>();
    const nextPlacementIndex = new Map<string, { placement: Thread['placement']; index: number }>();
    const nextRootOf = new Map<string, string>();
    const activeRoots: ThreadBranch[] = [];
    const backlogRoots: ThreadBranch[] = [];
    const retiredRoots: ThreadBranch[] = [];

    const walk = (branch: ThreadBranch, parentId: string | undefined, rootId: string) => {
      nextNodes.set(branch.thread.id, branch);
      nextParent.set(branch.thread.id, parentId);
      nextRootOf.set(branch.thread.id, rootId);
      for (const child of branch.children) walk(child, branch.thread.id, rootId);
    };

    for (let i = 0; i < reusedRoots.length; i++) {
      const root = reusedRoots[i];
      const id = root.thread.id;
      nextRootIndex.set(id, i);
      if (root.thread.placement === 'active') {
        nextPlacementIndex.set(id, { placement: 'active', index: activeRoots.length });
        activeRoots.push(root);
      } else if (root.thread.placement === 'backlog') {
        nextPlacementIndex.set(id, { placement: 'backlog', index: backlogRoots.length });
        backlogRoots.push(root);
      } else {
        nextPlacementIndex.set(id, { placement: 'retired', index: retiredRoots.length });
        retiredRoots.push(root);
      }
      walk(root, undefined, id);
    }

    nodeById = nextNodes;
    parentById = nextParent;
    rootIndexById = nextRootIndex;
    placementIndexById = nextPlacementIndex;
    rootOfId = nextRootOf;
    staleRetiredUpdates.clear();
    view = {
      roots: reusedRoots,
      activeRoots,
      backlogRoots,
      retiredRoots,
      retiredRootCount: retiredRoots.length,
      activeThreads: collectActiveThreads(activeRoots),
    };
  }

  function applyInPlaceUpdates(updates: ReadonlyMap<string, Thread>) {
    if (updates.size === 0) return;
    // Collect all nodes whose thread changed or which have a changed descendant.
    const dirty = new Set<string>();
    const dirtyRoots = new Set<string>();
    for (const id of updates.keys()) {
      let cursor: string | undefined = id;
      while (cursor !== undefined) {
        dirty.add(cursor);
        const parent = parentById.get(cursor);
        if (parent === undefined) dirtyRoots.add(cursor);
        cursor = parent;
      }
    }

    const cloneDirty = (branch: ThreadBranch): ThreadBranch => {
      const id = branch.thread.id;
      if (!dirty.has(id)) return branch;
      const nextThread = updates.get(id) ?? branch.thread;
      let nextChildren = branch.children;
      for (let i = 0; i < branch.children.length; i++) {
        const child = branch.children[i];
        if (!dirty.has(child.thread.id)) continue;
        if (nextChildren === branch.children) nextChildren = branch.children.slice();
        nextChildren[i] = cloneDirty(child);
      }
      const nextNode: ThreadBranch = { thread: nextThread, children: nextChildren };
      nodeById.set(id, nextNode);
      return nextNode;
    };

    let nextRoots = view.roots;
    let nextActiveRoots = view.activeRoots;
    let nextBacklogRoots = view.backlogRoots;
    let nextRetiredRoots = view.retiredRoots;
    let activeChanged = false;

    for (const rootId of dirtyRoots) {
      const rootIdx = rootIndexById.get(rootId);
      if (rootIdx === undefined) continue;
      const updatedRoot = cloneDirty(view.roots[rootIdx]);
      if (nextRoots === view.roots) nextRoots = view.roots.slice();
      nextRoots[rootIdx] = updatedRoot;
      const placed = placementIndexById.get(rootId);
      if (!placed) continue;
      if (placed.placement === 'active') {
        if (nextActiveRoots === view.activeRoots) nextActiveRoots = view.activeRoots.slice();
        nextActiveRoots[placed.index] = updatedRoot;
        activeChanged = true;
      } else if (placed.placement === 'backlog') {
        if (nextBacklogRoots === view.backlogRoots) nextBacklogRoots = view.backlogRoots.slice();
        nextBacklogRoots[placed.index] = updatedRoot;
      } else {
        if (nextRetiredRoots === view.retiredRoots) nextRetiredRoots = view.retiredRoots.slice();
        nextRetiredRoots[placed.index] = updatedRoot;
      }
    }

    view = {
      roots: nextRoots,
      activeRoots: nextActiveRoots,
      backlogRoots: nextBacklogRoots,
      retiredRoots: nextRetiredRoots,
      retiredRootCount: nextRetiredRoots.length,
      activeThreads: activeChanged ? collectActiveThreads(nextActiveRoots) : view.activeThreads,
    };
  }

  return {
    get(
      threads: readonly Thread[],
      warpFilter: string | undefined,
      includeRetiredUpdates = true,
    ): ThreadTreeView {
      if (threads === prevThreads && warpFilter === prevWarpFilter) {
        if (includeRetiredUpdates && staleRetiredUpdates.size > 0) {
          const toFlush = new Map(staleRetiredUpdates);
          staleRetiredUpdates.clear();
          applyInPlaceUpdates(toFlush);
        }
        return view;
      }

      if (
        prevThreads !== undefined &&
        warpFilter === prevWarpFilter &&
        prevThreads.length === threads.length
      ) {
        let topologyChanged = false;
        const immediateUpdates = new Map<string, Thread>();
        for (let i = 0; i < threads.length; i++) {
          const next = threads[i];
          const prev = prevThreads[i];
          if (next === prev) continue;
          if (!sameTreeTopology(prev, next)) {
            topologyChanged = true;
            break;
          }
          if (!nodeById.has(next.id)) continue;
          const rootId = rootOfId.get(next.id);
          const placed = rootId ? placementIndexById.get(rootId) : undefined;
          if (placed?.placement === 'retired' && !includeRetiredUpdates) {
            staleRetiredUpdates.set(next.id, next);
          } else {
            staleRetiredUpdates.delete(next.id);
            immediateUpdates.set(next.id, next);
          }
        }
        if (!topologyChanged) {
          prevThreads = threads;
          if (includeRetiredUpdates && staleRetiredUpdates.size > 0) {
            for (const [id, entry] of staleRetiredUpdates) {
              if (!immediateUpdates.has(id)) immediateUpdates.set(id, entry);
            }
            staleRetiredUpdates.clear();
          }
          if (immediateUpdates.size > 0) applyInPlaceUpdates(immediateUpdates);
          return view;
        }
      }

      prevThreads = threads;
      prevWarpFilter = warpFilter;
      const filtered = threads.filter(
        (entry) => !entry.deleted && (!warpFilter || entry.warp === warpFilter),
      );
      indexTree(threadTree(filtered), nodeById);
      return view;
    },
  };
}

export interface WarpActivityCounts {
  running: number;
  idle: number;
  waiting: number;
}

type ActivityBucket = 'running' | 'idle' | 'waiting';

function warpBucket(thread: Thread): { warp: string; bucket: ActivityBucket } | undefined {
  if (!thread.warp || thread.delegation === 'finished' || thread.placement === 'retired') {
    return undefined;
  }
  if (isRunning(thread.status)) return { warp: thread.warp, bucket: 'running' };
  if (isIdle(thread.status)) return { warp: thread.warp, bucket: 'idle' };
  if (thread.status === 'waiting') return { warp: thread.warp, bucket: 'waiting' };
  return undefined;
}

/**
 * Incremental `warpActivity` cache that updates only warps whose counts
 * actually changed and keeps identical `{ running, idle, waiting }` object
 * references for untouched warps.
 */
export function createWarpActivityCache() {
  let prevThreads: readonly Thread[] | undefined;
  let prevMap = new Map<string, WarpActivityCounts>();

  return {
    get(threads: readonly Thread[]): ReadonlyMap<string, WarpActivityCounts> {
      if (threads === prevThreads) return prevMap;

      if (prevThreads && prevThreads.length === threads.length) {
        const deltas = new Map<string, { running: number; idle: number; waiting: number }>();
        const addDelta = (warp: string, bucket: ActivityBucket, delta: number) => {
          let entry = deltas.get(warp);
          if (!entry) {
            entry = { running: 0, idle: 0, waiting: 0 };
            deltas.set(warp, entry);
          }
          entry[bucket] += delta;
        };
        for (let i = 0; i < threads.length; i++) {
          const next = threads[i];
          const prev = prevThreads[i];
          if (next === prev) continue;
          const before = warpBucket(prev);
          const after = warpBucket(next);
          if (before?.warp === after?.warp && before?.bucket === after?.bucket) continue;
          if (before) addDelta(before.warp, before.bucket, -1);
          if (after) addDelta(after.warp, after.bucket, 1);
        }
        prevThreads = threads;
        if (deltas.size === 0) return prevMap;
        let nextMap: Map<string, WarpActivityCounts> | undefined;
        for (const [warp, delta] of deltas) {
          if (delta.running === 0 && delta.idle === 0 && delta.waiting === 0) continue;
          const current = prevMap.get(warp) ?? { running: 0, idle: 0, waiting: 0 };
          const running = current.running + delta.running;
          const idle = current.idle + delta.idle;
          const waiting = current.waiting + delta.waiting;
          nextMap ??= new Map(prevMap);
          if (running === 0 && idle === 0 && waiting === 0) {
            nextMap.delete(warp);
          } else {
            nextMap.set(warp, { running, idle, waiting });
          }
        }
        if (nextMap) prevMap = nextMap;
        return prevMap;
      }

      const rebuilt = new Map<string, WarpActivityCounts>();
      for (const thread of threads) {
        const item = warpBucket(thread);
        if (!item) continue;
        let counts = rebuilt.get(item.warp);
        if (!counts) {
          counts = { running: 0, idle: 0, waiting: 0 };
          rebuilt.set(item.warp, counts);
        }
        counts[item.bucket]++;
      }
      prevThreads = threads;

      let allSame = rebuilt.size === prevMap.size;
      for (const [warp, counts] of rebuilt) {
        const prior = prevMap.get(warp);
        if (
          prior &&
          prior.running === counts.running &&
          prior.idle === counts.idle &&
          prior.waiting === counts.waiting
        ) {
          rebuilt.set(warp, prior);
        } else {
          allSame = false;
        }
      }
      if (allSame) return prevMap;
      prevMap = rebuilt;
      return prevMap;
    },
  };
}

/**
 * Extracts only the open question/approval items that affect `threadNeedCounts`,
 * ignoring running/completed tool items so tool-item churn never re-renders the sidebar.
 */
export function selectSidebarControlItems(items: readonly Item[]): readonly Item[] {
  let result: Item[] | undefined;
  for (let i = 0; i < items.length; i++) {
    const item = items[i];
    if (item.kind === 'question' || item.kind === 'approval') {
      (result ??= []).push(item);
    }
  }
  return result ?? EMPTY_ITEMS;
}

const EMPTY_ITEMS: readonly Item[] = [];

export function sameControlItems(a: readonly Item[], b: readonly Item[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const x = a[i];
    const y = b[i];
    if (x === y) continue;
    if (x.id !== y.id || x.threadId !== y.threadId || x.kind !== y.kind || x.state !== y.state) {
      return false;
    }
  }
  return true;
}

/**
 * Whether two `threads` arrays are equivalent for the sidebar when retired
 * threads are collapsed and search is closed: ignores changes on retired root
 * threads (preserving exact updates for live threads, finished delegations, and
 * structural changes).
 */
export function sameVisibleSidebarThreads(
  a: readonly Thread[],
  b: readonly Thread[],
  includeRetired: boolean,
): boolean {
  if (a === b) return true;
  if (includeRetired) return false;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const x = a[i];
    const y = b[i];
    if (x === y) continue;
    if (!sameTreeTopology(x, y)) return false;
    // A retired thread with delegation === 'finished' may nest under a live parent.
    if (x.placement !== 'retired' || x.delegation === 'finished') return false;
  }
  return true;
}
