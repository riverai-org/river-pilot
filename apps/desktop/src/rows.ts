import { useEffect, useRef, useSyncExternalStore } from 'react';
import { isControlItem, markDeleted, wasDeleted } from './state';
import type { TurnEntry } from './transcriptView';
import type {
  Item,
  PullRequest,
  QueuedMessage,
  RuntimeEvent,
  Snapshot,
  Thread,
  ThreadActivity,
  Warp,
} from './types';

/** One changed row from the daemon's change log; `row` is `null` once it is gone. */
export interface Entry {
  seq: number;
  tbl: string;
  key: string;
  thread?: string;
  row: Record<string, unknown> | null;
}

/** The log's next rows after the app's cursor; `through` is the new cursor. */
export interface Batch {
  entries: Entry[];
  through: number;
  /** The store the seqs count in; a cursor from another one is void. */
  generation?: string;
}

/** What the app holds as rows: the sidebar and the open items of every thread. */
export interface Rows {
  through: number;
  threads: ReadonlyMap<string, Thread>;
  /** Open items by `threadId \0 id`: questions, approvals, alerts, running tools. */
  items: ReadonlyMap<string, Item>;
  /** Queued messages with the daemon's insertion order, `rowid`. */
  queued: ReadonlyMap<string, QueuedMessage & { order?: number }>;
  warps: ReadonlyMap<string, Warp>;
  /** Undelivered peer events by row key, to their recipient thread. */
  inbox: ReadonlyMap<string, string>;
  /** The `turns` rows of the threads held with `rowsStore.holdTurns`, by thread and row seq. */
  turns: ReadonlyMap<string, ReadonlyMap<number, TurnEntry[]>>;
}

/** What one batch changed, for the transcripts, the edit layer, and invalidated views. */
export interface Changes {
  threads: Thread[];
  deletedThreads: string[];
  /** Every item row in the batch, open or not, for loaded transcripts. */
  items: Item[];
  deletedItems: { threadId: string; id: string }[];
  /** Queued messages written in this batch. */
  queued: QueuedMessage[];
  /** Rows of the log's `events` table: usage, context, edits and the like. */
  events: { threadId: string; body: Record<string, unknown> }[];
  /** Every `prs` row in the batch; `pr` is `null` once the row is gone. */
  prs?: { id: string; pr: PullRequest | null }[];
  /** Every `requests` row in the batch: a request's `outcome` once it ended, as `canceled`. */
  requests?: { id: string; threadId?: string; outcome?: string }[];
  /** Peer threads a snapshot loaded again, replacing their queues without saying what changed. */
  reloaded?: string[];
  /** Each touched table, with the threads its entries named. */
  touched: Map<string, Set<string>>;
  /** Each table with rows gone in the batch, with the threads they named. */
  removed?: Map<string, Set<string>>;
  /** Each touched table, with the keys of its entries; absent when unknown. */
  keys?: Map<string, Set<string>>;
  /** Every row was replaced (a bootstrap): every derived view is stale. */
  everything?: boolean;
}

/**
 * Tables whose rows a peer's `river-pilot-changed` stands for until peers tail.
 * Not `prs`: every thread shares the PR index, so it would refetch on every
 * peer event.
 */
const PEER_RECORDS = ['artifacts', 'milestones', 'journal', 'workspaces', 'requests'];
/** What a peer thread's own state feeds: the waiting-on strip and closable threads. */
const PEER_THREAD = ['threads', 'queued_messages', 'requests'];

/** A peer's change this daemon does not replicate yet (`river-pilot-peer`). */
export interface PeerChange {
  threadId: string;
  changed?: boolean;
  event?: RuntimeEvent;
}

export const emptyRows: Rows = {
  through: 0,
  threads: new Map(),
  items: new Map(),
  queued: new Map(),
  warps: new Map(),
  inbox: new Map(),
  turns: new Map(),
};

export function isOpenItem(item: Item) {
  if (item.kind === 'system') return item.state !== 'resolved';
  if (item.kind === 'approval' || item.kind === 'question') return item.state === 'pending';
  return item.kind === 'tool' && (item.state === 'pending' || item.state === 'running');
}

function itemOf(row: Record<string, unknown>): Item {
  return { ...(row.body as Item), seq: row.seq as number };
}

function itemKey(key: string): { threadId: string; id: string } {
  const [threadId, id] = JSON.parse(key) as [string, string];
  return { threadId, id };
}

function turnKey(key: string): { threadId: string; seq: number } {
  const [threadId, seq] = JSON.parse(key) as [string, number];
  return { threadId, seq };
}

/** Cap on row-seq deduplication entries kept in `held` before pruning non-live/retired keys. */
export const HELD_MAX_ENTRIES = 8_192;

const pruneFloor = new WeakMap<Map<string, number>, number>();

function isLiveHeldKey(at: string, rows: Rows): boolean {
  const sep = at.indexOf('\0');
  if (sep === -1) return false;
  const tbl = at.slice(0, sep);
  const key = at.slice(sep + 1);
  switch (tbl) {
    case 'threads': {
      const thread = rows.threads.get(key);
      return thread !== undefined && thread.placement !== 'retired';
    }
    case 'warps':
      return rows.warps.has(key);
    case 'items': {
      const item = itemKey(key);
      return rows.items.has(`${item.threadId}\0${item.id}`);
    }
    case 'queued_messages':
      return rows.queued.has(key);
    case 'peer_inbox':
      return rows.inbox.has(key);
    case 'turns':
      return rows.turns.has(turnKey(key).threadId);
    default:
      return false;
  }
}

/**
 * Drops oldest non-live entries (closed items, consumed inbox rows, retired/deleted
 * threads, non-Row tables) once `held` crosses `maxEntries`, while preserving active
 * row keys and currently held `turns`.
 */
export function pruneHeld(held: Map<string, number>, rows: Rows, maxEntries = HELD_MAX_ENTRIES) {
  const threshold = Math.max(maxEntries, pruneFloor.get(held) ?? 0);
  if (held.size <= threshold) return;
  const removable: string[] = [];
  for (const at of held.keys()) {
    if (!isLiveHeldKey(at, rows)) removable.push(at);
  }
  const target = Math.floor(maxEntries / 2);
  const drop = Math.min(removable.length, Math.max(0, held.size - target));
  for (let i = 0; i < drop; i++) held.delete(removable[i]);
  if (held.size >= maxEntries) {
    pruneFloor.set(held, held.size + Math.max(1, target));
  } else {
    pruneFloor.delete(held);
  }
}

/**
 * Folds `batch` into `rows`, copying only the maps it touches. With `held`,
 * the seq last applied per row, an entry no newer than its row's is skipped:
 * the log is seq-ordered, so an older entry is a replay.
 */
export function applyBatch(
  rows: Rows,
  batch: Batch,
  held?: Map<string, number>,
  maxHeld = HELD_MAX_ENTRIES,
): { rows: Rows; changes: Changes } {
  const changes: Changes = {
    threads: [],
    deletedThreads: [],
    items: [],
    deletedItems: [],
    queued: [],
    events: [],
    touched: new Map(),
  };
  let threads: Map<string, Thread> | undefined;
  let items: Map<string, Item> | undefined;
  let queued: Map<string, QueuedMessage & { order?: number }> | undefined;
  let warps: Map<string, Warp> | undefined;
  let inbox: Map<string, string> | undefined;
  let turns: Map<string, ReadonlyMap<number, TurnEntry[]>> | undefined;
  const copied = new Map<string, Map<number, TurnEntry[]>>();
  for (const { tbl, key, thread, seq, row } of batch.entries) {
    if (tbl === 'turns' && !rows.turns.has(turnKey(key).threadId)) continue;
    if (held && tbl !== 'events') {
      const at = `${tbl}\0${key}`;
      if ((held.get(at) ?? -Infinity) >= seq) continue;
      held.delete(at);
      held.set(at, seq);
    }
    const touched = changes.touched.get(tbl) ?? new Set<string>();
    if (thread) touched.add(thread);
    changes.touched.set(tbl, touched);
    if (!row) {
      changes.removed ??= new Map();
      const removed = changes.removed.get(tbl) ?? new Set<string>();
      if (thread) removed.add(thread);
      changes.removed.set(tbl, removed);
    }
    changes.keys ??= new Map();
    const keys = changes.keys.get(tbl) ?? new Set<string>();
    keys.add(key);
    changes.keys.set(tbl, keys);
    switch (tbl) {
      case 'threads': {
        threads ??= new Map(rows.threads);
        if (row && (row.body as Thread).deleted) markDeleted(key);
        if (row && !wasDeleted(key)) {
          const body = row.body as Thread;
          threads.set(key, body);
          changes.threads.push(body);
        } else {
          threads.delete(key);
          changes.deletedThreads.push(key);
        }
        break;
      }
      case 'items': {
        items ??= new Map(rows.items);
        const at = itemKey(key);
        const id = `${at.threadId}\0${at.id}`;
        if (row) {
          const item = itemOf(row);
          changes.items.push(item);
          if (isOpenItem(item)) items.set(id, item);
          else items.delete(id);
        } else {
          items.delete(id);
          changes.deletedItems.push(at);
        }
        break;
      }
      case 'queued_messages': {
        queued ??= new Map(rows.queued);
        if (row) {
          queued.set(key, { ...(row.body as QueuedMessage), order: row.rowid as number });
          changes.queued.push(row.body as QueuedMessage);
        } else queued.delete(key);
        break;
      }
      case 'warps': {
        warps ??= new Map(rows.warps);
        if (row) warps.set(key, row.body as Warp);
        else warps.delete(key);
        break;
      }
      case 'peer_inbox': {
        inbox ??= new Map(rows.inbox);
        if (row && row.consumed === 0) inbox.set(key, row.recipient as string);
        else inbox.delete(key);
        break;
      }
      case 'events': {
        if (row && thread)
          changes.events.push({ threadId: thread, body: row.body as Record<string, unknown> });
        break;
      }
      case 'prs': {
        (changes.prs ??= []).push({ id: key, pr: row ? (row.body as PullRequest) : null });
        break;
      }
      case 'requests': {
        const outcome = (row?.body as { outcome?: unknown } | undefined)?.outcome;
        (changes.requests ??= []).push({
          id: key,
          threadId: thread,
          outcome: typeof outcome === 'string' ? outcome : undefined,
        });
        break;
      }
      case 'turns': {
        turns ??= new Map(rows.turns);
        const at = turnKey(key);
        let thread = copied.get(at.threadId);
        if (!thread) {
          thread = new Map(turns.get(at.threadId));
          copied.set(at.threadId, thread);
          turns.set(at.threadId, thread);
        }
        if (row) thread.set(at.seq, (row.body as { entries: TurnEntry[] }).entries);
        else thread.delete(at.seq);
        break;
      }
    }
  }
  if (changes.deletedThreads.length) {
    const gone = new Set(changes.deletedThreads);
    if (changes.deletedThreads.some((id) => (turns ?? rows.turns).has(id))) {
      turns = new Map(turns ?? rows.turns);
      for (const id of gone) turns.delete(id);
    }
    if ([...(items ?? rows.items).values()].some((item) => gone.has(item.threadId))) {
      items = new Map(items ?? rows.items);
      for (const [key, item] of items) if (gone.has(item.threadId)) items.delete(key);
    }
    if ([...(queued ?? rows.queued).values()].some((message) => gone.has(message.threadId))) {
      queued = new Map(queued ?? rows.queued);
      for (const [key, message] of queued) if (gone.has(message.threadId)) queued.delete(key);
    }
    if (held) {
      for (const at of [...held.keys()]) {
        if (at.startsWith('turns\0') && gone.has(turnKey(at.slice(6)).threadId)) held.delete(at);
        else if (at.startsWith('items\0') && gone.has(itemKey(at.slice(6)).threadId))
          held.delete(at);
      }
    }
  }
  const nextRows: Rows = {
    through: Math.max(rows.through, batch.through),
    threads: threads ?? rows.threads,
    items: items ?? rows.items,
    queued: queued ?? rows.queued,
    warps: warps ?? rows.warps,
    inbox: inbox ?? rows.inbox,
    turns: turns ?? rows.turns,
  };
  if (held) pruneHeld(held, nextRows, maxHeld);
  return {
    rows: nextRows,
    changes,
  };
}

/** A selector cached per `Rows` value, so a component re-renders only when its rows change. */
export function selector<T>(select: (rows: Rows) => T): (rows: Rows) => T {
  let last: { rows: Rows; value: T } | undefined;
  return (rows) => {
    if (last?.rows !== rows) last = { rows, value: select(rows) };
    return last.value;
  };
}

function memoMap<K, V, T>(derive: (map: ReadonlyMap<K, V>) => T) {
  let last: { map: ReadonlyMap<K, V>; value: T } | undefined;
  return (map: ReadonlyMap<K, V>) => {
    if (last?.map !== map) last = { map, value: derive(map) };
    return last.value;
  };
}

const threadList = memoMap((threads: ReadonlyMap<string, Thread>) =>
  [...threads.values()].sort((a, b) => a.position - b.position || a.id.localeCompare(b.id)),
);
const openItems = memoMap((items: ReadonlyMap<string, Item>) =>
  [...items.values()].sort((a, b) => (a.seq ?? 0) - (b.seq ?? 0)),
);
const alertCounts = memoMap((items: ReadonlyMap<string, Item>) => {
  const alerts: Record<string, number> = {};
  for (const item of items.values())
    if (item.kind === 'system' && isControlItem(item) && item.state !== 'resolved')
      alerts[item.threadId] = (alerts[item.threadId] ?? 0) + 1;
  return alerts;
});
const queuedList = memoMap((queued: Rows['queued']) =>
  [...queued.values()]
    .filter((message) => !message.answerTo)
    .sort((a, b) => (a.order ?? 0) - (b.order ?? 0)),
);
const inboxCounts = memoMap((inbox: ReadonlyMap<string, string>) => {
  const pending: Record<string, number> = {};
  for (const recipient of inbox.values()) pending[recipient] = (pending[recipient] ?? 0) + 1;
  return pending;
});
const warpList = memoMap((warps: ReadonlyMap<string, Warp>) => [...warps.values()]);

/** The snapshot fields rows decide; equal rows give identical arrays. */
export function snapshotOf(
  rows: Rows,
): Pick<Snapshot, 'threads' | 'items' | 'queued' | 'alerts' | 'inboxPending'> {
  return {
    threads: threadList(rows.threads),
    items: openItems(rows.items),
    queued: queuedList(rows.queued),
    alerts: alertCounts(rows.items),
    inboxPending: inboxCounts(rows.inbox),
  };
}

export function warpsOf(rows: Rows): Warp[] {
  return warpList(rows.warps);
}

type Listener = (changes: Changes) => void;

let current = emptyRows;
const subscribers = new Set<() => void>();
const changeListeners = new Set<Listener>();
const held = new Map<string, number>();
let resets = 0;

/** The app's one row store, fed by `river-pilot-rows`. */
export const rowsStore = {
  get: () => current,
  /** How many bootstraps replaced every row: a read from before one is void. */
  resets: () => resets,
  /** Replaces every row, as a bootstrap does. */
  reset(batch: Batch) {
    held.clear();
    pruneFloor.delete(held);
    resets += 1;
    const { rows, changes: applied } = applyBatch(emptyRows, batch, held);
    const changes = { ...applied, everything: true };
    current = rows;
    subscribers.forEach((subscriber) => subscriber());
    changeListeners.forEach((listener) => listener(changes));
    return changes;
  },
  apply(batch: Batch) {
    const { rows, changes } = applyBatch(current, batch, held);
    current = rows;
    subscribers.forEach((subscriber) => subscriber());
    changeListeners.forEach((listener) => listener(changes));
    return changes;
  },
  /**
   * Holds `threadId`'s `turns` rows from now on: tail entries before this
   * are not kept, so hold before reading a page of them.
   */
  holdTurns(threadId: string) {
    if (current.turns.has(threadId)) return;
    current = { ...current, turns: new Map(current.turns).set(threadId, new Map()) };
    subscribers.forEach((subscriber) => subscriber());
  },
  /** Stops holding `threadId`'s `turns` rows and drops them, with the seqs they were held at. */
  releaseTurns(threadId: string) {
    if (!current.turns.has(threadId)) return;
    for (const at of [...held.keys()])
      if (at.startsWith('turns\0') && turnKey(at.slice(6)).threadId === threadId) held.delete(at);
    const turns = new Map(current.turns);
    turns.delete(threadId);
    current = { ...current, turns };
    subscribers.forEach((subscriber) => subscriber());
  },
  /** Tells views about a peer's change; a peer's threads are not rows here. */
  peer({ threadId, changed, event }: PeerChange) {
    const structural =
      event &&
      (event.thread !== undefined ||
        event.queued !== undefined ||
        event.outstandingRequests !== undefined ||
        event.kind === 'threadDeleted');
    const tables = [
      ...(changed ? PEER_RECORDS : []),
      ...(event ? ['events'] : []),
      ...(structural ? PEER_THREAD : []),
    ];
    this.touched(tables, [threadId], event ? [{ threadId, body: event as never }] : []);
  },
  /**
   * Tells views that peer threads loaded again from a snapshot, with their
   * queues as it lists them (`queued`), as a bootstrap's rows do for this
   * host's own.
   */
  peersLoaded(threadIds: string[], queued: QueuedMessage[] = []) {
    this.touched(PEER_THREAD, threadIds, [], threadIds, queued);
  },
  /**
   * Tells views how a bootstrap's snapshot lists peer threads' queues: the
   * bootstrap's reset already said everything else changed.
   */
  peerQueues(queued: QueuedMessage[]) {
    if (queued.length) this.touched([], [], [], undefined, queued);
  },
  touched(
    tables: string[],
    threadIds: string[],
    events: Changes['events'],
    reloaded?: string[],
    queued: QueuedMessage[] = [],
  ) {
    const changes: Changes = {
      threads: [],
      deletedThreads: [],
      items: [],
      deletedItems: [],
      queued,
      events,
      touched: new Map(tables.map((table) => [table, new Set(threadIds)])),
      ...(reloaded ? { reloaded } : {}),
    };
    changeListeners.forEach((listener) => listener(changes));
  },
  /** Every derived view reads again: events it depends on may have been missed. */
  invalidate() {
    const changes: Changes = {
      threads: [],
      deletedThreads: [],
      items: [],
      deletedItems: [],
      queued: [],
      events: [],
      touched: new Map(),
      everything: true,
    };
    changeListeners.forEach((listener) => listener(changes));
  },
  subscribe(subscriber: () => void) {
    subscribers.add(subscriber);
    return () => void subscribers.delete(subscriber);
  },
  onChanges(listener: Listener) {
    changeListeners.add(listener);
    return () => void changeListeners.delete(listener);
  },
};

/**
 * Linked hosts' threads as the window last applied them. They are not rows
 * here: the app keeps them beside its rows and says so here each time they
 * change, for what watches every thread from outside the app's own state.
 */
let peerThreads: readonly Thread[] = [];
const peerWatchers = new Set<() => void>();
export const peerThreadsStore = {
  get: () => peerThreads,
  set(threads: readonly Thread[]) {
    if (threads === peerThreads) return;
    peerThreads = threads;
    peerWatchers.forEach((watcher) => watcher());
  },
  subscribe(watcher: () => void) {
    peerWatchers.add(watcher);
    return () => void peerWatchers.delete(watcher);
  },
};

/** A peer's threads as the window applies its events: empty until a snapshot. */
export const emptyPeers: Snapshot = {
  threads: [],
  items: [],
  queued: [],
  alerts: {},
  activity: {},
  inboxPending: {},
};

/**
 * The threads in a snapshot that another host owns, with their open items,
 * queue, alerts and inbox counts; edit totals carry over from `peers`.
 */
export function peersOf(
  snapshot: Partial<Pick<Snapshot, 'threads' | 'items' | 'queued' | 'alerts' | 'inboxPending'>>,
  self: string,
  peers: Snapshot,
): Snapshot {
  const threads = (snapshot.threads ?? []).filter(
    (thread) =>
      thread.host !== undefined &&
      thread.host !== self &&
      !thread.deleted &&
      !wasDeleted(thread.id),
  );
  const ids = new Set(threads.map((thread) => thread.id));
  const mine = <T>(record: Record<string, T> | undefined) =>
    Object.fromEntries(Object.entries(record ?? {}).filter(([id]) => ids.has(id)));
  return {
    threads,
    items: (snapshot.items ?? []).filter((item) => ids.has(item.threadId)),
    queued: (snapshot.queued ?? []).filter((message) => ids.has(message.threadId)),
    alerts: mine(snapshot.alerts),
    inboxPending: mine(snapshot.inboxPending),
    activity: peers.activity,
  };
}

/** What the window shows: this host's rows and the peer threads beside them. */
export function shownOf(
  rows: Rows,
  peers: Snapshot,
  activity: Record<string, ThreadActivity>,
): Pick<Snapshot, 'threads' | 'items' | 'queued' | 'alerts' | 'inboxPending' | 'activity'> {
  const local = snapshotOf(rows);
  const threads = peers.threads.filter((thread) => !rows.threads.has(thread.id));
  if (!threads.length) return { ...local, activity: { ...activity, ...peers.activity } };
  const ids = new Set(threads.map((thread) => thread.id));
  return {
    threads: [...local.threads, ...threads].sort(
      (a, b) => a.position - b.position || a.id.localeCompare(b.id),
    ),
    items: [...local.items, ...peers.items.filter((item) => ids.has(item.threadId))],
    queued: [...local.queued, ...peers.queued.filter((message) => ids.has(message.threadId))],
    alerts: { ...peers.alerts, ...local.alerts },
    inboxPending: { ...peers.inboxPending, ...local.inboxPending },
    activity: { ...activity, ...peers.activity },
  };
}

export function useRows<T>(select: (rows: Rows) => T): T {
  return useSyncExternalStore(rowsStore.subscribe, () => select(rowsStore.get()));
}

/** How long a view waits after the last change to its rows before it refetches. */
export const SETTLE_MS = 250;
/** The longest a stream of changes defers a view's refetch. */
export const SETTLE_MAX_MS = 1_000;

/**
 * Calls `load` when an entry for one of `tables` (of `thread`, when given)
 * arrives, or `also` says a batch matters: after `SETTLE_MS` of quiet, never
 * two at once, and once more if another change landed while one ran.
 * Returns the function that stops it.
 */
export function watchRows(
  tables: readonly string[],
  thread: string | undefined,
  load: () => unknown,
  also?: (changes: Changes) => boolean,
): () => void {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let running = false;
  let again = false;
  let active = true;
  const run = () => {
    timer = undefined;
    if (running) {
      again = true;
      return;
    }
    running = true;
    void Promise.resolve()
      .then(load)
      .catch(() => {})
      .finally(() => {
        running = false;
        if (active && again) {
          again = false;
          schedule();
        }
      });
  };
  let waiting = 0;
  const schedule = () => {
    const now = Date.now();
    if (timer === undefined) waiting = now;
    else if (now - waiting >= SETTLE_MAX_MS) return;
    clearTimeout(timer);
    timer = setTimeout(run, SETTLE_MS);
  };
  const stop = rowsStore.onChanges((changes) => {
    const hit = tables.some((table) => {
      const threads = changes.touched.get(table);
      return threads && (!thread || threads.has(thread));
    });
    if (hit || changes.everything || also?.(changes)) schedule();
  });
  return () => {
    active = false;
    clearTimeout(timer);
    stop();
  };
}

/** `watchRows` for a component, with `initial` also loading once on enable. */
export function useInvalidated(
  tables: readonly string[],
  thread: string | undefined,
  load: () => Promise<unknown>,
  enabled = true,
  initial = false,
  also?: (changes: Changes) => boolean,
) {
  const latest = useRef(load);
  const filter = useRef(also);
  useEffect(() => {
    latest.current = load;
    filter.current = also;
  });
  const key = tables.join(',');
  useEffect(() => {
    if (!enabled) return;
    const stop = watchRows(
      key.split(','),
      thread,
      () => latest.current(),
      (changes) => filter.current?.(changes) ?? false,
    );
    if (initial) void latest.current();
    return stop;
  }, [key, thread, enabled, initial]);
}
