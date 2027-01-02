import { useEffect, useRef, useSyncExternalStore } from 'react';
import { isControlItem, markDeleted, wasDeleted } from './state';
import { type TurnEntry, keepWhole } from './transcriptView';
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

/** The entries of a thread's held rows by item id, read once per batch. */
const entryIndex = new WeakMap<ReadonlyMap<number, TurnEntry[]>, Map<string, TurnEntry>>();
function heldEntries(thread: ReadonlyMap<number, TurnEntry[]> | undefined) {
  if (!thread?.size) return undefined;
  let index = entryIndex.get(thread);
  if (!index) {
    index = new Map();
    for (const entries of thread.values())
      for (const entry of entries) if (entry.kind !== 'work') index.set(entry.id, entry);
    entryIndex.set(thread, index);
  }
  return index;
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
 * the log is seq-ordered, so an older entry is a replay. With `floors`, a
 * `turns` row of a thread older than its floor that is not held is skipped:
 * it belongs to a page not read yet (`rowsStore.floorTurns`).
 */
export function applyBatch(
  rows: Rows,
  batch: Batch,
  held?: Map<string, number>,
  maxHeld = HELD_MAX_ENTRIES,
  floors?: ReadonlyMap<string, number>,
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
  let touchedThreads: Set<string> | undefined;
  for (const { tbl, key, thread, seq, row } of batch.entries) {
    if (tbl === 'turns') {
      const at = turnKey(key);
      const shown = rows.turns.get(at.threadId);
      if (!shown) continue;
      // A row reaching into the range read, as a refold that moved items across
      // its floor writes, is taken whole with the rows it replaces.
      const floor = floors?.get(at.threadId);
      const through = (row as { through?: number } | null)?.through ?? at.seq;
      if (floor !== undefined && through < floor && !shown.has(at.seq)) continue;
    }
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
        if (row && (row.body as Thread).deleted) markDeleted(key);
        if (row && !wasDeleted(key)) {
          threads ??= new Map(rows.threads);
          const body = row.body as Thread;
          threads.set(key, body);
          (touchedThreads ??= new Set()).add(key);
          changes.threads.push(body);
        } else {
          if ((threads ?? rows.threads).has(key)) {
            threads ??= new Map(rows.threads);
            threads.delete(key);
            (touchedThreads ??= new Set()).add(key);
          }
          changes.deletedThreads.push(key);
        }
        break;
      }
      case 'items': {
        const at = itemKey(key);
        const id = `${at.threadId}\0${at.id}`;
        if (row) {
          const item = itemOf(row);
          changes.items.push(item);
          if (isOpenItem(item)) {
            items ??= new Map(rows.items);
            items.set(id, item);
          } else if ((items ?? rows.items).has(id)) {
            items ??= new Map(rows.items);
            items.delete(id);
          }
        } else {
          if ((items ?? rows.items).has(id)) {
            items ??= new Map(rows.items);
            items.delete(id);
          }
          changes.deletedItems.push(at);
        }
        break;
      }
      case 'queued_messages': {
        if (row) {
          queued ??= new Map(rows.queued);
          queued.set(key, { ...(row.body as QueuedMessage), order: row.rowid as number });
          changes.queued.push(row.body as QueuedMessage);
        } else if ((queued ?? rows.queued).has(key)) {
          queued ??= new Map(rows.queued);
          queued.delete(key);
        }
        break;
      }
      case 'warps': {
        if (row) {
          warps ??= new Map(rows.warps);
          warps.set(key, row.body as Warp);
        } else if ((warps ?? rows.warps).has(key)) {
          warps ??= new Map(rows.warps);
          warps.delete(key);
        }
        break;
      }
      case 'peer_inbox': {
        if (row && row.consumed === 0) {
          inbox ??= new Map(rows.inbox);
          inbox.set(key, row.recipient as string);
        } else if ((inbox ?? rows.inbox).has(key)) {
          inbox ??= new Map(rows.inbox);
          inbox.delete(key);
        }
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
        if (row) {
          const entries = (row.body as { entries: TurnEntry[] }).entries;
          thread.set(at.seq, keepWhole(entries, heldEntries(rows.turns.get(at.threadId))));
        } else thread.delete(at.seq);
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
  const nextThreads = threads ?? rows.threads;
  if (threads && touchedThreads) advanceThreadIndex(rows.threads, threads, touchedThreads);
  const nextRows: Rows = {
    through: Math.max(rows.through, batch.through),
    threads: nextThreads,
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

/** A selector cached per state value, preserving the previous result reference while `equals` holds. */
export function memoSelector<S, T>(
  select: (state: S) => T,
  equals: (a: T, b: T) => boolean = Object.is,
): (state: S) => T {
  let last: { state: S; value: T } | undefined;
  return (state) => {
    if (last && last.state === state) return last.value;
    const next = select(state);
    if (last && equals(last.value, next)) {
      last = { state, value: last.value };
      return last.value;
    }
    last = { state, value: next };
    return next;
  };
}

function memoMap<K, V, T>(derive: (map: ReadonlyMap<K, V>) => T, equals?: (a: T, b: T) => boolean) {
  let last: { map: ReadonlyMap<K, V>; value: T } | undefined;
  return (map: ReadonlyMap<K, V>) => {
    if (last && last.map === map) return last.value;
    const next = derive(map);
    if (last && equals?.(last.value, next)) {
      last = { map, value: last.value };
      return last.value;
    }
    last = { map, value: next };
    return next;
  };
}

function sameNumberRecord(a: Record<string, number>, b: Record<string, number>): boolean {
  if (a === b) return true;
  const keysA = Object.keys(a);
  const keysB = Object.keys(b);
  if (keysA.length !== keysB.length) return false;
  for (const key of keysA) if (a[key] !== b[key]) return false;
  return true;
}

function compareThreads(a: Thread, b: Thread): number {
  return a.position - b.position || a.id.localeCompare(b.id);
}

function sameRole(a: Thread['role'], b: Thread['role']): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return (
    a.kind === b.kind && (a.kind !== 'reviewer' || b.kind !== 'reviewer' || a.author === b.author)
  );
}

/**
 * Whether replacing `previous` with `next` affects sidebar sort order or tree structure
 * (`position`, `placement`, `warp`, `parent`, `delegation`, `role`, creation, or deletion).
 */
export function threadOrderAffected(
  previous: Thread | undefined,
  next: Thread | undefined,
): boolean {
  if (!previous || !next) return true;
  return (
    previous.position !== next.position ||
    previous.placement !== next.placement ||
    previous.warp !== next.warp ||
    previous.parent !== next.parent ||
    previous.delegation !== next.delegation ||
    !sameRole(previous.role, next.role)
  );
}

interface ThreadIndex {
  mapId: number;
  prevMapId?: number;
  /** Thread IDs patched in place from `prevMapId` with no change to `posVersion`. */
  updatedIds?: readonly string[];
  /** Monotonic version incremented only on thread add, delete, or `position` change. */
  posVersion: number;
  /** Monotonic version incremented when any sort/tree-affecting field changes. */
  structureVersion: number;
  /** Non-retired threads sorted by `compareThreads`. */
  live: Thread[];
  livePos: Map<string, number>;
  /** Retired threads sorted by `compareThreads`. */
  retired: Thread[];
  retiredPos: Map<string, number>;
}

const threadIndexCache = new WeakMap<ReadonlyMap<string, Thread>, ThreadIndex>();
let nextMapId = 1;
let nextPosVersion = 1;
let nextStructureVersion = 1;

function buildPositions(list: readonly Thread[]): Map<string, number> {
  const pos = new Map<string, number>();
  for (let i = 0; i < list.length; i++) pos.set(list[i].id, i);
  return pos;
}

function mergeSortedThreads(a: readonly Thread[], b: readonly Thread[]): Thread[] {
  if (!a.length) return b.length ? [...b] : [];
  if (!b.length) return [...a];
  const merged = new Array<Thread>(a.length + b.length);
  let i = 0;
  let j = 0;
  let k = 0;
  while (i < a.length && j < b.length) {
    merged[k++] = compareThreads(a[i], b[j]) <= 0 ? a[i++] : b[j++];
  }
  while (i < a.length) merged[k++] = a[i++];
  while (j < b.length) merged[k++] = b[j++];
  return merged;
}

function indexThreads(threads: ReadonlyMap<string, Thread>): ThreadIndex {
  const cached = threadIndexCache.get(threads);
  if (cached) return cached;
  const live: Thread[] = [];
  const retired: Thread[] = [];
  for (const thread of threads.values()) {
    if (thread.placement === 'retired') retired.push(thread);
    else live.push(thread);
  }
  live.sort(compareThreads);
  retired.sort(compareThreads);
  const built: ThreadIndex = {
    mapId: nextMapId++,
    posVersion: nextPosVersion++,
    structureVersion: nextStructureVersion++,
    live,
    livePos: buildPositions(live),
    retired,
    retiredPos: buildPositions(retired),
  };
  threadIndexCache.set(threads, built);
  return built;
}

function advanceThreadIndex(
  prevMap: ReadonlyMap<string, Thread>,
  nextMap: ReadonlyMap<string, Thread>,
  touchedIds: ReadonlySet<string>,
): void {
  const prev = threadIndexCache.get(prevMap);
  if (!prev) return;
  let liveNeedsSort = false;
  let retiredNeedsSort = false;
  let anyPosChanged = false;
  let structureChanged = false;
  const liveInPlace: string[] = [];
  const retiredInPlace: string[] = [];
  for (const id of touchedIds) {
    const before = prevMap.get(id);
    const after = nextMap.get(id);
    const wasRetired = before?.placement === 'retired';
    const isRetired = after?.placement === 'retired';
    const posChanged = !before || !after || before.position !== after.position;
    if (posChanged || wasRetired !== isRetired) anyPosChanged = true;
    if (threadOrderAffected(before, after)) structureChanged = true;
    if (before && after && !posChanged && wasRetired === isRetired) {
      if (isRetired) retiredInPlace.push(id);
      else liveInPlace.push(id);
    } else {
      if (before) {
        if (wasRetired) retiredNeedsSort = true;
        else liveNeedsSort = true;
      }
      if (after) {
        if (isRetired) retiredNeedsSort = true;
        else liveNeedsSort = true;
      }
    }
  }
  let live = prev.live;
  let livePos = prev.livePos;
  if (liveNeedsSort) {
    live = [];
    for (const thread of nextMap.values()) {
      if (thread.placement !== 'retired') live.push(thread);
    }
    live.sort(compareThreads);
    livePos = buildPositions(live);
  } else if (liveInPlace.length) {
    live = prev.live.slice();
    for (const id of liveInPlace) {
      const idx = prev.livePos.get(id);
      const entry = nextMap.get(id);
      if (idx !== undefined && entry) live[idx] = entry;
    }
  }
  let retired = prev.retired;
  let retiredPos = prev.retiredPos;
  if (retiredNeedsSort) {
    retired = [];
    for (const thread of nextMap.values()) {
      if (thread.placement === 'retired') retired.push(thread);
    }
    retired.sort(compareThreads);
    retiredPos = buildPositions(retired);
  } else if (retiredInPlace.length) {
    retired = prev.retired.slice();
    for (const id of retiredInPlace) {
      const idx = prev.retiredPos.get(id);
      const entry = nextMap.get(id);
      if (idx !== undefined && entry) retired[idx] = entry;
    }
  }
  const posVersion = anyPosChanged ? nextPosVersion++ : prev.posVersion;
  const structureVersion = structureChanged ? nextStructureVersion++ : prev.structureVersion;
  const updatedIds = anyPosChanged ? undefined : [...liveInPlace, ...retiredInPlace];
  threadIndexCache.set(nextMap, {
    mapId: nextMapId++,
    prevMapId: anyPosChanged ? undefined : prev.mapId,
    updatedIds,
    posVersion,
    structureVersion,
    live,
    livePos,
    retired,
    retiredPos,
  });
}

let lastAll:
  | {
      map: ReadonlyMap<string, Thread>;
      mapId: number;
      posVersion: number;
      all: Thread[];
      allPos: Map<string, number>;
    }
  | undefined;

function threadList(threads: ReadonlyMap<string, Thread>): Thread[] {
  if (lastAll && lastAll.map === threads) return lastAll.all;
  const idx = indexThreads(threads);
  if (lastAll && lastAll.posVersion === idx.posVersion && lastAll.all.length === threads.size) {
    if (idx.prevMapId === lastAll.mapId && idx.updatedIds) {
      const all = lastAll.all.slice();
      for (const id of idx.updatedIds) {
        const pos = lastAll.allPos.get(id);
        const entry = threads.get(id);
        if (pos !== undefined && entry) all[pos] = entry;
      }
      lastAll = {
        map: threads,
        mapId: idx.mapId,
        posVersion: idx.posVersion,
        all,
        allPos: lastAll.allPos,
      };
      return all;
    }
    const all = new Array<Thread>(lastAll.all.length);
    for (const [id, entry] of threads) {
      const pos = lastAll.allPos.get(id);
      if (pos !== undefined) all[pos] = entry;
    }
    lastAll = {
      map: threads,
      mapId: idx.mapId,
      posVersion: idx.posVersion,
      all,
      allPos: lastAll.allPos,
    };
    return all;
  }
  const all = mergeSortedThreads(idx.live, idx.retired);
  const allPos = buildPositions(all);
  lastAll = { map: threads, mapId: idx.mapId, posVersion: idx.posVersion, all, allPos };
  return all;
}

/** Non-retired threads sorted by position, cached without touching retired threads. */
export function liveThreadsOf(rows: Rows): Thread[] {
  return indexThreads(rows.threads).live;
}

/** Retired threads sorted by position, keeping its reference while retired threads are untouched. */
export function retiredThreadsOf(rows: Rows): Thread[] {
  return indexThreads(rows.threads).retired;
}

/** Monotonic version incremented only when sort/tree-affecting thread fields change. */
export function threadStructureVersionOf(rows: Rows): number {
  return indexThreads(rows.threads).structureVersion;
}
const openItems = memoMap((items: ReadonlyMap<string, Item>) =>
  [...items.values()].sort((a, b) => (a.seq ?? 0) - (b.seq ?? 0)),
);
const alertCounts = memoMap((items: ReadonlyMap<string, Item>) => {
  const alerts: Record<string, number> = {};
  for (const item of items.values())
    if (item.kind === 'system' && isControlItem(item) && item.state !== 'resolved')
      alerts[item.threadId] = (alerts[item.threadId] ?? 0) + 1;
  return alerts;
}, sameNumberRecord);
const queuedList = memoMap((queued: Rows['queued']) =>
  [...queued.values()]
    .filter((message) => !message.answerTo)
    .sort((a, b) => (a.order ?? 0) - (b.order ?? 0)),
);
const inboxCounts = memoMap((inbox: ReadonlyMap<string, string>) => {
  const pending: Record<string, number> = {};
  for (const recipient of inbox.values()) pending[recipient] = (pending[recipient] ?? 0) + 1;
  return pending;
}, sameNumberRecord);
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

/** Only the live tail carries evidence of a new local write. */
type Listener = (changes: Changes, batch?: Batch) => void;

let current = emptyRows;
const subscribers = new Set<() => void>();
const changeListeners = new Set<Listener>();
const held = new Map<string, number>();
const floors = new Map<string, number>();
/**
 * The tail's `turns` entries below the floor of a thread whose page read is
 * in flight (`readingTurns`), kept to lay over that page when it lands.
 */
const reading = new Map<string, Entry[]>();
let resets = 0;
let generation: Batch['generation'];

/** Keeps a tail entry for a page read in flight, rather than drop it below its thread's floor. */
function deferred(entry: Entry): boolean {
  if (entry.tbl !== 'turns') return false;
  const { threadId, seq } = turnKey(entry.key);
  const kept = reading.get(threadId);
  const through = (entry.row as { through?: number } | null)?.through ?? seq;
  if (!kept || through >= (floors.get(threadId) ?? -Infinity)) return false;
  if (current.turns.get(threadId)?.has(seq)) return false;
  kept.push(entry);
  return true;
}

/** Floor change emitted when `rowsStore` trims, reloads, or releases a thread's `turns` rows. */
export type TurnsFloorChange =
  | { kind: 'trim'; threadId: string; floor: number; keepIds: ReadonlySet<string> }
  | { kind: 'floor'; threadId: string; floor: number }
  | { kind: 'release'; threadId: string };

/** Question ID answered by `entry`, if any. */
export function answeredQuestionId(entry: TurnEntry): string | undefined {
  if (entry.kind !== 'user' && entry.kind !== 'peer') return undefined;
  if (entry.answerTo) return entry.answerTo;
  if (entry.message?.type === 'answer') return entry.message.question;
  if (entry.id.startsWith('answer-')) return entry.id.slice('answer-'.length);
  return undefined;
}

const turnsFloorListeners = new Set<(change: TurnsFloorChange) => void>();

function emitTurnsFloor(change: TurnsFloorChange) {
  turnsFloorListeners.forEach((listener) => listener(change));
}

/** The app's one row store, fed by `river-pilot-rows`. */
export const rowsStore = {
  get: () => current,
  /** How many bootstraps replaced every row: a read from before one is void. */
  resets: () => resets,
  /** The store whose sequence numbers the most recent bootstrap confirmed. */
  generation: () => generation,
  /** Replaces every row, as a bootstrap does. */
  reset(batch: Batch) {
    held.clear();
    pruneFloor.delete(held);
    floors.clear();
    reading.clear();
    resets += 1;
    generation = batch.generation;
    const { rows, changes: applied } = applyBatch(emptyRows, batch, held);
    const changes = { ...applied, everything: true };
    current = rows;
    subscribers.forEach((subscriber) => subscriber());
    changeListeners.forEach((listener) => listener(changes));
    return changes;
  },
  apply(batch: Batch) {
    const entries = reading.size
      ? batch.entries.filter((entry) => !deferred(entry))
      : batch.entries;
    const { rows, changes } = applyBatch(
      current,
      { ...batch, entries },
      held,
      HELD_MAX_ENTRIES,
      floors,
    );
    current = rows;
    if (floors.size) {
      const lowered = new Map<string, number>();
      for (const entry of entries) {
        if (entry.tbl !== 'turns' || !entry.row) continue;
        const { threadId, seq } = turnKey(entry.key);
        const floor = floors.get(threadId);
        if (
          floor !== undefined &&
          Number.isFinite(floor) &&
          seq < floor &&
          rows.turns.get(threadId)?.has(seq)
        ) {
          const prev = lowered.get(threadId);
          if (prev === undefined || seq < prev) lowered.set(threadId, seq);
        }
      }
      for (const [threadId, seq] of lowered) {
        floors.set(threadId, seq);
        emitTurnsFloor({ kind: 'floor', threadId, floor: seq });
      }
    }
    subscribers.forEach((subscriber) => subscriber());
    changeListeners.forEach((listener) => listener(changes, batch.through > 0 ? batch : undefined));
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
  /**
   * Takes `threadId`'s `turns` rows from the tail only where they reach row
   * seq `floor`, besides the rows held: a thread read by page whole holds its
   * older rows once a page reads them whole, not as a fold sends them cut.
   */
  floorTurns(threadId: string, floor: number) {
    floors.set(threadId, floor);
    if (floor !== Infinity) emitTurnsFloor({ kind: 'floor', threadId, floor });
  },
  /** Current `turns` row floor for `threadId`, if any. */
  turnsFloor(threadId: string): number | undefined {
    return floors.get(threadId);
  },
  /** A page of `threadId`'s rows is being read: tail rows below its floor wait for it. */
  readingTurns(threadId: string) {
    if (!reading.has(threadId)) reading.set(threadId, []);
  },
  /**
   * The page read for `threadId` landed: `entries`, read at log seq `asOf`,
   * join the store with the floor lowered to `floor`, replacing rows held at
   * the same seq, and so do the tail rows that waited for it and are newer
   * than it. A read that failed lands with
   * no entries and the floor it had.
   */
  settleTurns(threadId: string, entries: Entry[], floor: number, asOf: number) {
    const waited = reading.get(threadId) ?? [];
    reading.delete(threadId);
    floors.set(threadId, floor);
    if (floor !== Infinity) emitTurnsFloor({ kind: 'floor', threadId, floor });
    // A page read at the seq a row already holds may still be newer: a
    // running reply's text moves no log seq. It replaces that row; a row the
    // tail holds at a later seq stays.
    for (const entry of entries) {
      const at = `${entry.tbl}\0${entry.key}`;
      if (held.get(at) === entry.seq) held.delete(at);
    }
    // The page first, so the newer rows keep its whole strings (`keepWhole`).
    if (entries.length) this.apply({ entries, through: 0 });
    // A row the tail sent since the page was read, at the page's key or at
    // another a refold moved the item to, keeps the page's whole strings
    // where it holds the same item writes.
    const whole = new Map(
      entries.flatMap((entry) =>
        ((entry.row?.body as { entries?: TurnEntry[] } | undefined)?.entries ?? []).flatMap(
          (turn) => (turn.kind === 'work' ? [] : [[turn.id, turn] as const]),
        ),
      ),
    );
    const rows = current.turns.get(threadId);
    if (whole.size && rows) {
      let next: Map<number, TurnEntry[]> | undefined;
      for (const [seq, shown] of rows) {
        const kept = keepWhole(shown, whole);
        if (kept.some((turn, index) => turn !== shown[index]))
          (next ??= new Map(rows)).set(seq, kept);
      }
      if (next) {
        current = { ...current, turns: new Map(current.turns).set(threadId, next) };
        subscribers.forEach((subscriber) => subscriber());
      }
    }
    const newer = waited.filter((entry) => entry.seq > asOf);
    if (newer.length) this.apply({ entries: newer, through: 0 });
  },
  /**
   * Trims `threadId`'s held `turns` rows down to the newest `maxRows`, dropping
   * older rows and their `held` seq entries so a later `loadOlder` read brings
   * them back, and raises the thread's floor to the oldest kept row seq.
   * Returns the new floor (`before` cursor) and dropped rows' entries when rows
   * were dropped, else `undefined`.
   */
  trimTurns(
    threadId: string,
    maxRows: number,
  ): { floor: number; dropped: TurnEntry[][]; keepIds: ReadonlySet<string> } | undefined {
    const rows = current.turns.get(threadId);
    if (!rows || maxRows <= 0 || rows.size <= maxRows) return undefined;
    const seqs = [...rows.keys()].sort((a, b) => a - b);
    let dropCount = seqs.length - maxRows;
    // Never trim a turn row that still holds a live streaming entry.
    for (let i = 0; i < dropCount; i++) {
      const entries = rows.get(seqs[i]);
      if (entries?.some((entry) => entry.kind !== 'work' && entry.state === 'running')) {
        dropCount = i;
        break;
      }
    }
    if (dropCount <= 0) return undefined;
    const next = new Map(rows);
    const dropped: TurnEntry[][] = [];
    for (let i = 0; i < dropCount; i++) {
      const seq = seqs[i];
      const entries = rows.get(seq);
      if (entries) dropped.push(entries);
      next.delete(seq);
      held.delete(`turns\0${JSON.stringify([threadId, seq])}`);
    }
    const floor = seqs[dropCount];
    floors.set(threadId, floor);
    const keepIds = new Set<string>();
    for (const entries of next.values()) {
      for (const entry of entries) {
        const questionId = answeredQuestionId(entry);
        if (questionId) keepIds.add(questionId);
      }
    }
    for (const queued of current.queued.values()) {
      if (queued.threadId === threadId && queued.answerTo) keepIds.add(queued.answerTo);
    }
    current = { ...current, turns: new Map(current.turns).set(threadId, next) };
    subscribers.forEach((subscriber) => subscriber());
    emitTurnsFloor({ kind: 'trim', threadId, floor, keepIds });
    return { floor, dropped, keepIds };
  },
  /** Stops holding `threadId`'s `turns` rows and drops them, with the seqs they were held at. */
  releaseTurns(threadId: string) {
    floors.delete(threadId);
    reading.delete(threadId);
    if (!current.turns.has(threadId)) {
      emitTurnsFloor({ kind: 'release', threadId });
      return;
    }
    for (const at of [...held.keys()])
      if (at.startsWith('turns\0') && turnKey(at.slice(6)).threadId === threadId) held.delete(at);
    const turns = new Map(current.turns);
    turns.delete(threadId);
    current = { ...current, turns };
    subscribers.forEach((subscriber) => subscriber());
    emitTurnsFloor({ kind: 'release', threadId });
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
  onTurnsFloor(listener: (change: TurnsFloorChange) => void) {
    turnsFloorListeners.add(listener);
    return () => void turnsFloorListeners.delete(listener);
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

const sortedPeerThreads = new WeakMap<readonly Thread[], Thread[]>();

function peerThreadList(threads: readonly Thread[]): Thread[] {
  let sorted = sortedPeerThreads.get(threads);
  if (!sorted) {
    sorted = [...threads].sort(compareThreads);
    sortedPeerThreads.set(threads, sorted);
  }
  return sorted;
}

let lastShown:
  | {
      localMapId: number;
      localPosVersion: number;
      peerThreads: readonly Thread[];
      merged: Thread[];
      mergedPos: Map<string, number>;
    }
  | undefined;

function hasOwnKeys(record: Record<string, unknown>): boolean {
  for (const key in record) {
    if (Object.prototype.hasOwnProperty.call(record, key)) return true;
  }
  return false;
}

function memoMergeRecord<V>() {
  let lastA: Record<string, V> | undefined;
  let lastB: Record<string, V> | undefined;
  let lastMerged: Record<string, V> | undefined;
  return (a: Record<string, V>, b: Record<string, V>): Record<string, V> => {
    if (lastMerged && a === lastA && b === lastB) return lastMerged;
    lastA = a;
    lastB = b;
    if (!hasOwnKeys(b)) {
      lastMerged = a;
      return a;
    }
    if (!hasOwnKeys(a)) {
      lastMerged = b;
      return b;
    }
    lastMerged = { ...a, ...b };
    return lastMerged;
  };
}

const mergeShownActivity = memoMergeRecord<ThreadActivity>();
const mergeShownAlerts = memoMergeRecord<number>();
const mergeShownInbox = memoMergeRecord<number>();

/** What the window shows: this host's rows and the peer threads beside them. */
export function shownOf(
  rows: Rows,
  peers: Snapshot,
  activity: Record<string, ThreadActivity>,
): Pick<Snapshot, 'threads' | 'items' | 'queued' | 'alerts' | 'inboxPending' | 'activity'> {
  const local = snapshotOf(rows);
  const mergedActivity = mergeShownActivity(activity, peers.activity);
  if (!peers.threads.length) return { ...local, activity: mergedActivity };
  const peerSorted = peerThreadList(peers.threads);
  const threads = peerSorted.filter((thread) => !rows.threads.has(thread.id));
  if (!threads.length) return { ...local, activity: mergedActivity };
  const ids = new Set(threads.map((thread) => thread.id));
  const localIdx = indexThreads(rows.threads);
  let merged: Thread[];
  if (
    lastShown &&
    lastShown.localPosVersion === localIdx.posVersion &&
    lastShown.peerThreads === peers.threads
  ) {
    if (localIdx.mapId === lastShown.localMapId) {
      merged = lastShown.merged;
    } else if (localIdx.prevMapId === lastShown.localMapId && localIdx.updatedIds) {
      merged = lastShown.merged.slice();
      for (const id of localIdx.updatedIds) {
        const pos = lastShown.mergedPos.get(id);
        const entry = rows.threads.get(id);
        if (pos !== undefined && entry) merged[pos] = entry;
      }
      lastShown = {
        localMapId: localIdx.mapId,
        localPosVersion: localIdx.posVersion,
        peerThreads: peers.threads,
        merged,
        mergedPos: lastShown.mergedPos,
      };
    } else {
      merged = lastShown.merged.slice();
      for (const [id, entry] of rows.threads) {
        const pos = lastShown.mergedPos.get(id);
        if (pos !== undefined) merged[pos] = entry;
      }
      lastShown = {
        localMapId: localIdx.mapId,
        localPosVersion: localIdx.posVersion,
        peerThreads: peers.threads,
        merged,
        mergedPos: lastShown.mergedPos,
      };
    }
  } else {
    merged = mergeSortedThreads(local.threads, threads);
    lastShown = {
      localMapId: localIdx.mapId,
      localPosVersion: localIdx.posVersion,
      peerThreads: peers.threads,
      merged,
      mergedPos: buildPositions(merged),
    };
  }
  return {
    threads: merged,
    items: [...local.items, ...peers.items.filter((item) => ids.has(item.threadId))],
    queued: [...local.queued, ...peers.queued.filter((message) => ids.has(message.threadId))],
    alerts: mergeShownAlerts(peers.alerts, local.alerts),
    inboxPending: mergeShownInbox(peers.inboxPending ?? {}, local.inboxPending ?? {}),
    activity: mergedActivity,
  };
}

export function useRows<T>(select: (rows: Rows) => T): T {
  const getSnapshot = () => select(rowsStore.get());
  return useSyncExternalStore(rowsStore.subscribe, getSnapshot, getSnapshot);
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
