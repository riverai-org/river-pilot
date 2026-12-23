import { listen } from '@tauri-apps/api/event';
import { useState, useSyncExternalStore } from 'react';
import { backend } from './api';
import { clearDocumentCache, evictCachedDocumentsForHost } from './documentCache';
import type { Thread } from './types';

/** Live migration progress emitted by a remote host upgrading to River Pilot. */
export interface MigrationProgress {
  version?: number;
  target?: string;
  productName?: string;
  phase: string;
  phaseLabel: string;
  detail?: string;
  reason?: string;
  percent?: number;
  filesDone?: number;
  filesTotal?: number;
  bytesDone?: number;
  bytesTotal?: number;
  etaSecs?: number;
  strategy?: string;
  startedAt?: number;
  updatedAt?: number;
}

/** One daemon this machine's daemon is linked to, as `river-pilot-hosts` lists it. */
export interface HostLink {
  /** The peer's host id; absent while it is still being dialed. */
  id?: string;
  /** The ssh destination it was dialed as, or the name a dialing peer gave. */
  name: string;
  /** `incompatible`: the host needs a River Pilot install/update or refused the link; `reconnecting` with `migration` carries live upgrade progress. */
  state: 'connecting' | 'connected' | 'reconnecting' | 'incompatible';
  rttMs?: number;
  samples?: number[];
  /** The data connection, which carries events; calls go on control. */
  data?: 'up' | 'down';
  /** When the peer last answered, once a connection to it has gone quiet. */
  quietSince?: string;
  since?: string;
  attempts?: number;
  error?: string;
  /** True when the daemon explicitly refused the link (shared mode, identity, or conflict). */
  refused?: boolean;
  /** True when the host explicitly needs River Pilot installed or updated (overrides shared-mode refusal classification). */
  needsUpdate?: boolean;
  /** Structured live progress while `state === 'reconnecting'` during an upgrade. */
  migration?: MigrationProgress;
  /** What the peer's hello said; a peer that dialed in sends only `capabilities` (plus optional `os`/`home`). */
  daemon?: {
    host?: string;
    name?: string;
    version?: string;
    capabilities?: string[];
    /** The peer is a shared daemon (`shared-daemon.toml`). */
    shared?: boolean;
    /** The peer daemon's OS (`std::env::consts::OS`, e.g. `'linux'`, `'macos'`). */
    os?: string;
    /** The peer daemon's `$HOME` directory. */
    home?: string;
  };
  /** This daemon links to the peer one way, as a shared daemon's client: it
   * said so, or this daemon holds it as one (`shared-hosts.toml`). */
  shared?: boolean;
  /** This daemon holds the peer's threads and their items. */
  synced?: boolean;
  /** The peer dialed this daemon; it cannot be reconnected from here. */
  inbound?: boolean;
  /** How this outbound SSH host link is currently carried (`ssh`, `iroh`, or `ssh_fallback`). */
  transport?: 'ssh' | 'iroh' | 'ssh_fallback';
  /** Live Iroh network path while `transport === 'iroh'`. */
  irohPath?: 'direct' | 'relayed';
  /** Relay URL while `irohPath === 'relayed'`. */
  irohRelay?: string;
  /** Peer socket address while `irohPath === 'direct'`. */
  irohAddr?: string;
  /** Pre-ready Iroh failure that triggered `ssh_fallback`. */
  irohError?: string;
}

/** One inbound computer allowed to reach this machine's local SSH server over Iroh (and, if granted, to link natively). */
export interface AllowedComputer {
  endpoint: string;
  name: string;
  addedAt?: string;
}

/** Live network path of a warm outbound `river-pilot/ssh/1` QUIC connection. */
export interface IrohLivePath {
  path: 'direct' | 'relayed';
  relay?: string;
  addr?: string;
}

/** One outbound host route configured in `iroh-hosts.toml`. */
export interface DialRoute {
  host: string;
  endpoint: string;
  relays: string[];
  addrs: string[];
  fallbackSsh: boolean;
  livePath?: IrohLivePath;
}

/** This daemon's Iroh host-link configuration and live path summary (`iroh-hosts.toml`). */
export interface IrohHostsState {
  endpoint?: string | null;
  sshPort: number;
  allow: AllowedComputer[];
  /** Endpoints of allowed computers also granted native links; absent from older daemons. */
  linked?: string[];
  dial: DialRoute[];
}

export interface HostEntry {
  name: string;
  workspace: string;
  command: string[];
}

export interface HostsConfig {
  defaultHost: string;
  hosts: HostEntry[];
}

export interface HostsState {
  /** This daemon: its host id, machine name, and optional OS/home/Iroh metadata. */
  self: {
    id: string;
    name: string;
    shared?: boolean;
    os?: string;
    home?: string;
    irohEndpoint?: string | null;
  };
  hosts: HostLink[];
  config: HostsConfig;
  /** Present on daemons that support `river-pilot/ssh/1` host links, for this computer's local user. */
  irohHosts?: IrohHostsState;
}

const empty: HostsState = {
  self: { id: '', name: '' },
  hosts: [],
  config: { defaultHost: '', hosts: [] },
};
let state: HostsState = empty;
const listeners = new Set<() => void>();
const hostEpochs = new Map<string, number>();
let subscription: Promise<() => void> | undefined;
let configSubscription: Promise<() => void> | undefined;
let hostEvents = 0;
let loadSeq = 0;

/** Whether `link` is connected with its data channel ready for calls. */
export function hostReady(link: HostLink | null | undefined): boolean {
  return link?.state === 'connected' && link.data !== 'down';
}

/**
 * Counts how many times `host` has transitioned to ready (`hostReady`),
 * updated synchronously on every host-list update outside React so a fast
 * drop-and-reconnect batched into one render still moves the count.
 */
export function hostEpoch(host: string): number {
  return hostEpochs.get(host) ?? 0;
}

// A sample replaces every link on the wire. Compare once per host, not once per
// thread. Diagnostics still receive every sample through the full store.
let directory = empty;
const directoryListeners = new Set<() => void>();

function reuse<T>(previous: T, next: T): T {
  return previous === next || JSON.stringify(previous) === JSON.stringify(next) ? previous : next;
}

function updateDirectory(next: HostsState) {
  const self = reuse(directory.self, next.self);
  const config = reuse(directory.config, next.config);
  const hosts = next.hosts.map((link, index) => {
    const entry = { ...link };
    delete entry.rttMs;
    delete entry.samples;
    const previous = directory.hosts[index];
    return previous ? reuse(previous, entry) : entry;
  });
  if (
    self === directory.self &&
    config === directory.config &&
    hosts.length === directory.hosts.length &&
    hosts.every((link, index) => link === directory.hosts[index])
  )
    return;
  directory = { self, config, hosts };
  for (const listener of directoryListeners) listener();
}

function set(next: HostsState) {
  const prev = state;
  state = next;
  const selfChanged = !!(prev.self.id && next.self.id && prev.self.id !== next.self.id);
  if (selfChanged) {
    clearDocumentCache();
  } else {
    for (const link of prev.hosts) {
      if (!link.id || link.state !== 'connected') continue;
      const updated = next.hosts.find((entry) => entry.id === link.id);
      if (!updated || updated.state !== 'connected') evictCachedDocumentsForHost(link.id);
    }
  }
  const prevHosts = selfChanged ? [] : prev.hosts;
  for (const link of next.hosts) {
    if (!link.id || !hostReady(link)) continue;
    const previous = prevHosts.find((entry) => entry.id === link.id);
    if (!hostReady(previous)) {
      hostEpochs.set(link.id, (hostEpochs.get(link.id) ?? 0) + 1);
    }
  }
  updateDirectory(next);
  for (const listener of listeners) listener();
}

function subscribe() {
  subscription ??= listen<{ hosts: HostLink[] }>('river-pilot-hosts', ({ payload }) => {
    hostEvents++;
    set({ ...state, hosts: payload.hosts });
  }).catch((error: unknown) => {
    subscription = undefined;
    throw error;
  });
  configSubscription ??= listen('river-pilot-config', () => {
    void loadHosts().catch(() => {});
  }).catch((error: unknown) => {
    configSubscription = undefined;
    throw error;
  });
  return Promise.allSettled([subscription, configSubscription]);
}

/**
 * Loads the host list and follows `river-pilot-hosts` and `river-pilot-config`;
 * called at startup, when Settings → Hosts opens, and after every resync or host mutation.
 */
export async function loadHosts(): Promise<HostsState> {
  const seq = ++loadSeq;
  await subscribe();
  if (seq !== loadSeq) return state;
  const seen = hostEvents;
  const loaded = await backend<Partial<HostsState> | undefined>('hosts', {});
  if (seq !== loadSeq) return state;
  // Ignore bare `{ hosts: [] }` stubs that carry neither `self`, `config`, nor `irohHosts`
  // (every real daemon response includes `self` and `config`).
  if (!loaded?.self && !loaded?.config && !loaded?.irohHosts) return state;
  const next: HostsState = {
    self: loaded.self ?? state.self,
    hosts: hostEvents === seen ? (loaded.hosts ?? []) : state.hosts,
    config: loaded.config ? { ...empty.config, ...loaded.config } : state.config,
    ...(loaded.irohHosts !== undefined ? { irohHosts: loaded.irohHosts } : {}),
  };
  set(next);
  return next;
}

/**
 * The hub caught up with host `id`. Its list of links says so too, but up to
 * 100 ms later, and what follows from the host is current from now on.
 */
export function markSynced(id: string) {
  if (!state.hosts.some((link) => link.id === id && link.synced === false)) return;
  const hosts = state.hosts.map((link) => (link.id === id ? { ...link, synced: true } : link));
  set({ ...state, hosts });
}

export function hostsSnapshot(): HostsState {
  return state;
}

/** Names the hosts this window shows outright, for tests; `loadHosts` drives it otherwise. */
export function setHostsForTest(next: Partial<HostsState>) {
  loadSeq++;
  set({ ...empty, ...next, config: { ...empty.config, ...next.config } });
}

/** Calls `listener` on every change to the host list; returns the unsubscribe. */
export function subscribeHosts(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** The ids of the hosts this window shows threads of: its own and every linked peer. */
export function knownHostIds(hosts: HostsState = state): ReadonlySet<string> {
  return new Set(
    [hosts.self.id, ...hosts.hosts.map((link) => link.id)].filter((id): id is string => !!id),
  );
}

/** This daemon's own host id, as last loaded; empty before the first load. */
export function selfHostId(hosts: HostsState = state): string {
  return hosts.self.id;
}

export function useHosts(): HostsState {
  return useSyncExternalStore(subscribeHosts, hostsSnapshot, hostsSnapshot);
}

export function subscribeHostDirectory(listener: () => void) {
  directoryListeners.add(listener);
  return () => {
    directoryListeners.delete(listener);
  };
}

/** Select a stable value without subscribing to latency samples or Iroh routes. */
export function useHostDirectory<T>(select: (hosts: HostsState) => T): T {
  const read = () => select(directory);
  return useSyncExternalStore(subscribeHostDirectory, read, read);
}

/** The link a thread runs over, or `null` for a thread on this machine. */
export function hostOf(thread: Pick<Thread, 'host'> | undefined, hosts: HostsState = state) {
  if (!thread || !thread.host || thread.host === hosts.self.id) return null;
  return hosts.hosts.find((host) => host.id === thread.host) ?? null;
}

/** Live migration progress attached to a host currently upgrading to River Pilot. */
export function hostMigration(link: HostLink | null | undefined): MigrationProgress | null {
  return link?.state === 'reconnecting' && link.migration ? link.migration : null;
}

/**
 * Whether an `incompatible` host link is a policy/identity refusal (shared
 * daemon mode or duplicate-host conflict) rather than a host needing a
 * River Pilot install/update.
 */
export function isHostRefusal(link: HostLink | null | undefined, selfShared = false): boolean {
  if (link?.state !== 'incompatible') return false;
  if (link.refused === true) return true;
  if (link.needsUpdate === true) return false;
  return (
    selfShared ||
    link.shared === true ||
    link.daemon?.shared === true ||
    (link.error ?? '').includes('shared daemon')
  );
}

/** The name a host id is listed under in `hosts.toml`, if it is linked. */
export function hostLabel(id: string, hosts: HostsState = state): string | undefined {
  return hosts.hosts.find((host) => host.id === id)?.name;
}

/** What to call the host a thread runs on. */
export function hostName(thread: Pick<Thread, 'host'> | undefined, hosts: HostsState = state) {
  const link = hostOf(thread, hosts);
  if (link) return link.name;
  if (thread?.host && thread.host !== hosts.self.id) return thread.host.slice(0, 8);
  return hosts.self.name;
}

/** Whether a thread's host is this machine. */
export function isLocal(thread: Pick<Thread, 'host'> | undefined, hosts: HostsState = state) {
  return !thread || !thread.host || thread.host === hosts.self.id;
}

/** How long a host must stay silent before its threads stop reading as live. */
export const UNRESPONSIVE_MS = 15_000;

const silenceListeners = new Set<() => void>();
let silenceTimer: ReturnType<typeof setInterval> | undefined;
let silenceNow: number | undefined;

function subscribeSilence(listener: () => void) {
  silenceListeners.add(listener);
  silenceNow ??= Date.now();
  silenceTimer ??= setInterval(() => {
    silenceNow = Date.now();
    silenceListeners.forEach((notify) => notify());
  }, 1_000);
  return () => {
    silenceListeners.delete(listener);
    if (silenceListeners.size) return;
    clearInterval(silenceTimer);
    silenceTimer = undefined;
    silenceNow = undefined;
  };
}

const noClock = () => () => {};

/** Only the active chat displays a duration. Indicators just cross the threshold. */
export function useOwnerSilence(
  link: HostLink | null,
  mode: 'elapsed' | 'threshold' = 'elapsed',
): number | null {
  const since =
    link?.state === 'connected'
      ? link.quietSince
      : link?.state === 'reconnecting'
        ? link.since
        : undefined;
  const [mountedAt] = useState(Date.now);
  const start = since ? Date.parse(since) : NaN;
  const read = () => {
    if (!Number.isFinite(start)) return null;
    const silent = (silenceNow ?? mountedAt) - start;
    if (silent < UNRESPONSIVE_MS) return null;
    return mode === 'threshold' ? UNRESPONSIVE_MS : silent;
  };
  return useSyncExternalStore(Number.isFinite(start) ? subscribeSilence : noClock, read, read);
}

export function hostOffline(link: HostLink | null): boolean {
  return link !== null && link.state !== 'connected';
}

/**
 * The host `⌘N` creates on: the configured default while its link is up,
 * else this machine, so a down or refused host never blocks a new thread.
 */
export function defaultHost(hosts: HostsState = state): string {
  const name = hosts.config.defaultHost;
  const link = hosts.hosts.find((host) => host.name === name);
  return link?.state === 'connected' ? name : '';
}

/** Every host a new thread may be created on, this machine first. */
export function hostChoices(
  hosts: HostsState = state,
): { value: string; label: string; link: HostLink | null }[] {
  return [
    { value: '', label: hosts.self.name, link: null },
    ...hosts.config.hosts.map((entry) => ({
      value: entry.name,
      label: entry.name,
      link: hosts.hosts.find((host) => host.name === entry.name) ?? null,
    })),
  ];
}

/** The `host` to send with a file request for `thread`'s files; `undefined` for this machine. */
export function fileHost(thread: Pick<Thread, 'host'> | undefined, hosts: HostsState = state) {
  return isLocal(thread, hosts) ? undefined : thread?.host;
}

/** The `host` of every host whose files this window reads: this machine, then each linked one up. */
export function fileHosts(hosts: HostsState = state): (string | undefined)[] {
  return [
    undefined,
    ...hosts.hosts.flatMap((link) =>
      link.id && link.id !== hosts.self.id && link.state === 'connected' ? [link.id] : [],
    ),
  ];
}

/**
 * The arguments a file request takes for a folder: its path and, off this
 * machine, its host. `owner` is the thread the folder belongs to, or `null`
 * for a folder said outright to be on this machine.
 */
export function fileArgs(
  cwd: string,
  owner: Pick<Thread, 'host'> | null,
): { cwd: string; host?: string } {
  const host = owner ? fileHost(owner) : undefined;
  return host ? { cwd, host } : { cwd };
}

/** The folder new threads on `name` start in when nothing lends one, from `hosts.toml`. */
export function hostWorkspace(name: string, hosts: HostsState = state): string {
  return hosts.config.hosts.find((entry) => entry.name === name)?.workspace ?? '';
}

/** Whether `thread` runs on the host a `hostChoices` value names, by host id rather than name. */
export function runsOn(thread: Pick<Thread, 'host'>, choice: string, hosts: HostsState = state) {
  return choice
    ? !isLocal(thread, hosts) && thread.host === hostIdOf(choice, hosts)
    : isLocal(thread, hosts);
}

/** The host id for a choice from `hostChoices`; this machine's for `''`. */
export function hostIdOf(choice: string, hosts: HostsState = state): string {
  if (!choice) return hosts.self.id;
  return hosts.hosts.find((host) => host.name === choice)?.id ?? choice;
}

/** Whether `host` (`null` for this machine) is currently known to be offline/reconnecting. */
export function isHostOffline(host: string | null, hosts: HostsState = state): boolean {
  if (host === null) return false;
  const link = hosts.hosts.find((entry) => entry.id === host);
  return link !== undefined && link.state !== 'connected';
}

function pathWithin(path: string, prefix: string | undefined): boolean {
  if (!prefix) return false;
  const clean = prefix.replace(/\/+$/, '');
  return !!clean && (path === clean || path.startsWith(`${clean}/`));
}

function selfIsMac(hosts: HostsState): boolean {
  if (hosts.self.os) return hosts.self.os === 'macos';
  if (hosts.self.home?.startsWith('/Users/')) return true;
  return typeof document !== 'undefined' && 'mac' in document.documentElement.dataset;
}

function selfIsLinux(hosts: HostsState): boolean {
  if (hosts.self.os) return hosts.self.os === 'linux';
  return !!hosts.self.home?.startsWith('/home/');
}

export interface HostProbePlan {
  /** First host to check (`null` = this machine). */
  primary: string | null;
  /** Ordered fallback hosts to check if `primary` misses or is offline. */
  fallbacks: (string | null)[];
  /**
   * When true, probe `primary` and the first fallback in parallel (fast `stat`) so a dual-host
   * path (`~/...` or generic POSIX like `/etc/hosts`) can open immediately on `primary` while
   * surfacing a quiet host switcher in the workspace tab header when both hosts hold a copy.
   */
  parallel: boolean;
}

/**
 * Ranks which host(s) should be probed for a file link `path` clicked inside a thread owned by
 * `threadHost` (`null` = this machine).
 *
 * - Relative paths probe only `threadHost`.
 * - `/Users/...` (macOS home) probes the local Mac first when this machine is macOS — even inside
 *   a remote VM thread and even while that VM is offline.
 * - `/home/...` (Linux home) stays on `threadHost` when `threadHost` is Linux; when clicked inside
 *   a local macOS thread, probes connected Linux peers (preferring exact `home` or longest
 *   configured `workspace` prefix match).
 * - `~/...` and generic absolute POSIX paths (`/etc/...`, `/tmp/...`) probe `threadHost` and
 *   (when remote) this machine in parallel so dual-host switching works seamlessly.
 */
export function rankHostsForPath(
  path: string,
  threadHost: string | null,
  hosts: HostsState = state,
): HostProbePlan {
  const isWindowsPath =
    /^[a-zA-Z]:[\\/]/.test(path) ||
    path.startsWith('\\\\') ||
    /^\/\/[^/\\]+\/[^/\\]+(?:\/|$)/.test(path);
  if (isWindowsPath) {
    const selfIsWin =
      hosts.self.os === 'windows' ||
      (hosts.self.home !== undefined &&
        (/^[a-zA-Z]:[\\/]/.test(hosts.self.home) ||
          hosts.self.home.startsWith('\\\\') ||
          /^\/\/[^/\\]+\/[^/\\]+(?:\/|$)/.test(hosts.self.home)));
    if (threadHost !== null) {
      const threadLink = hosts.hosts.find((link) => link.id === threadHost);
      const threadIsKnownNonWin =
        threadLink?.daemon?.os !== undefined && threadLink.daemon.os !== 'windows';
      if (threadIsKnownNonWin && selfIsWin) {
        return { primary: null, fallbacks: [threadHost], parallel: false };
      }
      return {
        primary: threadHost,
        fallbacks: selfIsWin ? [null] : [],
        parallel: false,
      };
    }
    return { primary: null, fallbacks: [], parallel: false };
  }
  const isHome = path === '~' || path.startsWith('~/');
  const isAbsolute = path.startsWith('/');
  if (!isAbsolute && !isHome) {
    return { primary: threadHost, fallbacks: [], parallel: false };
  }

  const dedupe = (list: (string | null)[], exclude: string | null): (string | null)[] => {
    const out: (string | null)[] = [];
    for (const item of list) {
      if (item === exclude || out.includes(item)) continue;
      out.push(item);
    }
    return out;
  };

  // Explicit macOS `/Users/...` path.
  if (path.startsWith('/Users/')) {
    if (threadHost !== null) {
      const threadLink = hosts.hosts.find((link) => link.id === threadHost);
      const threadWorkspace = hosts.config.hosts.find(
        (entry) => entry.name === threadLink?.name,
      )?.workspace;
      const threadIsKnownNonMac =
        (threadLink?.daemon?.os !== undefined && threadLink.daemon.os !== 'macos') ||
        Boolean(threadLink?.daemon?.home?.startsWith('/home/')) ||
        Boolean(threadWorkspace?.startsWith('/home/'));
      if (!threadIsKnownNonMac) {
        const localAlsoMac = selfIsMac(hosts) || pathWithin(path, hosts.self.home);
        return {
          primary: threadHost,
          fallbacks: dedupe([null], threadHost),
          parallel: localAlsoMac,
        };
      }
    }
    if (selfIsMac(hosts) || pathWithin(path, hosts.self.home)) {
      return {
        primary: null,
        fallbacks: dedupe([threadHost], null),
        parallel: false,
      };
    }
    const macPeer = hosts.hosts.find(
      (link) =>
        link.state === 'connected' &&
        link.id &&
        (link.daemon?.os === 'macos' || pathWithin(path, link.daemon?.home)),
    );
    if (macPeer?.id) {
      if (threadHost !== null || selfIsLinux(hosts) || Boolean(hosts.self.os)) {
        return {
          primary: macPeer.id,
          fallbacks: dedupe([threadHost, null], macPeer.id),
          parallel: false,
        };
      }
      return {
        primary: null,
        fallbacks: dedupe([macPeer.id], null),
        parallel: false,
      };
    }
  }

  // Explicit Linux `/home/...` path.
  if (path.startsWith('/home/')) {
    const connectedPeers = hosts.hosts.filter(
      (link): link is HostLink & { id: string } =>
        link.state === 'connected' && !!link.id && link.id !== hosts.self.id,
    );
    const scorePeer = (link: HostLink & { id: string }): number => {
      const configured = hosts.config.hosts.find((entry) => entry.name === link.name)?.workspace;
      const workspaceMatch = pathWithin(path, configured) ? (configured?.length ?? 0) : 0;
      const homeMatch = pathWithin(path, link.daemon?.home) ? (link.daemon?.home?.length ?? 0) : 0;
      if (workspaceMatch > 0 || homeMatch > 0) {
        return (
          (workspaceMatch > 0 ? 2000 + workspaceMatch : 0) + (homeMatch > 0 ? 1000 + homeMatch : 0)
        );
      }
      if (link.daemon?.os === 'linux') return 100;
      if (!link.daemon?.os) return 10;
      return -1;
    };
    const rankedLinuxPeers = connectedPeers
      .map((link) => ({ id: link.id, score: scorePeer(link) }))
      .filter((entry) => entry.score >= 0)
      .sort((a, b) => b.score - a.score)
      .map((entry) => entry.id);

    if (threadHost !== null) {
      const threadLink = hosts.hosts.find((link) => link.id === threadHost);
      const threadIsMac = threadLink?.daemon?.os === 'macos';
      if (!threadIsMac) {
        return {
          primary: threadHost,
          fallbacks: dedupe([...rankedLinuxPeers, null], threadHost),
          parallel: false,
        };
      }
      if (rankedLinuxPeers.length > 0) {
        const primary = rankedLinuxPeers[0];
        return {
          primary,
          fallbacks: dedupe([...rankedLinuxPeers.slice(1), threadHost, null], primary),
          parallel: false,
        };
      }
    } else if (selfIsMac(hosts) && !pathWithin(path, hosts.self.home)) {
      if (rankedLinuxPeers.length > 0) {
        const primary = rankedLinuxPeers[0];
        return {
          primary,
          fallbacks: dedupe([...rankedLinuxPeers.slice(1), null], primary),
          parallel: false,
        };
      }
    } else if (rankedLinuxPeers.length > 0) {
      return {
        primary: null,
        fallbacks: dedupe(rankedLinuxPeers, null),
        parallel: false,
      };
    }
  }

  // `~/...` or generic absolute POSIX (`/tmp/...`, `/etc/...`, `/opt/...`):
  if (threadHost !== null) {
    return { primary: threadHost, fallbacks: [null], parallel: true };
  }
  return { primary: null, fallbacks: [], parallel: false };
}
