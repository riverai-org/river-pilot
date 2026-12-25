import { backend } from './api';
import type { AttachState } from './HostChip';
import { outboxSnapshot } from './outbox';
import type { Changes } from './rows';
import { isControlItem } from './state';
import type { Item, RuntimeEvent, Thread } from './types';

/** Whether `thread` is a fork whose history is still being copied. */
export function isCopyingFork(thread: Pick<Thread, 'forkedFrom' | 'setup'> | undefined): boolean {
  return (
    !!thread?.forkedFrom &&
    thread.setup?.state === 'preparing' &&
    thread.setup.detail === 'Copying history'
  );
}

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
  /** Served directly from the fork's source thread while history copies in the background. */
  forkPreview?: boolean;
}

/** Part of a thread shown from its rows (`transcript_range`): a span of seqs, or one item. */
export type TranscriptRange = { from: number; through?: number } | { item: string };

export interface TranscriptState {
  items: Item[];
  /**
   * For a thread shown from its `turns` rows (`rows`), the spans of work whose
   * items were read (`span`): each first seq with the last, Infinity for one
   * read to the newest item.
   */
  spans?: ReadonlyMap<number, number>;
  /** Shown from its `turns` rows (`rows`): `items` holds only what was read over them. */
  rows?: boolean;
  /** Counts the times a thread shown from its rows was emptied, as by a reread: reads in flight then are void. */
  epoch?: number;
  loaded: boolean;
  loading: boolean;
  before: number | null;
  latestReplyId?: string | null;
  stale?: TranscriptStale;
  forkPreview?: boolean;
  /** Read again from nothing, and no page has landed since: saved turns may hold dropped history. */
  resetPending?: boolean;
  /** Rows that arrived ahead of the page that puts them in place are kept back (`HOLD_MS`). */
  holding?: boolean;
  error?: string;
}

const empty: TranscriptState = { items: [], loaded: false, loading: false, before: null };

export function mergeItems(current: Item[], incoming: Item[]): Item[] {
  const items = new Map(current.map((item) => [item.id, item]));
  for (const item of incoming) items.set(item.id, mergeItem(items.get(item.id), item));
  return [...items.values()].sort((a, b) => (a.seq ?? Infinity) - (b.seq ?? Infinity));
}

/**
 * `rows`, a thread's items as its `turns` rows hold them, with each copy in
 * `whole` read whole in place of the row's copy of the same write (`rev`) or
 * an older one, and the rest of `whole` among them by seq. A row's copy cuts
 * its strings; a whole read of the same write gives them back, whatever its
 * state.
 */
export function overRows(rows: Item[], whole: Item[]): Item[] {
  if (!whole.length) return rows;
  const byId = new Map(whole.map((item) => [item.id, item]));
  const items = rows.map((row) => {
    const copy = byId.get(row.id);
    if (!copy) return row;
    byId.delete(row.id);
    return (copy.rev ?? 0) >= (row.rev ?? 0) ? copy : row;
  });
  return mergeItems(items, [...byId.values()]);
}

const finished = (item: Item) => item.state === 'complete' || item.state === 'resolved';

const isActiveOffPage = (item: Item) =>
  !item.originThreadId &&
  ((isControlItem(item) && item.state !== 'resolved') ||
    (item.kind === 'tool' && (item.state === 'pending' || item.state === 'running')));

/**
 * `state` with its cursor moved above the newest of `removed`, rows dropped
 * from the loaded range whose settled copies only a read brings back, so
 * scrolling up reads them again. Every loaded row stays: the read merges over
 * them, and a question keeps its answer.
 */
function reopenAbove(state: TranscriptState, removed: readonly number[]): TranscriptState {
  const from = state.before ?? -Infinity;
  const cut = removed.filter((seq) => seq >= from);
  if (!cut.length) return state;
  const top = Math.max(...cut);
  const above = state.items.flatMap((item) =>
    item.seq !== undefined && item.seq > top ? [item.seq] : [],
  );
  return { ...state, before: above.length ? Math.min(...above) : top + 1 };
}

/**
 * The longest a row is kept back while its thread catches up after its link
 * dropped. Catching up takes two round trips, the hub's and then the page's,
 * so this outlasts it on a link with a 2 s round trip. A read that hangs
 * fails only after 30 s, too long for a message to stay hidden.
 */
export const HOLD_MS = 5_000;

/**
 * `next` without the rows not in `shown`: each may belong below one the link
 * lost. What asks the user something is never kept back, nor is a message the
 * outbox does not show meanwhile, which would vanish as its queue row goes.
 */
function keepBack(threadId: string, shown: Item[], next: Item[]): Item[] {
  if (next.length === shown.length && next.every((item, at) => item.id === shown[at].id))
    return next;
  const held = new Set(shown.map((item) => item.id));
  const kept = next.filter(
    (item) =>
      held.has(item.id) ||
      isControlItem(item) ||
      (item.kind === 'user' && !outboxSnapshot(threadId).some((send) => send.item.id === item.id)),
  );
  if (kept.length === next.length) return next;
  return kept.length === shown.length && kept.every((item, at) => item === shown[at])
    ? shown
    : kept;
}

/** The oldest seq on `page`, or -Infinity when it reaches the start of history. */
function pageFloor(page: TranscriptPage) {
  return page.before === null
    ? -Infinity
    : Math.min(...page.items.map((item) => item.seq ?? Infinity));
}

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

const MAX_TOOL_OUTPUT_ENTRIES = 128;
const MAX_TOOL_OUTPUT_CHARS = 8 * 1024 * 1024;

interface ToolOutputEntry {
  threadId: string;
  output: string;
}

interface InFlightToolOutput {
  promise: Promise<string>;
  cancelled: boolean;
}

const toolOutputCache = new Map<string, ToolOutputEntry>();
const toolOutputInFlight = new Map<string, InFlightToolOutput>();
let toolOutputChars = 0;

export type ToolOutputFetcher = (threadId: string, itemId: string) => Promise<string>;

const defaultToolOutputFetcher: ToolOutputFetcher = async (threadId, itemId) => {
  const result = await backend<{ output?: string | null }>('tool_output', { threadId, itemId });
  return typeof result?.output === 'string' ? result.output : '';
};

/** Whether `item` is a lean tool header whose full `tool.output` was omitted until expand. */
export function needsToolOutput(item: Pick<Item, 'kind' | 'tool'>): boolean {
  return (
    item.kind === 'tool' &&
    item.tool !== undefined &&
    item.tool.output === undefined &&
    (item.tool.outputBytes ?? 0) > 0
  );
}

/** Cache key for a lean tool item's lazy-fetched output; includes rev/size so rewrites bust it. */
export function toolOutputCacheKey(item: Pick<Item, 'threadId' | 'id' | 'rev' | 'tool'>): string {
  return `${item.threadId}\0${item.id}\0${item.rev ?? ''}\0${item.tool?.outputBytes ?? ''}`;
}

/** Returns already-fetched output for `item` synchronously if cached (updating LRU recency). */
export function cachedToolOutput(
  item: Pick<Item, 'threadId' | 'id' | 'rev' | 'tool'>,
): string | undefined {
  const key = toolOutputCacheKey(item);
  const entry = toolOutputCache.get(key);
  if (!entry) return undefined;
  toolOutputCache.delete(key);
  toolOutputCache.set(key, entry);
  return entry.output;
}

function storeToolOutput(key: string, threadId: string, output: string) {
  const existing = toolOutputCache.get(key);
  if (existing) {
    toolOutputChars -= existing.output.length;
    toolOutputCache.delete(key);
  }
  toolOutputCache.set(key, { threadId, output });
  toolOutputChars += output.length;
  for (const [oldKey, oldEntry] of toolOutputCache) {
    if (
      toolOutputCache.size <= MAX_TOOL_OUTPUT_ENTRIES &&
      toolOutputChars <= MAX_TOOL_OUTPUT_CHARS
    ) {
      break;
    }
    if (oldKey === key) continue;
    toolOutputCache.delete(oldKey);
    toolOutputChars -= oldEntry.output.length;
  }
}

/**
 * Fetches and caches the full `tool.output` for a lean tool item, deduplicating
 * concurrent requests for the same `(threadId, itemId, rev, outputBytes)`.
 */
export function fetchToolOutput(
  item: Pick<Item, 'threadId' | 'id' | 'rev' | 'tool'>,
  fetcher: ToolOutputFetcher = defaultToolOutputFetcher,
): Promise<string> {
  if (item.tool?.output !== undefined) return Promise.resolve(item.tool.output);
  const key = toolOutputCacheKey(item);
  const cached = cachedToolOutput(item);
  if (cached !== undefined) return Promise.resolve(cached);
  const pending = toolOutputInFlight.get(key);
  if (pending) return pending.promise;
  const entry: InFlightToolOutput = {
    promise: null as unknown as Promise<string>,
    cancelled: false,
  };
  const request = fetcher(item.threadId, item.id)
    .then((output) => {
      if (!entry.cancelled && toolOutputInFlight.get(key) === entry) {
        storeToolOutput(key, item.threadId, output);
      }
      return output;
    })
    .finally(() => {
      if (toolOutputInFlight.get(key) === entry) toolOutputInFlight.delete(key);
    });
  entry.promise = request;
  toolOutputInFlight.set(key, entry);
  return request;
}

/** Clears cached lazy tool outputs (for one thread, or all threads on store reset). */
export function clearToolOutputCache(threadId?: string): void {
  if (threadId === undefined) {
    toolOutputCache.clear();
    for (const pending of toolOutputInFlight.values()) pending.cancelled = true;
    toolOutputInFlight.clear();
    toolOutputChars = 0;
    return;
  }
  const prefix = `${threadId}\0`;
  for (const [key, entry] of toolOutputCache) {
    if (entry.threadId === threadId || key.startsWith(prefix)) {
      toolOutputCache.delete(key);
      toolOutputChars -= entry.output.length;
    }
  }
  for (const [key, pending] of toolOutputInFlight) {
    if (key.startsWith(prefix)) {
      pending.cancelled = true;
      toolOutputInFlight.delete(key);
    }
  }
}

/**
 * Keeps already-loaded `tool.output` when a lean `transcript_page` refreshes the
 * same settled tool item without its output payload.
 */
function preserveToolOutput(previous: Item | undefined, incoming: Item): Item {
  if (
    previous?.kind === 'tool' &&
    previous.tool?.output !== undefined &&
    incoming.kind === 'tool' &&
    incoming.tool &&
    incoming.tool.output === undefined &&
    incoming.tool.outputBytes !== undefined &&
    previous.state === incoming.state &&
    (previous.rev === undefined || incoming.rev === undefined || previous.rev === incoming.rev)
  ) {
    return { ...incoming, tool: { ...incoming.tool, output: previous.tool.output } };
  }
  return incoming;
}

/** Rows from the change log are the items as stored: each replaces a copy it is not older than. */
function putItems(current: Item[], incoming: Item[]): Item[] {
  if (incoming.length === 1) {
    const item = incoming[0];
    const index = current.findLastIndex((entry) => entry.id === item.id);
    if (index !== -1) {
      const held = current[index];
      if (keeps(held, item)) return current;
      const merged = preserveToolOutput(held, item);
      if (held.seq === merged.seq) {
        const updated = current.slice();
        updated[index] = merged;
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
    items.set(item.id, held && keeps(held, item) ? held : preserveToolOutput(held, item));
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
    if (mine && ((finished(mine) && !finished(item)) || keeps(mine, item))) return mine;
    return preserveToolOutput(mine, item);
  });
}

function mergeItem(previous: Item | undefined, item: Item): Item {
  if (previous && keeps(previous, item)) return previous;
  if (
    previous &&
    (previous.state === 'resolved' ||
      (previous.state === 'complete' && (item.state === 'running' || item.state === 'pending')) ||
      (previous.state === 'running' && item.state === 'pending'))
  )
    return previous;
  const resolved = preserveToolOutput(previous, item);
  return { ...resolved, seq: previous?.seq ?? resolved.seq, at: previous?.at ?? resolved.at };
}

export function applyTranscriptEvent(items: Item[], event: RuntimeEvent): Item[] {
  if (event.kind === 'threadDeleted') return [];
  if (event.kind === 'retry' && event.discarded?.length) {
    const discarded = new Set(event.discarded);
    const kept = items.filter((item) => !discarded.has(item.id));
    return kept.length === items.length ? items : kept;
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
    const matching = event.items.filter((item) => loaded.has(item.id));
    return matching.length ? mergeItems(items, matching) : items;
  }
  if (event.status && event.items) {
    const loaded = new Set(items.map((item) => item.id));
    const settled = event.items.filter((item) => loaded.has(item.id));
    return settled.length ? putItems(items, settled) : items;
  }
  // A daemon from before settled items rode the status event names none.
  if (event.status && ['idle', 'failed', 'disconnected', 'killed'].includes(event.status)) {
    let changed = false;
    const settled = items.map((item) => {
      if (item.kind === 'approval' && item.state === 'pending') {
        changed = true;
        return { ...item, state: 'resolved' as const };
      }
      if ((item.kind === 'reasoning' || item.kind === 'assistant') && item.state === 'running') {
        changed = true;
        return { ...item, state: 'complete' as const };
      }
      return item;
    });
    return changed ? settled : items;
  }
  return items;
}

/** A `river-pilot-transcript-stale` event: `threads` may have changed since they were read. */
export interface TranscriptStaleNotice {
  threads?: string[];
  /** The forks among `threads` whose parent's history was edited, or is no longer theirs to show. */
  inherited?: string[];
}

/**
 * Rereads the threads `notice` names. Only those whose inherited history
 * changed lose it at once; any other keeps every page the reader has loaded.
 */
export function rereadStale(
  transcripts: Pick<TranscriptCache, 'reread'> & Partial<Pick<TranscriptCache, 'get'>>,
  threads: readonly Pick<Thread, 'id' | 'forkedFrom'>[],
  { threads: stale = [], inherited }: TranscriptStaleNotice,
  everForked?: ReadonlySet<string>,
) {
  if (!stale.length) return;
  // COMPAT: a daemon from before `inherited` does not say which, so every thread
  // not known to be no fork counts; delete once no supported daemon lacks it.
  const changed = (id: string) => {
    if (inherited) return inherited.includes(id);
    if (everForked?.has(id)) return true;
    let found = false;
    for (const thread of threads) {
      if (thread.id !== id) continue;
      found = true;
      if (thread.forkedFrom) return true;
    }
    if (!found) return true;
    return Boolean(transcripts.get?.(id)?.forkPreview);
  };
  const normal = stale.filter((id) => !changed(id));
  const forks = stale.filter(changed);
  if (normal.length) transcripts.reread(normal, true);
  if (forks.length) transcripts.reread(forks, true, true);
}

export interface TranscriptCacheBudget {
  /** Unsubscribed threads kept warm, most recently used first. */
  threads: number;
  /** Rough payload characters/bytes those threads may hold together. */
  bytes: number;
}

export const DEFAULT_BUDGET: TranscriptCacheBudget = { threads: 16, bytes: 32 * 1024 * 1024 };

const itemSizes = new WeakMap<Item, number>();

function valueSize(value: unknown, seen?: Set<object>, depth = 0): number {
  if (value === null || value === undefined) return 0;
  if (typeof value === 'string') return value.length;
  if (typeof value === 'number' || typeof value === 'boolean') return 8;
  if (typeof value !== 'object' || depth > 16) return 0;
  const visited = seen ?? new Set<object>();
  if (visited.has(value)) return 0;
  visited.add(value);
  let total = 0;
  if (Array.isArray(value)) {
    for (let i = 0; i < value.length; i++) total += valueSize(value[i], visited, depth + 1);
  } else {
    for (const [k, v] of Object.entries(value as Record<string, unknown>)) {
      total += k.length + valueSize(v, visited, depth + 1);
    }
  }
  visited.delete(value);
  return total;
}

/** Rough retained payload size of a transcript item, memoized per immutable item object. */
export function itemSize(item: Item): number {
  const cached = itemSizes.get(item);
  if (cached !== undefined) return cached;
  let total = item.text?.length ?? 0;
  if (item.tool) {
    total += (item.tool.name?.length ?? 0) + (item.tool.output?.length ?? 0);
    if (item.tool.arguments !== undefined) total += valueSize(item.tool.arguments);
  }
  if (item.peer?.prStatus) total += item.peer.prStatus.length;
  if (item.request) total += valueSize(item.request);
  if (item.message) {
    if (item.message.type === 'text' || item.message.type === 'request') {
      if (item.message.text !== item.text) total += item.message.text.length;
      if (item.message.type === 'text' && item.message.page) total += valueSize(item.message.page);
    } else {
      total += valueSize(item.message);
    }
  }
  if (item.attachments?.length) {
    for (const attachment of item.attachments) {
      total +=
        (attachment.path?.length ?? 0) +
        (attachment.name?.length ?? 0) +
        (attachment.mediaType?.length ?? 0);
    }
  }
  if (item.needs?.length) {
    for (const need of item.needs) {
      total += (need.url?.length ?? 0) + (need.title?.length ?? 0);
    }
  }
  itemSizes.set(item, total);
  return total;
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
  /** Whether the link to the thread's host is down, or up and not caught up yet. */
  isBehind: (threadId: string) => boolean = () => false,
  fetchRange: (threadId: string, range: TranscriptRange) => Promise<TranscriptPage> = () =>
    Promise.reject(new Error('This window reads no transcript ranges')),
) {
  /** A change to a transcript's items, given the oldest loaded page's cursor. */
  type Update = (items: Item[], before: number | null) => Item[];
  /** The changes made since the first row kept back, and the timer that shows them. */
  type Hold = { changes: Update[]; timer: ReturnType<typeof setTimeout> };
  type Entry = {
    state: TranscriptState;
    request?: Promise<void>;
    /** Changes that arrived while `request` was in flight, laid over its page. */
    updates: Update[];
    /** Read the latest page again once `request` settles. */
    again?: 'latest' | 'rebuild';
    /** Clear `readThrough` before starting the queued rebuild (e.g. fork completion). */
    resetReadThrough?: boolean;
    /** A reread failed: its retry reads the latest page, not older history. */
    stale?: 'latest' | 'rebuild';
    /** A reread was deferred while unsubscribed; rebuild from the latest page on next visit. */
    needsRefresh?: boolean;
    /**
     * The newest seq of the last latest page read, at or below which the
     * loaded range is complete: anything a lost link, an unshown peer thread
     * or a selection not yet confirmed missed came after it.
     */
    readThrough?: number;
    /** Its link came back, and no page read since has landed. */
    behind?: boolean;
    hold?: Hold;
    /** A hold ran out: nothing more is kept back until its link comes back or a page lands. */
    waited?: boolean;
    /** Monotonic tick of the last visit, for eviction order. */
    used: number;
    /**
     * A thread this window created whose host has not confirmed it: empty
     * and loaded from the start, kept current by its rows, and never read
     * from the host or evicted until `confirmed`.
     */
    held?: boolean;
    /** A reread asked for while held, run once confirmed. */
    heldReread?: boolean;
    /**
     * Shown from its `turns` rows: never read by page. It holds the items the
     * change log and the live lane bring, and the spans read with `span`.
     */
    rows?: boolean;
    /** The span reads in flight, by first seq. */
    spanReads?: Map<number, { through: number; read: Promise<void> }>;
    /** The item reads in flight, by item id. */
    itemReads?: Map<string, Promise<number | undefined>>;
  };
  const entries = new Map<string, Entry>();
  const deleted = new Map<string, Set<string>>();
  /** Forks currently copying their history: bulk-copied rows wait for completion. */
  const copying = new Set<string>();
  const rebuildFork = (threadId: string) => {
    const entry = entries.get(threadId);
    if (!entry) return;
    entry.readThrough = undefined;
    if (entry.request) {
      entry.again = 'rebuild';
      entry.resetReadThrough = true;
    } else if (entry.state.loaded || (entry.state.error && listeners.has(threadId))) {
      void load(threadId, [], false, undefined, entry.state.loaded ? 'rebuild' : false);
    }
  };
  /**
   * Reads thread `threadId` again from nothing: a read in flight is discarded,
   * and the next page replaces every loaded one. History inherited from another
   * thread, which this one may no longer show, goes at once; its own messages
   * stay until that page lands, so an open thread never empties.
   */
  const renew = (threadId: string, entry: Entry) => {
    const items = entry.state.items.filter((item) => !item.originThreadId);
    const kept = entry.state.loaded && (items.length > 0 || !!entry.hold);
    const shown = listeners.has(threadId);
    if (shown && kept && items.length !== entry.state.items.length) {
      beforeCommits.get(threadId)?.forEach((hook) => hook());
    }
    entries.delete(threadId);
    if (kept)
      entries.set(threadId, {
        state: { ...entry.state, items, loading: false, error: undefined, resetPending: true },
        updates: [],
        used: entry.used,
        stale: 'rebuild',
        needsRefresh: !shown,
        behind: entry.behind,
        hold: entry.hold,
        waited: entry.waited,
      });
    else
      entries.set(threadId, {
        state: { ...empty, resetPending: true },
        updates: [],
        used: entry.used,
      });
    if (shown) void load(threadId, [], false, undefined, kept && 'rebuild');
    else notify(threadId);
  };
  const markDeleted = (threadId: string, id: string) => {
    let ids = deleted.get(threadId);
    if (!ids) {
      ids = new Set();
      deleted.set(threadId, ids);
    }
    ids.add(id);
  };
  const listeners = new Map<string, Set<() => void>>();
  const beforeCommits = new Map<string, Set<() => void>>();
  const observers = new Set<(threadId: string) => void>();
  const notify = (threadId: string) => {
    listeners.get(threadId)?.forEach((listener) => listener());
    observers.forEach((observer) => observer(threadId));
  };
  let clock = 0;
  let epochs = 0;
  const touch = (entry: Entry) => {
    entry.used = ++clock;
  };
  const size = (entry: Entry) =>
    entry.state.items.reduce((total, item) => total + itemSize(item), 0);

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
    if (entry?.held || entry?.rows) return Promise.resolve();
    if (!replace && entry?.state.loaded && (!earlier || entry.state.before === null))
      return Promise.resolve();
    if (!entry) {
      entry = {
        state: { ...empty, items: mergeItems(initial, []) },
        updates: [],
        used: 0,
      };
      entries.set(threadId, entry);
    }
    const target = entry;
    const mode = replace === 'latest' && target.stale === 'rebuild' ? 'rebuild' : replace;
    const continuable = !!mode && !target.state.stale;
    touch(target);
    const before = earlier ? (target.state.before ?? undefined) : undefined;
    if (!mode) target.state = { ...target.state, loading: true, error: undefined };
    target.updates = [];
    /** Whether the read left nothing to wait for. */
    let caughtUp = false;
    let reopened = false;
    target.request = fetchPage(threadId, before)
      .then((page) => {
        if (entries.get(threadId) !== target) return;
        if (page.threadId !== threadId)
          throw new Error(`Transcript page for ${page.threadId} does not belong to ${threadId}`);
        // An older page joins the range only at the cursor it was read from: a
        // range reopened meanwhile (`reopenAbove`) is read again from its own.
        if (earlier && target.state.before !== (before ?? null)) {
          target.state = { ...target.state, loading: false };
          reopened = true;
          return;
        }
        const fetched = [...page.items, ...(page.related ?? [])];
        const floor = pageFloor(page);
        const readThrough = continuable ? target.readThrough : undefined;
        // A reread whose page reaches back to `readThrough` continues the loaded
        // range: nothing at or below it was missed, so the older pages and their
        // cursor stay. A page that starts past it may skip a hole, so it rebuilds.
        const continues = readThrough !== undefined && floor !== -Infinity && floor <= readThrough;
        const keptOlder =
          mode === 'rebuild' && !continues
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
        const nextBefore = continues ? target.state.before : page.before;
        // On a linked host's thread a replayed discard may drop a settled copy
        // the page read, so any row it removes counts, not only open ones; so do
        // rows an earlier replayed change brought in.
        const peer = isPeerThread(threadId);
        const dropped = new Map<string, number>();
        let items = base;
        for (const update of target.updates) {
          const next = update(items, nextBefore);
          if (next !== items) {
            const kept = new Set(next.map((item) => item.id));
            for (const item of items)
              if (!kept.has(item.id) && (peer || isActiveOffPage(item)) && item.seq !== undefined)
                dropped.set(item.id, item.seq);
          }
          items = next;
        }
        caughtUp = !earlier && !page.stale && !target.again && !isBehind(threadId);
        if (caughtUp) endHold(target);
        if (target.hold) {
          // The page has each row it holds as new as what was kept back before it was
          // read, or newer: of those changes, only the rows it lacks are still owed.
          const landed = new Set(items.map((item) => item.id));
          const owed = withHeld(target, items, nextBefore).filter((item) => !landed.has(item.id));
          target.hold.changes = [(rows) => mergeItems(rows, owed), ...target.updates];
          items = keepBack(threadId, [...base, ...target.state.items], items);
        }
        beforeCommit?.();
        beforeCommits.get(threadId)?.forEach((hook) => hook());
        if (!earlier) {
          target.stale = undefined;
          if (!target.again) target.resetReadThrough = false;
        }
        target.state = {
          items,
          spans: target.state.spans,
          ...(target.rows ? { rows: true, epoch: target.state.epoch } : {}),
          before: target.rows ? null : nextBefore,
          latestReplyId:
            page.latestReplyId === undefined ? target.state.latestReplyId : page.latestReplyId,
          stale: earlier ? target.state.stale : page.stale,
          forkPreview: earlier ? target.state.forkPreview : page.forkPreview,
          loaded: true,
          loading: false,
          holding: !!target.hold,
        };
        const held = new Set(items.map((item) => item.id));
        const removed = [...dropped].flatMap(([id, seq]) => (held.has(id) ? [] : [seq]));
        target.state = reopenAbove(target.state, removed);
        if (!earlier) {
          // A row of the page that a replayed change removed is missing from
          // the range: the range is complete only below it.
          let through = page.items.at(-1)?.seq ?? target.readThrough;
          for (const item of page.items)
            if (!held.has(item.id) && item.seq !== undefined && through !== undefined)
              through = Math.min(through, item.seq);
          for (const seq of removed) if (through !== undefined) through = Math.min(through, seq);
          target.readThrough = page.stale || page.forkPreview ? undefined : through;
        }
        if (!listeners.has(threadId)) scheduleEvict();
      })
      .catch((error: unknown) => {
        if (entries.get(threadId) !== target) return;
        if (mode) target.stale = target.stale === 'rebuild' ? 'rebuild' : mode;
        caughtUp = !earlier && !target.again && !isBehind(threadId);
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
        if (caughtUp) {
          letGo(threadId, target.hold);
          target.behind = target.waited = false;
        }
        notify(threadId);
        if (reopened && !target.again) {
          void load(threadId, [], true, beforeCommit);
          return;
        }
        if (!target.again) return;
        const staleGap =
          target.state.stale?.state === 'fetching' ||
          (!!target.state.stale && !target.state.stale.state);
        const nextMode =
          target.again === 'rebuild' || target.stale === 'rebuild' || staleGap
            ? 'rebuild'
            : target.again;
        target.again = undefined;
        if (target.resetReadThrough) {
          target.readThrough = undefined;
          target.resetReadThrough = false;
        }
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
      held: true,
      heldReread: reread,
    });
  }

  function seedRows(threadId: string, items: Item[]) {
    entries.set(threadId, {
      state: { items, rows: true, epoch: ++epochs, loaded: true, loading: false, before: null },
      updates: [],
      used: ++clock,
      rows: true,
    });
  }

  /**
   * `fetched`, read for rows entry `entry` of `threadId`, laid over what it
   * holds: an item deleted since, or held at a later write (`rev`), keeps
   * what the window has.
   */
  function holdRead(threadId: string, entry: Entry, fetched: Item[]): Item[] {
    const gone = deleted.get(threadId);
    const held = new Map(entry.state.items.map((item) => [item.id, item]));
    const fresh = fetched.filter((item) => {
      if (gone?.has(item.id)) return false;
      const mine = held.get(item.id);
      return !(mine?.rev !== undefined && item.rev !== undefined && mine.rev > item.rev);
    });
    return putItems(entry.state.items, keepFinished(entry.state.items, fresh));
  }

  async function readItem(threadId: string, itemId: string, entry: Entry | undefined) {
    const page = await fetchRange(threadId, { item: itemId });
    const found = page.items.find((item) => item.id === itemId);
    if (found && entry?.rows && entries.get(threadId) === entry) {
      const items = holdRead(threadId, entry, [found]);
      if (items !== entry.state.items) {
        entry.state = { ...entry.state, items };
        notify(threadId);
      }
    }
    return found?.seq;
  }

  function endHold(entry: Entry) {
    clearTimeout(entry.hold?.timer);
    entry.hold = undefined;
  }

  /** `items` with the changes `entry` keeps back made too. */
  const withHeld = (entry: Entry, items: Item[], before: number | null) =>
    (entry.hold?.changes ?? []).reduce((rows, change) => change(rows, before), items);

  /** Shows the rows `hold` keeps back, in order, by making its changes again. */
  function letGo(threadId: string, hold: Hold | undefined) {
    const entry = entries.get(threadId);
    if (!entry || !hold || entry.hold !== hold) return;
    endHold(entry);
    entry.waited = true;
    entry.state = { ...entry.state, holding: false };
    for (const change of hold.changes) show(threadId, entry, change);
    notify(threadId);
  }

  function update(threadId: string, change: Update) {
    const entry = entries.get(threadId);
    if (!entry) return;
    if (entry.request) entry.updates.push(change);
    // Before its first page lands a transcript has no floor; the page
    // applies the change against its own.
    if (entry.request && !entry.state.loaded) return;
    entry.hold?.changes.push(change);
    show(threadId, entry, change);
  }

  function show(threadId: string, entry: Entry, change: Update) {
    let items = change(entry.state.items, entry.state.before);
    if (items === entry.state.items) return;
    if (entry.hold || (!entry.waited && (entry.behind || isBehind(threadId)))) {
      const shown = keepBack(threadId, entry.state.items, items);
      if (shown !== items && !entry.hold) {
        const hold: Hold = {
          changes: [change],
          timer: setTimeout(() => letGo(threadId, hold), HOLD_MS),
        };
        entry.hold = hold;
        entry.state = { ...entry.state, holding: true };
      }
      items = shown;
      if (items === entry.state.items) return;
    }
    // A linked host settles an open row the window missed by discarding it
    // (a `retry` event), even when the window already holds a settled copy;
    // the settled row stays in the store, so the range reopens above it as for
    // a snapshot. Rows this host discards are gone for good.
    const peer = isPeerThread(threadId);
    const held = new Set(items.map((item) => item.id));
    const removed = entry.state.items.flatMap((item) =>
      !held.has(item.id) && (peer || isActiveOffPage(item)) && item.seq !== undefined
        ? [item.seq]
        : [],
    );
    for (const seq of removed)
      if (entry.readThrough !== undefined && seq < entry.readThrough) entry.readThrough = seq;
    entry.state = { ...entry.state, items };
    if (peer) entry.state = reopenAbove(entry.state, removed);
    notify(threadId);
    if (!listeners.has(threadId)) scheduleEvict();
  }

  return {
    get(threadId: string): TranscriptState {
      return entries.get(threadId)?.state ?? empty;
    },
    /** A cached empty page is not proof while a refresh is due or in flight. */
    knownEmpty(threadId: string): boolean {
      const entry = entries.get(threadId);
      if (!entry || entry.request || entry.needsRefresh) return false;
      const { loaded, error, stale, before, items } = entry.state;
      return loaded && !error && !stale && before === null && items.length === 0;
    },
    subscribe(threadId: string, listener: () => void, onBeforeCommit?: () => void) {
      const subscriptions = listeners.get(threadId) ?? new Set();
      subscriptions.add(listener);
      listeners.set(threadId, subscriptions);
      let hooks: Set<() => void> | undefined;
      if (onBeforeCommit) {
        hooks = beforeCommits.get(threadId) ?? new Set();
        hooks.add(onBeforeCommit);
        beforeCommits.set(threadId, hooks);
      }
      const entry = entries.get(threadId);
      if (entry) {
        touch(entry);
        if (entry.needsRefresh) {
          entry.needsRefresh = false;
          if (entry.request) entry.again = 'rebuild';
          else {
            if (entry.resetReadThrough) {
              entry.readThrough = undefined;
              entry.resetReadThrough = false;
            }
            if (entry.state.loaded) void load(threadId, [], false, undefined, 'rebuild');
            else if (entry.state.error) void load(threadId, [], false);
          }
        }
      }
      return () => {
        if (onBeforeCommit && hooks) {
          hooks.delete(onBeforeCommit);
          if (!hooks.size && beforeCommits.get(threadId) === hooks) beforeCommits.delete(threadId);
        }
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
        if (entry.resetReadThrough) {
          entry.readThrough = undefined;
          entry.resetReadThrough = false;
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
     * Thread `threadId` shown from its `turns` rows: loaded at once, read by
     * no page, and holding from now on the items the change log and the live
     * lane bring, over the rows, and the spans `span` reads. Items it held
     * already stay.
     */
    rows(threadId: string) {
      const entry = entries.get(threadId);
      if (entry?.held) return;
      if (entry?.rows) {
        touch(entry);
        return;
      }
      if (entry?.request) {
        entry.rows = true;
        entry.needsRefresh = false;
        entry.state = { ...entry.state, rows: true, epoch: ++epochs };
        notify(threadId);
        return;
      }
      seedRows(threadId, entry?.state.loaded ? entry.state.items : []);
      notify(threadId);
    },
    /**
     * Thread `threadId` is read by page again, as when its owner stops
     * reading rows whole: what it held from its rows goes, and its latest
     * page is read.
     */
    pages(threadId: string, initial: Item[] = []) {
      if (!entries.get(threadId)?.rows) return;
      entries.delete(threadId);
      notify(threadId);
      void load(threadId, initial, false);
    },
    /**
     * Reads, once, the items from seq `from` through `through` (the newest
     * without one) of a thread shown from its rows: the work a span of its
     * rows stands for. Kept with the transcript until the budget evicts it;
     * a copy the window holds that is finished or newer wins.
     */
    span(threadId: string, from: number, through?: number): Promise<void> {
      const entry = entries.get(threadId);
      if (!entry?.rows) return Promise.resolve();
      const held = entry.state.spans?.get(from);
      if (held !== undefined && held >= (through ?? Infinity)) return Promise.resolve();
      const reads = (entry.spanReads ??= new Map());
      const running = reads.get(from);
      // A read under way covers the span as it was asked for; one asked for
      // further, as a refold that grew the span asks, reads again after it.
      if (running && running.through >= (through ?? Infinity)) return running.read;
      if (running) return running.read.then(() => this.span(threadId, from, through));
      const read = fetchRange(threadId, { from, through })
        .then((page) => {
          if (entries.get(threadId) !== entry) return;
          const items = holdRead(threadId, entry, [...page.items, ...(page.related ?? [])]);
          const spans = new Map(entry.state.spans).set(from, through ?? Infinity);
          entry.state = { ...entry.state, items, spans };
          notify(threadId);
          if (!listeners.has(threadId)) scheduleEvict();
        })
        .finally(() => reads.delete(from));
      reads.set(from, { through: through ?? Infinity, read });
      return read;
    },
    /**
     * Reads item `itemId` of a thread shown from its rows whole from its host,
     * holds it over the rows, and gives its seq: for a jump to it, or for an
     * entry its row holds cut.
     */
    item(threadId: string, itemId: string): Promise<number | undefined> {
      const entry = entries.get(threadId);
      const reads = entry?.rows ? (entry.itemReads ??= new Map()) : undefined;
      const running = reads?.get(itemId);
      if (running) return running;
      const read = readItem(threadId, itemId, entry).finally(() => reads?.delete(itemId));
      reads?.set(itemId, read);
      return read;
    },
    /**
     * Loads the latest page of threads the user is likely to open next,
     * a few at a time, so switching to them never shows a placeholder.
     * Already-warm threads cost nothing.
     */
    prefetch(threadIds: string[], concurrency = 3): Promise<void> {
      const wanted = threadIds.filter(
        (threadId) => !entries.get(threadId)?.state.loaded && !copying.has(threadId),
      );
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
          withHeld(entry, entry.state.items, entry.state.before)
            .filter((item) => isActiveOffPage(item) && !live.has(`${threadId}:${item.id}`))
            .map((item) => item.id),
        );
        const raised = open.filter((item) => item.threadId === threadId && isActiveOffPage(item));
        // A control that settled while unseen leaves the loaded range incomplete
        // from its row on: a reread continues only with a page that holds it again.
        if (entry.readThrough !== undefined)
          for (const item of entry.state.items)
            if (gone.has(item.id) && item.seq !== undefined && item.seq < entry.readThrough)
              entry.readThrough = item.seq;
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
        entry.hold?.changes.push(change);
        const items = change(entry.state.items, entry.state.before);
        if (items === entry.state.items) continue;
        const removed = entry.state.items.flatMap((item) =>
          gone.has(item.id) && item.seq !== undefined ? [item.seq] : [],
        );
        entry.state = reopenAbove({ ...entry.state, items }, removed);
        notify(threadId);
        if (!listeners.has(threadId)) scheduleEvict();
      }
    },
    /**
     * Forgets every cached page and in-flight request: they are from a store
     * that was replaced. Subscribed threads load their first page again, and
     * keep the pages they show until it lands.
     */
    reset() {
      deleted.clear();
      copying.clear();
      clearToolOutputCache();
      for (const [threadId, entry] of [...entries]) {
        // A thread shown from its rows reads them again with the row store;
        // the items and spans held over them go, and open spans read again.
        if (entry.rows) {
          seedRows(threadId, []);
          notify(threadId);
          continue;
        }
        if (!entry.held && listeners.has(threadId)) {
          renew(threadId, entry);
          continue;
        }
        entries.delete(threadId);
        // A thread its host has not confirmed holds nothing to read yet; it
        // is read once confirmed, as a subscribed one is read now.
        if (entry.held) seed(threadId, true);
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
     * `replaceAll` keeps no older page and no inherited history (`renew`).
     */
    reread(threadIds: Iterable<string> = entries.keys(), rebuild = false, replaceAll = false) {
      for (const threadId of [...threadIds]) {
        const entry = entries.get(threadId);
        if (!entry) continue;
        // The rows are read again by their own reset; the items and spans held
        // over them may have missed changes, so they go, and open spans read again.
        if (entry.rows) {
          seedRows(threadId, []);
          notify(threadId);
          continue;
        }
        if (entry.held) {
          entry.heldReread = true;
          continue;
        }
        if (replaceAll) {
          renew(threadId, entry);
          continue;
        }
        if (rebuild) entry.stale = 'rebuild';
        else if (isPeerThread(threadId)) {
          entry.behind = true;
          if (!entry.request) entry.waited = false;
        }
        const staleGap =
          rebuild ||
          entry.stale === 'rebuild' ||
          entry.state.stale?.state === 'fetching' ||
          (!!entry.state.stale && !entry.state.stale.state);
        if (!listeners.has(threadId)) {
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
    /**
     * Reconciles `copying` against an authoritative peer thread snapshot (on
     * startup or reconnect) so a missed completion event cannot leave a ready
     * peer fork suppressing live messages, and an already-copying fork is known
     * before prefetch or streamed items arrive.
     */
    reconcileCopying(threads: readonly Pick<Thread, 'id' | 'forkedFrom' | 'setup' | 'host'>[]) {
      const seen = new Set<string>();
      for (const thread of threads) {
        seen.add(thread.id);
        if (isCopyingFork(thread)) copying.add(thread.id);
        else if (copying.delete(thread.id) || entries.get(thread.id)?.state.forkPreview) {
          rebuildFork(thread.id);
        }
      }
      for (const threadId of [...copying]) {
        if (!seen.has(threadId) && isPeerThread(threadId)) copying.delete(threadId);
      }
    },
    /** Item rows from the change log: each replaces its item, a tombstone removes it. */
    applyRows(changes: Changes) {
      for (const threadId of changes.deletedThreads) {
        deleted.delete(threadId);
        copying.delete(threadId);
        clearToolOutputCache(threadId);
        if (!entries.delete(threadId)) continue;
        notify(threadId);
      }
      const completedForks = new Set<string>();
      for (const thread of changes.threads) {
        if (isCopyingFork(thread)) copying.add(thread.id);
        else if (copying.delete(thread.id) || entries.get(thread.id)?.state.forkPreview) {
          completedForks.add(thread.id);
        }
      }
      if (changes.everything) {
        const localIds = new Set(changes.threads.map((thread) => thread.id));
        for (const threadId of [...copying]) {
          if (!localIds.has(threadId) && !isPeerThread(threadId)) copying.delete(threadId);
        }
      }
      const byThread = new Map<string, { items: Item[]; gone: Set<string> }>();
      const group = (threadId: string) => {
        const found = byThread.get(threadId) ?? { items: [], gone: new Set<string>() };
        byThread.set(threadId, found);
        return found;
      };
      for (const item of changes.items) {
        if (copying.has(item.threadId) || completedForks.has(item.threadId)) continue;
        group(item.threadId).items.push(item);
      }
      for (const { threadId, id } of changes.deletedItems) {
        group(threadId).gone.add(id);
        markDeleted(threadId, id);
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
      for (const threadId of completedForks) rebuildFork(threadId);
    },
    /**
     * A running item's newest copy from the live lane. A frame can trail its
     * item's tombstone; item ids are never reused, so a deleted one stays gone.
     */
    applyLive(threadId: string, item: Item) {
      if (deleted.get(threadId)?.has(item.id)) return;
      update(threadId, (current) => mergeSingle(current, item));
    },
    /** A runtime event, for a client that does not tail the log. */
    apply(event: RuntimeEvent) {
      if (event.kind === 'threadDeleted' || event.thread?.deleted) {
        deleted.delete(event.threadId);
        copying.delete(event.threadId);
        clearToolOutputCache(event.threadId);
        if (entries.delete(event.threadId)) notify(event.threadId);
        return;
      }
      let completedFork = false;
      if (event.kind === 'thread' && event.thread) {
        if (isCopyingFork(event.thread)) copying.add(event.threadId);
        else {
          completedFork =
            copying.delete(event.threadId) ||
            Boolean(entries.get(event.threadId)?.state.forkPreview);
        }
      }
      if ((event.kind === 'item' || event.kind === 'notification') && copying.has(event.threadId)) {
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
        completedFork ||
        (event.kind === 'thread' && event.items && event.thread?.forkedFrom && !event.thread.setup)
      ) {
        rebuildFork(event.threadId);
      }
    },
  };
}

export type TranscriptCache = ReturnType<typeof createTranscriptCache>;
