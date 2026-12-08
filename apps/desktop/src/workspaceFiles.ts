import { invoke } from '@tauri-apps/api/core';
import { useEffect, useSyncExternalStore } from 'react';
import { fileArgs } from './hosts';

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
  fetchedAt: number;
  inFlight?: Promise<void>;
}

/** What `list_workspace_files` answers: a bare list from a host that predates `known`. */
type Listing = string[] | { etag?: string; paths?: string[]; unchanged?: boolean };

const TTL_MS = 30_000;
const entries = new Map<string, Entry>();
const listeners = new Map<string, Set<() => void>>();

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
  if (!subs) return;
  for (const listener of subs) listener();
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
        entries.set(key, { ...held, error: undefined, inFlight: undefined, fetchedAt: Date.now() });
        return notify(key);
      }
      if (!Array.isArray(reply.paths))
        throw new Error(
          `list_workspace_files for ${cwd} on ${host ?? 'this machine'} returned no files`,
        );
      const paths = reply.paths.filter((item): item is string => typeof item === 'string');
      entries.set(key, {
        paths,
        basenames: buildBasenameIndex(paths),
        etag: reply.etag,
        fetchedAt: Date.now(),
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
    entries.set(key, {
      paths: [...paths],
      basenames: buildBasenameIndex(paths),
      fetchedAt: Date.now(),
    });
  }
  notify(key);
}

/** Clears all cached workspace file indexes (for tests). */
export function clearWorkspaceFilesCache() {
  entries.clear();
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
