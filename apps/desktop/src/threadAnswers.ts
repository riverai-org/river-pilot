import { useEffect, useSyncExternalStore } from 'react';
import { workflow } from './api';
import { hostsSnapshot, subscribeHosts } from './hosts';
import { formatShortAge } from './mentionedPrs';
import { report } from './report';
import { type Changes, watchRows } from './rows';
import { storedPreference } from './storedPreference';

export type ThreadAnswerKind = 'answer' | 'user-question' | 'agent-question';
export type ThreadAnswerSource = 'reply' | 'notify_user' | 'decision' | 'in_progress';
export type ThreadAnswersFilter = 'all' | 'unacked' | 'questions';

export interface ThreadAnswerEntry {
  id: string;
  seq: number;
  kind: ThreadAnswerKind;
  source: ThreadAnswerSource;
  at?: string;
  questionItemId?: string;
  question?: string;
  answer?: string;
  truncated?: boolean;
  ackable: boolean;
  acked: boolean;
  pending?: boolean;
  rawUnacked?: boolean | null;
}

export interface ThreadAnswersReply {
  entries: ThreadAnswerEntry[];
  totalAnswers: number;
  unackedCount: number;
  totalQuestions: number;
  hasMore: boolean;
  nextBeforeSeq?: number;
  /** True when counts only cover a bounded legacy window instead of the full thread. */
  countsPartial?: boolean;
}

export interface ThreadAnswersState {
  data?: ThreadAnswersReply;
  loading: boolean;
  loadingMore: boolean;
  failed: boolean;
  version: number;
}

interface AnswerAckBatchReply {
  updated?: Array<{ id: string; acked: boolean; rawUnacked?: boolean }>;
  unsupported?: string[];
  unsupportedAll?: boolean;
  failed?: Array<{ id: string; error?: string }>;
  totalAnswers?: number;
  unackedCount?: number;
}

export interface SetAnswerAcksResult {
  updatedIds: string[];
  incomplete?: boolean;
  nextBeforeSeq?: number;
}

interface PendingOverride {
  acked: boolean;
  seq: number;
}

interface FallbackEntry {
  acked: boolean;
  baseRawUnacked: boolean | null;
}

interface FallbackResumeEntry {
  beforeSeq: number;
  startedBeforeSeq?: number;
}

const DEFAULT_LIMIT = 50;
const MAX_LIMIT = 200;
const MAX_REFRESH_PAGES = 20;
const KEPT_THREADS = 20;
const FALLBACK_PREFIX = 'river-pilot-answer-ack:';
const FALLBACK_RESUME_PREFIX = 'river-pilot-answer-ack-resume:';
const UNKNOWN_OPERATION_PATTERN =
  /\bUnknown [A-Za-z0-9 _-]+ operation:\s*([a-z0-9_]+)(?![a-z0-9_])/;

const EMPTY_STATE: ThreadAnswersState = {
  loading: false,
  loadingMore: false,
  failed: false,
  version: 0,
};

/** Persisted preference: whether clicking an answer to scroll chat also acknowledges it. */
export const autoAckAnswersOnJump = storedPreference<'on' | 'off'>(
  'river-pilot-answers-auto-ack',
  (saved) => (saved === 'on' ? 'on' : 'off'),
);

interface PendingReadQueue {
  refresh?: { limit: number };
  append?: { limit: number; beforeSeq: number };
}

const states = new Map<string, ThreadAnswersState>();
const inFlightReads = new Set<string>();
const pendingReads = new Map<string, PendingReadQueue>();
/** Optimistic ack overrides keyed by `threadId \0 itemId`. */
const pendingAcks = new Map<string, PendingOverride>();
/** Optimistic Ack-all suppression marker per thread while an `ackAll` IPC is in flight. */
const pendingAckAll = new Map<string, number>();
/** Serialized per-thread write queue so rapid toggles never invert order. */
const writeQueues = new Map<string, Promise<void>>();
const listeners = new Set<() => void>();
let nextToken = 0;
let stateVersion = 0;

let cachedFallback: { key: string; entries: Record<string, FallbackEntry> } | undefined;
let cachedFallbackResume: { key: string; entries: Record<string, FallbackResumeEntry> } | undefined;
let flushGeneration = 0;
let flushScheduled = false;
let hostListenerWired = false;

function publish() {
  stateVersion++;
  listeners.forEach((listener) => listener());
}

function itemKey(threadId: string, itemId: string): string {
  return `${threadId}\0${itemId}`;
}

function resolvedHostId(hostId?: string): string {
  return hostId || hostsSnapshot().self.id;
}

function fallbackStorageKey(hostId?: string): string {
  return `${FALLBACK_PREFIX}${resolvedHostId(hostId)}`;
}

function fallbackResumeStorageKey(hostId?: string): string {
  return `${FALLBACK_RESUME_PREFIX}${resolvedHostId(hostId)}`;
}

function readFallbackResumeStorage(key: string): Record<string, FallbackResumeEntry> {
  if (typeof localStorage === 'undefined') return {};
  try {
    const raw = localStorage.getItem(key);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as unknown;
    return parsed && typeof parsed === 'object'
      ? (parsed as Record<string, FallbackResumeEntry>)
      : {};
  } catch {
    return {};
  }
}

function fallbackResumeEntries(hostId?: string): Record<string, FallbackResumeEntry> {
  const key = fallbackResumeStorageKey(hostId);
  if (cachedFallbackResume?.key === key) return cachedFallbackResume.entries;
  const entries = readFallbackResumeStorage(key);
  cachedFallbackResume = { key, entries };
  return entries;
}

function saveFallbackResumeMap(
  hostId: string | undefined,
  entries: Record<string, FallbackResumeEntry>,
) {
  const key = fallbackResumeStorageKey(hostId);
  cachedFallbackResume = { key, entries };
  if (typeof localStorage === 'undefined') return;
  try {
    if (Object.keys(entries).length > 0) localStorage.setItem(key, JSON.stringify(entries));
    else localStorage.removeItem(key);
  } catch {
    // Ignore storage quota errors so triage never blocks.
  }
}

function fallbackResumeEntry(threadId: string, hostId?: string): FallbackResumeEntry | undefined {
  if (!threadId) return undefined;
  return fallbackResumeEntries(hostId)[threadId];
}

function saveFallbackResume(
  threadId: string,
  hostId: string | undefined,
  entry: FallbackResumeEntry,
) {
  const next = { ...fallbackResumeEntries(hostId), [threadId]: entry };
  saveFallbackResumeMap(hostId, next);
}

/** Returns the persisted continuation cursor when a legacy Ack all failed mid-pagination. */
export function pendingAckAllResumeCursor(threadId: string, hostId?: string): number | undefined {
  return fallbackResumeEntry(threadId, hostId)?.beforeSeq;
}

/** Clears any persisted incomplete legacy Ack all continuation cursor for `threadId`. */
export function clearAckAllResume(threadId: string, hostId?: string) {
  if (!threadId) return;
  const current = fallbackResumeEntries(hostId);
  if (!(threadId in current)) return;
  const next = { ...current };
  delete next[threadId];
  saveFallbackResumeMap(hostId, next);
  publish();
}

function readFallbackStorage(key: string): Record<string, FallbackEntry> {
  if (typeof localStorage === 'undefined') return {};
  try {
    const raw = localStorage.getItem(key);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as unknown;
    return parsed && typeof parsed === 'object' ? (parsed as Record<string, FallbackEntry>) : {};
  } catch {
    return {};
  }
}

function fallbackEntries(hostId?: string): Record<string, FallbackEntry> {
  const key = fallbackStorageKey(hostId);
  if (cachedFallback?.key === key) return cachedFallback.entries;
  const entries = readFallbackStorage(key);
  cachedFallback = { key, entries };
  return entries;
}

function persistFallbackStorage(key: string, entries: Record<string, FallbackEntry>) {
  if (typeof localStorage === 'undefined') return;
  try {
    if (Object.keys(entries).length > 0) localStorage.setItem(key, JSON.stringify(entries));
    else localStorage.removeItem(key);
  } catch {
    // Ignore storage quota errors so triage never blocks.
  }
}

function saveFallback(hostId: string | undefined, entries: Record<string, FallbackEntry>) {
  const key = fallbackStorageKey(hostId);
  cachedFallback = { key, entries };
  flushGeneration++;
  flushScheduled = false;
  persistFallbackStorage(key, entries);
}

function scheduleFallbackFlush(key: string) {
  if (flushScheduled) return;
  flushScheduled = true;
  const generation = flushGeneration;
  queueMicrotask(() => {
    if (!flushScheduled || flushGeneration !== generation) return;
    flushScheduled = false;
    if (cachedFallback?.key === key) {
      persistFallbackStorage(key, cachedFallback.entries);
    }
  });
}

function retireFallback(hostId: string | undefined, keyId: string) {
  const current = fallbackEntries(hostId);
  if (!(keyId in current)) return;
  const next = { ...current };
  delete next[keyId];
  const storageKey = fallbackStorageKey(hostId);
  cachedFallback = { key: storageKey, entries: next };
  scheduleFallbackFlush(storageKey);
}

function ensureHostListener() {
  if (hostListenerWired) return;
  hostListenerWired = true;
  subscribeHosts(() => {
    cachedFallback = undefined;
    cachedFallbackResume = undefined;
    flushGeneration++;
    flushScheduled = false;
    publish();
  });
}

function isUnknownOperation(message: string, operation: string): boolean {
  const match = UNKNOWN_OPERATION_PATTERN.exec(message);
  return match?.[1] === operation;
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function setThreadState(threadId: string, next: Omit<ThreadAnswersState, 'version'>) {
  stateVersion++;
  states.delete(threadId);
  states.set(threadId, { ...next, version: stateVersion });
  for (const oldest of [...states.keys()].slice(0, Math.max(0, states.size - KEPT_THREADS))) {
    states.delete(oldest);
  }
  listeners.forEach((listener) => listener());
}

function currentOf(threadId: string): ThreadAnswersState {
  return states.get(threadId) ?? EMPTY_STATE;
}

function persistedAnswerAcked(
  threadId: string,
  hostId: string | undefined,
  entry: Pick<ThreadAnswerEntry, 'id' | 'ackable' | 'acked' | 'rawUnacked'>,
): boolean {
  if (!entry.ackable) return entry.acked;
  const fallback = fallbackEntries(hostId)[itemKey(threadId, entry.id)];
  if (fallback && (entry.rawUnacked ?? null) === fallback.baseRawUnacked) {
    return fallback.acked;
  }
  return entry.acked;
}

/**
 * Resolves an answer entry's effective acknowledged state:
 * 1. In-flight optimistic toggle (`pendingAcks`) wins immediately (< 16 ms).
 * 2. Active optimistic `ackAll` wins immediately.
 * 3. Per-host `localStorage` fallback applies only while the peer's persisted
 *    `rawUnacked` matches the saved baseline; once the peer upgrades and mutates
 *    `unacked`, the fallback retires automatically.
 * 4. Authoritative daemon `entry.acked`.
 */
export function effectiveAnswerAcked(
  threadId: string,
  hostId: string | undefined,
  entry: Pick<ThreadAnswerEntry, 'id' | 'ackable' | 'acked' | 'rawUnacked'>,
): boolean {
  if (!entry.ackable) return entry.acked;
  const key = itemKey(threadId, entry.id);
  const optimistic = pendingAcks.get(key);
  if (optimistic) return optimistic.acked;
  if (pendingAckAll.has(threadId)) return true;

  const fallback = fallbackEntries(hostId)[key];
  if (fallback) {
    const raw = entry.rawUnacked ?? null;
    if (raw !== fallback.baseRawUnacked) {
      retireFallback(hostId, key);
    } else {
      return fallback.acked;
    }
  }
  return entry.acked;
}

/**
 * Computes the thread's live unacknowledged answer count combining the daemon's
 * thread-wide `unackedCount` with any optimistic or legacy-fallback overrides.
 */
export function effectiveUnackedCount(
  threadId: string,
  hostId: string | undefined,
  data: ThreadAnswersReply | undefined,
): number {
  if (!data) return 0;
  const prefix = `${threadId}\0`;
  if (pendingAckAll.has(threadId)) {
    let reUnacked = 0;
    for (const [key, optimistic] of pendingAcks) {
      if (key.startsWith(prefix) && !optimistic.acked) reUnacked++;
    }
    return reUnacked;
  }
  let delta = 0;
  let loadedEffectiveUnacked = 0;
  let offPageKnownUnacked = 0;
  const loadedIds = new Set<string>();
  for (const entry of data.entries) {
    loadedIds.add(entry.id);
    if (!entry.ackable) continue;
    const effective = effectiveAnswerAcked(threadId, hostId, entry);
    if (!effective) loadedEffectiveUnacked++;
    if (effective !== entry.acked) {
      delta += effective ? -1 : 1;
    }
  }
  // Account for persisted off-page legacy localStorage overrides (e.g. an older
  // answer un-acked on a pre-capability peer before reloading page 1).
  // Under `countsPartial`, `data.unackedCount` covers only the bounded scan window,
  // so never subtract an off-page `acked: true` override whose item may sit outside
  // the scanned window and would otherwise suppress a loaded unread answer.
  const offPageFallbacks = fallbackEntries(hostId);
  for (const [key, fallback] of Object.entries(offPageFallbacks)) {
    if (!key.startsWith(prefix)) continue;
    const id = key.slice(prefix.length);
    if (loadedIds.has(id) || pendingAcks.has(key)) continue;
    const baseAcked = fallback.baseRawUnacked !== true;
    if (!fallback.acked) {
      // Every persisted off-page unread override is a known unread answer — even
      // when `fallback.acked === baseAcked` (e.g. Ack -> Undo -> reload on a rolled-back
      // legacy owner retaining `unacked: true` outside a partial scan). Only add to
      // `delta` when it differs from the server baseline so authoritative totals are
      // never double-counted.
      offPageKnownUnacked++;
      if (fallback.acked !== baseAcked) {
        delta += 1;
      }
    } else if (fallback.acked !== baseAcked && !data.countsPartial) {
      delta -= 1;
    }
  }
  // Account for in-flight optimistic updates targeting off-page answers (e.g. Undo of Ack all).
  for (const [key, optimistic] of pendingAcks) {
    if (!key.startsWith(prefix)) continue;
    const id = key.slice(prefix.length);
    if (loadedIds.has(id)) continue;
    if (!optimistic.acked) {
      offPageKnownUnacked++;
      if (offPageFallbacks[key]?.baseRawUnacked !== true) {
        delta += 1;
      }
    } else if (!data.countsPartial) {
      delta -= 1;
    }
  }
  const minKnownUnacked = loadedEffectiveUnacked + offPageKnownUnacked;
  // When `countsPartial` is true, partial counts are scoped to loaded entries
  // (never hidden scanned-but-unreturned IDs), so the exact known unread count
  // is every loaded unread entry plus every known off-page unread override.
  if (data.countsPartial) {
    return minKnownUnacked;
  }
  const raw = Math.max(minKnownUnacked, data.unackedCount + delta);
  const upper = Math.max(data.totalAnswers, data.unackedCount, loadedIds.size);
  return Math.min(upper, raw);
}

function isAnswerRelevantItemLike(raw: unknown): boolean {
  if (!raw || typeof raw !== 'object') return false;
  const item = raw as { kind?: unknown; state?: unknown; display?: unknown; to?: unknown };
  if (item.display === 'background') return false;
  if (item.kind === 'question' || item.kind === 'user') return true;
  if (item.kind === 'assistant') {
    return item.state === 'complete' && (item.to === undefined || item.to === null);
  }
  return false;
}

/**
 * Returns true when `changes` includes a conversational item mutation or
 * read-through peer event for `threadId` while ignoring tool/reasoning noise,
 * streaming deltas, and unrelated threads.
 */
export function hasConversationalItemChange(changes: Changes, threadId: string): boolean {
  if (changes.everything || changes.reloaded?.includes(threadId)) return true;
  if (changes.removed?.get('items')?.has(threadId)) return true;
  const threadItems = changes.items.filter((item) => item.threadId === threadId);
  if (threadItems.length > 0 && threadItems.some((item) => isAnswerRelevantItemLike(item))) {
    return true;
  }
  for (const { threadId: evThread, body } of changes.events) {
    if (evThread !== threadId || !body || typeof body !== 'object') continue;
    const kind = body.kind;
    if (
      kind === 'reply' ||
      kind === 'notification' ||
      kind === 'question' ||
      kind === 'questionResolved' ||
      kind === 'transcriptStale' ||
      kind === 'changed'
    ) {
      return true;
    }
    if (kind === 'item' && isAnswerRelevantItemLike(body.item)) {
      return true;
    }
  }
  // Read-through peer `river-pilot-changed` (e.g. remote `set_answer_acks`) touches
  // `PEER_RECORDS` (`requests`) with empty `items` and `events`.
  if (
    changes.items.length === 0 &&
    changes.events.length === 0 &&
    changes.touched.get('requests')?.has(threadId)
  ) {
    return true;
  }
  return Boolean(changes.items.length === 0 && changes.touched.get('items')?.has(threadId));
}

function mergePage(
  prev: ThreadAnswersReply | undefined,
  incoming: ThreadAnswersReply,
  append: boolean,
): ThreadAnswersReply {
  if (!append || !prev) return incoming;
  const seen = new Set(prev.entries.map((entry) => entry.id));
  const extra = incoming.entries.filter((entry) => !seen.has(entry.id));
  const mergedEntries = [...prev.entries, ...extra];
  const fallbackQuestions =
    prev.totalQuestions + extra.filter((e) => e.kind !== 'answer' || Boolean(e.question)).length;

  // When paginating a legacy peer with partial window counts, accumulate across
  // all loaded entries monotonically instead of letting page 2 overwrite page 1
  // with a smaller slice count. Once `!incoming.hasMore`, every entry is loaded
  // so counts become complete (`countsPartial: false`).
  if (prev.countsPartial || incoming.countsPartial) {
    let loadedAnswers = 0;
    let loadedUnacked = 0;
    for (const entry of mergedEntries) {
      if (entry.kind === 'answer') {
        loadedAnswers++;
        if (entry.ackable && !entry.acked) loadedUnacked++;
      }
    }
    const stillPartial = Boolean(incoming.hasMore);
    return {
      entries: mergedEntries,
      totalAnswers: loadedAnswers,
      unackedCount: loadedUnacked,
      totalQuestions: mergedEntries.filter((e) => e.kind !== 'answer' || Boolean(e.question))
        .length,
      hasMore: incoming.hasMore,
      nextBeforeSeq: incoming.nextBeforeSeq,
      ...(stillPartial ? { countsPartial: true } : {}),
    };
  }

  return {
    entries: mergedEntries,
    totalAnswers: incoming.totalAnswers,
    unackedCount: incoming.unackedCount,
    totalQuestions: Math.max(incoming.totalQuestions, fallbackQuestions),
    hasMore: incoming.hasMore,
    nextBeforeSeq: incoming.nextBeforeSeq,
  };
}

interface ExtentResult {
  reply: ThreadAnswersReply;
  reachedBoundary: boolean;
}

async function fetchExtent(
  threadId: string,
  desiredExtent: number,
  oldestLoadedSeq?: number,
  startBeforeSeq?: number,
): Promise<ExtentResult> {
  const firstLimit = Math.min(MAX_LIMIT, Math.max(1, desiredExtent));
  let acc = await workflow<ThreadAnswersReply>(threadId, 'thread_answers', {
    limit: firstLimit,
    ...(startBeforeSeq !== undefined ? { beforeSeq: startBeforeSeq } : {}),
  });
  let pages = 1;
  const boundaryReached = (reply: ThreadAnswersReply) => {
    const oldestFetched =
      reply.entries.length > 0 ? reply.entries[reply.entries.length - 1].seq : undefined;
    const coversCount = startBeforeSeq !== undefined || reply.entries.length >= desiredExtent;
    const coversBoundary =
      oldestLoadedSeq === undefined ||
      (oldestFetched !== undefined && oldestFetched <= oldestLoadedSeq);
    return !reply.hasMore || reply.nextBeforeSeq === undefined || (coversCount && coversBoundary);
  };

  while (pages < MAX_REFRESH_PAGES && !boundaryReached(acc)) {
    const remainingByCount = Math.max(0, desiredExtent - acc.entries.length);
    const pageLimit = Math.min(MAX_LIMIT, Math.max(DEFAULT_LIMIT, remainingByCount));
    const nextPage = await workflow<ThreadAnswersReply>(threadId, 'thread_answers', {
      limit: pageLimit,
      beforeSeq: acc.nextBeforeSeq,
    });
    pages++;
    const prevLen = acc.entries.length;
    const prevCursor = acc.nextBeforeSeq;
    acc = mergePage(acc, nextPage, true);
    if (acc.entries.length === prevLen && acc.nextBeforeSeq === prevCursor) break;
  }
  return { reply: acc, reachedBoundary: boundaryReached(acc) };
}

/**
 * Merges a refreshed prefix (`incoming`) against `prev` when a refresh hit
 * `MAX_REFRESH_PAGES` before reaching `oldestLoadedSeq`, preserving the
 * unrefreshed cached tail so previously loaded older history never disappears.
 */
function preserveUnrefreshedTail(
  prev: ThreadAnswersReply | undefined,
  incoming: ThreadAnswersReply,
  reachedBoundary: boolean,
): ThreadAnswersReply {
  if (reachedBoundary || !prev || incoming.entries.length === 0) return incoming;
  const oldestRefreshedSeq = incoming.entries[incoming.entries.length - 1].seq;
  const seen = new Set(incoming.entries.map((entry) => entry.id));
  const tail = prev.entries.filter(
    (entry) => entry.seq < oldestRefreshedSeq && !seen.has(entry.id),
  );
  if (tail.length === 0) return incoming;
  return {
    ...incoming,
    entries: [...incoming.entries, ...tail],
    hasMore: prev.hasMore,
    nextBeforeSeq: prev.nextBeforeSeq,
  };
}

/**
 * Splices a background reconciled slice (`slice`, covering `(sliceStartSeq, oldestSliceSeq]`)
 * into `prev`, replacing stale cached rows inside that range while preserving
 * both newer entries above `sliceStartSeq` and any still-unrefreshed tail below it.
 */
function spliceReconciledSlice(
  prev: ThreadAnswersReply | undefined,
  slice: ThreadAnswersReply,
  sliceStartSeq: number,
  reachedBoundary: boolean,
): ThreadAnswersReply {
  if (!prev) return slice;
  const head = prev.entries.filter((entry) => entry.seq >= sliceStartSeq);
  const headIds = new Set(head.map((entry) => entry.id));
  const freshMiddle = slice.entries.filter((entry) => !headIds.has(entry.id));
  const combinedIds = new Set([...headIds, ...freshMiddle.map((entry) => entry.id)]);
  const oldestFreshSeq =
    freshMiddle.length > 0 ? freshMiddle[freshMiddle.length - 1].seq : sliceStartSeq;
  const tail = reachedBoundary
    ? []
    : prev.entries.filter((entry) => entry.seq < oldestFreshSeq && !combinedIds.has(entry.id));
  const entries = [...head, ...freshMiddle, ...tail];
  return {
    ...prev,
    entries,
    totalAnswers: slice.countsPartial ? prev.totalAnswers : slice.totalAnswers,
    unackedCount: slice.countsPartial ? prev.unackedCount : slice.unackedCount,
    hasMore: tail.length > 0 ? prev.hasMore : slice.hasMore,
    nextBeforeSeq: tail.length > 0 ? prev.nextBeforeSeq : slice.nextBeforeSeq,
  };
}

const tailGenerations = new Map<string, number>();

function continueTailReconcile(
  threadId: string,
  startBeforeSeq: number,
  oldestLoadedSeq: number,
  generation: number,
) {
  fetchExtent(threadId, MAX_LIMIT, oldestLoadedSeq, startBeforeSeq).then(
    ({ reply, reachedBoundary }) => {
      if (tailGenerations.get(threadId) !== generation) return;
      const latest = currentOf(threadId);
      const spliced = spliceReconciledSlice(latest.data, reply, startBeforeSeq, reachedBoundary);
      setThreadState(threadId, {
        data: spliced,
        loading: latest.loading,
        loadingMore: latest.loadingMore,
        failed: latest.failed,
      });
      if (!reachedBoundary && reply.hasMore && reply.nextBeforeSeq !== undefined) {
        continueTailReconcile(threadId, reply.nextBeforeSeq, oldestLoadedSeq, generation);
      }
    },
    () => {
      // Keep the preserved tail on transient background reconciliation failure.
    },
  );
}

/** Refreshes (or paginates) `threadId`'s answers from the daemon (`thread_answers`). */
export function refreshThreadAnswers(
  threadId: string,
  options: { limit?: number; beforeSeq?: number; append?: boolean } = {},
) {
  if (!threadId) return;
  const prev = currentOf(threadId);
  const append = Boolean(options.append && options.beforeSeq !== undefined);
  const requestedLimit = options.limit ?? DEFAULT_LIMIT;
  const loadedEntries = prev.data?.entries ?? [];
  // Non-append refreshes preserve every already-loaded older page through the
  // previously loaded oldest `seq` boundary, even when new answers arrive at the top.
  const limit = append ? requestedLimit : Math.max(requestedLimit, loadedEntries.length);
  const oldestLoadedSeq =
    !append && loadedEntries.length > 0 ? loadedEntries[loadedEntries.length - 1].seq : undefined;

  if (inFlightReads.has(threadId)) {
    const queued = pendingReads.get(threadId) ?? {};
    if (append && options.beforeSeq !== undefined) {
      queued.append = { limit: requestedLimit, beforeSeq: options.beforeSeq };
    } else {
      queued.refresh = {
        limit: Math.max(queued.refresh?.limit ?? 0, requestedLimit),
      };
    }
    pendingReads.set(threadId, queued);
    return;
  }

  // Cancel any older background tail reconciliation superseded by this read.
  const tailGen = (tailGenerations.get(threadId) ?? 0) + 1;
  tailGenerations.set(threadId, tailGen);

  inFlightReads.add(threadId);
  setThreadState(threadId, {
    data: prev.data,
    loading: !prev.data,
    loadingMore: append,
    failed: prev.failed,
  });

  const request: Promise<ExtentResult> = append
    ? workflow<ThreadAnswersReply>(threadId, 'thread_answers', {
        limit,
        beforeSeq: options.beforeSeq,
      }).then((reply) => ({ reply, reachedBoundary: true }))
    : fetchExtent(threadId, limit, oldestLoadedSeq);

  request
    .then(
      ({ reply, reachedBoundary }) => {
        const latest = currentOf(threadId);
        const merged = append
          ? mergePage(latest.data, reply, true)
          : preserveUnrefreshedTail(latest.data, reply, reachedBoundary);
        setThreadState(threadId, {
          data: merged,
          loading: false,
          loadingMore: false,
          failed: false,
        });
        if (
          !append &&
          !reachedBoundary &&
          oldestLoadedSeq !== undefined &&
          reply.hasMore &&
          reply.nextBeforeSeq !== undefined &&
          tailGenerations.get(threadId) === tailGen
        ) {
          continueTailReconcile(threadId, reply.nextBeforeSeq, oldestLoadedSeq, tailGen);
        }
      },
      (error: unknown) => {
        void report(error, threadId);
        const latest = currentOf(threadId);
        setThreadState(threadId, {
          data: latest.data,
          loading: false,
          loadingMore: false,
          failed: true,
        });
      },
    )
    .finally(() => {
      inFlightReads.delete(threadId);
      const queued = pendingReads.get(threadId);
      if (!queued) return;
      if (queued.append) {
        const nextAppend = queued.append;
        if (queued.refresh) {
          pendingReads.set(threadId, { refresh: queued.refresh });
        } else {
          pendingReads.delete(threadId);
        }
        refreshThreadAnswers(threadId, {
          limit: nextAppend.limit,
          beforeSeq: nextAppend.beforeSeq,
          append: true,
        });
      } else if (queued.refresh) {
        const nextRefresh = queued.refresh;
        pendingReads.delete(threadId);
        refreshThreadAnswers(threadId, { limit: nextRefresh.limit });
      } else {
        pendingReads.delete(threadId);
      }
    });
}

function patchCachedEntries(
  threadId: string,
  updates: ReadonlyArray<{ id: string; acked: boolean; rawUnacked?: boolean }>,
  clearedAll = false,
  counts?: { totalAnswers?: number; unackedCount?: number },
): boolean {
  const state = states.get(threadId);
  if (!state?.data || (!clearedAll && updates.length === 0 && counts?.unackedCount === undefined)) {
    return false;
  }
  const byId = new Map(updates.map((u) => [u.id, u]));
  let delta = 0;
  const matched = new Set<string>();
  const entries = state.data.entries.map((entry) => {
    const patch = byId.get(entry.id);
    if (!patch || !entry.ackable) return entry;
    matched.add(entry.id);
    if (entry.acked !== patch.acked) delta += patch.acked ? -1 : 1;
    return {
      ...entry,
      acked: patch.acked,
      ...(patch.rawUnacked !== undefined ? { rawUnacked: patch.rawUnacked } : {}),
    };
  });
  let touchedOffPage = false;
  for (const update of updates) {
    if (!matched.has(update.id)) {
      touchedOffPage = true;
      if (!update.acked || !state.data.countsPartial) {
        delta += update.acked ? -1 : 1;
      }
    }
  }
  const nextTotal = counts?.totalAnswers ?? state.data.totalAnswers;
  const rawUnacked = Math.max(0, state.data.unackedCount + delta);
  const computedUnacked = clearedAll
    ? 0
    : state.data.countsPartial
      ? rawUnacked
      : Math.min(nextTotal, rawUnacked);
  const nextUnacked = counts?.unackedCount !== undefined ? counts.unackedCount : computedUnacked;

  setThreadState(threadId, {
    data: {
      ...state.data,
      entries,
      totalAnswers: nextTotal,
      unackedCount: nextUnacked,
    },
    loading: state.loading,
    loadingMore: state.loadingMore,
    failed: state.failed,
  });
  return touchedOffPage;
}

/**
 * Optimistically acknowledges or un-acknowledges one or more answers (or all
 * unacknowledged answers in `threadId` when `ackAll` is true), persisting via
 * `set_answer_acks` and falling back to per-host `localStorage` if an older
 * owning peer does not yet support the operation.
 */
export function setAnswerAcks(
  threadId: string,
  hostId: string | undefined,
  updates: ReadonlyArray<{ id: string; acked: boolean }>,
  options: { ackAll?: boolean } = {},
): Promise<SetAnswerAcksResult> {
  const ackAll = Boolean(options.ackAll);
  if (!threadId || (!ackAll && updates.length === 0)) {
    return Promise.resolve({ updatedIds: [] });
  }

  const cached = states.get(threadId)?.data;
  const baselineById = new Map<string, boolean | null>();
  if (cached) {
    for (const entry of cached.entries) {
      baselineById.set(entry.id, entry.rawUnacked ?? null);
    }
  }

  const tokens = new Map<string, number>();
  for (const update of updates) {
    const token = ++nextToken;
    const key = itemKey(threadId, update.id);
    pendingAcks.set(key, { acked: update.acked, seq: token });
    tokens.set(update.id, token);
  }
  const ackAllToken = ackAll ? ++nextToken : undefined;
  if (ackAllToken !== undefined) {
    pendingAckAll.set(threadId, ackAllToken);
    // Clear any stale per-item optimistic un-acks (on-page or off-page) superseded by ackAll.
    const prefix = `${threadId}\0`;
    for (const key of [...pendingAcks.keys()]) {
      if (key.startsWith(prefix)) pendingAcks.delete(key);
    }
  }
  publish();

  const clearPending = () => {
    for (const [id, token] of tokens) {
      const key = itemKey(threadId, id);
      if (pendingAcks.get(key)?.seq === token) pendingAcks.delete(key);
    }
    if (ackAllToken !== undefined && pendingAckAll.get(threadId) === ackAllToken) {
      pendingAckAll.delete(threadId);
    }
  };

  const applyFallback = (ids: readonly string[], ackedById: ReadonlyMap<string, boolean>) => {
    const all = { ...fallbackEntries(hostId) };
    const latestEntries = states.get(threadId)?.data?.entries;
    for (const id of ids) {
      const key = itemKey(threadId, id);
      const acked = ackedById.get(id) ?? true;
      const baseRawUnacked =
        baselineById.get(id) ??
        latestEntries?.find((entry) => entry.id === id)?.rawUnacked ??
        all[key]?.baseRawUnacked ??
        null;
      all[key] = {
        acked,
        baseRawUnacked,
      };
    }
    saveFallback(hostId, all);
  };

  const runFallbackAckAll = async (
    baseAckedMap: ReadonlyMap<string, boolean>,
  ): Promise<SetAnswerAcksResult> => {
    const committedIds = new Set<string>();
    const seenIds = new Set<string>();
    let seenRawUnacked = 0;

    const commitBatch = (batch: readonly string[]) => {
      if (batch.length === 0) return;
      const ackedMap = new Map(baseAckedMap);
      for (const id of batch) {
        if (!ackedMap.has(id)) ackedMap.set(id, true);
        committedIds.add(id);
      }
      applyFallback(batch, ackedMap);
    };

    const initialBatch: string[] = [];
    const latest = states.get(threadId)?.data;
    for (const entry of latest?.entries ?? []) {
      seenIds.add(entry.id);
      baselineById.set(entry.id, entry.rawUnacked ?? null);
      if (entry.ackable && !entry.acked) seenRawUnacked++;
      if (entry.ackable && !persistedAnswerAcked(threadId, hostId, entry)) {
        initialBatch.push(entry.id);
      }
    }
    const prefix = `${threadId}\0`;
    for (const [key, entry] of Object.entries(fallbackEntries(hostId))) {
      if (!key.startsWith(prefix)) continue;
      if (!entry.acked) {
        const id = key.slice(prefix.length);
        if (!initialBatch.includes(id)) initialBatch.push(id);
      }
    }
    commitBatch(initialBatch);

    // Walk remaining unloaded pages in bounded batches until exhausted so threads
    // with > 20 pages of unread legacy answers (e.g. 4,051 answers on a rolled-back
    // pre-capability owner) acknowledge completely instead of stalling at the batch cap.
    // If an older-page fetch fails mid-walk, persist the continuation cursor so the
    // user can resume Ack all (even across a reload) while Undo covers committed IDs.
    const savedResume = fallbackResumeEntry(threadId, hostId);
    const needsOlderPages =
      Boolean(latest?.hasMore && latest.nextBeforeSeq !== undefined) &&
      (Boolean(latest?.countsPartial) || (latest?.unackedCount ?? 0) > seenRawUnacked);
    let cursor: number | undefined;
    if (savedResume) {
      if (latest && !latest.hasMore) {
        cursor = undefined;
      } else if (
        latest?.nextBeforeSeq !== undefined &&
        savedResume.startedBeforeSeq !== undefined &&
        latest.nextBeforeSeq !== savedResume.startedBeforeSeq
      ) {
        cursor = Math.max(latest.nextBeforeSeq, savedResume.beforeSeq);
      } else {
        cursor = savedResume.beforeSeq;
      }
    } else if (needsOlderPages && latest?.nextBeforeSeq !== undefined) {
      cursor = latest.nextBeforeSeq;
    }

    let failedCursor: number | undefined;
    if (cursor !== undefined) {
      let batchCount = 0;
      while (cursor !== undefined) {
        if (batchCount > 0) {
          await Promise.resolve();
        }
        batchCount++;
        const batchIds: string[] = [];
        for (
          let pageIndex = 0;
          pageIndex < MAX_REFRESH_PAGES && cursor !== undefined;
          pageIndex++
        ) {
          try {
            const page: ThreadAnswersReply = await workflow<ThreadAnswersReply>(
              threadId,
              'thread_answers',
              {
                limit: MAX_LIMIT,
                beforeSeq: cursor,
              },
            );
            for (const entry of page.entries) {
              if (seenIds.has(entry.id)) continue;
              seenIds.add(entry.id);
              baselineById.set(entry.id, entry.rawUnacked ?? null);
              if (entry.ackable && !entry.acked) seenRawUnacked++;
              if (entry.ackable && !persistedAnswerAcked(threadId, hostId, entry)) {
                batchIds.push(entry.id);
              }
            }
            if (latest && !latest.countsPartial && seenRawUnacked >= latest.unackedCount) {
              cursor = undefined;
              break;
            }
            if (
              !page.hasMore ||
              page.nextBeforeSeq === undefined ||
              page.nextBeforeSeq >= cursor ||
              page.nextBeforeSeq < 1
            ) {
              cursor = undefined;
              break;
            }
            cursor = page.nextBeforeSeq;
          } catch (pageError) {
            void report(pageError, threadId);
            failedCursor = cursor;
            break;
          }
        }
        commitBatch(batchIds);
        if (failedCursor !== undefined) break;
      }
    }

    if (failedCursor !== undefined) {
      saveFallbackResume(threadId, hostId, {
        beforeSeq: failedCursor,
        ...(latest?.nextBeforeSeq !== undefined ? { startedBeforeSeq: latest.nextBeforeSeq } : {}),
      });
      return {
        updatedIds: [...committedIds],
        incomplete: true,
        nextBeforeSeq: failedCursor,
      };
    }

    if (savedResume) {
      const current = fallbackResumeEntries(hostId);
      if (threadId in current) {
        const next = { ...current };
        delete next[threadId];
        saveFallbackResumeMap(hostId, next);
      }
    }
    return { updatedIds: [...committedIds] };
  };

  const clearFallbackIds = (ids: readonly string[]) => {
    const current = fallbackEntries(hostId);
    let next: Record<string, FallbackEntry> | undefined;
    for (const id of ids) {
      const key = itemKey(threadId, id);
      if (!(key in current)) continue;
      next ??= { ...current };
      delete next[key];
    }
    if (next) saveFallback(hostId, next);
  };

  const clearThreadFallback = (): string[] => {
    const current = fallbackEntries(hostId);
    const prefix = `${threadId}\0`;
    const clearedUnackedIds: string[] = [];
    let next: Record<string, FallbackEntry> | undefined;
    for (const [key, entry] of Object.entries(current)) {
      if (!key.startsWith(prefix)) continue;
      if (!entry.acked) clearedUnackedIds.push(key.slice(prefix.length));
      next ??= { ...current };
      delete next[key];
    }
    if (next) saveFallback(hostId, next);
    return clearedUnackedIds;
  };

  const run = async (): Promise<SetAnswerAcksResult> => {
    try {
      const reply = await workflow<AnswerAckBatchReply | undefined>(threadId, 'set_answer_acks', {
        updates,
        ackAll,
      });

      const updated = reply?.updated ?? [];
      const unsupported = reply?.unsupported ?? [];
      const unsupportedAll = Boolean(reply?.unsupportedAll);
      const failed = reply?.failed ?? [];

      const clearedAll = ackAll && !unsupportedAll && failed.length === 0;
      const authoritativeCounts =
        reply?.unackedCount !== undefined || reply?.totalAnswers !== undefined
          ? { totalAnswers: reply?.totalAnswers, unackedCount: reply?.unackedCount }
          : undefined;

      if (unsupportedAll || unsupported.length > 0) {
        const ackedMap = new Map(updates.map((u) => [u.id, u.acked]));
        let fallbackResult: SetAnswerAcksResult;
        if (unsupportedAll) {
          fallbackResult = await runFallbackAckAll(ackedMap);
          clearPending();
        } else {
          const fallbackIds = unsupported;
          for (const id of fallbackIds) {
            if (!ackedMap.has(id)) ackedMap.set(id, true);
          }
          clearPending();
          applyFallback(fallbackIds, ackedMap);
          fallbackResult = { updatedIds: fallbackIds };
        }
        if (updated.length > 0 || authoritativeCounts) {
          clearFallbackIds(updated.map((u) => u.id));
          patchCachedEntries(threadId, updated, false, authoritativeCounts);
        }
        publish();
        return {
          updatedIds: [...updated.map((u) => u.id), ...fallbackResult.updatedIds],
          ...(fallbackResult.incomplete ? { incomplete: true } : {}),
          ...(fallbackResult.nextBeforeSeq !== undefined
            ? { nextBeforeSeq: fallbackResult.nextBeforeSeq }
            : {}),
        };
      }

      clearPending();

      let touchedOffPage = false;
      let clearedLegacyUnackedIds: string[] = [];
      if (updated.length > 0 || clearedAll || authoritativeCounts) {
        if (clearedAll) {
          // Reconcile any pre-upgrade legacy overrides and resume cursors left in
          // localStorage now that the upgraded peer handled Ack all cleanly.
          clearedLegacyUnackedIds = clearThreadFallback();
          const currentResumes = fallbackResumeEntries(hostId);
          if (threadId in currentResumes) {
            const next = { ...currentResumes };
            delete next[threadId];
            saveFallbackResumeMap(hostId, next);
          }
        } else {
          clearFallbackIds(updated.map((u) => u.id));
        }
        touchedOffPage = patchCachedEntries(threadId, updated, clearedAll, authoritativeCounts);
      }

      if ((ackAll || touchedOffPage) && authoritativeCounts?.unackedCount === undefined) {
        // Re-sync thread-wide counts when a peer omits authoritative counts and updates span off-page rows.
        refreshThreadAnswers(threadId);
      }

      publish();

      if (failed.length > 0) {
        const detail = failed.map((f) => f.error || `Failed to update ${f.id}`).join('; ');
        void report(new Error(detail), threadId);
      }

      const returnedIds =
        clearedLegacyUnackedIds.length > 0
          ? [...new Set([...updated.map((u) => u.id), ...clearedLegacyUnackedIds])]
          : updated.map((u) => u.id);
      return {
        updatedIds: returnedIds,
        ...(ackAll && failed.length > 0 ? { incomplete: true } : {}),
      };
    } catch (error) {
      const message = errorText(error);
      if (isUnknownOperation(message, 'set_answer_acks')) {
        const ackedMap = new Map(updates.map((u) => [u.id, u.acked]));
        let fallbackResult: SetAnswerAcksResult;
        if (ackAll) {
          fallbackResult = await runFallbackAckAll(ackedMap);
          clearPending();
        } else {
          const fallbackIds = updates.map((u) => u.id);
          for (const id of fallbackIds) {
            if (!ackedMap.has(id)) ackedMap.set(id, true);
          }
          clearPending();
          applyFallback(fallbackIds, ackedMap);
          fallbackResult = { updatedIds: fallbackIds };
        }
        publish();
        return fallbackResult;
      }
      clearPending();
      publish();
      void report(error, threadId);
      return { updatedIds: [], ...(ackAll ? { incomplete: true } : {}) };
    }
  };

  const previous = writeQueues.get(threadId);
  const task = previous ? previous.then(run, run) : run();
  const tail = task.then(
    () => {},
    () => {},
  );
  writeQueues.set(threadId, tail);
  void tail.finally(() => {
    if (writeQueues.get(threadId) === tail) writeQueues.delete(threadId);
  });
  return task;
}

function subscribe(listener: () => void) {
  ensureHostListener();
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

const noopSubscribe = () => () => {};
const getVersion = () => stateVersion;
const zeroVersion = () => 0;

/**
 * Live per-thread answers & questions state. Cached across thread switches so
 * reopening the Answers tab paints on frame 1 while refreshing in the background.
 */
export function useThreadAnswers(threadId: string, active: boolean): ThreadAnswersState {
  useEffect(() => {
    if (!active || !threadId) return;
    refreshThreadAnswers(threadId);
    return watchRows(
      [],
      threadId,
      () => {
        refreshThreadAnswers(threadId);
      },
      (changes) => hasConversationalItemChange(changes, threadId),
    );
  }, [threadId, active]);

  const version = useSyncExternalStore(
    active ? subscribe : noopSubscribe,
    active ? getVersion : zeroVersion,
  );
  const current = currentOf(threadId);
  return current.version === version ? current : { ...current, version };
}

/**
 * Subscribes only when the Answers tab is present in the thread's tab strip,
 * returning the live unacked count and total answer count for the tab badge.
 */
export function useThreadAnswerCount(
  threadId: string | undefined,
  hostId: string | undefined,
  enabled: boolean,
): { unackedCount: number; totalAnswers: number; loaded: boolean; countsPartial: boolean } {
  useEffect(() => {
    if (!enabled || !threadId) return;
    refreshThreadAnswers(threadId);
    return watchRows(
      [],
      threadId,
      () => {
        refreshThreadAnswers(threadId);
      },
      (changes) => hasConversationalItemChange(changes, threadId),
    );
  }, [threadId, enabled]);

  useSyncExternalStore(enabled ? subscribe : noopSubscribe, enabled ? getVersion : zeroVersion);
  if (!enabled || !threadId) {
    return { unackedCount: 0, totalAnswers: 0, loaded: false, countsPartial: false };
  }
  const data = currentOf(threadId).data;
  if (!data) return { unackedCount: 0, totalAnswers: 0, loaded: false, countsPartial: false };
  return {
    unackedCount: effectiveUnackedCount(threadId, hostId, data),
    totalAnswers: data.totalAnswers,
    loaded: true,
    countsPartial: Boolean(data.countsPartial),
  };
}

export { formatShortAge };

export function threadAnswersSnapshot(threadId: string): ThreadAnswersState {
  return currentOf(threadId);
}

export function clearThreadAnswersForTest() {
  states.clear();
  inFlightReads.clear();
  pendingReads.clear();
  pendingAcks.clear();
  pendingAckAll.clear();
  writeQueues.clear();
  tailGenerations.clear();
  cachedFallback = undefined;
  cachedFallbackResume = undefined;
  flushGeneration++;
  flushScheduled = false;
  nextToken = 0;
  publish();
}
