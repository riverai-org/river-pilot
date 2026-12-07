import { useEffect, useLayoutEffect, useMemo, useRef, useSyncExternalStore } from 'react';
import { listen } from '@tauri-apps/api/event';
import { isLinkError, workflow } from './api';
import { hostsSnapshot } from './hosts';
import { rowsStore } from './rows';
import type { Artifact, PlanSummary, Thread, Warp } from './types';

export interface PlanIndex {
  plans: PlanSummary[];
  threads: Thread[];
  warps: Warp[];
  /** Linked hosts whose plans this index lacks. */
  unreachable?: Array<{ name: string; error: string }>;
}

/**
 * The `plans` reply. Asked with `summaries: true`, a daemon lists plan
 * summaries without threads or warps, which the window already shows; an
 * older daemon sends every plan body, thread and warp.
 */
interface PlanIndexReply {
  plans: PlanSummary[];
  threads?: Thread[];
  warps?: Warp[];
  unreachable?: PlanIndex['unreachable'];
}

/**
 * What the workspace pane knows about one plan. `plan` is `null` once the
 * host says no plan has the id; `offline` marks an `error` caused by the link.
 */
export interface PlanEntry {
  plan?: Artifact | null;
  summary?: PlanSummary;
  error: string;
  offline: boolean;
}

interface Load<T> {
  value?: T;
  error: string;
  offline: boolean;
  stale: boolean;
  watchers: number;
}

/** How a daemon older than the `plan` operation refuses it. */
const UNKNOWN_OPERATION = 'Unknown River Pilot operation: plan';
const CACHE_BYTES = 1024 * 1024;
/** Upper bound on revalidation fetches for one on-demand plan lookup. */
const MAX_REVALIDATIONS = 3;
/** Max concurrent background brief prefetches; yields while any user-selected load runs. */
const PREFETCH_CONCURRENCY = 2;
/** Bounded in-memory artifact cache size (unwatched entries evict in LRU order). */
const MAX_MEMORY_ENTRIES = 64;

export interface PrefetchCandidate {
  id: string;
  revision?: number;
  threadId?: string;
}

interface IndexInvalidation {
  all: boolean;
  keys: Set<string>;
  threads: Set<string>;
}

interface IndexFetch {
  promise: Promise<void>;
  plans?: PlanSummary[];
  failure?: unknown;
  failed: boolean;
  invalidated: IndexInvalidation;
}

const plans = new Map<string, Load<Artifact | null>>();
const index: Load<PlanIndexReply> = {
  error: '',
  offline: false,
  stale: true,
  watchers: 0,
};
let cache: Map<string, Artifact> | undefined;
let indexFetch: IndexFetch | undefined;
let indexLoop: Promise<void> | undefined;
const planLoads = new Set<string>();
const inFlightRevision = new Map<string, number>();
const activeUserLoads = new Set<string>();
const activePrefetches = new Set<string>();
const prefetchQueue: PrefetchCandidate[] = [];
const prefetchFailedRevision = new Map<string, number>();
let legacyDaemon = false;
let listening = false;
let version = 0;
const subscribers = new Set<() => void>();

const message = (error: unknown) => (error instanceof Error ? error.message : String(error));
const noopSubscribe = () => () => {};
const zeroSnapshot = () => 0;
const EMPTY_BRIEFS: readonly PlanSummary[] = [];

function publish() {
  version++;
  for (const subscriber of subscribers) subscriber();
}

function subscribe(subscriber: () => void) {
  subscribers.add(subscriber);
  return () => void subscribers.delete(subscriber);
}

const snapshot = () => version;

// One cache per daemon this window is a client of: a store that moved to
// another machine is another daemon, with plans of its own.
const cacheKey = () => `river-pilot-plans:${hostsSnapshot().self.id}`;

function cached() {
  cache ??= new Map(
    Object.entries(
      JSON.parse(localStorage.getItem(cacheKey()) ?? '{}') as Record<string, Artifact>,
    ),
  );
  return cache;
}

function flushPlanCache(plans: Map<string, Artifact>) {
  let bytes = 0;
  for (const [id, kept] of [...plans].reverse()) {
    bytes += JSON.stringify(kept).length;
    if (bytes > CACHE_BYTES) plans.delete(id);
  }
  try {
    localStorage.setItem(cacheKey(), JSON.stringify(Object.fromEntries(plans)));
  } catch (error) {
    console.warn(`Not caching plans in localStorage: ${message(error)}`);
    plans.clear();
    localStorage.removeItem(cacheKey());
  }
}

function remember(plan: Artifact) {
  const plans = cached();
  plans.delete(plan.id);
  plans.set(plan.id, plan);
  flushPlanCache(plans);
}

function entry(id: string) {
  let load = plans.get(id);
  if (!load) {
    load = {
      value: cached().get(id),
      error: '',
      offline: false,
      stale: true,
      watchers: 0,
    };
    plans.set(id, load);
  }
  return load;
}

function touchEntry(id: string, load: Load<Artifact | null>) {
  if (plans.get(id) === load) {
    plans.delete(id);
    plans.set(id, load);
  }
}

function pruneMemoryCache() {
  if (plans.size <= MAX_MEMORY_ENTRIES) return;
  for (const [id, load] of plans) {
    if (plans.size <= MAX_MEMORY_ENTRIES) break;
    if (load.watchers > 0 || planLoads.has(id)) continue;
    plans.delete(id);
  }
}

function summaryOf(id: string): PlanSummary | undefined {
  return index.value?.plans.find((plan) => plan.id === id);
}

function summaryRevision(id: string): number | undefined {
  return summaryOf(id)?.revision;
}

function reconcileSummaryFlags(artifact: Artifact, summary?: PlanSummary): Artifact {
  if (!summary || summary.revision < artifact.revision) return artifact;
  if (artifact.unread === summary.unread && artifact.archived === summary.archived) return artifact;
  return { ...artifact, unread: summary.unread, archived: summary.archived };
}

function needsFetch(load: Load<Artifact | null>, targetRevision?: number): boolean {
  if (load.value === undefined) return true;
  if (load.value === null) return load.stale;
  if (load.stale) return true;
  if (targetRevision !== undefined && load.value.revision < targetRevision) return true;
  return false;
}

function removeFromPrefetchQueue(id: string) {
  const idx = prefetchQueue.findIndex((item) => item.id === id);
  if (idx >= 0) prefetchQueue.splice(idx, 1);
}

function emptyInvalidation(): IndexInvalidation {
  return { all: false, keys: new Set(), threads: new Set() };
}

function invalidateIndex(all: boolean, keys?: ReadonlySet<string>, threads?: ReadonlySet<string>) {
  index.stale = true;
  if (!indexFetch) return;
  if (all || (!keys?.size && !threads?.size)) {
    indexFetch.invalidated.all = true;
    return;
  }
  if (keys?.size) {
    for (const key of keys) indexFetch.invalidated.keys.add(key);
  } else if (threads?.size) {
    for (const thread of threads) indexFetch.invalidated.threads.add(thread);
  }
}

interface InvalidationCheck {
  direct: boolean;
  keyless: boolean;
}

function checkInvalidation(
  invalidated: IndexInvalidation,
  reference: string,
  matched?: PlanSummary,
): InvalidationCheck {
  if (invalidated.all) return { direct: true, keyless: false };
  for (const key of invalidated.keys) {
    if (key.startsWith(reference)) return { direct: true, keyless: false };
  }
  if (invalidated.threads.size) {
    if (!matched || reference !== matched.id || invalidated.threads.has(matched.threadId)) {
      return { direct: false, keyless: true };
    }
  }
  return { direct: false, keyless: false };
}

function listenOnce() {
  if (listening) return;
  listening = true;
  rowsStore.onChanges((changes) => {
    const threads = changes.touched.get('artifacts');
    if (!threads && !changes.everything) return;
    const keys = changes.keys?.get('artifacts');
    invalidateIndex(Boolean(changes.everything), keys, threads);
    if (index.watchers) void loadIndex();
    for (const [id, load] of plans) {
      const current =
        !changes.everything &&
        load.value &&
        !load.error &&
        !keys?.has(id) &&
        !(threads?.has(load.value.threadId) ?? false);
      if (current) continue;
      load.stale = true;
      prefetchFailedRevision.delete(id);
      if (load.watchers) void loadPlan(id);
    }
    if (changes.everything) prefetchFailedRevision.clear();
    else if (keys?.size) {
      for (const key of keys) prefetchFailedRevision.delete(key);
    }
  });
  const reloadAll = () => {
    invalidateIndex(true);
    prefetchFailedRevision.clear();
    if (index.watchers) void loadIndex();
    for (const [id, load] of plans) {
      load.stale = true;
      if (load.watchers) void loadPlan(id);
    }
  };
  void listen('river-pilot-resync', reloadAll).catch((error) =>
    console.debug('planStore resync listener unavailable:', error),
  );
  void listen('river-pilot-peer-synced', reloadAll).catch((error) =>
    console.debug('planStore peer-synced listener unavailable:', error),
  );
}

function startFetch(): IndexFetch {
  if (indexFetch) return indexFetch;
  index.stale = false;
  const current: IndexFetch = {
    promise: Promise.resolve(),
    failed: false,
    invalidated: emptyInvalidation(),
  };
  indexFetch = current;
  current.promise = (async () => {
    try {
      const reply = await workflow<PlanIndexReply>('', 'plans', { summaries: true });
      index.value = reply;
      index.error = '';
      index.offline = false;
      current.plans = reply.plans;
      for (const summary of reply.plans) {
        const load = plans.get(summary.id);
        if (!load) continue;
        if (load.value && summary.revision === load.value.revision) {
          const reconciled = reconcileSummaryFlags(load.value, summary);
          if (reconciled !== load.value) {
            load.value = reconciled;
            remember(reconciled);
          }
        }
        const staleCached = load.value && summary.revision > load.value.revision;
        const startedRev = inFlightRevision.get(summary.id);
        const staleInFlight =
          !load.value &&
          planLoads.has(summary.id) &&
          startedRev !== undefined &&
          startedRev < summary.revision;
        if (staleCached || staleInFlight) {
          load.stale = true;
          prefetchFailedRevision.delete(summary.id);
          if (load.watchers) void loadPlan(summary.id);
        }
      }
    } catch (error) {
      index.error = message(error);
      index.offline = isLinkError(error);
      current.failed = true;
      current.failure = error;
    } finally {
      if (indexFetch === current) indexFetch = undefined;
    }
    publish();
  })();
  return current;
}

function loadIndex() {
  indexLoop ??= (async () => {
    while (index.watchers && (index.stale || indexFetch)) {
      await startFetch().promise;
    }
  })().finally(() => {
    indexLoop = undefined;
    if (index.watchers && index.stale) void loadIndex();
  });
  return indexLoop;
}

/** A daemon without the `plan` operation: find the plan in a fresh index. */
async function planFromIndex(id: string) {
  const { plans } = await workflow<{ plans: Artifact[] }>('', 'plans');
  return plans.find((plan) => plan.id === id) ?? null;
}

function drainPrefetchQueue() {
  if (legacyDaemon) return;
  if (activeUserLoads.size > 0) return;
  while (activePrefetches.size < PREFETCH_CONCURRENCY && prefetchQueue.length > 0) {
    const next = prefetchQueue.shift()!;
    const load = entry(next.id);
    if (load.watchers > 0 || planLoads.has(next.id)) continue;
    const rev = next.revision ?? summaryRevision(next.id) ?? 0;
    if (prefetchFailedRevision.get(next.id) === rev) continue;
    if (!needsFetch(load, next.revision)) continue;
    void runPlanFetch(next.id, 'prefetch', next.threadId, next.revision);
  }
}

function loadPlan(id: string, threadIdHint?: string) {
  return runPlanFetch(id, 'user', threadIdHint);
}

async function runPlanFetch(
  id: string,
  initialMode: 'user' | 'prefetch',
  threadIdHint?: string,
  targetRevision?: number,
) {
  const load = entry(id);
  removeFromPrefetchQueue(id);
  if (planLoads.has(id)) {
    if (initialMode === 'user' && activePrefetches.has(id)) {
      activePrefetches.delete(id);
      activeUserLoads.add(id);
    }
    return;
  }
  planLoads.add(id);
  if (initialMode === 'user') activeUserLoads.add(id);
  else activePrefetches.add(id);

  let mode: 'user' | 'prefetch' = initialMode;
  try {
    let shouldRun =
      mode === 'user' ? load.stale && load.watchers > 0 : needsFetch(load, targetRevision);
    while (shouldRun) {
      load.stale = false;
      const startedRevision = targetRevision ?? summaryRevision(id);
      if (startedRevision !== undefined) inFlightRevision.set(id, startedRevision);
      else inFlightRevision.delete(id);
      const legacy = legacyDaemon;
      try {
        const fetched = legacy
          ? await planFromIndex(id)
          : await (() => {
              const summaryThreadId =
                threadIdHint ?? index.value?.plans.find((plan) => plan.id === id)?.threadId;
              return workflow<Artifact | null>(
                '',
                'plan',
                summaryThreadId ? { id, threadId: summaryThreadId } : { id },
              );
            })();
        if (!load.value || fetched === null || fetched.revision >= load.value.revision) {
          load.value = fetched;
        }
        const latestSummaryRev = summaryRevision(id);
        if (
          load.value &&
          latestSummaryRev !== undefined &&
          latestSummaryRev > load.value.revision &&
          (startedRevision === undefined || startedRevision < latestSummaryRev)
        ) {
          load.stale = true;
        }
        load.error = '';
        load.offline = false;
        prefetchFailedRevision.delete(id);
        if (load.value && (mode === 'user' || load.watchers > 0)) remember(load.value);
        touchEntry(id, load);
        publish();
      } catch (error) {
        if (!legacy && message(error).includes(UNKNOWN_OPERATION)) {
          legacyDaemon = true;
          prefetchQueue.length = 0;
          load.stale = true;
          if (load.watchers > 0) {
            mode = 'user';
            activePrefetches.delete(id);
            activeUserLoads.add(id);
            continue;
          }
          break;
        }
        const isUser = mode === 'user' || load.watchers > 0;
        if (isUser) {
          load.error = message(error);
          load.offline = isLinkError(error);
          publish();
        } else {
          load.stale = true;
          prefetchFailedRevision.set(id, targetRevision ?? summaryRevision(id) ?? 0);
        }
      }
      if (load.watchers > 0) {
        mode = 'user';
        activePrefetches.delete(id);
        activeUserLoads.add(id);
        shouldRun = load.stale;
      } else {
        shouldRun = false;
      }
    }
  } finally {
    planLoads.delete(id);
    inFlightRevision.delete(id);
    activeUserLoads.delete(id);
    activePrefetches.delete(id);
    pruneMemoryCache();
    drainPrefetchQueue();
  }
}

/**
 * Queues cold or outdated brief bodies for background prefetch in priority
 * order with bounded concurrency, yielding while any explicit user-selected
 * plan/brief fetch is in flight and deduplicating against in-flight requests.
 */
export function prefetchBriefs(candidates: readonly PrefetchCandidate[]): void {
  if (legacyDaemon || candidates.length === 0) return;
  listenOnce();
  const seen = new Set<string>();
  const nextQueue: PrefetchCandidate[] = [];
  for (const candidate of candidates) {
    if (!candidate.id || seen.has(candidate.id)) continue;
    seen.add(candidate.id);
    if (planLoads.has(candidate.id)) continue;
    const existing = plans.get(candidate.id);
    if (existing) {
      if (existing.watchers > 0) continue;
      if (!needsFetch(existing, candidate.revision)) continue;
    } else {
      const persisted = cached().get(candidate.id);
      const summary = summaryOf(candidate.id);
      if (persisted && summary && persisted.revision >= summary.revision) {
        // Hydrate into memory cache with reconciled mutable flags from the
        // current index summary without issuing a redundant IPC fetch.
        const hydrated: Load<Artifact | null> = {
          value: reconcileSummaryFlags(persisted, summary),
          error: '',
          offline: false,
          stale: false,
          watchers: 0,
        };
        plans.set(candidate.id, hydrated);
        pruneMemoryCache();
        continue;
      }
    }
    const rev = candidate.revision ?? summaryRevision(candidate.id) ?? 0;
    if (prefetchFailedRevision.get(candidate.id) === rev) continue;
    nextQueue.push(candidate);
  }
  prefetchQueue.length = 0;
  prefetchQueue.push(...nextQueue);
  drainPrefetchQueue();
}

/**
 * The plans open in workspace tabs, each fetched on its own by id. A plan
 * seen before renders from the cache at once; a host change to its owner,
 * or a resync, refreshes it. Remounting refetches nothing that is current.
 */
export function usePlans(ids: readonly string[], threadHints?: ReadonlyMap<string, string>) {
  useSyncExternalStore(subscribe, snapshot);
  const key = [...new Set(ids.filter(Boolean))].join('\n');
  const watchedRef = useRef<readonly string[]>([]);
  const hintsRef = useRef(threadHints);
  useLayoutEffect(() => {
    hintsRef.current = threadHints;
  }, [threadHints]);
  useEffect(() => {
    const next = key ? key.split('\n') : [];
    const prev = watchedRef.current;
    const prevSet = new Set(prev);
    const nextSet = new Set(next);
    watchedRef.current = next;
    const added = next.filter((id) => !prevSet.has(id));
    const removed = prev.filter((id) => !nextSet.has(id));
    if (added.length > 0) listenOnce();
    for (const id of added) {
      const load = entry(id);
      touchEntry(id, load);
      load.watchers++;
      const summary = summaryOf(id);
      if (load.value && summary && load.value.revision === summary.revision) {
        load.value = reconcileSummaryFlags(load.value, summary);
      }
      if (load.value) {
        const persisted = cached().get(id);
        if (
          !persisted ||
          persisted.revision !== load.value.revision ||
          persisted.unread !== load.value.unread ||
          persisted.archived !== load.value.archived
        ) {
          remember(load.value);
        }
      }
      if (load.error || (summary && load.value && summary.revision > load.value.revision)) {
        load.stale = true;
      }
      void loadPlan(id, hintsRef.current?.get(id));
    }
    for (const id of removed) {
      const load = entry(id);
      load.watchers--;
      if (load.watchers === 0 && activeUserLoads.has(id)) {
        activeUserLoads.delete(id);
        if (planLoads.has(id)) activePrefetches.add(id);
      }
    }
    if (removed.length > 0) {
      pruneMemoryCache();
      drainPrefetchQueue();
    }
  }, [key]);
  useEffect(
    () => () => {
      const current = watchedRef.current;
      watchedRef.current = [];
      for (const id of current) {
        const load = entry(id);
        load.watchers--;
        if (load.watchers === 0 && activeUserLoads.has(id)) {
          activeUserLoads.delete(id);
          if (planLoads.has(id)) activePrefetches.add(id);
        }
      }
      if (current.length > 0) {
        pruneMemoryCache();
        drainPrefetchQueue();
      }
    },
    [],
  );
  return {
    plan: (id: string): PlanEntry => {
      const load = entry(id);
      return {
        plan: load.value,
        summary: index.value?.plans.find((plan) => plan.id === id),
        error: load.error,
        offline: load.offline,
      };
    },
    retry: (id: string) => {
      prefetchFailedRevision.delete(id);
      entry(id).stale = true;
      void loadPlan(id, hintsRef.current?.get(id));
    },
  };
}

function findPlanIn(
  list: readonly PlanSummary[] | undefined,
  reference: string,
): PlanSummary | undefined {
  const matches = list?.filter((plan) => !plan.trashed && plan.id.startsWith(reference)) ?? [];
  return matches.length === 1 ? matches[0] : undefined;
}

/** Synchronous lookup of one untrashed plan/brief by ID or prefix from the shared index. */
export function findPlanReference(reference: string): PlanSummary | undefined {
  return findPlanIn(index.value?.plans, reference);
}

/** Synchronous lookup of one untrashed plan/brief when the shared index is settled and current. */
export function currentPlanReference(reference: string): PlanSummary | undefined {
  return index.value && !index.stale && !index.error && !indexFetch
    ? findPlanReference(reference)
    : undefined;
}

/** Whether the shared plan index has not yet loaded cleanly (cold or last load failed). */
export function isPlanIndexUnavailable(): boolean {
  return !index.value || Boolean(index.error);
}

/**
 * Resolves one untrashed plan or brief by ID or unique prefix, loading or
 * refreshing the shared summary index on demand when it is absent, stale,
 * in flight, or last failed to refresh. Revalidates if an invalidation
 * affecting `reference` lands while a fetch is in flight, without waiting
 * for unrelated background watcher refreshes to drain; key-less peer
 * notifications trigger at most one revalidation fetch and `cancelled`
 * stops retries immediately. If validity remains unresolved when the retry
 * budget expires, returns `undefined` (fails closed without navigating from
 * an invalidated snapshot). Rejects when a refresh fails so callers can
 * report the error.
 */
export async function resolvePlanReference(
  reference: string,
  cancelled?: () => boolean,
): Promise<PlanSummary | undefined> {
  if (cancelled?.()) return undefined;
  if (index.value && !index.stale && !index.error && !indexFetch) {
    return findPlanReference(reference);
  }
  listenOnce();
  let keylessRevalidated = false;
  for (let attempt = 0; ; attempt++) {
    if (cancelled?.()) return undefined;
    const fetch = startFetch();
    await fetch.promise;
    if (cancelled?.()) return undefined;
    if (fetch.failed) throw fetch.failure;
    const matched = findPlanIn(fetch.plans, reference);
    const { direct, keyless } = checkInvalidation(fetch.invalidated, reference, matched);
    if (!direct && !keyless) return matched;
    if (attempt >= MAX_REVALIDATIONS) return undefined;
    if (!direct && keyless) {
      if (keylessRevalidated) return undefined;
      keylessRevalidated = true;
    }
  }
}

/**
 * The one untrashed plan whose ID is `reference` or starts with it, from the shared index of
 * every host's plans, so a chip asks the host for nothing of its own.
 */
export function usePlanReference(reference: string): PlanSummary | undefined {
  useSyncExternalStore(subscribe, snapshot, snapshot);
  useEffect(() => {
    listenOnce();
    index.watchers++;
    void loadIndex();
    return () => {
      index.watchers--;
    };
  }, []);
  return findPlanReference(reference);
}

/**
 * The plan summaries with the threads and warps the window shows, then any
 * the reply named that the window lacks.
 */
function planIndex(reply: PlanIndexReply, threads: Thread[], warps: Warp[]): PlanIndex {
  const threadIds = new Set(threads.map((thread) => thread.id));
  const warpIds = new Set(warps.map((warp) => warp.id));
  return {
    plans: reply.plans,
    threads: [...threads, ...(reply.threads ?? []).filter((thread) => !threadIds.has(thread.id))],
    warps: [...warps, ...(reply.warps ?? []).filter((warp) => !warpIds.has(warp.id))],
    unreachable: reply.unreachable,
  };
}

/**
 * Every plan summary, with its owner threads and warps from the window's own
 * `threads` and `warps`, for the Plans list. It is fetched only while
 * `enabled` and only when a plan changed or the link resynced; thread and
 * warp changes never refetch it.
 */
export function usePlanIndex(enabled: boolean, threads: Thread[], warps: Warp[]) {
  useSyncExternalStore(subscribe, snapshot);
  const reply = index.value;
  const value = useMemo(() => reply && planIndex(reply, threads, warps), [reply, threads, warps]);
  useEffect(() => {
    if (!enabled) return;
    listenOnce();
    index.watchers++;
    void loadIndex();
    return () => {
      index.watchers--;
    };
  }, [enabled]);
  return {
    index: value,
    error: index.error,
    retry: () => {
      invalidateIndex(true);
      void loadIndex();
    },
  };
}

/**
 * Every known brief summary from the shared index. Fetches and subscribes
 * lazily only while `enabled` (e.g. while the composer's `@` picker is open),
 * so unrelated plan or brief updates never re-render idle surfaces.
 */
export function useBriefSummaries(enabled: boolean): readonly PlanSummary[] {
  useSyncExternalStore(
    enabled ? subscribe : noopSubscribe,
    enabled ? snapshot : zeroSnapshot,
    zeroSnapshot,
  );
  useEffect(() => {
    if (!enabled) return;
    listenOnce();
    if (index.error) index.stale = true;
    index.watchers++;
    void loadIndex();
    return () => {
      index.watchers--;
    };
  }, [enabled]);
  const reply = enabled ? index.value : undefined;
  return useMemo(
    () => (reply ? reply.plans.filter((plan) => plan.kind === 'brief') : EMPTY_BRIEFS),
    [reply],
  );
}

/**
 * Updates cached brief read/archive flags immediately once the host confirms
 * `set_brief_state`, preventing flicker before the next `plans` refresh lands.
 */
export function patchBriefSummary(
  id: string,
  patch: { unread?: boolean; archived?: boolean },
): void {
  let changed = false;
  if (index.value) {
    const next = index.value.plans.map((plan) => (plan.id === id ? { ...plan, ...patch } : plan));
    if (next.some((plan, i) => plan !== index.value!.plans[i])) {
      index.value = { ...index.value, plans: next };
      changed = true;
    }
  }
  const open = plans.get(id);
  if (open?.value) {
    open.value = { ...open.value, ...patch };
    remember(open.value);
    changed = true;
  }
  if (changed) publish();
}

/**
 * Updates cached brief read/archive flags for multiple briefs in one pass and
 * publishes once, avoiding per-row array copies during bulk triage.
 */
export function patchBriefSummaries(
  patches: ReadonlyMap<string, { unread?: boolean; archived?: boolean }>,
): void {
  if (patches.size === 0) return;
  let changed = false;
  if (index.value) {
    let listChanged = false;
    const next = index.value.plans.map((plan) => {
      const patch = patches.get(plan.id);
      if (!patch) return plan;
      listChanged = true;
      return { ...plan, ...patch };
    });
    if (listChanged) {
      index.value = { ...index.value, plans: next };
      changed = true;
    }
  }
  let cacheChanged = false;
  const persisted = cached();
  for (const [id, patch] of patches) {
    const open = plans.get(id);
    if (open?.value) {
      open.value = { ...open.value, ...patch };
      persisted.delete(open.value.id);
      persisted.set(open.value.id, open.value);
      cacheChanged = true;
      changed = true;
    }
  }
  if (cacheChanged) flushPlanCache(persisted);
  if (changed) publish();
}

/** Updates the cached artifact immediately once the editor confirms a save. */
export function rememberSavedPlan(plan: Artifact): void {
  const open = plans.get(plan.id);
  if (open && (!open.value || plan.revision >= open.value.revision)) {
    open.value = plan;
    touchEntry(plan.id, open);
    remember(plan);
    publish();
  }
}

/** Clears in-memory caches, index state, and prefetch queues between tests. */
export function resetPlanStoreForTest(): void {
  plans.clear();
  index.value = undefined;
  index.error = '';
  index.offline = false;
  index.stale = true;
  index.watchers = 0;
  cache = undefined;
  indexFetch = undefined;
  indexLoop = undefined;
  planLoads.clear();
  inFlightRevision.clear();
  activeUserLoads.clear();
  activePrefetches.clear();
  prefetchQueue.length = 0;
  prefetchFailedRevision.clear();
  legacyDaemon = false;
  publish();
}
