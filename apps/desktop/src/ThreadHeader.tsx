import { memo, useCallback, useEffect, useRef, useState } from 'react';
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
export const DETAILS_CACHE_LIMIT = 16;

/** Details fetched ahead of a visit, so the header and status bar render on the first frame. */
const warmDetails = new Map<string, ThreadDetails>();

function lruPut<V>(map: Map<string, V>, key: string, value: V, limit = DETAILS_CACHE_LIMIT) {
  map.delete(key);
  map.set(key, value);
  while (map.size > limit) {
    const oldest = map.keys().next().value;
    if (oldest === undefined) break;
    map.delete(oldest);
  }
}

function lruSet<V>(
  source: ReadonlyMap<string, V>,
  key: string,
  value: V,
  limit = DETAILS_CACHE_LIMIT,
): Map<string, V> {
  const next = new Map(source);
  lruPut(next, key, value, limit);
  return next;
}

function touchWarmDetails(id: string) {
  const existing = warmDetails.get(id);
  if (!existing) return;
  warmDetails.delete(id);
  warmDetails.set(id, existing);
}

/** Clears module-level warm details cache between isolated unit tests. */
export function resetWarmDetailsForTest() {
  warmDetails.clear();
}

/** A thread's details reply is large, so its rows refetch it at most this often. */
export const DETAILS_FLOOR_MS = 10_000;

const urgentRefreshes = new Map<string, Set<() => void>>();

/** Refetches `id`'s details now, past `DETAILS_FLOOR_MS`: the user's own action changed them. */
export function refreshDetailsNow(id: string) {
  for (const refresh of urgentRefreshes.get(id) ?? []) refresh();
}

export function useDetails(id: string | undefined) {
  const [cached, setCached] = useState<ReadonlyMap<string, ThreadDetails>>(
    () => new Map(warmDetails),
  );
  const [errors, setErrors] = useState<ReadonlyMap<string, string>>(() => new Map());
  useEffect(() => {
    if (!id) return;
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
    const refresh = () => {
      const requested = ++request;
      early = [];
      const usageAtRequest = usageRevision;
      const contextAtRequest = contextRevision;
      const compactionAtRequest = compactionRevision;
      return workflow<ThreadDetails>(id, 'details', NEWEST).then(
        (d) => {
          lruPut(warmDetails, id, d);
          if (active && requested === request) {
            replica = d.ownerOffline ? d : undefined;
            if (compactionRevision !== compactionAtRequest) d.stats.compactions = liveCompactions;
            const missed = early;
            setCached((cache) => {
              const current = cache.get(id);
              const next: ThreadDetails = current
                ? {
                    ...d,
                    stats: {
                      ...d.stats,
                      usage: usageRevision === usageAtRequest ? d.stats.usage : current.stats.usage,
                      context:
                        contextRevision === contextAtRequest
                          ? d.stats.context
                          : current.stats.context,
                    },
                  }
                : { ...d, stats: missed.reduce(applyContextEvent, d.stats) };
              return lruSet(cache, id, next);
            });
            loaded = true;
            early = [];
            setErrors((current) => {
              if (!current.has(id)) return current;
              const next = new Map(current);
              next.delete(id);
              return next;
            });
          }
        },
        (e) => {
          // A dead link keeps whatever details are on screen; the chip
          // says the host is away and the resync refreshes them.
          if (active && requested === request && !isLinkError(e))
            setErrors((current) => lruSet(current, id, String(e)));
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
    const urgentHere = urgentRefreshes.get(id) ?? new Set();
    urgentHere.add(refreshNow);
    urgentRefreshes.set(id, urgentHere);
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
    const live = (payload: RuntimeEvent) => {
      if (!active) return;
      if (payload.kind !== 'context') usageRevision++;
      if (payload.kind !== 'usage') contextRevision++;
      if (payload.compactions !== undefined) {
        compactionRevision++;
        liveCompactions = payload.compactions;
      }
      if (!loaded) early.push(payload);
      setCached((cache) => {
        const current = cache.get(id);
        return current
          ? lruSet(cache, id, { ...current, stats: applyContextEvent(current.stats, payload) })
          : cache;
      });
    };
    return () => {
      active = false;
      clearTimeout(soon);
      urgentHere.delete(refreshNow);
      if (!urgentHere.size) urgentRefreshes.delete(id);
      stopDetails();
      stopRows();
      void hosts.then((stop) => stop());
    };
  }, [id]);
  // A visit to a thread whose details were prefetched renders them on the
  // first frame; the refresh above reconciles.
  const details = id ? (cached.get(id) ?? warmDetails.get(id)) : undefined;
  return { details, error: id ? (errors.get(id) ?? '') : '' };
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
