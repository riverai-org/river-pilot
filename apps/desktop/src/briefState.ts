import { useSyncExternalStore } from 'react';
import { workflow } from './api';
import { hostsSnapshot, subscribeHosts } from './hosts';
import { patchBriefSummaries, patchBriefSummary } from './planStore';
import type { Artifact, PlanSummary } from './types';

export interface BriefFlags {
  unread?: boolean;
  archived?: boolean;
}

export type BriefIdentity = Pick<Artifact | PlanSummary, 'id' | 'unread' | 'archived'> & {
  revision?: number;
  at?: string;
};

export type BriefTarget = BriefIdentity & {
  threadId: string;
  host?: string;
};

interface BriefBaseline {
  unread?: boolean;
  archived?: boolean;
  revision?: number;
  at?: string;
}

/**
 * Legacy fallback record stored per brief only when its owner daemon rejects
 * `set_brief_state` as an unknown workflow operation (from either River Pilot
 * or an older pre-rename daemon). Recording the daemon baseline (`baseUnread`,
 * `baseArchived`, `baseRevision`, `baseAt`) lets the fallback override a
 * rolled-back peer's unchanged persisted flags while permanently retiring
 * itself as soon as an upgraded daemon changes the brief (new revision,
 * timestamp, or flag value) or accepts `set_brief_state`.
 */
interface FallbackEntry extends BriefFlags {
  baseUnread?: boolean | null;
  baseArchived?: boolean | null;
  baseRevision?: number | null;
  baseAt?: string | null;
}

interface PendingField {
  value: boolean;
  seq: number;
}

interface PendingEntry {
  unread?: PendingField;
  archived?: PendingField;
}

interface PendingTokens {
  unread?: number;
  archived?: number;
}

interface BriefStateBatchReply {
  updated?: Array<{ id: string; unread?: boolean; archived?: boolean }>;
  unsupported?: string[];
  failed?: Array<{ id: string; error?: string }>;
}

const FALLBACK_PREFIX = 'river-pilot-brief-state:';
const FALLBACK_CONCURRENCY = 8;
const UNKNOWN_OPERATION_PATTERN = /\bUnknown [A-Za-z0-9 _-]+ operation:\s*([a-z0-9_]+)(?![a-z0-9_])/;

/**
 * Matches an unknown-operation refusal from both River Pilot and older
 * pre-rename daemons so mixed-version linked hosts fall back cleanly.
 */
function isUnknownOperation(message: string, operation: string): boolean {
  const match = UNKNOWN_OPERATION_PATTERN.exec(message);
  return match?.[1] === operation;
}

/**
 * Per-(brief, field) optimistic overrides keyed by monotonic sequence numbers,
 * so overlapping writes never overwrite newer user intent or leave stale
 * overrides stuck after failures.
 */
const pending = new Map<string, PendingEntry>();
/** Serializes daemon writes per brief so out-of-order IPC replies cannot flip state. */
const writeQueues = new Map<string, Promise<void>>();
let nextSeq = 0;
let version = 0;
const subscribers = new Set<() => void>();

/** Memory cache of the per-host legacy fallback dictionary, avoiding JSON.parse during render. */
let cachedFallback: { key: string; entries: Record<string, FallbackEntry> } | undefined;
let flushGeneration = 0;
let flushScheduled = false;
let listening = false;

function publish() {
  version++;
  for (const subscriber of subscribers) subscriber();
}

function fallbackKey(hostId = hostsSnapshot().self.id): string {
  return `${FALLBACK_PREFIX}${hostId}`;
}

function readFallbackFromStorage(key: string): Record<string, FallbackEntry> {
  try {
    const raw = localStorage.getItem(key);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as unknown;
    return parsed && typeof parsed === 'object' ? (parsed as Record<string, FallbackEntry>) : {};
  } catch {
    return {};
  }
}

function fallbackEntries(hostId = hostsSnapshot().self.id): Record<string, FallbackEntry> {
  const key = fallbackKey(hostId);
  if (cachedFallback?.key === key) return cachedFallback.entries;
  const entries = readFallbackFromStorage(key);
  cachedFallback = { key, entries };
  return entries;
}

function persistFallbackToStorage(key: string, entries: Record<string, FallbackEntry>) {
  try {
    if (Object.keys(entries).length > 0) localStorage.setItem(key, JSON.stringify(entries));
    else localStorage.removeItem(key);
  } catch {
    // Storage quota errors should never break triage.
  }
}

function saveFallback(hostId: string, entries: Record<string, FallbackEntry>) {
  const key = fallbackKey(hostId);
  cachedFallback = { key, entries };
  flushGeneration++;
  flushScheduled = false;
  persistFallbackToStorage(key, entries);
}

function scheduleFallbackFlush(key: string) {
  if (flushScheduled) return;
  flushScheduled = true;
  const generation = flushGeneration;
  queueMicrotask(() => {
    if (!flushScheduled || flushGeneration !== generation) return;
    flushScheduled = false;
    if (cachedFallback?.key === key) {
      persistFallbackToStorage(key, cachedFallback.entries);
    }
  });
}

function applyFallbackFields(
  all: Record<string, FallbackEntry>,
  id: string,
  patch: BriefFlags,
  baseline: BriefBaseline,
) {
  const next: FallbackEntry = { ...all[id] };
  if (patch.unread !== undefined) {
    next.unread = patch.unread;
    next.baseUnread = baseline.unread ?? null;
    next.baseRevision = baseline.revision ?? null;
    next.baseAt = baseline.at ?? null;
  }
  if (patch.archived !== undefined) {
    next.archived = patch.archived;
    next.baseArchived = baseline.archived ?? null;
  }
  all[id] = next;
}

function writeFallbackFields(
  hostId: string,
  id: string,
  patch: BriefFlags,
  baseline: BriefBaseline,
) {
  const all = { ...fallbackEntries(hostId) };
  applyFallbackFields(all, id, patch, baseline);
  saveFallback(hostId, all);
}

function writeFallbackBatch(
  hostId: string,
  items: ReadonlyArray<{ id: string; patch: BriefFlags; baseline: BriefBaseline }>,
) {
  if (items.length === 0) return;
  const all = { ...fallbackEntries(hostId) };
  for (const item of items) {
    applyFallbackFields(all, item.id, item.patch, item.baseline);
  }
  saveFallback(hostId, all);
}

/** Permanently retires the entire legacy fallback entry for `id` once the daemon confirms support. */
function clearFallbackEntry(hostId: string, id: string) {
  const current = fallbackEntries(hostId);
  if (!(id in current)) return;
  const nextAll = { ...current };
  delete nextAll[id];
  saveFallback(hostId, nextAll);
}

function clearFallbackBatch(hostId: string, ids: readonly string[]) {
  if (ids.length === 0) return;
  const current = fallbackEntries(hostId);
  let changed = false;
  let nextAll: Record<string, FallbackEntry> | undefined;
  for (const id of ids) {
    if (!(id in current)) continue;
    nextAll ??= { ...current };
    delete nextAll[id];
    changed = true;
  }
  if (changed && nextAll) saveFallback(hostId, nextAll);
}

/**
 * Permanently retires obsolete fallback field(s) observed to have diverged on
 * the daemon. Updates the in-memory cache synchronously and coalesces the
 * `localStorage` write onto a microtask so retiring 100+ rows during a render
 * never stalls the frame.
 */
function retireFallbackFields(
  hostId: string,
  id: string,
  fields: { unread?: boolean; archived?: boolean },
) {
  const current = fallbackEntries(hostId);
  const entry = current[id];
  if (!entry) return;
  const nextEntry: FallbackEntry = { ...entry };
  let changed = false;
  if (fields.unread && nextEntry.unread !== undefined) {
    delete nextEntry.unread;
    delete nextEntry.baseUnread;
    delete nextEntry.baseRevision;
    delete nextEntry.baseAt;
    changed = true;
  }
  if (fields.archived && nextEntry.archived !== undefined) {
    delete nextEntry.archived;
    delete nextEntry.baseArchived;
    changed = true;
  }
  if (!changed) return;
  const nextAll = { ...current };
  if (nextEntry.unread === undefined && nextEntry.archived === undefined) delete nextAll[id];
  else nextAll[id] = nextEntry;
  const key = fallbackKey(hostId);
  cachedFallback = { key, entries: nextAll };
  scheduleFallbackFlush(key);
}

function ensureListeners() {
  if (listening) return;
  listening = true;
  subscribeHosts(() => {
    const key = fallbackKey();
    if (cachedFallback && cachedFallback.key !== key) {
      cachedFallback = undefined;
      flushGeneration++;
      flushScheduled = false;
      publish();
    }
  });
  if (typeof window !== 'undefined') {
    window.addEventListener('storage', (event) => {
      if (event.key === null || event.key.startsWith(FALLBACK_PREFIX)) {
        cachedFallback = undefined;
        flushGeneration++;
        flushScheduled = false;
        publish();
      }
    });
  }
}

function subscribe(subscriber: () => void) {
  ensureListeners();
  subscribers.add(subscriber);
  return () => void subscribers.delete(subscriber);
}

const noopSubscribe = () => () => {};
const snapshot = () => version;
const zeroSnapshot = () => 0;

function unreadFallbackObsolete(brief: BriefIdentity, local: FallbackEntry): boolean {
  if (
    brief.revision !== undefined &&
    local.baseRevision !== undefined &&
    local.baseRevision !== null &&
    brief.revision !== local.baseRevision
  ) {
    return true;
  }
  if (
    brief.at !== undefined &&
    local.baseAt !== undefined &&
    local.baseAt !== null &&
    brief.at !== local.baseAt
  ) {
    return true;
  }
  if (brief.unread !== undefined) {
    if (local.baseUnread === undefined) return true;
    if (brief.unread !== local.baseUnread) return true;
  }
  return false;
}

function archivedFallbackObsolete(brief: BriefIdentity, local: FallbackEntry): boolean {
  if (brief.archived !== undefined) {
    if (local.baseArchived === undefined) return true;
    if (brief.archived !== local.baseArchived) return true;
  }
  return false;
}

/**
 * Resolves a brief's effective flags:
 * 1. In-flight optimistic user intent (`pending`) wins immediately (< 16 ms).
 * 2. Legacy fallback applies only while the daemon has neither changed the
 *    brief's revision/timestamp/flag away from the pre-rollback baseline nor
 *    confirmed `set_brief_state` support; once divergence is observed, obsolete
 *    fallback fields are permanently retired so they can never re-activate.
 * 3. Authoritative daemon state wins otherwise.
 */
function effective(brief: BriefIdentity): BriefFlags {
  const optimistic = pending.get(brief.id);
  const hostId = hostsSnapshot().self.id;
  const local = fallbackEntries(hostId)[brief.id];

  let unread: boolean | undefined;
  let archived: boolean | undefined;
  let retireUnread = false;
  let retireArchived = false;

  if (optimistic?.unread !== undefined) {
    unread = optimistic.unread.value;
  } else if (local?.unread !== undefined) {
    if (unreadFallbackObsolete(brief, local)) {
      retireUnread = true;
      unread = brief.unread;
    } else {
      unread = local.unread;
    }
  } else {
    unread = brief.unread;
  }

  if (optimistic?.archived !== undefined) {
    archived = optimistic.archived.value;
  } else if (local?.archived !== undefined) {
    if (archivedFallbackObsolete(brief, local)) {
      retireArchived = true;
      archived = brief.archived;
    } else {
      archived = local.archived;
    }
  } else {
    archived = brief.archived;
  }

  if (retireUnread || retireArchived) {
    retireFallbackFields(hostId, brief.id, {
      unread: retireUnread,
      archived: retireArchived,
    });
  }

  return { unread, archived };
}

/** Whether `brief` is unread. Briefs created before unread tracking default to read. */
export function briefUnread(brief: BriefIdentity): boolean {
  return effective(brief).unread === true;
}

/** Whether `brief` is archived. */
export function briefArchived(brief: BriefIdentity): boolean {
  return effective(brief).archived === true;
}

/**
 * Subscribes the calling component to optimistic and fallback brief state
 * changes. Passing `enabled = false` skips subscribing so off-screen or closed
 * surfaces do not re-render on unrelated brief triage.
 */
export function useBriefState(enabled = true): number {
  return useSyncExternalStore(
    enabled ? subscribe : noopSubscribe,
    enabled ? snapshot : zeroSnapshot,
    zeroSnapshot,
  );
}

function recordPending(id: string, patch: BriefFlags): PendingTokens {
  const entry: PendingEntry = { ...pending.get(id) };
  const tokens: PendingTokens = {};
  if (patch.unread !== undefined) {
    const seq = ++nextSeq;
    entry.unread = { value: patch.unread, seq };
    tokens.unread = seq;
  }
  if (patch.archived !== undefined) {
    const seq = ++nextSeq;
    entry.archived = { value: patch.archived, seq };
    tokens.archived = seq;
  }
  pending.set(id, entry);
  return tokens;
}

function clearPendingFields(id: string, tokens: PendingTokens): BriefFlags {
  const entry = pending.get(id);
  const matched: BriefFlags = {};
  if (!entry) return matched;
  let changed = false;
  if (tokens.unread !== undefined && entry.unread?.seq === tokens.unread) {
    matched.unread = entry.unread.value;
    delete entry.unread;
    changed = true;
  }
  if (tokens.archived !== undefined && entry.archived?.seq === tokens.archived) {
    matched.archived = entry.archived.value;
    delete entry.archived;
    changed = true;
  }
  if (changed && !entry.unread && !entry.archived) pending.delete(id);
  return matched;
}

function singlePayload(brief: BriefTarget, patch: BriefFlags, selfHostId: string) {
  return {
    id: brief.id,
    ...(brief.host && brief.host !== selfHostId ? { host: brief.host } : {}),
    ...(patch.unread !== undefined ? { unread: patch.unread } : {}),
    ...(patch.archived !== undefined ? { archived: patch.archived } : {}),
  };
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/**
 * Updates `brief`'s unread/archived flags immediately in the UI and persists
 * them to its owner daemon (`set_brief_state`), serializing overlapping writes
 * per brief. Falls back to local storage only if the owner daemon predates
 * `set_brief_state` (including older pre-rename daemons).
 */
export function setBriefState(brief: BriefTarget, patch: BriefFlags): Promise<void> {
  if (patch.unread === undefined && patch.archived === undefined) return Promise.resolve();
  ensureListeners();
  const hostId = hostsSnapshot().self.id;
  const baseline: BriefBaseline = {
    unread: brief.unread,
    archived: brief.archived,
    revision: brief.revision,
    at: brief.at,
  };
  const tokens = recordPending(brief.id, patch);
  publish();

  const previousQueue = writeQueues.get(brief.id);
  const run = async () => {
    try {
      await workflow(brief.threadId, 'set_brief_state', singlePayload(brief, patch, hostId));
      // A confirmed daemon write proves the owner supports `set_brief_state`,
      // so retire any remaining legacy fallback entry for this brief.
      clearFallbackEntry(hostId, brief.id);
      const settled = clearPendingFields(brief.id, tokens);
      if (settled.unread !== undefined || settled.archived !== undefined) {
        patchBriefSummary(brief.id, settled);
      }
      publish();
    } catch (error) {
      const message = errorMessage(error);
      const settled = clearPendingFields(brief.id, tokens);
      if (isUnknownOperation(message, 'set_brief_state')) {
        if (settled.unread !== undefined || settled.archived !== undefined) {
          writeFallbackFields(hostId, brief.id, settled, baseline);
        }
        publish();
        return;
      }
      publish();
      throw error;
    }
  };
  const task = previousQueue ? previousQueue.then(run, run) : run();
  const tail = task.catch(() => {});
  writeQueues.set(brief.id, tail);
  void tail.finally(() => {
    if (writeQueues.get(brief.id) === tail) writeQueues.delete(brief.id);
  });
  return task;
}

interface PendingBulkItem {
  brief: BriefTarget;
  baseline: BriefBaseline;
  tokens: PendingTokens;
}

function summarizeFailures(failures: readonly string[]): Error {
  if (failures.length === 1) return new Error(failures[0]);
  return new Error(`Couldn't update ${failures.length} briefs: ${failures[0]}`);
}

/**
 * Updates unread/archived flags for a batch of briefs in one optimistic UI
 * frame (< 16 ms) and persists them via one `set_brief_states` RPC across
 * local and linked hosts. Falls back cleanly to per-host bounded-concurrency
 * `set_brief_state` and batched localStorage fallback when a hub or peer runs
 * an older or pre-rename daemon.
 */
export function setBriefStates(briefs: readonly BriefTarget[], patch: BriefFlags): Promise<void> {
  if (briefs.length === 0 || (patch.unread === undefined && patch.archived === undefined)) {
    return Promise.resolve();
  }
  const seen = new Set<string>();
  const unique: BriefTarget[] = [];
  for (const brief of briefs) {
    if (seen.has(brief.id)) continue;
    seen.add(brief.id);
    unique.push(brief);
  }
  if (unique.length === 1) return setBriefState(unique[0], patch);

  ensureListeners();
  const hostId = hostsSnapshot().self.id;
  const items: PendingBulkItem[] = [];
  const previousQueues = new Set<Promise<void>>();
  for (const brief of unique) {
    const previous = writeQueues.get(brief.id);
    if (previous) previousQueues.add(previous);
    items.push({
      brief,
      baseline: {
        unread: brief.unread,
        archived: brief.archived,
        revision: brief.revision,
        at: brief.at,
      },
      tokens: recordPending(brief.id, patch),
    });
  }
  publish();

  const applyOutcomes = (
    updatedIds: ReadonlySet<string>,
    unsupportedIds: ReadonlySet<string>,
    errors: readonly string[],
  ) => {
    const clearIds: string[] = [];
    const summaryPatches = new Map<string, BriefFlags>();
    const fallbackItems: Array<{ id: string; patch: BriefFlags; baseline: BriefBaseline }> = [];

    for (const item of items) {
      const settled = clearPendingFields(item.brief.id, item.tokens);
      const hasSettled = settled.unread !== undefined || settled.archived !== undefined;
      if (updatedIds.has(item.brief.id)) {
        clearIds.push(item.brief.id);
        if (hasSettled) summaryPatches.set(item.brief.id, settled);
      } else if (unsupportedIds.has(item.brief.id)) {
        if (hasSettled) {
          fallbackItems.push({
            id: item.brief.id,
            patch: settled,
            baseline: item.baseline,
          });
        }
      }
    }

    clearFallbackBatch(hostId, clearIds);
    writeFallbackBatch(hostId, fallbackItems);
    patchBriefSummaries(summaryPatches);
    publish();

    if (errors.length > 0) throw summarizeFailures(errors);
  };

  const runPerHostFallback = async () => {
    const byHost = new Map<string, PendingBulkItem[]>();
    const unknownHost: PendingBulkItem[] = [];
    for (const item of items) {
      const key = item.brief.host;
      if (!key) {
        unknownHost.push(item);
        continue;
      }
      let group = byHost.get(key);
      if (!group) {
        group = [];
        byHost.set(key, group);
      }
      group.push(item);
    }

    const updatedIds = new Set<string>();
    const unsupportedIds = new Set<string>();
    const errors: string[] = [];

    const runGroup = async (group: PendingBulkItem[], allowShortCircuit: boolean) => {
      const [first, ...rest] = group;
      let hostUnsupported = false;
      try {
        await workflow(
          first.brief.threadId,
          'set_brief_state',
          singlePayload(first.brief, patch, hostId),
        );
        updatedIds.add(first.brief.id);
      } catch (error) {
        const message = errorMessage(error);
        if (isUnknownOperation(message, 'set_brief_state')) {
          if (allowShortCircuit) {
            hostUnsupported = true;
            for (const item of group) unsupportedIds.add(item.brief.id);
            return;
          }
          unsupportedIds.add(first.brief.id);
        } else {
          errors.push(message);
        }
      }

      if (rest.length === 0) return;
      let nextIndex = 0;
      const workerCount = Math.min(FALLBACK_CONCURRENCY, rest.length);
      const worker = async () => {
        while (!hostUnsupported) {
          const idx = nextIndex++;
          if (idx >= rest.length) return;
          const item = rest[idx];
          try {
            await workflow(
              item.brief.threadId,
              'set_brief_state',
              singlePayload(item.brief, patch, hostId),
            );
            updatedIds.add(item.brief.id);
          } catch (error) {
            const message = errorMessage(error);
            if (isUnknownOperation(message, 'set_brief_state')) {
              unsupportedIds.add(item.brief.id);
              if (allowShortCircuit) {
                hostUnsupported = true;
                for (let j = nextIndex; j < rest.length; j++) {
                  unsupportedIds.add(rest[j].brief.id);
                }
                return;
              }
            } else {
              errors.push(message);
            }
          }
        }
      };
      await Promise.all(Array.from({ length: workerCount }, () => worker()));
    };

    const tasks: Array<Promise<void>> = [...byHost.values()].map((group) => runGroup(group, true));
    if (unknownHost.length > 0) tasks.push(runGroup(unknownHost, false));
    await Promise.all(tasks);

    applyOutcomes(updatedIds, unsupportedIds, errors);
  };

  const run = async () => {
    const updates = items.map(({ brief }) => ({
      id: brief.id,
      threadId: brief.threadId,
      ...(brief.host && brief.host !== hostId ? { host: brief.host } : {}),
      ...(patch.unread !== undefined ? { unread: patch.unread } : {}),
      ...(patch.archived !== undefined ? { archived: patch.archived } : {}),
    }));
    try {
      const reply = await workflow<BriefStateBatchReply | undefined>('', 'set_brief_states', {
        updates,
      });
      const structured =
        reply != null &&
        (Array.isArray(reply.updated) ||
          Array.isArray(reply.unsupported) ||
          Array.isArray(reply.failed));
      if (!structured) {
        applyOutcomes(new Set(items.map((item) => item.brief.id)), new Set(), []);
        return;
      }
      const updatedIds = new Set((reply.updated ?? []).map((entry) => entry.id));
      const unsupportedIds = new Set(reply.unsupported ?? []);
      const errors: string[] = [];
      const failedIds = new Set<string>();
      for (const failure of reply.failed ?? []) {
        failedIds.add(failure.id);
        errors.push(failure.error || `Couldn't update brief ${failure.id}`);
      }
      for (const item of items) {
        if (
          !updatedIds.has(item.brief.id) &&
          !unsupportedIds.has(item.brief.id) &&
          !failedIds.has(item.brief.id)
        ) {
          errors.push(`Brief ${item.brief.id} was not confirmed by the host`);
        }
      }
      applyOutcomes(updatedIds, unsupportedIds, errors);
    } catch (error) {
      const message = errorMessage(error);
      if (isUnknownOperation(message, 'set_brief_states')) {
        await runPerHostFallback();
        return;
      }
      for (const item of items) {
        clearPendingFields(item.brief.id, item.tokens);
      }
      publish();
      throw error;
    }
  };

  const waitPrior = previousQueues.size
    ? Promise.all([...previousQueues]).then(() => {})
    : undefined;
  const task = waitPrior ? waitPrior.then(run, run) : run();
  const tail = task.catch(() => {});
  for (const item of items) {
    writeQueues.set(item.brief.id, tail);
    void tail.finally(() => {
      if (writeQueues.get(item.brief.id) === tail) writeQueues.delete(item.brief.id);
    });
  }
  return task;
}

/** Clears in-memory overrides and caches between tests. */
export function resetBriefStateForTest() {
  pending.clear();
  writeQueues.clear();
  cachedFallback = undefined;
  flushGeneration++;
  flushScheduled = false;
  nextSeq = 0;
  publish();
}
