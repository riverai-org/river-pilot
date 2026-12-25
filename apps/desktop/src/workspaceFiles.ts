import { invoke } from '@tauri-apps/api/core';
import { useEffect, useSyncExternalStore } from 'react';
import { fileArgs } from './hosts';

/** A daemon capability: resolves a batch of basenames without listing every file in the workspace. */
export const RESOLVE_WORKSPACE_BASENAMES = 'resolve_workspace_basenames';

/**
 * Precomputed basename lookup for one workspace:
 * - `string`: exact root-level path (`README.md`) or unique basename match (`apps/desktop/src/Markdown.tsx`)
 * - `null`: ambiguous basename present in more than one directory (`index.ts`, `mod.rs`)
 */
export type BasenameIndex = ReadonlyMap<string, string | null>;

interface Entry {
  paths?: string[];
  basenames?: BasenameIndex;
  /** The listing's identity on its host: asked again with it, the host answers `unchanged`. */
  etag?: string;
  error?: string;
  /** Timestamp of the last completed attempt (success or failure), used for retry backoff. */
  fetchedAt: number;
  /** Timestamp of the last successful listing (or `unchanged` confirmation), used for data freshness. */
  updatedAt?: number;
  inFlight?: Promise<void>;
}

interface BasenameEntry {
  resolved: Map<string, { value: string | null; fetchedAt: number }>;
  pending: Set<string>;
  inFlight: Set<string>;
  scheduled: boolean;
  knownSupported: boolean;
}

/** What `list_workspace_files` answers: a bare list from a host that predates `known`. */
type Listing = string[] | { etag?: string; paths?: string[]; unchanged?: boolean };

export const TTL_MS = 5 * 60_000;
const MAX_BASENAME_BATCH = 1_000;
const entries = new Map<string, Entry>();
const basenameEntries = new Map<string, BasenameEntry>();
const unsupportedHosts = new Set<string>();
const listeners = new Map<string, Set<() => void>>();
const basenameListeners = new Map<string, Map<string, Set<() => void>>>();

export function workspaceKey(cwd: string, host: string | null): string {
  return `${host ?? ''}\0${cwd}`;
}

/** Builds a fast O(1) basename index from workspace-relative file paths. */
export function buildBasenameIndex(paths: readonly string[]): BasenameIndex {
  const roots = new Map<string, string>();
  const unique = new Map<string, string | null>();
  for (const raw of paths) {
    const path = raw.replace(/^\.\//, '');
    const slash = path.lastIndexOf('/');
    const base = slash < 0 ? path : path.slice(slash + 1);
    if (!base) continue;
    if (slash < 0) {
      roots.set(base, path);
    } else if (!unique.has(base)) {
      unique.set(base, path);
    } else {
      unique.set(base, null);
    }
  }
  const index = new Map<string, string | null>(unique);
  for (const [base, path] of roots) {
    index.set(base, path);
  }
  return index;
}

function notify(key: string) {
  const subs = listeners.get(key);
  if (subs) {
    for (const listener of subs) listener();
  }
  const byName = basenameListeners.get(key);
  if (byName) {
    for (const nameSubs of byName.values()) {
      for (const listener of nameSubs) listener();
    }
  }
}

function notifyBasenames(key: string, names: readonly string[]) {
  const byName = basenameListeners.get(key);
  if (!byName) return;
  for (const name of names) {
    const subs = byName.get(name);
    if (!subs) continue;
    for (const listener of subs) listener();
  }
}

function subscribe(key: string, listener: () => void): () => void {
  let subs = listeners.get(key);
  if (!subs) {
    subs = new Set();
    listeners.set(key, subs);
  }
  subs.add(listener);
  return () => {
    subs.delete(listener);
    if (subs.size === 0) listeners.delete(key);
  };
}

function subscribeBasename(key: string, name: string, listener: () => void): () => void {
  let byName = basenameListeners.get(key);
  if (!byName) {
    byName = new Map();
    basenameListeners.set(key, byName);
  }
  let subs = byName.get(name);
  if (!subs) {
    subs = new Set();
    byName.set(name, subs);
  }
  subs.add(listener);
  return () => {
    subs.delete(listener);
    if (subs.size === 0) {
      byName.delete(name);
      if (byName.size === 0) basenameListeners.delete(key);
    }
  };
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function isUnsupportedBasenameRpcError(error: unknown): boolean {
  const text = String(error).toLowerCase();
  return (
    text.includes(RESOLVE_WORKSPACE_BASENAMES) ||
    text.includes('unknown command') ||
    text.includes('unknown variant') ||
    (text.includes('command') && text.includes('not found')) ||
    text.includes('does not support')
  );
}

function getResolvedBasename(key: string, name: string): string | undefined {
  const fullEntry = entries.get(key);
  const full = fullEntry?.basenames;
  const baseHit = basenameEntries.get(key)?.resolved.get(name);
  if (full && (!baseHit || (fullEntry.updatedAt ?? 0) >= baseHit.fetchedAt)) {
    const hit = full.get(name);
    return typeof hit === 'string' ? hit : undefined;
  }
  return baseHit && typeof baseHit.value === 'string' ? baseHit.value : undefined;
}

function sendBasenameBatch(
  cwd: string,
  host: string | null,
  key: string,
  state: BasenameEntry,
  batch: string[],
  knownSupported: boolean,
) {
  for (const name of batch) state.inFlight.add(name);
  const hostKey = host ?? '';

  void invoke<Record<string, string | null>>('resolve_workspace_basenames', {
    ...fileArgs(cwd, host === null ? null : { host }),
    names: batch,
  })
    .then((reply) => {
      for (const name of batch) state.inFlight.delete(name);
      if (!isPlainObject(reply)) {
        if (!knownSupported) {
          unsupportedHosts.add(hostKey);
          void ensureWorkspaceFiles(cwd, host);
        }
        return;
      }
      const fetchedAt = Date.now();
      for (const name of batch) {
        const raw = reply[name];
        state.resolved.set(name, {
          value: typeof raw === 'string' ? raw : null,
          fetchedAt,
        });
      }
      notifyBasenames(key, batch);
    })
    .catch((error: unknown) => {
      for (const name of batch) state.inFlight.delete(name);
      if (!knownSupported || isUnsupportedBasenameRpcError(error)) {
        if (!knownSupported) unsupportedHosts.add(hostKey);
        void ensureWorkspaceFiles(cwd, host);
      }
    });
}

function flushWorkspaceBasenames(cwd: string, host: string | null, key: string) {
  const state = basenameEntries.get(key);
  if (!state) return;
  state.scheduled = false;
  if (state.pending.size === 0) return;
  const all = [...state.pending];
  state.pending.clear();
  const knownSupported = state.knownSupported;
  state.knownSupported = false;
  for (let offset = 0; offset < all.length; offset += MAX_BASENAME_BATCH) {
    sendBasenameBatch(
      cwd,
      host,
      key,
      state,
      all.slice(offset, offset + MAX_BASENAME_BATCH),
      knownSupported,
    );
  }
}

function requestWorkspaceBasename(
  cwd: string,
  host: string | null,
  name: string,
  canResolve: boolean | undefined,
) {
  const key = workspaceKey(cwd, host);
  const now = Date.now();
  const full = entries.get(key);
  const fullUpdatedAt = full?.updatedAt ?? 0;
  if (full?.basenames && fullUpdatedAt > 0 && now - fullUpdatedAt < TTL_MS) return;

  const hostKey = host ?? '';
  if (canResolve === false || (canResolve === undefined && unsupportedHosts.has(hostKey))) {
    void ensureWorkspaceFiles(cwd, host);
    return;
  }

  let state = basenameEntries.get(key);
  if (!state) {
    state = {
      resolved: new Map(),
      pending: new Set(),
      inFlight: new Set(),
      scheduled: false,
      knownSupported: false,
    };
    basenameEntries.set(key, state);
  }
  const existing = state.resolved.get(name);
  if (existing && now - existing.fetchedAt < TTL_MS) return;
  if (state.pending.has(name) || state.inFlight.has(name)) return;

  state.pending.add(name);
  if (canResolve === true) state.knownSupported = true;
  if (!state.scheduled) {
    state.scheduled = true;
    queueMicrotask(() => flushWorkspaceBasenames(cwd, host, key));
  }
}

/**
 * Lists the files of `(cwd, host)`, or joins the listing under way. A listing
 * younger than `TTL_MS` is kept unless `force`; an older one is asked after by
 * its etag, and its host sends the files again only when they changed.
 */
export function ensureWorkspaceFiles(
  cwd: string,
  host: string | null,
  force = false,
): Promise<Entry> {
  const key = workspaceKey(cwd, host);
  const existing = entries.get(key);
  const now = Date.now();
  if (existing?.inFlight) return existing.inFlight.then(() => entries.get(key) ?? existing);
  if (!force && existing && existing.fetchedAt > 0 && now - existing.fetchedAt < TTL_MS) {
    return Promise.resolve(existing);
  }
  const entry: Entry = existing ?? { fetchedAt: 0 };
  const held = existing?.paths && existing.etag ? existing : undefined;
  const promise = invoke<Listing>('list_workspace_files', {
    ...fileArgs(cwd, host === null ? null : { host }),
    known: held?.etag ?? '',
  })
    .then((listed) => {
      const reply = Array.isArray(listed) ? { paths: listed } : (listed ?? {});
      if (reply.unchanged && held) {
        const now = Date.now();
        entries.set(key, {
          ...held,
          error: undefined,
          inFlight: undefined,
          fetchedAt: now,
          updatedAt: now,
        });
        return notify(key);
      }
      if (!Array.isArray(reply.paths))
        throw new Error(
          `list_workspace_files for ${cwd} on ${host ?? 'this machine'} returned no files`,
        );
      const paths = reply.paths.filter((item): item is string => typeof item === 'string');
      const now = Date.now();
      entries.set(key, {
        paths,
        basenames: buildBasenameIndex(paths),
        etag: reply.etag,
        fetchedAt: now,
        updatedAt: now,
      });
      notify(key);
    })
    .catch((error: unknown) => {
      entries.set(key, {
        paths: existing?.paths,
        basenames: existing?.basenames,
        etag: existing?.etag,
        error: String(error),
        fetchedAt: Date.now(),
        updatedAt: existing?.updatedAt,
      });
      notify(key);
    });
  entries.set(key, { ...entry, inFlight: promise });
  return promise.then(() => entries.get(key) ?? entry);
}

/** Seeds a workspace file listing directly (for tests). */
export function setWorkspaceFilesForTest(
  cwd: string,
  host: string | null,
  paths: readonly string[] | undefined,
) {
  const key = workspaceKey(cwd, host);
  if (!paths) {
    entries.delete(key);
  } else {
    const now = Date.now();
    entries.set(key, {
      paths: [...paths],
      basenames: buildBasenameIndex(paths),
      fetchedAt: now,
      updatedAt: now,
    });
  }
  notify(key);
}

/** Clears all cached workspace file indexes (for tests). */
export function clearWorkspaceFilesCache() {
  entries.clear();
  basenameEntries.clear();
  unsupportedHosts.clear();
}

/** The files of `(cwd, host)` as last listed, if they are. */
export function cachedWorkspaceFiles(cwd: string, host: string | null): string[] | undefined {
  return entries.get(workspaceKey(cwd, host))?.paths;
}

/** Returns the cached basename index synchronously if already loaded. */
export function cachedBasenameIndex(
  cwd: string | undefined,
  host: string | null,
): BasenameIndex | undefined {
  if (!cwd) return undefined;
  return entries.get(workspaceKey(cwd, host))?.basenames;
}

/**
 * Subscribes to the resolved workspace-relative path for one bare `name` in `(cwd, host)`.
 * Batches requests from all mounted inline-code spans in the same commit into one lightweight
 * `resolve_workspace_basenames` RPC, falling back to `list_workspace_files` when the target daemon
 * does not advertise `resolve_workspace_basenames`.
 */
export function useWorkspaceBasename(
  cwd: string | undefined,
  host: string | null,
  name: string | undefined,
  canResolve?: boolean,
): string | undefined {
  const key = cwd && name ? workspaceKey(cwd, host) : '';
  useEffect(() => {
    if (!cwd || !name) return;
    requestWorkspaceBasename(cwd, host, name, canResolve);
  }, [cwd, host, name, canResolve]);
  return useSyncExternalStore(
    (listener) => (key && name ? subscribeBasename(key, name, listener) : () => {}),
    () => (key && name ? getResolvedBasename(key, name) : undefined),
    () => (key && name ? getResolvedBasename(key, name) : undefined),
  );
}

/**
 * Subscribes to the basename index for `(cwd, host)`. Only triggers a fetch when `enabled` is true
 * (e.g. when a component actually renders a bare-filename candidate like `Markdown.tsx`), keeping
 * transcripts without bare filenames completely free of extra RPCs.
 */
export function useWorkspaceBasenameIndex(
  cwd: string | undefined,
  host: string | null,
  enabled: boolean,
): BasenameIndex | undefined {
  const key = cwd && enabled ? workspaceKey(cwd, host) : '';
  useEffect(() => {
    if (!cwd || !enabled) return;
    void ensureWorkspaceFiles(cwd, host);
  }, [cwd, host, enabled]);
  return useSyncExternalStore(
    (listener) => (key ? subscribe(key, listener) : () => {}),
    () => (key ? entries.get(key)?.basenames : undefined),
    () => (key ? entries.get(key)?.basenames : undefined),
  );
}
