import { useCallback, useContext, useEffect, useMemo, useSyncExternalStore } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { backend } from './api';
import { DaemonCapabilities } from './hooks';
import { beginEffortListing } from './models';
import { report } from './report';
import type { Config, ModelList, ProviderConfig } from './types';

/**
 * A daemon capability: its `models` and `model_availability` take `host`, a
 * linked host's id, and ask that host (`link::HOST_MODELS` in
 * crates/core/src/link/wire.rs).
 */
export const HOST_MODELS = 'host_models';

/** What the picker says when this window's daemon cannot ask a linked host. */
export const OLDER_HUB =
  'This computer runs a River Pilot daemon from before it could list another host’s models; update it';

/**
 * Whether this window's daemon asks `host` about its models: always for
 * its own (`host` undefined); for a linked host only once its hello says it
 * can (`HOST_MODELS`), `undefined` before any hello.
 */
export function useAsksHost(host: string | undefined): boolean | undefined {
  const hub = useContext(DaemonCapabilities);
  if (!host) return true;
  if (!hub.length) return undefined;
  return hub.includes(HOST_MODELS);
}

type CatalogState = {
  list?: ModelList;
  refreshing: boolean;
  error: string;
  /**
   * The providers of a sign-in that has just completed, by id: their models
   * are being listed (`signedIn`), so one the list shows waiting is loading.
   */
  loading?: readonly string[];
};
const catalogs = new Map<string, ReturnType<typeof createCatalog>>();
// Check with the owner on the next open after a minute. It rechecks providers
// at this cadence too. Keep immediate reopens local, even over a slow link.
const MAX_AGE = 60_000;

/** A local listing depends on both providers and configured model tiers.
 * A linked host reports changes to its own settings over the link. */
function catalogKey(config: Config, host: string | undefined) {
  return host
    ? hostKey(host)
    : JSON.stringify({ providers: config.providers ?? [], models: config.models });
}

function catalogFor(key: string, host: string | undefined, providers: Config['providers']) {
  let entry = catalogs.get(key);
  if (!entry) {
    entry = createCatalog(host ? [] : (providers ?? []), host);
    catalogs.set(key, entry);
  }
  return entry;
}

/**
 * The model list of this window's own daemon, by its providers, or of the
 * linked host `host` names, whose providers are its own and not `config`'s.
 */
function useCatalog(config: Config, host: string | undefined) {
  const key = useMemo(() => catalogKey(config, host), [config, host]);
  const catalog = catalogFor(key, host, config.providers);
  useEffect(watchSignIns, []);
  return catalog;
}

/**
 * Loads the model list for `config` and `host` when it is missing, stale, or
 * invalidated (sharing any in-flight request with `useModelCatalog`), so
 * keyboard shortcuts outside React have each listed model's effort metadata.
 * Returns `undefined` synchronously while the catalog is fresh.
 */
export function ensureModelCatalog(config: Config, host?: string): Promise<void> | undefined {
  const entry = catalogFor(catalogKey(config, host), host, config.providers);
  if (entry.fresh()) return undefined;
  return entry.refresh();
}

const noRefetch = () => Promise.resolve();

/**
 * The models a thread may take: those of the host `host` names, the
 * thread's own when another host runs it, else this window's daemon's.
 */
export function useModelCatalog(config: Config, host?: string) {
  const catalog = useCatalog(config, host);
  const asks = useAsksHost(host);
  const state = useSyncExternalStore(catalog.subscribe, catalog.snapshot, catalog.snapshot);
  useEffect(() => {
    if (asks) void catalog.refresh();
  }, [catalog, asks]);
  if (asks === false) return { refreshing: false, error: OLDER_HUB, refetch: noRefetch };
  if (asks === undefined) return { refreshing: false, error: '', refetch: noRefetch };
  return { ...state, refetch: catalog.refetch };
}

/**
 * Whether `list` offers no model to choose while no listing failed: a
 * listing that failed says nothing either way. A provider waiting for its
 * sign-in may still be one; see `listsNoModels`.
 */
export function offersNoModels(list: ModelList | undefined): boolean {
  return !!list && list.models.length === 0 && list.errors.length === 0;
}

/**
 * Whether `list` says no provider can run any model: every provider listed,
 * none failed or waits for its sign-in, and none listed a model. Only then is
 * the thread's own model one nothing can run.
 */
export function listsNoModels(list: ModelList | undefined): boolean {
  return offersNoModels(list) && !list?.unavailable?.length;
}

/**
 * This computer's model list, loaded as `useModelCatalog` loads it (a list
 * younger than a minute is kept), and only the list: for the composer's
 * chip, which asks for a provider while none lists a model. Nothing is
 * loaded while `load` is false.
 */
export function useOwnModels(config: Config, load = true): ModelList | undefined {
  const catalog = useCatalog(config, undefined);
  useEffect(() => {
    if (load) void catalog.refresh();
  }, [catalog, load]);
  const list = useCallback(() => catalog.snapshot().list, [catalog]);
  return useSyncExternalStore(catalog.subscribe, list, list);
}

/**
 * The model list `useModelCatalog` last loaded for `config` and `host`,
 * never asking the host for one: none until the picker or Settings has
 * loaded it.
 */
export function useLoadedModels(config: Config, host?: string): ModelList | undefined {
  const catalog = useCatalog(config, host);
  const asks = useAsksHost(host);
  // The list alone, so a load starting or failing elsewhere renders nothing here.
  const list = useCallback(() => catalog.snapshot().list, [catalog]);
  const loaded = useSyncExternalStore(catalog.subscribe, list, list);
  return asks ? loaded : undefined;
}

/**
 * The model list last loaded for `config` and `host`, as `useLoadedModels`
 * reads it, for code outside React; never asks the host for one.
 */
export function loadedModels(config: Config, host?: string): ModelList | undefined {
  return catalogs.get(catalogKey(config, host))?.snapshot().list;
}

/** Each linked host's catalog's key: its id, apart from any provider list. */
const hostKey = (host: string) => `host:${host}`;

/**
 * How many changes to what each host serves the window has heard of while
 * it showed models: this computer's sign-ins under `''`, and each linked
 * host's own sign-ins and settings, as that host reports them over its link
 * (`river-pilot-host-models`), under its id.
 */
const changes = new Map<string, number>();
const changeListeners = new Set<() => void>();

/**
 * How many times the window has heard that what `host` serves may have
 * changed: this computer's sign-ins, or the linked host's own. What such a
 * change may change, as whether a model is served there, reads again on each.
 */
export function useModelChanges(host?: string): number {
  const read = useCallback(() => changes.get(host ?? '') ?? 0, [host]);
  return useSyncExternalStore(subscribeChanges, read, read);
}

function subscribeChanges(listener: () => void) {
  changeListeners.add(listener);
  return () => {
    changeListeners.delete(listener);
  };
}

function changed(host: string) {
  changes.set(host, (changes.get(host) ?? 0) + 1);
  for (const listener of changeListeners) listener();
}

let watching: { users: number; stops: Promise<() => void>[] } | undefined;

/**
 * Lists models again as soon as a sign-in's account changes, while anything
 * shows a model list: a provider that waited for it has models at once,
 * not at the next look past the catalog's age. Returns the unsubscribe.
 */
function watchSignIns() {
  if (!watching) {
    const stops = [
      listen<{ account?: string } | null>('river-pilot-sign-in', ({ payload }) => {
        if (payload?.account) void signInChanged(payload.account);
      }),
      listen('river-pilot-chatgpt', () => void signInChanged('chatgpt')),
      // A linked host's own sign-ins or settings changed, as it reported
      // them over its link (`HOST_MODELS_CHANGED` in crates/core/src/peers.rs).
      listen<{ host?: string } | null>('river-pilot-host-models', ({ payload }) => {
        if (payload?.host) void hostModelsChanged(payload.host);
      }),
    ];
    for (const stop of stops) stop.catch((error: unknown) => report(error));
    watching = { users: 0, stops };
  }
  const current = watching;
  current.users++;
  return () => {
    if (--current.users > 0) return;
    if (watching === current) watching = undefined;
    for (const stop of current.stops) void stop.then((unlisten) => unlisten()).catch(() => {});
  };
}

/**
 * `account`'s sign-in on this computer changed: every model list of this
 * computer's daemon asks it again, and marks the providers that waited for
 * it as loading when it is now signed in. A linked host's lists are its own.
 */
async function signInChanged(account: string) {
  const status = await (
    account === 'chatgpt'
      ? invoke<{ ready?: boolean }>('chatgpt_status')
      : invoke<{ ready?: boolean }>('sign_in_status', { account })
  ).catch((error: unknown) => {
    // Listed again all the same; only the loading note waits on it.
    void report(error);
    return undefined;
  });
  changed('');
  await Promise.all(
    [...catalogs]
      .filter(([key]) => !key.startsWith(hostKey('')))
      .map(([, catalog]) => catalog.signedIn(account, !!status?.ready)),
  );
}

/**
 * The linked host `host` says its own sign-ins or settings changed: its
 * model list asks it again, and whatever that may change reads again.
 */
async function hostModelsChanged(host: string) {
  changed(host);
  await catalogs.get(hostKey(host))?.signedIn('', false);
}

/**
 * `list`, with the models `previous` had from each provider `list` failed to
 * reach. A model without an `endpoint` (a daemon from before it was listed)
 * is kept only when every provider failed.
 */
function keepFailed(previous: ModelList | undefined, list: ModelList): ModelList {
  if (!previous || list.errors.length === 0) return list;
  const failed = new Set(list.errors.map((error) => error.endpoint));
  const listed = new Set(list.models.map((model) => model.id));
  const kept = previous.models.filter(
    (model) =>
      !listed.has(model.id) &&
      (model.endpoint ? failed.has(model.endpoint) : list.models.length === 0),
  );
  if (kept.length === 0) return list;
  return {
    ...list,
    models: [...list.models, ...kept].sort((a, b) => a.id.localeCompare(b.id)),
  };
}

/** The sign-in account `provider`'s credential names, if any. */
function accountOf(provider: ProviderConfig): string | undefined {
  return provider.credential?.startsWith('session:')
    ? provider.credential.slice('session:'.length)
    : undefined;
}

/**
 * One host's model list: this window's daemon's, from `providers`, or the
 * linked host `host` names, which says its own providers.
 */
function createCatalog(providers: readonly ProviderConfig[], host?: string) {
  let state: CatalogState = { refreshing: false, error: '' };
  let loadedAt = -Infinity;
  /**
   * How many sign-in changes this catalog has seen; a listing asked before
   * the latest may have read an account as it was, and serves no one now.
   */
  let changes = 0;
  /** The change the last listing that answered was asked after. */
  let loadedAfter = 0;
  /** Whether anyone asked for this list: a list only read is never asked for. */
  let requested = false;
  let loading: { fresh: boolean; started: boolean; asked: number; done: Promise<void> } | undefined;
  let loads = 0;
  /** How many sign-in listings under way each provider waits for. */
  const awaited = new Map<string, number>();
  const listeners = new Set<() => void>();
  const publish = (next: CatalogState) => {
    state = next;
    for (const listener of listeners) listener();
  };
  /**
   * Lists models; `fresh` past the host's cache. The load under way serves
   * the call unless the call asks past the cache and it does not, or it
   * asked before the latest sign-in change.
   */
  const load = (fresh: boolean): Promise<void> => {
    requested = true;
    if (loading && (loading.fresh || !fresh) && (!loading.started || loading.asked === changes))
      return loading.done;
    const after = loading?.done;
    const ticket = ++loads;
    const remember = beginEffortListing(host);
    const entry = { fresh, started: false, asked: changes, done: Promise.resolve() };
    entry.done = (async () => {
      await after;
      entry.started = true;
      entry.asked = changes;
      publish({ ...state, refreshing: true, error: '' });
      try {
        const list = await backend<ModelList>('models', {
          ...(fresh ? { refresh: true } : {}),
          ...(host ? { host } : {}),
        });
        remember(list.models);
        loadedAt = Date.now();
        loadedAfter = entry.asked;
        publish({ ...state, list: keepFailed(state.list, list), refreshing: false, error: '' });
      } catch (error) {
        publish({ ...state, refreshing: false, error: `Could not load models: ${String(error)}` });
      } finally {
        if (ticket === loads) loading = undefined;
      }
    })();
    loading = entry;
    return entry.done;
  };
  /** Counts `ids` as waiting for one more listing (`by` 1) or one fewer (-1). */
  const markLoading = (ids: readonly string[], by: 1 | -1) => {
    for (const id of ids) {
      const count = (awaited.get(id) ?? 0) + by;
      if (count > 0) awaited.set(id, count);
      else awaited.delete(id);
    }
    publish({ ...state, loading: [...awaited.keys()] });
  };
  const isFresh = () => {
    // A provider that failed, or waits for a sign-in, is asked again sooner.
    const waiting = !!state.list?.errors.length || !!state.list?.unavailable?.length;
    const maxAge = waiting ? 30_000 : MAX_AGE;
    return loadedAfter === changes && Date.now() - loadedAt < maxAge;
  };
  return {
    snapshot: () => state,
    subscribe: (listener: () => void) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    fresh: isFresh,
    refresh: () => (isFresh() ? Promise.resolve() : load(false)),
    /** Asks every provider again, past the daemon's cache; one at a time. */
    refetch: () => load(true),
    /**
     * `account`'s sign-in changed: lists again now while anything shows
     * this list and it was asked for, else at the next look. While it
     * does, the account's providers read as loading when it is `ready`.
     */
    signedIn: async (account: string, ready: boolean) => {
      changes++;
      if (listeners.size === 0 || !requested) return;
      // A list read before the sign-in completed may still show them waiting.
      const waiting = ready
        ? providers.filter((provider) => accountOf(provider) === account).map(({ id }) => id)
        : [];
      if (waiting.length > 0) markLoading(waiting, 1);
      try {
        await load(false);
      } finally {
        if (waiting.length > 0) markLoading(waiting, -1);
      }
    },
  };
}
