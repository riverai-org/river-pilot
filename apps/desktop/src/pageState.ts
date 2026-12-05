/**
 * Host-held view state channel (`river-pilot.state` / `river-pilot.state.get` /
 * `river-pilot.state.restore`) for sandboxed `river-pilot-page:` HTML previews.
 *
 * State is strictly client-side view state (open `<details>` cards, scroll
 * position, active filters) that never leaves the desktop window: it never
 * reaches the chat, agent, outbox, page-reply grants, or any Tauri command.
 *
 * Isolation:
 * - Keyed by `(threadId, host, canonicalPath)` where `canonicalPath` resolves
 *   symlinks (from the daemon's canonical `FileDocument.path`) and normalizes
 *   `..`, `.`, redundant slashes, and Windows path spellings.
 * - Tagged with a read-only page identity derived from `<head>`
 *   (`<meta name="river-pilot-state-id" content="...">`, falling back to
 *   `<title>`). If a different page is later written to the same path, stored
 *   state from the prior page is never restored and is evicted.
 */

import { canonicalPagePath, isPlainObject, utf8Bytes, type GrantStorage } from './pageBridge';

/** `localStorage` key storing persisted HTML preview view state (`version: 1`). */
export const PAGE_STATE_KEY = 'river-pilot-page-state';
/**
 * Daemon capability certifying that every document read, preview, and watch
 * emission verifies canonical paths without following ancestor or leaf symlink
 * swaps. The window enables page-state persistence only for documents served
 * by a daemon advertising this capability.
 */
export const CANONICAL_DOCUMENT_PATHS_CAPABILITY = 'canonical_document_paths';
/** Current schema version for the persisted page-state JSON payload. */
export const PAGE_STATE_SCHEMA_VERSION = 1;
/** Maximum UTF-8 bytes of serialized JSON accepted for a single page's state (64 KiB). */
export const MAX_PAGE_STATE_BYTES = 65_536;
/** Maximum nesting depth of objects/arrays in a state value. */
export const MAX_PAGE_STATE_DEPTH = 16;
/** Maximum total own object keys across a state value. */
export const MAX_PAGE_STATE_KEYS = 1_000;
/** Maximum total JSON values/elements across a state value. */
export const MAX_PAGE_STATE_NODES = 4_096;
/** Maximum distinct `(threadId, host, canonicalPath)` entries retained (LRU eviction). */
export const MAX_PAGE_STATE_ENTRIES = 100;
/** Maximum total UTF-8 bytes of stored serialized state payloads across all entries (1 MiB). */
export const MAX_PAGE_STATE_TOTAL_BYTES = 1_048_576;
/** Maximum UTF-8 bytes accepted for `<meta name="river-pilot-state-id" content="...">`. */
export const MAX_PAGE_STATE_ID_BYTES = 128;
/** Maximum UTF-8 bytes kept directly for a `<title>`-derived page identity before hashing. */
export const MAX_PAGE_STATE_TITLE_BYTES = 256;
/** Coalescing delay (ms) before flushing dirty page state to `localStorage`. */
export const PAGE_STATE_FLUSH_MS = 500;
/** Maximum `river-pilot.state` writes accepted per preview session within `PAGE_STATE_WRITE_WINDOW_MS`. */
export const MAX_PAGE_STATE_WRITES_PER_WINDOW = 120;
/** Rolling window (ms) for per-session `river-pilot.state` write rate limiting. */
export const PAGE_STATE_WRITE_WINDOW_MS = 1_000;
/** Maximum `river-pilot.state.get` requests accepted per preview session within `PAGE_STATE_READ_WINDOW_MS`. */
export const MAX_PAGE_STATE_READS_PER_WINDOW = 32;
/** Rolling window (ms) for per-session `river-pilot.state.get` read rate limiting. */
export const PAGE_STATE_READ_WINDOW_MS = 10_000;

const FORBIDDEN_STATE_KEYS = new Set(['__proto__', 'constructor', 'prototype']);
const INVALID = Symbol('invalid-page-state');
const utf8 = new TextEncoder();

export interface PageStateScope {
  threadId: string;
  /** The file's host; `null` for this machine. */
  host: string | null;
  /** File path (symlinks resolved on its host when opened from disk; normalized by `canonicalPagePath`). */
  path: string;
}

export interface ValidatedPageState {
  state: unknown;
  serialized: string;
  bytes: number;
}

export type ParsedPageStateMessage =
  | { type: 'river-pilot.state.get' }
  | { type: 'river-pilot.state'; clear: true }
  | ({ type: 'river-pilot.state'; clear: false } & ValidatedPageState);

export interface PersistedPageStateEntry extends PageStateScope {
  pageId: string;
  state: unknown;
  updatedAt: number;
}

interface StoredPageStateEntry extends PageStateScope {
  pageId: string;
  state: unknown;
  serialized: string;
  bytes: number;
  updatedAt: number;
}

interface PersistedPageStatePayload {
  version: typeof PAGE_STATE_SCHEMA_VERSION;
  entries: PersistedPageStateEntry[];
}

export interface PageStateStoreOptions {
  /** Backing storage; defaults to `window.localStorage` when available, or `null` for memory-only. */
  storage?: GrantStorage | null;
  /** Maximum entries retained before LRU eviction; defaults to `MAX_PAGE_STATE_ENTRIES`. */
  maxEntries?: number;
  /** Maximum total UTF-8 bytes of serialized state across all entries; defaults to `MAX_PAGE_STATE_TOTAL_BYTES`. */
  maxTotalBytes?: number;
  /** Clock for `updatedAt` timestamps; defaults to `Date.now`. */
  now?: () => number;
  /** Coalescing delay (ms) for flushing writes to `localStorage`; defaults to `PAGE_STATE_FLUSH_MS`. */
  flushMs?: number;
}

function normalizeIdentityText(text: string): string {
  return text.replace(/\s+/g, ' ').trim();
}

function hasControlChars(text: string): boolean {
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i);
    if (code < 0x20 || code === 0x7f) return true;
  }
  return false;
}

function fnv1a64Hex(text: string): string {
  let hash = 0xcbf29ce484222325n;
  const prime = 0x100000001b3n;
  const mask = 0xffffffffffffffffn;
  for (const byte of utf8.encode(text)) {
    hash ^= BigInt(byte);
    hash = (hash * prime) & mask;
  }
  return hash.toString(16).padStart(16, '0');
}

/**
 * Extracts a read-only page identity from `<head>` without mutating the HTML
 * or executing scripts:
 * 1. Explicit `<meta name="river-pilot-state-id" content="...">` -> `id:<content>`
 * 2. Fallback `<title>...</title>` in `<head>` -> `title:<title>` (or `title-hash:<hex>` if > 256 UTF-8 bytes)
 * 3. Neither present -> `""`
 */
export function extractPageIdentity(html: string): string {
  if (!html || !html.trim()) return '';
  if (typeof DOMParser === 'undefined') return '';
  const doc = new DOMParser().parseFromString(html, 'text/html');
  const head = doc.head;
  if (!head) return '';
  for (const meta of head.querySelectorAll('meta[name]')) {
    if (meta.getAttribute('name')?.trim().toLowerCase() !== 'river-pilot-state-id') continue;
    const content = normalizeIdentityText(meta.getAttribute('content') ?? '');
    if (!content || hasControlChars(content) || utf8Bytes(content) > MAX_PAGE_STATE_ID_BYTES) {
      continue;
    }
    return `id:${content}`;
  }
  const rawTitle = head.querySelector('title')?.textContent ?? '';
  const title = normalizeIdentityText(rawTitle);
  if (!title || hasControlChars(title)) return '';
  if (utf8Bytes(title) <= MAX_PAGE_STATE_TITLE_BYTES) return `title:${title}`;
  return `title-hash:${fnv1a64Hex(title)}`;
}

/**
 * Validates and clones a JSON-serializable state value within strict byte,
 * depth, key, node, and prototype-safety bounds before calling `JSON.stringify`.
 */
export function validatePageStateValue(raw: unknown): ValidatedPageState | null {
  if (raw === null || raw === undefined) return null;
  let nodes = 0;
  let keys = 0;
  let approxBytes = 0;
  const ancestors = new Set<object>();

  const clone = (value: unknown, depth: number): unknown => {
    nodes += 1;
    if (nodes > MAX_PAGE_STATE_NODES) return INVALID;
    if (value === null) {
      approxBytes += 4;
      return approxBytes > MAX_PAGE_STATE_BYTES ? INVALID : null;
    }
    const kind = typeof value;
    if (kind === 'boolean') {
      approxBytes += value ? 4 : 5;
      return approxBytes > MAX_PAGE_STATE_BYTES ? INVALID : value;
    }
    if (kind === 'number') {
      if (!Number.isFinite(value)) return INVALID;
      approxBytes += 1;
      if (approxBytes > MAX_PAGE_STATE_BYTES) return INVALID;
      return Object.is(value, -0) ? 0 : value;
    }
    if (kind === 'string') {
      const str = value as string;
      if (str.length > MAX_PAGE_STATE_BYTES) return INVALID;
      approxBytes += str.length + 2;
      return approxBytes > MAX_PAGE_STATE_BYTES ? INVALID : str;
    }
    if (kind !== 'object') return INVALID;
    if (depth + 1 > MAX_PAGE_STATE_DEPTH) return INVALID;
    const obj = value as object;
    if (ancestors.has(obj)) return INVALID;

    if (Array.isArray(obj)) {
      if (obj.length > MAX_PAGE_STATE_NODES - nodes) return INVALID;
      approxBytes += 2;
      if (approxBytes > MAX_PAGE_STATE_BYTES) return INVALID;
      ancestors.add(obj);
      const out: unknown[] = [];
      for (let i = 0; i < obj.length; i++) {
        if (!Object.prototype.hasOwnProperty.call(obj, i)) {
          ancestors.delete(obj);
          return INVALID;
        }
        const item = clone(obj[i], depth + 1);
        if (item === INVALID) {
          ancestors.delete(obj);
          return INVALID;
        }
        out.push(item);
      }
      ancestors.delete(obj);
      return out;
    }

    if (!isPlainObject(obj)) return INVALID;
    const ownKeys = Object.keys(obj);
    keys += ownKeys.length;
    if (keys > MAX_PAGE_STATE_KEYS) return INVALID;
    if (ownKeys.length > MAX_PAGE_STATE_NODES - nodes) return INVALID;
    approxBytes += 2;
    if (approxBytes > MAX_PAGE_STATE_BYTES) return INVALID;

    ancestors.add(obj);
    const out: Record<string, unknown> = {};
    for (const key of ownKeys) {
      if (FORBIDDEN_STATE_KEYS.has(key)) {
        ancestors.delete(obj);
        return INVALID;
      }
      if (key.length > MAX_PAGE_STATE_BYTES) {
        ancestors.delete(obj);
        return INVALID;
      }
      approxBytes += key.length + 3;
      if (approxBytes > MAX_PAGE_STATE_BYTES) {
        ancestors.delete(obj);
        return INVALID;
      }
      const child = clone(obj[key], depth + 1);
      if (child === INVALID) {
        ancestors.delete(obj);
        return INVALID;
      }
      Object.defineProperty(out, key, {
        value: child,
        enumerable: true,
        writable: true,
        configurable: true,
      });
    }
    ancestors.delete(obj);
    return out;
  };

  let cloned: unknown;
  try {
    cloned = clone(raw, 0);
  } catch {
    return null;
  }
  if (cloned === INVALID) return null;

  let serialized: string;
  try {
    serialized = JSON.stringify(cloned);
  } catch {
    return null;
  }
  if (typeof serialized !== 'string') return null;
  const bytes = utf8Bytes(serialized);
  if (bytes > MAX_PAGE_STATE_BYTES) return null;
  return { state: cloned, serialized, bytes };
}

/**
 * Validates an untrusted `postMessage` payload for the page-state channel.
 * Accepts only `river-pilot.state.get` and `river-pilot.state` with strict
 * own-key allowlists and bounded JSON validation.
 */
export function parsePageStateMessage(raw: unknown): ParsedPageStateMessage | null {
  if (!isPlainObject(raw)) return null;
  const ownKeys = Object.keys(raw);
  for (const key of ownKeys) {
    if (FORBIDDEN_STATE_KEYS.has(key)) return null;
  }
  const type = raw.type;
  if (type === 'river-pilot.state.get') {
    return ownKeys.length === 1 ? { type: 'river-pilot.state.get' } : null;
  }
  if (type === 'river-pilot.state') {
    for (const key of ownKeys) {
      if (key !== 'type' && key !== 'state') return null;
    }
    if (
      !Object.prototype.hasOwnProperty.call(raw, 'state') ||
      raw.state === undefined ||
      raw.state === null
    ) {
      return { type: 'river-pilot.state', clear: true };
    }
    const validated = validatePageStateValue(raw.state);
    if (!validated) return null;
    return { type: 'river-pilot.state', clear: false, ...validated };
  }
  return null;
}

/** Rolling-window rate limiter protecting the host window against message floods. */
export class RollingRateLimiter {
  private timestamps: number[] = [];

  constructor(
    private readonly maxCount: number,
    private readonly windowMs: number,
  ) {}

  reset(): void {
    this.timestamps = [];
  }

  allow(now = Date.now()): boolean {
    const cutoff = now - this.windowMs;
    let drop = 0;
    while (drop < this.timestamps.length && this.timestamps[drop] <= cutoff) drop++;
    if (drop > 0) this.timestamps.splice(0, drop);
    if (this.timestamps.length >= this.maxCount) return false;
    this.timestamps.push(now);
    return true;
  }
}

const normalizeHost = (host: string | null): string | null => (host ? host : null);

const canonicalScope = (scope: PageStateScope): PageStateScope => ({
  threadId: scope.threadId,
  host: normalizeHost(scope.host),
  path: canonicalPagePath(scope.path),
});

const scopeKey = (scope: PageStateScope): string => {
  const canonical = canonicalScope(scope);
  return JSON.stringify([canonical.threadId, canonical.host, canonical.path]);
};

function defaultStorage(): GrantStorage | null {
  try {
    return typeof localStorage === 'undefined' ? null : localStorage;
  } catch {
    return null;
  }
}

function parsePersistedEntries(raw: string | null): StoredPageStateEntry[] {
  if (!raw) return [];
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw) as unknown;
  } catch {
    return [];
  }
  if (!isPlainObject(parsed)) return [];
  if (Object.keys(parsed).some((key) => FORBIDDEN_STATE_KEYS.has(key))) return [];
  if (parsed.version !== PAGE_STATE_SCHEMA_VERSION || !Array.isArray(parsed.entries)) return [];
  const loaded: StoredPageStateEntry[] = [];
  for (const item of parsed.entries) {
    if (!isPlainObject(item)) continue;
    if (Object.keys(item).some((key) => FORBIDDEN_STATE_KEYS.has(key))) continue;
    const { threadId, host, path, pageId, state, updatedAt } = item;
    if (typeof threadId !== 'string' || !threadId) continue;
    if (host !== null && typeof host !== 'string') continue;
    if (typeof path !== 'string' || !path) continue;
    if (typeof pageId !== 'string' || pageId.length > 512) continue;
    if (state === null || state === undefined) continue;
    const canonical = canonicalScope({ threadId, host, path });
    if (!canonical.path) continue;
    const validated = validatePageStateValue(state);
    if (!validated) continue;
    loaded.push({
      ...canonical,
      pageId,
      state: validated.state,
      serialized: validated.serialized,
      bytes: validated.bytes,
      updatedAt: typeof updatedAt === 'number' && Number.isFinite(updatedAt) ? updatedAt : 0,
    });
  }
  return loaded;
}

/**
 * Persistent bounded-LRU store for per-`(threadId, host, canonicalPath)` HTML
 * preview view state, tagged with each page's read-only `pageId` so overwriting
 * a path with a different page never leaks or clobbers state.
 */
export function createPageStateStore(options: PageStateStoreOptions = {}) {
  const maxEntries = Math.max(0, options.maxEntries ?? MAX_PAGE_STATE_ENTRIES);
  const maxTotalBytes = Math.max(0, options.maxTotalBytes ?? MAX_PAGE_STATE_TOTAL_BYTES);
  const now = options.now ?? Date.now;
  const flushMs = Math.max(0, options.flushMs ?? PAGE_STATE_FLUSH_MS);
  const resolveStorage = (): GrantStorage | null =>
    options.storage === undefined ? defaultStorage() : options.storage;

  // Ordered oldest -> most-recently-used for O(1) LRU updates and eviction.
  const entries = new Map<string, StoredPageStateEntry>();
  let totalBytes = 0;
  let newestKey: string | null = null;

  let dirty = false;
  let flushTimer: ReturnType<typeof setTimeout> | null = null;

  // Fail-closed markers for deletions that could not be written to storage,
  // ensuring a later `reload()` in this session never resurrects deleted state.
  const unsavedDeletes = new Set<string>();
  const unsavedDeletedThreads = new Set<string>();
  let unsavedClear = false;

  // Persisted `scopeKey -> pageId` map and thread IDs known to be present in
  // the last observed durable storage snapshot, plus whether storage contents
  // are unknown because `getItem` failed. Prevents deletions and identity
  // replacements from skipping fail-closed persistence or tombstoning when an
  // entry was evicted only in memory (unflushed LRU) or unread.
  const persistedPageIds = new Map<string, string>();
  const persistedThreads = new Set<string>();
  let storageUncertain = false;

  const setPersistedSnapshot = (list: Iterable<StoredPageStateEntry>) => {
    persistedPageIds.clear();
    persistedThreads.clear();
    for (const entry of list) {
      persistedPageIds.set(scopeKey(entry), entry.pageId);
      persistedThreads.add(entry.threadId);
    }
    storageUncertain = false;
  };

  const hasPersistedMismatch = (key: string, pageId: string): boolean => {
    if (storageUncertain) return true;
    const persistedPageId = persistedPageIds.get(key);
    return persistedPageId !== undefined && persistedPageId !== pageId;
  };

  const hasUnsavedDeletes = () =>
    unsavedClear || unsavedDeletes.size > 0 || unsavedDeletedThreads.size > 0;

  const clearUnsavedDeletes = () => {
    unsavedClear = false;
    unsavedDeletes.clear();
    unsavedDeletedThreads.clear();
  };

  const clearFlushTimer = () => {
    if (flushTimer !== null) {
      clearTimeout(flushTimer);
      flushTimer = null;
    }
  };

  const syncNewestKey = () => {
    newestKey = null;
    for (const key of entries.keys()) newestKey = key;
  };

  const removeKey = (key: string): boolean => {
    const existing = entries.get(key);
    if (!existing) return false;
    entries.delete(key);
    totalBytes -= existing.bytes;
    return true;
  };

  const trim = () => {
    while (entries.size > maxEntries || totalBytes > maxTotalBytes) {
      const oldest = entries.keys().next().value;
      if (oldest === undefined) break;
      removeKey(oldest);
    }
    syncNewestKey();
  };

  const applyUnsavedDeletes = () => {
    if (unsavedClear) {
      entries.clear();
      totalBytes = 0;
      newestKey = null;
      return;
    }
    if (unsavedDeletedThreads.size > 0) {
      for (const [key, entry] of [...entries]) {
        if (unsavedDeletedThreads.has(entry.threadId)) removeKey(key);
      }
    }
    for (const key of unsavedDeletes) removeKey(key);
    trim();
  };

  const loadFromStorage = () => {
    clearFlushTimer();
    dirty = false;
    entries.clear();
    totalBytes = 0;
    newestKey = null;
    const storage = resolveStorage();
    if (!storage || maxEntries === 0 || maxTotalBytes === 0) {
      persistedPageIds.clear();
      persistedThreads.clear();
      storageUncertain = false;
      applyUnsavedDeletes();
      return;
    }
    let raw: string | null;
    try {
      raw = storage.getItem(PAGE_STATE_KEY);
    } catch {
      storageUncertain = true;
      applyUnsavedDeletes();
      return;
    }
    const parsed = parsePersistedEntries(raw);
    setPersistedSnapshot(parsed);
    for (const entry of parsed) {
      if (entry.bytes > maxTotalBytes) continue;
      const key = scopeKey(entry);
      removeKey(key);
      entries.set(key, entry);
      totalBytes += entry.bytes;
    }
    trim();
    applyUnsavedDeletes();
  };

  const tryWriteEntries = (storage: GrantStorage, list: StoredPageStateEntry[]): boolean => {
    try {
      if (list.length === 0) {
        storage.removeItem(PAGE_STATE_KEY);
        return true;
      }
      const payload: PersistedPageStatePayload = {
        version: PAGE_STATE_SCHEMA_VERSION,
        entries: list.map(({ threadId, host, path, pageId, state, updatedAt }) => ({
          threadId,
          host,
          path,
          pageId,
          state,
          updatedAt,
        })),
      };
      storage.setItem(PAGE_STATE_KEY, JSON.stringify(payload));
      return true;
    } catch {
      return false;
    }
  };

  const replaceInMemoryWith = (kept: StoredPageStateEntry[]) => {
    entries.clear();
    totalBytes = 0;
    for (const entry of kept) {
      const key = scopeKey(entry);
      entries.set(key, entry);
      totalBytes += entry.bytes;
    }
    syncNewestKey();
  };

  const persistNow = (destructive: boolean): boolean => {
    clearFlushTimer();
    const storage = resolveStorage();
    if (!storage) return false;
    const list = [...entries.values()];
    if (tryWriteEntries(storage, list)) {
      setPersistedSnapshot(list);
      dirty = false;
      clearUnsavedDeletes();
      return true;
    }
    // Progressive LRU eviction under storage quota pressure (e.g. QuotaExceededError):
    // drop oldest halves until the newest active entries fit.
    let kept = list;
    while (kept.length > 1) {
      const nextCount = Math.floor(kept.length / 2);
      kept = kept.slice(kept.length - nextCount);
      if (tryWriteEntries(storage, kept)) {
        replaceInMemoryWith(kept);
        setPersistedSnapshot(kept);
        dirty = false;
        clearUnsavedDeletes();
        return true;
      }
    }
    if (destructive) {
      // Fail closed on delete / thread deletion / page mismatch eviction / clear:
      // remove the stale key so deleted state can never resurrect after restart.
      try {
        storage.removeItem(PAGE_STATE_KEY);
        setPersistedSnapshot([]);
        dirty = false;
        clearUnsavedDeletes();
        return true;
      } catch {
        return false;
      }
    }
    return false;
  };

  const scheduleFlush = () => {
    if (!resolveStorage() || flushTimer !== null) return;
    flushTimer = setTimeout(() => {
      flushTimer = null;
      if (dirty || hasUnsavedDeletes()) persistNow(hasUnsavedDeletes());
    }, flushMs);
  };

  const setValidated = (
    scope: PageStateScope,
    pageId: string,
    validated: ValidatedPageState,
  ): boolean => {
    const canonical = canonicalScope(scope);
    if (!canonical.threadId || !canonical.path) return false;
    if (maxEntries === 0 || validated.bytes > maxTotalBytes) return false;
    const key = scopeKey(canonical);
    const existing = entries.get(key);
    if (existing && existing.pageId === pageId && existing.serialized === validated.serialized) {
      if (key !== newestKey) {
        entries.delete(key);
        entries.set(key, existing);
        newestKey = key;
        dirty = true;
        scheduleFlush();
      }
      return true;
    }
    const replacingDifferentPage =
      (existing !== undefined && existing.pageId !== pageId) || hasPersistedMismatch(key, pageId);
    removeKey(key);
    entries.set(key, {
      ...canonical,
      pageId,
      state: validated.state,
      serialized: validated.serialized,
      bytes: validated.bytes,
      updatedAt: now(),
    });
    totalBytes += validated.bytes;
    trim();
    dirty = true;
    // Replacing an entry belonging to a different page identity is a
    // destructive eviction of the prior page's persisted state: persist fail-
    // closed immediately and record a key tombstone if storage refuses writes.
    // Never clear pending deletion tombstones until `persistNow` durably writes
    // or removes `PAGE_STATE_KEY`.
    if (replacingDifferentPage) {
      if (!persistNow(true)) unsavedDeletes.add(key);
    } else {
      scheduleFlush();
    }
    return true;
  };

  const removeScope = (scope: PageStateScope): boolean => {
    const canonical = canonicalScope(scope);
    if (!canonical.threadId || !canonical.path) return true;
    const key = scopeKey(canonical);
    const removed = removeKey(key);
    const maybePersisted = storageUncertain || persistedPageIds.has(key) || unsavedDeletes.has(key);
    if (!removed && !maybePersisted) return true;
    if (removed) syncNewestKey();
    const persisted = persistNow(true);
    if (!persisted) unsavedDeletes.add(key);
    return persisted;
  };

  loadFromStorage();

  return {
    /**
     * Reads saved state for `scope` when `pageId` matches; returns `undefined`
     * if none exists. If an entry exists for `scope` with a different `pageId`,
     * evicts it immediately so a different page at the same path never inherits
     * prior state.
     */
    get(scope: PageStateScope, pageId: string): unknown | undefined {
      const canonical = canonicalScope(scope);
      if (!canonical.threadId || !canonical.path) return undefined;
      const key = scopeKey(canonical);
      const existing = entries.get(key);
      if (!existing) {
        if (hasPersistedMismatch(key, pageId)) removeScope(canonical);
        return undefined;
      }
      if (existing.pageId !== pageId) {
        removeScope(canonical);
        return undefined;
      }
      if (key !== newestKey) {
        entries.delete(key);
        entries.set(key, existing);
        newestKey = key;
        dirty = true;
        scheduleFlush();
      }
      return JSON.parse(existing.serialized) as unknown;
    },

    /**
     * Drops any stored state at `scope` whose `pageId` differs from the loaded
     * page's `pageId` (even when the replacement page never requests state).
     */
    reconcilePage(scope: PageStateScope, pageId: string): boolean {
      const canonical = canonicalScope(scope);
      if (!canonical.threadId || !canonical.path) return false;
      const key = scopeKey(canonical);
      const existing = entries.get(key);
      if (existing) {
        if (existing.pageId === pageId) return false;
        removeScope(canonical);
        return true;
      }
      if (!hasPersistedMismatch(key, pageId)) return false;
      removeScope(canonical);
      return true;
    },

    /** Validates and stores `state` in memory immediately and schedules coalesced persistence. */
    set(scope: PageStateScope, pageId: string, state: unknown): boolean {
      const validated = validatePageStateValue(state);
      if (!validated) return false;
      return setValidated(scope, pageId, validated);
    },

    /** Stores an already-validated `ValidatedPageState` (avoids double validation from `parsePageStateMessage`). */
    setValidated(scope: PageStateScope, pageId: string, validated: ValidatedPageState): boolean {
      return setValidated(scope, pageId, validated);
    },

    /** Deletes any stored state for `scope` and persists the removal immediately. */
    delete(scope: PageStateScope): boolean {
      return removeScope(scope);
    },

    /** Prunes every stored state entry belonging to a permanently deleted thread. */
    deleteThread(threadId: string): boolean {
      if (!threadId) return true;
      let removed = false;
      for (const [key, entry] of [...entries]) {
        if (entry.threadId === threadId) {
          removeKey(key);
          unsavedDeletes.delete(key);
          removed = true;
        }
      }
      const maybePersisted =
        storageUncertain || persistedThreads.has(threadId) || unsavedDeletedThreads.has(threadId);
      if (!removed && !maybePersisted) return true;
      if (removed) syncNewestKey();
      const persisted = persistNow(true);
      if (!persisted) unsavedDeletedThreads.add(threadId);
      return persisted;
    },

    /** Flushes any coalesced dirty writes or pending deletions to backing storage. */
    flush(): boolean {
      clearFlushTimer();
      if (!dirty && !hasUnsavedDeletes()) return true;
      return persistNow(hasUnsavedDeletes());
    },

    /** Re-hydrates from backing storage while preserving fail-closed unsaved deletions. */
    reload(): void {
      loadFromStorage();
    },

    /** Clears every entry in memory and storage. */
    clear(): boolean {
      clearFlushTimer();
      dirty = false;
      entries.clear();
      totalBytes = 0;
      newestKey = null;
      const persisted = persistNow(true);
      if (!persisted) {
        unsavedDeletes.clear();
        unsavedDeletedThreads.clear();
        unsavedClear = true;
      } else {
        clearUnsavedDeletes();
      }
      return persisted;
    },

    /** Current entry count and total serialized state bytes retained in memory. */
    stats(): { entries: number; bytes: number } {
      return { entries: entries.size, bytes: totalBytes };
    },
  };
}

export type PageStateStore = ReturnType<typeof createPageStateStore>;

const defaultPageState = createPageStateStore();

if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
  window.addEventListener('storage', (event) => {
    if (event.key === PAGE_STATE_KEY || event.key === null) defaultPageState.reload();
  });
  const flushOnLeave = () => {
    defaultPageState.flush();
  };
  window.addEventListener('pagehide', flushOnLeave);
  window.addEventListener('beforeunload', flushOnLeave);
}

export function getPageState(scope: PageStateScope, pageId: string): unknown | undefined {
  return defaultPageState.get(scope, pageId);
}

export function setPageState(scope: PageStateScope, pageId: string, state: unknown): boolean {
  return defaultPageState.set(scope, pageId, state);
}

export function setValidatedPageState(
  scope: PageStateScope,
  pageId: string,
  validated: ValidatedPageState,
): boolean {
  return defaultPageState.setValidated(scope, pageId, validated);
}

export function deletePageState(scope: PageStateScope): boolean {
  return defaultPageState.delete(scope);
}

export function reconcilePageState(scope: PageStateScope, pageId: string): boolean {
  return defaultPageState.reconcilePage(scope, pageId);
}

export function deleteThreadPageState(threadId: string): boolean {
  return defaultPageState.deleteThread(threadId);
}

export function flushPageState(): boolean {
  return defaultPageState.flush();
}

export function reloadPageState(): void {
  defaultPageState.reload();
}

export function clearPageState(): boolean {
  return defaultPageState.clear();
}

export function pageStateStats(): { entries: number; bytes: number } {
  return defaultPageState.stats();
}
