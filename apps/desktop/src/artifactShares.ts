import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { useCallback, useEffect, useMemo, useSyncExternalStore } from 'react';
import * as api from './api';
import { hostLabel, selfHostId } from './hosts';
import { reportUnscoped } from './report';
import type {
  ArtifactShare,
  ShareAudienceKind,
  ShareProviderCapabilities,
  ShareProviderInfo,
  ShareProviderStatus,
  ShareTargetKind,
} from './types';

export type {
  ArtifactShare,
  ShareAudienceKind,
  ShareProviderCapabilities,
  ShareProviderInfo,
  ShareProviderStatus,
  ShareTargetKind,
};

/** Daemon event emitted whenever shared links change on a host. */
export const SHARES_CHANGED_EVENT = 'river-pilot-shares-changed';

export interface SharesChangedPayload {
  host: string;
  threadId?: string | null;
  shareId?: string;
}

export interface ListArtifactSharesInput {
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
}

/** Whether a thread carries a private flag that disallows external artifact sharing. */
export function isPrivateThread(flags?: readonly string[]): boolean {
  return Boolean(flags?.includes('private'));
}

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

const providersByHost = new Map<string, ProviderCacheEntry>();
const providerFetchSeq = new Map<string, number>();

const sharesById = new Map<string, ArtifactShare>();
const confirmedSharesById = new Map<string, ArtifactShare>();
const queryShareIds = new Map<string, readonly string[]>();
const queryMeta = new Map<string, QueryMeta>();
const queryFetchSeq = new Map<string, number>();

const mutationSeq = new Map<string, number>();
const inFlightMutations = new Map<string, number>();
const pendingLiveSyncCounts = new Map<string, number>();
const mutationChains = new Map<string, Promise<void>>();

const activeProviderHosts = new Map<string, { threadId?: string; count: number }>();
const activeTargetQueries = new Map<string, ActiveTargetRegistration>();
let activeAllSharesCount = 0;

let unlisteners: Promise<UnlistenFn>[] | null = null;
let eventEpoch = 0;

function bump() {
  storeVersion += 1;
  for (const listener of listeners) listener();
}

function subscribeStore(listener: () => void) {
  listeners.add(listener);
  if (listeners.size === 1) attachEvents();
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0) detachEvents();
  };
}

function getVersion(): number {
  return storeVersion;
}

function hostScopeKey(host: string | undefined): string {
  return host ?? '';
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

/** Friendly display name for a remote host in sharing guidance, with `'that host'` fallback. */
export function remoteHostDisplayName(host: string | undefined): string {
  if (!host) return 'that host';
  return hostLabel(host) || host || 'that host';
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
  if (targetKind === 'file') {
    return `target:${hostScopeKey(host)}:file:${cwd ?? ''}:${targetRef}`;
  }
  return `target:${hostScopeKey(host)}:${threadId ?? ''}:${targetKind}:${targetRef}`;
}

function isQueryPinned(key: string): boolean {
  return key === 'all' || activeTargetQueries.has(key);
}

function isReferencedByAnyActiveQuery(id: string): boolean {
  if (activeAllSharesCount > 0 && queryShareIds.get('all')?.includes(id)) return true;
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
    safeListen<SharesChangedPayload>(SHARES_CHANGED_EVENT, (payload) => {
      handleSharesChangedEvent(payload);
    }),
    safeListen<unknown>('river-pilot-sign-in', () => {
      for (const [hostKey, entry] of activeProviderHosts) {
        if (entry.count > 0) {
          void refreshShareProviders(hostKey || undefined, entry.threadId).catch((error) =>
            reportUnscoped(error),
          );
        }
      }
    }),
    safeListen<unknown>('river-pilot-resync', () => {
      for (const [hostKey, entry] of activeProviderHosts) {
        if (entry.count > 0) {
          void refreshShareProviders(hostKey || undefined, entry.threadId).catch((error) =>
            reportUnscoped(error),
          );
        }
      }
      refreshAllActiveShareQueries();
    }),
  ];
}

function detachEvents() {
  eventEpoch += 1;
  const current = unlisteners;
  unlisteners = null;
  if (!current) return;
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

function handleSharesChangedEvent(payload: SharesChangedPayload | undefined) {
  if (activeAllSharesCount > 0 && isLocalShareHost(payload?.host)) {
    void refreshAllArtifactShares().catch((error) => reportUnscoped(error));
  }
  for (const reg of activeTargetQueries.values()) {
    if (reg.count <= 0) continue;
    if (
      payload?.host &&
      reg.hostKey &&
      payload.host !== reg.hostKey &&
      (!payload.threadId || !reg.threadId || payload.threadId !== reg.threadId)
    ) {
      continue;
    }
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
  if (activeAllSharesCount > 0) {
    void refreshAllArtifactShares().catch((error) => reportUnscoped(error));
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
  if (activeAllSharesCount > 0 && isLocalShareHost(share.host)) {
    void refreshAllArtifactShares().catch((error) => reportUnscoped(error));
  }
  for (const [key, reg] of activeTargetQueries) {
    if (reg.count <= 0) continue;
    const listed = queryShareIds.get(key)?.includes(share.id) ?? false;
    const sameTarget = reg.targetKind === share.targetKind && reg.targetRef === share.targetRef;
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
    setQueryMetaEntry(targetKey, { loaded: true, loading: false });
  }
  if (queryShareIds.has('all') && isLocalShareHost(scopeHost) && isLocalShareHost(share.host)) {
    const allIds = queryShareIds.get('all') ?? [];
    if (!allIds.includes(share.id)) {
      setQueryIds('all', [share.id, ...allIds]);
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
  setQueryMetaEntry(key, { loaded: true, loading: false });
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

/** Fetches available sharing providers from the daemon for `threadId` (or the local host). */
export async function listShareProviders(threadId = ''): Promise<ShareProviderInfo[]> {
  const response = await runWorkflow<{ providers?: ShareProviderInfo[] }>(
    threadId,
    'share_providers',
    {},
  );
  return Array.isArray(response?.providers) ? response.providers : [];
}

/** Fetches artifact shares from the daemon matching `input`. */
export async function listArtifactShares(
  threadId = '',
  input: ListArtifactSharesInput = {},
): Promise<ArtifactShare[]> {
  const payload: Record<string, unknown> = {};
  if (input.threadId) payload.threadId = input.threadId;
  if (input.targetKind) payload.targetKind = input.targetKind;
  if (input.targetRef) payload.targetRef = input.targetRef;
  if (input.cwd) payload.cwd = input.cwd;
  if (input.includeRevoked !== undefined) payload.includeRevoked = input.includeRevoked;
  const response = await runWorkflow<{ shares?: ArtifactShare[] }>(threadId, 'share_list', payload);
  return Array.isArray(response?.shares) ? response.shares : [];
}

/** Refreshes and caches sharing providers for `host` in the background. */
export async function refreshShareProviders(
  host?: string,
  threadId = '',
): Promise<readonly ShareProviderInfo[]> {
  const key = hostScopeKey(host);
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
    const providers = await listShareProviders(threadId);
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
  const prev = queryMeta.get(key);
  if (!prev?.loaded) {
    setQueryMetaEntry(key, { loaded: false, loading: true });
    bump();
  }
  try {
    const filter: ListArtifactSharesInput =
      targetKind === 'file'
        ? { targetKind, targetRef, ...(cwd ? { cwd } : {}) }
        : { ...(threadId ? { threadId } : {}), targetKind, targetRef };
    const shares = await listArtifactShares(threadId ?? '', filter);
    if (queryFetchSeq.get(key) === seq) {
      applyShareList(key, shares);
      bump();
    }
    return shares;
  } catch (error) {
    if (queryFetchSeq.get(key) === seq) {
      const current = queryMeta.get(key);
      setQueryMetaEntry(key, { loaded: current?.loaded ?? false, loading: false });
      bump();
    }
    throw error;
  }
}

/** Refreshes the full active shares list across the local daemon (for Settings → Active Shares). */
export async function refreshAllArtifactShares(): Promise<ArtifactShare[]> {
  const key = 'all';
  const seq = (queryFetchSeq.get(key) ?? 0) + 1;
  setQuerySeq(key, seq);
  const prev = queryMeta.get(key);
  if (!prev?.loaded) {
    setQueryMetaEntry(key, { loaded: false, loading: true });
    bump();
  }
  try {
    const shares = await listArtifactShares('', {});
    if (queryFetchSeq.get(key) === seq) {
      applyShareList(key, shares);
      bump();
    }
    return shares;
  } catch (error) {
    if (queryFetchSeq.get(key) === seq) {
      const current = queryMeta.get(key);
      setQueryMetaEntry(key, { loaded: current?.loaded ?? false, loading: false });
      bump();
    }
    throw error;
  }
}

/** Creates a new artifact share and caches it immediately on resolution. */
export async function createArtifactShare(
  input: CreateArtifactShareInput & { host?: string; threadId?: string },
): Promise<ArtifactShare> {
  const { host, threadId, ...rest } = input;
  const payload: Record<string, unknown> = {
    targetKind: rest.targetKind,
    targetRef: rest.targetRef,
  };
  if (rest.provider) payload.provider = rest.provider;
  if (rest.cwd) payload.cwd = rest.cwd;
  if (rest.title) payload.title = rest.title;
  if (rest.liveSync !== undefined) payload.liveSync = rest.liveSync;
  if (rest.audienceKind) payload.audienceKind = rest.audienceKind;
  if (rest.audienceEmails?.length) payload.audienceEmails = rest.audienceEmails;
  const response = await runWorkflow<{ share: ArtifactShare }>(
    threadId ?? '',
    'share_create',
    payload,
  );
  const share = response.share;
  const key = targetQueryKey(host, threadId, rest.targetKind, rest.targetRef, rest.cwd);
  upsertShare(share, key, host);
  bump();
  return share;
}

/** Publishes local edits to an existing snapshot share (`share_update`), serialized per share. */
export function updateArtifactShare(
  share: ArtifactShare,
  threadId?: string,
): Promise<ArtifactShare> {
  const id = share.id;
  if (!confirmedSharesById.has(id)) setConfirmedShareEntry(id, share);
  const seq = beginMutation(id);
  return enqueueShareMutation(id, async () => {
    try {
      const response = await runWorkflow<{ share: ArtifactShare }>(
        share.threadId ?? threadId ?? '',
        'share_update',
        { id },
      );
      setConfirmedShareEntry(id, response.share);
      if (mutationSeq.get(id) === seq) {
        setShareEntry(id, response.share);
        bump();
      }
      return response.share;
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
        { id },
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
  if (host && share.host && share.host !== host) return false;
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
  enabled: boolean;
}): {
  providers: readonly ShareProviderInfo[];
  loaded: boolean;
  loading: boolean;
  error: string;
} {
  const { host, threadId, enabled } = options;
  const key = hostScopeKey(host);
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
  }, [enabled, host, key, threadId]);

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
  enabled: boolean;
}): {
  share: ArtifactShare | undefined;
  loaded: boolean;
  loading: boolean;
  liveSyncPending: boolean;
  refresh(): Promise<ArtifactShare[]>;
} {
  const { host, threadId, targetKind, targetRef, resolvedTargetRef, cwd, enabled } = options;
  const key = targetQueryKey(host, threadId, targetKind, targetRef, cwd);
  const hostKey = hostScopeKey(host);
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
  }, [cwd, enabled, host, hostKey, key, targetKind, targetRef, threadId]);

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
      liveSyncPending: share ? (pendingLiveSyncCounts.get(share.id) ?? 0) > 0 : false,
      refresh,
    };
  }, [host, key, refresh, resolvedTargetRef, targetKind, targetRef, threadId, version]);
}

/** Subscribes to all non-revoked artifact shares across the local daemon for Settings → Active Shares. */
export function useAllArtifactShares(enabled: boolean): {
  shares: readonly ArtifactShare[];
  loaded: boolean;
  loading: boolean;
} {
  const version = useSyncExternalStore(subscribeStore, getVersion, getVersion);

  useEffect(() => {
    if (!enabled) return;
    activeAllSharesCount += 1;
    void refreshAllArtifactShares().catch((error) => reportUnscoped(error));
    return () => {
      activeAllSharesCount = Math.max(0, activeAllSharesCount - 1);
    };
  }, [enabled]);

  return useMemo(() => {
    void version;
    const ids = queryShareIds.get('all');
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
        if (!isTerminalShareState(share.state) && isLocalShareHost(share.host)) list.push(share);
      }
    }
    list.sort((a, b) => (Date.parse(b.updatedAt) || 0) - (Date.parse(a.updatedAt) || 0));
    const meta = queryMeta.get('all');
    return {
      shares: list,
      loaded: meta?.loaded ?? false,
      loading: meta?.loading ?? false,
    };
  }, [version]);
}

/** Clears all cached shares, providers, and listeners; for unit tests only. */
export function resetArtifactSharesForTest() {
  detachEvents();
  listeners.clear();
  providersByHost.clear();
  providerFetchSeq.clear();
  sharesById.clear();
  confirmedSharesById.clear();
  queryShareIds.clear();
  queryMeta.clear();
  queryFetchSeq.clear();
  mutationSeq.clear();
  inFlightMutations.clear();
  pendingLiveSyncCounts.clear();
  mutationChains.clear();
  activeProviderHosts.clear();
  activeTargetQueries.clear();
  activeAllSharesCount = 0;
  storeVersion = 0;
}
