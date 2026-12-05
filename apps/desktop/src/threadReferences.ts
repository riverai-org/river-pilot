import { useContext, useMemo, useSyncExternalStore } from 'react';
import { RepoUrls, useListedRepositories, type ReferenceRepositories } from './githubRepositories';
import { DaemonCapabilities } from './hooks';
import { followPrIndex } from './prIndex';
import { report } from './report';

/** The repositories of each thread's PRs in the PR index, sorted and space-separated. */
let byThread = new Map<string, string>();
const listeners = new Set<() => void>();
let stop: (() => void) | undefined;

function subscribe(notify: () => void) {
  listeners.add(notify);
  // One follower of the index serves every view that resolves another thread's references.
  stop ??= followPrIndex(
    ({ prs }) => {
      const found = new Map<string, Set<string>>();
      for (const pr of prs) {
        const urls = found.get(pr.threadId) ?? new Set<string>();
        found.set(pr.threadId, urls.add(pr.url.replace(/\/pull\/\d+.*$/, '')));
      }
      byThread = new Map([...found].map(([thread, urls]) => [thread, [...urls].sort().join(' ')]));
      listeners.forEach((listener) => listener());
    },
    (error) => void report(error),
  );
  return () => {
    listeners.delete(notify);
    if (listeners.size) return;
    stop?.();
    stop = undefined;
  };
}

const subscribeNothing = () => () => {};

/**
 * What GitHub references in `threadId`'s words resolve against away from its chat, as there: its
 * workspace repository, those of its PRs, and those GitHub lists for their owners. Empty, and
 * following nothing, without a thread.
 */
export function useThreadReferences(threadId: string | undefined): ReferenceRepositories {
  const repoUrl = useContext(RepoUrls)[threadId ?? ''];
  const key = useSyncExternalStore(
    threadId ? subscribe : subscribeNothing,
    () => (threadId && byThread.get(threadId)) || '',
    () => '',
  );
  const repositories = useMemo(() => (key ? key.split(' ') : undefined), [key]);
  // A daemon from before `github_repositories` cannot list them, so only known names resolve.
  const listing = useContext(DaemonCapabilities).includes('github_repositories');
  const listed = useListedRepositories([repoUrl, ...(repositories ?? [])], listing && !!threadId);
  return useMemo(() => ({ repoUrl, repositories, listed }), [repoUrl, repositories, listed]);
}
