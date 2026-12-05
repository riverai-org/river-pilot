import { createContext, useEffect, useMemo, useSyncExternalStore } from 'react';
import { workflow } from './api';
import { report } from './report';

/** What GitHub references in a thread's text resolve against (`src/prLinks.ts`). */
export interface ReferenceRepositories {
  /** The thread's workspace repository. */
  repoUrl?: string;
  /** Other GitHub repositories the thread works with, for `name #N` references. */
  repositories?: readonly string[];
  /** Repositories GitHub lists for the owners of the others, for `name #N` with no known one. */
  listed?: readonly string[];
}

/** The repositories of the thread a view shows; empty outside one, where nothing links. */
export const ThreadRepositories = createContext<ReferenceRepositories>({});

/** Each thread's workspace repository URL by thread id, from this daemon and linked hosts. */
export const RepoUrls = createContext<Readonly<Record<string, string>>>({});

/** How long an owner's list stays current; a thread opened after this reads it again. */
const FRESH_MS = 60 * 60_000;
/** How long a failed read waits before a thread may try that owner again. */
const RETRY_MS = 5 * 60_000;

interface Entry {
  /** The latest complete list; undefined until a read succeeds. */
  urls?: readonly string[];
  readAt: number;
  failed: boolean;
  reading: boolean;
}

const entries = new Map<string, Entry>();
const listeners = new Set<() => void>();
const ownerPattern = /^https:\/\/github\.com\/([a-z\d](?:[a-z\d-]*[a-z\d])?)\//i;

function read(owner: string) {
  const entry = entries.get(owner) ?? { readAt: 0, failed: false, reading: false };
  entries.set(owner, entry);
  const wait = entry.failed ? RETRY_MS : FRESH_MS;
  if (entry.reading || (entry.readAt && Date.now() - entry.readAt < wait)) return;
  entry.reading = true;
  workflow<{ repositories: string[] }>('', 'github_repositories', { owner })
    .then(
      ({ repositories }) => {
        entry.urls = repositories.map((path) => `https://github.com/${path}`);
        entry.failed = false;
        listeners.forEach((notify) => notify());
      },
      (error: unknown) => {
        // A list read before stays: it was complete when read.
        entry.failed = true;
        void report(error);
      },
    )
    .finally(() => {
      entry.readAt = Date.now();
      entry.reading = false;
    });
}

function subscribe(notify: () => void) {
  listeners.add(notify);
  return () => listeners.delete(notify);
}

/**
 * The repositories GitHub lists for the owners of `known`, the thread's GitHub repository URLs,
 * so a chat link can resolve `name #N` for a repository the thread never attached a PR from.
 * Undefined until every owner's list has arrived: with one missing, a name another owner may
 * also use would look unique. Also undefined when the daemon cannot list repositories.
 */
export function useListedRepositories(
  known: readonly (string | undefined)[],
  enabled: boolean,
): readonly string[] | undefined {
  const owners = enabled
    ? [
        ...new Set(
          known.flatMap((url) => {
            const owner = url && ownerPattern.exec(url)?.[1];
            return owner ? [owner.toLowerCase()] : [];
          }),
        ),
      ]
        .sort()
        .join(' ')
    : '';
  useEffect(() => {
    if (owners) owners.split(' ').forEach(read);
  }, [owners]);
  // A string snapshot keeps the list stable until a read changes it, so the transcript does not rerender.
  const key = useSyncExternalStore(
    subscribe,
    () => {
      if (!owners) return '';
      const lists = owners.split(' ').map((owner) => entries.get(owner)?.urls);
      return lists.every((urls) => urls) ? lists.flat().join(' ') : '';
    },
    () => '',
  );
  return useMemo(() => (key ? key.split(' ') : undefined), [key]);
}
