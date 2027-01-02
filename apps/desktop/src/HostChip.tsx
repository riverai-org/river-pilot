import { fetchWhenSubscribed } from './subscribed';
import {
  type ReactNode,
  useCallback,
  useContext,
  useEffect,
  useEffectEvent,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from 'react';
import { createPortal } from 'react-dom';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { backend } from './api';
import { ContextMenu } from './ContextMenu';
import {
  type HostLink,
  type HostsState,
  type MigrationProgress,
  hostOf,
  hostsSnapshot,
  isHostRefusal,
  subscribeHosts,
  useHosts,
} from './hosts';
import type { Thread } from './types';
import { DaemonCapabilities, useDismiss } from './hooks';
import { KeyConfig, label as keyLabel } from './keys';
import { noteAttach } from './linkEpoch';
/** The window's link to this machine's daemon, as `backend('attach')` and `river-pilot-attach` report it. */
export type AttachState =
  | { state: 'local'; clientOnly?: boolean }
  | { state: 'connecting'; host: string; attempts: number; clientOnly?: boolean }
  | {
      state: 'connected';
      host: string;
      clientOnly?: boolean;
      rttMs?: number;
      samples?: number[];
      daemon?: {
        host?: string;
        name?: string;
        version?: string;
        /** What the daemon said it runs in its hello; an older one lacks newer entries. */
        capabilities?: string[];
        /** Whether this daemon is configured as a shared team daemon (`shared-daemon.toml`). */
        shared?: boolean;
      };
      syncing?: SyncProgress | null;
      gapSince?: string | null;
      /** The data connection, which carries events; calls go on control. */
      data?: 'up' | 'down';
      /** When the daemon last answered, once a connection has gone quiet. */
      quietSince?: string | null;
    }
  | {
      state: 'migrating';
      host: string;
      since: string;
      attempts: number;
      migration: MigrationProgress;
      clientOnly?: boolean;
    }
  | {
      state: 'incompatible';
      host: string;
      error: string;
      refused?: boolean;
      clientOnly?: boolean;
    }
  | {
      state: 'reconnecting';
      host: string;
      since: string;
      attempts: number;
      error: string;
      refused?: boolean;
      clientOnly?: boolean;
    };

/** Opens Settings → Hosts, from the host chip's menu or the status bar's
 * host notice: one action, counted by this one handler. */
export function manageHosts(openHosts: () => void): void {
  openHosts();
}

export interface SyncProgress {
  phase: 'catching_up' | 'applying';
  done?: number;
  total?: number;
}

export function useAttachState(onChange?: (state: AttachState) => void): AttachState {
  const [state, setState] = useState<AttachState>({ state: 'local' });
  // React can batch a loss of access and its recovery into a single render.
  const receive = useEffectEvent((next: AttachState) => {
    noteAttach(next);
    onChange?.(next);
    setState(next);
  });
  useEffect(() => {
    let disposed = false;
    let events = 0;
    const stop = listen<AttachState>('river-pilot-attach', ({ payload }) => {
      if (disposed) return;
      events++;
      receive(payload);
    });
    fetchWhenSubscribed(
      [stop],
      () => {
        const seen = events;
        void backend<AttachState>('attach', {})
          .then((current) => {
            if (disposed || events !== seen) return;
            receive(current);
          })
          .catch(() => {});
      },
      () => !disposed,
    );
    return () => {
      disposed = true;
      void stop.then((unlisten) => unlisten());
    };
  }, []);
  return state;
}

/**
 * What this window's daemon listed in its hello: empty until one has said hello, and the
 * last daemon's list while the link reconnects. The array changes only with its contents.
 */
export function useDaemonCapabilities(attach: AttachState): readonly string[] {
  const [known, setKnown] = useState<readonly string[]>(noCapabilities);
  const current =
    attach.state === 'connected' && attach.daemon
      ? (attach.daemon.capabilities ?? noCapabilities)
      : undefined;
  if (current && current.join('\n') !== known.join('\n')) setKnown(current);
  return known;
}
const noCapabilities: readonly string[] = [];

/**
 * Whether the daemon that owns threads on host `owner` runs `capability`: this window's
 * daemon (`hub`, from `useDaemonCapabilities`) for its own threads, else the linked peer's
 * hello as its `river-pilot-hosts` entry carries it. A peer the list lacks, or one not connected,
 * runs nothing.
 */
export function ownerSupports(
  owner: string | undefined,
  capability: string,
  hub: readonly string[],
  hosts: HostsState = hostsSnapshot(),
): boolean {
  if (!owner || owner === hosts.self.id) return hub.includes(capability);
  const link = hosts.hosts.find((host) => host.id === owner);
  const attach = link && linkState(link);
  return (
    attach?.state === 'connected' && attach.daemon?.capabilities?.includes(capability) === true
  );
}

/**
 * `ownerSupports`, or `undefined` while the window cannot tell: before this
 * window's daemon's hello, or while the owner's link is not up.
 */
export function ownerRuns(
  owner: string | undefined,
  capability: string,
  hub: readonly string[],
  hosts: HostsState = hostsSnapshot(),
): boolean | undefined {
  if (!hub.length) return undefined;
  if (!owner || owner === hosts.self.id) return hub.includes(capability);
  const link = hosts.hosts.find((host) => host.id === owner);
  const attach = link && linkState(link);
  if (attach?.state !== 'connected' || !attach.daemon?.capabilities) return undefined;
  return attach.daemon.capabilities.includes(capability);
}

/**
 * This window's daemon's host id, following the host list; `''` until the list has loaded.
 * A thread, or a card, with no owner or with this one is the daemon's own.
 */
export function useSelfHost(): string {
  const read = () => hostsSnapshot().self.id;
  return useSyncExternalStore(subscribeHosts, read, read);
}

/** `ownerSupports` for this window's daemon, following the host list. */
export function useOwnerSupports(owner: string | undefined, capability: string): boolean {
  const hub = useContext(DaemonCapabilities);
  const read = () => ownerSupports(owner, capability, hub);
  return useSyncExternalStore(subscribeHosts, read, read);
}

/** A blip shorter than this never reaches the status bar. */
export const RECONNECT_GRACE_MS = 2_000;
/** A gap shorter than this is never called "behind", and a catch-up with nothing changed is confirmed silently. */
export const GAP_NOTICE_MS = 30_000;
/** How long the passive "in sync · N changes" confirmation stays. */
export const IN_SYNC_MS = 4_000;
export const IN_SYNC_QUIET_MS = 2_000;
/** Smoothed round trips above this, three in a row, mark the link slow; three below `SLOW_CLEAR_MS` clear it. */
export const SLOW_RTT_MS = 400;
export const SLOW_CLEAR_MS = 250;

/** What the status-bar chip shows, after debouncing the raw attach state. */
export type ChipView =
  | { kind: 'local' }
  | { kind: 'live'; host: string; rttMs?: number; slow: boolean }
  | { kind: 'connecting'; host: string }
  | { kind: 'migrating'; host: string; since: string; migration: MigrationProgress }
  | { kind: 'incompatible'; host: string; error: string; refused?: boolean }
  | { kind: 'reconnecting'; host: string; since: string }
  /** The daemon starting waits for another process of the app to let the store go. */
  | { kind: 'waiting'; host: string; waiting: string }
  | {
      kind: 'syncing';
      host: string;
      behindMs?: number;
      done?: number;
      total?: number;
      rttMs?: number;
    }
  | { kind: 'inSync'; host: string; changes: number }
  | { kind: 'eventsPaused'; host: string; since?: string }
  | { kind: 'quiet'; host: string; since: string }
  | { kind: 'offline'; host: string; since: string };

export interface ChipInput {
  attach: AttachState;
  now: number;
  /** Changes committed by the last catch-up, with when it committed. */
  synced?: { at: number; changes: number; gapMs: number } | null;
  slow: boolean;
  /** What this machine's daemon, starting, waits for (`daemon_waiting`). */
  waiting?: string | null;
}

/**
 * The chip is quiet unless there is something to say: `reconnecting` only
 * after the grace, `syncing` for every catch-up until the window reports
 * itself current, `behind` only for gaps worth noticing, and `in sync · N`
 * only when N > 0.
 */
export function chipView({ attach, now, synced, slow, waiting }: ChipInput): ChipView {
  // However long the wait, it is said: a holder that never lets go is one
  // a person can see and end.
  if (waiting && (attach.state === 'connecting' || attach.state === 'reconnecting'))
    return { kind: 'waiting', host: attach.host, waiting };
  switch (attach.state) {
    case 'local':
      return { kind: 'local' };
    case 'connecting':
      return { kind: 'connecting', host: attach.host };
    case 'migrating':
      return {
        kind: 'migrating',
        host: attach.host,
        since: attach.since,
        migration: attach.migration,
      };
    case 'incompatible':
      return {
        kind: 'incompatible',
        host: attach.host,
        error: attach.error,
        refused: attach.refused,
      };
    case 'reconnecting': {
      const down = now - Date.parse(attach.since);
      if (down < RECONNECT_GRACE_MS) return { kind: 'live', host: attach.host, slow };
      if (down >= 5 * 60_000) return { kind: 'offline', host: attach.host, since: attach.since };
      return { kind: 'reconnecting', host: attach.host, since: attach.since };
    }
    case 'connected': {
      if (attach.data === 'down')
        return { kind: 'eventsPaused', host: attach.host, since: attach.quietSince ?? undefined };
      if (attach.quietSince) return { kind: 'quiet', host: attach.host, since: attach.quietSince };
      const gapMs = attach.gapSince ? now - Date.parse(attach.gapSince) : 0;
      if (attach.syncing)
        return {
          kind: 'syncing',
          host: attach.host,
          behindMs: gapMs >= GAP_NOTICE_MS ? gapMs : undefined,
          done: attach.syncing.done,
          total: attach.syncing.total,
          rttMs: slow ? (attach.samples?.at(-1) ?? attach.rttMs) : undefined,
        };
      if (synced) {
        const shownFor = now - synced.at;
        if (synced.changes > 0 && shownFor < IN_SYNC_MS)
          return { kind: 'inSync', host: attach.host, changes: synced.changes };
        if (synced.changes === 0 && synced.gapMs >= GAP_NOTICE_MS && shownFor < IN_SYNC_QUIET_MS)
          return { kind: 'inSync', host: attach.host, changes: 0 };
      }
      const rttMs = slow ? (attach.samples?.at(-1) ?? attach.rttMs) : attach.rttMs;
      return { kind: 'live', host: attach.host, rttMs, slow };
    }
  }
}

/** Hysteresis for the "slow link" dot: three samples over the bar to set it, three under the clear bar to drop it. */
export function slowLink(previous: boolean, samples: number[] | undefined): boolean {
  const recent = (samples ?? []).slice(-3);
  if (recent.length < 3) return previous;
  if (!previous && recent.every((ms) => ms > SLOW_RTT_MS)) return true;
  if (previous && recent.every((ms) => ms < SLOW_CLEAR_MS)) return false;
  return previous;
}

export function formatGap(ms: number): string {
  if (!Number.isFinite(ms)) return '0 s';
  const seconds = Math.max(0, Math.round(ms / 1000));
  if (seconds < 60) return `${seconds} s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes} m`;
  const hours = Math.floor(minutes / 60);
  if (hours < 48) return `${hours} h`;
  return `${Math.floor(hours / 24)} d`;
}

/** Safe elapsed ms since an optional epoch-second `startedAt` or ISO `since`. */
export function safeElapsedMs(
  now: number,
  startedAtSec?: number,
  sinceIso?: string,
): number | null {
  if (startedAtSec !== undefined && Number.isFinite(startedAtSec) && startedAtSec > 0) {
    return Math.max(0, now - startedAtSec * 1000);
  }
  if (sinceIso) {
    const parsed = Date.parse(sinceIso);
    if (Number.isFinite(parsed)) return Math.max(0, now - parsed);
  }
  return null;
}

/**
 * The chip's clock, last catch-up, and slow-link verdict live outside
 * React as one store: render reads a snapshot, and a 500 ms tick while
 * something time-based is on screen advances it.
 */
interface ChipClock {
  now: number;
  synced: { at: number; changes: number; gapMs: number } | null;
  slow: boolean;
}
let clock: ChipClock = { now: Date.now(), synced: null, slow: false };
const clockListeners = new Set<() => void>();
function setClock(patch: Partial<ChipClock>) {
  clock = { ...clock, ...patch, now: Date.now() };
  for (const listener of clockListeners) listener();
}
function subscribeClock(listener: () => void) {
  clockListeners.add(listener);
  return () => {
    clockListeners.delete(listener);
  };
}

/** `reconcile()` reports what a catch-up changed; the chip shows it briefly. */
export function reportSync(changes: number, gapMs: number) {
  setClock({ synced: { at: Date.now(), changes, gapMs } });
}

function useChipClock(attach: AttachState): ChipClock {
  const snapshot = useSyncExternalStore(
    subscribeClock,
    () => clock,
    () => clock,
  );
  const samples = attach.state === 'connected' ? attach.samples : undefined;
  // Hysteresis folds each new sample list into the verdict, outside render.
  useEffect(() => {
    const verdict = slowLink(clock.slow, samples);
    if (verdict !== clock.slow) setClock({ slow: verdict });
  }, [samples]);
  const ticking =
    attach.state === 'reconnecting' ||
    attach.state === 'connecting' ||
    attach.state === 'migrating' ||
    (attach.state === 'connected' &&
      (!!attach.syncing || !!attach.quietSince || attach.data === 'down')) ||
    (snapshot.synced !== null && snapshot.now - snapshot.synced.at < IN_SYNC_MS);
  useEffect(() => {
    if (!ticking) return;
    const timer = setInterval(() => setClock({}), 500);
    return () => clearInterval(timer);
  }, [ticking]);
  // A state change from the backend should read a fresh clock too.
  useEffect(() => {
    setClock({});
  }, [attach]);
  return snapshot;
}

function label(
  view: ChipView,
  now: number,
  localName: string,
): { text: string; detail?: string; dot: string; title: string } {
  switch (view.kind) {
    case 'local':
      return { text: localName, dot: 'connected', title: 'Threads run in this app' };
    case 'connecting':
      return {
        text: `${view.host} · connecting`,
        dot: 'connecting',
        title: `Opening the session with ${view.host}`,
      };
    case 'migrating': {
      const m = view.migration;
      const pct = m.percent !== undefined ? ` ${Math.min(100, Math.max(0, m.percent))}%` : '';
      const elapsedMs = safeElapsedMs(now, m.startedAt, view.since);
      const parts = [
        `${view.host} is migrating to River Pilot: ${m.phaseLabel}${pct}`,
        m.detail || undefined,
        elapsedMs !== null ? `Elapsed: ${formatGap(elapsedMs)}` : undefined,
        m.reason ? `Why this takes a moment: ${m.reason}` : undefined,
      ].filter(Boolean);
      return {
        text: `${view.host} · migrating${pct}`,
        detail: m.phaseLabel,
        dot: 'connecting',
        title: parts.join('\n'),
      };
    }
    case 'incompatible':
      return {
        text: view.refused ? `${view.host} · refused` : `${view.host} · needs update`,
        dot: view.refused ? 'failed' : 'waiting',
        title:
          view.error ||
          (view.refused
            ? `${view.host} refused this host link`
            : `${view.host} needs a River Pilot update`),
      };
    case 'waiting':
      return {
        text: `${view.host} · ${view.waiting.charAt(0).toLowerCase()}${view.waiting.slice(1)}`,
        dot: 'connecting',
        title: `${view.waiting}; River Pilot connects once it has. Threads resume then.`,
      };
    case 'reconnecting':
      return {
        text: `${view.host} · reconnecting ${formatGap(now - Date.parse(view.since))}`,
        dot: 'connecting',
        title: `The session with ${view.host} dropped; retrying. Threads keep running there.`,
      };
    case 'offline':
      return {
        text: `${view.host} · offline ${formatGap(now - Date.parse(view.since))}`,
        dot: 'failed',
        title: `${view.host} has not answered since ${new Date(view.since).toLocaleTimeString()}. Threads keep running there if it is up.`,
      };
    case 'syncing': {
      const progress =
        view.done !== undefined && view.total !== undefined ? ` ${view.done} of ${view.total}` : '';
      const behind = view.behindMs !== undefined ? ` · ${formatGap(view.behindMs)} behind` : '';
      return {
        text: `${view.host} · syncing${progress}${behind}`,
        detail: view.rttMs !== undefined ? `${view.rttMs} ms` : undefined,
        dot: view.rttMs !== undefined ? 'waiting' : 'connecting',
        title:
          view.rttMs !== undefined
            ? `Catching up on what changed on ${view.host} over a slow link (${view.rttMs} ms round trip)`
            : `Catching up on what changed on ${view.host}`,
      };
    }
    case 'quiet':
      return {
        text: `${view.host} · not responding ${formatGap(now - Date.parse(view.since))}`,
        dot: 'connecting',
        title: `${view.host} has not answered since ${new Date(view.since).toLocaleTimeString()}. Threads keep running there if it is up.`,
      };
    case 'eventsPaused':
      return {
        text: view.since
          ? `${view.host} · events paused ${formatGap(now - Date.parse(view.since))}`
          : `${view.host} · reconnecting events`,
        dot: 'connecting',
        title: `Calls to ${view.host} go through; its updates resume when the data connection is back`,
      };
    case 'inSync':
      return {
        text:
          view.changes > 0
            ? `${view.host} · in sync · ${view.changes} change${view.changes === 1 ? '' : 's'}`
            : `${view.host} · in sync`,
        dot: 'connected',
        title: 'Caught up',
      };
    case 'live':
      return {
        text: view.host,
        detail: view.rttMs !== undefined ? `${view.rttMs} ms` : undefined,
        dot: view.slow ? 'waiting' : 'connected',
        title: view.slow
          ? `The link to ${view.host} is slow (${view.rttMs} ms round trip); everything still works`
          : `Threads run on ${view.host} in its river-pilot-daemon`,
      };
  }
}

const LOCAL: AttachState = { state: 'local' };

/**
 * What this machine's daemon, starting, waits for, asked every second
 * while the window's link to it is down (`active`): another process of
 * the app letting the store go.
 */
function useDaemonWaiting(active: boolean): string | null {
  const [waiting, setWaiting] = useState<string | null>(null);
  useEffect(() => {
    if (!active) return;
    let live = true;
    const ask = () =>
      void invoke<string | null>('daemon_waiting').then(
        (said) => {
          if (live) setWaiting(typeof said === 'string' && said ? said : null);
        },
        () => {},
      );
    ask();
    const timer = setInterval(ask, 1_000);
    return () => {
      live = false;
      clearInterval(timer);
      setWaiting(null);
    };
  }, [active]);
  return active ? waiting : null;
}

/** The dot a host's link earns, read from `linkState` as the status-bar chip reads it. */
export function linkDot(link: HostLink): 'connected' | 'connecting' {
  const attach = linkState(link);
  if (attach.state !== 'connected') return 'connecting';
  return attach.data === 'down' || attach.quietSince || attach.syncing ? 'connecting' : 'connected';
}

/** The link state a peer's `river-pilot-hosts` entry amounts to, in the chip's terms. */
export function linkState(link: HostLink): AttachState {
  switch (link.state) {
    case 'connected':
      return {
        state: 'connected',
        host: link.name,
        rttMs: link.rttMs,
        samples: link.samples,
        daemon: link.daemon,
        syncing: link.synced ? null : { phase: 'catching_up' },
        data: link.data,
        quietSince: link.quietSince,
      };
    case 'connecting':
      return { state: 'connecting', host: link.name, attempts: link.attempts ?? 0 };
    case 'incompatible':
      return {
        state: 'incompatible',
        host: link.name,
        error: link.error ?? `${link.name} needs a River Pilot update`,
        refused: isHostRefusal(link, hostsSnapshot().self.shared ?? false),
      };
    case 'reconnecting':
      if (link.migration) {
        return {
          state: 'migrating',
          host: link.name,
          since: link.since ?? new Date().toISOString(),
          attempts: link.attempts ?? 0,
          migration: link.migration,
        };
      }
      return {
        state: 'reconnecting',
        host: link.name,
        since: link.since ?? new Date().toISOString(),
        attempts: link.attempts ?? 0,
        error: link.error ?? '',
      };
  }
}

/**
 * The status bar's first chip: the host the selected thread runs on and
 * how its link is doing, with every host behind it. The window's own link
 * to this machine's daemon shows the machine's name; a thread on a peer shows
 * that peer's link and round trip.
 */
export function HostChip({
  attach,
  thread,
  refreshAll,
  openHosts,
  children,
}: {
  attach: AttachState;
  thread?: Thread;
  refreshAll(): void;
  openHosts(): void;
  /** The host list the popover shows. */
  children: ReactNode;
}) {
  const hosts = useHosts();
  const keys = useContext(KeyConfig);
  const link = hostOf(thread, hosts);
  // One object per input, so the clock effect keyed on it runs only when
  // the link or the hub's state changes, not on every render.
  const shown = useMemo<AttachState>(() => {
    if (link) return linkState(link);
    return attach.state === 'connected' && !attach.syncing ? LOCAL : attach;
  }, [attach, link]);
  const { now, synced, slow } = useChipClock(shown);
  const waiting = useDaemonWaiting(
    !link && (shown.state === 'connecting' || shown.state === 'reconnecting'),
  );
  const view = chipView({ attach: shown, now, synced, slow, waiting });
  const { text, detail, dot, title } = label(view, now, hosts.self.name);
  const [open, setOpen] = useState<DOMRect | null>(null);
  const button = useRef<HTMLButtonElement>(null);
  const popover = useRef<HTMLDivElement>(null);
  const inside = useMemo(() => [button, popover], []);
  const refocus = useRef(false);
  const close = useCallback(() => {
    refocus.current = !!popover.current?.contains(document.activeElement);
    setOpen(null);
  }, []);
  useDismiss(!!open, inside, close);
  useEffect(() => {
    if (!open) return;
    const chip = button.current;
    return () => {
      // Only when focus was in the popover and left with it: a click elsewhere put it where it belongs.
      const active = document.activeElement;
      if (refocus.current && (!active || active === document.body)) chip?.focus();
    };
  }, [open]);
  return (
    <span className="host-chip-anchor">
      <button
        ref={button}
        className={`host-chip ${view.kind}`}
        aria-label="Connection"
        aria-haspopup="menu"
        aria-expanded={!!open}
        title={title}
        onClick={(event) => {
          if (open) close();
          else setOpen(event.currentTarget.getBoundingClientRect());
        }}
      >
        <span className={`status-dot ${dot}`} aria-hidden="true" />
        <span className="host-chip-text">{text}</span>
        {detail && <span className="host-chip-detail">{detail}</span>}
      </button>
      {open &&
        createPortal(
          <ContextMenu
            ref={popover}
            x={open.right}
            y={open.top - 4}
            className="host-chip-menu"
            focusOnOpen
            label="Hosts"
          >
            {children}
            <div className="host-chip-footer">
              <button
                role="menuitem"
                onClick={() => {
                  close();
                  refreshAll();
                }}
              >
                Refresh everything <kbd>{keyLabel(keys, 'refresh_all')}</kbd>
              </button>
              <button
                role="menuitem"
                onClick={() => {
                  close();
                  manageHosts(openHosts);
                }}
              >
                Manage hosts…
              </button>
            </div>
          </ContextMenu>,
          document.body,
        )}
    </span>
  );
}
