import { listen } from '@tauri-apps/api/event';
import { workflow } from './api';
import { hostsSnapshot, subscribeHosts } from './hosts';
import { applyReplyDelta, type ReplyDeltaWire } from './replyDelta';
import { type Changes, rowsStore, watchRows } from './rows';
import type { PullRequest } from './types';

export interface PrIndex {
  prs: PullRequest[];
  threads: { id: string; title: string }[];
  /**
   * True when the host withheld or omitted rows (e.g. thread-flag privacy filtering or skipping
   * an oversized PR row). A filtered peer index is never treated as complete for bare `#N`.
   */
  filtered?: boolean;
}

interface PrIndexPage extends PrIndex {
  nextCursor?: string | null;
}

interface CachedPage {
  cursor: string | null;
  token?: string;
  data: PrIndexPage;
}

type AskReason = 'poll' | 'sync' | 'upgrade';

/** A linked host is asked for its PR index again at most this often after the previous reply settles. */
export const PEER_INDEX_FLOOR_MS = 10_000;
/** Longest wait between retries after a linked host's PR index request fails or times out. */
export const PEER_INDEX_BACKOFF_MAX_MS = 60_000;
/** Byte budget requested per page from peers advertising `pr_index_paged` (well under 64 KiB wire cap). */
export const PR_INDEX_PAGE_BYTES = 48 * 1024;
/** Capability advertising byte-bounded keyset pagination on `pr_index`. */
export const PR_INDEX_PAGED_CAPABILITY = 'pr_index_paged';
/** Upper bound on pages fetched in one pass; exceeding it fails the fetch rather than truncating. */
const PR_INDEX_MAX_PAGES = 1024;

interface HostAsk {
  /** Completion time of the last request for this host (0 before any request has settled). */
  settled: number;
  inflight: boolean;
  again: boolean;
  pendingReason: AskReason;
  failures: number;
  retryAt: number;
  /** Whether the single cold-start reconnect bypass has already been spent since the last success. */
  syncBypassUsed: boolean;
  /**
   * True when this peer's data connection rejected `pr_index_paged`; scoped strictly to this
   * host so another peer is unaffected, and reset on peer sync, host metadata change, or hub attach.
   */
  pagedUnsupported: boolean;
  /** Snapshot key of the host's last seen connection/daemon identity for invalidating `pagedUnsupported`. */
  hostSig: string;
  mode?: 'open' | 'all';
  pages: CachedPage[];
  timer?: ReturnType<typeof setTimeout>;
}

const linkedIndexes = new Map<string, PrIndex>();
/**
 * The linked hosts whose held index has every PR, merged and closed included: one asked while a
 * view lists closed PRs. One asked for its open PRs only holds a part.
 */
const completeIndexes = new Set<string>();
/** Views that list closed PRs; while none does, a host is asked for its open ones only. */
let closedFollowers = 0;
const asks = new Map<string, HostAsk>();
const followers = new Set<() => void>();
let stopHosts: (() => void) | undefined;

/** Whether the local hub daemon advertised `pr_index_paged` in its latest `river-pilot-attach` event (`undefined` until seen). */
let hubSupportsPaged: boolean | undefined;
/** Signature of the hub daemon from the last `river-pilot-attach` event so periodic unchanged pong updates preserve per-peer fallbacks. */
let hubAttachSig = '';
let stopAttach: (() => void) | undefined;

const linkedIds = () =>
  new Set(hostsSnapshot().hosts.flatMap((link) => (link.id ? [link.id] : [])));
const hostConnected = (id: string) =>
  hostsSnapshot().hosts.some((link) => link.id === id && link.state === 'connected');
const hostSignature = (id: string) => {
  const link = hostsSnapshot().hosts.find((candidate) => candidate.id === id);
  if (!link) return '';
  return `${link.state ?? ''}|${link.daemon?.version ?? ''}|${(link.daemon?.capabilities ?? []).join(',')}`;
};
const hostSupportsPaged = (id: string, ask: HostAsk) => {
  if (hubSupportsPaged === false || ask.pagedUnsupported) return false;
  return hostsSnapshot().hosts.some(
    (link) =>
      link.id === id &&
      link.state === 'connected' &&
      link.daemon?.capabilities?.includes(PR_INDEX_PAGED_CAPABILITY) === true,
  );
};
const isUnsupportedPagedError = (error: unknown): boolean =>
  String(error).includes(PR_INDEX_PAGED_CAPABILITY);
const republish = () => followers.forEach((publish) => publish());

function merged(own: PrIndex): PrIndex {
  const links = linkedIds();
  const indexes = [own, ...[...linkedIndexes].filter(([id]) => links.has(id)).map(([, i]) => i)];
  const prs = new Map<string, PullRequest>();
  const threads = new Map<string, { id: string; title: string }>();
  for (const index of indexes) {
    for (const pr of index.prs) prs.set(`${pr.threadId} ${pr.url}`, pr);
    for (const thread of index.threads ?? [])
      if (!threads.has(thread.id)) threads.set(thread.id, thread);
  }
  return { prs: [...prs.values()], threads: [...threads.values()] };
}

function combinePages(pages: readonly CachedPage[]): PrIndex {
  const prs = new Map<string, PullRequest>();
  const threads = new Map<string, { id: string; title: string }>();
  let filtered = false;
  for (const { data } of pages) {
    if (data.filtered) filtered = true;
    for (const pr of data.prs) prs.set(`${pr.threadId} ${pr.url}`, pr);
    for (const thread of data.threads ?? [])
      if (!threads.has(thread.id)) threads.set(thread.id, thread);
  }
  return {
    prs: [...prs.values()].sort(byCheck),
    threads: [...threads.values()],
    ...(filtered ? { filtered: true } : {}),
  };
}

/**
 * The linked hosts whose every PR the shown index holds. A host not among them has not answered,
 * or has sent its open PRs only, so its threads' PRs are unknown, not none.
 */
export function completeHosts(): string[] {
  const links = linkedIds();
  return [...completeIndexes].filter((id) => links.has(id) && linkedIndexes.has(id));
}

async function readPage(
  host: string,
  complete: boolean,
  cursor: string | null,
  previous: CachedPage | undefined,
): Promise<CachedPage> {
  const base = {
    host,
    ...(complete ? {} : { openOnly: true }),
    maxBytes: PR_INDEX_PAGE_BYTES,
    ...(cursor ? { cursor } : {}),
  };
  const since = previous && previous.cursor === cursor ? previous.token : undefined;
  const wire = await workflow<ReplyDeltaWire<PrIndexPage>>(
    '',
    'pr_index',
    since ? { ...base, since } : base,
  );
  const decoded = applyReplyDelta(previous?.data, wire);
  if (decoded) return { cursor, token: decoded.token, data: decoded.value };
  const whole = await workflow<ReplyDeltaWire<PrIndexPage>>('', 'pr_index', base);
  const full = applyReplyDelta(undefined, whole);
  if (!full) throw new Error('pr_index returned a delta without a base');
  return { cursor, token: full.token, data: full.value };
}

async function fetchHostIndex(
  id: string,
  ask: HostAsk,
  complete: boolean,
): Promise<PrIndex | undefined> {
  const mode: 'open' | 'all' = complete ? 'all' : 'open';
  if (hostSupportsPaged(id, ask)) {
    const prevPages = ask.mode === mode ? ask.pages : [];
    const nextPages: CachedPage[] = [];
    const seenCursors = new Set<string>();
    let cursor: string | null = null;
    try {
      for (let page = 0; page < PR_INDEX_MAX_PAGES; page++) {
        if (!linkedIds().has(id) || asks.get(id) !== ask) return undefined;
        const entry = await readPage(id, complete, cursor, prevPages[page]);
        if (!linkedIds().has(id) || asks.get(id) !== ask) return undefined;
        nextPages.push(entry);
        const next = entry.data.nextCursor ?? null;
        if (!next) {
          ask.mode = mode;
          ask.pages = nextPages;
          return combinePages(nextPages);
        }
        if (next === cursor || seenCursors.has(next)) {
          throw new Error('pr_index returned a repeated cursor');
        }
        seenCursors.add(next);
        cursor = next;
      }
      throw new Error(`pr_index exceeded ${PR_INDEX_MAX_PAGES} pages`);
    } catch (error) {
      // Mixed-version fallback: either an older hub or this peer's data connection rejected
      // `pr_index_paged`. Scope the fallback strictly to this host (never disabling pagination
      // for other peers) and reset it when this host reconnects/syncs or when the hub attaches.
      if (!isUnsupportedPagedError(error)) throw error;
      ask.pagedUnsupported = true;
      ask.hostSig = hostSignature(id);
    }
  }
  // Legacy peers (or calls through an older hub) lacking `pr_index_paged` stay whole (no
  // `since`, `maxBytes`, or `cursor`).
  const base = { host: id, ...(complete ? {} : { openOnly: true }) };
  const wire = await workflow<ReplyDeltaWire<PrIndex>>('', 'pr_index', base);
  if (!linkedIds().has(id) || asks.get(id) !== ask) return undefined;
  const decoded = applyReplyDelta(undefined, wire);
  if (!decoded) throw new Error('pr_index returned a delta without a base');
  ask.mode = mode;
  ask.pages = [];
  return decoded.value;
}

/** Asks `id` for its index; one request per host at a time, shared by every view. */
function askHost(id: string, name: string, reason: AskReason = 'poll') {
  const ask = asks.get(id) ?? {
    settled: 0,
    inflight: false,
    again: false,
    pendingReason: 'poll',
    failures: 0,
    retryAt: 0,
    syncBypassUsed: false,
    pagedUnsupported: false,
    hostSig: hostSignature(id),
    pages: [],
  };
  asks.set(id, ask);
  const currentSig = hostSignature(id);
  if (reason === 'sync' || currentSig !== ask.hostSig) {
    ask.pagedUnsupported = false;
    ask.hostSig = currentSig;
  }
  if (ask.inflight) {
    ask.again = true;
    if (reason === 'upgrade') ask.pendingReason = 'upgrade';
    return;
  }
  const now = Date.now();
  const floorAt = ask.settled > 0 ? ask.settled + PEER_INDEX_FLOOR_MS : 0;
  const wait = Math.max(floorAt, ask.retryAt) - now;
  const bypassSync = reason === 'sync' && !linkedIndexes.has(id) && !ask.syncBypassUsed;
  const bypassUpgrade = reason === 'upgrade' && ask.mode !== 'all' && ask.failures === 0;
  if (wait > 0 && !bypassSync && !bypassUpgrade) {
    ask.timer ??= setTimeout(() => {
      ask.timer = undefined;
      if (followers.size && hostConnected(id) && asks.get(id) === ask) askHost(id, name, 'poll');
    }, wait);
    return;
  }
  if (bypassSync) ask.syncBypassUsed = true;
  clearTimeout(ask.timer);
  ask.timer = undefined;
  ask.inflight = true;
  const complete = closedFollowers > 0;
  let failed = false;
  fetchHostIndex(id, ask, complete)
    .then(
      (index) => {
        if (!index || !linkedIds().has(id) || asks.get(id) !== ask) return;
        ask.failures = 0;
        ask.retryAt = 0;
        ask.syncBypassUsed = false;
        linkedIndexes.set(id, index);
        // Gap 2: a filtered peer index (withheld threads/PRs or skipped oversized row) is never
        // treated as a thread's complete list, so bare `#N` stays plain instead of mis-linking.
        if (complete && !index.filtered) completeIndexes.add(id);
        else completeIndexes.delete(id);
        republish();
      },
      (error: unknown) => {
        failed = true;
        ask.failures += 1;
        ask.retryAt =
          Date.now() +
          Math.min(
            PEER_INDEX_BACKOFF_MAX_MS,
            PEER_INDEX_FLOOR_MS * 2 ** Math.min(ask.failures - 1, 10),
          );
        console.warn(`Reading pull requests from ${name}; showing its last list:`, error);
      },
    )
    .finally(() => {
      ask.settled = Date.now();
      ask.inflight = false;
      const again = ask.again;
      const nextReason: AskReason = !failed && ask.pendingReason === 'upgrade' ? 'upgrade' : 'poll';
      ask.again = false;
      ask.pendingReason = 'poll';
      if (!again || !followers.size || !hostConnected(id) || asks.get(id) !== ask) return;
      askHost(id, name, nextReason);
    });
}

function askHosts(syncedHost?: string) {
  for (const { id, name, state } of hostsSnapshot().hosts)
    if (id && state === 'connected') askHost(id, name, id === syncedHost ? 'sync' : 'poll');
}

/** Drops what a removed host sent, invalidates stale per-host fallback state, and stops asking removed hosts. */
function forgetRemovedHosts() {
  const links = linkedIds();
  let removed = false;
  for (const id of new Set([...asks.keys(), ...linkedIndexes.keys()])) {
    if (links.has(id)) {
      const ask = asks.get(id);
      if (ask) {
        const currentSig = hostSignature(id);
        if (currentSig !== ask.hostSig) {
          ask.pagedUnsupported = false;
          ask.hostSig = currentSig;
        }
      }
      continue;
    }
    clearTimeout(asks.get(id)?.timer);
    asks.delete(id);
    completeIndexes.delete(id);
    removed = linkedIndexes.delete(id) || removed;
  }
  if (removed) republish();
}

/** The order `Store::pr_index` lists PRs in: the newest check first, then by id. */
function byCheck(a: PullRequest, b: PullRequest) {
  const [checkedA, checkedB] = [a.lastCheckedAt ?? '', b.lastCheckedAt ?? ''];
  if (checkedA !== checkedB) return checkedA < checkedB ? 1 : -1;
  return a.id < b.id ? -1 : a.id > b.id ? 1 : 0;
}

/** The thread a peer's event changed, and whether the event deleted it. */
function peerThread({ body }: Changes['events'][number]) {
  const thread = body.thread as { title: string; deleted?: boolean } | undefined;
  const deleted = body.kind === 'threadDeleted' || thread?.deleted === true;
  return thread || deleted ? { title: thread?.title ?? '', deleted } : undefined;
}

/**
 * `index` after a batch of changes, as `Store::pr_index` would then return
 * it. `rows` is every `prs` row the index's reply and the batches since
 * held, and takes the batch's; the index lists those whose thread it lists,
 * in the host's order, so a row that arrives before its thread shows once
 * the thread does and a deleted thread's row stays out. A changed thread
 * takes its title, a peer's thread by the event that changed it.
 *
 * `undefined`, with nothing applied, when a row was checked before the one
 * held: a batch read before the index was can arrive after it, and applying
 * it would show an older check, so the index is read again.
 */
function applied(
  index: PrIndex,
  rows: Map<string, PullRequest>,
  changes: Changes,
): PrIndex | undefined {
  const older = (changes.prs ?? []).some(
    ({ id, pr }) => pr && (pr.lastCheckedAt ?? '') < (rows.get(id)?.lastCheckedAt ?? ''),
  );
  if (older) return undefined;
  const threads = new Map((index.threads ?? []).map((thread) => [thread.id, thread]));
  for (const id of changes.deletedThreads) threads.delete(id);
  for (const { id, title } of changes.threads) threads.set(id, { id, title });
  for (const event of changes.events) {
    const thread = peerThread(event);
    if (thread?.deleted) threads.delete(event.threadId);
    else if (thread) threads.set(event.threadId, { id: event.threadId, title: thread.title });
  }
  let { prs } = index;
  if (changes.prs?.length || changes.threads.length || changes.deletedThreads.length) {
    for (const { id, pr } of changes.prs ?? [])
      if (pr) rows.set(id, pr);
      else rows.delete(id);
    prs = [...rows.values()].filter((pr) => threads.has(pr.threadId)).sort(byCheck);
  }
  return { prs, threads: [...threads.values()] };
}

/**
 * Shows this daemon's PR index with each linked host's, which a hub does not
 * hold, and again whenever either changes. The local index is read once and
 * then follows this daemon's rows as they arrive, shown again when a `prs`
 * row does or the PRs it lists change; it is read again when every row is
 * replaced, a peer has synced, rows arrived during a read, a read failed, or
 * a row cannot be applied. Each connected host's joins when that host
 * answers, a host that is offline or does not answer keeps the list it last
 * sent, and a removed host's list goes.
 */
export function followPrIndex(
  show: (index: PrIndex) => void,
  fail: (error: unknown) => void,
  closed = false,
) {
  let active = true;
  if (closed && closedFollowers++ === 0)
    for (const { id, name, state } of hostsSnapshot().hosts)
      if (id && state === 'connected') askHost(id, name, 'upgrade');
  let own: PrIndex | undefined;
  const rows = new Map<string, PullRequest>();
  const publish = () => {
    if (active && own) show(merged(own));
  };
  followers.add(publish);
  stopHosts ??= subscribeHosts(forgetRemovedHosts);
  if (!stopAttach) {
    let listeningAttach = true;
    const attachListener = listen<{
      state?: string;
      daemon?: { host?: string; version?: string; capabilities?: string[] };
    }>('river-pilot-attach', ({ payload }) => {
      const caps = payload?.daemon?.capabilities;
      if (!caps) return;
      const nextSupported = caps.includes(PR_INDEX_PAGED_CAPABILITY);
      const nextSig = `${payload.daemon?.host ?? ''}|${payload.daemon?.version ?? ''}|${caps.join(',')}`;
      const changed = nextSig !== hubAttachSig || hubSupportsPaged !== nextSupported;
      hubAttachSig = nextSig;
      hubSupportsPaged = nextSupported;
      // Preserve per-peer `pagedUnsupported` across periodic unchanged `Link::pong` attach
      // updates; only reset when the hub's connection identity or capabilities actually change.
      if (changed && nextSupported) {
        for (const ask of asks.values()) ask.pagedUnsupported = false;
      }
    });
    stopAttach = () => {
      listeningAttach = false;
      void attachListener.then((unlisten) => unlisten()).catch(() => {});
    };
    void attachListener
      .then((unlisten) => {
        if (!listeningAttach) unlisten();
      })
      .catch(() => {});
  }
  let loading = false;
  let pending = false;
  let stale = false;
  let relisted = false;
  const missed: Changes[] = [];
  const load = async (syncedHost?: string) => {
    askHosts(syncedHost);
    if (loading) {
      pending = true;
      return;
    }
    loading = true;
    do {
      pending = false;
      stale = false;
      missed.length = 0;
      try {
        let index = await workflow<PrIndex>('', 'pr_index');
        rows.clear();
        for (const pr of index.prs) rows.set(pr.id, pr);
        for (const changes of missed) index = applied(index, rows, changes) ?? index;
        own = index;
        publish();
      } catch (error) {
        stale = true;
        if (active) fail(error);
      }
    } while (active && pending);
    loading = false;
  };
  const stopHeld = rowsStore.onChanges((changes) => {
    const threads =
      changes.threads.length || changes.deletedThreads.length || changes.events.some(peerThread);
    if (changes.everything || changes.prs?.length) {
      // A read in flight may predate a `prs` row, and one that failed left no copy to take it.
      if (changes.everything || !own || loading || stale) stale = true;
      else {
        const next = applied(own, rows, changes);
        stale = !next;
        own = next ?? own;
      }
    } else if (threads && loading) missed.push(changes);
    else if (threads && own && !stale) {
      const next = applied(own, rows, changes) ?? own;
      relisted ||=
        next.prs.length !== own.prs.length || next.prs.some((pr, at) => pr !== own?.prs[at]);
      own = next;
    }
  });
  const stopRows = watchRows(
    ['prs'],
    undefined,
    () => {
      relisted = false;
      if (stale) return load();
      askHosts();
      publish();
    },
    () => relisted,
  );
  const synced = listen<{ host: string }>('river-pilot-peer-synced', ({ payload }) => {
    if (active) void load(payload.host);
  });
  const changed = listen('river-pilot-changed', () => {
    if (active) askHosts();
  });
  void load();
  return () => {
    active = false;
    if (closed) closedFollowers--;
    followers.delete(publish);
    stopHeld();
    stopRows();
    for (const listening of [synced, changed])
      void listening.then((unlisten) => unlisten()).catch(() => {});
    if (followers.size) return;
    stopHosts?.();
    stopHosts = undefined;
    stopAttach?.();
    stopAttach = undefined;
    for (const ask of asks.values()) {
      clearTimeout(ask.timer);
      ask.timer = undefined;
    }
  };
}
