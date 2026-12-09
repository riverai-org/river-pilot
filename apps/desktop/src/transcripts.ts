import type { AttachState } from './HostChip';
import type { Changes } from './rows';
import { isControlItem } from './state';
import type { Item, RuntimeEvent } from './types';

export const STARTUP_PREFETCH_LIMIT = 3;
export const STARTUP_PREFETCH_MAX_RTT_MS = 20;

export function shouldStartupPrefetch(attach: AttachState): boolean {
  if (attach.clientOnly) return false;
  if (
    attach.state === 'connecting' ||
    attach.state === 'reconnecting' ||
    attach.state === 'migrating' ||
    attach.state === 'incompatible'
  ) {
    return false;
  }
  if (attach.state === 'connected') {
    if (attach.rttMs !== undefined && attach.rttMs > STARTUP_PREFETCH_MAX_RTT_MS) return false;
    if (attach.samples?.some((sample) => sample > STARTUP_PREFETCH_MAX_RTT_MS)) return false;
  }
  return true;
}

export interface TranscriptStale {
  host: string;
  state?: 'offline' | 'syncing' | 'fetching';
  since?: string;
}

export interface TranscriptPage {
  threadId: string;
  items: Item[];
  related?: Item[];
  before: number | null;
  latestReplyId?: string | null;
  stale?: TranscriptStale;
}

export interface TranscriptState {
  items: Item[];
  loaded: boolean;
  loading: boolean;
  before: number | null;
  latestReplyId?: string | null;
  stale?: TranscriptStale;
  error?: string;
}

const empty: TranscriptState = { items: [], loaded: false, loading: false, before: null };

export function mergeItems(current: Item[], incoming: Item[]): Item[] {
  const items = new Map(current.map((item) => [item.id, item]));
  for (const item of incoming) items.set(item.id, mergeItem(items.get(item.id), item));
  return [...items.values()].sort((a, b) => (a.seq ?? Infinity) - (b.seq ?? Infinity));
}

const finished = (item: Item) => item.state === 'complete' || item.state === 'resolved';

const isActiveOffPage = (item: Item) =>
  (isControlItem(item) && item.state !== 'resolved') ||
  (item.kind === 'tool' && (item.state === 'pending' || item.state === 'running'));

/**
 * Whether the window keeps `held` over a running `incoming` copy: a finished
 * copy always beats a running one, and between running copies the owner's
 * `rev`, which numbers every write on its row and its live frames, decides.
 * COMPAT: a daemon from before `rev` sends none, and then the running copy
 * that arrived last wins; delete once no supported daemon lacks it.
 */
const keeps = (held: Item, incoming: Item) =>
  incoming.state === 'running' &&
  (finished(held) ||
    (held.state === 'running' &&
      held.rev !== undefined &&
      incoming.rev !== undefined &&
      incoming.rev < held.rev));

/** Rows from the change log are the items as stored: each replaces a copy it is not older than. */
function putItems(current: Item[], incoming: Item[]): Item[] {
  if (incoming.length === 1) {
    const item = incoming[0];
    const index = current.findLastIndex((entry) => entry.id === item.id);
    if (index !== -1) {
      const held = current[index];
      if (keeps(held, item)) return current;
      if (held.seq === item.seq) {
        const updated = current.slice();
        updated[index] = item;
        return updated;
      }
    } else if (
      !current.length ||
      (item.seq ?? Infinity) >= (current[current.length - 1].seq ?? Infinity)
    ) {
      return [...current, item];
    }
  }
  const items = new Map(current.map((item) => [item.id, item]));
  for (const item of incoming) {
    const held = items.get(item.id);
    items.set(item.id, held && keeps(held, item) ? held : item);
  }
  return [...items.values()].sort((a, b) => (a.seq ?? Infinity) - (b.seq ?? Infinity));
}

function mergeSingle(current: Item[], incoming: Item): Item[] {
  const index = current.findLastIndex((entry) => entry.id === incoming.id);
  if (index !== -1) {
    const item = mergeItem(current[index], incoming);
    if (item === current[index]) return current;
    if (item.seq === current[index].seq) {
      const updated = current.slice();
      updated[index] = item;
      return updated;
    }
  } else if (
    !current.length ||
    (incoming.seq ?? Infinity) >= (current[current.length - 1].seq ?? Infinity)
  ) {
    return [...current, incoming];
  }
  return mergeItems(current, [incoming]);
}

/** A reread never takes back an item the window holds as finished or as a newer write. */
function keepFinished(held: Item[], fetched: Item[]): Item[] {
  const kept = new Map(held.map((item) => [item.id, item]));
  return fetched.map((item) => {
    const mine = kept.get(item.id);
    return mine && ((finished(mine) && !finished(item)) || keeps(mine, item)) ? mine : item;
  });
}

function mergeItem(previous: Item | undefined, item: Item): Item {
  if (previous && keeps(previous, item)) return previous;
  if (
    previous &&
    (previous.state === 'resolved' || (previous.state === 'complete' && item.state === 'running'))
  )
    return previous;
  return { ...item, seq: previous?.seq ?? item.seq, at: previous?.at ?? item.at };
}

export function applyTranscriptEvent(items: Item[], event: RuntimeEvent): Item[] {
  if (event.kind === 'threadDeleted') return [];
  if (event.kind === 'retry' && event.discarded?.length) {
    const discarded = new Set(event.discarded);
    return items.filter((item) => !discarded.has(item.id));
  }
  if ((event.kind === 'item' || event.kind === 'notification') && event.item) {
    const incoming = event.item;
    const index = items.findIndex((item) => item.id === incoming.id);
    if (index !== -1) {
      const item = mergeItem(items[index], incoming);
      if (item === items[index]) return items;
      if (item.seq === items[index].seq) {
        const updated = items.slice();
        updated[index] = item;
        return updated;
      }
    }
    return mergeItems(items, [incoming]);
  }
  if (event.kind === 'reply' && event.human && event.itemId) {
    const index = items.findIndex((item) => item.id === event.itemId);
    if (index === -1 || items[index].reply) return items;
    const updated = items.slice();
    updated[index] = { ...items[index], reply: true, display: 'reply' };
    return updated;
  }
  if (event.kind === 'reply' && event.to && event.itemId) {
    const index = items.findIndex((item) => item.id === event.itemId);
    if (index === -1 || items[index].to === event.to) return items;
    const updated = items.slice();
    updated[index] = { ...items[index], to: event.to };
    return updated;
  }
  if (event.kind === 'thread' && event.items) {
    const loaded = new Set(items.map((item) => item.id));
    return mergeItems(
      items,
      event.items.filter((item) => loaded.has(item.id)),
    );
  }
  if (event.status && event.items) {
    const loaded = new Set(items.map((item) => item.id));
    const settled = event.items.filter((item) => loaded.has(item.id));
    return settled.length ? putItems(items, settled) : items;
  }
  // A daemon from before settled items rode the status event names none.
  if (event.status && ['idle', 'failed', 'disconnected', 'killed'].includes(event.status)) {
    return items.map((item) => {
      if (item.kind === 'approval' && item.state === 'pending')
        return { ...item, state: 'resolved' };
      if ((item.kind === 'reasoning' || item.kind === 'assistant') && item.state === 'running')
        return { ...item, state: 'complete' };
      return item;
    });
  }
  return items;
}

export interface TranscriptCacheBudget {
  /** Unsubscribed threads kept warm, most recently used first. */
  threads: number;
  /** Rough text bytes those threads may hold together. */
  bytes: number;
}

const DEFAULT_BUDGET: TranscriptCacheBudget = { threads: 64, bytes: 256 * 1024 * 1024 };
/** Maximum items kept for an idle thread once it has grown beyond its latest page. */
const IDLE_TRIM_ITEMS = 150;

function answerTarget(item: Item): string {
  if (item.kind !== 'user' && item.kind !== 'peer') return '';
  return item.answerTo ?? (item.id.startsWith('answer-') ? item.id.slice(7) : '');
}

function trimIdleItems(state: TranscriptState, keepCount: number): TranscriptState {
  if (!state.loaded || state.items.length <= keepCount) return state;
  const split = state.items.length - keepCount;
  const tail = state.items.slice(split);
  const persistedAnswers = new Set<string>();
  for (const item of state.items) {
    const questionId = answerTarget(item);
    if (questionId) persistedAnswers.add(questionId);
  }
  const referenced = new Set<string>();
  for (const item of tail) {
    const questionId = answerTarget(item);
    if (questionId) referenced.add(questionId);
  }
  const retainedPrefix = state.items
    .slice(0, split)
    .filter(
      (item) =>
        isActiveOffPage(item) ||
        (item.kind === 'question' &&
          (referenced.has(item.id) ||
            (item.state === 'resolved' &&
              !item.request?.dismissed &&
              !!item.request?.questions?.some((question) => question.answer) &&
              !persistedAnswers.has(item.id)))),
    );
  const droppedCount = split - retainedPrefix.length;
  if (droppedCount === 0) return state;
  // Only items from the contiguous loaded range bound `before`; off-page items
  // with `seq < state.before` (`page.related` or `reconcileControls`) must not
  // drag `before` backward and skip unloaded history.
  let floor = Infinity;
  for (const item of tail) {
    if (
      item.seq !== undefined &&
      (state.before === null || item.seq >= state.before) &&
      item.seq < floor
    )
      floor = item.seq;
  }
  // Keep `latestReplyId` current with the newest assistant reply/notification
  // (matching `Store::transcript_page`), so trimming a one-page thread or a
  // newly streamed report still lets `ThreadChat` recover the report above the
  // composer on return.
  const latestReply = state.items.findLast((item) => item.reply || item.notification);
  const latestReplyId = latestReply
    ? latestReply.id
    : state.before === null
      ? null
      : state.latestReplyId;
  return {
    ...state,
    items: retainedPrefix.length ? [...retainedPrefix, ...tail] : tail,
    before: Number.isFinite(floor) ? floor : state.before,
    latestReplyId,
  };
}

/**
 * Transcripts stay warm after the user leaves them, so coming back renders
 * on the next frame: an entry is dropped only when the budget of idle
 * threads is exceeded, oldest first, and never while something shows it.
 * Item rows from the change log and the live lane keep every cached entry
 * current; a page applies the rows that arrived while it was in flight.
 */
export function createTranscriptCache(
  fetchPage: (threadId: string, before?: number) => Promise<TranscriptPage>,
  budget: TranscriptCacheBudget = DEFAULT_BUDGET,
  isPeerThread: (threadId: string, host?: string) => boolean = () => false,
) {
  /** A change to a transcript's items, given the oldest loaded page's cursor. */
  type Update = (items: Item[], before: number | null) => Item[];
  type Entry = {
    state: TranscriptState;
    request?: Promise<void>;
    /** Changes that arrived while `request` was in flight, laid over its page. */
    updates: Update[];
    /** Read the latest page again once `request` settles. */
    again?: 'latest' | 'rebuild';
    /** A reread failed: its retry reads the latest page, not older history. */
    stale?: 'latest' | 'rebuild';
    /** A reread was deferred while unsubscribed; rebuild from the latest page on next visit. */
    needsRefresh?: boolean;
    /** Monotonic tick of the last visit, for eviction order. */
    used: number;
    /** Largest single latest-page size fetched, so trimming only drops extra growth. */
    pageSize: number;
    /**
     * A thread this window created whose host has not confirmed it: empty
     * and loaded from the start, kept current by its rows, and never read
     * from the host or evicted until `confirmed`.
     */
    held?: boolean;
    /** A reread asked for while held, run once confirmed. */
    heldReread?: boolean;
  };
  const entries = new Map<string, Entry>();
  const deleted = new Set<string>();
  const listeners = new Map<string, Set<() => void>>();
  const observers = new Set<(threadId: string) => void>();
  const notify = (threadId: string) => {
    listeners.get(threadId)?.forEach((listener) => listener());
    observers.forEach((observer) => observer(threadId));
  };
  let clock = 0;
  const touch = (entry: Entry) => {
    entry.used = ++clock;
  };
  const size = (entry: Entry) =>
    entry.state.items.reduce((total, item) => total + (item.text?.length ?? 0), 0);

  /** Drops idle entries, least recently visited first, until within budget. */
  let evictScheduled = false;
  function scheduleEvict() {
    if (evictScheduled) return;
    evictScheduled = true;
    queueMicrotask(() => {
      evictScheduled = false;
      evict();
    });
  }
  function evict() {
    const idle = [...entries]
      .filter(([threadId, entry]) => !listeners.has(threadId) && !entry.held)
      .sort(([, a], [, b]) => b.used - a.used);
    let count = 0;
    let bytes = 0;
    for (const [threadId, entry] of idle) {
      if (!entry.request) {
        const trimmed = trimIdleItems(entry.state, Math.max(IDLE_TRIM_ITEMS, entry.pageSize));
        if (trimmed !== entry.state) entry.state = trimmed;
      }
      count += 1;
      bytes += size(entry);
      if (count <= budget.threads && bytes <= budget.bytes) continue;
      entries.delete(threadId);
      entry.state = empty;
      entry.updates = [];
    }
  }

  function load(
    threadId: string,
    initial: Item[],
    earlier: boolean,
    beforeCommit?: () => void,
    replace: false | 'latest' | 'rebuild' = false,
  ) {
    let entry = entries.get(threadId);
    if (entry?.request) return entry.request;
    if (entry?.held) return Promise.resolve();
    if (!replace && entry?.state.loaded && (!earlier || entry.state.before === null))
      return Promise.resolve();
    if (!entry) {
      entry = {
        state: { ...empty, items: mergeItems(initial, []) },
        updates: [],
        used: 0,
        pageSize: 0,
      };
      entries.set(threadId, entry);
    }
    const target = entry;
    const mode = replace === 'latest' && target.stale === 'rebuild' ? 'rebuild' : replace;
    touch(target);
    const before = earlier ? (target.state.before ?? undefined) : undefined;
    if (!mode) target.state = { ...target.state, loading: true, error: undefined };
    target.updates = [];
    target.request = fetchPage(threadId, before)
      .then((page) => {
        if (entries.get(threadId) !== target) return;
        if (page.threadId !== threadId)
          throw new Error(`Transcript page for ${page.threadId} does not belong to ${threadId}`);
        if (!earlier && page.items.length > target.pageSize) target.pageSize = page.items.length;
        const fetched = [...page.items, ...(page.related ?? [])];
        const floor =
          page.before === null
            ? -Infinity
            : Math.min(...page.items.map((item) => item.seq ?? Infinity));
        const keptOlder =
          mode === 'rebuild'
            ? mergeItems(
                target.state.items.filter(
                  (item) => (item.seq ?? Infinity) < floor && isActiveOffPage(item),
                ),
                initial,
              )
            : target.state.items.filter((item) => (item.seq ?? Infinity) < floor);
        const base = mode
          ? putItems(keptOlder, keepFinished(target.state.items, fetched))
          : mergeItems(fetched, target.state.items);
        const items = target.updates.reduce(
          (current, update) => update(current, page.before),
          base,
        );
        beforeCommit?.();
        if (mode) target.stale = undefined;
        target.state = {
          items,
          before: page.before,
          latestReplyId:
            page.latestReplyId === undefined ? target.state.latestReplyId : page.latestReplyId,
          stale: earlier ? target.state.stale : page.stale,
          loaded: true,
          loading: false,
        };
        if (!listeners.has(threadId)) scheduleEvict();
      })
      .catch((error: unknown) => {
        if (entries.get(threadId) !== target) return;
        if (mode) target.stale = target.stale === 'rebuild' ? 'rebuild' : mode;
        target.state = {
          ...target.state,
          loading: false,
          error: `Could not load messages: ${String(error)}`,
        };
      })
      .finally(() => {
        target.request = undefined;
        target.updates = [];
        if (entries.get(threadId) !== target) return;
        notify(threadId);
        if (!target.again) return;
        const staleGap =
          target.state.stale?.state === 'fetching' ||
          (!!target.state.stale && !target.state.stale.state);
        const nextMode =
          target.again === 'rebuild' || target.stale === 'rebuild' || staleGap
            ? 'rebuild'
            : target.again;
        target.again = undefined;
        void load(threadId, [], false, undefined, nextMode);
      });
    notify(threadId);
    return target.request;
  }

  function seed(threadId: string, reread = false) {
    entries.set(threadId, {
      state: { items: [], loaded: true, loading: false, before: null },
      updates: [],
      used: ++clock,
      pageSize: 0,
      held: true,
      heldReread: reread,
    });
  }

  function update(threadId: string, change: Update) {
    const entry = entries.get(threadId);
    if (!entry) return;
    if (entry.request) entry.updates.push(change);
    // Before its first page lands a transcript has no floor; the page
    // applies the change against its own.
    if (entry.request && !entry.state.loaded) return;
    const items = change(entry.state.items, entry.state.before);
    if (items === entry.state.items) return;
    entry.state = { ...entry.state, items };
    notify(threadId);
    if (!listeners.has(threadId)) scheduleEvict();
  }

  return {
    get(threadId: string): TranscriptState {
      return entries.get(threadId)?.state ?? empty;
    },
    subscribe(threadId: string, listener: () => void) {
      const subscriptions = listeners.get(threadId) ?? new Set();
      subscriptions.add(listener);
      listeners.set(threadId, subscriptions);
      const entry = entries.get(threadId);
      if (entry) {
        touch(entry);
        if (entry.needsRefresh) {
          entry.needsRefresh = false;
          if (entry.request) entry.again = 'rebuild';
          else if (entry.state.loaded) void load(threadId, [], false, undefined, 'rebuild');
          else if (entry.state.error) void load(threadId, [], false);
        }
      }
      return () => {
        subscriptions.delete(listener);
        if (subscriptions.size || listeners.get(threadId) !== subscriptions) return;
        listeners.delete(threadId);
        // The page stays warm for the next visit; only the budget evicts.
        queueMicrotask(() => {
          if (listeners.has(threadId)) return;
          // Under PEER_TAIL, the owner stops broadcasting items while a peer
          // thread is not shown: mark warm peer entries for a background
          // refresh on next visit so a stale cache never wins over a deferred
          // replica (including against older hubs without transcript-stale).
          const current = entries.get(threadId);
          if (
            current &&
            !current.held &&
            isPeerThread(threadId) &&
            (current.request || current.state.loaded || current.state.error)
          ) {
            current.needsRefresh = true;
          }
          evict();
        });
      };
    },
    ensure(threadId: string, initial: Item[] = []) {
      const entry = entries.get(threadId);
      if (entry && initial.length) {
        if (entry.request) {
          entry.updates.push((current) => {
            const present = new Set(current.map((item) => item.id));
            const missing = initial.filter((item) => !present.has(item.id));
            return missing.length ? mergeItems(current, missing) : current;
          });
        }
        const loaded = new Set(entry.state.items.map((item) => item.id));
        const missing = initial.filter((item) => !loaded.has(item.id));
        if (missing.length) {
          entry.state = { ...entry.state, items: mergeItems(entry.state.items, missing) };
          notify(threadId);
        }
      }
      if (entry?.needsRefresh) {
        entry.needsRefresh = false;
        if (entry.request) {
          entry.again = 'rebuild';
          return entry.request;
        }
        if (entry.state.loaded) return load(threadId, initial, false, undefined, 'rebuild');
      }
      if (
        entry &&
        !entry.held &&
        !entry.request &&
        entry.state.loaded &&
        isPeerThread(threadId) &&
        !listeners.has(threadId)
      ) {
        return load(threadId, initial, false, undefined, 'rebuild');
      }
      return load(threadId, initial, false);
    },
    /**
     * Loads the latest page of threads the user is likely to open next,
     * a few at a time, so switching to them never shows a placeholder.
     * Already-warm threads cost nothing.
     */
    prefetch(threadIds: string[], concurrency = 3): Promise<void> {
      const wanted = threadIds.filter((threadId) => !entries.get(threadId)?.state.loaded);
      let next = 0;
      const worker = async () => {
        while (next < wanted.length) {
          await load(wanted[next++], [], false).catch(() => {});
        }
      };
      return Promise.all(Array.from({ length: Math.min(concurrency, wanted.length) }, worker)).then(
        () => evict(),
      );
    },
    earlier(threadId: string, beforeCommit?: () => void) {
      const stale = entries.get(threadId)?.stale;
      if (stale) return load(threadId, [], false, beforeCommit, stale);
      return load(threadId, [], true, beforeCommit);
    },
    /**
     * The host's open controls (questions, approvals, alerts) of these
     * threads, from a fresh snapshot: a cached control it no longer lists was
     * resolved or dismissed while the window was away, and leaves the cache;
     * one it lists that the cache lacks was raised while the window was
     * away, often before the pages read since, and joins the cache. Both
     * apply again over a page read in flight, in the order snapshots came.
     */
    reconcileControls(threadIds: Iterable<string>, open: readonly Item[]) {
      const live = new Set(open.map((item) => `${item.threadId}:${item.id}`));
      for (const threadId of threadIds) {
        const entry = entries.get(threadId);
        if (!entry) continue;
        // Only what the cache holds now: a page read in flight may hold an
        // item raised after this snapshot was read.
        const gone = new Set(
          entry.state.items
            .filter((item) => isActiveOffPage(item) && !live.has(`${threadId}:${item.id}`))
            .map((item) => item.id),
        );
        const raised = open.filter((item) => item.threadId === threadId && isActiveOffPage(item));
        const change: Update = (current) => {
          const kept = current.filter((item) => !gone.has(item.id) || !isActiveOffPage(item));
          const held = new Set(kept.map((item) => item.id));
          const missing = raised.filter((item) => !held.has(item.id));
          if (missing.length) return mergeItems(kept, missing);
          return kept.length === current.length ? current : kept;
        };
        // Unlike `update`, applied before the first page too: it needs no
        // floor, and the next snapshot's removals must see what this added.
        if (entry.request) entry.updates.push(change);
        const items = change(entry.state.items, entry.state.before);
        if (items === entry.state.items) continue;
        entry.state = { ...entry.state, items };
        notify(threadId);
        if (!listeners.has(threadId)) scheduleEvict();
      }
    },
    /**
     * Forgets every cached page and in-flight request: they are from a store
     * that was replaced. Subscribed threads load their first page again.
     */
    reset() {
      for (const [threadId, entry] of [...entries]) {
        entries.delete(threadId);
        // A thread its host has not confirmed holds nothing to read yet; it
        // is read once confirmed, as a subscribed one is read now.
        if (entry.held) seed(threadId, true);
        else if (listeners.has(threadId)) void load(threadId, [], false);
        notify(threadId);
      }
    },
    /**
     * Thread `threadId`, which this window is creating, as a loaded empty
     * transcript: nothing reads it from its host until `confirmed`.
     */
    created(threadId: string) {
      if (entries.has(threadId)) return;
      seed(threadId);
      notify(threadId);
    },
    /** The host confirmed thread `threadId`: it reads like any other from now on. */
    confirmed(threadId: string) {
      const entry = entries.get(threadId);
      if (!entry?.held) return;
      entry.held = false;
      if (entry.heldReread) {
        entry.heldReread = false;
        void load(threadId, [], false, undefined, 'latest');
      } else if (!listeners.has(threadId) && isPeerThread(threadId)) {
        entry.needsRefresh = true;
      }
      if (!listeners.has(threadId)) scheduleEvict();
    },
    /** Drops thread `threadId`, created here and never confirmed. */
    forget(threadId: string) {
      if (!entries.get(threadId)?.held) return;
      entries.delete(threadId);
      notify(threadId);
    },
    /**
     * Reads the latest page of subscribed transcripts again and replaces what
     * it covers: a page read before the tail's cursor misses the rows between.
     * Unsubscribed warm entries are marked to refresh in the background on
     * their next visit so reconnects do not fire a burst of RPCs.
     */
    reread(threadIds: Iterable<string> = entries.keys(), rebuild = false) {
      for (const threadId of [...threadIds]) {
        const entry = entries.get(threadId);
        if (!entry) continue;
        if (rebuild) entry.stale = 'rebuild';
        const staleGap =
          rebuild ||
          entry.stale === 'rebuild' ||
          entry.state.stale?.state === 'fetching' ||
          (!!entry.state.stale && !entry.state.stale.state);
        if (entry.held) entry.heldReread = true;
        else if (!listeners.has(threadId)) {
          if (entry.request || entry.state.loaded || entry.state.error) entry.needsRefresh = true;
        } else if (entry.request) {
          entry.again = entry.again === 'rebuild' || staleGap ? 'rebuild' : 'latest';
        } else if (entry.state.loaded) {
          void load(threadId, [], false, undefined, staleGap ? 'rebuild' : 'latest');
        } else if (entry.state.error) void load(threadId, [], false);
      }
    },
    /** Calls `observer` with the thread of every change to a cached transcript. */
    observe(observer: (threadId: string) => void) {
      observers.add(observer);
      return () => {
        observers.delete(observer);
      };
    },
    /** Item rows from the change log: each replaces its item, a tombstone removes it. */
    applyRows(changes: Changes) {
      for (const threadId of changes.deletedThreads) {
        if (!entries.delete(threadId)) continue;
        notify(threadId);
      }
      const byThread = new Map<string, { items: Item[]; gone: Set<string> }>();
      const group = (threadId: string) => {
        const found = byThread.get(threadId) ?? { items: [], gone: new Set<string>() };
        byThread.set(threadId, found);
        return found;
      };
      for (const item of changes.items) group(item.threadId).items.push(item);
      for (const { threadId, id } of changes.deletedItems) {
        group(threadId).gone.add(id);
        deleted.add(`${threadId}\0${id}`);
      }
      for (const [threadId, { items, gone }] of byThread) {
        // Rows older than the loaded pages belong to a page not loaded yet;
        // only those already shown take their new copy.
        update(threadId, (current, floor) => {
          const kept = gone.size ? current.filter((item) => !gone.has(item.id)) : current;
          const shown = new Set(kept.map((item) => item.id));
          const fresh = items.filter(
            (item) =>
              floor === null || shown.has(item.id) || (item.seq !== undefined && item.seq > floor),
          );
          return fresh.length ? putItems(kept, fresh) : kept;
        });
      }
    },
    /**
     * A running item's newest copy from the live lane. A frame can trail its
     * item's tombstone; item ids are never reused, so a deleted one stays gone.
     */
    applyLive(threadId: string, item: Item) {
      if (deleted.has(`${threadId}\0${item.id}`)) return;
      update(threadId, (current) => mergeSingle(current, item));
    },
    /** A runtime event, for a client that does not tail the log. */
    apply(event: RuntimeEvent) {
      if (event.kind === 'threadDeleted' || event.thread?.deleted) {
        if (entries.delete(event.threadId)) notify(event.threadId);
        return;
      }
      update(event.threadId, (items) => applyTranscriptEvent(items, event));
      if (
        !listeners.has(event.threadId) &&
        (event.kind === 'thread' ||
          event.kind === 'status' ||
          event.kind === 'tools' ||
          (event.kind === 'retry' && !!event.discarded?.length))
      ) {
        const entry = entries.get(event.threadId);
        if (entry && isPeerThread(event.threadId, event.thread?.host)) {
          if (entry.held) entry.heldReread = true;
          else if (entry.request || entry.state.loaded || entry.state.error)
            entry.needsRefresh = true;
        }
      }
      if (
        event.kind === 'thread' &&
        event.items &&
        event.thread?.forkedFrom &&
        !event.thread.setup
      ) {
        const entry = entries.get(event.threadId);
        if (entry?.request) entry.again = entry.again ?? 'latest';
        else if (entry?.state.loaded) void load(event.threadId, [], false, undefined, 'latest');
      }
    },
  };
}

export type TranscriptCache = ReturnType<typeof createTranscriptCache>;
