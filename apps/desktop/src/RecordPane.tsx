import {
  createRef,
  Fragment,
  memo,
  useCallback,
  useContext,
  useId,
  useImperativeHandle,
  useLayoutEffect,
  lazy,
  Suspense,
  useEffect,
  useEffectEvent,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type CSSProperties,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
  type RefObject,
} from 'react';
import { ChatFind, type ChatFindHandle } from './ChatFind';
import { ChiefHint } from './ChiefHint';
import { openEditorFind, visibleEditorIn } from './editorFind';
import { visibleFrameIn } from './frameFind';
import type { PanePlacement } from './workspacePane';
import { createPortal, flushSync } from 'react-dom';
import { NavigationContext } from './navigation';
import { BrowserPage, browserCall } from './BrowserPage';
import { copyText } from './clipboard';
import { invoke } from '@tauri-apps/api/core';
import {
  fileArgs,
  fileHost,
  hostLabel,
  hostName,
  hostsSnapshot,
  isLocal,
  useHostDirectory,
} from './hosts';
import { hasFileDraft } from './fileDrafts';
import { fileDraftKey } from './session';
import { listen } from '@tauri-apps/api/event';
import { openFileDialog } from './fileDialog';
import { revealItemInDir } from '@tauri-apps/plugin-opener';
import { Activity } from './Activity';
import { DocumentReader } from './DocumentReader';
import { PlanPane } from './PlanPane';
import { ThreadChanges } from './ThreadChanges';
import { ThreadAnswersPane } from './ThreadAnswersPane';
import { ThreadPrsPane } from './ThreadPrsPane';
import { useThreadAnswerCount } from './threadAnswers';
import { Scratchpad, ThreadInstructions } from './ThreadInstructions';
import { supportsRichHtmlPreview } from './briefHtml';
import { BriefBar, findWarpCaptain, type BriefBarDocument } from './BriefBar';
import { briefDownloads } from './briefDownload';
import { BriefList } from './BriefList';
import { briefArchived, briefUnread, setBriefState, useBriefState } from './briefState';
import { PlanList } from './PlanList';
import {
  cancelPrefetchSource,
  prefetchBriefs,
  usePlanIndex,
  usePlans,
  type PlanEntry,
} from './planStore';
import { Daily } from './Daily';
import { Memory } from './Memory';
import { StatusBoard } from './StatusBoard';
import { Analytics } from './Analytics';
import { OPEN_DAILY, type OpenDaily } from './dailyWriter';
import { MilestoneEditor } from './MilestoneEditor';
import { ContextMenu } from './ContextMenu';
import { ActionMenu, below, belowEnd, type MenuAction, type MenuPlace } from './ActionMenu';
import { DeleteMenuItem } from './DeleteDialog';
import { DaemonCapabilities, OpenBrief, SharedClient, useDismiss } from './hooks';
import { ownerSupports, useOwnerSupports } from './HostChip';
import { PLACEMENT_UNDO } from './placementUndo';
import * as artifactShares from './artifactShares';
import { CANONICAL_DOCUMENT_PATHS_CAPABILITY } from './pageBridge';
import { FilePicker } from './FilePicker';
import { ChangeWorkspace, workspaceChangeBlocked } from './ChangeWorkspace';
import { pathReference } from './attachmentPreviews';
import { ImagePreview } from './ImagePreview';
import { insertInMessage, type QuoteTarget } from './QuoteSelection';
import { briefMentionToken } from './threadMentions';
import { useLaunchCommitted } from './compose';
import { useSubmitting } from './outbox';
import { fileReference, type FileReference } from './fileReference';
import { act, type ThreadPatch, workflow } from './api';
import { useWaitOwner } from './afterConfirmed';
import { confirmedLatest } from './provisional';
import { isMissingDocument } from './missingDocument';
import {
  OPEN_READER_DOCUMENT,
  readerKey,
  useSavedReaderBriefs,
  type ReaderDocument,
} from './readerStore';
import { report } from './report';
import {
  browserTab,
  closeOtherTabs,
  closeTab,
  moveTab,
  pinTab,
  pruneClosedTabs,
  recordClosedTabs,
  replaceTab,
  savedClosedTabs,
  unpinTab,
  OPEN_WORKSPACE_VIEW,
  OPEN_WORKSPACE_DOCUMENT,
  OPEN_WORKSPACE_BROWSER,
  CLOSE_WORKSPACE_BROWSER_TAG,
  OPEN_THREAD_PR,
  FILE_ALTERNATE_HOST,
  type WorkspaceDocumentRequest,
  type WorkspaceBrowserRequest,
  type WorkspaceBrowserCloseTagRequest,
  type ThreadPrRequest,
  type FileAlternateHostUpdate,
  OPEN_MACHINE_FILE,
  type MachineFileRequest,
  type AlternateHost,
  fileKey,
  fileTab,
  getAlternateHost,
  isDocumentTab,
  isEphemeralTab,
  isLocalAbsolutePath,
  isWindowsAbsolutePath,
  loadWorkspace,
  localFilePath,
  openTab,
  persistableWorkspace,
  planOwnerId,
  registerTaggedBrowserTab,
  rememberWorkspace,
  restorableTab,
  type WorkspaceState,
  type WorkspaceTab,
  workspacePath,
  tabMachine,
  linkFiles,
} from './workspace';
import { PIN_ICON, TabSearch, type TabSearchEntry } from './TabSearch';
import {
  copyLinkPath,
  openLinkRemoteForge,
  resolveRemoteFileUrl,
  type RemoteFileUrl,
} from './linkActions';
import type { EditorCommands } from './editorCommands';
import {
  beginDocumentCacheRequest,
  deleteCachedDocument,
  rememberCachedDocument,
} from './documentCache';
import type { FilePreview } from './fileBuffer';
import type {
  ActivityEvent,
  Artifact,
  Config,
  KeyAction,
  Milestone,
  NeedsHuman,
  PlanSummary,
  Thread,
  ThreadDetails,
  Warp,
} from './types';
import {
  hasOpenDialog,
  imeKey,
  label as keyLabel,
  numberedLabel,
  openPlace,
  pressed,
  resolve,
} from './keys';
import { openCounted, ranVia, trackCommand } from './usage';
import riverPilotIcon from '../icon.png';
import { useSimulatorAvailable } from './simulatorAvailable';

import { PdfViewer } from './PdfViewer';

const FileEditor = lazy(() => import('./FileEditor'));
const SimulatorPane = lazy(() =>
  import('./SimulatorPane').then((module) => ({ default: module.SimulatorPane })),
);
const fileActions: [KeyAction, string][] = [
  ['quick_open', 'quick-open'],
  ['open_file', 'open'],
  ['save', 'save'],
  ['close_tab', 'close'],
];
const allViews = [
  {
    kind: 'instructions',
    action: 'open_instructions',
    label: 'Instructions',
    path: 'M4 2h8l4 4v12H4z M11 2v5h5 M7 11h6 M7 14h6',
  },
  {
    kind: 'scratchpad',
    action: 'open_scratchpad',
    label: 'Scratchpad',
    path: 'M5 2h10v16H5z M8 2v16 M10 6h3 M10 9h3 M10 12h3',
  },
  {
    kind: 'work',
    action: 'open_work_log',
    label: 'Work Log',
    path: 'M4 3h12v14H4z M7 7h6 M7 10h6 M7 13h4',
  },
  {
    kind: 'changes',
    // No key opens it yet.
    action: null,
    label: 'Changes',
    path: 'M5 3h7l3 3v11H5z M8 9h4 M10 7v4 M8 14h4',
  },
  {
    kind: 'thread-prs',
    // No key opens it yet.
    action: null,
    label: 'PRs',
    path: 'M6 4a1.8 1.8 0 1 0 0 3.6a1.8 1.8 0 1 0 0-3.6 M6 12.4a1.8 1.8 0 1 0 0 3.6a1.8 1.8 0 1 0 0-3.6 M6 7.6v4.8 M14 12.4a1.8 1.8 0 1 0 0 3.6a1.8 1.8 0 1 0 0-3.6 M14 12.4V8a2 2 0 0 0-2-2h-1.8 M12 4.2 10.2 6l1.8 1.8',
  },
  {
    kind: 'thread-answers',
    // No key opens it yet.
    action: null,
    label: 'Answers',
    path: 'M4 5.5A1.5 1.5 0 0 1 5.5 4h9A1.5 1.5 0 0 1 16 5.5v7A1.5 1.5 0 0 1 14.5 14H9l-3.5 2.5V14H5.5A1.5 1.5 0 0 1 4 12.5z M7.5 9l1.8 1.8L12.8 7.3',
  },
  {
    kind: 'plans',
    action: 'open_plans',
    label: 'Plans',
    path: 'M7 4h10 M7 10h10 M7 16h10 M2 4l1 1 2-2 M2 10l1 1 2-2 M2 16l1 1 2-2',
  },
  {
    kind: 'briefs',
    action: 'open_briefs',
    label: 'Briefs',
    path: 'M5 2h7l3 3v13H5z M8 8h4 M8 11h4 M8 14h2',
  },
  {
    kind: 'needs',
    action: 'open_needs',
    label: 'Status board',
    path: 'M10 3a6 6 0 1 0 0 12a6 6 0 1 0 0-12 M10 6v4 M10 12v1',
  },
  {
    kind: 'daily',
    action: 'open_daily',
    label: 'Daily',
    path: 'M3 4h14v13H3z M3 8h14 M7 2v4 M13 2v4 M6 11h2 M6 14h2 M10 11h4',
  },
  {
    kind: 'memory',
    action: 'open_memory',
    label: 'Memory',
    path: 'M10 3a5 5 0 0 0-5 5v1a4 4 0 0 0 2 3.5V16h6v-3.5A4 4 0 0 0 15 9V8a5 5 0 0 0-5-5z M8 16h4',
  },
  {
    kind: 'analytics',
    action: 'open_analytics',
    label: 'Analytics',
    path: 'M3 17h14 M5 14v-4 M9 14V5 M13 14v-6 M16 14V3',
  },
  {
    kind: 'simulator',
    action: 'open_simulator',
    label: 'Simulator',
    path: 'M6 2h8a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2z M8.5 15.5h3',
  },
] as const;
type View = (typeof allViews)[number];
/** Which of the strip's one-time hints have been seen: none, `plus`, then `seen`. */
const STRIP_HINT_KEY = 'river-pilot-strip-hint';
/** When the strip's next hint may show, in ms since the epoch: set as the wait for it begins. */
const STRIP_HINT_AFTER_KEY = 'river-pilot-strip-hint-after';
/** How long a new user works before the strip's first hint, and between its two hints. */
export const STRIP_HINT_WAIT = 10 * 60_000;

/** The icon of a browser tab: a globe. */
const WEB_ICON =
  'M10 3a7 7 0 1 0 0 14a7 7 0 1 0 0-14 M3 10h14 M10 3c2.6 2.4 2.6 11.6 0 14 M10 3c-2.6 2.4-2.6 11.6 0 14';
/** Fallback icons for document tabs in Search tabs. */
const FILE_ICON = 'M5 2h7l4 4v12H5z M12 2v4h4';
const FILE_SEARCH_ICON =
  'M9.5 17H4.5a.5.5 0 0 1-.5-.5V3.5a.5.5 0 0 1 .5-.5h6.5l4 4v2 M11 3v4h4 M14 11a3 3 0 1 0 0 6a3 3 0 1 0 0-6 M16.2 16.2l2 2';
const IMAGE_ICON = 'M3 4h14v12H3z M6 13l3-3 2 2 3-3 2 2 M7.5 8a1 1 0 1 0 0 .01';
const PLAN_ICON = 'M7 4h10 M7 10h10 M7 16h10 M2 4l1 1 2-2 M2 10l1 1 2-2 M2 16l1 1 2-2';
const BRIEF_ICON = 'M5 2h7l3 3v13H5z M8 8h4 M8 11h4 M8 14h2';

/** Delay before showing the overlaid file-opening pill, so fast opens do not flicker. */
const FILE_OPENING_DELAY_MS = 250;
let lastLocationRequest = 0;

/** Monotonic anchor-scroll request ID that stays distinct across reloads and history restoration. */
function nextLocationRequest(floor = 0): number {
  const base = Math.max(lastLocationRequest, floor);
  const now = Date.now();
  lastLocationRequest = now > base ? now : base + 1;
  return lastLocationRequest;
}

function isWindowsFileUrlPath(path: string): boolean {
  return /^\/[a-zA-Z]:[\\/]/.test(path);
}

function parentDirectory(path: string): string {
  const windows = isWindowsAbsolutePath(path) || isWindowsFileUrlPath(path);
  const target = isWindowsFileUrlPath(path) ? path.slice(1) : path;
  const slash = windows
    ? Math.max(target.lastIndexOf('/'), target.lastIndexOf('\\'))
    : target.lastIndexOf('/');
  if (windows) {
    if (/^[a-zA-Z]:[\\/]/.test(target) && slash <= 2) return `${target[0]}:\\`;
    if (target.startsWith('\\\\') || target.startsWith('//')) {
      const parts = target
        .slice(2)
        .split(/[\\/]+/)
        .filter(Boolean);
      if (parts.length <= 2) return `\\\\${parts.join('\\')}`;
    }
  }
  if (slash <= 0) return target.startsWith('/') ? '/' : '';
  return target.slice(0, slash);
}

function normalizeCleanPosixPath(path: string): string {
  const parts: string[] = [];
  for (const segment of path.split('/')) {
    if (!segment || segment === '.') continue;
    parts.push(segment);
  }
  return `/${parts.join('/')}`;
}

function normalizeCleanWindowsPath(path: string): string {
  let raw = path;
  if (/^\\\\\?\\UNC\\/i.test(raw)) raw = `\\\\${raw.slice(8)}`;
  else if (/^\\\\\?\\[a-zA-Z]:[\\/]/.test(raw)) raw = raw.slice(4);
  else if (isWindowsFileUrlPath(raw)) raw = raw.slice(1);

  if (raw.startsWith('\\\\') || raw.startsWith('//')) {
    const parts = raw
      .slice(2)
      .split(/[\\/]+/)
      .filter((segment) => segment && segment !== '.');
    return parts.length >= 2 ? `\\\\${parts.join('\\')}` : raw.replace(/\//g, '\\');
  }
  const drive = `${raw[0].toUpperCase()}:`;
  const parts = raw
    .slice(2)
    .split(/[\\/]+/)
    .filter((segment) => segment && segment !== '.');
  return `${drive}\\${parts.join('\\')}`;
}

function resolveOpenTabPath(path: string, cwd: string, host: string | null): string | undefined {
  const windowsCwd = isWindowsAbsolutePath(cwd);
  let candidate = path;
  if (candidate === '~' || candidate.startsWith('~/') || candidate.startsWith('~\\')) {
    const hosts = hostsSnapshot();
    const home =
      host === null ? hosts.self.home : hosts.hosts.find((link) => link.id === host)?.daemon?.home;
    if (!home) return undefined;
    candidate = `${home.replace(/[\\/]+$/, '')}${candidate.slice(1)}`;
  }
  const windowsPath =
    windowsCwd ||
    isWindowsAbsolutePath(candidate) ||
    isWindowsFileUrlPath(candidate) ||
    candidate.startsWith('\\\\?\\');

  // Parent-directory segments depend on filesystem symlinks/junctions, so defer to backend canonicalization.
  const splitPattern = windowsPath ? /[\\/]/ : '/';
  if (candidate.split(splitPattern).includes('..')) return undefined;

  if (windowsPath) {
    if (
      isWindowsAbsolutePath(candidate) ||
      isWindowsFileUrlPath(candidate) ||
      candidate.startsWith('\\\\?\\')
    ) {
      return normalizeCleanWindowsPath(candidate);
    }
    if (candidate.startsWith('/') || candidate.startsWith('\\')) return undefined;
    if (!windowsCwd || cwd.split(/[\\/]/).includes('..')) return undefined;
    return normalizeCleanWindowsPath(`${cwd}\\${candidate}`);
  }

  if (candidate.startsWith('/')) return normalizeCleanPosixPath(candidate);
  if (cwd.startsWith('/')) {
    if (cwd.split('/').includes('..')) return undefined;
    return normalizeCleanPosixPath(`${cwd}/${candidate}`);
  }
  return undefined;
}

function normalizeForTabMatch(path: string, windows: boolean): string {
  if (
    windows ||
    isWindowsAbsolutePath(path) ||
    isWindowsFileUrlPath(path) ||
    path.startsWith('\\\\?\\')
  )
    return normalizeCleanWindowsPath(path);
  return path.startsWith('/') ? normalizeCleanPosixPath(path) : path;
}

function findOpenFileTab(
  tabs: WorkspaceTab[],
  path: string,
  cwd: string,
  host: string | null,
): Extract<WorkspaceTab, { kind: 'file' | 'image' | 'pdf' | 'external' }> | undefined {
  // Legacy SSH remote-qualified cwds (`box:/repo`) carry machine identity outside `host`;
  // defer them to backend `preview_document` so they can never match a local tab.
  if (!isLocalAbsolutePath(cwd)) return undefined;
  const resolved = resolveOpenTabPath(path, cwd, host);
  if (!resolved) return undefined;
  const windows = isWindowsAbsolutePath(resolved);
  const candidateId = `file:${fileKey(cwd, resolved, host ?? undefined)}`;
  return tabs.find(
    (tab): tab is Extract<WorkspaceTab, { kind: 'file' | 'image' | 'pdf' | 'external' }> => {
      if (
        tab.kind !== 'file' &&
        tab.kind !== 'image' &&
        tab.kind !== 'pdf' &&
        tab.kind !== 'external'
      )
        return false;
      if (!isLocalAbsolutePath(tab.cwd)) return false;
      if (tab.id === candidateId) return true;
      if ((tab.host ?? null) !== host) return false;
      const normalizedTab = normalizeForTabMatch(tab.path, windows);
      return normalizedTab === resolved || tab.path === resolved || tab.path === path;
    },
  );
}

/** Reads a document preview from its host and keeps the stale-while-revalidate document cache in sync. */
async function fetchFilePreview(
  path: string,
  cwd: string,
  machine: Pick<Thread, 'host'> | null,
  hubCapabilities: () => readonly string[],
): Promise<FilePreview> {
  const args = fileArgs(cwd, machine);
  const tabHost = args.host ?? null;
  const ticket = beginDocumentCacheRequest(tabHost);
  const canonicalBefore = ownerSupports(
    tabHost ?? undefined,
    CANONICAL_DOCUMENT_PATHS_CAPABILITY,
    hubCapabilities(),
  );
  try {
    const preview = await invoke<FilePreview>('preview_document', { path, ...args });
    if (preview.kind === 'text') {
      const canonicalAfter = ownerSupports(
        tabHost ?? undefined,
        CANONICAL_DOCUMENT_PATHS_CAPABILITY,
        hubCapabilities(),
      );
      const stamped: FilePreview = {
        ...preview,
        document: {
          ...preview.document,
          canonicalVerified: canonicalBefore && canonicalAfter,
        },
      };
      rememberCachedDocument(tabHost, cwd, stamped.document.path, stamped.document, ticket);
      return stamped;
    } else {
      deleteCachedDocument(tabHost, cwd, preview.path, ticket);
      if (preview.path !== path) deleteCachedDocument(tabHost, cwd, path, ticket);
    }
    return preview;
  } catch (error) {
    deleteCachedDocument(tabHost, cwd, path, ticket);
    throw error;
  }
}

/** Imperative find handle exposed by `RecordPane` to route `find_in_chat` into the active tab. */
export interface WorkspaceFindHandle {
  canFind(): boolean;
  focused(): boolean;
  open(): boolean;
}

const WORKSPACE_SCROLLER_SELECTOR = [
  ':scope > .document-body:not(p):not(.html-file-preview)',
  ':scope > .plan-pane .document-body:not(p):not(.html-file-preview)',
  ':scope > .reader-pane .document-body:not(p)',
  ':scope > .file-editor .document-body:not(p):not(.html-file-preview)',
  ':scope > .daily',
  ':scope > .memory',
  ':scope > .changes',
  ':scope > .status-board',
].join(', ');

/** Subscribable snapshot source passed to tabs that need live thread updates without re-rendering the whole pane. */
export interface LiveSource<T> {
  subscribe(listener: () => void): () => void;
  get(): T;
}

const noopLiveSubscribe = () => () => {};

function LiveThreads({
  source,
  fallback,
  children,
}: {
  source?: LiveSource<Thread[]>;
  fallback: Thread[];
  children(threads: Thread[]): ReactNode;
}) {
  const subscribe = source ? source.subscribe : noopLiveSubscribe;
  const get = useCallback(() => (source ? source.get() : fallback), [source, fallback]);
  const current = useSyncExternalStore(subscribe, get, get);
  return children(current);
}

function LiveThreadOwner({
  source,
  ownerId,
  fallback,
  children,
}: {
  source?: LiveSource<Thread[]>;
  ownerId: string;
  fallback: Thread;
  children(owner: Thread): ReactNode;
}) {
  const subscribe = source ? source.subscribe : noopLiveSubscribe;
  const get = useCallback(
    () => (source ? (source.get().find((item) => item.id === ownerId) ?? fallback) : fallback),
    [source, ownerId, fallback],
  );
  const current = useSyncExternalStore(subscribe, get, get);
  return children(current);
}

type RecordPaneProps = {
  actionsTarget: HTMLDivElement | null;
  findRef?: RefObject<WorkspaceFindHandle | null>;
  /** Told how many tabs the pane has open, for the title bar's button to count. */
  tabCount?(count: number): void;
  /** Makes the pane a sidebar beside the chat, or tabs in the chat's place. */
  placePane?(placement: PanePlacement): void;
  /** Whether the window is wide enough for the pane as a column beside the chat. */
  roomForSidebar?: boolean;
  visible?: boolean;
  /** The pane is currently displayed as a sheet over the conversation. */
  inSheet?: boolean;
  /** The pane is in the chat's place: its strip leads with the chat, which `showChat` brings back. */
  takeover?: boolean;
  showChat?(): void;
  /** Brings the active thread's chatbox into view, closing any covering workspace sheet or takeover tab. */
  revealChat?(): void;
  config: Config;
  warps: Warp[];
  threads: Thread[];
  /** Optional live thread feed for global tabs (StatusBoard, Analytics, Simulator, Memory, Daily) so background ticks don't re-render `RecordPane`. */
  liveThreads?: LiveSource<Thread[]>;
  reveal(keyboard?: boolean): void;
  hide?(): void;
  thread?: Thread;
  details?: ThreadDetails;
  openPalette(): void;
  fail(error: unknown): void;
  select(id: string): void;
  /** Switches the chat pane to `id` while keeping `briefTab` open in the workspace pane. */
  openThreadKeepingBrief?(id: string, briefTab: WorkspaceTab): void;
  requestDelete?(id: string): void;
  dates: { from: string; to: string };
  setDates(dates: { from: string; to: string }): void;
  needsHuman?: NeedsHuman[];
  openNeed?(threadId: string, itemId?: string, needId?: string): void;
  openWarp?(id: string): void;
  statusEvent?: ActivityEvent;
  openStatusEvent?(event: ActivityEvent): void;
  /**
   * Saves a thread edit; the window's own applies it at once and confirms it by id. `from` is
   * the control that asked, which a confirmation of the move opens beside.
   */
  save(patch: ThreadPatch, from?: Element): Promise<unknown>;
  /** Asks before marking a delegated thread's work finished, which retires it. */
  finish(thread: Thread, from?: Element): Promise<unknown>;
  /** The devices agents act on now (`agentSimulatorDevices`), for the Simulator pane. */
  agentSimulators?: string;
  /** Encoded `<udid>\t<threadId>\t<action>` lines of running simulator calls on this daemon. */
  agentSimulatorActivity?: string;
};

// Keep a thin memo shell around the inner function component: React 19's
// SimpleMemoComponent fiber leaves `useEffectEvent` closures stale across
// internal state/context updates when `memo()` wraps the hook body directly.
export const RecordPane = memo(function RecordPane(props: RecordPaneProps) {
  return <RecordPaneInner {...props} />;
});

function RecordPaneInner({
  actionsTarget,
  findRef,
  tabCount,
  placePane,
  roomForSidebar,
  visible = true,
  inSheet = false,
  takeover = false,
  showChat,
  revealChat = showChat,
  config,
  warps,
  threads,
  liveThreads,
  reveal,
  hide,
  thread,
  details,
  openPalette,
  fail,
  select,
  openThreadKeepingBrief = (id) => select(id),
  requestDelete,
  dates,
  setDates,
  needsHuman = [],
  openNeed = select,
  openWarp,
  statusEvent,
  openStatusEvent,
  save,
  finish,
  agentSimulators,
  agentSimulatorActivity,
}: RecordPaneProps) {
  const capabilities = useContext(DaemonCapabilities);
  const undoOwner = useOwnerSupports(thread?.host, PLACEMENT_UNDO);
  const capabilitiesRef = useRef(capabilities);
  useLayoutEffect(() => {
    capabilitiesRef.current = capabilities;
  }, [capabilities]);
  const readCapabilities = useCallback(() => capabilitiesRef.current, []);
  /** Owns a copy's wait for a thread being created: it ends with the pane, or its thread. */
  const copyWaits = useWaitOwner(thread?.id);
  const simulators = useSimulatorAvailable();
  const views = useMemo(
    () =>
      allViews.filter(
        (view) =>
          (view.kind !== 'daily' || config.daily) &&
          // Memory is experimental and off by default; Settings turns it on.
          (view.kind !== 'memory' || !!config.memory?.enabled) &&
          // A daemon from before `thread_diff` cannot read a diff, so it offers no Changes.
          (view.kind !== 'changes' || capabilities.includes('thread_diff')) &&
          // A daemon from before `thread_prs` cannot list thread PRs, so it offers no PRs view.
          (view.kind !== 'thread-prs' || capabilities.includes('thread_prs')) &&
          // A daemon from before `thread_answers` cannot list thread answers, so it offers no Answers view.
          (view.kind !== 'thread-answers' || capabilities.includes('thread_answers')) &&
          // Simulators run where Xcode (macOS) or the Android SDK (macOS/Linux) is installed.
          (view.kind !== 'simulator' || simulators),
      ),
    [config.daily, config.memory, capabilities, simulators],
  );
  // A tab is offered while its view is: a document, or a view this window lists now. Memory or
  // Daily turned off in Settings, or a view a newer build retired, offers none.
  /**
   * Whether this window can show a web page. The page is a native window laid over the pane,
   * which the host can place only on macOS so far: a Wayland session does not let a window say
   * where it is. Elsewhere browser tabs are not offered, and a saved one stays saved.
   */
  const pages = 'mac' in window.document.documentElement.dataset;
  const offered = (tab: WorkspaceTab) =>
    tab.kind === 'browser'
      ? pages
      : isDocumentTab(tab) || views.some((view) => view.kind === tab.kind);
  const restorableFromNavigation = (tab: WorkspaceTab) => offered(tab) && restorableTab(tab);
  /**
   * `state` with an offered tab active, or none. A tab whose view is off stays saved, so turning
   * the view back on brings it back, but is never the one shown.
   */
  const settled = (state: WorkspaceState): WorkspaceState =>
    state.active && !state.tabs.some((tab) => tab.id === state.active && offered(tab))
      ? { ...state, active: '' }
      : state;
  const navigation = useContext(NavigationContext);
  const threadKey = thread?.id ?? 'empty';
  const storageKey = `river-pilot-workspace-${threadKey}`;
  const recentlyClosedKey = `river-pilot-workspace-closed-${threadKey}`;
  const [workspace, setWorkspace] = useState<WorkspaceState>(() => {
    const workspace = loadWorkspace(threadKey, localStorage.getItem(storageKey));
    const tab = navigation?.entry.location.document;
    return tab && restorableFromNavigation(tab)
      ? openTab(workspace, tab)
      : navigation
        ? { ...workspace, active: '' }
        : workspace;
  });
  const [recentlyClosed, setRecentlyClosed] = useState<WorkspaceTab[]>(() => {
    const openIds = new Set(workspace.tabs.map((tab) => tab.id));
    return pruneClosedTabs(savedClosedTabs(localStorage.getItem(recentlyClosedKey)), openIds);
  });
  const [tabSearchOpen, setTabSearchOpen] = useState(false);
  const tabSearchButtonRef = useRef<HTMLButtonElement>(null);
  const [stripOverflowAt, setStripOverflowAt] = useState<MenuPlace>();
  const stripOverflowButtonRef = useRef<HTMLButtonElement>(null);
  const tabSearchAnchorRef = useRef<HTMLElement | null>(null);
  const syncTabSearchAnchor = (preferred?: HTMLElement | null) => {
    const primary = tabSearchButtonRef.current;
    const primaryBox = primary?.getBoundingClientRect();
    if (primary && primaryBox && (primaryBox.width > 0 || primaryBox.height > 0)) {
      tabSearchAnchorRef.current = primary;
      return;
    }
    const overflow = stripOverflowButtonRef.current;
    const overflowBox = overflow?.getBoundingClientRect();
    if (overflow && overflowBox && (overflowBox.width > 0 || overflowBox.height > 0)) {
      tabSearchAnchorRef.current = overflow;
      return;
    }
    tabSearchAnchorRef.current = preferred ?? primary ?? overflow;
  };
  useEffect(() => {
    if (!stripOverflowAt || typeof ResizeObserver !== 'function') return;
    const button = stripOverflowButtonRef.current;
    const header = button?.closest('.workspace-header');
    if (!header || !button) return;
    const observer = new ResizeObserver(() => {
      const headerBox = header.getBoundingClientRect();
      const buttonBox = button.getBoundingClientRect();
      if (headerBox.width > 0 && buttonBox.width === 0 && buttonBox.height === 0) {
        setStripOverflowAt(undefined);
      }
    });
    observer.observe(header);
    return () => observer.disconnect();
  }, [stripOverflowAt]);
  const latestWorkspace = useRef(workspace);
  /** The PR a chat link last asked the PRs tab for. */
  const [prRequest, setPrRequest] = useState<{ url: string; id: number }>();
  // A PRs tab opened again after it was closed starts afresh, not at that link's PR.
  if (prRequest && !workspace.tabs.some((tab) => tab.kind === 'thread-prs'))
    setPrRequest(undefined);
  useLayoutEffect(() => {
    latestWorkspace.current = workspace;
  }, [workspace]);
  const destination = navigation?.entry;
  const [handledDestination, setHandledDestination] = useState(destination);
  if (destination && destination !== handledDestination) {
    const tab = destination.location.document;
    setWorkspace(
      tab && restorableFromNavigation(tab) ? openTab(workspace, tab) : { ...workspace, active: '' },
    );
    setHandledDestination(destination);
  }
  const [viewActions, setViewActions] = useState<HTMLDivElement | null>(null);
  /** In the active brief's bar, left of its icons: where the brief's view toggle goes. */
  const [briefView, setBriefView] = useState<HTMLDivElement | null>(null);
  /** The right of the document's action row, beside Reveal, for a document's own icons. */
  const [documentIcons, setDocumentIcons] = useState<HTMLDivElement | null>(null);
  const [dirty, setDirty] = useState<Record<string, boolean>>({});
  const editors = useMemo(
    () => new Map(workspace.tabs.map((tab) => [tab.id, createRef<EditorCommands>()])),
    [workspace.tabs],
  );
  const commandsFor = (id: string) => editors.get(id)!;
  const [names, setNames] = useState<Record<string, string>>({});
  const [tabMenu, setTabMenu] = useState<{
    tab: WorkspaceTab;
    x: number;
    y: number;
    /** The tab, where a menu item's toast shows. */
    anchor: HTMLElement;
  }>();
  const [tabMenuRemoteEntry, setTabMenuRemoteEntry] = useState<{
    tabId: string;
    remote: RemoteFileUrl | null;
  }>();
  const tabMenuRemote =
    tabMenu && tabMenu.tab.kind === 'file' && tabMenuRemoteEntry?.tabId === tabMenu.tab.id
      ? tabMenuRemoteEntry.remote
      : null;
  useEffect(() => {
    if (!tabMenu || tabMenu.tab.kind !== 'file') return;
    let active = true;
    const { id: tabId, path, cwd, host } = tabMenu.tab;
    void resolveRemoteFileUrl(path, cwd, host, capabilities).then((resolved) => {
      if (active) setTabMenuRemoteEntry({ tabId, remote: resolved });
    });
    return () => {
      active = false;
    };
  }, [tabMenu, capabilities]);
  const tabMenuCommands = tabMenu ? (editors.get(tabMenu.tab.id)?.current ?? null) : null;
  const editorChanged = (tabId: string, dirty: boolean, name?: string) => {
    setDirty((current) => (current[tabId] === dirty ? current : { ...current, [tabId]: dirty }));
    if (name !== undefined)
      setNames((current) => (current[tabId] === name ? current : { ...current, [tabId]: name }));
    setTabMenu((menu) => (menu?.tab.id === tabId ? { ...menu } : menu));
  };
  const tabMenuRef = useRef<HTMLDivElement>(null);
  useDismiss(!!tabMenu, tabMenuRef, () => setTabMenu(undefined));
  const [draggedTab, setDraggedTab] = useState('');
  // A tab opened since the pane came up grows into the strip; one being closed shrinks out of
  // it first. The tabs the pane came up with are simply there.
  const [settledTabs, setSettledTabs] = useState(
    () => new Set(workspace.tabs.map((tab) => tab.id)),
  );
  const [closingTabs, setClosingTabs] = useState<Record<string, number>>({});
  /** Closes tab `id`: at once without motion, or once `from`, its tab, has shrunk away. */
  const shutTab = (id: string, from: HTMLElement | null) => {
    // No motion where it is unwanted, or where there is no telling.
    if (!from || (window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? true)) {
      closeWorkspaceTabs((state) => closeTab(state, id));
      return;
    }
    setClosingTabs((closing) => ({ ...closing, [id]: from.getBoundingClientRect().width }));
    // What comes in front next does so at once, while the tab shrinks.
    change((state) => ({ ...state, active: closeTab(state, id).active }));
  };
  const tabstripRef = useRef<HTMLDivElement>(null);
  const pinnedTabsRef = useRef<HTMLDivElement>(null);
  const unpinnedTabsRef = useRef<HTMLDivElement>(null);
  const syncTabScroll = useCallback(() => {
    const strip = tabstripRef.current;
    if (!strip) return;
    const unpinned = unpinnedTabsRef.current;
    if (unpinned && unpinned.scrollLeft > 0.5) strip.dataset.scrolled = 'true';
    else delete strip.dataset.scrolled;
    const pinned = pinnedTabsRef.current;
    if (pinned && pinned.scrollLeft > 0.5) strip.dataset.pinnedScrolled = 'true';
    else delete strip.dataset.pinnedScrolled;
    if (
      pinned &&
      pinned.clientWidth > 0 &&
      pinned.scrollLeft + pinned.clientWidth < pinned.scrollWidth - 0.5
    ) {
      strip.dataset.pinnedOverflow = 'true';
    } else {
      delete strip.dataset.pinnedOverflow;
    }
  }, []);
  /** Whether the press that just ended moved a tab, so its click selects nothing. */
  const tabMoved = useRef(false);
  /** The tab being dragged: where the pointer holds it, and how to put it under the pointer. */
  const tabDrag = useRef<{ place(): void }>(undefined);
  /**
   * Drags a tab along the strip. Once the pointer has travelled the tab lifts and follows it,
   * and changes places with a neighbour each time its leading edge passes that neighbour's middle.
   * Only the order changes, so history and the open document stay as they are.
   */
  const dragTab = (id: string, down: ReactPointerEvent<HTMLDivElement>) => {
    if (down.button !== 0 || (down.target as Element).closest('.close-tab')) return;
    const strip = down.currentTarget.parentElement!;
    const start = down.clientX;
    const held = start - down.currentTarget.getBoundingClientRect().left;
    let pointer = start;
    let shift = 0;
    let moving = false;
    tabMoved.current = false;
    const own = () => strip.querySelector<HTMLElement>(`.editor-tab[data-tab="${CSS.escape(id)}"]`);
    // Scrolls an overflowing rail 1:1 when the dragged tab pushes past its visible edges.
    const scrollRail = (prevPointer: number, rightwards: boolean) => {
      const tab = own();
      if (!tab) return;
      const box = tab.getBoundingClientRect();
      const bounds = strip.getBoundingClientRect();
      const viewportWidth = strip.clientWidth || bounds.width;
      const maxScroll = Math.max(0, strip.scrollWidth - viewportWidth);
      if (maxScroll <= 0) return;
      const desiredLeft = pointer - held;
      const desiredRight = desiredLeft + box.width;
      let nextScroll = strip.scrollLeft;
      if (rightwards && desiredRight > bounds.right) {
        const overscroll = desiredRight - Math.max(bounds.right, prevPointer - held + box.width);
        if (overscroll > 0) nextScroll = Math.min(maxScroll, strip.scrollLeft + overscroll);
      } else if (!rightwards && desiredLeft < bounds.left) {
        const overscroll = Math.min(bounds.left, prevPointer - held) - desiredLeft;
        if (overscroll > 0) nextScroll = Math.max(0, strip.scrollLeft - overscroll);
      }
      if (nextScroll !== strip.scrollLeft) {
        strip.scrollLeft = nextScroll;
        syncTabScroll();
      }
    };
    // Keeps the tab under the pointer within the rail's visible box without inverting on narrow rails.
    const place = () => {
      const tab = own();
      if (!tab) return;
      const box = tab.getBoundingClientRect();
      const bounds = strip.getBoundingClientRect();
      const laidOut = box.left - shift;
      const minLeft = bounds.left - strip.scrollLeft;
      const maxLeft = Math.max(
        minLeft,
        minLeft + Math.max(strip.scrollWidth, bounds.width) - box.width,
      );
      const visibleMin = Math.min(bounds.left, bounds.right - box.width);
      const visibleMax = Math.max(bounds.left, bounds.right - box.width);
      const clampMin = Math.max(minLeft, visibleMin);
      const clampMax = Math.max(clampMin, Math.min(maxLeft, visibleMax));
      const left = Math.min(Math.max(pointer - held, clampMin), clampMax);
      shift = left - laidOut;
      tab.style.transform = `translateX(${shift}px)`;
    };
    const move = (event: PointerEvent) => {
      if (!moving && Math.abs(event.clientX - start) < 4) return;
      if (!moving) {
        moving = true;
        tabMoved.current = true;
        tabDrag.current = { place };
        setDraggedTab(id);
      }
      const prevPointer = pointer;
      const rightwards = event.clientX > pointer;
      pointer = event.clientX;
      scrollRail(prevPointer, rightwards);
      place();
      const tab = own();
      if (!tab) return;
      const items = [...strip.querySelectorAll<HTMLElement>('.editor-tab')];
      const at = items.indexOf(tab);
      const middle = (item: HTMLElement) => {
        const box = item.getBoundingClientRect();
        return box.left + box.width / 2;
      };
      // The edge the tab leads with decides, so a wide tab still reaches the first and last places.
      const box = tab.getBoundingClientRect();
      const next = items[at + 1];
      const previous = items[at - 1];
      const to =
        rightwards && next && box.right > middle(next)
          ? next
          : !rightwards && previous && box.left < middle(previous)
            ? previous
            : undefined;
      if (!to) return;
      const state = moveTab(latestWorkspace.current, id, to.dataset.tab!);
      latestWorkspace.current = state;
      setWorkspace(state);
    };
    const end = () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', end);
      window.removeEventListener('pointercancel', end);
      const tab = own();
      if (tab) tab.style.transform = '';
      tabDrag.current = undefined;
      setDraggedTab('');
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', end);
    window.addEventListener('pointercancel', end);
  };
  /** Keeps a browser tab's saved address and title in step with its page, outside history. */
  const patchBrowserTab = (id: string, patch: { url?: string; title?: string }) => {
    const state = latestWorkspace.current;
    const next = {
      ...state,
      tabs: state.tabs.map((tab) =>
        tab.id === id && tab.kind === 'browser'
          ? {
              ...tab,
              url: patch.url ?? tab.url,
              // A page keeps its title until it is another page.
              title: patch.title ?? (patch.url && patch.url !== tab.url ? undefined : tab.title),
            }
          : tab,
      ),
    };
    latestWorkspace.current = next;
    setWorkspace(next);
    // The place in history that shows this tab keeps its page's address too, so going back
    // to the tab once it is closed opens the page it had, not an empty one.
    const patched = next.tabs.find((tab) => tab.id === id);
    const current = navigation?.history.getState().current.location;
    if (navigation && patched && current?.document?.id === id)
      navigation.history.amend({ ...current, document: patched });
  };
  // A browser tab closed in this thread closes its page; a change of thread only hides it.
  const browserTabs = useRef({ key: storageKey, ids: [] as string[] });
  useEffect(() => {
    const ids = workspace.tabs.flatMap((tab) => (tab.kind === 'browser' ? [tab.id] : []));
    const before = browserTabs.current;
    browserTabs.current = { key: storageKey, ids };
    if (before.key !== storageKey) return;
    for (const id of before.ids)
      if (!ids.includes(id)) browserCall('browser_close', id).catch(fail);
  }, [workspace.tabs, storageKey, fail]);
  // A change of order lays the dragged tab out elsewhere: put it back under the pointer before paint.
  useLayoutEffect(() => tabDrag.current?.place(), [workspace.tabs]);
  const [rename, setRename] = useState<{ tab: WorkspaceTab; name: string }>();
  const [renaming, setRenaming] = useState(false);
  const [renameError, setRenameError] = useState('');
  const renameWasOpen = useRef(false);
  useEffect(() => {
    if (!rename && renameWasOpen.current && window.document.activeElement === window.document.body)
      pane.current
        ?.querySelector<HTMLElement>('.workspace-panel:not([hidden]) .cm-content')
        ?.focus();
    renameWasOpen.current = !!rename;
  }, [rename]);

  const [milestone, setMilestone] = useState<Partial<Milestone>>();
  const [focusDaily, setFocusDaily] = useState<OpenDaily>();
  const [openingMilestone, setOpeningMilestone] = useState(false);
  const milestoneRequest = useRef(0);
  const [menuOpen, setMenuOpen] = useState(false);
  const [filePicker, setFilePicker] = useState(false);
  const [changingWorkspace, setChangingWorkspace] = useState(false);
  const [opening, setOpening] = useState(false);
  const openFileRequest = useRef(0);
  const failedTabs = useRef(new Set<string>());
  const [reopenNonce, setReopenNonce] = useState<Record<string, number>>({});
  const tabErrorChanged = (id: string, failed: boolean) => {
    if (failed) failedTabs.current.add(id);
    else failedTabs.current.delete(id);
  };
  const pane = useRef<HTMLElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const briefStateVersion = useBriefState();
  const chatFind = useRef<ChatFindHandle>(null);
  const findViewportRef = useRef<HTMLElement | null>(null);
  const findContentRef = useRef<HTMLElement | null>(null);
  const findFrameRef = useRef<HTMLIFrameElement | null>(null);
  const pendingEditorFindTab = useRef<string | null>(null);
  const [findOpen, setFindOpen] = useState(false);
  const [findTargetRevision, setFindTargetRevision] = useState(0);
  const handleFindOpenChange = useCallback((open: boolean) => {
    setFindOpen(open);
    if (!open) pendingEditorFindTab.current = null;
  }, []);
  const planIds = workspace.tabs.flatMap((tab) =>
    tab.kind === 'plan'
      ? [tab.artifactId]
      : tab.kind === 'briefs' && tab.briefId
        ? [tab.briefId]
        : [],
  );
  const planThreadHints = new Map<string, string>();
  for (const tab of workspace.tabs) {
    if (tab.kind === 'plan' && tab.threadId) planThreadHints.set(tab.artifactId, tab.threadId);
    else if (tab.kind === 'briefs' && tab.briefId && tab.briefThreadId)
      planThreadHints.set(tab.briefId, tab.briefThreadId);
  }
  const hasAnswersTab = Boolean(
    visible &&
    thread &&
    capabilities.includes('thread_answers') &&
    workspace.tabs.some((tab) => tab.kind === 'thread-answers'),
  );
  const answerCount = useThreadAnswerCount(thread?.id, thread?.host, hasAnswersTab);
  const openPlans = usePlans(planIds, planThreadHints);
  const knownPlans = planIds.flatMap((id) => openPlans.plan(id).plan ?? []);
  const plansIndex = usePlanIndex(
    visible &&
      workspace.tabs.some(
        (tab) =>
          tab.id === workspace.active &&
          (tab.kind === 'plans' ||
            tab.kind === 'briefs' ||
            (tab.kind === 'plan' &&
              (openPlans.plan(tab.artifactId).plan?.kind === 'brief' ||
                tab.artifactKind === 'brief'))),
      ),
    threads,
    warps,
  );
  // Saved tabs outlive the views they name: a view tab shows only while its
  // view exists and is enabled (a Daily tab saved while Daily was on stays
  // hidden until it is on again; a tab whose view was removed never shows).
  const tabs = workspace.tabs
    .filter(offered)
    .map((tab) => (tab.kind === 'plan' ? { ...tab, threadId: planOwnerId(tab, knownPlans) } : tab));
  const pinnedTabs = tabs.filter((tab) => tab.pinned);
  const unpinnedTabs = tabs.filter((tab) => !tab.pinned);
  const orderedTabs = [...pinnedTabs, ...unpinnedTabs];
  useDismiss(menuOpen, menuRef, () => setMenuOpen(false));
  /** The menu's ··· button: what a move chosen in the menu points back to once the menu closes. */
  const menuToggle = () => menuRef.current?.querySelector('.pane-menu-toggle') ?? undefined;
  const activeTab = tabs.find((tab) => tab.id === workspace.active);
  const openTabIds = useMemo(() => new Set(workspace.tabs.map((tab) => tab.id)), [workspace.tabs]);
  const activeOfferedId = visible && activeTab ? activeTab.id : '';
  const [activatedTabs, setActivatedTabs] = useState<ReadonlySet<string>>(() =>
    activeOfferedId ? new Set([activeOfferedId]) : new Set(),
  );
  const needsActivate = Boolean(activeOfferedId && !activatedTabs.has(activeOfferedId));
  let needsPrune = false;
  for (const id of activatedTabs) {
    if (!openTabIds.has(id)) {
      needsPrune = true;
      break;
    }
  }
  if (needsActivate || needsPrune) {
    const next = new Set<string>();
    for (const id of activatedTabs) {
      if (openTabIds.has(id)) next.add(id);
    }
    if (activeOfferedId) next.add(activeOfferedId);
    setActivatedTabs(next);
  }
  const activeTabPinned = activeTab?.pinned === true;
  const hasPinnedTabs = pinnedTabs.length > 0;
  // The open tab is in view in its own scrolling rail without displacing pinned tabs.
  useLayoutEffect(() => {
    pane.current
      ?.querySelector('.editor-tab.active')
      ?.scrollIntoView?.({ block: 'nearest', inline: 'nearest' });
    syncTabScroll();
  }, [workspace.active, activeTabPinned, syncTabScroll]);
  // Keep scrolled/overflow indicators in sync when tabs appear, empty, or change thread.
  useLayoutEffect(() => {
    if (unpinnedTabs.length === 0 && unpinnedTabsRef.current) {
      unpinnedTabsRef.current.scrollLeft = 0;
    }
    syncTabScroll();
  }, [pinnedTabs.length, unpinnedTabs.length, storageKey, syncTabScroll]);
  // Reveal the active tab and resync overflow indicators when either rail resizes.
  useEffect(() => {
    if (typeof ResizeObserver === 'undefined') return;
    const pinned = pinnedTabsRef.current;
    const unpinned = unpinnedTabsRef.current;
    if (!pinned && !unpinned) return;
    const widths = new WeakMap<Element, number>();
    if (pinned) widths.set(pinned, pinned.clientWidth);
    if (unpinned) widths.set(unpinned, unpinned.clientWidth);
    const observer = new ResizeObserver((entries) => {
      let resized = false;
      for (const entry of entries) {
        const width = entry.contentRect.width;
        const prev = widths.get(entry.target);
        widths.set(entry.target, width);
        if (prev !== undefined && Math.abs(width - prev) > 0.5) resized = true;
      }
      if (resized) {
        pane.current
          ?.querySelector('.editor-tab.active')
          ?.scrollIntoView?.({ block: 'nearest', inline: 'nearest' });
      }
      syncTabScroll();
    });
    if (pinned) observer.observe(pinned);
    if (unpinned) observer.observe(unpinned);
    return () => observer.disconnect();
  }, [hasPinnedTabs, syncTabScroll]);
  const activeBriefKey = activeTab?.kind === 'briefs' ? (activeTab.briefId ?? '') : '';
  const activeFindKey = `${workspace.active}:${activeBriefKey}`;
  const activeFile = activeTab && (visible || activeTab.kind !== 'pdf') && localFilePath(activeTab);
  const resolveActiveFind = ():
    | { kind: 'none' }
    | { kind: 'search'; input: HTMLInputElement }
    | { kind: 'editor'; editor: HTMLElement }
    | { kind: 'frame'; frame: HTMLIFrameElement | null }
    | { kind: 'dom'; viewport: HTMLElement; content: HTMLElement } => {
    if (
      !visible ||
      !activeTab ||
      activeTab.kind === 'browser' ||
      activeTab.kind === 'image' ||
      activeTab.kind === 'pdf'
    )
      return { kind: 'none' };
    const panel = pane.current?.querySelector<HTMLElement>('.workspace-panel:not([hidden])');
    if (!panel) return { kind: 'none' };
    const editor = visibleEditorIn(panel);
    if (editor) return { kind: 'editor', editor };
    const searchInput = [
      ...panel.querySelectorAll<HTMLInputElement>('.file-list-search input[type="search"]'),
    ].find((element) => !element.closest('[hidden]'));
    if (searchInput) return { kind: 'search', input: searchInput };
    const htmlPreview = [...panel.querySelectorAll<HTMLElement>('.html-file-preview')].find(
      (element) => !element.closest('[hidden]'),
    );
    if (htmlPreview) {
      // The isolated-world find bridge is installed on macOS WKWebView and Linux WebKitGTK;
      // on Windows WebView2 ordinary HTML file previews have no bridge, so don't open a dead bar.
      return supportsRichHtmlPreview()
        ? { kind: 'frame', frame: visibleFrameIn(htmlPreview) }
        : { kind: 'none' };
    }
    const scroller = [...panel.querySelectorAll<HTMLElement>(WORKSPACE_SCROLLER_SELECTOR)].find(
      (element) => !element.closest('[hidden]'),
    );
    const target = scroller ?? panel;
    return { kind: 'dom', viewport: target, content: target };
  };
  const isEditorLoading = (panel: HTMLElement): boolean => {
    if (!activeTab) return false;
    if (
      activeTab.kind === 'plan' ||
      activeTab.kind === 'new-plan' ||
      (activeTab.kind === 'briefs' && activeTab.briefId)
    ) {
      if (panel.querySelector('.plan-preview, .html-file-preview')) return false;
      const artifactId =
        activeTab.kind === 'plan'
          ? activeTab.artifactId
          : activeTab.kind === 'briefs'
            ? activeTab.briefId
            : undefined;
      return !!(
        panel.querySelector('.plan-source, [role="status"]') ||
        (artifactId && !openPlans.plan(artifactId).plan)
      );
    }
    if (activeTab.kind === 'file') {
      if (panel.querySelector('.file-preview, .html-file-preview, .document-error')) return false;
      return !!panel.querySelector(
        '.code-editor:not([hidden]), [role="status"], .file-editor > p.muted',
      );
    }
    return false;
  };
  const syncActiveTabFind = useEffectEvent(() => {
    if (pendingEditorFindTab.current && pendingEditorFindTab.current !== activeFindKey)
      pendingEditorFindTab.current = null;
    const resolved = resolveActiveFind();
    if (resolved.kind === 'dom') {
      findViewportRef.current = resolved.viewport;
      findContentRef.current = resolved.content;
      findFrameRef.current = null;
      return;
    }
    if (resolved.kind === 'frame') {
      findViewportRef.current = null;
      findContentRef.current = null;
      findFrameRef.current = resolved.frame;
      return;
    }
    findViewportRef.current = null;
    findContentRef.current = null;
    findFrameRef.current = null;
    if (findOpen && visible) chatFind.current?.close(false);
  });
  useLayoutEffect(() => {
    syncActiveTabFind();
  }, [visible, workspace.active, activeBriefKey]);
  const refreshFindTarget = useEffectEvent(() => {
    const resolved = resolveActiveFind();
    if (resolved.kind === 'dom') {
      const panel = pane.current?.querySelector<HTMLElement>('.workspace-panel:not([hidden])');
      if (panel && !isEditorLoading(panel)) pendingEditorFindTab.current = null;
      if (
        findViewportRef.current !== resolved.viewport ||
        findContentRef.current !== resolved.content ||
        findFrameRef.current !== null
      ) {
        findViewportRef.current = resolved.viewport;
        findContentRef.current = resolved.content;
        findFrameRef.current = null;
        setFindTargetRevision((current) => current + 1);
      }
      return;
    }
    if (resolved.kind === 'frame') {
      pendingEditorFindTab.current = null;
      if (
        findViewportRef.current !== null ||
        findContentRef.current !== null ||
        findFrameRef.current !== resolved.frame
      ) {
        findViewportRef.current = null;
        findContentRef.current = null;
        findFrameRef.current = resolved.frame;
        setFindTargetRevision((current) => current + 1);
      }
      return;
    }
    findViewportRef.current = null;
    findContentRef.current = null;
    findFrameRef.current = null;
    const activeEl = window.document.activeElement;
    const stillInWorkspace =
      !window.document.querySelector('dialog[open]') &&
      (takeover ||
        inSheet ||
        pane.current?.closest<HTMLElement>('[data-active-surface]')?.dataset.activeSurface ===
          'workspace') &&
      (!activeEl ||
        activeEl === window.document.body ||
        activeEl === window.document.documentElement ||
        !!pane.current?.contains(activeEl));
    const handoff =
      visible &&
      stillInWorkspace &&
      resolved.kind === 'editor' &&
      !!activeTab &&
      pendingEditorFindTab.current === activeFindKey;
    const initial = handoff ? chatFind.current?.state() : undefined;
    pendingEditorFindTab.current = null;
    if (visible) chatFind.current?.close(false);
    if (handoff) openEditorFind(resolved.editor, initial);
  });
  useEffect(() => {
    if (!findOpen || !visible) return;
    const panel = pane.current?.querySelector<HTMLElement>('.workspace-panel:not([hidden])');
    if (!panel) return;
    refreshFindTarget();
    const observer = new MutationObserver(() => refreshFindTarget());
    observer.observe(panel, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ['hidden'],
    });
    return () => observer.disconnect();
  }, [findOpen, visible, workspace.active, activeBriefKey]);
  const openActiveFind = (): boolean => {
    const resolved = resolveActiveFind();
    if (resolved.kind === 'editor') {
      pendingEditorFindTab.current = null;
      chatFind.current?.close(false);
      return openEditorFind(resolved.editor);
    }
    if (resolved.kind === 'search') {
      pendingEditorFindTab.current = null;
      chatFind.current?.close(false);
      resolved.input.focus();
      resolved.input.select();
      return true;
    }
    if (resolved.kind === 'frame') {
      pendingEditorFindTab.current = null;
      if (
        findViewportRef.current !== null ||
        findContentRef.current !== null ||
        findFrameRef.current !== resolved.frame
      ) {
        findViewportRef.current = null;
        findContentRef.current = null;
        findFrameRef.current = resolved.frame;
        setFindTargetRevision((current) => current + 1);
      }
      chatFind.current?.open();
      return true;
    }
    if (resolved.kind === 'dom') {
      const panel = pane.current?.querySelector<HTMLElement>('.workspace-panel:not([hidden])');
      pendingEditorFindTab.current =
        activeTab && panel && isEditorLoading(panel) ? activeFindKey : null;
      if (
        findViewportRef.current !== resolved.viewport ||
        findContentRef.current !== resolved.content ||
        findFrameRef.current !== null
      ) {
        findViewportRef.current = resolved.viewport;
        findContentRef.current = resolved.content;
        findFrameRef.current = null;
        setFindTargetRevision((current) => current + 1);
      }
      chatFind.current?.open();
      return true;
    }
    return false;
  };
  useImperativeHandle(findRef, (): WorkspaceFindHandle => ({
    canFind() {
      return resolveActiveFind().kind !== 'none';
    },
    focused() {
      const resolved = resolveActiveFind();
      if (resolved.kind === 'editor') {
        const active = window.document.activeElement;
        return (
          !!active &&
          resolved.editor.contains(active) &&
          active.matches('.cm-search input[main-field="true"]')
        );
      }
      if (resolved.kind === 'search') {
        return window.document.activeElement === resolved.input;
      }
      if (resolved.kind === 'dom' || resolved.kind === 'frame') {
        return (
          !!pane.current &&
          !!window.document.activeElement?.matches('.chat-find input[type="text"]') &&
          pane.current.contains(window.document.activeElement)
        );
      }
      return false;
    },
    open: openActiveFind,
  }));
  const revealInFinder = (path: string) => void revealItemInDir(path).catch(fail);
  /** Reveal in Finder, for the open file or from a tab's menu. */
  const revealClicked = (path: string) => {
    revealInFinder(path);
  };
  /** A tab's close button, or Close tab in its menu. */
  const closeTabClicked = (id: string) => {
    closeWorkspaceTabs((state) => closeTab(state, id));
  };
  /** Closes all other visible unpinned tabs while preserving pinned and hidden tabs, activating `id`. */
  const closeOtherTabsClicked = (id: string) => {
    closeWorkspaceTabs((state) => closeOtherTabs(state, id, offered));
  };
  /** Pins or unpins a tab, keeping pinned tabs grouped at the left of the strip. */
  const setTabPinned = (id: string, pinned: boolean) => {
    const next = pinned
      ? pinTab(latestWorkspace.current, id)
      : unpinTab(latestWorkspace.current, id);
    if (next === latestWorkspace.current) return;
    latestWorkspace.current = next;
    setWorkspace(next);
  };
  const planSummary = (id: string) =>
    openPlans.plan(id).summary ?? plansIndex.index?.plans.find((plan) => plan.id === id);
  const artifactMetadata = (id: string): Artifact | PlanSummary | undefined => {
    const loaded = openPlans.plan(id).plan ?? undefined;
    const summary = planSummary(id);
    if (summary && (!loaded || summary.revision >= loaded.revision)) return summary;
    return loaded ?? summary;
  };
  const artifactKind = (tab: Extract<WorkspaceTab, { kind: 'plan' }>) =>
    openPlans.plan(tab.artifactId).plan?.kind ??
    planSummary(tab.artifactId)?.kind ??
    tab.artifactKind;
  function title(tab: WorkspaceTab) {
    if (tab.kind === 'briefs') return 'Briefs';
    if (tab.kind !== 'file' && names[tab.id]) return names[tab.id];
    if ('path' in tab) return tab.path.split('/').pop() ?? tab.path;
    if (tab.kind === 'plan') {
      const plan = artifactMetadata(tab.artifactId);
      return plan?.title ?? (artifactKind(tab) === 'brief' ? 'Brief' : 'Plan');
    }
    if (tab.kind === 'new-plan') return 'New plan';
    if (tab.kind === 'reader') return tab.title || 'Reader';
    if (tab.kind === 'browser') {
      if (tab.title) return tab.title;
      return tab.url ? host(tab.url) : 'New tab';
    }
    return views.find((view) => view.kind === tab.kind)!.label;
  }
  const historyTitle = (tab: WorkspaceTab) =>
    tab.kind === 'briefs' && tab.briefId
      ? artifactMetadata(tab.briefId)?.title || 'Briefs'
      : title(tab);
  /** `quiet` brings a document no one asked for just now in front without showing the pane. */
  const change = (
    update: (state: WorkspaceState) => WorkspaceState,
    replace = false,
    quiet = false,
  ) => {
    if (!pane.current) return;
    // Closing a tab never lands on one whose view is off.
    const previous = latestWorkspace.current;
    const next = settled(update(previous));
    const nextIds = new Set(next.tabs.map((tab) => tab.id));
    for (const tab of previous.tabs) {
      if (tab.id === previous.active ? next.active !== previous.active : !nextIds.has(tab.id)) {
        editors.get(tab.id)?.current?.flushDraft?.();
      }
    }
    const removedIds = new Set(
      previous.tabs.filter((tab) => !nextIds.has(tab.id)).map((tab) => tab.id),
    );
    if (removedIds.size > 0) {
      setClosingTabs((closing) =>
        Object.keys(closing).some((id) => removedIds.has(id))
          ? Object.fromEntries(Object.entries(closing).filter(([id]) => !removedIds.has(id)))
          : closing,
      );
      setDirty((current) =>
        Object.keys(current).some((id) => removedIds.has(id))
          ? Object.fromEntries(Object.entries(current).filter(([id]) => !removedIds.has(id)))
          : current,
      );
      setNames((current) =>
        Object.keys(current).some((id) => removedIds.has(id))
          ? Object.fromEntries(Object.entries(current).filter(([id]) => !removedIds.has(id)))
          : current,
      );
    }
    setRecentlyClosed((current) => pruneClosedTabs(current, nextIds));
    latestWorkspace.current = next;
    setWorkspace(next);
    const document = next.tabs.find((tab) => tab.id === next.active);
    if (navigation)
      navigation.history.navigate(
        {
          ...navigation.history.getState().current.location,
          document,
          destination: undefined,
          statusEvent: document?.kind === 'needs' ? statusEvent : undefined,
        },
        { replace, quiet, title: document ? historyTitle(document) : undefined },
      );
  };
  /** Applies a close update and records every tab removed by it in `recentlyClosed`. */
  const closeWorkspaceTabs = (update: (state: WorkspaceState) => WorkspaceState) => {
    const before = latestWorkspace.current;
    change(update);
    const after = latestWorkspace.current;
    const afterIds = new Set(after.tabs.map((tab) => tab.id));
    const removed = before.tabs.filter((tab) => !afterIds.has(tab.id));
    if (removed.length > 0) {
      setRecentlyClosed((current) => recordClosedTabs(current, removed));
    }
  };
  useEffect(() => {
    rememberWorkspace(threadKey, workspace);
    localStorage.setItem(
      storageKey,
      JSON.stringify(persistableWorkspace(workspace), (key, value) =>
        key === 'location' || key === 'briefOrder' ? undefined : value,
      ),
    );
  }, [threadKey, storageKey, workspace]);
  useEffect(() => {
    const persistable = recentlyClosed.filter((tab) => !isEphemeralTab(tab));
    if (persistable.length === 0) {
      if (localStorage.getItem(recentlyClosedKey) !== null) {
        localStorage.removeItem?.(recentlyClosedKey);
      }
      return;
    }
    localStorage.setItem(
      recentlyClosedKey,
      JSON.stringify(persistable, (key, value) =>
        key === 'location' || key === 'briefOrder' || key === 'pinned' ? undefined : value,
      ),
    );
  }, [recentlyClosedKey, recentlyClosed]);
  const openWorkspaceTab = (tab: WorkspaceTab) => change((state) => openTab(state, tab));
  const [handledStatusEvent, setHandledStatusEvent] = useState(statusEvent);
  if (statusEvent && statusEvent !== handledStatusEvent) {
    setWorkspace(openTab(workspace, { id: 'needs', kind: 'needs' }));
    setHandledStatusEvent(statusEvent);
  }
  const openMilestone = async (threadId: string, id: string) => {
    const version = ++milestoneRequest.current;
    setOpeningMilestone(true);
    try {
      const record = await workflow<ThreadDetails>(threadId, 'details', {
        milestones: 'newest',
        milestone: id,
      });
      if (version !== milestoneRequest.current) return;
      const result = record.milestones.find((result) => result.id === id);
      if (!result) throw new Error(`Result ${id} was not found in thread ${threadId}`);
      setMilestone(result);
    } catch (error) {
      if (version === milestoneRequest.current) fail(error);
    } finally {
      if (version === milestoneRequest.current) setOpeningMilestone(false);
    }
  };
  useEffect(
    () => () => {
      milestoneRequest.current++;
      openFileRequest.current++;
    },
    [],
  );
  const openPlan = (plan: PlanSummary) => {
    openWorkspaceTab({
      id: `plan:${plan.id}`,
      kind: 'plan',
      artifactId: plan.id,
      threadId: plan.threadId,
      artifactKind: plan.kind,
    });
  };
  const openBriefInPlace = (brief: PlanSummary, orderedIds: readonly string[]) => {
    openWorkspaceTab({
      id: 'briefs',
      kind: 'briefs',
      briefId: brief.id,
      briefThreadId: brief.threadId,
      briefOrder: orderedIds,
    });
  };
  const openBriefInNewTab = (brief: PlanSummary) => {
    openWorkspaceTab({
      id: `plan:${brief.id}`,
      kind: 'plan',
      artifactId: brief.id,
      threadId: brief.threadId,
      artifactKind: 'brief',
    });
  };
  const inheritedOpenBrief = useContext(OpenBrief);
  const openBriefHandlerRef = useRef((brief: PlanSummary) => {
    editors.get(latestWorkspace.current.active)?.current?.flushDraft?.();
    if (inheritedOpenBrief) inheritedOpenBrief(brief);
    else {
      reveal();
      openBriefInNewTab(brief);
    }
  });
  useLayoutEffect(() => {
    openBriefHandlerRef.current = (brief: PlanSummary) => {
      editors.get(latestWorkspace.current.active)?.current?.flushDraft?.();
      if (inheritedOpenBrief) inheritedOpenBrief(brief);
      else {
        reveal();
        openBriefInNewTab(brief);
      }
    };
  });
  const openBriefValue = useCallback(
    (brief: PlanSummary) => openBriefHandlerRef.current(brief),
    [],
  );
  /** Pops an in-place brief out into its own tab and resets the Briefs tab back to the list. */
  const moveBriefToNewTab = (brief: Pick<PlanSummary, 'id' | 'threadId'>) => {
    // Flush any debounced source-editor edits before unmounting the inline PlanPane so
    // the new standalone PlanPane reads the latest draft from recovery storage on mount.
    editors.get('briefs')?.current?.flushDraft?.();
    editorChanged('briefs', false);
    const newTab: WorkspaceTab = {
      id: `plan:${brief.id}`,
      kind: 'plan',
      artifactId: brief.id,
      threadId: brief.threadId,
      artifactKind: 'brief',
    };
    change((state) => {
      const resetBriefs = state.tabs.map((item) =>
        item.kind === 'briefs'
          ? { id: item.id, kind: 'briefs' as const, ...(item.pinned ? { pinned: true } : {}) }
          : item,
      );
      return openTab({ ...state, tabs: resetBriefs }, newTab);
    }, true);
  };
  const backToBriefsList = () => {
    editors.get('briefs')?.current?.flushDraft?.();
    editorChanged('briefs', false);
    openWorkspaceTab({ id: 'briefs', kind: 'briefs' });
  };
  /** Switches from a specific standalone brief tab to the main Briefs tab, clearing any stale dirty dot. */
  const goToBriefsTab = (currentTabId: string) => {
    editors.get(currentTabId)?.current?.flushDraft?.();
    editors.get('briefs')?.current?.flushDraft?.();
    editorChanged('briefs', false);
    openWorkspaceTab({ id: 'briefs', kind: 'briefs' });
  };
  /** Flushes any debounced source-editor draft before switching the chat pane to the brief's owner. */
  const openBriefOwner = (ownerId: string, currentTab: WorkspaceTab) => {
    editors.get(currentTab.id)?.current?.flushDraft?.();
    openThreadKeepingBrief(ownerId, currentTab);
  };
  const activeBriefTab =
    activeTab?.kind === 'briefs' && activeTab.briefId
      ? activeTab
      : activeTab?.kind === 'plan' && artifactKind(activeTab) === 'brief'
        ? activeTab
        : undefined;
  const activeBriefId =
    activeBriefTab?.kind === 'briefs'
      ? activeBriefTab.briefId
      : activeBriefTab?.kind === 'plan'
        ? activeBriefTab.artifactId
        : undefined;
  const resolveTabOwner = (tab: WorkspaceTab, plan?: Pick<PlanSummary, 'threadId'>) => {
    const ownerId =
      tab.kind === 'briefs' && tab.briefId
        ? (plan?.threadId ?? tab.briefThreadId ?? thread?.id)
        : tab.kind === 'plan'
          ? (plan?.threadId ?? tab.threadId)
          : 'threadId' in tab
            ? tab.threadId
            : thread?.id;
    const owner =
      (ownerId === thread?.id ? thread : undefined) ??
      threads.find((item) => item.id === ownerId) ??
      plansIndex.index?.threads.find((item) => item.id === ownerId);
    return { ownerId, owner };
  };
  const activeBriefLoaded = activeBriefId
    ? (openPlans.plan(activeBriefId).plan ?? undefined)
    : undefined;
  const activeBriefSummary = activeBriefId ? planSummary(activeBriefId) : undefined;
  const activeBriefMeta = activeBriefId ? artifactMetadata(activeBriefId) : undefined;
  const activePlan =
    activeTab?.kind === 'briefs' && activeTab.briefId
      ? (openPlans.plan(activeTab.briefId).plan ?? undefined)
      : activeTab?.kind === 'plan'
        ? (openPlans.plan(activeTab.artifactId).plan ?? undefined)
        : undefined;
  const activePlanOwner = activeTab
    ? resolveTabOwner(
        activeTab,
        activePlan ??
          (activeTab.kind === 'briefs' && activeTab.briefId
            ? planSummary(activeTab.briefId)
            : activeTab.kind === 'plan'
              ? planSummary(activeTab.artifactId)
              : undefined),
      ).owner
    : undefined;
  // Explicit visibility flag avoids WebKit's stale `:has(:not(:empty))` invalidation
  // when PlanPane or FileEditor portals the view toggle into `.document-view-actions`.
  // A brief's toggle goes in its own bar instead.
  const pdfActions = visible && activeTab?.kind === 'pdf';
  const hasViewActions = Boolean(
    activeTab &&
    (pdfActions ||
      (activeTab.kind === 'new-plan' && !!activePlanOwner) ||
      (activeTab.kind === 'plan' &&
        artifactKind(activeTab) !== 'brief' &&
        !!activePlanOwner &&
        !!activePlan &&
        !activePlan.trashed) ||
      (activeTab.kind === 'file' &&
        (/\.(md|markdown|html?)$/i.test(activeTab.path) || Boolean(activeTab.alternateHost)))),
  );
  const sharedClient = useContext(SharedClient);
  const hostsState = useHostDirectory((hosts) => hosts);
  const activeThreadFileHost = thread ? (fileHost(thread) ?? null) : null;
  const fileTabHost = (tab: Extract<WorkspaceTab, { kind: 'file' }>) =>
    tab.host ? (fileHost({ host: tab.host }) ?? null) : null;
  const activeTabFileHost = activeTab?.kind === 'file' ? fileTabHost(activeTab) : null;
  const activeFileRoutable =
    activeTab?.kind === 'file' &&
    (activeTabFileHost === null || (Boolean(thread) && activeTabFileHost === activeThreadFileHost));
  const activeFileCanShare = activeFileRoutable && !sharedClient;
  const hasDocumentActions = Boolean(hasViewActions || activeFile || activeFileCanShare);
  const shareKeyForTab = (tab: WorkspaceTab): string | undefined => {
    if (sharedClient) return undefined;
    if (tab.kind === 'file') {
      const tabHost = fileTabHost(tab);
      const sameHost = Boolean(thread) && tabHost === activeThreadFileHost;
      return (tabHost === null || sameHost) &&
        artifactShares.canShareArtifact(
          tabHost ?? undefined,
          sameHost ? thread : undefined,
          false,
          capabilities,
          hostsState,
        )
        ? artifactShares.shareTargetKey('file', tab.path, tab.cwd)
        : undefined;
    }
    const isBrief = tab.kind === 'briefs' || (tab.kind === 'plan' && artifactKind(tab) === 'brief');
    const id =
      tab.kind === 'briefs'
        ? thread
          ? tab.briefId
          : undefined
        : tab.kind === 'plan'
          ? tab.artifactId
          : undefined;
    const meta = id ? artifactMetadata(id) : undefined;
    const doc = id ? (isBrief ? meta : openPlans.plan(id).plan) : undefined;
    if (!doc || doc.trashed || meta?.trashed || doc.kind !== (isBrief ? 'brief' : 'plan'))
      return undefined;
    const { owner } = resolveTabOwner(tab, meta ?? doc);
    return artifactShares.canShareArtifact(
      isBrief ? (doc.host ?? owner?.host) : owner?.host,
      owner,
      true,
      capabilities,
      hostsState,
    )
      ? artifactShares.shareTargetKey(doc.kind, doc.id)
      : undefined;
  };
  const activeShareKey = visible && activeTab ? (shareKeyForTab(activeTab) ?? null) : null;
  useEffect(() => artifactShares.setActiveShareKey(activeShareKey), [activeShareKey]);
  useEffect(() => () => artifactShares.setActiveShareKey(null), []);
  const shareTabClicked = (tab: WorkspaceTab) => {
    const key = shareKeyForTab(tab);
    if (!key) return;
    if (!visible) reveal();
    if (latestWorkspace.current.active !== tab.id)
      change((state) => ({ ...state, active: tab.id }));
    artifactShares.requestShareOpen(key);
  };
  // Automatically mark a brief read only once its body is loaded at the current revision and visible.
  useEffect(() => {
    if (!visible || !activeBriefLoaded || activeBriefLoaded.kind !== 'brief') return;
    if (activeBriefSummary && activeBriefSummary.revision > activeBriefLoaded.revision) return;
    const baseTarget =
      activeBriefSummary && activeBriefSummary.revision === activeBriefLoaded.revision
        ? activeBriefSummary
        : activeBriefLoaded;
    const host =
      baseTarget.host ??
      threads.find((item) => item.id === baseTarget.threadId)?.host ??
      plansIndex.index?.threads.find((item) => item.id === baseTarget.threadId)?.host;
    const target = host ? { ...baseTarget, host } : baseTarget;
    if (!briefUnread(target)) return;
    void setBriefState(target, { unread: false }).catch(fail);
  }, [visible, activeBriefLoaded, activeBriefSummary, threads, plansIndex.index?.threads, fail]);
  /**
   * Ordered sibling briefs for cycling: uses the tab's originating Briefs list
   * order when opened from the list, otherwise every brief in the same archive
   * bucket newest first.
   */
  const briefSeriesFor = (brief: PlanSummary, briefOrder?: readonly string[]): PlanSummary[] => {
    const allBriefs = plansIndex.index?.plans.filter((item) => item.kind === 'brief') ?? [];
    const byId = new Map<string, PlanSummary>(allBriefs.map((item) => [item.id, item]));
    if (!byId.has(brief.id)) byId.set(brief.id, brief);
    if (briefOrder && briefOrder.includes(brief.id)) {
      const ordered: PlanSummary[] = [];
      for (const id of briefOrder) {
        const entry = byId.get(id);
        if (entry) ordered.push(entry);
      }
      if (ordered.length > 0) return ordered;
    }
    const archived = briefArchived(brief);
    const sameBucket = [...byId.values()].filter(
      (item) => item.id === brief.id || briefArchived(item) === archived,
    );
    return sameBucket.sort((a, b) => {
      const diff = (Date.parse(b.at) || 0) - (Date.parse(a.at) || 0);
      return diff || b.at.localeCompare(a.at) || a.id.localeCompare(b.id);
    });
  };
  const activeBriefOrder = activeTab?.kind === 'briefs' ? activeTab.briefOrder : undefined;
  const activeIsBriefView = Boolean(
    activeTab &&
    (activeTab.kind === 'briefs' ||
      (activeTab.kind === 'plan' && artifactKind(activeTab) === 'brief')),
  );
  // Proactively warm adjacent cold briefs (i+1, i-1, i+2) and top unread/newest
  // briefs in the background so cycling hits memory in 0 ms.
  const briefPrefetchTargets = useMemo(() => {
    void briefStateVersion;
    const targets: PlanSummary[] = [];
    const allPlans = plansIndex.index?.plans;
    if (!visible || !allPlans || !activeIsBriefView) return targets;
    const seen = new Set<string>();
    const addCandidate = (item: PlanSummary | undefined) => {
      if (!item || item.kind !== 'brief' || item.trashed || seen.has(item.id)) return;
      seen.add(item.id);
      targets.push(item);
    };
    const allBriefs = allPlans.filter((item) => item.kind === 'brief');
    if (activeTab?.kind === 'briefs' && activeTab.briefId) {
      seen.add(activeTab.briefId);
      if (activeBriefMeta?.kind === 'brief') {
        const byId = new Map<string, PlanSummary>(allBriefs.map((item) => [item.id, item]));
        if (!byId.has(activeBriefMeta.id)) byId.set(activeBriefMeta.id, activeBriefMeta);
        let series: PlanSummary[] = [];
        if (activeBriefOrder && activeBriefOrder.includes(activeBriefMeta.id)) {
          for (const id of activeBriefOrder) {
            const entry = byId.get(id);
            if (entry) series.push(entry);
          }
        }
        if (series.length === 0) {
          const archived = briefArchived(activeBriefMeta);
          series = [...byId.values()]
            .filter((item) => item.id === activeBriefMeta.id || briefArchived(item) === archived)
            .sort((a, b) => {
              const diff = (Date.parse(b.at) || 0) - (Date.parse(a.at) || 0);
              return diff || b.at.localeCompare(a.at) || a.id.localeCompare(b.id);
            });
        }
        const index = series.findIndex((item) => item.id === activeBriefMeta.id);
        if (index >= 0) {
          addCandidate(series[index + 1]);
          addCandidate(series[index - 1]);
          addCandidate(series[index + 2]);
        }
      }
    } else if (activeTab?.kind === 'plan') {
      seen.add(activeTab.artifactId);
    }
    const activeBriefs = allBriefs
      .filter((item) => !item.trashed && !briefArchived(item))
      .sort((a, b) => {
        const diff = (Date.parse(b.at) || 0) - (Date.parse(a.at) || 0);
        return diff || b.at.localeCompare(a.at) || a.id.localeCompare(b.id);
      });
    let topAdded = 0;
    for (const item of activeBriefs) {
      if (!briefUnread(item)) continue;
      if (topAdded >= 3) break;
      const before = targets.length;
      addCandidate(item);
      if (targets.length > before) topAdded++;
    }
    for (const item of activeBriefs) {
      if (topAdded >= 3) break;
      const before = targets.length;
      addCandidate(item);
      if (targets.length > before) topAdded++;
    }
    return targets;
  }, [
    visible,
    plansIndex.index,
    activeIsBriefView,
    activeTab,
    activeBriefMeta,
    activeBriefOrder,
    briefStateVersion,
  ]);
  const warmPrefetchSource = useId();
  const warmPrefetchActiveRef = useRef(false);
  const briefPrefetchKey = briefPrefetchTargets
    .map((item) => `${item.id}:${item.revision}:${item.threadId}`)
    .join('\n');
  const runBriefPrefetch = useEffectEvent(() => {
    if (!briefPrefetchTargets.length) return;
    warmPrefetchActiveRef.current = true;
    prefetchBriefs(
      briefPrefetchTargets.map((item) => ({
        id: item.id,
        revision: item.revision,
        threadId: item.threadId,
      })),
      warmPrefetchSource,
    );
  });
  useEffect(() => {
    if (!briefPrefetchKey) {
      if (warmPrefetchActiveRef.current) {
        warmPrefetchActiveRef.current = false;
        cancelPrefetchSource(warmPrefetchSource);
      }
      return;
    }
    runBriefPrefetch();
  }, [briefPrefetchKey, warmPrefetchSource]);
  useEffect(
    () => () => {
      if (warmPrefetchActiveRef.current) {
        warmPrefetchActiveRef.current = false;
        cancelPrefetchSource(warmPrefetchSource);
      }
    },
    [warmPrefetchSource],
  );
  /** Steps to a neighboring brief in place inside the main Briefs tab without stacking history. */
  const stepBrief = (
    target: PlanSummary,
    currentTab: Extract<WorkspaceTab, { kind: 'briefs' }>,
    nextOrder = currentTab.briefOrder,
  ) => {
    editors.get(currentTab.id)?.current?.flushDraft?.();
    editorChanged(currentTab.id, false);
    const nextTab: WorkspaceTab = {
      id: currentTab.id,
      kind: 'briefs',
      briefId: target.id,
      briefThreadId: target.threadId,
      ...(nextOrder ? { briefOrder: nextOrder } : {}),
    };
    change((state) => openTab(state, nextTab), true);
  };
  // Keyboard cycling (`[` previous / `]` next) is scoped strictly to the main
  // Briefs tab when reading in-place and no modal, menu, or text editor has focus.
  const handleBriefKey = useEffectEvent((event: KeyboardEvent) => {
    if (
      !visible ||
      !activeBriefTab ||
      activeBriefTab.kind !== 'briefs' ||
      !activeBriefMeta ||
      activeBriefMeta.kind !== 'brief'
    )
      return;
    if (event.defaultPrevented || event.metaKey || event.ctrlKey || imeKey(event)) return;
    if (event.key !== '[' && event.key !== ']') return;
    const doc = window.document;
    if (doc.querySelector('dialog[open], [aria-modal="true"], [role="dialog"], [role="menu"]'))
      return;
    const target = event.target instanceof HTMLElement ? event.target : null;
    if (
      target &&
      (target.closest('input, textarea, select, [contenteditable="true"], .cm-editor') ||
        target.isContentEditable)
    )
      return;
    const active = doc.activeElement;
    if (
      active instanceof HTMLElement &&
      active !== doc.body &&
      active !== doc.documentElement &&
      pane.current &&
      !pane.current.contains(active)
    )
      return;
    const series = briefSeriesFor(activeBriefMeta, activeBriefTab.briefOrder);
    const index = series.findIndex((item) => item.id === activeBriefMeta.id);
    const neighbor =
      event.key === '['
        ? index > 0
          ? series[index - 1]
          : undefined
        : index >= 0 && index < series.length - 1
          ? series[index + 1]
          : undefined;
    if (!neighbor) return;
    event.preventDefault();
    stepBrief(neighbor, activeBriefTab);
  });
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => handleBriefKey(event);
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);
  // Text selected in a rendered document quotes into this thread's message box.
  const submitting = useSubmitting(thread?.id ?? '');
  const launchIsCommitted = useLaunchCommitted();
  const quoteTarget: QuoteTarget | undefined = thread && {
    threadId: thread.id,
    locked: submitting || !launchIsCommitted,
  };
  const referenceBrief =
    thread && quoteTarget && !quoteTarget.locked
      ? (brief: Pick<PlanSummary, 'id' | 'title'>) => {
          // Commit the chat reveal synchronously so React removes `inert` from the
          // conversation pane before MentionTextarea focuses the composer for an undoable insert.
          if (revealChat) flushSync(() => revealChat());
          insertInMessage(thread.id, briefMentionToken(brief));
        }
      : undefined;
  /** Opens the file `reference` names from `cwd` on `machine`'s host, or this machine's for `null`. */
  const openFileTab = async (
    reference: FileReference,
    cwd: string,
    machine: Pick<Thread, 'host'> | null,
    alternateHost?: AlternateHost,
  ) => {
    const tabHost = fileArgs(cwd, machine).host ?? null;
    const existing = findOpenFileTab(latestWorkspace.current.tabs, reference.path, cwd, tabHost);
    const revalidatingExisting = !!existing;
    if (existing) {
      reveal();
      setOpening(false);
      if (existing.kind === 'file') {
        const alternate =
          alternateHost ?? getAlternateHost(tabHost, existing.path) ?? existing.alternateHost;
        openWorkspaceTab({
          ...existing,
          ...(reference.location
            ? {
                location: {
                  ...reference.location,
                  request: nextLocationRequest(existing.location?.request),
                },
              }
            : {}),
          ...(alternate ? { alternateHost: alternate } : {}),
        });
      } else {
        openWorkspaceTab(existing);
      }
    }

    const version = ++openFileRequest.current;
    if (!revalidatingExisting) {
      reveal();
      setOpening(true);
    }
    const startMove = navigation?.history.getMove();
    try {
      const preview = await fetchFilePreview(reference.path, cwd, machine, readCapabilities);
      if (version !== openFileRequest.current || startMove !== navigation?.history.getMove())
        return;
      const resolvedPath = preview.kind === 'text' ? preview.document.path : preview.path;
      const alternate = alternateHost ?? getAlternateHost(tabHost, resolvedPath);
      const nextTab = fileTab(
        preview,
        cwd,
        reference.location && { ...reference.location, request: nextLocationRequest() },
        tabHost,
        alternate,
      );
      if (revalidatingExisting) {
        const sameTab = nextTab.id === existing.id;
        if (sameTab && nextTab.kind === existing.kind) {
          if (existing.kind === 'file') {
            if (!failedTabs.current.has(existing.id)) return;
            setReopenNonce((counts) => ({
              ...counts,
              [nextTab.id]: (counts[nextTab.id] ?? 0) + 1,
            }));
            return;
          }
          if (existing.kind === 'pdf') {
            const nextRevision = nextTab.kind === 'pdf' ? nextTab.revision : undefined;
            const changed =
              Boolean(nextRevision) &&
              Boolean(existing.revision) &&
              existing.revision !== nextRevision;
            if (!failedTabs.current.has(existing.id) && !changed) {
              if (!existing.revision && nextRevision) {
                change((state) => openTab(state, nextTab), true);
              }
              return;
            }
            setReopenNonce((counts) => ({
              ...counts,
              [nextTab.id]: (counts[nextTab.id] ?? 0) + 1,
            }));
            change((state) => openTab(state, nextTab), true);
            return;
          }
          if (existing.kind === 'image') {
            setReopenNonce((counts) => ({
              ...counts,
              [nextTab.id]: (counts[nextTab.id] ?? 0) + 1,
            }));
            return;
          }
          if (nextTab.kind === 'external' && nextTab.reason === existing.reason) return;
        } else if (
          (nextTab.kind === 'image' || failedTabs.current.has(nextTab.id)) &&
          latestWorkspace.current.tabs.some(
            (tab) => tab.id === nextTab.id && tab.kind === nextTab.kind,
          )
        ) {
          setReopenNonce((counts) => ({
            ...counts,
            [nextTab.id]: (counts[nextTab.id] ?? 0) + 1,
          }));
        }
        change((state) => openTab(state, nextTab), true);
      } else openWorkspaceTab(nextTab);
    } catch (error) {
      if (version !== openFileRequest.current || startMove !== navigation?.history.getMove())
        return;
      throw error;
    } finally {
      if (version === openFileRequest.current) setOpening(false);
    }
  };
  /** Opens a plan, or a file at `path` from `cwd` on `machine`'s host: by default the workspace
   * of `owner`, the selected thread. A file tab passes its own folder and host, so its links open
   * whichever thread is selected, or none. */
  const view = async (
    path: string,
    owner = thread,
    cwd = owner && workspacePath(owner),
    machine: Pick<Thread, 'host'> | undefined = owner,
  ) => {
    if (!path) return;
    if (path.startsWith('artifact:') || path.startsWith('brief:')) {
      const brief = path.startsWith('brief:');
      const id = path.slice((brief ? 'brief:' : 'artifact:').length);
      const summary = knownPlans.find((plan) => plan.id === id) ?? planSummary(id);
      const threadId = summary?.threadId ?? owner?.id;
      if (!threadId) return;
      const artifactKind = summary?.kind ?? (brief ? 'brief' : undefined);
      reveal();
      openWorkspaceTab({
        id: `plan:${id}`,
        kind: 'plan',
        artifactId: id,
        threadId,
        ...(artifactKind ? { artifactKind } : {}),
      });
    } else {
      const reference = fileReference(path);
      if (!reference) throw new Error(`Not a local file: ${path}`);
      const resolvedCwd =
        cwd ||
        (isLocalAbsolutePath(reference.path) || isWindowsFileUrlPath(reference.path)
          ? parentDirectory(reference.path)
          : '');
      if (!resolvedCwd) return;
      await openFileTab(reference, resolvedCwd, machine ?? null);
    }
  };
  /** The files a Needs-you card or Daily item links to: from the workspace of the thread that
   * wrote it, or this pane's thread's when that thread is not here. */
  const filesOf = (threadId: string | undefined) =>
    linkFiles(
      liveThreads?.get() ?? threads,
      thread,
      threadId,
      (path, owner) => void view(path, owner).catch(fail),
    );
  const openDocument = useEffectEvent(({ document, threadId }: WorkspaceDocumentRequest) => {
    if (threadId === thread?.id)
      void view(document, thread).catch((error: unknown) => {
        if (threadId) void report(error, threadId);
        else fail(error);
      });
  });
  const runOpenMachineFile = ({
    path,
    host,
    location,
    threadId,
    alternateHost,
  }: MachineFileRequest) => {
    const directory = parentDirectory(path) || '/';
    void openFileTab(
      { path, location },
      directory,
      host === null ? null : { host },
      alternateHost,
    ).catch((error: unknown) => {
      // The link that asked is its thread's; a file it found that does not open is too.
      if (threadId) void report(error, threadId);
      else fail(error);
    });
  };
  const openMachineFile = useEffectEvent(runOpenMachineFile);
  const openBrowserUrl = useEffectEvent(({ url, ephemeralTag }: WorkspaceBrowserRequest) => {
    if (!pages || !url) return false;
    reveal();
    const existing = workspace.tabs.find((item) => item.kind === 'browser' && item.url === url);
    if (existing) {
      openWorkspaceTab(existing);
      return true;
    }
    const created = browserTab(url, ephemeralTag);
    if (ephemeralTag) registerTaggedBrowserTab(ephemeralTag, threadKey, created.id);
    openWorkspaceTab(created);
    return true;
  });
  const closeBrowserTag = useEffectEvent(({ ids, handled }: WorkspaceBrowserCloseTagRequest) => {
    const present = ids.filter((id) =>
      latestWorkspace.current.tabs.some((tab) => tab.kind === 'browser' && tab.id === id),
    );
    if (present.length === 0) return;
    for (const id of present) handled.add(id);
    change((state) => present.reduce((acc, id) => closeTab(acc, id), state));
  });
  /** Shows a chat link's PR in this thread's PRs tab; whether this pane can. */
  const openPr = useEffectEvent(({ url, threadId }: ThreadPrRequest) => {
    if (threadId !== thread?.id || !capabilities.includes('thread_prs')) return false;
    setPrRequest((last) => ({ url, id: (last?.id ?? 0) + 1 }));
    reveal();
    openWorkspaceTab({ id: 'thread-prs', kind: 'thread-prs' });
    return true;
  });
  const updateAlternateHost = useEffectEvent(
    ({ host: targetHost, path: targetPath, alternateHost }: FileAlternateHostUpdate) => {
      const state = latestWorkspace.current;
      let changed = false;
      const tabs = state.tabs.map((tab) => {
        if (tab.kind !== 'file' || tab.host !== targetHost || tab.path !== targetPath) return tab;
        if (
          tab.alternateHost?.host === alternateHost?.host &&
          tab.alternateHost?.path === alternateHost?.path
        )
          return tab;
        changed = true;
        return { ...tab, alternateHost };
      });
      if (!changed) return;
      const next = { ...state, tabs };
      latestWorkspace.current = next;
      setWorkspace(next);
      const current = navigation?.history.getState().current.location;
      const patched = current?.document && tabs.find((tab) => tab.id === current.document?.id);
      if (navigation && current && patched) {
        navigation.history.amend({ ...current, document: patched });
      }
    },
  );
  const openReaderLinkRef = useRef((path: string) => {
    void view(path, thread).catch(fail);
  });
  useLayoutEffect(() => {
    openReaderLinkRef.current = (path: string) => {
      void view(path, thread).catch(fail);
    };
  });
  const stableOpenReaderLink = useCallback((path: string) => openReaderLinkRef.current(path), []);
  const openReaderDocument = useEffectEvent((doc: ReaderDocument) => {
    if (doc.threadId !== thread?.id) return;
    reveal();
    openWorkspaceTab({
      id: `reader:${doc.threadId}:${doc.itemId}`,
      kind: 'reader',
      threadId: doc.threadId,
      itemId: doc.itemId,
      title: doc.title,
      recipientId: doc.recipientId,
      at: doc.at,
    });
  });
  const savedBriefs = useSavedReaderBriefs();
  const replaceSavedReaders = useEffectEvent(() => {
    const onDestination = Boolean(navigation?.history.getState().current.location.destination);
    for (const tab of latestWorkspace.current.tabs) {
      if (tab.kind !== 'reader' || tab.threadId !== thread?.id) continue;
      const brief = savedBriefs.get(readerKey(tab.threadId, tab.itemId));
      if (!brief) continue;
      const savedTab: WorkspaceTab = {
        id: `plan:${brief.id}`,
        kind: 'plan',
        artifactId: brief.id,
        threadId: brief.threadId,
        artifactKind: 'brief',
      };
      if (visible && !onDestination && latestWorkspace.current.active === tab.id) {
        change((state) => replaceTab(state, tab.id, savedTab), true);
      } else {
        const next = settled(replaceTab(latestWorkspace.current, tab.id, savedTab));
        latestWorkspace.current = next;
        setWorkspace(next);
      }
    }
  });
  useEffect(() => replaceSavedReaders(), [workspace.tabs, thread?.id, savedBriefs]);
  useEffect(() => {
    const open = (event: Event) =>
      openDocument((event as CustomEvent<WorkspaceDocumentRequest>).detail);
    const openOnMachine = (event: Event) =>
      openMachineFile((event as CustomEvent<MachineFileRequest>).detail);
    const openBrowser = (event: Event) => {
      if (openBrowserUrl((event as CustomEvent<WorkspaceBrowserRequest>).detail)) {
        event.preventDefault();
      }
    };
    const closeBrowserByTag = (event: Event) =>
      closeBrowserTag((event as CustomEvent<WorkspaceBrowserCloseTagRequest>).detail);
    // Taking the request tells the link not to open GitHub (`openThreadPr`).
    const openThreadPr = (event: Event) => {
      if (openPr((event as CustomEvent<ThreadPrRequest>).detail)) event.preventDefault();
    };
    const onAlternate = (event: Event) =>
      updateAlternateHost((event as CustomEvent<FileAlternateHostUpdate>).detail);
    const openReader = (event: Event) =>
      openReaderDocument((event as CustomEvent<ReaderDocument>).detail);
    window.addEventListener(OPEN_WORKSPACE_DOCUMENT, open);
    window.addEventListener(OPEN_MACHINE_FILE, openOnMachine);
    window.addEventListener(OPEN_WORKSPACE_BROWSER, openBrowser);
    window.addEventListener(CLOSE_WORKSPACE_BROWSER_TAG, closeBrowserByTag);
    window.addEventListener(OPEN_THREAD_PR, openThreadPr);
    window.addEventListener(FILE_ALTERNATE_HOST, onAlternate);
    window.addEventListener(OPEN_READER_DOCUMENT, openReader);
    return () => {
      window.removeEventListener(OPEN_WORKSPACE_DOCUMENT, open);
      window.removeEventListener(OPEN_MACHINE_FILE, openOnMachine);
      window.removeEventListener(OPEN_WORKSPACE_BROWSER, openBrowser);
      window.removeEventListener(CLOSE_WORKSPACE_BROWSER_TAG, closeBrowserByTag);
      window.removeEventListener(OPEN_THREAD_PR, openThreadPr);
      window.removeEventListener(FILE_ALTERNATE_HOST, onAlternate);
      window.removeEventListener(OPEN_READER_DOCUMENT, openReader);
    };
  }, []);
  // The native picker browses this Mac; a thread elsewhere reads on its host.
  const remoteHost = isLocal(thread) ? '' : hostName(thread);
  const pickerHint = remoteHost
    ? `Files open on ${remoteHost}; use Search files or a path in the thread`
    : undefined;
  // The system's file picker is open: asked for again, it stays the one.
  const picking = useRef(false);
  const openFile = async () => {
    if (remoteHost || picking.current) return;
    picking.current = true;
    let path: string | null;
    try {
      path = await openFileDialog({
        multiple: false,
        defaultPath: thread?.cwd,
        title: 'Open file',
      });
    } finally {
      picking.current = false;
    }
    if (path) await view(path, thread, path.slice(0, path.lastIndexOf('/')) || '/');
  };
  /** Open file…, on the empty pane or in the workspace menu. */
  const openFileClicked = () => {
    void openFile().catch(fail);
  };
  /** Whether the pane shows the view `kind`. */
  const viewShows = useEffectEvent(
    (kind: View['kind']) => visible && latestWorkspace.current.active === kind,
  );
  const presentView = useEffectEvent((kind: View['kind']) => {
    reveal();
    openWorkspaceTab({ id: kind, kind });
  });
  /** Shows the view `kind`; whether that changed anything: one already showing is not. */
  const openView = useEffectEvent((kind: View['kind']) => {
    if (viewShows(kind)) return false;
    presentView(kind);
    return true;
  });
  /**
   * Runs a view, Search files or Open file as the menu or a key asks
   * (`openPlace`): counted only where it was not showing already. Whether
   * the pane took it: Search files and Open file need a thread, and Open
   * file one on this Mac.
   */
  const placeAction = useEffectEvent((action: string, asked: KeyboardEvent | 'menu') => {
    const view = views.find((view) => view.action === action);
    if (view?.action) {
      openCounted(view.action, asked, viewShows(view.kind), () => presentView(view.kind));
      return true;
    }
    if (!thread) return false;
    if (action === 'quick_open') {
      openCounted('quick_open', asked, filePicker, () => {
        reveal();
        setFilePicker(true);
      });
      return true;
    }
    // A remote host's files open through Search files or a path instead.
    if (action === 'open_file' && !remoteHost) {
      openCounted('open_file', asked, picking.current, () => void openFile().catch(fail));
      return true;
    }
    return false;
  });
  const toggleTabSearch = useEffectEvent(() => {
    if (tabSearchOpen) {
      setTabSearchOpen(false);
      return;
    }
    setStripOverflowAt(undefined);
    syncTabSearchAnchor();
    if (!visible) reveal();
    setTabSearchOpen(true);
  });
  /** Whether there was a tab to keep, and so a command that ran. */
  const closeOtherActiveTabs = useEffectEvent((): boolean => {
    if (!thread || !latestWorkspace.current.active) return false;
    closeOtherTabsClicked(latestWorkspace.current.active);
    return true;
  });
  /** Runs Save or Close tab, of the menu or a shortcut; whether it ran, for its report. */
  const fileAction = useEffectEvent((action: string): boolean => {
    if (!thread) return false;
    if (action === 'close') {
      if (!latestWorkspace.current.active) return false;
      closeWorkspaceTabs((state) => closeTab(state, state.active));
      return true;
    }
    if (action === 'save') {
      return editors.get(workspace.active)?.current?.save() ?? false;
    }
    return false;
  });
  const dailyRequest = useEffectEvent((request: OpenDaily) => {
    reveal();
    openWorkspaceTab({ id: 'daily', kind: 'daily' });
    setFocusDaily({ ...request });
  });
  useEffect(() => {
    const opened = (event: Event) => dailyRequest((event as CustomEvent<OpenDaily>).detail);
    window.addEventListener(OPEN_DAILY, opened);
    return () => window.removeEventListener(OPEN_DAILY, opened);
  }, []);
  useEffect(() => {
    const opened = (event: Event) => {
      const kind = (event as CustomEvent<string>).detail;
      const view = views.find((view) => view.kind === (kind === 'status' ? 'needs' : kind));
      if (view) openView(view.kind);
    };
    window.addEventListener(OPEN_WORKSPACE_VIEW, opened);
    return () => window.removeEventListener(OPEN_WORKSPACE_VIEW, opened);
  }, [views]);
  /** Toggles the n-th tab (1–9) in `.workspace-header`, counting the leading chat tab in takeover mode. */
  const goToTab = useEffectEvent((n: number, event: KeyboardEvent): boolean => {
    if (hasOpenDialog()) return false;
    const onDestination = !!destination?.location.destination;
    const open = orderedTabs.filter((tab) => !(tab.id in closingTabs));
    if (takeover) {
      if (n === 1) {
        if (!showChat) return false;
        if (event.repeat) {
          event.preventDefault();
          return false;
        }
        return openPlace(event, !visible && !onDestination, () => {
          editors.get(latestWorkspace.current.active)?.current?.flushDraft?.();
          showChat();
        });
      }
      const tab = open[n - 2];
      if (!tab) return false;
      if (event.repeat) {
        event.preventDefault();
        return false;
      }
      if (visible && !onDestination && workspace.active === tab.id) {
        event.preventDefault();
        editors.get(latestWorkspace.current.active)?.current?.flushDraft?.();
        showChat?.();
        return true;
      }
      event.preventDefault();
      if (!visible || onDestination) reveal(true);
      change((state) => ({ ...state, active: tab.id }));
      return true;
    }
    const tab = open[n - 1];
    if (!tab) return false;
    if (event.repeat) {
      event.preventDefault();
      return false;
    }
    if (visible && !onDestination && workspace.active === tab.id) {
      event.preventDefault();
      editors.get(latestWorkspace.current.active)?.current?.flushDraft?.();
      hide?.();
      return true;
    }
    event.preventDefault();
    if (!visible || onDestination) reveal(true);
    change((state) => ({ ...state, active: tab.id }));
    return true;
  });
  /** Switches to the previous or next tab in `.workspace-header`, wrapping around and counting the leading chat tab in takeover mode. */
  const stepTab = useEffectEvent((delta: -1 | 1, event: KeyboardEvent): boolean => {
    const onDestination = !!destination?.location.destination;
    const open = orderedTabs.filter((tab) => !(tab.id in closingTabs));
    if (takeover && showChat) {
      if (open.length === 0) return false;
      const total = open.length + 1;
      const activeIndex = !visible ? 0 : open.findIndex((tab) => tab.id === workspace.active) + 1;
      const nextIndex = (activeIndex + delta + total) % total;
      event.preventDefault();
      if (nextIndex === 0) {
        if (visible || onDestination) showChat();
        return true;
      }
      const target = open[nextIndex - 1];
      if (!visible || onDestination) reveal();
      change((state) => ({ ...state, active: target.id }));
      return true;
    }
    if (open.length === 0) return false;
    const index = open.findIndex((tab) => tab.id === workspace.active);
    if (open.length === 1 && visible && !onDestination && index === 0) return false;
    const nextIndex =
      index < 0 ? (delta > 0 ? 0 : open.length - 1) : (index + delta + open.length) % open.length;
    const target = open[nextIndex];
    event.preventDefault();
    if (!visible || onDestination) reveal();
    change((state) => ({ ...state, active: target.id }));
    return true;
  });
  useEffect(() => {
    const listener = listen<string>('river-pilot-file-action', ({ payload }) => {
      // The menu names a view by its shortcut action and a file action by its own word.
      const command =
        views.find((view) => view.action === payload)?.action ??
        fileActions.find(([, name]) => name === payload)?.[0];
      if (!command || placeAction(command, 'menu')) return;
      // Save or Close tab, reported where it ran.
      if (fileAction(payload)) trackCommand(command, 'menu');
    });
    const key = (event: KeyboardEvent) => {
      if (event.defaultPrevented || imeKey(event) || window.document.querySelector('dialog[open]'))
        return;
      const hit = resolve(config, event);
      // The workspace's own commands, reported here, where they run: one
      // that changed nothing (no such tab, a held key) is not.
      const ran = (action: KeyAction) => trackCommand(action, ranVia(event));
      if (hit?.action === 'go_to_tab' && hit.n >= 1) {
        if (goToTab(hit.n, event)) ran(hit.action);
        return;
      }
      if (hit?.action === 'previous_tab') {
        if (stepTab(-1, event)) ran(hit.action);
        return;
      }
      if (hit?.action === 'next_tab') {
        if (stepTab(1, event)) ran(hit.action);
        return;
      }
      if (hit?.action === 'search_tabs') {
        event.preventDefault();
        ran(hit.action);
        toggleTabSearch();
        return;
      }
      if (hit?.action === 'close_other_tabs') {
        event.preventDefault();
        if (closeOtherActiveTabs()) ran(hit.action);
        return;
      }
      const view = hit && views.find((view) => view.action === hit.action);
      if (view?.action) {
        placeAction(view.action, event);
        return;
      }
      const action = fileActions.find(([key]) => pressed(config, key, event));
      if (action && !placeAction(action[0], event)) {
        event.preventDefault();
        if (fileAction(action[1])) ran(action[0]);
      }
    };
    window.addEventListener('keydown', key);
    return () => {
      void listener.then((stop) => stop());
      window.removeEventListener('keydown', key);
    };
  }, [config, views]);
  const [documentRequest, setDocumentRequest] = useState(0);
  const [handledRequest, setHandledRequest] = useState(0);
  const requestDocument = useEffectEvent(() => setDocumentRequest((request) => request + 1));
  const threadId = thread?.id;
  const shownThread = useRef(threadId);
  useLayoutEffect(() => {
    shownThread.current = threadId;
  }, [threadId]);
  useEffect(() => {
    let active = true;
    const listener = listen<string>('river-pilot-open-document', ({ payload }) => {
      if (active && payload === shownThread.current) requestDocument();
    });
    return () => {
      active = false;
      void listener.then((stop) => stop());
    };
  }, []);
  const document = thread?.document ?? '';
  // Whether a request on screen asked for the thread's document (`ui open_document` while the
  // thread shows), which shows the pane. Otherwise it is the thread's own as it opens, such as
  // one its agent opened while it was off screen: it comes in front without showing the pane.
  const asked = documentRequest !== handledRequest;
  const destinationDoc = destination?.location.document;
  // Jumping from a brief to its generating thread must keep the brief open even if the
  // destination thread had an older pending `thread.document` from off-screen agent activity.
  const keepingBrief =
    !asked &&
    !!destinationDoc &&
    ((destinationDoc.kind === 'briefs' && !!destinationDoc.briefId) ||
      (destinationDoc.kind === 'plan' && destinationDoc.artifactKind === 'brief'));
  if (keepingBrief && document && document !== workspace.document) {
    // Consume the suppressed off-screen document so returning to the Briefs list
    // later does not let that stale document hijack the workspace.
    setWorkspace({ ...workspace, document });
  }
  const pendingDocument =
    !keepingBrief &&
    !!document &&
    (document !== workspace.document || documentRequest !== handledRequest);
  const builtIn = views.find((view) => view.kind === (document === 'status' ? 'needs' : document));
  const requestedTab = useMemo<WorkspaceTab | undefined>(
    () =>
      builtIn
        ? { id: builtIn.kind, kind: builtIn.kind }
        : threadId && document.startsWith('artifact:')
          ? {
              id: `plan:${document.slice('artifact:'.length)}`,
              kind: 'plan',
              artifactId: document.slice('artifact:'.length),
              threadId,
            }
          : undefined,
    [builtIn, document, threadId],
  );
  if (
    pendingDocument &&
    requestedTab &&
    (!navigation ||
      (!destination?.location.destination &&
        destination?.location.document?.id === requestedTab.id))
  ) {
    setWorkspace({ ...openTab(workspace, requestedTab), document });
    setHandledRequest(documentRequest);
  }
  // A thread's pull requests are the sidebar's Pull requests page, not a view here: a request
  // for them, from an agent or an older window's saved state, opens that page.
  const pullRequests = pendingDocument && document === 'prs';
  if (pullRequests && (!navigation || destination?.location.destination === 'prs')) {
    setWorkspace({ ...workspace, document });
    setHandledRequest(documentRequest);
  }
  useLayoutEffect(() => {
    if (pullRequests && navigation)
      navigation.history.navigate({
        ...navigation.history.getState().current.location,
        destination: 'prs',
      });
  }, [pullRequests, navigation]);
  const shownWith = useRef({ threadId, document });
  useLayoutEffect(() => {
    if (shownWith.current.threadId !== threadId) shownWith.current = { threadId, document };
  }, [threadId, document]);
  useLayoutEffect(() => {
    if (pendingDocument && requestedTab && navigation) {
      const restoring =
        shownWith.current.threadId === threadId && shownWith.current.document === document;
      navigation.history.navigate(
        {
          ...navigation.history.getState().current.location,
          document: requestedTab,
          destination: undefined,
        },
        { replace: documentRequest === 0 && restoring, quiet: !asked },
      );
    }
  }, [pendingDocument, requestedTab, navigation, documentRequest, threadId, document, asked]);
  const receivedDocument = useEffectEvent(
    (preview: FilePreview, document: string, request: number) => {
      if (!thread) return;
      const location = fileReference(document)?.location;
      const nextTab = fileTab(
        preview,
        workspacePath(thread),
        location && { ...location, request: nextLocationRequest() },
        fileArgs(workspacePath(thread), thread).host ?? null,
      );
      if (nextTab.kind === 'pdf') {
        const existing = latestWorkspace.current.tabs.find((item) => item.id === nextTab.id);
        const changed =
          existing?.kind === 'pdf' &&
          Boolean(existing.revision) &&
          Boolean(nextTab.revision) &&
          existing.revision !== nextTab.revision;
        if (changed || failedTabs.current.has(nextTab.id)) {
          setReopenNonce((counts) => ({
            ...counts,
            [nextTab.id]: (counts[nextTab.id] ?? 0) + 1,
          }));
        }
      }
      change(
        (state) => ({
          ...openTab(state, nextTab),
          document,
        }),
        false,
        request === handledRequest,
      );
      setHandledRequest(request);
    },
  );
  const finishDocument = useEffectEvent((document: string, request: number, error?: unknown) => {
    setWorkspace((state) => ({ ...state, document }));
    setHandledRequest(request);
    if (!error) return;
    // A document the agent asked to open (`ui open_document`) failed: the
    // agent can fix that, the user can't.
    if (request !== 0 && thread) void report(error, thread.id);
    else fail(error);
  });
  const cwd = thread && workspacePath(thread);
  const fileDocument = !builtIn && document !== 'prs' && !document.startsWith('artifact:');
  const navigationHistory = navigation?.history;
  useEffect(() => {
    if (!cwd || !pendingDocument || !fileDocument) return;
    let active = true;
    const requestedAt = navigationHistory?.getState().current;
    const reference = fileReference(document);
    const preview = reference
      ? fetchFilePreview(reference.path, cwd, thread ?? null, readCapabilities)
      : Promise.reject(new Error(`Not a local file: ${document}`));
    void preview
      .then((preview) => {
        if (!active) return;
        if (navigationHistory?.getState().current !== requestedAt)
          finishDocument(document, documentRequest);
        else receivedDocument(preview, document, documentRequest);
      })
      .catch((error) => {
        if (!active) return;
        if (documentRequest === 0 && isMissingDocument(error)) {
          console.debug(`not showing the saved document ${document}: ${String(error)}`);
          finishDocument(document, documentRequest);
          return;
        }
        finishDocument(
          document,
          documentRequest,
          navigationHistory?.getState().current === requestedAt ? error : undefined,
        );
      });
    return () => {
      active = false;
    };
  }, [
    document,
    cwd,
    thread,
    documentRequest,
    pendingDocument,
    fileDocument,
    navigationHistory,
    readCapabilities,
  ]);
  const currentWorkspace =
    details?.workspaces[0]?.cwd === thread?.cwd ? details?.workspaces[0] : undefined;
  const branch = currentWorkspace?.branch;
  const branchLabel = branch || (currentWorkspace?.head ? 'Detached HEAD' : 'Unknown');
  const warpName = thread?.warp
    ? (warps.find((warp) => warp.id === thread.warp)?.name ?? 'Unknown warp')
    : 'Unwarped';
  const modifier = navigator.platform.toLowerCase().includes('mac') ? '⌘' : 'Ctrl+';
  const searchShortcut = `${modifier}P`;
  const openShortcut = `${modifier}O`;
  const tabSearchShortcut = keyLabel(config, 'search_tabs');
  const tabIconFor = (tab: WorkspaceTab): string => {
    if (tab.kind === 'browser') return WEB_ICON;
    if (tab.kind === 'reader') return 'M4 3.5h12v13H4z M7 7h6 M7 10h6 M7 13h4';
    const view = views.find((item) => item.kind === tab.kind);
    if (view) return view.path;
    if (tab.kind === 'image') return IMAGE_ICON;
    if (tab.kind === 'plan') return artifactKind(tab) === 'brief' ? BRIEF_ICON : PLAN_ICON;
    if (tab.kind === 'new-plan') return PLAN_ICON;
    return FILE_ICON;
  };
  const tabSubtitleFor = (tab: WorkspaceTab): string => {
    if (
      tab.kind === 'file' ||
      tab.kind === 'image' ||
      tab.kind === 'pdf' ||
      tab.kind === 'external'
    ) {
      const prefix = tab.cwd.endsWith('/') ? tab.cwd : `${tab.cwd}/`;
      return tab.path.startsWith(prefix) ? tab.path.slice(prefix.length) : tab.path;
    }
    if (tab.kind === 'browser') return tab.url || 'Browser';
    if (tab.kind === 'reader') return 'Reader';
    if (tab.kind === 'plan') return artifactKind(tab) === 'brief' ? 'Brief' : 'Plan';
    if (tab.kind === 'new-plan') return 'Plan';
    if (tab.kind === 'briefs') return tab.briefId ? 'Briefs' : 'View';
    return 'View';
  };
  const tabIsDirty = (tab: WorkspaceTab): boolean => {
    if (tab.id in dirty) return Boolean(dirty[tab.id]);
    if (tab.kind === 'file') {
      const key = fileDraftKey(tab.cwd, tab.path, tab.host);
      const label = tab.host ? hostLabel(tab.host) : undefined;
      const legacy = label ? fileDraftKey(tab.cwd, tab.path, label) : undefined;
      return hasFileDraft(key, localStorage, legacy);
    }
    if (tab.kind === 'new-plan') return true;
    if (tab.kind === 'plan' || (tab.kind === 'briefs' && tab.briefId)) {
      const artifactId = tab.kind === 'plan' ? tab.artifactId : tab.briefId!;
      const loaded = openPlans.plan(artifactId).plan ?? undefined;
      const meta = artifactMetadata(artifactId);
      const { ownerId } = resolveTabOwner(tab, meta);
      const draftOwner = loaded?.previousOwners?.[0] ?? ownerId;
      return Boolean(
        draftOwner && localStorage.getItem(`river-pilot-plan-draft-${draftOwner}-${artifactId}`),
      );
    }
    return false;
  };
  const toTabSearchEntry = (tab: WorkspaceTab, open: boolean): TabSearchEntry => {
    const label = tab.kind === 'briefs' && tab.briefId ? historyTitle(tab) : title(tab);
    const subtitle = tabSubtitleFor(tab);
    const extra: string[] = [tab.kind];
    if ('path' in tab) extra.push(tab.path);
    if (tab.kind === 'browser' && tab.url) extra.push(tab.url);
    if (tab.kind === 'plan') {
      const meta = artifactMetadata(tab.artifactId);
      if (meta?.summary) extra.push(meta.summary);
    } else if (tab.kind === 'briefs' && tab.briefId) {
      const meta = artifactMetadata(tab.briefId);
      if (meta?.summary) extra.push(meta.summary);
    }
    return {
      tab,
      title: label,
      subtitle,
      icon: tabIconFor(tab),
      active: open && workspace.active === tab.id,
      dirty: open && tabIsDirty(tab),
      pinned: open && tab.pinned === true,
      searchText: extra.join(' '),
    };
  };
  const openTabSearchEntries = tabSearchOpen
    ? tabs.filter((tab) => !(tab.id in closingTabs)).map((tab) => toTabSearchEntry(tab, true))
    : [];
  const openTabIdSet = tabSearchOpen ? new Set(workspace.tabs.map((tab) => tab.id)) : null;
  const closedTabSearchEntries = tabSearchOpen
    ? recentlyClosed
        .filter((tab) => restorableFromNavigation(tab) && !openTabIdSet!.has(tab.id))
        .map((tab) => toTabSearchEntry(tab, false))
    : [];
  /** Opens a view's tab: its button where the pane is empty, or its item in the views menu. */
  const showView = (kind: View['kind']) => {
    // Showing already: nothing to do, and nothing to count.
    if (visible && workspace.active === kind) return;
    reveal();
    openWorkspaceTab({ id: kind, kind });
  };
  const browserAction: MenuAction = {
    label: 'New browser tab',
    icon: WEB_ICON,
    run: () => {
      reveal();
      openWorkspaceTab(browserTab());
    },
  };
  const viewMenu: MenuAction[] = [
    ...(pages ? [browserAction] : []),
    ...views.map(({ kind, action, label, path }, index): MenuAction => ({
      separator: pages && index === 0,
      label,
      icon: path,
      shortcut: (action && keyLabel(config, action)) || undefined,
      current: workspace.active === kind,
      run: () => showView(kind),
    })),
  ];
  const openCount = tabs.length;
  useEffect(() => tabCount?.(openCount), [tabCount, openCount]);
  const openingDocument = opening || (!!cwd && pendingDocument && fileDocument && !activeTab);
  const openingBusy = openingDocument || openingMilestone;
  const [delayedBusy, setDelayedBusy] = useState(false);
  const [wasBusy, setWasBusy] = useState(openingBusy);
  if (openingBusy !== wasBusy) {
    setWasBusy(openingBusy);
    if (!openingBusy) setDelayedBusy(false);
  }
  useEffect(() => {
    if (!openingBusy) return;
    const timer = window.setTimeout(() => setDelayedBusy(true), FILE_OPENING_DELAY_MS);
    return () => window.clearTimeout(timer);
  }, [openingBusy]);
  const showOpening = openingBusy && delayedBusy;
  // In the chat's place the pane has no page of its own: with no tab to show, though some are
  // open, the chat is in front.
  const empty = takeover && visible && !activeTab && !openingDocument;
  useEffect(() => {
    if (empty) showChat?.();
  }, [empty, showChat]);
  // Shown once each, one at a time, where the tabs are above the chat: what the strip's "+"
  // opens, then that the tabs can be a sidebar. They wait for the Chief of Staff's hint, and
  // are not shown to a test's driver.
  const [plusMark, setPlusMark] = useState<HTMLDivElement | null>(null);
  const [placeMark, setPlaceMark] = useState<HTMLButtonElement | null>(null);
  const [stripHint, setStripHint] = useState(() => localStorage.getItem(STRIP_HINT_KEY));
  // Neither hint comes at once: the first waits until a new user has worked a while, the
  // second as long again after the first. The wait is kept, so it runs across launches.
  const [hintAfter, setHintAfter] = useState(() =>
    Number(localStorage.getItem(STRIP_HINT_AFTER_KEY)),
  );
  const [hintClock, setHintClock] = useState(0);
  const waitForHint = () => {
    const after = Date.now() + STRIP_HINT_WAIT;
    localStorage.setItem(STRIP_HINT_AFTER_KEY, String(after));
    setHintAfter(after);
  };
  const hintStrip = (seen: string) => {
    localStorage.setItem(STRIP_HINT_KEY, seen);
    setStripHint(seen);
    if (seen === 'plus') waitForHint();
  };
  const [viewsOpen, setViewsOpen] = useState(false);
  const hinting =
    takeover &&
    !viewsOpen &&
    !navigator.webdriver &&
    typeof ResizeObserver === 'function' &&
    localStorage.getItem('river-pilot-chief-hint') === 'seen';
  const hintWaiting = hinting && stripHint !== 'seen';
  useEffect(() => {
    if (!hintWaiting) return;
    // The first wait begins the first time a hint could show, written down at once.
    let after = hintAfter;
    if (!after) {
      after = Date.now() + STRIP_HINT_WAIT;
      localStorage.setItem(STRIP_HINT_AFTER_KEY, String(after));
    }
    const timer = setTimeout(
      () => {
        setHintAfter(after);
        setHintClock(Date.now());
      },
      Math.max(0, after - Date.now()),
    );
    return () => clearTimeout(timer);
  }, [hintWaiting, hintAfter]);
  const hintDue = !!hintAfter && hintClock >= hintAfter;
  /** The tab in front: none while the chat is, in the chat's place. */
  const shownTab = takeover && !visible ? '' : workspace.active;
  const shortcuts = (
    <div className="workspace-empty-shortcuts" aria-label="Workspace views">
      <button
        aria-label="Search files"
        disabled={!thread}
        onClick={() => {
          setFilePicker(true);
        }}
      >
        <svg viewBox="0 0 20 20" aria-hidden="true">
          <circle cx="8.5" cy="8.5" r="5.5" />
          <path d="m13 13 4 4" />
        </svg>
        <span>Search files</span>
        <kbd>{searchShortcut}</kbd>
      </button>
      <button
        aria-label="Open file"
        title={pickerHint ?? `Open file ${openShortcut}`}
        disabled={!thread || Boolean(pickerHint)}
        onClick={openFileClicked}
      >
        <svg viewBox="0 0 20 20" aria-hidden="true">
          <path d="M2 16V4h6l2 2h8v3 M2 16l3-7h14l-3 7Z" />
        </svg>
        <span>Open file…</span>
        <kbd>{openShortcut}</kbd>
      </button>
      {/* What the strip's "+" offers, a row each: the start of a new tab. */}
      <ViewRows views={viewMenu} />
    </div>
  );
  /** Moves the tabs to the other place, from the strip's button or the pane's menu. */
  const placeClicked = () => {
    placePane?.(takeover ? 'beside' : 'takeover');
  };
  /** "Got it" on a hint card of the strip. */
  const hintSeen = (next: 'plus' | 'seen') => {
    hintStrip(next);
  };
  const findShortcut = keyLabel(config, 'find_in_chat');
  const canFindInPane = Boolean(
    activeTab &&
    activeTab.kind !== 'browser' &&
    activeTab.kind !== 'image' &&
    activeTab.kind !== 'pdf',
  );
  const stripOverflowActions: MenuAction[] = [
    {
      label: 'Search tabs',
      icon: 'M5 8l5 5 5-5',
      shortcut: tabSearchShortcut || undefined,
      run: () => {
        syncTabSearchAnchor(stripOverflowButtonRef.current);
        if (!visible) reveal();
        setTabSearchOpen(true);
      },
    },
    ...(canFindInPane
      ? [
          {
            label: 'Find in pane',
            icon: 'M8.5 3a5.5 5.5 0 1 0 0 11a5.5 5.5 0 1 0 0-11 M13 13l4 4',
            shortcut: findShortcut || undefined,
            run: () => {
              openActiveFind();
            },
          },
        ]
      : []),
    {
      label: 'Quick Open',
      icon: FILE_SEARCH_ICON,
      shortcut: searchShortcut,
      unavailable: thread ? undefined : 'Open a thread to search workspace files',
      run: () => {
        reveal();
        setFilePicker(true);
      },
    },
  ];
  /** The file search's button: at the far end of the strip, or in the title bar without one. */
  const quickOpen = (className: string) => (
    <button
      className={className}
      aria-label="Quick Open"
      title={`Search workspace files (${searchShortcut})`}
      disabled={!thread}
      onClick={() => {
        reveal();
        setFilePicker(true);
      }}
    >
      <svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true">
        <path
          d="M7.5 13.5H3.5a.5.5 0 0 1-.5-.5V3a.5.5 0 0 1 .5-.5h5l3 3v1.5 M8.5 2.5v3h3"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.3"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
        <circle cx="11" cy="11" r="2.25" fill="none" stroke="currentColor" strokeWidth="1.3" />
        <path
          d="m12.65 12.65 1.6 1.6"
          stroke="currentColor"
          strokeWidth="1.3"
          strokeLinecap="round"
        />
      </svg>
    </button>
  );
  const exported = (property: string) => {
    // A thread its host has not confirmed is exported once it is, unless a
    // newer copy replaces this one.
    if (thread)
      void confirmedLatest('copy', [thread.id], copyWaits())
        .then(() => workflow<Record<string, string>>(thread.id, 'export'))
        .then((paths) => copyText(paths[property]))
        .catch(fail);
  };
  const openTabSlots = new Map<string, number>();
  orderedTabs
    .filter((tab) => !(tab.id in closingTabs))
    .forEach((tab, index) => {
      const slot = takeover ? index + 2 : index + 1;
      if (slot <= 9) openTabSlots.set(tab.id, slot);
    });
  const chatTabLabel = thread ? thread.title || 'New thread' : 'Chat';
  const chatTabShortcut = takeover ? numberedLabel(config, 'go_to_tab', 1) : '';
  const renderTab = (tab: WorkspaceTab) => {
    // A view's tab leads with its icon, and a web page's with a globe.
    const icon =
      tab.kind === 'browser'
        ? WEB_ICON
        : tab.kind === 'reader'
          ? 'M4 3.5h12v13H4z M7 7h6 M7 10h6 M7 13h4'
          : views.find((view) => view.kind === tab.kind)?.path;
    const docTabClass =
      tab.kind === 'new-plan'
        ? 'plan-tab'
        : tab.kind === 'plan'
          ? artifactKind(tab) === 'brief'
            ? 'brief-tab'
            : 'plan-tab'
          : '';
    const tabDirty = tabIsDirty(tab);
    const baseTitle = tab.kind === 'file' ? tab.path : title(tab);
    const slot = openTabSlots.get(tab.id);
    const tabShortcut = slot ? numberedLabel(config, 'go_to_tab', slot) : '';
    const tabTitle = tabShortcut ? `${baseTitle} (${tabShortcut})` : baseTitle;
    return (
      <div
        className={`editor-tab ${shownTab === tab.id ? 'active' : ''} ${tab.pinned ? 'pinned' : ''} ${docTabClass} ${icon ? 'view-tab' : ''} ${draggedTab === tab.id ? 'dragging' : ''} ${tab.id in closingTabs ? 'closing' : settledTabs.has(tab.id) ? '' : 'opening'}`}
        key={tab.id}
        data-tab={tab.id}
        data-pinned={tab.pinned ? 'true' : undefined}
        style={
          tab.id in closingTabs
            ? ({ '--tab-width': `${closingTabs[tab.id]}px` } as CSSProperties)
            : undefined
        }
        onAnimationEnd={(event) => {
          if (event.target !== event.currentTarget) return;
          if (tab.id in closingTabs) {
            setClosingTabs((closing) =>
              Object.fromEntries(Object.entries(closing).filter(([id]) => id !== tab.id)),
            );
            closeWorkspaceTabs((state) => closeTab(state, tab.id));
          } else setSettledTabs((settled) => new Set(settled).add(tab.id));
        }}
        onPointerDown={(event) => dragTab(tab.id, event)}
        onAuxClick={(event) => {
          if (event.button === 1 && !tab.pinned) shutTab(tab.id, event.currentTarget);
        }}
        onContextMenu={(event) => {
          event.preventDefault();
          if (
            (tab.kind === 'file' ||
              tab.kind === 'plan' ||
              tab.kind === 'new-plan' ||
              (tab.kind === 'briefs' && tab.briefId)) &&
            !activatedTabs.has(tab.id)
          ) {
            setActivatedTabs((current) => {
              if (current.has(tab.id)) return current;
              const next = new Set(current);
              next.add(tab.id);
              return next;
            });
          }
          setTabMenu({
            tab,
            x: event.clientX,
            y: event.clientY,
            anchor: event.currentTarget,
          });
        }}
      >
        <button
          role="tab"
          id={`tab-${tab.id}`}
          aria-controls={`panel-${tab.id}`}
          aria-selected={shownTab === tab.id}
          aria-label={
            tab.kind === 'thread-answers' && answerCount.loaded && answerCount.unackedCount > 0
              ? `${title(tab)}, ${answerCount.unackedCount}${answerCount.countsPartial ? '+' : ''} unacknowledged ${answerCount.unackedCount === 1 ? 'answer' : 'answers'}`
              : undefined
          }
          tabIndex={workspace.active === tab.id ? 0 : -1}
          title={tabTitle}
          onClick={() => {
            if (tabMoved.current) return;
            // In the chat's place, choosing a tab brings the pane in front of the chat.
            if (!visible) reveal();
            change((state) => ({ ...state, active: tab.id }));
          }}
        >
          {icon ? (
            <svg viewBox="0 0 20 20" aria-hidden="true">
              <path d={icon} />
            </svg>
          ) : tab.pinned ? (
            <svg className="tab-pin-icon" viewBox="0 0 20 20" aria-hidden="true">
              <path d={PIN_ICON} />
            </svg>
          ) : null}
          <span className="editor-tab-title">{title(tab)}</span>
          {tab.kind === 'thread-answers' &&
            answerCount.loaded &&
            (answerCount.unackedCount > 0 ? (
              <span className="editor-tab-answers-badge" aria-hidden="true">
                <span className="editor-tab-answers-dot" />
                <span>
                  {answerCount.unackedCount}
                  {answerCount.countsPartial ? '+' : ''}
                </span>
              </span>
            ) : answerCount.totalAnswers > 0 ? (
              <span className="editor-tab-answers-count" aria-hidden="true">
                {answerCount.totalAnswers}
                {answerCount.countsPartial ? '+' : ''}
              </span>
            ) : null)}
        </button>
        {tab.pinned ? (
          tabDirty && (
            <span className="pinned-dirty" aria-label="Unsaved changes" title="Unsaved changes">
              ●
            </span>
          )
        ) : (
          <button
            className={`close-tab ${tabDirty ? 'dirty' : ''}`}
            aria-label={`Close ${title(tab)}`}
            title="Close tab (unsaved drafts are kept)"
            onClick={(event) => shutTab(tab.id, event.currentTarget.parentElement)}
          >
            {tabDirty ? (
              <span aria-label="Unsaved changes">●</span>
            ) : (
              <svg viewBox="0 0 8 8" aria-hidden="true">
                <path d="M1 1l6 6M7 1 1 7" />
              </svg>
            )}
          </button>
        )}
      </div>
    );
  };
  return (
    <OpenBrief value={openBriefValue}>
      <aside className="document-pane" ref={pane} data-lightbox-scope="">
        {changingWorkspace && thread && (
          <ChangeWorkspace
            key={thread.id}
            thread={thread}
            close={() => setChangingWorkspace(false)}
          />
        )}
        {filePicker && thread && (
          <FilePicker
            cwd={workspacePath(thread)}
            host={fileHost(thread) ?? null}
            close={() => setFilePicker(false)}
            open={view}
          />
        )}
        {showOpening && openingBusy && (
          <div className="file-opening" role="status" data-empty={!activeTab ? 'true' : undefined}>
            <span className="file-opening-spinner" aria-hidden="true" />
            <span>{openingMilestone ? 'Opening result…' : 'Opening file…'}</span>
          </div>
        )}
        {actionsTarget &&
          createPortal(
            <div className="workspace-tools">
              <div className="pane-menu" ref={menuRef}>
                <button
                  className="pane-menu-toggle"
                  aria-label="Workspace menu"
                  aria-expanded={menuOpen}
                  onClick={() => {
                    setMenuOpen(!menuOpen);
                  }}
                >
                  ···
                </button>
                {menuOpen && (
                  <div
                    role="menu"
                    onClick={(event) => {
                      if ((event.target as Element).closest('button')) setMenuOpen(false);
                    }}
                  >
                    {thread && (
                      <>
                        <label className="workspace-menu-name">
                          Thread name
                          <input
                            defaultValue={thread.title}
                            onBlur={(event) => {
                              if (event.target.value !== thread.title)
                                void save({ id: thread.id, title: event.target.value }).catch(fail);
                            }}
                          />
                        </label>
                        <button
                          role="menuitem"
                          aria-label="Copy worktree path"
                          disabled={!currentWorkspace}
                          onClick={() => {
                            if (currentWorkspace) void copyText(currentWorkspace.cwd).catch(fail);
                          }}
                        >
                          <span>Worktree</span>
                          <small>{currentWorkspace?.cwd ?? 'Unknown'}</small>
                        </button>
                        <button
                          role="menuitem"
                          aria-label="Copy branch name"
                          disabled={!branch}
                          onClick={() => {
                            if (branch) void copyText(branch).catch(fail);
                          }}
                        >
                          <span>Branch</span>
                          <small>{branchLabel}</small>
                        </button>
                        <div className="workspace-menu-info">
                          <span>Warp</span>
                          <small>{warpName}</small>
                        </div>
                        <button
                          role="menuitem"
                          disabled={workspaceChangeBlocked(thread) || changingWorkspace}
                          onClick={() => {
                            setMenuOpen(false);
                            setChangingWorkspace(true);
                          }}
                        >
                          Change workspace…
                        </button>
                        <hr />
                      </>
                    )}
                    <button
                      role="menuitem"
                      disabled={!thread || Boolean(pickerHint)}
                      title={pickerHint}
                      onClick={openFileClicked}
                    >
                      Open file…
                    </button>
                    <button
                      role="menuitem"
                      disabled={!thread}
                      onClick={() => {
                        setMilestone({
                          title: '',
                          kind: 'investigation',
                          state: 'completed',
                          evidence: [],
                          area: '',
                          revision: 0,
                        });
                      }}
                    >
                      Add result…
                    </button>
                    <hr />
                    {placePane && (
                      <button role="menuitem" onClick={placeClicked}>
                        {takeover ? 'Show tabs in a sidebar' : 'Show tabs above the chat'}
                      </button>
                    )}
                    {placePane && <hr />}
                    <button
                      role="menuitem"
                      disabled={!thread}
                      onClick={() => {
                        exported('record');
                      }}
                    >
                      Copy record path
                    </button>
                    <button
                      role="menuitem"
                      disabled={!thread}
                      onClick={() => {
                        exported('transcript');
                      }}
                    >
                      Copy transcript path
                    </button>
                    <button
                      role="menuitem"
                      disabled={!thread}
                      onClick={() => {
                        exported('manifest');
                      }}
                    >
                      Export archive
                    </button>
                    {thread?.parent && !thread.published && (
                      <>
                        <hr />
                        <button
                          role="menuitem"
                          onClick={() => {
                            void act({ action: 'make_independent', id: thread.id }).catch(fail);
                          }}
                        >
                          Make independent
                        </button>
                        {thread.delegation !== 'finished' && (
                          <button
                            role="menuitem"
                            disabled={
                              thread.delegation !== 'result_ready' ||
                              ['running', 'waiting', 'delegating'].includes(thread.status)
                            }
                            title="Mark this subthread’s work finished. Keeps conversation and files; does not approve or merge code."
                            onClick={() => {
                              void finish(thread, menuToggle()).catch(fail);
                            }}
                          >
                            Mark finished
                          </button>
                        )}
                      </>
                    )}
                    {thread && !thread.parent && (
                      <>
                        <hr />
                        <button
                          role="menuitem"
                          disabled={
                            thread.status === 'running' ||
                            thread.status === 'delegating' ||
                            (thread.status === 'waiting' &&
                              !(undoOwner && capabilities.includes(PLACEMENT_UNDO)))
                          }
                          onClick={() => {
                            void save(
                              {
                                id: thread.id,
                                placement: thread.placement === 'retired' ? 'active' : 'retired',
                              },
                              menuToggle(),
                            ).catch(fail);
                          }}
                        >
                          {thread.placement === 'retired' ? 'Restore' : 'Retire'}
                        </button>
                        {requestDelete && (
                          <DeleteMenuItem thread={thread} request={requestDelete} />
                        )}
                      </>
                    )}
                  </div>
                )}
              </div>
            </div>,
            actionsTarget,
          )}
        <div className="workspace-header">
          {takeover && (
            <button
              className={`chat-tab ${visible ? '' : 'active'}`}
              aria-pressed={!visible}
              title={chatTabShortcut ? `${chatTabLabel} (${chatTabShortcut})` : chatTabLabel}
              onClick={() => {
                showChat?.();
              }}
            >
              <svg viewBox="0 0 20 20" aria-hidden="true">
                <path d="M4 4h12v9H9l-4 3v-3H4z" />
              </svg>
              {/* The conversation, under its thread's name. */}
              <span>{chatTabLabel}</span>
            </button>
          )}
          <div className="workspace-tab-area">
            <div
              ref={tabstripRef}
              className={`editor-tabstrip ${pinnedTabs.length > 0 ? 'has-pinned' : ''} ${unpinnedTabs.length > 0 ? 'has-unpinned' : ''}`}
              role="tablist"
              aria-label="Open editors"
              onKeyDown={(event) => {
                if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return;
                if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) return;
                if (orderedTabs.length === 0) return;
                event.preventDefault();
                const index = orderedTabs.findIndex((tab) => tab.id === workspace.active);
                const next =
                  event.key === 'Home'
                    ? 0
                    : event.key === 'End'
                      ? orderedTabs.length - 1
                      : index < 0
                        ? event.key === 'ArrowRight'
                          ? 0
                          : orderedTabs.length - 1
                        : (index + (event.key === 'ArrowRight' ? 1 : -1) + orderedTabs.length) %
                          orderedTabs.length;
                change((state) => ({ ...state, active: orderedTabs[next].id }));
                const buttons =
                  event.currentTarget.querySelectorAll<HTMLButtonElement>('[role="tab"]');
                buttons[next]?.focus();
              }}
            >
              {pinnedTabs.length > 0 && (
                <div ref={pinnedTabsRef} className="editor-tabs-pinned" onScroll={syncTabScroll}>
                  {pinnedTabs.map(renderTab)}
                </div>
              )}
              {pinnedTabs.length > 0 && unpinnedTabs.length > 0 && (
                <div className="editor-tabs-divider" aria-hidden="true" />
              )}
              <div ref={unpinnedTabsRef} className="editor-tabs" onScroll={syncTabScroll}>
                {unpinnedTabs.map(renderTab)}
              </div>
            </div>
            {/* After the last tab, as a browser has it; in a column its menu keeps to the pane. */}
            <ViewMenu
              views={viewMenu}
              end={!takeover}
              hint={pages ? 'Open a view or a browser tab' : 'Open a view'}
              mark={setPlusMark}
              shown={(open) => {
                // The menu opens where the hints are: they wait while it is open, and opening it
                // is having seen the hint about it.
                setViewsOpen(open);
                if (open && stripHint === null) hintStrip('plus');
              }}
            />
          </div>
          <div className="strip-tools">
            <button
              ref={tabSearchButtonRef}
              type="button"
              className="pane-menu-toggle strip-tool strip-tool-secondary"
              aria-label="Search tabs"
              aria-haspopup="dialog"
              aria-expanded={tabSearchOpen}
              title={tabSearchShortcut ? `Search tabs (${tabSearchShortcut})` : 'Search tabs'}
              onClick={() => {
                if (tabSearchOpen) setTabSearchOpen(false);
                else {
                  syncTabSearchAnchor(tabSearchButtonRef.current);
                  if (!visible) reveal();
                  setTabSearchOpen(true);
                }
              }}
            >
              <svg viewBox="0 0 16 16" aria-hidden="true">
                <path d="M4 6.5 8 10.5 12 6.5" />
              </svg>
            </button>
            {canFindInPane && (
              <button
                type="button"
                className="pane-menu-toggle strip-tool strip-tool-secondary"
                aria-label="Find in pane"
                title={findShortcut ? `Find (${findShortcut})` : 'Find'}
                onClick={() => openActiveFind()}
              >
                <svg viewBox="0 0 16 16" aria-hidden="true">
                  <circle cx="7" cy="7" r="4.25" />
                  <path d="m10.3 10.3 3.2 3.2" />
                </svg>
              </button>
            )}
            {quickOpen('pane-menu-toggle strip-tool strip-tool-secondary')}
            <button
              ref={stripOverflowButtonRef}
              type="button"
              className="pane-menu-toggle strip-tool strip-tool-overflow"
              aria-label="More workspace tools"
              title="More workspace tools"
              aria-haspopup="menu"
              aria-expanded={!!stripOverflowAt}
              onClick={(event) => {
                if (tabSearchOpen) setTabSearchOpen(false);
                setStripOverflowAt(stripOverflowAt ? undefined : belowEnd(event.currentTarget));
              }}
            >
              <svg viewBox="0 0 16 16" aria-hidden="true">
                <circle cx="3.5" cy="8" r="1.1" fill="currentColor" stroke="none" />
                <circle cx="8" cy="8" r="1.1" fill="currentColor" stroke="none" />
                <circle cx="12.5" cy="8" r="1.1" fill="currentColor" stroke="none" />
              </svg>
            </button>
            {stripOverflowAt && (
              <ActionMenu
                at={stripOverflowAt}
                label="Workspace tools"
                className="view-menu-items"
                actions={stripOverflowActions}
                toggle={stripOverflowButtonRef}
                close={() => setStripOverflowAt(undefined)}
              />
            )}
            {/* At the strip's far end, in a window with room for both: sidebar or tabs. */}
            {placePane && roomForSidebar && (
              <button
                ref={setPlaceMark}
                className="pane-menu-toggle strip-tool"
                aria-label={takeover ? 'Show tabs in a sidebar' : 'Show tabs above the chat'}
                title={
                  takeover ? 'Move tabs to a sidebar beside the chat' : 'Expand tabs above the chat'
                }
                onClick={placeClicked}
              >
                <svg viewBox="0 0 16 16" aria-hidden="true">
                  <path
                    d={
                      takeover
                        ? 'M6.5 2.5v4h-4 M9.5 13.5v-4h4 M6.5 6.5 2.5 2.5 M9.5 9.5l4 4'
                        : 'M2.5 6.5v-4h4 M13.5 9.5v4h-4 M2.5 2.5l4 4 M13.5 13.5l-4-4'
                    }
                  />
                </svg>
              </button>
            )}
          </div>
        </div>
        {hinting && hintDue && stripHint === null && (
          <ChiefHint anchor={plusMark} centred>
            <span className="chief-hint-text">
              <strong>Open things as tabs</strong>
              <span>
                {pages
                  ? 'Plans, the work log, files and web pages open here, next to the chat.'
                  : 'Plans, the work log and files open here, next to the chat.'}
              </span>
            </span>
            <span className="chief-hint-actions">
              <button type="button" className="primary" onClick={() => hintSeen('plus')}>
                Got it
              </button>
            </span>
          </ChiefHint>
        )}
        {hinting && hintDue && stripHint === 'plus' && placeMark && (
          <ChiefHint anchor={placeMark} centred>
            <span className="chief-hint-text">
              <strong>Prefer a sidebar?</strong>
              <span>
                This moves the tabs beside the chat. You can also switch in Settings › Appearance.
              </span>
            </span>
            <span className="chief-hint-actions">
              <button type="button" className="primary" onClick={() => hintSeen('seen')}>
                Got it
              </button>
            </span>
          </ChiefHint>
        )}
        <div
          className="workspace-document-actions"
          role="group"
          aria-label="Document actions"
          data-pdf-actions={pdfActions || undefined}
          data-view-actions={hasDocumentActions ? 'shown' : undefined}
        >
          <div
            className="document-view-actions"
            ref={setViewActions}
            data-view-actions={hasViewActions ? 'shown' : undefined}
          />
          <div className="document-file-actions" ref={setDocumentIcons} />
          {activeFile && (
            <div className="workspace-shortcuts workspace-file-actions">
              <button
                aria-label="Reveal in Finder"
                title={`Reveal ${activeFile} in Finder`}
                onClick={() => revealClicked(activeFile)}
              >
                <svg viewBox="0 0 20 20" aria-hidden="true">
                  <path d="M2 16V4h6l2 2h8v10Z M7 11h6m-2.5-2.5L13 11l-2.5 2.5" />
                </svg>
              </button>
            </div>
          )}
        </div>
        <div className="workspace-panels">
          {!activeTab && !openingDocument && (
            <div className="workspace-empty" aria-label="Empty editor">
              <span
                className="workspace-empty-mark"
                style={{ '--mark': `url(${riverPilotIcon})` } as CSSProperties}
              >
                <img src={riverPilotIcon} alt="River Pilot" draggable={false} />
              </span>
              {shortcuts}
            </div>
          )}
          {tabs.map((tab) => {
            const isActiveTab = workspace.active === tab.id;
            const isActivated = tab.id === activeOfferedId || activatedTabs.has(tab.id);
            if (!isActivated) {
              return (
                <div
                  key={tab.id}
                  className="workspace-panel"
                  id={`panel-${tab.id}`}
                  role="tabpanel"
                  aria-labelledby={`tab-${tab.id}`}
                  hidden={!isActiveTab}
                  data-image-gallery=""
                />
              );
            }
            const inlineBriefId = tab.kind === 'briefs' ? tab.briefId : undefined;
            const tabFileSameHost =
              (tab.kind === 'file' || tab.kind === 'pdf') &&
              Boolean(thread) &&
              (tab.host ? (fileHost({ host: tab.host }) ?? null) : null) === activeThreadFileHost;
            const planEntry =
              tab.kind === 'plan'
                ? openPlans.plan(tab.artifactId)
                : inlineBriefId
                  ? openPlans.plan(inlineBriefId)
                  : undefined;
            const plan = planEntry?.plan ?? undefined;
            const briefMeta =
              tab.kind === 'plan'
                ? artifactMetadata(tab.artifactId)
                : inlineBriefId
                  ? artifactMetadata(inlineBriefId)
                  : undefined;
            const isBriefTab = tab.kind === 'plan' && artifactKind(tab) === 'brief';
            const { ownerId, owner } = resolveTabOwner(tab, briefMeta);
            // If the same brief is open in both the inline Briefs tab and a standalone
            // tab, mount only the active tab's PlanPane so two editors never hold
            // divergent drafts against the same recovery storage key.
            const duplicateBrief =
              (tab.kind === 'briefs' &&
                !!inlineBriefId &&
                tabs.some(
                  (other) => other.kind === 'plan' && other.artifactId === inlineBriefId,
                )) ||
              (tab.kind === 'plan' &&
                tabs.some((other) => other.kind === 'briefs' && other.briefId === tab.artifactId));
            const mountBriefEditor = !duplicateBrief || isActiveTab;
            const briefSeries =
              isActiveTab && tab.kind === 'briefs' && briefMeta?.kind === 'brief'
                ? briefSeriesFor(briefMeta, tab.briefOrder)
                : undefined;
            const briefIndex =
              briefSeries && briefMeta
                ? briefSeries.findIndex((item) => item.id === briefMeta.id)
                : -1;
            const ownerWarp = owner?.warp
              ? (warps.find((warp) => warp.id === owner.warp) ??
                plansIndex.index?.warps.find((warp) => warp.id === owner.warp))
              : undefined;
            const ownerWarpCaptain =
              isActiveTab && owner && ownerWarp
                ? findWarpCaptain(ownerWarp.id, owner, plansIndex.index?.threads ?? threads)
                : undefined;
            const archiveBrief = (
              target: BriefBarDocument,
              archived: boolean,
              currentTab: Extract<WorkspaceTab, { kind: 'briefs' | 'plan' }>,
            ) => {
              const targetHost = target.host ?? owner?.host;
              void setBriefState(targetHost ? { ...target, host: targetHost } : target, {
                archived,
              }).catch(fail);
              if (currentTab.kind !== 'briefs') return;
              const nextActive =
                archived && briefSeries && briefIndex >= 0
                  ? (briefSeries[briefIndex + 1] ?? briefSeries[briefIndex - 1])
                  : undefined;
              const nextOrder =
                archived && currentTab.briefOrder
                  ? currentTab.briefOrder.filter((id) => id !== target.id)
                  : currentTab.briefOrder;
              if (nextActive && nextActive.id !== target.id) {
                stepBrief(nextActive, currentTab, nextOrder);
              } else if (archived) {
                backToBriefsList();
              }
            };
            return (
              <div
                key={tab.id}
                className="workspace-panel"
                id={`panel-${tab.id}`}
                role="tabpanel"
                aria-labelledby={`tab-${tab.id}`}
                hidden={workspace.active !== tab.id}
                // An enlarged image steps through this tab's images with the arrow
                // keys; other tabs stay mounted but hidden, so the series is per tab.
                data-image-gallery=""
              >
                {tab.kind === 'instructions' &&
                  (thread ? (
                    <ThreadInstructions
                      key={thread.id}
                      thread={thread}
                      openDocument={(path) => void view(path).catch(fail)}
                    />
                  ) : (
                    <p className="document-body muted">Select a thread.</p>
                  ))}
                {tab.kind === 'scratchpad' &&
                  (thread ? (
                    <Scratchpad
                      key={thread.id}
                      thread={thread}
                      openDocument={(path) => void view(path).catch(fail)}
                    />
                  ) : (
                    <p className="document-body muted">Select a thread.</p>
                  ))}
                {tab.kind === 'work' && (
                  <div className="document-body work-log-page">
                    <Activity
                      select={select}
                      dates={dates}
                      setDates={setDates}
                      threadId={thread?.id}
                      active={visible && workspace.active === tab.id}
                      edit={thread ? (id) => void openMilestone(thread.id, id) : undefined}
                    />
                  </div>
                )}
                {!thread &&
                  ['plans', 'briefs', 'changes', 'thread-prs', 'thread-answers'].includes(
                    tab.kind,
                  ) && (
                    <p className="document-body muted">
                      Select a thread to view its{' '}
                      {tab.kind === 'thread-prs'
                        ? 'pull requests'
                        : tab.kind === 'thread-answers'
                          ? 'answers'
                          : tab.kind}
                      .
                    </p>
                  )}
                {tab.kind === 'changes' && thread && (
                  <ThreadChanges
                    key={thread.id}
                    thread={thread}
                    active={visible && workspace.active === tab.id}
                    quoteTarget={quoteTarget}
                  />
                )}
                {tab.kind === 'thread-prs' && thread && (
                  <ThreadPrsPane
                    key={thread.id}
                    thread={thread}
                    details={details}
                    active={visible && workspace.active === tab.id}
                    request={prRequest}
                    openDocument={(path) => void view(path).catch(fail)}
                    onJumpToMention={(targetThreadId, itemId) => {
                      openNeed(targetThreadId, itemId);
                      if (takeover) showChat?.();
                      else if (inSheet) revealChat?.();
                    }}
                    fail={fail}
                  />
                )}
                {tab.kind === 'thread-answers' && thread && (
                  <ThreadAnswersPane
                    key={thread.id}
                    thread={thread}
                    active={visible && workspace.active === tab.id}
                    openDocument={(path) => void view(path).catch(fail)}
                    onJumpToItem={(targetThreadId, itemId) => {
                      openNeed(targetThreadId, itemId);
                      if (takeover) showChat?.();
                      else if (inSheet) revealChat?.();
                    }}
                  />
                )}
                {tab.kind === 'briefs' && thread && (
                  <>
                    <BriefList
                      index={plansIndex.index}
                      error={plansIndex.error}
                      retry={plansIndex.retry}
                      threadId={thread.id}
                      hidden={!!inlineBriefId || !visible || workspace.active !== tab.id}
                      open={openBriefInPlace}
                      openInNewTab={openBriefInNewTab}
                      referenceBrief={referenceBrief}
                      fail={fail}
                    />
                    {inlineBriefId && (
                      <>
                        {planEntry?.error && !planEntry.offline && plan && (
                          <div className="plan-load-warning" role="alert">
                            <span>Couldn't refresh this brief: {planEntry.error}</span>
                            <button onClick={() => openPlans.retry(inlineBriefId)}>Retry</button>
                          </div>
                        )}
                        <BriefBar
                          brief={briefMeta?.kind === 'brief' ? briefMeta : undefined}
                          owner={owner}
                          warp={ownerWarp}
                          warpCaptain={ownerWarpCaptain}
                          onBack={backToBriefsList}
                          previous={briefIndex > 0 ? briefSeries?.[briefIndex - 1] : undefined}
                          next={
                            briefSeries && briefIndex >= 0 && briefIndex < briefSeries.length - 1
                              ? briefSeries[briefIndex + 1]
                              : undefined
                          }
                          position={
                            briefSeries && briefIndex >= 0
                              ? { index: briefIndex, total: briefSeries.length }
                              : undefined
                          }
                          onStep={briefSeries ? (neighbor) => stepBrief(neighbor, tab) : undefined}
                          onOpenOwner={owner ? () => openBriefOwner(owner.id, tab) : undefined}
                          onOpenWarpCaptain={
                            ownerWarpCaptain
                              ? () => openBriefOwner(ownerWarpCaptain.id, tab)
                              : undefined
                          }
                          onReference={
                            referenceBrief && briefMeta?.kind === 'brief'
                              ? () => referenceBrief(briefMeta)
                              : undefined
                          }
                          downloads={
                            briefMeta?.kind === 'brief'
                              ? (anchor) => briefDownloads(briefMeta, owner, anchor, fail)
                              : undefined
                          }
                          onToggleArchive={
                            briefMeta?.kind === 'brief'
                              ? (archived) => archiveBrief(briefMeta, archived, tab)
                              : undefined
                          }
                          onMoveToNewTab={
                            briefMeta?.kind === 'brief'
                              ? () => moveBriefToNewTab(briefMeta)
                              : undefined
                          }
                          viewSlot={workspace.active === tab.id ? setBriefView : undefined}
                        />
                        {owner && plan ? (
                          mountBriefEditor && (
                            <LiveThreadOwner
                              key={plan.id}
                              source={liveThreads}
                              ownerId={owner.id}
                              fallback={owner}
                            >
                              {(liveOwner) => (
                                <PlanPane
                                  thread={liveOwner}
                                  plan={plan}
                                  commands={commandsFor(tab.id)}
                                  viewActions={workspace.active === tab.id ? briefView : null}
                                  documentActions={workspace.active === tab.id ? briefView : null}
                                  hideShare
                                  active={visible && workspace.active === tab.id}
                                  changed={(dirty) => editorChanged(tab.id, dirty)}
                                  view={(path) => void view(path, liveOwner).catch(fail)}
                                  quoteTarget={quoteTarget}
                                  pageReplies={config.pageReplies}
                                  needsHuman={needsHuman}
                                  openPalette={() => {
                                    select(liveOwner.id);
                                    openPalette();
                                  }}
                                  saved={() => {}}
                                  trashed={backToBriefsList}
                                />
                              )}
                            </LiveThreadOwner>
                          )
                        ) : (
                          <PlanStatus
                            kind="brief"
                            entry={planEntry}
                            owner={owner?.id ?? ownerId}
                            retry={() => openPlans.retry(inlineBriefId)}
                          />
                        )}
                      </>
                    )}
                  </>
                )}
                {tab.kind === 'plans' && thread && (
                  <LiveThreads source={liveThreads} fallback={threads}>
                    {(currentThreads) => {
                      const liveIds = new Set(currentThreads.map((entry) => entry.id));
                      return (
                        <PlanList
                          index={
                            plansIndex.index && {
                              ...plansIndex.index,
                              threads: [
                                ...currentThreads,
                                ...plansIndex.index.threads.filter(
                                  (entry) => !liveIds.has(entry.id),
                                ),
                              ],
                              plans: plansIndex.index.plans.filter((plan) => plan.kind !== 'brief'),
                            }
                          }
                          error={plansIndex.error}
                          retry={plansIndex.retry}
                          threadId={thread.id}
                          delegate={thread.delegate}
                          hidden={!visible || workspace.active !== tab.id}
                          needs={needsHuman}
                          selectThread={select}
                          open={openPlan}
                          create={() =>
                            openWorkspaceTab({
                              id: `new-plan:${thread.id}`,
                              kind: 'new-plan',
                              threadId: thread.id,
                            })
                          }
                        />
                      );
                    }}
                  </LiveThreads>
                )}
                {tab.kind === 'needs' && (
                  <LiveThreads source={liveThreads} fallback={threads}>
                    {(currentThreads) => (
                      <StatusBoard
                        needs={needsHuman}
                        threads={currentThreads}
                        warps={warps}
                        selectedThreadId={thread?.id}
                        active={visible && workspace.active === tab.id}
                        focusEvent={statusEvent}
                        openEvent={
                          openStatusEvent ??
                          ((event) => {
                            if (event.recordThreadId)
                              openNeed(event.recordThreadId, event.itemId ?? undefined);
                          })
                        }
                        openThread={openNeed}
                        filesOf={filesOf}
                        openWarp={(id) => openWarp?.(id)}
                        openMilestone={(threadId, id) => void openMilestone(threadId, id)}
                        fail={fail}
                      />
                    )}
                  </LiveThreads>
                )}
                {tab.kind === 'simulator' && (
                  <Suspense fallback={null}>
                    <LiveThreads source={liveThreads} fallback={threads}>
                      {(currentThreads) => (
                        <SimulatorPane
                          active={visible && workspace.active === tab.id}
                          agentDevices={agentSimulators}
                          agentActivity={agentSimulatorActivity}
                          thread={thread}
                          threads={currentThreads}
                          warps={warps}
                          select={select}
                        />
                      )}
                    </LiveThreads>
                  </Suspense>
                )}
                {tab.kind === 'analytics' && (
                  <LiveThreads source={liveThreads} fallback={threads}>
                    {(currentThreads) => (
                      <Analytics
                        warps={warps}
                        threads={currentThreads}
                        active={visible && workspace.active === tab.id}
                        openThread={openNeed}
                      />
                    )}
                  </LiveThreads>
                )}
                {tab.kind === 'memory' && (
                  <LiveThreads source={liveThreads} fallback={threads}>
                    {(currentThreads) => (
                      <Memory
                        threads={currentThreads}
                        thread={thread}
                        enabled={Boolean(config.memory?.enabled)}
                        consumeByDefault={config.memory?.defaults.consume ?? true}
                        setEnabled={(enabled) =>
                          void act({ action: 'set_config', patch: { memory: { enabled } } }).catch(
                            fail,
                          )
                        }
                        select={select}
                        fail={fail}
                      />
                    )}
                  </LiveThreads>
                )}
                {tab.kind === 'daily' && (
                  <LiveThreads source={liveThreads} fallback={threads}>
                    {(currentThreads) => (
                      <Daily
                        active={visible && workspace.active === tab.id}
                        pageReplies={config.pageReplies}
                        threads={currentThreads}
                        warps={warps}
                        focus={focusDaily}
                        select={select}
                        fail={fail}
                        needsHuman={needsHuman}
                        openNeed={openNeed}
                        filesOf={filesOf}
                        quoteTarget={quoteTarget}
                      />
                    )}
                  </LiveThreads>
                )}
                {(tab.kind === 'plan' || tab.kind === 'new-plan') && (
                  <>
                    {planEntry?.error && !planEntry.offline && plan && (
                      <div className="plan-load-warning" role="alert">
                        <span>
                          Couldn't refresh this {isBriefTab ? 'brief' : 'plan'}: {planEntry.error}
                        </span>
                        <button
                          onClick={() => tab.kind === 'plan' && openPlans.retry(tab.artifactId)}
                        >
                          Retry
                        </button>
                      </div>
                    )}
                    {isBriefTab && (
                      <BriefBar
                        brief={briefMeta?.kind === 'brief' ? briefMeta : undefined}
                        owner={owner}
                        warp={ownerWarp}
                        warpCaptain={ownerWarpCaptain}
                        onOpenBriefsTab={() => goToBriefsTab(tab.id)}
                        onOpenOwner={owner ? () => openBriefOwner(owner.id, tab) : undefined}
                        onOpenWarpCaptain={
                          ownerWarpCaptain
                            ? () => openBriefOwner(ownerWarpCaptain.id, tab)
                            : undefined
                        }
                        onReference={
                          referenceBrief && briefMeta?.kind === 'brief'
                            ? () => referenceBrief(briefMeta)
                            : undefined
                        }
                        downloads={
                          briefMeta?.kind === 'brief'
                            ? (anchor) => briefDownloads(briefMeta, owner, anchor, fail)
                            : undefined
                        }
                        onToggleArchive={
                          briefMeta?.kind === 'brief'
                            ? (archived) => archiveBrief(briefMeta, archived, tab)
                            : undefined
                        }
                        viewSlot={workspace.active === tab.id ? setBriefView : undefined}
                      />
                    )}
                    {owner && (plan || tab.kind === 'new-plan') ? (
                      <>
                        {!!plan?.previousOwners?.length && (
                          <div className="plan-provenance">
                            Owned by{' '}
                            <button
                              onClick={() => {
                                select(owner.id);
                              }}
                            >
                              {owner.title}
                            </button>
                            {' · Delegated from '}
                            {plan.previousOwners.map((id, position) => (
                              <span key={id}>
                                {position > 0 && ', '}
                                <button
                                  onClick={() => {
                                    select(id);
                                  }}
                                >
                                  {threads.find((thread) => thread.id === id)?.title ?? id}
                                </button>
                              </span>
                            ))}
                          </div>
                        )}
                        {mountBriefEditor && (
                          <LiveThreadOwner
                            key={plan?.id ?? owner.id}
                            source={liveThreads}
                            ownerId={owner.id}
                            fallback={owner}
                          >
                            {(liveOwner) => (
                              <PlanPane
                                thread={liveOwner}
                                plan={plan}
                                commands={commandsFor(tab.id)}
                                viewActions={
                                  workspace.active !== tab.id
                                    ? null
                                    : isBriefTab
                                      ? briefView
                                      : viewActions
                                }
                                documentActions={
                                  workspace.active !== tab.id
                                    ? null
                                    : isBriefTab
                                      ? briefView
                                      : documentIcons
                                }
                                hideShare={isBriefTab}
                                active={visible && workspace.active === tab.id}
                                changed={(dirty, name) => editorChanged(tab.id, dirty, name)}
                                view={(path) => void view(path, liveOwner).catch(fail)}
                                quoteTarget={quoteTarget}
                                pageReplies={config.pageReplies}
                                needsHuman={needsHuman}
                                openPalette={() => {
                                  select(liveOwner.id);
                                  openPalette();
                                }}
                                saved={(plan) => {
                                  if (tab.kind === 'new-plan')
                                    change((state) => {
                                      const savedTab: WorkspaceTab = {
                                        id: `plan:${plan.id}`,
                                        kind: 'plan',
                                        artifactId: plan.id,
                                        threadId: plan.threadId,
                                        artifactKind: plan.kind,
                                      };
                                      const current = state.tabs.find((item) => item.id === tab.id);
                                      return current?.pinned
                                        ? replaceTab(state, tab.id, savedTab, { activate: true })
                                        : openTab(closeTab(state, tab.id), savedTab);
                                    }, true);
                                }}
                                trashed={() => change((state) => closeTab(state, tab.id))}
                              />
                            )}
                          </LiveThreadOwner>
                        )}
                      </>
                    ) : (
                      <PlanStatus
                        kind={isBriefTab ? 'brief' : 'plan'}
                        entry={planEntry}
                        owner={owner?.id ?? ownerId}
                        retry={() => tab.kind === 'plan' && openPlans.retry(tab.artifactId)}
                      />
                    )}
                  </>
                )}
                {tab.kind === 'reader' && (
                  <DocumentReader
                    threadId={tab.threadId}
                    itemId={tab.itemId}
                    fallbackTitle={tab.title}
                    recipientId={tab.recipientId}
                    at={tab.at}
                    openDocument={stableOpenReaderLink}
                    onBackToChat={takeover ? showChat : inSheet ? revealChat : undefined}
                    canSaveBrief={Boolean(owner && !owner.provisional && !owner.deleted)}
                    ownerHost={owner?.host}
                    quoteTarget={quoteTarget}
                  />
                )}
                {tab.kind === 'browser' && (
                  <BrowserPage
                    tab={tab}
                    active={visible && workspace.active === tab.id}
                    update={(patch) => patchBrowserTab(tab.id, patch)}
                    fail={fail}
                  />
                )}
                {tab.kind === 'image' && (
                  <ImagePreview
                    key={`${tab.id}:${reopenNonce[tab.id] ?? 0}`}
                    src={pathReference(tab.path)}
                    cwd={tab.cwd}
                    host={tab.host}
                    alt={title(tab)}
                    variant="document"
                  />
                )}
                {tab.kind === 'pdf' && (
                  <PdfViewer
                    key={`${tab.id}:${reopenNonce[tab.id] ?? 0}`}
                    path={tab.path}
                    cwd={tab.cwd}
                    host={tab.host}
                    threadId={tabFileSameHost ? thread?.id : undefined}
                    actionsTarget={visible && isActiveTab ? viewActions : null}
                    errorChanged={(failed) => tabErrorChanged(tab.id, failed)}
                    fail={fail}
                  />
                )}
                {tab.kind === 'external' && (
                  <div className="file-unavailable">
                    <p>
                      {tab.reason === 'binary'
                        ? 'This file isn’t a text document.'
                        : /\.html?$/i.test(tab.path)
                          ? 'This page is too large to show here.'
                          : /\.pdf$/i.test(tab.path)
                            ? 'This PDF is too large to show here (64 MiB limit).'
                            : 'This file is too large for the editor (2 MiB limit).'}
                    </p>
                    <p className="muted">{tab.path}</p>
                    <div className="actions">
                      {tab.host === null && (
                        <button
                          type="button"
                          onClick={() => {
                            void invoke('open_external_file', {
                              path: tab.path,
                              cwd: tab.cwd,
                              host: tab.host,
                            }).catch(fail);
                          }}
                        >
                          Open in default app
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() => void copyLinkPath(tab.path, null).catch(fail)}
                      >
                        Copy path
                      </button>
                      <button
                        type="button"
                        onClick={() => closeWorkspaceTabs((state) => closeTab(state, tab.id))}
                      >
                        Cancel
                      </button>
                    </div>
                  </div>
                )}
                {tab.kind === 'file' && (
                  <Suspense fallback={<p role="status">Opening editor…</p>}>
                    <FileEditor
                      key={`${tab.id}:${reopenNonce[tab.id] ?? 0}`}
                      path={tab.path}
                      viewActions={workspace.active === tab.id ? viewActions : null}
                      fileActions={workspace.active === tab.id ? documentIcons : null}
                      threadId={tabFileSameHost ? thread?.id : undefined}
                      threadFlags={tabFileSameHost ? thread?.flags : undefined}
                      threadDeleted={tabFileSameHost ? Boolean(thread?.deleted) : false}
                      openDocument={(path) =>
                        void view(path, thread, tab.cwd, tabMachine(tab)).catch(fail)
                      }
                      quoteTarget={quoteTarget}
                      pageReplies={config.pageReplies}
                      commands={commandsFor(tab.id)}
                      renamed={(document) =>
                        change(
                          (state) =>
                            replaceTab(state, tab.id, {
                              ...tab,
                              id: `file:${fileKey(tab.cwd, document.path, tab.host ?? undefined)}`,
                              path: document.path,
                            }),
                          true,
                        )
                      }
                      cwd={tab.cwd}
                      host={tab.host}
                      active={visible && workspace.active === tab.id}
                      location={tab.location}
                      alternateHost={tab.alternateHost}
                      onOpenAlternate={(alternate) =>
                        runOpenMachineFile({
                          path: alternate.path,
                          host: alternate.host,
                          location: tab.location
                            ? { line: tab.location.line, column: tab.location.column }
                            : undefined,
                          threadId: thread?.id,
                          alternateHost: { host: tab.host, path: tab.path },
                        })
                      }
                      dirtyChanged={(dirty) => editorChanged(tab.id, dirty)}
                      errorChanged={(failed) => tabErrorChanged(tab.id, failed)}
                    />
                  </Suspense>
                )}
              </div>
            );
          })}
          <ChatFind
            threadId={thread?.id ?? ''}
            viewport={findViewportRef}
            content={findContentRef}
            frame={findFrameRef}
            handle={chatFind}
            label="Find in document"
            active={
              visible &&
              !!activeTab &&
              activeTab.kind !== 'browser' &&
              activeTab.kind !== 'image' &&
              activeTab.kind !== 'pdf'
            }
            overSheet={inSheet}
            targetKey={`${workspace.active}:${activeTab?.kind === 'briefs' ? (activeTab.briefId ?? '') : ''}:${findTargetRevision}`}
            onOpenChange={handleFindOpenChange}
          />
        </div>
        {tabSearchOpen && (
          <TabSearch
            anchor={tabSearchAnchorRef}
            openTabs={openTabSearchEntries}
            closedTabs={closedTabSearchEntries}
            onSelectOpen={(id) => {
              const sameActive = visible && latestWorkspace.current.active === id;
              if (!visible) reveal();
              change((state) => ({ ...state, active: id }));
              if (sameActive) {
                pane.current
                  ?.querySelector<HTMLElement>('.workspace-panel:not([hidden]) .cm-content')
                  ?.focus();
              }
            }}
            onCloseOpen={(id) => {
              closeTabClicked(id);
            }}
            onReopenClosed={(tab) => {
              if (!visible) reveal();
              openWorkspaceTab(tab);
            }}
            close={() => setTabSearchOpen(false)}
          />
        )}
        {tabMenu &&
          (() => {
            const menuTab = tabs.find((item) => item.id === tabMenu.tab.id) ?? tabMenu.tab;
            const menuShareKey = shareKeyForTab(menuTab);
            const menuArtifactId =
              menuTab.kind === 'briefs'
                ? menuTab.briefId
                : menuTab.kind === 'plan'
                  ? menuTab.artifactId
                  : undefined;
            const menuArtifact = menuArtifactId ? artifactMetadata(menuArtifactId) : undefined;
            const menuBrief = menuArtifact?.kind === 'brief' ? menuArtifact : undefined;
            const hasOtherClosableTabs = tabs.some(
              (item) => !(item.id in closingTabs) && !item.pinned && item.id !== menuTab.id,
            );
            return createPortal(
              <ContextMenu ref={tabMenuRef} x={tabMenu.x} y={tabMenu.y} className="editor-tab-menu">
                {(menuTab.kind === 'file' ||
                  menuTab.kind === 'image' ||
                  menuTab.kind === 'pdf' ||
                  menuTab.kind === 'external' ||
                  menuTab.kind === 'plan') && (
                  <button
                    role="menuitem"
                    title={
                      menuTab.kind === 'plan'
                        ? 'Copy path to a Markdown snapshot of the saved document'
                        : 'Copy absolute file path'
                    }
                    onClick={() => {
                      setTabMenu(undefined);
                      if (
                        menuTab.kind === 'file' ||
                        menuTab.kind === 'image' ||
                        menuTab.kind === 'pdf' ||
                        menuTab.kind === 'external'
                      )
                        void copyText(menuTab.path).catch(fail);
                      if (menuTab.kind === 'plan')
                        void workflow<string>(menuTab.threadId, 'export_artifact', {
                          id: menuTab.artifactId,
                        })
                          .then(copyText)
                          .catch(fail);
                    }}
                  >
                    Copy path
                  </button>
                )}
                {menuTab.kind === 'file' && tabMenuRemote && (
                  <button
                    role="menuitem"
                    onClick={() => {
                      const remote = tabMenuRemote;
                      setTabMenu(undefined);
                      openLinkRemoteForge(
                        remote.url,
                        thread?.id,
                        config.webLinks?.defaultBrowser === true,
                      );
                    }}
                  >
                    Open on {tabMenuRemote.forge}
                  </button>
                )}
                {localFilePath(menuTab) && (
                  <button
                    role="menuitem"
                    onClick={() => {
                      const path = localFilePath(menuTab);
                      setTabMenu(undefined);
                      if (path) revealClicked(path);
                    }}
                  >
                    Reveal in Finder
                  </button>
                )}
                {menuShareKey && (
                  <button
                    role="menuitem"
                    onClick={() => {
                      setTabMenu(undefined);
                      shareTabClicked(menuTab);
                    }}
                  >
                    Share
                  </button>
                )}
                {menuBrief &&
                  briefDownloads(
                    menuBrief,
                    resolveTabOwner(menuTab, menuBrief).owner,
                    tabMenu.anchor,
                    fail,
                  ).map(({ label, run }) => (
                    <button
                      key={label}
                      role="menuitem"
                      onClick={() => {
                        setTabMenu(undefined);
                        run();
                      }}
                    >
                      {label}
                    </button>
                  ))}
                {tabMenuCommands && (
                  <>
                    <button
                      role="menuitem"
                      onClick={() => {
                        setRenameError('');
                        setRename({ tab: menuTab, name: tabMenuCommands.name });
                        setTabMenu(undefined);
                      }}
                    >
                      Rename…
                    </button>
                    {tabMenuCommands.actions.map((action) => (
                      <button
                        key={action.label}
                        role="menuitem"
                        disabled={action.disabled}
                        onClick={() => {
                          action.run();
                          setTabMenu(undefined);
                        }}
                      >
                        {action.label}
                      </button>
                    ))}
                    <hr />
                  </>
                )}
                <button
                  role="menuitem"
                  onClick={() => {
                    setTabPinned(menuTab.id, !menuTab.pinned);
                    setTabMenu(undefined);
                  }}
                >
                  {menuTab.pinned ? 'Unpin tab' : 'Pin tab'}
                </button>
                <button
                  role="menuitem"
                  onClick={() => {
                    closeTabClicked(menuTab.id);
                    setTabMenu(undefined);
                  }}
                >
                  Close tab
                </button>
                <button
                  role="menuitem"
                  disabled={!hasOtherClosableTabs}
                  onClick={() => {
                    closeOtherTabsClicked(menuTab.id);
                    setTabMenu(undefined);
                  }}
                >
                  Close other tabs
                </button>
              </ContextMenu>,
              window.document.body,
            );
          })()}
        {rename &&
          createPortal(
            <div
              className="modal-backdrop"
              onKeyDown={(event) => {
                if (event.key === 'Escape' && !renaming) {
                  event.stopPropagation();
                  setRename(undefined);
                }
              }}
            >
              <form
                className="modal editor-rename"
                role="dialog"
                aria-label="Rename document"
                aria-modal="true"
                onSubmit={(event) => {
                  event.preventDefault();
                  const command = commandsFor(rename.tab.id).current;
                  if (!command || renaming) return;
                  if (rename.name === command.name) {
                    setRename(undefined);
                    return;
                  }
                  if (rename.tab.kind === 'file') {
                    const destination =
                      rename.tab.path.slice(0, rename.tab.path.lastIndexOf('/') + 1) + rename.name;
                    if (
                      workspace.tabs.some(
                        (tab) =>
                          tab.kind === 'file' &&
                          tab.id !== rename.tab.id &&
                          tab.path === destination,
                      )
                    ) {
                      setRenameError('Close the existing editor for this path before renaming.');
                      return;
                    }
                  }
                  setRenaming(true);
                  setRenameError('');
                  void command
                    .rename(rename.name)
                    .then(() => setRename(undefined))
                    .catch((error) => setRenameError(String(error)))
                    .finally(() => setRenaming(false));
                }}
              >
                <h2>Rename</h2>
                <input
                  autoFocus
                  aria-label="Name"
                  value={rename.name}
                  disabled={renaming}
                  onFocus={(event) => event.currentTarget.select()}
                  onChange={(event) => setRename({ ...rename, name: event.target.value })}
                />
                {renameError && <p role="alert">{renameError}</p>}
                <div className="actions">
                  <button type="button" disabled={renaming} onClick={() => setRename(undefined)}>
                    Cancel
                  </button>
                  <button className="primary" disabled={renaming || !rename.name.trim()}>
                    Rename
                  </button>
                </div>
              </form>
            </div>,
            window.document.body,
          )}
        {milestone && (milestone.threadId || thread) && (
          <MilestoneEditor
            value={milestone}
            close={() => setMilestone(undefined)}
            save={async (input) => {
              await workflow(milestone.threadId ?? thread!.id, 'milestone', input);
              setMilestone(undefined);
            }}
          />
        )}
      </aside>
    </OpenBrief>
  );
}

function PlanStatus({
  kind = 'plan',
  entry,
  owner,
  retry,
}: {
  kind?: 'plan' | 'brief';
  entry?: PlanEntry;
  owner?: string;
  retry(): void;
}) {
  const label = kind === 'brief' ? 'brief' : 'plan';
  const capitalized = kind === 'brief' ? 'Brief' : 'Plan';
  if (entry?.plan === null)
    return (
      <p className="document-body muted" role="status">
        {capitalized} not found. It may have been deleted on this host.
      </p>
    );
  if (entry?.plan)
    return (
      <p className="document-body document-error" role="alert">
        The thread that owns this {label} ({owner}) is not on this host.
      </p>
    );
  if (entry?.error)
    return (
      <div className="document-body" role="alert">
        <div className="plan-load-error">
          <p>
            {entry.offline
              ? `Can't reach the host to load this ${label}`
              : `Couldn't load this ${label}`}
            : {entry.error}
          </p>
          <button onClick={retry}>Retry</button>
        </div>
      </div>
    );
  return (
    <p className="document-body muted" role="status">
      Loading {label}…
    </p>
  );
}

/** The host of `url`, or all of it where it is not an address. */
function host(url: string): string {
  try {
    return new URL(url).host || url;
  } catch {
    return url;
  }
}

/** The empty pane's rows for what the strip's "+" offers: New browser tab and each view. */
function ViewRows({ views }: { views: MenuAction[] }) {
  return views.map((action, index) => (
    <Fragment key={action.label}>
      {(action.separator || index === 0) && <hr />}
      <button aria-label={action.label} onClick={action.run}>
        <svg viewBox="0 0 20 20" aria-hidden="true">
          <path d={action.icon} />
        </svg>
        <span>{action.label}</span>
        {action.shortcut && <kbd>{action.shortcut}</kbd>}
      </button>
    </Fragment>
  ));
}

/** The strip's "+": a menu of the views and New browser tab, each opening its own tab. */
function ViewMenu({
  views,
  end,
  hint,
  mark,
  shown,
}: {
  views: MenuAction[];
  /** What the button says under the pointer. */
  hint: string;
  /** Told the menu's element, for a hint to point at. */
  mark?(element: HTMLDivElement | null): void;
  /** Told when the menu opens and closes. */
  shown?(open: boolean): void;
  /** Whether the menu's right edge lines up with the button's, for a button at a row's end. */
  end: boolean;
}) {
  const [at, setAt] = useState<MenuPlace>();
  const toggle = useRef<HTMLButtonElement>(null);
  const open = !!at;
  const tell = useEffectEvent((open: boolean) => shown?.(open));
  useEffect(() => tell(open), [open]);
  return (
    <div className="view-menu" ref={mark}>
      <button
        ref={toggle}
        className="pane-menu-toggle"
        aria-label="Views"
        title={hint}
        aria-haspopup="menu"
        aria-expanded={!!at}
        onClick={(event) => {
          setAt(at ? undefined : (end ? belowEnd : below)(event.currentTarget));
        }}
      >
        <svg viewBox="0 0 20 20" aria-hidden="true">
          <path d="M10 4v12M4 10h12" />
        </svg>
      </button>
      {at && (
        <ActionMenu
          at={at}
          label="Views"
          className="view-menu-items"
          actions={views}
          toggle={toggle}
          close={() => setAt(undefined)}
        />
      )}
    </div>
  );
}
