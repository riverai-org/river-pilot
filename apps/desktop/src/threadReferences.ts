import { useContext, useMemo, useSyncExternalStore } from 'react';
import {
  RepoUrls,
  UNKNOWN_PRS,
  knownPrs,
  useListedRepositories,
  type ReferenceRepositories,
} from './githubRepositories';
import { DaemonCapabilities, ThreadDirectory } from './hooks';
import { fileHost, hostsSnapshot, subscribeHosts } from './hosts';
import { completeHosts, followPrIndex } from './prIndex';
import { report } from './report';
import type { ThreadDetails } from './types';

/**
 * Each thread's PRs in the PR index, sorted and space-separated: those it holds, and those a
 * delegated child attached for it holds as the one they came `via`.
 */
let byThread = new Map<string, string>();
/** Whether this daemon's index has been read: until then no thread's PRs are known. */
let loaded = false;
/** The linked hosts whose complete index has arrived; another's threads' PRs are not known. */
let answered = new Set<string>();
const listeners = new Set<() => void>();
let stop: (() => void) | undefined;
let stopHosts: (() => void) | undefined;
/** What a snapshot holds for a thread whose PRs are not known, apart from one with none. */
const UNKNOWN = '\n';

function subscribe(notify: () => void) {
  listeners.add(notify);
  stopHosts ??= subscribeHosts(() => {
    listeners.forEach((listener) => listener());
  });
  // One follower of the index serves every view that resolves another thread's references.
  stop ??= followPrIndex(
    ({ prs }) => {
      const found = new Map<string, Set<string>>();
      for (const pr of prs) {
        for (const thread of pr.via ? [pr.threadId, pr.via] : [pr.threadId]) {
          const urls = found.get(thread) ?? new Set<string>();
          found.set(thread, urls.add(pr.url));
        }
      }
      byThread = new Map([...found].map(([thread, urls]) => [thread, [...urls].sort().join(' ')]));
      loaded = true;
      answered = new Set(completeHosts());
      listeners.forEach((listener) => listener());
    },
    (error) => void report(error),
    // Keep linked-host polling open-only here: a full pr_index returns every historical PR
    // un-leaned (multi-MB on active hosts), which saturates slow links when Needs you or peer
    // messages are open. Because completeHosts() requires a complete index, linked-host threads
    // in Needs you and peer messages stay unknown (bare #N and short name#N stay plain rather than
    // mis-linking; explicit owner/repo#N and URLs still link) unless a view that lists closed PRs
    // has loaded that host's full index, until a bounded per-thread PR-references call lands.
    false,
  );
  return () => {
    listeners.delete(notify);
    if (listeners.size) return;
    stop?.();
    stop = undefined;
    stopHosts?.();
    stopHosts = undefined;
  };
}

const subscribeNothing = () => () => {};

/**
 * Mixed-version Gap 2 fallback for older linked hosts predating `pr_index.filtered`: if the remote
 * host advertises any `thread_flag:*` capability that this daemon does not support, treat its PR
 * index as filtered/incomplete so bare `#N` stays plain even without an explicit `filtered` flag.
 */
function hostHasUnsupportedThreadFlags(
  host: string | null | undefined,
  localCaps: readonly string[],
): boolean {
  if (!host) return false;
  const link = hostsSnapshot().hosts.find((candidate) => candidate.id === host);
  const remoteFlags = (link?.daemon?.capabilities ?? []).filter((cap) =>
    cap.startsWith('thread_flag:'),
  );
  if (remoteFlags.length === 0) return false;
  return !localCaps.includes('thread_flags') || remoteFlags.some((flag) => !localCaps.includes(flag));
}

/**
 * `threadId`'s PRs in the PR index (`byThread`), sorted and space-separated, once a complete
 * index from the host that owns it (`host`: `null` for this machine, `undefined` when not known)
 * has arrived; `undefined` until then, while that host does not answer, when the host's index is
 * filtered, and for a thread whose host is not known. Empty, and following nothing, without a thread.
 */
function useIndexedPrs(
  threadId: string | undefined,
  host: string | null | undefined,
  localCaps: readonly string[],
) {
  const key = useSyncExternalStore(
    threadId ? subscribe : subscribeNothing,
    () => {
      if (!threadId) return '';
      if (
        !loaded ||
        host === undefined ||
        (host && (!answered.has(host) || hostHasUnsupportedThreadFlags(host, localCaps)))
      )
        return UNKNOWN;
      return byThread.get(threadId) ?? '';
    },
    () => (threadId ? UNKNOWN : ''),
  );
  return key === UNKNOWN ? undefined : key;
}

/**
 * The PRs a thread's chat resolves references against, sorted and space-separated, from its
 * details' `referencePrs`: every PR it attached, those its top-level ancestor holds (`via`)
 * included, whatever its parent is now. `undefined`, unknown, until its details arrive, when
 * they come from this daemon's replica while the owner is offline (`ownerOffline`, `null`), and
 * from a host from before `referencePrs`.
 */
export function attachedPrs(
  details: Pick<ThreadDetails, 'referencePrs' | 'ownerOffline'> | undefined,
): string | undefined {
  if (!details || details.ownerOffline || !Array.isArray(details.referencePrs)) return undefined;
  return [...new Set(details.referencePrs)].sort().join(' ');
}

/**
 * What GitHub references in `threadId`'s words resolve against away from its chat, as there: its
 * workspace repository, those of its PRs, and those GitHub lists for their owners. Empty, and
 * following nothing, without a thread.
 */
export function useThreadReferences(threadId: string | undefined): ReferenceRepositories {
  const repoUrl = useContext(RepoUrls)[threadId ?? ''];
  const localCaps = useContext(DaemonCapabilities);
  // The host that owns it: a thread the directory does not list has none known.
  const entry = useContext(ThreadDirectory).find((candidate) => candidate.id === threadId);
  const key = useIndexedPrs(threadId, entry && (fileHost(entry) ?? null), localCaps);
  const prs = useMemo(
    () => (key === undefined ? UNKNOWN_PRS : knownPrs(key ? key.split(' ') : [])),
    [key],
  );
  const repositories = useMemo(
    () =>
      prs.known && prs.prs.length
        ? [...new Set(prs.prs.map((url) => url.replace(/\/pull\/\d+.*$/, '')))]
        : undefined,
    [prs],
  );
  // A daemon from before `github_repositories` cannot list them, so only known names resolve.
  const listing = localCaps.includes('github_repositories');
  const listed = useListedRepositories([repoUrl, ...(repositories ?? [])], listing && !!threadId);
  return useMemo(
    () => ({ repoUrl, repositories, prs, listed }),
    [repoUrl, repositories, prs, listed],
  );
}
