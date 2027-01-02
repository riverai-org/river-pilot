import {
  Activity,
  type ComponentProps,
  type CSSProperties,
  Fragment,
  memo,
  type ReactNode,
  type RefObject,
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
import { applyExecEvent, clearExecTrace } from './execTrace';
import { flushSync } from 'react-dom';
import { moving, settleLayoutMotion } from './layoutMotion';
import { copyText } from './clipboard';
import { favoriteModels, nextFavoriteModel } from './model-favorites';
import {
  captureNavigationView,
  clearLeakedGlobalViews,
  createNavigation,
  NavigationContext,
  samePlace,
  savedThreadLocation,
  type Location,
  type NavigationDirection,
  type NavigationEntry,
  type NavigateOptions,
} from './navigation';
import { attachNavigationInputs, keyboardNavigationDirection } from './navigationInputs';
import { attachSwipeEvents, attachSwipeNavigation } from './swipeNavigation';
import { attachUiZoom } from './uiZoom';
import { replayTouchpadPinches } from './touchpadPinch';
import { replayLinuxFileDrops } from './linuxFileDrop';
import { attachFrameKeys } from './frameKeys';
import { attachPagePreviews, onPreviewSwipe, WORKSPACE_FRAME_INTERACT } from './pagePreview';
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
import {
  canDropFilesOnThread,
  createThreadDropBus,
  useSidebarFileDrop,
  type ThreadDropPayload,
  type ThreadDropRecipient,
} from './sidebarFileDrop';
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
import {
  PLACEMENT_UNDO,
  focusPlacement,
  placementReceipt,
  type PlacementResult,
  usePlacementUndo,
} from './placementUndo';
import { PlacementUndoBar } from './PlacementUndoBar';
import { watchHistory, type HistoryState } from './localHistory';
import {
  applyIntent,
  applyQueuedMove,
  shareWarpOrder,
  refuseMoveOrder,
  settledMoveOrder,
  applyMetadataEvent,
  baseBefore,
  hideClosing,
  pruneDismissedAlerts,
  type Intent,
  holdReads,
  shownUnread,
  isLocalAction,
  loadDeferred,
  newlyUnconfirmed,
  pendingNote,
  reapplyPending,
  refusalNote,
  receiveAnswer,
  receiveRow,
  refuse,
  repeatable,
  commandOf,
  expiredPlacement,
  isRepeated,
  sendsCommand,
  showingHost,
  saveDeferred,
  pendingThreadFlags,
  settleWithoutHubRev,
  settledBy,
  touchedFields,
  unansweredThreads,
  unconfirmedThreads,
} from './state';
import {
  createTranscriptCache,
  followTurnsTrim,
  rereadStale,
  shouldStartupPrefetch,
  STARTUP_PREFETCH_LIMIT,
  type TranscriptPage,
  type TranscriptStaleNotice,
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
  memoSelector,
  peerThreadsStore,
  peersOf,
  rowsStore,
  shownOf,
  useInvalidated,
  warpsOf,
} from './rows';
import { applySlotChange, blockSlots, dragSidebar, rebaseSlots, settleSlots } from './sidebarDrag';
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
import { ThreadFamily, type SubthreadState } from './ThreadFamily';
import {
  createChiefInfoSelector,
  createDirectorySelector,
  createHadChiefSelector,
  createSidebarSelectionStore,
  createThreadIdsSelector,
  createThreadTreeCache,
  createTitlesSelector,
  createValueStore,
  createWarpActivityCache,
  hasFinishedDescendant,
  sameControlItems,
  sameVisibleSidebarThreads,
  selectSidebarControlItems,
  type SidebarSelectionStore,
  useActivitySafeStore,
  useRowSelection,
  type ValueStore,
} from './sidebarSelectors';
import { SetupAppearance, SetupBack } from './FirstRun';
import { SetupPresets } from './HowItWorks';
import { ImportDialog } from './ImportRecent';
import { HostGlyph } from './HostGlyph';
import { coalesceToFrame } from './nextFrame';
import { createLiveQueue } from './liveQueue';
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
import {
  type AttachState,
  ownerRuns,
  ownerSupports,
  useAttachState,
  useDaemonCapabilities,
} from './HostChip';
import { below, type MenuPlace } from './ActionMenu';
import {
  defaultHost,
  fileHost,
  hostIdOf,
  hostName,
  hostOf,
  hostReady,
  hostsSnapshot,
  markSynced,
  hostWorkspace,
  isLocal,
  loadHosts,
  runsOn,
  selfHostId,
  subscribeHostReturns,
  subscribeHosts,
} from './hosts';
import { ThreadFiles } from './Markdown';
import { agentSimulatorActivity, agentSimulatorDevices } from './simulatorActivity';
import { SidebarPullRequests, ThreadPullRequests } from './ThreadPullRequests';
import { SidebarSimulators, ThreadSimulators } from './ThreadSimulators';
import { SubagentHistory } from './SubagentHistory';
import {
  applyDerivedOverlay,
  branchContains,
  createdPosition,
  defaultThreadModel,
  dropThreads,
  familyDropPosition,
  orderedWhileClosing,
  keepCreated,
  retiredThreadGroups,
  shownChildren,
  threadSegments,
  threadTree,
  type ThreadBranch,
  workspaceSource,
} from './threadTree';
import { act, saveThread, type ThreadPatch } from './api';
import { closeSender } from './closes';
import { isLinkError, refusedAsRepeat } from './linkError';
import { windowDoes } from './windowCapabilities';
import { attachReachable, linkEpoch, linkReturns, noteSync } from './linkEpoch';
import { dismissNotice, errorText, report, reportUnscoped, showNotice } from './report';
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
  hasOpenDialog,
  modalOpen,
  imeKey,
  isDisplacedMenuShortcut,
  isMac,
  isSentAction,
  label,
  openPlace,
  pressed,
  resolve,
  runAction,
} from './keys';
import { ThreadChat, flushDrafts } from './ThreadChat';
import { UsagePrompt } from './UsagePrompt';
import {
  answerUsagePrompt,
  promptUsage,
  track,
  openCounted,
  ranVia,
  trackCommand,
  trackForeground,
  trackViews,
  useUsageState,
} from './usage';
import {
  cachedComposerDraft,
  type ComposerDraft,
  draftPresenceFor,
  hasComposerDraft,
  clearFirstRoute,
  confirmFirstRoute,
  seedComposerDraft,
  updateComposerDraft,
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
  offersClose,
  refuseUnsavedClose,
} from './closeThread';
import { ThreadIndicator, threadIndicatorState, workingLabel } from './ThreadIndicator';
import { ThreadMeta } from './ThreadMeta';
import {
  expandSubthreadAncestors,
  pruneCollapsedSubthreads,
  readCollapsedSubthreads,
  setSubthreadsCollapsed,
  toggleSubthreadCollapsed,
  toggleWarpSubthreads,
  warpSubthreadsState,
  writeCollapsedSubthreads,
} from './sidebarCollapse';
import {
  arrange,
  attention,
  Attention,
  dropPosition,
  FOLD_IDLE_MS,
  needsCount,
  FOCUSES,
  joinLoose,
  EMPTY_SLOTS,
  savedEmptySlots,
  placeEmptyWarps,
  savedFocus,
  saveFocus,
  type SidebarFocus,
} from './sidebarFocus';
import { threadWaitLabel, waitingForLabel } from './ThreadWaits';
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
  needsHumanStore,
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
  movingSubthreads,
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
  SharedClient,
  ThreadDirectory,
  ThreadTitles,
  DecisionBriefs,
  useEscape,
} from './hooks';
import { RecordPane, type LiveSource, type WorkspaceFindHandle } from './RecordPane';
import { RenderFailure } from './RenderFailure';
import { EditorTypography } from './editorTypography';
import { editorFontFamily, useEditorFont } from './editorFont';
import { StatusBar } from './StatusBar';
import { StatusDock } from './StatusDock';
import { useChatgpt, useChatgptOffered } from './ChatgptControls';
import { SetupAddProvider } from './SetupAddProvider';
import type { SheetOpening } from './AddProvider';
import { Welcome, type WelcomeState } from './Welcome';
import { usePresets } from './ProviderSettings';
import { askModelAvailability, useModelAvailability } from './model-availability';
import { ensureModelCatalog, HOST_MODELS, loadedModels } from './model-catalog';
import { needsSetup, ProviderSetup, SetupPrompt } from './SetupPrompt';
import { UpdateDialog, useUpdates } from './UpdateControls';
import { UpdateSuggestion } from './UpdateSuggestion';
import { DebugPanel } from './DebugPanel';
import { showInlineTabStatus, suggestMyNextMessage } from './draftSuggestion';
import { showToast, Toast } from './Toast';
import { Settings } from './Settings';
import type { SettingTarget } from './settingsIndex';
import { AppliedThemeMode } from './AppliedThemeMode';
import { PhonesButton } from './PhonesButton';
import { CustomMenuBar } from './CustomMenuBar';
import { WindowControls, useWindowMaximized } from './WindowControls';
import { WindowResizeEdges } from './WindowResizeEdges';
import { useDetails } from './ThreadHeader';
import { NewThread, runThreadWorkflow } from './NewThread';
import { NewThreadBar, startThreadWith } from './NewThreadBar';
import { SearchBox, SearchPane, type SearchPaneHandle } from './SearchPane';
import { RenameDialog } from './RenameDialog';
import { WarpDialog, type WarpDialogTarget } from './WarpDialog';
import {
  preventSidebarViewRepeat,
  ThemeSidebarBridge,
  ThemeSidebarDivider,
  themeSidebarAttached,
  ThreadList,
  useThemeSidebarWindow,
} from './ThemeSidebarBridge';
import type { ThemeSidebarScope } from './extensions';
import { workRange } from './workLog';
import { threadStyleProperties, warpStyleProperties } from './warpStyle';
import { modelWindow, Palette, retainedWindow, windowChoices, windowProviders } from './Palette';
import { CommandPalette } from './CommandPalette';
import { modelEffort, modelEfforts, threadContextWindow } from './models';
import { holdEffortPreview, releaseEffortPreview, setEffortPreview } from './effortPreview';
import { ContextMenu } from './ContextMenu';
import { ContentContextMenu, type ContentContextMenuHandle } from './ContentContextMenu';
import { movable, newWindowClicks, ThreadMenus, type ThreadMenuExtraAction } from './threadMenu';
import {
  pendingToast,
  type ResumeAllResult,
  resumeAllResult,
  type StopAllResult,
  stopAllPlan,
  stopAllThreads,
} from './stopAll';
import { HistoryButton } from './HistoryButton';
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
  type HostedRequestWait,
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
  type ThreadDetails,
  type Warp,
} from './types';
import { listenHere } from './windowEvents';
import { openNewWindow, SEARCH_QUERY_KEY, SELECTED_KEY, windowStorage } from './windowStorage';

type Menu = {
  id: string;
  x: number;
  y: number;
  warp?: boolean;
  pair?: boolean;
  fromSidebarView?: boolean;
  sidebarVisitKey?: string;
  sidebarScopeRevision?: number;
  extraAction?: ThreadMenuExtraAction;
};

function sameIdSet(a: ReadonlySet<string>, b: ReadonlySet<string>) {
  if (a.size !== b.size) return false;
  for (const id of a) if (!b.has(id)) return false;
  return true;
}

function sameSidebarScope(a: ThemeSidebarScope | null, b: ThemeSidebarScope | null) {
  if (a === b) return true;
  if (!a || !b) return false;
  return (
    a.isAdmitted === b.isAdmitted && sameIdSet(a.threads, b.threads) && sameIdSet(a.warps, b.warps)
  );
}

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
/** Keep the original drop timing until all supported hubs advertise hub_rev. */
const FOLLOW_MS = 100;
/** A pane of a split that has no workspace pane actions to show. */
/** Before the daemon resolves any workspace's repository. */
const noRepoUrls: Record<string, string> = {};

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

function awaitingDraft(intent: Intent) {
  return (
    intent.sentAt === undefined &&
    intent.action.action === 'place_with_undo' &&
    intent.action.placement === 'retired'
  );
}

function canUndo(thread: Thread, hub: readonly string[]) {
  return hub.includes(PLACEMENT_UNDO) && ownerSupports(thread.host, PLACEMENT_UNDO, hub);
}

/** Only a live hello can establish that the first send needs the older daemon fallback. */
function canCheckFirstModel(attach: AttachState, host?: string): boolean | undefined {
  if (attach.state !== 'connected' || attach.data === 'down') return undefined;
  const hub = attach.daemon?.capabilities;
  if (!hub) return undefined;
  // An explicitly empty list, unlike a missing hello, is a legacy daemon.
  if (!host) return hub.includes('model_availability');
  if (!hostReady(hostOf({ host }))) return undefined;
  return hub.includes(HOST_MODELS) && ownerRuns(host, 'model_availability', hub);
}

/** Where a toast about thread `threadId` points: its sidebar row, else the status bar. */
function rowAnchor(threadId: string): HTMLElement | null {
  return (
    [...document.querySelectorAll<HTMLElement>('.thread-row[data-thread]')].find(
      (row) => row.dataset.thread === threadId && row.getClientRects().length > 0,
    ) ?? document.querySelector<HTMLElement>('.status-bar')
  );
}
const EMPTY_QUEUED: QueuedMessage[] = [];
const EMPTY_REQUESTS: OutstandingRequest[] = [];
const EMPTY_HOSTED_REQUESTS: HostedRequestWait[] = [];
const sameHostedWaits = (a: readonly HostedRequestWait[], b: readonly HostedRequestWait[]) =>
  a === b ||
  (a.length === b.length &&
    a.every((x, i) => x.id === b[i].id && x.unreachableSince === b[i].unreachableSince));

/**
 * Fills required provider configuration omitted by a slightly older daemon
 * while preserving absent optional capability fields (such as `chat`,
 * `chatTables`, `titleBar`, `sidebar`, or `signIns`) that Settings uses to hide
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

/** How many places a held Back or Forward button lists. */
const HISTORY_PLACES = 15;
const SIDEBAR_MIN = 200;
const WORKSPACE_MIN = 240;
const PANE_COLLAPSE_DISTANCE = 100;

export function App() {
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
  const [workspaceOnly, setWorkspaceOnly] = useState(false);
  const dismissWelcome = useCallback(async () => {
    await invoke('backend', { method: 'dismiss_welcome', params: {} });
    setWelcome((value) => (value ? { ...value, dismissed: true } : value));
  }, []);
  const [snapshotStore] = useState(() =>
    createSnapshotStore({
      threads: [],
      items: [],
      queued: [],
      activity: {},
      alerts: {},
    }),
  );
  const setState = snapshotStore.set;
  // The latest snapshot, for callbacks and catch-up diffs outside render.
  const stateRef = snapshotStore.ref;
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
      (threadId) => {
        if (!hostsSnapshot().hosts.some((link) => link.synced === false)) return false;
        const named = (thread: Thread) => thread.id === threadId;
        const thread = peerThreadsStore.get().find(named) ?? stateRef.current.threads.find(named);
        return hostOf(thread)?.synced === false;
      },
      (threadId, range) => hostInvoke<TranscriptPage>('transcript_range', { threadId, ...range }),
    ),
  );
  useLayoutEffect(() => followTranscripts(transcripts), [transcripts]);
  useLayoutEffect(() => followTurnsTrim(transcripts), [transcripts]);
  const [warps, setWarps] = useState<Warp[]>([]);
  const [closable, setClosable] = useState<ReadonlySet<string>>(() => new Set());
  /** Groups whose quiet threads the user unfolded, by warp ID, or '' for threads outside any warp. */
  const [unfolded, setUnfolded] = useState<ReadonlySet<string>>(new Set());
  const [emptySlots, setEmptySlots] = useState(savedEmptySlots);
  const acceptedSlots = useRef(emptySlots);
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
  const [collapsedSubthreads, setCollapsedSubthreads] = useState<ReadonlySet<string>>(() =>
    readCollapsedSubthreads(),
  );
  const toggleSubthreads = useCallback((id: string) => {
    setCollapsedSubthreads((current) => {
      const next = toggleSubthreadCollapsed(current, id);
      writeCollapsedSubthreads(next);
      return next;
    });
  }, []);
  const expandSubthreads = useCallback((id: string) => {
    setCollapsedSubthreads((current) => {
      const next = setSubthreadsCollapsed(current, [id], false);
      if (next !== current) writeCollapsedSubthreads(next);
      return next;
    });
  }, []);
  const toggleWarpSubthreadsCollapsed = useCallback(
    (
      branches: readonly ThreadBranch[],
      currentSelected: string,
      excludedIds?: ReadonlySet<string>,
    ) => {
      setCollapsedSubthreads((current) => {
        const next = toggleWarpSubthreads(current, branches, currentSelected, excludedIds);
        if (next !== current) writeCollapsedSubthreads(next);
        return next;
      });
    },
    [],
  );
  const expandAncestors = useCallback(
    (id: string) => {
      const byId = snapshotStore.threadById(stateRef.current);
      setCollapsedSubthreads((current) => {
        const next = expandSubthreadAncestors(current, byId, id);
        if (next !== current) writeCollapsedSubthreads(next);
        return next;
      });
    },
    [snapshotStore, stateRef],
  );
  const [renamingWarp, setRenamingWarp] = useState<{ id: string; value: string }>();
  const [initialized, setInitialized] = useState(false);
  // Whether a bootstrap read the rows and the snapshot: `initialized` is also set when one fails,
  // so the window stops waiting, though it then knows none of the threads.
  const [loaded, setLoaded] = useState(false);
  const attach = useAttachState((next) => {
    if (!themeSidebarAttached(next, selfHostId())) resetSidebarView();
  });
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
    [daemonCapabilities, stateRef],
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
  const [threadDropBus] = useState(createThreadDropBus);
  useEffect(() => () => threadDropBus.dispose(), [threadDropBus]);
  const registerThreadDrop = useCallback(
    (threadId: string, recipient: ThreadDropRecipient) =>
      threadDropBus.register(threadId, recipient),
    [threadDropBus],
  );
  useEffect(() => {
    if (!initialized) return;
    startupTranscript.current?.();
    startupTranscript.current = undefined;
  }, [initialized]);
  const [config, setConfig] = useState<Config>(defaultConfig);
  const foldIdle = config.sidebar?.foldIdle ?? true;
  // The fold weighs how long a thread has sat unused, so it looks again each minute.
  const [foldClock, setFoldClock] = useState(() => Date.now());
  const foldIdleWas = useRef(foldIdle);
  useEffect(() => {
    const reenabled = foldIdle && !foldIdleWas.current;
    foldIdleWas.current = foldIdle;
    if (!foldIdle) return;
    const sync = reenabled ? setTimeout(() => setFoldClock(Date.now()), 0) : undefined;
    const timer = setInterval(() => setFoldClock(Date.now()), 60_000);
    return () => {
      if (sync !== undefined) clearTimeout(sync);
      clearInterval(timer);
    };
  }, [foldIdle]);
  // The All / Needs you switch shows only where Settings turns it on; without it the list shows
  // All. Turned off, it comes back on All, whatever was chosen before.
  const needsTab = config.sidebarTabs?.needsYou ?? false;
  const [chosenFocus, setFocus] = useState<SidebarFocus>(savedFocus);
  const focus: SidebarFocus = needsTab ? chosenFocus : 'all';
  const needsTabWas = useRef(needsTab);
  useEffect(() => {
    const turnedOff = needsTabWas.current && !needsTab;
    needsTabWas.current = needsTab;
    if (!turnedOff) return;
    setFocus('all');
    saveFocus('all');
  }, [needsTab]);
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
      savedThreadLocation(windowStorage.getItem(SELECTED_KEY) ?? ''),
      sessionStorage,
      captureNavigationView,
    ),
  );
  const [splitStore] = useState(() => createSplitStore(windowStorage));
  const [paneNav, setPaneNav] = useState(() => ({
    navigation: navigation.getState(),
    split: splitStore.get(),
  }));
  const navigationState = paneNav.navigation;
  const storedSplit = paneNav.split;
  const entry = navigationState.current;
  const navigationContext = useMemo(() => ({ history: navigation, entry }), [navigation, entry]);
  const location = navigationState.current.location;
  const selected = location.thread ?? '';
  const selectedRef = useRef(selected);
  const windowFocusedRef = useRef(document.hasFocus());
  const [selectionStore] = useState(() =>
    createSidebarSelectionStore({
      selected: navigation.getState().current.location.thread ?? '',
      activity: !!navigation.getState().current.location.destination,
      viewedId: undefined,
      markedUnread: undefined,
    }),
  );
  const atomicSplitNav = useRef(0);
  const withAtomicSplitNavigation = useCallback(
    (run: () => void) => {
      atomicSplitNav.current += 1;
      try {
        run();
      } finally {
        atomicSplitNav.current -= 1;
        if (atomicSplitNav.current === 0) {
          const nextNavigation = navigation.getState();
          const nextSplit = splitStore.get();
          setPaneNav((current) =>
            current.navigation === nextNavigation && current.split === nextSplit
              ? current
              : { navigation: nextNavigation, split: nextSplit },
          );
        }
      }
    },
    [navigation, splitStore],
  );
  useEffect(() => {
    return splitStore.subscribe(() => {
      if (atomicSplitNav.current > 0) return;
      const nextSplit = splitStore.get();
      setPaneNav((current) =>
        current.split === nextSplit ? current : { ...current, split: nextSplit },
      );
    });
  }, [splitStore]);
  // The clicked sidebar row (2 rows re-render), the split's focus, and the
  // panes move in one update: from the frame that highlights a thread, its
  // composer, Stop, and the Thread menu are on screen and take what is
  // typed, pasted, or pressed. A deferred pane would leave the previous
  // thread's composer there, focused, under the new highlight.
  useEffect(() => {
    const sync = () => {
      const next = navigation.getState();
      const loc = next.current.location;
      const nextSelected = loc.thread ?? '';
      const nextActivity = !!loc.destination;
      selectedRef.current = nextSelected;
      windowStorage.setItem(SELECTED_KEY, nextSelected);
      const nextThread = nextSelected
        ? snapshotStore.threadById(stateRef.current).get(nextSelected)
        : undefined;
      const prevSelection = selectionStore.get();
      const nextViewedId =
        windowFocusedRef.current && !nextActivity && nextThread ? nextSelected : undefined;
      selectionStore.set({
        selected: nextSelected,
        activity: nextActivity,
        viewedId: nextViewedId,
        markedUnread:
          nextViewedId === prevSelection.viewedId ? prevSelection.markedUnread : undefined,
      });
      const retired = nextThread?.placement === 'retired';
      atomicSplitNav.current += 1;
      try {
        splitStore.set(followSelection(splitStore.get(), nextSelected, retired));
      } finally {
        atomicSplitNav.current -= 1;
      }
      if (atomicSplitNav.current > 0) return;
      const nextSplit = splitStore.get();
      setPaneNav((current) =>
        current.navigation === next && current.split === nextSplit
          ? current
          : { navigation: next, split: nextSplit },
      );
    };
    sync();
    return navigation.subscribe(sync);
  }, [navigation, selectionStore, snapshotStore, splitStore, stateRef]);
  // Usage analytics: which page, never whose (`usage.ts`).
  useEffect(() => trackViews(navigation), [navigation]);
  useEffect(() => trackForeground(), []);
  // While the setup wizard has the window, Back goes back through its steps: each step offers
  // its way back (`SetupBack`), and there is nothing to go forward to.
  const settingUpNow = useRef(false);
  const setupBack = useRef<(() => void) | undefined>(undefined);
  const [setupHasBack, setSetupHasBack] = useState(false);
  const offerSetupBack = useCallback((back?: () => void) => {
    setupBack.current = back;
    setSetupHasBack(!!back);
  }, []);
  /** The places Back and Forward pass over (`passesOver`), as last rendered. */
  const passedOver = useRef<(place: Location) => boolean>(() => false);
  /**
   * Back or Forward, however it was asked for; false where there was nowhere to go. A dialog that
   * has the window keeps it: what it asks about stays on screen behind it. The place shows before
   * this returns, so a step right after starts from it: what it passes over and the scroll it
   * leaves behind are read off the screen.
   */
  const goHistory = useCallback(
    (direction: NavigationDirection, to?: NavigationEntry) => {
      if (modalOpen()) return false;
      if (!settingUpNow.current)
        return flushSync(() => {
          const went = navigation.go(direction, passedOver.current, to);
          // The menu was opened on the place left behind.
          if (went) setMenu(undefined);
          return went;
        });
      if (direction !== 'back' || !setupBack.current) return false;
      setupBack.current();
      return true;
    },
    [navigation],
  );
  useEffect(() => attachNavigationInputs(window, goHistory, config), [goHistory, config]);
  useEffect(() => attachSwipeEvents(goHistory), [goHistory]);
  // A two-finger sideways swipe goes Back or Forward where the system "Swipe between pages"
  // setting allows it, read again whenever the window comes forward.
  const swipes = useRef(false);
  useEffect(() => {
    const read = () =>
      void Promise.resolve()
        .then(() => invoke<boolean>('swipe_between_pages'))
        .then(
          (allowed) => (swipes.current = allowed),
          (error: unknown) => console.debug('Reading the swipe between pages setting', error),
        );
    read();
    window.addEventListener('focus', read);
    const detach = attachSwipeNavigation(window, goHistory, () => swipes.current);
    // A preview frame's wheel events never reach the window: its isolated world reports the swipe.
    const stopPreviews = onPreviewSwipe((back) => {
      if (swipes.current) goHistory(back ? 'back' : 'forward');
    });
    return () => {
      window.removeEventListener('focus', read);
      detach();
      stopPreviews();
    };
  }, [goHistory]);
  useEffect(() => {
    window.addEventListener('pagehide', navigation.save);
    return () => window.removeEventListener('pagehide', navigation.save);
  }, [navigation]);
  /** New Thread is open, with the host and/or warp preselected for it, if any. */
  const [creating, setCreating] = useState<false | { host?: string; warp?: string }>(false);
  // The Import sessions dialog.
  const [importing, setImporting] = useState(false);
  const [warpDialog, setWarpDialog] = useState<WarpDialogTarget>();
  /** A thread renamed from where its row is not on screen. */
  const [renameDialog, setRenameDialog] = useState<Thread>();
  const [renaming, setRenaming] = useState<{ id: string; value: string }>();
  const [sleeping, setSleeping] = useState<Thread>();
  const [killing, setKilling] = useState<string>();
  const selectKillThread = useCallback(
    (s: Snapshot) => (killing ? snapshotStore.threadById(s).get(killing) : undefined),
    [snapshotStore, killing],
  );
  const killThread = useSnapshot(snapshotStore, selectKillThread);
  const [deleting, setDeleting] = useState<string>();
  const selectDeleteThread = useCallback(
    (s: Snapshot) => (deleting ? snapshotStore.threadById(s).get(deleting) : undefined),
    [snapshotStore, deleting],
  );
  const deleteThread = useSnapshot(snapshotStore, selectDeleteThread);
  /** A thread move awaiting the user's confirmation. */
  const [confirmingMove, setConfirmingMove] = useState<{
    /** Which confirmation this is: a later move replaces it, and nothing of this one closes that. */
    key: number;
    thread: Thread;
    departure: Departure;
    subthreads: Thread[];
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
  const selectWorkspaceThread = useCallback(
    (s: Snapshot) =>
      changingWorkspace ? snapshotStore.threadById(s).get(changingWorkspace) : undefined,
    [snapshotStore, changingWorkspace],
  );
  const workspaceThread = useSnapshot(snapshotStore, selectWorkspaceThread);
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
  const [modelAnchor, setModelAnchor] = useState<DOMRect>();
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
  const [query, setQuery] = useState(() => windowStorage.getItem(SEARCH_QUERY_KEY) ?? '');
  useEffect(() => {
    windowStorage.setItem(SEARCH_QUERY_KEY, query);
  }, [query]);
  const searchBox = useRef<HTMLInputElement>(null);
  const searchPane = useRef<SearchPaneHandle>(null);
  const searching = !!query.trim();
  const warpFilter = location.warpFilter;
  const statusEvent = location.statusEvent;
  const [revealRequest, setRevealRequest] = useState(0);
  // Back or Forward to another place in the conversations opens the chat where it was read there.
  // One to or from a document beside the same chat leaves the chat where it is, and so does one
  // to a chat already on screen in the other half of a split.
  const chatPlace = [
    location.destination,
    selected,
    location.item,
    location.need,
    location.latest,
  ].join(' ');
  const readThere = navigationState.current.view?.chat;
  // What the place itself shows, a need or an item found, is shown again.
  const readAt = location.need || readThere === 'item' ? undefined : readThere;
  /** The threads whose chats the last render showed, each with its place. */
  const [chatsShown, setChatsShown] = useState<Readonly<Record<string, string>>>({});
  const [arrived, setArrived] = useState<{
    place: string;
    thread: string;
    count: number;
    request: number;
    openAt?: PaneReveal['openAt'];
    /** The chat was on screen already. */
    stays?: boolean;
  }>({ place: chatPlace, thread: selected, count: 0, request: revealRequest, openAt: readAt });
  const here =
    arrived.place === chatPlace
      ? arrived
      : {
          place: chatPlace,
          thread: selected,
          count: arrived.count + 1,
          request: revealRequest,
          openAt: readAt,
          stays:
            !location.need &&
            readThere !== undefined &&
            arrived.thread !== selected &&
            chatsShown[selected] === chatPlace,
        };
  if (here !== arrived) setArrived(here);
  const stepped = here.request === revealRequest;
  const reveal: PaneReveal | undefined =
    location.destination || (stepped && here.stays)
      ? undefined
      : stepped && here.openAt !== undefined
        ? { threadId: selected, openAt: here.openAt, nonce: `back:${here.count}` }
        : location.item || location.need || location.latest
          ? {
              threadId: selected,
              itemId: location.item,
              needId: location.need,
              nonce: `${location.item ?? ''}:${location.need ?? ''}:${location.latest ?? false}:${revealRequest}:${here.count}`,
            }
          : undefined;
  const [fullScreen, setFullScreen] = useState<FullScreen>('none');
  const [widths, setWidths] = useState({
    left: Math.max(SIDEBAR_MIN, Number(windowStorage.getItem('river-pilot-left')) || 260),
    right: Math.max(WORKSPACE_MIN, Number(windowStorage.getItem('river-pilot-right')) || 420),
  });
  const [leftPane, setLeftPane] = useState(
    () => windowStorage.getItem('river-pilot-pane-left') !== 'hidden',
  );
  // The workspace pane shows or hides for every thread at once, or per thread where Settings
  // says so; see `createWorkspacePaneStore`.
  const [workspacePanes] = useState(() =>
    createWorkspacePaneStore(
      windowStorage,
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
  // Another thread's pane is a new one, which knows nothing of a slide under way.
  useLayoutEffect(() => {
    settleLayoutMotion();
  }, [layout, selected]);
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
  const selectSelectedThread = useCallback(
    (s: Snapshot) => (selected ? snapshotStore.threadById(s).get(selected) : undefined),
    [snapshotStore, selected],
  );
  const thread = useSnapshot(snapshotStore, selectSelectedThread);
  const hasThreads = useSnapshot(snapshotStore, selectHasThreads);
  const workspaceRequired =
    initialized && !thread && !config.defaultWorkspace && (!hasThreads || !welcome?.dismissed);
  // A host that already completed Connect may still need a local working folder.
  if (workspaceRequired && welcome?.dismissed && !workspaceOnly) setWorkspaceOnly(true);
  // The setup wizard fills the window until a real thread exists to show in the list.
  const welcomeThreadId = welcome?.threadId;
  const selectHasReachableThreads = useCallback(
    (s: Snapshot) => s.threads.some((each) => !each.deleted && each.id !== welcomeThreadId),
    [welcomeThreadId],
  );
  const hasReachableThreads = useSnapshot(snapshotStore, selectHasReachableThreads);
  const settingUp =
    workspaceRequired ||
    (initialized &&
      !destination &&
      !thread &&
      (workspaceOnly || (!!welcome && !welcome.dismissed)));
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
  const chatWasFront = !location.document || !!navigationState.current.view?.chatFront;
  const [chatFront, setChatFront] = useState(chatWasFront);
  const [chatFrontIn, setChatFrontIn] = useState(selected);
  if (chatFrontIn !== selected) {
    setChatFrontIn(selected);
    setChatFront(chatWasFront);
  }
  // Going to a place in the conversation shows it: the sheet over it closes, and the chat
  // comes in front of the pane's tabs where they are in its place.
  const [revealShown, setRevealShown] = useState(reveal?.nonce);
  if (revealShown !== reveal?.nonce) {
    setRevealShown(reveal?.nonce);
    if (reveal) {
      // A step back to a place with a document in front has it in front again.
      const known = navigationState.current.view?.chatFront !== undefined;
      const shows = !(stepped && known) || chatWasFront;
      if (shows) closeSheet();
      setChatFront(shows);
    }
  }
  /** A tab of the pane is in front of the chat, in the chat's place. */
  const chatCovered = tabsUp && !chatFront;
  /**
   * Brings the chat in front of the pane's tabs where they are in its place. The chat is a
   * place of its own in history, so it is still in front after a reload or a change of thread.
   */
  const showChat = useCallback(() => {
    const active = document.activeElement;
    const focusInPane =
      !!active?.closest('.document-pane') || (chatCovered && (!active || active === document.body));
    setSurface('chat');
    setChatFront(true);
    const current = navigation.getState().current.location;
    if (current.destination || current.document)
      navigation.navigate({ ...current, destination: undefined, document: undefined });
    if (focusInPane) {
      requestAnimationFrame(() => {
        if (hasOpenDialog()) return;
        const now = document.activeElement;
        if (!now || now === document.body || now.closest('.document-pane')) {
          const composer = focusedComposer();
          if (composer) composer.focus();
          else if (now instanceof HTMLElement && now.closest('.document-pane')) now.blur();
        }
      });
    }
  }, [navigation, setSurface, chatCovered]);
  const rightVisible = rightColumn || sheet === 'workspace' || chatCovered;
  /** How many tabs the open thread's pane has. */
  const [paneTabs, setPaneTabs] = useState(0);
  /** `keyboard` is whether a key asked, which moves focus into a sheet it opens. */
  const togglePane = useCallback(
    (side: 'left' | 'right', keyboard = false) => {
      if (side === 'left') {
        if (layout !== 'narrow') {
          setLeftPane(!leftPane);
          windowStorage.setItem('river-pilot-pane-left', leftPane ? 'hidden' : 'shown');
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
    (threadId: string, keyboard = false) => {
      if (
        !document.activeElement?.closest(
          '.conversation textarea, .conversation input, .conversation [contenteditable]:not([contenteditable="false"])',
        )
      )
        setSurface('workspace');
      if (paneStored) {
        const open = () => {
          workspacePanes.set(threadId, true);
          // A document opened in the thread on screen comes in front of the chat.
          if (threadId === selected) setChatFront(false);
        };
        if (keyboard && !takeover) moving(open);
        else open();
      } else showSheet('workspace', threadId, keyboard);
    },
    [paneStored, showSheet, workspacePanes, selected, setSurface, takeover],
  );
  /** Collapses the current thread's workspace pane (column or sheet) and restores focus if it was inside. */
  const hideWorkspace = useCallback(() => {
    const active = document.activeElement;
    const focusInPane = !!active?.closest('.document-pane') || !active || active === document.body;
    setSurface('chat');
    if (paneStored) {
      moving(() => workspacePanes.set(selected, false));
    } else if (sheet === 'workspace') {
      closeSheet('workspace');
    }
    if (paneStored && focusInPane) {
      requestAnimationFrame(() => {
        if (hasOpenDialog()) return;
        const now = document.activeElement;
        if (!now || now === document.body || now.closest('.document-pane')) {
          const composer = focusedComposer();
          if (composer) composer.focus();
          else if (now instanceof HTMLElement && now.closest('.document-pane')) now.blur();
        }
      });
    }
  }, [paneStored, workspacePanes, selected, sheet, closeSheet, setSurface]);
  const needsHuman = useSnapshot(snapshotStore, selectNeedsHuman);
  useEffect(() => {
    needsHumanStore.set(needsHuman ?? []);
  }, [needsHuman]);
  useEffect(() => () => needsHumanStore.set([]), []);
  const repoUrls = useSnapshot(snapshotStore, selectRepoUrls);
  const activeNeeds = openNeeds(needsHuman ?? []).length;
  // The thread that acts for the user: the sidebar's first icon opens it.
  const [selectChiefInfoFn] = useState(createChiefInfoSelector);
  const chief = useSnapshot(snapshotStore, selectChiefInfoFn);
  const briefs = useMemo(
    () =>
      new Map(
        // By the question a decision put in the transcript: a notify_user
        // decision's own item is the message that declared it.
        (needsHuman ?? []).flatMap((need) => {
          const asked = need.question?.id ?? need.itemId;
          // As shown everywhere else: without citation markers, so a recommendation matches its option.
          const shown = shownNeed(need);
          return !need.dismissed && asked && need.declaredKind === 'decision'
            ? [[asked, shown] as const]
            : [];
        }),
      ),
    [needsHuman],
  );
  const structuralThreads = useSnapshot(
    snapshotStore,
    selectStructuralThreads,
    sameStructuralThreads,
  );
  const warpDirectory = useWarpDirectory(structuralThreads, warps);
  // The devices this daemon's agents act on now, for the Simulator pane to say so; its own host
  // id is read as a value of its own, so no other change of the hosts renders this.
  const selfHost = useSyncExternalStore(subscribeHosts, selfHostId);
  const selectAgentSimulators = useCallback(
    (s: Snapshot) => agentSimulatorDevices(s.items, s.threads, selfHost),
    [selfHost],
  );
  const agentSimulators = useSnapshot(snapshotStore, selectAgentSimulators);
  const selectAgentSimulatorCalls = useCallback(
    (s: Snapshot) => agentSimulatorActivity(s.items, s.threads, selfHost),
    [selfHost],
  );
  const agentSimulatorCalls = useSnapshot(snapshotStore, selectAgentSimulatorCalls);
  const [resolvedControls, setResolvedControls] = useState<ReadonlySet<string>>(() => new Set());
  const allHeldAnswers = useAllHeldAnswers();
  // A split shows only while it holds the selection and both its threads
  // are known; until then the focused thread shows on its own.
  const splitHere =
    storedSplit && thread && storedSplit[storedSplit.focus] === thread.id ? storedSplit : undefined;
  const sideTargetId = splitHere ? splitHere[otherSide(splitHere.focus)] : undefined;
  const selectSideThread = useCallback(
    (s: Snapshot) => (sideTargetId ? snapshotStore.threadById(s).get(sideTargetId) : undefined),
    [snapshotStore, sideTargetId],
  );
  const sideThread = useSnapshot(snapshotStore, selectSideThread);
  const split = sideThread ? splitHere : undefined;
  const sideId = split ? sideThread?.id : undefined;
  const [keptReveals, setKeptReveals] = useState<Readonly<Record<string, PaneReveal>>>({});
  // A page takes the chats' place.
  const chats = location.destination ? [] : [thread?.id, sideId].filter((id): id is string => !!id);
  const places = Object.fromEntries(
    chats.map((id) => [id, id === selected ? chatPlace : (chatsShown[id] ?? '')]),
  );
  if (JSON.stringify(places) !== JSON.stringify(chatsShown)) setChatsShown(places);
  const reveals = keepReveals(keptReveals, reveal, chats);
  if (reveals !== keptReveals) setKeptReveals(reveals);
  const fail = useCallback((error: unknown) => reportUnscoped(error), []);
  const presets = usePresets(fail);
  const chatgptOffered = useChatgptOffered(presets) === true;
  const chatgpt = useChatgpt(chatgptOffered);
  // "Add provider" over the setup wizard, with no Settings under it.
  // "Add provider" over the setup wizard, and what the wizard opened it on.
  const [addingProvider, setAddingProvider] = useState<SheetOpening | null>(null);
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
  const sharedClient = Boolean(attach.clientOnly || updates.status?.clientOnly);
  const providerSetup = useMemo(
    () => ({
      needed: setupNeeded,
      open: () => setSetupAway(false),
      openBilling: sharedClient
        ? undefined
        : (providerId: string) => setSettings({ page: 'endpoints', providerId }),
    }),
    [setupNeeded, sharedClient],
  );
  const setUpWelcome = useCallback(async (patch: Record<string, unknown>) => {
    await act({ action: 'set_config', patch });
  }, []);
  // The host's word on usage analytics, for the first-launch card: shared
  // with the switch in Settings → Privacy, so a choice made there hides it.
  const usageShown = useUsageState();
  const answerUsage = useCallback(
    async (usage: boolean) => {
      try {
        await answerUsagePrompt(usage);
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
  // A key pressed in an HTML preview or built-in browser tab, which the host hears (`frame_keys.rs`).
  const forwardFrameKey = useEffectEvent(
    (event: KeyboardEvent, context?: { fromBrowser: boolean }) =>
      pressed(config, 'go_to_tab', event) ||
      pressed(config, 'previous_tab', event) ||
      pressed(config, 'next_tab', event) ||
      pressed(config, 'focus_left_pane', event) ||
      pressed(config, 'focus_right_pane', event) ||
      keyboardNavigationDirection(event, config) !== undefined ||
      (!context?.fromBrowser &&
        (pressed(config, 'find_in_chat', event) ||
          (hasCustomHeader() && isDisplacedMenuShortcut(config, event)))),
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
  // The regular sidebar stays usable on cached rows during a reload. An
  // alternate sidebar view waits for the replacement snapshot, rows and live tail.
  const [sidebarViewReady, setSidebarViewReady] = useState(false);
  // An event gap can arrive even while the tail is registering. Neither
  // that tail nor an old views reply confirms the missed board updates.
  const [sidebarSnapshotReady, setSidebarSnapshotReady] = useState(true);
  const [sidebarViewsReady, setSidebarViewsReady] = useState(true);
  const {
    extension: sidebarExtension,
    activeRoute: sidebarRoute,
    visitKey: sidebarVisitKey,
    room: sidebarRoom,
    open: openSidebarView,
    reset: resetSidebarView,
    dismiss: dismissSidebarView,
    current: currentSidebarView,
    enter: enterSidebarRoom,
    back: leaveSidebarRoom,
    close: closeSidebarView,
  } = useThemeSidebarWindow(
    sidebarViewReady &&
      sidebarSnapshotReady &&
      sidebarViewsReady &&
      initialized &&
      loaded &&
      !workspaceRequired &&
      !setupHidesList &&
      !sharedClient &&
      !config.sharedDaemon?.enabled,
    selfHost,
    attach,
    session,
    leftVisible,
    warps,
  );
  const showingSidebarView = Boolean(sidebarRoute && sidebarExtension);
  const [sidebarViewWidth, setSidebarViewWidth] = useState<number | undefined>(undefined);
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
  }, [selectedThreadId, selectionPending, session, fail, stateRef]);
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
    [transcripts, setState, stateRef],
  );
  /** Threads with an edit sent `UNCONFIRMED_MS` ago or more that has not settled. */
  const [unconfirmed, setUnconfirmed] = useState<ReadonlySet<string>>(() => new Set());
  /** Threads with an edit their host has not answered at all. */
  const [unanswered, setUnanswered] = useState<ReadonlySet<string>>(() => new Set());
  /** Created threads whose create answer a dropped link lost (`uncertainCreates`), for the Discard item. */
  const [lostCreates, setLostCreates] = useState<ReadonlySet<string>>(() => new Set());
  /** Flags optimistically enabled on each thread while `set_flag` still waits for daemon confirmation. */
  const [pendingFlags, setPendingFlags] = useState<ReadonlyMap<string, ReadonlySet<string>>>(
    () => new Map(),
  );
  /** Edits whose wait past `UNCONFIRMED_MS` the window has already shown in a toast. */
  const announcedIntents = useRef<Set<string>>(new Set());
  const markUnconfirmed = useRef(() => {
    const lost = new Set(uncertainCreates.current.keys());
    const due = Date.now() - UNCONFIRMED_MS;
    const ids = unconfirmedThreads(pendingIntents.current.values(), due);
    for (const id of announcedIntents.current)
      if (!pendingIntents.current.has(id)) announcedIntents.current.delete(id);
    for (const intent of newlyUnconfirmed(
      pendingIntents.current.values(),
      due,
      announcedIntents.current,
    )) {
      announcedIntents.current.add(intent.id);
      const thread = stateRef.current.threads.find((entry) => entry.id === intent.threadId);
      if (intent.action.action !== 'place_with_undo' && intent.action.action !== 'undo_placement')
        showToast(pendingNote(intent.action, hostName(thread)), rowAnchor(intent.threadId));
    }
    for (const id of lost) ids.add(id);
    const unchanged = (next: Set<string>) => (current: ReadonlySet<string>) =>
      current.size === next.size && [...next].every((id) => current.has(id)) ? current : next;
    setUnconfirmed(unchanged(ids));
    setUnanswered(
      unchanged(unansweredThreads(pendingIntents.current.values(), due, Date.now() - 3_000)),
    );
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
  /** Confirmed split drops whose partner still needs to be placed. */
  const pendingFollows = useRef(new Map<string, Intent>());
  const pumpingFollows = useRef<Set<string>>(new Set());
  const parkedFollows = useRef(new Map<string, { epoch: number; intent: Intent }>());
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
  const parkedIntents = useRef(new Map<string, { sent: string; intent: Intent }>());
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
  // Project the same pending moves as the thread rows. A refusal removes its
  // projection, exposing the previous pending order or the last accepted one.
  const projectSlots = useCallback(() => {
    let blocks;
    for (const { slotChange } of intentQueue.current) {
      if (!slotChange) continue;
      blocks = applySlotChange(blocks ?? slotChange.base, slotChange);
      if (slotChange.later) blocks = slotChange.later.reduce(applySlotChange, blocks);
    }
    setEmptySlots(blocks ? blockSlots(blocks) : acceptedSlots.current);
  }, []);
  // Don't replay a retirement after a window restart if the draft check
  // hadn't passed yet. Once sent, replay only the original command.
  const persistQueue = useCallback(() => {
    projectSlots();
    saveDeferred(
      windowStorage,
      'hub',
      intentQueue.current.filter((intent) => !awaitingDraft(intent)),
    );
    // Only this window may finish a confirmed drop. Older versions replay
    // every local-storage edit, and a later session may have moved the partner.
    saveDeferred(sessionStorage, 'hub', [...pendingFollows.current.values()]);
  }, [projectSlots]);
  /** Shows the host's row of `id` with the edits still pending laid over it. */
  const showHost = useCallback(
    (id: string) => {
      setState((current) => showingHost(current, hostThreads.current, pendingIntents.current, id));
    },
    [setState],
  );
  /**
   * Owns the window's own waits for threads being created (the edit queue,
   * actions asked from menus, copies): they end with the window.
   */
  const windowWaits = useWaitOwner();
  const placementAnswers = useRef(new Map<string, (result: PlacementResult) => void>());
  const movePartner =
    useRef<(follow: NonNullable<Intent['follow']>, order: Thread[]) => void>(null);
  const rememberEmpty = useCallback(
    (change: NonNullable<Intent['slotChange']>, accepted = true) => {
      const slots = settleSlots(intentQueue.current, change, accepted);
      const owner = intentQueue.current.find((edit) => edit.slotChange === change);
      if (owner) delete owner.slotChange;
      acceptedSlots.current = slots;
      localStorage.setItem(EMPTY_SLOTS, JSON.stringify(slots));
      persistQueue();
    },
    [persistQueue],
  );
  const pumpIntents = useCallback(() => {
    const answer = (intent: Intent, result: PlacementResult) => {
      placementAnswers.current.get(intent.id)?.(result);
      placementAnswers.current.delete(intent.id);
    };
    const removeIntent = (intent: Intent) => {
      if (intent.slotChange?.later?.length) rememberEmpty(intent.slotChange, false);
      intentQueue.current = intentQueue.current.filter((entry) => entry.id !== intent.id);
    };
    const rejectPlacement = (intent: Intent) => {
      pendingIntents.current.delete(intent.id);
      setState((current) => refuse(current, hostThreads.current, pendingIntents.current, intent));
      markUnconfirmed.current();
      answer(intent, 'refused');
    };
    const pumpFollows = () => {
      for (const [partnerId, intent] of [...pendingFollows.current]) {
        if (pumpingFollows.current.has(partnerId)) continue;
        // A reconnect can change which hub version handles the second step.
        if (attachRef.current.state !== 'connected') continue;
        if (!capabilities.current.includes('hub_rev')) {
          pendingFollows.current.delete(partnerId);
          parkedFollows.current.delete(partnerId);
          persistQueue();
          continue;
        }
        // An earlier move of the partner can already be in the snapshot.
        // Wait for its answer to tell us which revision belongs to it.
        if (
          intentQueue.current.some(
            (edit) => edit.threadId === partnerId && touchedFields(edit.action).includes('warp'),
          )
        )
          continue;
        const parked = parkedFollows.current.get(partnerId);
        if (parked !== undefined) {
          if (parked.epoch === linkEpoch() && parked.intent === intent) continue;
          parkedFollows.current.delete(partnerId);
        }
        pumpingFollows.current.add(partnerId);
        void pumpFollow(partnerId, intent).finally(() => {
          pumpingFollows.current.delete(partnerId);
          if (pendingFollows.current.has(partnerId) && !parkedFollows.current.has(partnerId))
            pumpFollows();
        });
      }
    };
    const threads = new Set(intentQueue.current.map((intent) => intent.threadId));
    for (const threadId of threads) {
      if (pumping.current.has(threadId)) continue;
      const parked = parkedIntents.current.get(threadId);
      if (parked !== undefined) {
        // Parked by a "may have run" answer: nothing has changed since.
        if (parked.sent === changesOf(threadId) && !expiredPlacement(parked.intent, Date.now()))
          continue;
        parkedIntents.current.delete(threadId);
      }
      pumping.current.add(threadId);
      void pumpThread(threadId).finally(() => pumping.current.delete(threadId));
    }
    pumpFollows();
    function recordPartnerMove(intent: Intent) {
      if (!touchedFields(intent.action).includes('warp') || intent.hubRev === undefined) return;
      for (const { follow } of intentQueue.current)
        if (follow?.id === intent.threadId)
          follow.from.hubRev = Math.max(follow.from.hubRev ?? 0, intent.hubRev);
      const confirmed = pendingFollows.current.get(intent.threadId)?.follow;
      if (confirmed) confirmed.from.hubRev = Math.max(confirmed.from.hubRev ?? 0, intent.hubRev);
    }
    async function pumpFollow(partnerId: string, intent: Intent) {
      // Local rows and peer events arrive separately. Only a post-move
      // snapshot gives both in the same order.
      const epoch = linkEpoch();
      const snapshot = await invoke<Snapshot>('snapshot').catch((error: unknown) => {
        if (!isLinkError(error)) void report(error);
      });
      // A later drag of the partner can cancel or supersede this one during the read.
      if (pendingFollows.current.get(partnerId) !== intent || !intent.follow) return;
      if (linkEpoch() !== epoch) return;
      if (!snapshot) {
        parkedFollows.current.set(partnerId, { epoch, intent });
        return;
      }
      pendingFollows.current.delete(partnerId);
      parkedFollows.current.delete(partnerId);
      persistQueue();
      movePartner.current?.(intent.follow, snapshot.threads);
    }
    async function pumpThread(threadId: string) {
      for (;;) {
        const intent = intentQueue.current.find((entry) => entry.threadId === threadId);
        if (!intent) {
          parkedIntents.current.delete(threadId);
          threadEdits.current.delete(threadId);
          return;
        }
        // The owner checks command age before looking up a receipt. Once
        // expired, stop replaying and show the host row without guessing
        // whether the gesture committed or sending a replacement mutation.
        if (expiredPlacement(intent, Date.now())) {
          removeIntent(intent);
          persistQueue();
          pendingIntents.current.delete(intent.id);
          showHost(threadId);
          markUnconfirmed.current();
          answer(intent, 'expired');
          continue;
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
          answer(intent, 'refused');
          pendingIntents.current.delete(intent.id);
          if (intent.action.action === 'set_flag') {
            failFlagChange(
              intent.threadId,
              intent.id,
              intent.action.enabled,
              new Error('Thread was not created'),
            );
          }
          removeIntent(intent);
          persistQueue();
          if (pendingFollows.current.has(intent.threadId)) pumpFollows();
          markUnconfirmed.current();
          continue;
        }
        // The row already moved. Only sending the retirement waits for
        // this thread's last draft save, never an unrelated thread's edit.
        if (awaitingDraft(intent)) {
          try {
            await flushDrafts(threadId);
            refuseUnsavedClose(threadId);
          } catch (error) {
            void report(error);
            rejectPlacement(intent);
            removeIntent(intent);
            persistQueue();
            continue;
          }
          intent.sentAt = Date.now();
          persistQueue();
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
        const reversible =
          intent.action.action === 'undo_placement' || intent.action.action === 'place_with_undo';
        const park = () => {
          if (changesOf(threadId) !== sent) resend = true;
          else {
            parkedIntents.current.set(threadId, { sent, intent });
            stop = true;
          }
        };
        await act(intent.action, commandOf(intent)).then(
          (reply) => {
            if (reversible) {
              const receipt = placementReceipt(threadId, reply);
              if (receipt === 'unknown') return park();
              if (receipt === 'refused') return rejectPlacement(intent);
            }
            // The answer can beat the owner's row: the edit stays shown until
            // a row that includes it arrives.
            receiveAnswer(hostThreads.current, pendingIntents.current, intent, reply);
            if (intent.moveOrder)
              setState((current) =>
                settledMoveOrder(current, hostThreads.current, pendingIntents.current, intent),
              );
            if (intent.slotChange) rememberEmpty(intent.slotChange);
            if (intent.action.action === 'set_model')
              clearFirstRoute(threadId, intent.action.model);
            if (intent.follow) {
              intent.moveConfirmed = true;
              pendingFollows.current.set(intent.follow.id, intent);
            }
            if (intent.action.action === 'set_flag') {
              confirmFlagChange(intent.threadId, intent.id);
            }
            if (
              isRepeated(reply) ||
              (reversible && intent.rev !== undefined && !pendingIntents.current.has(intent.id))
            )
              showHost(threadId);
            markUnconfirmed.current();
          },
          (error: unknown) => {
            if (reversible) {
              void report(error);
              return park();
            }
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
              if (!windowDoes('parks_may_have_run')) resend = true;
              else park();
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
            showToast(refusalNote(intent.action, error), rowAnchor(intent.threadId));
          },
        );
        if (stop) return;
        if (resend) continue;
        removeIntent(intent);
        recordPartnerMove(intent);
        persistQueue();
        if (intent.moveConfirmed || pendingFollows.current.has(intent.threadId)) pumpFollows();
        // Let this pump release the thread before a waiting Undo queues
        // its own edit, even on an immediately repeated receipt.
        if (placementAnswers.current.has(intent.id)) queueMicrotask(() => answer(intent, 'done'));
      }
    }
  }, [showHost, windowWaits, setState, stateRef, rememberEmpty, persistQueue]);
  useEffect(() => {
    const timer = setInterval(() => {
      markUnconfirmed.current();
      // A parked command can age out even without another link event.
      const now = Date.now();
      for (const { intent } of parkedIntents.current.values()) {
        if (expiredPlacement(intent, now)) return pumpIntents();
      }
    }, 1_000);
    return () => clearInterval(timer);
  }, [pumpIntents]);
  // A later move of the partner wins, even while the drop awaits a host reply.
  const cancelFollow = useCallback((id: string) => {
    for (const queued of intentQueue.current) if (queued.follow?.id === id) delete queued.follow;
    const confirmed = pendingFollows.current.get(id);
    if (confirmed) {
      delete confirmed.follow;
      pendingFollows.current.delete(id);
      parkedFollows.current.delete(id);
    }
  }, []);
  /** `shown` with the threads hidden while they close, which the host still orders. */
  const dropShown = useCallback(
    (shown: Thread[]) => {
      const hidden = orderedWhileClosing(
        closing.current,
        closedThreads.current,
        hostThreads.current,
        isLocal,
      );
      if (!hidden.length) return shown;
      const threads = dropThreads(shown, hidden);
      const moves = [...pendingIntents.current.values()].filter((edit) => edit.moveOrder);
      return moves.length
        ? reapplyPending({ ...stateRef.current, threads }, moves).threads
        : threads;
    },
    [stateRef],
  );
  const commit = useCallback(
    (
      action: Action,
      options?: {
        onAnswer?: (result: PlacementResult) => void;
        follow?: Intent['follow'];
        slotChange?: Intent['slotChange'];
      },
    ) => {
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
        follow: options?.follow,
        slotChange: options?.slotChange,
        at: Date.now(),
        before: baseBefore(
          stateRef.current.threads.find((thread) => thread.id === action.id),
          action,
          [...pendingIntents.current.values()].filter((entry) => entry.threadId === action.id),
        ),
      };
      if (action.action === 'place_with_undo' || action.action === 'undo_placement') {
        // The hub forwards this command to the owner, including on replay.
        intent.command = true;
        if (options?.onAnswer) placementAnswers.current.set(intent.id, options.onAnswer);
      }
      if (touchedFields(action).some((key) => key === 'warp' || key === 'placement'))
        cancelFollow(action.id);
      if (intent.follow) {
        const { id, from } = intent.follow;
        cancelFollow(id);
        for (const edit of pendingIntents.current.values())
          if (edit.threadId === id && edit.hubRev !== undefined)
            from.hubRev = Math.max(from.hubRev ?? 0, edit.hubRev);
      }
      pendingIntents.current.set(intent.id, intent);
      if (action.action === 'set_flag') {
        beginFlagChange(intent.threadId, intent.id);
        markUnconfirmed.current();
      }
      if (action.action === 'move_thread') {
        const current = stateRef.current;
        setState(
          applyQueuedMove(
            { ...current, threads: dropShown(current.threads) },
            pendingIntents.current,
            intent,
            closing.current,
          ),
        );
      } else setState((current) => applyIntent(current, action));
      if (intent.slotChange) rebaseSlots(intentQueue.current, intent.slotChange);
      intentQueue.current.push(intent);
      persistQueue();
      // A new edit of the thread is a change for an edit of it parked ahead.
      threadEdits.current.set(action.id, (threadEdits.current.get(action.id) ?? 0) + 1);
      pumpIntents();
    },
    [cancelFollow, fail, pumpIntents, windowWaits, setState, stateRef, persistQueue, dropShown],
  );
  /** Takes on edits another window had no answer to as it closed, as if made here. */
  const adoptIntents = useEffectEvent((left: Intent[]) => {
    const known = new Set(intentQueue.current.map((intent) => intent.id));
    const added = left.filter((intent) => !known.has(intent.id));
    if (!added.length) return;
    for (const intent of added) {
      pendingIntents.current.set(intent.id, intent);
      if (intent.action.action === 'set_flag') beginFlagChange(intent.threadId, intent.id);
      threadEdits.current.set(intent.threadId, (threadEdits.current.get(intent.threadId) ?? 0) + 1);
    }
    intentQueue.current.push(...added);
    persistQueue();
    setState((current) => reapplyPending(current, added));
    markUnconfirmed.current();
    pumpIntents();
  });
  useEffect(() => {
    if (!initialized) return;
    const listener = listenHere<{ ask: number; left: string }>(
      'river-pilot-adopt-edits',
      ({ payload: { ask, left } }) => {
        adoptIntents(loadDeferred({ getItem: () => left }, 'hub'));
        void invoke('window_saved', { ask }).catch(reportUnscoped);
      },
    );
    return () => {
      void listener.then((stop) => stop());
    };
  }, [initialized]);
  // Intents that could not reach this host last time this window was open.
  useEffect(() => {
    if (!initialized) return;
    intentQueue.current = [...loadDeferred(windowStorage, 'hub'), ...intentQueue.current];
    projectSlots();
    for (const intent of loadDeferred(sessionStorage, 'hub'))
      if (intent.moveConfirmed && intent.follow && !pendingFollows.current.has(intent.follow.id))
        pendingFollows.current.set(intent.follow.id, intent);
    for (const intent of intentQueue.current) {
      pendingIntents.current.set(intent.id, intent);
      if (intent.action.action === 'set_flag') beginFlagChange(intent.threadId, intent.id);
    }
    markUnconfirmed.current();
  }, [initialized, projectSlots]);
  const [windowFocused, setWindowFocused] = useState(() => document.hasFocus());
  useEffect(() => {
    const focus = () => {
      windowFocusedRef.current = true;
      setWindowFocused(true);
    };
    const blur = () => {
      windowFocusedRef.current = false;
      setWindowFocused(false);
    };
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
  useLayoutEffect(() => {
    windowFocusedRef.current = windowFocused;
    const currentLoc = navigation.getState().current.location;
    if ((currentLoc.thread ?? '') !== selected || !!currentLoc.destination !== activity) return;
    selectionStore.set({ selected, activity, viewedId, markedUnread });
  }, [navigation, selectionStore, windowFocused, selected, activity, viewedId, markedUnread]);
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
      const views = await invoke<{
        outstandingRequests: OutstandingRequest[];
        hostedRequests?: HostedRequestWait[];
        closable: string[];
      }>('views');
      if (request !== viewsRequest.current) return;
      setState((current) => ({
        ...current,
        outstandingRequests: views.outstandingRequests,
        hostedRequests: views.hostedRequests ?? EMPTY_HOSTED_REQUESTS,
      }));
      const next = new Set(views.closable);
      // At once, not at the next render: a change that arrives before it
      // must be weighed against what was just read.
      closableNow.current = next;
      setClosable(next);
      setSidebarViewsReady(true);
    } catch (error) {
      if (!isLinkError(error)) fail(error);
    } finally {
      viewsReading.current -= 1;
    }
  }, [fail, setState]);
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
  useEffect(() => {
    if (!initialized) return;
    let alive = true;
    const refresh = () => {
      if (alive) void loadViews();
    };
    const stop = listen('river-pilot-team-shares-changed', refresh);
    void stop.then(refresh);
    return () => {
      alive = false;
      void stop.then((unlisten) => unlisten());
    };
  }, [initialized, loadViews]);
  // The Dock badge is the Inbox count: questions and approvals waiting on the user.
  const waiting = inboxCounts(needsHuman).waiting;
  useEffect(() => {
    if (initialized) void invoke('attach_badge', { count: waiting || null }).catch(fail);
  }, [initialized, waiting, fail]);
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
    if (initialized && reachable && (intentQueue.current.length || pendingFollows.current.size))
      pumpIntents();
  }, [attach, returns, initialized, pumpIntents, daemonCapabilities, showHost, retryCloses]);
  useEffect(() => {
    if (!initialized) return;
    const stop = listen<{ host: string }>('river-pilot-peer-synced', ({ payload }) => {
      markSynced(payload.host);
      retryCloses();
      noteSync();
      if (intentQueue.current.length || pendingFollows.current.size) pumpIntents();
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
  }, [initialized, pumpIntents, transcripts, retryCloses, stateRef]);
  const shownRef = useRef<Pick<Thread, 'id' | 'host'>[]>([]);
  useEffect(() => {
    shownRef.current = [thread, sideThread].filter((shown) => shown !== undefined);
  }, [thread, sideThread]);
  useEffect(() => {
    if (!initialized) return;
    return subscribeHostReturns((host) => {
      const shown = shownRef.current.filter((entry) => entry.host === host);
      if (shown.length) transcripts.reread(shown.map((entry) => entry.id));
    });
  }, [initialized, transcripts]);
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
  }, [stateRef]);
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
    resetSidebarView();
    void invoke('reconnect_now').catch(fail);
    setSession((generation) => generation + 1);
  }, [fail, resetSidebarView]);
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
  const sendPlacement = useCallback(
    (action: Action) => new Promise<PlacementResult>((onAnswer) => commit(action, { onAnswer })),
    [commit],
  );
  const {
    move: reversibleMove,
    reconcile,
    bar,
    undoMenu,
    protects,
    refused,
  } = usePlacementUndo(sendPlacement, unanswered);
  useEffect(() => {
    reconcile(hostThreads.current, pendingIntents.current.values());
  }, [reconcile]);
  const [automaticSelection, setAutomaticSelection] = useState<number>();
  const autoFocusChat = automaticSelection !== navigation.getMove();
  // Closing both sides of a split and undoing both moves changes the view
  // several times. Only navigation or layout changes outside those moves
  // invalidate their saved selections, even if the user ends up back here.
  const placementView = useRef({ automatic: false, generation: 0, waiting: new Set<() => void>() });
  const forgetPlacementSelection = useCallback(() => {
    const view = placementView.current;
    if (view.automatic) return;
    view.generation++;
    view.waiting.clear();
  }, []);
  useEffect(() => {
    const stopNavigation = navigation.subscribe(forgetPlacementSelection);
    const stopSplit = splitStore.subscribe(forgetPlacementSelection);
    return () => {
      stopNavigation();
      stopSplit();
    };
  }, [navigation, splitStore, forgetPlacementSelection]);
  const showPlacementView = useCallback(
    (location: Location, split?: SplitView) => {
      const view = placementView.current;
      view.automatic = true;
      try {
        withAtomicSplitNavigation(() => {
          splitStore.set(split);
          navigation.navigate(location, { replace: true });
        });
        setAutomaticSelection(navigation.getMove());
      } finally {
        view.automatic = false;
      }
    },
    [navigation, splitStore, withAtomicSplitNavigation],
  );
  // More than one Undo receipt can beat its rows. Reopening a split while
  // one side still looks retired would immediately prune it again.
  const flushPlacementWaiting = useEffectEvent(() => {
    const { waiting } = placementView.current;
    for (const retry of [...waiting]) {
      waiting.delete(retry);
      retry();
    }
  });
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
    [commit, stateRef],
  );
  // Older owners still need a confirmation. Never retry a refused reversible
  // move as a legacy (potentially destructive) one.
  const moveNow = useCallback(
    async (thread: Thread, placement: 'retired' | 'backlog', close: boolean) => {
      const { id } = thread;
      const before = navigation.getState().current.location;
      const split = splitStore.get();
      if (placement === 'retired') {
        const approval = stateRef.current.items.some(
          (item) => item.threadId === id && item.kind === 'approval' && item.state === 'pending',
        );
        if (approval || thread.status === 'running' || thread.status === 'delegating') {
          refused(
            approval
              ? 'Respond to the approval before retiring this thread.'
              : 'Stop the thread before retiring it.',
          );
          return;
        }
        try {
          refuseUnsavedClose(id);
        } catch (error) {
          void report(error);
          await flushDrafts(id).catch(reportUnscoped);
          refused('Save or clear unsaved work before retiring this thread.');
          return;
        }
      }
      focusPlacement();
      // Prune the whole family now, before a descendant's retirement row
      // can close its pane and select the survivor outside this move.
      const children =
        placement === 'retired' && split ? movingSubthreads(stateRef.current.threads, id) : [];
      const moving = (target?: string) => target === id || children.some((t) => t.id === target);
      const inSplit = split && (moving(split.left) || moving(split.right));
      const leaving = placement === 'retired' && (inSplit || (close && before.thread === id));
      const view = placementView.current;
      const generation = view.generation;
      if (leaving) {
        const other = inSplit && split[otherSide(split.focus)];
        const next = other && !moving(other) ? savedThreadLocation(other) : {};
        showPlacementView(
          moving(before.thread) ? { ...next, warpFilter: before.warpFilter } : before,
        );
      }
      reversibleMove(thread, placement, function reselect() {
        if (!leaving || generation !== view.generation || splitStore.get()) return;
        const threads = stateRef.current.threads;
        if (
          !threads.some((t) => t.id === id && t.placement !== 'retired') ||
          (inSplit && !pruneSplit(split, threads).split)
        ) {
          view.waiting.add(reselect);
          return;
        }
        showPlacementView(before, split);
      });
    },
    [navigation, refused, reversibleMove, showPlacementView, splitStore, stateRef],
  );
  const moveOrAsk = useCallback(
    <T,>(
      thread: Thread,
      to: Thread['placement'] | 'finished',
      run: () => Promise<T>,
      from?: Element,
    ) => {
      const asked = departure(thread.placement, to);
      if (!asked) return run();
      if (asked !== 'finished' && canUndo(thread, capabilities.current))
        return moveNow(thread, asked, offersClose(thread, closableNow.current)).then(
          () => undefined,
        );
      moveKey.current += 1;
      const next = {
        key: moveKey.current,
        thread,
        departure: asked,
        subthreads:
          asked === 'finished' ? [] : movingSubthreads(stateRef.current.threads, thread.id),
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
    [moveNow, stateRef],
  );
  // Every edit the user makes in the window comes through here; `from` is
  // the control that asked for it.
  const save = useCallback(
    async (patch: ThreadPatch, from?: Element) => {
      const thread = stateRef.current.threads.find((entry) => entry.id === patch.id);
      if (!thread || patch.placement === undefined) return apply(patch);
      return (await moveOrAsk(thread, patch.placement, () => apply(patch), from)) ?? thread;
    },
    [apply, moveOrAsk, stateRef],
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
      // A link or search result can point to the already visible thread.
      // Navigation won't notify subscribers for an unchanged location.
      const before = navigation.getMove();
      navigation.navigate(location, options);
      if (location.thread && !options?.replace && navigation.getMove() === before)
        forgetPlacementSelection();
    },
    [navigation, forgetPlacementSelection],
  );
  const select = useCallback(
    (id: string, options?: NavigateOptions) => {
      // A thread the host has not confirmed yet shows as one with nothing in
      // it, and nothing asks the host about it until then (`provisional.ts`).
      setSurface('chat');
      closeSheet('threads');
      expandAncestors(id);
      const current = navigation.getState().current.location;
      if (id === current.thread && !current.destination) {
        // Picking the survivor of a closed split is a choice too. Navigation
        // won't publish a change, but Undo mustn't replace that selection.
        forgetPlacementSelection();
        return;
      }
      navigate({ ...savedThreadLocation(id), warpFilter: current.warpFilter }, options);
    },
    [navigate, navigation, closeSheet, setSurface, forgetPlacementSelection, expandAncestors],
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
      withAtomicSplitNavigation(() => {
        splitStore.set(next);
        select(id);
      });
    },
    [splitStore, select, stateRef, withAtomicSplitNavigation],
  );
  /** Opens `id` in a window of its own; one its host has not confirmed is only here yet, so here. */
  const openInWindow = useCallback(
    (id: string) => {
      if (provisionalIds.current.has(id)) select(id);
      else void openNewWindow(id).catch(fail);
    },
    [fail, select],
  );
  /** Focuses the pane holding `id` without adding a history entry. */
  const focusPane = useCallback((id: string) => select(id, { replace: true }), [select]);
  const selectThreadForDrop = useCallback(
    (id: string) => {
      const current = navigation.getState().current.location;
      const currentSplit = splitStore.get();
      setSurface('chat');
      closeSheet();
      const inSplit =
        !current.destination &&
        !!currentSplit &&
        (currentSplit.left === id || currentSplit.right === id);
      if (inSplit) {
        setChatFront(true);
        if (current.thread !== id) {
          if (takeover) {
            navigate(
              {
                ...savedThreadLocation(id),
                destination: undefined,
                document: undefined,
                warpFilter: current.warpFilter,
              },
              { replace: true },
            );
          } else {
            focusPane(id);
          }
        } else if (takeover && current.document) {
          showChat();
        }
        return;
      }
      if (id === current.thread && !current.destination) {
        forgetPlacementSelection();
        if (takeover && current.document) showChat();
        else setChatFront(true);
        return;
      }
      if (takeover) {
        setChatFront(true);
        navigate({
          ...savedThreadLocation(id),
          destination: undefined,
          document: undefined,
          warpFilter: current.warpFilter,
        });
        return;
      }
      select(id);
    },
    [
      navigation,
      splitStore,
      setSurface,
      closeSheet,
      takeover,
      navigate,
      forgetPlacementSelection,
      focusPane,
      showChat,
      select,
    ],
  );
  const sidebarFileDrop = useSidebarFileDrop({
    canDrop(threadId) {
      const target = stateRef.current.threads.find((entry) => entry.id === threadId);
      if (!target) return false;
      const daemonReachable =
        attachRef.current.state === 'local' ||
        (attachRef.current.state === 'connected' && attachRef.current.data !== 'down');
      return canDropFilesOnThread(target, hostsSnapshot(), daemonReachable);
    },
    onDrop(threadId: string, payload: ThreadDropPayload) {
      threadDropBus.deliver(threadId, payload);
      selectThreadForDrop(threadId);
    },
  });
  const closeSplitPane = useCallback(
    (side: SplitSide) => {
      const current = splitStore.get();
      if (!current) return;
      const keep = current[otherSide(side)];
      withAtomicSplitNavigation(() => {
        splitStore.set(undefined);
        select(keep, { replace: true });
      });
    },
    [splitStore, select, withAtomicSplitNavigation],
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
  const pruneSplitForThreads = useEffectEvent((threads: Thread[]) => {
    if (!initialized) return;
    const pruned = pruneSplit(splitStore.get(), threads);
    if (pruned.split === splitStore.get()) return;
    withAtomicSplitNavigation(() => {
      splitStore.set(pruned.split);
      if (pruned.select) select(pruned.select, { replace: true });
    });
  });
  useEffect(() => {
    pruneSplitForThreads(stateRef.current.threads);
  }, [initialized, storedSplit, stateRef]);
  const destinationTitle = (entry: NavigationEntry | undefined) => {
    if (!entry) return '';
    const { location, title } = entry;
    const page = location.destination && destinationName(location.destination);
    if (page) return page;
    const threadTitle = location.thread ? titles[location.thread] : undefined;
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
        'thread-answers': 'Answers',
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
    [forgetCreated, navigation, navigate, setState, stateRef],
  );
  const chooseFolderForFailedCreate = useCallback(
    (failedThread: Thread) => {
      const host = isLocal(failedThread)
        ? ''
        : (hostsSnapshot().hosts.find(
            (entry) => entry.id === failedThread.host || entry.name === failedThread.host,
          )?.name ?? '');
      discardCreated(failedThread.id);
      setCreating({ host, warp: failedThread.warp ?? undefined });
    },
    [discardCreated],
  );
  const closeThread = useCallback(
    (id: string, mode: 'user' | 'leave' | 'transfer' = 'user') => {
      const quiet = mode === 'leave';
      if (closing.current.has(id)) return;
      const target = stateRef.current.threads.find((entry) => entry.id === id);
      // Its host refused to create it: there is nothing to close there.
      // Closing it here leaves its unsent text on the Status board.
      if (target?.provisional?.failed !== undefined) {
        if (!quiet) discardCreated(id);
        return;
      }
      if (mode === 'user') {
        if (!target || !offersClose(target, closableNow.current)) return;
        if (canUndo(target, capabilities.current)) {
          void moveNow(target, 'retired', true);
          return;
        }
      }
      try {
        refuseUnsavedClose(id);
      } catch (error) {
        if (!quiet) showToast(errorText(error), rowAnchor(id));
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
            if (!quiet)
              showToast(
                error instanceof KeptThread
                  ? errorText(error)
                  : refusalNote({ action: 'close_thread', id }, errorText(error)),
                rowAnchor(id),
              );
            else if (!(error instanceof KeptThread)) fail(error);
          },
        },
        Promise.allSettled([creations.current.get(id)]),
      );
      closeRetries.current.set(id, close);
    },
    [fail, forgetCreated, discardCreated, moveNow, setState, stateRef],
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
  // The hub can list a peer thread as closable because it no longer copies its messages.
  const mayBeUnused = (thread: Thread) => isLocal(thread) || transcripts.knownEmpty(thread.id);
  const canDiscard = useEffectEvent((id: string) => {
    const thread = snapshotStore.threadById(stateRef.current).get(id);
    return !!thread?.untitled && mayBeUnused(thread);
  });
  const weighLeaves = useEffectEvent(
    (read: number, closableIds: readonly string[], hubDiscards: boolean) => {
      const hub = capabilities.current;
      const discards = (id: string) => {
        const thread = snapshotStore.threadById(stateRef.current).get(id);
        return (
          hubDiscards &&
          closableIds.includes(id) &&
          !protects(id) &&
          discardsOnLeave(thread) &&
          ownerSupports(thread?.host, CLOSE_IF_UNTITLED, hub)
        );
      };
      for (const id of leaves.weigh(read, discards)) closeThread(id, 'leave');
    },
  );
  useLayoutEffect(() => {
    // Check the page as it leaves, before unsubscribe marks it for a refresh.
    const read = leaves.show(shownKey ? shownKey.split(' ') : [], canDiscard);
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
      const target = snapshotStore.threadById(stateRef.current).get(id);
      if (!target) return;
      setQuery('');
      if (target.warp) setWarpCollapsed(target.warp, false);
      expandAncestors(id);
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
    [
      snapshotStore,
      stateRef,
      setWarpCollapsed,
      expandAncestors,
      revealWorkspace,
      navigate,
      setSurface,
    ],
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
      const target = snapshotStore.threadById(stateRef.current).get(id);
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
      snapshotStore,
      stateRef,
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
  const visitSidebarThread = useCallback(
    (id: string, itemId?: string, needId?: string) => {
      if (!currentSidebarView()) return;
      closeSheet();
      setChatFront(true);
      if (itemId || needId) openNeed(id, itemId, needId);
      else openLinkedThread(id, takeover ? { document: undefined } : undefined);
    },
    [currentSidebarView, closeSheet, openNeed, openLinkedThread, takeover],
  );
  // A clicked notification's target waits here until its thread has loaded:
  // the click can come during startup, or launch River Pilot.
  const clicked = useRef<NotificationTarget | undefined>(undefined);
  const [clicks, setClicks] = useState(0);
  useEffect(
    () =>
      followNotificationClicks(
        (announced) => listenHere('river-pilot-open-notification', announced),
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
    track({ event: 'thread_opened_from', from: 'notification' });
    const { threadId, itemId, needId } = notificationDestination(
      target,
      stateRef.current.needsHuman ?? [],
    );
    if (itemId) openNeed(threadId, itemId, needId);
    else openLinkedThread(threadId);
  });
  const checkNotificationClick = useEffectEvent((snapshot: Snapshot) => {
    const target = clicked.current;
    if (!target || !snapshotStore.threadById(snapshot).has(target.threadId)) return;
    clicked.current = undefined;
    openNotification(target);
  });
  useEffect(() => {
    checkNotificationClick(stateRef.current);
  }, [clicks, stateRef]);
  // A `river-pilot://` link waits here until the store has loaded: it can come
  // during startup, or launch River Pilot.
  const openedLink = useRef<string | undefined>(undefined);
  const [openedLinks, setOpenedLinks] = useState(0);
  useEffect(
    () =>
      followNotificationClicks<string>(
        (announced) => listenHere('river-pilot-open-link', announced),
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
      plan = planLink(
        parseRiverPilotLink(raw),
        stateRef.current.threads,
        stateRef.current.needsHuman ?? [],
      );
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
      dismissSidebarView();
      navigate({ ...navigation.getState().current.location, warpFilter: id });
      setQuery('');
      setBacklog(true);
      setRetired(true);
      setWarpCollapsed(id, false);
      setLeftPane(true);
      windowStorage.setItem('river-pilot-pane-left', 'shown');
    },
    [setWarpCollapsed, navigate, navigation, dismissSidebarView],
  );
  /**
   * Opens a thread just made, as a step of its own: Back returns to where it was asked for. The
   * empty window, whose message box makes one, is no place to return to: the thread takes its place.
   */
  const showCreated = useCallback(
    (id: string) => {
      const { thread, destination } = navigation.getState().current.location;
      select(id, { replace: !thread && !destination });
    },
    [navigation, select],
  );
  /** Selects a created thread unless a later click created another or navigation moved since its click. */
  const selectCreated = useCallback(
    (id: string, atClick: Location) => {
      const unmoved = navigation.getState().current.location === atClick;
      if (!closeRequested.current.has(id) && unmoved && lastCreate.current === id) showCreated(id);
    },
    [navigation, showCreated],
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
    ): Promise<Thread | undefined> => {
      const host = debug ? '' : (hostChoice ?? defaultHost());
      if (workspaceRequired && !host && !debug) return;
      const threads = stateRef.current.threads;
      const selected = snapshotStore.threadById(stateRef.current).get(selectedRef.current);
      // A thread's folder is a path on its host; a thread on another host
      // cannot lend it. A local default workspace applies only on this
      // computer, never on a linked host. Without a default workspace for the
      // target host, the new thread joins its warp sibling (if any) or the
      // project of the selected/most-recently-used thread on that host.
      const onHost = (thread: Thread | undefined) =>
        thread && runsOn(thread, host) ? thread : undefined;
      const hostThreadsOnTarget = threads.filter((thread) => onHost(thread));
      const warpThreadsOnTarget = warp
        ? hostThreadsOnTarget.filter((thread) => thread.warp === warp)
        : [];
      const sibling = warp
        ? workspaceSource(
            warpThreadsOnTarget,
            onHost(selected)?.warp === warp ? selected : undefined,
            provisionalIds.current,
          )
        : undefined;
      // When a warp already holds non-retired threads on the target host whose
      // workspaces are still preparing, failed, or provisional, ask for a
      // folder instead of silently substituting another project.
      const unreadyWarp =
        Boolean(warp) &&
        !sibling &&
        warpThreadsOnTarget.some((thread) => thread.placement !== 'retired');
      const defaultWorkspace = host ? hostWorkspace(host) : config.defaultWorkspace;
      const current = debug
        ? undefined
        : warp
          ? sibling
          : defaultWorkspace
            ? undefined
            : workspaceSource(hostThreadsOnTarget, onHost(selected), provisionalIds.current);
      const debugCwd = config.defaultWorkspace || '~';
      const title = debug
        ? `Debug ${new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}`
        : 'New thread';
      if (!debug && (unreadyWarp || (!current && !host && !config.defaultWorkspace))) {
        // Its dialog shows already: asked again, nothing changes, and
        // nothing counts.
        if (newThreadDialog.current) return;
        newThreadDialog.current = true;
        setCreating({ host, ...(warp ? { warp } : {}) });
        acted?.();
        return;
      }
      acted?.();
      if (warp) setWarpCollapsed(warp, false);
      const id = crypto.randomUUID();
      const model = settings
        ? { model: settings.model, effort: settings.effort }
        : defaultThreadModel(
            {
              model: config.defaultModel,
              effort: config.defaultEffort,
              explicit: config.defaultModelExplicit,
            },
            host ? hostIdOf(host) : undefined,
          );
      const contextWindow = settings?.contextWindow ?? null;
      const provisional: Thread = {
        id,
        title,
        untitled: !debug,
        cwd: debug ? debugCwd : current ? current.cwd : defaultWorkspace,
        host: hostIdOf(host),
        model: debug || !model ? config.defaultModel : model.model,
        effort: debug || !model ? config.defaultEffort : model.effort,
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
          threads.filter((thread) => !uncertainCreates.current.has(thread.id)),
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
        showCreated(id);
      }
      const locationAtClick = navigation.getState().current.location;
      const creation = runThreadWorkflow(id, 'quick', settings ? undefined : config, {
        title,
        untitled: !debug,
        fromThread: warp ? current?.id : undefined,
        projectOf: warp ? undefined : current?.id,
        cwd: debug ? debugCwd : current ? undefined : defaultWorkspace || undefined,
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
        confirmFirstRoute(hostThreads.current.get(id) ?? created);
        confirmCreated(id);
        transcripts.confirmed(id);
        // A host row that came first is newer than this reply.
        setState((s) => {
          if (!awaitingRow.current.has(id)) return s;
          const position = s.threads.find((t) => t.id === id)?.position ?? created.position;
          const thread = { ...created, position };
          const applied = applyMetadataEvent(s, { kind: 'thread', threadId: id, thread });
          const pending = [...pendingIntents.current.values()]
            .filter((intent) => intent.threadId === id)
            .sort((a, b) => a.at - b.at);
          return hideClosing(
            pending.length ? reapplyPending(applied, pending) : applied,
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
        return hostThreads.current.get(id) ?? created;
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
      snapshotStore,
      setState,
      stateRef,
      config,
      workspaceRequired,
      loadViews,
      navigation,
      forgetCreated,
      setWarpCollapsed,
      showCreated,
      selectCreated,
      transcripts,
      fail,
    ],
  );
  /** Starts a thread as ⌘N would, with `prompt` as its first message. */
  const startThread = useCallback(
    (prompt: string, delegate = false) =>
      startThreadWith(prompt, {
        create: createQuick,
        prepare: async (created) => {
          const { id } = created;
          if (delegate) await act({ action: 'set_delegate', id, delegate: true });
          const host = fileHost(created);
          const canAsk = canCheckFirstModel(attachRef.current, host);
          if (canAsk === undefined) return false;
          const model = created.model || config.defaultModel;
          const answer = canAsk ? await askModelAvailability(config, model, host) : undefined;
          // A custom provider can serve an unlisted model (null). An older
          // daemon can only tell us when there are no local providers at all.
          if (answer?.available === false || (!host && !canAsk && !config.providers.length)) {
            if (!host && !answer?.default) setSetupAway(false);
            return false;
          }
          const latest = hostThreads.current.get(id) ?? created;
          return (
            (!canAsk || (!!answer && canCheckFirstModel(attachRef.current, host) === true)) &&
            latest.model === created.model &&
            fileHost(latest) === host
          );
        },
        send: (threadId, text, clearedRev) =>
          submit(
            {
              id: crypto.randomUUID(),
              threadId,
              prompt: text,
              skills: [],
              attachments: [],
              delivery: 'steer',
            },
            clearedRev,
          ),
      }),
    [config, createQuick],
  );
  const [startingChief, setStartingChief] = useState(false);
  // Shown once, and never to a user who has had a Chief of Staff: that one can be set up.
  const [chiefHint, setChiefHint] = useState(() => localStorage.getItem(CHIEF_HINT_KEY) !== 'seen');
  // In state, not a ref: the hint places itself once the icon is in the page.
  const [chiefMark, setChiefMark] = useState<HTMLDivElement | null>(null);
  const dismissChiefHint = useCallback(() => {
    localStorage.setItem(CHIEF_HINT_KEY, 'seen');
    setChiefHint(false);
  }, []);
  // A retired one counts: its user knows what it is.
  const [selectHadChiefFn] = useState(createHadChiefSelector);
  const hadChief = useSnapshot(snapshotStore, selectHadChiefFn);
  if (hadChief && chiefHint) setChiefHint(false);
  useEffect(() => {
    if (hadChief) localStorage.setItem(CHIEF_HINT_KEY, 'seen');
  }, [hadChief]);
  // Not before the threads are read: until then nothing says there is none.
  const offerChief = chiefHint && loaded;
  // What waits on the user that they have looked at: by id, kept across launches. The Chief of
  // Staff's icon marks anything else, so a dot means something new, whatever its priority.
  const [seenNeeds, setSeenNeeds] = useState(readSeenNeeds);
  const openWaiting = useMemo(() => openNeeds(needsHuman ?? []), [needsHuman]);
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
        await startThread('/chief-of-staff', true);
      } catch (error) {
        fail(error);
      } finally {
        chiefSetup.current = false;
        setStartingChief(false);
      }
    })();
  }, [loaded, chief, openLinkedThread, startThread, fail]);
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
  const [selectThreadIdsFn] = useState(createThreadIdsSelector);
  const threadIds = useSnapshot(snapshotStore, selectThreadIdsFn);
  /**
   * Whether Back and Forward pass over `place`: the empty window, which River Pilot shows when it
   * has no thread to show; a chat whose thread is gone, deleted or discarded; or one that would
   * look the same, as the page on screen does, or a thread's chat from a document of its put-away
   * pane.
   */
  const passesOver = (place: Location) => {
    const { thread, document, destination } = place;
    if (!destination && (thread ? loaded && !threadIds.has(thread) : !document)) return true;
    const shown = navigation.getState().current.location;
    // A page is the same one whichever thread it was opened from.
    if (destination && destination === shown.destination) return true;
    const chat = (at: Location) => ({ ...at, document: undefined, statusEvent: undefined });
    return (
      !rightVisible &&
      (!document || document.id === shown.document?.id) &&
      samePlace(chat(place), chat(shown))
    );
  };
  useLayoutEffect(() => {
    passedOver.current = passesOver;
  });
  /** Where Back and Forward go: what their buttons and menu items name, or are off for want of. */
  const steps = {
    back: navigation.next('back', passesOver),
    forward: navigation.next('forward', passesOver),
  };
  /** Whether each has somewhere to go. In setup, Back is the wizard's way back a step. */
  const canGoBack = settingUp ? setupHasBack : !!steps.back;
  const canGoForward = !settingUp && !!steps.forward;
  useEffect(() => {
    if (!isMac()) return;
    invoke('set_history_menu', { back: canGoBack, forward: canGoForward }).catch(fail);
  }, [canGoBack, canGoForward, fail]);
  const draftRecovery = useMemo(
    () => ({
      threadIds,
      async restore(contents: ComposerDraft) {
        const id = (await createQuick())?.id;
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
          s.threads.some((t) => t.id === created.id && !t.setup)
            ? s
            : applyMetadataEvent(s, { kind: 'thread', threadId: created.id, thread: created }),
        );
        if (selectedRef.current === selectedAtStart) select(created.id);
      } catch (error) {
        fail(error);
      } finally {
        forkPending.current = false;
        setForking(false);
      }
    },
    [fail, select, setState],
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
    const source = snapshotStore.threadById(stateRef.current).get(thread);
    // Attachments are files on the thread's own host, so a draft holding any stays there.
    if (
      !source ||
      !closableNow.current.has(thread) ||
      !mayBeUnused(source) ||
      cachedComposerDraft(thread)?.attachments.length
    ) {
      setCreating({ host });
      return;
    }
    const moved = (
      await createQuick(source.warp ?? undefined, host, false, {
        ...source,
        contextWindow: threadContextWindow(source),
      })
    )?.id;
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
    closeThread(thread, 'transfer');
  });
  useEffect(() => {
    const open = (event: Event) =>
      void runOn((event as CustomEvent<NewThreadOn>).detail).catch(fail);
    window.addEventListener(NEW_THREAD_ON, open);
    return () => window.removeEventListener(NEW_THREAD_ON, open);
  }, [fail]);
  // Wait for the first successful snapshot, not just the end of the first
  // attempt. Until then the window has placeholder model and folder settings.
  // The held ask, with what reports it where it acts (`createQuick`'s `acted`).
  const heldNewThread = useRef<{ acted?: () => void } | null>(null);
  const activeWarpForNewThread = useCallback((): string | undefined => {
    const location = navigation.getState().current.location;
    if (location.destination) return undefined;
    const current = snapshotStore.threadById(stateRef.current).get(selectedRef.current);
    if (!current || current.deleted || current.placement === 'retired' || !current.warp)
      return undefined;
    const warp = rowsStore.get().warps.get(current.warp);
    if (!warp) return undefined;
    const targetHost = defaultHost();
    const link = targetHost
      ? hostsSnapshot().hosts.find((entry) => entry.name === targetHost)
      : undefined;
    const targetShared =
      link?.shared === true || link?.daemon?.shared === true ? (link.id ?? '') : undefined;
    return (warp.sharedHost ?? undefined) === targetShared ? warp.id : undefined;
  }, [navigation, snapshotStore, stateRef]);
  /** New Thread; `acted` reports it, where it opens the folder dialog or starts a thread. */
  const newThread = useCallback(
    (acted?: () => void) => {
      if (!loaded) {
        // Asked again while held: one thread starts once loaded, reported once.
        heldNewThread.current ??= { acted };
        if (initialized) void reloadRef.current().catch(fail);
        showToast(
          'Opening a new thread once River Pilot has loaded',
          document.querySelector<HTMLElement>('.status-bar'),
        );
        return;
      }
      void createQuick(activeWarpForNewThread(), undefined, false, undefined, true, acted).catch(
        fail,
      );
    },
    [initialized, loaded, activeWarpForNewThread, createQuick, fail],
  );
  // A failed first read need not mean the link dropped. Retry once for a
  // pending create rather than depending on a reconnect that may never come.
  useEffect(() => {
    if (initialized && !loaded && (heldNewThread.current || creating))
      void reloadRef.current().catch(fail);
  }, [initialized, loaded, creating, fail]);
  useEffect(() => {
    const held = heldNewThread.current;
    if (!loaded || !held) return;
    heldNewThread.current = null;
    void createQuick(activeWarpForNewThread(), undefined, false, undefined, true, held.acted).catch(
      fail,
    );
  }, [loaded, activeWarpForNewThread, createQuick, fail]);
  const nativeNewThread = useEffectEvent(newThread);
  // The native menu's items come past the key handler that reports every
  // other command, so each is reported here, where it runs: one that opens
  // a place only where that place did not show already.
  const nativeNewThreadDialog = useEffectEvent(() =>
    openCounted('new_thread_dialog', 'menu', creating !== false, () => setCreating({})),
  );
  const nativeImportSessions = useEffectEvent(() =>
    openCounted('import_sessions', 'menu', importing, () => setImporting(true)),
  );
  const nativeShowPullRequests = useEffectEvent(() =>
    openCounted('open_prs', 'menu', destinationShows('prs'), () => showDestination('prs')),
  );
  const nativeOpenSettings = useEffectEvent(() =>
    openCounted('settings', 'menu', settings !== false, () => setSettings('general')),
  );
  useEffect(() => {
    const listener = listenHere<string>('river-pilot-file-action', ({ payload }) => {
      // Counted where it acts: it starts a thread, or opens the folder dialog.
      if (payload === 'new-thread') {
        trackCommand('new_thread', 'menu');
        nativeNewThread(() => undefined);
      }
      if (payload === 'new-thread-dialog') nativeNewThreadDialog();
      if (payload === 'import-sessions') nativeImportSessions();
      if (payload === 'open_prs') nativeShowPullRequests();
    });
    return () => {
      void listener.then((stop) => stop());
    };
  }, []);
  const openFromTray = useEffectEvent((target: TrayOpenTarget) => {
    track({ event: 'thread_opened_from', from: 'tray' });
    setSettings(false);
    closeSheet('threads');
    if (target.itemId || target.needId) openNeed(target.threadId, target.itemId, target.needId);
    else openLinkedThread(target.threadId);
  });
  useEffect(() => {
    const listener = listenHere<TrayOpenTarget>('river-pilot-tray-open', ({ payload }) => {
      openFromTray(payload);
    });
    return () => {
      void listener.then((stop) => stop());
    };
  }, []);
  useEscape(palette, () => {
    setPalette(false);
    setModelAnchor(undefined);
    setPaletteSelect(undefined);
  });
  useEscape(Boolean(menu), () => setMenu(undefined));
  useEffect(() => {
    let disposed = false;
    let ready = false;
    let loaded = false;
    const suspendSidebarView = () => {
      resetSidebarView(); // Retire callbacks immediately, before React commits the closed list.
      setSidebarViewReady(false);
    };
    const applyConfig = (incoming: Config | undefined) => {
      // Shared mode can be enabled and disabled before React renders either update.
      if (incoming?.sharedDaemon?.enabled) resetSidebarView();
      setConfig(mergeConfig(incoming));
    };
    let needsHuman: NeedsHuman[] | undefined;
    let repoUrls: Record<string, string> | undefined;
    let needsVersion = 0;
    let repoUrlsVersion = 0;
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
    // A peer refresh can supersede a snapshot without invalidating local rows.
    // Only a rebase replaces the store behind an in-flight full bootstrap.
    let storeEpoch = 0;
    let recoveringBoard = false;
    let bootstrapReady = false;
    // A create answered before an authoritative read began is in it unless it was deleted.
    const releaseAbsent = (start: number, peer: boolean, present: (id: string) => boolean) => {
      for (const [id, answer] of answeredAt.current)
        if (answer.peer === peer && answer.epoch < start && !present(id)) forgetCreated(id);
    };
    const buffered: Batch[] = [];
    const pigeonPost = createPigeonPost();
    const stops: (() => void)[] = [clearPigeons];
    /** Thread IDs observed with `forkedFrom` in this store generation (covers same-ID replaced imports). */
    const everForked = new Set<string>();
    // The host's rows confirm earlier edits; edits still in flight are laid
    // back over them, and reads the window showed hold until the host has them.
    const confirm = (thread: Thread) => {
      if (thread.forkedFrom) everForked.add(thread.id);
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
      confirmFirstRoute(thread);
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
      const previous = rowsStore.get();
      const changes = rowsStore.apply(batch);
      liveQueue.dropForRows(changes);
      transcripts.applyRows(changes);
      for (const thread of changes.threads) confirm(thread);
      for (const id of changes.deletedThreads) {
        everForked.delete(id);
        hostThreads.current.delete(id);
        closing.current.delete(id);
        forgetCreated(id);
        clearThreadPageData(id);
      }
      const rows = rowsStore.get();
      if (changes.items.length)
        setResolvedControls((current) => updateResolvedControls(current, changes.items));
      // Events and turn history have their own subscribers. Don't re-merge
      // linked threads or invalidate the whole window for those batches.
      if (
        rows.threads !== previous.threads ||
        rows.items !== previous.items ||
        rows.queued !== previous.queued ||
        rows.inbox !== previous.inbox
      ) {
        if (changes.items.length) pendingResolvedItems.push(...changes.items);
        // The transcript took this batch's items above. A thread on screen
        // shows the rest of the batch, its status included, in the same
        // render: its running call beside it still idle stays wrong after.
        const onScreen = new Set(shownThreads(splitStore.get(), selectedRef.current));
        if ([...changes.items, ...changes.deletedItems].some((item) => onScreen.has(item.threadId)))
          showRows(rows);
        else showFrame.request();
      }
      if (changes.touched.has('warps')) setWarps(warpsOf(rows));
      if (changes.events.some(({ body }) => body.kind === 'usage' && body.estimated === false))
        setWelcome((value) => (value && !value.dismissed ? { ...value, dismissed: true } : value));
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
        everForked.delete(event.threadId);
        hostThreads.current.delete(event.threadId);
        closing.current.delete(event.threadId);
        forgetCreated(event.threadId);
        clearThreadPageData(event.threadId);
      }
      rowsStore.peer({ threadId: event.threadId, event });
      // Streamed text and other events the shown threads do not hold
      // change nothing here; the rest render once per frame.
      if (changed) showFrame.request();
      if (event.kind === 'usage' && event.estimated === false)
        setWelcome((value) => (value && !value.dismissed ? { ...value, dismissed: true } : value));
      if (event.kind === 'item' && event.item) {
        setResolvedControls((current) => updateResolvedControls(current, [event.item!]));
        forgetResolvedAnswer(event.item);
      }
      if (loaded && pigeons.current && event.kind === 'item' && event.item) pigeonPost(event.item);
    };
    const liveQueue = createLiveQueue((threadId, item) => {
      if (disposed) return;
      transcripts.applyLive(threadId, item);
    });
    const pendingResolvedItems: Item[] = [];
    // Local row batches and linked-host events arrive in bursts: coalesce both
    // into at most one window snapshot update per animation frame.
    const showFrame = coalesceToFrame(() => {
      if (disposed) {
        pendingResolvedItems.length = 0;
        return;
      }
      showRows(rowsStore.get());
    });
    const showRows = (rows: Rows, resolvedItems: readonly Item[] = []) => {
      showFrame.cancel();
      const allResolved =
        pendingResolvedItems.length === 0
          ? resolvedItems
          : resolvedItems.length === 0
            ? pendingResolvedItems.splice(0)
            : [...pendingResolvedItems.splice(0), ...resolvedItems];
      markUnconfirmed.current();
      const derived = shownOf(rows, peers, localActivity);
      pruneDismissedAlerts(dismissedAlerts.current, derived.items, allResolved);
      setState(
        applyDerivedOverlay(derived, {
          awaiting: awaitingRow.current,
          uncertain: uncertainCreates.current,
          reading: reading.current,
          hiddenAlerts: dismissedAlerts.current.keys(),
          pending: pendingIntents.current.values(),
          closing: closing.current,
        }),
      );
    };
    void (async () => {
      stops.push(
        await listen<Batch>('river-pilot-rows', ({ payload }) => {
          if (ready) {
            applyRows(payload);
            return;
          }
          // Open transcripts take item rows at once; the rest waits for the bootstrap.
          const changes = applyBatch(emptyRows, payload).changes;
          for (const thread of changes.threads) if (thread.forkedFrom) everForked.add(thread.id);
          liveQueue.dropForRows(changes);
          for (const item of changes.items) {
            if (item.kind === 'tool' && item.state !== 'running' && item.tool?.name === 'exec') {
              clearExecTrace(item.id);
            }
          }
          transcripts.applyRows(changes);
          buffered.push(payload);
        }),
        await listen<RuntimeEvent>('river-pilot-event', ({ payload }) => {
          if (applyExecEvent(payload)) return;
          if (payload.thread?.forkedFrom) everForked.add(payload.thread.id);
          liveQueue.dropForEvent(payload);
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
          liveQueue.push(payload.threadId, payload.item);
        }),
        await listen<TranscriptStaleNotice>('river-pilot-transcript-stale', ({ payload }) => {
          if (!payload?.threads?.length) return;
          rereadStale(
            transcripts,
            payload.inherited
              ? stateRef.current.threads
              : [
                  ...rowsStore.get().threads.values(),
                  ...peerThreadsStore.get(),
                  ...stateRef.current.threads,
                ],
            payload,
            everForked,
          );
        }),
        await listen('river-pilot-rebase', () => {
          if (disposed) return;
          // Another store: every cached page and row is from the old one.
          storeEpoch++;
          ready = false;
          peerBuffer.length = 0;
          suspendSidebarView();
          showFrame.cancel();
          liveQueue.clear();
          pendingResolvedItems.length = 0;
          // The replacement may reuse thread IDs. An earlier peer snapshot
          // or views response must not repopulate its board. New needs events
          // can still supersede the snapshot while the bootstrap runs.
          peerReadStart = 0;
          needsHuman = undefined;
          localActivity = {};
          viewsRequest.current++;
          // A replacement starts with an empty board rather than reusing
          // outstanding work from a prior session's recovery.
          setSidebarViewsReady(true);
          setState((current) => ({
            ...current,
            needsHuman: [],
            outstandingRequests: [],
            hostedRequests: EMPTY_HOSTED_REQUESTS,
          }));
          everForked.clear();
          transcripts.reset();
          clearDocumentCache();
          setResolvedControls((current) => (current.size ? new Set() : current));
          // During listener setup the first bootstrap is still ahead of us.
          if (bootstrapReady) void reloadRef.current();
        }),
        await listen<NeedsHuman[]>('river-pilot-needs-human', ({ payload }) => {
          needsHuman = payload;
          needsVersion += 1;
          if (ready) {
            setResolvedControls((current) => pruneResolvedControls(current, payload));
            setState((state) => ({ ...state, needsHuman: payload }));
          }
        }),
        await listen<Record<string, string>>('river-pilot-repo-urls', ({ payload }) => {
          repoUrls = payload;
          repoUrlsVersion += 1;
          if (ready) setState((state) => ({ ...state, repoUrls: payload }));
        }),
        await listen<Record<string, ThreadActivity>>('river-pilot-activity', ({ payload }) => {
          localActivity = payload;
          if (ready) showFrame.request();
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
          applyConfig(payload);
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
      stops.push(await listenHere('river-pilot-open-settings', () => nativeOpenSettings()));
      stops.push(await listenHere('river-pilot-all-work', () => showDestination('history')));
      stops.push(
        await listenHere<string>('river-pilot-debug-action', ({ payload }) => {
          if (payload === 'next-message') {
            setDebugPanel(true);
          } else if (payload === 'toggle-inline-tab-status') {
            showInlineTabStatus.set(showInlineTabStatus.get() === 'on' ? 'off' : 'on');
          }
        }),
      );

      stops.push(
        await listenHere<{ project: Project; threads: string[] }>(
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
        if (disposed) return Promise.resolve();
        suspendSidebarView();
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
        // A newer board can arrive while a resync waits behind an old read.
        const needsBefore = needsVersion;
        const repoUrlsBefore = repoUrlsVersion;
        const configsBefore = configsHeard;
        const request = invoke<
          Omit<Snapshot, 'activity'> & {
            config: Config;
            welcome: WelcomeState;
            project: Project | null;
            notices?: NeedsYouNotice[];
            warps: Warp[];
            error?: string | null;
            /** As at bootstrap: a daemon upgraded across a reconnect names them now. */
            closableTables?: string[];
            /** Deleted thread IDs stripped from `threads` so the window prunes local per-thread state. */
            deletedThreads?: string[];
          }
        >('snapshot');
        let snapshot;
        try {
          snapshot = await request.finally(() => {
            if (reloading === replay) reloading = undefined;
          });
        } catch (error) {
          // A superseded failure must not strand the queued resync.
          if (start === peerReadStart) throw error;
          return;
        }
        if (disposed || start !== peerReadStart || !snapshot) return;
        closableTables.current = snapshot.closableTables ?? [];
        for (const id of snapshot.deletedThreads ?? []) {
          everForked.delete(id);
          clearThreadPageData(id);
        }
        for (const thread of snapshot.threads ?? [])
          if (thread.deleted) {
            everForked.delete(thread.id);
            clearThreadPageData(thread.id);
          }
        const snapshotPeers = peersOf(snapshot, selfHostId(), peers);
        peers = replay.reduce(applyMetadataEvent, snapshotPeers);
        for (const event of replay) {
          if (event.kind === 'threadDeleted' || event.thread?.deleted) {
            everForked.delete(event.threadId);
            forgetCreated(event.threadId);
            clearThreadPageData(event.threadId);
          }
        }
        peerThreadsStore.set(peers.threads);
        transcripts.reconcileCopying(peers.threads);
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
        if (configsHeard === configsBefore) applyConfig(snapshot.config);
        setNotices(snapshot.notices ?? []);
        if (snapshot.project) setLaunched(snapshot.project);
        setWelcome(snapshot.welcome);
        if (needsVersion === needsBefore)
          needsHuman = snapshot.needsHuman ?? (recoveringBoard ? [] : needsHuman);
        if (repoUrlsVersion === repoUrlsBefore) repoUrls = snapshot.repoUrls ?? repoUrls;
        setState((current) => ({
          ...current,
          needsHuman: needsHuman ?? current.needsHuman,
          repoUrls: repoUrls ?? current.repoUrls,
        }));
        if (recoveringBoard && !snapshot.error) {
          recoveringBoard = false;
          setSidebarSnapshotReady(true);
        }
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
      const bootstrap = async (again = false): Promise<void> => {
        const store = storeEpoch;
        ready = false;
        // A complete bootstrap supersedes pending event-only recovery.
        recoveringBoard = false;
        setSidebarSnapshotReady(true);
        const start = ++epoch.current;
        peerReadStart = start;
        buffered.length = 0;
        const configsBefore = configsHeard;
        const needsBefore = needsVersion;
        const repoUrlsBefore = repoUrlsVersion;
        const [rows, snapshot] = await Promise.all([
          invoke<Batch>('rows'),
          invoke<
            Omit<Snapshot, 'activity'> & {
              warps: Warp[];
              welcome: WelcomeState;
              config: Config;
              configPath: string;
              project: Project | null;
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
        if (disposed || store !== storeEpoch) return;
        closableTables.current = snapshot.closableTables ?? [];
        const changes = rowsStore.reset(rows);
        for (const id of changes.deletedThreads) {
          everForked.delete(id);
          clearThreadPageData(id);
        }
        for (const id of snapshot.deletedThreads ?? []) {
          everForked.delete(id);
          clearThreadPageData(id);
          liveQueue.clear(id);
        }
        for (const thread of snapshot.threads ?? [])
          if (thread.deleted) {
            everForked.delete(thread.id);
            clearThreadPageData(thread.id);
            liveQueue.clear(thread.id);
          }
        // A frame from before these rows may show a reply deleted since.
        liveQueue.clear();
        transcripts.applyRows(changes);
        transcripts.reconcileControls(rowsStore.get().threads.keys(), [
          ...rowsStore.get().items.values(),
        ]);
        const replay = peerBuffer.splice(0);
        const fresh = start === peerReadStart;
        const snapshotPeers = fresh ? peersOf(snapshot, selfHostId(), peers) : peers;
        peers = replay.reduce(applyMetadataEvent, snapshotPeers);
        peerThreadsStore.set(peers.threads);
        transcripts.reconcileCopying(peers.threads);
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
            everForked.delete(event.threadId);
            forgetCreated(event.threadId);
            clearThreadPageData(event.threadId);
          }
        }
        for (const batch of buffered)
          if (batch.through <= rows.through)
            for (const entry of batch.entries)
              if (entry.tbl === 'threads' && (!entry.row || (entry.row.body as Thread).deleted)) {
                everForked.delete(entry.key);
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
        showFrame.cancel();
        pendingResolvedItems.length = 0;
        pruneDismissedAlerts(dismissedAlerts.current, derived.items, [], true);
        const nextNeeds =
          needsVersion === needsBefore
            ? (snapshot.needsHuman ?? [])
            : (needsHuman ?? snapshot.needsHuman ?? []);
        const nextRepoUrls =
          repoUrlsVersion === repoUrlsBefore
            ? (snapshot.repoUrls ?? {})
            : (repoUrls ?? snapshot.repoUrls ?? {});
        needsHuman = nextNeeds;
        repoUrls = nextRepoUrls;
        setState(
          applyDerivedOverlay(
            derived,
            {
              awaiting: awaitingRow.current,
              uncertain: uncertainCreates.current,
              reading: reading.current,
              hiddenAlerts: dismissedAlerts.current.keys(),
              pending: pendingIntents.current.values(),
              closing: closing.current,
            },
            {
              needsHuman: nextNeeds,
              repoUrls: nextRepoUrls,
            },
          ),
        );
        setWarps(warpsOf(rowsStore.get()));
        setWelcome(snapshot.welcome);
        if (configsHeard === configsBefore) applyConfig(snapshot.config);
        setConfigPath(snapshot.configPath);
        setHome(snapshot.home);
        if (snapshot.project) setLaunched(snapshot.project);
        if (snapshot.error) reportUnscoped(snapshot.error);
        setNotices(snapshot.notices ?? []);
        setResolvedControls((current) => pruneResolvedControls(current, nextNeeds));
        ready = true;
        for (const batch of buffered.splice(0)) if (batch.through > rows.through) applyRows(batch);
        const joined = await invoke<boolean | undefined>('tail_from', {
          after: rowsStore.get().through,
          // Where the rows read end: rows heard since say nothing of those between.
          read: rows.through,
          generation: rows.generation,
          again,
        });
        if (disposed || store !== storeEpoch) return;
        // Another window's stream started past these rows. Rows read now that this
        // window hears it reach where it does.
        if (joined === false) return bootstrap(true);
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
        // A queued replacement owns confirmation even if this tail succeeded.
        if (!disposed && !bootstrapAgain && !snapshot.error) setSidebarViewReady(true);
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
          if (disposed) return;
          liveQueue.clear();
          // Also applies when frames were missed without an attach change.
          // Invalidate in-flight reads but leave the ordinary list available.
          resetSidebarView();
          peerReadStart = 0;
          viewsRequest.current++;
          needsHuman = undefined;
          localActivity = {};
          recoveringBoard = true;
          setSidebarSnapshotReady(false);
          setSidebarViewsReady(false);
          void loadHosts().catch(() => {});
          setSession((generation) => generation + 1);
          // A bootstrap the link interrupted has no cursor to resume; read the rows again.
          if (!ready) void retry();
          else recoverMissed();
        }),
      );
      reloadRef.current = retry;
      bootstrapReady = true;
      peerReadRef.current = refreshEventState;
      stops.push(
        await listenHere<string>('river-pilot-refresh', ({ payload }) => {
          // The menu's own items, past the key handler: reported here.
          const all = payload === 'refresh-all';
          trackCommand(all ? 'refresh_all' : 'refresh_thread', 'menu');
          if (all) refreshAll();
          else refreshThread();
        }),
      );
      stops.push(
        await listenHere<string>('river-pilot-stop-all', ({ payload }) => {
          if (payload === 'resume-all') {
            void resumeAll().catch(fail);
          } else
            openCounted(
              'stop_all',
              'menu',
              confirmingStopAll.current,
              () => void stopAll().catch(fail),
            );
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
      suspendSidebarView();
      showFrame.cancel();
      liveQueue.dispose();
      pendingResolvedItems.length = 0;
      stops.forEach((stop) => stop());
    };
  }, [
    stateRef,
    setState,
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
    splitStore,
    resetSidebarView,
  ]);
  const readRoots = useCallback(
    () =>
      threadTree(
        stateRef.current.threads.filter(
          (entry) => !entry.deleted && (!warpFilter || entry.warp === warpFilter),
        ),
      ),
    [stateRef, warpFilter],
  );
  const move = useCallback(
    (id: string, position: number, warp: string | null) => {
      const currentRoots = readRoots();
      const family = currentRoots.find((branch) => branch.thread.id === id);
      if (!family || family.thread.parent) return Promise.resolve();
      const siblings = currentRoots.filter(
        (branch) => branch.thread.placement === family.thread.placement,
      );
      const physical = familyDropPosition(
        dropShown(stateRef.current.threads),
        family,
        siblings,
        position,
      );
      commit({ action: 'move_thread', id, position: physical, warp });
      return Promise.resolve();
    },
    [readRoots, stateRef, commit, dropShown],
  );
  /** Moves root thread `id` just before root `before` (or last) in the order as it is now. */
  const moveBefore = useCallback(
    (id: string, before: string | null, warp: string | null) => {
      const currentRoots = readRoots();
      const family = currentRoots.find((branch) => branch.thread.id === id);
      if (!family) return;
      const siblings = currentRoots.filter(
        (branch) => branch.thread.placement === family.thread.placement,
      );
      const others = siblings.filter((branch) => branch.thread.id !== id);
      const at = before ? others.findIndex((branch) => branch.thread.id === before) : -1;
      const position = at < 0 ? others.length : at;
      commit({
        action: 'move_thread',
        id,
        position: familyDropPosition(
          dropShown(stateRef.current.threads),
          family,
          siblings,
          position,
        ),
        warp,
      });
    },
    [commit, dropShown, readRoots, stateRef],
  );
  useLayoutEffect(() => {
    movePartner.current = ({ id, from, before, warp }, snapshot) => {
      if (closing.current.has(id)) return;
      // Count in the full order, even if the partner is filtered out. Its own
      // queued edits (such as activation) will run before this move.
      const rows = new Map(snapshot.map((thread) => [thread.id, thread]));
      // Another window can reassign the partner. Either the snapshot or the
      // stream can show that first. Neither may undo the newer assignment.
      const mine = [...pendingIntents.current.values()].filter((edit) => edit.threadId === id);
      const projected = (row: Thread) => {
        const settled = settledBy(mine, row);
        return reapplyPending(
          { ...stateRef.current, threads: [row] },
          mine.filter((edit) => !settled.includes(edit)),
        ).threads[0];
      };
      // Only an explicit move advances hubRev, not a shift caused by the drop.
      const moved = (row: Thread) =>
        row.warp !== from.warp ||
        row.placement !== from.placement ||
        (row.hubRev ?? 0) > (from.hubRev ?? 0);
      const partner = rows.get(id);
      if (!partner) return;
      const next = projected(partner);
      const streamed = hostThreads.current.get(id);
      if (moved(next) || (streamed && moved(projected(streamed)))) return;
      rows.set(id, next);
      // Local closes can finish before the deletion rows arrive. Pending
      // closes and peer replicas still count toward the position.
      const threads = orderedWhileClosing(rows.keys(), closedThreads.current, rows, isLocal).filter(
        (thread) => !thread.deleted,
      );
      const family = threadTree(threads).find((branch) => branch.thread.id === id);
      if (!family || family.thread.parent) return;
      const order = threads
        .filter(
          (thread) =>
            thread.placement === family.thread.placement && !branchContains(family, thread.id),
        )
        .sort((a, b) => a.position - b.position || a.id.localeCompare(b.id));
      const at = order.findIndex((thread) => thread.id === before);
      commit({ action: 'move_thread', id, position: at < 0 ? order.length : at, warp });
    };
  }, [commit, stateRef]);
  /** Moves root thread `id` to where it was dropped: after `after`, else before `ahead`. */
  const moveNear = useCallback(
    (
      id: string,
      after: string | null,
      ahead: string | null,
      warp: string | null,
      slots?: Intent['slotChange'],
      follow?: Intent['follow'],
    ) => {
      const currentRoots = readRoots();
      const family = currentRoots.find((branch) => branch.thread.id === id);
      if (!family || family.thread.parent) return Promise.resolve();
      const siblings = currentRoots.filter(
        (branch) => branch.thread.placement === family.thread.placement,
      );
      const others = siblings.map((branch) => branch.thread.id).filter((other) => other !== id);
      const position = familyDropPosition(
        dropShown(stateRef.current.threads),
        family,
        siblings,
        dropPosition(others, after, ahead),
      );
      commit(
        { action: 'move_thread', id, position, warp },
        {
          follow,
          slotChange: slots,
        },
      );
      return Promise.resolve();
    },
    [readRoots, stateRef, commit, dropShown],
  );
  const [selectTitlesFn] = useState(createTitlesSelector);
  const titles = useSnapshot(snapshotStore, selectTitlesFn);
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
  const [selectDirectoryFn] = useState(createDirectorySelector);
  const directory = useSnapshot(snapshotStore, selectDirectoryFn);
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
  // A shortcut pressed, and what counts it once it changed something.
  type CyclePress = { action: CycleAction; ran: () => void };
  type PendingCycle = {
    threadId: string;
    host: string | undefined;
    model: string;
    effort: string;
    contextWindow: number | null;
    actions: CyclePress[];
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
  // selection changes, or the target thread's model settings or host change.
  useLayoutEffect(() => {
    const queued = pendingCycle.current;
    if (!queued) return;
    if (
      cycleBlocked ||
      !thread ||
      thread.id !== queued.threadId ||
      thread.deleted ||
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
      // A command is reported where it runs, once, past every check below
      // that turns it down: its name from `keybindings.json`, and whether a
      // shortcut or a menu or the palette ran it. A press that changes
      // nothing, or a command another listener runs, is not reported here.
      let counted = false;
      const ran = () => {
        if (counted) return;
        counted = true;
        trackCommand(hit.action, ranVia(e));
      };
      // The window takes the chord for the shortcut it runs.
      const take = () => {
        e.preventDefault();
        ran();
      };
      // A command that takes the user to a place runs, and counts, only
      // where that place does not show already (`openPlace`).
      const place = (showing: boolean, open: () => boolean | void): boolean => {
        const opened = openPlace(e, showing, open);
        if (opened) ran();
        return opened;
      };
      const pickThread = (showing: boolean, open: () => void) => {
        if (!place(showing, open)) forgetPlacementSelection();
      };
      const local = thread;
      const currentRoots = readRoots();
      const active = currentRoots
        .filter((branch) => branch.thread.placement === 'active')
        .map((branch) => branch.thread);
      switch (hit.action) {
        case 'import_sessions':
          // Its dialog showing already: nothing changes, and nothing counts.
          place(importing, () => setImporting(true));
          break;
        // A command that takes the user to a place runs, and counts, only
        // where that place does not show already (`openPlace`).
        case 'open_prs':
          // Pull requests across threads: the sidebar's page, not a pane of the thread's own.
          place(destinationShows('prs'), () => showDestination('prs'));
          break;
        case 'open_chief':
          pickThread(chiefShows(), openChief);
          break;
        case 'settings':
          // The menu bar's item, its key where the menu does not take it, or the palette.
          place(settings !== false, () => setSettings('general'));
          break;
        case 'open_search':
          place(searchShows(), () => {
            dismissSidebarView();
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
            place(workspaceFind.focused(), () => workspaceFind.open());
          } else if (local) {
            const focusedPane = document.querySelector('.conversation .thread-pane[data-focused]');
            const focused = focusedPane
              ? findFieldFocused() && focusedPane.contains(document.activeElement)
              : findFieldFocused('.conversation');
            // Shows where its own field has the keyboard: from the bar's other
            // controls, it takes the keyboard back to the field.
            place(focused, () =>
              window.dispatchEvent(new CustomEvent(FIND_IN_CHAT, { detail: local.id })),
            );
          }
          break;
        }
        case 'new_thread':
          // Counted where it acts: it starts a thread, or opens the folder dialog.
          take();
          newThread(() => undefined);
          break;
        case 'new_window':
          take();
          void openNewWindow().catch(fail);
          break;
        case 'new_thread_dialog':
          // Its dialog showing already: nothing changes, and nothing counts.
          place(creating !== false, () => setCreating({}));
          break;
        case 'new_debug_thread':
          take();
          void createQuick(undefined, undefined, true, undefined, true).catch(fail);
          break;
        case 'select_thread': {
          const next = active[hit.n - 1];
          if (next)
            pickThread(local?.id === next.id && !activity, () => {
              if (next.warp) setWarpCollapsed(next.warp, false);
              select(next.id);
            });
          break;
        }
        case 'move_thread_up':
        case 'move_thread_down':
          if (local && local.placement !== 'retired') {
            const same = currentRoots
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
          ran();
          toggleUnread(local);
          break;
        case 'cycle_favorite_model':
        case 'cycle_effort':
        case 'cycle_context': {
          // Read the live thread from the store so quick repeated presses
          // before React commits (and presses right after creating or switching
          // a thread) step from the latest optimistic selection.
          const current = selectedRef.current
            ? snapshotStore.threadById(stateRef.current).get(selectedRef.current)
            : undefined;
          if (!current || current.deleted || settings || palette) break;
          e.preventDefault();
          if (e.repeat) break;
          const action = hit.action;
          const initialModel = current.model || config.defaultModel;
          const initialWindow = threadContextWindow(current);
          // The efforts a model takes on the host that runs the thread.
          const host = fileHost(current);
          // Whether this window's daemon can list that host's models.
          const canListHost = !host || daemonCapabilities.includes(HOST_MODELS);
          // Accumulate successive cycle shortcuts while a catalog load for this
          // thread is already in flight so every press applies in order.
          const existing = pendingCycle.current;
          if (
            existing &&
            existing.threadId === current.id &&
            existing.model === current.model &&
            existing.effort === current.effort &&
            existing.contextWindow === initialWindow &&
            existing.host === host
          ) {
            existing.actions.push({ action, ran });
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
            actions: readonly CyclePress[],
          ) => {
            let model = target.model || currentConfig.defaultModel;
            let effort = target.effort || currentConfig.defaultEffort;
            let contextWindow = threadContextWindow(target);
            // The windows a model offers on that host, by its providers, as
            // `useLoadedModels` reads them.
            const list = canListHost ? loadedModels(currentConfig, host) : undefined;
            const providers = windowProviders(currentConfig, host, list);
            // What the thread runs with now, as each choice takes effect.
            const effective = (model: string, effort: string, contextWindow: number | null) =>
              [
                model,
                modelEffort(model, effort, host),
                contextWindow ?? modelWindow(currentConfig, model, providers, list),
              ].join('\u0000');
            const before = effective(model, effort, contextWindow);
            // The presses that changed something, which are the ones counted.
            const changed: CyclePress[] = [];
            for (const press of actions) {
              const step = press.action;
              const was = effective(model, effort, contextWindow);
              if (step === 'cycle_favorite_model') {
                const next = nextFavoriteModel(model, favoriteModels());
                if (!next || next === model) continue;
                model = next;
                effort = modelEffort(model, effort, host);
                contextWindow = retainedWindow(
                  currentConfig,
                  model,
                  providers,
                  list,
                  contextWindow,
                );
              } else if (step === 'cycle_effort') {
                const efforts = modelEfforts(model, host);
                if (efforts.length === 0) continue;
                effort =
                  efforts[(efforts.indexOf(modelEffort(model, effort, host)) + 1) % efforts.length];
              } else {
                const windows = windowChoices(currentConfig, model, providers, list);
                const defaultWindow = modelWindow(currentConfig, model, providers, list);
                const next =
                  windows[(windows.indexOf(contextWindow ?? defaultWindow) + 1) % windows.length];
                contextWindow = next === defaultWindow ? null : next;
              }
              if (effective(model, effort, contextWindow) !== was) changed.push(press);
            }
            // One choice only, or the net result matches what is in use already:
            // nothing changes, so nothing is asked of the host and nothing counts.
            if (effective(model, effort, contextWindow) === before) return;
            for (const press of changed) press.ran();
            commit({ action: 'set_model', id: target.id, model, effort, contextWindow });
          };
          // Efforts and context windows can both come from the catalog.
          // Only the host running this thread knows what its providers offer.
          const loading = canListHost ? ensureModelCatalog(config, host) : undefined;
          if (!loading) {
            applyCycles(current, config, [{ action, ran }]);
            break;
          }
          const queued: PendingCycle = {
            threadId: current.id,
            host,
            model: current.model,
            effort: current.effort,
            contextWindow: initialWindow,
            actions: [{ action, ran }],
          };
          pendingCycle.current = queued;
          void loading.then(() => {
            if (!cycleMounted.current || pendingCycle.current !== queued) return;
            pendingCycle.current = null;
            if (selectedRef.current !== queued.threadId) return;
            const resolved = snapshotStore.threadById(stateRef.current).get(queued.threadId);
            if (
              !resolved ||
              resolved.deleted ||
              resolved.model !== queued.model ||
              resolved.effort !== queued.effort ||
              threadContextWindow(resolved) !== queued.contextWindow ||
              fileHost(resolved) !== queued.host
            )
              return;
            applyCycles(resolved, configRef.current, queued.actions);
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
          place(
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
            setModelAnchor(undefined);
            setPaletteSelect(undefined);
            setPalette((open) => !open);
          }
          break;
        case 'stop':
          // Its confirmation showing already: nothing changes, and nothing counts.
          if (local) place(killing === local.id, () => setKilling(local.id));
          break;
        case 'stop_all':
          // The menu bar's item, or the palette, as its key.
          place(confirmingStopAll.current, () => void stopAll().catch(fail));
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
          place(document.activeElement === composer, () => {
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
            ran();
            splitStore.set(undefined);
            break;
          }
          const companion = companionThread(
            local.id,
            navigation.getState().back,
            currentRoots.map((branch) => branch.thread),
          );
          // The thread on screen keeps the focus; the companion opens to its left.
          if (!companion) break;
          ran();
          splitStore.set({ left: companion, right: local.id, ratio: 0.5, focus: 'right' });
          break;
        }
        case 'focus_left_pane':
        case 'focus_right_pane':
          if (split && !activity) {
            const side = hit.action === 'focus_left_pane' ? 'left' : 'right';
            const composer = focusedComposer();
            place(split.focus === side && !!composer && document.activeElement === composer, () => {
              focusPane(split[side]);
              requestAnimationFrame(() => focusedComposer()?.focus());
            });
          } else if (
            !split &&
            !activity &&
            local &&
            !settings &&
            !palette &&
            !creating &&
            !importing &&
            !e.defaultPrevented &&
            !imeKey(e) &&
            !isSentAction(e)
          ) {
            const tabAction = hit.action === 'focus_left_pane' ? 'previous_tab' : 'next_tab';
            // The workspace runs, and reports, the tab's own command.
            if (chords(config, tabAction).length === 0 && runAction(tabAction, true)) {
              e.preventDefault();
            }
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
    readRoots,
    snapshotStore,
    stateRef,
    select,
    forgetPlacementSelection,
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
    dismissSidebarView,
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
  useLayoutEffect(() => {
    if (showingSidebarView) return () => endResize.current?.();
  }, [showingSidebarView]);
  // Two chats side by side need room for both: the side panes give way
  // first, down to their minimum, and then the chats share what is left.
  const splitMin = SPLIT_PANE_MIN * 2 + 1;
  const sidebarMin = showingSidebarView ? (sidebarExtension?.minWidth ?? 270) : SIDEBAR_MIN;
  const shownWidths = showingSidebarView
    ? { ...widths, left: sidebarViewWidth ?? sidebarExtension?.defaultWidth ?? 480 }
    : widths;
  const sideMinimum = (leftColumn ? sidebarMin + 1 : 0) + (rightColumn ? WORKSPACE_MIN + 1 : 0);
  // The one column of a narrow window is the window. With the workspace pane
  // a sheet, the thread list gives way so the conversation stays readable.
  const loneMin =
    layout === 'medium' && !(showingSidebarView && leftColumn) ? CONVERSATION_MIN : 280;
  const mainMin =
    layout === 'narrow'
      ? '0px'
      : split && !activity
        ? `clamp(280px, calc(100% - ${sideMinimum}px), ${splitMin}px)`
        : `${loneMin}px`;
  function columns(size: typeof widths) {
    const left = leftColumn ? `minmax(${sidebarMin}px,${size.left}px)` : '0';
    const right = rightColumn ? `minmax(${WORKSPACE_MIN}px,${size.right}px)` : '0';
    const tracks = [
      left,
      leftColumn ? '1px' : '0',
      `minmax(${mainMin},1fr)`,
      rightColumn ? '1px' : '0',
      right,
    ];
    return (config.layout.mirror ? tracks.reverse() : tracks).join(' ');
  }
  function resize(side: 'left' | 'right', event: React.PointerEvent<HTMLDivElement>) {
    if (event.button !== 0 || !event.isPrimary) return;
    event.preventDefault();
    endResize.current?.();
    const handle = event.currentTarget;
    const handleBefore = handle.getBoundingClientRect().left;
    settleLayoutMotion();
    const pointer = event.pointerId;
    const start = event.clientX + (handle.getBoundingClientRect().left - handleBefore);
    handle.setPointerCapture(pointer);
    const app = handle.parentElement!;
    const own = app.querySelector(side === 'left' ? '.sidebar' : '.document-pane')!;
    const other = app.querySelector(side === 'left' ? '.document-pane' : '.sidebar')!;
    const width = own.getBoundingClientRect().width;
    const otherSide = side === 'left' ? 'right' : 'left';
    // A sheet takes no room beside this column, and its width is not a column's to store.
    const otherColumn = otherSide === 'left' ? leftColumn : rightColumn;
    const otherWidth = otherColumn ? other.getBoundingClientRect().width : 0;
    const minimum = side === 'left' ? sidebarMin : WORKSPACE_MIN;
    const available = app.clientWidth - otherWidth - (otherColumn ? 2 : 1);
    const chats =
      split && !activity ? Math.min(splitMin, Math.max(280, available - minimum)) : loneMin;
    const maximum = Math.max(minimum, available - chats);
    const direction = (side === 'left' ? 1 : -1) * (config.layout.mirror ? -1 : 1);
    let next = { ...shownWidths, [side]: width, [otherSide]: otherWidth || shownWidths[otherSide] };
    const shield = document.createElement('div');
    shield.className = 'resize-shield';
    document.body.append(shield);
    document.body.classList.add('resizing');
    handle.dataset.dragging = '';
    const drag = (e: PointerEvent) => {
      if (e.pointerId !== pointer) return;
      const requested = width + (e.clientX - start) * direction;
      if (requested <= minimum - PANE_COLLAPSE_DISTANCE) {
        next = { ...next, [side]: minimum };
        stop();
        moving(() => togglePane(side));
        return;
      }
      const value = Math.max(minimum, Math.min(maximum, requested));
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
      if (showingSidebarView && side === 'left') {
        setSidebarViewWidth(next.left);
        return;
      }
      setWidths(showingSidebarView ? { ...widths, right: next.right } : next);
      windowStorage.setItem(`river-pilot-${side}`, String(next[side]));
      if (otherWidth && !showingSidebarView)
        windowStorage.setItem(`river-pilot-${otherSide}`, String(next[otherSide]));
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
  const dragSubthreadsCollapsedRef = useRef(collapsedSubthreads);
  useEffect(() => () => endSidebarDrag.current?.dispose(), []);
  const checkSidebarDrag = useEffectEvent((threads: Thread[]) => {
    const drag = endSidebarDrag.current;
    if (!drag) return;
    if (!drag.active()) {
      endSidebarDrag.current = undefined;
      return;
    }
    const next = threadDragStructure(threads);
    if (
      next !== dragStructureRef.current ||
      collapsedWarps !== dragCollapsedRef.current ||
      collapsedSubthreads !== dragSubthreadsCollapsedRef.current
    )
      drag.cancel();
  });
  useLayoutEffect(() => {
    checkSidebarDrag(stateRef.current.threads);
  }, [collapsedWarps, collapsedSubthreads, stateRef]);
  const previousSelectedRef = useRef(selected);
  useEffect(() => {
    if (selected === previousSelectedRef.current) return;
    previousSelectedRef.current = selected;
    if (selected) expandAncestors(selected);
  }, [selected, expandAncestors]);
  const pruneSubthreadsForThreads = useEffectEvent((threads: Thread[]) => {
    if (!loaded) return;
    const liveIds = new Set(threads.filter((entry) => !entry.deleted).map((entry) => entry.id));
    setCollapsedSubthreads((current) => {
      const next = pruneCollapsedSubthreads(current, liveIds);
      if (next !== current) writeCollapsedSubthreads(next);
      return next;
    });
  });
  useEffect(() => {
    pruneSubthreadsForThreads(stateRef.current.threads);
  }, [loaded, stateRef]);
  // Run thread-list reactions directly off the snapshot store so background thread
  // batches never force a root `App()` re-render.
  const onThreadsChange = useEffectEvent((snapshot: Snapshot) => {
    reconcile(hostThreads.current, pendingIntents.current.values());
    flushPlacementWaiting();
    threadDropBus.prune(
      new Set(snapshot.threads.filter((entry) => !entry.deleted).map((entry) => entry.id)),
    );
    pruneSplitForThreads(snapshot.threads);
    pruneSubthreadsForThreads(snapshot.threads);
    checkNotificationClick(snapshot);
    checkSidebarDrag(snapshot.threads);
  });
  useEffect(() => {
    let lastThreads = snapshotStore.get().threads;
    onThreadsChange(snapshotStore.get());
    return snapshotStore.subscribe(() => {
      const next = snapshotStore.get();
      if (next.threads === lastThreads) return;
      lastThreads = next.threads;
      onThreadsChange(next);
    });
  }, [snapshotStore]);
  const beginWarpSort = useCallback(
    (event: React.PointerEvent<HTMLDivElement>, warp: Warp, placement: Thread['placement']) => {
      if (
        event.button !== 0 ||
        placement === 'retired' ||
        renamingWarp ||
        warpFilter ||
        (event.target as HTMLElement).closest('button, input')
      )
        return;
      endSidebarDrag.current?.dispose();
      dragStructureRef.current = threadDragStructure(stateRef.current.threads);
      dragCollapsedRef.current = collapsedWarps;
      dragSubthreadsCollapsedRef.current = collapsedSubthreads;
      const source = event.currentTarget.closest<HTMLElement>('.warp')!;
      endSidebarDrag.current = dragSidebar({
        rememberEmpty,
        event: event.nativeEvent,
        source,
        kind: 'warp',
        lifted: (active) => {
          suppressClick.current = active;
        },
        // Beside a thread still being created, the warp moves once its host
        // has it, unless the drag ended first: timed out, or replaced by another.
        drop: ({ before }, ended) => {
          if (source.dataset.empty) return Promise.resolve();
          const move: Action = { action: 'move_warp', warp: warp.id, placement, before };
          // The drag owns the wait: it ends with the drag.
          return confirmedAction(move, ended).then(
            async () => {
              if (ended.aborted) return;
              const pending = pendingIntents.current;
              if (![...pending.values()].some((edit) => edit.moveOrder)) return act(move);
              const id = crypto.randomUUID();
              shareWarpOrder(dropShown(stateRef.current.threads), pending, move, id);
              try {
                return await act(move);
              } catch (error) {
                refuseMoveOrder(pending, id);
                throw error;
              } finally {
                const moves = [...pending.values()].filter((edit) => edit.moveOrder);
                if (moves.length) setState((current) => reapplyPending(current, moves));
                persistQueue();
              }
            },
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
    [
      renamingWarp,
      warpFilter,
      fail,
      collapsedWarps,
      collapsedSubthreads,
      stateRef,
      rememberEmpty,
      dropShown,
      setState,
      persistQueue,
    ],
  );
  const beginSort = useCallback(
    (event: React.PointerEvent<HTMLDivElement>, thread: Thread) => {
      if (
        event.button !== 0 ||
        renaming ||
        thread.placement === 'retired' ||
        thread.parent ||
        (event.target as HTMLElement).closest(
          '.thread-actions, .thread-prs, .thread-sims, .thread-needs-human, .thread-subthreads-toggle, input',
        )
      )
        return;
      const pinnedWarp =
        thread.placement !== 'backlog' && thread.delegate && thread.warp ? thread.warp : undefined;
      endSidebarDrag.current?.dispose();
      dragStructureRef.current = threadDragStructure(stateRef.current.threads);
      dragCollapsedRef.current = collapsedWarps;
      dragSubthreadsCollapsedRef.current = collapsedSubthreads;
      endSidebarDrag.current = dragSidebar({
        rememberEmpty,
        event: event.nativeEvent,
        source: event.currentTarget.closest<HTMLElement>('.thread-family')!,
        kind: 'thread',
        pinnedWarp,
        lifted: (active) => {
          suppressClick.current = active;
        },
        drop: ({ after, ahead, warp, slots }) =>
          moveNear(
            thread.id,
            after,
            ahead,
            thread.placement === 'backlog' ? thread.warp : (pinnedWarp ?? warp),
            slots,
          ),
        split: (target) => openSideBySide(target, thread.id),
        fail,
      });
    },
    [
      renaming,
      moveNear,
      fail,
      openSideBySide,
      collapsedWarps,
      collapsedSubthreads,
      stateRef,
      rememberEmpty,
    ],
  );
  // Dragging a pill out of a split's row ends the split as the drag starts;
  // the thread's own row then moves by the usual rules, so a drop on another
  // row's middle opens it beside that thread.
  const beginPillDrag = useCallback(
    (event: React.PointerEvent<HTMLDivElement>, thread: Thread) => {
      const currentRoots = readRoots();
      if (
        event.button !== 0 ||
        thread.parent ||
        thread.placement === 'retired' ||
        (event.target as HTMLElement).closest('.split-pill-close') ||
        // A warp filter that hides the thread's own row leaves nothing to
        // drag once the split ends; its pill still focuses on a click.
        !currentRoots.some((branch) => branch.thread.id === thread.id)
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
        ? snapshotStore.threadById(stateRef.current).get(partner)
        : undefined;
      const followWarp = thread.warp ?? null;
      const partnerPinned =
        Boolean(partnerThread?.delegate) &&
        Boolean(partnerThread?.warp) &&
        partnerThread!.warp !== followWarp;
      const before =
        host === thread.id && partner && !partnerPinned
          ? pairPlace(
              currentRoots
                .filter((branch) => branch.thread.placement === thread.placement)
                .map((branch) => branch.thread.id),
              thread.id,
              partner,
            )
          : undefined;
      const follow =
        partnerThread && before !== undefined
          ? {
              id: partnerThread.id,
              from: {
                warp: partnerThread.warp,
                placement: partnerThread.placement,
                hubRev: partnerThread.hubRev,
              },
              before,
              warp: followWarp,
            }
          : undefined;
      endSidebarDrag.current?.dispose();
      dragStructureRef.current = threadDragStructure(stateRef.current.threads);
      dragCollapsedRef.current = collapsedWarps;
      dragSubthreadsCollapsedRef.current = collapsedSubthreads;
      endSidebarDrag.current = dragSidebar({
        rememberEmpty,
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
        drop: async ({ after, ahead, warp, slots }) => {
          const defer = capabilities.current.includes('hub_rev');
          await moveNear(
            thread.id,
            after,
            ahead,
            thread.placement === 'backlog' ? thread.warp : (pinnedWarp ?? warp),
            slots,
            defer ? follow : undefined,
          );
          if (follow && !defer)
            setTimeout(() => moveBefore(follow.id, follow.before, follow.warp), FOLLOW_MS);
        },
        split: (target) => {
          openSideBySide(target, thread.id);
          if (!follow) return;
          // Opening a split doesn't move a row, so there's no reply to wait for.
          const place = () => moveBefore(follow.id, follow.before, follow.warp);
          if (capabilities.current.includes('hub_rev')) place();
          else setTimeout(place, FOLLOW_MS);
        },
        fail,
      });
    },
    [
      moveNear,
      moveBefore,
      fail,
      openSideBySide,
      splitStore,
      readRoots,
      snapshotStore,
      stateRef,
      rememberEmpty,
      collapsedWarps,
      collapsedSubthreads,
    ],
  );
  const swallowSortedClick = useCallback((e: React.MouseEvent) => {
    if (suppressClick.current) {
      e.preventDefault();
      e.stopPropagation();
    }
  }, []);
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
  const openThreadMenu = useCallback(
    (id: string, x: number, y: number, row?: Element) => {
      menuRow.current = row;
      setMenu({ id, x, y });
      void loadViews();
    },
    [loadViews],
  );
  const [sidebarScope, setSidebarScope] = useState<ThemeSidebarScope | null>(null);
  const handleSidebarScopeChange = useCallback((scope: ThemeSidebarScope | null) => {
    setSidebarScope((prev) => (sameSidebarScope(prev, scope) ? prev : scope));
    setMenu((current) => {
      if (!current?.fromSidebarView) return current;
      if (!scope) return undefined;
      if (current.warp) return scope.warps.has(current.id) ? current : undefined;
      return scope.threads.has(current.id) ? current : undefined;
    });
  }, []);
  const openSidebarThreadMenu = useCallback(
    (id: string, x: number, y: number, row?: Element, extraAction?: ThreadMenuExtraAction) => {
      menuRow.current = row;
      setMenu({
        id,
        x,
        y,
        fromSidebarView: true,
        sidebarVisitKey,
        sidebarScopeRevision: sidebarExtension?.scopeRevision?.(),
        extraAction,
      });
      void loadViews();
    },
    [loadViews, sidebarExtension, sidebarVisitKey],
  );
  const openSidebarWarpMenu = useCallback(
    (id: string, x: number, y: number) => {
      setMenu({
        id,
        x,
        y,
        warp: true,
        fromSidebarView: true,
        sidebarVisitKey,
        sidebarScopeRevision: sidebarExtension?.scopeRevision?.(),
      });
    },
    [sidebarExtension, sidebarVisitKey],
  );
  const createInSidebarWarp = useCallback(
    (warpId: string) => createQuick(warpId, undefined, false, undefined, true).catch(fail),
    [createQuick, fail],
  );
  useEffect(() => {
    if (!showingSidebarView) {
      setSidebarScope(null);
      setMenu((current) => (current?.fromSidebarView ? undefined : current));
      return;
    }
    setMenu((current) =>
      current?.fromSidebarView && current.sidebarVisitKey !== sidebarVisitKey ? undefined : current,
    );
  }, [showingSidebarView, sidebarVisitKey]);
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
  // A row reads these only from event handlers. Keep the latest committed
  // closures without making every navigation invalidate all sibling rows.
  const handlers = {
    beginSort,
    swallowSortedClick,
    openFromSidebar,
    openInWindow,
    openThreadMenu,
    setRenaming,
    closeThread,
    place,
    toggleSubthreads,
    expandSubthreads,
    fail,
  };
  const rowHandlers = useRef(handlers);
  useLayoutEffect(() => {
    rowHandlers.current = handlers;
  });
  const threadActions = useCallback(
    (t: Thread) => <ThreadActions t={t} closes={offersClose(t, closable)} handlers={rowHandlers} />,
    [closable],
  );
  const renameField = useCallback(
    (t: Thread) => {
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
    },
    [renaming, commit],
  );
  const selectMenuThread = useCallback(
    (s: Snapshot) => {
      if (!menu || menu.warp || menu.pair) return undefined;
      if (
        menu.fromSidebarView &&
        (!showingSidebarView ||
          menu.sidebarVisitKey !== sidebarVisitKey ||
          !sidebarScope?.threads.has(menu.id))
      )
        return undefined;
      return snapshotStore.threadById(s).get(menu.id);
    },
    [snapshotStore, menu, showingSidebarView, sidebarVisitKey, sidebarScope],
  );
  const menuThread = useSnapshot(snapshotStore, selectMenuThread);
  const menuWarp =
    menu?.warp &&
    (!menu.fromSidebarView ||
      (showingSidebarView &&
        menu.sidebarVisitKey === sidebarVisitKey &&
        sidebarScope?.warps.has(menu.id)))
      ? warps.find((w) => w.id === menu.id)
      : undefined;
  const openPanePalette = useCallback(
    (threadId: string, focused: boolean, selectModel?: string, anchor?: DOMRect) => {
      if (!focused) focusPane(threadId);
      setModelAnchor(anchor);
      setPaletteSelect(selectModel);
      setPalette(true);
    },
    [focusPane],
  );
  const openPaneDebug = useCallback(
    (threadId: string, focused: boolean) => {
      if (!focused) focusPane(threadId);
      setDebugPanel(true);
    },
    [focusPane],
  );
  const placeRecordPane = useCallback(
    (placement: 'beside' | 'takeover') => {
      // Moved to a sidebar, the tabs show there: an open sidebar, not
      // a closed one that leaves nothing on screen. Expanded from a
      // sidebar with an open tab, keep that tab in front rather than
      // hiding the workspace behind the chat.
      if (placement === 'beside') workspacePanes.set(selectedRef.current, true);
      else setChatFront(paneTabs === 0);
      paneStart.set(placement);
    },
    [workspacePanes, paneTabs],
  );
  const revealActiveWorkspace = useCallback(
    (keyboard?: boolean) => revealWorkspace(selectedRef.current, keyboard),
    [revealWorkspace],
  );
  const openRecordPalette = useCallback(() => {
    setModelAnchor(undefined);
    setPaletteSelect(undefined);
    setPalette(true);
  }, []);
  const openSettingsTarget = useCallback(
    (target?: SettingTarget) => setSettings(target ?? 'general'),
    [],
  );
  const openEndpoints = useCallback(
    (providerId?: string) =>
      setSettings(providerId ? { page: 'endpoints', providerId } : 'endpoints'),
    [],
  );
  const openHostsSettings = useCallback(() => setSettings('hosts'), []);
  const chooseFolder = useCallback((id: string) => setChangingWorkspace(id), []);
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
  const hiddenInbox = (!leftVisible || showingSidebarView) && waiting > 0 && (
    <span className="destination-count" aria-label={`${waiting} waiting on you`}>
      {waiting}
    </span>
  );
  /**
   * The sidebar's title-bar button, on `side` of the window: it shows and hides the workspace
   * pane as a sidebar. While the expanded tab strip shows in the chat's place there is no sidebar
   * to show or hide, so it is disabled; the strip's button moves the tabs back to a sidebar. On a
   * page such as History the strip is away, and the button still brings the workspace back.
   */
  const paneButton = (side: 'left' | 'right') => {
    if (setupHidesList || (takeover && layout !== 'wide')) return null;
    const sidebarOpen = !takeover && rightVisible;
    const buttonLabel = sidebarOpen ? `Hide ${side} pane` : `Show ${side} pane`;
    return (
      <button
        className="pane-toggle"
        aria-label={buttonLabel}
        title={
          tabsUp
            ? 'The tabs are expanded: move them to a sidebar from the end of the tab strip'
            : `Workspace pane ${label(config, 'toggle_record')}`
        }
        disabled={tabsUp}
        onClick={(e) => {
          const keyboard = e.detail === 0;
          moving(() => togglePane('right', keyboard));
        }}
      >
        <PaneIcon side={side} />
        {/* Put away, the pane says how many tabs it holds. */}
        {!takeover && !rightVisible && !activity && paneTabs > 0 && (
          <span className="pane-count" aria-label={`${paneTabs} open tabs`}>
            {paneTabs}
          </span>
        )}
      </button>
    );
  };
  /** The thread list's title-bar button, on `side` of the window. */
  // No thread list while the setup wizard fills the window alone, so no way to show it.
  const listButton = (side: 'left' | 'right') =>
    setupHidesList ? null : (
      <button
        className="pane-toggle"
        aria-label={leftVisible ? `Hide ${side} pane` : `Show ${side} pane`}
        title={`${showingSidebarView && sidebarExtension ? sidebarExtension.title : 'Thread list'} ${label(config, 'toggle_sidebar')}`}
        onClick={(e) => {
          const keyboard = e.detail === 0;
          moving(() => togglePane('left', keyboard));
        }}
      >
        <PaneIcon side={side} />
      </button>
    );
  const canUpdate =
    !!updates.status &&
    !updates.status.development &&
    !updates.status.renamedInstance &&
    !updates.status.packageManager &&
    !updates.status.clientOnly;
  const checkUpdate = canUpdate ? () => void updates.check() : undefined;
  const content = (
    <div
      className="app"
      ref={appRoot}
      onContextMenu={(event) => appContentMenu.current?.handleContextMenu(event)}
      inert={devDebug && debugPanel}
      data-mirror={mirror ? 'true' : 'false'}
      data-layout={layout}
      data-sheet={sheet}
      data-sidebar-view={openSidebarView ? (showingSidebarView ? 'open' : 'available') : undefined}
      data-left={leftVisible ? 'shown' : 'hidden'}
      data-right={rightVisible ? 'shown' : 'hidden'}
      data-pane={takeover && !activity ? 'takeover' : 'beside'}
      data-full-screen={fullScreen}
      data-maximized={customHeader && windowMaximized ? 'true' : undefined}
      style={
        {
          gridTemplateColumns: columns(shownWidths),
          '--left-width': `${shownWidths.left}px`,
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
            const destination = steps[direction];
            const name = direction === 'back' ? 'Back' : 'Forward';
            const shortcut = label(
              config,
              direction === 'back' ? 'navigate_back' : 'navigate_forward',
            );
            return (
              <HistoryButton
                key={direction}
                direction={direction}
                disabled={direction === 'back' ? !canGoBack : !canGoForward}
                here={navigationState.current}
                title={[
                  !settingUp && destination ? `${name} to ${destinationTitle(destination)}` : name,
                  shortcut && `(${shortcut})`,
                ]
                  .filter(Boolean)
                  .join(' ')}
                go={() => goHistory(direction)}
                places={() =>
                  settingUp
                    ? []
                    : navigation
                        .places(direction, passesOver)
                        .slice(0, HISTORY_PLACES)
                        .map((entry) => ({
                          label: destinationTitle(entry),
                          run: () => goHistory(direction, entry),
                        }))
                }
              />
            );
          })}
          {customHeader && (
            <CustomMenuBar
              config={config}
              hasThread={!!thread}
              undoMove={undoMenu}
              canOpenFile={!!thread && isLocal(thread)}
              canSplit={!!thread && !activity && thread.placement !== 'retired'}
              inSplit={!!split && !activity}
              canNavigateBack={canGoBack}
              canNavigateForward={canGoForward}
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
          {/* Not during setup, nor in a window on someone else's daemon, nor for one from before Iroh. */}
          {initialized && !settingUp && !sharedClient && config.connections !== undefined && (
            <PhonesButton
              connections={config.connections}
              hostedRelays={config.hostedRelays}
              moving={config.phonesMoving ?? undefined}
              movingOn={config.phones?.enabled}
              iosApp={presets?.find((preset) => preset.iosAppUrl)}
              openSettings={menuOpenSettings}
              fail={fail}
            />
          )}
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
      <aside
        className="sidebar"
        data-empty-setup={setupHidesList || undefined}
        onClickCapture={menu ? () => setMenu(undefined) : undefined}
        {...sidebarFileDrop}
      >
        {!showingSidebarView && warpFilter && (
          <div className="sidebar-warp-filter" data-warp-filter={warpFilter}>
            <span>{warps.find((warp) => warp.id === warpFilter)?.name ?? 'Unavailable warp'}</span>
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
                className={`chief-icon${chief && chief.id === thread?.id && !activity ? ' selected' : ''}${offerChief ? ' hinted' : ''}`}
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
                  aria-current={chief && chief.id === thread?.id && !activity ? 'page' : undefined}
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
                {offerChief &&
                  leftVisible &&
                  !workspaceRequired &&
                  !(welcome && !welcome.dismissed) && (
                    <ChiefHint anchor={chiefMark}>
                      <DelegateMark size={28} className="chief-hint-mark" />
                      <span className="chief-hint-text">
                        <strong>Set up a Chief of Staff</strong>
                        <span>
                          It acts for you across your threads and asks only what needs you.
                        </span>
                      </span>
                      {label(config, 'open_chief') && (
                        <kbd className="chief-hint-key" title="Opens it from anywhere">
                          {label(config, 'open_chief')}
                        </kbd>
                      )}
                      <span className="chief-hint-actions">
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
                        <button type="button" onClick={dismissChiefHint}>
                          Not now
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
            setQuery={(next) => {
              setQuery(next);
              if (next.trim() && showingSidebarView) closeSidebarView();
            }}
            shortcut={label(config, 'open_search')}
          />
          {openSidebarView && sidebarExtension && (
            <button
              type="button"
              className="sidebar-view-entry"
              aria-label={
                showingSidebarView
                  ? sidebarExtension.closeAriaLabel
                  : sidebarExtension.openAriaLabel
              }
              aria-pressed={showingSidebarView}
              data-active={showingSidebarView || undefined}
              title={showingSidebarView ? sidebarExtension.closeTitle : sidebarExtension.openTitle}
              onKeyDown={preventSidebarViewRepeat}
              onClick={showingSidebarView ? closeSidebarView : openSidebarView}
            >
              {sidebarExtension.label}
            </button>
          )}
        </div>
        {sidebarRoute && sidebarExtension && leftVisible && (
          <ThemeSidebarBridge
            key={sidebarVisitKey}
            extension={sidebarExtension}
            host={sidebarRoute.host}
            store={snapshotStore}
            warp={sidebarRoom}
            warps={warps}
            highlightedId={sidebarRoute.highlight}
            current={
              !activity && thread && !thread.deleted && !selectionPending && isLocal(thread)
                ? thread.id
                : ''
            }
            isCurrent={currentSidebarView}
            held={allHeldAnswers}
            resolved={resolvedControls}
            session={session}
            online
            fresh
            onWarp={enterSidebarRoom}
            onBack={leaveSidebarRoom}
            onClose={closeSidebarView}
            onVisit={visitSidebarThread}
            onThreadMenu={openSidebarThreadMenu}
            onWarpMenu={openSidebarWarpMenu}
            onCreateInWarp={createInSidebarWarp}
            onScopeChange={handleSidebarScopeChange}
          />
        )}
        <ThreadList hidden={showingSidebarView}>
          <SidebarThreads
            store={snapshotStore}
            selectionStore={selectionStore}
            searching={searching}
            searchPane={searchPane}
            searchBox={searchBox}
            query={query}
            setQuery={setQuery}
            warps={warps}
            warpFilter={warpFilter}
            config={config}
            pairShown={split && !activity && sideThread ? split : undefined}
            focus={focus}
            setFocus={setFocus}
            needsTab={needsTab}
            backlog={backlog}
            setBacklog={setBacklog}
            retired={retired}
            setRetired={setRetired}
            unfolded={unfolded}
            setUnfolded={setUnfolded}
            emptySlots={emptySlots}
            collapsedWarps={collapsedWarps}
            setWarpCollapsed={setWarpCollapsed}
            collapsedSubthreads={collapsedSubthreads}
            expandAncestors={expandAncestors}
            foldClock={foldClock}
            foldIdle={foldIdle}
            draggedOut={draggedOut}
            pendingFlags={pendingFlags}
            confirmingMoveId={confirmingMove?.thread.id}
            unconfirmed={unconfirmed}
            unanswered={unanswered}
            lostCreates={lostCreates}
            closable={closable}
            titles={titles}
            allHeldAnswers={allHeldAnswers}
            resolvedControls={resolvedControls}
            agentSimulatorCalls={agentSimulatorCalls}
            renaming={renaming}
            renamingWarp={renamingWarp}
            setRenamingWarp={setRenamingWarp}
            rowHandlers={rowHandlers}
            threadActions={threadActions}
            renameField={renameField}
            openThreadMenu={openThreadMenu}
            setMenu={setMenu}
            beginPillDrag={beginPillDrag}
            beginWarpSort={beginWarpSort}
            swallowSortedClick={swallowSortedClick}
            focusPane={focusPane}
            closeSideClicked={closeSideClicked}
            unsplitClicked={unsplitClicked}
            createQuick={createQuick}
            openLinkedThread={openLinkedThread}
            closeSheet={closeSheet}
            setRevealRequest={setRevealRequest}
            navigate={navigate}
            fail={fail}
          />
        </ThreadList>
        {(bar.moves.length > 0 || bar.message) && (
          <PlacementUndoBar
            {...bar}
            unanswered={unanswered}
            retry={(id) => {
              parkedIntents.current.delete(id);
              pumpIntents();
            }}
          />
        )}
      </aside>
      {showingSidebarView && sidebarExtension && leftColumn ? (
        <ThemeSidebarDivider
          extension={sidebarExtension}
          minimum={sidebarMin}
          chatMinimum={split && !activity ? splitMin : loneMin}
          mirror={mirror}
          resize={(e) => resize('left', e)}
          onWidth={setSidebarViewWidth}
        />
      ) : (
        <div
          role="separator"
          aria-label="Resize sidebar"
          className="splitter"
          onPointerDown={(e) => resize('left', e)}
        />
      )}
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
        <UpdateSuggestion checkUpdate={checkUpdate} />
        <NoticeCards
          notices={[...notices, ...appNotices, ...shortcutNotices]}
          fail={fail}
          settingUp={settingUp}
          config={config}
          openProviders={() => setSettings('endpoints')}
          openHosts={() => setSettings('hosts')}
          checkUpdate={checkUpdate}
          dismissApp={(id) =>
            id === appNotice(SHORTCUTS_NOT_APPLIED).id
              ? setKeyErrorsDismissed(keyErrors)
              : setAppNotices((shown) => shown.filter((notice) => notice.id !== id))
          }
        />
        <RenderFailure part="conversation" resetKey={thread?.id}>
          {settingUp && workspaceOnly ? (
            <SetupAppearance
              prepare={workspaceRequired ? (launched?.root ?? '') : undefined}
              next={() => setWorkspaceOnly(false)}
            />
          ) : !initialized ? null : destination ? (
            <DraftRecovery value={draftRecovery}>
              <OpenThread.Provider value={openLinkedThread}>
                <ThreadTitles.Provider value={titles}>
                  <ThreadDirectory.Provider value={directory}>
                    <WithSnapshot store={snapshotStore}>
                      {(snap) => (
                        <DestinationPage
                          destination={destination}
                          needs={snap.needsHuman}
                          items={snap.items}
                          threads={snap.threads}
                          warps={warps}
                          select={select}
                          openNeed={openNeed}
                          dates={workDates}
                          setDates={setWorkDates}
                          fail={fail}
                        />
                      )}
                    </WithSnapshot>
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
                          const revealHere = reveals[shown.id];
                          return (
                            <RenderFailure part="thread" resetKey={shown.id}>
                              <ThreadFiles thread={shown}>
                                <Actions.Provider value={chatActions}>
                                  <ThreadChatSlot
                                    store={snapshotStore}
                                    autoFocus={autoFocusChat}
                                    key={revealHere ? `${shown.id}:${revealHere.nonce}` : shown.id}
                                    reveal={revealHere?.itemId}
                                    revealNeed={revealHere?.needId}
                                    revealLatest={
                                      !!revealHere &&
                                      !revealHere.itemId &&
                                      revealHere.openAt === undefined
                                    }
                                    openAt={revealHere?.openAt}
                                    fileDrop={paneDrop ?? registerFileDrop}
                                    threadDrop={registerThreadDrop}
                                    fork={
                                      forking || shown.setup || shown.provisional
                                        ? undefined
                                        : pickForkHost
                                    }
                                    discard={discardCreated}
                                    chooseFolder={chooseFolderForFailedCreate}
                                    thread={shown}
                                    config={config}
                                    transcripts={transcripts}
                                    save={save}
                                    fail={fail}
                                    onOpenPalette={openPanePalette}
                                    stopping={stopping.has(shown.id)}
                                    focused={focused}
                                    devDebug={devDebug}
                                    onOpenNextMessageDebug={devDebug ? openPaneDebug : undefined}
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
          ) : welcome && !welcome.dismissed ? (
            <Welcome
              prepare={workspaceRequired ? (launched?.root ?? '') : undefined}
              config={config}
              presets={presets}
              addProvider={setAddingProvider}
              providers={() => setSettings('endpoints')}
              setUp={setUpWelcome}
              startFirstThread={async () => !!(await createQuick())}
              dismiss={dismissWelcome}
            />
          ) : (
            <div className="welcome" data-tauri-drag-region="deep">
              <NewThreadBar
                start={startThread}
                fail={fail}
                autoFocus={autoFocusChat}
                direction={config.chatDirection?.mode ?? 'ltr'}
              />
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
                        <RecordPaneSlot
                          key={thread?.id ?? ''}
                          actionsTarget={settingUp ? null : workspaceActions}
                          findRef={workspaceFindRef}
                          visible={rightVisible}
                          inSheet={sheet === 'workspace'}
                          tabCount={setPaneTabs}
                          placePane={placeRecordPane}
                          roomForSidebar={layout === 'wide'}
                          takeover={takeover}
                          showChat={showChat}
                          revealChat={revealChat}
                          config={config}
                          warps={warps}
                          threads={structuralThreads}
                          liveThreads={snapshotStore.threadsSource}
                          needsHuman={needsHuman}
                          openNeed={openNeed}
                          openWarp={openWarp}
                          statusEvent={
                            statusEvent?.recordThreadId === thread?.id ? statusEvent : undefined
                          }
                          openStatusEvent={openStatusEvent}
                          reveal={revealActiveWorkspace}
                          hide={hideWorkspace}
                          thread={thread}
                          openPalette={openRecordPalette}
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
          blocked={setupAnswer?.blocked}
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
      <UsagePrompt usage={promptUsage(usageShown)} answer={answerUsage} />
      <Toast />
      <InstantTooltip />
      <LinkHoverBar />
      <TraySync
        store={snapshotStore}
        initialized={initialized}
        closable={closable}
        allHeldAnswers={allHeldAnswers}
        resolvedControls={resolvedControls}
        viewedId={viewedId}
        markedUnread={markedUnread}
        fail={fail}
      />
      {!settingUp && (
        <StatusDock>
          <StatusBarSlot
            store={snapshotStore}
            chatgpt={chatgptOffered ? chatgpt : undefined}
            attach={attach}
            refreshAll={refreshAll}
            thread={thread}
            config={config}
            home={home}
            fail={fail}
            openEndpoints={openEndpoints}
            openHosts={openHostsSettings}
            chooseFolder={chooseFolder}
            updates={updates}
          />
        </StatusDock>
      )}
      {importing && <ImportDialog close={() => setImporting(false)} />}
      {creating && (!workspaceRequired || Boolean(creating.host)) && (
        <WithSnapshot store={snapshotStore}>
          {(snap) => (
            <NewThread
              loadingSettings={!loaded}
              importSessions={() => {
                setCreating(false);
                setImporting(true);
              }}
              initialHost={creating.host}
              initialWarp={creating.warp}
              defaultWorkspace={config.defaultWorkspace}
              threads={snap.threads}
              warps={warps}
              project={launched}
              model={config.defaultModel}
              effort={config.defaultEffort}
              config={config}
              extensionMetadata={extensionMetadata}
              close={() => setCreating(false)}
              created={(t) => {
                if (t.warp) setWarpCollapsed(t.warp, false);
                setState((s) =>
                  applyMetadataEvent(s, { kind: 'thread', threadId: t.id, thread: t }),
                );
                showCreated(t.id);
                setCreating(false);
              }}
            />
          )}
        </WithSnapshot>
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
        <WarpDialog
          target={warpDialog}
          warps={warps}
          beforeAssign={(id) => {
            cancelFollow(id);
            persistQueue();
          }}
          close={() => setWarpDialog(undefined)}
        />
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
        <WithSnapshot store={snapshotStore}>
          {(snap) => (
            <PlacementConfirm
              key={confirmingMove.key}
              thread={
                snapshotStore.threadById(snap).get(confirmingMove.thread.id) ??
                confirmingMove.thread
              }
              unused={offersClose(confirmingMove.thread, closable)}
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
        </WithSnapshot>
      )}
      {killThread && (
        <KillDialog
          thread={killThread}
          choose={(choice) => kill(killThread.id, choice)}
          close={() => setKilling(undefined)}
        />
      )}
      {history && (
        <WithSnapshot store={snapshotStore}>
          {(snap) => (
            <SubagentHistory
              parent={snapshotStore.threadById(snap).get(history.id) ?? history}
              threads={snap.threads}
              close={() => setHistory(undefined)}
              select={select}
            />
          )}
        </WithSnapshot>
      )}
      {addingProvider && presets && (
        <SetupAddProvider
          config={config}
          presets={presets}
          opening={addingProvider}
          chatgpt={chatgpt}
          setUp={setUpWelcome}
          close={() => setAddingProvider(null)}
          fail={fail}
        />
      )}
      {settings && (
        <WithSnapshot store={snapshotStore}>
          {(snap) => (
            <Settings
              config={config}
              configPath={configPath}
              updates={updates}
              chatgpt={chatgpt}
              section={settings}
              threads={snap.threads}
              warps={warps}
              sharedClient={sharedClient}
              close={() => setSettings(false)}
              fail={fail}
            />
          )}
        </WithSnapshot>
      )}
      {updates.open && <UpdateDialog updates={updates} />}
      {commandPalette && (
        <WithSnapshot store={snapshotStore}>
          {(snap) => (
            <ThreadTitles.Provider value={titles}>
              <CommandPalette
                config={config}
                threads={snap.threads}
                thread={thread}
                fileThread={
                  paletteSeed?.threadId
                    ? snapshotStore.threadById(snap).get(paletteSeed.threadId)
                    : undefined
                }
                split={!!split}
                needs={activeNeeds}
                select={(id) => {
                  const target = snapshotStore.threadById(stateRef.current).get(id);
                  if (target?.warp) setWarpCollapsed(target.warp, false);
                  select(id);
                }}
                openInWindow={openInWindow}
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
            </ThreadTitles.Provider>
          )}
        </WithSnapshot>
      )}
      {devDebug && debugPanel && (
        <WithSnapshot store={snapshotStore}>
          {(snap) => (
            <DebugPanel thread={thread} threads={snap.threads} close={() => setDebugPanel(false)} />
          )}
        </WithSnapshot>
      )}
      {palette && thread && (
        <WithSnapshot store={snapshotStore}>
          {(snap) => (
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
                  [thread, ...snap.threads.filter((t) => t.placement === 'active')].map(
                    (t) => t.model || config.defaultModel,
                  ),
                ),
              ]}
              key={thread.id}
              anchor={modelAnchor}
              used={
                modelAnchor
                  ? snap.threads
                      .filter((t) => !t.parent && !t.deleted && fileHost(t) === fileHost(thread))
                      .map((t) => ({ model: t.model, at: t.userModelAt ?? t.lastUsedAt ?? '' }))
                      .sort((a, b) => b.at.localeCompare(a.at))
                      .map((t) => t.model)
                      .filter(Boolean)
                  : undefined
              }
              select={paletteSelect}
              onPreviewEffort={(level, chosen) => {
                if (!chosen) setEffortPreview(thread.id, level);
                else if (level) holdEffortPreview(thread.id, level);
                else releaseEffortPreview(thread.id);
              }}
              openProviders={sharedClient ? undefined : () => setSettings('endpoints')}
              addProvider={
                sharedClient
                  ? undefined
                  : () => setSettings({ page: 'endpoints', addProvider: true })
              }
              close={() => {
                setPalette(false);
                setModelAnchor(undefined);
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
                  .then(() => clearFirstRoute(thread.id, model))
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
        </WithSnapshot>
      )}
      <WithSnapshot store={snapshotStore}>
        {(snap) => (
          <ThreadMenus
            open={
              menu &&
              menuThread && {
                x: menu.x,
                y: menu.y,
                thread: menuThread,
                extraAction: menu.extraAction,
                guard: menu.fromSidebarView
                  ? (parentId?: string) =>
                      currentSidebarView() &&
                      menu.sidebarVisitKey === sidebarVisitKey &&
                      sidebarExtension?.scopeRevision?.() === menu.sidebarScopeRevision &&
                      Boolean(sidebarScope?.isAdmitted('thread', menu.id)) &&
                      (!parentId || Boolean(sidebarScope?.isAdmitted('thread', parentId)))
                  : undefined,
              }
            }
            host={{
              config,
              selected: thread,
              activity,
              split,
              threads: snap.threads,
              allowedParents: menu?.fromSidebarView
                ? (sidebarScope?.threads ?? new Set<string>())
                : undefined,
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
              openInWindow,
              // From a row's own menu, in that row; from the menu bar, whose thread's row may be
              // hidden anywhere (a fold, a filter, a closed section, a split, a hidden sidebar), in a
              // dialog of its own.
              rename: (target, inRow) =>
                inRow && !showingSidebarView
                  ? setRenaming({ id: target.id, value: target.title })
                  : setRenameDialog(target),
              pickForkHost,
              openLinkedThread,
              openDocument: (target, kind) => {
                navigate({ thread: target.id, document: { id: kind, kind } });
                // Once the move is made, which by itself leaves a closed pane closed.
                revealWorkspace(target.id);
              },
              sleep: setSleeping,
              subthreadHistory: setHistory,
              // Closes the menu only if it is still this thread's.
              moveUnder: (target, parent) =>
                act({ action: 'set_parent', id: target.id, parent }).then(() =>
                  setMenu((current) => (current?.id === target.id ? undefined : current)),
                ),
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
        )}
      </WithSnapshot>
      {forkPick && (
        <WithSnapshot store={snapshotStore}>
          {(snap) => {
            const source = snapshotStore.threadById(snap).get(forkPick.id);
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
          }}
        </WithSnapshot>
      )}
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
        <WithSnapshot store={snapshotStore}>
          {(snap) => {
            const warpRoots = threadTree(
              snap.threads.filter((entry) => !entry.deleted && entry.warp === menuWarp.id),
            ).filter((branch) => branch.thread.placement === 'active');
            const splitIds =
              split && !activity && sideThread ? new Set([split.left, split.right]) : undefined;
            const subthreads = warpSubthreadsState(
              warpRoots,
              selected,
              collapsedSubthreads,
              splitIds,
            );
            return (
              <ContextMenu x={menu.x} y={menu.y}>
                {!showingSidebarView && subthreads.hasSubthreads && (
                  <button
                    role="menuitem"
                    onClick={() => {
                      if (collapsedWarps.has(menuWarp.id)) setWarpCollapsed(menuWarp.id, false);
                      toggleWarpSubthreadsCollapsed(warpRoots, selected, splitIds);
                    }}
                  >
                    {subthreads.allCollapsed ? 'Expand all subthreads' : 'Collapse all subthreads'}
                  </button>
                )}
                <button
                  role="menuitem"
                  onClick={() => {
                    if (
                      menu.fromSidebarView &&
                      (!currentSidebarView() ||
                        menu.sidebarVisitKey !== sidebarVisitKey ||
                        sidebarExtension?.scopeRevision?.() !== menu.sidebarScopeRevision ||
                        !sidebarScope?.isAdmitted('warp', menuWarp.id))
                    ) {
                      setMenu(undefined);
                      return;
                    }
                    setWarpDialog({ warp: menuWarp });
                  }}
                >
                  Edit warp…
                </button>
                <hr />
                <button
                  role="menuitem"
                  onClick={() => {
                    if (
                      menu.fromSidebarView &&
                      (!currentSidebarView() ||
                        menu.sidebarVisitKey !== sidebarVisitKey ||
                        sidebarExtension?.scopeRevision?.() !== menu.sidebarScopeRevision ||
                        !sidebarScope?.isAdmitted('warp', menuWarp.id))
                    ) {
                      setMenu(undefined);
                      return;
                    }
                    void act({ action: 'delete_warp', warp: menuWarp.id }).catch(fail);
                  }}
                >
                  Dissolve
                </button>
              </ContextMenu>
            );
          }}
        </WithSnapshot>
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
                  <OpenSettings value={openSettingsTarget}>
                    <ProviderSetup value={providerSetup}>
                      <NeedsShown value={reportNeedsShown}>
                        <RepoUrls value={repoUrls ?? noRepoUrls}>
                          <SetupBack value={offerSetupBack}>
                            <SetupPresets value={presets}>
                              <SharedClient value={sharedClient}>{content}</SharedClient>
                            </SetupPresets>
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

interface SidebarHandlers {
  beginSort(event: React.PointerEvent<HTMLDivElement>, thread: Thread): void;
  swallowSortedClick(event: React.MouseEvent): void;
  openFromSidebar(id: string): void;
  openInWindow(id: string): void;
  openThreadMenu(id: string, x: number, y: number, row: Element): void;
  setRenaming(value: { id: string; value: string }): void;
  closeThread(id: string): void;
  place(thread: Thread, placement: Thread['placement'], from: Element): Promise<unknown>;
  toggleSubthreads(id: string): void;
  expandSubthreads(id: string): void;
  fail(error: unknown): void;
}

interface ThreadActionProps {
  t: Thread;
  closes: boolean;
  handlers: RefObject<SidebarHandlers>;
}

function ThreadActions({ t, closes, handlers }: ThreadActionProps) {
  return (
    <div className="thread-actions" onClick={(event) => event.stopPropagation()}>
      {movable(t) &&
        PLACEMENTS.filter((entry) => entry.placement !== t.placement).map((entry) => (
          <button
            key={entry.placement}
            aria-label={`${entry.placement === 'retired' && closes ? 'Close' : entry.verb} ${t.title}`}
            title={
              entry.placement === 'retired' && closes
                ? 'Close unused thread without saving it'
                : t.parent
                  ? `${entry.verb}, as a thread independent of its parent`
                  : entry.verb
            }
            onClick={(event) => {
              const { closeThread, place, fail } = handlers.current;
              if (entry.placement === 'retired' && closes) closeThread(t.id);
              else void place(t, entry.placement, event.currentTarget).catch(fail);
            }}
          >
            <svg viewBox="0 0 14 14" width="12" height="12" aria-hidden="true">
              {entry.placement === 'retired' && closes ? (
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

interface SidebarThreadProps extends ThreadActionProps {
  rowWarp?: Warp;
  compact: boolean;
  nested: boolean;
  working: number;
  ready: number;
  blocked: number;
  waitingOn?: string;
  inboxPending: number;
  alerts: number;
  unread: boolean;
  draft: boolean;
  parent?: string;
  edits?: ThreadActivity;
  needs: number;
  hasSubthreads: boolean;
  subthreadsCollapsed: boolean;
  hiddenSubthreadCount: number;
  hiddenSubthreadNeeds: number;
  current: boolean;
  rowSelected: boolean;
  pendingFlags?: ReadonlySet<string>;
  confirming: boolean;
  pending?: string;
  quiet: boolean;
  rename?: ReactNode;
}

// Pass only this row's values, not the maps and branch objects rebuilt by App.
const SidebarThread = memo(function SidebarThread({
  t,
  rowWarp,
  compact,
  nested,
  working,
  ready,
  blocked,
  waitingOn,
  inboxPending,
  alerts,
  unread,
  draft,
  parent,
  edits,
  needs,
  hasSubthreads,
  subthreadsCollapsed,
  hiddenSubthreadCount,
  hiddenSubthreadNeeds,
  current,
  rowSelected,
  pendingFlags,
  confirming,
  pending,
  quiet,
  rename,
  closes,
  handlers,
}: SidebarThreadProps) {
  const counts = { working, ready, blocked };
  const summary = [
    counts.working ? `${counts.working} working` : '',
    counts.ready ? `${counts.ready} awaiting review` : '',
    counts.blocked ? `${counts.blocked} needs attention` : '',
  ]
    .filter(Boolean)
    .join(' · ');
  const waitLabel = waitingOn ?? 'Waiting on threads';
  const status = t.sleep
    ? sleepLabel(t.sleep)
    : t.delegation === 'finished'
      ? 'Finished'
      : t.status === 'delegating' && waitingOn
        ? [waitLabel, summary].filter(Boolean).join(' · ')
        : (t.status === 'idle' || t.status === 'delegating') && summary
          ? summary
          : t.delegation === 'result_ready' && !t.acknowledged && t.status === 'idle'
            ? 'Awaiting parent review'
            : t.status === 'running'
              ? workingLabel(t)
              : t.status === 'delegating'
                ? waitLabel
                : t.status === 'idle' && t.queuePaused && inboxPending
                  ? `paused · ${inboxPending} waiting`
                  : t.status === 'idle' && waitingOn && !t.nudge?.task
                    ? waitingOn
                    : t.status;
  const totalNeeds = needs + hiddenSubthreadNeeds;
  const needsLabel =
    totalNeeds > 0
      ? hiddenSubthreadNeeds > 0 && needs === 0
        ? `${totalNeeds} ${totalNeeds === 1 ? 'needs' : 'need'} you in subthreads · Expand`
        : `${totalNeeds} ${totalNeeds === 1 ? 'needs' : 'need'} you${hiddenSubthreadNeeds > 0 ? ` · ${hiddenSubthreadNeeds} in subthreads` : ''} · ${rowSelected ? 'Open Needs you' : 'Open thread'}`
      : undefined;
  const indicator = {
    status: t.status,
    working: workingLabel(t),
    waitingOn,
    alerts,
    unread,
    draft: draft ? 'draft' : '',
    sleep: t.sleep,
    persistent: t.persistent,
    nudge: t.nudge,
    queuePaused: t.queuePaused,
    parent,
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
  const RowControl = rename ? 'div' : 'button';
  const open = rename ? undefined : () => handlers.current.openFromSidebar(t.id);
  const ownWindow = newWindowClicks(() => handlers.current.openInWindow(t.id));
  return (
    <div
      key={t.id}
      data-thread={t.id}
      data-status={t.status}
      data-unread={unread || undefined}
      data-retired={t.placement === 'retired' || undefined}
      data-confirming={confirming || undefined}
      data-unconfirmed={pending ? true : undefined}
      data-quiet={quiet || undefined}
      className={`thread-row ${compact ? 'compact' : ''} ${rowSelected ? 'selected' : ''} ${t.movedTo ? 'moved' : ''}`}
      style={threadStyleProperties(t, rowWarp)}
      onPointerDown={nested ? undefined : (e) => handlers.current.beginSort(e, t)}
      onClickCapture={(e) => {
        handlers.current.swallowSortedClick(e);
        if (!e.isPropagationStopped()) ownWindow.onClickCapture(e);
      }}
      onAuxClick={ownWindow.onAuxClick}
      onContextMenu={(e) => {
        e.preventDefault();
        handlers.current.openThreadMenu(t.id, e.clientX, e.clientY, e.currentTarget);
      }}
      onDoubleClick={(e) => {
        // On the title, not on the row's buttons, which have their own clicks.
        if (!(e.target as Element).closest('.thread-select')) return;
        handlers.current.setRenaming({ id: t.id, value: t.title });
      }}
    >
      <RowControl
        className="thread-select"
        aria-describedby={`thread-tooltip-${t.id}`}
        onClick={open}
        aria-current={current ? 'page' : undefined}
      >
        {!compact && <ThreadIndicator {...indicator} host={t.host} nativeTooltip={false} />}
        <ThreadLabel thread={t} warp={rowWarp} pendingFlags={pendingFlags}>
          {rename}
        </ThreadLabel>
      </RowControl>
      <ThreadTooltip
        thread={t}
        warp={rowWarp}
        pendingFlags={pendingFlags}
        indicator={!compact ? threadIndicatorState(indicator).label : undefined}
        status={[status, !['idle', 'delegating'].includes(t.status) && summary]
          .filter(Boolean)
          .join(' · ')}
        edits={edits}
        details={pending ? [`Not confirmed yet: ${pending}`] : undefined}
      />
      {pending ? (
        <span className="thread-meta thread-pending">Pending</span>
      ) : (
        !compact && <ThreadMeta thread={t} onClick={open} />
      )}
      <ThreadActions t={t} closes={closes} handlers={handlers} />
      <ThreadPullRequests threadId={t.id} />
      <ThreadSimulators threadId={t.id} />
      <span className="thread-host" aria-describedby={`thread-tooltip-${t.id}`} onClick={open}>
        <HostGlyph thread={t} />
      </span>
      {totalNeeds > 0 && (
        <button
          className="thread-needs-human"
          title={needsLabel}
          aria-label={needsLabel}
          onClick={() => {
            if (hiddenSubthreadNeeds > 0) {
              handlers.current.expandSubthreads(t.id);
              if (needs === 0) return;
            }
            if (rowSelected) {
              window.dispatchEvent(new CustomEvent(OPEN_WORKSPACE_VIEW, { detail: 'needs' }));
            } else {
              handlers.current.openFromSidebar(t.id);
            }
          }}
        >
          {totalNeeds}
        </button>
      )}
      {hasSubthreads && (
        <button
          type="button"
          className="thread-subthreads-toggle"
          aria-expanded={!subthreadsCollapsed}
          aria-label={
            subthreadsCollapsed
              ? `Expand ${hiddenSubthreadCount} ${hiddenSubthreadCount === 1 ? 'subthread' : 'subthreads'} for ${t.title}`
              : `Collapse subthreads for ${t.title}`
          }
          title={
            subthreadsCollapsed
              ? `Expand ${hiddenSubthreadCount} ${hiddenSubthreadCount === 1 ? 'subthread' : 'subthreads'}`
              : 'Collapse subthreads'
          }
          onClick={(e) => {
            e.stopPropagation();
            handlers.current.toggleSubthreads(t.id);
          }}
        >
          <svg viewBox="0 0 12 12" width="11" height="11" aria-hidden="true">
            <path
              d={subthreadsCollapsed ? 'm4.5 3 3 3-3 3' : 'm3 4.5 3 3 3-3'}
              fill="none"
              stroke="currentColor"
              strokeWidth="1.4"
              strokeLinecap="round"
              strokeLinejoin="round"
            />
          </svg>
          {subthreadsCollapsed && hiddenSubthreadCount > 0 && (
            <span className="thread-subthreads-count">{hiddenSubthreadCount}</span>
          )}
        </button>
      )}
    </div>
  );
});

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
    const children = shownChildren(branch, selected);
    if (children.length) total += branchNeeds(children, counts, selected);
  }
  return total;
}

const WarpHeader = memo(function WarpHeader({
  warp,
  placement,
  activity,
  needs = 0,
  expanded = true,
  populated = false,
  onToggle,
  onBeginSort,
  onCreate,
  renaming,
  onRename,
  onOpenMenu,
  fail,
}: {
  warp: Warp;
  placement?: Thread['placement'];
  activity?: { running: number; idle: number; waiting: number };
  needs?: number;
  expanded?: boolean;
  populated?: boolean;
  onToggle(warpId: string, collapsed: boolean): void;
  onBeginSort?(
    event: React.PointerEvent<HTMLDivElement>,
    warp: Warp,
    placement: Thread['placement'],
  ): void;
  onCreate(warpId: string): Promise<void>;
  renaming: string | undefined;
  onRename(warpId: string, value: string | undefined): void;
  onOpenMenu(warpId: string, x: number, y: number): void;
  fail(error: unknown): void;
}) {
  const [adding, setAdding] = useState(false);
  const toggle = populated ? () => onToggle(warp.id, expanded) : undefined;
  return (
    <div
      className={`warp-header ${onBeginSort && placement ? 'draggable' : ''}`}
      onPointerDown={
        onBeginSort && placement ? (event) => onBeginSort(event, warp, placement) : undefined
      }
      onDoubleClick={() => onRename(warp.id, warp.name)}
      onContextMenu={(e) => {
        e.preventDefault();
        onOpenMenu(warp.id, e.clientX, e.clientY);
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
          onChange={(e) => onRename(warp.id, e.target.value)}
          onBlur={() => onRename(warp.id, undefined)}
          onKeyDown={(e) => {
            e.stopPropagation();
            if (imeKey(e.nativeEvent)) return;
            if (e.key === 'Enter') {
              e.preventDefault();
              const name = renaming.trim();
              onRename(warp.id, undefined);
              if (name && name !== warp.name)
                void act({ action: 'update_warp', warp: warp.id, name }).catch(fail);
            } else if (e.key === 'Escape') {
              e.preventDefault();
              onRename(warp.id, undefined);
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
          void onCreate(warp.id)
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
});

interface SnapshotStore {
  get(): Snapshot;
  set(next: Snapshot | ((current: Snapshot) => Snapshot)): void;
  subscribe(listener: () => void): () => void;
  threadById(snapshot: Snapshot): ReadonlyMap<string, Thread>;
  threadsSource: LiveSource<Thread[]>;
  ref: { readonly current: Snapshot };
}

function createSnapshotStore(initial: Snapshot): SnapshotStore {
  let current = initial;
  const listeners = new Set<() => void>();
  const byIdCache = new WeakMap<readonly Thread[], Map<string, Thread>>();
  const subscribe = (listener: () => void) => {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  };
  const get = () => current;
  const set = (update: Snapshot | ((prev: Snapshot) => Snapshot)) => {
    const prev = current;
    const next = typeof update === 'function' ? update(prev) : update;
    if (next === prev) return;
    current = next;
    for (const listener of [...listeners]) listener();
  };
  const threadById = (snapshot: Snapshot): ReadonlyMap<string, Thread> => {
    let map = byIdCache.get(snapshot.threads);
    if (!map) {
      map = new Map(snapshot.threads.map((entry) => [entry.id, entry]));
      byIdCache.set(snapshot.threads, map);
    }
    return map;
  };
  return {
    get,
    set,
    subscribe,
    threadById,
    threadsSource: { subscribe, get: () => current.threads },
    ref: {
      get current() {
        return current;
      },
    },
  };
}

function useSnapshot<T>(
  store: SnapshotStore,
  select: (snapshot: Snapshot) => T,
  equals?: (a: T, b: T) => boolean,
): T {
  const getSnapshot = useMemo(() => {
    const memoized = memoSelector(select, equals);
    return () => memoized(store.get());
  }, [store, select, equals]);
  return useSyncExternalStore(store.subscribe, getSnapshot, getSnapshot);
}

const EMPTY_STRING_SET: ReadonlySet<string> = new Set();

const selectHasThreads = (s: Snapshot) => s.threads.length > 0;
const selectNeedsHuman = (s: Snapshot) => s.needsHuman;
const selectRepoUrls = (s: Snapshot) => s.repoUrls;

function sameStringSet(a: ReadonlySet<string>, b: ReadonlySet<string>): boolean {
  if (a === b) return true;
  if (a.size !== b.size) return false;
  for (const entry of a) if (!b.has(entry)) return false;
  return true;
}

function sameArrayByRef<T>(a: readonly T[], b: readonly T[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

const selectStructuralThreads = (s: Snapshot): Thread[] => s.threads;

function sameThreadRole(a: Thread['role'], b: Thread['role']): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return (
    a.kind === b.kind && (a.kind !== 'reviewer' || b.kind !== 'reviewer' || a.author === b.author)
  );
}

function sameThreadFlags(
  a: readonly string[] | undefined,
  b: readonly string[] | undefined,
): boolean {
  if (a === b) return true;
  const alen = a?.length ?? 0;
  const blen = b?.length ?? 0;
  if (alen !== blen) return false;
  if (alen === 0) return true;
  return a!.every((flag) => b!.includes(flag)) && b!.every((flag) => a!.includes(flag));
}

function sameStructuralThreads(a: readonly Thread[], b: readonly Thread[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const x = a[i];
    const y = b[i];
    if (x === y) continue;
    if (
      x.id !== y.id ||
      x.title !== y.title ||
      x.placement !== y.placement ||
      x.position !== y.position ||
      x.warp !== y.warp ||
      x.parent !== y.parent ||
      x.reportsTo !== y.reportsTo ||
      Boolean(x.persistent) !== Boolean(y.persistent) ||
      x.host !== y.host ||
      x.cwd !== y.cwd ||
      x.remote !== y.remote ||
      x.delegate !== y.delegate ||
      x.deleted !== y.deleted ||
      x.delegation !== y.delegation ||
      !sameThreadRole(x.role, y.role) ||
      !sameThreadFlags(x.flags, y.flags)
    )
      return false;
  }
  return true;
}

function useStableDetails(
  details: ThreadDetails | undefined,
  same: (a: ThreadDetails | undefined, b: ThreadDetails | undefined) => boolean,
): ThreadDetails | undefined {
  const [kept, setKept] = useState(details);
  if (same(kept, details)) return kept;
  setKept(details);
  return details;
}

function sameRecordDetails(a: ThreadDetails | undefined, b: ThreadDetails | undefined): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return (
    a.workspaces === b.workspaces &&
    a.prs === b.prs &&
    a.referencePrs === b.referencePrs &&
    a.ownerOffline === b.ownerOffline
  );
}

function sameStatusDetails(a: ThreadDetails | undefined, b: ThreadDetails | undefined): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  const wa = a.workspaces[0];
  const wb = b.workspaces[0];
  return (
    wa?.cwd === wb?.cwd &&
    wa?.branch === wb?.branch &&
    wa?.head === wb?.head &&
    a.stats.head?.oid === b.stats.head?.oid
  );
}

function WithSnapshot({
  store,
  children,
}: {
  store: SnapshotStore;
  children(snapshot: Snapshot): ReactNode;
}) {
  const snapshot = useSyncExternalStore(store.subscribe, store.get, store.get);
  return children(snapshot);
}

const TraySync = memo(function TraySync({
  store,
  initialized,
  closable,
  allHeldAnswers,
  resolvedControls,
  viewedId,
  markedUnread,
  fail,
}: {
  store: SnapshotStore;
  initialized: boolean;
  closable: ReadonlySet<string>;
  allHeldAnswers: ReadonlyMap<string, ReadonlySet<string>>;
  resolvedControls: ReadonlySet<string>;
  viewedId: string | undefined;
  markedUnread: string | undefined;
  fail(error: unknown): void;
}) {
  const snapshot = useSyncExternalStore(store.subscribe, store.get, store.get);
  const trayPendingControlsKey = useMemo(
    () => pendingTrayControlsKey(snapshot.items),
    [snapshot.items],
  );
  const trayKey = useMemo(
    () =>
      trayStateKey(
        buildTrayState({
          threads: snapshot.threads,
          needsHuman: snapshot.needsHuman ?? [],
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
      snapshot.threads,
      snapshot.needsHuman,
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
  return null;
});

type ThreadChatSlotProps = Omit<
  ComponentProps<typeof ThreadChat>,
  | 'details'
  | 'detailsError'
  | 'controlItems'
  | 'queued'
  | 'outstandingRequests'
  | 'hostedRequests'
  | 'blockedThreads'
  | 'hasOpenNeed'
  | 'repoUrl'
  | 'openPalette'
  | 'openNextMessageDebug'
> & {
  store: SnapshotStore;
  onOpenPalette(threadId: string, focused: boolean, select?: string, anchor?: DOMRect): void;
  onOpenNextMessageDebug?(threadId: string, focused: boolean): void;
};

const ThreadChatSlot = memo(function ThreadChatSlot({
  store,
  thread,
  focused = true,
  onOpenPalette,
  onOpenNextMessageDebug,
  ...rest
}: ThreadChatSlotProps) {
  const id = thread.id;
  // A thread its host has not confirmed is not asked about (`provisional.ts`).
  const { details, error: detailsError } = useDetails(!thread.provisional ? id : undefined);
  const selectControlItems = useCallback(
    (s: Snapshot) => s.items.filter((item) => item.threadId === id && item.state !== 'resolved'),
    [id],
  );
  const controlItems = useSnapshot(store, selectControlItems, sameArrayByRef);
  const selectQueued = useCallback(
    (s: Snapshot) => {
      const list = s.queued.filter((message) => message.threadId === id);
      return list.length ? list : EMPTY_QUEUED;
    },
    [id],
  );
  const queued = useSnapshot(store, selectQueued, sameArrayByRef);
  const selectOutstanding = useCallback(
    (s: Snapshot) => {
      const list = (s.outstandingRequests ?? EMPTY_REQUESTS).filter(
        (request) => request.callerId === id,
      );
      return list.length ? list : EMPTY_REQUESTS;
    },
    [id],
  );
  const outstandingRequests = useSnapshot(store, selectOutstanding, sameArrayByRef);
  const selectHosted = useCallback(
    (s: Snapshot) => {
      const list = (s.hostedRequests ?? EMPTY_HOSTED_REQUESTS).filter(
        (request) => request.callerId === id,
      );
      return list.length ? list : EMPTY_HOSTED_REQUESTS;
    },
    [id],
  );
  const hostedRequests = useSnapshot(store, selectHosted, sameHostedWaits);
  const selectBlocked = useCallback(
    (s: Snapshot): ReadonlySet<string> => {
      const requests = (s.outstandingRequests ?? EMPTY_REQUESTS).filter(
        (request) => request.callerId === id,
      );
      if (!requests.length) return EMPTY_STRING_SET;
      const targets = new Set(requests.map((request) => request.threadId));
      const blocked = new Set<string>();
      const byId = store.threadById(s);
      for (const target of targets) {
        if (byId.get(target)?.status === 'waiting') blocked.add(target);
      }
      for (const need of openNeeds(s.needsHuman ?? [])) {
        if (
          targets.has(need.threadId) &&
          (need.kind === 'question' || (need.question && need.question.request?.blocking !== false))
        ) {
          blocked.add(need.threadId);
        }
      }
      return blocked.size ? blocked : EMPTY_STRING_SET;
    },
    [store, id],
  );
  const blockedThreads = useSnapshot(store, selectBlocked, sameStringSet);
  const selectHasOpenNeed = useCallback(
    (s: Snapshot) =>
      openNeeds(s.needsHuman ?? []).some(
        (need) => need.threadId === id && need.kind !== 'pr_approval',
      ),
    [id],
  );
  const hasOpenNeed = useSnapshot(store, selectHasOpenNeed);
  const selectRepoUrl = useCallback((s: Snapshot) => s.repoUrls?.[id], [id]);
  const repoUrl = useSnapshot(store, selectRepoUrl);
  const openPalette = useCallback(
    (selectModel?: string, anchor?: DOMRect) => onOpenPalette(id, focused, selectModel, anchor),
    [onOpenPalette, id, focused],
  );
  const openNextMessageDebug = useMemo(
    () => (onOpenNextMessageDebug ? () => onOpenNextMessageDebug(id, focused) : undefined),
    [onOpenNextMessageDebug, id, focused],
  );
  return (
    <ThreadChat
      {...rest}
      thread={thread}
      focused={focused}
      details={details}
      detailsError={detailsError}
      controlItems={controlItems}
      queued={queued}
      outstandingRequests={outstandingRequests}
      hostedRequests={hostedRequests}
      blockedThreads={blockedThreads}
      hasOpenNeed={hasOpenNeed}
      repoUrl={repoUrl}
      openPalette={openPalette}
      openNextMessageDebug={openNextMessageDebug}
    />
  );
});

const RecordPaneSlot = memo(function RecordPaneSlot(
  props: Omit<ComponentProps<typeof RecordPane>, 'details'>,
) {
  const { details } = useDetails(
    props.thread && !props.thread.provisional ? props.thread.id : undefined,
  );
  const stableDetails = useStableDetails(details, sameRecordDetails);
  return <RecordPane {...props} details={stableDetails} />;
});

const StatusBarSlot = memo(function StatusBarSlot({
  store,
  ...props
}: Omit<ComponentProps<typeof StatusBar>, 'threads' | 'details'> & {
  store: SnapshotStore;
}) {
  const threads = useSyncExternalStore(
    store.subscribe,
    store.threadsSource.get,
    store.threadsSource.get,
  );
  const { details } = useDetails(
    props.thread && !props.thread.provisional ? props.thread.id : undefined,
  );
  const stableDetails = useStableDetails(details, sameStatusDetails);
  return <StatusBar {...props} threads={threads} details={stableDetails} />;
});

interface SidebarSnapshotSlice {
  threads: Thread[];
  alerts: Record<string, number>;
  inboxPending: Record<string, number>;
  activity: Record<string, ThreadActivity>;
  needsHuman: NeedsHuman[];
  controlItems: readonly Item[];
  outstandingRequests: OutstandingRequest[];
}

const EMPTY_RECORD_NUM: Record<string, number> = {};
const EMPTY_NEEDS: NeedsHuman[] = [];

function useSidebarSnapshot(store: SnapshotStore, includeRetired: boolean): SidebarSnapshotSlice {
  const select = useCallback(
    (s: Snapshot): SidebarSnapshotSlice => ({
      threads: s.threads,
      alerts: s.alerts,
      inboxPending: s.inboxPending ?? EMPTY_RECORD_NUM,
      activity: s.activity,
      needsHuman: s.needsHuman ?? EMPTY_NEEDS,
      controlItems: selectSidebarControlItems(s.items),
      outstandingRequests: s.outstandingRequests ?? EMPTY_REQUESTS,
    }),
    [],
  );
  const equals = useCallback(
    (a: SidebarSnapshotSlice, b: SidebarSnapshotSlice): boolean =>
      a === b ||
      (a.alerts === b.alerts &&
        a.inboxPending === b.inboxPending &&
        a.activity === b.activity &&
        a.needsHuman === b.needsHuman &&
        a.outstandingRequests === b.outstandingRequests &&
        sameControlItems(a.controlItems, b.controlItems) &&
        sameVisibleSidebarThreads(a.threads, b.threads, includeRetired)),
    [includeRetired],
  );
  return useSnapshot(store, select, equals);
}

interface SidebarRowEnv {
  byId: ReadonlyMap<string, Thread>;
  warps: readonly Warp[];
  titles: Readonly<Record<string, string>>;
  pairShown?: SplitView;
  pairHost?: string;
  alerts: Record<string, number>;
  inboxPending: Record<string, number>;
  activity: Record<string, ThreadActivity>;
  threadBadgeNeeds: ReadonlyMap<string, number>;
  outstandingByCaller: ReadonlyMap<string, OutstandingRequest[]>;
  pendingFlags: ReadonlyMap<string, ReadonlySet<string>>;
  confirmingMoveId?: string;
  unconfirmed: ReadonlySet<string>;
  unanswered: ReadonlySet<string>;
  lostCreates: ReadonlySet<string>;
  closable: ReadonlySet<string>;
  searching: boolean;
  renaming?: { id: string; value: string };
  renameField(thread: Thread): ReactNode;
  rowHandlers: RefObject<SidebarHandlers>;
  setMenu(value: Menu | undefined): void;
  beginPillDrag(event: React.PointerEvent<HTMLDivElement>, thread: Thread): void;
  swallowSortedClick(event: React.MouseEvent): void;
  focusPane(id: string): void;
  closeSideClicked(side: SplitSide): void;
  unsplitClicked(): void;
}

interface SidebarRowSlice {
  pairMode: 'none' | 'away' | 'host';
  pairShown?: SplitView;
  pairHost?: string;
  pairLeft?: Thread;
  pairRight?: Thread;
  rowWarp?: Warp;
  waitingOn?: string;
  inboxPending: number;
  alerts: number;
  parent?: string;
  edits?: ThreadActivity;
  needs: number;
  hiddenSubthreadNeeds: number;
  pendingFlags?: ReadonlySet<string>;
  confirming: boolean;
  pending?: string;
  renameValue?: string;
  closes: boolean;
}

function sameSidebarRowSlice(a: SidebarRowSlice, b: SidebarRowSlice): boolean {
  return (
    a === b ||
    (a.pairMode === b.pairMode &&
      a.pairShown === b.pairShown &&
      a.pairHost === b.pairHost &&
      a.pairLeft === b.pairLeft &&
      a.pairRight === b.pairRight &&
      a.rowWarp === b.rowWarp &&
      a.waitingOn === b.waitingOn &&
      a.inboxPending === b.inboxPending &&
      a.alerts === b.alerts &&
      a.parent === b.parent &&
      a.edits === b.edits &&
      a.needs === b.needs &&
      a.hiddenSubthreadNeeds === b.hiddenSubthreadNeeds &&
      a.pendingFlags === b.pendingFlags &&
      a.confirming === b.confirming &&
      a.pending === b.pending &&
      a.renameValue === b.renameValue &&
      a.closes === b.closes)
  );
}

const SplitPairRow = memo(function SplitPairRow({
  pairHost,
  left,
  right,
  compact,
  selectionStore,
  envStore,
}: {
  pairHost: string;
  left?: Thread;
  right?: Thread;
  compact: boolean;
  selectionStore: SidebarSelectionStore;
  envStore: ValueStore<SidebarRowEnv>;
}) {
  const leftSel = useRowSelection(selectionStore, left?.id ?? '', Boolean(left?.unread));
  const rightSel = useRowSelection(selectionStore, right?.id ?? '', Boolean(right?.unread));
  const sides = [['left', left, leftSel] as const, ['right', right, rightSel] as const];
  const ownWindow = (id: string) =>
    newWindowClicks(() => envStore.get().rowHandlers.current.openInWindow(id));
  return (
    <div
      data-thread={pairHost}
      data-split-pair=""
      className={`thread-row split-pair ${compact ? 'compact' : ''}`}
      onContextMenu={(e) => {
        e.preventDefault();
        envStore.get().setMenu({ id: pairHost, x: e.clientX, y: e.clientY, pair: true });
      }}
    >
      <div className="split-pills" role="group" aria-label="Side by side">
        {sides.map(([side, t, sel]) =>
          t ? (
            <div
              key={t.id}
              className="split-pill"
              data-pill-thread={t.id}
              data-side={side}
              data-focused={sel.current || undefined}
              data-unread={sel.unread || undefined}
              style={threadStyleProperties(t, undefined)}
              onPointerDown={(e) => envStore.get().beginPillDrag(e, t)}
              onClickCapture={(e) => {
                envStore.get().swallowSortedClick(e);
                if (!e.isPropagationStopped()) ownWindow(t.id).onClickCapture(e);
              }}
              onAuxClick={ownWindow(t.id).onAuxClick}
            >
              <button
                className="thread-select"
                aria-current={sel.current ? 'page' : undefined}
                onClick={() => {
                  envStore.get().focusPane(t.id);
                }}
              >
                <ThreadLabel thread={t} />
              </button>
              <button
                className="split-pill-close"
                aria-label={`Close ${t.title} in split view`}
                title="Close this side; the other thread stays open"
                onClick={() => envStore.get().closeSideClicked(side)}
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
        onClick={() => envStore.get().unsplitClicked()}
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
});

const SidebarRowSlot = memo(function SidebarRowSlot({
  node,
  depth,
  working,
  ready,
  blocked,
  hasSubthreads,
  subthreadsCollapsed,
  hiddenSubthreadCount,
  effectiveSelected,
  compact,
  sorting,
  selectionStore,
  envStore,
}: {
  node: ThreadBranch;
  depth: number;
  working: number;
  ready: number;
  blocked: number;
  hasSubthreads: boolean;
  subthreadsCollapsed: boolean;
  hiddenSubthreadCount: number;
  effectiveSelected: string;
  compact: boolean;
  sorting: boolean;
  selectionStore: SidebarSelectionStore;
  envStore: ValueStore<SidebarRowEnv>;
}) {
  const t = node.thread;
  const { current, rowSelected, unread } = useRowSelection(selectionStore, t.id, t.unread);
  const presenceStore = useMemo(() => draftPresenceFor(t.id), [t.id]);
  const getDraft = useCallback(() => hasComposerDraft(t), [t]);
  const draft = useActivitySafeStore(presenceStore, getDraft);
  const getSlice = useMemo(() => {
    const select = (env: SidebarRowEnv): SidebarRowSlice => {
      const pair = env.pairShown;
      const inPair = Boolean(pair && (t.id === pair.left || t.id === pair.right));
      if (inPair && pair) {
        if (t.id !== env.pairHost) {
          return {
            pairMode: 'away',
            inboxPending: 0,
            alerts: 0,
            needs: 0,
            hiddenSubthreadNeeds: 0,
            confirming: false,
            closes: false,
          };
        }
        return {
          pairMode: 'host',
          pairShown: pair,
          pairHost: env.pairHost,
          pairLeft: env.byId.get(pair.left),
          pairRight: env.byId.get(pair.right),
          inboxPending: 0,
          alerts: 0,
          needs: 0,
          hiddenSubthreadNeeds: 0,
          confirming: false,
          closes: false,
        };
      }
      const rowWarp = compact ? env.warps.find((warp) => warp.id === t.warp) : undefined;
      const requests = env.outstandingByCaller.get(t.id);
      const hiddenSubthreadNeeds = subthreadsCollapsed
        ? branchNeeds(
            shownChildren(node, effectiveSelected),
            env.threadBadgeNeeds,
            effectiveSelected,
          )
        : 0;
      return {
        pairMode: 'none',
        rowWarp,
        waitingOn:
          t.status !== 'idle' && requests?.length
            ? threadWaitLabel(requests, env.titles)
            : waitingForLabel(t, env.titles),
        inboxPending: env.inboxPending[t.id] ?? 0,
        alerts: env.alerts[t.id] ?? 0,
        parent: t.parent
          ? (env.titles[t.parent] ?? 'Unavailable thread')
          : t.role?.kind === 'reviewer'
            ? env.titles[t.role.author]
            : undefined,
        edits: env.activity[t.id],
        needs: env.threadBadgeNeeds.get(t.id) ?? 0,
        hiddenSubthreadNeeds,
        pendingFlags: env.pendingFlags.get(t.id),
        confirming: env.confirmingMoveId === t.id,
        pending: env.unconfirmed.has(t.id)
          ? `${hostName(t)} ${env.unanswered.has(t.id) || env.lostCreates.has(t.id) ? 'has not answered' : 'accepted it; waiting for its updated row'}`
          : undefined,
        renameValue: !env.searching && env.renaming?.id === t.id ? env.renaming.value : undefined,
        closes: offersClose(t, env.closable),
      };
    };
    const memoized = memoSelector(select, sameSidebarRowSlice);
    return () => memoized(envStore.get());
  }, [envStore, node, t, compact, subthreadsCollapsed, effectiveSelected]);
  const slice = useActivitySafeStore(envStore, getSlice);

  if (slice.pairMode === 'away') {
    return <div className="thread-row split-away" data-thread={t.id} aria-hidden="true" />;
  }
  if (slice.pairMode === 'host' && slice.pairHost) {
    return (
      <SplitPairRow
        pairHost={slice.pairHost}
        left={slice.pairLeft}
        right={slice.pairRight}
        compact={compact}
        selectionStore={selectionStore}
        envStore={envStore}
      />
    );
  }
  const env = envStore.get();
  const quiet =
    sorting &&
    attention(t, {
      alerts: slice.alerts ? { [t.id]: slice.alerts } : EMPTY_RECORD_NUM,
      needs: slice.needs ? new Map([[t.id, slice.needs]]) : undefined,
      unread: () => unread,
    }) === Attention.Quiet;

  return (
    <SidebarThread
      t={t}
      rowWarp={slice.rowWarp}
      compact={compact}
      nested={depth > 0}
      working={working}
      ready={ready}
      blocked={blocked}
      waitingOn={slice.waitingOn}
      inboxPending={slice.inboxPending}
      alerts={slice.alerts}
      unread={unread}
      draft={draft}
      parent={slice.parent}
      edits={slice.edits}
      needs={slice.needs}
      hasSubthreads={hasSubthreads}
      subthreadsCollapsed={subthreadsCollapsed}
      hiddenSubthreadCount={hiddenSubthreadCount}
      hiddenSubthreadNeeds={slice.hiddenSubthreadNeeds}
      current={current}
      rowSelected={rowSelected}
      pendingFlags={slice.pendingFlags}
      confirming={slice.confirming}
      pending={slice.pending}
      quiet={quiet}
      rename={slice.renameValue !== undefined ? env.renameField(t) : undefined}
      closes={slice.closes}
      handlers={env.rowHandlers}
    />
  );
});

const SidebarThreads = memo(function SidebarThreads({
  store,
  selectionStore,
  searching,
  searchPane,
  searchBox,
  query,
  setQuery,
  warps,
  warpFilter,
  config,
  pairShown,
  focus,
  setFocus,
  needsTab,
  backlog,
  setBacklog,
  retired,
  setRetired,
  unfolded,
  setUnfolded,
  emptySlots,
  collapsedWarps,
  setWarpCollapsed,
  collapsedSubthreads,
  expandAncestors,
  foldClock,
  foldIdle,
  draggedOut,
  pendingFlags,
  confirmingMoveId,
  unconfirmed,
  unanswered,
  lostCreates,
  closable,
  titles,
  allHeldAnswers,
  resolvedControls,
  agentSimulatorCalls,
  renaming,
  renamingWarp,
  setRenamingWarp,
  rowHandlers,
  threadActions,
  renameField,
  openThreadMenu,
  setMenu,
  beginPillDrag,
  beginWarpSort,
  swallowSortedClick,
  focusPane,
  closeSideClicked,
  unsplitClicked,
  createQuick,
  openLinkedThread,
  closeSheet,
  setRevealRequest,
  navigate,
  fail,
}: {
  store: SnapshotStore;
  selectionStore: SidebarSelectionStore;
  searching: boolean;
  searchPane: RefObject<SearchPaneHandle | null>;
  searchBox: RefObject<HTMLInputElement | null>;
  query: string;
  setQuery(value: string): void;
  warps: Warp[];
  warpFilter?: string;
  config: Config;
  pairShown?: SplitView;
  focus: SidebarFocus;
  setFocus(value: SidebarFocus): void;
  needsTab: boolean;
  backlog: boolean;
  setBacklog(value: boolean): void;
  retired: boolean;
  setRetired(value: boolean): void;
  unfolded: ReadonlySet<string>;
  setUnfolded(update: (current: ReadonlySet<string>) => ReadonlySet<string>): void;
  emptySlots: Record<string, number>;
  collapsedWarps: ReadonlySet<string>;
  setWarpCollapsed(id: string, collapsed: boolean): void;
  collapsedSubthreads: ReadonlySet<string>;
  expandAncestors(id: string): void;
  foldClock: number;
  foldIdle: boolean;
  draggedOut?: string;
  pendingFlags: ReadonlyMap<string, ReadonlySet<string>>;
  confirmingMoveId?: string;
  unconfirmed: ReadonlySet<string>;
  unanswered: ReadonlySet<string>;
  lostCreates: ReadonlySet<string>;
  closable: ReadonlySet<string>;
  titles: Readonly<Record<string, string>>;
  allHeldAnswers: ReadonlyMap<string, ReadonlySet<string>>;
  resolvedControls: ReadonlySet<string>;
  agentSimulatorCalls: string;
  renaming?: { id: string; value: string };
  renamingWarp?: { id: string; value: string };
  setRenamingWarp(value: { id: string; value: string } | undefined): void;
  rowHandlers: RefObject<SidebarHandlers>;
  threadActions(thread: Thread): ReactNode;
  renameField(thread: Thread): ReactNode;
  openThreadMenu(id: string, x: number, y: number, row?: Element): void;
  setMenu(value: Menu | undefined): void;
  beginPillDrag(event: React.PointerEvent<HTMLDivElement>, thread: Thread): void;
  beginWarpSort(
    event: React.PointerEvent<HTMLDivElement>,
    warp: Warp,
    placement: Thread['placement'],
  ): void;
  swallowSortedClick(event: React.MouseEvent): void;
  focusPane(id: string): void;
  closeSideClicked(side: SplitSide): void;
  unsplitClicked(): void;
  createQuick(
    warp?: string,
    host?: string,
    debug?: boolean,
    settings?: { model: string; effort: string; contextWindow: number | null },
    opensAtOnce?: boolean,
    acted?: () => void,
  ): Promise<Thread | undefined>;
  openLinkedThread(id: string, destination?: Partial<Location>): void;
  closeSheet(kind?: 'threads' | 'workspace'): void;
  setRevealRequest(update: (request: number) => number): void;
  navigate(location: Location, options?: NavigateOptions): void;
  fail(error: unknown): void;
}) {
  const state = useSidebarSnapshot(store, retired || searching);
  const byId = useMemo(
    () => new Map(state.threads.map((entry) => [entry.id, entry])),
    [state.threads],
  );
  const [treeCache] = useState(createThreadTreeCache);
  const [activityCache] = useState(createWarpActivityCache);
  const treeView = useMemo(
    () => treeCache.get(state.threads, warpFilter, retired),
    [treeCache, state.threads, warpFilter, retired],
  );
  const { roots, activeRoots, backlogRoots, retiredRoots, retiredRootCount, activeThreads } =
    treeView;
  const warpActivities = useMemo(
    () => activityCache.get(state.threads),
    [activityCache, state.threads],
  );
  const threadBadgeNeeds = useMemo(
    () => threadNeedCounts(state.needsHuman, state.controlItems, allHeldAnswers, resolvedControls),
    [state.needsHuman, state.controlItems, allHeldAnswers, resolvedControls],
  );
  const outstandingByCaller = useMemo(() => {
    const grouped = new Map<string, OutstandingRequest[]>();
    for (const request of state.outstandingRequests) {
      const list = grouped.get(request.callerId);
      if (list) list.push(request);
      else grouped.set(request.callerId, [request]);
    }
    return grouped;
  }, [state.outstandingRequests]);
  // Split participants render as `SplitPairRow` / `.split-away` without a disclosure
  // toggle or rolled-up Needs-you badge, so reveal their descendants while split.
  const splitParticipantIds = useMemo(
    () => (pairShown ? new Set([pairShown.left, pairShown.right]) : undefined),
    [pairShown],
  );
  const effectiveCollapsedSubthreads = useMemo(() => {
    if (!splitParticipantIds || collapsedSubthreads.size === 0) return collapsedSubthreads;
    let overlap = false;
    for (const id of splitParticipantIds) {
      if (collapsedSubthreads.has(id)) {
        overlap = true;
        break;
      }
    }
    if (!overlap) return collapsedSubthreads;
    const next = new Set(collapsedSubthreads);
    for (const id of splitParticipantIds) next.delete(id);
    return next;
  }, [collapsedSubthreads, splitParticipantIds]);
  const [collapsedSubthreadsStore] = useState(() => createValueStore(effectiveCollapsedSubthreads));
  useLayoutEffect(() => {
    collapsedSubthreadsStore.set(effectiveCollapsedSubthreads);
  }, [collapsedSubthreadsStore, effectiveCollapsedSubthreads]);

  const pairHost = useMemo(() => {
    if (!pairShown) return undefined;
    const listsLeft = roots.some((branch) => branchContains(branch, pairShown.left));
    return listsLeft ? pairShown.left : pairShown.right;
  }, [pairShown, roots]);
  const pairAway = pairShown && (pairHost === pairShown.left ? pairShown.right : pairShown.left);

  const rowEnv = useMemo<SidebarRowEnv>(
    () => ({
      byId,
      warps,
      titles,
      pairShown,
      pairHost,
      alerts: state.alerts,
      inboxPending: state.inboxPending,
      activity: state.activity,
      threadBadgeNeeds,
      outstandingByCaller,
      pendingFlags,
      confirmingMoveId,
      unconfirmed,
      unanswered,
      lostCreates,
      closable,
      searching,
      renaming,
      renameField,
      rowHandlers,
      setMenu,
      beginPillDrag,
      swallowSortedClick,
      focusPane,
      closeSideClicked,
      unsplitClicked,
    }),
    [
      byId,
      warps,
      titles,
      pairShown,
      pairHost,
      state.alerts,
      state.inboxPending,
      state.activity,
      threadBadgeNeeds,
      outstandingByCaller,
      pendingFlags,
      confirmingMoveId,
      unconfirmed,
      unanswered,
      lostCreates,
      closable,
      searching,
      renaming,
      renameField,
      rowHandlers,
      setMenu,
      beginPillDrag,
      swallowSortedClick,
      focusPane,
      closeSideClicked,
      unsplitClicked,
    ],
  );
  const [envStore] = useState(() => createValueStore(rowEnv));
  useLayoutEffect(() => {
    envStore.set(rowEnv);
  }, [envStore, rowEnv]);

  const populatedWarpIds = useMemo(() => {
    const ids = new Set<string>();
    for (const t of state.threads) if (t.warp) ids.add(t.warp);
    return ids;
  }, [state.threads]);

  // Narrow selection subscription for list-level folding / Needs-you filtering only:
  // clicking between normal active threads under focus='all' returns '' before and
  // after, so SidebarThreads and all 205 ThreadFamily subtrees skip re-rendering
  // and only the 2 rows whose per-row selection bitmask flips re-render.
  const activeSegments = useMemo(
    () => threadSegments(activeRoots, warps, 'active'),
    [activeRoots, warps],
  );
  const listSelectionDeps = useMemo(() => {
    const unreadActiveIds = new Set<string>();
    for (const t of activeThreads) if (t.unread) unreadActiveIds.add(t.id);
    const hasCollapsedFinished = activeSegments.some(
      (segment) =>
        segment.warp &&
        collapsedWarps.has(segment.warp.id) &&
        segment.branches.some((branch) => hasFinishedDescendant(branch)),
    );
    const foldableBranches: ThreadBranch[] = [];
    if (focus === 'all' && foldIdle) {
      const settledBefore = foldClock - FOLD_IDLE_MS;
      const baseContext = {
        alerts: state.alerts,
        needs: threadBadgeNeeds,
        unread: (t: Thread) => t.unread,
        settledBefore,
      };
      for (const segment of joinLoose(activeSegments)) {
        const group = segment.warp?.id ?? '';
        if (unfolded.has(group) || segment.branches.length <= 5) continue;
        const probe = arrange(segment.branches, baseContext, 'all', false, null, true);
        if (probe.folded) {
          const shownSet = new Set(probe.shown);
          for (const branch of segment.branches) {
            if (!shownSet.has(branch)) foldableBranches.push(branch);
          }
        }
      }
    }
    return { unreadActiveIds, hasCollapsedFinished, foldableBranches };
  }, [
    activeThreads,
    activeSegments,
    collapsedWarps,
    focus,
    foldIdle,
    foldClock,
    state.alerts,
    threadBadgeNeeds,
    unfolded,
  ]);
  const getListSelectionKey = useCallback(() => {
    const sel = selectionStore.get();
    if (focus === 'needs') {
      return `n:${sel.selected}:${sel.viewedId ?? ''}:${sel.markedUnread ?? ''}`;
    }
    let key = '';
    if (
      listSelectionDeps.hasCollapsedFinished ||
      listSelectionDeps.foldableBranches.some((branch) => branchContains(branch, sel.selected))
    ) {
      key += `s:${sel.selected}`;
    }
    if (
      foldIdle &&
      ((sel.viewedId && listSelectionDeps.unreadActiveIds.has(sel.viewedId)) ||
        (sel.markedUnread && listSelectionDeps.unreadActiveIds.has(sel.markedUnread)))
    ) {
      key += `|u:${sel.viewedId ?? ''}:${sel.markedUnread ?? ''}`;
    }
    return key;
  }, [selectionStore, focus, foldIdle, listSelectionDeps]);
  const listSelectionKey = useSyncExternalStore(
    selectionStore.subscribe,
    getListSelectionKey,
    getListSelectionKey,
  );
  const listSelection = listSelectionKey
    ? selectionStore.get()
    : { selected: '', activity: false, viewedId: undefined, markedUnread: undefined };

  const renderActiveRow = useCallback(
    (
      node: ThreadBranch,
      depth: number,
      counts: { working: number; ready: number; blocked: number },
      subthreads: SubthreadState,
    ) => (
      <SidebarRowSlot
        node={node}
        depth={depth}
        working={counts.working}
        ready={counts.ready}
        blocked={counts.blocked}
        hasSubthreads={subthreads.hasChildren}
        subthreadsCollapsed={subthreads.collapsed}
        hiddenSubthreadCount={subthreads.hiddenCount}
        effectiveSelected={subthreads.effectiveSelected ?? ''}
        compact={false}
        sorting={true}
        selectionStore={selectionStore}
        envStore={envStore}
      />
    ),
    [selectionStore, envStore],
  );

  const renderCompactRow = useCallback(
    (
      node: ThreadBranch,
      depth: number,
      counts: { working: number; ready: number; blocked: number },
      subthreads: SubthreadState,
    ) => (
      <SidebarRowSlot
        node={node}
        depth={depth}
        working={counts.working}
        ready={counts.ready}
        blocked={counts.blocked}
        hasSubthreads={subthreads.hasChildren}
        subthreadsCollapsed={subthreads.collapsed}
        hiddenSubthreadCount={subthreads.hiddenCount}
        effectiveSelected={subthreads.effectiveSelected ?? ''}
        compact={true}
        sorting={false}
        selectionStore={selectionStore}
        envStore={envStore}
      />
    ),
    [selectionStore, envStore],
  );

  const handleWarpToggle = useCallback(
    (warpId: string, expanded: boolean) => {
      setWarpCollapsed(warpId, expanded);
    },
    [setWarpCollapsed],
  );
  const handleWarpCreate = useCallback(
    async (warpId: string) => {
      setWarpCollapsed(warpId, false);
      await createQuick(warpId, undefined, false, undefined, true);
    },
    [setWarpCollapsed, createQuick],
  );
  const handleWarpRename = useCallback(
    (warpId: string, value: string | undefined) => {
      setRenamingWarp(value === undefined ? undefined : { id: warpId, value });
    },
    [setRenamingWarp],
  );
  const handleWarpOpenMenu = useCallback(
    (warpId: string, x: number, y: number) => {
      setMenu({ id: warpId, x, y, warp: true });
    },
    [setMenu],
  );

  const retiredGroups = useMemo(
    () => (retired ? retiredThreadGroups(retiredRoots, warps) : []),
    [retired, retiredRoots, warps],
  );

  function list(
    placement: Thread['placement'],
    segments = placement === 'active'
      ? activeSegments
      : threadSegments(placement === 'backlog' ? backlogRoots : retiredRoots, warps, placement),
  ) {
    const compact = placement !== 'active';
    const empty =
      placement === 'active'
        ? warps.filter((w) => (!warpFilter || w.id === warpFilter) && !populatedWarpIds.has(w.id))
        : [];
    const sorting = placement === 'active';
    const needsOnly = focus === 'needs';
    const context = {
      alerts: state.alerts,
      needs: threadBadgeNeeds,
      unread: (t: Thread) => shownUnread(t, listSelection.viewedId, listSelection.markedUnread),
      settledBefore: foldClock - FOLD_IDLE_MS,
    };
    const renderRow = compact ? renderCompactRow : renderActiveRow;
    return (
      <div
        className="thread-list"
        data-placement={placement}
        data-filtered={!!warpFilter || needsOnly || undefined}
        data-focus={sorting && needsTab ? focus : undefined}
      >
        {(sorting
          ? joinLoose(placeEmptyWarps(segments, needsOnly ? [] : empty, emptySlots))
          : segments
        ).map((segment) => {
          const group = segment.warp?.id ?? '';
          // Needs you keeps what is on screen in the list: the open thread, a split's row, and a
          // pill being pulled out of one. A split's other thread draws no row there, so a group it
          // alone would fill is left out.
          const arranged = sorting
            ? arrange(
                segment.branches,
                context,
                focus,
                unfolded.has(group),
                needsOnly ? [listSelection.selected, pairHost, draggedOut] : listSelection.selected,
                foldIdle,
              )
            : undefined;
          const shown =
            arranged && needsOnly
              ? arranged.shown.filter(
                  (branch) =>
                    branch.thread.id !== pairAway ||
                    shownChildren(branch, listSelection.selected).length > 0,
                )
              : arranged?.shown;
          if (arranged && needsOnly && !shown?.length) return null;
          const foldedBefore = new Map<ThreadBranch, string[]>();
          let trailing: string[] = [];
          if (!segment.warp && arranged?.folded) {
            const visible = new Set(arranged.shown);
            for (const branch of segment.branches) {
              if (visible.has(branch)) {
                if (trailing.length) foldedBefore.set(branch, trailing);
                trailing = [];
              } else trailing.push(branch.thread.id);
            }
          }
          const fold = arranged &&
            !needsOnly &&
            (arranged.folded || (unfolded.has(group) && arranged.quiet > 0)) && (
              <button
                key="fold"
                className="thread-fold"
                data-folded-before={JSON.stringify(trailing)}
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
          const branches = shown ?? segment.branches;
          const warp = compact ? undefined : segment.warp;
          const populated = branches.length > 0;
          const collapsed = !!warp && populated && collapsedWarps.has(warp.id);
          // Pulling a split pill out needs its original family for the drag
          // preview, even when the other pill hosted the pair in another warp.
          const lifting =
            draggedOut && branches.some((branch) => branchContains(branch, draggedOut));
          const folded = collapsed && !lifting;
          const rows = branches.map((branch) => (
            <ThreadFamily
              key={branch.thread.id}
              branch={branch}
              foldedBefore={foldedBefore.get(branch)}
              selectionStore={selectionStore}
              collapsedSubthreadsStore={collapsedSubthreadsStore}
              draggedOut={draggedOut}
              renderRow={renderRow}
            />
          ));
          const warpNeeds = collapsed
            ? branchNeeds(branches, threadBadgeNeeds, listSelection.selected)
            : 0;
          return warp ? (
            <section
              key={warp.id}
              className="warp"
              data-warp={warp.id}
              data-collapsed={collapsed}
              data-empty={!populated || undefined}
              data-root-anchors={JSON.stringify(segment.branches.map(({ thread }) => thread.id))}
              data-folded-roots={
                folded ? JSON.stringify(branches.map(({ thread }) => thread.id)) : undefined
              }
              onClickCapture={swallowSortedClick}
              aria-label={`Warp ${warp.name}`}
              style={warpStyleProperties(warp)}
            >
              <WarpHeader
                warp={warp}
                placement={placement}
                activity={warpActivities.get(warp.id)}
                needs={warpNeeds}
                expanded={!collapsed}
                populated={populated}
                onToggle={handleWarpToggle}
                onBeginSort={beginWarpSort}
                onCreate={handleWarpCreate}
                renaming={renamingWarp?.id === warp.id ? renamingWarp.value : undefined}
                onRename={handleWarpRename}
                onOpenMenu={handleWarpOpenMenu}
                fail={fail}
              />
              {/* Disconnect effects and defer folded rendering, but keep the DOM
                  warm: rebuilding hundreds of rows on expansion stalls WebKit. */}
              <Activity mode={folded ? 'hidden' : 'visible'}>{rows}</Activity>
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
  const waitingFamilies = needsTab
    ? needsCount(activeRoots, {
        alerts: state.alerts,
        needs: threadBadgeNeeds,
        unread: (t: Thread) => t.unread,
      })
    : 0;
  return (
    <>
      {searching && (
        <SearchPane
          ref={searchPane}
          query={query}
          setQuery={setQuery}
          threads={state.threads}
          warps={warps}
          toolOutput={config.search.toolOutput}
          controls={{
            menu: openThreadMenu,
            openInWindow: (id) => rowHandlers.current.openInWindow(id),
            confirming: confirmingMoveId,
            actions: threadActions,
            rename: renameField,
          }}
          clear={() => {
            setQuery('');
            searchBox.current?.focus();
          }}
          openMatch={(threadId, itemId) => {
            track({ event: 'search_result_opened' });
            const target = byId.get(threadId);
            if (target?.warp) setWarpCollapsed(target.warp, false);
            expandAncestors(threadId);
            closeSheet('threads');
            if (itemId) setRevealRequest((request) => request + 1);
            navigate({ ...savedThreadLocation(threadId), item: itemId });
          }}
        />
      )}
      {/* Keep the rows for clear-search, but stop hidden subscriptions and polling. */}
      <Activity mode={searching ? 'hidden' : 'visible'}>
        <SidebarPullRequests fail={fail}>
          <SidebarSimulators
            agentActivity={agentSimulatorCalls}
            openSimulator={(id) =>
              openLinkedThread(id, { document: { id: 'simulator', kind: 'simulator' } })
            }
          >
            {needsTab && (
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
            )}
            <SidebarTooltips>
              <OfflineHosts threads={activeThreads} />
              {list('active')}
              <button
                className="section-toggle sidebar-section"
                aria-expanded={backlog}
                onClick={() => {
                  setBacklog(!backlog);
                }}
              >
                <SectionChevron /> Backlog
                <span className="count">{backlogRoots.length}</span>
              </button>
              {backlog && list('backlog')}
              <button
                className="section-toggle sidebar-section"
                aria-expanded={retired}
                onClick={() => {
                  setRetired(!retired);
                }}
              >
                <SectionChevron /> Retired
                <span className="count">{retiredRootCount}</span>
              </button>
              {retired && (
                <RetiredThreads groups={retiredGroups} selectionStore={selectionStore}>
                  {(segments) => list('retired', segments)}
                </RetiredThreads>
              )}
            </SidebarTooltips>
          </SidebarSimulators>
        </SidebarPullRequests>
      </Activity>
    </>
  );
});

/** The mark on Backlog and Retired: it points right while the list is closed and down while open. */
function SectionChevron() {
  return (
    <svg className="caret" viewBox="0 0 16 16" width="12" height="12" aria-hidden="true">
      <path
        d="m6 3.5 4.5 4.5L6 12.5"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.6"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}
