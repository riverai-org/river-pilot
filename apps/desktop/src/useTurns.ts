import { useContext, useEffect, useMemo, useState, useSyncExternalStore } from 'react';
import { DaemonCapabilities } from './hooks';
import { hostInvoke } from './provisional';
import { type Entry, rowsStore, useRows } from './rows';
import type { TurnEntry } from './transcriptView';

/** The daemon capability that answers `pull`, a turns read for any thread. */
const PULL = 'pull';
/** The newest rows a window reads to paint a thread: about a screen. */
const TURN_ROWS = 20;

export interface TurnsPreview {
  entries: TurnEntry[] | undefined;
  /** True when the turns page reported earlier rows above the preview. */
  hasEarlier: boolean;
}

/**
 * `threadId`'s newest turns while `wanted`: held in the row store, read with
 * `pull` again after every bootstrap, kept current by the tail, and dropped
 * when no longer wanted. Undefined entries when not wanted or when the daemon
 * does not answer `pull`. A read the daemon refuses, such as for a thread so
 * new it has no turn rows yet, paints nothing: the item load, which reports
 * its own failures, shows the thread as it would without turns.
 */
export function useTurns(threadId: string, wanted: boolean): TurnsPreview {
  const capabilities = useContext(DaemonCapabilities);
  const reading = wanted && capabilities.includes(PULL);
  const resets = useSyncExternalStore(rowsStore.subscribe, rowsStore.resets);
  const [earlierFor, setEarlierFor] = useState<string | null>(null);
  useEffect(() => {
    if (!reading) return;
    let held = true;
    rowsStore.holdTurns(threadId);
    hostInvoke<{ entries: Entry[]; before?: number | null }>('pull', {
      call: 'turns',
      args: { threadId, limitRows: TURN_ROWS },
    }).then(
      (page) => {
        if (!held) return;
        setEarlierFor(page?.before != null ? threadId : null);
        rowsStore.apply({ entries: page.entries, through: 0 });
      },
      () => {},
    );
    return () => {
      held = false;
      rowsStore.releaseTurns(threadId);
    };
  }, [threadId, reading, resets]);
  const rows = useRows((rows) => (reading ? rows.turns.get(threadId) : undefined));
  const entries = useMemo(
    () =>
      rows &&
      [...rows]
        .sort(([a], [b]) => a - b)
        .flatMap(([rowSeq, entries]) =>
          entries.map((entry) => (entry.kind === 'work' ? { ...entry, rowSeq } : entry)),
        ),
    [rows],
  );
  return { entries, hasEarlier: reading && earlierFor === threadId };
}
