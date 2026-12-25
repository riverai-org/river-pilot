import {
  createContext,
  Fragment,
  memo,
  useCallback,
  useContext,
  useEffect,
  useEffectEvent,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { AccountBlocked } from './ChatgptControls';
import { PictureThumbnail } from './PictureThumbnail';
import { flushSync } from 'react-dom';
import { launchCommitted, useLaunchCommitted } from './compose';
import { DailyGutter } from './DailyGutter';
import {
  Actions,
  ChatMarkdown,
  DaemonCapabilities,
  OwnerSilent,
  RunningCalls,
  ShowTranscriptItem,
  ThreadTitles,
  ToolFiles,
  useDelayedFlag,
} from './hooks';
import {
  ThreadRepositories,
  UNKNOWN_PRS,
  knownPrs,
  useListedRepositories,
  type ReferenceRepositories,
} from './githubRepositories';
import { attachedPrs } from './threadReferences';
import { ThreadReference } from './ThreadReference';
import { RunningWork } from './RunningWork';
import { ThreadStarters } from './ThreadStarters';
import { ThreadWaits } from './ThreadWaits';
import { type SlotStatus, SilentLine, StatusLine, StatusSlot, slotStatus } from './StatusSlot';
import { closeWithMotion, useOpenMotion } from './heightMotion';
import { Markdown } from './Markdown';
import { LiveTasks } from './threadSpinner';
import { withoutCitationMarkers } from './citationMarkers';
import { declaredNeedId, latestHumanItem } from './needNavigation';
import { MessageMeta } from './MessageMeta';
import { AfterTurnRow } from './AfterTurnRow';
import { MentionTextarea } from './MentionTextarea';
import {
  backgroundWorkWaiting,
  idleBlockReason,
  showInlineTabStatus,
  suggestionReply,
  suggestMyNextMessage,
  useDraftSuggestion,
  useDraftSuggestionDebug,
} from './draftSuggestion';
import { ChatTextDirection, ChatTypography, chatDir } from './chatTypography';
import { ContentContextMenu, type ContentContextMenuHandle } from './ContentContextMenu';
import { PeerExchange, PeerMessage } from './PeerMessage';
import { copyRichSelection } from './richCopy';
import { QuoteSelection, quoteText, useInsertRequests, useQuoteRequests } from './QuoteSelection';
import { briefArchived, useBriefState } from './briefState';
import { useBriefSummaries, usePlanReference } from './planStore';
import { briefIdFromPagePath } from './pageBridge';
import { rememberable } from './Memory';
import { RememberDialog } from './RememberDialog';
import {
  createPeerGrouper,
  groupPeers,
  latestPeerReplyId,
  peerExchange,
  type PeerRow,
} from './peerRows';
import { openInReader, readerTitle } from './readerStore';
import {
  attachmentMediaType,
  dropPreview,
  isPicture,
  keepPreview,
  readPreview,
} from './attachmentPreviews';
import {
  type AttachmentFilePreview,
  dropAttachmentPreview,
  keepAttachmentPreview,
  primeHeldAttachmentPreview,
  readBlobAttachmentPreview,
} from './filePreviews';
import { saveAttachment } from './attachments';
import { findLinkedFile, mediaTypeOf } from './linkedFiles';
import {
  attachmentLink,
  type LinkedContent,
  uploadOf,
  attachmentLinks,
  beginUpload,
  type LandedFile,
  landingOf,
  unlinkFile,
  uploadsLinked,
  uploadTarget,
  canonicalLinks,
  linksContent,
  linksFile,
  newlyLinked,
  relinkFiles,
  sameContent,
  settle,
  settleUpload,
  shelf,
  shelve,
  shelved,
  uploadLinks,
  withoutUploads,
  withSettledUploads,
} from './attachmentReferences';
import { matchImages, nextImageName, withPictureLinks } from './pictureNames';
import { ComposerAttachments, type Upload } from './ComposerAttachments';
import { formatGap, useOwnerSupports, useSelfHost } from './HostChip';
import {
  fileHost,
  hostName,
  hostOf,
  hostOffline,
  useHostDirectory,
  useOwnerSilence,
} from './hosts';
import {
  insertFallbackUris,
  isDeferredFile,
  type AttachInput,
  type DeferredDropBatch,
  type FileDropTarget,
} from './fileDrop';
import type { ThreadDropRecipient } from './sidebarFileDrop';
import {
  acknowledge,
  acknowledgeListed,
  followTranscripts,
  pendingSends,
  retrySubmission,
  sentTime,
  submit,
  dismissSubmission,
  oneSendAtATime,
  settleHeld,
  submissionSettled,
  submittingNow,
  trackUpload,
  uploadsSettled,
  dismissAnswer,
  heldAnswer,
  settleAnswer,
  useAnswerState,
  useHeldAnswers,
  useRefusedAnswers,
  useSubmitting,
  useOutbox,
  type PendingSend,
} from './outbox';
import { hasTaskList } from './taskLists';
import { DeliveryMark, readMessages, type Receipt, sendReceipt } from './DeliveryMark';
import { copyText } from './clipboard';
import { APPROVE_FOR_THREAD, ApprovalPanel, ThreadGrants } from './Approval';
import { QuestionCard } from './QuestionCard';
import { DecisionDock } from './DecisionDock';
import { WarpDirectory, openDecisions } from './dockDecisions';
import { ChatFind } from './ChatFind';
import { FIND_REVEAL } from './findInChat';
import { ChatScrollbar } from './ChatScrollbar';
import { RetryStatus } from './RetryStatus';
import { canRetry, RESUME_OUTAGE, RetryTurn } from './RetryTurn';
import { ResumeThread } from './SessionRestore';
import { CreatedPlan } from './CreatedPlan';
import { CREATED_DOCUMENTS } from './transcriptView';
import { ThreadHeader } from './ThreadHeader';
import { ThreadNotice } from './ThreadNotice';
import { ThreadAlertBanner } from './ThreadAlertBanner';
import {
  lastVisibleTranscriptItemId,
  openThreadAlerts,
  shouldShowAlertBanner,
} from './threadAlerts';
import { HostSegment } from './HostSegment';
import { InlineRecovery, type RecoverySource, RoutePrivacyIndicator } from './ProviderWallet';
import { act, backend as call, isLinkError, type ThreadPatch } from './api';
import { imeKey, insertNewline, label, pressed } from './keys';
import { effectiveSendKeyLabel, resolveMessageKey, sendMessageMode } from './sendMessage';
import { modelWindow, OfferChip, retainedWindow, windowLabel, windowProviders } from './Palette';
import { effortLabel, modelEffort, modelLabel, modelName, threadContextWindow } from './models';
import { releaseEffortPreview, useEffortPreview } from './effortPreview';
import { listsNoModels, useLoadedModels, useModelCatalog, useOwnModels } from './model-catalog';
import {
  askModelAvailability,
  useModelAvailability,
  type Availability,
} from './model-availability';
import { ProviderSetup, setupError } from './SetupPrompt';
import { createWorkGrouper, groupWork, threadTotals, workDone, WorkContent } from './WorkBlock';
import { TurnImages } from './TurnImages';
import { useDevServerOpener } from './devServer';
import { localTimestamp } from './Timestamp';
import {
  createUpdateCollapser,
  CutText,
  fromTurns,
  mayBeCut,
  settleCalls,
  turnConclusions,
  turnItems,
  isUpdate,
  type CollapsedSpan,
  type TranscriptEntry,
  type TurnEntry,
} from './transcriptView';
import { formatDuration, toolHeading, useNow } from './Trace';
import { ActionLine, type LinePart } from './ActionLine';
import { ActivityTiming } from './ActivityTiming';
import { ContextRing, ContextUsage, useOwnerStats } from './ContextUsage';
import { contextSummary, SkillsDialog, type ThreadContext } from './SkillsDialog';
import { completerPageStep, matchSkills, skillCountLabel } from './skillCompletions';
import {
  DecisionBriefs,
  Recommendation,
  ThreadDirectory,
  recommendedOptions,
  useDismiss,
} from './hooks';
import { DecisionBrief } from './DecisionBrief';
import { useReportOverComposer } from './reportPlacement';
import { fileToken, lastSentText, useFileMatches, useGrowWithText } from './composerAssist';
import { PlanStrip } from './PlanStrip';
import {
  briefMentionToken,
  composerText,
  matchBriefs,
  matchThreads,
  mentionQuery,
  mentionToken,
  shownOffset,
} from './threadMentions';
import { transcriptMotion } from './transcriptMotion';
import {
  captureTranscriptAnchor,
  readTranscriptAnchor,
  revealTranscriptItem,
  showTranscriptItem,
  showTranscriptItemIn,
  transcriptAnchorPosition,
  transcriptItemElement,
} from './transcriptAnchor';
import { answerLinks, type AnswerLink } from './answers';
import { useTranscript } from './useTranscript';
import { useWaitOwner } from './afterConfirmed';
import { NotCreated, confirmedLatest } from './provisional';
import { TRANSCRIPT_ROWS, useTurns } from './useTurns';
import { useRows } from './rows';
import { isCopyingFork, mergeItems, overRows, type TranscriptCache } from './transcripts';
import { MessageAttachments } from './MessageAttachments';
import { PlanTasks } from './PlanTasks';
import {
  answeredQuestions,
  answerNote,
  interruptedSince,
  messageOf,
  noteLine,
  planBuildMessage,
  questionCopyText,
  questionReplies,
  pageReplySource,
  userMessageText,
} from './userMessage';
import {
  clearSent,
  clearFirstRoute,
  composerDraft,
  flushDrafts,
  rememberScroll,
  sendRev,
  useComposerDraft,
  useComposerPosition,
} from './composerDrafts';
import { peerThreadsStore, rowsStore } from './rows';
import {
  OPEN_MACHINE_FILE,
  OPEN_WORKSPACE_DOCUMENT,
  workspacePath,
  type WorkspaceDocumentRequest,
} from './workspace';
import { track } from './usage';
import type {
  Attachment,
  Config,
  Item,
  NeedsHuman,
  QueuedMessage,
  OutstandingRequest,
  Thread,
  ThreadDetails,
} from './types';

const CONTEXT_RETRY_MS = 1_000;
const CONTEXT_RETRY_MAX_MS = 30_000;
const CONTEXT_RETRIES = 6;
/** Maximum items loaded automatically when restoring a passive saved scroll anchor. */
const MAX_AUTO_LOAD_ITEMS = 500;

const noContext: ThreadContext = { docs: [], skills: [], invalidSkills: [] };
const noItems: Item[] = [];

export { flushDrafts } from './composerDrafts';

type ThreadProps = {
  thread: Thread;
  save(patch: ThreadPatch): Promise<Thread>;
  fail(error: unknown): void;
  fork?(threadId: string, item: string): Promise<void>;
};

const none: ReadonlySet<string> = new Set();
const waitsForTurn = (message: PendingSend) =>
  message.delivery === 'queue' && message.state !== 'failed';

/**
 * `value`, or the copy already returned while its contents are the same, so
 * the memoized transcript skips renders that change nothing.
 */
function useSame<T>(value: T): T {
  const [kept, keep] = useState(value);
  if (kept === value || JSON.stringify(kept) === JSON.stringify(value)) return kept;
  keep(value);
  return value;
}

type ThreadChatProps = ThreadProps & {
  /** A transcript item to open at and highlight, from a search match or Needs you. */
  reveal?: string;
  revealNeed?: string;
  revealLatest?: boolean;
  repoUrl?: string;
  outstandingRequests?: OutstandingRequest[];
  /** Threads waiting on the user's answer, for the Waiting-on strip. */
  blockedThreads?: ReadonlySet<string>;
  /** Includes Needs You cards which do not put the thread in Waiting. */
  hasOpenNeed?: boolean;
  /** Registers this thread's handlers for files dropped on the conversation; returns their removal. */
  fileDrop?: (target: FileDropTarget) => () => void;
  /** Registers this thread's composer for files dropped onto its sidebar row; returns its removal. */
  threadDrop?: (threadId: string, recipient: ThreadDropRecipient) => () => void;
  details?: ThreadDetails;
  detailsError: string;
  transcripts: TranscriptCache;
  controlItems: Item[];
  queued: QueuedMessage[];
  config: Config;
  /** Opens the model menu, on `select` if given. */
  openPalette(select?: string, anchor?: DOMRect): void;
  /** A kill of this thread is on its way and the host has not reported the thread stopped. */
  stopping?: boolean;
  /**
   * Whether this chat holds the selection. Only that chat takes keyboard
   * focus on its own; the other pane of a split view leaves it where it is.
   */
  focused?: boolean;
  autoFocus?: boolean;
  /** Drops a thread whose host refused to create it; its unsent text stays on the Status board. */
  discard?(threadId: string): void;
  /** Discards a failed provisional thread and opens New Thread to pick a folder on its host. */
  chooseFolder?(thread: Thread): void;
  /** True only in dev builds; gates optional inline Tab debug pill. */
  devDebug?: boolean;
  openNextMessageDebug?(): void;
};

// Keep a thin memo shell around the inner function component so internal
// hooks/subscriptions stay on a regular FunctionComponent fiber in React 19.
export const ThreadChat = memo(function ThreadChat(props: ThreadChatProps) {
  return <ThreadChatInner {...props} />;
});

function ThreadChatInner({
  thread,
  details,
  detailsError,
  transcripts,
  controlItems,
  queued,
  save,
  fail,
  fork,
  config,
  openPalette,
  outstandingRequests = [],
  blockedThreads = none,
  hasOpenNeed = false,
  fileDrop,
  threadDrop,
  reveal: requestedReveal,
  revealNeed,
  revealLatest = false,
  repoUrl,
  stopping = false,
  focused = true,
  autoFocus = true,
  discard,
  chooseFolder,
  devDebug = false,
  openNextMessageDebug,
}: ThreadChatProps) {
  // A thread its host has not confirmed is asked nothing of its host: its
  // transcript is loaded and empty from the start (`transcripts.created`).
  const provisional = !!thread.provisional;
  const createFailed = thread.provisional?.failed;
  /** The thread a send was refused for, as its host never created it: said in the composer, never silently. */
  const [notSent, setNotSent] = useState<string>();
  // A thread this window's daemon owns, when it reads rows whole, is shown
  // from its `turns` rows: the newest are read by bytes until they fill the
  // pane, and a span of work reads its items when it opens.
  const selfHost = useSelfHost();
  const copyingFork = isCopyingFork(thread);
  const rowsMode =
    useContext(DaemonCapabilities).includes(TRANSCRIPT_ROWS) &&
    !provisional &&
    !copyingFork &&
    (!thread.host || thread.host === selfHost);
  const beforePageCommit = useRef<(() => void) | undefined>(undefined);
  const history = useTranscript(transcripts, thread.id, controlItems, rowsMode, () =>
    beforePageCommit.current?.(),
  );
  const rowView = useTurns(thread.id, rowsMode, true);
  // A new function after a reread empties the rows' items, so an open span
  // whose read it voided reads again.
  const epoch = history.epoch;
  const loadSpan = useCallback(
    (from: number, through?: number) => {
      if (rowsMode && epoch !== undefined) transcripts.span(thread.id, from, through).catch(fail);
    },
    [rowsMode, transcripts, thread.id, fail, epoch],
  );
  useLayoutEffect(() => followTranscripts(transcripts), [transcripts]);
  // A message in the transcript is one the host has taken: it records the
  // message's item as it takes the message off its queue. So the transcript's
  // copy is the one shown, never a queue row the window still holds, which
  // for a linked host's thread arrives a frame or more after the item, and
  // after the reply to it: drawn from that row, the message would sit below
  // its reply, then move above it.
  const rowEntries = useMemo(
    () => rowView.entries && overRows(turnItems(thread.id, rowView.entries), rowView.related),
    [thread.id, rowView.entries, rowView.related],
  );
  const rowItems = useMemo(
    () => rowEntries && overRows(rowEntries, history.items),
    [rowEntries, history.items],
  );
  // Nothing shows until the rows do: items the cache holds already, as from
  // a prefetch, would paint unplaced a frame before them.
  const items = rowsMode ? (rowItems ?? noItems) : history.items;
  /** The ids of the entries the rows show, work spans among them, which a saved position may name. */
  const rowIds = useMemo(
    () => new Set(rowView.entries?.map((entry) => entry.id)),
    [rowView.entries],
  );
  // An entry its row may hold cut, or one still running, whose row holds no
  // text, with no whole copy held, is read whole.
  const cutIds = useMemo(() => {
    const held = new Set(history.items.map((item) => item.id));
    return rowView.entries
      ?.filter(
        (entry) =>
          !held.has(entry.id) &&
          (mayBeCut(entry) || (entry.kind !== 'work' && entry.state === 'running')),
      )
      .map((entry) => entry.id)
      .join(' ');
  }, [rowView.entries, history.items]);
  useEffect(() => {
    for (const id of cutIds?.split(' ').filter(Boolean) ?? [])
      transcripts.item(thread.id, id).catch((error: unknown) => {
        console.debug('Could not read a transcript entry whole', id, error);
      });
  }, [transcripts, thread.id, cutIds, epoch]);
  // An answer the host took and the thread has not read yet shows with its
  // question, which may lie in rows not read: each such question is read alone.
  const answered = useRows((rows) => {
    if (!rowsMode) return '';
    const ids: string[] = [];
    for (const message of rows.queued.values())
      if (message.threadId === thread.id && message.answerTo) ids.push(message.answerTo);
    return ids.join(' ');
  });
  const unheldQuestions = answered
    .split(' ')
    .filter((id) => id && !rowIds.has(id) && !history.items.some((item) => item.id === id))
    .join(' ');
  useEffect(() => {
    for (const id of unheldQuestions.split(' ').filter(Boolean))
      transcripts.item(thread.id, id).catch((error: unknown) => {
        console.debug('Could not read the question of an unread answer', id, error);
      });
  }, [transcripts, thread.id, unheldQuestions, epoch]);
  /** What the transcript has loaded: the rows, or the item pages. */
  const view = useMemo(
    () =>
      rowsMode
        ? {
            loaded: rowView.loaded,
            before: rowView.before,
            loading: rowView.loading,
            error: rowView.error && `Could not load messages: ${rowView.error}`,
            latestReplyId: rowView.latestReplyId ?? null,
            load: rowView.loadOlder,
          }
        : history,
    [
      rowsMode,
      rowView.loaded,
      rowView.before,
      rowView.loading,
      rowView.error,
      rowView.latestReplyId,
      rowView.loadOlder,
      history,
    ],
  );
  const [latestTarget, setLatestTarget] = useState<string>();
  const latestItem =
    revealLatest && !latestTarget && view.loaded ? latestHumanItem(items)?.id : undefined;
  if (latestItem && !latestTarget) setLatestTarget(latestItem);
  /** An item a link in the conversation asked for that was not loaded yet. */
  const [jump, setJump] = useState<string>();
  const reveal = jump ?? requestedReveal ?? latestTarget;
  const [savedAnchor] = useState(thread.scrollAnchor);
  const [continueAnchor, setContinueAnchor] = useState(false);
  const [anchorDismissed, setAnchorDismissed] = useState(false);
  const activeSavedAnchor = anchorDismissed ? null : savedAnchor;
  /** Where the reader is in the turns shown before the items load; null at the latest. */
  const previewAnchor = useRef<{ id: string; offset: number } | null>(null);
  const [previewItem, setPreviewItem] = useState<string | null>(null);
  const anchor = reveal
    ? { id: reveal, offset: 72 }
    : revealLatest
      ? null
      : (activeSavedAnchor ?? (previewItem ? { id: previewItem, offset: 0 } : null));
  // Shown: an entry of the rows, or an item in a span whose items were read,
  // or one newer than every row; not a held item inside a span still unread,
  // or older than the rows read so far.
  const shows = (id: string) => {
    if (rowIds.has(id)) return true;
    const seq = history.items.find((item) => item.id === id)?.seq;
    if (seq === undefined) return false;
    const oldest = rowView.entries?.[0]?.seq;
    if (oldest === undefined || (seq < oldest && rowView.before !== null)) return false;
    return spanRead(history.spans, rowView.entries, seq);
  };
  const anchorMissing =
    !rowsMode &&
    !reveal &&
    !revealLatest &&
    activeSavedAnchor != null &&
    history.loaded &&
    history.before !== null &&
    !history.items.some((item) => item.id === activeSavedAnchor.id);
  const anchorCapped =
    anchorMissing && !continueAnchor && history.items.length >= MAX_AUTO_LOAD_ITEMS;
  const rowAnchor = useRowAnchor(
    transcripts,
    thread.id,
    rowsMode && view.loaded && anchor != null && !shows(anchor.id) ? anchor.id : undefined,
  );
  const oldestRow = rowView.entries?.[0]?.seq;
  // Opened at the latest human reply: rows are read back until one shows.
  const seekingLatest =
    revealLatest && !reveal && view.loaded && view.before !== null && !!view.latestReplyId;
  const restoring = rowsMode
    ? seekingLatest ||
      (anchor != null &&
        view.loaded &&
        !shows(anchor.id) &&
        (rowAnchor === undefined ||
          (rowAnchor !== null &&
            ((view.before !== null && oldestRow !== undefined && rowAnchor < oldestRow) ||
              !spanRead(history.spans, rowView.entries, rowAnchor)))))
    : history.loaded &&
      history.before !== null &&
      ((revealLatest && !reveal && history.latestReplyId !== null) ||
        (anchor != null &&
          !history.items.some((item) => item.id === anchor.id) &&
          (!!reveal || continueAnchor || history.items.length < MAX_AUTO_LOAD_ITEMS)));
  const pagesBack =
    restoring &&
    (!rowsMode ||
      seekingLatest ||
      (typeof rowAnchor === 'number' && oldestRow !== undefined && rowAnchor < oldestRow));
  useEffect(() => {
    if (pagesBack && !view.loading && !view.error) void view.load();
  }, [pagesBack, view]);
  const opensAtLatest =
    !requestedReveal && !jump && !revealLatest && !savedAnchor && !thread.scroll;
  // The saved turns stand in while the messages load, and while they fail to, as with their host
  // offline. A failed reset keeps `resetPending`, so a fork's dropped history never comes back.
  const previewing =
    !rowsMode && (!history.loaded || restoring) && !history.resetPending && opensAtLatest;
  const turnsPreview = useTurns(thread.id, previewing && !provisional && !copyingFork);
  const turns = turnsPreview.entries;
  const turnsShown = previewing && !!turns?.length;
  // Rows with earlier history above them stand on the dock, and stay there once it all loads.
  const [tail, setTail] = useState(false);
  if (!tail && view.loaded && view.before !== null) setTail(true);
  const showTail = tail || (turnsShown && turnsPreview.hasEarlier);
  const heldItems = useMemo(
    () => (turnsShown || rowsMode ? mergeItems(items, controlItems) : items),
    [turnsShown, rowsMode, items, controlItems],
  );
  // Placeholders appear only once a load has been slow for a beat, never
  // for the ordinary case where the page is cached or arrives at once.
  // While a fork is copying its history, a current daemon immediately serves a
  // `forkPreview` page from the source thread; against an older daemon that
  // returns empty rows mid-copy, show "Copying history…" instead of tripping
  // the 10 s message-load timeout.
  const copyingShown = useDelayedFlag(
    copyingFork && (!history.loaded || (!history.forkPreview && items.length === 0)),
    300,
  );
  const loadingShown = useDelayedFlag(!copyingFork && !view.loaded, 300);
  const waitingLong = useDelayedFlag(!copyingFork && !view.loaded, 10_000);
  const restoringShown = useDelayedFlag(restoring, 300);
  const [contents, updateDraft] = useComposerDraft(thread, fail);
  const { text: draft, attachments } = contents;
  const submittingThis = useSubmitting(thread.id);
  const launchIsCommitted = useLaunchCommitted();
  const composerLocked = submittingThis || !launchIsCommitted;
  // An edit that removes a file's last link takes the file out, and one
  // that links it again, as an undo does, brings it back. A link to a file
  // the message never had, as in a message pasted from another thread or
  // after the window lost what was cut, brings that file too, once the
  // thread's host has it.
  const setDraft = (text: string) => {
    let wanted: LinkedContent[] = [];
    let before = '';
    updateDraft((current) => {
      const attachments = relinkFiles(
        current.attachments,
        current.text,
        text,
        shelf(thread.id),
        true,
      );
      for (const file of current.attachments) {
        if (!attachments.includes(file)) {
          dropPreview(file.path);
          dropAttachmentPreview(file.path, fileHost(thread) ?? null);
        }
      }
      wanted = newlyLinked(attachments, current.text, text);
      before = current.text;
      return { text, attachments };
    });
    // In the order the text links them, a chip of a file still uploading
    // for another message among them, which lands here too.
    const had = new Set(uploadsLinked(before));
    const started = new Set<string>();
    let turn: Promise<unknown> = Promise.resolve();
    for (const link of attachmentLinks(text)) {
      if (started.has(link.target)) continue;
      started.add(link.target);
      const id = uploadOf(link.target);
      const landed = id === undefined || had.has(id) ? undefined : landingOf(id, thread.id);
      if (id !== undefined && landed) turn = attachLanding(id, link.label, landed, turn);
      const content = wanted.find((each) => each.targets[0] === link.target);
      if (content) turn = attachSaved(content, turn);
    }
  };
  const outbox = useOutbox(thread.id);
  const queuedIds = queued.map((message) => message.id).join(' ');
  const hostQueued = useMemo(() => new Set(queuedIds.split(' ').filter(Boolean)), [queuedIds]);
  const all = useMemo(
    () =>
      pendingSends(
        queued,
        outbox,
        new Set([...items, ...((turnsShown && turns) || [])].map((item) => item.id)),
      ),
    [items, queued, outbox, turnsShown, turns],
  );
  const sendAfterTurn = config.sendAfterTurn?.enabled ?? false;
  const pending = useSame(useMemo(() => all.filter((message) => !waitsForTurn(message)), [all]));
  const afterTurn = useMemo(() => all.filter(waitsForTurn), [all]);
  useEffect(() => {
    const received = new Set(items.map((item) => item.id));
    const listed = new Set(queued.map((message) => message.id));
    const held = outbox.filter(
      (message) => received.has(message.item.id) || listed.has(message.item.id),
    );
    const done = held.filter((message) => message.state === 'delivered');
    // Settled by its item; by the queue listing it only for an owner that
    // says nothing else (`acknowledgeListed`), once the first page has loaded.
    acknowledge(done.filter((message) => received.has(message.item.id)).map((m) => m.item.id));
    if (view.loaded) acknowledgeListed(done.map((message) => message.item.id));
    // The host holds a message whose answer never arrived: it was delivered.
    settleHeld(
      held.filter((message) => message.state === 'failed').map((message) => message.item.id),
    );
  }, [items, queued, outbox, view.loaded]);
  const [context, setContext] = useState<ThreadContext>();
  const { docs, skills } = context ?? noContext;
  const [showSkills, setShowSkills] = useState(false);
  const [completion, setCompletion] = useState<Completion>();
  const directory = useContext(ThreadDirectory);
  /** Owns the held send's model switch while the thread is being created: it ends with this view of it. */
  const modelWaits = useWaitOwner(thread.id);
  const [usageOpen, setUsageOpen] = useState(false);
  const [showLatest, setShowLatest] = useState(false);
  const transcriptId = useId();
  const ownerLink = useHostDirectory((hosts) => hostOf(thread, hosts));
  const ownerOffline = !!details?.ownerOffline || hostOffline(ownerLink);
  const stats = useOwnerStats(thread.id, details?.stats, ownerOffline);
  const read = new Set(stats?.skillsRead ?? []);
  // A string key keeps the lists stable across detail refreshes, so the transcript does not rerender.
  const prKey = attachedPrs(details);
  const prs = useMemo(
    () => (prKey === undefined ? UNKNOWN_PRS : knownPrs(prKey ? prKey.split(' ') : [])),
    [prKey],
  );
  const repositoryKey = useMemo(
    () =>
      [...new Set(prs.known ? prs.prs.map((url) => url.replace(/\/pull\/\d+.*$/, '')) : [])].join(
        ' ',
      ),
    [prs],
  );
  const repositories = useMemo(
    () => (repositoryKey ? repositoryKey.split(' ') : undefined),
    [repositoryKey],
  );
  // A daemon from before `github_repositories` cannot list them, so only known names resolve.
  const listRepositories = useContext(DaemonCapabilities).includes('github_repositories');
  const listedRepositories = useListedRepositories(
    [repoUrl, ...(repositories ?? [])],
    listRepositories,
  );
  const references = useMemo(
    () => ({ repoUrl, repositories, prs, listed: listedRepositories }),
    [repoUrl, repositories, prs, listedRepositories],
  );
  const model = thread.model || config.defaultModel;
  // Asked of the host that runs the thread: a linked host's providers are
  // its own, not this computer's.
  const modelHost = useHostDirectory((hosts) => fileHost(thread, hosts));
  const modelHostName = useHostDirectory((hosts) => hostName(thread, hosts));
  // Its windows too: the host reads the model by its own providers.
  const modelList = useLoadedModels(config, modelHost);
  const providers = windowProviders(config, modelHost, modelList);
  const defaultWindow = modelWindow(config, model, providers, modelList);
  const windowText = windowLabel(threadContextWindow(thread) ?? defaultWindow);
  // The composer names the window only when the user chose one other than the model's default.
  const chosenWindow =
    thread.contextWindow && thread.contextWindow !== defaultWindow
      ? windowLabel(thread.contextWindow)
      : undefined;
  const resumesOutage = useOwnerSupports(thread.host, RESUME_OUTAGE);
  const askAvailability = useOwnerSupports(thread.host, 'model_availability');
  const availability = useModelAvailability(
    config,
    model,
    askAvailability && !provisional,
    modelHost,
  );
  const unavailable = availability?.available === false ? availability : undefined;
  // A first message held before the composer mounted gets the same notice
  // as Send. Escape or a model choice dismisses it without replaying it.
  const [held, setHeldSend] = useState<
    { delivery: 'steer' | 'queue'; model: string } | 'initial' | undefined
  >('initial');
  const attempt = held === 'initial' ? contents.firstSend : held;
  const heldSend =
    attempt?.model === model && !(contents.firstSend && submittingThis)
      ? attempt.delivery
      : undefined;
  /** The thread's model now, as a send held on an earlier one reads it. */
  const currentModel = useRef(model);
  useLayoutEffect(() => {
    currentModel.current = model;
  }, [model]);
  const openDocument = useCallback(
    (document: string) => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: { document, threadId: thread.id } satisfies WorkspaceDocumentRequest,
        }),
      );
    },
    [thread.id],
  );
  const threadForReader = useRef(thread);
  const referencesForReader = useRef(references);
  useLayoutEffect(() => {
    threadForReader.current = thread;
    referencesForReader.current = references;
  }, [thread, references]);
  const openReplyInReader = useCallback((item: Item) => {
    const current = threadForReader.current;
    const refs = referencesForReader.current;
    openInReader({
      threadId: current.id,
      itemId: item.id,
      title: readerTitle(item.text, current.title || 'Reply'),
      text: item.text,
      at: item.at,
      recipientId: item.to,
      cwd: workspacePath(current),
      host: fileHost(current) ?? null,
      repoUrl: refs.repoUrl,
      repositories: refs.repositories,
      prs: refs.prs,
      listed: refs.listed,
    });
  }, []);
  const heldAnswers = useHeldAnswers(thread.id);
  const reportOverComposer = useReportOverComposer();
  const pendingApprovals = useMemo(
    () => heldItems.filter((item) => item.kind === 'approval' && item.state === 'pending'),
    [heldItems],
  );
  const briefs = useContext(DecisionBriefs);
  const warpDirectory = useContext(WarpDirectory);
  const dockDecisions = useMemo(
    () => openDecisions(thread.id, items, briefs, heldAnswers, warpDirectory),
    [thread.id, items, briefs, heldAnswers, warpDirectory],
  );
  const grantsForThread = useOwnerSupports(thread.host, APPROVE_FOR_THREAD);
  const revealsDocked =
    !!requestedReveal && dockDecisions.some((decision) => decision.item.id === requestedReveal);
  const composer = useComposerPosition(
    thread.id,
    autoFocus && focused && !pendingApprovals.length && !revealsDocked,
  );
  const chatFontSize = config.chat?.fontSize ?? 14;
  const chatDirection = config.chatDirection?.mode ?? 'ltr';
  useGrowWithText(composer, draft, chatFontSize);
  const sendMode = sendMessageMode.use();
  const sendKey = effectiveSendKeyLabel(config, sendMode, draft);
  const afterTurnKey = label(config, 'send_after_turn');
  const filePicker = useRef<HTMLInputElement>(null);
  const setupState = thread.setup?.state;
  useEffect(() => {
    if (provisional) return;
    let current = true;
    let retry: number | undefined;
    const load = (attempt: number) => {
      call<ThreadContext>('context', { threadId: thread.id })
        .then((context) => {
          if (current) setContext(context);
        })
        .catch((error: unknown) => {
          if (!current) return;
          if (!isLinkError(error)) return fail(error);
          if (attempt === CONTEXT_RETRIES)
            return fail(new Error(`Reading this thread's skills failed: ${String(error)}`));
          retry = window.setTimeout(
            () => load(attempt + 1),
            Math.min(CONTEXT_RETRY_MAX_MS, CONTEXT_RETRY_MS * 2 ** attempt),
          );
        });
    };
    load(0);
    return () => {
      current = false;
      window.clearTimeout(retry);
    };
  }, [thread.id, thread.cwd, thread.remote, setupState, provisional, fail]);
  const mentions = new Set(slashMentions(draft));
  const mentioned = skills.filter((skill) => mentions.has(skill.name));
  const skillsSummary = contextSummary({
    context,
    loaded: stats ? docs.length + read.size : undefined,
    attached: mentioned.length,
    ownerOffline,
  });
  const query = completion ? draft.slice(completion.start + 1, completion.end) : '';
  const mentionOpen = completion?.kind === 'thread';
  const files = useFileMatches(thread, mentionOpen ? query : undefined, fail);
  useBriefState(mentionOpen);
  const briefSummaries = useBriefSummaries(mentionOpen);
  const matchingBriefs = mentionOpen
    ? matchBriefs(
        briefSummaries.filter((brief) => !briefArchived(brief)),
        query,
        files.length ? 4 : 5,
      )
    : [];
  const completions: CompletionOption[] = !completion
    ? []
    : completion.kind === 'skill'
      ? matchSkills(skills, query).map((skill): CompletionOption => ({
          key: skill.path,
          kind: 'skill',
          label: `/${skill.name}`,
          detail: skill.description,
          text: `/${skill.name} `,
        }))
      : [
          ...matchImages(attachments, query).map((image): CompletionOption => ({
            key: `image:${image.path}`,
            kind: 'image',
            label: image.name,
            detail: 'Attached picture',
            picture: image.path,
            // A chip naming the picture, as a pasted file's link is.
            text: `${attachmentLink(image.name, image.path)} `,
          })),
          ...matchThreads(
            (() => {
              const local = rowsStore.get().threads;
              const peers = peerThreadsStore.get();
              const peerById = peers.length
                ? new Map(peers.map((entry) => [entry.id, entry.lastUsedAt]))
                : undefined;
              return directory.map((candidate) => {
                const live = local.get(candidate.id)?.lastUsedAt ?? peerById?.get(candidate.id);
                return live !== undefined && live !== candidate.lastUsedAt
                  ? { ...candidate, lastUsedAt: live }
                  : candidate;
              });
            })(),
            query,
            thread.id,
            files.length || matchingBriefs.length ? 5 : 8,
          ).map((candidate): CompletionOption => ({
            key: candidate.id,
            kind: 'thread',
            label: `@${candidate.title}`,
            detail: candidate.placement === 'active' ? 'Thread' : `Thread · ${candidate.placement}`,
            text: `${mentionToken(candidate)} `,
          })),
          ...matchingBriefs.map((brief): CompletionOption => ({
            key: `brief:${brief.id}`,
            kind: 'brief',
            label: brief.title,
            detail: brief.summary || 'Brief',
            text: `${briefMentionToken(brief)} `,
          })),
          ...files.map((file): CompletionOption => ({
            key: `file:${file.path}`,
            kind: 'file',
            label: file.path,
            detail: '',
            text: `${fileToken(file.path)} `,
          })),
        ];
  const completionKinds = new Set(completions.map((option) => option.kind));
  const activeCursor =
    completions.length > 0 ? Math.min(completion?.cursor ?? 0, completions.length - 1) : 0;
  const completerRef = useRef<HTMLDivElement>(null);
  const completerList = useRef<HTMLUListElement>(null);
  const completerPointerDown = useRef(false);
  const clearCompleterPointer = useRef<(() => void) | undefined>(undefined);
  useEffect(() => () => clearCompleterPointer.current?.(), []);
  const completionKind = completion?.kind;
  const completionCount = completions.length;
  useEffect(() => {
    if (!completionKind || completionCount === 0) clearCompleterPointer.current?.();
  }, [completionKind, completionCount]);
  useEffect(() => {
    if (!completionKind || completionCount === 0) return;
    completerList.current
      ?.querySelector<HTMLElement>('[aria-selected="true"]')
      ?.scrollIntoView?.({ block: 'nearest' });
  }, [completionKind, activeCursor, completionCount, query]);
  function updateCompletion(text: string, caret: number) {
    const before = text.slice(0, caret);
    const skill = /(^|\s)\/([\p{L}\p{M}\p{N}-]*)$/u.exec(before);
    if (skill) {
      setCompletion({ kind: 'skill', start: caret - skill[2].length - 1, end: caret, cursor: 0 });
      return;
    }
    const mention = mentionQuery(text, caret);
    if (mention) {
      setCompletion({ kind: 'thread', start: mention.start, end: mention.end, cursor: 0 });
      return;
    }
    setCompletion(undefined);
  }
  const insertWritten = useRef<
    | ((
        text: string,
        range?: { start: number; end: number },
        options?: { append?: boolean },
      ) => boolean)
    | null
  >(null);
  function complete(option: CompletionOption) {
    if (!completion || composerLocked) return;
    const range = { start: completion.start, end: completion.end };
    setCompletion(undefined);
    if (insertWritten.current?.(option.text, range)) return;
    const next = `${draft.slice(0, range.start)}${option.text}${draft.slice(range.end)}`;
    setDraft(next);
    const caret = shownOffset(composerText(next), range.start + option.text.length);
    requestAnimationFrame(() => composer.current?.setSelectionRange(caret, caret));
  }
  // Text the user chose to remember, with the message it came from, until
  // the dialog confirms or cancels it.
  const [remembering, setRemembering] = useState<{ text: string; item: string }>();
  const quote = useCallback(
    (selected: string) => {
      const input = composer.current;
      if (!input) return;
      input.focus({ preventScroll: true });
      input.setSelectionRange(input.value.length, input.value.length);
      // The browser's own edit, so the composer's input handling and undo history see it.
      document.execCommand('insertText', false, quoteText(composerDraft(thread).text, selected));
    },
    [composer, thread],
  );
  const rememberQuote = useCallback(
    (text: string, item: string) => setRemembering({ text, item }),
    [],
  );
  // Text quoted or referenced from a document in the workspace pane, which shows
  // this thread while its chat has the focus.
  useQuoteRequests(thread.id, quote);
  useInsertRequests(thread.id, (snippet: string) => {
    if (composerLocked) return;
    if (insertWritten.current?.(snippet)) return;
    let next = '';
    updateDraft((current) => {
      const prefix = !current.text || /\s$/.test(current.text) ? '' : ' ';
      next = `${current.text}${prefix}${snippet} `;
      return { ...current, text: next };
    });
    const input = composer.current;
    if (!input) return;
    input.focus({ preventScroll: true });
    const caret = shownOffset(composerText(next), next.length);
    requestAnimationFrame(() => input.setSelectionRange(caret, caret));
  });
  // A pasted or dropped file shows in the tray the instant it lands, with a
  // link to it in the text where it was put; the upload to the host runs
  // behind them, and Send waits only for uploads still in flight.
  const [uploading, setUploading] = useState<Upload[]>([]);
  async function attach(given: Iterable<AttachInput>, waitForActiveSend = true, append = false) {
    const files = [...given].map((file) => ({
      file,
      id: crypto.randomUUID(),
      name: file.name || 'pasted.png',
    }));
    for (const { id } of files) beginUpload(id, thread.id);
    // A picture writes nothing into the text: it shows in the tray as "Image N", which the
    // message can name (`@Image 1`) and which links it by that name as it is sent
    // (`withPictureLinks`). Any other file is linked where it was put.
    const pictures = new Set<string>(
      files.filter(({ file }) => isPicture(attachmentMediaType(file))).map(({ id }) => id),
    );
    const others = files.filter(({ id }) => !pictures.has(id));
    const linked = linkFiles(others, append);
    // Snapshot whether a Send is already in flight before any await: if not,
    // track this attach synchronously so a Send pressed right after a drop
    // waits for deferred reads and uploads to finish before submitting.
    const waitForSend =
      waitForActiveSend && submittingNow(thread.id) ? submissionSettled(thread.id) : null;
    // The link follows the file: to where the host saved it, or away with a
    // failed upload. The same content saved under another extension is the
    // file the message already has. Returns the path the message keeps.
    const land = (id: string, saved?: Attachment) => {
      let kept: string | undefined;
      updateDraft((current) => {
        const files = shelf(thread.id);
        // The same content is one file: the one the message has, or had
        // before its link was deleted, whatever extension it came with.
        const attached = saved && current.attachments.find((a) => sameContent(a.path, saved.path));
        const file = attached ?? (saved && (shelved(files, saved.path) ?? saved));
        settleUpload(id, file && { path: file.path, name: file.name });
        // A file whose link was deleted while it uploaded stays out, ready for an undo.
        const linked = !!file && (pictures.has(id) || linksFile(current.text, id, file.path));
        if (file && !attached && !linked) shelve(files, file);
        kept = linked ? file?.path : undefined;
        const added =
          file && pictures.has(id) ? { ...file, name: nextImageName(current.attachments) } : file;
        return {
          ...current,
          text: settle(current.text, id, file).text,
          attachments:
            !added || attached || !linked ? current.attachments : [...current.attachments, added],
        };
      });
      return kept;
    };
    const run = async () => {
      try {
        await launchCommitted();
        if (waitForSend) await waitForSend;
      } catch (error) {
        for (const { id, file } of files) {
          if (isDeferredFile(file)) file.cancel();
          land(id);
        }
        throw error;
      }
      // A box locked while a message was sent took no links; they follow the next message's text.
      if (!linked && others.length)
        updateDraft((current) => ({
          ...current,
          text: `${current.text}${/\S$/.test(current.text) ? ' ' : ''}${uploadLinks(others, current.text)} `,
        }));
      const started: Promise<void>[] = [];
      let before: Promise<unknown> = Promise.resolve();
      for (const { file, id, name } of files) {
        const initialType = attachmentMediaType(file);
        setUploading((current) => [...current, { id, name, mediaType: initialType }]);
        const loaded = isDeferredFile(file) ? file.load() : Promise.resolve<File | null>(file);
        // A picture shows from the file in hand, before the host has it; if it
        // cannot be read here, that is reported and the host's copy shows once it lands.
        // Decide preview eligibility from the resolved file so extensionless images
        // whose MIME type was sniffed from bytes and Windows files with legacy or
        // missing `File.type` both get a pending preview.
        type PendingLocalPreview = { url?: string; filePreview?: AttachmentFilePreview };
        const preview: Promise<PendingLocalPreview> = loaded.then(
          (real): Promise<PendingLocalPreview> | PendingLocalPreview => {
            if (!real) return {};
            const resolvedType = attachmentMediaType(real);
            if (resolvedType && resolvedType !== initialType) {
              setUploading((current) =>
                current.map((entry) =>
                  entry.id === id ? { ...entry, mediaType: resolvedType } : entry,
                ),
              );
            }
            if (!isPicture(resolvedType)) {
              return readBlobAttachmentPreview(real).then(
                (filePreview): PendingLocalPreview => {
                  if (filePreview) {
                    setUploading((current) =>
                      current.map((entry) => (entry.id === id ? { ...entry, filePreview } : entry)),
                    );
                  }
                  return { filePreview };
                },
                (): PendingLocalPreview => ({}),
              );
            }
            return readPreview(real, resolvedType).then(
              (url): PendingLocalPreview => {
                setUploading((current) =>
                  current.map((entry) => (entry.id === id ? { ...entry, preview: url } : entry)),
                );
                return { url };
              },
              (error: unknown): PendingLocalPreview => {
                fail(error);
                return {};
              },
            );
          },
          (): PendingLocalPreview => ({}),
        );
        const turn = before;
        const upload = loaded
          .then((real) => (real ? saveAttachment(real, thread) : undefined))
          .then(
            async (saved) => {
              // Files land in the order they were given, the order the model sees them in.
              await turn;
              if (!saved) {
                land(id);
                return;
              }
              const { url, filePreview } = await preview;
              // Kept under the path the message keeps, before the tile renders.
              const kept = land(id, saved);
              if (url && kept) keepPreview(kept, url);
              if (filePreview && kept) {
                const targetHost = fileHost(thread) ?? null;
                keepAttachmentPreview(kept, targetHost, filePreview);
                primeHeldAttachmentPreview(kept, targetHost, filePreview);
              }
            },
            (error: unknown) => {
              land(id);
              throw error;
            },
          )
          .finally(() => {
            setUploading((current) => current.filter((entry) => entry.id !== id));
          });
        // The next file waits for this one and every one before it, landed or failed.
        before = Promise.allSettled([turn, upload]);
        trackUpload(thread.id, upload);
        started.push(upload);
      }
      await Promise.all(started);
    };
    const promise = run();
    if (!waitForSend) trackUpload(thread.id, promise);
    return promise;
  }
  /** Attaches the saved file `content` names; see `attachFound`. */
  function attachSaved(content: LinkedContent, turn: Promise<unknown>) {
    return attachFound(
      {
        id: `linked:${content.targets[0]}`,
        name: content.label,
        mediaType: mediaTypeOf(content.targets[0]),
      },
      Promise.resolve(content),
      turn,
    );
  }
  /**
   * Attaches what upload `id`, given to another message, lands as. Its links
   * here follow it as they do there: to the saved file, or away with a
   * failed upload. See `attachFound`.
   */
  function attachLanding(
    id: string,
    label: string,
    landed: Promise<LandedFile | undefined>,
    turn: Promise<unknown>,
  ) {
    return attachFound(
      { id: `linked:${uploadTarget(id)}`, name: label, mediaType: mediaTypeOf(label) },
      landed.then((file) => {
        updateDraft((current) => {
          const text = settle(current.text, id, file).text;
          return text === current.text ? current : { ...current, text };
        });
        return file && { label: file.name, targets: [file.path] };
      }),
      turn,
    );
  }
  /**
   * Attaches the saved file `source` names once it is known, with a tile
   * while the thread's host is asked for it, once `turn`, the file linked
   * before it, has landed; Send waits for it like an upload. A file the text
   * no longer links by then stays out, ready for an undo. Resolves once it
   * and every file before it settled.
   */
  function attachFound(
    tile: Upload,
    source: Promise<LinkedContent | undefined>,
    turn: Promise<unknown>,
  ) {
    setUploading((current) =>
      current.some((entry) => entry.id === tile.id) ? current : [...current, tile],
    );
    const found = source
      .then((linked) => linked && findLinkedFile(linked, thread))
      .then(async (result) => {
        // Files land in the order the text links them, the order the model sees them in.
        await turn;
        if (!result) return;
        const { file, preview } = result;
        let kept = false;
        updateDraft((current) => {
          if (current.attachments.some((held) => sameContent(held.path, file.path))) return current;
          if (!linksContent(withSettledUploads(current.text, 0).text, file.path)) {
            shelve(shelf(thread.id), file);
            return current;
          }
          kept = true;
          return { ...current, attachments: [...current.attachments, file] };
        });
        if (kept && preview) keepPreview(file.path, preview);
      }, fail)
      .finally(() => setUploading((current) => current.filter((entry) => entry.id !== tile.id)));
    trackUpload(thread.id, found);
    return Promise.allSettled([turn, found]);
  }
  /**
   * Writes a link to each file at the caret, or after the text when the
   * message box does not have the focus, as for a drop. Returns false when
   * the box is locked, as while a message is sent, and took none.
   */
  function linkFiles(files: { id: string; name: string }[], append = false) {
    const input = composer.current;
    if (!input || input.readOnly) return false;
    if (!files.length) return true;
    const links = uploadLinks(files, draftRef.current);
    // Insert through MentionTextarea so drops into an unfocused window (e.g.
    // from Windows File Explorer into WebView2) record one undoable edit
    // without relying on `document.execCommand('insertText')`.
    if (insertWritten.current?.(links, undefined, { append })) return true;
    if (append || document.activeElement !== input) {
      input.focus({ preventScroll: true });
      input.setSelectionRange(input.value.length, input.value.length);
    }
    const before = input.value.slice(0, input.selectionStart);
    const after = input.value.slice(input.selectionEnd);
    return document.execCommand(
      'insertText',
      false,
      `${/\S$/.test(before) ? ' ' : ''}${links}${/^\s/.test(after) ? '' : ' '}`,
    );
  }
  const [dropping, setDropping] = useState(false);
  const attachLatest = useRef(attach);
  useLayoutEffect(() => {
    attachLatest.current = attach;
  });

  function insertDroppedUris(uris: string[]) {
    if (!uris.length) return;
    const text = uris.join('\n');
    const input = composer.current;
    if (input && !input.readOnly) {
      if (document.activeElement !== input) {
        input.focus({ preventScroll: true });
        input.setSelectionRange(input.value.length, input.value.length);
      }
      const before = input.value.slice(0, input.selectionStart);
      const after = input.value.slice(input.selectionEnd);
      document.execCommand(
        'insertText',
        false,
        `${/\S$/.test(before) ? ' ' : ''}${text}${/^\s/.test(after) ? '' : ' '}`,
      );
      return;
    }
    // Box is locked (e.g. Send is already waiting on this pending drop) or
    // unmounted: commit directly into this thread's draft before Send reads it.
    updateDraft((current) => ({
      ...current,
      text: `${current.text}${/\S$/.test(current.text) ? ' ' : ''}${text}`,
    }));
  }
  const insertDroppedUrisLatest = useRef(insertDroppedUris);
  useLayoutEffect(() => {
    insertDroppedUrisLatest.current = insertDroppedUris;
  });
  function attachPending(batch: DeferredDropBatch, append = false) {
    // Snapshot synchronously at drop_start whether this landed on the composer
    // itself: other editable fields inside the conversation pane (e.g. Find)
    // must receive delayed URLs directly rather than mutating the draft.
    const droppedOnComposer =
      batch.editableTarget !== null && batch.editableTarget === composer.current;
    const waitForSend = submittingNow(thread.id) ? submissionSettled(thread.id) : null;
    const start = () => {
      const promise = batch.ready.then((result) => {
        if (result.kind === 'files' && result.files.length) {
          return attachLatest.current(result.files, false, append);
        }
        if (result.kind === 'uris' && result.uris.length) {
          if (droppedOnComposer) {
            insertDroppedUrisLatest.current(result.uris);
          } else if (batch.editableTarget?.isConnected) {
            insertFallbackUris(batch.editableTarget, result.uris);
          }
        }
        return undefined;
      });
      trackUpload(thread.id, promise);
      return promise;
    };
    return waitForSend ? waitForSend.then(start) : start();
  }
  const attachPendingLatest = useRef(attachPending);
  useLayoutEffect(() => {
    attachPendingLatest.current = attachPending;
  });
  useEffect(
    () =>
      fileDrop?.({
        attach: (files) => void attachLatest.current(files).catch(fail),
        attachPending: (batch) => void attachPendingLatest.current(batch).catch(fail),
        setDropping,
      }),
    [fileDrop, fail],
  );
  useEffect(
    () =>
      threadDrop?.(thread.id, {
        // Sidebar drops always append at the end so restoring a saved selection
        // when switching into a thread never overwrites its unsent draft.
        attach: (files) => void attachLatest.current(files, true, true).catch(fail),
        attachPending: (batch) => void attachPendingLatest.current(batch, true).catch(fail),
        focusComposer: () => {
          const input = composer.current;
          if (!input) return;
          input.focus({ preventScroll: true });
          if (document.activeElement !== input) {
            requestAnimationFrame(() => {
              composer.current?.focus({ preventScroll: true });
            });
          }
        },
      }),
    [threadDrop, thread.id, fail, composer],
  );
  const list = useRef<HTMLDivElement>(null);
  const contentMenu = useRef<ContentContextMenuHandle>(null);
  const runningTools = thread.runningTools;
  const runningCalls = useMemo(
    () => ({
      running: new Set(runningTools ?? []),
      stop: (call: string) =>
        act({ action: 'cancel_tool', id: thread.id, call }).then(
          () => undefined,
          (error: unknown) => {
            fail(error);
            throw error;
          },
        ),
    }),
    [runningTools, thread.id, fail],
  );
  const floor = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const dock = useRef<HTMLDivElement>(null);
  const spacer = useRef<HTMLDivElement>(null);
  const motion = useRef<ReturnType<typeof transcriptMotion>>(undefined);
  // The dock floats over the transcript's foot without altering the scroller's
  // height. Mirror its height onto the spacer so the last message settles clear
  // of it, and pass the pane's height onto the dock so panels cap against it
  // without restyling every message in the transcript.
  useLayoutEffect(() => {
    const element = dock.current;
    const pane = element?.parentElement;
    if (!element || !pane) return;
    const measure = () => {
      const height = `${Math.ceil(element.getBoundingClientRect().height)}px`;
      if (spacer.current && spacer.current.style.height !== height) {
        spacer.current.style.height = height;
        motion.current?.update();
      }
      element.style.setProperty('--pane-height', `${pane.clientHeight}px`);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    observer.observe(pane);
    return () => observer.disconnect();
  }, []);
  const latest = useRef(thread);
  const draftRef = useRef(draft);
  const attachmentsRef = useRef(attachments);
  const scrollRef = useRef(revealLatest ? 0 : thread.scroll);
  const observedScroll = useRef(0);
  useLayoutEffect(() => {
    latest.current = thread;
  }, [thread]);
  useLayoutEffect(() => {
    draftRef.current = draft;
    attachmentsRef.current = attachments;
  }, [draft, attachments]);
  const busy = thread.status === 'running' || thread.status === 'waiting';
  const sending = pending.some((message) => message.state !== 'failed');
  const closedKey = `river-pilot:report:${thread.id}:closed`;
  const [closedReport, setClosedReport] = useState(() => localStorage.getItem(closedKey));
  // With decisions over the message box, the thread that acts for the user keeps its latest
  // report or reply to the user there too, until the user replies or closes it.
  const reports = reportOverComposer && !!thread.delegate;
  const lastReport = reports
    ? items.findLast(
        (item) =>
          (item.kind === 'assistant' && (item.reply || item.notification)) ||
          (item.kind === 'user' && messageOf(item).type === 'text'),
      )
    : undefined;
  const report =
    !sending && lastReport?.kind === 'assistant' && lastReport.id !== closedReport
      ? lastReport
      : undefined;
  // The latest report can be older than the loaded page: load back to it.
  const reportBehind =
    reports &&
    !lastReport &&
    view.before !== null &&
    !!view.latestReplyId &&
    view.latestReplyId !== closedReport;
  useEffect(() => {
    if (reportBehind && !view.loading && !view.error) void view.load();
  }, [reportBehind, view]);
  const closeReport = (id: string) => {
    setClosedReport(id);
    try {
      localStorage.setItem(closedKey, id);
    } catch (error) {
      fail(error);
    }
  };
  const live = busy || thread.status === 'delegating';
  // Stop shows as pressed from the click, until the host answers or the turn ends.
  const [stopSent, setStopSent] = useState(false);
  if (stopSent && !live) setStopSent(false);
  const ending = stopping || stopSent;
  function stopTurn() {
    setStopSent(true);
    act({ action: 'stop', id: thread.id })
      .catch(fail)
      .finally(() => setStopSent(false));
  }
  // A thread nobody has written in, whose agent is not at work: it offers a start.
  const unstarted =
    view.loaded &&
    !restoring &&
    heldItems.length === 0 &&
    all.length === 0 &&
    thread.status === 'idle' &&
    !thread.setup &&
    !thread.parent;
  const silentMs = useOwnerSilence(live || sending ? ownerLink : null);
  const silent =
    silentMs !== null && ownerLink
      ? `${ownerLink.name} not responding for ${formatGap(silentMs)}`
      : null;
  const slot: SlotStatus =
    view.loaded || sending || (live && !turnsShown)
      ? slotStatus({
          status: thread.status,
          items,
          compacting: !!thread.compacting,
          retry: !!thread.retry,
          sending,
          waits: outstandingRequests.length > 0,
        })
      : 'none';
  const historyBeforeRef = useRef(view.before);
  const anchorDismissedRef = useRef(anchorDismissed);
  useLayoutEffect(() => {
    historyBeforeRef.current = view.before;
    anchorDismissedRef.current = anchorDismissed;
  }, [view.before, anchorDismissed]);
  const previewShown = turnsShown || pending.length > 0;
  useLayoutEffect(() => {
    const preview = !view.loaded && previewShown;
    if (
      (!view.loaded && !preview) ||
      restoring ||
      !list.current ||
      !floor.current ||
      !content.current
    )
      return;
    const viewport = list.current;
    const body = content.current;
    const activeSaved = anchorDismissedRef.current ? null : savedAnchor;
    const anchor = reveal
      ? { id: reveal, offset: 72 }
      : revealLatest
        ? null
        : (activeSaved ?? previewAnchor.current);
    const initial = anchor ? transcriptAnchorPosition(viewport, body, anchor) : scrollRef.current;
    // If passive restoration stopped at the item cap while the saved reading
    // position is still further back, keep that saved anchor instead of
    // overwriting it with the fallback latest position.
    let keepingUnresolvedAnchor =
      !preview &&
      !reveal &&
      !revealLatest &&
      activeSaved != null &&
      initial === null &&
      historyBeforeRef.current !== null;
    const controller = transcriptMotion(
      list.current,
      floor.current,
      content.current,
      initial ?? 0,
      (position, following) => {
        observedScroll.current = position;
        setShowLatest(!following);
        if (preview) {
          previewAnchor.current = following ? null : readTranscriptAnchor(viewport, body);
          setPreviewItem(previewAnchor.current?.id ?? null);
          return;
        }
        if (keepingUnresolvedAnchor) {
          if (following && !anchorDismissedRef.current) return;
          keepingUnresolvedAnchor = false;
          if (!anchorDismissedRef.current) {
            anchorDismissedRef.current = true;
            setAnchorDismissed(true);
          }
        }
        scrollRef.current = following ? 0 : position;
        rememberScroll(
          thread.id,
          save,
          scrollRef.current,
          following ? null : readTranscriptAnchor(viewport, body),
        );
      },
      anchor ? initial === null : scrollRef.current === 0,
    );
    motion.current = controller;
    const hide = reveal ? revealTranscriptItem(viewport, reveal, revealNeed) : undefined;
    if (reveal && reveal === jump)
      transcriptItemElement(viewport, reveal)?.focus({ preventScroll: true });
    return () => {
      hide?.();
      controller.dispose();
      if (motion.current === controller) motion.current = undefined;
    };
  }, [
    view.loaded,
    previewShown,
    restoring,
    thread.id,
    save,
    reveal,
    revealNeed,
    revealLatest,
    savedAnchor,
    jump,
  ]);
  const showItem = useCallback((from: Element, id: string) => {
    if (!showTranscriptItem(from, id)) setJump(id);
  }, []);
  const jumpToItem = useCallback((id: string) => {
    if (!showTranscriptItemIn(list.current, id)) setJump(id);
  }, []);
  const openAlerts = useMemo(
    () => openThreadAlerts(thread.id, items, controlItems),
    [thread.id, items, controlItems],
  );
  const lastVisibleItemId = useMemo(
    () => lastVisibleTranscriptItemId(items, pending.length),
    [items, pending.length],
  );
  const showAlertBanner = shouldShowAlertBanner({
    openAlerts,
    historyLoaded: view.loaded,
    restoring,
    turnsShown,
    lastVisibleItemId,
  });
  /** `history.loaded` and `restoring` as of the latest commit, for a page that started loading earlier. */
  const historyLoadedNow = useRef(view.loaded);
  const restoringNow = useRef(restoring);
  const snapToLatest = useRef(false);
  const restoreAnchor = useRef<(() => void) | undefined>(undefined);
  useLayoutEffect(() => {
    historyLoadedNow.current = view.loaded;
    restoringNow.current = restoring;
    beforePageCommit.current = () => {
      // Only page commits onto an already-loaded transcript need motion
      // coordination here: initial loads (`loaded: false -> true`) and reveal
      // or saved-anchor restorations place the view in the setup effect above.
      if (!historyLoadedNow.current || restoringNow.current || !list.current || !content.current)
        return;
      if (motion.current?.following()) {
        restoreAnchor.current = undefined;
        snapToLatest.current = true;
        return;
      }
      snapToLatest.current = false;
      motion.current?.reflow('preserve');
      restoreAnchor.current = captureTranscriptAnchor(list.current, content.current);
    };
  }, [view.loaded, restoring]);
  // A page of items commits through the cache, which runs `beforePageCommit`;
  // rows commit through the row store, so their read runs it.
  function loadEarlier() {
    void (rowsMode ? view.load(() => beforePageCommit.current?.()) : history.load());
  }
  function approachHistory() {
    const viewport = list.current;
    if (
      !viewport ||
      viewport.scrollTop > Math.min(600, viewport.clientHeight) ||
      !view.loaded ||
      view.before === null ||
      view.loading ||
      view.error ||
      restoring
    )
      return;
    loadEarlier();
  }
  /** Find holds a query: every row is read, so it finds what any of them says. */
  const [finding, setFinding] = useState(false);
  /**
   * Reads older rows, with no input, while those shown fall short of the
   * pane and a margin of another pane, or while find holds a query: the
   * pane is full on any monitor, and stays full as it grows.
   */
  const fill = useEffectEvent(() => {
    const viewport = list.current;
    const body = content.current;
    if (
      !rowsMode ||
      !viewport ||
      !body ||
      !view.loaded ||
      view.before === null ||
      view.loading ||
      view.error ||
      restoring
    )
      return;
    if (finding || body.getBoundingClientRect().height < viewport.clientHeight * 2) loadEarlier();
  });
  useLayoutEffect(() => fill(), [rowView.entries, rowView.loading, rowView.before, finding]);
  useEffect(() => {
    const viewport = list.current;
    if (!rowsMode || !viewport) return;
    const observer = new ResizeObserver(() => fill());
    observer.observe(viewport);
    return () => observer.disconnect();
  }, [rowsMode]);
  useLayoutEffect(() => {
    if (restoreAnchor.current) {
      restoreAnchor.current();
      restoreAnchor.current = undefined;
      motion.current?.scrolled();
    }
    if (snapToLatest.current) {
      snapToLatest.current = false;
      if (motion.current?.following()) {
        motion.current.latest(false);
        return;
      }
    }
    motion.current?.update();
  }, [history.state, items, busy, queuedIds, outbox, view.before]);
  const submissionToReveal = pending.find((message) => message.state !== 'failed')?.item.id;
  useLayoutEffect(() => {
    if (!submissionToReveal) return;
    if (savedAnchor != null && !anchorDismissedRef.current) {
      anchorDismissedRef.current = true;
      setAnchorDismissed(true);
      scrollRef.current = 0;
      rememberScroll(thread.id, save, 0, null);
    }
    motion.current?.latest();
  }, [submissionToReveal, savedAnchor, thread.id, save]);
  useEffect(
    () => () => {
      void flushDrafts(latest.current.id).catch(fail);
    },
    [fail],
  );
  useEffect(() => {
    // Typed text is already scheduled for disk; leaving the window writes it now.
    const flush = () => void flushDrafts().catch(fail);
    const hidden = () => {
      if (document.visibilityState === 'hidden') flush();
    };
    window.addEventListener('blur', flush);
    window.addEventListener('beforeunload', flush);
    document.addEventListener('visibilitychange', hidden);
    return () => {
      window.removeEventListener('blur', flush);
      window.removeEventListener('beforeunload', flush);
      document.removeEventListener('visibilitychange', hidden);
    };
  }, [fail]);
  const composerBox = useRef<HTMLElement>(null);
  const contextAnchor = useRef<HTMLSpanElement>(null);
  useDismiss(usageOpen, contextAnchor, () => setUsageOpen(false));
  const closeSkills = useCallback(() => {
    setShowSkills(false);
    composer.current?.focus({ preventScroll: true });
  }, [composer]);
  /**
   * Sends the draft through `submitComposer`, one send at a time, the
   * composer locked meanwhile. With `check`, the model a held send was
   * pressed on, the thread's host is asked whether it serves that model just
   * before the message goes.
   */
  // Tab suggestions (`draftSuggestion.ts`): on by default on this device
  // (quiet until a model is chosen). The thread's owner answers, by its own
  // model setting: this computer's daemon for its own threads, a linked host
  // for its threads.
  const suggestNext = suggestMyNextMessage.use() === 'on';
  const backgroundWork = backgroundWorkWaiting(thread);
  const reply = useMemo(
    () =>
      suggestNext && view.loaded
        ? suggestionReply(items, view.before !== null, backgroundWork)
        : undefined,
    [items, suggestNext, view.loaded, view.before, backgroundWork],
  );
  const [composing, setComposing] = useState(false);
  const local = modelHost === undefined;
  const idleReason = idleBlockReason(thread);
  const blockedOnOutstanding = !backgroundWork && outstandingRequests.length > 0;
  const suggestionEligible =
    !composerLocked &&
    !ending &&
    !idleReason &&
    !all.length &&
    !queued.length &&
    !blockedOnOutstanding &&
    !hasOpenNeed &&
    !pendingApprovals.length &&
    !dockDecisions.length;
  const suggestionComposerBusy = composing || Boolean(completion);
  const suggestionPaneVisible =
    !ownerOffline && !restoring && !usageOpen && !showSkills && !remembering && !uploading.length;
  const suggestionBlockReason = composerLocked
    ? 'composer_locked'
    : ending
      ? 'turn_ending'
      : idleReason
        ? idleReason
        : all.length || queued.length
          ? 'queued_messages'
          : blockedOnOutstanding
            ? 'outstanding_requests'
            : hasOpenNeed
              ? 'open_need'
              : pendingApprovals.length
                ? 'pending_approval'
                : dockDecisions.length
                  ? 'dock_decision'
                  : composing
                    ? 'ime_composing'
                    : completion
                      ? 'completion_open'
                      : ownerOffline
                        ? 'owner_offline'
                        : restoring
                          ? 'restoring_history'
                          : uploading.length
                            ? 'uploading_attachment'
                            : usageOpen || showSkills || remembering
                              ? 'popover_open'
                              : undefined;
  const suggestion = useDraftSuggestion(
    thread.id,
    reply,
    local ? config.nextMessage?.model : undefined,
    suggestionEligible,
    suggestionPaneVisible,
    contents,
    suggestionComposerBusy,
    suggestionBlockReason,
    backgroundWork,
  );
  const inlineTabStatusEnabled = showInlineTabStatus.use() === 'on';
  const suggestionDebug = useDraftSuggestionDebug(
    devDebug && inlineTabStatusEnabled ? thread.id : undefined,
  );
  const appendSuggestion = useRef<((text: string) => boolean) | null>(null);
  const insertSuggestion = () =>
    suggestion.accept((text) => {
      const inserted = appendSuggestion.current?.(text) ?? false;
      if (inserted) track({ event: 'suggestion_accepted' });
      return inserted;
    });
  const suggestionId = useId();
  const acceptedTabDown = useRef(false);
  const sendNow = (delivery: 'steer' | 'queue', check?: string, sent?: () => void) =>
    oneSendAtATime(thread.id, () => submitComposer(delivery, check, sent));
  /**
   * Sends the draft, unless no provider serves the thread's model: then it
   * keeps the draft and asks for a model instead, never switching it. That
   * answer may be out of date, as after a sign-in on the thread's host, so
   * the send goes on all the same, as any other, and asks the host afresh
   * before it sends: Send never stays blocked on a cached answer alone.
   * `sent` runs where the message is sent, after every check that finds
   * nothing to send: a shortcut reports itself there (`reportKey`).
   */
  const send = (delivery: 'steer' | 'queue' = 'steer', sent?: () => void) => {
    // A refused create leaves its text to keep or discard. While the first
    // send checks the model, Enter must not queue a second, unchecked send.
    if (createFailed !== undefined || (contents.firstSend && submittingThis))
      return Promise.resolve();
    if (unavailable) {
      setHeldSend({ delivery, model });
      return sendNow(delivery, model, sent);
    }
    // Sending from a provisional row cannot dismiss a first prompt that
    // only arrives when the host confirms the thread.
    if (held !== 'initial' || contents.firstSend) setHeldSend(undefined);
    return sendNow(delivery, undefined, sent);
  };
  /**
   * Whether the thread's host, asked now, serves `check`, the model a held
   * send was pressed on, and the thread still has it. Unknown counts as not:
   * the message waits for a host that can say.
   */
  async function served(check: string) {
    const fresh = await askModelAvailability(config, check, modelHost);
    return !!fresh && fresh.available !== false && currentModel.current === check;
  }
  async function submitComposer(delivery: 'steer' | 'queue', check?: string, sent?: () => void) {
    await launchCommitted();
    // Attachments still on their way up land first, including ones started
    // before this view remounted; a failed one was already reported and
    // simply is not attached.
    await uploadsSettled(thread.id);
    // A file the text links but the draft lacks, as when the window closed
    // while the host was asked for it, is asked for again.
    let turn: Promise<unknown> = Promise.resolve();
    const draftNow = composerDraft(thread);
    for (const content of newlyLinked(
      draftNow.attachments,
      '',
      withSettledUploads(draftNow.text, 0).text,
    ))
      turn = attachSaved(content, turn);
    await uploadsSettled(thread.id);
    // The shared draft, not this view's refs: an upload can land after the view unmounts.
    const current = composerDraft(thread);
    // A link to an upload that landed reads as the saved file; one that never
    // landed goes. Every link names the file the message carries.
    const prompt = withPictureLinks(
      canonicalLinks(withoutUploads(withSettledUploads(current.text, 0).text), current.attachments),
      current.attachments,
    );
    if (!prompt.trim() && current.attachments.length === 0) return;
    const files = current.attachments;
    const clearedRev = sendRev();
    // A send held on its model goes only if the host serves the model now;
    // if not, nothing is sent and the composer keeps everything.
    if (check !== undefined) {
      if (!(await served(check))) return;
      setHeldSend(undefined);
    }
    sent?.();
    try {
      // Which provider and model the message goes to, where those are public names: the
      // host names them only for a built-in provider still at its own address. A linked
      // host's providers' addresses are not known here, so its models are not named.
      track({
        event: 'model_used',
        model: {
          reference: model,
          baseUrl: modelHost
            ? ''
            : ((config.providers ?? []).find(({ id }) => id === model.split('/', 1)[0])?.baseUrl ??
              ''),
        },
      });
      // Shown at once; on a thread its host has not confirmed, it goes once the host does.
      await submit(
        {
          id: crypto.randomUUID(),
          threadId: thread.id,
          prompt,
          skills: mentioned,
          attachments: files,
          delivery,
        },
        clearedRev,
      );
    } catch (error) {
      // The host never created the thread the message names: it was not
      // sent and stays as the draft, and the composer says so.
      if (error instanceof NotCreated) {
        setNotSent(error.threadId);
        return;
      }
      throw error;
    }
    setNotSent(undefined);
    clearSent(thread.id, { text: current.text, attachments: files }, clearedRev);
    // The message reads its pictures from the host; the composer's copies go unless it still holds them.
    const kept = new Set(composerDraft(thread).attachments.map((attachment) => attachment.path));
    for (const file of files) {
      if (!kept.has(file.path)) {
        dropPreview(file.path);
        dropAttachmentPreview(file.path, fileHost(thread) ?? null);
      }
    }
  }

  const runningWork = useMemo(
    () => (
      <OwnerSilent.Provider value={silent !== null}>
        <RunningWork
          thread={thread}
          items={heldItems}
          scroller={list}
          fail={fail}
          showItem={jumpToItem}
        />
      </OwnerSilent.Provider>
    ),
    [silent, thread, heldItems, list, fail, jumpToItem],
  );
  const recovery = useMemo(() => {
    if (modelHost || thread.status !== 'failed' || !model) return;
    return {
      model,
      threadId: thread.id,
      config: { providers: config.providers, signIns: config.signIns },
      privacyLocked: !!thread.privacyLocked,
    };
  }, [
    modelHost,
    thread.status,
    model,
    thread.id,
    thread.privacyLocked,
    config.providers,
    config.signIns,
  ]);

  return (
    <ChatTypography fontSize={chatFontSize} direction={chatDirection}>
      <ThreadHeader thread={thread} details={details} detailsError={detailsError} />
      <ThreadNotice thread={thread} stale={history.stale} save={save} fail={fail} />
      {showAlertBanner && <ThreadAlertBanner alerts={openAlerts} onJump={jumpToItem} fail={fail} />}
      <div className="transcript-scroll" data-owner-silent={silent ? '' : undefined}>
        <div
          id={transcriptId}
          className={config.chatTables?.fullWidth ? 'messages full-width-tables' : 'messages'}
          data-history-loaded={view.loaded && !restoring && !(rowsMode && view.loading)}
          data-tail={showTail ? '' : undefined}
          data-rows={rowsMode ? '' : undefined}
          // An enlarged image steps through the thread's images with the arrow keys.
          data-image-gallery=""
          ref={list}
          onCopy={copyRichSelection}
          onContextMenu={(event) => contentMenu.current?.handleContextMenu(event)}
          onScroll={(event) => {
            const position = event.currentTarget.scrollTop;
            const upwards = position < observedScroll.current;
            motion.current?.scrolled();
            observedScroll.current = position;
            if (upwards) approachHistory();
          }}
          onWheel={(event) => {
            if (event.deltaY < 0 && event.currentTarget.scrollTop <= 0) approachHistory();
          }}
          onKeyDown={(event) => {
            if (
              ['ArrowUp', 'PageUp', 'Home'].includes(event.key) &&
              event.currentTarget.scrollTop <= 0
            )
              approachHistory();
          }}
          onClickCapture={(event) => {
            const target = event.target as Element;
            if (target.closest('summary, .run-header, .show-more')) {
              motion.current?.reflow(target.closest('.work-block > summary') !== null);
            }
          }}
        >
          <div className="messages-floor" ref={floor}>
            <div className="messages-content" ref={content}>
              <div data-transcript-history>
                {copyingShown && !view.error && <p role="status">Copying history…</p>}
                {loadingShown && !view.error && (waitingLong || !turnsShown) && (
                  <p role="status">
                    {waitingLong ? (
                      <>
                        Still waiting on the messages ·{' '}
                        <button type="button" onClick={loadEarlier}>
                          Retry
                        </button>
                      </>
                    ) : (
                      'Loading messages…'
                    )}
                  </p>
                )}
                {restoringShown && !view.error && (
                  <p role="status">Restoring saved reading position…</p>
                )}
                {view.loaded && view.before !== null && !restoring && !view.error && (
                  <p
                    role={view.loading ? 'status' : undefined}
                    style={{ visibility: view.loading ? 'visible' : 'hidden' }}
                  >
                    Loading earlier messages…
                  </p>
                )}
                {view.error && (
                  <p role={turnsShown ? 'status' : 'alert'}>
                    {turnsShown ? 'Showing saved messages. Newer ones could not load.' : view.error}{' '}
                    <button type="button" onClick={loadEarlier}>
                      Retry loading messages
                    </button>
                  </p>
                )}
              </div>
              {unstarted && (
                <ThreadStarters
                  cwd={thread.cwd}
                  draft={draft}
                  fill={(prompt) => {
                    setDraft(prompt);
                    requestAnimationFrame(() => {
                      composer.current?.focus({ preventScroll: true });
                      composer.current?.setSelectionRange(prompt.length, prompt.length);
                    });
                  }}
                  locked={composerLocked}
                />
              )}
              <OwnerSilent.Provider value={silent !== null}>
                <RunningCalls.Provider value={runningCalls}>
                  <ChatMarkdown value>
                    <ThreadRepositories value={references}>
                      <ShowTranscriptItem value={showItem}>
                        <Transcript
                          cwd={workspacePath(thread)}
                          items={heldItems}
                          threadId={thread.id}
                          threadHost={modelHost}
                          status={thread.status}
                          retryable={resumesOutage && canRetry(thread)}
                          recovery={recovery}
                          openDocument={openDocument}
                          openInReader={openReplyInReader}
                          fail={fail}
                          fork={fork}
                          pending={pending}
                          hostQueued={hostQueued}
                          turns={rowsMode ? rowView.entries : turnsShown ? turns : undefined}
                          whole={rowsMode}
                          spans={history.spans}
                          loadSpan={loadSpan}
                          revealSeq={typeof rowAnchor === 'number' ? rowAnchor : undefined}
                          totals={stats ? threadTotals(stats) : undefined}
                        />
                      </ShowTranscriptItem>
                    </ThreadRepositories>
                  </ChatMarkdown>
                </RunningCalls.Provider>
              </OwnerSilent.Provider>
              <StatusSlot status={silent ? 'working' : slot} timing={null}>
                {silent ? (
                  <SilentLine text={silent} />
                ) : slot === 'waits' ? (
                  <ThreadWaits
                    threadId={thread.id}
                    requests={outstandingRequests}
                    blocked={blockedThreads}
                  />
                ) : slot === 'retry' ? (
                  thread.retry && <RetryStatus retry={thread.retry} />
                ) : slot === 'none' ? null : (
                  <StatusLine status={slot} />
                )}
              </StatusSlot>
            </div>
            <div className="messages-spacer" ref={spacer} aria-hidden="true" />
          </div>
        </div>
        <ChatScrollbar viewport={list} content={floor} controls={transcriptId} />
        <ChatFind
          threadId={thread.id}
          viewport={list}
          content={content}
          onSearch={rowsMode && view.before !== null ? setFinding : undefined}
        />
        <QuoteSelection
          scroller={list}
          quote={quote}
          remember={
            config.memory?.enabled && !thread.published && !ownerLink ? rememberQuote : undefined
          }
          disabled={composerLocked}
        />
        <ContentContextMenu
          ref={contentMenu}
          scroller={list}
          quote={quote}
          quoteDisabled={composerLocked}
          remember={
            config.memory?.enabled && !thread.published && !ownerLink ? rememberQuote : undefined
          }
          fail={fail}
          label="Chat actions"
        />
        {remembering && (
          <RememberDialog
            threadId={thread.id}
            itemId={remembering.item}
            text={remembering.text}
            close={() => setRemembering(undefined)}
          />
        )}
        {config.daily && <DailyGutter thread={thread} items={items} scroller={list} />}
      </div>
      {/* Everything below the transcript floats over its foot: the transcript runs
          under it, and a spacer as tall as this keeps the last message clear. */}
      <div className="conversation-dock" ref={dock}>
        {anchorCapped && (
          <div className="anchor-capped" role="status">
            <span>Saved reading position is further back.</span>
            <button type="button" onClick={() => setContinueAnchor(true)}>
              Continue restoring
            </button>
            <button
              type="button"
              onClick={() => {
                anchorDismissedRef.current = true;
                setAnchorDismissed(true);
                scrollRef.current = 0;
                rememberScroll(thread.id, save, 0, null);
              }}
            >
              Stay at latest
            </button>
          </div>
        )}
        {showLatest && (
          <div className="latest-anchor">
            <button
              aria-label="Scroll to latest"
              title="Scroll to latest"
              onClick={() => {
                motion.current?.latest(true);
              }}
            >
              <svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true">
                <path
                  d="M8 3v10m-4-4 4 4 4-4"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.5"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
              </svg>
            </button>
          </div>
        )}
        {report && (
          <section className="report-card" aria-label="Latest report">
            <div className="report-card-heading">
              <span>{report.notification ? 'Latest report' : 'Latest answer'}</span>
              <button
                type="button"
                aria-label="Close report"
                title="Close"
                onClick={() => {
                  closeReport(report.id);
                }}
              >
                ×
              </button>
            </div>
            <div
              className="question-panel-body report-card-body markdown"
              dir={chatDir(chatDirection)}
              onCopy={copyRichSelection}
            >
              <Markdown
                text={report.text}
                at={report.at}
                cwd={workspacePath(thread)}
                {...references}
                openDocument={openDocument}
              />
            </div>
          </section>
        )}
        <ThreadRepositories value={references}>
          <DecisionDock
            threadId={thread.id}
            decisions={dockDecisions}
            reveal={requestedReveal}
            cwd={workspacePath(thread)}
            openDocument={openDocument}
            fail={fail}
          />
        </ThreadRepositories>
        {pendingApprovals.length > 0 && (
          <ApprovalPanel
            threadId={thread.id}
            host={thread.host}
            items={pendingApprovals}
            fail={fail}
            takeFocus={focused}
            forThread={grantsForThread}
          />
        )}
        {thread.allowed && thread.allowed.length > 0 && (
          <ThreadGrants threadId={thread.id} allowed={thread.allowed} fail={fail} />
        )}
        {afterTurn.length > 0 && (
          <ul className="after-turn" aria-label="Sent after this turn">
            {afterTurn.map((message) => (
              <AfterTurnRow
                key={message.item.id}
                thread={thread}
                message={message}
                held={queued.find((held) => held.id === message.item.id)}
                fail={fail}
                takeFocus={focused}
              />
            ))}
          </ul>
        )}
        <PlanStrip artifacts={details?.artifacts} open={openDocument} />
        {heldSend && unavailable && (
          <UnavailableModel
            config={config}
            thread={thread}
            host={modelHost}
            hostName={modelHost ? modelHostName : undefined}
            model={model}
            availability={unavailable}
            choose={() => {
              setHeldSend(undefined);
              openPalette();
            }}
            switchTo={(replacement) =>
              // One send, as Send's own: the composer stays locked from the
              // click until the message is sent, and a Send pressed meanwhile
              // waits for it and reads the composer then.
              oneSendAtATime(thread.id, async () => {
                // A thread its host has not confirmed takes its model once the
                // host has it, unless a newer choice of model replaces this one;
                // one it refused to create keeps the text unsent.
                const exists = await confirmedLatest(
                  `model:${thread.id}`,
                  [thread.id],
                  modelWaits(),
                ).then(
                  () => true,
                  () => false,
                );
                if (!exists) return;
                const effort = modelEffort(
                  replacement,
                  thread.effort || config.defaultEffort,
                  modelHost,
                );
                const window = threadContextWindow(thread);
                await act({
                  action: 'set_model',
                  id: thread.id,
                  model: replacement,
                  effort,
                  contextWindow: retainedWindow(config, replacement, providers, modelList, window),
                });
                clearFirstRoute(thread.id, replacement);
                setHeldSend(undefined);
                await submitComposer(heldSend);
              })
            }
            fail={fail}
          />
        )}
        <section className={`composer${dropping ? ' drop-ready' : ''}`} ref={composerBox}>
          {contents.firstRoute?.held && !unavailable && (
            <div className="composer-error" role="alert">
              The linked computer couldn’t use the chosen model. Your message is saved. Check the
              model before sending.
            </div>
          )}
          {createFailed !== undefined && (
            <div className="composer-error" role="alert">
              <span>River Pilot couldn’t create this thread: {createFailed}</span>
              {chooseFolder && (
                <button
                  type="button"
                  onClick={() => {
                    chooseFolder(thread);
                  }}
                >
                  Choose folder…
                </button>
              )}
              {discard && (
                <button
                  type="button"
                  onClick={() => {
                    discard(thread.id);
                  }}
                >
                  Discard
                </button>
              )}
            </div>
          )}
          {notSent !== undefined && (
            <div className="composer-error" role="alert">
              <span>
                Not sent: the thread “
                {notSent === thread.id
                  ? thread.title
                  : (directory.find((candidate) => candidate.id === notSent)?.title ?? notSent)}
                ” isn’t created yet.
              </span>
            </div>
          )}
          <div className="composer-controls">
            <button
              className={unavailable ? 'model-button unavailable' : 'model-button'}
              aria-label="Model"
              title={
                unavailable
                  ? `${unavailable.reason ?? `No provider ${modelHost ? `on ${modelHostName}` : 'here'} serves ${model}.`} Choose a model with ${label(config, 'model_palette')}.`
                  : `${[model, thread.effort, windowText].filter(Boolean).join(' · ')} · Choose model with ${label(config, 'model_palette')}`
              }
              aria-haspopup="dialog"
              onClick={(event) =>
                openPalette(
                  undefined,
                  (composerBox.current ?? event.currentTarget).getBoundingClientRect(),
                )
              }
            >
              <ModelButtonContent
                config={config}
                model={model}
                host={modelHost}
                unavailable={!!unavailable}
                thread={thread.id}
                effort={thread.effort}
                window={chosenWindow}
              />
            </button>
            <HostSegment thread={thread} config={config} />
            <RoutePrivacyIndicator thread={thread} config={config} linked={!!modelHost} />
            <OfferChip
              config={config}
              current={model}
              linked={!!modelHost}
              open={(chosen) => openPalette(chosen)}
            />
            {/* Once the details load, also with only a replica's while the owner is
              offline and no reading is kept: the ring is the way to the skills list. */}
            {details && (
              <span className="context-anchor" ref={contextAnchor}>
                <ContextRing
                  stats={stats}
                  config={config}
                  stale={ownerOffline}
                  open={usageOpen}
                  toggle={() => setUsageOpen((open) => !open)}
                />
                {usageOpen && (
                  <ContextUsage
                    stats={stats}
                    config={config}
                    skills={{
                      summary: skillsSummary,
                      open: () => {
                        setUsageOpen(false);
                        setShowSkills(true);
                      },
                    }}
                    close={() => setUsageOpen(false)}
                  />
                )}
              </span>
            )}
          </div>
          <ComposerAttachments
            attachments={attachments}
            uploading={uploading}
            locked={composerLocked}
            remove={(attachment) => {
              updateDraft((current) => ({
                text: unlinkFile(current.text, attachment.path),
                attachments: current.attachments.filter(
                  (a) => !sameContent(a.path, attachment.path),
                ),
              }));
              dropPreview(attachment.path);
              dropAttachmentPreview(attachment.path, fileHost(thread) ?? null);
            }}
            fail={fail}
          />
          <div className="composer-input">
            {completion && completions.length > 0 && (
              <div
                ref={completerRef}
                className="slash-completer"
                role="listbox"
                aria-label={
                  completion.kind === 'skill'
                    ? 'Skill completions'
                    : files.length && matchingBriefs.length
                      ? 'Brief, file, and thread completions'
                      : files.length
                        ? 'File and thread completions'
                        : matchingBriefs.length
                          ? 'Thread and brief completions'
                          : 'Thread completions'
                }
                onMouseDown={(e) => {
                  // Clicking inside the header, headings, or options keeps focus in the
                  // composer immediately. A press directly on the scrollable list (such as
                  // its scrollbar thumb) avoids preventDefault so native dragging works, and
                  // suppresses the resulting blur until pointer release.
                  if (e.target !== completerList.current) {
                    e.preventDefault();
                    return;
                  }
                  if (e.button !== 0) return;
                  clearCompleterPointer.current?.();
                  completerPointerDown.current = true;
                  const origin = e.nativeEvent;
                  const cleanup = () => {
                    completerPointerDown.current = false;
                    window.removeEventListener('mouseup', onRelease, true);
                    window.removeEventListener('pointerup', onRelease, true);
                    window.removeEventListener('pointercancel', onRelease, true);
                    window.removeEventListener('mousemove', onMouseMove, true);
                    window.removeEventListener('mousedown', onNextMouseDown, true);
                    window.removeEventListener('focusin', onFocusIn, true);
                    window.removeEventListener('blur', onWindowBlur);
                    if (clearCompleterPointer.current === cleanup) {
                      clearCompleterPointer.current = undefined;
                    }
                  };
                  const onRelease = () => {
                    cleanup();
                    if (completerRef.current && document.activeElement !== composer.current) {
                      composer.current?.focus({ preventScroll: true });
                    }
                  };
                  const onMouseMove = (event: MouseEvent) => {
                    if ((event.buttons & 1) === 0) onRelease();
                  };
                  const onNextMouseDown = (event: MouseEvent) => {
                    if (event === origin) return;
                    const inside =
                      event.target instanceof Node &&
                      (completerRef.current?.contains(event.target) ||
                        composer.current?.contains(event.target));
                    cleanup();
                    if (!inside) setCompletion(undefined);
                  };
                  const onFocusIn = (event: FocusEvent) => {
                    const inside =
                      event.target instanceof Node &&
                      (completerRef.current?.contains(event.target) ||
                        event.target === composer.current);
                    if (!inside) {
                      cleanup();
                      setCompletion(undefined);
                    }
                  };
                  const onWindowBlur = (event: FocusEvent) => {
                    if (event.target !== window) return;
                    cleanup();
                    setCompletion(undefined);
                  };
                  clearCompleterPointer.current = cleanup;
                  window.addEventListener('mouseup', onRelease, true);
                  window.addEventListener('pointerup', onRelease, true);
                  window.addEventListener('pointercancel', onRelease, true);
                  window.addEventListener('mousemove', onMouseMove, true);
                  window.addEventListener('mousedown', onNextMouseDown, true);
                  window.addEventListener('focusin', onFocusIn, true);
                  window.addEventListener('blur', onWindowBlur);
                }}
              >
                {completion.kind === 'skill' && (
                  <div className="completer-status" aria-hidden="true">
                    {skillCountLabel(completions.length, skills.length, query)}
                  </div>
                )}
                <ul ref={completerList} className="slash-completer-list" role="presentation">
                  {completions.map((option, index) => (
                    <Fragment key={option.key}>
                      {completionKinds.size > 1 && option.kind !== completions[index - 1]?.kind && (
                        <li role="presentation" className="completer-heading">
                          {option.kind === 'file'
                            ? 'Files'
                            : option.kind === 'brief'
                              ? 'Briefs'
                              : option.kind === 'image'
                                ? 'Pictures'
                                : 'Threads'}
                        </li>
                      )}
                      <li
                        role="option"
                        aria-selected={index === activeCursor}
                        className={index === activeCursor ? 'active' : ''}
                        data-kind={
                          option.kind === 'file' ||
                          option.kind === 'brief' ||
                          option.kind === 'image'
                            ? option.kind
                            : undefined
                        }
                        onMouseDown={(e) => {
                          e.preventDefault();
                          complete(option);
                        }}
                      >
                        {option.picture && (
                          <PictureThumbnail path={option.picture} className="completer-thumbnail" />
                        )}
                        <strong>{option.label}</strong>
                        {option.detail && <small>{option.detail}</small>}
                      </li>
                    </Fragment>
                  ))}
                </ul>
              </div>
            )}
            <MentionTextarea
              ref={composer}
              appendSuggestion={appendSuggestion}
              insertWritten={insertWritten}
              id={`${suggestionId}-input`}
              aria-label="Message"
              aria-description={suggestion.text ? 'Tab inserts the suggested message.' : undefined}
              readOnly={composerLocked}
              placeholder={
                suggestion.text
                  ? undefined
                  : !launchIsCommitted
                    ? 'Finishing the update…'
                    : 'Tell your agent what to do…'
              }
              value={draft}
              onChange={(text, caret) => {
                setDraft(text);
                updateCompletion(text, caret);
              }}
              onBlur={(e) => {
                if (
                  completerPointerDown.current ||
                  (e.relatedTarget instanceof Node &&
                    completerRef.current?.contains(e.relatedTarget))
                )
                  return;
                setCompletion(undefined);
              }}
              onCompositionStart={() => setComposing(true)}
              onCompositionEnd={() => setComposing(false)}
              onPaste={(e) => {
                const files = [...e.clipboardData.files];
                if (files.length) {
                  e.preventDefault();
                  void attach(files).catch(fail);
                }
              }}
              onKeyDown={(e) => {
                if (imeKey(e.nativeEvent) || composing) return;
                // Holding the Tab that inserted a draft must not queue it on key repeat.
                if (!e.repeat) acceptedTabDown.current = false;
                if (e.key === 'Tab' && e.repeat && acceptedTabDown.current) {
                  e.preventDefault();
                  return;
                }
                if (completion && completions.length > 0) {
                  if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
                    e.preventDefault();
                    const size = completions.length;
                    setCompletion({
                      ...completion,
                      cursor: (activeCursor + (e.key === 'ArrowDown' ? 1 : size - 1)) % size,
                    });
                    return;
                  }
                  if (
                    (e.key === 'PageDown' || e.key === 'PageUp') &&
                    !e.metaKey &&
                    !e.ctrlKey &&
                    !e.altKey &&
                    !e.shiftKey
                  ) {
                    e.preventDefault();
                    const step = completerPageStep(completerList.current);
                    const next =
                      e.key === 'PageDown'
                        ? Math.min(completions.length - 1, activeCursor + step)
                        : Math.max(0, activeCursor - step);
                    setCompletion({
                      ...completion,
                      cursor: next,
                    });
                    return;
                  }
                  if (
                    (e.key === 'Tab' || e.key === 'Enter') &&
                    !e.metaKey &&
                    !e.ctrlKey &&
                    !e.altKey
                  ) {
                    e.preventDefault();
                    complete(completions[activeCursor] ?? completions[0]);
                    return;
                  }
                  if (e.key === 'Escape') {
                    e.preventDefault();
                    setCompletion(undefined);
                    return;
                  }
                }
                // Escape closes whatever is open over the message box and does
                // nothing else here, whatever message shortcut a keybindings.toml
                // binds to it: it never sends and never stops the turn.
                const plain = !e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey;
                if (plain && e.key === 'Escape') {
                  setHeldSend(undefined);
                  return;
                }
                if (
                  plain &&
                  e.key === 'Tab' &&
                  e.currentTarget === document.activeElement &&
                  !e.repeat &&
                  insertSuggestion()
                ) {
                  acceptedTabDown.current = true;
                  e.preventDefault();
                  return;
                }
                if (
                  e.key === 'ArrowUp' &&
                  !e.metaKey &&
                  !e.ctrlKey &&
                  !e.altKey &&
                  !e.shiftKey &&
                  !draftRef.current &&
                  !composerLocked
                ) {
                  const last = lastSentText([...items, ...all.map((message) => message.item)]);
                  if (last) {
                    e.preventDefault();
                    setDraft(last);
                    return;
                  }
                }
                if (
                  sendAfterTurn &&
                  (draftRef.current.trim() || attachmentsRef.current.length > 0) &&
                  pressed(config, 'send_after_turn', e.nativeEvent)
                ) {
                  e.preventDefault();
                  void send('queue').catch(fail);
                  return;
                }
                const action = resolveMessageKey(
                  config,
                  sendMode,
                  e.currentTarget.value,
                  e.nativeEvent,
                );
                if (action === 'send') {
                  e.preventDefault();
                  e.stopPropagation();
                  // A suggestion shown over an empty message is not sent by
                  // the send key: Tab inserts it first.
                  if (suggestion.text && !contents.attachments.length) return;
                  void send('steer').catch(fail);
                } else if (action === 'newline') {
                  e.stopPropagation();
                  insertNewline(e);
                }
              }}
            />
            {suggestion.text && (
              <div
                className="draft-suggestion"
                data-with-images={(!!draft && contents.attachments.length > 0) || undefined}
                data-on-empty-line={/\n[ \t]*$/u.test(draft) || undefined}
              >
                <label
                  id={suggestionId}
                  htmlFor={`${suggestionId}-input`}
                  aria-hidden="true"
                  dir="auto"
                >
                  {suggestion.text}
                </label>
                <button
                  type="button"
                  aria-label="Insert suggestion"
                  aria-describedby={suggestionId}
                  title="Insert suggestion"
                  onMouseDown={(event) => event.preventDefault()}
                  onClick={() => {
                    insertSuggestion();
                  }}
                >
                  <kbd aria-hidden="true">Tab</kbd>
                </button>
              </div>
            )}
          </div>
          <div className="composer-footer">
            <ResumeThread thread={thread} fail={fail} />
            {devDebug && inlineTabStatusEnabled && suggestionDebug && (
              <button
                type="button"
                className={`tab-debug-pill phase-${suggestionDebug.phase}`}
                title="Open Next-Message Suggestions Debug Inspector"
                onClick={() => openNextMessageDebug?.()}
              >
                {`Tab: ${suggestionDebug.phase}${
                  suggestionDebug.latencyMs !== undefined
                    ? ` ${suggestionDebug.latencyMs}ms`
                    : suggestionDebug.reason
                      ? ` (${suggestionDebug.reason})`
                      : ''
                }`}
              </button>
            )}
            {ending && (
              <span className="stopping" role="status">
                Stopping…
              </span>
            )}
            {(live || stopping) && (
              <button
                className="stop round"
                aria-label="Stop"
                aria-busy={ending}
                title="Stop: end this turn and keep the thread"
                disabled={ending}
                onClick={() => {
                  stopTurn();
                }}
              >
                <svg viewBox="0 0 12 12" width="10" height="10" aria-hidden="true">
                  <rect x="2" y="2" width="8" height="8" rx="1.5" fill="currentColor" />
                </svg>
              </button>
            )}
            <input
              ref={filePicker}
              type="file"
              multiple
              hidden
              onChange={(e) => {
                const files = Array.from(e.currentTarget.files ?? []);
                e.currentTarget.value = '';
                void attach(files).catch(fail);
              }}
            />
            <button
              className="attach round"
              aria-label="Attach files"
              title="Attach files"
              onClick={() => {
                filePicker.current?.click();
              }}
            >
              <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
                {/* After Feather's `paperclip` (https://github.com/feathericons/feather). */}
                {/* SPDX-SnippetBegin */}
                {/* SPDX-SnippetCopyrightText: Copyright (c) 2013-2023 Cole Bemis */}
                {/* SPDX-License-Identifier: MIT */}
                <path
                  d="m21.44 11.05-9.19 9.19a6 6 0 0 1-8.49-8.49l10-10a4 4 0 0 1 5.66 5.66l-10 10a2 2 0 0 1-2.83-2.83l9.19-9.19"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.8"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
                {/* SPDX-SnippetEnd */}
              </svg>
            </button>
            <button
              className="send round"
              aria-label="Send"
              title={sendAfterTurn ? 'Send · Tab sends after this turn' : 'Send'}
              disabled={(!draft.trim() && attachments.length === 0) || createFailed !== undefined}
              onClick={() => {
                void send().catch(fail);
              }}
            >
              <svg viewBox="0 0 12 12" width="12" height="12" aria-hidden="true">
                <path
                  d="M6 10V2.5M2.8 5.7 6 2.5l3.2 3.2"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.6"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
              </svg>
            </button>
          </div>
          {showSkills && (
            <SkillsDialog
              context={context}
              summary={skillsSummary}
              read={read}
              attached={mentioned}
              ownerOffline={ownerOffline}
              open={openDocument}
              close={closeSkills}
            />
          )}
        </section>
        {/* Under the box: the send keys, and the turn's timing at the right. */}
        <div className="composer-foot">
          {/* The line is always there, empty between turns, so a turn starting or
            ending never moves the composer or resizes the transcript. */}
          <p className="composer-hint">
            {live && (
              <>
                {sendKey && (
                  <span>
                    <kbd>{sendKey}</kbd> sends now and steers this turn
                  </span>
                )}
                {sendAfterTurn && afterTurnKey && (
                  <span>
                    <kbd>{afterTurnKey}</kbd> sends after it
                  </span>
                )}
              </>
            )}
          </p>
          <div className="conversation-timing" data-owner-silent={silent ? '' : undefined}>
            <ActivityTiming
              items={items}
              live={live}
              waitingOnTools={thread.waitingOnTools}
              silent={silent}
            >
              {runningWork}
            </ActivityTiming>
          </div>
        </div>
      </div>
    </ChatTypography>
  );
}

/** An answer whose question is on screen: the question row already shows it. */
function answersShownQuestion(item: Item, questions: Map<string, Item>) {
  if (item.kind !== 'user' && item.kind !== 'peer') return false;
  return questions.get(item.answerTo ?? item.id)?.kind === 'question';
}

/** How long a call may stay running in the window, unlisted by its idle thread, before the debug log names it. */
const STALE_CALL_MS = 60_000;
const loggedStaleCalls = new Set<string>();

/**
 * Names in the debug log, once each, a call the window still holds as running
 * a minute after its idle thread stopped listing it: the window missed the
 * event that ended it, and this says where to look. A running call's last
 * event the window keeps the time of is its start.
 */
function useStaleCallLog(threadId: string, threadHost: string | undefined, stale: Item[]) {
  const unlisted = useRef(new Map<string, number>());
  useEffect(() => {
    const since = unlisted.current;
    const now = Date.now();
    const kept = new Map(
      stale.map((item) => [`${threadId}:${item.id}`, since.get(`${threadId}:${item.id}`) ?? now]),
    );
    unlisted.current = kept;
    const timers = stale.flatMap((item) => {
      const key = `${threadId}:${item.id}`;
      if (loggedStaleCalls.has(key)) return [];
      const from = kept.get(key)!;
      return setTimeout(
        () => {
          loggedStaleCalls.add(key);
          console.debug('window holds a call as running that its idle thread does not list', {
            threadId,
            itemId: item.id,
            thread: threadHost === undefined ? 'local' : 'linked',
            msSinceStart: Date.now() - (Date.parse(item.at ?? '') || from),
            msUnlisted: Date.now() - from,
          });
        },
        Math.max(0, from + STALE_CALL_MS - Date.now()),
      );
    });
    return () => timers.forEach(clearTimeout);
  }, [threadId, threadHost, stale]);
}

export const Transcript = memo(function Transcript({
  cwd,
  items: heldItems,
  threadId,
  threadHost,
  status,
  retryable = false,
  recovery,
  openDocument,
  openInReader,
  fail,
  fork,
  pending = [],
  hostQueued,
  turns,
  whole = false,
  spans,
  loadSpan,
  revealSeq,
  totals,
}: {
  items: Item[];
  /**
   * The thread's turn rows: the transcript when `whole`, else shown in place
   * of `items` until they load.
   */
  turns?: readonly TurnEntry[];
  /** `turns` hold every entry whole: nothing in them is cut. */
  whole?: boolean;
  /** The spans of work whose items `items` holds (`TranscriptState.spans`). */
  spans?: ReadonlyMap<number, number>;
  /** Reads the items of the span of work from seq `from` through `through` (the newest without one). */
  loadSpan?(from: number, through?: number): void;
  /** The seq of an item to open the span of work holding it for. */
  revealSeq?: number;
  cwd: string;
  threadId: string;
  /** The host the thread runs on, as `fileHost` gives it: `undefined` for this computer. */
  threadHost?: string;
  status: Thread['status'];
  /** The latest turn's error offers Retry (`canRetry`). */
  retryable?: boolean;
  /** The local sign-in provider whose billing or wallet can resolve a failed turn. */
  recovery?: RecoverySource;
  openDocument(document: string): void;
  openInReader?(item: Item): void;
  fail: ThreadProps['fail'];
  fork: ThreadProps['fork'];
  /** Sends not in `items` yet; each keeps its row when its item arrives. */
  pending?: readonly PendingSend[];
  hostQueued?: ReadonlySet<string>;
  /** The thread's totals in one line, shown under the reply that concludes its latest turn. */
  totals?: string;
}) {
  const heldAnswers = useHeldAnswers(threadId);
  const [openedPreviews] = useState<OpenedPreviews>(() => new Map());
  const [pipeline, setPipeline] = useState(() => ({
    threadId,
    groupWork: createWorkGrouper(),
    groupPeers: createPeerGrouper(),
    collapseUpdates: createUpdateCollapser(),
  }));
  let activePipeline = pipeline;
  if (pipeline.threadId !== threadId) {
    activePipeline = {
      threadId,
      groupWork: createWorkGrouper(),
      groupPeers: createPeerGrouper(),
      collapseUpdates: createUpdateCollapser(),
    };
    setPipeline(activePipeline);
  }
  const toolFiles = useMemo(() => ({ cwd, open: openDocument }), [cwd, openDocument]);
  const references = useContext(ThreadRepositories);
  const briefs = useContext(DecisionBriefs);
  const busy = ['running', 'waiting', 'delegating'].includes(status);
  // Work shows as under way only while the thread runs a turn or a tool call:
  // a call the window holds as running may have missed the event that ended it.
  const calls = useContext(RunningCalls);
  const live = busy || !!calls?.running.size;
  // So does each call: one the window holds as running that the idle thread
  // does not list has ended.
  const { items, stale } = useMemo(
    () => (busy ? { items: heldItems, stale: [] } : settleCalls(heldItems, calls?.running)),
    [busy, heldItems, calls?.running],
  );
  useStaleCallLog(threadId, threadHost, stale);
  const listed = turns && fromTurns(threadId, turns, items, busy, whole, live);
  // It acts on a call's real end, which a settled copy only stands in for.
  useDevServerOpener(threadId, threadHost, heldItems, status);
  const shownItems = listed ? listed.filter((row): row is Item => row.kind !== 'collapsed') : items;
  const questions = questionReplies(shownItems);
  // Read from rows, an answer's question may lie in rows not read: the answer
  // stands for it (`standalone`).
  const allQuestions = listed ? questionReplies(items) : questions;
  /** A decision the dock held: its answer shows where it was sent, with its question, not where it was asked. */
  const fromDock = (question: Item | undefined) => question?.kind === 'question';
  const inQuestion = (item: Item) =>
    answersShownQuestion(item, questions) && !fromDock(questions.get(item.answerTo ?? item.id));
  const shownAnswers = new Map<string, string[]>();
  const answeredFromDock = new Set<string>();
  for (const item of shownItems) {
    if (!answersShownQuestion(item, allQuestions)) continue;
    const question = allQuestions.get(item.answerTo ?? item.id)!;
    if (fromDock(question)) answeredFromDock.add(question.id);
    else shownAnswers.set(question.id, [...(shownAnswers.get(question.id) ?? []), item.id]);
  }
  const latestError = shownItems.findLast((item) => item.kind === 'error')?.id;
  const sends = new Map(pending.map((send) => [send.item.id, send]));
  // Shown under the id of the row the host writes on reading the answer, so that row replaces this one in place.
  const unread: { question: string; at: string; row: Item }[] = [];
  const unsent = new Set<string>();
  // Read from rows, an answered question may lie in rows not read: its
  // answer still shows, standing for it.
  for (const item of listed ? items : shownItems) {
    if (!fromDock(item) || answeredFromDock.has(item.id)) continue;
    const held = item.state === 'pending' ? heldAnswer(threadId, item.id) : undefined;
    const answered = held
      ? item.request?.questions?.map((question) => ({
          ...question,
          answer: held.answers[question.id],
        }))
      : item.state !== 'pending' && !item.request?.dismissed && !item.request?.skipReason
        ? item.request?.questions?.filter((question) => question.answer)
        : undefined;
    if (!answered?.length) continue;
    const id = `answer-${item.id}`;
    if (held) unsent.add(id);
    const from = held ? undefined : item.from;
    // A form's note shows with its answers, as sent until the host records it.
    const asked = item.request?.form;
    const note = held ? held.note : asked?.note;
    const form = asked && { title: asked.title, ...(note ? { note } : {}) };
    unread.push({
      question: item.id,
      // The host reads answers in the order it accepted them; one it has not accepted comes after.
      at: held ? `~${held.sentAt ?? '~'}` : (item.doneAt ?? ''),
      row: {
        id,
        threadId,
        kind: 'user',
        state: 'complete',
        text: '',
        // The pictures show with the answer before the host writes its row.
        attachments: answered.flatMap((question) => question.answer?.attachments ?? []),
        answerTo: item.id,
        from,
        message: {
          type: 'answer',
          question: item.id,
          questions: answered,
          via: 'question',
          from,
          ...(form ? { form } : {}),
        },
      },
    });
  }
  const awaited = new Map(
    unread
      .sort((a, b) => (a.at < b.at ? -1 : a.at > b.at ? 1 : 0))
      .map(({ question, row }) => [question, row]),
  );
  const settled = shownItems.filter((item) => item.state !== 'pending' && fromDock(item));
  const delivered = settled.filter((item) => heldAnswers.has(item.id));
  const refused = useRefusedAnswers()
    .filter(
      (answer) =>
        answer.threadId === threadId && settled.some((item) => item.id === answer.question),
    )
    .map((answer) => answer.id)
    .join('\n');
  useEffect(() => {
    for (const id of refused.split('\n').filter(Boolean)) void dismissAnswer(id).catch(fail);
  }, [refused, fail]);
  const answersLast = <Row extends Item | CollapsedSpan>(rows: Row[]) => [
    ...rows,
    ...awaited.values(),
  ];
  const visible = (item: Item) =>
    item.id !== 'welcome' &&
    (item.kind !== 'question' ||
      (fromDock(item)
        ? item.state !== 'pending' && !answeredFromDock.has(item.id) && !awaited.has(item.id)
        : item.state !== 'pending' || heldAnswers.has(item.id))) &&
    (item.kind !== 'approval' || item.state !== 'pending') &&
    !inQuestion(item) &&
    (item.kind !== 'system' || item.state !== 'resolved');
  // A span whose items were read, or whose every event the window holds, as
  // one it watched stream in, shows them: every item from its first up to the
  // row after it, which takes in calls made since its row was written. One not
  // read names the running calls the window holds in it, so Jump finds it.
  if (listed) {
    for (const [index, row] of listed.entries()) {
      if (row.kind !== 'collapsed' || !row.seqs) continue;
      const next = listed[index + 1];
      const bound = !next ? Infinity : next.kind === 'collapsed' ? next.seqs?.seq : next.seq;
      row.readTo = bound === undefined || bound === Infinity ? undefined : bound - 1;
      const { seq } = row.seqs;
      const within = items.filter(
        (item) =>
          item.seq !== undefined &&
          item.seq >= seq &&
          item.seq < (bound ?? Infinity) &&
          !isUpdate(item) &&
          visible(item),
      );
      const end = row.active ? (row.readTo ?? Infinity) : row.seqs.through;
      const through = row.seqs.through;
      if (
        !spanCovered(spans, turns, seq, end) &&
        heldEvents(within.filter((item) => item.seq! <= through)) < row.events
      ) {
        row.runningCalls = within
          .filter(
            (item) =>
              item.kind === 'tool' && (item.state === 'running' || item.state === 'pending'),
          )
          .map((item) => item.id);
        continue;
      }
      row.entries = groupPeers(groupWork(within, row.active && status === 'running'));
      row.lastCall = within.findLast((item) => item.kind === 'tool' && item.tool?.name);
    }
  }
  const revealSpan =
    revealSeq === undefined
      ? undefined
      : listed?.find(
          (row): row is CollapsedSpan =>
            row.kind === 'collapsed' &&
            !!row.seqs &&
            row.seqs.seq <= revealSeq &&
            revealSeq <= row.seqs.through,
        );
  useEffect(() => {
    if (!revealSpan?.itemId || !revealSpan.seqs) return;
    openedPreviews.set(revealSpan.itemId, revealSpan.seqs);
    loadSpan?.(
      revealSpan.seqs.seq,
      revealSpan.active ? revealSpan.readTo : revealSpan.seqs.through,
    );
  }, [
    revealSpan?.itemId,
    revealSpan?.seqs,
    revealSpan?.active,
    revealSpan?.readTo,
    openedPreviews,
    loadSpan,
  ]);
  const entries = activePipeline.groupPeers(
    activePipeline.groupWork(
      withSends(answersLast(items.filter(visible)), pending),
      status === 'running',
    ),
  );
  // Read from rows, a turn's work is its spans, whose items may be unread.
  const conclusions = turnConclusions(
    listed
      ? listed.map((row): TranscriptEntry =>
          row.kind === 'collapsed'
            ? { kind: 'work', id: row.id, items: [], continuing: false, compactionsBefore: 0 }
            : row,
        )
      : entries,
    busy,
  );
  const read = useMemo(() => readMessages(items), [items]);
  const latest = entries.at(-1)?.id;
  // While the thread works, the first open task in its newest task list is the step it is on.
  const liveTasks = busy
    ? entries.findLast((entry) => entry.kind === 'assistant' && hasTaskList(entry.text))?.id
    : undefined;
  const dir = chatDir(useContext(ChatTextDirection));
  const rows: (Item | CollapsedSpan)[] = listed
    ? withSends(
        answersLast(listed.filter((row) => row.kind === 'collapsed' || visible(row))),
        pending,
      )
    : activePipeline.collapseUpdates(entries, busy, live);
  const latestReply = latestPeerReplyId(rows);
  const links = answerLinks(rows);
  const answeredBy = (id: string) => {
    const link = links.questions.get(id);
    return link && !link.adjacent ? link.answer : undefined;
  };
  const render = (entry: Item | PeerRow) =>
    entry.kind === 'peers' ? (
      <PeerMessage key={entry.id} row={entry} cwd={cwd} openDocument={openDocument} fail={fail} />
    ) : entry.kind === 'error' || (entry.kind === 'user' && interruptedSince(entry)) ? (
      <NoticeMessage
        key={entry.id}
        item={entry}
        cwd={cwd}
        openDocument={openDocument}
        dismiss={entry.kind === 'error' && status === 'failed' && entry.id === latestError}
        retry={retryable && entry.kind === 'error' && entry.id === latestError}
        recovery={
          entry.kind === 'error' && status === 'failed' && entry.id === latestError
            ? recovery
            : undefined
        }
        fail={fail}
        fork={fork}
      />
    ) : peerExchange(entry) ? (
      <PeerExchange
        key={entry.id}
        item={entry}
        cwd={cwd}
        openDocument={openDocument}
        openInReader={openInReader}
        defaultExpanded={entry.id === latestReply}
        fail={fail}
        fork={fork}
      />
    ) : sends.has(entry.id) ? (
      <UserMessage
        key={entry.id}
        item={entry}
        question={questions.get(entry.answerTo ?? entry.id)}
        receipt={sendReceipt(sends.get(entry.id)!, !!hostQueued?.has(entry.id))}
        sendState={sends.get(entry.id)!.state}
        cwd={cwd}
        openDocument={openDocument}
        fail={fail}
      />
    ) : entry.kind === 'user' || entry.kind === 'peer' ? (
      <UserMessage
        key={entry.id}
        item={entry}
        question={allQuestions.get(entry.answerTo ?? entry.id)}
        standalone={
          fromDock(questions.get(entry.answerTo ?? entry.id)) ||
          (!questions.has(entry.answerTo ?? entry.id) &&
            allQuestions.has(entry.answerTo ?? entry.id))
        }
        answeredBy={answeredBy(entry.id)}
        receipt={
          entry.kind !== 'user' || entry.from || unsent.has(entry.id)
            ? undefined
            : read.has(entry.id)
              ? 'read'
              : 'received'
        }
        cwd={cwd}
        openDocument={openDocument}
        fail={fail}
        fork={awaited.has(entry.answerTo ?? '') ? undefined : fork}
        unwritten={awaited.has(entry.answerTo ?? '')}
      />
    ) : entry.kind === 'tool' && CREATED_DOCUMENTS[entry.tool?.name ?? ''] ? (
      <CreatedDocumentRow
        key={entry.id}
        item={entry}
        openDocument={openDocument}
        fail={fail}
        fork={fork}
      />
    ) : (
      <TranscriptMessageRow
        key={entry.id}
        entry={entry}
        cwd={cwd}
        dir={dir}
        references={references}
        decisionNeed={entry.kind === 'question' ? briefs.get(entry.id) : undefined}
        answerIds={shownAnswers.get(entry.id)?.join(' ')}
        forkAt={shownAnswers.get(entry.id)?.at(-1)}
        isConclusion={conclusions.has(entry.id)}
        answerLink={links.answers.get(entry.id)}
        isLiveTasks={entry.id === liveTasks}
        totals={totals && entry.id === latest && conclusions.has(entry.id) ? totals : undefined}
        openDocument={openDocument}
        openInReader={openInReader}
        fail={fail}
        fork={fork}
      />
    );
  return (
    <CutText.Provider value={!!listed && !whole}>
      <LoadSpan value={loadSpan}>
        <OpenedPreviews value={openedPreviews}>
          <ToolFiles.Provider value={toolFiles}>
            {delivered.map((item) => (
              <DeliveredAnswer key={item.id} threadId={threadId} question={item.id} />
            ))}
            {rows.flatMap((row) =>
              row.kind === 'collapsed'
                ? [
                    <CollapsedUpdates
                      key={row.id}
                      span={row}
                      cwd={cwd}
                      references={references}
                      liveTasks={spanContainsId(row, liveTasks) ? liveTasks : undefined}
                      openDocument={openDocument}
                      fail={fail}
                      fork={fork}
                    />,
                  ]
                : sends.get(row.id)?.state === 'failed'
                  ? [
                      render(row),
                      <PendingSendError
                        key={`${row.id}:send-error`}
                        send={sends.get(row.id)!}
                        fail={fail}
                      />,
                    ]
                  : [render(row)],
            )}
          </ToolFiles.Provider>
        </OpenedPreviews>
      </LoadSpan>
    </CutText.Provider>
  );
});

function spanContainsId(span: CollapsedSpan, id: string | undefined): boolean {
  if (!id) return false;
  return span.entries.some((entry) =>
    entry.kind === 'work' || entry.kind === 'peers'
      ? entry.items.some((item) => item.id === id)
      : entry.id === id,
  );
}

const CreatedDocumentRow = memo(function CreatedDocumentRow({
  item,
  openDocument,
  fail,
  fork,
}: {
  item: Item;
  openDocument(document: string): void;
  fail: ThreadProps['fail'];
  fork: ThreadProps['fork'];
}) {
  return (
    <article className="message" data-item-id={item.id}>
      <CreatedPlan item={item} openDocument={openDocument} />
      <MessageMeta item={item} fail={fail} fork={fork} />
    </article>
  );
});

function sameAnswerLink(a: AnswerLink | undefined, b: AnswerLink | undefined): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.answer === b.answer && a.question === b.question && a.adjacent === b.adjacent;
}

const TranscriptMessageRow = memo(
  function TranscriptMessageRow({
    entry,
    cwd,
    dir,
    references,
    decisionNeed,
    answerIds,
    forkAt,
    isConclusion,
    answerLink,
    isLiveTasks,
    totals,
    openDocument,
    openInReader,
    fail,
    fork,
  }: {
    entry: Item;
    cwd: string;
    dir: ReturnType<typeof chatDir>;
    references: ReferenceRepositories;
    decisionNeed?: NeedsHuman;
    answerIds?: string;
    forkAt?: string;
    isConclusion: boolean;
    answerLink?: AnswerLink;
    isLiveTasks: boolean;
    totals?: string;
    openDocument(document: string): void;
    openInReader?(item: Item): void;
    fail: ThreadProps['fail'];
    fork: ThreadProps['fork'];
  }) {
    return (
      <article
        id={`message-${entry.id}`}
        data-item-id={entry.id}
        data-rememberable={rememberable(entry) || undefined}
        data-answer-ids={answerIds}
        tabIndex={-1}
        className={`message ${entry.kind}${entry.kind === 'question' ? ' decision' : ''}${isConclusion ? ' conclusion' : ''}${answerLink ? ' answer-card' : ''}`}
        data-live-tasks={isLiveTasks || undefined}
      >
        {answerLink && <AnswerLabel link={answerLink} />}
        {entry.kind !== 'assistant' && (
          <div className="message-label">
            <span
              className={
                entry.state === 'running' || entry.state === 'pending' ? 'shimmer' : undefined
              }
            >
              {entry.kind === 'system'
                ? 'RIVER PILOT'
                : entry.kind === 'question'
                  ? 'DECISION'
                  : entry.kind.toUpperCase()}
            </span>
            {entry.kind === 'system' && <DismissAlert item={entry} fail={fail} />}
          </div>
        )}
        {entry.kind === 'question' ? (
          <Recommendation value={decisionNeed ? recommendedOptions(decisionNeed) : undefined}>
            <DecisionBrief
              need={decisionNeed}
              cwd={cwd}
              references={references}
              openDocument={openDocument}
            />
            <QuestionCard
              item={entry}
              cwd={cwd}
              openDocument={openDocument}
              fail={fail}
              alwaysOpen
            />
          </Recommendation>
        ) : entry.kind === 'approval' ? (
          <p className="muted">{entry.text}</p>
        ) : (
          <div className="markdown" dir={dir}>
            <LiveTasks.Provider value={isLiveTasks}>
              <Markdown
                text={entry.text}
                at={entry.at}
                cwd={cwd}
                // River Pilot's and the agent's words link their references; a person's stay as typed.
                {...(entry.kind === 'assistant' || entry.kind === 'system' ? references : {})}
                streaming={entry.state === 'running' || entry.state === 'pending'}
                openDocument={openDocument}
              />
            </LiveTasks.Provider>
          </div>
        )}
        {totals && <p className="turn-totals">{totals}</p>}
        {!!entry.needs?.length && (
          <ul className="notification-needs" aria-label="Declared needs">
            {[
              ...new Map(
                entry.needs.map((need) => [declaredNeedId(entry.threadId, need), need]),
              ).entries(),
            ].map(([id, need]) => (
              <li key={id} data-need-id={id}>
                {withoutCitationMarkers(need.title)}
              </li>
            ))}
          </ul>
        )}
        <MessageMeta
          item={entry}
          text={entry.kind === 'question' ? questionCopyText(entry) : entry.text}
          forkAt={forkAt}
          openInReader={openInReader}
          fail={fail}
          fork={fork}
        />
      </article>
    );
  },
  (previous, next) =>
    previous.entry === next.entry &&
    previous.cwd === next.cwd &&
    previous.dir === next.dir &&
    previous.references === next.references &&
    previous.decisionNeed === next.decisionNeed &&
    previous.answerIds === next.answerIds &&
    previous.forkAt === next.forkAt &&
    previous.isConclusion === next.isConclusion &&
    previous.isLiveTasks === next.isLiveTasks &&
    previous.totals === next.totals &&
    previous.openDocument === next.openDocument &&
    previous.openInReader === next.openInReader &&
    previous.fail === next.fail &&
    previous.fork === next.fork &&
    sameAnswerLink(previous.answerLink, next.answerLink),
);

/**
 * The transcript's items with this window's sends not in it yet, so a send
 * is one row from the moment it is sent. Sends follow the items; a failed
 * one stays before the first message this window sent after it.
 */
function withSends<T extends { id: string }>(
  items: T[],
  pending: readonly PendingSend[],
): (T | Item)[] {
  const rows: (T | Item)[] = [
    ...items,
    ...pending.filter((send) => send.state !== 'failed').map((send) => send.item),
  ];
  for (const { item, state } of pending) {
    if (state !== 'failed') continue;
    const sent = sentTime(item.id) ?? Infinity;
    const later = rows.findIndex((row) => (sentTime(row.id) ?? -Infinity) > sent);
    rows.splice(later === -1 ? rows.length : later, 0, item);
  }
  return rows;
}

/** Forgets the answer this Mac held for a resolved question whose card is not drawn. */
function DeliveredAnswer({ threadId, question }: { threadId: string; question: string }) {
  const held = useAnswerState(threadId, question);
  useEffect(() => {
    settleAnswer(threadId, question);
  }, [threadId, question, held]);
  return null;
}

function PendingSendError({ send, fail }: { send: PendingSend; fail(error: unknown): void }) {
  const launchIsCommitted = useLaunchCommitted();
  return (
    <div
      className="pending-send-error"
      role="alert"
      data-unconfirmed={send.unconfirmed || undefined}
    >
      <span>
        {send.unconfirmed
          ? `Not confirmed yet: ${send.error}. It may have arrived; Retry cannot send it twice.`
          : `Not sent: ${send.error}`}
      </span>
      <button
        disabled={!launchIsCommitted}
        onClick={() => {
          void launchCommitted()
            .then(() => retrySubmission(send.item.id))
            .catch(fail);
        }}
      >
        Retry
      </button>
      <button
        onClick={() => {
          void copyText(send.item.text).catch(fail);
        }}
      >
        Copy
      </button>
      <button
        onClick={() => {
          void dismissSubmission(send.item.id).catch(fail);
        }}
      >
        Dismiss
      </button>
    </div>
  );
}

function sameSpanEntries(
  previous: CollapsedSpan['entries'],
  next: CollapsedSpan['entries'],
): boolean {
  if (previous.length !== next.length) return false;
  for (let index = 0; index < previous.length; index++) {
    const a = previous[index];
    const b = next[index];
    if (a === b) continue;
    if (a.kind !== b.kind || a.id !== b.id) return false;
    if (a.kind === 'work' && b.kind === 'work') {
      if (
        a.continuing !== b.continuing ||
        a.compactionsBefore !== b.compactionsBefore ||
        a.items.length !== b.items.length ||
        !a.items.every((item, itemIndex) => item === b.items[itemIndex])
      )
        return false;
    } else if (a.kind === 'peers' && b.kind === 'peers') {
      if (
        a.items.length !== b.items.length ||
        !a.items.every((item, itemIndex) => item === b.items[itemIndex])
      )
        return false;
    } else {
      return false;
    }
  }
  return true;
}

function CollapsedEntry({
  entry,
  cwd,
  references,
  liveTasks,
  openDocument,
  fail,
  fork,
}: {
  entry: Item | PeerRow;
  cwd: string;
  references: ReferenceRepositories;
  liveTasks?: string;
  openDocument(document: string): void;
  fail: ThreadProps['fail'];
  fork: ThreadProps['fork'];
}) {
  const dir = chatDir(useContext(ChatTextDirection));
  if (entry.kind === 'peers') {
    return <PeerMessage row={entry} cwd={cwd} openDocument={openDocument} fail={fail} />;
  }
  if (entry.kind === 'user' && interruptedSince(entry)) {
    return (
      <NoticeMessage
        item={entry}
        cwd={cwd}
        openDocument={openDocument}
        dismiss={false}
        fail={fail}
        fork={fork}
      />
    );
  }
  if (peerExchange(entry)) {
    return (
      <PeerExchange item={entry} cwd={cwd} openDocument={openDocument} fail={fail} fork={fork} />
    );
  }
  if (entry.kind === 'user' || entry.kind === 'peer') {
    return (
      <UserMessage item={entry} cwd={cwd} openDocument={openDocument} fail={fail} fork={fork} />
    );
  }
  if (entry.kind === 'tool' && CREATED_DOCUMENTS[entry.tool?.name ?? '']) {
    return (
      <article className="message" data-item-id={entry.id}>
        <CreatedPlan item={entry} openDocument={openDocument} />
        <MessageMeta item={entry} fail={fail} fork={fork} />
      </article>
    );
  }
  return (
    <article
      id={`message-${entry.id}`}
      data-item-id={entry.id}
      data-rememberable={rememberable(entry) || undefined}
      tabIndex={-1}
      className={`message ${entry.kind}`}
      data-live-tasks={entry.id === liveTasks || undefined}
    >
      {entry.kind !== 'assistant' && (
        <div className="message-label">
          <span
            className={
              entry.state === 'running' || entry.state === 'pending' ? 'shimmer' : undefined
            }
          >
            {entry.kind === 'system' ? 'RIVER PILOT' : entry.kind.toUpperCase()}
          </span>
        </div>
      )}
      <div className="markdown" dir={dir}>
        <LiveTasks.Provider value={entry.id === liveTasks}>
          <Markdown
            text={entry.text}
            at={entry.at}
            cwd={cwd}
            {...(entry.kind === 'assistant' || entry.kind === 'system' ? references : {})}
            streaming={entry.state === 'running' || entry.state === 'pending'}
            openDocument={openDocument}
          />
        </LiveTasks.Provider>
      </div>
      <MessageMeta item={entry} text={entry.text} fail={fail} fork={fork} />
    </article>
  );
}

/** Reads the items of a span of work read from `turns` rows when it opens (`Transcript`'s `loadSpan`). */
const LoadSpan = createContext<((from: number, through?: number) => void) | undefined>(undefined);

/**
 * Whether the items of the work holding seq `seq` were read: a span of
 * `spans` covers it, or no work entry of `turns`, when given, does.
 */
function spanRead(
  spans: ReadonlyMap<number, number> | undefined,
  turns: readonly TurnEntry[] | undefined,
  seq: number,
): boolean {
  for (const [from, through] of spans ?? []) if (from <= seq && seq <= through) return true;
  return (
    !!turns &&
    !turns.some((entry) => entry.kind === 'work' && entry.seq <= seq && seq <= entry.through)
  );
}

/**
 * The events among `items` as a `turns` row counts them (`Work::events` in
 * `core/src/turns.rs`): every one but reasoning with no text.
 */
function heldEvents(items: readonly Item[]): number {
  return items.filter((item) => item.kind !== 'reasoning' || item.text.trim()).length;
}

/**
 * Whether the items of the span from seq `from` through `through` were read:
 * a span a refold grew past what was read shows unread, and reads again. A
 * span no row's work stands for is of items newer than every row, which the
 * window holds already.
 */
function spanCovered(
  spans: ReadonlyMap<number, number> | undefined,
  turns: readonly TurnEntry[] | undefined,
  from: number,
  through: number,
): boolean {
  const held = spans?.get(from);
  if (held !== undefined && held >= through) return true;
  return !turns?.some(
    (entry) => entry.kind === 'work' && entry.seq <= from && from <= entry.through,
  );
}

/**
 * The seq of item `id` of a thread shown from its rows, read from its host:
 * undefined while unread or with no `id`, null when the host has no such item.
 */
function useRowAnchor(
  transcripts: TranscriptCache,
  threadId: string,
  id: string | undefined,
): number | null | undefined {
  const [found, setFound] = useState<{ id: string; seq: number | null }>();
  useEffect(() => {
    if (!id) return;
    let current = true;
    transcripts.item(threadId, id).then(
      (seq) => current && setFound({ id, seq: seq ?? null }),
      (error: unknown) => {
        console.debug('Could not find a transcript item', id, error);
        if (current) setFound({ id, seq: null });
      },
    );
    return () => {
      current = false;
    };
  }, [transcripts, threadId, id]);
  return id && found?.id === id ? found.seq : undefined;
}

type OpenedPreviews = Map<string, { seq: number; through: number }>;

/** The items of each turns-preview span left open in this transcript, by its first item: each loaded span holding one opens. */
const OpenedPreviews = createContext<OpenedPreviews>(new Map());

function openedPreview(opened: OpenedPreviews, item: Item) {
  if (opened.has(item.id)) return item.id;
  if (item.seq === undefined) return;
  for (const [id, { seq, through }] of opened)
    if (item.seq >= seq && item.seq <= through) return id;
}

/** What an active span's header says it is doing: its latest call's heading, or that call's name. */
function currentAction(
  span: CollapsedSpan,
  titles: Record<string, string>,
): { id: string; parts: LinePart[] } | undefined {
  if (!span.lastCall)
    return span.lastTool ? { id: span.lastTool, parts: [{ text: span.lastTool }] } : undefined;
  const { verb, object } = toolHeading(span.lastCall, titles);
  const id = span.lastCall.id;
  if (!object) return { id, parts: [{ text: verb }] };
  const objectPart = { text: object, className: 'current-action-object' };
  if (!verb) return { id, parts: [objectPart] };
  return {
    id,
    parts: [{ text: verb }, { text: ' · ', className: 'current-action-separator' }, objectPart],
  };
}

const CollapsedUpdates = memo(
  function CollapsedUpdates({
    span,
    cwd,
    references,
    liveTasks,
    openDocument,
    fail,
    fork,
  }: {
    span: CollapsedSpan;
    cwd: string;
    references: ReferenceRepositories;
    liveTasks?: string;
    openDocument(document: string): void;
    fail: ThreadProps['fail'];
    fork: ThreadProps['fork'];
  }) {
    const [expanded, setExpanded] = useState(false);
    const element = useRef<HTMLDetailsElement>(null);
    useOpenMotion(element, expanded);
    const silent = useContext(OwnerSilent);
    const now = useNow(span.active);
    const end = span.active ? now : Date.parse(span.endAt ?? '');
    const elapsed = span.startAt ? formatDuration(Math.max(0, end - Date.parse(span.startAt))) : '';
    const items = span.entries.flatMap((entry) =>
      entry.kind === 'work' || entry.kind === 'peers' ? entry.items : [entry],
    );
    // Finished work says what it did; nothing is counted while any of it runs.
    const unfinished = items.some((item) => item.state === 'running' || item.state === 'pending');
    const done = span.active || unfinished ? '' : workDone(items);
    const titles = useContext(ThreadTitles);
    const heading = span.active ? currentAction(span, titles) : undefined;
    const openedPreviews = useContext(OpenedPreviews);
    const loadSpan = useContext(LoadSpan);
    if (!expanded && items.some((item) => openedPreview(openedPreviews, item))) setExpanded(true);
    const unread = expanded && !span.entries.length ? span.seqs : undefined;
    const [unreadFrom, unreadThrough] = [unread?.seq, unread?.through];
    const readTo = span.readTo;
    useEffect(() => {
      if (unreadFrom === undefined) return;
      loadSpan?.(unreadFrom, span.active ? readTo : unreadThrough);
    }, [unreadFrom, unreadThrough, span.active, readTo, loadSpan]);
    useEffect(() => {
      if (!expanded) return;
      for (const item of items) {
        const id = openedPreview(openedPreviews, item);
        if (id) openedPreviews.delete(id);
      }
    });
    return (
      <>
        <details
          ref={element}
          className="message trace work-block collapsed-updates"
          data-item-id={items[0]?.id ?? span.itemId}
          data-scroll-items={items.map((item) => item.id).join(' ')}
          data-running-calls={
            [
              ...items
                .filter(
                  (item) =>
                    item.kind === 'tool' && (item.state === 'running' || item.state === 'pending'),
                )
                .map((item) => item.id),
              ...(span.runningCalls ?? []),
            ].join(' ') || undefined
          }
          data-complete="true"
          data-active={span.active || undefined}
          open={expanded}
          onToggle={(event) => {
            const { open } = event.currentTarget;
            if (span.itemId && span.seqs) {
              if (open) openedPreviews.set(span.itemId, span.seqs);
              else openedPreviews.delete(span.itemId);
            }
            setExpanded(open);
          }}
        >
          <summary title={localTimestamp(span.startAt)} onClick={closeWithMotion}>
            <span>
              {span.events > 0 && `${span.events} ${span.events === 1 ? 'event' : 'events'}`}
              {span.active ? (
                <>
                  {span.events > 0 && ' · '}
                  {silent ? (
                    <span className="owner-silent">not responding</span>
                  ) : (
                    <span className="shimmer">
                      {span.events ? 'Working' : 'Thinking'}
                      {elapsed ? ` ${elapsed}` : ''}
                    </span>
                  )}
                  {heading && (
                    <>
                      {' · '}
                      <ActionLine id={heading.id} parts={heading.parts} />
                    </>
                  )}
                </>
              ) : (
                <>
                  {span.events === 0 && 'Thought'}
                  {elapsed && `${span.events ? ' · Worked' : ''} for ${elapsed}`}
                </>
              )}
              {done && ` · ${done}`}
            </span>
          </summary>
          {expanded && (
            <div className="work-content">
              {!span.entries.length && <p role="status">Loading events…</p>}
              {span.entries.map((entry) =>
                entry.kind === 'work' ? (
                  <WorkContent key={entry.id} run={entry} />
                ) : (
                  <CollapsedEntry
                    key={entry.id}
                    entry={entry}
                    cwd={cwd}
                    references={references}
                    liveTasks={liveTasks}
                    openDocument={openDocument}
                    fail={fail}
                    fork={fork}
                  />
                ),
              )}
              {span.entries.length > 0 && (
                <button
                  type="button"
                  className="work-close"
                  aria-label="Close"
                  title="Close"
                  onClick={() => {
                    const summary = element.current?.querySelector<HTMLElement>(':scope > summary');
                    // Its heading comes into view first and stays put while the work under it
                    // folds, so closing a tall block does not land the reader in later messages.
                    summary?.scrollIntoView({ block: 'nearest' });
                    summary?.click();
                  }}
                >
                  <svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true">
                    <path
                      d="m3.5 10 4.5-4.5 4.5 4.5"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="1.6"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                    />
                  </svg>
                </button>
              )}
            </div>
          )}
        </details>
        {/* Videos stay in sight while the work is folded. */}
        <TurnImages items={items} videos={span.videos} />
      </>
    );
  },
  (previous, next) =>
    previous.cwd === next.cwd &&
    previous.openDocument === next.openDocument &&
    previous.fail === next.fail &&
    previous.fork === next.fork &&
    previous.references === next.references &&
    previous.liveTasks === next.liveTasks &&
    (previous.span === next.span ||
      (previous.span.id === next.span.id &&
        previous.span.events === next.span.events &&
        previous.span.active === next.span.active &&
        previous.span.startAt === next.span.startAt &&
        previous.span.endAt === next.span.endAt &&
        previous.span.lastTool === next.span.lastTool &&
        previous.span.lastCall === next.span.lastCall &&
        previous.span.itemId === next.span.itemId &&
        previous.span.seqs?.seq === next.span.seqs?.seq &&
        previous.span.seqs?.through === next.span.seqs?.through &&
        previous.span.videos?.length === next.span.videos?.length &&
        previous.span.runningCalls?.join(' ') === next.span.runningCalls?.join(' ') &&
        previous.span.readTo === next.span.readTo &&
        sameSpanEntries(previous.span.entries, next.span.entries))),
);

const NoticeMessage = memo(function NoticeMessage({
  item,
  cwd,
  openDocument,
  dismiss,
  retry = false,
  recovery,
  fail,
  fork,
}: {
  item: Item;
  cwd: string;
  openDocument(document: string): void;
  dismiss: boolean;
  retry?: boolean;
  recovery?: RecoverySource;
  fail: ThreadProps['fail'];
  fork: ThreadProps['fork'];
}) {
  const [expanded, setExpanded] = useState(false);
  const elapsed = Date.parse(item.at ?? '') - Date.parse(interruptedSince(item) ?? '');
  const duration = Number.isFinite(elapsed) ? formatDuration(Math.max(0, elapsed)) : '';
  const error = item.kind === 'error' ? parseError(item.text) : undefined;
  // While River Pilot has no model it can use, an error setting one up answers
  // points at that setup.
  const setup = useContext(ProviderSetup);
  const dir = chatDir(useContext(ChatTextDirection));
  return (
    <article className={`message ${error ? 'error' : 'recovery'}`} data-item-id={item.id}>
      <details className="trace" onToggle={(event) => setExpanded(event.currentTarget.open)}>
        <summary>
          <span>{error ? 'Error' : `Resumed${duration ? ` after ~${duration}` : ''}`}</span>
          {error && <span className="error-headline">{error.headline}</span>}
          {error && setup.needed && setupError(item.text) && (
            <button
              type="button"
              className="error-setup"
              onClick={(event) => {
                event.preventDefault();
                setup.open();
              }}
            >
              Set up a provider
            </button>
          )}
          {retry && <RetryTurn threadId={item.threadId} fail={fail} />}
          {dismiss && <DismissAlert item={item} fail={fail} />}
        </summary>
        {expanded && (
          <>
            {error ? (
              <pre className="error-detail">{error.detail}</pre>
            ) : (
              <div className="markdown" dir={dir}>
                <Markdown text={item.text} at={item.at} cwd={cwd} openDocument={openDocument} />
              </div>
            )}
            <MessageAttachments attachments={item.attachments ?? []} fail={fail} />
          </>
        )}
      </details>
      {recovery && (
        <InlineRecovery
          source={recovery}
          text={item.text}
          openProviders={setup.open}
          openBilling={setup.openBilling}
          fail={fail}
        />
      )}
      {expanded && <MessageMeta item={item} fail={fail} fork={fork} />}
    </article>
  );
});

type ErrorBody = { message?: unknown; error?: { message?: unknown } | null };

function parseError(text: string) {
  // A service's own words lead, a blank line ahead of the detail: they are
  // the headline, whatever the detail holds.
  const [lead, ...detail] = text.trim().split(/\n\s*\n/);
  if (detail.length && !lead.includes('{'))
    return { headline: firstLine(lead), detail: text.trim() };
  const brace = text.indexOf('{');
  const body = brace < 0 ? undefined : parseErrorBody(text.slice(brace));
  if (!body) return { headline: firstLine(text), detail: text.trim() };
  const prefix = text.slice(0, brace).trim();
  const message = body.error?.message ?? body.message;
  const summary = typeof message === 'string' ? firstLine(message) : '';
  const label = prefix.replace(/:$/, '');
  return {
    headline: summary ? (label ? `${label}: ${summary}` : summary) : firstLine(text),
    detail: [prefix, JSON.stringify(body, null, 2)].filter(Boolean).join('\n'),
  };
}

function parseErrorBody(text: string): ErrorBody | undefined {
  try {
    const body: unknown = JSON.parse(text);
    return typeof body === 'object' && body !== null ? body : undefined;
  } catch {
    return undefined;
  }
}

function firstLine(text: string) {
  return (
    text
      .split('\n')
      .map((line) => line.trim())
      .find(Boolean) ?? ''
  );
}

function DismissAlert({ item, fail }: { item: Item; fail(error: unknown): void }) {
  const actions = useContext(Actions);
  const [pending, setPending] = useState(false);
  const dismiss = async () => {
    setPending(true);
    try {
      await actions.act({
        action: item.kind === 'error' ? 'dismiss_error' : 'dismiss_alert',
        id: item.threadId,
        item: item.id,
      });
    } catch (error) {
      setPending(false);
      fail(error);
    }
  };
  return (
    <button
      type="button"
      className="dismiss-alert"
      aria-label={item.kind === 'error' ? 'Dismiss error' : 'Dismiss alert'}
      disabled={pending}
      aria-busy={pending}
      onClick={() => {
        void dismiss();
      }}
    >
      {pending ? 'Dismissing…' : 'Dismiss'}
    </button>
  );
}

/**
 * Heads a `notify_user` message that answers what the user typed while the
 * thread worked. It quotes the question only when other messages separate
 * the two; the quote scrolls back to it.
 */
/** Goes to the question an answer answers: from the answer's label, or its Reply to question. */
function showAnsweredQuestion(show: () => void) {
  show();
}

function AnswerLabel({ link }: { link: AnswerLink }) {
  const show = useContext(ShowTranscriptItem);
  const { question } = link;
  const target = question?.id ?? link.answer.answers;
  return (
    <div className="answer-label">
      <span>
        <span aria-hidden="true">↳</span> Answer
      </span>
      {target && !link.adjacent && (
        <button
          type="button"
          className="answer-quote"
          title={question?.text}
          onClick={(event) => {
            const from = event.currentTarget;
            showAnsweredQuestion(() => show(from, target));
          }}
        >
          {question ? `“${question.text.replace(/\s+/g, ' ').trim()}”` : 'Show question'}{' '}
          <span aria-hidden="true">↑</span>
        </button>
      )}
    </div>
  );
}

/** Resolves a `brief:<id>` page-reply chip to the brief's title without fetching the index for non-brief rows. */
function BriefReplyLabel({ id, fallback }: { id: string; fallback: string }) {
  const brief = usePlanReference(id);
  return <>{brief?.title || fallback}</>;
}

export const UserMessage = memo(function UserMessage({
  item,
  question,
  standalone = false,
  unwritten = false,
  answeredBy,
  receipt,
  sendState,
  cwd,
  openDocument,
  fail,
  fork,
}: {
  item: Item;
  question?: Item;
  /** The answer's question shows nowhere else in the transcript: this row stands for it too. */
  standalone?: boolean;
  /** The host has not written this answer's row yet: a reading position on it is saved as its question's. */
  unwritten?: boolean;
  /** The agent's answer to this message, when other messages separate the two. */
  answeredBy?: Item;
  receipt?: Receipt;
  /** Set while the message is a send not yet in the transcript. */
  sendState?: PendingSend['state'];
  cwd?: string;
  openDocument?(path: string): void;
  fail(error: unknown): void;
  fork?: ThreadProps['fork'];
}) {
  const show = useContext(ShowTranscriptItem);
  const dir = chatDir(useContext(ChatTextDirection));
  const references = useContext(ThreadRepositories);
  const message = messageOf(item);
  const pageReply = message.type === 'text' ? message.page : undefined;
  const briefReplyId = pageReply ? briefIdFromPagePath(pageReply.path) : undefined;
  const pageReplyName = pageReply
    ? (pageReply.path.split(/[\\/]/).filter(Boolean).pop() ?? pageReply.path)
    : undefined;
  const selfHost = useSelfHost();
  /** Opens the page a reply came from on the machine it recorded, whatever thread asks. */
  const openPageSource = (page: NonNullable<typeof pageReply>) => {
    const source = pageReplySource(page, selfHost, item.threadId);
    if ('machine' in source)
      window.dispatchEvent(new CustomEvent(OPEN_MACHINE_FILE, { detail: source.machine }));
    else openDocument?.(source.workspace);
  };
  const isAnswer = !!question || message.type === 'answer';
  const body = userMessageText(item, question);
  const planBuild = planBuildMessage(item, question);
  const answers = isAnswer
    ? answeredQuestions(item, question).filter((entry) => entry.answer)
    : undefined;
  const formNote = isAnswer ? answerNote(item, question) : undefined;
  const [expanded, setExpanded] = useState(false);
  const [hiddenLines, setHiddenLines] = useState(0);
  const text = useRef<HTMLDivElement>(null);
  const chip = !!answers?.length;
  // Find shows a match in the folded lines by unfolding the message at once,
  // so it can scroll to the match's new place before the event returns.
  useEffect(() => {
    const element = text.current;
    if (!element) return;
    const unfold = () => flushSync(() => setExpanded(true));
    element.addEventListener(FIND_REVEAL, unfold);
    return () => element.removeEventListener(FIND_REVEAL, unfold);
  }, [chip]);
  useLayoutEffect(() => {
    const element = text.current;
    if (!element) return;
    const measure = () => {
      if (element.scrollHeight <= element.clientHeight + 2) {
        setHiddenLines(0);
        return;
      }
      const range = document.createRange();
      range.selectNodeContents(element);
      const bottom = element.getBoundingClientRect().bottom;
      const hidden = new Set<number>();
      for (const rect of range.getClientRects()) {
        if (rect.bottom > bottom + 1) hidden.add(rect.top);
      }
      setHiddenLines(hidden.size);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    for (const child of element.children) observer.observe(child);
    return () => observer.disconnect();
  }, [body, expanded]);
  const textBody = planBuild ? planBuild.body : body;
  const showBubble =
    Boolean(textBody.trim()) ||
    Boolean(answers?.length) ||
    Boolean(planBuild?.tasks.length) ||
    Boolean(pageReply) ||
    Boolean(isAnswer && !standalone) ||
    Boolean(answeredBy) ||
    !item.attachments?.length;
  return (
    <article
      className={`message ${item.from ? 'peer' : 'user'}${answers?.length ? ' answer' : ''}${sendState ? ' pending-submission' : ''}`}
      data-item-id={item.id}
      data-anchor-id={unwritten ? question?.id : undefined}
      data-answer-ids={standalone ? question?.id : undefined}
      tabIndex={-1}
      data-pending-id={sendState && item.id}
      data-send-state={sendState}
      data-rememberable={rememberable(item) || undefined}
    >
      {item.from && (
        <div className="message-from">
          From <ThreadReference id={item.from} />
        </div>
      )}
      {showBubble && (
        <div className={`bubble ${expanded ? 'expanded' : ''} ${hiddenLines > 0 ? 'clipped' : ''}`}>
          {isAnswer && !standalone && (
            <button
              type="button"
              className="message-reference question-reference"
              title={question?.text}
              disabled={!question}
              onClick={() =>
                showAnsweredQuestion(() => {
                  const target = document.getElementById(`message-${question?.id}`);
                  target?.scrollIntoView({ block: 'center' });
                  target?.focus({ preventScroll: true });
                })
              }
            >
              <span aria-hidden="true">↩</span> Reply to question
            </button>
          )}
          {pageReply && (
            <button
              type="button"
              className="message-reference page-reply-reference"
              title={
                briefReplyId
                  ? `Brief reply (${pageReply.sha256.slice(0, 12)})`
                  : `${pageReply.path} (${pageReply.sha256.slice(0, 12)})`
              }
              disabled={!pageReply.host && !openDocument}
              onClick={() => {
                openPageSource(pageReply);
              }}
            >
              From{' '}
              {briefReplyId ? (
                <BriefReplyLabel id={briefReplyId} fallback="brief" />
              ) : (
                pageReplyName
              )}
            </button>
          )}
          {answers?.length ? (
            <div className="user-text answer-chip" ref={text} data-find-reveal="">
              {answers.map((entry) => (
                <div key={entry.id} className="answer-row">
                  <div className="answer-question markdown" dir={dir}>
                    <Markdown
                      text={entry.question}
                      at={item.at}
                      cwd={cwd}
                      {...references}
                      openDocument={openDocument}
                    />
                  </div>
                  <span className="answer-value" dir={dir}>
                    {entry.answer?.skipped
                      ? 'Skipped'
                      : [...(entry.answer?.selected ?? []), entry.answer?.text ?? '']
                          .filter((part) => part.trim())
                          .join(' · ')}
                  </span>
                </div>
              ))}
              {formNote && (
                <div className="answer-row answer-note">
                  <span className="answer-value" dir={dir}>
                    {noteLine(formNote)}
                  </span>
                </div>
              )}
            </div>
          ) : (
            <div className="user-text markdown" dir={dir} ref={text} data-find-reveal="">
              <Markdown text={textBody} at={item.at} breaks cwd={cwd} openDocument={openDocument} />
              {planBuild && <PlanTasks tasks={planBuild.tasks} />}
            </div>
          )}
          {pageReply?.data !== undefined && (
            <details className="page-reply-data">
              <summary>Structured data</summary>
              <pre>{JSON.stringify(pageReply.data, null, 2)}</pre>
            </details>
          )}
          {(hiddenLines > 0 || expanded) && (
            <button
              type="button"
              className="show-more"
              aria-expanded={expanded}
              onClick={() => {
                setExpanded((open) => !open);
              }}
            >
              {expanded
                ? 'Show less'
                : `Show more · ${hiddenLines} hidden ${hiddenLines === 1 ? 'line' : 'lines'}`}{' '}
              <Chevron />
            </button>
          )}
          {answeredBy && (
            <button
              type="button"
              className="answered-link"
              onClick={(event) => {
                show(event.currentTarget, answeredBy.id);
              }}
            >
              <span aria-hidden="true">↳</span> Answered
              {answeredBy.at && <> · {localTimestamp(answeredBy.at, 'time')}</>}{' '}
              <span aria-hidden="true">↓</span>
            </button>
          )}
        </div>
      )}
      <MessageAttachments attachments={item.attachments ?? []} fail={fail} />
      <MessageMeta
        item={item}
        text={body}
        fail={fail}
        fork={fork}
        mark={<DeliveryMark receipt={receipt} sentAt={item.at} />}
      />
    </article>
  );
});

function Chevron() {
  return (
    <svg className="chevron" viewBox="0 0 10 10" width="9" height="9" aria-hidden="true">
      <path d="M2 3.5 5 6.5 8 3.5" fill="none" stroke="currentColor" strokeWidth="1.4" />
    </svg>
  );
}

interface Completion {
  kind: 'skill' | 'thread';
  start: number;
  end: number;
  cursor: number;
}

interface CompletionOption {
  key: string;
  /** What it inserts; a list that mixes threads and files heads each kind. */
  kind: 'skill' | 'file' | 'thread' | 'brief' | 'image';
  label: string;
  detail: string;
  /** For a picture: where it is attached, for its thumbnail. */
  picture?: string;
  /** Replaces the trigger and query in the draft. */
  text: string;
}

export function slashMentions(text: string): string[] {
  return [...text.matchAll(/(?:^|\s)\/([a-z0-9-]+)(?=\s|$)/gi)].map((match) => match[1]);
}

/**
 * What the composer says when it held a send back because no provider on
 * the thread's host serves the thread's model: why, naming a linked host,
 * the model new threads there take in one click when a provider serves
 * that one, and the picker. The draft stays.
 */
function UnavailableModel({
  config,
  thread,
  host,
  hostName,
  model,
  availability,
  choose,
  switchTo,
  fail,
}: {
  config: Config;
  thread: Thread;
  /** The linked host that runs the thread, by id; none for this computer. */
  host?: string;
  /** What to call that host. */
  hostName?: string;
  model: string;
  availability: Availability;
  choose(): void;
  /** Switches the thread to `model`, as a choice of the user's, and sends. */
  switchTo(model: string): Promise<void>;
  fail(error: unknown): void;
}) {
  // Asked for here, so the models it names read as the picker names them.
  const { list } = useModelCatalog(config, host);
  const [switching, setSwitching] = useState(false);
  const replacement = availability.default || undefined;
  const waiting = availability.waiting ?? [];
  return (
    <div className="model-unavailable-notice" role="status" data-thread={thread.id}>
      <p>
        <strong>{modelLabel(list, model)}</strong> isn’t served by any provider{' '}
        {host ? `on ${hostName ?? host}` : 'here'}.
        {waiting.length > 0 &&
          ` ${waiting.join(', ')} ${waiting.length > 1 ? 'wait' : 'waits'} for a sign-in.`}{' '}
        Your message is kept.
      </p>
      {availability.blocked?.map((account) => (
        <AccountBlocked key={account.label} {...account} />
      ))}
      <div className="model-unavailable-actions">
        {replacement && (
          <button
            type="button"
            disabled={switching}
            aria-busy={switching}
            title={`Switch this thread to ${replacement} and send`}
            onClick={() => {
              setSwitching(true);
              void switchTo(replacement)
                .catch(fail)
                .finally(() => setSwitching(false));
            }}
          >
            Use {modelLabel(list, replacement)}
          </button>
        )}
        <button type="button" disabled={switching} onClick={choose}>
          Choose model…
        </button>
      </div>
    </div>
  );
}

/**
 * Show the model and effort, and the context window only when the user chose a non-default
 * one. The button tooltip keeps the full reference and window.
 */
function ModelButtonContent({
  config,
  model,
  host,
  unavailable,
  thread,
  effort: saved,
  window,
}: {
  config: Config;
  model: string;
  host?: string;
  unavailable: boolean;
  thread: string;
  effort?: string;
  window?: string;
}) {
  // A drag of the picker's slider shows here before it is released, and the level released on
  // stays until the thread's own effort follows it.
  const effort = useEffortPreview(thread) ?? saved;
  useEffect(() => releaseEffortPreview(thread), [saved, thread]);
  const loaded = useLoadedModels(config, host);
  // Load this computer's list only while its model is unavailable, so the chip
  // knows whether to ask for a provider without eagerly listing on every thread.
  const own = useOwnModels(config, !host && unavailable);
  const list = host ? loaded : own;
  const name = useMemo(() => {
    const served = list?.models.find((entry) => entry.id === model)?.model;
    return modelName(served ?? model.slice(model.indexOf('/') + 1));
  }, [list, model]);
  // No provider of this computer lists a model, and the host says none serves the thread's:
  // the chip asks for one, and the menu it opens offers the user's own provider (`Palette`).
  // A provider may run a model it does not list, so an empty list alone is not enough.
  if (!host && unavailable && listsNoModels(list))
    return (
      <span className="model-button-content">
        <span className="model-button-name">Connect a provider</span>
        <Chevron />
      </span>
    );
  return (
    <span className="model-button-content">
      <span className="model-button-name">{name}</span>
      {unavailable && <small className="model-unavailable">unavailable</small>}
      {effort ? <small className="model-button-effort">{effortLabel(effort)}</small> : null}
      {window && (
        <small className="model-button-window" title="Context window">
          {window}
        </small>
      )}
    </span>
  );
}
