import { useEffect, useSyncExternalStore } from 'react';
import { isLinkError, workflow } from './api';
import { errorText, report } from './report';
import { watchRows } from './rows';
import type { PullRequest } from './types';

export type PrStateFilter = 'all' | 'open' | 'merged' | 'closed';

export interface ThreadPrMention {
  itemId: string;
  at?: string;
  kind: string;
  snippet: string;
}

export type MentionedPullRequest = PullRequest & {
  closedAt?: string | null;
};

export interface ThreadPrEntry {
  url: string;
  owner: string;
  repo: string;
  number: number;
  owned: boolean;
  lastMentionedAt?: string;
  mentionCount: number;
  mentions: ThreadPrMention[];
  pr?: MentionedPullRequest;
  cachedAt?: string;
  needsRefresh: boolean;
  /** Non-fatal hydration note (e.g. GitHub GraphQL quota pause). */
  note?: string;
  /** True when the latest hydration failed; details stay in debug logs (never raw UI error text). */
  unavailable?: boolean;
  /** Hydration request is currently in flight for this URL. */
  hydrating?: boolean;
}

export interface ThreadPrsReply {
  repoUrl?: string;
  owned: ThreadPrEntry[];
  totalOwned?: number;
  hasMoreOwned?: boolean;
  mentioned: ThreadPrEntry[];
  totalMentioned: number;
  hasMore: boolean;
  isPersistent?: boolean;
}

export interface ThreadPrsState {
  data?: ThreadPrsReply;
  loading: boolean;
  refreshing: boolean;
  failed: boolean;
  limit: number;
  showAllOwned: boolean;
}

interface PendingRead {
  limit: number;
  showAllOwned: boolean;
  forceHydrate: boolean;
  hydrate: boolean;
  listed?: readonly string[];
}

export const INITIAL_PR_LIMIT = 15;
export const PR_LIMIT_STEP = 15;
export const MAX_PR_LIMIT = 100;
/** Matches `pr::BATCH` on the daemon so lazy hydration packs into single GraphQL queries. */
const HYDRATE_CONCURRENCY = 6;
const KEPT_THREADS = 20;
const NOT_PR_CLIENT_TTL_MS = 30 * 60 * 1000;

const EMPTY_STATE: ThreadPrsState = {
  loading: false,
  refreshing: false,
  failed: false,
  limit: INITIAL_PR_LIMIT,
  showAllOwned: false,
};

const states = new Map<string, ThreadPrsState>();
const inFlightReads = new Set<string>();
const pendingReads = new Map<string, PendingRead>();
const hydratingUrls = new Set<string>();
/**
 * Per-thread mirror of confirmed non-PR / inaccessible-repo URLs. Keyed by `(threadId, url)`
 * rather than globally so a host lacking permission for a private repo can never erase an
 * already-verified PR on another host's thread.
 */
const knownNotPr = new Map<string, number>();
/** Tracks the last `(limit, mentionedSignature)` auto-refilled to guarantee loop termination. */
const lastAutoRefill = new Map<string, string>();
/** Latest caller-supplied GitHub-listed repositories per thread, reused by auto-refills. */
const lastListed = new Map<string, readonly string[]>();
const listeners = new Set<() => void>();

function threadUrlKey(threadId: string, url: string): string {
  return `${threadId}\0${url.toLowerCase()}`;
}

function isKnownNotPr(threadId: string, url: string): boolean {
  const key = threadUrlKey(threadId, url);
  const expiresAt = knownNotPr.get(key);
  if (expiresAt === undefined) return false;
  if (Date.now() > expiresAt) {
    knownNotPr.delete(key);
    return false;
  }
  return true;
}

function recordNotPr(threadId: string, url: string) {
  knownNotPr.set(threadUrlKey(threadId, url), Date.now() + NOT_PR_CLIENT_TTL_MS);
}

function clearNotPrForThread(threadId: string) {
  const prefix = `${threadId}\0`;
  for (const key of [...knownNotPr.keys()]) {
    if (key.startsWith(prefix)) knownNotPr.delete(key);
  }
}

function notify() {
  listeners.forEach((listener) => listener());
}

function setState(threadId: string, next: ThreadPrsState) {
  states.delete(threadId);
  states.set(threadId, next);
  for (const oldest of [...states.keys()].slice(0, Math.max(0, states.size - KEPT_THREADS))) {
    states.delete(oldest);
  }
  notify();
}

function currentOf(threadId: string): ThreadPrsState {
  return states.get(threadId) ?? EMPTY_STATE;
}

/** Validates that a URL is strictly `http:` or `https:` before opening or rendering as a link. */
export function isSafeHttpUrl(raw: string | undefined | null): raw is string {
  if (!raw) return false;
  try {
    const parsed = new URL(raw);
    return parsed.protocol === 'https:' || parsed.protocol === 'http:';
  } catch {
    return false;
  }
}

/** Canonical state bucket for filtering. */
export function prFilterBucket(entry: ThreadPrEntry): Exclude<PrStateFilter, 'all'> | 'unknown' {
  const state = entry.pr?.state;
  if (state === 'OPEN') return 'open';
  if (state === 'MERGED') return 'merged';
  if (state === 'CLOSED') return 'closed';
  return 'unknown';
}

/** Visual icon/tone kind for one PR entry. */
export type PrVisualState = 'open' | 'draft' | 'merged' | 'closed' | 'unknown';

export function prVisualState(entry: ThreadPrEntry): PrVisualState {
  const pr = entry.pr;
  if (!pr) return 'unknown';
  if (pr.state === 'MERGED') return 'merged';
  if (pr.state === 'CLOSED') return 'closed';
  if (pr.state === 'OPEN') return pr.isDraft ? 'draft' : 'open';
  return 'unknown';
}

/** Structural sort priority: OPEN ready -> OPEN draft -> hydrating -> MERGED -> CLOSED -> unavailable. */
function entrySortRank(entry: ThreadPrEntry): number {
  const pr = entry.pr;
  if (pr) {
    if (pr.state === 'OPEN') return pr.isDraft ? 1 : 0;
    if (pr.state === 'MERGED') return 3;
    if (pr.state === 'CLOSED') return 4;
    return 4;
  }
  return entry.unavailable ? 5 : 2;
}

/** Sorts entries cleanly (OPEN ready -> OPEN draft -> hydrating -> MERGED -> CLOSED) preserving recency within tiers. */
export function sortPrEntries(entries: readonly ThreadPrEntry[]): ThreadPrEntry[] {
  return [...entries].sort((a, b) => entrySortRank(a) - entrySortRank(b));
}

/** Returns transient-error entries that could not be hydrated right now (shown quietly outside main counts). */
export function unavailablePrEntries(data: ThreadPrsReply | undefined): ThreadPrEntry[] {
  return [...(data?.owned ?? []), ...(data?.mentioned ?? [])].filter(
    (entry) => !entry.pr && Boolean(entry.unavailable),
  );
}

/**
 * Picks the entry to show in the detail inspector: keeps the user's selected verified PR when still
 * visible, else auto-selects the first verified PR. Never auto-selects an unavailable or unhydrated
 * mention as a broken hero card.
 */
export function pickDefaultSelectedPr(
  entries: readonly ThreadPrEntry[],
  selectedUrl?: string,
): ThreadPrEntry | undefined {
  const verified = entries.filter((entry) => Boolean(entry.pr));
  if (!verified.length) return undefined;
  if (selectedUrl) {
    const lower = selectedUrl.toLowerCase();
    const match = verified.find((entry) => entry.url.toLowerCase() === lower);
    if (match) return match;
  }
  return verified[0];
}

/** Counts verified PRs across filter buckets (Owned + Mentioned combined); `all` always equals `open + merged + closed`. */
export function countPrFilters(data: ThreadPrsReply | undefined): Record<PrStateFilter, number> {
  const all = [...(data?.owned ?? []), ...(data?.mentioned ?? [])];
  let open = 0;
  let merged = 0;
  let closed = 0;
  for (const entry of all) {
    const bucket = prFilterBucket(entry);
    if (bucket === 'open') open += 1;
    else if (bucket === 'merged') merged += 1;
    else if (bucket === 'closed') closed += 1;
  }
  return { all: open + merged + closed, open, merged, closed };
}

/**
 * Filters entries by selected state bucket, excluding transient `unavailable` rows (which render
 * in a quiet collapsed footer disclosure). Under `'all'`, hydrating rows stay in the list so
 * viewport observation can hydrate them; under a specific state bucket, only matching verified PRs
 * render so the list always matches the pill count.
 */
export function filterPrEntries(
  entries: readonly ThreadPrEntry[],
  filter: PrStateFilter,
): ThreadPrEntry[] {
  const active = entries.filter((entry) => Boolean(entry.pr) || !entry.unavailable);
  if (filter === 'all') return sortPrEntries(active);
  return sortPrEntries(active.filter((entry) => prFilterBucket(entry) === filter));
}

/** Short relative age label (e.g. `just now`, `2m ago`, `3h ago`, `2d ago`). */
export function formatShortAge(iso: string | undefined, nowMs: number): string {
  if (!iso) return '';
  const parsed = Date.parse(iso);
  if (!Number.isFinite(parsed)) return '';
  const secs = Math.max(0, Math.floor((nowMs - parsed) / 1000));
  if (secs < 45) return 'just now';
  if (secs < 3600) return `${Math.floor(secs / 60)}m ago`;
  if (secs < 86400) return `${Math.floor(secs / 3600)}h ago`;
  return `${Math.floor(secs / 86400)}d ago`;
}

/** Merges fresh local `thread_prs` reply with any already-hydrated client fields so UI never regresses. */
function mergeReply(
  threadId: string,
  previous: ThreadPrsReply | undefined,
  next: ThreadPrsReply,
): ThreadPrsReply {
  const filteredMentioned = next.mentioned.filter((entry) => !isKnownNotPr(threadId, entry.url));
  const dropped = next.mentioned.length - filteredMentioned.length;
  const adjustedNext: ThreadPrsReply =
    dropped > 0
      ? {
          ...next,
          mentioned: filteredMentioned,
          totalMentioned: Math.max(filteredMentioned.length, next.totalMentioned - dropped),
        }
      : next;
  if (!previous) return adjustedNext;
  const prevByUrl = new Map<string, ThreadPrEntry>();
  for (const entry of [...previous.owned, ...previous.mentioned]) {
    prevByUrl.set(entry.url.toLowerCase(), entry);
  }
  const mergeEntry = (entry: ThreadPrEntry): ThreadPrEntry => {
    const prev = prevByUrl.get(entry.url.toLowerCase());
    if (!prev) return entry;
    const pr = entry.pr ?? prev.pr;
    const cachedAt = entry.cachedAt ?? prev.cachedAt;
    const hydrating = hydratingUrls.has(threadUrlKey(threadId, entry.url));
    return {
      ...entry,
      pr,
      cachedAt,
      note: entry.pr ? undefined : prev.note,
      unavailable: entry.pr ? false : prev.unavailable,
      hydrating,
    };
  };
  return {
    ...adjustedNext,
    owned: adjustedNext.owned.map(mergeEntry),
    mentioned: adjustedNext.mentioned.map(mergeEntry),
  };
}

/** Patches one thread's mention entry for `url` (used for host-specific negative/error outcomes). */
function patchMentionedUrlInThread(
  threadId: string,
  url: string,
  updater: (entry: ThreadPrEntry) => ThreadPrEntry | null,
) {
  const current = states.get(threadId);
  if (!current?.data) return;
  const key = url.toLowerCase();
  let removed = false;
  let changed = false;
  const nextMentioned: ThreadPrEntry[] = [];
  for (const entry of current.data.mentioned) {
    if (entry.url.toLowerCase() !== key) {
      nextMentioned.push(entry);
      continue;
    }
    const updated = updater(entry);
    changed = true;
    if (updated === null) removed = true;
    else nextMentioned.push(updated);
  }
  if (!changed) return;
  states.set(threadId, {
    ...current,
    data: {
      ...current.data,
      mentioned: nextMentioned,
      totalMentioned: removed
        ? Math.max(nextMentioned.length, current.data.totalMentioned - 1)
        : current.data.totalMentioned,
    },
  });
  notify();
}

/** Patches every cached thread mentioning `url`, so concurrent threads share positive hydration results. */
function patchMentionedUrlAcrossThreads(
  url: string,
  updater: (entry: ThreadPrEntry) => ThreadPrEntry | null,
) {
  const key = url.toLowerCase();
  let anyChanged = false;
  for (const [threadId, current] of [...states.entries()]) {
    if (!current.data) continue;
    let removed = false;
    let changed = false;
    const nextMentioned: ThreadPrEntry[] = [];
    for (const entry of current.data.mentioned) {
      if (entry.url.toLowerCase() !== key) {
        nextMentioned.push(entry);
        continue;
      }
      const updated = updater(entry);
      changed = true;
      if (updated === null) removed = true;
      else nextMentioned.push(updated);
    }
    if (!changed) continue;
    anyChanged = true;
    states.set(threadId, {
      ...current,
      data: {
        ...current.data,
        mentioned: nextMentioned,
        totalMentioned: removed
          ? Math.max(nextMentioned.length, current.data.totalMentioned - 1)
          : current.data.totalMentioned,
      },
    });
  }
  if (anyChanged) notify();
}

interface PreviewResponse {
  pr?: Omit<MentionedPullRequest, 'threadId' | 'lastCheckedAt' | 'error'>;
  notPr?: boolean;
  note?: string | null;
  checkedAt?: string;
}

/**
 * Lazily hydrates the given mentioned PR URLs (typically the rows currently visible on screen)
 * with bounded concurrency. Skips already-merged PRs on forced refresh since merged PRs are immutable.
 */
export async function hydrateThreadPrUrls(
  threadId: string,
  urls: readonly string[],
  force = false,
) {
  const data = states.get(threadId)?.data;
  if (!data || !urls.length) return;

  const byKey = new Map(data.mentioned.map((e) => [e.url.toLowerCase(), e]));
  const queue: string[] = [];
  const seen = new Set<string>();
  for (const url of urls) {
    const key = url.toLowerCase();
    const inFlightKey = threadUrlKey(threadId, url);
    if (seen.has(key) || hydratingUrls.has(inFlightKey)) continue;
    const entry = byKey.get(key);
    if (!entry) continue;
    if (force && entry.pr?.state === 'MERGED') continue;
    if (!force && entry.pr && !entry.needsRefresh) continue;
    seen.add(key);
    queue.push(entry.url);
  }
  if (!queue.length) return;

  for (const url of queue) {
    hydratingUrls.add(threadUrlKey(threadId, url));
    patchMentionedUrlInThread(threadId, url, (entry) => ({ ...entry, hydrating: true }));
  }

  let removedAny = false;
  let cursor = 0;
  const worker = async () => {
    while (cursor < queue.length) {
      const url = queue[cursor++];
      const inFlightKey = threadUrlKey(threadId, url);
      try {
        // Route `pr_preview` with `threadId` so peer-owned threads cache `not_pr` on the same
        // host that serves `thread_prs`.
        const res = await workflow<PreviewResponse>(threadId, 'pr_preview', {
          url,
          force,
          classifyNotPr: true,
        });
        if (res.notPr) {
          removedAny = true;
          // Scope negative/permission-denied outcomes strictly to `threadId` so a host lacking
          // repo access never erases an already-verified PR on another host's thread.
          recordNotPr(threadId, url);
          patchMentionedUrlInThread(threadId, url, () => null);
        } else if (res.pr) {
          const checkedAt = res.checkedAt ?? new Date().toISOString();
          const hydrated: MentionedPullRequest = {
            ...res.pr,
            threadId: '',
            lastCheckedAt: checkedAt,
            error: null,
          };
          patchMentionedUrlAcrossThreads(url, (entry) => ({
            ...entry,
            pr: hydrated,
            cachedAt: checkedAt,
            needsRefresh: false,
            note: res.note ?? undefined,
            unavailable: false,
            hydrating: false,
          }));
        } else {
          patchMentionedUrlInThread(threadId, url, (entry) => ({
            ...entry,
            needsRefresh: false,
            hydrating: false,
          }));
        }
      } catch (err) {
        if (isLinkError(err)) {
          patchMentionedUrlInThread(threadId, url, (entry) => ({
            ...entry,
            hydrating: false,
          }));
        } else {
          // Keep raw error text out of the UI; log to debug channel instead.
          console.debug('[thread-prs] pr_preview failed for', url, errorText(err));
          patchMentionedUrlInThread(threadId, url, (entry) => ({
            ...entry,
            needsRefresh: false,
            unavailable: true,
            hydrating: false,
          }));
        }
      } finally {
        hydratingUrls.delete(inFlightKey);
      }
    }
  };

  await Promise.all(
    Array.from({ length: Math.min(HYDRATE_CONCURRENCY, queue.length) }, () => worker()),
  );

  // If `notPr` removals emptied the loaded mentioned page while older mentions remain on disk,
  // re-query `thread_prs` (which on the owning host now skips the cached `not_pr` entries).
  // Keyed by `(limit, removedUrls)` so a page can never loop indefinitely.
  if (removedAny) {
    const after = states.get(threadId);
    if (after?.data && after.data.mentioned.length === 0 && after.data.hasMore) {
      const sig = `${after.limit}:${queue.join(',')}`;
      if (lastAutoRefill.get(threadId) !== sig) {
        lastAutoRefill.set(threadId, sig);
        refreshThreadPrs(threadId, {
          limit: after.limit,
          hydrate: false,
          listed: lastListed.get(threadId),
        });
      }
    }
  }
}

/**
 * Reads `threadId`'s owned + recently mentioned PRs from local SQLite (`thread_prs`).
 * Merges any options requested while an earlier read is in flight so "Show older…" and
 * Refresh clicks are never dropped.
 */
export function refreshThreadPrs(
  threadId: string,
  options: {
    limit?: number;
    showAllOwned?: boolean;
    forceHydrate?: boolean;
    hydrate?: boolean;
    listed?: readonly string[];
  } = {},
) {
  const prev = currentOf(threadId);
  const limit = Math.min(MAX_PR_LIMIT, options.limit ?? prev.limit);
  const showAllOwned = options.showAllOwned ?? prev.showAllOwned;
  const hydrate = options.hydrate ?? false;
  const forceHydrate = options.forceHydrate ?? false;
  const listed = options.listed;
  if (listed !== undefined) lastListed.set(threadId, listed);
  if (forceHydrate) {
    clearNotPrForThread(threadId);
    lastAutoRefill.delete(threadId);
  }

  if (inFlightReads.has(threadId)) {
    const queued = pendingReads.get(threadId);
    pendingReads.set(threadId, {
      limit: Math.max(queued?.limit ?? prev.limit, limit),
      showAllOwned: Boolean(queued?.showAllOwned || showAllOwned),
      forceHydrate: Boolean(queued?.forceHydrate || forceHydrate),
      hydrate: Boolean(queued?.hydrate || hydrate),
      listed: listed ?? queued?.listed,
    });
    return;
  }
  inFlightReads.add(threadId);
  setState(threadId, {
    ...prev,
    limit,
    showAllOwned,
    loading: !prev.data,
    refreshing: forceHydrate || prev.refreshing,
  });

  const input: {
    limit: number;
    boundOwned: boolean;
    includeNotPr?: boolean;
    listed?: readonly string[];
  } = {
    limit,
    boundOwned: !showAllOwned,
    ...(forceHydrate ? { includeNotPr: true } : {}),
    ...(listed !== undefined ? { listed } : {}),
  };
  workflow<ThreadPrsReply>(threadId, 'thread_prs', input)
    .then(
      (reply) => {
        const merged = mergeReply(threadId, states.get(threadId)?.data, reply);
        // If every entry on the returned page was already known `notPr` locally (e.g. a peer
        // disconnected mid-hydration), advance `limit` once up to `MAX_PR_LIMIT` instead of
        // re-fetching the same slice.
        if (
          merged.mentioned.length === 0 &&
          reply.mentioned.length > 0 &&
          reply.hasMore &&
          limit < MAX_PR_LIMIT
        ) {
          const nextLimit = Math.min(MAX_PR_LIMIT, limit + PR_LIMIT_STEP);
          const advanceSig = `advance:${nextLimit}`;
          if (lastAutoRefill.get(threadId) !== advanceSig) {
            lastAutoRefill.set(threadId, advanceSig);
            const queued = pendingReads.get(threadId);
            pendingReads.set(threadId, {
              limit: Math.max(queued?.limit ?? 0, nextLimit),
              showAllOwned: Boolean(queued?.showAllOwned || showAllOwned),
              forceHydrate: Boolean(queued?.forceHydrate),
              hydrate: Boolean(queued?.hydrate),
              listed: queued?.listed ?? listed,
            });
          }
        }
        setState(threadId, {
          data: merged,
          loading: false,
          refreshing: forceHydrate,
          failed: false,
          limit,
          showAllOwned,
        });
        if (hydrate || forceHydrate) {
          const targets = merged.mentioned
            .filter((entry) =>
              forceHydrate ? entry.pr?.state !== 'MERGED' : entry.needsRefresh || !entry.pr,
            )
            .map((entry) => entry.url);
          if (targets.length) {
            void hydrateThreadPrUrls(threadId, targets, forceHydrate).finally(() => {
              const latest = states.get(threadId);
              if (latest?.refreshing) {
                setState(threadId, { ...latest, refreshing: false });
              }
            });
          } else if (forceHydrate) {
            const latest = states.get(threadId);
            if (latest?.refreshing) {
              setState(threadId, { ...latest, refreshing: false });
            }
          }
        }
      },
      (err: unknown) => {
        void report(err);
        const latest = currentOf(threadId);
        setState(threadId, {
          ...latest,
          loading: false,
          refreshing: false,
          failed: true,
        });
      },
    )
    .finally(() => {
      inFlightReads.delete(threadId);
      const next = pendingReads.get(threadId);
      if (next) {
        pendingReads.delete(threadId);
        refreshThreadPrs(threadId, next);
      }
    });
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/**
 * Live per-thread owned + mentioned PR state. Cached across thread switches so returning
 * to a thread renders immediately on frame 1 while refreshing local state in the background.
 * Hydration is driven lazily by viewport visibility (`hydrateThreadPrUrls`) rather than
 * polling off-screen rows.
 */
export function useThreadPrs(
  threadId: string,
  active: boolean,
  signal: string,
  listed?: readonly string[],
): ThreadPrsState {
  // Distinguish `undefined` (unread/failed list) from `[]` (read and empty).
  const listedKey = listed === undefined ? '\n' : listed.join(' ');
  useEffect(() => {
    if (!active) return;
    refreshThreadPrs(threadId, { hydrate: false, listed });
    return watchRows(['prs'], threadId, () => {
      refreshThreadPrs(threadId, { hydrate: false, listed });
    });
    // `listedKey` tracks `listed` value equality so stable arrays don't re-trigger reads.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [threadId, active, signal, listedKey]);

  return useSyncExternalStore(subscribe, () => currentOf(threadId));
}

export function clearThreadPrsForTest() {
  states.clear();
  inFlightReads.clear();
  pendingReads.clear();
  hydratingUrls.clear();
  knownNotPr.clear();
  lastAutoRefill.clear();
  lastListed.clear();
}
