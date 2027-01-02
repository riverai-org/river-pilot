import { useCallback, useContext, useEffect, useState, useSyncExternalStore } from 'react';
import { DaemonCapabilities } from './hooks';
import {
  createProviderStore,
  isLocalThread,
  parseAccountsList,
  parseTransientMap,
} from './providerWatch';
import { rowsStore, type Changes } from './rows';
import type {
  ProviderLimitPool,
  ProviderLimitWindow,
  ProviderLimits,
  ProviderLimitsList,
} from './types';

/** Visual severity of a limit window based on how much allowance remains. */
export type LimitTone = 'ok' | 'warn' | 'exhausted';

/** Percentage remaining at or below which a window enters the warning state. */
export const LIMIT_WARN_PERCENT = 20;

const POLL_MS = 3 * 60_000;
const VISIBILITY_STALE_MS = 60_000;
const TURN_DEBOUNCE_MS = 1_200;
const RESET_BUFFER_MS = 2_000;
const MAX_TIMER_MS = 24 * 60 * 60_000;

const CLOCK_TICK_MS = 30_000;

/**
 * Live wall clock: ticks every 30s while active and exposes an imperative
 * `refresh` callback for event handlers (opening, hovering, focusing). With a
 * `deadline`, it also ticks as that moment passes, so what ends then is not
 * shown up to a tick longer.
 */
export function useLimitClock(active: boolean, deadline?: number): [number, () => void] {
  const [now, setNow] = useState(() => Date.now());
  const refresh = useCallback(() => setNow(Date.now()), []);
  useEffect(() => {
    if (!active) return;
    const timer = setInterval(() => setNow(Date.now()), CLOCK_TICK_MS);
    let due: ReturnType<typeof setTimeout> | undefined;
    const arm = () => {
      const left = (deadline ?? Number.NaN) - Date.now();
      if (!(left > 0)) return;
      // Further off than a timer can wait: wait as long as one can, then look again.
      due = setTimeout(
        () => {
          setNow(Date.now());
          arm();
        },
        Math.min(left, MAX_TIMER_MS),
      );
    };
    arm();
    return () => {
      clearInterval(timer);
      clearTimeout(due);
    };
  }, [active, deadline]);
  return [now, refresh];
}

/** Clamps a numeric percentage to an integer in 0–100. */
export function clampPercent(value: number): number {
  if (!Number.isFinite(value)) return 0;
  return Math.max(0, Math.min(100, Math.round(value)));
}

/** Severity tone for a single window's remaining percentage. */
export function limitTone(remainingPercent: number): LimitTone {
  const remaining = clampPercent(remainingPercent);
  if (remaining <= 0) return 'exhausted';
  if (remaining <= LIMIT_WARN_PERCENT) return 'warn';
  return 'ok';
}

/** Tightest severity tone across a list of windows. */
export function overallLimitTone(windows: readonly ProviderLimitWindow[]): LimitTone {
  let tone: LimitTone = 'ok';
  for (const window of windows) {
    const next = limitTone(window.remainingPercent);
    if (next === 'exhausted') return 'exhausted';
    if (next === 'warn') tone = 'warn';
  }
  return tone;
}

/** Compact window label for the status bar. */
export function shortWindowLabel(window: Pick<ProviderLimitWindow, 'id' | 'label'>): string {
  switch (window.id) {
    case 'five_hour':
      return '5h';
    case 'seven_day':
      return '7d';
    case 'monthly':
      return 'Mo';
    default:
      return (window.label.trim() || windowHeading(window)).slice(0, 6);
  }
}

/** Heading shown above a window's progress bar in cards and popovers. */
export function windowHeading(window: Pick<ProviderLimitWindow, 'id' | 'label'>): string {
  const label = window.label.trim();
  const duration = /^(\d+)([hd])$/.exec(label);
  if (duration) return `${duration[1]}-${duration[2] === 'd' ? 'day' : 'hour'} limit`;
  if (!label) {
    if (window.id === 'five_hour') return '5-hour limit';
    if (window.id === 'seven_day') return 'Weekly limit';
    if (window.id === 'monthly') return 'Monthly limit';
    return 'Usage limit';
  }
  return /limit$/i.test(label) ? label : `${label} limit`;
}

/** Relative caption shown alongside the provider's exact local reset time. */
export function formatLimitReset(
  resetsAt: string | null | undefined,
  nowMs: number = Date.now(),
): string | null {
  if (!resetsAt) return null;
  const targetMs = Date.parse(resetsAt);
  if (Number.isNaN(targetMs)) return null;
  const diffMs = targetMs - nowMs;
  if (diffMs <= 0) return 'Resets soon';
  if (diffMs < 60_000) return 'Resets in <1m';
  if (diffMs < 24 * 3_600_000) {
    const totalMinutes = Math.ceil(diffMs / 60_000);
    if (totalMinutes < 60) return `Resets in ${totalMinutes}m`;
    const hours = Math.floor(totalMinutes / 60);
    const minutes = totalMinutes % 60;
    return minutes === 0 ? `Resets in ${hours}h` : `Resets in ${hours}h ${minutes}m`;
  }
  const totalHours = Math.ceil(diffMs / 3_600_000);
  const days = Math.floor(totalHours / 24);
  const hours = totalHours % 24;
  return hours ? `Resets in ${days}d ${hours}h` : `Resets in ${days}d`;
}

/**
 * Only the active account's reading belongs on a thread. With no thread,
 * the status bar summarizes the provider with the tightest window.
 */
export function selectPrimaryLimits(
  entries: readonly ProviderLimits[] | undefined,
  activeAccount?: string | null,
): ProviderLimits | undefined {
  if (!entries?.length) return undefined;
  if (activeAccount) return entries.find((entry) => entry.account === activeAccount);
  let chosen = entries[0];
  let lowest = minRemaining(chosen);
  for (let i = 1; i < entries.length; i++) {
    const candidate = entries[i];
    const min = minRemaining(candidate);
    if (min < lowest) {
      chosen = candidate;
      lowest = min;
    }
  }
  return chosen;
}

/** Returns every window across top-level windows and named pools for tone and reset checks. */
export function allLimitWindows(entry: ProviderLimits): ProviderLimitWindow[] {
  if (!entry.pools?.length) return entry.windows;
  const out = [...entry.windows];
  for (const pool of entry.pools) {
    out.push(...pool.windows);
  }
  return out;
}

/** Returns compact summary windows (top-level windows, or the first named pool when top-level is empty). */
export function primaryLimitWindows(entry: ProviderLimits): ProviderLimitWindow[] {
  if (entry.windows.length > 0) return entry.windows;
  return entry.pools?.[0]?.windows ?? [];
}

/** Whether top-level `windows` is explicitly identified by the service as a
 * backwards-compatible mirror of one of the rendered named `pools`. */
export function topWindowsMirrorNamedPool(entry: ProviderLimits): boolean {
  if (!entry.primaryPoolKey || !entry.pools?.length) return false;
  return entry.pools.some((pool) => pool.poolKey === entry.primaryPoolKey);
}

function minRemaining(entry: ProviderLimits): number {
  return allLimitWindows(entry).reduce(
    (lowest, window) => Math.min(lowest, clampPercent(window.remainingPercent)),
    100,
  );
}

/** Last seen local thread status and retry state so idle metadata edits never trigger refreshes. */
const threadStates = new Map<
  string,
  { status: string; retryAttempt?: number; rateLimited?: boolean }
>();
let resetTimer: ReturnType<typeof setTimeout> | undefined;

function clearResetTimer() {
  if (resetTimer !== undefined) {
    clearTimeout(resetTimer);
    resetTimer = undefined;
  }
}

function sanitizeWindow(raw: unknown): ProviderLimitWindow | null {
  if (!raw || typeof raw !== 'object') return null;
  const candidate = raw as Partial<ProviderLimitWindow>;
  if (typeof candidate.id !== 'string' || !candidate.id.trim()) return null;
  if (
    typeof candidate.label !== 'string' ||
    !candidate.label.trim() ||
    candidate.label.includes('$')
  )
    return null;
  const remaining =
    typeof candidate.remainingPercent === 'number'
      ? clampPercent(candidate.remainingPercent)
      : typeof candidate.usedPercent === 'number'
        ? 100 - clampPercent(candidate.usedPercent)
        : null;
  if (remaining === null) return null;
  const used =
    typeof candidate.usedPercent === 'number'
      ? clampPercent(candidate.usedPercent)
      : 100 - remaining;
  return {
    id: candidate.id.trim(),
    label: candidate.label.trim(),
    usedPercent: used,
    remainingPercent: remaining,
    resetsAt:
      typeof candidate.resetsAt === 'string' && candidate.resetsAt ? candidate.resetsAt : null,
    windowSeconds:
      typeof candidate.windowSeconds === 'number' && Number.isFinite(candidate.windowSeconds)
        ? candidate.windowSeconds
        : null,
  };
}

function sanitizePool(raw: unknown): ProviderLimitPool | null {
  if (!raw || typeof raw !== 'object') return null;
  const candidate = raw as Partial<ProviderLimitPool>;
  if (typeof candidate.poolKey !== 'string' || !candidate.poolKey.trim()) return null;
  if (
    typeof candidate.label !== 'string' ||
    !candidate.label.trim() ||
    candidate.label.includes('$')
  ) {
    return null;
  }
  if (!Array.isArray(candidate.windows)) return null;
  const windows = candidate.windows
    .map(sanitizeWindow)
    .filter((window): window is ProviderLimitWindow => window !== null);
  if (windows.length === 0) return null;
  const models = Array.isArray(candidate.models)
    ? candidate.models
        .filter((item): item is string => typeof item === 'string' && !item.includes('$'))
        .map((item) => item.trim())
        .filter(Boolean)
    : [];
  return {
    poolKey: candidate.poolKey.trim(),
    label: candidate.label.trim(),
    ...(models.length > 0 ? { models } : {}),
    windows,
  };
}

function sanitizeEntry(raw: unknown): ProviderLimits | null {
  if (!raw || typeof raw !== 'object') return null;
  const candidate = raw as Partial<ProviderLimits>;
  if (typeof candidate.account !== 'string' || !candidate.account) return null;
  if (typeof candidate.name !== 'string' || !candidate.name) return null;
  const windows = Array.isArray(candidate.windows)
    ? candidate.windows
        .map(sanitizeWindow)
        .filter((window): window is ProviderLimitWindow => window !== null)
    : [];
  const seenPoolKeys = new Set<string>();
  const pools = Array.isArray(candidate.pools)
    ? candidate.pools.map(sanitizePool).filter((pool): pool is ProviderLimitPool => {
        if (pool === null || seenPoolKeys.has(pool.poolKey)) return false;
        seenPoolKeys.add(pool.poolKey);
        return true;
      })
    : [];
  const reported = candidate.account === 'chatgpt' ? candidate.credits : undefined;
  const credits =
    reported && typeof reported.unlimited === 'boolean' && typeof reported.hasCredits === 'boolean'
      ? {
          unlimited: reported.unlimited,
          hasCredits: reported.hasCredits,
          balance:
            typeof reported.balance === 'string' &&
            reported.balance.length <= 40 &&
            /^\d+(?:\.\d+)?$/.test(reported.balance)
              ? reported.balance
              : undefined,
        }
      : undefined;
  if (windows.length === 0 && pools.length === 0 && !credits) return null;
  const primaryPoolKey =
    typeof candidate.primaryPoolKey === 'string' &&
    pools.some((pool) => pool.poolKey === candidate.primaryPoolKey)
      ? candidate.primaryPoolKey
      : null;
  return {
    account: candidate.account,
    name: candidate.name,
    signIn: typeof candidate.signIn === 'number' ? candidate.signIn : 0,
    windows,
    ...(pools.length > 0 ? { pools } : {}),
    ...(credits ? { credits } : {}),
    ...(primaryPoolKey ? { primaryPoolKey } : {}),
    checkedAt:
      typeof candidate.checkedAt === 'string' && candidate.checkedAt ? candidate.checkedAt : null,
  };
}

function scheduleResetRefresh(entries: readonly ProviderLimits[], watching: boolean) {
  clearResetTimer();
  if (!watching || entries.length === 0) return;
  const now = Date.now();
  let earliest = Number.POSITIVE_INFINITY;
  for (const entry of entries) {
    for (const window of allLimitWindows(entry)) {
      if (!window.resetsAt) continue;
      const at = Date.parse(window.resetsAt);
      if (!Number.isNaN(at) && at > now && at < earliest) earliest = at;
    }
  }
  if (!Number.isFinite(earliest)) return;
  const delay = Math.min(MAX_TIMER_MS, Math.max(RESET_BUFFER_MS, earliest - now + RESET_BUFFER_MS));
  resetTimer = setTimeout(() => {
    resetTimer = undefined;
    if (store.isWatching()) void refreshProviderLimits(true);
  }, delay);
}

function seedThreadStates() {
  threadStates.clear();
  for (const [id, thread] of rowsStore.get().threads) {
    if (isLocalThread(thread)) {
      threadStates.set(id, {
        status: thread.status,
        retryAttempt: thread.retry?.attempt,
        rateLimited: !!thread.retry?.rateLimitedSince,
      });
    }
  }
}

const store = createProviderStore<ProviderLimits>({
  label: 'provider_limits',
  method: 'provider_limits',
  requireWatching: true,
  clearOnStop: true,
  listenResync: true,
  listenChatgpt: true,
  pollMs: POLL_MS,
  visibilityStaleMs: VISIBILITY_STALE_MS,
  turnDebounceMs: TURN_DEBOUNCE_MS,
  parseRead(answer) {
    const read = answer as Partial<ProviderLimitsList> | undefined;
    return {
      accounts: parseAccountsList(read?.accounts),
      entries: Array.isArray(read?.limits)
        ? read.limits.map(sanitizeEntry).filter((item): item is ProviderLimits => item !== null)
        : [],
      transient: parseTransientMap(read?.transient),
    };
  },
  onPublish: scheduleResetRefresh,
  onWatchStart: seedThreadStates,
  onWatchStop() {
    threadStates.clear();
    clearResetTimer();
  },
  onRowsChange(changes: Changes, { invalidateAll, clearConfigured }) {
    if (changes.everything) {
      seedThreadStates();
      clearConfigured();
      invalidateAll();
      return true;
    }
    for (const id of changes.deletedThreads) {
      threadStates.delete(id);
    }
    let refresh = false;
    if (changes.keys?.has('threads')) {
      for (const thread of changes.threads) {
        if (!isLocalThread(thread)) continue;
        const prev = threadStates.get(thread.id);
        const retryAttempt = thread.retry?.attempt;
        const rateLimitedRetry = !!thread.retry?.rateLimitedSince;
        if (
          (thread.status === 'failed' && prev?.status !== 'failed') ||
          (thread.status === 'idle' && prev !== undefined && prev.status !== 'idle') ||
          (retryAttempt !== undefined &&
            retryAttempt !== prev?.retryAttempt &&
            !rateLimitedRetry) ||
          (prev?.rateLimited && !rateLimitedRetry && thread.status === 'running')
        ) {
          refresh = true;
        }
        threadStates.set(thread.id, {
          status: thread.status,
          retryAttempt,
          rateLimited: rateLimitedRetry,
        });
      }
    }
    if (!refresh && changes.keys?.has('events')) {
      const threads = rowsStore.get().threads;
      refresh = changes.events.some(
        ({ threadId, body }) =>
          isLocalThread(threads.get(threadId)) && body.kind === 'usage' && body.estimated === false,
      );
    }
    return refresh;
  },
  onReset() {
    threadStates.clear();
    clearResetTimer();
  },
});

/**
 * Fetches current usage limits from the host, deduplicated in flight.
 * Silent on older daemons (`Unknown backend operation`) and transient failures.
 */
export function refreshProviderLimits(force = false): Promise<void> {
  return store.refresh(force);
}

/** Subscribes to all providers' usage limits, starting background refresh while mounted. */
export function useProviderLimits(watch = true): ProviderLimits[] | undefined {
  const value = useSyncExternalStore(store.subscribe, store.snapshot, store.snapshot);
  const chatgpt = useContext(DaemonCapabilities).includes('chatgpt_usage');
  // Old hosts reject unknown parameters and old clients cannot invalidate ChatGPT snapshots.
  useEffect(() => {
    if (!watch) return;
    return store.watch(chatgpt ? (force) => ({ chatgpt: force ? 'refresh' : 'read' }) : undefined);
  }, [chatgpt, watch]);
  return value;
}

/** Clears module state between unit tests. */
export function resetProviderLimitsForTest() {
  store.resetForTest();
}
