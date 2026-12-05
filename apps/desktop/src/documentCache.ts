import type { FileDocument } from './fileBuffer';
import { previewDocumentPath } from './pageBridge';

/** Maximum number of documents retained in the in-memory stale-while-revalidate cache. */
export const MAX_CACHED_DOCUMENTS = 64;
/** Maximum total UTF-8 bytes retained across all cached documents (16 MiB). */
export const MAX_CACHED_DOCUMENT_BYTES = 16 * 1024 * 1024;
/** Maximum UTF-8 bytes for a single cached document (matches the 2 MiB editor cap). */
export const MAX_CACHED_DOCUMENT_ENTRY_BYTES = 2 * 1024 * 1024;
/** Upper bound on per-key invalidation sequence tombstones retained between full clears. */
const MAX_KEY_SEQ_ENTRIES = 4096;

export interface DocumentCacheLimits {
  maxEntries?: number;
  maxBytes?: number;
  maxEntryBytes?: number;
}

/**
 * Ordering token captured before an asynchronous host read/write begins.
 *
 * Passing a ticket to `set` or `delete` ensures a late IPC response cannot
 * overwrite a newer snapshot, undo a deletion/invalidation, or repopulate a
 * cache that was evicted or cleared after the request started.
 */
export interface DocumentCacheTicket {
  readonly host: string | null;
  readonly startedAt: number;
}

interface CacheEntry {
  document: FileDocument;
  host: string | null;
  bytes: number;
}

const utf8 = new TextEncoder();

function utf8Bytes(text: string): number {
  return utf8.encode(text).length;
}

function splitRemote(cwd: string): { remote: string; dir: string } {
  if (!cwd || cwd.startsWith('/')) return { remote: '', dir: cwd };
  const colon = cwd.indexOf(':');
  if (colon < 0) return { remote: '', dir: cwd };
  return { remote: cwd.slice(0, colon + 1), dir: cwd.slice(colon + 1) };
}

/**
 * Canonical cache key isolating documents by `(host, resolvedPath)`.
 *
 * - `host === null` (this machine) never collides with any linked peer host ID.
 * - Remote SSH workspaces (`box:/path`) stay isolated from local `/path`.
 * - Absolute paths on the same host share one entry regardless of thread `cwd`;
 *   relative paths resolve against `cwd`.
 */
export function documentCacheKey(host: string | null, cwd: string, path: string): string {
  const { remote, dir } = splitRemote(cwd);
  const resolved = previewDocumentPath(path, dir);
  return JSON.stringify([host, `${remote}${resolved}`]);
}

export interface DocumentCache {
  begin(host: string | null): DocumentCacheTicket;
  get(host: string | null, cwd: string, path: string): FileDocument | undefined;
  set(
    host: string | null,
    cwd: string,
    path: string,
    document: FileDocument,
    ticket?: DocumentCacheTicket,
  ): boolean;
  delete(host: string | null, cwd: string, path: string, ticket?: DocumentCacheTicket): boolean;
  evictHost(host: string | null): void;
  clear(): void;
  stats(): { entries: number; bytes: number };
}

/**
 * Bounded LRU in-memory cache of last-known disk `FileDocument` snapshots,
 * used by `FileEditor` for instant stale-while-revalidate rendering across
 * thread switches while `watch_document` revalidates in the background.
 */
export function createDocumentCache(limits: DocumentCacheLimits = {}): DocumentCache {
  const maxEntries = limits.maxEntries ?? MAX_CACHED_DOCUMENTS;
  const maxBytes = limits.maxBytes ?? MAX_CACHED_DOCUMENT_BYTES;
  const maxEntryBytes = limits.maxEntryBytes ?? MAX_CACHED_DOCUMENT_ENTRY_BYTES;
  const entries = new Map<string, CacheEntry>();
  let totalBytes = 0;

  // Monotonic sequence numbers for linearizing async cache mutations against
  // newer file events, deletions, host evictions, and full cache clears.
  let seq = 0;
  let clearSeq = 0;
  let keySeqFloor = 0;
  const hostSeqs = new Map<string | null, number>();
  const keySeqs = new Map<string, number>();

  const remove = (key: string) => {
    const existing = entries.get(key);
    if (!existing) return;
    entries.delete(key);
    totalBytes -= existing.bytes;
  };

  const recordKeySeq = (key: string, appliedSeq: number) => {
    const prev = keySeqs.get(key) ?? keySeqFloor;
    const next = Math.max(prev, appliedSeq);
    keySeqs.delete(key);
    keySeqs.set(key, next);
    while (keySeqs.size > MAX_KEY_SEQ_ENTRIES) {
      const oldest = keySeqs.entries().next().value;
      if (!oldest) break;
      keySeqs.delete(oldest[0]);
      if (oldest[1] > keySeqFloor) keySeqFloor = oldest[1];
    }
  };

  const isTicketCurrent = (
    host: string | null,
    key: string,
    ticket: DocumentCacheTicket | undefined,
  ): boolean => {
    if (!ticket) return true;
    if (ticket.host !== host) return false;
    if (ticket.startedAt < clearSeq) return false;
    if (ticket.startedAt < (hostSeqs.get(host) ?? 0)) return false;
    if (ticket.startedAt < (keySeqs.get(key) ?? keySeqFloor)) return false;
    return true;
  };

  return {
    begin(host) {
      seq += 1;
      return { host, startedAt: seq };
    },

    get(host, cwd, path) {
      const key = documentCacheKey(host, cwd, path);
      const existing = entries.get(key);
      if (!existing) return undefined;
      // Refresh LRU order: Map preserves insertion order, so newest sits at the end.
      entries.delete(key);
      entries.set(key, existing);
      return existing.document;
    },

    set(host, cwd, path, document, ticket) {
      const key = documentCacheKey(host, cwd, path);
      if (!isTicketCurrent(host, key, ticket)) return false;
      recordKeySeq(key, ticket ? ticket.startedAt : ++seq);
      remove(key);
      const bytes = utf8Bytes(document.content);
      if (maxEntries <= 0 || bytes > maxEntryBytes || bytes > maxBytes) return false;
      entries.set(key, { document, host, bytes });
      totalBytes += bytes;
      while (entries.size > maxEntries || totalBytes > maxBytes) {
        const oldest = entries.keys().next().value;
        if (oldest === undefined) break;
        remove(oldest);
      }
      return true;
    },

    delete(host, cwd, path, ticket) {
      const key = documentCacheKey(host, cwd, path);
      if (!isTicketCurrent(host, key, ticket)) return false;
      recordKeySeq(key, ticket ? ticket.startedAt : ++seq);
      remove(key);
      return true;
    },

    evictHost(host) {
      seq += 1;
      hostSeqs.set(host, seq);
      for (const [key, entry] of [...entries]) {
        if (entry.host === host) remove(key);
      }
    },

    clear() {
      seq += 1;
      clearSeq = seq;
      keySeqFloor = 0;
      entries.clear();
      totalBytes = 0;
      hostSeqs.clear();
      keySeqs.clear();
    },

    stats() {
      return { entries: entries.size, bytes: totalBytes };
    },
  };
}

const defaultCache = createDocumentCache();

export const beginDocumentCacheRequest = (host: string | null): DocumentCacheTicket =>
  defaultCache.begin(host);

export const getCachedDocument = (
  host: string | null,
  cwd: string,
  path: string,
): FileDocument | undefined => defaultCache.get(host, cwd, path);

export const rememberCachedDocument = (
  host: string | null,
  cwd: string,
  path: string,
  document: FileDocument,
  ticket?: DocumentCacheTicket,
): boolean => defaultCache.set(host, cwd, path, document, ticket);

export const deleteCachedDocument = (
  host: string | null,
  cwd: string,
  path: string,
  ticket?: DocumentCacheTicket,
): boolean => defaultCache.delete(host, cwd, path, ticket);

export const evictCachedDocumentsForHost = (host: string | null): void =>
  defaultCache.evictHost(host);

export const clearDocumentCache = (): void => defaultCache.clear();

export const documentCacheStats = (): { entries: number; bytes: number } => defaultCache.stats();
