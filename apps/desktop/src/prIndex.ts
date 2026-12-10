import { listen } from '@tauri-apps/api/event';
import { workflow } from './api';
import { hostsSnapshot, subscribeHosts } from './hosts';
import { type Changes, rowsStore, watchRows } from './rows';
import type { PullRequest } from './types';

export interface PrIndex {
  prs: PullRequest[];
  threads: { id: string; title: string }[];
}

/** A linked host is asked for its PR index again at most this often, then once more after. */
export const PEER_INDEX_FLOOR_MS = 10_000;
/** Longest wait between retries after a linked host's PR index request fails or times out. */
export const PEER_INDEX_BACKOFF_MAX_MS = 60_000;

interface HostAsk {
  asked: number;
  inflight: boolean;
  again: boolean;
  forced: boolean;
  failures: number;
  retryAt: number;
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

const linkedIds = () =>
  new Set(hostsSnapshot().hosts.flatMap((link) => (link.id ? [link.id] : [])));
const hostConnected = (id: string) =>
  hostsSnapshot().hosts.some((link) => link.id === id && link.state === 'connected');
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

/**
 * The linked hosts whose every PR the shown index holds. A host not among them has not answered,
 * or has sent its open PRs only, so its threads' PRs are unknown, not none.
 */
export function completeHosts(): string[] {
  const links = linkedIds();
  return [...completeIndexes].filter((id) => links.has(id) && linkedIndexes.has(id));
}

/** Asks `id` for its index; one request per host at a time, shared by every view. */
function askHost(id: string, name: string, force = false) {
  const ask = asks.get(id) ?? {
    asked: 0,
    inflight: false,
    again: false,
    forced: false,
    failures: 0,
    retryAt: 0,
  };
  asks.set(id, ask);
  if (ask.inflight) {
    ask.again = true;
    ask.forced ||= force;
    return;
  }
  const wait = Math.max(ask.asked + PEER_INDEX_FLOOR_MS, ask.retryAt) - Date.now();
  if (!force && wait > 0) {
    ask.timer ??= setTimeout(() => {
      ask.timer = undefined;
      if (followers.size && hostConnected(id) && asks.get(id) === ask) askHost(id, name, true);
    }, wait);
    return;
  }
  clearTimeout(ask.timer);
  ask.timer = undefined;
  ask.inflight = true;
  ask.asked = Date.now();
  const complete = closedFollowers > 0;
  let failed = false;
  workflow<PrIndex>('', 'pr_index', { host: id, ...(complete ? {} : { openOnly: true }) })
    .then(
      (index) => {
        ask.failures = 0;
        ask.retryAt = 0;
        if (!linkedIds().has(id)) return;
        linkedIndexes.set(id, index);
        if (complete) completeIndexes.add(id);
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
      ask.inflight = false;
      const again = ask.again;
      const forced = ask.forced && !failed;
      ask.again = false;
      ask.forced = false;
      if (!again || !followers.size || !hostConnected(id) || asks.get(id) !== ask) return;
      askHost(id, name, forced);
    });
}

function askHosts(force?: string) {
  for (const { id, name, state } of hostsSnapshot().hosts)
    if (id && state === 'connected') askHost(id, name, id === force);
}

/** Drops what a removed host sent and stops asking it. */
function forgetRemovedHosts() {
  const links = linkedIds();
  let removed = false;
  for (const id of new Set([...asks.keys(), ...linkedIndexes.keys()])) {
    if (links.has(id)) continue;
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
      if (id && state === 'connected') askHost(id, name, true);
  let own: PrIndex | undefined;
  const rows = new Map<string, PullRequest>();
  const publish = () => {
    if (active && own) show(merged(own));
  };
  followers.add(publish);
  stopHosts ??= subscribeHosts(forgetRemovedHosts);
  let loading = false;
  let pending = false;
  let stale = false;
  let relisted = false;
  const missed: Changes[] = [];
  const load = async (force?: string) => {
    askHosts(force);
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
    for (const ask of asks.values()) {
      clearTimeout(ask.timer);
      ask.timer = undefined;
    }
  };
}
