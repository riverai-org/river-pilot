import { useEffect, useSyncExternalStore } from 'react';
import { isLinkError, workflow } from './api';
import { report } from './report';

/** A commit GitHub has for a SHA a chat names. */
export interface Commit {
  /** The full SHA. */
  oid: string;
  /** The first line of its message. */
  headline: string;
}

/** How long a SHA GitHub had no commit for stays plain before a chat showing it asks again: the
 * commit may be pushed meanwhile. */
const MISSING_MS = 10 * 60_000;
/** How long a failed lookup waits before a chat showing the SHA may ask again. */
const RETRY_MS = 5 * 60_000;
/** The most SHAs one call asks about; the daemon refuses more. */
const BATCH = 50;
/** Answers kept for SHAs no chat shows any more. */
export const KEPT = 2000;

interface Entry {
  /** The commit, `null` when GitHub has none by that SHA; undefined until a lookup answers. */
  commit?: Commit | null;
  readAt: number;
  failed: boolean;
  reading: boolean;
  /** Links on screen that show this SHA; pruning keeps their answer. */
  shown: number;
}

const entries = new Map<string, Entry>();
const listeners = new Set<() => void>();
/** SHAs to ask about, by repository, sent together once the views showing them have rendered. */
let queued = new Map<string, Set<string>>();
let flush: ReturnType<typeof setTimeout> | undefined;

const commitPath =
  /^https:\/\/github\.com\/([a-z\d](?:[a-z\d-]*[a-z\d])?\/[\w.-]+)\/commit\/([0-9a-f]{7,40})$/i;
const key = (repository: string, sha: string) => `${repository.toLowerCase()} ${sha}`;

/** The repository and SHA of a commit link, as `owner/name` and the SHA it was written with. */
export function commitTarget(href: string | undefined) {
  const match = href ? commitPath.exec(href) : null;
  return match ? { repository: match[1], sha: match[2] } : undefined;
}

function prune() {
  for (const [name, entry] of entries) {
    if (entries.size <= KEPT) break;
    if (!entry.reading && !entry.shown) entries.delete(name);
  }
}

/** The entry for a SHA a link shows, asked about unless its answer is current. */
function show(repository: string, sha: string) {
  let entry = entries.get(key(repository, sha));
  if (!entry) {
    prune();
    entry = { readAt: 0, failed: false, reading: false, shown: 0 };
    entries.set(key(repository, sha), entry);
  }
  entry.shown++;
  if (entry.reading || entry.commit) return entry;
  if (entry.readAt && Date.now() - entry.readAt < (entry.failed ? RETRY_MS : MISSING_MS))
    return entry;
  entry.reading = true;
  queued.set(repository, (queued.get(repository) ?? new Set()).add(sha));
  flush ??= setTimeout(send);
  return entry;
}

function send() {
  const batches = queued;
  queued = new Map();
  flush = undefined;
  for (const [repository, wanted] of batches) {
    const shas = [...wanted];
    for (let start = 0; start < shas.length; start += BATCH)
      lookup(repository, shas.slice(start, start + BATCH));
  }
}

function lookup(repository: string, shas: string[]) {
  const asked = shas.map((sha) => entries.get(key(repository, sha))!);
  workflow<{ commits: Record<string, Commit | null> }>('', 'github_commits', { repository, shas })
    .then(
      ({ commits }) =>
        shas.forEach((sha, index) => {
          asked[index].commit = commits[sha] ?? null;
          asked[index].failed = false;
        }),
      (error: unknown) => {
        // A SHA stays plain text; the host chip shows a dead link to the daemon.
        asked.forEach((entry) => (entry.failed = true));
        if (!isLinkError(error)) void report(error);
      },
    )
    .finally(() => {
      for (const entry of asked) {
        entry.readAt = Date.now();
        entry.reading = false;
      }
      listeners.forEach((notify) => notify());
    });
}

function subscribe(notify: () => void) {
  listeners.add(notify);
  return () => listeners.delete(notify);
}

/** The state of a SHA's lookup across `repositories`, asked in turn: `found <i>` once the i-th
 * has the commit, `ask <i>` while the i-th is the one to ask, `none` when none has it. A failed
 * lookup of the first stops the walk, so a SHA is never linked elsewhere while the workspace may
 * own it; a later one that fails, as a deleted or private repository does, is passed over. */
function walk(repositories: readonly string[], sha: string) {
  for (const [index, repository] of repositories.entries()) {
    const entry = entries.get(key(repository, sha));
    if (entry?.commit) return `found ${index}`;
    // A failure outranks an earlier miss: the refresh that failed may have found the commit.
    if (entry && !entry.reading && (entry.failed ? index > 0 : entry.commit === null)) continue;
    return `ask ${index}`;
  }
  return 'none';
}

/**
 * The commit `href`, a link to `https://github.com/owner/name/commit/<sha>`, names, once GitHub
 * confirmed it, with the repository that has it: `owner/name`, or else the first of `fallbacks`,
 * space-separated `owner/name`, that does. Each repository is asked only once those before it
 * have no such commit. Undefined before then, when none has it, and when `enabled` is false
 * because the daemon cannot look commits up.
 */
export function useCommit(
  href: string | undefined,
  enabled: boolean,
  fallbacks = '',
): (Commit & { repository: string }) | undefined {
  const target = enabled ? commitTarget(href) : undefined;
  const sha = target?.sha;
  const asked = target ? [target.repository, fallbacks].join(' ').trim() : '';
  const state = useSyncExternalStore(
    subscribe,
    () => (sha ? walk(asked.split(' '), sha) : ''),
    () => '',
  );
  const [step, at] = state.split(' ');
  // The repositories asked so far stay shown, so pruning keeps the answers the walk stands on.
  const shown = step === 'none' ? asked.split(' ').length : Number(at) + 1;
  useEffect(() => {
    if (!sha || !shown) return;
    const entries = asked
      .split(' ')
      .slice(0, shown)
      .map((repository) => show(repository, sha));
    return () => entries.forEach((entry) => entry.shown--);
  }, [asked, sha, shown]);
  if (step !== 'found' || !sha) return;
  const repository = asked.split(' ')[Number(at)];
  return { ...entries.get(key(repository, sha))!.commit!, repository };
}
