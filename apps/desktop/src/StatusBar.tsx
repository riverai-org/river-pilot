import { Fragment, type ReactNode, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { listen } from '@tauri-apps/api/event';
import { backend as callBackend, workflow } from './api';
import { readyChatgpt, type ChatgptAccount } from './ChatgptControls';
import { ContextMenu } from './ContextMenu';
import { useDismiss } from './hooks';
import { isLinkError } from './linkError';
import { dismissNotice, useNotice } from './report';
import type { AttachState } from './HostChip';
import { HostChip, manageHosts } from './HostChip';
import { HostsBlock } from './HostsBlock';
import { fileHost, hostEpoch, hostOf, hostReady, useHosts } from './hosts';
import { linkReturns } from './linkEpoch';
import { useAsksHost, useLoadedModels, useModelChanges } from './model-catalog';
import { useOfferTime } from './modelOffer';
import { openWebUrl, safeWebUrl } from './openLink';
import { groupLead } from './providerGroups';
import { usePresets } from './ProviderSettings';
import { routePrivacyFor, type RoutePrivacyInfo } from './ProviderWallet';
import { useWalletSnapshot } from './providerWallets';
import { useSharingOffers } from './sharingOffers';
import { readJsonArray } from './storageJson';
import { StatusLimitsWidget } from './UsageLimits';
import { useStatusUnreachable } from './StatusBoard';
import { StatusUpdate } from './StatusUpdate';
import { CopyValue } from './ThreadHeader';
import { isRunning } from './threadStatus';
import { markPreset } from './ProviderIcon';
import type { Config, ProviderConfig, StatusBarConfig, Thread, ThreadDetails } from './types';
import type { Updates } from './UpdateControls';
import { activeUpdateChannel, type UpdateChannel, type UpdateStatus } from './updateInstall';

export type StatusBarWidgetId =
  | 'branch'
  | 'workspace'
  | 'head'
  | 'running_threads'
  | 'active_tools'
  | 'backend'
  | 'usage_limits'
  | 'host'
  | 'update'
  | 'build';

export const DEFAULT_STATUS_BAR_LEFT: readonly StatusBarWidgetId[] = [
  'branch',
  'workspace',
  'head',
];

export const DEFAULT_STATUS_BAR_RIGHT: readonly StatusBarWidgetId[] = [
  'running_threads',
  'active_tools',
  'backend',
  'usage_limits',
  'host',
  'update',
  'build',
];

const STATUS_BAR_WIDGET_IDS = new Set<string>([
  ...DEFAULT_STATUS_BAR_LEFT,
  ...DEFAULT_STATUS_BAR_RIGHT,
]);

function isStatusBarWidgetId(id: string): id is StatusBarWidgetId {
  return STATUS_BAR_WIDGET_IDS.has(id);
}

/** Resolves the left and right status bar widgets, applying `hide` and skipping unknown IDs. */
export function resolveStatusBarWidgets(config?: StatusBarConfig): {
  left: StatusBarWidgetId[];
  right: StatusBarWidgetId[];
} {
  const hidden = new Set(config?.hide ?? []);
  const clean = (ids: readonly string[], exclude?: ReadonlySet<StatusBarWidgetId>) => {
    const seen = new Set<StatusBarWidgetId>();
    const result: StatusBarWidgetId[] = [];
    for (const id of ids) {
      if (!isStatusBarWidgetId(id) || hidden.has(id) || exclude?.has(id) || seen.has(id)) continue;
      seen.add(id);
      result.push(id);
    }
    return result;
  };
  const explicitLeft = config?.left !== undefined;
  const explicitRight = config?.right !== undefined;
  if (explicitLeft && !explicitRight) {
    const left = clean(config.left!);
    return { left, right: clean(DEFAULT_STATUS_BAR_RIGHT, new Set(left)) };
  }
  if (!explicitLeft && explicitRight) {
    const right = clean(config.right!);
    return { left: clean(DEFAULT_STATUS_BAR_LEFT, new Set(right)), right };
  }
  return {
    left: clean(config?.left ?? DEFAULT_STATUS_BAR_LEFT),
    right: clean(config?.right ?? DEFAULT_STATUS_BAR_RIGHT),
  };
}

/** Counts live running threads and active tool calls across all hosts. */
export function liveActivityCounts(threads: readonly Thread[]): {
  runningThreads: number;
  activeTools: number;
} {
  let runningThreads = 0;
  let activeTools = 0;
  for (const thread of threads) {
    if (thread.deleted || thread.movedTo || thread.placement === 'retired') continue;
    if (isRunning(thread.status)) runningThreads += 1;
    activeTools += thread.runningTools?.length ?? 0;
  }
  return { runningThreads, activeTools };
}

/** Where the thread's model requests go (`Route::description` in crates/core/src/providers.rs). */
export interface ModelRoute {
  provider: string;
  providerName: string;
  /** The name its provider's group reads as on the host that resolved it. */
  groupName?: string | null;
  model: string;
  baseUrl: string;
  api: string;
  auth: string;
  /** The signed-in account a session credential names. */
  account?: string | null;
}

/** Resolved routes, kept across launches so a model's first visit never says "Resolving route…". */
const ROUTES_KEY = 'river-pilot-model-routes';
const routes = new Map<string, ModelRoute>(
  typeof localStorage === 'undefined'
    ? []
    : readJsonArray(localStorage, ROUTES_KEY).filter(
        (entry): entry is [string, ModelRoute] =>
          Array.isArray(entry) &&
          entry.length === 2 &&
          typeof entry[0] === 'string' &&
          entry[1] !== null &&
          typeof entry[1] === 'object',
      ),
);
function rememberRoute(key: string, route: ModelRoute) {
  routes.set(key, route);
  try {
    localStorage.setItem(ROUTES_KEY, JSON.stringify([...routes].slice(-32)));
  } catch {
    /* storage full or unavailable; the in-memory map still serves this launch */
  }
}
function forgetRoute(key: string) {
  if (!routes.delete(key)) return;
  try {
    localStorage.setItem(ROUTES_KEY, JSON.stringify([...routes].slice(-32)));
  } catch {
    /* storage full or unavailable; the in-memory map is already updated */
  }
}

/** The configured provider a `<provider>/<model>` reference names, if any. */
export function providerOf(config: Config, model: string): ProviderConfig | undefined {
  const slash = model.indexOf('/');
  if (slash <= 0 || slash === model.length - 1) return undefined;
  const id = model.slice(0, slash);
  return config.providers.find((provider) => provider.id === id);
}

const API_NAMES: Record<string, string> = {
  responses: 'Responses',
  messages: 'Messages',
  interactions: 'Interactions',
  chat: 'Chat Completions',
};

/**
 * What the status bar says about a model's backend: the route the host
 * resolved, else the provider a reference names, which needs no host.
 */
export function backendFor(config: Config, model: string, route?: ModelRoute) {
  const provider = route ? undefined : providerOf(config, model);
  const baseUrl = route?.baseUrl ?? provider?.baseUrl ?? '';
  let host = baseUrl;
  try {
    host = new URL(baseUrl).host;
  } catch {
    /* not a URL; show it as typed */
  }
  const credential = route?.auth ?? provider?.credential ?? '';
  // One sign-in's providers read as one: the group's name, its lead's. A
  // provider left unnamed reads as its host.
  const lead = groupLead(config.providers, route?.provider ?? provider?.id ?? '');
  const name = lead ? lead.name : (route?.groupName ?? route?.providerName ?? '');
  return {
    known: !!route || !!provider,
    api: route?.api ?? (provider ? (API_NAMES[provider.api] ?? provider.api) : ''),
    name,
    host,
    baseUrl,
    auth: credential.startsWith('token') ? 'token' : credential,
    // The bar names the provider alone; where it sends requests is in the
    // tooltip and the widget's popover.
    label: name || host,
  };
}

export type Backend = ReturnType<typeof backendFor>;

/** The model backend's dot, by its `status-dot` class: the route's state in words, as colour is not enough. */
const ROUTE_STATES = {
  failed: 'Route unavailable',
  connecting: 'Resolving route…',
  connected: 'Route resolved',
  idle: 'Not set up',
} as const;

type RouteState = keyof typeof ROUTE_STATES;

/**
 * The status bar's `backend` widget: the provider's name alone, with where
 * its requests go in the tooltip and in a popover a click opens. That popover
 * says which host routes the model before offering this computer's providers,
 * as a linked host's providers are its own. With no provider set up, a click
 * opens the providers at once.
 */
function ModelBackendWidget({
  backend,
  routeState,
  error,
  model,
  linkedHost,
  privacy,
  openEndpoints,
}: {
  backend: Backend;
  routeState: RouteState;
  error?: string;
  /** The model the route resolved to, else the thread's. */
  model: string;
  /** The name of the linked host that routes the model, for a thread there. */
  linkedHost?: string;
  /** Subtle privacy/route classification for trace-shared vs wallet-backed providers (null for staff & BYOK). */
  privacy?: RoutePrivacyInfo | null;
  openEndpoints(): void;
}) {
  const [anchor, setAnchor] = useState<DOMRect | null>(null);
  const button = useRef<HTMLButtonElement>(null);
  const popover = useRef<HTMLDivElement>(null);
  const inside = useMemo(() => [button, popover], []);
  const refocus = useRef(false);
  const idle = routeState === 'idle';
  // A route that goes away (no provider set up) takes its popover with it,
  // so the next click opens the providers.
  const [wasIdle, setWasIdle] = useState(idle);
  if (wasIdle !== idle) {
    setWasIdle(idle);
    if (idle && anchor) setAnchor(null);
  }
  const open = !!anchor && !idle;
  const close = useCallback(() => {
    refocus.current = !!popover.current?.contains(document.activeElement);
    setAnchor(null);
  }, []);
  useDismiss(open, inside, close);
  useEffect(() => {
    if (!open) return;
    // Focus starts in the popover; `close` says where it went if it left.
    refocus.current = true;
    const chip = button.current;
    return () => {
      const active = document.activeElement;
      if (refocus.current && (!active || active === document.body)) chip?.focus();
    };
  }, [open]);

  // A failed or pending route says so; a resolved one names its provider.
  const label =
    routeState === 'failed' || routeState === 'connecting'
      ? ROUTE_STATES[routeState]
      : backend.label;
  const where = [backend.name, `${backend.api} API → ${backend.host}`, backend.auth]
    .filter(Boolean)
    .join(' · ');
  const title =
    error ||
    (routeState === 'connecting'
      ? 'Resolving the model route'
      : backend.known
        ? `${where}. Click for details.`
        : 'Click to set up providers.');
  const details: [string, string, boolean?][] = [
    ['Endpoint', backend.baseUrl || backend.host, true],
    ['API', backend.api],
    ['Model', model],
    ['Auth', backend.auth],
    ['Privacy', privacy?.label ?? ''],
    ['Host', linkedHost ?? ''],
  ];
  return (
    <>
      <button
        ref={button}
        className="backend"
        title={title}
        aria-label="Model backend"
        aria-haspopup={idle ? undefined : 'menu'}
        aria-expanded={idle ? undefined : open}
        onClick={(event) => {
          if (open) close();
          else if (idle) openEndpoints();
          else setAnchor(event.currentTarget.getBoundingClientRect());
        }}
      >
        <span
          className={`status-dot ${routeState}`}
          role="img"
          aria-label={ROUTE_STATES[routeState]}
          title={ROUTE_STATES[routeState]}
        />
        <span className="backend-label">{label}</span>
      </button>
      {open &&
        anchor &&
        createPortal(
          <ContextMenu
            ref={popover}
            x={anchor.right}
            y={anchor.top - 6}
            end
            className="backend-menu"
            focusOnOpen
            label="Model backend"
          >
            <div className="backend-popover-body">
              <div className="backend-popover-head">
                <span className={`status-dot ${routeState}`} aria-hidden="true" />
                <strong>{backend.label || ROUTE_STATES[routeState]}</strong>
                {backend.label && (
                  <span className="backend-popover-sub">{ROUTE_STATES[routeState]}</span>
                )}
              </div>
              {error && <p className="backend-popover-error">{error}</p>}
              <dl className="backend-popover-details">
                {details.map(([term, value, code]) =>
                  value ? (
                    <Fragment key={term}>
                      <dt>{term}</dt>
                      <dd>{code ? <code className="backend-popover-url">{value}</code> : value}</dd>
                    </Fragment>
                  ) : null,
                )}
              </dl>
            </div>
            <div className="host-chip-footer backend-popover-footer">
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  close();
                  openEndpoints();
                }}
              >
                {/* The linked host's providers are its own; Settings holds this computer's. */}
                {linkedHost ? 'Manage this computer’s providers…' : 'Manage providers…'}
              </button>
            </div>
          </ContextMenu>,
          document.body,
        )}
    </>
  );
}

/**
 * The route of a model named without its provider, which only the host can
 * resolve: the first provider that lists it. On a linked host (`host`) every
 * model's route is asked of it: its providers are its own, not `config`'s.
 * Asked only while the host's link is ready (`up`), and asked again whenever
 * the link comes back (`epoch`), its capabilities change (`capabilities`), or
 * a resync / peer-sync arrives, clearing any stale route error first so a
 * reconnect or upgrade cannot stay latched on "Route unavailable".
 */
function useModelRoute(
  config: Config,
  model: string,
  host?: string,
  up = true,
  active = true,
  epoch = 0,
  capabilities = '',
): { route?: ModelRoute; error?: string; pending?: boolean; account?: string | null } {
  const enabled = active && !!model && (!!host || !providerOf(config, model));
  const key = JSON.stringify(host ? [model, host] : [model, config.providers, enabled]);
  const [resync, setResync] = useState(0);
  // Any link drop, reconnect, capability change, or resync invalidates a prior
  // route error immediately on render while keeping a valid resolved route.
  const modelChanges = useModelChanges(host);
  const errorGen = JSON.stringify([up, epoch, capabilities, resync, modelChanges]);
  const [current, setCurrent] = useState<{
    key: string;
    route?: ModelRoute;
    error?: string;
    errorGen?: string;
  }>();
  useEffect(() => {
    if (!enabled) return;
    let disposed = false;
    const bump = () => {
      if (!disposed) setResync((count) => count + 1);
    };
    const stops = [
      listen('river-pilot-resync', bump),
      ...(host
        ? [
            listen<{ host?: string } | null>('river-pilot-peer-synced', ({ payload }) => {
              if (payload?.host === host) bump();
            }),
          ]
        : []),
    ];
    for (const stop of stops) void stop.catch(() => {});
    return () => {
      disposed = true;
      for (const stop of stops) void stop.then((unlisten) => unlisten()).catch(() => {});
    };
  }, [enabled, host]);
  useEffect(() => {
    if (!enabled || !up) return;
    let disposed = false;
    void callBackend<ModelRoute>('model_route', host ? { model, host } : { model })
      .then((route) => {
        if (disposed) return;
        rememberRoute(key, route);
        setCurrent({ key, route, errorGen });
      })
      .catch((error: unknown) => {
        // A dead link is not a routing failure: keep showing whatever the
        // route was; the status bar's chip already says the host is away.
        if (!disposed && !isLinkError(error)) {
          forgetRoute(key);
          setCurrent({ key, error: String(error), errorGen });
        }
      });
    return () => {
      disposed = true;
    };
  }, [enabled, key, model, host, up, errorGen]);
  const staleError = current?.error !== undefined && (!up || current.errorGen !== errorGen);
  const value: { route?: ModelRoute; error?: string } =
    current?.key === key && !staleError ? current : { route: routes.get(key) };
  // A cached route can label the backend, but only a fresh resolution
  // identifies the account whose allowance belongs to this thread.
  const account =
    current?.key === key && current.errorGen === errorGen ? current.route?.account : undefined;
  return enabled ? { ...value, account, pending: !value.route && !value.error } : {};
}

function channelLabel(channel: UpdateChannel): string {
  return channel === 'main' ? 'Main' : 'Release';
}

/** Label and tooltip for the status bar's `build` widget. */
export function buildBadge(status: UpdateStatus): { label: string; title: string } {
  if (status.development || status.installedChannel === 'dev') {
    const channel = status.channel ? ` · Update channel: ${channelLabel(status.channel)}` : '';
    return {
      label: 'Dev build',
      title: `Installed build: ${status.currentBuildId}${channel}. Open update settings.`,
    };
  }
  const channel = activeUpdateChannel(status);
  const label = channelLabel(channel);
  const installedSuffix =
    status.installedChannel && status.installedChannel !== channel
      ? ` (${channelLabel(status.installedChannel)})`
      : '';
  return {
    label,
    title: `Update channel: ${label} · Installed build: ${status.currentBuildId}${installedSuffix}. Open update settings.`,
  };
}

export function StatusBar({
  chatgpt,
  attach,
  refreshAll,
  thread,
  threads,
  details,
  config,
  home,
  fail,
  openEndpoints,
  openHosts,
  chooseFolder,
  updates,
}: {
  chatgpt?: ChatgptAccount;
  attach: AttachState;
  refreshAll(): void;
  openHosts(): void;
  thread?: Thread;
  /** Every thread the window holds, for activity and host counts. */
  threads: Thread[];
  details?: ThreadDetails;
  config: Config;
  home: string;
  fail(error: unknown): void;
  openEndpoints(providerId?: string): void;
  /** Opens the Change Workspace dialog for a parked thread. */
  chooseFolder?(threadId: string): void;
  /** The client app's own updates (`useUpdates`), never an attached daemon's. */
  updates?: Updates;
}) {
  const layout = useMemo(() => resolveStatusBarWidgets(config.statusBar), [config.statusBar]);
  const showsBackend = layout.left.includes('backend') || layout.right.includes('backend');
  const showsLimits = layout.left.includes('usage_limits') || layout.right.includes('usage_limits');
  const model = thread ? thread.model || config.defaultModel : '';
  // A thread on a linked host goes to that host's providers, not this
  // computer's: they are asked of it, once this computer's daemon can.
  const hosts = useHosts();
  const linkedHost = fileHost(thread, hosts);
  const modelHost = useAsksHost(linkedHost) === true ? linkedHost : undefined;
  const link = modelHost ? hostOf(thread, hosts) : null;
  const attachUp =
    attach.state === 'local' || (attach.state === 'connected' && attach.data !== 'down');
  const routeUp = modelHost ? attachUp && hostReady(link) : attachUp;
  const routeEpoch = modelHost ? hostEpoch(modelHost) + linkReturns() : linkReturns();
  const routeCapabilities =
    (modelHost
      ? link?.daemon?.capabilities
      : attach.state === 'connected'
        ? attach.daemon?.capabilities
        : undefined
    )
      ?.slice()
      .sort()
      .join(',') ?? '';
  const resolution = useModelRoute(
    config,
    model,
    modelHost,
    routeUp,
    showsBackend || (showsLimits && !linkedHost),
    routeEpoch,
    routeCapabilities,
  );
  // Local usage limits reflect this computer's signed-in providers; never
  // match a linked remote host's account ID against this computer's limits.
  const activeAccount = useMemo(() => {
    if (linkedHost) return null;
    if (resolution.account) return resolution.account;
    const cred = model ? providerOf(config, model)?.credential : undefined;
    return cred?.startsWith('session:') ? cred.slice('session:'.length) : null;
  }, [linkedHost, resolution.account, model, config]);
  const presets = usePresets(() => {});
  const sharingOffers = useSharingOffers();
  const walletSnapshot = useWalletSnapshot();
  const models = useLoadedModels(config)?.models;
  const now = useOfferTime(models);
  const routePrivacy = useMemo(
    () =>
      linkedHost
        ? null
        : routePrivacyFor(thread, config, sharingOffers, walletSnapshot, presets, models, now),
    [linkedHost, thread, config, sharingOffers, walletSnapshot, presets, models, now],
  );
  const unreachable = useStatusUnreachable();
  const activity = useMemo(() => liveActivityCounts(threads), [threads]);
  const updateStatus = updates?.status;
  const badge = updateStatus ? buildBadge(updateStatus) : null;
  const workspace = details?.workspaces[0];
  const branch = workspace?.branch;
  const path =
    thread &&
    (home && thread.cwd.startsWith(home) ? `~${thread.cwd.slice(home.length)}` : thread.cwd);
  const setup = thread?.setup;
  const setupDetail = setup?.detail;

  const renderWidget = (id: StatusBarWidgetId, previous?: StatusBarWidgetId): ReactNode => {
    switch (id) {
      case 'branch':
        return thread && branch ? (
          <CopyValue label="git branch" value={branch} fail={fail}>
            <svg className="status-icon" viewBox="0 0 24 24" aria-hidden="true">
              {/* Feather's `git-branch` (https://github.com/feathericons/feather). */}
              {/* SPDX-SnippetBegin */}
              {/* SPDX-SnippetCopyrightText: Copyright (c) 2013-2023 Cole Bemis */}
              {/* SPDX-License-Identifier: MIT */}
              <path d="M6 3v12M18 9a9 9 0 0 1-9 9" />
              <circle cx="6" cy="18" r="3" />
              <circle cx="18" cy="6" r="3" />
              {/* SPDX-SnippetEnd */}
            </svg>
            <span>{branch}</span>
          </CopyValue>
        ) : null;
      case 'workspace':
        return thread && path ? (
          <CopyValue label="worktree path" value={thread.cwd} fail={fail}>
            <svg className="status-icon" viewBox="0 0 24 24" aria-hidden="true">
              {/* After Feather's `folder` (https://github.com/feathericons/feather). */}
              {/* SPDX-SnippetBegin */}
              {/* SPDX-SnippetCopyrightText: Copyright (c) 2013-2023 Cole Bemis */}
              {/* SPDX-License-Identifier: MIT */}
              <path d="M20 20H4a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h5l2 2h9a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2Z" />
              {/* SPDX-SnippetEnd */}
            </svg>
            <span>{path}</span>
          </CopyValue>
        ) : null;
      case 'head':
        return thread && details?.stats.head ? (
          <CopyValue label="HEAD" value={details.stats.head.oid} fail={fail}>
            <svg className="status-icon" viewBox="0 0 24 24" aria-hidden="true">
              {/* After Feather's `git-commit` (https://github.com/feathericons/feather). */}
              {/* SPDX-SnippetBegin */}
              {/* SPDX-SnippetCopyrightText: Copyright (c) 2013-2023 Cole Bemis */}
              {/* SPDX-License-Identifier: MIT */}
              <circle cx="12" cy="12" r="4" />
              <path d="M3 12h5m8 0h5" />
              {/* SPDX-SnippetEnd */}
            </svg>
            <span>{details.stats.head.oid.slice(0, 8)}</span>
          </CopyValue>
        ) : null;
      case 'running_threads':
        return (
          <span
            className="status-metric"
            data-widget="running_threads"
            aria-label="Running threads"
            title={
              activity.runningThreads === 0
                ? 'No running threads'
                : `${activity.runningThreads} running ${activity.runningThreads === 1 ? 'thread' : 'threads'}`
            }
          >
            Running: {activity.runningThreads}{' '}
            {activity.runningThreads === 1 ? 'thread' : 'threads'}
          </span>
        );
      case 'active_tools': {
        const joined = previous === 'running_threads';
        return (
          <span
            className={`status-metric${joined ? ' joined' : ''}`}
            data-widget="active_tools"
            aria-label="Active tool calls"
            title={
              activity.activeTools === 0
                ? 'No active tool calls'
                : `${activity.activeTools} active ${activity.activeTools === 1 ? 'tool call' : 'tool calls'}`
            }
          >
            {joined ? (
              <span className="status-metric-sep" aria-hidden="true">
                ·
              </span>
            ) : (
              'Running: '
            )}
            {activity.activeTools} {activity.activeTools === 1 ? 'tool' : 'tools'}
          </span>
        );
      }
      case 'backend': {
        if (!thread) return null;
        const backend = backendFor(
          modelHost ? { ...config, providers: [] } : config,
          model,
          resolution.route,
        );
        // Only a model named without its provider has a route to resolve; a
        // reference shows its provider at once.
        const routeState: RouteState = resolution.error
          ? 'failed'
          : resolution.pending
            ? 'connecting'
            : backend.known
              ? 'connected'
              : 'idle';
        return (
          <ModelBackendWidget
            backend={backend}
            routeState={routeState}
            error={resolution.error}
            model={resolution.route?.model || model}
            linkedHost={modelHost ? link?.name : undefined}
            privacy={routePrivacy}
            openEndpoints={openEndpoints}
          />
        );
      }
      case 'usage_limits': {
        if (linkedHost || !attachUp || !activeAccount) return null;
        const status = activeAccount === 'chatgpt' && chatgpt ? readyChatgpt(chatgpt) : undefined;
        if (activeAccount === 'chatgpt' && !status) return null;
        return (
          <StatusLimitsWidget
            activeAccount={activeAccount}
            besideBackend={previous === 'backend'}
            chatgptPlan={status?.plan}
            markFor={(account) => {
              const provider = config.providers.find(
                (entry) => entry.credential === `session:${account}`,
              );
              return provider && markPreset(provider, presets);
            }}
            openEndpoints={(account) =>
              openEndpoints(
                resolution.route?.provider ??
                  providerOf(config, model)?.id ??
                  config.providers.find((entry) => entry.credential === `session:${account}`)?.id,
              )
            }
          />
        );
      }
      case 'host':
        return (
          <HostChip attach={attach} thread={thread} refreshAll={refreshAll} openHosts={openHosts}>
            <HostsBlock
              threads={threads}
              unreachable={unreachable}
              heading={false}
              hub={attach.state === 'connected' && !attach.syncing ? undefined : attach}
            />
          </HostChip>
        );
      case 'update':
        // The control never gives way to the rest of the bar (`.status-updates`).
        return updates ? <StatusUpdate updates={updates} /> : null;
      case 'build':
        return badge ? (
          <button
            type="button"
            className="status-build"
            aria-label="Update channel"
            title={badge.title}
            onClick={() => {
              updates?.setOpen(true);
            }}
          >
            {badge.label}
          </button>
        ) : null;
    }
  };

  // Each is offered both for a removed worktree and for a failed setup.
  const chooseWorktreeFolder = (choose: (threadId: string) => void, threadId: string) => {
    choose(threadId);
  };
  /** Recreates the worktree off the default branch: after its PR merged, or its branch was deleted. */
  const recreateWorktree = (threadId: string, operation: 'retry_setup' | 'recreate_worktree') => {
    void workflow(threadId, operation).catch(fail);
  };
  const dismissSetup = (threadId: string) => {
    void workflow(threadId, 'dismiss_setup').catch(fail);
  };
  // A setup notice shows whatever the widgets are.
  const removedPrUrl =
    thread && setup?.state === 'failed' && thread.worktreeRemoved
      ? safeWebUrl(thread.worktreeRemoved.pullRequest)
      : undefined;
  const setupNotice =
    thread && setup?.state === 'failed' && thread.worktreeRemoved ? (
      <span className="setup removed" role="status" aria-label="Workspace connection">
        <span className="status-dot idle" aria-hidden="true" />
        <span className="setup-detail" title={setupDetail}>
          Worktree removed after{' '}
          {removedPrUrl ? (
            <a
              className="setup-pr-link"
              href={removedPrUrl}
              rel="noopener noreferrer"
              title={`Open PR #${thread.worktreeRemoved.number} on GitHub (${removedPrUrl})`}
              onClick={(event) => {
                event.preventDefault();
                void openWebUrl(removedPrUrl).catch(fail);
              }}
            >
              PR #{thread.worktreeRemoved.number}
            </a>
          ) : (
            `PR #${thread.worktreeRemoved.number}`
          )}{' '}
          merged · the next message recreates it on {thread.worktreeRemoved.branch}
        </span>
        <button
          type="button"
          onClick={() => recreateWorktree(thread.id, 'retry_setup')}
          aria-label="Recreate the worktree now"
          title="A fresh worktree in the same folder on a new branch off the default branch"
        >
          Recreate now
        </button>
        {chooseFolder && (
          <button
            type="button"
            onClick={() => chooseWorktreeFolder(chooseFolder, thread.id)}
            aria-label="Choose a folder for this thread"
          >
            Choose folder…
          </button>
        )}
        <button
          type="button"
          onClick={() => dismissSetup(thread.id)}
          aria-label="Dismiss the removed worktree note"
          title="Keep the thread on its folder without recreating the worktree"
        >
          Dismiss
        </button>
      </span>
    ) : thread && setup ? (
      <span
        className={`setup ${setup.state}`}
        role={setup.state === 'failed' ? 'alert' : 'status'}
        aria-label="Workspace connection"
        title={setupDetail}
      >
        <span
          className={`status-dot ${setup.state === 'failed' ? 'failed' : 'connecting'}`}
          aria-hidden="true"
        />
        <span className="setup-detail">
          {setup.state === 'failed' ? `Workspace setup failed: ${setup.detail}` : setupDetail}
        </span>
        {setup.state === 'failed' && (
          <>
            {setup.reason === 'branch_deleted' && (
              <button
                type="button"
                onClick={() => recreateWorktree(thread.id, 'recreate_worktree')}
                aria-label="Recreate the worktree off the default branch"
                title="A fresh worktree at the same path on a new branch off the default branch"
              >
                Recreate off main
              </button>
            )}
            {chooseFolder && (
              <button
                type="button"
                onClick={() => chooseWorktreeFolder(chooseFolder, thread.id)}
                aria-label="Choose a folder for this thread"
              >
                Choose folder…
              </button>
            )}
            <button
              type="button"
              onClick={() => {
                void workflow(thread.id, 'retry_setup').catch(fail);
              }}
              aria-label="Retry workspace setup"
            >
              Retry
            </button>
            <button
              type="button"
              onClick={() => dismissSetup(thread.id)}
              aria-label="Dismiss workspace setup failure"
            >
              Dismiss
            </button>
          </>
        )}
      </span>
    ) : null;

  const renderSection = (ids: readonly StatusBarWidgetId[]) =>
    ids.flatMap((id, index) => {
      const node = renderWidget(id, index > 0 ? ids[index - 1] : undefined);
      return node ? [<Fragment key={id}>{node}</Fragment>] : [];
    });

  const leftItems = renderSection(layout.left);
  const rightItems = renderSection(layout.right);
  const codeModeActive = thread ? Boolean(thread.codeMode) : Boolean(config.codeMode);
  const codeModeBadge = codeModeActive ? (
    <span
      className="status-code-mode"
      aria-label="Code Mode active"
      title={
        thread
          ? 'This thread uses Code Mode: its agent writes short programs to use its tools'
          : 'New threads use Code Mode'
      }
    >
      <span className="status-code-mode-tag" aria-hidden="true">
        JS
      </span>
      code mode
    </span>
  ) : null;
  const refusedHost = hosts.hosts.find((link) => link.state === 'incompatible' && link.error);
  const hostNoticeText = refusedHost?.error ?? null;
  const notice = useNotice();
  const hostNotice = hostNoticeText ? (
    <span className="status-reported" role="status" aria-label="Host mode warning">
      <span className="status-reported-text" title={hostNoticeText}>
        {hostNoticeText}
      </span>
      <button type="button" onClick={() => manageHosts(openHosts)} aria-label="Open host settings">
        Hosts
      </button>
    </span>
  ) : null;

  // The sections keep their places, and each widget its key, whether or not
  // a thread is open, so a control keeps its focus as the bar changes.
  return (
    <footer
      className="status-bar"
      aria-label={thread ? 'Workspace status' : undefined}
      data-has-notice={!!(setup?.state === 'failed' || hostNotice || notice) || undefined}
    >
      {leftItems.length > 0 && (
        <div className="status-bar-section status-bar-left">{leftItems}</div>
      )}
      {setupNotice}
      {hostNotice}
      {notice && <NoticeLine notice={notice} />}
      {(rightItems.length > 0 || codeModeBadge) && (
        <div className="status-bar-section status-bar-right">
          {/* Keeps the right-hand widgets at the bar's right end, whichever of them show:
              a margin on a widget that is hidden, or only a box around others, moves nothing. */}
          <span className="status-bar-push" aria-hidden="true" />
          {codeModeBadge}
          {rightItems}
        </div>
      )}
    </footer>
  );
}

/** How something the user asked for went differently, as one quiet line; never an error. */
function NoticeLine({ notice }: { notice: string }) {
  return (
    <span className="status-reported" role="status" aria-label="Notice" data-notice>
      <span className="status-reported-text">{notice}</span>
      <button
        aria-label="Dismiss notice"
        onClick={() => {
          dismissNotice();
        }}
      >
        ×
      </button>
    </span>
  );
}
