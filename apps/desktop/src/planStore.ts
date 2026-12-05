import { useEffect, useMemo, useSyncExternalStore } from 'react';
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

function remember(plan: Artifact) {
  const plans = cached();
  plans.delete(plan.id);
  plans.set(plan.id, plan);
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
      if (load.watchers) void loadPlan(id);
    }
  });
  const reloadAll = () => {
    invalidateIndex(true);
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

async function loadPlan(id: string) {
  const load = entry(id);
  if (planLoads.has(id)) return;
  planLoads.add(id);
  while (load.stale && load.watchers) {
    load.stale = false;
    const legacy = legacyDaemon;
    try {
      load.value = legacy
        ? await planFromIndex(id)
        : await workflow<Artifact | null>('', 'plan', { id });
      load.error = '';
      load.offline = false;
      if (load.value) remember(load.value);
    } catch (error) {
      if (!legacy && message(error).includes(UNKNOWN_OPERATION)) {
        legacyDaemon = true;
        load.stale = true;
        continue;
      }
      load.error = message(error);
      load.offline = isLinkError(error);
    }
    publish();
  }
  planLoads.delete(id);
}

/**
 * The plans open in workspace tabs, each fetched on its own by id. A plan
 * seen before renders from the cache at once; a host change to its owner,
 * or a resync, refreshes it. Remounting refetches nothing that is current.
 */
export function usePlans(ids: readonly string[]) {
  useSyncExternalStore(subscribe, snapshot);
  const key = ids.join('\n');
  useEffect(() => {
    if (!key) return;
    listenOnce();
    const watched = key.split('\n');
    for (const id of watched) {
      const load = entry(id);
      load.watchers++;
      if (load.error) load.stale = true;
      void loadPlan(id);
    }
    return () => {
      for (const id of watched) entry(id).watchers--;
    };
  }, [key]);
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
      entry(id).stale = true;
      void loadPlan(id);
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

/** Updates the cached artifact immediately once the editor confirms a save. */
export function rememberSavedPlan(plan: Artifact): void {
  const open = plans.get(plan.id);
  if (open && (!open.value || plan.revision >= open.value.revision)) {
    open.value = plan;
    remember(plan);
    publish();
  }
}
