import {
  type CSSProperties,
  Fragment,
  type ReactNode,
  useCallback,
  useEffect,
  useEffectEvent,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from 'react';
import { WarpDirectory, useWarpDirectory } from './dockDecisions';
import { getExtensionBadge } from './extensions';
import { flushSync } from 'react-dom';
import { moving, settleLayoutMotion } from './layoutMotion';
import { copyText } from './clipboard';
import { favoriteModels, nextFavoriteModel } from './model-favorites';
import {
  captureNavigationView,
  clearLeakedGlobalViews,
  createNavigation,
  NavigationContext,
  savedThreadLocation,
  type Location,
  type NavigationEntry,
  type NavigateOptions,
} from './navigation';
import { attachNavigationInputs, type NavigationDirection } from './navigationInputs';
import { attachUiZoom } from './uiZoom';
import { replayTouchpadPinches } from './touchpadPinch';
import { replayLinuxFileDrops } from './linuxFileDrop';
import { attachFrameKeys } from './frameKeys';
import { attachPagePreviews, onPreviewHistory, WORKSPACE_FRAME_INTERACT } from './pagePreview';
import { deleteThreadNonceAcks } from './HtmlPreview';
import { revokeThreadPageGrants } from './pageBridge';

/**
 * Prunes all persisted per-thread HTML preview data (reply grants, brief ack
 * ledger entries, and native localStorage) on thread deletion.
 */
function clearThreadPageData(threadId: string) {
  revokeThreadPageGrants(threadId);
  deleteThreadNonceAcks(threadId);
  if (!threadId) return;
  void invoke('page_preview_delete_thread', { threadId }).catch((error: unknown) =>
    console.debug('deleting preview localStorage for thread', threadId, error),
  );
}
import { clearPigeons, createPigeonPost } from './pigeonPost';
import { useFileDropZone, type FileDropTarget } from './fileDrop';
import { SessionContext } from './session';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import {
  followNotificationClicks,
  notificationDestination,
  type NotificationTarget,
} from './needNavigation';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { applyFullScreenPreference } from './fullScreenPreference';
import { type FullScreen, type WindowFit, watchWindowFit } from './windowWatch';
import { confirm } from '@tauri-apps/plugin-dialog';
import { ChangeWorkspace } from './ChangeWorkspace';
import { workflow } from './api';
import { watchHistory, type HistoryState } from './localHistory';
import {
  applyIntent,
  applyMetadataEvent,
  baseBefore,
  hideClosing,
  hideDismissedAlerts,
  pruneDismissedAlerts,
  type Intent,
  holdReads,
  shownUnread,
  isLocalAction,
  loadDeferred,
  reapplyPending,
  refusalNote,
  receiveAnswer,
  receiveRow,
  refuse,
  repeatable,
  commandOf,
  isRepeated,
  sendsCommand,
  showingHost,
  saveDeferred,
  pendingThreadFlags,
  settleWithoutHubRev,
  unconfirmedThreads,
} from './state';
import {
  createTranscriptCache,
  shouldStartupPrefetch,
  STARTUP_PREFETCH_LIMIT,
  type TranscriptPage,
} from './transcripts';
import { forgetResolvedAnswer } from './answerUploads';
import { clearDocumentCache } from './documentCache';
import {
  confirm as confirmCreated,
  cancelled,
  confirmedAction,
  confirmedAll,
  confirmedLatest,
  createFailure,
  forget as forgetHeld,
  hold as holdCreated,
  hostInvoke,
  NotCreated,
  threadsNamed,
  unconfirmed as awaitingHost,
  notCreated,
  refuse as refuseCreated,
} from './provisional';
import {
  type Batch,
  type Rows,
  applyBatch,
  emptyPeers,
  emptyRows,
  peerThreadsStore,
  peersOf,
  rowsStore,
  shownOf,
  useInvalidated,
  warpsOf,
} from './rows';
import { dragSidebar } from './sidebarDrag';
import {
  companionThread,
  createSplitStore,
  focusedComposer,
  followSelection,
  keepReveals,
  openBeside,
  otherSide,
  pairPlace,
  pruneSplit,
  shownThreads,
  SPLIT_PANE_MIN,
  swapSplit,
  type PaneReveal,
  type SplitView,
  type SplitSide,
} from './splitView';
import { ThreadPanes } from './ThreadPanes';
import { ThreadFamily } from './ThreadFamily';
import { FirstRun, SetupAppearance, SetupBack } from './FirstRun';
import { SetupPresets } from './HowItWorks';
import { ImportDialog } from './ImportRecent';
import { HostGlyph } from './HostGlyph';
import { coalesceToFrame } from './nextFrame';
import { ChiefHint } from './ChiefHint';
import {
  DELEGATE_TOOLTIP,
  DelegateMark,
  ThreadBadgeMarks,
  ThreadFlagMarks,
  ThreadLabel,
  TitleWarp,
} from './ThreadLabel';
import type { ExtensionMetadata } from './extensions';
import { SidebarTooltips, ThreadTooltip } from './ThreadTooltip';
import { InstantTooltip } from './InstantTooltip';
import { LinkHoverBar } from './LinkHoverBar';
import { dispatchBrowserTab, openInDefaultBrowser } from './linkActions';
import { RetiredThreads } from './RetiredThreads';
import { ownerRuns, ownerSupports, useAttachState, useDaemonCapabilities } from './HostChip';
import { below, type MenuPlace } from './ActionMenu';
import {
  defaultHost,
  fileHost,
  hostIdOf,
  hostName,
  hostWorkspace,
  isLocal,
  loadHosts,
  runsOn,
  selfHostId,
  subscribeHosts,
} from './hosts';
import { ThreadFiles } from './Markdown';
import { agentSimulatorActivity, agentSimulatorDevices } from './simulatorActivity';
import { SidebarPullRequests, ThreadPullRequests } from './ThreadPullRequests';
import { SidebarSimulators, ThreadSimulators } from './ThreadSimulators';
import { SubagentHistory } from './SubagentHistory';
import {
  branchContains,
  createdPosition,
  familyDropPosition,
  keepCreated,
  lastUsedModel,
  retiredThreadGroups,
  threadSegments,
  threadTree,
  type ThreadBranch,
  warpActivity,
  workspaceSource,
} from './threadTree';
import { act, saveThread, type ThreadPatch } from './api';
import { closeSender } from './closes';
import { isLinkError, refusedAsRepeat } from './linkError';
import { windowDoes } from './windowCapabilities';
import { attachReachable, linkEpoch, linkReturns, noteSync } from './linkEpoch';
import { dismissNotice, errorText, reportUnscoped, showNotice } from './report';
import {
  NoticeCards,
  SHORTCUTS_NOT_APPLIED,
  addAppNotice,
  appNotice,
  type AppRaised,
} from './NoticeCards';
import {
  KEY_ACTIONS,
  KeyConfig,
  chords,
  hasCustomHeader,
  imeKey,
  isDisplacedMenuShortcut,
  label,
  openPlace,
  pressed,
  resolve,
} from './keys';
import { ThreadChat, flushDrafts } from './ThreadChat';
import {
  cachedComposerDraft,
  type ComposerDraft,
  hasComposerDraft,
  seedComposerDraft,
  updateComposerDraft,
  useDraftPresence,
} from './composerDrafts';
import {
  REQUEST_OUTCOMES,
  followOutcomes,
  followTranscripts,
  holdsUnsent,
  submit,
  uploading,
  beginFlagChange,
  confirmFlagChange,
  failFlagChange,
  uploadsSettled,
  useAllHeldAnswers,
  withdrawSends,
} from './outbox';
import { quitAfterSaving, setQuitHandler } from './quit';
import { useWaitOwner } from './afterConfirmed';
import {
  CLOSE_IF_UNTITLED,
  closeUnusedThread,
  createLeaves,
  discardsOnLeave,
  KeptThread,
  refuseUnsavedClose,
} from './closeThread';
import { ThreadIndicator, threadIndicatorState, workingLabel } from './ThreadIndicator';
import { ThreadMeta } from './ThreadMeta';
import {
  arrange,
  attention,
  Attention,
  dropPosition,
  FOLD_IDLE_MS,
  needsCount,
  FOCUSES,
  joinLoose,
  savedFocus,
  saveFocus,
  type SidebarFocus,
} from './sidebarFocus';
import { threadWaitLabel } from './ThreadWaits';
import { DestinationNav, DestinationPage } from './DestinationPage';
import { CONVERSATION_MIN, layoutMode, useLayoutMode, useSheets } from './layoutMode';
import {
  buildTrayState,
  pendingTrayControlsKey,
  trayStateKey,
  type PendingTrayControl,
  type TrayOpenTarget,
  type TrayStatePayload,
} from './trayMenu';
import { destinationName, inboxCounts, type Destination } from './destinations';
import { shownNeed } from './citationMarkers';
import {
  NeedsShown,
  markSeen,
  openNeeds,
  pruneResolvedControls,
  readSeenNeeds,
  saveSeenNeeds,
  seenKey,
  threadNeedCounts,
  updateResolvedControls,
} from './NeedsYou';
import {
  OPEN_FILE_FINDER,
  OPEN_WORKSPACE_VIEW,
  openTab,
  savedWorkspace,
  type WorkspaceTab,
} from './workspace';
import {
  findTranscriptItem,
  LinkProblem,
  type LinkPlan,
  parseRiverPilotLink,
  planLink,
  questionOutcome,
  Superseded,
} from './riverPilotLinks';
import {
  createWorkspacePaneStore,
  opensDocument,
  panePerThread,
  paneStart,
  startsOpen,
} from './workspacePane';
import { ThreadSleep } from './SleepDialog';
import { KillDialog, type KillChoice } from './KillDialog';
import { DeleteDialog } from './DeleteDialog';
import {
  anchorFor,
  departure,
  PlacementConfirm,
  standingSubthreads,
  type Departure,
} from './PlacementConfirm';
import { sleepLabel } from './threadSleep';
import {
  Actions,
  DaemonCapabilities,
  DraftRecovery,
  localActions,
  OpenRiverPilotLink,
  OpenBrowserTab,
  OpenBrief,
  OpenSettings,
  OpenThread,
  OpenWarp,
  ThreadDirectory,
  ThreadTitles,
  DecisionBriefs,
  useEscape,
} from './hooks';
import { RecordPane, type WorkspaceFindHandle } from './RecordPane';
import { RenderFailure } from './RenderFailure';
import { EditorTypography } from './editorTypography';
import { editorFontFamily, useEditorFont } from './editorFont';
import { StatusBar } from './StatusBar';
import { StatusDock } from './StatusDock';
import { useChatgpt, useChatgptOffered } from './ChatgptControls';
import { SetupAddProvider } from './SetupAddProvider';
import { Welcome, type WelcomeState } from './Welcome';
import { PrivacyPrompt, promptUpdates } from './PrivacySettings';
import { usePresets } from './ProviderSettings';
import { useModelAvailability } from './model-availability';
import { ensureModelCatalog, HOST_MODELS } from './model-catalog';
import { needsSetup, ProviderSetup, SetupPrompt } from './SetupPrompt';
import { UpdateDialog, useUpdates } from './UpdateControls';
import { DebugPanel } from './DebugPanel';
import { showInlineTabStatus, suggestMyNextMessage } from './draftSuggestion';
import { showToast, Toast } from './Toast';
import { Settings } from './Settings';
import type { SettingTarget } from './settingsIndex';
import { AppliedThemeMode } from './AppliedThemeMode';
import { CustomMenuBar } from './CustomMenuBar';
import { WindowControls, useWindowMaximized } from './WindowControls';
import { WindowResizeEdges } from './WindowResizeEdges';
import { useDetails } from './ThreadHeader';
import { NewThread } from './NewThread';
import { NewThreadBar, startThreadWith } from './NewThreadBar';
import { SearchBox, SearchPane, type SearchPaneHandle } from './SearchPane';
import { RenameDialog } from './RenameDialog';
import { WarpDialog, type WarpDialogTarget } from './WarpDialog';
import { workRange } from './workLog';
import { threadStyleProperties, warpStyleProperties } from './warpStyle';
import { modelWindow, Palette, windowChoices } from './Palette';
import { CommandPalette } from './CommandPalette';
import { modelEffort, modelEfforts, threadContextWindow } from './models';
import { ContextMenu } from './ContextMenu';
import { ContentContextMenu, type ContentContextMenuHandle } from './ContentContextMenu';
import { movable, ThreadMenus } from './threadMenu';
import {
  pendingToast,
  type ResumeAllResult,
  resumeAllResult,
  type StopAllResult,
  stopAllPlan,
  stopAllThreads,
} from './stopAll';
import {
  CYCLE_HOST,
  HandoffPicker,
  HOST_MENU_SHOWS,
  NEW_THREAD_ON,
  type NewThreadOn,
} from './HostSegment';
import { FIND_IN_CHAT, findFieldFocused } from './ChatFind';
import { OfflineHosts } from './OfflineHosts';
import { RepoUrls } from './githubRepositories';
import {
  defaultConfig,
  type Action,
  type ActivityEvent,
  type Config,
  type Item,
  type NeedsHuman,
  type NeedsYouNotice,
  type OutstandingRequest,
  type PlanSummary,
  type Project,
  type QueuedMessage,
  type RuntimeEvent,
  type Snapshot,
  type Thread,
  type ThreadActivity,
  type Warp,
} from './types';

type Menu = {
  id: string;
  x: number;
  y: number;
  warp?: boolean;
  pair?: boolean;
};

const PLACEMENTS: {
  placement: Thread['placement'];
  verb: string;
  icon: ReactNode;
}[] = [
  {
    placement: 'active',
    verb: 'Activate',
    icon: <path d="M4 2.5v9l7-4.5z" fill="currentColor" />,
  },
  {
    placement: 'backlog',
    verb: 'Backlog',
    icon: (
      <>
        <rect x="3" y="2.5" width="2.6" height="9" rx="0.6" fill="currentColor" />
        <rect x="8.4" y="2.5" width="2.6" height="9" rx="0.6" fill="currentColor" />
      </>
    ),
  },
  {
    placement: 'retired',
    verb: 'Retire',
    icon: (
      <>
        <rect
          x="1.75"
          y="2.25"
          width="10.5"
          height="2.5"
          rx="0.6"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.2"
        />
        <path d="M2.75 4.75v6.5h8.5v-6.5" fill="none" stroke="currentColor" strokeWidth="1.2" />
        <path d="M5.5 7.25h3" stroke="currentColor" strokeWidth="1.2" strokeLinecap="round" />
      </>
    ),
  },
];

const WARP_FOLD_KEY = 'river-pilot-warp-collapsed:';
/**
 * How long after a pill dragged out of a split moves that the other thread
 * takes the pair's place: long enough for the move to show in the order.
 */
const FOLLOW_MS = 100;
/** A pane of a split that has no workspace pane actions to show. */
/** Before the daemon resolves any workspace's repository. */
const noRepoUrls: Record<string, string> = {};
const SEARCH_QUERY_KEY = 'river-pilot-search-query';

function PaneIcon({ side }: { side: 'left' | 'right' }) {
  return (
    <svg viewBox="0 0 16 16" width="15" height="15" aria-hidden="true">
      <rect
        x="1.5"
        y="2.5"
        width="13"
        height="11"
        rx="2.5"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.2"
      />
      <line
        x1={side === 'left' ? 6 : 10}
        x2={side === 'left' ? 6 : 10}
        y1="2.5"
        y2="13.5"
        stroke="currentColor"
        strokeWidth="1.2"
      />
    </svg>
  );
}

/**
 * How long a thread out of view stays shown read while the host's read is
 * unseen. A selection superseded before the host ran it is never read, and
 * the row then goes back to what the host last said.
 */
const HOLD_AFTER_LEAVE_MS = 10_000;
/** How long a sent edit waits for its host before its row says it is not confirmed yet. */
const UNCONFIRMED_MS = 30_000;
const EMPTY_QUEUED: QueuedMessage[] = [];
const EMPTY_REQUESTS: OutstandingRequest[] = [];

/**
 * Fills required provider configuration omitted by a slightly older daemon
 * while preserving absent optional capability fields (such as `chat`,
 * `chatTables`, `titleBar`, or `signIns`) that Settings uses to hide
 * unsupported controls.
 */
function mergeConfig(incoming: Partial<Config> | undefined): Config {
  if (!incoming) return defaultConfig;
  return {
    ...incoming,
    providers: incoming.providers ?? defaultConfig.providers,
  } as Config;
}

function threadDragStructure(threads: readonly Thread[]): string {
  return JSON.stringify(
    threads.map((thread) => [
      thread.id,
      thread.parent,
      thread.position,
      thread.placement,
      thread.warp,
      thread.delegation === 'finished',
    ]),
  );
}
/** How long a bootstrap the link interrupted waits before it reads the rows again. */
const BOOTSTRAP_RETRY_MS = 1_000;

/** Set once the user has seen where the Chief of Staff is, or turned down setting one up. */
const CHIEF_HINT_KEY = 'river-pilot-chief-hint';

export function App() {
  useDraftPresence();
  const editorFont = useEditorFont();
  const updates = useUpdates();
  // The dev-only Debug surfaces (the inspector, its palette commands and the
  // inline Tab status) show only in a build that is not a signed release:
  // `development`, as the app reports it (`update::signed`), or a Vite dev
  // server. The app's own Debug menu and `next_message_debug` hold to the
  // same rule.
  const devDebug = Boolean(updates.status?.development || import.meta.env.DEV);
  const instanceName = updates.status?.instanceName;
  useEffect(() => {
    if (instanceName) document.title = instanceName;
  }, [instanceName]);
  const [welcome, setWelcome] = useState<WelcomeState | null>(null);
  // Where the setup wizard is once a folder is chosen: still on the folder until Continue,
  // the theme, or the provider. A launch that already has its folder resumes at the provider.
  const [setupStep, setSetupStep] = useState<'folder' | 'appearance' | 'connect'>('connect');
  const dismissWelcome = useCallback(async () => {
    await invoke('backend', { method: 'dismiss_welcome', params: {} });
    setWelcome((value) => (value ? { ...value, dismissed: true } : value));
  }, []);
  const [state, setState] = useState<Snapshot>({
    threads: [],
    items: [],
    queued: [],
    activity: {},
    alerts: {},
  });
  // The committed state, for a catch-up to diff against outside render.
  const stateRef = useRef(state);
  useEffect(() => {
    stateRef.current = state;
  }, [state]);
  const [transcripts] = useState(() =>
    createTranscriptCache(
      (threadId, before) =>
        hostInvoke<TranscriptPage>('transcript_page', { threadId, before, allowStale: true }),
      undefined,
      (threadId, host) => {
        const local = selfHostId();
        if (host && local && host !== local) return true;
        if (peerThreadsStore.get().some((entry) => entry.id === threadId)) return true;
        const row = stateRef.current.threads.find((entry) => entry.id === threadId);
        return Boolean(row?.host && local && row.host !== local);
      },
    ),
  );
  useLayoutEffect(() => followTranscripts(transcripts), [transcripts]);
  const [warps, setWarps] = useState<Warp[]>([]);
  const [closable, setClosable] = useState<ReadonlySet<string>>(() => new Set());
  const [focus, setFocus] = useState<SidebarFocus>(savedFocus);
  // The fold weighs how long a thread has sat unused, so it looks again each minute.
  const [foldClock, setFoldClock] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setFoldClock(Date.now()), 60_000);
    return () => clearInterval(timer);
  }, []);
  /** Groups whose quiet threads the user unfolded, by warp ID, or '' for threads outside any warp. */
  const [unfolded, setUnfolded] = useState<ReadonlySet<string>>(new Set());
  const [collapsedWarps, setCollapsedWarps] = useState(
    () =>
      new Set(
        Object.keys(localStorage)
          .filter((key) => key.startsWith(WARP_FOLD_KEY) && localStorage.getItem(key) === 'true')
          .map((key) => key.slice(WARP_FOLD_KEY.length)),
      ),
  );
  const setWarpCollapsed = useCallback((id: string, collapsed: boolean) => {
    if (collapsed) localStorage.setItem(`${WARP_FOLD_KEY}${id}`, 'true');
    else localStorage.removeItem(`${WARP_FOLD_KEY}${id}`);
    setCollapsedWarps((current) => {
      const next = new Set(current);
      if (collapsed) next.add(id);
      else next.delete(id);
      return next;
    });
  }, []);
  const [renamingWarp, setRenamingWarp] = useState<{ id: string; value: string }>();
  const [initialized, setInitialized] = useState(false);
  // Whether a bootstrap read the rows and the snapshot: `initialized` is also set when one fails,
  // so the window stops waiting, though it then knows none of the threads.
  const [loaded, setLoaded] = useState(false);
  const attach = useAttachState();
  const attachRef = useRef(attach);
  attachRef.current = attach;
  const daemonCapabilities = useDaemonCapabilities(attach);
  // A message this window delivered settles on its owner's word where it
  // stands, when this window's daemon and the owner both say so
  // (`followOutcomes`); on its queue listing when either is older.
  useEffect(
    () =>
      followOutcomes((threadId) => {
        const hub = ownerRuns(undefined, REQUEST_OUTCOMES, daemonCapabilities);
        if (hub === false) return 'legacy';
        const thread = stateRef.current.threads.find((each) => each.id === threadId);
        const owner = thread && ownerRuns(thread.host, REQUEST_OUTCOMES, daemonCapabilities);
        if (hub === undefined || owner === undefined) return undefined;
        return owner ? 'signal' : 'legacy';
      }),
    [daemonCapabilities],
  );
  /** What this window's daemon runs, while connected to it: an edit made meanwhile goes bare. */
  const capabilities = useRef(daemonCapabilities);
  const connected = attach.state === 'connected';
  useEffect(() => {
    capabilities.current = connected ? daemonCapabilities : [];
  }, [connected, daemonCapabilities]);
  const suggestPrefetch = suggestMyNextMessage.use() === 'on';
  useEffect(() => {
    if (!connected || !daemonCapabilities.includes('next_message_prefetch')) return;
    // The window's Tab choice controls whether the daemon prepares suggestions
    // in the background (still quiet while no Tab completion model is chosen).
    void invoke('set_next_message_prefetch', { enabled: suggestPrefetch }).catch(reportUnscoped);
  }, [suggestPrefetch, connected, daemonCapabilities]);
  const startupTranscript = useRef<(() => void) | undefined>(undefined);
  const fileDrop = useRef<FileDropTarget | null>(null);
  const fileDropZone = useFileDropZone(fileDrop);
  const registerFileDrop = useCallback((target: FileDropTarget) => {
    fileDrop.current = target;
    return () => {
      if (fileDrop.current === target) fileDrop.current = null;
    };
  }, []);
  useEffect(() => {
    if (!initialized) return;
    startupTranscript.current?.();
    startupTranscript.current = undefined;
  }, [initialized]);
  const [config, setConfig] = useState<Config>(defaultConfig);
  const [extensionMetadata, setExtensionMetadata] = useState<ExtensionMetadata | null>(null);
  const pigeons = useRef(false);
  useEffect(() => {
    pigeons.current = config.pigeonPost;
    if (!config.pigeonPost) clearPigeons();
  }, [config.pigeonPost]);
  const [configPath, setConfigPath] = useState('');
  const [home, setHome] = useState('');
  const [navigation] = useState(() =>
    createNavigation(
      savedThreadLocation(localStorage.getItem('river-pilot-selected') ?? ''),
      sessionStorage,
      captureNavigationView,
    ),
  );
  const navigationState = useSyncExternalStore(navigation.subscribe, navigation.getState);
  const entry = navigationState.current;
  const navigationContext = useMemo(() => ({ history: navigation, entry }), [navigation, entry]);
  const location = navigationState.current.location;
  const selected = location.thread ?? '';
  const selectedRef = useRef(selected);
  useEffect(() => {
    const sync = () => {
      selectedRef.current = navigation.getState().current.location.thread ?? '';
      localStorage.setItem('river-pilot-selected', selectedRef.current);
    };
    sync();
    return navigation.subscribe(sync);
  }, [navigation]);
  useEffect(() => navigation.bind(window), [navigation]);
  useEffect(
    () => onPreviewHistory((delta, key) => navigation.onSubframeTraversal(delta, key)),
    [navigation],
  );
  const [splitStore] = useState(() => createSplitStore(localStorage));
  const storedSplit = useSyncExternalStore(splitStore.subscribe, splitStore.get);
  // The focused pane always holds the selection: selecting a thread in a
  // pane focuses that pane, and any other thread replaces the focused one.
  useEffect(() => {
    const follow = () => {
      const id = navigation.getState().current.location.thread ?? '';
      const retired =
        stateRef.current.threads.find((entry) => entry.id === id)?.placement === 'retired';
      splitStore.set(followSelection(splitStore.get(), id, retired));
    };
    follow();
    return navigation.subscribe(follow);
  }, [navigation, splitStore]);
  // While the setup wizard has the window, Back goes back through its steps: each step offers
  // its way back (`SetupBack`), and there is nothing to go forward to.
  const settingUpNow = useRef(false);
  const setupBack = useRef<(() => void) | undefined>(undefined);
  const [setupHasBack, setSetupHasBack] = useState(false);
  const offerSetupBack = useCallback((back?: () => void) => {
    setupBack.current = back;
    setSetupHasBack(!!back);
  }, []);
  /** Back or Forward, from the title bar or a shortcut; false where there was nowhere to go. */
  const goHistory = useCallback(
    (direction: NavigationDirection) => {
      if (!settingUpNow.current) return navigation.go(direction);
      if (direction !== 'back' || !setupBack.current) return false;
      setupBack.current();
      return true;
    },
    [navigation],
  );
  useEffect(() => attachNavigationInputs(window, goHistory, config), [goHistory, config]);
  useEffect(() => {
    window.addEventListener('pagehide', navigation.save);
    return () => window.removeEventListener('pagehide', navigation.save);
  }, [navigation]);
  /** New Thread is open, with the host the user picked for it, if any. */
  const [creating, setCreating] = useState<false | { host?: string }>(false);
  // The Import sessions dialog.
  const [importing, setImporting] = useState(false);
  const [warpDialog, setWarpDialog] = useState<WarpDialogTarget>();
  /** A thread renamed from where its row is not on screen. */
  const [renameDialog, setRenameDialog] = useState<Thread>();
  const [renaming, setRenaming] = useState<{ id: string; value: string }>();
  const [sleeping, setSleeping] = useState<Thread>();
  const [killing, setKilling] = useState<string>();
  const killThread = state.threads.find((thread) => thread.id === killing);
  const [deleting, setDeleting] = useState<string>();
  const deleteThread = state.threads.find((thread) => thread.id === deleting);
  /** A persistent thread's move the user asked for, held for `PlacementConfirm`'s confirmation. */
  const [confirmingMove, setConfirmingMove] = useState<{
    /** Which confirmation this is: a later move replaces it, and nothing of this one closes that. */
    key: number;
    thread: Thread;
    departure: Departure;
    /** The persistent subthreads that retire with it. */
    subthreads: string[];
    /** Where the control that asked is; see `anchorFor`. */
    anchor?: DOMRect;
    /** What had focus before the first of the confirmations that replaced one another opened. */
    returnFocus: Element | null;
    run(): Promise<unknown>;
  }>();
  const moveKey = useRef(0);
  /** Closes confirmation `key`, if it is still the one open. */
  const closeMove = useCallback(
    (key: number) => setConfirmingMove((current) => (current?.key === key ? undefined : current)),
    [],
  );
  /** The row the thread's context menu was opened on, which its moves point back to. */
  const menuRow = useRef<Element | undefined>(undefined);
  const [stopping, setStopping] = useState<ReadonlySet<string>>(() => new Set());
  const [changingWorkspace, setChangingWorkspace] = useState<string>();
  const workspaceThread = state.threads.find((thread) => thread.id === changingWorkspace);
  const [history, setHistory] = useState<Thread>();
  const [launched, setLaunched] = useState<Project>();
  const destination = location.destination;
  // A destination takes the main pane, so nothing there is a conversation.
  const activity = !!destination;
  const showDestination = useCallback(
    (destination?: Destination) => {
      navigation.navigate({ ...navigation.getState().current.location, destination });
    },
    [navigation],
  );
  /** Whether `destination` is what the main pane shows. */
  const destinationShows = useCallback(
    (destination: Destination) =>
      navigation.getState().current.location.destination === destination,
    [navigation],
  );
  const [workDates, setWorkDates] = useState(() => workRange('seven'));
  const [workspaceActions, setWorkspaceActions] = useState<HTMLDivElement | null>(null);
  const [palette, setPalette] = useState(false);
  /** The model the model menu opens on, when its opener named one. */
  const [paletteSelect, setPaletteSelect] = useState<string>();
  const [commandPalette, setCommandPalette] = useState(false);
  const [paletteSeed, setPaletteSeed] = useState<{
    query: string;
    scope: 'all' | 'files';
    threadId?: string;
  }>();
  const [debugPanel, setDebugPanel] = useState(false);
  const toggleInlineTabStatus = useCallback(() => {
    showInlineTabStatus.set(showInlineTabStatus.get() === 'on' ? 'off' : 'on');
  }, []);
  const [settings, setSettings] = useState<
    false | 'general' | 'endpoints' | 'hosts' | SettingTarget
  >(false);
  const suppressClick = useRef(false);
  const [menu, setMenu] = useState<Menu>();
  const [forking, setForking] = useState(false);
  const forkPending = useRef(false);
  const [forkPick, setForkPick] = useState<{ id: string; item?: string; at: MenuPlace }>();
  const [copyingReference, setCopyingReference] = useState<Thread>();
  const referencePending = useRef(false);
  /** The context copy `copyingReference` shows: only that request clears it. */
  const referenceRequest = useRef<object>(undefined);
  const [referenceWaiting, setReferenceWaiting] = useState(false);
  const [backlog, setBacklog] = useState(false);
  const [retired, setRetired] = useState(false);
  const [query, setQuery] = useState(() => localStorage.getItem(SEARCH_QUERY_KEY) ?? '');
  useEffect(() => {
    localStorage.setItem(SEARCH_QUERY_KEY, query);
  }, [query]);
  const searchBox = useRef<HTMLInputElement>(null);
  const searchPane = useRef<SearchPaneHandle>(null);
  const searching = !!query.trim();
  const warpFilter = location.warpFilter;
  const statusEvent = location.statusEvent;
  const [revealRequest, setRevealRequest] = useState(0);
  const reveal =
    location.item || location.need || location.latest
      ? {
          threadId: selected,
          itemId: location.item,
          needId: location.need,
          nonce: `${location.item ?? ''}:${location.need ?? ''}:${location.latest ?? false}:${revealRequest}`,
        }
      : undefined;
  const [fullScreen, setFullScreen] = useState<FullScreen>('none');
  const [widths, setWidths] = useState({
    left: Number(localStorage.getItem('river-pilot-left')) || 260,
    right: Number(localStorage.getItem('river-pilot-right')) || 420,
  });
  const [leftPane, setLeftPane] = useState(
    () => localStorage.getItem('river-pilot-pane-left') !== 'hidden',
  );
  // The workspace pane shows or hides for every thread at once, or per thread where Settings
  // says so; see `createWorkspacePaneStore`.
  const [workspacePanes] = useState(() =>
    createWorkspacePaneStore(
      localStorage,
      () =>
        startsOpen(window.screen.width, layoutMode(window.innerWidth) === 'wide', paneStart.get()),
      () => panePerThread.get() === 'thread',
    ),
  );
  // Read here so a change of it shows at once.
  panePerThread.use();
  const rightPane = useSyncExternalStore(workspacePanes.subscribe, () =>
    workspacePanes.shown(selected),
  );
  // A narrower window turns the workspace pane, then the thread list, into a
  // sheet over the conversation. A sheet never touches the stored widths or
  // the panes' own settings, so a wider window shows what the user left.
  const layout = useLayoutMode();
  useLayoutEffect(() => {
    settleLayoutMotion();
  }, [layout]);
  const appRoot = useRef<HTMLDivElement>(null);
  const appContentMenu = useRef<ContentContextMenuHandle>(null);
  const workspaceFindRef = useRef<WorkspaceFindHandle>(null);
  const lastSurface = useRef<'chat' | 'workspace'>('chat');
  const setSurface = useCallback((surface: 'chat' | 'workspace') => {
    lastSurface.current = surface;
    if (appRoot.current) appRoot.current.dataset.activeSurface = surface;
  }, []);
  useEffect(() => {
    const track = (event: Event) => {
      const target = event.target;
      if (!(target instanceof Element)) return;
      if (target.closest('.document-pane')) {
        if (!target.closest('.chat-tab')) setSurface('workspace');
      } else if (target.closest('.conversation')) {
        setSurface('chat');
      }
    };
    const trackFrameFocus = () => {
      const active = document.activeElement;
      if (active instanceof HTMLIFrameElement && active.closest('.document-pane')) {
        setSurface('workspace');
      }
    };
    const trackWorkspaceFrame = () => setSurface('workspace');
    window.addEventListener('pointerdown', track, true);
    window.addEventListener('click', track, true);
    window.addEventListener('focus', track, true);
    window.addEventListener('blur', trackFrameFocus);
    window.addEventListener(WORKSPACE_FRAME_INTERACT, trackWorkspaceFrame);
    return () => {
      window.removeEventListener('pointerdown', track, true);
      window.removeEventListener('click', track, true);
      window.removeEventListener('focus', track, true);
      window.removeEventListener('blur', trackFrameFocus);
      window.removeEventListener(WORKSPACE_FRAME_INTERACT, trackWorkspaceFrame);
    };
  }, [setSurface]);
  const {
    open: sheet,
    show: showSheet,
    close: closeSheet,
  } = useSheets(layout, selected, activity, appRoot);
  // In the chat's place, the pane's tabs head the conversation with the chat as the first of
  // them; whether a tab or the chat is in front is the thread's own pane choice, as in a column.
  const takeover = paneStart.use() === 'takeover';
  const paneStored = layout === 'wide' || takeover;
  const thread = state.threads.find((t) => t.id === selected);
  const workspaceRequired =
    initialized &&
    !thread &&
    !config.defaultWorkspace &&
    (!state.threads.length || !welcome?.dismissed);
  // Asked for its folder, the wizard stays on that step once it has one, until Continue.
  if (workspaceRequired && setupStep !== 'folder') setSetupStep('folder');
  // The setup wizard fills the window until a real thread exists to show in the list.
  const hasReachableThreads = state.threads.some(
    (each) => !each.deleted && each.id !== welcome?.threadId,
  );
  const settingUp =
    workspaceRequired ||
    (initialized && !destination && !thread && !!welcome && !welcome.dismissed);
  const setupHidesList = settingUp && !hasReachableThreads;
  useEffect(() => {
    settingUpNow.current = settingUp;
  }, [settingUp]);
  useEffect(() => {
    if (setupHidesList) closeSheet('threads');
  }, [setupHidesList, closeSheet]);
  const leftColumn = layout !== 'narrow' && leftPane && !setupHidesList;
  const rightColumn = layout === 'wide' && !takeover && rightPane && !activity;
  const leftVisible = leftColumn || (sheet === 'threads' && !setupHidesList);
  // In the chat's place the pane is its tab strip over the conversation, always up, with the
  // chat or a tab in front. The thread's pane choice is the sidebar's, where it is a sidebar.
  const tabsUp = takeover && !activity;
  // A thread comes up as the place in history has it: its document in front, or its chat
  // where that place names none, though other tabs are open.
  const [chatFront, setChatFront] = useState(!location.document);
  const [chatFrontIn, setChatFrontIn] = useState(selected);
  if (chatFrontIn !== selected) {
    setChatFrontIn(selected);
    setChatFront(!location.document);
  }
  // Going to a place in the conversation shows it: the sheet over it closes, and the chat
  // comes in front of the pane's tabs where they are in its place.
  const [revealShown, setRevealShown] = useState(reveal?.nonce);
  if (revealShown !== reveal?.nonce) {
    setRevealShown(reveal?.nonce);
    if (reveal) {
      closeSheet();
      setChatFront(true);
    }
  }
  /** A tab of the pane is in front of the chat, in the chat's place. */
  const chatCovered = tabsUp && !chatFront;
  /**
   * Brings the chat in front of the pane's tabs where they are in its place. The chat is a
   * place of its own in history, so it is still in front after a reload or a change of thread.
   */
  const showChat = useCallback(() => {
    setSurface('chat');
    setChatFront(true);
    const current = navigation.getState().current.location;
    if (current.destination || current.document)
      navigation.navigate({ ...current, destination: undefined, document: undefined });
  }, [navigation, setSurface]);
  const rightVisible = rightColumn || sheet === 'workspace' || chatCovered;
  /** How many tabs the open thread's pane has. */
  const [paneTabs, setPaneTabs] = useState(0);
  /** `keyboard` is whether a key asked, which moves focus into a sheet it opens. */
  const togglePane = useCallback(
    (side: 'left' | 'right', keyboard = false) => {
      if (side === 'left') {
        if (layout !== 'narrow') {
          setLeftPane(!leftPane);
          localStorage.setItem('river-pilot-pane-left', leftPane ? 'hidden' : 'shown');
        } else if (sheet === 'threads') closeSheet();
        else showSheet('threads', selected, keyboard);
        return;
      }
      if (activity) showDestination();
      // Tabs in the chat's place, in a window with room for a sidebar: the pane becomes that
      // sidebar beside the chat, open whatever the thread chose before, and a tab that was in
      // front of the chat shows there, beside it. From then on the shortcut shows and hides
      // the sidebar; the strip's button puts the tabs back in the chat's place.
      if (takeover && layout === 'wide') {
        workspacePanes.set(selected, true);
        paneStart.set('beside');
      }
      // In the chat's place, with no room for a sidebar, the shortcut goes between the chat
      // and the tab behind it.
      else if (takeover) setChatFront(!activity && !chatFront);
      // A sidebar shows and hides; a window with no room for its column shows it as a sheet.
      else if (paneStored) workspacePanes.set(selected, activity || !rightPane);
      else if (sheet === 'workspace') closeSheet();
      else showSheet('workspace', selected, keyboard);
    },
    [
      activity,
      showDestination,
      layout,
      sheet,
      showSheet,
      closeSheet,
      leftPane,
      rightPane,
      paneStored,
      selected,
      workspacePanes,
      takeover,
      chatFront,
    ],
  );
  /** Shows `threadId`'s workspace pane: its column, or its sheet in a narrower window. */
  const revealWorkspace = useCallback(
    (threadId: string) => {
      if (
        !document.activeElement?.closest(
          '.conversation textarea, .conversation input, .conversation [contenteditable]:not([contenteditable="false"])',
        )
      )
        setSurface('workspace');
      if (paneStored) {
        workspacePanes.set(threadId, true);
        // A document opened in the thread on screen comes in front of the chat.
        if (threadId === selected) setChatFront(false);
      } else showSheet('workspace', threadId, false);
    },
    [paneStored, showSheet, workspacePanes, selected, setSurface],
  );
  const activeNeeds = openNeeds(state.needsHuman ?? []).length;
  const roots = useMemo(
    () =>
      threadTree(
        state.threads.filter(
          (thread) => !thread.deleted && (!warpFilter || thread.warp === warpFilter),
        ),
      ),
    [state.threads, warpFilter],
  );
  // The thread that acts for the user: the sidebar's first icon opens it.
  const chief = state.threads.find(
    (each) => each.delegate && !each.deleted && each.placement !== 'retired',
  );
  const briefs = useMemo(
    () =>
      new Map(
        // By the question a decision put in the transcript: a notify_user
        // decision's own item is the message that declared it.
        (state.needsHuman ?? []).flatMap((need) => {
          const asked = need.question?.id ?? need.itemId;
          // As shown everywhere else: without citation markers, so a recommendation matches its option.
          const shown = shownNeed(need);
          return !need.dismissed && asked && need.declaredKind === 'decision'
            ? [[asked, shown] as const]
            : [];
        }),
      ),
    [state.needsHuman],
  );
  const warpDirectory = useWarpDirectory(state.threads, warps);
  const warpActivities = useMemo(() => warpActivity(state.threads), [state.threads]);
  // The devices this daemon's agents act on now, for the Simulator pane to say so; its own host
  // id is read as a value of its own, so no other change of the hosts renders this.
  const selfHost = useSyncExternalStore(subscribeHosts, selfHostId);
  const agentSimulators = useMemo(
    () => agentSimulatorDevices(state.items, state.threads, selfHost),
    [state.items, state.threads, selfHost],
  );
  const agentSimulatorCalls = useMemo(
    () => agentSimulatorActivity(state.items, state.threads, selfHost),
    [state.items, state.threads, selfHost],
  );
  const [resolvedControls, setResolvedControls] = useState<ReadonlySet<string>>(() => new Set());
  const allHeldAnswers = useAllHeldAnswers();
  const threadBadgeNeeds = useMemo(
    () => threadNeedCounts(state.needsHuman ?? [], state.items, allHeldAnswers, resolvedControls),
    [state.needsHuman, state.items, allHeldAnswers, resolvedControls],
  );
  const controlItems = useMemo(
    () => state.items.filter((item) => item.threadId === selected && item.state !== 'resolved'),
    [state.items, selected],
  );
  // A thread its host has not confirmed is not asked about (`provisional.ts`).
  const { details, error: detailsError } = useDetails(
    thread && !thread.provisional ? thread.id : undefined,
  );
  // A split shows only while it holds the selection and both its threads
  // are known; until then the focused thread shows on its own.
  const splitHere =
    storedSplit && thread && storedSplit[storedSplit.focus] === thread.id ? storedSplit : undefined;
  const sideThread = splitHere
    ? state.threads.find((t) => t.id === splitHere[otherSide(splitHere.focus)])
    : undefined;
  const split = sideThread ? splitHere : undefined;
  const sideId = split ? sideThread?.id : undefined;
  const { details: sideDetails, error: sideDetailsError } = useDetails(
    sideThread && !sideThread.provisional ? sideId : undefined,
  );
  const [keptReveals, setKeptReveals] = useState<Readonly<Record<string, PaneReveal>>>({});
  const reveals = keepReveals(
    keptReveals,
    reveal,
    [thread?.id, sideId].filter((id): id is string => !!id),
  );
  if (reveals !== keptReveals) setKeptReveals(reveals);
  const sideControlItems = useMemo(
    () =>
      sideId
        ? state.items.filter((item) => item.threadId === sideId && item.state !== 'resolved')
        : [],
    [state.items, sideId],
  );
  const fail = useCallback((error: unknown) => reportUnscoped(error), []);
  const presets = usePresets(fail);
  const chatgptOffered = useChatgptOffered(presets) === true;
  const chatgpt = useChatgpt(chatgptOffered);
  // "Add provider" over the setup wizard, with no Settings under it.
  const [addingProvider, setAddingProvider] = useState(false);
  // Nothing River Pilot can use, after first run: no provider set up, or none to
  // take the default or a model in its place. A daemon too old to say
  // calls for setup only when no provider is set up at all.
  const askSetup = daemonCapabilities.includes('model_availability');
  const setupAnswer = useModelAvailability(
    config,
    config.defaultModel,
    askSetup && welcome?.dismissed === true,
  );
  const setupNow = needsSetup({
    welcomeDismissed: welcome?.dismissed === true,
    ask: askSetup,
    answer: setupAnswer,
    providers: config.providers.length,
  });
  // While the host is asked again, as when a sign-in in the prompt adds its
  // providers, the prompt stays as it was rather than closing mid-sign-in.
  const setupAsked = !askSetup || welcome?.dismissed !== true || setupAnswer !== undefined;
  const [setupSeen, setSetupSeen] = useState(false);
  if (setupAsked && setupSeen !== setupNow) setSetupSeen(setupNow);
  const setupNeeded = setupAsked ? setupNow : setupSeen;
  // Put away for this launch only: the next one asks again while it is needed.
  const [setupAway, setSetupAway] = useState(false);
  // A sign-in begun in the prompt keeps it until that sign-in is done or the
  // prompt is put away, however the host answers while its providers are added.
  const [setupFlow, setSetupFlow] = useState(false);
  // Settings takes over from the prompt, whatever is set up there.
  if (settings && setupFlow) setSetupFlow(false);
  const providerSetup = useMemo(
    () => ({ needed: setupNeeded, open: () => setSetupAway(false) }),
    [setupNeeded],
  );
  const setUpWelcome = useCallback(async (patch: Record<string, unknown>) => {
    await act({ action: 'set_config', patch });
  }, []);
  const answerPrivacy = useCallback(
    async (automaticUpdates: boolean) => {
      try {
        await act({
          action: 'set_config',
          patch: { updates: { automatic: automaticUpdates, asked: true } },
        });
      } catch (error) {
        fail(error);
        throw error;
      }
    },
    [fail],
  );
  const zoomAction = useEffectEvent((event: KeyboardEvent) => resolve(config, event)?.action);
  useEffect(() => attachUiZoom(zoomAction, fail), [fail]);
  // A touchpad pinch on Linux, which the host takes from WebKitGTK (`pinch.rs`).
  useEffect(() => replayTouchpadPinches(), []);
  // Local file drops on Linux, which WebKitGTK strips from DOM drag events (`file_drop.rs`).
  useEffect(() => replayLinuxFileDrops(), []);
  // A key pressed in an HTML preview, which the host hears for the page (`frame_keys.rs`).
  const forwardFrameKey = useEffectEvent(
    (event: KeyboardEvent) =>
      pressed(config, 'find_in_chat', event) ||
      (hasCustomHeader() && isDisplacedMenuShortcut(config, event)),
  );
  useEffect(() => attachFrameKeys(forwardFrameKey), []);
  // Trusted link clicks and selection updates from isolated `river-pilot-page:` preview frames.
  useEffect(() => attachPagePreviews(), []);
  const keyErrors = config.keybindings?.errors.join('\n') ?? '';
  const menuKeys = useMemo(
    () => Object.fromEntries(KEY_ACTIONS.map(([action]) => [action, chords(config, action)])),
    [config],
  );
  useEffect(() => {
    invoke('set_menu_keys', { bindings: menuKeys }).catch(fail);
  }, [menuKeys, fail]);
  const selectedThreadId = thread?.id;
  // The host hears of a thread it has not confirmed only through its create:
  // it is told of the selection once it has confirmed the thread.
  const selectionPending = !!thread?.provisional;
  // Bumps on every reconnect to a daemon: the selection and every open document
  // re-register against the session that is now live.
  const [session, setSession] = useState(0);
  useEffect(() => {
    // A deletion of local history this page has not followed (under way,
    // failed and not yet seen, or done and not yet cleared for) is followed
    // from the start of a new page, by its record, read until a read works.
    let left = false;
    void watchHistory({
      state: () => Promise.resolve().then(() => invoke<HistoryState>('history_state')),
      stopped: () => left,
    });
    return () => {
      left = true;
    };
  }, [session]);
  useEffect(() => {
    // An attached daemon takes the window's focus only once the selection it
    // will mark read is the one on screen, on first load and after reconnects.
    if (selectionPending) return;
    const resume = () => invoke('attach_resumed');
    void act({ action: 'select_thread', id: selectedThreadId ?? null })
      .then(resume)
      .catch((error: unknown) => {
        const id = selectedThreadId;
        const gone =
          id !== undefined &&
          (closeRequested.current.has(id) ||
            closedThreads.current.has(id) ||
            !stateRef.current.threads.some((entry) => entry.id === id));
        if (!gone) fail(error);
      });
  }, [selectedThreadId, selectionPending, session, fail]);
  // Edits apply here on the same frame and are sent, never awaited: the
  // host's echo confirms them, a refusal reverts the touched fields with a
  // note by the row, and a dead link keeps them pending for replay.
  /** Threads shown before the host has confirmed their creation. */
  const provisionalIds = useRef<Set<string>>(new Set());
  /** Threads this window created whose row stays shown until the host's row arrives. */
  const awaitingRow = useRef<Set<string>>(new Set());
  /**
   * Creates whose answer a dropped link lost, until their host row arrives: with the location at
   * their click for one that selects its thread once confirmed, null for one that opened it at once.
   */
  const uncertainCreates = useRef(new Map<string, Location | null>());
  /** Counts create answers and authoritative read starts, so each can tell which came first. */
  const epoch = useRef(0);
  /** Held creates whose host answered: the answer's epoch and whether a peer hosts the thread. */
  const answeredAt = useRef(new Map<string, { epoch: number; peer: boolean }>());
  /** The host deleted thread `id`: nothing this window holds for it may bring it back. */
  const forgetCreated = useCallback(
    (id: string) => {
      awaitingRow.current.delete(id);
      answeredAt.current.delete(id);
      provisionalIds.current.delete(id);
      uncertainCreates.current.delete(id);
      openedFrom.current.delete(id);
      // An unconfirmed thread is dead: nothing for it reaches its host, and
      // what waited for it never goes (`provisional.ts`), messages sent to it
      // included.
      forgetHeld(id);
      withdrawSends(id);
      transcripts.forget(id);
    },
    [transcripts],
  );
  /** The last thread a click created; only its answer moves the selection. */
  const lastCreate = useRef('');
  /**
   * Where each thread opened at its click was opened from, until its host
   * confirms it: discarding it unconfirmed goes back there (`discardCreated`).
   */
  const openedFrom = useRef(new Map<string, Location>());
  /** Host create requests in flight; closing a thread waits for its own. */
  const creations = useRef(new Map<string, Promise<Thread>>());
  /** Threads the user asked to close; their creation reply must not select them. */
  const closeRequested = useRef(new Set<string>());
  /** Threads this window closed; a selection still in flight for one is refused and is not an error. */
  const closedThreads = useRef(new Set<string>());
  /** Threads hidden as closed until their host deletes them or refuses. */
  const closing = useRef(new Set<string>());
  /**
   * Closes a dropped link left unanswered, by thread: each goes again after
   * a backoff doubling up to 15 s, and at once when the hub or any host
   * syncs, which also covers a host that came back before the error did.
   */
  const closeRetries = useRef(new Map<string, ReturnType<typeof closeSender>>());
  const retryCloses = useCallback(() => {
    for (const close of closeRetries.current.values()) close.retry();
  }, []);
  useEffect(
    () => () => {
      for (const close of closeRetries.current.values()) close.dispose();
    },
    [],
  );

  /**
   * Each thread as the host last reported it, untouched by pending edits:
   * the base a refusal rebuilds the row from.
   */
  const hostThreads = useRef<Map<string, Thread>>(new Map());
  /**
   * Threads the window showed read when it brought them into view, whose
   * `unread: false` from the host has not arrived on the data connection
   * yet. Thread events arrive in order, so one saying unread before that is
   * from before the read. The echo or a live snapshot ends the hold; so
   * does `HOLD_AFTER_LEAVE_MS` out of view, for a read the host skipped.
   */
  const reading = useRef<Set<string>>(new Set());
  const leaving = useRef<Map<string, ReturnType<typeof setTimeout>>>(new Map());
  /** System alerts whose `dismiss_alert` RPC the host confirmed (`threadId\0itemId` -> seenOpen). */
  const dismissedAlerts = useRef<Map<string, boolean>>(new Map());
  const pendingIntents = useRef<Map<string, Intent>>(new Map());
  const chatActions = useMemo(
    () => ({
      ...localActions,
      act: async (action: Action) => {
        const reply = await localActions.act(action);
        if (action.action === 'dismiss_alert') {
          const key = `${action.id}\0${action.item}`;
          const seenOpen = stateRef.current.items.some(
            (item) =>
              item.threadId === action.id &&
              item.id === action.item &&
              item.kind === 'system' &&
              item.state !== 'resolved',
          );
          const alreadyResolved =
            !seenOpen &&
            (stateRef.current.items.some(
              (item) =>
                item.threadId === action.id &&
                item.id === action.item &&
                item.kind === 'system' &&
                item.state === 'resolved',
            ) ||
              transcripts
                .get(action.id)
                .items.some((item) => item.id === action.item && item.state === 'resolved'));
          if (!alreadyResolved) dismissedAlerts.current.set(key, seenOpen);
          setState((current) => applyIntent(current, action));
          if (reply && typeof reply === 'object' && 'id' in reply && 'kind' in reply) {
            transcripts.apply({ kind: 'item', threadId: action.id, item: reply as Item });
          }
        }
        return reply;
      },
    }),
    [transcripts],
  );
  /** Threads with an edit sent `UNCONFIRMED_MS` ago or more that has not settled. */
  const [unconfirmed, setUnconfirmed] = useState<ReadonlySet<string>>(() => new Set());
  /** Created threads whose create answer a dropped link lost (`uncertainCreates`), for the Discard item. */
  const [lostCreates, setLostCreates] = useState<ReadonlySet<string>>(() => new Set());
  /** Flags optimistically enabled on each thread while `set_flag` still waits for daemon confirmation. */
  const [pendingFlags, setPendingFlags] = useState<ReadonlyMap<string, ReadonlySet<string>>>(
    () => new Map(),
  );
  const markUnconfirmed = useRef(() => {
    const lost = new Set(uncertainCreates.current.keys());
    const ids = unconfirmedThreads(pendingIntents.current.values(), Date.now() - UNCONFIRMED_MS);
    for (const id of lost) ids.add(id);
    const unchanged = (next: Set<string>) => (current: ReadonlySet<string>) =>
      current.size === next.size && [...next].every((id) => current.has(id)) ? current : next;
    setUnconfirmed(unchanged(ids));
    setLostCreates(unchanged(lost));
    const nextFlags = pendingThreadFlags(pendingIntents.current.values());
    setPendingFlags((current) => {
      if (current.size !== nextFlags.size) return nextFlags;
      for (const [tid, flags] of nextFlags) {
        const prev = current.get(tid);
        if (!prev || prev.size !== flags.size || ![...flags].every((flag) => prev.has(flag))) {
          return nextFlags;
        }
      }
      return current;
    });
  });
  useEffect(() => {
    const timer = setInterval(() => markUnconfirmed.current(), 1_000);
    return () => clearInterval(timer);
  }, []);
  /**
   * Every local-first edit, in the order it was made, until its thread's
   * host settles it. Order matters within one thread, so each thread's
   * edits go one at a time, head first, and the head is removed only once
   * the host has answered. A dead link parks that thread's edits where
   * they are; other threads' edits (other hosts', this machine's) keep
   * going. Storage holds the whole queue across a restart.
   */
  const intentQueue = useRef<Intent[]>([]);
  const pumping = useRef<Set<string>>(new Set());
  /**
   * Threads whose head edit the host answered as one that may have run
   * (`refusedAsRepeat`) over a link that stayed up: a handler that failed
   * partway, which may fail the same way every time. Such an edit waits, as
   * one on a dead link does, and goes again only once something has changed
   * since it was sent (`changesOf`, kept here as it stood then): the
   * window's link coming back, a linked host's sync, or a new edit of its
   * thread. Never at once, and never on the link's every sample, which only
   * compares, so a handler that always fails runs once per change.
   */
  const parkedIntents = useRef<Map<string, string>>(new Map());
  /** Edits committed for each thread with edits queued: a new one is a change for its thread. */
  const threadEdits = useRef<Map<string, number>>(new Map());
  /**
   * What has changed for `threadId`'s edits, as a mark that differs once
   * anything has: the window's connection epoch (`linkEpoch`), which moves
   * as the events arrive however React batches them, and the thread's own
   * edits.
   */
  const changesOf = (threadId: string) =>
    `${linkEpoch()}/${threadEdits.current.get(threadId) ?? 0}`;
  const persistQueue = () => saveDeferred(localStorage, 'hub', intentQueue.current);
  /** Shows the host's row of `id` with the edits still pending laid over it. */
  const showHost = useCallback((id: string) => {
    setState((current) => showingHost(current, hostThreads.current, pendingIntents.current, id));
  }, []);
  /**
   * Owns the window's own waits for threads being created (the edit queue,
   * actions asked from menus, copies): they end with the window.
   */
  const windowWaits = useWaitOwner();
  const pumpIntents = useCallback(() => {
    const threads = new Set(intentQueue.current.map((intent) => intent.threadId));
    for (const threadId of threads) {
      if (pumping.current.has(threadId)) continue;
      const parked = parkedIntents.current.get(threadId);
      if (parked !== undefined) {
        // Parked by a "may have run" answer: nothing has changed since.
        if (parked === changesOf(threadId)) continue;
        parkedIntents.current.delete(threadId);
      }
      pumping.current.add(threadId);
      void pumpThread(threadId).finally(() => pumping.current.delete(threadId));
    }
    async function pumpThread(threadId: string) {
      for (;;) {
        const intent = intentQueue.current.find((entry) => entry.threadId === threadId);
        if (!intent) {
          parkedIntents.current.delete(threadId);
          threadEdits.current.delete(threadId);
          return;
        }
        let stop = false;
        let resend = false;
        // An edit naming a thread its host has not confirmed, its own or
        // another, goes once the host has them; one naming a thread the host
        // refused to create is dropped.
        const exists = await confirmedAction(intent.action, windowWaits()).then(
          () => true,
          (error: unknown) => (cancelled(error) ? undefined : false),
        );
        // The window is going: the edit stays queued for the next one.
        if (exists === undefined) return;
        if (!exists) {
          pendingIntents.current.delete(intent.id);
          if (intent.action.action === 'set_flag') {
            failFlagChange(
              intent.threadId,
              intent.id,
              intent.action.enabled,
              new Error('Thread was not created'),
            );
          }
          intentQueue.current = intentQueue.current.filter((entry) => entry.id !== intent.id);
          persistQueue();
          markUnconfirmed.current();
          continue;
        }
        intent.sentAt ??= Date.now();
        if (intent.command === undefined) {
          const thread = stateRef.current.threads.find((entry) => entry.id === threadId);
          intent.command =
            thread !== undefined &&
            sendsCommand(intent, thread.host, selfHostId(), capabilities.current, Date.now());
          persistQueue();
        }
        const sent = changesOf(threadId);
        await act(intent.action, commandOf(intent)).then(
          (reply) => {
            // The answer can beat the owner's row: the edit stays shown until
            // a row that includes it arrives.
            receiveAnswer(hostThreads.current, pendingIntents.current, intent, reply);
            if (intent.action.action === 'set_flag') {
              confirmFlagChange(intent.threadId, intent.id);
            }
            if (isRepeated(reply)) showHost(threadId);
            markUnconfirmed.current();
          },
          (error: unknown) => {
            if (isLinkError(error)) {
              // The host is away: this thread's edits wait as they are.
              stop = true;
              return;
            }
            if (refusedAsRepeat(error) && repeatable(intent)) {
              // The host cannot say whether it ran: it goes again, but only
              // once something has changed, so a handler that fails every
              // time is not run again and again. A reconnect while it was
              // in flight (a link that dropped and came back) is a change.
              // The window's hello says it parks such an edit exactly when
              // it does (`parks_may_have_run`): a daemon tells a window that
              // does not only of a link that dropped, never of a handler
              // that failed, which it refuses.
              if (!windowDoes('parks_may_have_run') || changesOf(threadId) !== sent) {
                resend = true;
              } else {
                parkedIntents.current.set(threadId, sent);
                stop = true;
              }
              return;
            }
            pendingIntents.current.delete(intent.id);
            if (intent.action.action === 'set_flag') {
              failFlagChange(intent.threadId, intent.id, intent.action.enabled, error);
            }
            setState((current) =>
              refuse(current, hostThreads.current, pendingIntents.current, intent),
            );
            markUnconfirmed.current();
            showToast(
              refusalNote(intent.action, error),
              document.querySelector<HTMLElement>(
                `.thread-row[data-thread="${CSS.escape(intent.threadId)}"]`,
              ) ?? document.querySelector<HTMLElement>('.status-bar'),
            );
          },
        );
        if (stop) return;
        if (resend) continue;
        intentQueue.current = intentQueue.current.filter((entry) => entry.id !== intent.id);
        persistQueue();
      }
    }
  }, [showHost, windowWaits]);
  const commit = useCallback(
    (action: Action) => {
      if (!isLocalAction(action)) {
        // Once the host has every thread it names (`provisional.ts`); the
        // same action asked again meanwhile replaces this one.
        const threads = threadsNamed('act', { action });
        void confirmedLatest(`act:${action.action}:${threads.join(' ')}`, threads, windowWaits())
          .then(() => act(action))
          .catch(fail);
        return;
      }
      const intent: Intent = {
        id: crypto.randomUUID(),
        threadId: action.id,
        action,
        at: Date.now(),
        before: baseBefore(
          stateRef.current.threads.find((thread) => thread.id === action.id),
          action,
          [...pendingIntents.current.values()].filter((entry) => entry.threadId === action.id),
        ),
      };
      pendingIntents.current.set(intent.id, intent);
      if (action.action === 'set_flag') {
        beginFlagChange(intent.threadId, intent.id);
        markUnconfirmed.current();
      }
      setState((current) => applyIntent(current, action));
      intentQueue.current.push(intent);
      persistQueue();
      // A new edit of the thread is a change for an edit of it parked ahead.
      threadEdits.current.set(action.id, (threadEdits.current.get(action.id) ?? 0) + 1);
      pumpIntents();
    },
    [fail, pumpIntents, windowWaits],
  );
  // Intents that could not reach this host last time this window was open.
  useEffect(() => {
    if (!initialized) return;
    intentQueue.current = [...loadDeferred(localStorage, 'hub'), ...intentQueue.current];
    for (const intent of intentQueue.current) {
      pendingIntents.current.set(intent.id, intent);
      if (intent.action.action === 'set_flag') beginFlagChange(intent.threadId, intent.id);
    }
    markUnconfirmed.current();
  }, [initialized]);
  const [windowFocused, setWindowFocused] = useState(() => document.hasFocus());
  useEffect(() => {
    const focus = () => setWindowFocused(true);
    const blur = () => setWindowFocused(false);
    window.addEventListener('focus', focus);
    window.addEventListener('blur', blur);
    return () => {
      window.removeEventListener('focus', focus);
      window.removeEventListener('blur', blur);
    };
  }, []);
  // Bringing a thread into view in a focused window makes the host read it
  // (`badge::viewing` on `select_thread` and focus) and send `unread: false`
  // if it was unread; the window shows that now and holds it until then.
  const viewed = windowFocused && !activity ? thread : undefined;
  const viewedId = viewed?.id;
  /** The thread on screen the user marked unread while looking at it. */
  const [marked, setMarked] = useState<{ viewing?: string; id?: string }>({});
  if (marked.viewing !== viewedId) setMarked({ viewing: viewedId });
  const markedUnread = marked.viewing === viewedId ? marked.id : undefined;
  const toggleUnread = useCallback(
    (target: Thread) => {
      const unread = !shownUnread(target, viewedId, markedUnread);
      if (unread) reading.current.delete(target.id);
      if (target.id === viewedId)
        setMarked({ viewing: viewedId, id: unread ? target.id : undefined });
      commit({ action: 'set_unread', id: target.id, unread });
    },
    [viewedId, markedUnread, commit],
  );
  const holdViewed = useEffectEvent(() => {
    if (!viewed?.unread) return;
    reading.current.add(viewed.id);
    setState((current) => holdReads(current, reading.current));
  });
  const release = useCallback(
    (id: string) => {
      if (reading.current.delete(id)) showHost(id);
    },
    [showHost],
  );
  useLayoutEffect(() => {
    if (!viewedId) return;
    clearTimeout(leaving.current.get(viewedId));
    leaving.current.delete(viewedId);
    holdViewed();
    const [timers, held] = [leaving.current, reading.current];
    return () => {
      if (!held.has(viewedId)) return;
      timers.set(
        viewedId,
        setTimeout(() => {
          timers.delete(viewedId);
          release(viewedId);
        }, HOLD_AFTER_LEAVE_MS),
      );
    };
  }, [viewedId, release]);
  // Outstanding requests and closable threads are derived by the daemon;
  // a change to the rows they read refetches them.
  const viewsRequest = useRef(0);
  const closableNow = useRef(closable);
  closableNow.current = closable;
  // Reads of `views` not yet answered: one may have been decided before a
  // change that arrives meanwhile.
  const viewsReading = useRef(0);
  // The tables whose rows make an unused thread used (`Store::closable_ids`),
  // as the daemon names them in its snapshot.
  const closableTables = useRef<readonly string[]>([]);
  const loadViews = useCallback(async () => {
    const request = ++viewsRequest.current;
    viewsReading.current += 1;
    try {
      const views = await invoke<{ outstandingRequests: OutstandingRequest[]; closable: string[] }>(
        'views',
      );
      if (request !== viewsRequest.current) return;
      setState((current) => ({ ...current, outstandingRequests: views.outstandingRequests }));
      const next = new Set(views.closable);
      // At once, not at the next render: a change that arrives before it
      // must be weighed against what was just read.
      closableNow.current = next;
      setClosable(next);
    } catch (error) {
      if (!isLinkError(error)) fail(error);
    } finally {
      viewsReading.current -= 1;
    }
  }, [fail]);
  useInvalidated(
    ['requests', 'queued_messages', 'threads'],
    undefined,
    loadViews,
    initialized,
    true,
    // Content that makes an unused thread used refetches for a thread the
    // window holds closable, and for any thread while a read is in flight:
    // that read may have been decided before the content landed, and call a
    // thread unused that no longer is. Content gone refetches for a thread
    // the window holds used, which it may have left unused.
    (changes) =>
      closableTables.current.some(
        (table) =>
          [...(changes.touched.get(table) ?? [])].some(
            (id) => viewsReading.current > 0 || closableNow.current.has(id),
          ) || [...(changes.removed?.get(table) ?? [])].some((id) => !closableNow.current.has(id)),
      ),
  );
  // The Dock badge is the Inbox count: questions and approvals waiting on the user.
  const waiting = inboxCounts(state.needsHuman).waiting;
  useEffect(() => {
    if (initialized) void invoke('attach_badge', { count: waiting || null }).catch(fail);
  }, [initialized, waiting, fail]);
  // System tray notification dot and dynamic menu (Needs you + 3 most recent threads).
  const trayPendingControlsKey = useMemo(() => pendingTrayControlsKey(state.items), [state.items]);
  const trayKey = useMemo(
    () =>
      trayStateKey(
        buildTrayState({
          threads: state.threads,
          needsHuman: state.needsHuman ?? [],
          closableIds: closable,
          pendingControls: trayPendingControlsKey
            ? (JSON.parse(trayPendingControlsKey) as PendingTrayControl[])
            : [],
          heldAnswers: allHeldAnswers,
          resolvedControls,
          isUnread: (t) => shownUnread(t, viewedId, markedUnread),
        }),
      ),
    [
      state.threads,
      state.needsHuman,
      closable,
      trayPendingControlsKey,
      allHeldAnswers,
      resolvedControls,
      viewedId,
      markedUnread,
    ],
  );
  useEffect(() => {
    if (!initialized) return;
    void invoke('set_tray_state', { state: JSON.parse(trayKey) as TrayStatePayload }).catch(fail);
  }, [initialized, trayKey, fail]);
  /** The window's link returns (`linkReturns`) this effect has acted on. */
  const returnsSeen = useRef(linkReturns());
  /**
   * The returns counted as this render was made: an effect acts on the
   * returns its own render saw, with that render's link and capabilities,
   * so a return arriving between a commit and its effects is left to the
   * render that shows it.
   */
  const returns = linkReturns();
  useEffect(() => {
    const reachable = attachReachable(attach);
    // The link came back since this last acted: counted as each state
    // arrives, not as it renders, so a drop and a return React renders as
    // one connected state still count. Once a return, while it is up.
    const cameBack = reachable && returns !== returnsSeen.current;
    if (cameBack) returnsSeen.current = returns;
    if (initialized && cameBack) retryCloses();
    if (initialized && cameBack && !daemonCapabilities.includes('hub_rev'))
      for (const id of settleWithoutHubRev(pendingIntents.current)) showHost(id);
    markUnconfirmed.current();
    // Edits parked by a "may have run" answer go again only if the link's
    // epoch moved since (`linkEpoch`); a sample alone sends nothing.
    if (initialized && reachable && intentQueue.current.length) pumpIntents();
  }, [attach, returns, initialized, pumpIntents, daemonCapabilities, showHost, retryCloses]);
  useEffect(() => {
    if (!initialized) return;
    const stop = listen<{ host: string }>('river-pilot-peer-synced', ({ payload }) => {
      retryCloses();
      noteSync();
      if (intentQueue.current.length) pumpIntents();
      // Pages of that host's threads served while it was away may be behind,
      // retired threads most of all: peer catch-up skips their items.
      const threads = stateRef.current.threads;
      transcripts.reread(
        threads.filter((thread) => thread.host === payload.host).map((thread) => thread.id),
      );
    });
    return () => {
      void stop.then((unlisten) => unlisten()).catch(() => {});
    };
  }, [initialized, pumpIntents, transcripts, retryCloses]);
  // Stop All Threads: one confirmation that says what the window sees will
  // happen, then the daemon stops every running turn and pauses every
  // persistent tick, and what waits, until Resume Stopped Threads (a restart
  // does not resume them). The daemon is always asked: it also holds what
  // the window cannot see, such as an idle thread's pending peer events.
  // Its confirmation shows: asked again, Stop all has nothing to add. Only
  // the dialog, never a request the daemon has not answered: a later Stop
  // all always reaches the daemon (`openPlace`).
  const confirmingStopAll = useRef(false);
  const stopAll = useCallback(async () => {
    const message = await stopAllThreads(
      stopAllPlan(stateRef.current.threads, stateRef.current.queued),
      async (lines) => {
        confirmingStopAll.current = true;
        try {
          return await confirm(lines.map((line) => `• ${line}`).join('\n'), {
            title: 'Stop all threads?',
            kind: 'warning',
            okLabel: 'Stop all',
            cancelLabel: 'Cancel',
          });
        } finally {
          confirmingStopAll.current = false;
        }
      },
      () => act<StopAllResult>({ action: 'stop_all', includeActing: true }),
      // Feedback on the next frame, kept up while the daemon answers.
      () =>
        pendingToast('Stopping all threads…', document.querySelector<HTMLElement>('.status-bar')),
    );
    if (message) showToast(message, document.querySelector<HTMLElement>('.status-bar'));
  }, []);
  const resumeAll = useCallback(async () => {
    const result = await act<ResumeAllResult>({ action: 'resume_all' });
    showToast(resumeAllResult(result), document.querySelector<HTMLElement>('.status-bar'));
  }, []);
  // ⌘R: a live session with the host; ⇧⌘R: that plus the rows read again.
  // Attached, the host probes the session and keeps it if it answers, or
  // reconnects it at once. Neither remounts or blanks anything.
  const reloadRef = useRef<() => Promise<void>>(async () => {});
  const peerReadRef = useRef<() => Promise<void>>(async () => {});
  const refreshThread = useCallback(() => {
    void invoke('reconnect_now').catch(fail);
    setSession((generation) => generation + 1);
  }, [fail]);
  const refreshAll = useCallback(() => {
    clearDocumentCache();
    void invoke('reconnect_now').catch(fail);
    setSession((generation) => generation + 1);
    void reloadRef.current().catch(fail);
  }, [fail]);
  const [notices, setNotices] = useState<NeedsYouNotice[]>([]);
  // Needs-you cards the app itself raised, held here until dismissed.
  const [appNotices, setAppNotices] = useState<NeedsYouNotice[]>([]);
  // Entries keybindings.toml could not apply: a card while any remain, until dismissed; the
  // details go to the debug log.
  const [keyErrorsDismissed, setKeyErrorsDismissed] = useState('');
  useEffect(() => {
    if (keyErrors) reportUnscoped(`Shortcuts not applied:\n${keyErrors}`);
  }, [keyErrors]);
  const shortcutNotices =
    keyErrors && keyErrors !== keyErrorsDismissed ? [appNotice(SHORTCUTS_NOT_APPLIED)] : [];
  useEffect(() => {
    applyFullScreenPreference().catch(fail);
  }, [fail]);
  useEffect(
    () =>
      watchWindowFit(
        getCurrentWindow(),
        () => invoke<WindowFit>('window_fit'),
        document.documentElement.style,
        setFullScreen,
        fail,
      ),
    [fail],
  );
  useEffect(() => {
    if (!initialized) return;
    performance.mark('river-pilot-startup-committed');
  }, [initialized]);
  const apply = useCallback(
    async (patch: ThreadPatch) => {
      if (patch.placement === 'retired') {
        await flushDrafts();
        const draft = cachedComposerDraft(patch.id);
        if (holdsUnsent(patch.id) || draft?.text.trim() || draft?.attachments.length)
          throw new Error(
            'This thread has an unsent message or draft. Send, copy, or clear it before retiring the thread.',
          );
      }
      // Field edits apply at once and are confirmed by the host's echo;
      // reading positions and documents still go through the host directly.
      if (patch.title !== undefined)
        commit({ action: 'set_title', id: patch.id, title: patch.title });
      if (patch.placement !== undefined)
        commit({ action: 'set_placement', id: patch.id, placement: patch.placement });
      if (patch.hold !== undefined) commit({ action: 'set_hold', id: patch.id, hold: patch.hold });
      if (patch.instructions !== undefined)
        commit({ action: 'set_instructions', id: patch.id, instructions: patch.instructions });
      const rest: ThreadPatch = { id: patch.id };
      if (patch.scroll !== undefined) rest.scroll = patch.scroll;
      if (patch.scrollAnchor !== undefined) rest.scrollAnchor = patch.scrollAnchor;
      if (patch.document !== undefined) rest.document = patch.document;
      if (Object.keys(rest).length === 1) {
        const thread = stateRef.current.threads.find((entry) => entry.id === patch.id);
        if (thread) return thread;
      }
      return saveThread(rest);
    },
    [commit],
  );
  // The user's moves of a thread, Mark finished among them: `run` makes the
  // move now, or, when it would stop a persistent thread or the persistent
  // threads under it (`departure`), once `PlacementConfirm`, opened beside
  // `from`, the control that asked, is confirmed; nothing of it happens
  // before. Agents move threads through the host, which never comes here.
  const moveOrAsk = useCallback(
    <T,>(
      thread: Thread,
      to: Thread['placement'] | 'finished',
      run: () => Promise<T>,
      from?: Element,
    ) => {
      const standing =
        to === 'retired' || to === 'backlog'
          ? standingSubthreads(stateRef.current.threads, thread.id)
          : [];
      const asked = departure(thread, to, standing);
      if (!asked) return run();
      moveKey.current += 1;
      const next = {
        key: moveKey.current,
        thread,
        departure: asked,
        subthreads: standing.map((each) => each.title),
        anchor: anchorFor(from, thread.id),
        run,
      };
      // A confirmation that replaces another returns focus where that one would have.
      const focused = document.activeElement;
      setConfirmingMove((current) => ({
        ...next,
        returnFocus: current ? current.returnFocus : focused,
      }));
      return Promise.resolve(undefined);
    },
    [],
  );
  // Every edit the user makes in the window comes through here; `from` is
  // the control that asked for it.
  const save = useCallback(
    async (patch: ThreadPatch, from?: Element) => {
      const thread = stateRef.current.threads.find((entry) => entry.id === patch.id);
      if (!thread || patch.placement === undefined) return apply(patch);
      return (await moveOrAsk(thread, patch.placement, () => apply(patch), from)) ?? thread;
    },
    [apply, moveOrAsk],
  );
  /** Marks a delegated thread's work finished, which retires it; `from` is the control that asked. */
  const finish = useCallback(
    (thread: Thread, from?: Element) =>
      moveOrAsk(
        thread,
        'finished',
        () => act({ action: 'finish_delegation', id: thread.id }),
        from,
      ),
    [moveOrAsk],
  );
  const navigate = useCallback(
    (location: Location, options?: NavigateOptions) => {
      navigation.navigate(location, options);
    },
    [navigation],
  );
  const select = useCallback(
    (id: string, options?: NavigateOptions) => {
      // A thread the host has not confirmed yet shows as one with nothing in
      // it, and nothing asks the host about it until then (`provisional.ts`).
      setSurface('chat');
      closeSheet('threads');
      const current = navigation.getState().current.location;
      if (id === current.thread && !current.destination) return;
      navigate({ ...savedThreadLocation(id), warpFilter: current.warpFilter }, options);
    },
    [navigate, navigation, closeSheet, setSurface],
  );
  /** Reveals the active thread's chatbox, closing any covering workspace sheet or takeover tab. */
  const revealChat = useCallback(() => {
    closeSheet();
    setChatFront(true);
  }, [closeSheet]);
  /** Opens `id` beside `target`, focused; see `openBeside`. */
  const openSideBySide = useCallback(
    (target: string, id: string) => {
      if (provisionalIds.current.has(id) || provisionalIds.current.has(target)) return;
      // A split holds only live threads; see `pruneSplit`.
      const retired = (thread: string) =>
        stateRef.current.threads.find((entry) => entry.id === thread)?.placement === 'retired';
      if (retired(id) || retired(target)) return;
      const next = openBeside(splitStore.get(), target, id);
      if (!next || next === splitStore.get()) return;
      splitStore.set(next);
      select(id);
    },
    [splitStore, select],
  );
  /** Focuses the pane holding `id` without adding a history entry. */
  const focusPane = useCallback((id: string) => select(id, { replace: true }), [select]);
  const closeSplitPane = useCallback(
    (side: SplitSide) => {
      const current = splitStore.get();
      if (!current) return;
      const keep = current[otherSide(side)];
      splitStore.set(undefined);
      select(keep, { replace: true });
    },
    [splitStore, select],
  );
  const swapPanes = useCallback(() => {
    const current = splitStore.get();
    if (current) splitStore.set(swapSplit(current));
  }, [splitStore]);
  // The split's buttons, on its bar, its context menu and each pane's header:
  // one handler for each action wherever it is clicked.
  const closeSideClicked = useCallback(
    (side: SplitSide) => {
      closeSplitPane(side);
    },
    [closeSplitPane],
  );
  const swapClicked = useCallback(() => {
    swapPanes();
  }, [swapPanes]);
  const unsplitClicked = () => {
    splitStore.set(undefined);
  };
  const setSplitRatio = useCallback(
    (ratio: number) => {
      const current = splitStore.get();
      if (current) splitStore.set({ ...current, ratio });
    },
    [splitStore],
  );
  // A deleted or retired thread ends the split; the other one stays.
  useEffect(() => {
    if (!initialized) return;
    const pruned = pruneSplit(splitStore.get(), state.threads);
    if (pruned.split === splitStore.get()) return;
    splitStore.set(pruned.split);
    if (pruned.select) select(pruned.select, { replace: true });
  }, [initialized, state.threads, storedSplit, splitStore, select]);
  const destinationTitle = (entry: NavigationEntry | undefined) => {
    if (!entry) return '';
    const { location, title } = entry;
    if (location.destination) return destinationName(location.destination);
    const threadTitle = state.threads.find((thread) => thread.id === location.thread)?.title;
    const withThread = (name: string) => (threadTitle ? `${name} — ${threadTitle}` : name);
    if (location.document) {
      const tab = location.document;
      if ('path' in tab) return withThread(tab.path.split('/').pop() ?? tab.path);
      if (entry.view?.documentTitle || title)
        return withThread(entry.view?.documentTitle ?? title!);
      const labels = {
        needs: 'Status board',
        work: 'Work Log',
        changes: 'Changes',
        plans: 'Plans',
        briefs: 'Briefs',
        prs: 'PRs',
        'thread-prs': 'PRs',
        instructions: 'Instructions',
        scratchpad: 'Scratchpad',
        daily: 'Daily',
        memory: 'Memory',
        analytics: 'Analytics',
        simulator: 'Simulator',
        plan: 'Plan',
        'new-plan': 'New plan',
        browser: 'Web page',
        reader: 'Reader',
      };
      return withThread(
        tab.kind === 'plan' && tab.artifactKind === 'brief'
          ? 'Brief'
          : tab.kind === 'reader' && tab.title
            ? tab.title
            : labels[tab.kind],
      );
    }
    return threadTitle ?? 'Threads';
  };
  useEffect(() => {
    let shown = navigation.getState().current.location;
    return navigation.subscribe((options) => {
      const previous = shown;
      shown = navigation.getState().current.location;
      if (opensDocument(previous, shown)) {
        const target = shown.thread ?? '';
        // A document the thread brings up on its own as it opens comes in front without
        // showing a side pane (`quiet`). Tabs in the chat's place are no side pane: there it
        // comes in front of the chat, as any of the thread's documents does.
        if (!options?.quiet) revealWorkspace(target);
        else if (takeover) setChatFront(false);
        // Keeping a hidden pane's choice saved stops `hasTabs` from opening it after a restart
        // once the quiet tab is written to the thread's workspace.
        // Per thread only: with one choice for every thread it would close every thread's.
        else if (paneStored && panePerThread.get() === 'thread' && !workspacePanes.shown(target))
          workspacePanes.set(target, false);
      }
      // History back from a document to the conversation itself shows the chat, where a tab
      // was in front of it in its place.
      else if (shown.thread === previous.thread && previous.document && !shown.document)
        setChatFront(true);
    });
  }, [navigation, revealWorkspace, paneStored, takeover, workspacePanes]);
  useEffect(() => {
    // A document an agent opened shows in its thread's pane only while that thread is on
    // screen. Off screen, the thread's document updates and comes in front quietly when the
    // thread is next opened, without changing the thread's remembered panel open/closed state.
    const listener = listen<string>('river-pilot-open-document', ({ payload }) => {
      if (payload !== selectedRef.current) return;
      if (paneStored) {
        workspacePanes.set(payload, true);
        // In the thread on screen it comes in front of the chat, each time it is asked for.
        setChatFront(false);
      } else showSheet('workspace', payload, false);
    });
    return () => {
      void listener.then((stop) => stop());
    };
  }, [paneStored, showSheet, workspacePanes]);
  /**
   * Hides the thread on click and closes it on its host (`closeSender`),
   * which keeps sending until the host answers. A refusal brings the row
   * back with the error; nothing else does, since a close may still land.
   * A close the user did not ask for (`quiet`) asks the host to close the
   * thread only if it is still untitled and unused when the close arrives,
   * so a retry, or a call the link held through an outage, is safe; a
   * thread the host keeps comes back without an error.
   */
  /**
   * Drops a thread its host never confirmed (a create whose answer was lost,
   * or one the host refused), here only; its unsent text stays on the Status
   * board. Nothing selects it again, not even a row its host sends later,
   * which is an ordinary row: a window showing it goes back to where the
   * thread was opened from.
   */
  const discardCreated = useCallback(
    (id: string) => {
      const from = openedFrom.current.get(id);
      forgetCreated(id);
      clearThreadPageData(id);
      setState((s) => applyMetadataEvent(s, { kind: 'threadDeleted', threadId: id }));
      markUnconfirmed.current();
      const current = navigation.getState().current.location;
      if (current.thread !== id) return;
      const known = (thread?: string) =>
        !thread || stateRef.current.threads.some((entry) => entry.id === thread && entry.id !== id);
      navigate(from && known(from.thread) ? from : { warpFilter: current.warpFilter }, {
        replace: true,
      });
    },
    [forgetCreated, navigation, navigate],
  );
  const closeThread = useCallback(
    (id: string, quiet = false) => {
      if (closing.current.has(id)) return;
      // Its host refused to create it: there is nothing to close there.
      // Closing it here leaves its unsent text on the Status board.
      if (stateRef.current.threads.find((t) => t.id === id)?.provisional?.failed !== undefined) {
        if (!quiet) discardCreated(id);
        return;
      }
      try {
        refuseUnsavedClose(id);
      } catch (error) {
        if (!quiet) fail(error);
        return;
      }
      closeRequested.current.add(id);
      closing.current.add(id);
      forgetCreated(id);
      setState((current) => hideClosing(current, closing.current));
      const close = closeSender(
        {
          send: () => closeUnusedThread(id, quiet),
          settled: () => {
            closeRetries.current.delete(id);
            closedThreads.current.add(id);
            clearThreadPageData(id);
          },
          refused: (error) => {
            closedThreads.current.delete(id);
            closing.current.delete(id);
            closeRequested.current.delete(id);
            const host = hostThreads.current.get(id);
            if (host)
              setState((current) => ({
                ...current,
                threads: [...current.threads.filter((t) => t.id !== id), host].sort(
                  (a, b) => a.position - b.position || a.id.localeCompare(b.id),
                ),
              }));
            if (!quiet || !(error instanceof KeptThread)) fail(error);
          },
        },
        Promise.allSettled([creations.current.get(id)]),
      );
      closeRetries.current.set(id, close);
    },
    [fail, forgetCreated, discardCreated],
  );
  // Leaving a new thread before using it discards it (`discardsOnLeave`).
  // A thread leaves when neither the selection, the pane beside it, nor a
  // drag out of the split holds it. It is weighed on the first `views`
  // reply read after it left: one used meanwhile (a sent message leaves it
  // untitled until it is named) is not closable, and one back on screen
  // stays. A thread is closed only while its owner closes on condition and
  // this daemon says no host it has linked with may run an older build or
  // is away (`discards`); the owner checks the same.
  const [draggedOut, setDraggedOut] = useState<string>();
  const shownKey = [...shownThreads(storedSplit, selected), draggedOut ?? '']
    .filter(Boolean)
    .join(' ');
  const [leaves] = useState(createLeaves);
  const untitledThread = useEffectEvent(
    (id: string) => !!state.threads.find((entry) => entry.id === id)?.untitled,
  );
  const weighLeaves = useEffectEvent(
    (read: number, closableIds: readonly string[], hubDiscards: boolean) => {
      const hub = capabilities.current;
      const discards = (id: string) => {
        const thread = state.threads.find((entry) => entry.id === id);
        return (
          hubDiscards &&
          closableIds.includes(id) &&
          discardsOnLeave(thread) &&
          ownerSupports(thread?.host, CLOSE_IF_UNTITLED, hub)
        );
      };
      for (const id of leaves.weigh(read, discards)) closeThread(id, true);
    },
  );
  useEffect(() => {
    const read = leaves.show(shownKey ? shownKey.split(' ') : [], untitledThread);
    if (!read) return;
    // A failed read leaves them waiting for the read after the next change.
    // `discards` is false while a host this daemon has linked with may run an
    // older build or is away (`peers::older_hosts`), and absent from an older
    // daemon: a close would only be kept. A thread that left before its host
    // confirmed it is weighed on a read made once its create has settled.
    void Promise.allSettled([...creations.current.values()])
      .then(() => invoke<{ closable: string[]; discards?: boolean }>('views'))
      .then(
        ({ closable, discards }) => weighLeaves(read, closable, discards === true),
        () => {},
      );
  }, [shownKey, leaves]);
  /**
   * Opens `id`, at `destination` when given, for a link, a chip, the Chief of Staff, a
   * notification or a Needs-you card. Its row is made ready in the thread list (past a search,
   * a warp filter, a folded warp or a closed section) and scrolled to where the list shows; a
   * thread list the user closed stays closed, and the target thread keeps its own workspace pane
   * state. A destination with a document opens that document and shows the pane.
   */
  const openLinkedThread = useCallback(
    (id: string, destination?: Partial<Location>) => {
      const target = state.threads.find((thread) => thread.id === id);
      if (!target) return;
      setQuery('');
      if (target.warp) setWarpCollapsed(target.warp, false);
      if (target.placement === 'backlog') setBacklog(true);
      if (target.placement === 'retired') setRetired(true);
      if (destination?.item || destination?.need || destination?.latest)
        setRevealRequest((request) => request + 1);
      navigate({ ...savedThreadLocation(id), ...destination });
      if (destination?.document) revealWorkspace(id);
      else setSurface('chat');
      requestAnimationFrame(() => {
        [...document.querySelectorAll<HTMLElement>('.thread-row[data-thread]')]
          .find((row) => row.dataset.thread === id)
          ?.scrollIntoView?.({ block: 'nearest' });
      });
    },
    [state.threads, setWarpCollapsed, revealWorkspace, navigate, setSurface],
  );
  /**
   * Opens `brief` in the workspace side pane without switching the active thread
   * to the brief's owner. Leaves any destination page (such as Inbox) so the
   * side pane can show beside the current thread while Back returns to that page.
   */
  const openBriefInSidePane = useCallback(
    (brief: PlanSummary) => {
      const current = navigation.getState().current.location;
      const targetThread = current.thread ?? '';
      const briefTab: WorkspaceTab = {
        id: `plan:${brief.id}`,
        kind: 'plan',
        threadId: brief.threadId,
        artifactId: brief.id,
        artifactKind: 'brief',
      };
      navigate(
        {
          ...current,
          destination: undefined,
          document: briefTab,
          statusEvent: undefined,
        },
        { title: brief.title },
      );
      revealWorkspace(targetThread);
    },
    [navigate, navigation, revealWorkspace],
  );
  /**
   * Switches the chat pane to `id` while keeping `briefTab` open (never closing
   * the brief). In wide side-by-side mode the brief stays visible on the right
   * beside the new chat; in takeover or narrow/medium sheet modes the brief stays
   * open in the target thread's workspace while bringing its chat to the front.
   */
  const openThreadKeepingBrief = useCallback(
    (id: string, briefTab: WorkspaceTab) => {
      const target = state.threads.find((item) => item.id === id);
      const persistBriefForTarget = () => {
        if (id === selectedRef.current) return;
        const key = `river-pilot-workspace-${id || 'empty'}`;
        const nextWorkspace = {
          ...openTab(savedWorkspace(localStorage.getItem(key)), briefTab),
          // Mark any older off-screen `thread.document` already seen so remounting
          // RecordPane does not restore that document over this jump or when
          // later returning to the Briefs list.
          ...(target?.document ? { document: target.document } : {}),
        };
        localStorage.setItem(
          key,
          JSON.stringify(nextWorkspace, (k, value) =>
            k === 'location' || k === 'briefOrder' ? undefined : value,
          ),
        );
      };
      const sideBySide = layout === 'wide' && !takeover;
      if (sideBySide) {
        persistBriefForTarget();
        if (target) {
          openLinkedThread(id, { document: briefTab });
          return;
        }
        navigate({
          thread: id,
          document: briefTab,
          destination: undefined,
          warpFilter: navigation.getState().current.location.warpFilter,
        });
        revealWorkspace(id);
        return;
      }
      // Takeover or narrow/medium sheet: keep the brief open in the target thread's
      // workspace storage so it is never closed, while bringing the chat into view.
      if (id !== selectedRef.current) {
        persistBriefForTarget();
        if (target) {
          openLinkedThread(id, { document: undefined, latest: true });
        } else {
          navigate({
            thread: id,
            document: undefined,
            destination: undefined,
            warpFilter: navigation.getState().current.location.warpFilter,
          });
        }
      } else {
        if (takeover) showChat();
        else closeSheet('workspace');
        setSurface('chat');
      }
      closeSheet('workspace');
      setChatFront(true);
    },
    [
      layout,
      takeover,
      state.threads,
      openLinkedThread,
      navigate,
      navigation,
      revealWorkspace,
      showChat,
      closeSheet,
      setSurface,
    ],
  );
  const openNeed = useCallback(
    (threadId: string, itemId?: string, needId?: string) => {
      openLinkedThread(threadId, { item: itemId, need: needId, latest: !itemId });
    },
    [openLinkedThread],
  );
  // A clicked notification's target waits here until its thread has loaded:
  // the click can come during startup, or launch River Pilot.
  const clicked = useRef<NotificationTarget | undefined>(undefined);
  const [clicks, setClicks] = useState(0);
  useEffect(
    () =>
      followNotificationClicks(
        (announced) => listen('river-pilot-open-notification', announced),
        () => invoke<NotificationTarget | null>('take_notification_target'),
        (target) => {
          clicked.current = target;
          setClicks((count) => count + 1);
        },
        reportUnscoped,
      ),
    [],
  );
  const openNotification = useEffectEvent((target: NotificationTarget) => {
    const { threadId, itemId, needId } = notificationDestination(target, state.needsHuman ?? []);
    if (itemId) openNeed(threadId, itemId, needId);
    else openLinkedThread(threadId);
  });
  useEffect(() => {
    const target = clicked.current;
    if (!target || !state.threads.some((thread) => thread.id === target.threadId)) return;
    clicked.current = undefined;
    openNotification(target);
  }, [clicks, state.threads]);
  // A `river-pilot://` link waits here until the store has loaded: it can come
  // during startup, or launch River Pilot.
  const openedLink = useRef<string | undefined>(undefined);
  const [openedLinks, setOpenedLinks] = useState(0);
  useEffect(
    () =>
      followNotificationClicks<string>(
        (announced) => listen('river-pilot-open-link', announced),
        () => invoke<string | null>('take_link'),
        (link) => {
          openedLink.current = link;
          setOpenedLinks((count) => count + 1);
        },
        reportUnscoped,
      ),
    [],
  );
  /** Goes where a link points; only navigates, and says what went differently. */
  /** The links opened so far: a look into history answers only for the latest. */
  const linkCount = useRef(0);
  const openLink = useEffectEvent((raw: string) => {
    const count = ++linkCount.current;
    // What an earlier link said no longer applies.
    dismissNotice();
    let plan: LinkPlan;
    try {
      plan = planLink(parseRiverPilotLink(raw), state.threads, state.needsHuman ?? []);
    } catch (error) {
      if (error instanceof LinkProblem) showNotice(error.message);
      else reportUnscoped(error);
      return;
    }
    if (plan.kind === 'needs') {
      window.dispatchEvent(new CustomEvent(OPEN_WORKSPACE_VIEW, { detail: 'needs' }));
      showNotice(plan.notice);
      return;
    }
    const { threadId, itemId, needId, find, notice } = plan;
    openLinkedThread(threadId, itemId ? { item: itemId, need: needId } : undefined);
    if (!find) {
      if (notice) showNotice(notice);
      return;
    }
    if (notice) showNotice(notice);
    // A question no Needs-you item waits on: look for it in the thread's
    // history, go to it if it is there, and say what became of it. Another
    // link, or leaving the thread, makes the answer moot: the search stops
    // and says nothing.
    const opened = navigation.getState().current.location;
    const wanted = () =>
      count === linkCount.current && navigation.getState().current.location.thread === threadId;
    findTranscriptItem(transcripts, threadId, find, wanted).then(
      (item) => {
        if (!wanted()) return;
        const outcome = questionOutcome(item);
        if (outcome.reveal && navigation.getState().current.location === opened) {
          setRevealRequest((request) => request + 1);
          navigate({ ...opened, item: find }, { replace: true });
        }
        const text = [notice, outcome.notice].filter(Boolean).join(' ');
        if (text) showNotice(text);
      },
      (error: unknown) => {
        if (error instanceof Superseded || !wanted()) return;
        showNotice(
          [notice, `River Pilot couldn't look for that question: ${errorText(error)}`]
            .filter(Boolean)
            .join(' '),
        );
      },
    );
  });
  useEffect(() => {
    const link = openedLink.current;
    if (!link || !initialized) return;
    openedLink.current = undefined;
    openLink(link);
  }, [openedLinks, initialized]);
  const openStatusEvent = useCallback(
    (event: ActivityEvent) => {
      if (!event.recordThreadId) return;
      openLinkedThread(event.recordThreadId, {
        item: event.itemId ?? undefined,
        ...(!event.itemId ? { document: { id: 'needs', kind: 'needs' }, statusEvent: event } : {}),
      });
      // An event opens in its thread's pane, which shows once the move is made.
      revealWorkspace(event.recordThreadId);
    },
    [openLinkedThread, revealWorkspace],
  );
  const openWarp = useCallback(
    (id: string) => {
      navigate({ ...navigation.getState().current.location, warpFilter: id });
      setQuery('');
      setBacklog(true);
      setRetired(true);
      setWarpCollapsed(id, false);
      setLeftPane(true);
      localStorage.setItem('river-pilot-pane-left', 'shown');
    },
    [setWarpCollapsed, navigate, navigation],
  );
  /** Selects a created thread unless a later click created another or navigation moved since its click. */
  const selectCreated = useCallback(
    (id: string, atClick: Location) => {
      const unmoved = navigation.getState().current.location === atClick;
      if (!closeRequested.current.has(id) && unmoved && lastCreate.current === id)
        select(id, { replace: true });
    },
    [navigation, select],
  );
  // Whether the New Thread dialog shows, as `createQuick`'s folder fallback
  // asks: as rendered, and at once where it opens the dialog itself.
  const newThreadDialog = useRef(creating !== false);
  useLayoutEffect(() => {
    newThreadDialog.current = creating !== false;
  }, [creating]);
  const createQuick = useCallback(
    async (
      warp?: string,
      hostChoice?: string,
      debug = false,
      settings?: Pick<Thread, 'model' | 'effort' | 'contextWindow'>,
      /**
       * Opens the thread at the click, its composer focused, rather than once
       * its host confirms it: ⌘N's own. A start that acts on the thread once
       * it exists, as sending a first message does, opens it then.
       */
      opensAtOnce = false,
      /**
       * Called at once where it acts: it opens the folder dialog, or starts
       * the thread. Turned down (no workspace can be chosen here), it does
       * neither, and is not called.
       */
      acted?: () => void,
    ): Promise<string | undefined> => {
      const host = debug ? '' : (hostChoice ?? defaultHost());
      if (workspaceRequired && !host && !debug) return;
      // A thread its host has not confirmed lends nothing to a create: its host does not know it.
      const confirmed = (thread: Thread | undefined) =>
        thread && !provisionalIds.current.has(thread.id) ? thread : undefined;
      const selected = state.threads.find((t) => t.id === selectedRef.current);
      const sibling = warp
        ? confirmed(selected)?.warp === warp
          ? selected
          : state.threads.find((t) => t.warp === warp && confirmed(t))
        : undefined;
      // A thread's folder is a path on its host; a thread on another host
      // cannot lend it. Without a default workspace the new thread joins
      // the project of the selected thread on the target host, else the
      // most recently used one there.
      const onHost = (thread: Thread | undefined) =>
        thread && runsOn(thread, host) ? thread : undefined;
      const current = warp
        ? onHost(sibling)
        : debug || config.defaultWorkspace || (host && hostWorkspace(host))
          ? undefined
          : workspaceSource(
              state.threads.filter((thread) => onHost(thread)),
              onHost(selected),
              provisionalIds.current,
            );
      const debugCwd = config.defaultWorkspace || '~';
      const title = debug
        ? `Debug ${new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}`
        : 'New thread';
      if (!debug && !current && !host && !config.defaultWorkspace) {
        if (warp) throw new Error('Choose a project before adding a thread to this warp.');
        // Its dialog shows already: asked again, nothing changes, and
        // nothing counts.
        if (newThreadDialog.current) return;
        newThreadDialog.current = true;
        setCreating({});
        acted?.();
        return;
      }
      acted?.();
      const id = crypto.randomUUID();
      const model = settings
        ? { model: settings.model, effort: settings.effort }
        : lastUsedModel(state.threads, {
            model: config.defaultModel,
            effort: config.defaultEffort,
          });
      const contextWindow = settings?.contextWindow ?? null;
      const provisional: Thread = {
        id,
        title,
        untitled: !debug,
        cwd: debug
          ? debugCwd
          : current
            ? current.cwd
            : host
              ? hostWorkspace(host)
              : config.defaultWorkspace,
        host: hostIdOf(host),
        model: debug ? config.defaultModel : model.model,
        effort: debug ? config.defaultEffort : model.effort,
        window: 0,
        contextWindow,
        instructions: '',
        placement: 'active',
        hold: '',
        unread: false,
        queuePaused: false,
        setup: debug ? undefined : { state: 'preparing', detail: 'Creating the thread' },
        warp: warp ?? null,
        position: createdPosition(
          state.threads.filter((thread) => !uncertainCreates.current.has(thread.id)),
          warp ?? null,
        ),
        draft: '',
        document: '',
        scroll: 0,
        status: 'idle',
        provisional: {},
      };
      // The row is on screen at once and stays until the host's row arrives.
      // Until the host confirms the thread, it shows as a loaded empty
      // transcript, and nothing that would ask the host about it does: its
      // details, its transcript, a send or a reading position wait.
      provisionalIds.current.add(id);
      awaitingRow.current.add(id);
      lastCreate.current = id;
      holdCreated(id);
      transcripts.created(id);
      setState((s) => {
        const next = applyMetadataEvent(s, { kind: 'thread', threadId: id, thread: provisional });
        const uncertain = uncertainCreates.current;
        if (!uncertain.size) return next;
        const settled = next.threads.filter((thread) => !uncertain.has(thread.id));
        const relaid = keepCreated(settled, next.threads, new Set(uncertain.keys()), uncertain);
        return { ...next, threads: relaid };
      });
      if (opensAtOnce) {
        openedFrom.current.set(id, navigation.getState().current.location);
        select(id, { replace: true });
      }
      const locationAtClick = navigation.getState().current.location;
      const creation = workflow<Thread>(id, 'create', {
        title,
        untitled: !debug,
        fromThread: warp ? current?.id : undefined,
        projectOf: warp ? undefined : current?.id,
        cwd: debug
          ? debugCwd
          : current
            ? undefined
            : host
              ? hostWorkspace(host) || undefined
              : config.defaultWorkspace,
        host,
        warp,
        ...(debug ? {} : model),
        contextWindow,
      });
      creations.current.set(id, creation);
      try {
        const created = await creation;
        const deleted = !provisionalIds.current.has(id);
        provisionalIds.current.delete(id);
        openedFrom.current.delete(id);
        confirmCreated(id);
        transcripts.confirmed(id);
        // A host row that came first is newer than this reply.
        setState((s) => {
          if (!awaitingRow.current.has(id)) return s;
          const position = s.threads.find((t) => t.id === id)?.position ?? created.position;
          const thread = { ...created, position };
          return hideClosing(
            applyMetadataEvent(s, { kind: 'thread', threadId: id, thread }),
            closing.current,
          );
        });
        void loadViews();
        if (!deleted && !opensAtOnce) selectCreated(id, locationAtClick);
        if (awaitingRow.current.has(id)) {
          const peer = Boolean(created.host && created.host !== selfHostId());
          answeredAt.current.set(id, { epoch: ++epoch.current, peer });
          // A read already under way may have passed its deletion; only a newer read can show it.
          void (peer ? peerReadRef : reloadRef).current().catch(fail);
        }
        return id;
      } catch (error) {
        // Creating is not safe to repeat: a lost answer waits for the host's row, a deletion or a refusal.
        if (isLinkError(error) || refusedAsRepeat(error)) {
          if (awaitingRow.current.has(id)) {
            uncertainCreates.current.set(id, opensAtOnce ? null : locationAtClick);
            markUnconfirmed.current();
          } else if (provisionalIds.current.has(id)) {
            provisionalIds.current.delete(id);
            confirmCreated(id);
            transcripts.confirmed(id);
            if (!opensAtOnce) selectCreated(id, locationAtClick);
          }
          return;
        }
        if (opensAtOnce && awaitingRow.current.has(id)) {
          // Opened at the click, it may hold text typed meanwhile: it stays,
          // never sent to the host, with the reason in its composer until
          // the user discards it. A send waiting for it fails and keeps its
          // text in the composer.
          refuseCreated(id, error);
          const failed = createFailure(error);
          setState((s) => ({
            ...s,
            threads: s.threads.map((thread) =>
              thread.id === id ? { ...thread, setup: undefined, provisional: { failed } } : thread,
            ),
          }));
        } else {
          forgetCreated(id);
          setState((s) => applyMetadataEvent(s, { kind: 'threadDeleted', threadId: id }));
        }
        // A start that opens its thread once confirmed offers the dialog in its
        // place; one opened at the click keeps its composer, which says why.
        if (!warp && current && !opensAtOnce) setCreating({});
        throw error;
      } finally {
        creations.current.delete(id);
      }
    },
    [
      state.threads,
      config.defaultModel,
      config.defaultEffort,
      config.defaultWorkspace,
      workspaceRequired,
      loadViews,
      navigation,
      forgetCreated,
      select,
      selectCreated,
      transcripts,
      fail,
    ],
  );
  /** Starts a thread as ⌘N would, with `prompt` as its first message. */
  const startThread = useCallback(
    (prompt: string) =>
      startThreadWith(prompt, {
        create: createQuick,
        send: (threadId, text) =>
          submit(
            {
              id: crypto.randomUUID(),
              threadId,
              prompt: text,
              skills: [],
              attachments: [],
              delivery: 'steer',
            },
            null,
          ),
        keep: (threadId, text) => seedComposerDraft(threadId, { text, attachments: [] }),
      }),
    [createQuick],
  );
  const [startingChief, setStartingChief] = useState(false);
  // Shown once: where the Chief of Staff is, or that one can be set up.
  const [chiefHint, setChiefHint] = useState(() => localStorage.getItem(CHIEF_HINT_KEY) !== 'seen');
  // In state, not a ref: the hint places itself once the icon is in the page.
  const [chiefMark, setChiefMark] = useState<HTMLDivElement | null>(null);
  const dismissChiefHint = useCallback(() => {
    localStorage.setItem(CHIEF_HINT_KEY, 'seen');
    setChiefHint(false);
  }, []);
  // What waits on the user that they have looked at: by id, kept across launches. The Chief of
  // Staff's icon marks anything else, so a dot means something new, whatever its priority.
  const [seenNeeds, setSeenNeeds] = useState(readSeenNeeds);
  const openWaiting = useMemo(() => openNeeds(state.needsHuman ?? []), [state.needsHuman]);
  const unseenNeeds = openWaiting.some((need) => !seenNeeds.has(seenKey(need)));
  // The cards the Inbox page and the Status board draw now, as each reports them.
  const [drawnNeeds, setDrawnNeeds] = useState<Readonly<Record<string, readonly string[]>>>({});
  const reportNeedsShown = useCallback(
    (source: string, keys: readonly string[]) =>
      setDrawnNeeds((current) => {
        const before = current[source] ?? [];
        return before.length === keys.length && before.every((key, index) => key === keys[index])
          ? current
          : { ...current, [source]: keys };
      }),
    [],
  );
  // Looked at, in a focused window: a question, an approval or a decision shows as a card in the
  // thread that asked it while that thread is open, and the Inbox and the Status board report the
  // cards they draw. What arrives in the background, or is drawn nowhere on screen, stays new, as
  // does what arrives while Settings covers the window.
  const looking = windowFocused && !settings;
  const shownNeeds = !looking
    ? []
    : [
        // Opening the Chief of Staff, whose icon holds the dot, is catching up on all of it.
        ...(!activity && thread && thread.id === chief?.id ? openWaiting.map(seenKey) : []),
        ...(!activity && thread
          ? openWaiting
              .filter(
                (need) =>
                  need.threadId === thread.id &&
                  !need.legacy &&
                  (need.kind === 'question' ||
                    need.kind === 'approval' ||
                    need.kind === 'decision') &&
                  (need.declaredKind === undefined || need.declaredKind === 'decision'),
              )
              .map(seenKey)
          : []),
        ...Object.values(drawnNeeds).flat(),
      ];
  // Settles in one update (`markSeen`): updated during render, it must never flip back and forth.
  const nextSeen = markSeen(seenNeeds, shownNeeds, openWaiting.map(seenKey));
  if (nextSeen !== seenNeeds) setSeenNeeds(nextSeen);
  useEffect(() => saveSeenNeeds(seenNeeds), [seenNeeds]);
  // Held while a setup runs, so the icon and its shortcut start one Chief of Staff, not two.
  const chiefSetup = useRef(false);
  /**
   * Opens the Chief of Staff with its row ready, as a link to a thread does: past a search, a
   * warp filter, a folded warp or a closed section, never opening a closed thread list and
   * respecting the Chief of Staff's own workspace pane state. With none, starts one.
   *
   * Asked for before the window has read its threads, it waits for them: which thread is the
   * Chief of Staff, if any, is not known until then, and starting one sooner would open the folder
   * dialog for a default workspace that has only not arrived yet, or start a second Chief of Staff.
   * A bootstrap that failed read none, so it waits on through it for one that reads them.
   */
  const heldChief = useRef(false);
  const openChief = useCallback(() => {
    if (!loaded) {
      heldChief.current = true;
      showToast(
        'Opening the Chief of Staff once River Pilot has loaded',
        document.querySelector<HTMLElement>('.status-bar'),
      );
      return;
    }
    if (chief) {
      openLinkedThread(chief.id);
      return;
    }
    // With none, starts one: a new thread that acts for the user, sent the setup skill. The click
    // is the user's grant; the thread's first message goes out after it, so the setup runs with
    // it. This is the only way to start one, so nothing starts one before the threads are read.
    void (async () => {
      if (chiefSetup.current) return;
      chiefSetup.current = true;
      setStartingChief(true);
      try {
        await startThreadWith('/chief-of-staff', {
          create: createQuick,
          send: async (threadId, text) => {
            // The setup runs as a thread that acts for the user: the host has that before the
            // message goes. A refusal keeps the message as the new thread's draft.
            await act({ action: 'set_delegate', id: threadId, delegate: true });
            return submit(
              {
                id: crypto.randomUUID(),
                threadId,
                prompt: text,
                // As a message typed in the new-thread box: the agent finds the skill its text names.
                skills: [],
                attachments: [],
                delivery: 'steer',
              },
              null,
            );
          },
          keep: (threadId, text) => seedComposerDraft(threadId, { text, attachments: [] }),
        });
      } catch (error) {
        fail(error);
      } finally {
        chiefSetup.current = false;
        setStartingChief(false);
      }
    })();
  }, [loaded, chief, openLinkedThread, createQuick, fail]);
  useEffect(() => {
    if (!loaded || !heldChief.current) return;
    heldChief.current = false;
    openChief();
  }, [loaded, openChief]);
  /**
   * Whether the Chief of Staff shows: on screen; being started, its icon
   * disabled meanwhile, as `openChief` starts one at a time; or an ask held
   * until the threads are read, which opens it then.
   */
  const chiefShows = useEffectEvent(() =>
    !loaded ? heldChief.current : chief ? thread?.id === chief.id && !activity : startingChief,
  );
  /** Whether the thread search has the keyboard. */
  const searchShows = useEffectEvent(
    () => leftPane && !!searchBox.current && document.activeElement === searchBox.current,
  );
  /** Forgets a create whose answer was lost, here only; a host row that arrives later is an ordinary row. */
  const threadIds = useMemo(() => new Set(state.threads.map((t) => t.id)), [state.threads]);
  const draftRecovery = useMemo(
    () => ({
      threadIds,
      async restore(contents: ComposerDraft) {
        const id = await createQuick();
        if (!id)
          throw new Error(
            'Choose a project for the new thread first; the draft stays on the status board.',
          );
        seedComposerDraft(id, contents);
        await flushDrafts(id);
      },
    }),
    [threadIds, createQuick],
  );
  const forkThread = useCallback(
    async (id: string, item?: string, host?: string) => {
      if (forkPending.current) return;
      forkPending.current = true;
      setForking(true);
      setMenu(undefined);
      const selectedAtStart = selectedRef.current;
      try {
        const created = await act<Thread>(
          host ? { action: 'fork_to_host', id, item, host } : { action: 'fork_thread', id, item },
        );
        setState((s) =>
          applyMetadataEvent(s, { kind: 'thread', threadId: created.id, thread: created }),
        );
        if (selectedRef.current === selectedAtStart) select(created.id);
      } catch (error) {
        fail(error);
      } finally {
        forkPending.current = false;
        setForking(false);
      }
    },
    [fail, select],
  );
  const pickForkHost = useCallback(async (id: string, item?: string, from?: Element) => {
    setMenu(undefined);
    setForkPick({ id, item, at: below(from ?? document.body) });
  }, []);
  const copyReference = useCallback(
    async (t: Thread) => {
      if (referencePending.current) return;
      const request = {};
      referenceRequest.current = request;
      setCopyingReference(t);
      setReferenceWaiting(true);
      /** Clears what this request shows, unless a newer context copy shows its own. */
      const finished = () => {
        if (referenceRequest.current !== request) return;
        referenceRequest.current = undefined;
        setReferenceWaiting(false);
        setCopyingReference(undefined);
      };
      try {
        // A thread its host has not confirmed is exported once it is, unless
        // another copy replaces this one meanwhile, or the window goes.
        await confirmedLatest('copy', [t.id], windowWaits());
      } catch (error) {
        finished();
        // Replaced, or its host refused to create the thread, which its
        // composer says.
        if (cancelled(error) || notCreated(error)) return;
        throw new Error(`Could not copy context reference for ${t.title}: ${String(error)}`, {
          cause: error,
        });
      }
      setReferenceWaiting(false);
      referencePending.current = true;
      try {
        const paths = await workflow<{ transcript: string; record: string }>(t.id, 'export');
        const details = await workflow<{
          prs: { url: string }[];
          workspaces: { branch: string | null }[];
        }>(t.id, 'details', { milestones: 'newest' });
        await copyText(
          `Thread: ${t.title}\nID: ${t.id}\nWorktree: ${t.cwd}\nBranch: ${details.workspaces[0]?.branch ?? 'detached'}\nRecord: ${paths.record}\nTranscript: ${paths.transcript}\n${details.prs.map((p) => p.url).join('\n')}`,
        );
        setMenu((current) => (current?.id === t.id ? undefined : current));
        showToast(
          `Copied context reference for ${t.title}`,
          document.querySelector<HTMLElement>('.status-bar'),
        );
      } catch (error) {
        // Its host refused to create it, which its composer says.
        if (error instanceof NotCreated) return;
        throw new Error(`Could not copy context reference for ${t.title}: ${String(error)}`, {
          cause: error,
        });
      } finally {
        referencePending.current = false;
        finished();
      }
    },
    [windowWaits],
  );
  const focusProject = useCallback(
    (threads: string[]) => {
      if (threads.length === 0) return;
      select(threads.includes(selectedRef.current) ? selectedRef.current : threads[0]);
    },
    [select],
  );
  const quit = useCallback(
    () =>
      quitAfterSaving(
        flushDrafts,
        () =>
          confirm('Quit? Active turns will be interrupted.', {
            title: 'Quit',
            kind: 'warning',
          }),
        () => invoke('quit'),
      ),
    [],
  );
  useLayoutEffect(() => {
    setQuitHandler(() => quit().catch(fail));
  }, [quit, fail]);
  const runOn = useEffectEvent(async ({ host, thread }: NewThreadOn) => {
    await uploadsSettled(thread);
    const source = state.threads.find((entry) => entry.id === thread);
    // Attachments are files on the thread's own host, so a draft holding any stays there.
    if (
      !source ||
      !closableNow.current.has(thread) ||
      cachedComposerDraft(thread)?.attachments.length
    ) {
      setCreating({ host });
      return;
    }
    const moved = await createQuick(source.warp ?? undefined, host, false, {
      ...source,
      contextWindow: threadContextWindow(source),
    });
    if (!moved) return;
    await uploadsSettled(thread);
    const draft = cachedComposerDraft(thread);
    if (draft?.attachments.length) return;
    if (draft?.text.trim()) {
      seedComposerDraft(moved, { text: draft.text, attachments: [] });
      await flushDrafts(moved);
      if (cachedComposerDraft(thread) !== draft || uploading(thread)) return;
      updateComposerDraft(thread, (current) => ({ ...current, text: '' }));
    }
    closeThread(thread);
  });
  useEffect(() => {
    const open = (event: Event) =>
      void runOn((event as CustomEvent<NewThreadOn>).detail).catch(fail);
    window.addEventListener(NEW_THREAD_ON, open);
    return () => window.removeEventListener(NEW_THREAD_ON, open);
  }, [fail]);
  // A quick new thread asked for before the startup snapshot gave this window
  // its config and threads waits for them: deciding sooner would open the
  // folder dialog for a default workspace that has only not arrived yet. It
  // says so at once, and goes on as soon as the window has loaded, where a
  // thread without a workspace still opens the dialog. Nothing else waits.
  // The held ask, with what reports it where it acts (`createQuick`'s `acted`).
  const heldNewThread = useRef<{ acted?: () => void } | null>(null);
  /** New Thread; `acted` reports it, where it opens the folder dialog or starts a thread. */
  const newThread = useCallback(
    (acted?: () => void) => {
      if (!initialized) {
        // Asked again while held: one thread starts once loaded, reported once.
        heldNewThread.current ??= { acted };
        showToast(
          'Opening a new thread once River Pilot has loaded',
          document.querySelector<HTMLElement>('.status-bar'),
        );
        return;
      }
      void createQuick(undefined, undefined, false, undefined, true, acted).catch(fail);
    },
    [initialized, createQuick, fail],
  );
  useEffect(() => {
    const held = heldNewThread.current;
    if (!initialized || !held) return;
    heldNewThread.current = null;
    void createQuick(undefined, undefined, false, undefined, true, held.acted).catch(fail);
  }, [initialized, createQuick, fail]);
  const nativeNewThread = useEffectEvent(newThread);
  const nativeNewThreadDialog = useEffectEvent(() =>
    openPlace('menu', creating !== false, () => setCreating({})),
  );
  const nativeImportSessions = useEffectEvent(() =>
    openPlace('menu', importing, () => setImporting(true)),
  );
  const nativeShowPullRequests = useEffectEvent(() =>
    openPlace('menu', destinationShows('prs'), () => showDestination('prs')),
  );
  const nativeOpenSettings = useEffectEvent(() =>
    openPlace('menu', settings !== false, () => setSettings('general')),
  );
  useEffect(() => {
    const listener = listen<string>('river-pilot-file-action', ({ payload }) => {
      // Counted where it acts: it starts a thread, or opens the folder dialog.
      if (payload === 'new-thread') nativeNewThread(() => undefined);
      if (payload === 'new-thread-dialog') nativeNewThreadDialog();
      if (payload === 'import-sessions') nativeImportSessions();
      if (payload === 'open_prs') nativeShowPullRequests();
    });
    return () => {
      void listener.then((stop) => stop());
    };
  }, []);
  const openFromTray = useEffectEvent((target: TrayOpenTarget) => {
    setSettings(false);
    closeSheet('threads');
    if (target.itemId || target.needId) openNeed(target.threadId, target.itemId, target.needId);
    else openLinkedThread(target.threadId);
  });
  useEffect(() => {
    const listener = listen<TrayOpenTarget>('river-pilot-tray-open', ({ payload }) => {
      openFromTray(payload);
    });
    return () => {
      void listener.then((stop) => stop());
    };
  }, []);
  useEscape(palette, () => {
    setPalette(false);
    setPaletteSelect(undefined);
  });
  useEscape(Boolean(menu), () => setMenu(undefined));
  useEffect(() => {
    let disposed = false;
    let ready = false;
    let loaded = false;
    let needsHuman: NeedsHuman[] | undefined;
    let repoUrls: Record<string, string> | undefined;
    let needsHeard = false;
    let repoUrlsHeard = false;
    // How many configs the host has announced. One announced while a snapshot
    // was being read is newer than the snapshot's, which must not replace it:
    // a telemetry opt-out made meanwhile would be undone.
    let configsHeard = 0;
    let localActivity: Record<string, ThreadActivity> = {};
    // A peer's threads, applied from its events as before the window tailed
    // rows; a reload replays the events that arrive while it is in flight.
    let peers: Snapshot = emptyPeers;
    let reloading: RuntimeEvent[] | undefined;
    // The start of the latest peer read, bootstraps included: an older read's snapshot is dropped.
    let peerReadStart = 0;
    // A create answered before an authoritative read began is in it unless it was deleted.
    const releaseAbsent = (start: number, peer: boolean, present: (id: string) => boolean) => {
      for (const [id, answer] of answeredAt.current)
        if (answer.peer === peer && answer.epoch < start && !present(id)) forgetCreated(id);
    };
    const buffered: Batch[] = [];
    const pigeonPost = createPigeonPost();
    const stops: (() => void)[] = [clearPigeons];
    // The host's rows confirm earlier edits; edits still in flight are laid
    // back over them, and reads the window showed hold until the host has them.
    const confirm = (thread: Thread) => {
      awaitingRow.current.delete(thread.id);
      answeredAt.current.delete(thread.id);
      if (uncertainCreates.current.has(thread.id)) {
        const atClick = uncertainCreates.current.get(thread.id);
        uncertainCreates.current.delete(thread.id);
        provisionalIds.current.delete(thread.id);
        if (atClick) selectCreated(thread.id, atClick);
      }
      // The host's row confirms a thread this window created: what waited for it goes.
      openedFrom.current.delete(thread.id);
      confirmCreated(thread.id);
      transcripts.confirmed(thread.id);
      receiveRow(hostThreads.current, pendingIntents.current, thread);
      if (!thread.unread) reading.current.delete(thread.id);
      for (const intent of [...pendingIntents.current.values()].sort((a, b) => a.at - b.at)) {
        if (intent.threadId !== thread.id || intent.action.action !== 'set_unread') continue;
        if (intent.action.unread !== thread.unread) break;
        pendingIntents.current.delete(intent.id);
      }
    };
    const applyRows = (batch: Batch) => {
      const changes = rowsStore.apply(batch);
      transcripts.applyRows(changes);
      for (const thread of changes.threads) confirm(thread);
      for (const id of changes.deletedThreads) {
        hostThreads.current.delete(id);
        closing.current.delete(id);
        forgetCreated(id);
        clearThreadPageData(id);
      }
      const rows = rowsStore.get();
      if (changes.items.length)
        setResolvedControls((current) => updateResolvedControls(current, changes.items));
      showRows(rows, changes.items);
      if (changes.touched.has('warps')) setWarps(warpsOf(rows));
      if (changes.events.some(({ body }) => body.kind === 'usage' && body.estimated === false))
        setWelcome((value) => (value ? { ...value, dismissed: true } : value));
      for (const item of changes.items) forgetResolvedAnswer(item);
      if (loaded && pigeons.current) for (const item of changes.items) pigeonPost(item);
    };
    // What arrives before the bootstrap is laid over the snapshot after it.
    const peerBuffer: RuntimeEvent[] = [];
    const applyPeer = (event: RuntimeEvent) => {
      reloading?.push(event);
      const applied = applyMetadataEvent(peers, event);
      const changed = applied !== peers;
      peers = applied;
      peerThreadsStore.set(peers.threads);
      if (event.kind === 'thread' && event.thread && !event.thread.deleted) confirm(event.thread);
      if (event.kind === 'threadDeleted' || event.thread?.deleted) {
        hostThreads.current.delete(event.threadId);
        closing.current.delete(event.threadId);
        forgetCreated(event.threadId);
        clearThreadPageData(event.threadId);
      }
      rowsStore.peer({ threadId: event.threadId, event });
      // Streamed text and other events the shown threads do not hold
      // change nothing here; the rest render once per frame.
      if (changed) showPeers.request();
      if (event.kind === 'usage' && event.estimated === false)
        setWelcome((value) => (value ? { ...value, dismissed: true } : value));
      if (event.kind === 'item' && event.item) {
        setResolvedControls((current) => updateResolvedControls(current, [event.item!]));
        forgetResolvedAnswer(event.item);
      }
      if (loaded && pigeons.current && event.kind === 'item' && event.item) pigeonPost(event.item);
    };
    // A linked host's events arrive in bursts, one per streamed chunk of
    // every thread it runs: they render the window once per frame.
    const showPeers = coalesceToFrame(() => {
      if (!disposed) showRows(rowsStore.get());
    });
    const showRows = (rows: Rows, resolvedItems: readonly Item[] = []) => {
      markUnconfirmed.current();
      const derived = shownOf(rows, peers, localActivity);
      pruneDismissedAlerts(dismissedAlerts.current, derived.items, resolvedItems);
      const hiddenAlerts = new Set(dismissedAlerts.current.keys());
      setState((current) => {
        const threads = keepCreated(
          derived.threads,
          current.threads,
          awaitingRow.current,
          uncertainCreates.current,
        );
        const seen = hideDismissedAlerts(
          holdReads({ ...current, ...derived, threads }, reading.current),
          hiddenAlerts,
        );
        const pending = [...pendingIntents.current.values()].sort((a, b) => a.at - b.at);
        return hideClosing(pending.length ? reapplyPending(seen, pending) : seen, closing.current);
      });
    };
    void (async () => {
      stops.push(
        await listen<Batch>('river-pilot-rows', ({ payload }) => {
          if (ready) {
            applyRows(payload);
            return;
          }
          // Open transcripts take item rows at once; the rest waits for the bootstrap.
          transcripts.applyRows(applyBatch(emptyRows, payload).changes);
          buffered.push(payload);
        }),
        await listen<RuntimeEvent>('river-pilot-event', ({ payload }) => {
          transcripts.apply(payload);
          if (ready) applyPeer(payload);
          else {
            peerBuffer.push(payload);
            reloading?.push(payload);
          }
        }),
        await listen<string>('river-pilot-changed', ({ payload }) => {
          rowsStore.peer({ threadId: payload, changed: true });
        }),
        await listen<{ threadId: string; item: Item }>('river-pilot-live', ({ payload }) => {
          transcripts.applyLive(payload.threadId, payload.item);
        }),
        await listen<{ host?: string; threads?: string[] }>(
          'river-pilot-transcript-stale',
          ({ payload }) => {
            if (payload?.threads?.length) transcripts.reread(payload.threads, true);
          },
        ),
        await listen('river-pilot-rebase', () => {
          // Another store: every cached page and row is from the old one.
          transcripts.reset();
          clearDocumentCache();
          setResolvedControls((current) => (current.size ? new Set() : current));
          void retry();
        }),
        await listen<NeedsHuman[]>('river-pilot-needs-human', ({ payload }) => {
          needsHuman = payload;
          needsHeard = true;
          if (ready) {
            setResolvedControls((current) => pruneResolvedControls(current, payload));
            setState((state) => ({ ...state, needsHuman: payload }));
          }
        }),
        await listen<Record<string, string>>('river-pilot-repo-urls', ({ payload }) => {
          repoUrls = payload;
          repoUrlsHeard = true;
          if (ready) setState((state) => ({ ...state, repoUrls: payload }));
        }),
        await listen<Record<string, ThreadActivity>>('river-pilot-activity', ({ payload }) => {
          localActivity = payload;
          if (ready) showPeers.request();
        }),
      );
      stops.push(
        await listen<string>('river-pilot-error', ({ payload }) => reportUnscoped(payload)),
      );
      stops.push(
        await listen<NeedsYouNotice[]>('river-pilot-notices', ({ payload }) => setNotices(payload)),
      );
      // What the app raises from now on, then what it raised before this listened.
      stops.push(
        await listen<AppRaised>('river-pilot-app-notice', ({ payload }) =>
          setAppNotices((shown) => addAppNotice(shown, payload)),
        ),
      );
      void (async () => {
        // A host from before `app_notices` answers nothing.
        const raised = (await invoke<AppRaised[] | undefined>('app_notices')) ?? [];
        setAppNotices((shown) => raised.reduce(addAppNotice, shown));
      })().catch(reportUnscoped);
      stops.push(
        await listen<Config>('river-pilot-config', ({ payload }) => {
          configsHeard += 1;
          setConfig(mergeConfig(payload));
        }),
      );
      stops.push(
        await listen<ExtensionMetadata>('river-pilot-extension-metadata', ({ payload }) => {
          setExtensionMetadata(payload);
        }),
      );
      void (async () => {
        const meta = await invoke<ExtensionMetadata | undefined>('extension_metadata');
        if (meta) setExtensionMetadata(meta);
      })().catch(() => {});
      stops.push(await listen('river-pilot-open-settings', () => nativeOpenSettings()));
      stops.push(await listen('river-pilot-all-work', () => showDestination('history')));
      stops.push(
        await listen<string>('river-pilot-debug-action', ({ payload }) => {
          if (payload === 'next-message') {
            setDebugPanel(true);
          } else if (payload === 'toggle-inline-tab-status') {
            showInlineTabStatus.set(showInlineTabStatus.get() === 'on' ? 'off' : 'on');
          }
        }),
      );

      stops.push(
        await listen<{ project: Project; threads: string[] }>(
          'river-pilot-open-project',
          ({ payload }) => {
            setLaunched(payload.project);
            focusProject(payload.threads);
          },
        ),
      );
      if (disposed) {
        stops.forEach((stop) => stop());
        return;
      }
      const selected = selectedRef.current;
      if (selected) {
        const release = transcripts.subscribe(selected, () => {});
        startupTranscript.current = release;
        stops.push(release);
        void transcripts.ensure(selected);
        await Promise.resolve();
      }
      await loadHosts().catch(() => {});
      // The rows and the cursor come from one read of the log; batches the
      // daemon sends after that cursor are buffered until the rows are in.
      let bootstrapping: Promise<void> | undefined;
      let bootstrapAgain = false;
      const retry = (): Promise<void> => {
        if (bootstrapping) {
          bootstrapAgain = true;
          return bootstrapping;
        }
        bootstrapping = bootstrap()
          .catch((error: unknown) => {
            if (disposed) return;
            // The daemon is away; read the rows again once it may be back.
            if (isLinkError(error)) {
              setTimeout(() => void (disposed || ready || retry()), BOOTSTRAP_RETRY_MS);
              return;
            }
            fail(error);
            setInitialized(true);
          })
          .finally(() => {
            bootstrapping = undefined;
            if (!bootstrapAgain || disposed) return;
            bootstrapAgain = false;
            void retry();
          });
        return bootstrapping;
      };
      // One snapshot read at a time; a request while one is in flight reads
      // again after it, so an older reply never lands over newer events.
      let refreshing: Promise<void> | undefined;
      let refreshAgain = false;
      const refreshEventState = (): Promise<void> => {
        if (refreshing) {
          refreshAgain = true;
          return refreshing;
        }
        refreshing = (async () => {
          do {
            refreshAgain = false;
            await readEventState();
          } while (refreshAgain && !disposed);
        })().finally(() => {
          refreshing = undefined;
        });
        return refreshing;
      };
      const readEventState = async () => {
        const replay: RuntimeEvent[] = [];
        reloading = replay;
        const start = ++epoch.current;
        peerReadStart = start;
        needsHeard = false;
        repoUrlsHeard = false;
        const configsBefore = configsHeard;
        const snapshot = await invoke<
          Omit<Snapshot, 'activity'> & {
            config: Config;
            welcome: WelcomeState;
            project: Project | null;
            launchThreads: string[] | null;
            notices?: NeedsYouNotice[];
            warps: Warp[];
            /** As at bootstrap: a daemon upgraded across a reconnect names them now. */
            closableTables?: string[];
            /** Deleted thread IDs stripped from `threads` so the window prunes local per-thread state. */
            deletedThreads?: string[];
          }
        >('snapshot').finally(() => {
          if (reloading === replay) reloading = undefined;
        });
        if (disposed || start !== peerReadStart) return;
        closableTables.current = snapshot.closableTables ?? [];
        for (const id of snapshot.deletedThreads ?? []) clearThreadPageData(id);
        for (const thread of snapshot.threads ?? [])
          if (thread.deleted) clearThreadPageData(thread.id);
        const snapshotPeers = peersOf(snapshot, selfHostId(), peers);
        peers = replay.reduce(applyMetadataEvent, snapshotPeers);
        for (const event of replay) {
          if (event.kind === 'threadDeleted' || event.thread?.deleted) {
            forgetCreated(event.threadId);
            clearThreadPageData(event.threadId);
          }
        }
        peerThreadsStore.set(peers.threads);
        transcripts.reconcileControls(
          peers.threads.map((thread) => thread.id),
          peers.items,
        );
        releaseAbsent(start, true, (id) => peers.threads.some((thread) => thread.id === id));
        for (const thread of peers.threads) confirm(thread);
        // Every queue listing in order, the snapshot's then those heard while
        // it was read: the outbox keeps the last form each lists, so a row
        // that went meanwhile does not take the snapshot's form with it.
        rowsStore.peersLoaded(
          peers.threads.map((thread) => thread.id),
          [...snapshotPeers.queued, ...replay.flatMap((event) => event.queued ?? [])],
        );
        showRows(rowsStore.get());
        if (configsHeard === configsBefore) setConfig(mergeConfig(snapshot.config));
        setNotices(snapshot.notices ?? []);
        if (snapshot.project) setLaunched(snapshot.project);
        if (snapshot.launchThreads) focusProject(snapshot.launchThreads);
        setWelcome(snapshot.welcome);
        if (!needsHeard) needsHuman = snapshot.needsHuman ?? needsHuman;
        if (!repoUrlsHeard) repoUrls = snapshot.repoUrls ?? repoUrls;
        setState((current) => ({
          ...current,
          needsHuman: needsHuman ?? current.needsHuman,
          repoUrls: repoUrls ?? current.repoUrls,
        }));
      };
      // Events missed while the link was down or the tail lagged are not
      // replayed: the snapshot has config, needs and repo URLs, its call sends
      // the edit totals again, every derived view reads again, and so does
      // every loaded transcript, whose running items change outside the log.
      const recoverMissed = () => {
        void refreshEventState().catch(fail);
        rowsStore.invalidate();
        transcripts.reread();
      };
      const bootstrap = async () => {
        ready = false;
        const start = ++epoch.current;
        peerReadStart = start;
        buffered.length = 0;
        const configsBefore = configsHeard;
        const [rows, snapshot] = await Promise.all([
          invoke<Batch>('rows'),
          invoke<
            Omit<Snapshot, 'activity'> & {
              warps: Warp[];
              welcome: WelcomeState;
              config: Config;
              configPath: string;
              project: Project | null;
              launchThreads: string[] | null;
              error: string | null;
              /** Absent from a daemon that predates Needs-you notices. */
              notices?: NeedsYouNotice[];
              home: string;
              /** The tables whose rows make an unused thread used; absent from a
               * daemon from before them, whose window then follows none. */
              closableTables?: string[];
              /** Deleted thread IDs stripped from `threads` so the window prunes local per-thread state. */
              deletedThreads?: string[];
            }
          >('snapshot'),
        ]);
        if (disposed) return;
        closableTables.current = snapshot.closableTables ?? [];
        const changes = rowsStore.reset(rows);
        for (const id of changes.deletedThreads) clearThreadPageData(id);
        for (const id of snapshot.deletedThreads ?? []) clearThreadPageData(id);
        for (const thread of snapshot.threads ?? [])
          if (thread.deleted) clearThreadPageData(thread.id);
        transcripts.applyRows(changes);
        transcripts.reconcileControls(rowsStore.get().threads.keys(), [
          ...rowsStore.get().items.values(),
        ]);
        const replay = peerBuffer.splice(0);
        const fresh = start === peerReadStart;
        const snapshotPeers = fresh ? peersOf(snapshot, selfHostId(), peers) : peers;
        peers = replay.reduce(applyMetadataEvent, snapshotPeers);
        peerThreadsStore.set(peers.threads);
        transcripts.reconcileControls(
          peers.threads.map((thread) => thread.id),
          peers.items,
        );
        // The snapshot replaced peer threads' queues: the outbox relists the
        // messages they hold, then hears the events that arrived since.
        if (fresh) rowsStore.peerQueues(snapshotPeers.queued);
        for (const event of replay) {
          rowsStore.peer({ threadId: event.threadId, event });
          if (event.kind === 'threadDeleted' || event.thread?.deleted) {
            forgetCreated(event.threadId);
            clearThreadPageData(event.threadId);
          }
        }
        for (const batch of buffered)
          if (batch.through <= rows.through)
            for (const entry of batch.entries)
              if (entry.tbl === 'threads' && (!entry.row || (entry.row.body as Thread).deleted)) {
                forgetCreated(entry.key);
                clearThreadPageData(entry.key);
              }
        releaseAbsent(start, false, (id) => rowsStore.get().threads.has(id));
        if (fresh) releaseAbsent(start, true, (id) => peers.threads.some((t) => t.id === id));
        const derived = shownOf(rowsStore.get(), peers, localActivity);
        if (clearLeakedGlobalViews(selfHostId(), derived.threads)) {
          const current = navigation.getState().current.location;
          const view = current.document;
          const saved = current.thread ? savedThreadLocation(current.thread).document : undefined;
          if (
            !current.statusEvent &&
            (view?.kind === 'needs' || view?.kind === 'daily') &&
            saved?.id !== view.id
          )
            navigate({ ...current, document: saved }, { replace: true });
        }
        setInitialized(true);
        setLoaded(true);
        hostThreads.current = new Map();
        for (const thread of derived.threads) confirm(thread);
        reading.current.clear();
        pruneDismissedAlerts(dismissedAlerts.current, derived.items, [], true);
        const hiddenAlerts = new Set(dismissedAlerts.current.keys());
        setState((current) => {
          const next = hideDismissedAlerts(
            {
              ...current,
              ...derived,
              threads: keepCreated(
                derived.threads,
                current.threads,
                awaitingRow.current,
                uncertainCreates.current,
              ),
              needsHuman: needsHuman ?? snapshot.needsHuman ?? [],
              repoUrls: repoUrls ?? snapshot.repoUrls ?? {},
            },
            hiddenAlerts,
          );
          const pending = [...pendingIntents.current.values()].sort((a, b) => a.at - b.at);
          return hideClosing(
            pending.length ? reapplyPending(next, pending) : next,
            closing.current,
          );
        });
        setWarps(warpsOf(rowsStore.get()));
        setWelcome(snapshot.welcome);
        if (configsHeard === configsBefore) setConfig(mergeConfig(snapshot.config));
        setConfigPath(snapshot.configPath);
        setHome(snapshot.home);
        if (snapshot.project) setLaunched(snapshot.project);
        if (snapshot.launchThreads) focusProject(snapshot.launchThreads);
        if (snapshot.error) reportUnscoped(snapshot.error);
        setNotices(snapshot.notices ?? []);
        setResolvedControls((current) =>
          pruneResolvedControls(current, needsHuman ?? snapshot.needsHuman ?? []),
        );
        ready = true;
        for (const batch of buffered.splice(0)) if (batch.through > rows.through) applyRows(batch);
        await invoke('tail_from', { after: rowsStore.get().through, generation: rows.generation });
        transcripts.reread();
        if (!loaded) {
          loaded = true;
          void invoke('frontend_loaded').catch(fail);
          const selected = selectedRef.current;
          const open = selected ? transcripts.ensure(selected) : Promise.resolve();
          const localHost = selfHostId();
          const warm = derived.threads
            .filter(
              (thread) =>
                thread.placement === 'active' &&
                thread.id !== selected &&
                (!thread.host || thread.host === localHost) &&
                !provisionalIds.current.has(thread.id),
            )
            .sort((a, b) => (b.lastUsedAt ?? '').localeCompare(a.lastUsedAt ?? ''))
            .slice(0, STARTUP_PREFETCH_LIMIT)
            .map((thread) => thread.id);
          if (warm.length)
            void open.then(() => {
              if (shouldStartupPrefetch(attachRef.current)) return transcripts.prefetch(warm);
            });
        }
      };
      // A peer finished syncing: its threads load again from the snapshot.
      stops.push(
        await listen('river-pilot-peer-synced', () => {
          if (ready) void refreshEventState().catch(fail);
        }),
      );
      // The data connection reopened: the tail resumes from its cursor; the
      // selection and every open document register with the new session.
      stops.push(
        await listen('river-pilot-resync', () => {
          void loadHosts().catch(() => {});
          setSession((generation) => generation + 1);
          // A bootstrap the link interrupted has no cursor to resume; read the rows again.
          if (!ready) void retry();
          else recoverMissed();
        }),
      );
      reloadRef.current = retry;
      peerReadRef.current = refreshEventState;
      stops.push(
        await listen<string>('river-pilot-refresh', ({ payload }) => {
          const all = payload === 'refresh-all';
          if (all) refreshAll();
          else refreshThread();
        }),
      );
      stops.push(
        await listen<string>('river-pilot-stop-all', ({ payload }) => {
          if (payload === 'resume-all') {
            void resumeAll().catch(fail);
          } else openPlace('menu', confirmingStopAll.current, () => void stopAll().catch(fail));
        }),
      );
      await retry();
      if (disposed) stops.forEach((stop) => stop());
    })().catch((error: unknown) => {
      if (disposed) return;
      fail(error);
      if (!isLinkError(error)) setInitialized(true);
    });
    return () => {
      disposed = true;
      showPeers.cancel();
      stops.forEach((stop) => stop());
    };
  }, [
    fail,
    quit,
    focusProject,
    transcripts,
    navigate,
    navigation,
    select,
    showDestination,
    refreshAll,
    refreshThread,
    stopAll,
    resumeAll,
    forgetCreated,
    selectCreated,
  ]);
  const move = useCallback(
    (id: string, position: number, warp: string | null) => {
      const family = roots.find((branch) => branch.thread.id === id);
      if (!family || family.thread.parent) return Promise.resolve();
      const siblings = roots.filter(
        (branch) => branch.thread.placement === family.thread.placement,
      );
      const physical = familyDropPosition(state.threads, family, siblings, position);
      commit({ action: 'move_thread', id, position: physical, warp });
      return Promise.resolve();
    },
    [roots, state.threads, commit],
  );
  const rootsRef = useRef(roots);
  useLayoutEffect(() => {
    rootsRef.current = roots;
  }, [roots]);
  /** Moves root thread `id` just before root `before` (or last) in the order as it is now. */
  const moveBefore = useCallback(
    (id: string, before: string | null, warp: string | null) => {
      const family = rootsRef.current.find((branch) => branch.thread.id === id);
      if (!family) return;
      const siblings = rootsRef.current.filter(
        (branch) => branch.thread.placement === family.thread.placement,
      );
      const others = siblings.filter((branch) => branch.thread.id !== id);
      const at = before ? others.findIndex((branch) => branch.thread.id === before) : -1;
      const position = at < 0 ? others.length : at;
      commit({
        action: 'move_thread',
        id,
        position: familyDropPosition(stateRef.current.threads, family, siblings, position),
        warp,
      });
    },
    [commit],
  );
  /** Moves root thread `id` to where it was dropped: after `after`, else before `ahead`. */
  const moveNear = useCallback(
    (id: string, after: string | null, ahead: string | null, warp: string | null) => {
      const family = rootsRef.current.find((branch) => branch.thread.id === id);
      if (!family || family.thread.parent) return Promise.resolve();
      const siblings = rootsRef.current.filter(
        (branch) => branch.thread.placement === family.thread.placement,
      );
      const others = siblings.map((branch) => branch.thread.id).filter((other) => other !== id);
      commit({
        action: 'move_thread',
        id,
        position: familyDropPosition(
          stateRef.current.threads,
          family,
          siblings,
          dropPosition(others, after, ahead),
        ),
        warp,
      });
      return Promise.resolve();
    },
    [commit],
  );
  const titles = useMemo(
    () =>
      Object.fromEntries(
        state.threads.map((t) => [t.id, t.delegate ? `${t.title} (acts for you)` : t.title]),
      ),
    [state.threads],
  );
  const queuedByThread = useMemo(() => {
    const grouped = new Map<string, QueuedMessage[]>();
    for (const message of state.queued) {
      const list = grouped.get(message.threadId);
      if (list) list.push(message);
      else grouped.set(message.threadId, [message]);
    }
    return grouped;
  }, [state.queued]);
  const outstandingByCaller = useMemo(() => {
    const grouped = new Map<string, OutstandingRequest[]>();
    for (const request of state.outstandingRequests ?? EMPTY_REQUESTS) {
      const list = grouped.get(request.callerId);
      if (list) list.push(request);
      else grouped.set(request.callerId, [request]);
    }
    return grouped;
  }, [state.outstandingRequests]);
  const openHumanNeeds = useMemo(() => openNeeds(state.needsHuman ?? []), [state.needsHuman]);
  const blockedThreads = useMemo(
    () =>
      new Set([
        ...state.threads.filter((t) => t.status === 'waiting').map((t) => t.id),
        ...openHumanNeeds
          .filter(
            (need) =>
              need.kind === 'question' ||
              (need.question && need.question.request?.blocking !== false),
          )
          .map((need) => need.threadId),
      ]),
    [state.threads, openHumanNeeds],
  );
  const triggerRiverPilotLink = useCallback((raw: string) => {
    openedLink.current = raw;
    setOpenedLinks((count) => count + 1);
  }, []);
  // Where a clicked web link opens, as Settings says. A refusal goes back to the link's
  // surface (`openLink`), which reports it to the thread the link is in.
  const defaultBrowser = config.webLinks?.defaultBrowser === true;
  const openBrowserTab = useCallback(
    (url: string) => (defaultBrowser ? openInDefaultBrowser(url) : dispatchBrowserTab(url)),
    [defaultBrowser],
  );
  useEffect(() => {
    const onFindFile = (event: Event) => {
      const detail = (event as CustomEvent<{ query?: string; threadId?: string }>).detail;
      setPaletteSeed({
        query: detail?.query ?? '',
        scope: 'files',
        threadId: detail?.threadId,
      });
      setCommandPalette(true);
    };
    window.addEventListener(OPEN_FILE_FINDER, onFindFile);
    return () => window.removeEventListener(OPEN_FILE_FINDER, onFindFile);
  }, []);
  const directory = useMemo(
    () =>
      state.threads.map(
        ({ id, title, lastUsedAt, placement, host, cwd, remote, status, requestId, peerOnly }) => ({
          id,
          title,
          lastUsedAt,
          placement,
          host,
          cwd,
          remote,
          status,
          requestId,
          peerOnly,
        }),
      ),
    [state.threads],
  );
  const kill = useCallback(
    (id: string, { tools }: KillChoice) => {
      setKilling(undefined);
      setStopping((current) => new Set(current).add(id));
      const stopped = () =>
        setStopping((current) => {
          const next = new Set(current);
          next.delete(id);
          return next;
        });
      act({ action: tools ? 'kill_thread_and_tools' : 'kill_thread', id }).then(
        stopped,
        (error: unknown) => {
          stopped();
          fail(error);
        },
      );
    },
    [fail],
  );
  type CycleAction = 'cycle_favorite_model' | 'cycle_effort' | 'cycle_context';
  type PendingCycle = {
    threadId: string;
    host: string | undefined;
    model: string;
    effort: string;
    contextWindow: number | null;
    actions: CycleAction[];
  };
  const pendingCycle = useRef<PendingCycle | null>(null);
  const cycleMounted = useRef(true);
  useEffect(() => {
    cycleMounted.current = true;
    return () => {
      cycleMounted.current = false;
      pendingCycle.current = null;
    };
  }, []);
  const cycleBlocked = Boolean(
    settings ||
    palette ||
    sleeping ||
    killing ||
    confirmingMove ||
    history ||
    changingWorkspace ||
    warpDialog ||
    renameDialog,
  );
  const configRef = useRef(config);
  useLayoutEffect(() => {
    configRef.current = config;
  }, [config]);
  // Discard queued cold-catalog shortcut presses as soon as an overlay opens,
  // selection changes, or the target thread's state changes.
  useLayoutEffect(() => {
    const queued = pendingCycle.current;
    if (!queued) return;
    if (
      cycleBlocked ||
      !thread ||
      thread.id !== queued.threadId ||
      thread.deleted ||
      thread.status === 'running' ||
      thread.status === 'waiting' ||
      thread.model !== queued.model ||
      thread.effort !== queued.effort ||
      threadContextWindow(thread) !== queued.contextWindow ||
      fileHost(thread) !== queued.host
    )
      pendingCycle.current = null;
  }, [cycleBlocked, thread]);
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      // On Linux and Windows without a native OS menu bar, handle Ctrl+Q through the guarded quit flow.
      if (
        hasCustomHeader() &&
        !e.defaultPrevented &&
        !imeKey(e) &&
        e.ctrlKey &&
        !e.metaKey &&
        !e.altKey &&
        !e.shiftKey &&
        e.key.toLowerCase() === 'q'
      ) {
        e.preventDefault();
        void quit().catch(fail);
        return;
      }
      const hit = resolve(config, e);
      if (
        !hit ||
        sleeping ||
        killing ||
        confirmingMove ||
        history ||
        changingWorkspace ||
        warpDialog ||
        renameDialog
      )
        return;
      // The window takes the chord for the shortcut it runs, and reports it
      // where it runs it: past every check below that turns it down.
      const take = () => {
        e.preventDefault();
      };
      const local = thread;
      const active = roots
        .filter((branch) => branch.thread.placement === 'active')
        .map((branch) => branch.thread);
      switch (hit.action) {
        case 'import_sessions':
          // Its dialog showing already: nothing changes, and nothing counts.
          openPlace(e, importing, () => setImporting(true));
          break;
        // A command that takes the user to a place runs, and counts, only
        // where that place does not show already (`openPlace`).
        case 'open_prs':
          // Pull requests across threads: the sidebar's page, not a pane of the thread's own.
          openPlace(e, destinationShows('prs'), () => showDestination('prs'));
          break;
        case 'open_chief':
          openPlace(e, chiefShows(), openChief);
          break;
        case 'settings':
          // The menu bar's item, its key where the menu does not take it, or the palette.
          openPlace(e, settings !== false, () => setSettings('general'));
          break;
        case 'open_search':
          openPlace(e, searchShows(), () => {
            setLeftPane(true);
            requestAnimationFrame(() => {
              searchBox.current?.focus();
              searchBox.current?.select();
            });
          });
          break;
        case 'find_in_chat': {
          // An editor finds in its own text.
          if (activity || settings || palette || e.defaultPrevented) break;
          const workspaceFind = workspaceFindRef.current;
          const workspaceOnly = chatCovered || sheet === 'workspace';
          const activeEl = document.activeElement;
          const activeFrameInWorkspace =
            activeEl instanceof HTMLIFrameElement && !!activeEl.closest('.document-pane');
          const target: 'workspace' | 'chat' | null = workspaceOnly
            ? 'workspace'
            : !rightVisible
              ? local
                ? 'chat'
                : null
              : activeFrameInWorkspace || lastSurface.current === 'workspace'
                ? 'workspace'
                : local
                  ? 'chat'
                  : 'workspace';
          if (!target) break;
          if (target === 'workspace') {
            if (!workspaceFind?.canFind()) break;
            openPlace(e, workspaceFind.focused(), () => workspaceFind.open());
          } else if (local) {
            const focusedPane = document.querySelector('.conversation .thread-pane[data-focused]');
            const focused = focusedPane
              ? findFieldFocused() && focusedPane.contains(document.activeElement)
              : findFieldFocused('.conversation');
            // Shows where its own field has the keyboard: from the bar's other
            // controls, it takes the keyboard back to the field.
            openPlace(e, focused, () =>
              window.dispatchEvent(new CustomEvent(FIND_IN_CHAT, { detail: local.id })),
            );
          }
          break;
        }
        case 'new_thread':
          // Counted where it acts: it starts a thread, or opens the folder dialog.
          e.preventDefault();
          newThread(() => undefined);
          break;
        case 'new_thread_dialog':
          // Its dialog showing already: nothing changes, and nothing counts.
          openPlace(e, creating !== false, () => setCreating({}));
          break;
        case 'new_debug_thread':
          take();
          void createQuick(undefined, undefined, true, undefined, true).catch(fail);
          break;
        case 'select_thread': {
          const next = active[hit.n - 1];
          if (next)
            openPlace(e, local?.id === next.id && !activity, () => {
              if (next.warp) setWarpCollapsed(next.warp, false);
              select(next.id);
            });
          break;
        }
        case 'move_thread_up':
        case 'move_thread_down':
          if (local && local.placement !== 'retired') {
            const same = roots
              .filter((branch) => branch.thread.placement === local.placement)
              .map((branch) => branch.thread);
            const delta = hit.action === 'move_thread_up' ? -1 : 1;
            const at = same.findIndex((t) => t.id === local.id);
            let to = Math.max(0, at + delta);
            if (local.placement === 'active' && local.delegate && local.warp) {
              const warpMembers = same.filter((t) => t.warp === local.warp);
              const warpAt = warpMembers.findIndex((t) => t.id === local.id);
              const neighbor = warpMembers[warpAt + delta];
              to = neighbor ? same.findIndex((t) => t.id === neighbor.id) : at;
            }
            // Only a root thread moves here, and the first can go no
            // higher, the last no lower: otherwise the key is taken, but
            // nothing moves, so it does not count.
            if (at < 0 || to === at || to >= same.length) {
              e.preventDefault();
              break;
            }
            take();
            void move(local.id, to, local.warp).catch(fail);
          }
          break;
        case 'toggle_unread':
          if (!local || activity || settings || palette) break;
          e.preventDefault();
          if (e.repeat) break;
          toggleUnread(local);
          break;
        case 'cycle_favorite_model':
        case 'cycle_effort':
        case 'cycle_context': {
          if (!local || settings || palette) break;
          e.preventDefault();
          if (e.repeat || local.status === 'running' || local.status === 'waiting') break;
          const action = hit.action;
          const initialModel = local.model || config.defaultModel;
          const initialWindow = threadContextWindow(local);
          // The efforts a model takes on the host that runs the thread.
          const host = fileHost(local);
          // Accumulate successive cycle shortcuts while a catalog load for this
          // thread is already in flight so every press applies in order.
          const existing = pendingCycle.current;
          if (
            existing &&
            existing.threadId === local.id &&
            existing.model === local.model &&
            existing.effort === local.effort &&
            existing.contextWindow === initialWindow &&
            existing.host === host
          ) {
            existing.actions.push(action);
            break;
          }
          pendingCycle.current = null;
          // No favorites to cycle to: stop before fetching any model metadata.
          if (action === 'cycle_favorite_model') {
            const next = nextFavoriteModel(initialModel, favoriteModels());
            if (!next || next === initialModel) break;
          }
          const applyCycles = (
            target: Thread,
            currentConfig: Config,
            actions: readonly CycleAction[],
          ) => {
            let model = target.model || currentConfig.defaultModel;
            let effort = target.effort || currentConfig.defaultEffort;
            let contextWindow = threadContextWindow(target);
            // What the thread runs with now, as each choice takes effect.
            const effective = (model: string, effort: string, contextWindow: number | null) =>
              [
                model,
                modelEffort(model, effort, host),
                contextWindow ?? modelWindow(currentConfig, model),
              ].join('\u0000');
            const before = effective(model, effort, contextWindow);
            for (const step of actions) {
              if (step === 'cycle_favorite_model') {
                const next = nextFavoriteModel(model, favoriteModels());
                if (!next || next === model) continue;
                model = next;
                effort = modelEffort(model, effort, host);
                if (
                  contextWindow !== null &&
                  !windowChoices(currentConfig, model).includes(contextWindow)
                )
                  contextWindow = null;
              } else if (step === 'cycle_effort') {
                const efforts = modelEfforts(model, host);
                if (efforts.length === 0) continue;
                effort =
                  efforts[(efforts.indexOf(modelEffort(model, effort, host)) + 1) % efforts.length];
              } else {
                const windows = windowChoices(currentConfig, model);
                const defaultWindow = modelWindow(currentConfig, model);
                const next =
                  windows[(windows.indexOf(contextWindow ?? defaultWindow) + 1) % windows.length];
                contextWindow = next === defaultWindow ? null : next;
              }
            }
            // One choice only, or the net result matches what is in use already:
            // nothing changes, so nothing is asked of the host and nothing counts.
            if (effective(model, effort, contextWindow) === before) return;
            commit({ action: 'set_model', id: target.id, model, effort, contextWindow });
          };
          // Ensure listed effort metadata is loaded before cycling efforts or
          // switching to a favorite model on a cold launch without the picker.
          const canListHost = !host || daemonCapabilities.includes(HOST_MODELS);
          const loading =
            action !== 'cycle_context' && canListHost
              ? ensureModelCatalog(config, host)
              : undefined;
          if (!loading) {
            applyCycles(local, config, [action]);
            break;
          }
          const queued: PendingCycle = {
            threadId: local.id,
            host,
            model: local.model,
            effort: local.effort,
            contextWindow: initialWindow,
            actions: [action],
          };
          pendingCycle.current = queued;
          void loading.then(() => {
            if (!cycleMounted.current || pendingCycle.current !== queued) return;
            pendingCycle.current = null;
            const latest = stateRef.current;
            const current = latest.threads.find((candidate) => candidate.id === queued.threadId);
            if (
              !current ||
              current.deleted ||
              current.status === 'running' ||
              current.status === 'waiting' ||
              current.model !== queued.model ||
              current.effort !== queued.effort ||
              threadContextWindow(current) !== queued.contextWindow ||
              fileHost(current) !== queued.host
            )
              return;
            applyCycles(current, configRef.current, queued.actions);
          });
          break;
        }
        case 'cycle_host': {
          if (!local || settings || palette) break;
          e.preventDefault();
          if (e.repeat) break;
          // Its host menu, open at the thread's host with the keyboard on it,
          // shows already: nothing changes. Otherwise counted only where a
          // host menu took it, which needs two hosts or more.
          openPlace(
            e,
            !window.dispatchEvent(
              new CustomEvent(HOST_MENU_SHOWS, { detail: local.id, cancelable: true }),
            ),
            () =>
              !window.dispatchEvent(
                new CustomEvent(CYCLE_HOST, { detail: local.id, cancelable: true }),
              ),
          );
          break;
        }
        case 'command_palette':
          take();
          setCommandPalette((open) => !open);
          break;
        case 'model_palette':
          if (local) {
            take();
            setPaletteSelect(undefined);
            setPalette((open) => !open);
          }
          break;
        case 'stop':
          // Its confirmation showing already: nothing changes, and nothing counts.
          if (local) openPlace(e, killing === local.id, () => setKilling(local.id));
          break;
        case 'stop_all':
          // The menu bar's item, or the palette, as its key.
          openPlace(e, confirmingStopAll.current, () => void stopAll().catch(fail));
          break;
        case 'refresh_thread':
          take();
          refreshThread();
          break;
        case 'refresh_all':
          take();
          refreshAll();
          break;
        case 'focus_composer': {
          const composer = focusedComposer();
          if (!composer) {
            e.preventDefault();
            break;
          }
          openPlace(e, document.activeElement === composer, () => {
            setSurface('chat');
            composer.focus();
          });
          break;
        }
        case 'toggle_split': {
          // A retired thread opens only on its own.
          if (!local || activity || local.placement === 'retired') break;
          e.preventDefault();
          if (split) {
            splitStore.set(undefined);
            break;
          }
          const companion = companionThread(
            local.id,
            navigation.getState().back,
            roots.map((branch) => branch.thread),
          );
          // The thread on screen keeps the focus; the companion opens to its left.
          if (!companion) break;
          splitStore.set({ left: companion, right: local.id, ratio: 0.5, focus: 'right' });
          break;
        }
        case 'focus_left_pane':
        case 'focus_right_pane':
          if (split && !activity) {
            const side = hit.action === 'focus_left_pane' ? 'left' : 'right';
            const composer = focusedComposer();
            openPlace(
              e,
              split.focus === side && !!composer && document.activeElement === composer,
              () => {
                focusPane(split[side]);
                requestAnimationFrame(() => focusedComposer()?.focus());
              },
            );
          }
          break;
        case 'close_pane':
          if (split && !activity) {
            take();
            closeSplitPane(split.focus);
          }
          break;
        case 'swap_panes':
          if (split && !activity) {
            take();
            swapPanes();
          }
          break;
        case 'toggle_mirror':
          take();
          void act({
            action: 'set_config',
            patch: { layout: { mirror: !config.layout.mirror } },
          }).catch(fail);
          break;
        case 'toggle_sidebar':
          take();
          moving(() => togglePane('left', true));
          break;
        case 'toggle_record':
          take();
          moving(() => togglePane('right', true));
          break;
      }
    };
    window.addEventListener('keydown', key);
    return () => window.removeEventListener('keydown', key);
  }, [
    config,
    roots,
    select,
    destinationShows,
    creating,
    importing,
    stopAll,
    refreshThread,
    refreshAll,
    quit,
    thread,
    move,
    fail,
    togglePane,
    chatCovered,
    rightVisible,
    sheet,
    setSurface,
    showChat,
    createQuick,
    newThread,
    sleeping,
    killing,
    confirmingMove,
    history,
    changingWorkspace,
    warpDialog,
    renameDialog,
    settings,
    palette,
    setWarpCollapsed,
    commit,
    toggleUnread,
    activity,
    split,
    splitStore,
    navigation,
    focusPane,
    closeSplitPane,
    swapPanes,
    openChief,
    showDestination,
    daemonCapabilities,
  ]);
  useEffect(() => {
    if (!menu) return;
    const close = () => setMenu(undefined);
    window.addEventListener('click', close);
    window.addEventListener('keydown', close);
    return () => {
      window.removeEventListener('click', close);
      window.removeEventListener('keydown', close);
    };
  }, [menu]);
  const endResize = useRef<(() => void) | undefined>(undefined);
  useEffect(() => () => endResize.current?.(), []);
  // Two chats side by side need room for both: the side panes give way
  // first, down to their minimum, and then the chats share what is left.
  const splitMin = SPLIT_PANE_MIN * 2 + 1;
  const sideMinimum = (leftColumn ? 65 : 0) + (rightColumn ? 65 : 0);
  // The one column of a narrow window is the window. With the workspace pane
  // a sheet, the thread list gives way so the conversation stays readable.
  const loneMin = layout === 'medium' ? CONVERSATION_MIN : 280;
  const mainMin =
    layout === 'narrow'
      ? '0px'
      : split && !activity
        ? `clamp(280px, calc(100% - ${sideMinimum}px), ${splitMin}px)`
        : `${loneMin}px`;
  function columns(size: typeof widths) {
    const left = leftColumn ? `minmax(64px,${size.left}px) 1px` : '0 0';
    // A destination has no workspace pane beside it, and a sheet is not a
    // column, so the pane's column closes with either.
    const right = rightColumn ? `1px minmax(64px,${size.right}px)` : '0 0';
    return config.layout.mirror
      ? `${rightColumn ? `minmax(64px,${size.right}px) 1px` : '0 0'} minmax(${mainMin},1fr) ${leftColumn ? `1px minmax(64px,${size.left}px)` : '0 0'}`
      : `${left} minmax(${mainMin},1fr) ${right}`;
  }
  function resize(side: 'left' | 'right', event: React.PointerEvent<HTMLDivElement>) {
    if (event.button !== 0 || !event.isPrimary) return;
    event.preventDefault();
    endResize.current?.();
    const handle = event.currentTarget;
    const pointer = event.pointerId;
    const start = event.clientX;
    handle.setPointerCapture(pointer);
    const app = handle.parentElement!;
    const own = app.querySelector(side === 'left' ? '.sidebar' : '.document-pane')!;
    const other = app.querySelector(side === 'left' ? '.document-pane' : '.sidebar')!;
    const width = own.getBoundingClientRect().width;
    const otherSide = side === 'left' ? 'right' : 'left';
    // A sheet takes no room beside this column, and its width is not a column's to store.
    const otherColumn = otherSide === 'left' ? leftColumn : rightColumn;
    const otherWidth = otherColumn ? other.getBoundingClientRect().width : 0;
    const chats =
      split && !activity
        ? Math.min(splitMin, Math.max(280, app.clientWidth - otherWidth - 64 - 2))
        : loneMin;
    const maximum = Math.max(64, app.clientWidth - otherWidth - chats - 2);
    const direction = (side === 'left' ? 1 : -1) * (config.layout.mirror ? -1 : 1);
    let next = { ...widths, [side]: width, [otherSide]: otherWidth || widths[otherSide] };
    const shield = document.createElement('div');
    shield.className = 'resize-shield';
    document.body.append(shield);
    document.body.classList.add('resizing');
    handle.dataset.dragging = '';
    const drag = (e: PointerEvent) => {
      if (e.pointerId !== pointer) return;
      const value = Math.max(64, Math.min(maximum, width + (e.clientX - start) * direction));
      if (value === next[side]) return;
      next = { ...next, [side]: value };
      app.style.gridTemplateColumns = columns(next);
    };
    const stop = () => {
      window.removeEventListener('pointermove', drag);
      window.removeEventListener('pointerup', endPointer);
      window.removeEventListener('pointercancel', endPointer);
      window.removeEventListener('blur', stop);
      handle.removeEventListener('lostpointercapture', endPointer);
      document.body.classList.remove('resizing');
      delete handle.dataset.dragging;
      shield.remove();
      endResize.current = undefined;
      if (handle.hasPointerCapture(pointer)) handle.releasePointerCapture(pointer);
      setWidths(next);
      localStorage.setItem(`river-pilot-${side}`, String(next[side]));
      if (otherWidth) localStorage.setItem(`river-pilot-${otherSide}`, String(next[otherSide]));
    };
    const endPointer = (e: PointerEvent) => {
      if (e.pointerId === pointer) stop();
    };
    endResize.current = stop;
    window.addEventListener('pointermove', drag);
    window.addEventListener('pointerup', endPointer);
    window.addEventListener('pointercancel', endPointer);
    window.addEventListener('blur', stop);
    handle.addEventListener('lostpointercapture', endPointer);
  }
  const endSidebarDrag = useRef<ReturnType<typeof dragSidebar>>(undefined);
  const dragStructureRef = useRef('');
  const dragCollapsedRef = useRef(collapsedWarps);
  useEffect(() => () => endSidebarDrag.current?.dispose(), []);
  useLayoutEffect(() => {
    const drag = endSidebarDrag.current;
    if (!drag) return;
    if (!drag.active()) {
      endSidebarDrag.current = undefined;
      return;
    }
    const next = threadDragStructure(state.threads);
    if (next !== dragStructureRef.current || collapsedWarps !== dragCollapsedRef.current)
      drag.cancel();
  }, [state.threads, collapsedWarps]);
  const beginWarpSort = useCallback(
    (event: React.PointerEvent<HTMLDivElement>, warp: Warp, placement: Thread['placement']) => {
      if (
        event.button !== 0 ||
        placement === 'retired' ||
        renamingWarp ||
        (event.target as HTMLElement).closest('button, input')
      )
        return;
      endSidebarDrag.current?.dispose();
      dragStructureRef.current = threadDragStructure(stateRef.current.threads);
      dragCollapsedRef.current = collapsedWarps;
      endSidebarDrag.current = dragSidebar({
        event: event.nativeEvent,
        source: event.currentTarget.closest<HTMLElement>('.warp')!,
        kind: 'warp',
        lifted: (active) => {
          suppressClick.current = active;
        },
        // Beside a thread still being created, the warp moves once its host
        // has it, unless the drag ended first: timed out, or replaced by another.
        drop: ({ before }, ended) => {
          const move: Action = { action: 'move_warp', warp: warp.id, placement, before };
          // The drag owns the wait: it ends with the drag.
          return confirmedAction(move, ended).then(
            () => (ended.aborted ? undefined : act(move)),
            (error: unknown) => {
              if (!notCreated(error)) throw error;
              throw new Error(
                'The warp stays where it was: the thread it was dropped by was never created.',
              );
            },
          );
        },
        fail,
      });
    },
    [renamingWarp, fail, collapsedWarps],
  );
  const beginSort = useCallback(
    (event: React.PointerEvent<HTMLDivElement>, thread: Thread) => {
      if (
        event.button !== 0 ||
        renaming ||
        thread.placement === 'retired' ||
        thread.parent ||
        (event.target as HTMLElement).closest(
          '.thread-actions, .thread-prs, .thread-sims, .thread-needs-human, input',
        )
      )
        return;
      const pinnedWarp =
        thread.placement !== 'backlog' && thread.delegate && thread.warp ? thread.warp : undefined;
      endSidebarDrag.current?.dispose();
      dragStructureRef.current = threadDragStructure(stateRef.current.threads);
      dragCollapsedRef.current = collapsedWarps;
      endSidebarDrag.current = dragSidebar({
        event: event.nativeEvent,
        source: event.currentTarget.closest<HTMLElement>('.thread-family')!,
        kind: 'thread',
        pinnedWarp,
        lifted: (active) => {
          suppressClick.current = active;
        },
        drop: ({ after, ahead, warp }) =>
          moveNear(
            thread.id,
            after,
            ahead,
            thread.placement === 'backlog' ? thread.warp : (pinnedWarp ?? warp),
          ),
        split: (target) => openSideBySide(target, thread.id),
        fail,
      });
    },
    [renaming, moveNear, fail, openSideBySide, collapsedWarps],
  );
  // Dragging a pill out of a split's row ends the split as the drag starts;
  // the thread's own row then moves by the usual rules, so a drop on another
  // row's middle opens it beside that thread.
  const beginPillDrag = useCallback(
    (event: React.PointerEvent<HTMLDivElement>, thread: Thread) => {
      if (
        event.button !== 0 ||
        thread.parent ||
        thread.placement === 'retired' ||
        (event.target as HTMLElement).closest('.split-pill-close') ||
        // A warp filter that hides the thread's own row leaves nothing to
        // drag once the split ends; its pill still focuses on a click.
        !roots.some((branch) => branch.thread.id === thread.id)
      )
        return;
      const pinnedWarp =
        thread.placement !== 'backlog' && thread.delegate && thread.warp ? thread.warp : undefined;
      // Dragging out the pill whose row holds the pair leaves the other
      // thread in the pair's place: just before the row that followed it.
      const host = event.currentTarget.closest<HTMLElement>('.thread-row')?.dataset.thread;
      const pair = splitStore.get();
      const partner = pair && (pair.left === thread.id ? pair.right : pair.left);
      const partnerThread = partner
        ? stateRef.current.threads.find((t) => t.id === partner)
        : undefined;
      const followWarp = thread.warp ?? null;
      const partnerPinned =
        Boolean(partnerThread?.delegate) &&
        Boolean(partnerThread?.warp) &&
        partnerThread!.warp !== followWarp;
      const before =
        host === thread.id && partner && !partnerPinned
          ? pairPlace(
              roots
                .filter((branch) => branch.thread.placement === thread.placement)
                .map((branch) => branch.thread.id),
              thread.id,
              partner,
            )
          : undefined;
      const follow =
        partner && before !== undefined ? { id: partner, before, warp: followWarp } : undefined;
      endSidebarDrag.current?.dispose();
      dragStructureRef.current = threadDragStructure(stateRef.current.threads);
      dragCollapsedRef.current = collapsedWarps;
      endSidebarDrag.current = dragSidebar({
        event: event.nativeEvent,
        source: event.currentTarget.closest<HTMLElement>('.thread-family')!,
        kind: 'thread',
        pinnedWarp,
        thread: thread.id,
        // The dragged thread stays held as shown until the drag ends.
        prepare: () =>
          flushSync(() => {
            setDraggedOut(thread.id);
            splitStore.set(undefined);
          }),
        lifted: (active) => {
          suppressClick.current = active;
          if (!active) setDraggedOut(undefined);
        },
        drop: async ({ after, ahead, warp }) => {
          await moveNear(
            thread.id,
            after,
            ahead,
            thread.placement === 'backlog' ? thread.warp : (pinnedWarp ?? warp),
          );
          // The other thread follows once the move shows, against the new order.
          if (follow)
            setTimeout(() => moveBefore(follow.id, follow.before, follow.warp), FOLLOW_MS);
        },
        split: (target) => {
          openSideBySide(target, thread.id);
          if (follow)
            setTimeout(() => moveBefore(follow.id, follow.before, follow.warp), FOLLOW_MS);
        },
        fail,
      });
    },
    [moveNear, moveBefore, fail, openSideBySide, splitStore, roots, collapsedWarps],
  );
  const swallowSortedClick = useCallback((e: React.MouseEvent) => {
    if (suppressClick.current) {
      e.preventDefault();
      e.stopPropagation();
    }
  }, []);
  // The split's sidebar row sits where its left thread's row is, in that
  // thread's warp and placement; when the list draws no row for the left
  // thread (a warp filter hides it), where the right one is.
  const pairShown = split && !activity && sideThread ? split : undefined;
  const listsRow = (id: string) => roots.some((branch) => branchContains(branch, id));
  const pairHost = pairShown
    ? listsRow(pairShown.left)
      ? pairShown.left
      : pairShown.right
    : undefined;
  function pairRow(pair: SplitView, compact: boolean) {
    const sides = [
      ['left', state.threads.find((t) => t.id === pair.left)],
      ['right', state.threads.find((t) => t.id === pair.right)],
    ] as const;
    return (
      <div
        key={pairHost}
        data-thread={pairHost}
        data-split-pair=""
        className={`thread-row split-pair ${compact ? 'compact' : ''}`}
        onContextMenu={(e) => {
          e.preventDefault();
          setMenu({ id: pairHost!, x: e.clientX, y: e.clientY, pair: true });
        }}
      >
        <div className="split-pills" role="group" aria-label="Side by side">
          {sides.map(([side, t]) =>
            t ? (
              <div
                key={t.id}
                className="split-pill"
                data-pill-thread={t.id}
                data-side={side}
                data-focused={t.id === selected || undefined}
                data-unread={shownUnread(t, viewedId, markedUnread) || undefined}
                style={threadStyleProperties(t, undefined)}
                onPointerDown={(e) => beginPillDrag(e, t)}
                onClickCapture={swallowSortedClick}
              >
                <button
                  className="thread-select"
                  aria-current={t.id === selected ? 'page' : undefined}
                  onClick={() => {
                    focusPane(t.id);
                  }}
                >
                  <ThreadLabel thread={t} />
                </button>
                <button
                  className="split-pill-close"
                  aria-label={`Close ${t.title} in split view`}
                  title="Close this side; the other thread stays open"
                  onClick={() => closeSideClicked(side)}
                >
                  <svg viewBox="0 0 16 16" width="10" height="10" aria-hidden="true">
                    <path d="m4 4 8 8M12 4l-8 8" stroke="currentColor" strokeWidth="1.4" />
                  </svg>
                </button>
              </div>
            ) : null,
          )}
        </div>
        <button
          className="split-unsplit"
          aria-label="Unsplit"
          title="Unsplit: keep both threads, show the focused one"
          onClick={unsplitClicked}
        >
          <svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true">
            <path
              d="M2.5 3.5h4v9h-4zM9.5 3.5h4v9h-4z"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.2"
            />
            <path d="m3 13 10-10" stroke="currentColor" strokeWidth="1.2" />
          </svg>
        </button>
      </div>
    );
  }
  /**
   * Opens `id` for a click on its sidebar row: its title, meta line or host
   * glyph, one action. The handler reports it, so the click that ends a drag,
   * which the row swallows, does not count.
   */
  function openFromSidebar(id: string) {
    select(id);
  }
  // A thread's context menu, hover actions, and rename field, shared by its
  // sidebar row and its rows in search results.
  function openThreadMenu(id: string, x: number, y: number, row?: Element) {
    menuRow.current = row;
    setMenu({ id, x, y });
    void loadViews();
  }
  /**
   * Moves `t` to `placement`; a subthread becomes independent first, as the
   * host requires, and only once the move is confirmed when it asks. `from`
   * is the control that asked.
   */
  function place(t: Thread, placement: Thread['placement'], from?: Element) {
    return moveOrAsk(
      t,
      placement,
      () => {
        if (t.parent) commit({ action: 'make_independent', id: t.id });
        return apply({ id: t.id, placement });
      },
      from,
    );
  }
  function threadActions(t: Thread) {
    return (
      <div className="thread-actions">
        {movable(t) &&
          PLACEMENTS.filter((entry) => entry.placement !== t.placement).map((entry) => (
            <button
              key={entry.placement}
              aria-label={`${entry.placement === 'retired' && closable.has(t.id) ? 'Close' : entry.verb} ${t.title}`}
              title={
                entry.placement === 'retired' && closable.has(t.id)
                  ? 'Close unused thread without saving it'
                  : t.parent
                    ? `${entry.verb}, as a thread independent of its parent`
                    : entry.verb
              }
              onClick={(event) => {
                if (entry.placement === 'retired' && closable.has(t.id)) closeThread(t.id);
                else void place(t, entry.placement, event.currentTarget).catch(fail);
              }}
            >
              <svg viewBox="0 0 14 14" width="12" height="12" aria-hidden="true">
                {entry.placement === 'retired' && closable.has(t.id) ? (
                  <path d="m3 3 8 8M11 3l-8 8" stroke="currentColor" />
                ) : (
                  entry.icon
                )}
              </svg>
            </button>
          ))}
      </div>
    );
  }
  function renameField(t: Thread) {
    if (renaming?.id !== t.id) return undefined;
    return (
      <input
        className="rename"
        aria-label="Thread name"
        autoFocus
        onFocus={(e) => e.currentTarget.select()}
        value={renaming.value}
        onChange={(e) => setRenaming({ ...renaming, value: e.target.value })}
        onClick={(e) => e.stopPropagation()}
        onBlur={() => setRenaming(undefined)}
        onKeyDown={(e) => {
          e.stopPropagation();
          if (imeKey(e.nativeEvent)) return;
          if (e.key === 'Enter') {
            e.preventDefault();
            const title = renaming.value.trim();
            setRenaming(undefined);
            if (title && title !== t.title) commit({ action: 'set_title', id: t.id, title });
          } else if (e.key === 'Escape') {
            e.preventDefault();
            setRenaming(undefined);
          }
        }}
      />
    );
  }
  function list(
    placement: Thread['placement'],
    segments = threadSegments(roots, warps, placement),
  ) {
    const compact = placement !== 'active';
    const empty =
      placement === 'active'
        ? warps.filter(
            (w) =>
              (!warpFilter || w.id === warpFilter) && !state.threads.some((t) => t.warp === w.id),
          )
        : [];
    const sorting = placement === 'active';
    const context = {
      alerts: state.alerts,
      needs: threadBadgeNeeds,
      unread: (t: Thread) => shownUnread(t, viewedId, markedUnread),
      settledBefore: foldClock - FOLD_IDLE_MS,
    };
    return (
      <div
        className="thread-list"
        data-placement={placement}
        data-focus={sorting ? focus : undefined}
      >
        {[
          ...(focus === 'needs' ? [] : empty).map((warp) => ({ warp, branches: [] })),
          ...(sorting ? joinLoose(segments) : segments),
        ].map((segment) => {
          const group = segment.warp?.id ?? '';
          const arranged = sorting
            ? arrange(segment.branches, context, focus, unfolded.has(group), selected)
            : undefined;
          if (arranged && focus === 'needs' && !arranged.shown.length) return null;
          const fold = arranged &&
            focus !== 'needs' &&
            (arranged.folded || (unfolded.has(group) && arranged.quiet > 0)) && (
              <button
                key="fold"
                className="thread-fold"
                aria-expanded={!arranged.folded}
                onClick={() => {
                  setUnfolded((current) => {
                    const next = new Set(current);
                    if (!next.delete(group)) next.add(group);
                    return next;
                  });
                }}
              >
                {arranged.folded ? `${arranged.quiet} idle` : 'Hide idle'}
              </button>
            );
          const rows = (arranged?.shown ?? segment.branches).map((branch) => {
            return (
              <ThreadFamily
                key={branch.thread.id}
                branch={branch}
                selected={selected}
                renderRow={(node, depth, counts) => {
                  const t = node.thread;
                  if (pairShown && (t.id === pairShown.left || t.id === pairShown.right)) {
                    // A split shows as one row of two pills where its host
                    // thread's row is; the other thread's row stays in the
                    // list with no height, so drop positions still count it.
                    if (t.id !== pairHost)
                      return (
                        <div
                          key={t.id}
                          className="thread-row split-away"
                          data-thread={t.id}
                          aria-hidden="true"
                        />
                      );
                    return pairRow(pairShown, compact);
                  }
                  const rowWarp = compact ? warps.find((warp) => warp.id === t.warp) : undefined;
                  const summary = [
                    counts.working ? `${counts.working} working` : '',
                    counts.ready ? `${counts.ready} awaiting review` : '',
                    counts.blocked ? `${counts.blocked} needs attention` : '',
                  ]
                    .filter(Boolean)
                    .join(' · ');
                  const requests = outstandingByCaller.get(t.id) ?? EMPTY_REQUESTS;
                  const waitLabel = threadWaitLabel(requests, titles);
                  const inboxPending = state.inboxPending?.[t.id] ?? 0;
                  const status = t.sleep
                    ? sleepLabel(t.sleep)
                    : t.delegation === 'finished'
                      ? 'Finished'
                      : t.status === 'delegating' && requests.length
                        ? [waitLabel, summary].filter(Boolean).join(' · ')
                        : (t.status === 'idle' || t.status === 'delegating') && summary
                          ? summary
                          : t.delegation === 'result_ready' &&
                              !t.acknowledged &&
                              t.status === 'idle'
                            ? 'Awaiting parent review'
                            : t.status === 'running'
                              ? workingLabel(t)
                              : t.status === 'delegating'
                                ? waitLabel
                                : t.status === 'idle' && t.queuePaused && inboxPending
                                  ? `paused · ${inboxPending} waiting`
                                  : t.status;
                  const edits = state.activity[t.id];
                  const needs = threadBadgeNeeds.get(t.id) ?? 0;
                  const rowSelected = selected === t.id && !activity;
                  const needsLabel =
                    needs > 0
                      ? `${needs} ${needs === 1 ? 'needs' : 'need'} you · ${rowSelected ? 'Open Needs you' : 'Open thread'}`
                      : undefined;
                  const indicator = {
                    status: t.status,
                    working: workingLabel(t),
                    waitingOn: requests.length ? waitLabel : undefined,
                    alerts: state.alerts[t.id] ?? 0,
                    unread: shownUnread(t, viewedId, markedUnread),
                    draft: hasComposerDraft(t) ? 'draft' : '',
                    sleep: t.sleep,
                    persistent: t.persistent,
                    nudge: t.nudge,
                    queuePaused: t.queuePaused,
                    parent: t.parent
                      ? (titles[t.parent] ?? 'Unavailable thread')
                      : t.role?.kind === 'reviewer'
                        ? titles[t.role.author]
                        : undefined,
                    delegation: t.delegation,
                    acknowledged: t.acknowledged,
                    delegatedStatus: counts.blocked
                      ? 'blocked'
                      : counts.working
                        ? 'working'
                        : counts.ready
                          ? 'ready'
                          : undefined,
                  } satisfies Parameters<typeof threadIndicatorState>[0];
                  const RowControl = renaming?.id === t.id ? 'div' : 'button';
                  return (
                    <div
                      key={t.id}
                      data-thread={t.id}
                      data-status={t.status}
                      data-unread={shownUnread(t, viewedId, markedUnread) || undefined}
                      data-retired={t.placement === 'retired' || undefined}
                      data-confirming={confirmingMove?.thread.id === t.id || undefined}
                      data-unconfirmed={unconfirmed.has(t.id) || undefined}
                      data-quiet={
                        (sorting && attention(t, context) === Attention.Quiet) || undefined
                      }
                      className={`thread-row ${compact ? 'compact' : ''} ${selected === t.id && !activity ? 'selected' : ''} ${t.movedTo ? 'moved' : ''}`}
                      style={threadStyleProperties(t, rowWarp)}
                      onPointerDown={depth ? undefined : (e) => beginSort(e, t)}
                      onClickCapture={swallowSortedClick}
                      onContextMenu={(e) => {
                        e.preventDefault();
                        openThreadMenu(t.id, e.clientX, e.clientY, e.currentTarget);
                      }}
                      onDoubleClick={(e) => {
                        // On the title, not on the row's buttons, which have their own clicks.
                        if (!(e.target as Element).closest('.thread-select')) return;
                        setRenaming({ id: t.id, value: t.title });
                      }}
                    >
                      <RowControl
                        className="thread-select"
                        aria-describedby={`thread-tooltip-${t.id}`}
                        onClick={renaming?.id === t.id ? undefined : () => openFromSidebar(t.id)}
                        aria-current={selected === t.id ? 'page' : undefined}
                      >
                        {!compact && (
                          <ThreadIndicator {...indicator} host={t.host} nativeTooltip={false} />
                        )}
                        <ThreadLabel
                          thread={t}
                          warp={rowWarp}
                          pendingFlags={pendingFlags.get(t.id)}
                        >
                          {renameField(t)}
                        </ThreadLabel>
                      </RowControl>
                      <ThreadTooltip
                        thread={t}
                        warp={rowWarp}
                        pendingFlags={pendingFlags.get(t.id)}
                        indicator={!compact ? threadIndicatorState(indicator).label : undefined}
                        status={[status, !['idle', 'delegating'].includes(t.status) && summary]
                          .filter(Boolean)
                          .join(' · ')}
                        edits={edits}
                        details={unconfirmed.has(t.id) ? ['Not confirmed yet'] : undefined}
                      />
                      {!compact && (
                        <ThreadMeta
                          thread={t}
                          onClick={renaming?.id === t.id ? undefined : () => openFromSidebar(t.id)}
                        />
                      )}
                      {needs > 0 && (
                        <button
                          className="thread-needs-human"
                          title={needsLabel}
                          aria-label={needsLabel}
                          onClick={() => {
                            if (rowSelected) {
                              window.dispatchEvent(
                                new CustomEvent(OPEN_WORKSPACE_VIEW, { detail: 'needs' }),
                              );
                            } else {
                              openFromSidebar(t.id);
                            }
                          }}
                        >
                          {needs}
                        </button>
                      )}
                      <ThreadPullRequests threadId={t.id} />
                      <ThreadSimulators threadId={t.id} />
                      <span
                        className="thread-host"
                        aria-describedby={`thread-tooltip-${t.id}`}
                        onClick={renaming?.id === t.id ? undefined : () => openFromSidebar(t.id)}
                      >
                        <HostGlyph thread={t} />
                      </span>
                      {threadActions(t)}
                    </div>
                  );
                }}
              />
            );
          });
          const warp = compact ? undefined : segment.warp;
          const populated = rows.length > 0;
          const collapsed = !!warp && populated && collapsedWarps.has(warp.id);
          const warpNeeds = collapsed
            ? branchNeeds(arranged?.shown ?? segment.branches, threadBadgeNeeds, selected)
            : 0;
          return warp ? (
            <section
              key={warp.id}
              className="warp"
              data-warp={warp.id}
              data-collapsed={collapsed}
              onClickCapture={swallowSortedClick}
              aria-label={`Warp ${warp.name}`}
              style={warpStyleProperties(warp)}
            >
              <WarpHeader
                warp={warp}
                activity={warpActivities.get(warp.id)}
                needs={warpNeeds}
                expanded={!collapsed}
                toggle={populated ? () => setWarpCollapsed(warp.id, !collapsed) : undefined}
                onPointerDown={
                  populated ? (event) => beginWarpSort(event, warp, placement) : undefined
                }
                create={async () => {
                  setWarpCollapsed(warp.id, false);
                  await createQuick(warp.id, undefined, false, undefined, true);
                }}
                renaming={renamingWarp?.id === warp.id ? renamingWarp.value : undefined}
                setRenaming={(value) =>
                  setRenamingWarp(value === undefined ? undefined : { id: warp.id, value })
                }
                openMenu={(x, y) => setMenu({ id: warp.id, x, y, warp: true })}
                fail={fail}
              />
              {rows}
              {!collapsed && fold}
            </section>
          ) : (
            <Fragment key={segment.branches[0].thread.id}>
              {rows}
              {fold}
            </Fragment>
          );
        })}
      </div>
    );
  }
  const waitingFamilies = needsCount(
    roots.filter((branch) => branch.thread.placement === 'active'),
    {
      alerts: state.alerts,
      needs: threadBadgeNeeds,
      unread: (t: Thread) => shownUnread(t, viewedId, markedUnread),
    },
  );
  const menuThread =
    menu && !menu.warp && !menu.pair ? state.threads.find((t) => t.id === menu.id) : undefined;
  const menuWarp = menu?.warp ? warps.find((w) => w.id === menu.id) : undefined;
  const mirror = config.layout.mirror;
  const customHeader = hasCustomHeader();
  const windowMaximized = useWindowMaximized(customHeader, fail);
  const menuNewThread = useCallback(() => newThread(() => undefined), [newThread]);
  const menuNewThreadDialog = useCallback(() => setCreating({}), []);
  const menuImportSessions = useCallback(() => setImporting(true), []);
  const menuStopAll = useCallback(() => void stopAll().catch(fail), [stopAll, fail]);
  const menuResumeAll = useCallback(() => void resumeAll().catch(fail), [resumeAll, fail]);
  const menuOpenSettings = useCallback((target: SettingTarget) => setSettings(target), []);
  const menuQuit = useCallback(() => void quit().catch(fail), [quit, fail]);
  const menuOpenAllWork = useCallback(() => showDestination('history'), [showDestination]);
  const { check: checkForUpdates } = updates;
  const menuCheckUpdates = useCallback(() => void checkForUpdates(), [checkForUpdates]);
  const menuOpenNextMessageDebug = useCallback(() => setDebugPanel(true), []);
  // Edge to edge, the title sits left of the camera instead of under it.
  // Named ahead of a thread's title unless the setting turns it off.
  const namesWarp = config.titleBar?.warpName ?? true;
  const warpOf = (shown: Thread | undefined) =>
    namesWarp && shown?.warp ? warps.find((warp) => warp.id === shown.warp) : undefined;
  const extensionBadge = getExtensionBadge();
  const title = (
    <div className="title-thread">
      {instanceName ? (
        <span
          className="title-instance"
          title={`Side-by-side renamed instance “${instanceName}” (isolated settings and data)`}
        >
          {instanceName}
        </span>
      ) : (
        extensionBadge && (
          <span
            className="title-instance"
            title={`${extensionBadge} distribution (isolated settings, data, and daemon)`}
          >
            {extensionBadge}
          </span>
        )
      )}
      <TitleWarp warp={warpOf(thread)} />
      {thread?.delegate && (
        <DelegateMark
          size={14}
          className="title-delegate"
          label="Acts for you"
          tooltip={DELEGATE_TOOLTIP}
          focusable
        />
      )}
      <ThreadFlagMarks
        flags={thread?.flags}
        pendingFlags={thread ? pendingFlags.get(thread.id) : undefined}
        size={14}
        className="title-flag-mark"
        focusable
      />
      <ThreadBadgeMarks thread={thread} size={14} className="title-flag-mark" focusable />
      <h1>{thread?.title ?? ''}</h1>
    </div>
  );
  // The Inbox count is in the thread list. With the list out of sight, its toggle carries it.
  const hiddenInbox = !leftVisible && waiting > 0 && (
    <span className="destination-count" aria-label={`${waiting} waiting on you`}>
      {waiting}
    </span>
  );
  /**
   * The sidebar's title-bar button, on `side` of the window: it shows and hides the workspace
   * pane where the pane is a sidebar. As tabs in the chat's place there is nothing to hide.
   */
  /**
   * The sidebar's title-bar button, on `side` of the window: it shows and hides the workspace
   * pane where the pane is a sidebar. As tabs in the chat's place there is nothing to hide.
   */
  const paneButton = (side: 'left' | 'right') =>
    !takeover && (
      <button
        className="pane-toggle"
        aria-label={rightVisible ? `Hide ${side} pane` : `Show ${side} pane`}
        title={`Workspace pane ${label(config, 'toggle_record')}`}
        onClick={(e) => {
          const keyboard = e.detail === 0;
          moving(() => togglePane('right', keyboard));
        }}
      >
        <PaneIcon side={side} />
        {/* Put away, the pane says how many tabs it holds. */}
        {!rightVisible && !activity && paneTabs > 0 && (
          <span className="pane-count" aria-label={`${paneTabs} open tabs`}>
            {paneTabs}
          </span>
        )}
      </button>
    );
  /** The thread list's title-bar button, on `side` of the window. */
  // No thread list while the setup wizard fills the window alone, so no way to show it.
  const listButton = (side: 'left' | 'right') =>
    setupHidesList ? null : (
      <button
        className="pane-toggle"
        aria-label={leftVisible ? `Hide ${side} pane` : `Show ${side} pane`}
        title={`Thread list ${label(config, 'toggle_sidebar')}`}
        onClick={(e) => {
          const keyboard = e.detail === 0;
          moving(() => togglePane('left', keyboard));
        }}
      >
        <PaneIcon side={side} />
      </button>
    );
  const content = (
    <div
      className="app"
      ref={appRoot}
      onContextMenu={(event) => appContentMenu.current?.handleContextMenu(event)}
      inert={devDebug && debugPanel}
      data-mirror={mirror ? 'true' : 'false'}
      data-layout={layout}
      data-sheet={sheet}
      data-left={leftVisible ? 'shown' : 'hidden'}
      data-right={rightVisible ? 'shown' : 'hidden'}
      data-pane={takeover && !activity ? 'takeover' : 'beside'}
      data-full-screen={fullScreen}
      data-maximized={customHeader && windowMaximized ? 'true' : undefined}
      style={
        {
          gridTemplateColumns: columns(widths),
          '--left-width': `${widths.left}px`,
          '--right-width': `${widths.right}px`,
          '--chat-font-size': `${config.chat?.fontSize ?? 14}px`,
          '--editor-font-family': editorFontFamily(editorFont),
          '--editor-font-size': `${config.editor.fontSize}px`,
          '--editor-line-height': config.editor.lineHeight,
        } as CSSProperties
      }
    >
      <header className="title-bar" data-tauri-drag-region="deep">
        <div className="title-side">
          {mirror ? paneButton('left') : listButton('left')}
          {!mirror && hiddenInbox}
          {(['back', 'forward'] as const).map((direction) => {
            const destination = navigationState[direction].at(-1);
            const label = direction === 'back' ? 'Back' : 'Forward';
            // In setup, Back is the wizard's way back a step, where the step has one.
            const somewhere = settingUp ? direction === 'back' && setupHasBack : !!destination;
            return (
              <button
                key={direction}
                className="pane-toggle"
                aria-label={label}
                disabled={!somewhere}
                title={
                  !settingUp && destination ? `${label} to ${destinationTitle(destination)}` : label
                }
                onClick={() => {
                  goHistory(direction);
                }}
              >
                <svg viewBox="0 0 16 16" width="15" height="15" aria-hidden="true">
                  <path
                    d={direction === 'back' ? 'M10 3 5 8l5 5' : 'm6 3 5 5-5 5'}
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.2"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  />
                </svg>
              </button>
            );
          })}
          {customHeader && (
            <CustomMenuBar
              config={config}
              hasThread={!!thread}
              canOpenFile={!!thread && isLocal(thread)}
              canSplit={!!thread && !activity && thread.placement !== 'retired'}
              inSplit={!!split && !activity}
              canNavigateBack={settingUp ? setupHasBack : navigationState.back.length > 0}
              canNavigateForward={!settingUp && navigationState.forward.length > 0}
              devDebug={devDebug}
              newThread={menuNewThread}
              newThreadDialog={menuNewThreadDialog}
              importSessions={menuImportSessions}
              stopAll={menuStopAll}
              resumeAll={menuResumeAll}
              openSettings={menuOpenSettings}
              quit={menuQuit}
              refreshThread={refreshThread}
              refreshAll={refreshAll}
              openAllWork={menuOpenAllWork}
              checkUpdates={menuCheckUpdates}
              openNextMessageDebug={menuOpenNextMessageDebug}
              toggleInlineTabStatus={toggleInlineTabStatus}
              fail={fail}
            />
          )}
          {fullScreen === 'edge' && title}
        </div>
        {fullScreen !== 'edge' && title}
        <div className="title-side end">
          {/* The focused thread's find and menu buttons. */}
          <div className="workspace-chat-actions title-thread-actions" ref={setWorkspaceActions} />
          <AppliedThemeMode fail={fail} />
          {mirror && hiddenInbox}
          {mirror ? listButton('right') : paneButton('right')}
          {customHeader && (
            <>
              <span className="custom-chrome-divider" aria-hidden="true" />
              <WindowControls maximized={windowMaximized} fail={fail} />
            </>
          )}
        </div>
      </header>
      <aside className="sidebar">
        <RenderFailure part="thread list">
          {warpFilter && (
            <div className="sidebar-warp-filter" data-warp-filter={warpFilter}>
              <span>
                {warps.find((warp) => warp.id === warpFilter)?.name ?? 'Unavailable warp'}
              </span>
              <button
                aria-label="Clear warp filter"
                onClick={() => {
                  navigate({ ...location, warpFilter: undefined });
                }}
              >
                ×
              </button>
            </div>
          )}
          <div className="sidebar-top" data-tauri-drag-region="deep">
            <div className="sidebar-actions">
              {/* The thread that acts for the user, one click away; or the way to start one. Its row is in the list. */}
              {initialized && !workspaceRequired && (
                <div
                  className={`chief-icon${chief && chief.id === thread?.id && !activity ? ' selected' : ''}${chiefHint ? ' hinted' : ''}`}
                  ref={setChiefMark}
                >
                  <button
                    type="button"
                    className="destination"
                    aria-label={
                      chief
                        ? `${chief.title}${unseenNeeds ? ' · something new needs you' : ''}`
                        : 'Set up a Chief of Staff'
                    }
                    title={`${
                      chief
                        ? `${chief.title} · acts for you`
                        : 'Set up a Chief of Staff: it acts for you across your threads and asks only what needs you'
                    }${label(config, 'open_chief') ? ` (${label(config, 'open_chief')})` : ''}`}
                    aria-current={
                      chief && chief.id === thread?.id && !activity ? 'page' : undefined
                    }
                    disabled={startingChief}
                    onClick={() => {
                      dismissChiefHint();
                      openChief();
                    }}
                  >
                    <DelegateMark size={16} />
                    {chief && unseenNeeds && <span className="chief-new" />}
                  </button>
                  {/* Not during setup: one thing at a time. */}
                  {chiefHint &&
                    leftVisible &&
                    !workspaceRequired &&
                    !(welcome && !welcome.dismissed) && (
                      <ChiefHint anchor={chiefMark}>
                        <DelegateMark size={28} className="chief-hint-mark" />
                        <span className="chief-hint-text">
                          <strong>
                            {chief ? 'Your Chief of Staff is here' : 'Set up a Chief of Staff'}
                          </strong>
                          <span>
                            {chief
                              ? 'It runs your threads and brings you what needs a decision.'
                              : 'It acts for you across your threads and asks only what needs you.'}
                          </span>
                        </span>
                        {label(config, 'open_chief') && (
                          <kbd className="chief-hint-key" title="Opens it from anywhere">
                            {label(config, 'open_chief')}
                          </kbd>
                        )}
                        <span className="chief-hint-actions">
                          {!chief && (
                            <button
                              type="button"
                              className="primary"
                              disabled={startingChief}
                              onClick={() => {
                                dismissChiefHint();
                                openChief();
                              }}
                            >
                              Set up
                            </button>
                          )}
                          <button
                            type="button"
                            className={chief ? 'primary' : undefined}
                            onClick={dismissChiefHint}
                          >
                            {chief ? 'Got it' : 'Not now'}
                          </button>
                        </span>
                      </ChiefHint>
                    )}
                </div>
              )}
              <DestinationNav
                current={destination}
                open={(next) => {
                  closeSheet('threads');
                  showDestination(next);
                }}
              />
              <div className="new-thread-row">
                <button
                  className="new-thread"
                  aria-label="New thread"
                  title={`New thread in the current project (${label(config, 'new_thread')})`}
                  onClick={() => newThread(() => undefined)}
                  onContextMenu={(e) => {
                    e.preventDefault();
                    setCreating({});
                  }}
                >
                  <svg viewBox="0 0 16 16" width="15" height="15" aria-hidden="true">
                    <path
                      d="M8 3.25v9.5M3.25 8h9.5"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="1.6"
                      strokeLinecap="round"
                    />
                  </svg>
                  <span>New</span>
                </button>
                <button
                  className="new-thread-options"
                  aria-label="New thread with options"
                  title={`New thread with options: project, machine, worktree (${label(config, 'new_thread_dialog')})`}
                  onClick={() => {
                    setCreating({});
                  }}
                >
                  <svg viewBox="0 0 16 16" width="15" height="15" aria-hidden="true">
                    <path
                      d="M3 5.5l5 5 5-5"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="1.5"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                    />
                  </svg>
                </button>
              </div>
            </div>
            <SearchBox
              ref={searchBox}
              pane={searchPane}
              query={query}
              setQuery={setQuery}
              shortcut={label(config, 'open_search')}
            />
          </div>
          {searching ? (
            <SearchPane
              ref={searchPane}
              query={query}
              setQuery={setQuery}
              threads={state.threads}
              warps={warps}
              toolOutput={config.search.toolOutput}
              controls={{
                menu: (id, x, y, row) => openThreadMenu(id, x, y, row),
                confirming: confirmingMove?.thread.id,
                actions: threadActions,
                rename: renameField,
              }}
              clear={() => {
                setQuery('');
                searchBox.current?.focus();
              }}
              openMatch={(threadId, itemId) => {
                closeSheet('threads');
                if (itemId) setRevealRequest((request) => request + 1);
                navigate({ ...savedThreadLocation(threadId), item: itemId });
              }}
            />
          ) : (
            <SidebarPullRequests fail={fail}>
              <SidebarSimulators
                agentActivity={agentSimulatorCalls}
                openSimulator={(id) =>
                  openLinkedThread(id, { document: { id: 'simulator', kind: 'simulator' } })
                }
              >
                <div className="sidebar-focus" role="radiogroup" aria-label="Threads shown">
                  {FOCUSES.map((each) => (
                    <button
                      key={each.focus}
                      role="radio"
                      aria-checked={focus === each.focus}
                      onClick={() => {
                        setFocus(each.focus);
                        saveFocus(each.focus);
                      }}
                    >
                      {each.label}
                      {each.focus === 'needs' && waitingFamilies > 0 && (
                        <span className="focus-count" data-focus={each.focus}>
                          {waitingFamilies}
                        </span>
                      )}
                    </button>
                  ))}
                </div>
                <SidebarTooltips>
                  <OfflineHosts threads={state.threads} />
                  {list('active')}
                  <button
                    className="section-toggle"
                    aria-expanded={backlog}
                    onClick={() => {
                      setBacklog(!backlog);
                    }}
                  >
                    <span className="caret">{backlog ? '▾' : '▸'}</span> Backlog
                    <span className="count">
                      {roots.filter((branch) => branch.thread.placement === 'backlog').length}
                    </span>
                  </button>
                  {backlog && list('backlog')}
                  <button
                    className="section-toggle"
                    aria-expanded={retired}
                    onClick={() => {
                      setRetired(!retired);
                    }}
                  >
                    <span className="caret">{retired ? '▾' : '▸'}</span> Retired
                    <span className="count">
                      {roots.filter((branch) => branch.thread.placement === 'retired').length}
                    </span>
                  </button>
                  {retired && (
                    <RetiredThreads groups={retiredThreadGroups(roots, warps)} selected={selected}>
                      {(segments) => list('retired', segments)}
                    </RetiredThreads>
                  )}
                </SidebarTooltips>
              </SidebarSimulators>
            </SidebarPullRequests>
          )}
        </RenderFailure>
      </aside>
      <div
        role="separator"
        aria-label="Resize sidebar"
        className="splitter"
        onPointerDown={(e) => resize('left', e)}
      />
      {sheet && (
        <>
          <div className="sheet-scrim" onClick={() => closeSheet()} />
          <button
            className="sheet-close"
            aria-label={sheet === 'threads' ? 'Close thread list' : 'Close workspace pane'}
            onClick={() => closeSheet()}
          >
            <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
              <path
                d="m4 4 8 8m0-8-8 8"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.4"
                strokeLinecap="round"
              />
            </svg>
          </button>
        </>
      )}
      <main
        className="conversation"
        data-lightbox-scope=""
        // Under a tab in its place the chat takes no keys, clicks or focus.
        inert={chatCovered}
        {...fileDropZone}
      >
        {forking && <div role="status">Forking thread…</div>}
        <NoticeCards
          notices={[...notices, ...appNotices, ...shortcutNotices]}
          fail={fail}
          settingUp={settingUp}
          config={config}
          openProviders={() => setSettings('endpoints')}
          checkUpdate={
            updates.status &&
            !updates.status.development &&
            !updates.status.renamedInstance &&
            !updates.status.clientOnly
              ? () => void updates.check()
              : undefined
          }
          dismissApp={(id) =>
            id === appNotice(SHORTCUTS_NOT_APPLIED).id
              ? setKeyErrorsDismissed(keyErrors)
              : setAppNotices((shown) => shown.filter((notice) => notice.id !== id))
          }
        />
        <RenderFailure part="conversation" resetKey={thread?.id}>
          {workspaceRequired ? (
            <FirstRun
              key={launched?.root}
              current={config.defaultWorkspace}
              suggested={launched?.root ?? ''}
              alone={!hasReachableThreads}
              next={() => setSetupStep('appearance')}
            />
          ) : !initialized ? null : destination ? (
            <DraftRecovery value={draftRecovery}>
              <OpenThread.Provider value={openLinkedThread}>
                <ThreadTitles.Provider value={titles}>
                  <ThreadDirectory.Provider value={directory}>
                    <DestinationPage
                      destination={destination}
                      needs={state.needsHuman}
                      items={state.items}
                      threads={state.threads}
                      activity={state.activity}
                      warps={warps}
                      selectedThreadId={thread?.id}
                      select={select}
                      openNeed={openNeed}
                      openWarp={openWarp}
                      openEvent={openStatusEvent}
                      dates={workDates}
                      setDates={setWorkDates}
                      fail={fail}
                    />
                  </ThreadDirectory.Provider>
                </ThreadTitles.Provider>
              </OpenThread.Provider>
            </DraftRecovery>
          ) : thread ? (
            <OpenThread.Provider value={openLinkedThread}>
              <ThreadTitles.Provider value={titles}>
                <ThreadDirectory.Provider value={directory}>
                  <DecisionBriefs value={briefs}>
                    <WarpDirectory value={warpDirectory}>
                      <ThreadPanes
                        panes={
                          split && sideThread
                            ? [
                                { thread, side: split.focus, focused: true, warp: warpOf(thread) },
                                {
                                  thread: sideThread,
                                  side: otherSide(split.focus),
                                  focused: false,
                                  warp: warpOf(sideThread),
                                },
                              ]
                            : [{ thread, focused: true }]
                        }
                        ratio={split?.ratio ?? 0.5}
                        focus={focusPane}
                        close={closeSideClicked}
                        swap={swapClicked}
                        setRatio={setSplitRatio}
                        chat={(shown, focused, paneDrop) => {
                          const own = shown.id === thread.id;
                          const revealHere = reveals[shown.id];
                          return (
                            <RenderFailure part="thread" resetKey={shown.id}>
                              <ThreadFiles thread={shown}>
                                <Actions.Provider value={chatActions}>
                                  <ThreadChat
                                    key={revealHere ? `${shown.id}:${revealHere.nonce}` : shown.id}
                                    reveal={revealHere?.itemId}
                                    revealNeed={revealHere?.needId}
                                    revealLatest={!!revealHere && !revealHere.itemId}
                                    fileDrop={paneDrop ?? registerFileDrop}
                                    repoUrl={state.repoUrls?.[shown.id]}
                                    outstandingRequests={
                                      outstandingByCaller.get(shown.id) ?? EMPTY_REQUESTS
                                    }
                                    blockedThreads={blockedThreads}
                                    hasOpenNeed={openHumanNeeds.some(
                                      (need) =>
                                        need.threadId === shown.id && need.kind !== 'pr_approval',
                                    )}
                                    fork={
                                      forking || shown.setup || shown.provisional
                                        ? undefined
                                        : pickForkHost
                                    }
                                    discard={discardCreated}
                                    thread={shown}
                                    details={own ? details : sideDetails}
                                    detailsError={own ? detailsError : sideDetailsError}
                                    config={config}
                                    transcripts={transcripts}
                                    controlItems={own ? controlItems : sideControlItems}
                                    queued={queuedByThread.get(shown.id) ?? EMPTY_QUEUED}
                                    save={save}
                                    fail={fail}
                                    openPalette={(select) => {
                                      if (!focused) focusPane(shown.id);
                                      setPaletteSelect(select);
                                      setPalette(true);
                                    }}
                                    stopping={stopping.has(shown.id)}
                                    focused={focused}
                                    devDebug={devDebug}
                                    openNextMessageDebug={
                                      devDebug
                                        ? () => {
                                            if (!focused) focusPane(shown.id);
                                            setDebugPanel(true);
                                          }
                                        : undefined
                                    }
                                  />
                                </Actions.Provider>
                              </ThreadFiles>
                            </RenderFailure>
                          );
                        }}
                      />
                    </WarpDirectory>
                  </DecisionBriefs>
                </ThreadDirectory.Provider>
              </ThreadTitles.Provider>
            </OpenThread.Provider>
          ) : welcome && !welcome.dismissed && setupStep === 'folder' ? (
            <FirstRun
              current={config.defaultWorkspace}
              alone={!hasReachableThreads}
              next={() => setSetupStep('appearance')}
            />
          ) : welcome && !welcome.dismissed && setupStep === 'appearance' ? (
            <SetupAppearance
              back={() => setSetupStep('folder')}
              next={() => setSetupStep('connect')}
            />
          ) : welcome && !welcome.dismissed ? (
            <Welcome
              back={() => setSetupStep('appearance')}
              config={config}
              presets={presets}
              addProvider={() => setAddingProvider(true)}
              providers={() => setSettings('endpoints')}
              setUp={setUpWelcome}
              startFirstThread={async () => !!(await createQuick())}
              dismiss={dismissWelcome}
            />
          ) : (
            <div className="welcome" data-tauri-drag-region="deep">
              <NewThreadBar start={startThread} fail={fail} />
            </div>
          )}
        </RenderFailure>
      </main>
      <div
        role="separator"
        aria-label="Resize document pane"
        className="splitter"
        onPointerDown={(e) => resize('right', e)}
      />
      <EditorTypography value={config.editor}>
        {initialized && (
          <SessionContext value={session}>
            <DraftRecovery value={draftRecovery}>
              {/* Thread and plan links in documents and Needs-you cards open as they do in chat. */}
              <OpenThread.Provider value={openLinkedThread}>
                <ThreadTitles.Provider value={titles}>
                  <ThreadDirectory.Provider value={directory}>
                    <RenderFailure
                      part="workspace pane"
                      className="document-pane"
                      resetKey={thread?.id}
                    >
                      <ThreadFiles thread={thread}>
                        <RecordPane
                          key={thread?.id ?? ''}
                          actionsTarget={workspaceActions}
                          findRef={workspaceFindRef}
                          visible={rightVisible}
                          inSheet={sheet === 'workspace'}
                          tabCount={setPaneTabs}
                          placePane={(placement) => {
                            // Moved to a sidebar, the tabs show there: an open sidebar, not
                            // a closed one that leaves nothing on screen.
                            if (placement === 'beside') workspacePanes.set(selected, true);
                            paneStart.set(placement);
                          }}
                          roomForSidebar={layout === 'wide'}
                          takeover={takeover}
                          showChat={showChat}
                          revealChat={revealChat}
                          config={config}
                          warps={warps}
                          threads={state.threads}
                          needsHuman={state.needsHuman}
                          openNeed={openNeed}
                          openWarp={openWarp}
                          statusEvent={
                            statusEvent?.recordThreadId === thread?.id ? statusEvent : undefined
                          }
                          openStatusEvent={openStatusEvent}
                          reveal={() => revealWorkspace(selected)}
                          thread={thread}
                          details={details}
                          openPalette={() => {
                            setPaletteSelect(undefined);
                            setPalette(true);
                          }}
                          fail={fail}
                          select={select}
                          openThreadKeepingBrief={openThreadKeepingBrief}
                          requestDelete={setDeleting}
                          save={save}
                          finish={finish}
                          dates={workDates}
                          setDates={setWorkDates}
                          agentSimulators={agentSimulators}
                          agentSimulatorActivity={agentSimulatorCalls}
                        />
                      </ThreadFiles>
                    </RenderFailure>
                  </ThreadDirectory.Provider>
                </ThreadTitles.Provider>
              </OpenThread.Provider>
            </DraftRecovery>
          </SessionContext>
        )}
      </EditorTypography>
      {/* Settings, where the providers of one's own are added, has the window to itself. */}
      {(setupNeeded || setupFlow) && !setupAway && !settings && presets && (
        <SetupPrompt
          config={config}
          presets={presets}
          needed={setupNeeded}
          waiting={setupAnswer?.waiting ?? []}
          chatgpt={chatgpt}
          chatgptOffered={chatgptOffered}
          setUp={setUpWelcome}
          providers={() => setSettings('endpoints')}
          started={() => setSetupFlow(true)}
          released={() => setSetupFlow(false)}
          dismiss={() => {
            setSetupAway(true);
            setSetupFlow(false);
          }}
          fail={fail}
        />
      )}
      <PrivacyPrompt
        known={updates.status !== null || !!updates.error}
        updates={promptUpdates(
          !!updates.status &&
            !updates.status.development &&
            !updates.status.renamedInstance &&
            !updates.status.clientOnly,
          config.updates,
        )}
        answer={answerPrivacy}
      />
      <Toast />
      <InstantTooltip />
      <LinkHoverBar />
      <StatusDock>
        <StatusBar
          attach={attach}
          refreshAll={refreshAll}
          thread={thread}
          threads={state.threads}
          details={details}
          config={config}
          home={home}
          fail={fail}
          openEndpoints={() => setSettings('endpoints')}
          openHosts={() => setSettings('hosts')}
          chooseFolder={(id) => setChangingWorkspace(id)}
          updates={updates}
        />
      </StatusDock>
      {importing && <ImportDialog close={() => setImporting(false)} />}
      {creating && !workspaceRequired && (
        <NewThread
          importSessions={() => {
            setCreating(false);
            setImporting(true);
          }}
          initialHost={creating.host}
          defaultWorkspace={config.defaultWorkspace}
          threads={state.threads}
          warps={warps}
          project={launched}
          {...lastUsedModel(state.threads, {
            model: config.defaultModel,
            effort: config.defaultEffort,
          })}
          config={config}
          extensionMetadata={extensionMetadata}
          close={() => setCreating(false)}
          created={(t) => {
            if (t.warp) setWarpCollapsed(t.warp, false);
            setState((s) => applyMetadataEvent(s, { kind: 'thread', threadId: t.id, thread: t }));
            select(t.id, { replace: true });
            setCreating(false);
          }}
        />
      )}
      {workspaceThread && (
        <ChangeWorkspace
          key={workspaceThread.id}
          thread={workspaceThread}
          close={() => setChangingWorkspace(undefined)}
        />
      )}
      {renameDialog && (
        <RenameDialog
          thread={renameDialog}
          rename={(title) => commit({ action: 'set_title', id: renameDialog.id, title })}
          close={() => setRenameDialog(undefined)}
        />
      )}
      {warpDialog && (
        <WarpDialog target={warpDialog} warps={warps} close={() => setWarpDialog(undefined)} />
      )}
      {sleeping && <ThreadSleep thread={sleeping} close={() => setSleeping(undefined)} />}
      {deleteThread && (
        <DeleteDialog
          thread={deleteThread}
          remove={(id, signal) =>
            // A thread being created is deleted once its host has it; one
            // its host refused to create is only dropped here. The dialog
            // owns the wait.
            confirmedAll([id], signal).then(
              () => act({ action: 'delete_thread', id }),
              (error: unknown) => {
                if (!notCreated(error)) throw error;
                discardCreated(id);
              },
            )
          }
          close={() => setDeleting(undefined)}
        />
      )}
      {confirmingMove && (
        <PlacementConfirm
          key={confirmingMove.key}
          thread={confirmingMove.thread}
          departure={confirmingMove.departure}
          subthreads={confirmingMove.subthreads}
          anchor={confirmingMove.anchor}
          returnFocus={confirmingMove.returnFocus}
          move={() => {
            const { key, thread: moved, run } = confirmingMove;
            // A refusal shows in its own confirmation while that is open; one
            // a later move replaced is reported, naming the thread.
            return run().catch((error: unknown) => {
              if (key === moveKey.current) throw error;
              fail(new Error(`${moved.title}: ${errorText(error)}`));
            });
          }}
          close={() => closeMove(confirmingMove.key)}
        />
      )}
      {killThread && (
        <KillDialog
          thread={killThread}
          choose={(choice) => kill(killThread.id, choice)}
          close={() => setKilling(undefined)}
        />
      )}
      {history && (
        <SubagentHistory
          parent={state.threads.find((thread) => thread.id === history.id) ?? history}
          threads={state.threads}
          close={() => setHistory(undefined)}
          select={select}
        />
      )}
      {addingProvider && presets && (
        <SetupAddProvider
          config={config}
          presets={presets}
          chatgpt={chatgpt}
          setUp={setUpWelcome}
          close={() => setAddingProvider(false)}
          fail={fail}
        />
      )}
      {settings && (
        <Settings
          config={config}
          configPath={configPath}
          updates={updates}
          chatgpt={chatgpt}
          section={settings}
          threads={state.threads}
          sharedClient={Boolean(attach.clientOnly || updates.status?.clientOnly)}
          close={() => setSettings(false)}
          fail={fail}
        />
      )}
      {updates.open && <UpdateDialog updates={updates} />}
      {commandPalette && (
        <CommandPalette
          config={config}
          threads={state.threads}
          thread={thread}
          fileThread={
            paletteSeed?.threadId
              ? state.threads.find((candidate) => candidate.id === paletteSeed.threadId)
              : undefined
          }
          split={!!split}
          needs={activeNeeds}
          select={select}
          openSettings={(target) => setSettings(target ?? 'general')}
          refreshThread={refreshThread}
          refreshAll={refreshAll}
          devDebug={devDebug}
          openNextMessageDebug={() => setDebugPanel(true)}
          toggleInlineTabStatus={toggleInlineTabStatus}
          initialQuery={paletteSeed?.query}
          initialScope={paletteSeed?.scope}
          close={() => {
            setCommandPalette(false);
            setPaletteSeed(undefined);
          }}
        />
      )}
      {devDebug && debugPanel && (
        <DebugPanel thread={thread} threads={state.threads} close={() => setDebugPanel(false)} />
      )}
      {palette && thread && (
        <Palette
          config={config}
          // A thread on a linked host takes that host's models, not this computer's.
          host={fileHost(thread)}
          hostName={fileHost(thread) ? hostName(thread) : undefined}
          current={thread.model || config.defaultModel}
          currentEffort={thread.effort}
          currentWindow={threadContextWindow(thread)}
          recent={[
            ...new Set(
              [thread, ...state.threads.filter((t) => t.placement === 'active')].map(
                (t) => t.model || config.defaultModel,
              ),
            ),
          ]}
          select={paletteSelect}
          openProviders={() => setSettings('endpoints')}
          close={() => {
            setPalette(false);
            setPaletteSelect(undefined);
          }}
          choose={(model, effort, contextWindow, choice) => {
            // A thread its host has not confirmed takes its model once the
            // host has it. The palette owns the wait and can still be closed,
            // which ends it; a newer choice of model replaces it too.
            if (awaitingHost([thread.id]).length) choice.waiting();
            return confirmedLatest(`model:${thread.id}`, [thread.id], choice.signal)
              .then(() => {
                choice.sent();
                return act<void>({
                  action: 'set_model',
                  id: thread.id,
                  model,
                  effort,
                  contextWindow,
                });
              })
              .catch((error: unknown) => {
                // The palette closed while it waited: it says nothing.
                if (cancelled(error)) throw error;
                // Its host refused to create the thread, which its composer says.
                if (error instanceof NotCreated) return;
                fail(`Could not apply model selection: ${String(error)}`);
                throw error;
              });
          }}
        />
      )}
      <ThreadMenus
        open={menu && menuThread && { x: menu.x, y: menu.y, thread: menuThread }}
        host={{
          config,
          selected: thread,
          activity,
          split,
          threads: state.threads,
          viewedId,
          markedUnread,
          lostCreates,
          closable,
          forking,
          copyingReference,
          referenceWaiting,
          extensionMetadata,
          waits: windowWaits,
          closeMenu: () => setMenu(undefined),
          commit,
          fail,
          discardCreated,
          toggleUnread,
          closeSplitPane,
          openSideBySide,
          // From a row's own menu, in that row; from the menu bar, whose thread's row may be
          // hidden anywhere (a fold, a filter, a closed section, a split, a hidden sidebar), in a
          // dialog of its own.
          rename: (target, inRow) =>
            inRow ? setRenaming({ id: target.id, value: target.title }) : setRenameDialog(target),
          pickForkHost,
          openLinkedThread,
          openDocument: (target, kind) => {
            navigate({ thread: target.id, document: { id: kind, kind } });
            // Once the move is made, which by itself leaves a closed pane closed.
            revealWorkspace(target.id);
          },
          sleep: setSleeping,
          subthreadHistory: setHistory,
          createWarp: (target) => setWarpDialog({ thread: target }),
          copyReference,
          changeWorkspace: setChangingWorkspace,
          kill: setKilling,
          closeThread,
          // From a menu item: the row the menu was opened on; from the menu bar, none.
          place: (target, placement, from) => place(target, placement, from && menuRow.current),
          finish: (target, from) => finish(target, from && menuRow.current),
          retire: (id, from) => save({ id, placement: 'retired' }, from && menuRow.current),
          remove: setDeleting,
        }}
      />
      {forkPick &&
        (() => {
          const source = state.threads.find((t) => t.id === forkPick.id);
          if (!source) return null;
          return (
            <HandoffPicker
              thread={source}
              at={forkPick.at}
              label="Fork to"
              close={() => setForkPick(undefined)}
              choose={(target, own) =>
                void forkThread(source.id, forkPick.item, own ? undefined : target.id)
              }
            />
          );
        })()}
      {menu?.pair && split && (
        <ContextMenu x={menu.x} y={menu.y}>
          <button role="menuitem" onClick={unsplitClicked}>
            Unsplit
          </button>
          <button role="menuitem" onClick={swapClicked}>
            Swap sides
          </button>
        </ContextMenu>
      )}
      {menu && menuWarp && (
        <ContextMenu x={menu.x} y={menu.y}>
          <button
            role="menuitem"
            onClick={() => {
              setWarpDialog({ warp: menuWarp });
            }}
          >
            Edit warp…
          </button>
          <hr />
          <button
            role="menuitem"
            onClick={() => {
              void act({ action: 'delete_warp', warp: menuWarp.id }).catch(fail);
            }}
          >
            Dissolve
          </button>
        </ContextMenu>
      )}
      <ContentContextMenu ref={appContentMenu} fail={fail} label="Text actions" />
      <WindowResizeEdges
        active={customHeader && !windowMaximized && fullScreen === 'none'}
        fail={fail}
      />
    </div>
  );
  return (
    <KeyConfig value={config}>
      <NavigationContext value={navigationContext}>
        <DaemonCapabilities value={daemonCapabilities}>
          <OpenWarp value={openWarp}>
            <OpenBrief value={openBriefInSidePane}>
              <OpenRiverPilotLink value={triggerRiverPilotLink}>
                <OpenBrowserTab value={openBrowserTab}>
                  <OpenSettings value={(target) => setSettings(target ?? 'general')}>
                    <ProviderSetup value={providerSetup}>
                      <NeedsShown value={reportNeedsShown}>
                        <RepoUrls value={state.repoUrls ?? noRepoUrls}>
                          <SetupBack value={offerSetupBack}>
                            <SetupPresets value={presets}>{content}</SetupPresets>
                          </SetupBack>
                        </RepoUrls>
                      </NeedsShown>
                    </ProviderSetup>
                  </OpenSettings>
                </OpenBrowserTab>
              </OpenRiverPilotLink>
            </OpenBrief>
          </OpenWarp>
        </DaemonCapabilities>
      </NavigationContext>
    </KeyConfig>
  );
}

/** A warp's header count: the rows' own shapes, each with how many threads wear it. */
function WarpCounts({ waiting, working }: { waiting: number; working: number }) {
  const said = [
    waiting > 0 && `${waiting} ${waiting === 1 ? 'needs' : 'need'} you`,
    working > 0 && `${working} working`,
  ]
    .filter(Boolean)
    .join(' · ');
  return (
    <span className="warp-activity" aria-label={said} title={said}>
      {waiting > 0 && (
        <span className="warp-count" data-shape="diamond" aria-hidden="true">
          {waiting}
        </span>
      )}
      {working > 0 && (
        <span className="warp-count" data-shape="arc" aria-hidden="true">
          {working}
        </span>
      )}
    </span>
  );
}

/**
 * The right of a warp's header: a collapsed warp's Needs you badge, then its
 * counts, so the working count stays at the same place in every header.
 */
export function WarpSummary({
  name,
  activity,
  needs,
  expand,
}: {
  name: string;
  activity?: { running: number; waiting: number };
  /** Needs you in the warp's hidden rows; 0 shows no badge. */
  needs: number;
  expand(): void;
}) {
  const label = `${needs} ${needs === 1 ? 'needs' : 'need'} you in ${name} · Expand`;
  return (
    <span className="warp-summary">
      {needs > 0 && (
        <button
          type="button"
          className="thread-needs-human"
          title={label}
          aria-label={label}
          onDoubleClick={(event) => event.stopPropagation()}
          onClick={expand}
        >
          {needs}
        </button>
      )}
      {activity && (activity.running > 0 || activity.waiting > 0) && (
        <WarpCounts waiting={activity.waiting} working={activity.running} />
      )}
    </span>
  );
}

function branchNeeds(
  branches: readonly ThreadBranch[],
  counts: ReadonlyMap<string, number>,
  selected: string,
): number {
  let total = 0;
  for (const branch of branches) {
    total += counts.get(branch.thread.id) ?? 0;
    const children = branch.children.filter(
      (child) => child.thread.delegation !== 'finished' || branchContains(child, selected),
    );
    if (children.length) total += branchNeeds(children, counts, selected);
  }
  return total;
}

function WarpHeader({
  warp,
  activity,
  needs = 0,
  expanded = true,
  toggle,
  onPointerDown,
  create,
  renaming,
  setRenaming,
  openMenu,
  fail,
}: {
  warp: Warp;
  activity?: { running: number; idle: number; waiting: number };
  needs?: number;
  expanded?: boolean;
  toggle?(): void;
  onPointerDown?(event: React.PointerEvent<HTMLDivElement>): void;
  create(): Promise<void>;
  renaming: string | undefined;
  setRenaming(value: string | undefined): void;
  openMenu(x: number, y: number): void;
  fail(error: unknown): void;
}) {
  const [adding, setAdding] = useState(false);
  return (
    <div
      className={`warp-header ${onPointerDown ? 'draggable' : ''}`}
      onPointerDown={onPointerDown}
      onDoubleClick={() => setRenaming(warp.name)}
      onContextMenu={(e) => {
        e.preventDefault();
        openMenu(e.clientX, e.clientY);
      }}
    >
      {toggle && (
        <button
          type="button"
          className="warp-toggle"
          aria-label={`${expanded ? 'Collapse' : 'Expand'} ${warp.name}`}
          aria-expanded={expanded}
          onClick={() => {
            toggle();
          }}
          onDoubleClick={(event) => event.stopPropagation()}
        >
          <svg viewBox="0 0 12 12" width="12" height="12" aria-hidden="true">
            <path
              d={expanded ? 'm3 4.5 3 3 3-3' : 'm4.5 3 3 3-3 3'}
              fill="none"
              stroke="currentColor"
              strokeWidth="1.4"
            />
          </svg>
        </button>
      )}
      {renaming === undefined ? (
        // The name folds the warp as its caret does; the caret is the one a keyboard reaches.
        // A name that folds keeps its double-click, so folding never opens the rename,
        // whose field selects the whole name; the rest of the header still renames.
        <span
          className="warp-name"
          data-toggles={toggle ? '' : undefined}
          onClick={toggle}
          onDoubleClick={toggle && ((event) => event.stopPropagation())}
        >
          {warp.name}
        </span>
      ) : (
        <input
          className="rename"
          aria-label="Warp name"
          // As wide as the name, where the field cannot size itself to its content.
          size={Math.max(1, renaming.length)}
          autoFocus
          onFocus={(e) => e.currentTarget.select()}
          onDoubleClick={(e) => e.stopPropagation()}
          value={renaming}
          onChange={(e) => setRenaming(e.target.value)}
          onBlur={() => setRenaming(undefined)}
          onKeyDown={(e) => {
            e.stopPropagation();
            if (imeKey(e.nativeEvent)) return;
            if (e.key === 'Enter') {
              e.preventDefault();
              const name = renaming.trim();
              setRenaming(undefined);
              if (name && name !== warp.name)
                void act({ action: 'update_warp', warp: warp.id, name }).catch(fail);
            } else if (e.key === 'Escape') {
              e.preventDefault();
              setRenaming(undefined);
            }
          }}
        />
      )}
      <WarpSummary
        name={warp.name}
        activity={activity}
        needs={expanded ? 0 : needs}
        expand={() => toggle?.()}
      />
      <button
        className="warp-add"
        aria-label={`New thread in ${warp.name}`}
        title="New thread in warp"
        disabled={adding}
        aria-busy={adding}
        onDoubleClick={(e) => e.stopPropagation()}
        onClick={() => {
          setAdding(true);
          void create()
            .catch(fail)
            .finally(() => setAdding(false));
        }}
      >
        <svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true">
          <path
            d="M8 3v10M3 8h10"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.5"
            strokeLinecap="round"
          />
        </svg>
      </button>
    </div>
  );
}
