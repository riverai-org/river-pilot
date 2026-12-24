import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { useCallback, useEffect, useMemo, useSyncExternalStore } from 'react';
import * as api from './api';
import { hostLabel, hostReady, hostsSnapshot, selfHostId, type HostsState } from './hosts';
import { reportUnscoped } from './report';
import type {
  ArtifactShare,
  ShareAudienceKind,
  ShareAudienceOption,
  ShareImage,
  ShareImageChoices,
  ShareImageLeftOut,
  SharePreview,
  ShareProviderCapabilities,
  ShareProviderInfo,
  ShareProviderStatus,
  ShareTargetKind,
} from './types';

export type {
  ArtifactShare,
  ShareAudienceKind,
  ShareAudienceOption,
  ShareImage,
  ShareImageChoices,
  ShareImageLeftOut,
  SharePreview,
  ShareProviderCapabilities,
  ShareProviderInfo,
  ShareProviderStatus,
  ShareTargetKind,
};

/** Daemon event emitted whenever shared links change on a host. */
export const SHARES_CHANGED_EVENT = 'river-pilot-shares-changed';

/** Daemon capability gating personal-peer artifact sharing across linked computers. */
export const PEER_ARTIFACT_SHARES_CAPABILITY = 'peer_artifact_shares';

/** Daemon capability: `share_preview` answers what a link would leave out. */
export const SHARE_PREVIEW_CAPABILITY = 'peer_share_preview';

export type ShareHostMode =
  | { kind: 'local' }
  | { kind: 'remote_supported'; host: string; name: string }
  | { kind: 'remote_shared'; host: string; name: string }
  | { kind: 'remote_offline'; host: string; name: string }
  | { kind: 'remote_legacy'; host: string; name: string };

export interface SharesChangedPayload {
  host: string;
  threadId?: string | null;
  shareId?: string;
  providerId?: string;
}

export interface ByoHttpProviderConfig {
  id: string;
  label: string;
  url: string;
  authHeader?: string;
  authScheme?: string;
  authGated?: boolean;
  audienceLabel?: string | null;
}

export type ByoHttpProviderView = Required<ByoHttpProviderConfig> & {
  kind: 'http';
  effectiveAudienceLabel: string;
  hasSecret: boolean;
};

export interface ListArtifactSharesInput {
  host?: string;
  threadId?: string;
  targetKind?: ShareTargetKind;
  targetRef?: string;
  cwd?: string;
  includeRevoked?: boolean;
}

export interface CreateArtifactShareInput {
  provider?: string;
  targetKind: ShareTargetKind;
  targetRef: string;
  cwd?: string;
  title?: string;
  liveSync?: boolean;
  audienceKind?: ShareAudienceKind;
  audienceEmails?: string[];
  /** Paths the user was shown and lets the link name. */
  confirmedPaths?: string[];
  images?: ShareImageChoices;
}

export interface SharePreviewInput {
  host?: string;
  threadId?: string;
  provider: string;
  targetKind: ShareTargetKind;
  targetRef: string;
  cwd?: string;
  /** The title the link would have, which is checked too. */
  title?: string;
  /** The link to update, which is not asked again about what it may already say. */
  shareId?: string;
}

/** Whether a thread carries a private flag that disallows external artifact sharing. */
export function isPrivateThread(flags?: readonly string[]): boolean {
  return Boolean(flags?.includes('private'));
}

/** Stable key matching a `ShareTrigger` target across `RecordPane` and `SharePopover`. */
export const shareTargetKey = (kind: ShareTargetKind, ref: string, cwd?: string): string =>
  kind === 'file' ? `file:${cwd ?? ''}:${ref}` : `${kind}:${ref}`;

/**
 * Determines how this desktop window may interact with artifact sharing on `host`.
 * Local sharing never requires `peer_artifact_shares` (preserving compatibility with
 * older local daemons); remote sharing requires both the local daemon and a connected
 * personal linked computer to advertise `peer_artifact_shares`.
 */
export function shareHostMode(
  host: string | undefined,
  hub: readonly string[],
  hosts: HostsState = hostsSnapshot(),
): ShareHostMode {
  if (!isRemoteShareHost(host)) return { kind: 'local' };
  const link = hosts.hosts.find((entry) => entry.id === host || entry.name === host);
  const name = link?.name || remoteHostDisplayName(host);
  const resolvedHost = link?.id ?? host ?? '';
  if (hosts.self.shared || link?.shared || link?.daemon?.shared) {
    return { kind: 'remote_shared', host: resolvedHost, name };
  }
  if (link?.state === 'incompatible') {
    return { kind: 'remote_legacy', host: resolvedHost, name };
  }
  if (link && !hostReady(link)) {
    return { kind: 'remote_offline', host: resolvedHost, name };
  }
  if (
    !link ||
    !hub.includes(PEER_ARTIFACT_SHARES_CAPABILITY) ||
    !link.daemon?.capabilities?.includes(PEER_ARTIFACT_SHARES_CAPABILITY)
  ) {
    return { kind: 'remote_legacy', host: resolvedHost, name };
  }
  return { kind: 'remote_supported', host: resolvedHost, name };
}

/** Whether an artifact can be shared from this desktop window (matches `SharePopover`). */
export const canShareArtifact = (
  host?: string,
  owner?: { flags?: readonly string[]; deleted?: boolean },
  requireOwner = false,
  hub: readonly string[] = [],
  hosts?: HostsState,
): boolean => {
  const mode = shareHostMode(host, hub, hosts);
  return (
    (mode.kind === 'local' || mode.kind === 'remote_supported') &&
    (!requireOwner || Boolean(owner)) &&
    !owner?.deleted &&
    !owner?.flags?.length
  );
};

const RAW_AUDIENCE_KIND_TOKENS = new Set([
  'org',
  'emails',
  'repo_access',
  'anyone_with_link',
  'custom',
]);

/**
 * Formats an audience label from daemon metadata, guaranteeing `anyone_with_link`
 * is always rendered clearly and raw audience kind tokens (like `'emails'` or
 * `'repo_access'`) fall through to friendly human-readable labels.
 */
export function displayAudienceLabel(
  audienceKind: ShareAudienceKind | string | undefined,
  audienceLabel: string | undefined,
): string {
  const trimmed = audienceLabel?.trim();
  const usableLabel = trimmed && !RAW_AUDIENCE_KIND_TOKENS.has(trimmed) ? trimmed : '';
  if (audienceKind === 'anyone_with_link') {
    if (!usableLabel || /\bprivate\b/i.test(usableLabel)) return 'Anyone with the link';
    return usableLabel;
  }
  if (usableLabel) return usableLabel;
  switch (audienceKind) {
    case 'org':
      return 'Organization';
    case 'emails':
      return 'Specific people';
    case 'repo_access':
      return 'Repository collaborators';
    case 'custom':
      return 'Restricted';
    default:
      return audienceKind || 'Restricted';
  }
}

/** Deduplicated audiences accepted by `provider`; falls back to its default for older daemons. */
export function providerAudiences(provider: ShareProviderInfo): ShareAudienceOption[] {
  const seen = new Set<ShareAudienceKind>();
  const out = (provider.supportedAudiences ?? []).filter((entry) => {
    if (!entry?.kind || seen.has(entry.kind)) return false;
    if (entry.kind === 'emails' && !provider.capabilities.supportsEmailAcl) return false;
    seen.add(entry.kind);
    return true;
  });
  return out.length > 0 ? out : [{ kind: provider.audienceKind, label: provider.audienceLabel }];
}

function runWorkflow<T>(threadId: string, operation: string, input: object = {}): Promise<T> {
  if (typeof api.workflow !== 'function') {
    return Promise.reject(new Error(`workflow unavailable for ${operation}`));
  }
  return api.workflow<T>(threadId, operation, input);
}

interface ProviderCacheEntry {
  providers: readonly ShareProviderInfo[];
  loaded: boolean;
  loading: boolean;
  error: string;
}

interface QueryMeta {
  loaded: boolean;
  loading: boolean;
  error?: string;
}

interface ActiveTargetRegistration {
  hostKey: string;
  threadId?: string;
  targetKind: ShareTargetKind;
  targetRef: string;
  cwd?: string;
  count: number;
}

const EMPTY_PROVIDERS: readonly ShareProviderInfo[] = Object.freeze([]);
const MAX_CACHE_ENTRIES = 500;

let storeVersion = 0;
const listeners = new Set<() => void>();
const byoProviderListeners = new Set<(providerId?: string) => void>();

const providersByHost = new Map<string, ProviderCacheEntry>();
const providerFetchSeq = new Map<string, number>();

const sharesById = new Map<string, ArtifactShare>();
const confirmedSharesById = new Map<string, ArtifactShare>();
const queryShareIds = new Map<string, readonly string[]>();
const queryMeta = new Map<string, QueryMeta>();
const queryFetchSeq = new Map<string, number>();
const inFlightQueryKeys = new Set<string>();
let withdrawalEpoch = 0;
const withdrawnThreadSeq = new Map<string, number>();

const mutationSeq = new Map<string, number>();
const inFlightMutations = new Map<string, number>();
const pendingLiveSyncCounts = new Map<string, number>();
const mutationChains = new Map<string, Promise<void>>();

const activeProviderHosts = new Map<string, { threadId?: string; count: number }>();
const activeTargetQueries = new Map<string, ActiveTargetRegistration>();
const activeAllShareHosts = new Map<string, { host?: string; count: number }>();
let activeShareKey: string | null = null;
let pendingShareKey: string | null = null;
const shareUiListeners = new Set<() => void>();
const subscribeShareUi = (listener: () => void) => {
  shareUiListeners.add(listener);
  return () => shareUiListeners.delete(listener);
};
const bumpShareUi = () => {
  for (const listener of shareUiListeners) listener();
};

/** Updates the open workspace artifact's share key (for ⌘K) and clears stale open requests. */
export function setActiveShareKey(key: string | null) {
  const clearPending = pendingShareKey !== null && pendingShareKey !== key;
  if (activeShareKey === key && !clearPending) return;
  activeShareKey = key;
  if (clearPending) pendingShareKey = null;
  bumpShareUi();
}

/** Requests the visible `ShareTrigger` matching `key` to open its `SharePopover`, or clears it. */
export function requestShareOpen(key: string | null) {
  if (pendingShareKey === key) return;
  pendingShareKey = key;
  bumpShareUi();
}

export const useActiveShareKey = (): string | null =>
  useSyncExternalStore(subscribeShareUi, () => activeShareKey);

export const usePendingShare = (key: string): boolean =>
  useSyncExternalStore(subscribeShareUi, () => pendingShareKey === key);

let unlisteners: Promise<UnlistenFn>[] | null = null;
let eventEpoch = 0;
let trackingEpoch = 0;
let providerEventSeq = 0;

function bump() {
  storeVersion += 1;
  for (const listener of listeners) listener();
}

function subscribeSet<T>(set: Set<T>, fn: T) {
  set.add(fn);
  if (listeners.size + byoProviderListeners.size === 1) attachEvents();
  return () => {
    set.delete(fn);
    if (listeners.size + byoProviderListeners.size === 0) detachEvents();
  };
}
const subscribeStore = (listener: () => void) => subscribeSet(listeners, listener);
/** Subscribes to cross-window BYO provider changes without activating share-provider polling. */
export const subscribeShareProviderChanges = (onChange: (providerId?: string) => void) =>
  subscribeSet(byoProviderListeners, onChange);

function getVersion(): number {
  return storeVersion;
}

function isLocalShareHost(host: string | undefined): boolean {
  if (!host) return true;
  const local = selfHostId();
  return Boolean(local && host === local);
}

/** Whether `host` refers to a linked remote host rather than the local daemon. */
export function isRemoteShareHost(host: string | undefined): boolean {
  return !isLocalShareHost(host);
}

/** Friendly display name for a remote computer in sharing guidance, with `'that computer'` fallback. */
export function remoteHostDisplayName(host: string | undefined): string {
  if (!host) return 'that computer';
  return hostLabel(host) || host || 'that computer';
}

function remoteHostKey(host: string | undefined): string {
  return host && isRemoteShareHost(host) ? host : '';
}

function isEventRemoteHost(host: string | undefined): boolean {
  if (!host) return false;
  const local = selfHostId();
  return local
    ? host !== local
    : hostsSnapshot().hosts.some((entry) => entry.id === host || entry.name === host);
}

function sameShareHost(a: string | undefined, b: string | undefined): boolean {
  return isLocalShareHost(a) && isLocalShareHost(b) ? true : Boolean(a && b && a === b);
}

function allQueryKey(host?: string): string {
  const remote = remoteHostKey(host);
  return remote ? `all:${remote}` : 'all';
}

function resolveRemoteFileRef(targetRef: string, cwd: string | undefined): string {
  if (!cwd || /^([a-zA-Z]:[\\/]|\\\\|\/)/.test(targetRef)) return targetRef;
  const sep = cwd.includes('\\') && !cwd.includes('/') ? '\\' : '/';
  return `${cwd.replace(/[\\/]+$/, '')}${sep}${targetRef.replace(/^[\\/]+/, '')}`;
}

function remoteHostPayload(host?: string): { host?: string } {
  const remote = remoteHostKey(host);
  return remote ? { host: remote } : {};
}

function isTerminalShareState(state: ArtifactShare['state']): boolean {
  return state === 'revoked' || state === 'abandoned';
}

function targetQueryKey(
  host: string | undefined,
  threadId: string | undefined,
  targetKind: ShareTargetKind,
  targetRef: string,
  cwd?: string,
): string {
  const scope = remoteHostKey(host);
  if (targetKind === 'file') {
    return `target:${scope}:file:${cwd ?? ''}:${targetRef}`;
  }
  return `target:${scope}:${threadId ?? ''}:${targetKind}:${targetRef}`;
}

function isQueryPinned(key: string): boolean {
  return key === 'all' || activeAllShareHosts.has(key) || activeTargetQueries.has(key);
}

function isReferencedByAnyActiveQuery(id: string): boolean {
  for (const [key, entry] of activeAllShareHosts) {
    if (entry.count > 0 && queryShareIds.get(key)?.includes(id)) return true;
  }
  for (const [key, reg] of activeTargetQueries) {
    if (reg.count > 0 && queryShareIds.get(key)?.includes(id)) return true;
  }
  return false;
}

function isSharePinned(id: string): boolean {
  return (inFlightMutations.get(id) ?? 0) > 0 || isReferencedByAnyActiveQuery(id);
}

function isReferencedByOtherQuery(excludeKey: string, id: string): boolean {
  for (const [otherKey, otherIds] of queryShareIds) {
    if (otherKey !== excludeKey && otherIds.includes(id)) return true;
  }
  return false;
}

function setBounded<K, V>(map: Map<K, V>, key: K, value: V, isPinned?: (candidate: K) => boolean) {
  if (map.has(key)) map.delete(key);
  map.set(key, value);
  if (map.size <= MAX_CACHE_ENTRIES) return;
  for (const candidate of map.keys()) {
    if (map.size <= MAX_CACHE_ENTRIES) break;
    if (candidate === key || isPinned?.(candidate)) continue;
    map.delete(candidate);
  }
}

function setShareEntry(id: string, share: ArtifactShare) {
  setBounded(sharesById, id, share, isSharePinned);
}

function setConfirmedShareEntry(id: string, share: ArtifactShare) {
  setBounded(confirmedSharesById, id, share, isSharePinned);
}

function setQueryIds(key: string, ids: readonly string[]) {
  setBounded(queryShareIds, key, ids, isQueryPinned);
}

function setQueryMetaEntry(key: string, meta: QueryMeta) {
  setBounded(queryMeta, key, meta, isQueryPinned);
}

function setQuerySeq(key: string, seq: number) {
  setBounded(queryFetchSeq, key, seq, isQueryPinned);
}

function setMutationSeqEntry(id: string, seq: number) {
  setBounded(mutationSeq, id, seq, isSharePinned);
}

interface ThreadLifecycleEvent {
  kind?: string;
  threadId?: string;
  host?: string;
  thread?: { id?: string; host?: string; deleted?: boolean; flags?: readonly string[] };
}

function handleThreadLifecycleEvent(event: ThreadLifecycleEvent | undefined) {
  if (!event) return;
  const withdrawn =
    event.kind === 'threadDeleted' ||
    (event.kind === 'thread' &&
      (Boolean(event.thread?.deleted) || Boolean(event.thread?.flags?.length)));
  if (!withdrawn) return;
  const threadId = event.threadId || event.thread?.id;
  if (!threadId) return;
  const eventHost = event.host ?? event.thread?.host;
  // Local shares (including `pending_revoke` / removed-provider rows) are authoritatively
  // driven by local `river-pilot-shares-changed` events; never evict them on thread updates.
  if (eventHost && !isEventRemoteHost(eventHost)) return;
  const matchesRemoteHost = (candidateHost: string | undefined): boolean =>
    isRemoteShareHost(candidateHost) && (!eventHost || candidateHost === eventHost);

  withdrawalEpoch += 1;
  setBounded(withdrawnThreadSeq, threadId, withdrawalEpoch);

  const evictedIds = new Set<string>();
  const collectMatches = (map: Map<string, ArtifactShare>) => {
    for (const [id, share] of map) {
      if (share.threadId === threadId && matchesRemoteHost(share.host)) {
        evictedIds.add(id);
      }
    }
  };
  collectMatches(sharesById);
  collectMatches(confirmedSharesById);

  let changed = false;
  for (const id of evictedIds) {
    sharesById.delete(id);
    confirmedSharesById.delete(id);
    pendingLiveSyncCounts.delete(id);
    changed = true;
  }

  for (const [key, ids] of queryShareIds) {
    if (key === 'all' || key.startsWith('target::')) continue;
    const filtered = ids.filter((id) => !evictedIds.has(id));
    if (filtered.length !== ids.length) {
      setQueryIds(key, filtered);
      changed = true;
    }
  }

  // Only invalidate remote queries that actually have an in-flight fetch (so repeated updates
  // to already-private threads produce zero extra traffic), and re-fetch every active
  // invalidated query whether it was a cold load or a background refresh.
  const invalidatedKeys = new Set<string>();
  for (const key of inFlightQueryKeys) {
    if (key.startsWith('all:')) {
      const host = key.slice(4);
      if (matchesRemoteHost(host)) invalidatedKeys.add(key);
    } else if (key.startsWith('target:')) {
      const sep = key.indexOf(':', 7);
      const host = sep > 7 ? key.slice(7, sep) : '';
      if (!matchesRemoteHost(host)) continue;
      const reg = activeTargetQueries.get(key);
      if (
        !reg ||
        reg.threadId === threadId ||
        reg.targetKind === 'file' ||
        key.includes(`:${threadId}:`)
      ) {
        invalidatedKeys.add(key);
      }
    }
  }

  for (const key of invalidatedKeys) {
    const wasLoading = queryMeta.get(key)?.loading === true;
    inFlightQueryKeys.delete(key);
    setQuerySeq(key, (queryFetchSeq.get(key) ?? 0) + 1);
    const allEntry = activeAllShareHosts.get(key);
    if (allEntry && allEntry.count > 0) {
      void refreshAllArtifactShares(allEntry.host).catch(reportUnscoped);
      continue;
    }
    const targetReg = activeTargetQueries.get(key);
    if (targetReg && targetReg.count > 0 && targetReg.threadId !== threadId) {
      void refreshTargetArtifactShares({
        host: targetReg.hostKey || undefined,
        threadId: targetReg.threadId,
        targetKind: targetReg.targetKind,
        targetRef: targetReg.targetRef,
        cwd: targetReg.cwd,
      }).catch(reportUnscoped);
    } else if (wasLoading) {
      const meta = queryMeta.get(key);
      setQueryMetaEntry(key, { loaded: meta?.loaded ?? false, loading: false, error: '' });
      changed = true;
    }
  }

  if (changed) bump();
}

function attachEvents() {
  if (unlisteners) return;
  const epoch = ++eventEpoch;
  const safeListen = <T>(name: string, handler: (payload: T) => void): Promise<UnlistenFn> => {
    try {
      const result = listen<T>(name, ({ payload }) => {
        if (epoch !== eventEpoch) return;
        handler(payload);
      });
      return Promise.resolve(result).catch(() => () => {});
    } catch {
      return Promise.resolve(() => {});
    }
  };
  unlisteners = [
    safeListen<SharesChangedPayload>(SHARES_CHANGED_EVENT, handleSharesChangedEvent),
    safeListen<ThreadLifecycleEvent>('river-pilot-event', handleThreadLifecycleEvent),
    safeListen<unknown>('river-pilot-sign-in', () => refreshActiveProviders(false)),
    safeListen<{ host?: string }>('river-pilot-host-models', (payload) => {
      if (payload?.host && isRemoteShareHost(payload.host)) {
        refreshActiveProvidersForHost(payload.host);
      }
    }),
    safeListen<unknown>('river-pilot-resync', () => {
      clearRemoteShareCaches();
      bump();
      refreshActiveProviders(false);
      refreshAllActiveShareQueries();
      for (const cb of byoProviderListeners) cb(undefined);
    }),
  ];
}

function isRemoteQueryKey(key: string): boolean {
  return key.startsWith('all:') || (key.startsWith('target:') && !key.startsWith('target::'));
}

function clearRemoteShareCaches() {
  trackingEpoch += 1;
  for (const [id, share] of [...sharesById]) {
    if (isRemoteShareHost(share.host)) {
      sharesById.delete(id);
      pendingLiveSyncCounts.delete(id);
    }
  }
  for (const [id, share] of [...confirmedSharesById]) {
    if (isRemoteShareHost(share.host)) confirmedSharesById.delete(id);
  }
  for (const key of [...queryShareIds.keys()]) {
    if (isRemoteQueryKey(key)) queryShareIds.delete(key);
  }
  for (const key of [...queryMeta.keys()]) {
    if (isRemoteQueryKey(key)) queryMeta.delete(key);
  }
  for (const key of [...inFlightQueryKeys]) {
    if (isRemoteQueryKey(key)) inFlightQueryKeys.delete(key);
  }
  for (const [key, seq] of [...queryFetchSeq]) {
    if (isRemoteQueryKey(key)) setQuerySeq(key, seq + 1);
  }
  for (const key of [...providersByHost.keys()]) {
    if (key) providersByHost.delete(key);
  }
  for (const [key, seq] of [...providerFetchSeq]) {
    if (key) providerFetchSeq.set(key, seq + 1);
  }
}

function detachEvents() {
  eventEpoch += 1;
  const current = unlisteners;
  unlisteners = null;
  if (!current) return;
  // Clear cached remote shares/providers and fence in-flight remote responses once
  // thread-withdrawal tracking stops, so a withdrawal while unmounted can never resurface.
  clearRemoteShareCaches();
  for (const pending of current) {
    void pending.then((stop) => {
      try {
        stop();
      } catch {
        // Ignore teardown failures in unmocked environments.
      }
    });
  }
}

function refreshActiveProvidersForHost(host: string) {
  for (const [hostKey, entry] of activeProviderHosts) {
    if (entry.count <= 0) continue;
    if (sameShareHost(hostKey || undefined, host)) {
      void refreshShareProviders(hostKey || undefined, entry.threadId).catch(reportUnscoped);
    }
  }
}

function refreshActiveProviders(localOnly: boolean, changedHost?: string, forceDefault = false) {
  let hitDefault = false;
  for (const [hostKey, entry] of activeProviderHosts) {
    if (entry.count <= 0) continue;
    if (localOnly && hostKey && hostKey !== changedHost && !isLocalShareHost(hostKey)) continue;
    if (!hostKey) hitDefault = true;
    void refreshShareProviders(hostKey || undefined, entry.threadId).catch(reportUnscoped);
  }
  if (forceDefault && !hitDefault) void refreshShareProviders(undefined, '').catch(reportUnscoped);
}

function handleSharesChangedEvent(payload: SharesChangedPayload | undefined) {
  const remoteEvent = isEventRemoteHost(payload?.host);
  if (payload?.providerId) {
    if (!remoteEvent) {
      providerEventSeq += 1;
      if (activeProviderHosts.size > 0) refreshActiveProviders(true, payload.host, true);
      for (const cb of byoProviderListeners) cb(payload.providerId);
    } else if (payload.host) {
      refreshActiveProvidersForHost(payload.host);
    }
  }
  const allKey = remoteEvent ? `all:${payload?.host}` : 'all';
  const allEntry = activeAllShareHosts.get(allKey);
  if (allEntry && allEntry.count > 0) {
    void refreshAllArtifactShares(allEntry.host).catch((error) => reportUnscoped(error));
  }
  for (const reg of activeTargetQueries.values()) {
    if (reg.count <= 0) continue;
    const hostMatches = remoteEvent
      ? Boolean(reg.hostKey && payload?.host === reg.hostKey)
      : isLocalShareHost(reg.hostKey || undefined);
    if (!hostMatches) continue;
    if (
      reg.targetKind !== 'file' &&
      payload?.threadId &&
      reg.threadId &&
      payload.threadId !== reg.threadId
    ) {
      continue;
    }
    void refreshTargetArtifactShares({
      host: reg.hostKey || undefined,
      threadId: reg.threadId,
      targetKind: reg.targetKind,
      targetRef: reg.targetRef,
      cwd: reg.cwd,
    }).catch((error) => reportUnscoped(error));
  }
}

function refreshAllActiveShareQueries() {
  for (const entry of activeAllShareHosts.values()) {
    if (entry.count > 0) {
      void refreshAllArtifactShares(entry.host).catch((error) => reportUnscoped(error));
    }
  }
  for (const reg of activeTargetQueries.values()) {
    if (reg.count <= 0) continue;
    void refreshTargetArtifactShares({
      host: reg.hostKey || undefined,
      threadId: reg.threadId,
      targetKind: reg.targetKind,
      targetRef: reg.targetRef,
      cwd: reg.cwd,
    }).catch((error) => reportUnscoped(error));
  }
}

function refreshQueriesForShare(share: ArtifactShare) {
  const allKey = allQueryKey(share.host);
  const allEntry = activeAllShareHosts.get(allKey);
  if (allEntry && allEntry.count > 0) {
    void refreshAllArtifactShares(allEntry.host).catch((error) => reportUnscoped(error));
  }
  for (const [key, reg] of activeTargetQueries) {
    if (reg.count <= 0) continue;
    const listed = queryShareIds.get(key)?.includes(share.id) ?? false;
    const sameTarget =
      sameShareHost(reg.hostKey || undefined, share.host) &&
      reg.targetKind === share.targetKind &&
      reg.targetRef === share.targetRef;
    if (listed || sameTarget) {
      void refreshTargetArtifactShares({
        host: reg.hostKey || undefined,
        threadId: reg.threadId,
        targetKind: reg.targetKind,
        targetRef: reg.targetRef,
        cwd: reg.cwd,
      }).catch((error) => reportUnscoped(error));
    }
  }
}

function upsertShare(share: ArtifactShare, targetKey?: string, scopeHost?: string) {
  setConfirmedShareEntry(share.id, share);
  setShareEntry(share.id, share);
  if (targetKey) {
    const existing = queryShareIds.get(targetKey) ?? [];
    if (!existing.includes(share.id)) {
      setQueryIds(targetKey, [share.id, ...existing]);
    }
    setQueryMetaEntry(targetKey, { loaded: true, loading: false, error: '' });
  }
  const allKey = allQueryKey(share.host);
  if (queryShareIds.has(allKey) && sameShareHost(scopeHost, share.host)) {
    const allIds = queryShareIds.get(allKey) ?? [];
    if (!allIds.includes(share.id)) {
      setQueryIds(allKey, [share.id, ...allIds]);
    }
  }
}

function applyShareList(key: string, shares: readonly ArtifactShare[]) {
  const prevIds = queryShareIds.get(key);
  const ids: string[] = [];
  const nextSet = new Set<string>();
  for (const share of shares) {
    ids.push(share.id);
    nextSet.add(share.id);
    setConfirmedShareEntry(share.id, share);
    if ((inFlightMutations.get(share.id) ?? 0) === 0) {
      setShareEntry(share.id, share);
    }
  }
  setQueryIds(key, ids);
  setQueryMetaEntry(key, { loaded: true, loading: false, error: '' });
  if (prevIds) {
    for (const oldId of prevIds) {
      if (
        !nextSet.has(oldId) &&
        (inFlightMutations.get(oldId) ?? 0) === 0 &&
        !isReferencedByOtherQuery(key, oldId)
      ) {
        sharesById.delete(oldId);
        confirmedSharesById.delete(oldId);
      }
    }
  }
}

function beginMutation(id: string): number {
  const nextSeq = (mutationSeq.get(id) ?? 0) + 1;
  setMutationSeqEntry(id, nextSeq);
  inFlightMutations.set(id, (inFlightMutations.get(id) ?? 0) + 1);
  return nextSeq;
}

function endMutation(id: string): boolean {
  const next = (inFlightMutations.get(id) ?? 1) - 1;
  if (next <= 0) {
    inFlightMutations.delete(id);
    return true;
  }
  inFlightMutations.set(id, next);
  return false;
}

function enqueueShareMutation<T>(id: string, work: () => Promise<T>): Promise<T> {
  const previous = mutationChains.get(id);
  const run = () => {
    try {
      return work();
    } catch (error) {
      return Promise.reject(error);
    }
  };
  const result = previous ? previous.then(run, run) : run();
  const tail = result.then(
    () => {},
    () => {},
  );
  mutationChains.set(id, tail);
  void tail.then(() => {
    if (mutationChains.get(id) === tail) mutationChains.delete(id);
  });
  return result;
}

type ByoResp = { provider?: ByoHttpProviderView; providers?: ByoHttpProviderView[] };
const byo = <T = ByoResp>(input: object) => runWorkflow<T>('', 'share_byo', input);
const byoMutate = async (input: object) => {
  const seq = providerEventSeq;
  const res = await byo(input);
  if (providerEventSeq === seq && activeProviderHosts.size > 0) refreshActiveProviders(true);
  return { provider: res.provider, providers: res.providers ?? [] };
};
export const listByoShareProviders = async () => (await byo({ action: 'list' })).providers ?? [];
export async function saveByoShareProvider(
  config: ByoHttpProviderConfig,
  secret?: string | null,
  createOnly?: boolean,
) {
  const res = await byoMutate({
    action: createOnly ? 'create' : 'save',
    config,
    ...(secret !== undefined && { secret }),
  });
  if (!res.provider) throw new Error('Share provider save response omitted provider');
  return { provider: res.provider, providers: res.providers };
}
export const deleteByoShareProvider = async (id: string) =>
  (await byoMutate({ action: 'delete', id })).providers;
export const testByoShareProvider = (
  input: { id: string } | { config: ByoHttpProviderConfig; secret?: string | null },
) => byo<{ ok: true; status: number }>({ action: 'test', ...input });

/** Fetches available sharing providers from the daemon for `host` / `threadId`. */
export async function listShareProviders(
  threadId = '',
  host?: string,
): Promise<ShareProviderInfo[]> {
  const response = await runWorkflow<{ providers?: ShareProviderInfo[] }>(
    threadId,
    'share_providers',
    remoteHostPayload(host),
  );
  return Array.isArray(response?.providers) ? response.providers : [];
}

/** Fetches artifact shares from the daemon matching `input`. */
export async function listArtifactShares(
  threadId = '',
  input: ListArtifactSharesInput = {},
): Promise<ArtifactShare[]> {
  const remote = isRemoteShareHost(input.host);
  const payload: Record<string, unknown> = { ...remoteHostPayload(input.host) };
  if (input.threadId) payload.threadId = input.threadId;
  if (input.targetKind) payload.targetKind = input.targetKind;
  if (input.targetRef) {
    payload.targetRef =
      remote && input.targetKind === 'file'
        ? resolveRemoteFileRef(input.targetRef, input.cwd)
        : input.targetRef;
  }
  if (input.cwd && !remote) payload.cwd = input.cwd;
  if (input.includeRevoked !== undefined) payload.includeRevoked = input.includeRevoked;
  const response = await runWorkflow<{ shares?: ArtifactShare[] }>(threadId, 'share_list', payload);
  const list = Array.isArray(response?.shares) ? response.shares : [];
  if (input.host && remote) {
    return list.map((share) => (share.host ? share : { ...share, host: input.host! }));
  }
  return list;
}

/** Refreshes and caches sharing providers for `host` in the background. */
export async function refreshShareProviders(
  host?: string,
  threadId = '',
): Promise<readonly ShareProviderInfo[]> {
  const key = remoteHostKey(host);
  const seq = (providerFetchSeq.get(key) ?? 0) + 1;
  providerFetchSeq.set(key, seq);
  const prev = providersByHost.get(key);
  if (!prev?.loaded) {
    providersByHost.set(key, {
      providers: prev?.providers ?? EMPTY_PROVIDERS,
      loaded: false,
      loading: true,
      error: '',
    });
    bump();
  }
  try {
    const providers = await listShareProviders(threadId, host);
    if (providerFetchSeq.get(key) === seq) {
      providersByHost.set(key, { providers, loaded: true, loading: false, error: '' });
      bump();
    }
    return providers;
  } catch (error) {
    if (providerFetchSeq.get(key) === seq) {
      const current = providersByHost.get(key);
      providersByHost.set(key, {
        providers: current?.providers ?? EMPTY_PROVIDERS,
        loaded: current?.loaded ?? false,
        loading: false,
        error: error instanceof Error ? error.message : String(error),
      });
      bump();
    }
    throw error;
  }
}

/** Refreshes cached shares for one artifact target. */
export async function refreshTargetArtifactShares(options: {
  host?: string;
  threadId?: string;
  targetKind: ShareTargetKind;
  targetRef: string;
  cwd?: string;
}): Promise<ArtifactShare[]> {
  const { host, threadId, targetKind, targetRef, cwd } = options;
  const key = targetQueryKey(host, threadId, targetKind, targetRef, cwd);
  const seq = (queryFetchSeq.get(key) ?? 0) + 1;
  setQuerySeq(key, seq);
  inFlightQueryKeys.add(key);
  const prev = queryMeta.get(key);
  if (!prev?.loaded) {
    setQueryMetaEntry(key, { loaded: false, loading: true, error: '' });
    bump();
  }
  try {
    const filter: ListArtifactSharesInput =
      targetKind === 'file'
        ? { ...remoteHostPayload(host), targetKind, targetRef, ...(cwd ? { cwd } : {}) }
        : { ...remoteHostPayload(host), ...(threadId ? { threadId } : {}), targetKind, targetRef };
    const shares = await listArtifactShares(threadId ?? '', filter);
    if (queryFetchSeq.get(key) === seq) {
      inFlightQueryKeys.delete(key);
      applyShareList(key, shares);
      bump();
    }
    return shares;
  } catch (error) {
    if (queryFetchSeq.get(key) === seq) {
      inFlightQueryKeys.delete(key);
      const current = queryMeta.get(key);
      setQueryMetaEntry(key, {
        loaded: current?.loaded ?? false,
        loading: false,
        error: error instanceof Error ? error.message : String(error),
      });
      bump();
    }
    throw error;
  }
}

/** Refreshes the full active shares list for one computer (local by default). */
export async function refreshAllArtifactShares(host?: string): Promise<ArtifactShare[]> {
  const key = allQueryKey(host);
  const seq = (queryFetchSeq.get(key) ?? 0) + 1;
  setQuerySeq(key, seq);
  inFlightQueryKeys.add(key);
  const prev = queryMeta.get(key);
  if (!prev?.loaded || prev.error) {
    setQueryMetaEntry(key, { loaded: prev?.loaded ?? false, loading: true, error: '' });
    bump();
  }
  try {
    const shares = await listArtifactShares('', remoteHostPayload(host));
    if (queryFetchSeq.get(key) === seq) {
      inFlightQueryKeys.delete(key);
      applyShareList(key, shares);
      bump();
    }
    return shares;
  } catch (error) {
    if (queryFetchSeq.get(key) === seq) {
      inFlightQueryKeys.delete(key);
      const current = queryMeta.get(key);
      setQueryMetaEntry(key, {
        loaded: current?.loaded ?? false,
        loading: false,
        error: error instanceof Error ? error.message : String(error),
      });
      bump();
    }
    throw error;
  }
}

/** The part of a request that names an artifact, for the computer that has it. */
function shareTargetPayload({
  host,
  targetKind,
  targetRef,
  cwd,
}: Pick<SharePreviewInput, 'host' | 'targetKind' | 'targetRef' | 'cwd'>) {
  const remote = isRemoteShareHost(host);
  return {
    ...remoteHostPayload(host),
    targetKind,
    targetRef: remote && targetKind === 'file' ? resolveRemoteFileRef(targetRef, cwd) : targetRef,
    ...(cwd && !remote ? { cwd } : {}),
  };
}

/** Reads what a link would leave out and give away, without publishing anything. */
export const previewArtifactShare = (input: SharePreviewInput): Promise<SharePreview> =>
  runWorkflow(input.threadId ?? '', 'share_preview', {
    ...shareTargetPayload(input),
    provider: input.provider,
    ...(input.title ? { title: input.title } : {}),
    ...(input.shareId ? { shareId: input.shareId } : {}),
    images: true,
  });

/**
 * Starts watching for a linked computer to withdraw one of `threadIds`. The answer
 * says whether it did, so a reply that comes late is not kept.
 */
function watchWithdrawal(host: string | undefined, ...threadIds: (string | null | undefined)[]) {
  const remote = isRemoteShareHost(host);
  const startWithdrawalEpoch = withdrawalEpoch;
  const startTrackingEpoch = trackingEpoch;
  return (repliedThreadId?: string | null) =>
    remote &&
    (trackingEpoch !== startTrackingEpoch ||
      [...threadIds, repliedThreadId].some(
        (id) => Boolean(id) && (withdrawnThreadSeq.get(id!) ?? 0) > startWithdrawalEpoch,
      ));
}

/** Creates a new artifact share and caches it immediately on resolution. */
export async function createArtifactShare(
  input: CreateArtifactShareInput & { host?: string; threadId?: string },
): Promise<ArtifactShare> {
  const { host, threadId, ...rest } = input;
  const wasWithdrawn = watchWithdrawal(host, threadId);
  const payload: Record<string, unknown> = shareTargetPayload(input);
  if (rest.provider) payload.provider = rest.provider;
  if (rest.title) payload.title = rest.title;
  if (rest.liveSync !== undefined) payload.liveSync = rest.liveSync;
  if (rest.audienceKind) payload.audienceKind = rest.audienceKind;
  if (rest.audienceEmails?.length) payload.audienceEmails = rest.audienceEmails;
  if (rest.confirmedPaths?.length) payload.confirmedPaths = rest.confirmedPaths;
  if (rest.images) payload.images = rest.images;
  const response = await runWorkflow<{ share: ArtifactShare }>(
    threadId ?? '',
    'share_create',
    payload,
  );
  const rawShare = response.share;
  const share =
    host && isRemoteShareHost(host) && !rawShare.host ? { ...rawShare, host } : rawShare;
  if (wasWithdrawn(share.threadId)) {
    throw new Error('This thread is no longer available for sharing.');
  }
  const key = targetQueryKey(host, threadId, rest.targetKind, rest.targetRef, rest.cwd);
  upsertShare(share, key, host);
  bump();
  return share;
}

/** Publishes local edits to an existing snapshot share (`share_update`), serialized per share. */
export function updateArtifactShare(
  share: ArtifactShare,
  threadId?: string,
  confirmedPaths?: string[],
  images?: ShareImageChoices,
): Promise<ArtifactShare> {
  const id = share.id;
  const wasWithdrawn = watchWithdrawal(share.host, threadId, share.threadId);
  if (!confirmedSharesById.has(id)) setConfirmedShareEntry(id, share);
  const seq = beginMutation(id);
  return enqueueShareMutation(id, async () => {
    try {
      const response = await runWorkflow<{ share: ArtifactShare }>(
        share.threadId ?? threadId ?? '',
        'share_update',
        {
          ...remoteHostPayload(share.host),
          id,
          ...(confirmedPaths?.length ? { confirmedPaths } : {}),
          ...(images ? { images } : {}),
        },
      );
      const updated =
        share.host && !response.share.host
          ? { ...response.share, host: share.host }
          : response.share;
      if (!wasWithdrawn(updated.threadId)) {
        setConfirmedShareEntry(id, updated);
        if (mutationSeq.get(id) === seq) {
          setShareEntry(id, updated);
          bump();
        }
      }
      return updated;
    } finally {
      if (endMutation(id)) {
        refreshQueriesForShare(confirmedSharesById.get(id) ?? share);
      }
    }
  });
}

/**
 * Optimistically toggles `liveSync` immediately (< 16 ms feedback across the
 * popover, artifact header pill, and Settings), serializing RPCs per share,
 * rolling back strictly to confirmed server state on failure, and refreshing
 * active queries once the final in-flight mutation settles.
 */
export function setArtifactShareLiveSync(
  share: ArtifactShare,
  liveSync: boolean,
  threadId?: string,
): Promise<ArtifactShare> {
  if (isRemoteShareHost(share.host)) {
    return Promise.reject(
      new Error(
        `Ask the agent on ${remoteHostDisplayName(share.host)} to change live sync for this link.`,
      ),
    );
  }
  const id = share.id;
  if (!confirmedSharesById.has(id)) setConfirmedShareEntry(id, share);
  const current = sharesById.get(id) ?? share;
  const seq = beginMutation(id);
  pendingLiveSyncCounts.set(id, (pendingLiveSyncCounts.get(id) ?? 0) + 1);
  setShareEntry(id, { ...current, liveSync });
  bump();

  return enqueueShareMutation(id, async () => {
    try {
      const response = await runWorkflow<{ share: ArtifactShare }>(
        share.threadId ?? threadId ?? '',
        'share_set_live_sync',
        { id, liveSync },
      );
      setConfirmedShareEntry(id, response.share);
      if (mutationSeq.get(id) === seq) {
        setShareEntry(id, response.share);
        bump();
      }
      return response.share;
    } catch (error) {
      if (mutationSeq.get(id) === seq) {
        const confirmed = confirmedSharesById.get(id) ?? share;
        setShareEntry(id, confirmed);
        bump();
      }
      throw error;
    } finally {
      const remainingLive = (pendingLiveSyncCounts.get(id) ?? 1) - 1;
      if (remainingLive <= 0) pendingLiveSyncCounts.delete(id);
      else pendingLiveSyncCounts.set(id, remainingLive);
      const settled = endMutation(id);
      bump();
      if (settled) {
        refreshQueriesForShare(confirmedSharesById.get(id) ?? share);
      }
    }
  });
}

/**
 * Optimistically marks a share as `pending_revoke` immediately (hiding any `Live` pill
 * on the same frame), serializing per share and rolling back strictly to confirmed
 * server state if the daemon rejects.
 */
export function revokeArtifactShare(
  share: ArtifactShare,
  threadId?: string,
): Promise<ArtifactShare> {
  const id = share.id;
  const remote = isRemoteShareHost(share.host);
  const wasWithdrawn = watchWithdrawal(share.host, threadId, share.threadId);
  if (!confirmedSharesById.has(id)) setConfirmedShareEntry(id, share);
  const current = sharesById.get(id) ?? share;
  const seq = beginMutation(id);
  setShareEntry(id, { ...current, state: 'pending_revoke', liveSync: false });
  bump();

  return enqueueShareMutation(id, async () => {
    try {
      const response = await runWorkflow<{ share: ArtifactShare }>(
        share.threadId ?? threadId ?? '',
        'share_revoke',
        { id, ...remoteHostPayload(share.host) },
      );
      const updated =
        remote && !response.share.host ? { ...response.share, host: share.host } : response.share;
      if (!wasWithdrawn(updated.threadId)) {
        setConfirmedShareEntry(id, updated);
        if (mutationSeq.get(id) === seq) {
          setShareEntry(id, updated);
          bump();
        }
      }
      return updated;
    } catch (error) {
      if (!wasWithdrawn() && mutationSeq.get(id) === seq) {
        const confirmed = confirmedSharesById.get(id) ?? share;
        setShareEntry(id, confirmed);
        bump();
      }
      throw error;
    } finally {
      const settled = endMutation(id);
      bump();
      if (settled) {
        refreshQueriesForShare(confirmedSharesById.get(id) ?? share);
      }
    }
  });
}

/**
 * Permanently forgets local metadata rows for shares belonging to a removed provider.
 * Refreshes all active queries once the daemon confirms removal.
 */
export async function forgetRemovedProviderShares(provider: string): Promise<void> {
  await runWorkflow<unknown>('', 'share_forget_removed_provider', { provider });
  refreshAllActiveShareQueries();
}

function matchesTarget(
  share: ArtifactShare,
  targetKind: ShareTargetKind,
  targetRef: string,
  resolvedTargetRef: string | undefined,
  threadId: string | undefined,
  host: string | undefined,
): boolean {
  if (isTerminalShareState(share.state)) return false;
  if (share.targetKind !== targetKind) return false;
  const refMatches =
    share.targetRef === targetRef ||
    (Boolean(resolvedTargetRef) && share.targetRef === resolvedTargetRef);
  if (!refMatches) return false;
  if (!sameShareHost(host, share.host)) return false;
  if (targetKind !== 'file' && threadId && share.threadId && share.threadId !== threadId) {
    return false;
  }
  return true;
}

function findActiveShareForTarget(
  key: string,
  targetKind: ShareTargetKind,
  targetRef: string,
  resolvedTargetRef: string | undefined,
  threadId: string | undefined,
  host: string | undefined,
): ArtifactShare | undefined {
  if (queryShareIds.has(key)) {
    const ids = queryShareIds.get(key) ?? [];
    for (const id of ids) {
      const candidate = sharesById.get(id);
      if (candidate && !isTerminalShareState(candidate.state)) return candidate;
    }
    return undefined;
  }
  // Never match file shares across workspaces by bare relative `targetRef` from the
  // fallback cache while the workspace-scoped `share_list` query is pending or failed.
  if (targetKind === 'file') {
    return undefined;
  }
  for (const candidate of sharesById.values()) {
    if (matchesTarget(candidate, targetKind, targetRef, resolvedTargetRef, threadId, host)) {
      return candidate;
    }
  }
  return undefined;
}

/** Subscribes to cached sharing providers for `host` and refreshes them in the background. */
export function useShareProviders(options: {
  host?: string;
  threadId?: string;
  epoch?: number;
  enabled: boolean;
}): {
  providers: readonly ShareProviderInfo[];
  loaded: boolean;
  loading: boolean;
  error: string;
} {
  const { host, threadId, epoch = 0, enabled } = options;
  const key = remoteHostKey(host);
  const version = useSyncExternalStore(subscribeStore, getVersion, getVersion);

  useEffect(() => {
    if (!enabled) return;
    const current = activeProviderHosts.get(key);
    activeProviderHosts.set(key, {
      threadId: threadId ?? current?.threadId,
      count: (current?.count ?? 0) + 1,
    });
    void refreshShareProviders(host, threadId ?? '').catch((error) => reportUnscoped(error));
    return () => {
      const entry = activeProviderHosts.get(key);
      if (!entry) return;
      if (entry.count <= 1) activeProviderHosts.delete(key);
      else activeProviderHosts.set(key, { ...entry, count: entry.count - 1 });
    };
  }, [enabled, epoch, host, key, threadId]);

  return useMemo(() => {
    void version;
    const entry = providersByHost.get(key);
    return {
      providers: entry?.providers ?? EMPTY_PROVIDERS,
      loaded: entry?.loaded ?? false,
      loading: entry?.loading ?? false,
      error: entry?.error ?? '',
    };
  }, [key, version]);
}

/** Subscribes to the active or pending-revoke share for one artifact target with background refresh. */
export function useArtifactShare(options: {
  host?: string;
  threadId?: string;
  targetKind: ShareTargetKind;
  targetRef: string;
  resolvedTargetRef?: string;
  cwd?: string;
  epoch?: number;
  enabled: boolean;
}): {
  share: ArtifactShare | undefined;
  loaded: boolean;
  loading: boolean;
  error: string;
  liveSyncPending: boolean;
  refresh(): Promise<ArtifactShare[]>;
} {
  const {
    host,
    threadId,
    targetKind,
    targetRef,
    resolvedTargetRef,
    cwd,
    epoch = 0,
    enabled,
  } = options;
  const key = targetQueryKey(host, threadId, targetKind, targetRef, cwd);
  const hostKey = remoteHostKey(host);
  const version = useSyncExternalStore(subscribeStore, getVersion, getVersion);

  const refresh = useCallback(() => {
    if (!enabled || !targetRef) return Promise.resolve([]);
    return refreshTargetArtifactShares({ host, threadId, targetKind, targetRef, cwd });
  }, [cwd, enabled, host, targetKind, targetRef, threadId]);

  useEffect(() => {
    if (!enabled || !targetRef) return;
    const existing = activeTargetQueries.get(key);
    activeTargetQueries.set(key, {
      hostKey,
      threadId,
      targetKind,
      targetRef,
      cwd,
      count: (existing?.count ?? 0) + 1,
    });
    void refreshTargetArtifactShares({ host, threadId, targetKind, targetRef, cwd }).catch(
      (error) => reportUnscoped(error),
    );
    return () => {
      const reg = activeTargetQueries.get(key);
      if (!reg) return;
      if (reg.count <= 1) activeTargetQueries.delete(key);
      else activeTargetQueries.set(key, { ...reg, count: reg.count - 1 });
    };
  }, [cwd, enabled, epoch, host, hostKey, key, targetKind, targetRef, threadId]);

  return useMemo(() => {
    void version;
    const share = findActiveShareForTarget(
      key,
      targetKind,
      targetRef,
      resolvedTargetRef,
      threadId,
      host,
    );
    const meta = queryMeta.get(key);
    return {
      share,
      loaded: meta?.loaded ?? Boolean(share),
      loading: meta?.loading ?? false,
      error: meta?.error ?? '',
      liveSyncPending: share ? (pendingLiveSyncCounts.get(share.id) ?? 0) > 0 : false,
      refresh,
    };
  }, [host, key, refresh, resolvedTargetRef, targetKind, targetRef, threadId, version]);
}

/** Subscribes to all non-revoked artifact shares on one computer (local by default). */
export function useAllArtifactShares(
  enabled: boolean,
  host?: string,
  epoch = 0,
): {
  shares: readonly ArtifactShare[];
  loaded: boolean;
  loading: boolean;
  error: string;
  refresh(): Promise<ArtifactShare[]>;
} {
  const key = allQueryKey(host);
  const scopedHost = remoteHostKey(host) || undefined;
  const version = useSyncExternalStore(subscribeStore, getVersion, getVersion);

  const refresh = useCallback(() => {
    if (!enabled) return Promise.resolve([]);
    return refreshAllArtifactShares(scopedHost);
  }, [enabled, scopedHost]);

  useEffect(() => {
    if (!enabled) return;
    const prev = activeAllShareHosts.get(key);
    activeAllShareHosts.set(key, { host: scopedHost, count: (prev?.count ?? 0) + 1 });
    void refreshAllArtifactShares(scopedHost).catch((error) => reportUnscoped(error));
    return () => {
      const entry = activeAllShareHosts.get(key);
      if (!entry) return;
      if (entry.count <= 1) activeAllShareHosts.delete(key);
      else activeAllShareHosts.set(key, { ...entry, count: entry.count - 1 });
    };
  }, [enabled, epoch, key, scopedHost]);

  return useMemo(() => {
    void version;
    const ids = queryShareIds.get(key);
    const seen = new Set<string>();
    const list: ArtifactShare[] = [];
    if (ids) {
      for (const id of ids) {
        const share = sharesById.get(id);
        if (share && !isTerminalShareState(share.state) && !seen.has(id)) {
          seen.add(id);
          list.push(share);
        }
      }
    } else {
      for (const share of sharesById.values()) {
        if (!isTerminalShareState(share.state) && sameShareHost(share.host, scopedHost)) {
          list.push(share);
        }
      }
    }
    list.sort((a, b) => (Date.parse(b.updatedAt) || 0) - (Date.parse(a.updatedAt) || 0));
    const meta = queryMeta.get(key);
    return {
      shares: list,
      loaded: meta?.loaded ?? false,
      loading: meta?.loading ?? false,
      error: meta?.error ?? '',
      refresh,
    };
  }, [key, refresh, scopedHost, version]);
}

/** Clears all cached shares, providers, and listeners; for unit tests only. */
export function resetArtifactSharesForTest() {
  detachEvents();
  listeners.clear();
  byoProviderListeners.clear();
  providersByHost.clear();
  providerFetchSeq.clear();
  sharesById.clear();
  confirmedSharesById.clear();
  queryShareIds.clear();
  queryMeta.clear();
  queryFetchSeq.clear();
  inFlightQueryKeys.clear();
  trackingEpoch = 0;
  withdrawalEpoch = 0;
  withdrawnThreadSeq.clear();
  mutationSeq.clear();
  inFlightMutations.clear();
  pendingLiveSyncCounts.clear();
  mutationChains.clear();
  activeProviderHosts.clear();
  activeTargetQueries.clear();
  activeAllShareHosts.clear();
  activeShareKey = null;
  pendingShareKey = null;
  shareUiListeners.clear();
  storeVersion = 0;
  providerEventSeq = 0;
}
