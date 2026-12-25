import { memo, useCallback, useEffect, useRef, useState, useSyncExternalStore } from 'react';
import { copyText } from './clipboard';
import { ErrorDetails } from './ErrorDetails';
import { showToast } from './Toast';
import { applyContextEvent } from './ContextUsage';
import { useDismiss } from './hooks';
import { listen } from '@tauri-apps/api/event';
import { workflow } from './api';
import { rowsStore, watchRows } from './rows';
import { isLinkError } from './linkError';
import { hostOf, hostOffline, useHostDirectory, type HostLink } from './hosts';
import { usePeerRead } from './usePeerRead';
import type { RuntimeEvent, Thread, ThreadDetails } from './types';

const LIVE_STATS = ['usage', 'context', 'compaction'];
/** Event rows the stats are fetched again for; a compaction also for its count. */
const REFETCH_STATS = (kind: string) => kind !== 'usage' && kind !== 'context';

const NEWEST = { milestones: 'newest' };

/** Maximum number of threads kept in the warm/local details LRU caches. */
export const DETAILS_CACHE_LIMIT = 64;

/** Details fetched ahead of a visit, so the header and status bar render on the first frame. */
const warmDetails = new Map<string, ThreadDetails>();
const detailErrors = new Map<string, string>();
/** Per-thread monotonic request generation that survives release/reacquisition to reject stale replies. */
const detailsGeneration = new Map<string, number>();

type DetailsSnapshot = { details?: ThreadDetails; error: string };
const EMPTY_DETAILS: DetailsSnapshot = { details: undefined, error: '' };
const detailSnapshots = new Map<string, DetailsSnapshot>();
const detailSubscribers = new Map<string, Set<() => void>>();

function evictInactiveLru<V>(
  map: Map<string, V>,
  limit = DETAILS_CACHE_LIMIT,
  onEvict?: (evicted: string) => void,
) {
  if (map.size <= limit) return;
  for (const candidate of map.keys()) {
    if (map.size <= limit) break;
    if (activeDetails.has(candidate)) continue;
    map.delete(candidate);
    onEvict?.(candidate);
  }
}

function lruPut<V>(
  map: Map<string, V>,
  key: string,
  value: V,
  limit = DETAILS_CACHE_LIMIT,
  onEvict?: (evicted: string) => void,
) {
  map.delete(key);
  map.set(key, value);
  evictInactiveLru(map, limit, onEvict);
}

function evictWarmExtras() {
  evictInactiveLru(warmDetails, DETAILS_CACHE_LIMIT, (evicted) => {
    detailErrors.delete(evicted);
    detailSnapshots.delete(evicted);
  });
  evictInactiveLru(detailErrors, DETAILS_CACHE_LIMIT);
}

function touchWarmDetails(id: string) {
  const existing = warmDetails.get(id);
  if (!existing) return;
  warmDetails.delete(id);
  warmDetails.set(id, existing);
}

function notifyDetails(id: string) {
  const details = warmDetails.get(id);
  const error = detailErrors.get(id) ?? '';
  const prev = detailSnapshots.get(id);
  if (prev && prev.details === details && prev.error === error) return;
  if (details === undefined && !error) detailSnapshots.delete(id);
  else detailSnapshots.set(id, { details, error });
  for (const listener of detailSubscribers.get(id) ?? []) listener();
}

function readDetailsSnapshot(id: string): DetailsSnapshot {
  const existing = detailSnapshots.get(id);
  if (existing) return existing;
  const details = warmDetails.get(id);
  const error = detailErrors.get(id) ?? '';
  if (details === undefined && !error) return EMPTY_DETAILS;
  const snap: DetailsSnapshot = { details, error };
  detailSnapshots.set(id, snap);
  return snap;
}

const noopSubscribe = () => () => {};
const emptyDetailsSnapshot = () => EMPTY_DETAILS;

function subscribeDetails(id: string, listener: () => void): () => void {
  let set = detailSubscribers.get(id);
  if (!set) {
    set = new Set();
    detailSubscribers.set(id, set);
  }
  set.add(listener);
  return () => {
    set.delete(listener);
    if (!set.size) detailSubscribers.delete(id);
  };
}

/** Clears module-level warm details cache and active watchers between isolated unit tests. */
export function resetWarmDetailsForTest() {
  for (const entry of activeDetails.values()) entry.stop();
  activeDetails.clear();
  detailSubscribers.clear();
  warmDetails.clear();
  detailErrors.clear();
  detailSnapshots.clear();
  detailsGeneration.clear();
}

/** A thread's details reply is large, so its rows refetch it at most this often. */
export const DETAILS_FLOOR_MS = 10_000;

interface ActiveDetails {
  refs: number;
  refreshNow: () => void;
  stop: () => void;
}

const activeDetails = new Map<string, ActiveDetails>();

/** Refetches `id`'s details now, past `DETAILS_FLOOR_MS`: the user's own action changed them. */
export function refreshDetailsNow(id: string) {
  activeDetails.get(id)?.refreshNow();
}

function acquireDetails(id: string): () => void {
  const existing = activeDetails.get(id);
  if (existing) {
    existing.refs += 1;
    touchWarmDetails(id);
    return () => releaseDetails(id, existing);
  }
  touchWarmDetails(id);
  let active = true;
  let request = 0;
  let usageRevision = 0;
  let contextRevision = 0;
  let compactionRevision = 0;
  let liveCompactions: number | undefined;
  let replica: ThreadDetails | undefined;
  let loaded = false;
  let early: RuntimeEvent[] = [];
  const putWarm = (value: ThreadDetails) => {
    lruPut(warmDetails, id, value, DETAILS_CACHE_LIMIT, (evicted) => {
      detailErrors.delete(evicted);
      detailSnapshots.delete(evicted);
    });
  };
  const refresh = () => {
    const requested = ++request;
    const generation = (detailsGeneration.get(id) ?? 0) + 1;
    detailsGeneration.set(id, generation);
    early = [];
    const usageAtRequest = usageRevision;
    const contextAtRequest = contextRevision;
    const compactionAtRequest = compactionRevision;
    return workflow<ThreadDetails>(id, 'details', NEWEST).then(
      (d) => {
        // Drop any reply superseded by a newer request, even across release/reacquisition.
        if (detailsGeneration.get(id) !== generation) return;
        if (!active || requested !== request) {
          putWarm(d);
          return;
        }
        replica = d.ownerOffline ? d : undefined;
        if (compactionRevision !== compactionAtRequest) d.stats.compactions = liveCompactions;
        const missed = early;
        const current = warmDetails.get(id);
        const next: ThreadDetails = current
          ? {
              ...d,
              stats: {
                ...d.stats,
                usage: usageRevision === usageAtRequest ? d.stats.usage : current.stats.usage,
                context:
                  contextRevision === contextAtRequest ? d.stats.context : current.stats.context,
              },
            }
          : { ...d, stats: missed.reduce(applyContextEvent, d.stats) };
        putWarm(next);
        loaded = true;
        early = [];
        detailErrors.delete(id);
        notifyDetails(id);
      },
      (e) => {
        if (detailsGeneration.get(id) !== generation) return;
        // A dead link keeps whatever details are on screen; the chip
        // says the host is away and the resync refreshes them.
        if (active && requested === request && !isLinkError(e)) {
          lruPut(detailErrors, id, String(e));
          notifyDetails(id);
        }
      },
    );
  };
  let lastRefresh = 0;
  let soon: ReturnType<typeof setTimeout> | undefined;
  let inFlight = false;
  let wanted = false;
  let urgent = false;
  const run = () => {
    clearTimeout(soon);
    soon = undefined;
    lastRefresh = Date.now();
    inFlight = true;
    void refresh().finally(() => {
      inFlight = false;
      if (wanted && active) {
        wanted = false;
        const now = urgent;
        urgent = false;
        if (now) run();
        else refreshSoon();
      }
    });
  };
  const refreshNow = () => {
    if (!inFlight) return run();
    wanted = true;
    urgent = true;
  };
  // One request at a time, at most one per `DETAILS_FLOOR_MS`: a reply
  // slower than the floor is never superseded before it lands.
  const refreshSoon = () => {
    if (inFlight) {
      wanted = true;
      return;
    }
    if (soon) return;
    soon = setTimeout(run, Math.max(0, lastRefresh + DETAILS_FLOOR_MS - Date.now()));
  };
  const live = (payload: RuntimeEvent) => {
    if (!active) return;
    if (payload.kind !== 'context') usageRevision++;
    if (payload.kind !== 'usage') contextRevision++;
    if (payload.compactions !== undefined) {
      compactionRevision++;
      liveCompactions = payload.compactions;
    }
    if (!loaded) early.push(payload);
    const current = warmDetails.get(id);
    if (current) {
      putWarm({ ...current, stats: applyContextEvent(current.stats, payload) });
      notifyDetails(id);
    }
  };
  run();
  // Usage, context and compaction rows apply to the stats as they arrive;
  // every other event row, and a compaction for its count, refetches them.
  const stopDetails = watchRows(
    ['prs', 'artifacts', 'milestones', 'journal', 'workspaces', 'requests'],
    id,
    refreshSoon,
    ({ events }) =>
      events.some(({ threadId, body }) => threadId === id && REFETCH_STATS(String(body.kind))),
  );
  const stopRows = rowsStore.onChanges(({ events }) => {
    for (const event of events)
      if (event.threadId === id && LIVE_STATS.includes(String(event.body.kind)))
        live(event.body as unknown as RuntimeEvent);
  });
  // Another host's latency sample can't restore an offline owner. Once the
  // link returns, keep retrying until the owner itself answers.
  const hosts = listen<{ hosts: HostLink[] }>('river-pilot-hosts', ({ payload }) => {
    if (!active || !replica) return;
    const owner = replica.thread.host;
    if (owner && payload.hosts.some((link) => link.id === owner && hostOffline(link))) return;
    void refresh();
  });
  const entry: ActiveDetails = {
    refs: 1,
    refreshNow,
    stop: () => {
      active = false;
      clearTimeout(soon);
      stopDetails();
      stopRows();
      void hosts.then((stop) => stop());
    },
  };
  activeDetails.set(id, entry);
  return () => releaseDetails(id, entry);
}

function releaseDetails(id: string, entry: ActiveDetails) {
  entry.refs -= 1;
  if (entry.refs > 0) return;
  if (activeDetails.get(id) === entry) activeDetails.delete(id);
  entry.stop();
  evictWarmExtras();
}

export function useDetails(id: string | undefined) {
  const subscribe = useCallback(
    (listener: () => void) => (id ? subscribeDetails(id, listener) : noopSubscribe()),
    [id],
  );
  const getSnapshot = useCallback(
    () => (id ? readDetailsSnapshot(id) : emptyDetailsSnapshot()),
    [id],
  );
  const snapshot = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
  useEffect(() => {
    if (!id) return;
    return acquireDetails(id);
  }, [id]);
  return snapshot;
}

export function CopyValue({
  label,
  value,
  fail,
  children,
}: {
  label: string;
  value: string;
  fail(error: unknown): void;
  children?: React.ReactNode;
}) {
  const [menu, setMenu] = useState(false);
  const anchor = useRef<HTMLSpanElement>(null);
  useDismiss(menu, anchor, () => setMenu(false));
  const copy = () => {
    void copyText(value)
      .then(() => {
        setMenu(false);
        showToast(`Copied ${label}`, anchor.current);
      })
      .catch(fail);
  };
  return (
    <span className="copy-value" ref={anchor}>
      <button
        type="button"
        className="property"
        title={`Copy ${label}: ${value}`}
        aria-label={`Copy ${label}`}
        onClick={copy}
        onContextMenu={(e) => {
          e.preventDefault();
          setMenu(!menu);
        }}
      >
        {children ?? value}
      </button>
      {menu && (
        <button type="button" className="copy-menu" role="menuitem" onClick={copy}>
          Copy {label}
        </button>
      )}
    </span>
  );
}

export const ThreadHeader = memo(function ThreadHeader({
  thread,
  details,
  detailsError,
}: {
  thread: Thread;
  details?: ThreadDetails;
  detailsError: string;
}) {
  // A thread its host has not confirmed is not asked about (`provisional.ts`).
  const provisional = !!thread.provisional;
  const loadWorkspace = useCallback(
    () => (provisional ? Promise.resolve(undefined) : workflow(thread.id, 'workspace')),
    [thread.id, provisional],
  );
  const workspace = usePeerRead(thread.host, loadWorkspace);
  const { retry: refreshWorkspace } = workspace;
  useEffect(() => {
    const interval = setInterval(refreshWorkspace, 30_000);
    return () => clearInterval(interval);
  }, [refreshWorkspace]);
  const workspaceCwd = useRef(thread.cwd);
  useEffect(() => {
    if (workspaceCwd.current === thread.cwd) return;
    workspaceCwd.current = thread.cwd;
    refreshWorkspace();
  }, [thread.cwd, refreshWorkspace]);
  const owner = useHostDirectory((hosts) => hostOf(thread, hosts));
  const ownerOffline = !!details?.ownerOffline || hostOffline(owner);
  const offline = ownerOffline || workspace.error === 'offline' || isLinkError(detailsError);
  const notice = offline ? `${owner?.name ?? 'Its host'} is offline; retrying` : '';
  return (
    <>
      <header className="thread-header" data-tauri-drag-region="deep">
        <div className="header-main">
          {thread.hold && <small className="hold-badge">Hold: {thread.hold}</small>}
          <small className="header-offline" role="status">
            {notice}
          </small>
        </div>
      </header>
      {!offline && (workspace.detail || detailsError) && (
        <ErrorDetails
          message="Couldn’t refresh this workspace."
          detail={workspace.detail || detailsError}
        />
      )}
    </>
  );
});
