/**
 * Validation, rate limiting, and formatting helpers for messages posted from
 * an interactive `river-pilot-page:` iframe via `parent.postMessage`. The SHA-256 a
 * reply names comes from the host (`page_preview_open`), of the exact bytes
 * the preview session serves.
 */

import { isLocalAbsolutePath, isWindowsAbsolutePath } from './workspace';

export const MAX_PAGE_REPLY_TEXT_CHARS = 2_000;
export const MAX_PAGE_REPLY_TEXT_BYTES = 6_000;
export const MAX_PAGE_REPLY_DATA_BYTES = 8_192;
export const MAX_PAGE_REPLY_DATA_DEPTH = 8;
export const MAX_EXPLAIN_QUESTIONS = 24;
export const MAX_EXPLAIN_QUESTION_CHARS = 500;
export const MAX_EXPLAIN_QUESTION_BYTES = 2_000;
export const MAX_PAGE_NONCE_CHARS = 64;
export const MAX_PAGE_OPEN_URL_BYTES = 8_192;
export const MAX_PAGE_REPLIES_PER_MINUTE = 5;
export const RATE_LIMIT_WINDOW_MS = 60_000;
/** The longest a page message may follow the gesture that authorizes it. */
export const GESTURE_GRANT_MS = 1_500;
/** How long a page message waits for the report of the gesture it follows. */
export const GESTURE_REPORT_WAIT_MS = 750;
/**
 * How far a page message may seem to precede its gesture: the two clocks are
 * one process's, read in different documents, and a page listener on `window`
 * runs a moment before the isolated world's on `document`.
 */
export const GESTURE_CLOCK_SLACK_MS = 5;
/** Unclaimed gestures and waiting messages kept per preview. */
const GESTURE_QUEUE = 4;

export type PageReplyAction = 'send' | 'ignore' | 'explain';

export type ParsedPageMessage =
  | {
      type: 'river-pilot.reply';
      text: string;
      data?: unknown;
      action?: PageReplyAction;
      nonce?: string;
    }
  | {
      type: 'river-pilot.explain';
      questions: string[];
      text?: string;
      nonce?: string;
      cardId?: string;
      cardFp?: string;
    }
  | { type: 'river-pilot.open'; url: string };

const PAGE_REPLY_ACTIONS = new Set<PageReplyAction>(['send', 'ignore', 'explain']);

/** Daemon capability advertising canonicalized `FileDocument.path` values. */
export const CANONICAL_DOCUMENT_PATHS_CAPABILITY = 'canonical_document_paths';

const utf8 = new TextEncoder();

function utf8Bytes(text: string): number {
  return utf8.encode(text).length;
}

function jsonDepth(value: unknown, depth: number): number {
  if (depth > MAX_PAGE_REPLY_DATA_DEPTH) return depth;
  if (Array.isArray(value)) {
    let deepest = depth + 1;
    for (const item of value) {
      const child = jsonDepth(item, depth + 1);
      if (child > deepest) deepest = child;
      if (deepest > MAX_PAGE_REPLY_DATA_DEPTH) return deepest;
    }
    return deepest;
  }
  if (value !== null && typeof value === 'object') {
    let deepest = depth + 1;
    for (const key of Object.keys(value)) {
      const child = jsonDepth((value as Record<string, unknown>)[key], depth + 1);
      if (child > deepest) deepest = child;
      if (deepest > MAX_PAGE_REPLY_DATA_DEPTH) return deepest;
    }
    return deepest;
  }
  return depth;
}

export function isPlainObject(value: unknown): value is Record<string, unknown> {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) return false;
  const proto = Object.getPrototypeOf(value) as unknown;
  return proto === Object.prototype || proto === null;
}

/**
 * Validates an untrusted `postMessage` payload from a `river-pilot-page:` iframe.
 * Rejects extra keys, prototype-polluted objects, oversized text/data, deep
 * nesting, and non-JSON values.
 */
function parseOptionalNonce(
  raw: Record<string, unknown>,
): { ok: true; nonce?: string } | { ok: false } {
  if (!Object.prototype.hasOwnProperty.call(raw, 'nonce') || raw.nonce === undefined) {
    return { ok: true };
  }
  if (typeof raw.nonce !== 'string') return { ok: false };
  const trimmed = raw.nonce.trim();
  if (
    !trimmed ||
    trimmed.length > MAX_PAGE_NONCE_CHARS ||
    utf8Bytes(trimmed) > MAX_PAGE_NONCE_CHARS
  ) {
    return { ok: false };
  }
  return { ok: true, nonce: trimmed };
}

export function parsePageMessage(raw: unknown): ParsedPageMessage | null {
  if (!isPlainObject(raw)) return null;
  const keys = Object.keys(raw);
  const type = raw.type;
  if (type === 'river-pilot.reply') {
    for (const key of keys) {
      if (key !== 'type' && key !== 'text' && key !== 'data' && key !== 'action' && key !== 'nonce')
        return null;
    }
    if (typeof raw.text !== 'string') return null;
    const text = raw.text.trim();
    if (!text) return null;
    if ([...text].length > MAX_PAGE_REPLY_TEXT_CHARS) return null;
    if (utf8Bytes(text) > MAX_PAGE_REPLY_TEXT_BYTES) return null;
    let action: PageReplyAction | undefined;
    if (Object.prototype.hasOwnProperty.call(raw, 'action') && raw.action !== undefined) {
      if (typeof raw.action !== 'string' || !PAGE_REPLY_ACTIONS.has(raw.action as PageReplyAction))
        return null;
      action = raw.action as PageReplyAction;
    }
    const nonceResult = parseOptionalNonce(raw);
    if (!nonceResult.ok) return null;
    if (!Object.prototype.hasOwnProperty.call(raw, 'data') || raw.data === undefined) {
      return {
        type: 'river-pilot.reply',
        text,
        ...(action ? { action } : {}),
        ...(nonceResult.nonce ? { nonce: nonceResult.nonce } : {}),
      };
    }
    let serialized: string;
    let parsed: unknown;
    try {
      serialized = JSON.stringify(raw.data);
      if (typeof serialized !== 'string') return null;
      if (utf8Bytes(serialized) > MAX_PAGE_REPLY_DATA_BYTES) return null;
      parsed = JSON.parse(serialized) as unknown;
      if (JSON.stringify(parsed) !== serialized) return null;
    } catch {
      return null;
    }
    if (jsonDepth(parsed, 0) > MAX_PAGE_REPLY_DATA_DEPTH) return null;
    return {
      type: 'river-pilot.reply',
      text,
      data: parsed,
      ...(action ? { action } : {}),
      ...(nonceResult.nonce ? { nonce: nonceResult.nonce } : {}),
    };
  }
  if (type === 'river-pilot.explain') {
    for (const key of keys) {
      if (
        key !== 'type' &&
        key !== 'questions' &&
        key !== 'text' &&
        key !== 'nonce' &&
        key !== 'cardId' &&
        key !== 'cardFp'
      ) {
        return null;
      }
    }
    if (!Array.isArray(raw.questions) || raw.questions.length === 0) return null;
    if (raw.questions.length > MAX_EXPLAIN_QUESTIONS) return null;
    const questions: string[] = [];
    for (const item of raw.questions) {
      if (typeof item !== 'string') return null;
      const trimmed = item.trim();
      if (!trimmed) continue;
      if (
        [...trimmed].length > MAX_EXPLAIN_QUESTION_CHARS ||
        utf8Bytes(trimmed) > MAX_EXPLAIN_QUESTION_BYTES
      ) {
        return null;
      }
      questions.push(trimmed);
    }
    if (!questions.length) return null;
    const nonceResult = parseOptionalNonce(raw);
    if (!nonceResult.ok) return null;
    let text: string | undefined;
    if (Object.prototype.hasOwnProperty.call(raw, 'text') && raw.text !== undefined) {
      if (typeof raw.text !== 'string') return null;
      const trimmed = raw.text.trim();
      if (
        [...trimmed].length > MAX_PAGE_REPLY_TEXT_CHARS ||
        utf8Bytes(trimmed) > MAX_PAGE_REPLY_TEXT_BYTES
      ) {
        return null;
      }
      if (trimmed) text = trimmed;
    }
    const cardId =
      typeof raw.cardId === 'string' && raw.cardId.trim().length > 0 && raw.cardId.length <= 128
        ? raw.cardId.trim()
        : undefined;
    const cardFp =
      typeof raw.cardFp === 'string' && raw.cardFp.trim().length > 0 && raw.cardFp.length <= 64
        ? raw.cardFp.trim()
        : undefined;
    return {
      type: 'river-pilot.explain',
      questions,
      ...(text ? { text } : {}),
      ...(nonceResult.nonce ? { nonce: nonceResult.nonce } : {}),
      ...(cardId ? { cardId } : {}),
      ...(cardFp ? { cardFp } : {}),
    };
  }
  if (type === 'river-pilot.open') {
    if (keys.length !== 2 || !keys.includes('url')) return null;
    if (typeof raw.url !== 'string') return null;
    const url = raw.url.trim();
    if (!url || utf8Bytes(url) > MAX_PAGE_OPEN_URL_BYTES) return null;
    return { type: 'river-pilot.open', url };
  }
  return null;
}

function truncateWithinPageReplyLimits(text: string): string {
  const chars = [...text];
  let end = Math.min(chars.length, MAX_PAGE_REPLY_TEXT_CHARS);
  let slice = chars.slice(0, end).join('');
  while (end > 0 && utf8Bytes(slice) > MAX_PAGE_REPLY_TEXT_BYTES) {
    end -= 1;
    slice = chars.slice(0, end).join('');
  }
  if (end < chars.length && end > 1) {
    slice = `${chars
      .slice(0, end - 1)
      .join('')
      .trimEnd()}…`;
    while (slice.length > 1 && utf8Bytes(slice) > MAX_PAGE_REPLY_TEXT_BYTES) {
      const reduced = [...slice];
      reduced.splice(reduced.length - 2, 1);
      slice = reduced.join('');
    }
  }
  return slice;
}

/**
 * Formats a `river-pilot.explain` payload into a bounded `PageReply` text and
 * structured `data` object matching `QuestionCard`'s Explain phrasing while
 * staying inside the daemon's untrusted-page boundary (preventing `@thread`
 * mention expansion).
 */
export function formatExplainReply(
  title: string,
  questions: readonly string[],
  extraText?: string,
  meta?: { cardId?: string; cardFp?: string },
): {
  text: string;
  data: { action: 'explain'; questions: string[]; cardId?: string; cardFp?: string };
} {
  const [these, them] =
    questions.length > 1 ? ['these questions', 'them'] : ['this question', 'it'];
  const quoted = questions.map((question) => `> ${question.replace(/\n+/g, '\n> ')}`).join('\n\n');
  const cleanTitle = title.replace(/\s+/g, ' ').trim();
  const intro = cleanTitle
    ? `Give me more context on ${these} from "${cleanTitle}", and ask ${them} again if no longer open:`
    : `Give me more context on ${these}, and ask ${them} again if no longer open:`;
  const parts = [intro, quoted, extraText?.trim() || ''].filter(Boolean);
  const text = truncateWithinPageReplyLimits(parts.join('\n\n'));
  const cardMeta =
    meta?.cardId && meta.cardId.length <= 128
      ? {
          cardId: meta.cardId,
          ...(meta.cardFp && meta.cardFp.length <= 64 ? { cardFp: meta.cardFp } : {}),
        }
      : {};
  const boundedQuestions: string[] = [];
  for (const question of questions) {
    const candidate = [...boundedQuestions, question];
    if (
      utf8Bytes(JSON.stringify({ action: 'explain', ...cardMeta, questions: candidate })) >
      MAX_PAGE_REPLY_DATA_BYTES
    ) {
      break;
    }
    boundedQuestions.push(question);
  }
  return {
    text,
    data: { action: 'explain', ...cardMeta, questions: boundedQuestions },
  };
}

/** Rolling-window rate limiter for confirmed sends per preview document. */
export class PageRateLimiter {
  private readonly sent = new Map<string, number[]>();

  private active(key: string, now: number): number[] {
    const cutoff = now - RATE_LIMIT_WINDOW_MS;
    const active = (this.sent.get(key) ?? []).filter((timestamp) => timestamp > cutoff);
    if (active.length) this.sent.set(key, active);
    else this.sent.delete(key);
    return active;
  }

  canSend(key: string, now = Date.now()): boolean {
    return this.active(key, now).length < MAX_PAGE_REPLIES_PER_MINUTE;
  }

  /** When `key` may send again: `0` while it may now, else when its oldest send leaves the window. */
  retryAt(key: string, now = Date.now()): number {
    const active = this.active(key, now);
    return active.length < MAX_PAGE_REPLIES_PER_MINUTE ? 0 : active[0] + RATE_LIMIT_WINDOW_MS;
  }

  record(key: string, now = Date.now()): boolean {
    if (!this.canSend(key, now)) return false;
    const active = this.sent.get(key) ?? [];
    active.push(now);
    this.sent.set(key, active);
    return true;
  }
}

/**
 * Pairs page messages with the trusted gestures that authorize them, one each.
 *
 * The isolated world reports a gesture (`interact`) with the time it saw it;
 * that report travels by IPC and can arrive before or after a message the
 * page's handler posted for the same gesture. A message is taken only with a
 * gesture that happened before it arrived, within `GESTURE_GRANT_MS`, that no
 * other message took. So a click's second message, a timer's, or one posted
 * before a later click, never finds a gesture of its own; a quick second click
 * brings its own. A reset (replies off or on, the keyboard leaving the frame, a
 * new session) voids every gesture before it, even one whose report comes later.
 */
export class GestureGate<T> {
  /** When each unclaimed gesture happened. */
  private gestures: number[] = [];
  /** Messages waiting for their gesture's report, with when each arrived. */
  private waiting: { message: T; at: number }[] = [];
  /** When the gate was last reset: no gesture from before it authorizes anything. */
  private since = Number.NEGATIVE_INFINITY;

  /**
   * Forgets every gesture and waiting message, and refuses any gesture from
   * before `now` whose report is still on its way.
   */
  reset(now: number): void {
    this.gestures = [];
    this.waiting = [];
    this.since = Math.max(this.since, now);
  }

  private prune(now: number): void {
    this.gestures = this.gestures.filter((at) => now - at <= GESTURE_GRANT_MS);
    this.waiting = this.waiting.filter((entry) => now - entry.at <= GESTURE_REPORT_WAIT_MS);
  }

  /** Whether a gesture at `gesture` authorizes a message that arrived at `message`. */
  private static pairs(gesture: number, message: number): boolean {
    return gesture <= message + GESTURE_CLOCK_SLACK_MS && message - gesture <= GESTURE_GRANT_MS;
  }

  /** A page message arrived at `now`: it, if a gesture authorizes it now; else it waits. */
  message(message: T, now: number): T | null {
    this.prune(now);
    const index = this.gestures.findIndex((at) => GestureGate.pairs(at, now));
    if (index >= 0) {
      this.gestures.splice(index, 1);
      return message;
    }
    this.waiting.push({ message, at: now });
    if (this.waiting.length > GESTURE_QUEUE) this.waiting.shift();
    return null;
  }

  /** A trusted gesture at `at`, reported at `now`: the waiting message it authorizes, if any. */
  gesture(at: number, now: number): T | null {
    if (at < this.since) return null;
    this.prune(now);
    // The earliest message after it is its own; the rest wait for gestures of their own.
    const index = this.waiting.findIndex((entry) => GestureGate.pairs(at, entry.at));
    if (index >= 0) return this.waiting.splice(index, 1)[0].message;
    if (now - at > GESTURE_GRANT_MS) return null;
    this.gestures.push(at);
    if (this.gestures.length > GESTURE_QUEUE) this.gestures.shift();
    return null;
  }
}

/** `localStorage` key storing persisted HTML page-reply grants (`version: 1`). */
export const PAGE_GRANTS_KEY = 'river-pilot-page-grants';
/** Current schema version for the persisted page-reply grants JSON payload. */
export const PAGE_GRANTS_SCHEMA_VERSION = 1;
/** Maximum persisted `(threadId, host, path)` grants retained (LRU eviction). */
export const MAX_PAGE_GRANTS = 500;

/**
 * What the user answered a page asking to interact with chat (Always or
 * Never), for one thread and one file on its machine. Persisted in
 * `localStorage` under `PAGE_GRANTS_KEY` so answers survive thread switches,
 * app restarts, and file edits on disk until changed or revoked.
 */
export interface PageGrant {
  threadId: string;
  /** The file's host; `null` for this machine. */
  host: string | null;
  path: string;
}

/** Always: the page's replies go to the thread on each click. Never: they are ignored. */
export type PageDecision = 'always' | 'never';

export interface PersistedPageGrant extends PageGrant {
  decision: PageDecision;
  updatedAt: number;
}

interface PersistedPageGrantsPayload {
  version: typeof PAGE_GRANTS_SCHEMA_VERSION;
  grants: PersistedPageGrant[];
}

export type GrantStorage = Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>;

/** Delay before coalesced LRU read-recency updates flush to `localStorage`. */
const RECENCY_FLUSH_MS = 1_000;

export interface PageGrantStoreOptions {
  /** Backing storage; defaults to `window.localStorage` when available, or `null` for memory-only. */
  storage?: GrantStorage | null;
  /** Maximum entries retained before LRU eviction; defaults to `MAX_PAGE_GRANTS`. */
  maxEntries?: number;
  /** Clock for `updatedAt` timestamps; defaults to `Date.now`. */
  now?: () => number;
  /** Coalescing delay (ms) for flushing LRU read-recency updates; defaults to 1,000 ms. */
  recencyFlushMs?: number;
}

/** Prefix for synthetic Rich HTML brief identities (`brief:<id>`). */
export const BRIEF_PAGE_PREFIX = 'brief:';

/**
 * Returns the canonical synthetic identity (`brief:<id>`) for a persisted
 * Rich HTML brief, encoded so it can never contain path separators or collide
 * with any POSIX, Windows, or `<remote>:/...` workspace file path.
 */
export function briefPagePath(briefId: string): string {
  const trimmed = briefId.trim();
  if (!trimmed) return '';
  return `${BRIEF_PAGE_PREFIX}${encodeURIComponent(trimmed)}`;
}

/**
 * Whether `path` is a synthetic brief identity (`brief:<id>` without slashes),
 * distinct from POSIX (`/…`), Windows (`C:/…`, `\\…`), and remote (`box:/…`)
 * workspace file paths.
 */
export function isBriefPagePath(path: string): boolean {
  return (
    path.startsWith(BRIEF_PAGE_PREFIX) &&
    path.length > BRIEF_PAGE_PREFIX.length &&
    !path.includes('/') &&
    !path.includes('\\')
  );
}

/** Extracts the decoded brief ID from a synthetic `brief:<id>` page path, if it is one. */
export function briefIdFromPagePath(path: string): string | undefined {
  if (!isBriefPagePath(path)) return undefined;
  const raw = path.slice(BRIEF_PAGE_PREFIX.length);
  try {
    return decodeURIComponent(raw);
  } catch {
    return raw;
  }
}

/**
 * Normalizes a document path so equivalent spellings of the same file
 * (redundant slashes, `.` / `..` segments, trailing slash, and Windows
 * backslash/slash mixtures) map to one grant key. Preserves literal
 * backslashes in POSIX paths, preserves any legacy `<remote>:` prefix
 * (e.g. `box:/ws/a.html`), and preserves synthetic `brief:<id>` identities
 * verbatim without colliding with workspace paths.
 */
export function canonicalPagePath(path: string): string {
  if (!path) return '';
  if (isBriefPagePath(path)) return path;
  if (isWindowsAbsolutePath(path)) {
    let prefix: string;
    let rest = path;
    let minDepth = 0;
    const uncExt = /^\\\\\?\\UNC\\/i.exec(rest);
    if (uncExt) {
      prefix = '\\\\?\\UNC\\';
      rest = rest.slice(uncExt[0].length);
      minDepth = 2;
    } else if (rest.startsWith('\\\\?\\')) {
      const inner = rest.slice(4);
      if (/^[a-zA-Z]:[\\/]/.test(inner)) {
        prefix = `\\\\?\\${inner[0].toUpperCase()}:\\`;
        rest = inner.slice(3);
      } else {
        prefix = '\\\\?\\';
        rest = inner;
      }
    } else if (rest.startsWith('\\\\') || rest.startsWith('//')) {
      prefix = '\\\\';
      rest = rest.slice(2);
      minDepth = 2;
    } else {
      prefix = `${rest[0].toUpperCase()}:/`;
      rest = rest.slice(3);
    }
    const segments: string[] = [];
    for (const part of rest.split(/[\\/]/)) {
      if (!part || part === '.') continue;
      if (part === '..') {
        if (segments.length > minDepth) segments.pop();
        continue;
      }
      segments.push(part);
    }
    const sep = prefix.startsWith('\\\\') ? '\\' : '/';
    return `${prefix}${segments.join(sep)}`;
  }
  let prefix = '';
  let rest = path;
  if (!rest.startsWith('/')) {
    const colon = rest.indexOf(':');
    if (colon > 0 && rest[colon + 1] === '/') {
      prefix = rest.slice(0, colon + 1);
      rest = rest.slice(colon + 1);
    }
  }
  const absolute = rest.startsWith('/');
  const segments: string[] = [];
  for (const part of rest.split('/')) {
    if (!part || part === '.') continue;
    if (part === '..') {
      if (segments.length > 0 && segments[segments.length - 1] !== '..') {
        segments.pop();
      } else if (!absolute) {
        segments.push('..');
      }
      continue;
    }
    segments.push(part);
  }
  const normalized = segments.length
    ? (absolute ? '/' : '') + segments.join('/')
    : absolute
      ? '/'
      : '.';
  return `${prefix}${normalized}`;
}

const normalizeHost = (host: string | null): string | null => (host ? host : null);

const canonicalGrant = (grant: PageGrant): PageGrant => ({
  threadId: grant.threadId,
  host: normalizeHost(grant.host),
  path: canonicalPagePath(grant.path),
});

const grantKey = (grant: PageGrant): string => {
  const canonical = canonicalGrant(grant);
  return JSON.stringify([canonical.threadId, canonical.host, canonical.path]);
};

function defaultStorage(): GrantStorage | null {
  try {
    return typeof localStorage === 'undefined' ? null : localStorage;
  } catch {
    return null;
  }
}

function parsePersistedGrants(raw: string | null): PersistedPageGrant[] {
  if (!raw) return [];
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw) as unknown;
  } catch {
    return [];
  }
  if (!isPlainObject(parsed)) return [];
  if (parsed.version !== PAGE_GRANTS_SCHEMA_VERSION || !Array.isArray(parsed.grants)) return [];
  const entries: PersistedPageGrant[] = [];
  for (const item of parsed.grants) {
    if (!isPlainObject(item)) continue;
    const { threadId, host, path, decision, updatedAt } = item;
    if (typeof threadId !== 'string' || !threadId) continue;
    if (host !== null && typeof host !== 'string') continue;
    if (typeof path !== 'string' || !path) continue;
    if (decision !== 'always' && decision !== 'never') continue;
    const canonical = canonicalGrant({ threadId, host, path });
    if (!canonical.path) continue;
    entries.push({
      ...canonical,
      decision,
      updatedAt: typeof updatedAt === 'number' && Number.isFinite(updatedAt) ? updatedAt : 0,
    });
  }
  return entries;
}

type PendingRestriction = 'never' | 'revoked';
type PersistOutcome = 'saved' | 'cleared' | 'failed';

/**
 * Persistent bounded-LRU store for per-`(threadId, host, canonicalPath)` HTML
 * page-reply decisions (`Always` / `Never`), backed by versioned JSON in
 * `localStorage` with fail-closed persistence and safe fallback when storage is
 * unavailable, corrupt, or full.
 */
export function createPageGrantStore(options: PageGrantStoreOptions = {}) {
  const maxEntries = Math.max(0, options.maxEntries ?? MAX_PAGE_GRANTS);
  const now = options.now ?? Date.now;
  const recencyFlushMs = Math.max(0, options.recencyFlushMs ?? RECENCY_FLUSH_MS);
  const resolveStorage = (): GrantStorage | null =>
    options.storage === undefined ? defaultStorage() : options.storage;

  // Ordered oldest -> most-recently-used for O(1) LRU updates and eviction.
  const grants = new Map<string, PersistedPageGrant>();
  const grantListeners = new Set<() => void>();
  let grantVersion = 0;
  let newestKey: string | null = null;

  // Restrictive choices that could not be persisted (e.g. full/read-only storage),
  // kept so a later `reload()` never resurrects a stale persisted `always`.
  const unsavedRestrictions = new Map<string, PendingRestriction>();
  const unsavedRevokedThreads = new Set<string>();
  const unsavedAllows = new Set<string>();
  let unsavedClear = false;

  // Deferred coalesced flush for LRU read-recency updates (never writes during render).
  let recencyDirty = false;
  let recencyTimer: ReturnType<typeof setTimeout> | null = null;

  /**
   * Resets of pending/failed replies, counted so a reply held for the answer or
   * kept for Retry lapses cleanly (`epoch`) when blocked, revoked, switched away
   * from while unanswered, or when page replies are turned off.
   */
  let allResets = 0;
  const threadResets = new Map<string, number>();
  const threadFileResets = new Map<string, number>();
  const bump = (counts: Map<string, number>, key: string) =>
    counts.set(key, (counts.get(key) ?? 0) + 1);

  const syncNewestKey = () => {
    newestKey = null;
    for (const key of grants.keys()) newestKey = key;
  };

  const clearRecencyTimer = () => {
    if (recencyTimer !== null) {
      clearTimeout(recencyTimer);
      recencyTimer = null;
    }
  };

  const isKeyPersisted = (key: string, threadId?: string): boolean => {
    const tid = threadId ?? (JSON.parse(key) as [string, string | null, string])[0];
    if (unsavedClear || unsavedRevokedThreads.has(tid)) return false;
    if (!grants.has(key)) return !unsavedRestrictions.has(key);
    return !unsavedRestrictions.has(key) && !unsavedAllows.has(key);
  };

  const snapshotObservable = () => {
    const entries = new Map<string, { decision: PageDecision | undefined; persisted: boolean }>();
    for (const [key, entry] of grants) {
      entries.set(key, {
        decision: entry.decision,
        persisted: isKeyPersisted(key, entry.threadId),
      });
    }
    for (const key of unsavedRestrictions.keys()) {
      if (!entries.has(key)) {
        entries.set(key, { decision: undefined, persisted: false });
      }
    }
    return {
      entries,
      unsavedClear,
      unsavedRevokedThreads: new Set(unsavedRevokedThreads),
    };
  };

  const observableChanged = (before: ReturnType<typeof snapshotObservable>): boolean => {
    if (before.unsavedClear !== unsavedClear) return true;
    if (before.unsavedRevokedThreads.size !== unsavedRevokedThreads.size) return true;
    for (const tid of before.unsavedRevokedThreads) {
      if (!unsavedRevokedThreads.has(tid)) return true;
    }
    const after = snapshotObservable().entries;
    if (before.entries.size !== after.size) return true;
    for (const [key, prev] of before.entries) {
      const next = after.get(key);
      if (!next || next.decision !== prev.decision || next.persisted !== prev.persisted) {
        return true;
      }
    }
    return false;
  };

  const hasUnsavedRestrictions = () =>
    unsavedClear || unsavedRestrictions.size > 0 || unsavedRevokedThreads.size > 0;

  const clearUnsavedRestrictions = () => {
    unsavedClear = false;
    unsavedRestrictions.clear();
    unsavedRevokedThreads.clear();
  };

  const recordInMemoryNeversAsUnsaved = () => {
    for (const [key, entry] of grants) {
      if (entry.decision === 'never') unsavedRestrictions.set(key, 'never');
    }
  };

  const recordInMemoryAllowsAsUnsaved = () => {
    unsavedAllows.clear();
    for (const [key, entry] of grants) {
      if (entry.decision === 'always') unsavedAllows.add(key);
    }
  };

  const trim = () => {
    while (grants.size > maxEntries) {
      const oldest = grants.keys().next().value;
      if (oldest === undefined) break;
      grants.delete(oldest);
    }
    syncNewestKey();
  };

  const applyUnsavedRestrictions = () => {
    if (unsavedClear) grants.clear();
    if (unsavedRevokedThreads.size > 0) {
      for (const [key, entry] of [...grants]) {
        if (unsavedRevokedThreads.has(entry.threadId)) grants.delete(key);
      }
    }
    for (const [key, restriction] of unsavedRestrictions) {
      if (restriction === 'revoked') {
        grants.delete(key);
      } else {
        const existing = grants.get(key);
        if (existing) {
          grants.delete(key);
          grants.set(key, { ...existing, decision: 'never' });
        } else {
          const parsed = JSON.parse(key) as [string, string | null, string];
          grants.set(key, {
            threadId: parsed[0],
            host: parsed[1],
            path: parsed[2],
            decision: 'never',
            updatedAt: now(),
          });
        }
      }
    }
    trim();
  };

  const loadFromStorage = () => {
    clearRecencyTimer();
    recencyDirty = false;
    grants.clear();
    unsavedAllows.clear();
    newestKey = null;
    const storage = resolveStorage();
    if (!storage || maxEntries === 0) {
      applyUnsavedRestrictions();
      return;
    }
    let raw: string | null;
    try {
      raw = storage.getItem(PAGE_GRANTS_KEY);
    } catch {
      applyUnsavedRestrictions();
      return;
    }
    for (const entry of parsePersistedGrants(raw)) {
      const key = grantKey(entry);
      grants.delete(key);
      grants.set(key, entry);
    }
    trim();
    applyUnsavedRestrictions();
  };

  const tryWriteEntries = (storage: GrantStorage, entries: PersistedPageGrant[]): boolean => {
    try {
      if (entries.length === 0) {
        storage.removeItem(PAGE_GRANTS_KEY);
        return true;
      }
      const payload: PersistedPageGrantsPayload = {
        version: PAGE_GRANTS_SCHEMA_VERSION,
        grants: entries,
      };
      storage.setItem(PAGE_GRANTS_KEY, JSON.stringify(payload));
      return true;
    } catch {
      return false;
    }
  };

  const persist = (restrictive: boolean): PersistOutcome => {
    clearRecencyTimer();
    const storage = resolveStorage();
    if (!storage) return 'failed';
    const all = [...grants.values()];
    if (tryWriteEntries(storage, all)) {
      recencyDirty = false;
      clearUnsavedRestrictions();
      unsavedAllows.clear();
      return 'saved';
    }
    if (!restrictive && !hasUnsavedRestrictions()) return 'failed';

    // A restrictive change (Never / revoke / thread deletion / clear) failed to
    // write the full map (e.g. QuotaExceededError). Fail closed so an older
    // persisted Always can never resurrect after restart: first try persisting a
    // reduced payload containing only `never` decisions, otherwise remove the
    // stale storage key altogether.
    const nevers = all.filter((entry) => entry.decision === 'never');
    if (nevers.length > 0 && nevers.length < all.length && tryWriteEntries(storage, nevers)) {
      clearUnsavedRestrictions();
      recordInMemoryAllowsAsUnsaved();
      return 'saved';
    }
    try {
      storage.removeItem(PAGE_GRANTS_KEY);
      // Stale persisted permissions are gone; keep any in-memory `never` entries
      // tracked so a reload during this session preserves them, and mark remaining
      // in-memory `always` entries as session-only.
      clearUnsavedRestrictions();
      recordInMemoryNeversAsUnsaved();
      recordInMemoryAllowsAsUnsaved();
      return 'cleared';
    } catch {
      return 'failed';
    }
  };

  const notify = () => {
    grantVersion++;
    for (const listener of grantListeners) listener();
  };

  const flushPending = (): boolean => {
    const dirtyRestrictions = hasUnsavedRestrictions();
    const dirtyAllows = unsavedAllows.size > 0;
    if (!recencyDirty && !dirtyRestrictions && !dirtyAllows) return true;
    const before = snapshotObservable();
    const outcome = persist(dirtyRestrictions);
    const fullySaved =
      outcome === 'saved' && !recencyDirty && !hasUnsavedRestrictions() && unsavedAllows.size === 0;
    if (observableChanged(before)) notify();
    return fullySaved;
  };

  const scheduleRecencyFlush = () => {
    if (!resolveStorage() || recencyTimer !== null) return;
    recencyTimer = setTimeout(() => {
      recencyTimer = null;
      flushPending();
    }, recencyFlushMs);
  };

  loadFromStorage();

  return {
    /** Where `grant`'s file stands in this thread among reply-lapsing resets. */
    epoch(grant: PageGrant): string {
      const canonical = canonicalGrant(grant);
      const key = grantKey(canonical);
      return `${allResets}.${threadResets.get(canonical.threadId) ?? 0}.${threadFileResets.get(key) ?? 0}`;
    },

    /**
     * Records and persists the user's answer for `grant`'s file in its thread.
     * Returns `true` when storage accepted the update (or no change was needed),
     * and `false` when storage could not persist it.
     */
    decide(grant: PageGrant, decision: PageDecision): boolean {
      const canonical = canonicalGrant(grant);
      if (!canonical.threadId || !canonical.path) return false;
      const key = grantKey(canonical);
      if (grants.get(key)?.decision === decision) {
        const pending = unsavedRestrictions.has(key) || unsavedAllows.has(key);
        if (!pending) return true;
        const before = snapshotObservable();
        const outcome = persist(decision === 'never');
        const saved =
          outcome === 'saved' && !unsavedRestrictions.has(key) && !unsavedAllows.has(key);
        if (observableChanged(before)) notify();
        return saved;
      }
      let persisted = false;
      if (maxEntries > 0) {
        if (decision === 'always') unsavedRestrictions.delete(key);
        else unsavedAllows.delete(key);
        grants.delete(key);
        grants.set(key, { ...canonical, decision, updatedAt: now() });
        trim();
        const outcome = persist(decision === 'never');
        if (decision === 'always') {
          persisted = outcome === 'saved' && !unsavedAllows.has(key);
          if (!persisted) unsavedAllows.add(key);
        } else {
          persisted = outcome === 'saved';
          if (!persisted) unsavedRestrictions.set(key, 'never');
        }
      }
      notify();
      return persisted;
    },

    /** The user's answer for `grant`'s file in its thread; `undefined` if unasked. */
    decision(grant: PageGrant): PageDecision | undefined {
      const key = grantKey(grant);
      const existing = grants.get(key);
      if (!existing) return undefined;
      if (key !== newestKey) {
        // Refresh LRU order in memory and coalesce persistence off the render path.
        grants.delete(key);
        grants.set(key, existing);
        newestKey = key;
        recencyDirty = true;
        scheduleRecencyFlush();
      }
      return existing.decision;
    },

    /** Whether `grant`'s current decision is durably persisted in storage (vs session-only). */
    isPersisted(grant: PageGrant): boolean {
      const canonical = canonicalGrant(grant);
      return isKeyPersisted(grantKey(canonical), canonical.threadId);
    },

    /**
     * Removes the persisted answer for `grant`'s file in its thread and lapses
     * held/failed replies. Returns `true` when storage accepted the removal.
     */
    revoke(grant: PageGrant): boolean {
      const key = grantKey(grant);
      bump(threadFileResets, key);
      const removed = grants.delete(key);
      unsavedAllows.delete(key);
      let persisted = true;
      if (removed || unsavedRestrictions.get(key) === 'revoked') {
        if (removed) syncNewestKey();
        const outcome = persist(true);
        persisted = outcome === 'saved';
        if (outcome === 'failed') {
          unsavedRestrictions.set(key, 'revoked');
        }
      }
      notify();
      return persisted;
    },

    /**
     * Removes every persisted answer belonging to a permanently deleted thread.
     * Returns `true` when storage accepted the removal (or no grants existed).
     */
    revokeThread(threadId: string): boolean {
      let deleted = false;
      for (const [key, entry] of [...grants]) {
        if (entry.threadId === threadId) {
          grants.delete(key);
          unsavedAllows.delete(key);
          deleted = true;
        }
      }
      const retryPending = unsavedRevokedThreads.has(threadId);
      if (!deleted && !retryPending) return true;
      if (deleted) {
        syncNewestKey();
        bump(threadResets, threadId);
      }
      const before = deleted ? null : snapshotObservable();
      const outcome = persist(true);
      if (outcome === 'failed') {
        for (const key of [...unsavedRestrictions.keys()]) {
          if ((JSON.parse(key) as [string, string | null, string])[0] === threadId) {
            unsavedRestrictions.delete(key);
          }
        }
        unsavedRevokedThreads.add(threadId);
      }
      if (deleted || (before !== null && observableChanged(before))) notify();
      return outcome === 'saved';
    },

    /**
     * Lapses pending/failed replies without deleting persisted grants: for one
     * `(threadId, host, path)` when passed `grant`, or across every preview when omitted.
     */
    lapse(grant?: PageGrant): void {
      if (grant) bump(threadFileResets, grantKey(grant));
      else allResets++;
      notify();
    },

    /** Flushes any deferred LRU read-recency or pending unsaved writes to backing storage. */
    flush(): boolean {
      return flushPending();
    },

    /** Re-hydrates from backing storage, preserving any unsaved restrictive choices. */
    reload(): void {
      const before = snapshotObservable();
      loadFromStorage();
      const keys = new Set([...before.entries.keys(), ...grants.keys()]);
      for (const key of keys) {
        if (before.entries.get(key)?.decision !== grants.get(key)?.decision) {
          bump(threadFileResets, key);
        }
      }
      if (observableChanged(before)) notify();
    },

    /** Clears every grant in memory and storage and bumps the global reset epoch. */
    clear(): boolean {
      allResets++;
      recencyDirty = false;
      grants.clear();
      unsavedAllows.clear();
      newestKey = null;
      const outcome = persist(true);
      if (outcome === 'failed') {
        unsavedRestrictions.clear();
        unsavedRevokedThreads.clear();
        unsavedClear = true;
      } else clearUnsavedRestrictions();
      notify();
      return outcome === 'saved';
    },

    /** Follows changes to grants or epochs, for `useSyncExternalStore`. */
    subscribe(listener: () => void): () => void {
      grantListeners.add(listener);
      return () => grantListeners.delete(listener);
    },

    /** Monotonic version bumped on every grant or epoch change. */
    version(): number {
      return grantVersion;
    },

    /** Number of grants currently retained. */
    size(): number {
      return grants.size;
    },
  };
}

export type PageGrantStore = ReturnType<typeof createPageGrantStore>;

const defaultGrants = createPageGrantStore();

if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
  window.addEventListener('storage', (event) => {
    if (event.key === PAGE_GRANTS_KEY || event.key === null) defaultGrants.reload();
  });
  const flushOnLeave = () => {
    defaultGrants.flush();
  };
  window.addEventListener('pagehide', flushOnLeave);
  window.addEventListener('beforeunload', flushOnLeave);
}

/**
 * Where `grant`'s file stands in this thread among the resets of its replies:
 * a reply the page sent keeps this, and is gone once it changes.
 */
export function pageEpoch(grant: PageGrant): string {
  return defaultGrants.epoch(grant);
}

/** Records and persists the user's answer for `grant`'s file in its thread. */
export function decidePage(grant: PageGrant, decision: PageDecision): boolean {
  return defaultGrants.decide(grant, decision);
}

/** The user's answer for `grant`'s file in its thread; none yet if unasked. */
export function pageDecision(grant: PageGrant): PageDecision | undefined {
  return defaultGrants.decision(grant);
}

/** Whether `grant`'s current decision is durably persisted in storage (vs session-only). */
export function pageDecisionPersisted(grant: PageGrant): boolean {
  return defaultGrants.isPersisted(grant);
}

/** Takes back and persists the removal of the user's answer for `grant`'s file in its thread. */
export function revokePage(grant: PageGrant): boolean {
  return defaultGrants.revoke(grant);
}

/** Prunes every persisted answer for a permanently deleted thread. */
export function revokeThreadPageGrants(threadId: string): boolean {
  return defaultGrants.revokeThread(threadId);
}

/**
 * Lapses held or failed replies without removing persisted grants: for one
 * `(threadId, host, path)` when given `grant`, or everywhere when omitted
 * (such as turning global `pageReplies` off while keeping saved grants dormant).
 */
export function lapsePageReplies(grant?: PageGrant): void {
  defaultGrants.lapse(grant);
}

/** Flushes any deferred LRU read-recency update for the default store to `localStorage`. */
export function flushPageGrants(): boolean {
  return defaultGrants.flush();
}

/** Re-hydrates the default grant store from `localStorage` (also used in tests to simulate restart). */
export function reloadPageGrants(): void {
  defaultGrants.reload();
}

/** Clears every grant in memory and `localStorage` (for tests). */
export function clearPageGrants(): boolean {
  return defaultGrants.clear();
}

/** Follows changes to the grants, for `useSyncExternalStore`. */
export function subscribePageGrants(listener: () => void): () => void {
  return defaultGrants.subscribe(listener);
}

/** Changes with every change to the grants or epochs. */
export function pageGrantsVersion(): number {
  return defaultGrants.version();
}

/** The path a preview names its document by, and keys its grants by: `path`, under `dir` unless absolute. */
export function previewDocumentPath(path: string, dir?: string): string {
  return isLocalAbsolutePath(path) || !dir ? path : `${dir.replace(/[\\/]+$/, '')}/${path}`;
}
