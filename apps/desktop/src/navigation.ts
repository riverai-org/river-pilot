import { createContext } from 'react';
import { isDestination, type Destination } from './destinations';
import { flushAllPlanDrafts } from './planDrafts';
import { readJsonArray, readJsonObject } from './storageJson';
import type { ActivityEvent } from './types';
import {
  loadWorkspace,
  restorableTab,
  retiredTab,
  type WorkspaceState,
  type WorkspaceTab,
} from './workspace';

export type Location = {
  thread?: string;
  item?: string;
  need?: string;
  latest?: boolean;
  document?: WorkspaceTab;
  warpFilter?: string;
  /** The destination the main pane shows in place of the conversation. */
  destination?: Destination;
  statusEvent?: ActivityEvent;
};

export type NavigationView = {
  documentTitle?: string;
  status?: {
    id?: string;
    offset: number;
    top: number;
    height?: number;
    needsTop: number;
    pinned?: boolean;
  };
};
export type NavigationEntry = { location: Location; title?: string; view?: NavigationView };
export type NavigationState = {
  back: NavigationEntry[];
  current: NavigationEntry;
  forward: NavigationEntry[];
  /** Browser history index of `back[0]`: entries dropped past `NAVIGATION_LIMIT`. */
  base?: number;
};
export type NavigateOptions = {
  replace?: boolean;
  title?: string;
  /**
   * Brings up a document no one asked for just now, such as the one a thread's agent opened
   * while the thread was off screen: it comes in front in the thread's workspace pane without
   * opening the pane beside the chat, so arriving at a thread never opens a pane the user
   * closed.
   */
  quiet?: boolean;
};
/** Told of each move: by `navigate`, with its options; by history, with none. */
export type NavigationListener = (options?: NavigateOptions) => void;
export const NAVIGATION_KEY = 'river-pilot-navigation';
export const NAVIGATION_LIMIT = 200;

function locationKey(location: Location): string {
  const tab = location.document;
  return JSON.stringify([
    location.thread,
    location.item,
    location.need,
    location.latest ?? false,
    tab?.id,
    tab?.kind,
    tab?.kind === 'briefs' ? tab.briefId : undefined,
    tab && 'threadId' in tab ? tab.threadId : undefined,
    tab && 'path' in tab ? tab.path : undefined,
    tab && 'cwd' in tab ? tab.cwd : undefined,
    tab?.kind === 'file' ? [tab.location?.line, tab.location?.column] : undefined,
    location.warpFilter,
    location.destination,
    location.statusEvent?.id,
  ]);
}

export function createNavigation(
  initial: Location,
  storage: Pick<Storage, 'getItem' | 'setItem'>,
  capture: () => NavigationView = () => ({}),
) {
  const parsed = readJsonObject(storage, NAVIGATION_KEY);
  const validEntry = (value: unknown): value is NavigationEntry =>
    value !== null &&
    typeof value === 'object' &&
    typeof (value as Partial<NavigationEntry>).location === 'object' &&
    (value as Partial<NavigationEntry>).location !== null;
  const restored =
    parsed &&
    validEntry(parsed.current) &&
    Array.isArray(parsed.back) &&
    Array.isArray(parsed.forward)
      ? ({
          ...(typeof parsed.base === 'number' ? { base: parsed.base } : {}),
          back: parsed.back.filter(validEntry),
          current: parsed.current,
          forward: parsed.forward.filter(validEntry),
        } satisfies NavigationState)
      : undefined;
  let state: NavigationState = restored ?? {
    back: [],
    current: { location: initial },
    forward: [],
  };
  if (restored) {
    for (const entry of [state.current, ...state.back, ...state.forward]) {
      // A session saved before destinations marked the work log, now History, this way.
      const { activity, ...location } = entry.location as Location & { activity?: boolean };
      entry.location = activity ? { ...location, destination: 'history' } : location;
      // A page since removed (the Overview): the place falls back to its conversation.
      if (!isDestination(entry.location.destination)) delete entry.location.destination;
      const document = entry.location.document;
      // The pane's retired PRs view is the sidebar's Pull requests page.
      if (document && retiredTab(document)) {
        delete entry.location.document;
        entry.location.destination ??= 'prs';
      } else if (document && !restorableTab(document)) {
        delete entry.location.document;
      }
    }
    if (state.current.location.document?.kind === 'file')
      delete state.current.location.document.location;
  }
  const listeners = new Set<NavigationListener>();
  let browser: History | undefined;
  let move = 0;
  /**
   * Active traversal skipping past sub-frame joint-history entries (e.g.
   * `location.hash` changes inside a `river-pilot-page:` preview iframe). At most one
   * `browser.go()` is ever in flight; the next hop is issued only after a
   * confirmed completion (`popstate` at the same River Pilot index or an isolated
   * sub-frame `hashchange` traversal) and stops as soon as `target` is reached.
   */
  let seeking:
    | {
        direction: 'back' | 'forward';
        target: number;
        inFlight: boolean;
        lastSubframeKey?: string;
      }
    | undefined;
  const clearSeeking = () => {
    seeking = undefined;
  };
  const persist = () => storage.setItem(NAVIGATION_KEY, JSON.stringify(state));
  const checkpoint = () => ({ ...state.current, view: capture() });
  const index = () => (state.base ?? 0) + state.back.length;
  const publish = (options?: NavigateOptions) => {
    flushAllPlanDrafts();
    persist();
    listeners.forEach((listener) => listener(options));
  };
  const step = (direction: 'back' | 'forward', left: NavigationEntry) => {
    const entries = state[direction];
    const next = entries.at(-1);
    if (!next) return false;
    const opposite = direction === 'back' ? 'forward' : 'back';
    state = {
      ...state,
      [direction]: entries.slice(0, -1),
      current: next,
      [opposite]: [...state[opposite], left],
    };
    move += 1;
    return true;
  };
  const issueSeekStep = () => {
    if (!seeking || !browser || seeking.inFlight) return;
    if (index() === seeking.target) {
      clearSeeking();
      return;
    }
    seeking.inFlight = true;
    browser.go(seeking.direction === 'back' ? -1 : 1);
  };
  const popstate = (event: PopStateEvent) => {
    const target = (event.state as { riverPilot?: unknown } | null)?.riverPilot;
    if (typeof target !== 'number' || target === index()) {
      if (seeking && seeking.inFlight) {
        seeking.inFlight = false;
        issueSeekStep();
      }
      return;
    }
    const desired = seeking?.target;
    clearSeeking();
    const direction = target < index() ? 'back' : 'forward';
    step(direction, checkpoint());
    while (index() !== target && step(direction, state.current));
    if (index() !== target) browser?.go(target - index());
    else if (desired !== undefined && index() !== desired) browser?.go(desired - index());
    publish();
  };
  return {
    getState: () => state,
    /** Increments only when the current history entry actually moves (never on `amend` or `save`). */
    getMove: () => move,
    subscribe(listener: NavigationListener) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    navigate(location: Location, options: NavigateOptions = {}) {
      if (locationKey(location) === locationKey(state.current.location)) return;
      clearSeeking();
      const previous = checkpoint();
      const keepStatusView =
        previous.location.document?.kind === 'needs' &&
        location.document?.kind === 'needs' &&
        previous.location.thread !== location.thread &&
        !location.statusEvent;
      const dropped = options.replace ? 0 : Math.max(state.back.length + 2 - NAVIGATION_LIMIT, 0);
      state = {
        back: options.replace ? state.back : [...state.back, previous].slice(dropped),
        current: {
          location,
          title: options.title,
          ...(keepStatusView ? { view: previous.view } : {}),
        },
        forward: options.replace ? state.forward : [],
        base: (state.base ?? 0) + dropped,
      };
      move += 1;
      if (options.replace) browser?.replaceState({ riverPilot: index() }, '');
      else if (browser) {
        browser.pushState({ riverPilot: index() }, '');
        const evicted = Math.max(state.back.length - (browser.length - 1), 0);
        state = { ...state, back: state.back.slice(evicted), base: (state.base ?? 0) + evicted };
      }
      publish(options);
    },
    /**
     * Brings what the current entry says of its own place up to date, such as the address of
     * the browser tab it shows. The place is the same one, so nothing moves and no one is told.
     */
    amend(location: Location) {
      if (locationKey(location) !== locationKey(state.current.location)) return;
      // The entry stays the one it is: what waits on this place to still be current, such as
      // a file being opened, compares entries.
      state.current.location = location;
      persist();
    },
    /** Goes back or forward a step; whether there was one to go to. */
    go(direction: 'back' | 'forward') {
      if (!state[direction].length) return false;
      if (browser) {
        if (seeking?.inFlight) return true;
        seeking = {
          direction,
          target: index() + (direction === 'back' ? -1 : 1),
          inFlight: false,
        };
        issueSeekStep();
      } else if (step(direction, checkpoint())) publish();
      return true;
    },
    /**
     * Called when an embedded preview iframe reports a `hashchange` traversal
     * (`delta` `-1` for Back, `1` for Forward). Continues an active River Pilot
     * traversal, or initiates one when the user triggered native Back/Forward
     * (a mouse button or `window.history.back()`).
     */
    onSubframeTraversal(delta: -1 | 1, key?: string) {
      if (!browser) return;
      const direction = delta < 0 ? 'back' : 'forward';
      if (seeking) {
        if (seeking.direction !== direction) return;
        if (key !== undefined && seeking.lastSubframeKey === key) return;
        // One traversal step just landed in the sub-frame; issue the next step.
        seeking.lastSubframeKey = key;
        seeking.inFlight = false;
        issueSeekStep();
        return;
      }
      if (!state[direction].length) return;
      seeking = {
        direction,
        target: index() + delta,
        inFlight: false,
        lastSubframeKey: key,
      };
      issueSeekStep();
    },
    /**
     * Makes the window's browser history the source of truth: each entry is
     * one browser history entry, `go` traverses it, and any traversal (the
     * title-bar buttons, keys, swipes, wry's mouse-button fallback)
     * moves this history to match. Entries the browser cannot traverse, as
     * after a fresh webview or once its back-forward list evicts the oldest,
     * are dropped.
     */
    bind(window: Window) {
      const history = window.history;
      if ((history.state as { riverPilot?: unknown } | null)?.riverPilot !== index()) {
        state = { back: [], current: state.current, forward: [], base: index() };
        move += 1;
        history.replaceState({ riverPilot: index() }, '');
        publish();
      }
      browser = history;
      window.addEventListener('popstate', popstate);
      return () => {
        clearSeeking();
        window.removeEventListener('popstate', popstate);
        if (browser === history) browser = undefined;
      };
    },
    save() {
      state = { ...state, current: checkpoint() };
      persist();
    },
  };
}

export type Navigation = ReturnType<typeof createNavigation>;
export const NavigationContext = createContext<
  | {
      history: Navigation;
      entry: NavigationEntry;
    }
  | undefined
>(undefined);

export function captureNavigationView(): NavigationView {
  const activeTab = document.querySelector('.document-pane [role="tab"][aria-selected="true"]');
  const panelId = activeTab?.getAttribute('aria-controls');
  const briefTitle =
    panelId === 'panel-briefs'
      ? document.getElementById(panelId)?.querySelector('.brief-bar-title')?.textContent
      : undefined;
  const documentTitle = briefTitle || activeTab?.textContent || undefined;
  const history = document.querySelector<HTMLElement>(
    '.workspace-panel:not([hidden]) .status-history',
  );
  if (!history) return { documentTitle };
  const top = history.getBoundingClientRect().top;
  const row = [...history.querySelectorAll<HTMLElement>('[data-status-id]')].find(
    (element) => element.getBoundingClientRect().bottom > top,
  );
  return {
    documentTitle,
    status: {
      id: row?.dataset.statusId,
      offset: row ? row.getBoundingClientRect().top - top : 0,
      top: history.scrollTop,
      height: history.clientHeight,
      pinned: history.scrollHeight - history.scrollTop - history.clientHeight <= 2,
      needsTop:
        document.querySelector('.workspace-panel:not([hidden]) .status-needs')?.scrollTop ?? 0,
    },
  };
}

export function savedThreadLocation(thread: string): Location {
  const key = thread || 'empty';
  const saved = localStorage.getItem(`river-pilot-workspace-${key}`);
  const workspace = loadWorkspace(key, saved);
  const document = workspace.tabs.find((tab) => tab.id === workspace.active);
  return {
    thread: thread || undefined,
    document: document && restorableTab(document) ? document : undefined,
  };
}

export const GLOBAL_VIEWS_CLEARED_KEY = 'river-pilot-global-views-cleared';

/**
 * Removes Status board and Daily tabs, once per host, from the saved workspace
 * of every thread `host` lists that does not act for the user. Workspaces of
 * threads `host` does not list are left alone. Returns whether it ran.
 */
export function clearLeakedGlobalViews(
  host: string,
  threads: readonly { id: string; delegate?: boolean }[],
) {
  const cleared = readJsonArray(localStorage, GLOBAL_VIEWS_CLEARED_KEY).filter(
    (entry): entry is string => typeof entry === 'string',
  );
  if (cleared.includes(host)) return false;
  for (const thread of threads) {
    if (thread.delegate) continue;
    const key = `river-pilot-workspace-${thread.id}`;
    const workspace = readJsonObject(localStorage, key) as Partial<WorkspaceState> | undefined;
    if (!workspace || !Array.isArray(workspace.tabs)) continue;
    const tabs = workspace.tabs.filter(
      (tab): tab is WorkspaceTab =>
        Boolean(tab) && typeof tab === 'object' && tab.kind !== 'needs' && tab.kind !== 'daily',
    );
    if (tabs.length === workspace.tabs.length) continue;
    const active =
      typeof workspace.active === 'string' && tabs.some((tab) => tab.id === workspace.active)
        ? workspace.active
        : '';
    localStorage.setItem(key, JSON.stringify({ ...workspace, tabs, active }));
  }
  localStorage.setItem(GLOBAL_VIEWS_CLEARED_KEY, JSON.stringify([...cleared, host]));
  return true;
}
