import { useEffect, useSyncExternalStore } from 'react';
import { listen } from '@tauri-apps/api/event';
import { backend } from './api';
import { selfHostId } from './hosts';
import { rowsStore, type Changes } from './rows';
import type {
  ProviderLimitPool,
  ProviderLimitWindow,
  ProviderLimits,
  ProviderLimitsList,
  Thread,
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

/** Compact label for status-bar pills and collapsed Settings summaries. */
export function shortWindowLabel(window: Pick<ProviderLimitWindow, 'id' | 'label'>): string {
  switch (window.id) {
    case 'five_hour':
      return '5h';
    case 'seven_day':
      return '7d';
    case 'monthly':
      return 'Mo';
    default: {
      const label = window.label.trim();
      return label.length <= 6 ? label : label.slice(0, 6);
    }
  }
}

/** Heading shown above a window's progress bar in cards and popovers. */
export function windowHeading(window: Pick<ProviderLimitWindow, 'id' | 'label'>): string {
  const label = window.label.trim();
  if (!label) {
    if (window.id === 'five_hour') return '5-hour limit';
    if (window.id === 'seven_day') return 'Weekly limit';
    if (window.id === 'monthly') return 'Monthly limit';
    return 'Usage limit';
  }
  return /limit$/i.test(label) ? label : `${label} limit`;
}

/**
 * Formats an RFC 3339 reset timestamp into a concise, human-friendly caption:
 * - under 24 hours: "Resets in 3h 12m" / "Resets in 42m" / "Resets in <1m"
 * - 1 to 7 days: "Resets Thu 14:00" (local timezone)
 * - 7+ days: "Resets Jan 1" (local timezone)
 */
export function formatLimitReset(
  resetsAt: string | null | undefined,
  nowMs: number = Date.now(),
  locale?: string,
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
  const date = new Date(targetMs);
  if (diffMs < 7 * 24 * 3_600_000) {
    const formatted = new Intl.DateTimeFormat(locale, {
      weekday: 'short',
      hour: '2-digit',
      minute: '2-digit',
      hourCycle: 'h23',
    }).format(date);
    return `Resets ${formatted.replace(',', '')}`;
  }
  const formatted = new Intl.DateTimeFormat(locale, {
    month: 'short',
    day: 'numeric',
  }).format(date);
  return `Resets ${formatted}`;
}

/**
 * Picks which provider's limits to highlight in the status bar: the active
 * thread's signed-in provider account when it reports limits, otherwise the
 * provider whose tightest window has the lowest remaining percentage.
 */
export function selectPrimaryLimits(
  entries: readonly ProviderLimits[] | undefined,
  activeAccount?: string | null,
): ProviderLimits | undefined {
  if (!entries?.length) return undefined;
  if (activeAccount) {
    const exact = entries.find((entry) => entry.account === activeAccount);
    if (exact) return exact;
  }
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

/**
 * Signed-in providers' usage limits (`provider_limits`,
 * crates/core/src/provider_limits.rs), kept across views: undefined until the
 * host answers once, then the latest non-empty limit snapshots per account.
 */
let current: ProviderLimits[] | undefined;
const listeners = new Set<() => void>();
const byAccount = new Map<string, ProviderLimits>();
/** Last ready `signIn` epoch seen per account (even when unmetered or transiently failing). */
const seenSignIn = new Map<string, number>();
/** Last seen local thread status and retry state so idle metadata edits never trigger refreshes. */
const threadStates = new Map<
  string,
  { status: string; retryAttempt?: number; rateLimited?: boolean }
>();
let loading: Promise<void> | undefined;
let pendingAgain = false;
let generation = 0;
let lastRefreshedAt = 0;
let turnTimer: ReturnType<typeof setTimeout> | undefined;
let resetTimer: ReturnType<typeof setTimeout> | undefined;

function publish() {
  current = [...byAccount.values()].filter(
    (entry) => entry.windows.length > 0 || (entry.pools?.length ?? 0) > 0,
  );
  scheduleResetRefresh(current);
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

const snapshot = () => current;

function sanitizeWindow(raw: unknown): ProviderLimitWindow | null {
  if (!raw || typeof raw !== 'object') return null;
  const candidate = raw as Partial<ProviderLimitWindow>;
  if (typeof candidate.id !== 'string' || !candidate.id.trim()) return null;
  if (typeof candidate.label !== 'string' || !candidate.label.trim() || candidate.label.includes('$'))
    return null;
  const remaining =
    typeof candidate.remainingPercent === 'number'
      ? clampPercent(candidate.remainingPercent)
      : typeof candidate.usedPercent === 'number'
        ? 100 - clampPercent(candidate.usedPercent)
        : null;
  if (remaining === null) return null;
  const used =
    typeof candidate.usedPercent === 'number' ? clampPercent(candidate.usedPercent) : 100 - remaining;
  return {
    id: candidate.id.trim(),
    label: candidate.label.trim(),
    usedPercent: used,
    remainingPercent: remaining,
    resetsAt: typeof candidate.resetsAt === 'string' && candidate.resetsAt ? candidate.resetsAt : null,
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
    ? candidate.pools
        .map(sanitizePool)
        .filter((pool): pool is ProviderLimitPool => {
          if (pool === null || seenPoolKeys.has(pool.poolKey)) return false;
          seenPoolKeys.add(pool.poolKey);
          return true;
        })
    : [];
  if (windows.length === 0 && pools.length === 0) return null;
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
    ...(primaryPoolKey ? { primaryPoolKey } : {}),
    checkedAt:
      typeof candidate.checkedAt === 'string' && candidate.checkedAt ? candidate.checkedAt : null,
  };
}

function asRead(answer: unknown): ProviderLimitsList {
  const read = answer as Partial<ProviderLimitsList> | undefined;
  const accounts = Array.isArray(read?.accounts)
    ? read.accounts.filter((item): item is string => typeof item === 'string')
    : [];
  const limits = Array.isArray(read?.limits)
    ? read.limits
        .map(sanitizeEntry)
        .filter((item): item is ProviderLimits => item !== null)
    : [];
  const transient: Record<string, number> = {};
  if (read?.transient && typeof read.transient === 'object' && !Array.isArray(read.transient)) {
    for (const [account, signIn] of Object.entries(read.transient)) {
      if (typeof signIn === 'number' && Number.isFinite(signIn)) {
        transient[account] = signIn;
      }
    }
  }
  return { accounts, limits, transient };
}

function acceptRead(read: ProviderLimitsList) {
  const configured = new Set(read.accounts);
  const seen = new Set<string>();
  const transient = read.transient ?? {};
  for (const incoming of read.limits) {
    if (!configured.has(incoming.account)) continue;
    if (incoming.signIn > 0) {
      seenSignIn.set(incoming.account, incoming.signIn);
    }
    byAccount.set(incoming.account, incoming);
    seen.add(incoming.account);
  }
  for (const [account, signIn] of Object.entries(transient)) {
    if (configured.has(account) && signIn > 0) {
      seenSignIn.set(account, signIn);
    }
  }
  for (const [account, held] of [...byAccount.entries()]) {
    if (!configured.has(account)) {
      byAccount.delete(account);
      continue;
    }
    if (seen.has(account)) continue;
    // Preserve the last reading across a transient network blip only while the
    // exact same sign-in epoch remains active; clear immediately on sign-out,
    // sign-in change, unmetered/paused empty responses, or 404.
    if (transient[account] === held.signIn) continue;
    byAccount.delete(account);
  }
  lastRefreshedAt = Date.now();
  publish();
}

function scheduleResetRefresh(entries: readonly ProviderLimits[]) {
  if (resetTimer !== undefined) {
    clearTimeout(resetTimer);
    resetTimer = undefined;
  }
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
    if (watching) void refreshProviderLimits();
  }, delay);
}

/**
 * Immediately clears cached limits for an account whose sign-in changed and
 * advances `generation` so any in-flight read started before the change cannot
 * restore the previous user's percentages.
 */
function invalidateSignIn(account?: string) {
  generation++;
  if (account) {
    if (byAccount.delete(account)) publish();
  } else if (byAccount.size > 0) {
    byAccount.clear();
    publish();
  }
}

type SignInEvent = {
  account?: unknown;
  signIn?: unknown;
  ready?: unknown;
} | null;

/**
 * Handles `river-pilot-sign-in` notifications without disrupting ordinary
 * same-epoch OAuth token renewals (`ready === true` and matching `signIn`):
 * - Same-epoch ready renewals are a no-op so cached meters and any open
 *   popover stay intact, and repeated `401` rejections from a misconfigured
 *   server cannot spin renewal-triggered refresh loops without backoff.
 * - New sign-ins (`signIn` changed), sign-out/reauth (`ready === false`), and
 *   older daemons omitting `signIn`/`ready` immediately invalidate and refresh.
 */
function handleSignInEvent(payload: SignInEvent) {
  const account = typeof payload?.account === 'string' ? payload.account : undefined;
  const signIn = typeof payload?.signIn === 'number' ? payload.signIn : undefined;
  const ready = typeof payload?.ready === 'boolean' ? payload.ready : undefined;
  if (account && ready === true && signIn !== undefined) {
    const held = byAccount.get(account);
    if (seenSignIn.get(account) === signIn || (held && held.signIn === signIn)) {
      seenSignIn.set(account, signIn);
      return;
    }
    seenSignIn.set(account, signIn);
    invalidateSignIn(account);
    void refreshProviderLimits();
    return;
  }
  if (account) {
    seenSignIn.delete(account);
  } else {
    seenSignIn.clear();
  }
  invalidateSignIn(account);
  void refreshProviderLimits();
}

/**
 * Fetches current usage limits from the host, deduplicated in flight.
 * Silent on older daemons (`Unknown backend operation`) and transient failures.
 */
export function refreshProviderLimits(): Promise<void> {
  if (loading) {
    pendingAgain = true;
    return loading;
  }
  loading = (async () => {
    try {
      do {
        pendingAgain = false;
        const readGen = generation;
        try {
          const answer = await backend<unknown>('provider_limits', {});
          if (readGen === generation) {
            acceptRead(asRead(answer));
          } else {
            pendingAgain = true;
          }
        } catch (error) {
          if (readGen !== generation) {
            pendingAgain = true;
            continue;
          }
          if (/Unknown backend operation/.test(String(error))) {
            // An older or rolled-back daemon does not support `provider_limits`:
            // treat as authoritative absence and clear any previously cached meters.
            byAccount.clear();
            publish();
          } else {
            console.debug('provider_limits refresh skipped:', error);
            if (!current) publish();
          }
        }
      } while (pendingAgain);
    } finally {
      loading = undefined;
    }
  })();
  return loading;
}

function scheduleTurnRefresh() {
  if (turnTimer !== undefined) clearTimeout(turnTimer);
  turnTimer = setTimeout(() => {
    turnTimer = undefined;
    if (watching) void refreshProviderLimits();
  }, TURN_DEBOUNCE_MS);
}

function isLocalThread(thread: Pick<Thread, 'host'> | undefined): boolean {
  const self = selfHostId();
  return !thread?.host || !self || thread.host === self;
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

function shouldRefreshFromRows(changes: Changes): boolean {
  if (changes.everything) {
    seedThreadStates();
    // A daemon reconnect/restart may restore a lower persisted sign-in epoch
    // than an in-memory retire/revive increment; drop cached meters and
    // advance `generation` so pre-restart in-flight reads cannot stick.
    seenSignIn.clear();
    invalidateSignIn();
    return true;
  }
  for (const id of changes.deletedThreads) {
    threadStates.delete(id);
  }
  let refresh = false;
  // Real local daemon batches from `river-pilot-rows` always populate `changes.keys`,
  // whereas remote peer events arriving via `rowsStore.peer(...)` leave `changes.keys`
  // undefined and `changes.threads` empty.
  if (changes.keys?.has('threads')) {
    for (const thread of changes.threads) {
      if (!isLocalThread(thread)) continue;
      const prev = threadStates.get(thread.id);
      const retryAttempt = thread.retry?.attempt;
      const rateLimitedRetry = !!thread.retry?.rateLimitedSince;
      if (
        (thread.status === 'failed' && prev?.status !== 'failed') ||
        (thread.status === 'idle' && prev !== undefined && prev.status !== 'idle') ||
        (retryAttempt !== undefined && retryAttempt !== prev?.retryAttempt && !rateLimitedRetry) ||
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
        isLocalThread(threads.get(threadId)) &&
        body.kind === 'usage' &&
        body.estimated === false,
    );
  }
  return refresh;
}

let watching:
  | {
      users: number;
      stops: Promise<() => void>[];
      stopRows: () => void;
      poll: ReturnType<typeof setInterval>;
      onVisibility?: () => void;
    }
  | undefined;

function watchLimits() {
  if (!watching) {
    seedThreadStates();
    const onSignIn = listen<SignInEvent>('river-pilot-sign-in', ({ payload }) => {
      handleSignInEvent(payload);
    });
    const onConfig = listen('river-pilot-config', () => void refreshProviderLimits());
    // Local runtime usage and status transitions arrive through `river-pilot-rows`
    // (`rowsStore`), since `link/tail.rs` suppresses local `river-pilot-event` frames.
    const stopRows = rowsStore.onChanges((changes) => {
      if (shouldRefreshFromRows(changes)) scheduleTurnRefresh();
    });
    onSignIn.catch((error: unknown) => console.debug('provider_limits sign-in listen failed:', error));
    onConfig.catch((error: unknown) => console.debug('provider_limits config listen failed:', error));
    const poll = setInterval(() => {
      if (typeof document === 'undefined' || document.visibilityState !== 'hidden') {
        void refreshProviderLimits();
      }
    }, POLL_MS);
    const onVisibility =
      typeof document !== 'undefined'
        ? () => {
            if (
              document.visibilityState === 'visible' &&
              Date.now() - lastRefreshedAt >= VISIBILITY_STALE_MS
            ) {
              void refreshProviderLimits();
            }
          }
        : undefined;
    if (onVisibility) {
      document.addEventListener('visibilitychange', onVisibility);
    }
    watching = { users: 0, stops: [onSignIn, onConfig], stopRows, poll, onVisibility };
    void refreshProviderLimits();
  }
  const active = watching;
  active.users++;
  return () => {
    if (--active.users > 0) return;
    if (watching === active) {
      watching = undefined;
      active.stopRows();
      threadStates.clear();
      clearInterval(active.poll);
      if (active.onVisibility && typeof document !== 'undefined') {
        document.removeEventListener('visibilitychange', active.onVisibility);
      }
      if (turnTimer !== undefined) {
        clearTimeout(turnTimer);
        turnTimer = undefined;
      }
      if (resetTimer !== undefined) {
        clearTimeout(resetTimer);
        resetTimer = undefined;
      }
    }
    for (const stop of active.stops) void stop.then((unlisten) => unlisten()).catch(() => {});
  };
}

/** Subscribes to all providers' usage limits, starting background refresh while mounted. */
export function useProviderLimits(): ProviderLimits[] | undefined {
  const value = useSyncExternalStore(subscribe, snapshot, snapshot);
  useEffect(watchLimits, []);
  return value;
}

/** Usage limits for one configured sign-in account, when available. */
export function useAccountLimits(account: string | undefined): ProviderLimits | undefined {
  const all = useProviderLimits();
  if (!account || !all) return undefined;
  return all.find((entry) => entry.account === account);
}

/** Clears module state between unit tests. */
export function resetProviderLimitsForTest() {
  current = undefined;
  byAccount.clear();
  seenSignIn.clear();
  threadStates.clear();
  loading = undefined;
  pendingAgain = false;
  generation = 0;
  lastRefreshedAt = 0;
  if (turnTimer !== undefined) {
    clearTimeout(turnTimer);
    turnTimer = undefined;
  }
  if (resetTimer !== undefined) {
    clearTimeout(resetTimer);
    resetTimer = undefined;
  }
  if (watching) {
    watching.stopRows();
    clearInterval(watching.poll);
    if (watching.onVisibility && typeof document !== 'undefined') {
      document.removeEventListener('visibilitychange', watching.onVisibility);
    }
    for (const stop of watching.stops) void stop.then((unlisten) => unlisten()).catch(() => {});
    watching = undefined;
  }
}
