import { useEffect, useSyncExternalStore } from 'react';
import { workflow } from './api';
import { report } from './report';
import type { ThreadDiff } from './types';

/** What the Changes tab knows about one thread's diff. */
export interface ThreadDiffEntry {
  /** The latest diff read; kept while a newer one is read, and across thread switches. */
  diff?: ThreadDiff;
  /** The latest read failed, so `diff` may be out of date. */
  failed: boolean;
}

/** Diffs kept for threads whose tab is not showing. */
const KEPT = 20;
const EMPTY: ThreadDiffEntry = { failed: false };
const entries = new Map<string, ThreadDiffEntry>();
const reading = new Set<string>();
/** Threads asked to refresh while a read was under way: that read may predate the change. */
const again = new Set<string>();
const listeners = new Set<() => void>();

function publish(threadId: string, entry: ThreadDiffEntry) {
  // The newest entry goes last, so the oldest are the first to go.
  entries.delete(threadId);
  entries.set(threadId, entry);
  for (const id of [...entries.keys()].slice(0, Math.max(0, entries.size - KEPT)))
    entries.delete(id);
  listeners.forEach((notify) => notify());
}

/**
 * Reads `threadId`'s diff from its owner. Asked while a read is under way, it
 * reads once more when that one ends, since the earlier read may have started
 * before the change that prompted this one. A diff equal to the one held
 * keeps the held object, so nothing drawn from it renders again.
 */
export function refreshThreadDiff(threadId: string) {
  if (reading.has(threadId)) {
    again.add(threadId);
    return;
  }
  reading.add(threadId);
  const held = entries.get(threadId);
  workflow<ThreadDiff>(threadId, 'thread_diff')
    .then(
      (diff) => {
        const same = held?.diff && JSON.stringify(held.diff) === JSON.stringify(diff);
        if (!same || held.failed)
          publish(threadId, { diff: same ? held.diff : diff, failed: false });
      },
      (error: unknown) => {
        // The window shows that the read failed; details go to the debug log.
        void report(error);
        publish(threadId, { diff: held?.diff, failed: true });
      },
    )
    .finally(() => {
      reading.delete(threadId);
      if (again.delete(threadId)) refreshThreadDiff(threadId);
    });
}

function subscribe(notify: () => void) {
  listeners.add(notify);
  return () => listeners.delete(notify);
}

/**
 * `threadId`'s diff. While `wanted`, it is read on mount and again each time
 * `signal` changes; pass something that changes when the checkout may have,
 * such as the thread's status.
 */
export function useThreadDiff(threadId: string, wanted: boolean, signal: string): ThreadDiffEntry {
  useEffect(() => {
    if (wanted) refreshThreadDiff(threadId);
  }, [threadId, wanted, signal]);
  return useSyncExternalStore(subscribe, () => entries.get(threadId) ?? EMPTY);
}

export function clearThreadDiffsForTest() {
  entries.clear();
  reading.clear();
  again.clear();
}
