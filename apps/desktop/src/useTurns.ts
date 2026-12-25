import { useCallback, useContext, useEffect, useMemo, useSyncExternalStore } from 'react';
import { DaemonCapabilities } from './hooks';
import { hostInvoke } from './provisional';
import { type Entry, rowsStore, useRows } from './rows';
import type { TurnEntry } from './transcriptView';
import type { Item } from './types';

/** The daemon capability that answers `pull`, a turns read for any thread. */
const PULL = 'pull';
/**
 * The daemon capability that reads its own threads' rows whole and the items
 * of one span of them (`link::TRANSCRIPT_ROWS`): a window shows such a thread
 * from its rows.
 */
export const TRANSCRIPT_ROWS = 'transcript_rows';
/** The bytes one turns read asks for: the most a `pull` reply carries (`MAX_BYTES` in `core/src/sync.rs`). */
const CHUNK_BYTES = 60 * 1024;
/** The threads whose rows stay held after the window leaves them, most recently read first. */
export const KEPT_THREADS = 64;

/** How far a thread's rows are read, newest first. */
interface Paging {
  /** The row store's bootstrap count they were read in: a bootstrap drops every row. */
  resets: number;
  full: boolean;
  loaded: boolean;
  /** The `before` of the next older read; null once the oldest row is held. */
  before: number | null;
  request?: Promise<void>;
  error?: string;
  /** The read that failed refreshed the newest rows (`latest`), so a retry refreshes them again. */
  failedLatest?: boolean;
  /** The views showing the thread: a thread one shows is never let go. */
  shown: number;
  /** The questions the read rows' answers reply to, which may lie in rows not read. */
  related: Item[];
  /** The thread's latest reply or notification, as its newest page named it. */
  latestReplyId?: string | null;
}

const paging = new Map<string, Paging>();
const subscribers = new Set<() => void>();
let version = 0;

function changed() {
  version += 1;
  subscribers.forEach((subscriber) => subscriber());
}

function subscribe(subscriber: () => void) {
  subscribers.add(subscriber);
  return () => {
    subscribers.delete(subscriber);
  };
}

/** Calls `subscriber` whenever a thread's rows are read or a read ends. */
export const subscribeTurnReads = subscribe;

/**
 * Whether `threadId`'s first whole read has started and not landed: a thread
 * shown from its rows shows none of its items until it does.
 */
export function turnsFirstReadPending(threadId: string): boolean {
  const state = paging.get(threadId);
  return (
    !!state &&
    state.full &&
    !state.loaded &&
    state.resets === rowsStore.resets() &&
    (!!state.request || state.error !== undefined)
  );
}

/** Lets go of the rows of threads past `KEPT_THREADS`, least recently read first, none on screen. */
function evict() {
  let kept = 0;
  for (const [threadId, state] of [...paging].reverse()) {
    if (state.shown > 0 || ++kept <= KEPT_THREADS) continue;
    paging.delete(threadId);
    rowsStore.releaseTurns(threadId);
  }
}

function current(threadId: string, full: boolean): Paging | undefined {
  const state = paging.get(threadId);
  return state && state.resets === rowsStore.resets() && state.full === full ? state : undefined;
}

/**
 * Reads `threadId`'s rows before `state.before` (the newest when not loaded,
 * or with `latest`), one chunk, calling `beforeCommit` just before they join
 * the row store. A `latest` read refreshes the newest rows and keeps the
 * cursor of the older ones.
 */
function read(
  threadId: string,
  state: Paging,
  beforeCommit?: () => void,
  latest = false,
): Promise<void> {
  if (state.request) return state.request;
  const older = state.loaded && state.before !== null && !latest;
  state.error = undefined;
  state.failedLatest = undefined;
  if (state.full) rowsStore.readingTurns(threadId);
  state.request = hostInvoke<{
    entries: Entry[];
    before?: number | null;
    asOf?: number;
    related?: Item[];
    latestReplyId?: string | null;
  }>('pull', {
    call: 'turns',
    args: {
      threadId,
      limitBytes: CHUNK_BYTES,
      ...(older ? { before: state.before } : {}),
      ...(state.full ? { full: true } : {}),
    },
  })
    .then(
      (page) => {
        if (paging.get(threadId) !== state) return;
        beforeCommit?.();
        const kept = latest && state.loaded;
        const floor = (kept ? state.before : page.before) ?? -Infinity;
        if (state.full) rowsStore.settleTurns(threadId, page.entries, floor, page.asOf ?? Infinity);
        else rowsStore.apply({ entries: page.entries, through: 0 });
        if (!kept) state.before = page.before ?? null;
        state.loaded = true;
        if (page.latestReplyId !== undefined) state.latestReplyId = page.latestReplyId;
        if (page.related?.length) {
          const known = new Set(state.related.map((item) => item.id));
          state.related = [...state.related, ...page.related.filter((item) => !known.has(item.id))];
        }
      },
      (error: unknown) => {
        if (paging.get(threadId) !== state) return;
        if (state.full)
          rowsStore.settleTurns(
            threadId,
            [],
            state.loaded ? (state.before ?? -Infinity) : Infinity,
            Infinity,
          );
        state.error = String(error);
        state.failedLatest = latest && state.loaded;
      },
    )
    .finally(() => {
      state.request = undefined;
      changed();
    });
  changed();
  return state.request;
}

/**
 * After the change log may have skipped rows (`rowsStore.invalidate`, as on a
 * reconnect), reads the newest rows of every thread read whole again: a
 * running reply's text so far rides no change-log entry.
 */
function refresh() {
  for (const [threadId, state] of paging) {
    if (!state.full || !state.loaded || state.resets !== rowsStore.resets()) continue;
    const again = () => {
      if (paging.get(threadId) === state) void read(threadId, state, undefined, true);
    };
    if (state.request) void state.request.then(again);
    else again();
  }
}
let refreshing: (() => void) | undefined;

/** Starts holding `threadId`'s rows, or keeps the ones held, as the most recently read. */
function open(threadId: string, full: boolean): Paging {
  refreshing ??= rowsStore.onChanges((changes) => {
    if (changes.everything) refresh();
  });
  let state = current(threadId, full);
  if (state) {
    paging.delete(threadId);
  } else {
    if (paging.has(threadId)) rowsStore.releaseTurns(threadId);
    state = {
      resets: rowsStore.resets(),
      full,
      loaded: false,
      before: null,
      shown: 0,
      related: [],
    };
  }
  paging.set(threadId, state);
  rowsStore.holdTurns(threadId);
  if (full && !state.loaded) rowsStore.floorTurns(threadId, Infinity);
  return state;
}

/** Forgets every thread's paging: for tests. */
export function resetTurnPaging() {
  for (const threadId of paging.keys()) rowsStore.releaseTurns(threadId);
  paging.clear();
  changed();
}

export interface TurnRows {
  /** The held rows' entries in seq order; undefined before the first read lands. */
  entries: TurnEntry[] | undefined;
  loaded: boolean;
  loading: boolean;
  /** The `before` of the next older read; null once the oldest row is held. */
  before: number | null;
  /** Rows older than the ones read remain. */
  hasEarlier: boolean;
  error?: string;
  /** The questions the read rows' answers reply to, read whole with them. */
  related: Item[];
  /** The thread's latest reply or notification, from a whole read; null for none. */
  latestReplyId?: string | null;
  /**
   * Reads the next older chunk of rows, one at a time, or again the read
   * that failed, the first or a refresh of the newest; `beforeCommit` runs
   * just before the rows join the store.
   */
  loadOlder(beforeCommit?: () => void): Promise<void>;
}

const noRelated: Item[] = [];
const idle: Omit<TurnRows, 'loadOlder'> = {
  entries: undefined,
  loaded: false,
  loading: false,
  before: null,
  hasEarlier: false,
  related: noRelated,
};

/**
 * `threadId`'s turns while `wanted`, held in the row store and kept current
 * by the tail. With `full`, which needs `TRANSCRIPT_ROWS` of the thread's
 * owner, every entry other than work is read whole: the transcript is these
 * rows. Without, they are cut at 1 KiB, a preview shown while the items load.
 * The first read takes one chunk of rows bounded by bytes; `loadOlder` reads
 * the next. The rows of the last `KEPT_THREADS` threads stay held after the
 * window leaves them, so coming back reads nothing. Undefined entries when
 * not wanted or when the daemon does not answer `pull`. A read the daemon
 * refuses, such as for a thread so new it has no turn rows yet, paints
 * nothing: the item load, which reports its own failures, shows the thread.
 */
export function useTurns(threadId: string, wanted: boolean, full = false): TurnRows {
  const capabilities = useContext(DaemonCapabilities);
  const reading = wanted && capabilities.includes(PULL);
  const resets = useSyncExternalStore(rowsStore.subscribe, rowsStore.resets);
  useSyncExternalStore(subscribe, () => version);
  useEffect(() => {
    if (!reading) return;
    const state = open(threadId, full);
    state.shown += 1;
    if (!state.loaded && !state.error) void read(threadId, state);
    else if (state.failedLatest && !state.request) void read(threadId, state, undefined, true);
    evict();
    return () => {
      state.shown -= 1;
      evict();
    };
  }, [threadId, reading, full, resets]);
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
  const loadOlder = useCallback(
    (beforeCommit?: () => void) => {
      const state = current(threadId, full);
      if (state?.failedLatest) return read(threadId, state, beforeCommit, true);
      if (!state || (state.loaded ? state.before === null : !state.error)) return Promise.resolve();
      return read(threadId, state, beforeCommit);
    },
    [threadId, full],
  );
  const state = reading ? current(threadId, full) : undefined;
  if (!state) return { ...idle, loadOlder };
  return {
    entries: state.loaded ? entries : undefined,
    loaded: state.loaded,
    loading: !!state.request,
    before: state.before,
    hasEarlier: state.loaded && state.before !== null,
    error: state.error,
    related: state.related,
    latestReplyId: state.latestReplyId,
    loadOlder,
  };
}
