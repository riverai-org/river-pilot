import type { FilePreview } from './fileBuffer';
import type { FileLocation } from './fileReference';
import { fileHost } from './hosts';
import type { Artifact, Thread } from './types';

export const OPEN_WORKSPACE_VIEW = 'river-pilot-open-workspace-view';
export const OPEN_WORKSPACE_DOCUMENT = 'river-pilot-open-workspace-document';
export const OPEN_WORKSPACE_BROWSER = 'river-pilot-open-workspace-browser';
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
};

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
  'file',
] as const;

export type WorkspaceTab =
  | {
      id: string;
      kind:
        | 'work'
        | 'changes'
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
  /** A web page; `url` is empty until the tab is given an address. See `BrowserPage`. */
  | { id: string; kind: 'browser'; url: string; title?: string }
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
  return ['plan', 'new-plan', 'external', 'image', 'file', 'browser'].includes(tab.kind);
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
  if (tab.kind !== 'file' && tab.kind !== 'image' && tab.kind !== 'external') return undefined;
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

/**
 * A workspace saved by this app, with any file tab from before hosts
 * dropped: such a tab names no host, so there is no machine to open it on.
 * A retired PRs tab is dropped too.
 */
export function savedWorkspace(saved: string | null): WorkspaceState {
  if (!saved) return emptyWorkspace;
  const parsed = JSON.parse(saved) as WorkspaceState;
  const tabs = parsed.tabs.filter((tab) => savedTabNamesHost(tab) && !retiredTab(tab));
  return {
    ...parsed,
    tabs,
    active: tabs.some((tab) => tab.id === parsed.active) ? parsed.active : '',
  };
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
  return {
    ...state,
    tabs: state.tabs.some((item) => item.id === tab.id)
      ? state.tabs.map((item) =>
          // A browser tab's page has moved on since any copy of the tab was taken, such as
          // the one a history entry holds: the open tab's own address and title stand.
          // A briefs tab replaces cleanly so returning to `{ id: 'briefs', kind: 'briefs' }`
          // clears any in-place `briefId`.
          item.id !== tab.id
            ? item
            : item.kind === 'browser'
              ? item
              : item.kind === 'briefs' || item.kind !== tab.kind
                ? tab
                : { ...item, ...tab },
        )
      : [...state.tabs, tab],
    active: tab.id,
  };
}

/** A new browser tab, optionally initialized with `url`. Its id is also its page's name to the host. */
export function browserTab(url = ''): Extract<WorkspaceTab, { kind: 'browser' }> {
  return { id: `web-${crypto.randomUUID()}`, kind: 'browser', url };
}

/** Moves tab `id` to the place of tab `to`, shifting the tabs between them along. */
export function moveTab(state: WorkspaceState, id: string, to: string): WorkspaceState {
  const from = state.tabs.findIndex((tab) => tab.id === id);
  const target = state.tabs.findIndex((tab) => tab.id === to);
  if (from < 0 || target < 0 || from === target) return state;
  const tabs = [...state.tabs];
  tabs.splice(target, 0, ...tabs.splice(from, 1));
  return { ...state, tabs };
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
