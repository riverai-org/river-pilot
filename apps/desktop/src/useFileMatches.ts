import { useEffect, useEffectEvent, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { fileArgs } from './hosts';
import type { FileMatch } from './fileSearch';
import { cachedWorkspaceFiles, ensureWorkspaceFiles } from './workspaceFiles';

/** How long typing must pause before an absolute path is looked up on its host. */
const PATH_CHECK_MS = 120;

export interface FileMatches {
  /** The workspace's files, once listed. */
  paths: string[] | undefined;
  /** The last answer, and the query it answers: an older one while the worker searches, none
   * while an absolute path is looked up. */
  matches: { query: string; results: FileMatch[] } | undefined;
  error: string;
}

/** What one workspace's listing produced; it holds only while that workspace is asked for. */
interface Found {
  workspace: string;
  paths?: string[];
  error: string;
}

/** What the worker answered, and the listing it searched: it holds only while that listing does. */
interface Searched {
  paths: string[];
  matches?: FileMatches['matches'];
  error?: string;
}

/** Whether the absolute `path` a query names is a file on the workspace's host. */
interface Checked {
  workspace: string;
  path: string;
  file: boolean;
}

/**
 * Lists the files under `cwd` and matches `query` against them in a worker,
 * so typing never waits for a search. A query that is an absolute path to a
 * file on the host, in the workspace or not, leads the matches once typing
 * pauses. No `cwd` lists nothing. What was found for another workspace, or
 * another host, is never returned.
 */
export function useFileMatches(
  cwd: string | undefined,
  /** The host `cwd` is on; `null` for this machine. */
  host: string | null,
  query: string,
): FileMatches {
  const workspace = cwd ? `${host ?? ''}\0${cwd}` : '';
  const [found, setFound] = useState<Found>({ workspace: '', error: '' });
  const current = found.workspace === workspace && workspace !== '' ? found : undefined;
  // The files last listed show at once while their host is asked whether they changed.
  const paths = current?.paths ?? (cwd ? cachedWorkspaceFiles(cwd, host) : undefined);
  const [searched, setSearched] = useState<Searched>();
  const answered = searched?.paths === paths ? searched : undefined;
  const worker = useRef<Worker>(null);
  const receiveMatches = useEffectEvent(
    (listing: string[], result: { query: string; results: FileMatch[] }) => {
      if (result.query !== query) return;
      setSearched({ paths: listing, matches: result });
    },
  );
  const failSearch = useEffectEvent((listing: string[], message: string) =>
    setSearched({ paths: listing, error: message }),
  );
  // One worker per listing: a new workspace, or none, ends the previous one.
  useEffect(() => {
    if (!paths) return;
    const search = new Worker(new URL('./fileSearch.worker.ts', import.meta.url), {
      type: 'module',
    });
    worker.current = search;
    search.onmessage = ({ data }) => receiveMatches(paths, data);
    search.onerror = (event) => failSearch(paths, `File search failed: ${event.message}`);
    search.postMessage({ paths });
    return () => {
      search.terminate();
      worker.current = null;
    };
  }, [paths]);
  useEffect(() => {
    worker.current?.postMessage({ query });
  }, [paths, query]);
  useEffect(() => {
    if (!cwd) return;
    let active = true;
    const asked = `${host ?? ''}\0${cwd}`;
    void ensureWorkspaceFiles(cwd, host, true).then(({ paths, error }) => {
      if (active)
        setFound({ workspace: asked, paths: error ? undefined : paths, error: error ?? '' });
    });
    return () => {
      active = false;
    };
  }, [cwd, host]);
  const absolute = query.trim().startsWith('/') ? query.trim() : '';
  const [checked, setChecked] = useState<Checked>();
  useEffect(() => {
    if (!cwd || !absolute) return;
    let active = true;
    const asked = `${host ?? ''}\0${cwd}`;
    const timer = window.setTimeout(() => {
      void invoke<{ kind: string }>('classify_path', {
        path: absolute,
        ...fileArgs(cwd, host === null ? null : { host }),
      })
        .then((info) => info.kind === 'file')
        // A path still being typed often cannot be classified (a file stands
        // where a folder would): that is no match, not an error to show.
        .catch(() => false)
        .then((file) => {
          if (active) setChecked({ workspace: asked, path: absolute, file });
        });
    }, PATH_CHECK_MS);
    return () => {
      active = false;
      window.clearTimeout(timer);
    };
  }, [cwd, host, absolute]);
  const listed = answered?.matches;
  const exact = checked?.workspace === workspace && checked.path === absolute ? checked : undefined;
  // An absolute query is answered once its path is looked up and the
  // worker, if it has files to search, has answered too.
  const matches = useMemo(() => {
    if (!absolute) return listed;
    if (!exact || (paths && listed?.query !== query)) return undefined;
    const searched = listed?.query === query ? listed.results : [];
    return {
      query,
      results: exact.file
        ? [{ path: absolute, score: Infinity, positions: [] }, ...searched]
        : searched,
    };
  }, [absolute, exact, paths, listed, query]);
  return { paths, matches, error: current?.error || answered?.error || '' };
}
