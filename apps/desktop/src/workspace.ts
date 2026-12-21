import type { FilePreview } from './fileBuffer';
import type { FileLocation } from './fileReference';
import { fileHost } from './hosts';
import { drainEphemeralBrowserTabs, EPHEMERAL_BROWSER_SESSION_KEY } from './localHistory';
import { hasReaderDocument } from './readerStore';
import { parseJson } from './storageJson';
import type { Artifact, Thread } from './types';

export const OPEN_WORKSPACE_VIEW = 'river-pilot-open-workspace-view';
export const OPEN_WORKSPACE_DOCUMENT = 'river-pilot-open-workspace-document';
export const OPEN_WORKSPACE_BROWSER = 'river-pilot-open-workspace-browser';
export const CLOSE_WORKSPACE_BROWSER_TAG = 'river-pilot-close-workspace-browser-tag';
export const OPEN_THREAD_PR = 'river-pilot-open-thread-pr';
export const OPEN_FILE_FINDER = 'river-pilot-open-file-finder';
export const FILE_ALTERNATE_HOST = 'river-pilot-file-alternate-host';

/** Another host holding a copy of the same file path, shown in the tab header host switcher. */
export type AlternateHost = {
  host: string | null;
  path: string;
};

export type FileAlternateHostUpdate = {
  host: string | null;
  path: string;
  alternateHost?: AlternateHost;
};

const alternateHosts = new Map<string, AlternateHost>();

function alternateKey(host: string | null, path: string): string {
  return `${host ?? ''}\0${path}`;
}

/** Records that `(host, path)` also exists on `alternate`, updating any already-open file tab live. */
export function recordAlternateHost(
  host: string | null,
  path: string,
  alternate: AlternateHost | undefined,
) {
  const key = alternateKey(host, path);
  if (alternate) alternateHosts.set(key, alternate);
  else alternateHosts.delete(key);
  if (typeof window !== 'undefined') {
    window.dispatchEvent(
      new CustomEvent(FILE_ALTERNATE_HOST, {
        detail: { host, path, alternateHost: alternate } satisfies FileAlternateHostUpdate,
      }),
    );
  }
}

/** Returns any known alternate host copy for `(host, path)`. */
export function getAlternateHost(host: string | null, path: string): AlternateHost | undefined {
  return alternateHosts.get(alternateKey(host, path));
}

/**
 * An `OPEN_WORKSPACE_DOCUMENT` request: a path from a chat, resolved in its
 * thread's workspace. The workspace pane follows the focused pane of a split
 * view, so a request from a chat it no longer shows (the focus moved while
 * the path was being checked) is dropped rather than opened in the wrong
 * workspace.
 */
export type WorkspaceDocumentRequest = {
  document: string;
  threadId: string;
  alternateHost?: AlternateHost;
};

/** Opens a URL in River Pilot's built-in browser tab (macOS) in the workspace pane. */
export type WorkspaceBrowserRequest = {
  url: string;
  threadId?: string;
  /** Optional owner tag for newly created tabs so a mode can close only tabs it opened. */
  ephemeralTag?: string;
};

/** Closes browser tabs newly created with `tag`, leaving pre-existing tabs untouched. */
export type WorkspaceBrowserCloseTagRequest = {
  tag: string;
  ids: string[];
  handled: Set<string>;
};

/** An `OPEN_THREAD_PR` request: show `url`, a pull request's canonical URL, in `threadId`'s PRs tab. */
export type ThreadPrRequest = {
  url: string;
  threadId: string;
};

/**
 * Shows a pull request in its thread's PRs tab; whether the workspace pane took it. It does not
 * where no pane shows that thread (a thread's own window) or its daemon lists no PRs, and the
 * caller then opens the link as any other.
 */
export function openThreadPr(request: ThreadPrRequest): boolean {
  if (typeof window === 'undefined') return false;
  return !window.dispatchEvent(
    new CustomEvent(OPEN_THREAD_PR, { detail: request, cancelable: true }),
  );
}

/** Opens River Pilot's file finder pre-seeded with `query` (e.g. from a missing-file popover). */
export type FileFinderRequest = {
  query: string;
  threadId?: string;
};

export const OPEN_MACHINE_FILE = 'river-pilot-open-machine-file';
/**
 * An `OPEN_MACHINE_FILE` request: the absolute `path` on one machine, `host`
 * (`null` for this one), such as the copy a file link in a chat found on this
 * machine rather than on its thread's host. It names its file outright, so
 * the workspace pane opens it whichever thread the pane shows. `threadId` is
 * the thread whose link asked, whose agent hears if the file does not open.
 */
export type MachineFileRequest = {
  path: string;
  host: string | null;
  location?: FileLocation;
  threadId?: string;
  alternateHost?: AlternateHost;
};

/** Whether this platform supports River Pilot's native overlay browser tabs (`BrowserPage`, macOS). */
export function supportsInternalBrowser(): boolean {
  return typeof document !== 'undefined' && 'mac' in document.documentElement.dataset;
}

/**
 * Where the file links in something a thread wrote outside its chat (a
 * Needs-you card, a Daily item) resolve and open: that thread's workspace and
 * host, as in its chat. Markdown takes these as its `cwd`, `host` and
 * `openDocument`.
 */
export interface LinkFiles {
  cwd?: string;
  /** The host the files are on; `null` for this machine. */
  host: string | null;
  /** The thread whose files they are, whose agent hears of a link that cannot open. */
  threadId?: string;
  openDocument(path: string): void;
}

/**
 * `LinkFiles` for what `threadId` wrote: its workspace and host when it is
 * among `threads`, or else `pane`'s (the thread whose workspace pane shows
 * it), as for what you wrote yourself.
 */
export function linkFiles(
  threads: readonly Thread[],
  pane: Thread | undefined,
  threadId: string | undefined,
  open: (path: string, owner: Thread | undefined) => void,
): LinkFiles {
  const owner = threads.find((thread) => thread.id === threadId && !thread.deleted) ?? pane;
  return {
    cwd: owner && workspacePath(owner),
    host: owner ? (fileHost(owner) ?? null) : null,
    threadId: owner?.id,
    openDocument: (path) => open(path, owner),
  };
}

/** The machine a file tab's file is on, which its own links open from, as a thread's `host`. */
export function tabMachine(tab: { host: string | null }): Pick<Thread, 'host'> {
  return { host: tab.host ?? undefined };
}

/**
 * Every kind of workspace tab, which usage analytics may name as a view
 * opened (`usage.ts`, `usageAllowlist.json`): kept equal to
 * `WorkspaceTab['kind']` by the check below it.
 */
export const WORKSPACE_TAB_KINDS = [
  'work',
  'changes',
  'thread-prs',
  'thread-answers',
  'plans',
  'briefs',
  'instructions',
  'scratchpad',
  'daily',
  'needs',
  'analytics',
  'simulator',
  'browser',
  'memory',
  'plan',
  'new-plan',
  'external',
  'image',
  'pdf',
  'file',
  'reader',
] as const;

type WorkspaceTabBody =
  | {
      id: string;
      kind:
        | 'work'
        | 'changes'
        | 'thread-prs'
        | 'thread-answers'
        | 'plans'
        | 'instructions'
        | 'scratchpad'
        | 'daily'
        | 'needs'
        | 'analytics'
        | 'simulator'
        | 'memory';
    }
  | {
      id: string;
      kind: 'briefs';
      /** When set, shows this brief in-place inside the Briefs tab (Gmail-style) instead of the list. */
      briefId?: string;
      briefThreadId?: string;
      /** Originating filtered/sorted brief IDs for Prev/Next cycling; omitted from localStorage. */
      briefOrder?: readonly string[];
    }
  | {
      id: string;
      kind: 'plan';
      threadId: string;
      artifactId: string;
      artifactKind?: Artifact['kind'];
      /** Originating filtered/sorted brief IDs for Prev/Next cycling; omitted from localStorage. */
      briefOrder?: readonly string[];
    }
  | { id: string; kind: 'new-plan'; threadId: string }
  | {
      id: string;
      kind: 'external';
      path: string;
      cwd: string;
      host: string | null;
      reason: 'binary' | 'too_large';
    }
  | { id: string; kind: 'image'; path: string; cwd: string; host: string | null }
  | { id: string; kind: 'pdf'; path: string; cwd: string; host: string | null; revision?: string }
  /** A web page; `url` is empty until the tab is given an address. See `BrowserPage`. */
  | { id: string; kind: 'browser'; url: string; title?: string; ephemeralTag?: string }
  | {
      id: string;
      kind: 'file';
      path: string;
      cwd: string;
      /** The host the file is on, settled when the tab opened; `null` for this machine. */
      host: string | null;
      location?: { line: number; column: number; request: number };
      /** Another host where the same path also exists (e.g. `~/.gitconfig` on VM and Mac). */
      alternateHost?: AlternateHost;
    }
  | {
      id: string;
      kind: 'reader';
      threadId: string;
      itemId: string;
      title: string;
      recipientId?: string;
      at?: string;
    };

export type WorkspaceTab = WorkspaceTabBody & {
  /** Pinned tabs stay grouped at the left of the strip and are protected from bulk or accidental close. */
  pinned?: boolean;
};

// Every kind is listed, and nothing else: either way, one of these is not `true`.
const everyKindListed: Exclude<
  WorkspaceTab['kind'],
  (typeof WORKSPACE_TAB_KINDS)[number]
> extends never
  ? true
  : false = true;
const onlyKindsListed: Exclude<
  (typeof WORKSPACE_TAB_KINDS)[number],
  WorkspaceTab['kind']
> extends never
  ? true
  : false = true;
void everyKindListed;
void onlyKindsListed;

/** Tabs that hold a document, as opposed to one of the pane's built-in views. */
export function isDocumentTab(tab: WorkspaceTab): boolean {
  return ['plan', 'new-plan', 'external', 'image', 'pdf', 'file', 'browser', 'reader'].includes(
    tab.kind,
  );
}

/** Whether `p` is a Windows absolute filesystem path (`C:\...`, `C:/...`, or UNC `\\...` / `//server/share`). */
export function isWindowsAbsolutePath(p: string): boolean {
  return (
    /^[a-zA-Z]:[\\/]/.test(p) || p.startsWith('\\\\') || /^\/\/[^/\\]+\/[^/\\]+(?:\/|$)/.test(p)
  );
}

/** Whether `p` is an absolute local filesystem path (POSIX `/...` or Windows drive/UNC). */
export function isLocalAbsolutePath(p: string): boolean {
  return p.startsWith('/') || isWindowsAbsolutePath(p);
}

/**
 * The parent directory prefix (including trailing separator) of `path` within
 * workspace `cwd`. Splits on `\` only for Windows paths so literal backslashes
 * in Unix filenames and directories are preserved.
 */
export function documentDirectory(path: string, cwd: string): string {
  const lastSlash = path.lastIndexOf('/');
  const sep =
    isWindowsAbsolutePath(path) || isWindowsAbsolutePath(cwd) || path.startsWith('~\\')
      ? Math.max(lastSlash, path.lastIndexOf('\\'))
      : lastSlash;
  return sep >= 0 ? path.slice(0, sep + 1) : '';
}

/** The file basename of `path` within workspace `cwd`. */
export function documentBasename(path: string, cwd: string): string {
  const dir = documentDirectory(path, cwd);
  return dir ? path.slice(dir.length) : path;
}

/**
 * Where a tab's file is on this computer, for Finder/Explorer to reveal;
 * absent for a view or plan tab and for a file on another host or remote workspace.
 */
export function localFilePath(tab: WorkspaceTab): string | undefined {
  if (tab.kind !== 'file' && tab.kind !== 'image' && tab.kind !== 'pdf' && tab.kind !== 'external')
    return undefined;
  return tab.host === null && isLocalAbsolutePath(tab.cwd) && isLocalAbsolutePath(tab.path)
    ? tab.path
    : undefined;
}

/** The `cwd` file commands take: an absolute local path, or `<remote>:<path>`. */
export function workspacePath(thread: { cwd: string; remote?: string | null }): string {
  return thread.remote ? `${thread.remote}:${thread.cwd}` : thread.cwd;
}

/** `directory` on the same machine as the workspace path `cwd`. */
export function onMachineOf(cwd: string, directory: string): string {
  const remote = isLocalAbsolutePath(cwd) ? '' : cwd.slice(0, cwd.indexOf(':') + 1);
  return `${remote}${directory}`;
}

export function fileTab(
  preview: FilePreview,
  cwd: string,
  location: { line: number; column: number; request: number } | undefined,
  host: string | null,
  alternateHost?: AlternateHost,
): WorkspaceTab {
  const path = preview.kind === 'text' ? preview.document.path : preview.path;
  const id = `file:${fileKey(cwd, path, host ?? undefined)}`;
  if (preview.kind === 'text')
    return { id, kind: 'file', path, cwd, host, location, alternateHost };
  if (preview.kind === 'image') return { id, kind: 'image', path, cwd, host };
  if (preview.kind === 'pdf')
    return {
      id,
      kind: 'pdf',
      path,
      cwd,
      host,
      ...(preview.revision ? { revision: preview.revision } : {}),
    };
  return { id, kind: 'external', path, cwd, host, reason: preview.kind };
}

/**
 * One key per file per host. On this machine it is the machine-qualified
 * path. On another host it is a JSON tuple of host and path: no path begins
 * with `[`, so no host-and-path pair can spell a local key or another pair.
 */
/** A saved tab names the machine its file is on; one from before hosts does not. */
export function savedTabNamesHost(tab: WorkspaceTab): boolean {
  return !('cwd' in tab) || (tab.host as string | null | undefined) !== undefined;
}

/**
 * A tab a build before the sidebar's Pull requests page saved: the pane's own PRs view, which
 * that page replaced. Remove once no supported build saves one (it left with the view).
 */
export function retiredTab(tab: WorkspaceTab): boolean {
  return (tab.kind as string) === 'prs';
}

/** Stably orders pinned tabs ahead of unpinned tabs while preserving order within each group. */
function normalizePinOrder(tabs: readonly WorkspaceTab[]): WorkspaceTab[] {
  const pinned: WorkspaceTab[] = [];
  const unpinned: WorkspaceTab[] = [];
  for (const tab of tabs) {
    if (tab.pinned) pinned.push(tab);
    else unpinned.push(tab);
  }
  return [...pinned, ...unpinned];
}

function unpinnedCopy(tab: WorkspaceTab): WorkspaceTab {
  if (!tab.pinned) return tab;
  const copy: WorkspaceTab = { ...tab };
  delete copy.pinned;
  return copy;
}

/** Module-scoped ownership for mode-created browser tabs: tag -> (threadKey -> Set<tabId>). */
const taggedBrowserTabs = new Map<string, Map<string, Set<string>>>();
/** Mode-owned browser tab IDs revoked on teardown so no restore path can resurrect them. */
const revokedBrowserTabIds = new Set<string>();

function syncEphemeralBrowserSession(): void {
  try {
    const ids: string[] = [];
    for (const byThread of taggedBrowserTabs.values()) {
      for (const set of byThread.values()) {
        for (const id of set) ids.push(id);
      }
    }
    if (ids.length === 0) sessionStorage.removeItem(EPHEMERAL_BROWSER_SESSION_KEY);
    else sessionStorage.setItem(EPHEMERAL_BROWSER_SESSION_KEY, JSON.stringify(ids));
  } catch {
    // Session storage unavailable.
  }
}

/** Drains any mode-owned browser tab IDs left in `sessionStorage` across a page reload. */
export function drainStaleEphemeralBrowserTabIds(): string[] {
  const ids = drainEphemeralBrowserTabs();
  for (const id of ids) revokedBrowserTabIds.add(id);
  return ids;
}

/** Records a newly created browser tab as owned by `tag` within `threadKey`. */
export function registerTaggedBrowserTab(tag: string, threadKey: string, tabId: string): void {
  let byThread = taggedBrowserTabs.get(tag);
  if (!byThread) {
    byThread = new Map();
    taggedBrowserTabs.set(tag, byThread);
  }
  let ids = byThread.get(threadKey);
  if (!ids) {
    ids = new Set();
    byThread.set(threadKey, ids);
  }
  ids.add(tabId);
  syncEphemeralBrowserSession();
}

/** Whether `tab` is session-only and must never be persisted to `localStorage` or navigation history. */
export function isEphemeralTab(tab: WorkspaceTab): boolean {
  return tab.kind === 'reader' || (tab.kind === 'browser' && Boolean(tab.ephemeralTag));
}

/**
 * Revokes all browser tabs owned by `tag` across every thread, clears them from
 * the in-session overlay (and any persisted storage), and returns every revoked tab ID.
 */
export function revokeTaggedBrowserTabs(tag: string): string[] {
  const byThread = taggedBrowserTabs.get(tag);
  if (!byThread) return [];
  taggedBrowserTabs.delete(tag);
  const allIds: string[] = [];
  for (const [threadKey, ids] of byThread) {
    const idList = [...ids];
    for (const id of idList) {
      revokedBrowserTabIds.add(id);
      allIds.push(id);
    }
    const overlay = sessionEphemeral.get(threadKey);
    if (overlay) {
      const remaining = overlay.tabs.filter((tab) => !ids.has(tab.id));
      if (remaining.length === 0) sessionEphemeral.delete(threadKey);
      else {
        sessionEphemeral.set(threadKey, {
          tabs: remaining,
          active: overlay.active && !ids.has(overlay.active) ? overlay.active : undefined,
        });
      }
    }
    try {
      const storageKey = `river-pilot-workspace-${threadKey}`;
      const raw = localStorage.getItem(storageKey);
      if (raw) {
        const state = savedWorkspace(raw);
        const cleaned = idList.reduce((acc, id) => closeTab(acc, id), state);
        localStorage.setItem(storageKey, JSON.stringify(persistableWorkspace(cleaned)));
      }
      const closedKey = `river-pilot-workspace-closed-${threadKey}`;
      const rawClosed = localStorage.getItem(closedKey);
      if (rawClosed) {
        const cleanedClosed = savedClosedTabs(rawClosed).filter((tab) => !ids.has(tab.id));
        localStorage.setItem(closedKey, JSON.stringify(cleanedClosed));
      }
    } catch {
      // Storage unavailable.
    }
  }
  syncEphemeralBrowserSession();
  return allIds;
}

/** Revokes every registered ephemeral browser tag plus any stale IDs saved in `sessionStorage`. */
export function revokeAllTaggedBrowserTabs(): string[] {
  const tags = [...taggedBrowserTabs.keys()];
  const ids = new Set<string>();
  for (const tag of tags) {
    for (const id of revokeTaggedBrowserTabs(tag)) ids.add(id);
  }
  for (const id of drainStaleEphemeralBrowserTabIds()) ids.add(id);
  return [...ids];
}

function hasLiveTaggedBrowserTab(tag: string, tabId: string): boolean {
  if (revokedBrowserTabIds.has(tabId)) return false;
  const byThread = taggedBrowserTabs.get(tag);
  if (!byThread) return false;
  for (const ids of byThread.values()) {
    if (ids.has(tabId)) return true;
  }
  return false;
}

/** Whether a saved tab can still be reopened after reload or from navigation history. */
export function restorableTab(tab: WorkspaceTab): boolean {
  return (
    savedTabNamesHost(tab) &&
    !retiredTab(tab) &&
    (tab.kind !== 'browser' ||
      (!revokedBrowserTabIds.has(tab.id) &&
        (!tab.ephemeralTag || hasLiveTaggedBrowserTab(tab.ephemeralTag, tab.id)))) &&
    (tab.kind !== 'reader' || hasReaderDocument(tab.threadId, tab.itemId))
  );
}

/** Strips session-only ephemeral tabs (`reader` and mode-owned browser tabs) before writing to `localStorage`. */
export function persistableWorkspace(state: WorkspaceState): WorkspaceState {
  if (!state.tabs.some(isEphemeralTab)) return state;
  const tabs = state.tabs.filter((tab) => !isEphemeralTab(tab));
  const active =
    state.active === '' || tabs.some((tab) => tab.id === state.active)
      ? state.active
      : (tabs.at(-1)?.id ?? '');
  return { ...state, tabs, active };
}

type EphemeralTab =
  Extract<WorkspaceTab, { kind: 'reader' }> | Extract<WorkspaceTab, { kind: 'browser' }>;

const sessionEphemeral = new Map<string, { tabs: EphemeralTab[]; active?: string }>();

/**
 * Remembers ephemeral in-memory tabs (`reader` and mode-owned `browser` tabs) for a thread
 * so switching away and back restores them within the same session without persisting them
 * into `localStorage`.
 */
export function rememberWorkspace(threadKey: string, state: WorkspaceState): void {
  const ephemeralTabs = state.tabs.filter(
    (tab): tab is EphemeralTab =>
      isEphemeralTab(tab) && !(tab.kind === 'browser' && revokedBrowserTabIds.has(tab.id)),
  );
  if (ephemeralTabs.length === 0) {
    sessionEphemeral.delete(threadKey);
    return;
  }
  const active = ephemeralTabs.some((tab) => tab.id === state.active) ? state.active : undefined;
  sessionEphemeral.set(threadKey, { tabs: ephemeralTabs, active });
}

/** Clears the in-memory ephemeral tab overlay and ownership registry (used by tests to simulate a cold restart). */
export function clearSessionWorkspaces(): void {
  sessionEphemeral.clear();
  taggedBrowserTabs.clear();
  revokedBrowserTabIds.clear();
}

/** Loads a thread's workspace from `localStorage`, merging any live in-session ephemeral tabs. */
export function loadWorkspace(threadKey: string, saved: string | null): WorkspaceState {
  const base = savedWorkspace(saved);
  if (saved === null) return base;
  const overlay = sessionEphemeral.get(threadKey);
  if (!overlay) return base;
  const liveEphemeral = overlay.tabs.filter((tab) => {
    if (base.tabs.some((existing) => existing.id === tab.id)) return false;
    if (tab.kind === 'browser') return !revokedBrowserTabIds.has(tab.id);
    return restorableTab(tab);
  });
  if (liveEphemeral.length === 0) return base;
  const tabs = normalizePinOrder([...base.tabs, ...liveEphemeral]);
  const active =
    overlay.active && liveEphemeral.some((tab) => tab.id === overlay.active)
      ? overlay.active
      : base.active;
  return { ...base, tabs, active };
}

function isValidSavedTab(tab: unknown): tab is WorkspaceTab {
  if (!tab || typeof tab !== 'object' || Array.isArray(tab)) return false;
  const candidate = tab as { id?: unknown; kind?: unknown };
  return (
    typeof candidate.id === 'string' &&
    typeof candidate.kind === 'string' &&
    restorableTab(tab as WorkspaceTab)
  );
}

/**
 * A workspace saved by this app, with any file tab from before hosts
 * dropped: such a tab names no host, so there is no machine to open it on.
 * A retired PRs tab or unloaded ephemeral Reader tab is dropped too.
 */
export function savedWorkspace(saved: string | null): WorkspaceState {
  if (!saved) return emptyWorkspace;
  const parsed = parseJson(saved) as Partial<WorkspaceState> | undefined;
  if (!parsed || typeof parsed !== 'object' || !Array.isArray(parsed.tabs)) return emptyWorkspace;
  const tabs = normalizePinOrder(parsed.tabs.filter(isValidSavedTab));
  const active = typeof parsed.active === 'string' ? parsed.active : '';
  return {
    ...(parsed as WorkspaceState),
    tabs,
    active: tabs.some((tab) => tab.id === active) ? active : '',
  };
}

export const RECENTLY_CLOSED_LIMIT = 20;

/**
 * Restores a thread's saved recently-closed tab list, dropping tabs from before
 * hosts or retired views and ensuring none carry stale `pinned` flags.
 */
export function savedClosedTabs(saved: string | null): WorkspaceTab[] {
  const parsed = parseJson(saved);
  if (!Array.isArray(parsed)) return [];
  return parsed.filter(isValidSavedTab).map(unpinnedCopy).slice(0, RECENTLY_CLOSED_LIMIT);
}

/**
 * Prepends `closed` tabs (newest first) onto `history`, deduplicating by tab id
 * and stripping transient fields (`pinned`, `location`, `briefOrder`).
 */
export function recordClosedTabs(
  history: readonly WorkspaceTab[],
  closed: readonly WorkspaceTab[],
  limit = RECENTLY_CLOSED_LIMIT,
): WorkspaceTab[] {
  if (closed.length === 0) return [...history];
  const seen = new Set<string>();
  const next: WorkspaceTab[] = [];
  const push = (tab: WorkspaceTab) => {
    if (seen.has(tab.id)) return;
    seen.add(tab.id);
    const copy = unpinnedCopy({ ...tab });
    if ('location' in copy) delete copy.location;
    if ('briefOrder' in copy) delete copy.briefOrder;
    next.push(copy);
  };
  for (let i = closed.length - 1; i >= 0; i--) push(closed[i]);
  for (const tab of history) push(tab);
  return next.slice(0, limit);
}

/** Removes any tabs whose ids are in `openIds` from the recently-closed list. */
export function pruneClosedTabs(
  history: readonly WorkspaceTab[],
  openIds: ReadonlySet<string>,
): WorkspaceTab[] {
  if (history.length === 0 || openIds.size === 0) return history as WorkspaceTab[];
  const filtered = history.filter((tab) => !openIds.has(tab.id));
  return filtered.length === history.length ? (history as WorkspaceTab[]) : filtered;
}

export function fileKey(cwd: string, path: string, host?: string): string {
  const onMachine = onMachineOf(cwd, path);
  return host ? JSON.stringify([host, onMachine]) : onMachine;
}

export interface WorkspaceState {
  tabs: WorkspaceTab[];
  active: string;
  document: string;
}

export const emptyWorkspace: WorkspaceState = { tabs: [], active: '', document: '' };

export function openTab(state: WorkspaceState, tab: WorkspaceTab): WorkspaceState {
  if (state.tabs.some((item) => item.id === tab.id)) {
    return {
      ...state,
      tabs: state.tabs.map((item) => {
        // A browser tab's page has moved on since any copy of the tab was taken, such as
        // the one a history entry holds: the open tab's own address and title stand.
        // A briefs tab replaces cleanly so returning to `{ id: 'briefs', kind: 'briefs' }`
        // clears any in-place `briefId`. The strip owns pin state: preserve the open tab's
        // current pin state in both directions so stale history snapshots cannot re-pin it.
        if (item.id !== tab.id) return item;
        if (item.kind === 'browser') return item;
        const updated =
          item.kind === 'briefs' || item.kind !== tab.kind ? { ...tab } : { ...item, ...tab };
        if (item.pinned) updated.pinned = true;
        else delete updated.pinned;
        return updated;
      }),
      active: tab.id,
    };
  }
  return {
    ...state,
    tabs: [...state.tabs, unpinnedCopy(tab)],
    active: tab.id,
  };
}

/** A new browser tab, optionally initialized with `url` and session-only `ephemeralTag`. Its id is also its page's name to the host. */
export function browserTab(
  url = '',
  ephemeralTag?: string,
): Extract<WorkspaceTab, { kind: 'browser' }> {
  return {
    id: `web-${crypto.randomUUID()}`,
    kind: 'browser',
    url,
    ...(ephemeralTag ? { ephemeralTag } : {}),
  };
}

/**
 * Moves tab `id` to the place of tab `to`, shifting the tabs between them along.
 * Pinned tabs reorder only among pinned tabs and unpinned tabs only among unpinned tabs.
 */
export function moveTab(state: WorkspaceState, id: string, to: string): WorkspaceState {
  const from = state.tabs.findIndex((tab) => tab.id === id);
  const target = state.tabs.findIndex((tab) => tab.id === to);
  if (from < 0 || target < 0 || from === target) return state;
  if (Boolean(state.tabs[from].pinned) !== Boolean(state.tabs[target].pinned)) return state;
  const tabs = [...state.tabs];
  tabs.splice(target, 0, ...tabs.splice(from, 1));
  return { ...state, tabs };
}

/** Pins tab `id`, moving it to the end of the pinned group at the left of the strip. */
export function pinTab(state: WorkspaceState, id: string): WorkspaceState {
  const index = state.tabs.findIndex((tab) => tab.id === id);
  if (index < 0 || state.tabs[index].pinned) return state;
  const pinnedTab: WorkspaceTab = { ...state.tabs[index], pinned: true };
  const rest = state.tabs.filter((tab) => tab.id !== id);
  let insertAt = 0;
  while (insertAt < rest.length && rest[insertAt].pinned) insertAt++;
  return {
    ...state,
    tabs: [...rest.slice(0, insertAt), pinnedTab, ...rest.slice(insertAt)],
  };
}

/** Unpins tab `id`, moving it to the first unpinned slot right after all pinned tabs. */
export function unpinTab(state: WorkspaceState, id: string): WorkspaceState {
  const index = state.tabs.findIndex((tab) => tab.id === id);
  if (index < 0 || !state.tabs[index].pinned) return state;
  const unpinned = unpinnedCopy(state.tabs[index]);
  const rest = state.tabs.filter((tab) => tab.id !== id);
  let insertAt = 0;
  while (insertAt < rest.length && rest[insertAt].pinned) insertAt++;
  return {
    ...state,
    tabs: [...rest.slice(0, insertAt), unpinned, ...rest.slice(insertAt)],
  };
}

/**
 * Replaces tab `id` in place with `next`, preserving its strip position and
 * pinned state. If another tab already has `next.id`, closes `id` and focuses
 * that existing tab instead so tab IDs stay unique. When `activate` is true,
 * the replacement becomes active even if `id` was inactive.
 */
export function replaceTab(
  state: WorkspaceState,
  id: string,
  next: WorkspaceTab,
  options?: { activate?: boolean },
): WorkspaceState {
  const existing = state.tabs.find((tab) => tab.id === id);
  if (!existing) return openTab(state, next);
  if (next.id !== id && state.tabs.some((tab) => tab.id === next.id)) {
    return openTab(closeTab(state, id), next);
  }
  const replacement: WorkspaceTab = existing.pinned
    ? { ...next, pinned: true }
    : unpinnedCopy(next);
  return {
    ...state,
    tabs: state.tabs.map((tab) => (tab.id === id ? replacement : tab)),
    active: options?.activate || state.active === id ? replacement.id : state.active,
  };
}

/** The thread that owns a plan tab: the plan's own thread once the plan index lists it. */
export function planOwnerId(
  tab: Extract<WorkspaceTab, { kind: 'plan' }>,
  plans: readonly { id: string; threadId: string }[] | undefined,
): string {
  return plans?.find((plan) => plan.id === tab.artifactId)?.threadId ?? tab.threadId;
}

export function closeTab(state: WorkspaceState, id: string): WorkspaceState {
  const index = state.tabs.findIndex((tab) => tab.id === id);
  const tabs = state.tabs.filter((tab) => tab.id !== id);
  return {
    ...state,
    tabs,
    active: state.active === id ? (tabs[Math.min(index, tabs.length - 1)]?.id ?? '') : state.active,
  };
}

/**
 * Closes every unpinned tab other than `id` that matches `closable` (by default,
 * all other unpinned tabs), keeping `id`, every pinned tab, and any non-closable
 * tab (such as saved tabs whose view is currently turned off). Activates `id`.
 */
export function closeOtherTabs(
  state: WorkspaceState,
  id: string,
  closable: (tab: WorkspaceTab) => boolean = () => true,
): WorkspaceState {
  if (!state.tabs.some((tab) => tab.id === id && closable(tab))) return state;
  const tabs = state.tabs.filter((tab) => tab.id === id || tab.pinned || !closable(tab));
  if (tabs.length === state.tabs.length && state.active === id) return state;
  return {
    ...state,
    tabs,
    active: id,
  };
}
