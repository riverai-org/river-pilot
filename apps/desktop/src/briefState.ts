import { useSyncExternalStore } from 'react';
import { workflow } from './api';
import { hostsSnapshot, subscribeHosts } from './hosts';
import { patchBriefSummary } from './planStore';
import type { Artifact, PlanSummary } from './types';

export interface BriefFlags {
  unread?: boolean;
  archived?: boolean;
}

export type BriefIdentity = Pick<Artifact | PlanSummary, 'id' | 'unread' | 'archived'> & {
  revision?: number;
  at?: string;
};

/**
 * Legacy fallback record stored per brief only when its owner daemon rejects
 * `set_brief_state` with `Unknown River Pilot operation`. Recording the daemon
 * baseline (`baseUnread`, `baseArchived`, `baseRevision`, `baseAt`) lets the
 * fallback override a rolled-back peer's unchanged persisted flags while
 * permanently retiring itself as soon as an upgraded daemon changes the brief
 * (new revision, timestamp, or flag value) or accepts `set_brief_state`.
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

const UNKNOWN_OPERATION = 'Unknown River Pilot operation: set_brief_state';
const FALLBACK_PREFIX = 'river-pilot-brief-state:';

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

function saveFallback(hostId: string, entries: Record<string, FallbackEntry>) {
  const key = fallbackKey(hostId);
  cachedFallback = { key, entries };
  try {
    if (Object.keys(entries).length > 0) localStorage.setItem(key, JSON.stringify(entries));
    else localStorage.removeItem(key);
  } catch {
    // Storage quota errors should never break triage.
  }
}

function writeFallbackFields(
  hostId: string,
  id: string,
  patch: BriefFlags,
  baseline: { unread?: boolean; archived?: boolean; revision?: number; at?: string },
) {
  const all = { ...fallbackEntries(hostId) };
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

/** Permanently retires obsolete fallback field(s) observed to have diverged on the daemon. */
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
  saveFallback(hostId, nextAll);
}

function ensureListeners() {
  if (listening) return;
  listening = true;
  subscribeHosts(() => {
    const key = fallbackKey();
    if (cachedFallback && cachedFallback.key !== key) {
      cachedFallback = undefined;
      publish();
    }
  });
  if (typeof window !== 'undefined') {
    window.addEventListener('storage', (event) => {
      if (event.key === null || event.key.startsWith(FALLBACK_PREFIX)) {
        cachedFallback = undefined;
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

function clearPendingFields(
  id: string,
  tokens: { unread?: number; archived?: number },
): BriefFlags {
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

/**
 * Updates `brief`'s unread/archived flags immediately in the UI and persists
 * them to its owner daemon (`set_brief_state`), serializing overlapping writes
 * per brief. Falls back to local storage only if the owner daemon predates
 * `set_brief_state`.
 */
export function setBriefState(
  brief: BriefIdentity & { threadId: string },
  patch: BriefFlags,
): Promise<void> {
  if (patch.unread === undefined && patch.archived === undefined) return Promise.resolve();
  ensureListeners();
  const hostId = hostsSnapshot().self.id;
  const baseline = {
    unread: brief.unread,
    archived: brief.archived,
    revision: brief.revision,
    at: brief.at,
  };
  const entry: PendingEntry = { ...pending.get(brief.id) };
  const tokens: { unread?: number; archived?: number } = {};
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
  pending.set(brief.id, entry);
  publish();

  const previousQueue = writeQueues.get(brief.id);
  const run = async () => {
    try {
      await workflow(brief.threadId, 'set_brief_state', {
        id: brief.id,
        ...(patch.unread !== undefined ? { unread: patch.unread } : {}),
        ...(patch.archived !== undefined ? { archived: patch.archived } : {}),
      });
      // A confirmed daemon write proves the owner supports `set_brief_state`,
      // so retire any remaining legacy fallback entry for this brief.
      clearFallbackEntry(hostId, brief.id);
      const settled = clearPendingFields(brief.id, tokens);
      if (settled.unread !== undefined || settled.archived !== undefined) {
        patchBriefSummary(brief.id, settled);
      }
      publish();
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      const settled = clearPendingFields(brief.id, tokens);
      if (message.includes(UNKNOWN_OPERATION)) {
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

/** Clears in-memory overrides and caches between tests. */
export function resetBriefStateForTest() {
  pending.clear();
  writeQueues.clear();
  cachedFallback = undefined;
  nextSeq = 0;
  publish();
}
