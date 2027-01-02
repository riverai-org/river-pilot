import {
  Fragment,
  memo,
  useCallback,
  useContext,
  useEffect,
  useId,
  useImperativeHandle,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
  type RefObject,
} from 'react';
import { AccountBlocked } from './ChatgptControls';
import { PictureThumbnail } from './PictureThumbnail';
import { launchCommitted } from './compose';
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
import { quoteText, useInsertRequests, useQuoteRequests } from './QuoteSelection';
import { briefArchived, useBriefState } from './briefState';
import { useBriefSummaries } from './planStore';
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
  attachmentLinks,
  beginUpload,
  canonicalLinks,
  landingOf,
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
  unlinkFile,
  uploadLinks,
  uploadOf,
  uploadsLinked,
  uploadTarget,
  withoutUploads,
  withSettledUploads,
  type LandedFile,
  type LinkedContent,
} from './attachmentReferences';
import { matchImages, nextImageName, withPictureLinks } from './pictureNames';
import { ComposerAttachments, type Upload } from './ComposerAttachments';
import { useOwnerSupports } from './HostChip';
import { fileHost, hostName, useHostDirectory } from './hosts';
import {
  insertFallbackUris,
  isDeferredFile,
  type AttachInput,
  type DeferredDropBatch,
  type FileDropTarget,
} from './fileDrop';
import type { ThreadDropRecipient } from './sidebarFileDrop';
import {
  oneSendAtATime,
  submissionSettled,
  submit,
  submittingNow,
  trackUpload,
  uploadsSettled,
  type PendingSend,
} from './outbox';
import { ResumeThread } from './SessionRestore';
import { HostSegment } from './HostSegment';
import { RoutePrivacyIndicator } from './ProviderWallet';
import { act, backend as call, isLinkError } from './api';
import { imeKey, insertNewline, label, pressed } from './keys';
import { effectiveSendKeyLabel, resolveMessageKey, sendMessageMode } from './sendMessage';
import { ReferralChip } from './ReferralChip';
import { modelWindow, OfferChip, retainedWindow, windowLabel, windowProviders } from './Palette';
import { effortLabel, modelEffort, modelLabel, modelName, threadContextWindow } from './models';
import { releaseEffortPreview, useEffortPreview } from './effortPreview';
import { listsNoModels, useLoadedModels, useModelCatalog, useOwnModels } from './model-catalog';
import {
  askModelAvailability,
  useModelAvailability,
  type Availability,
} from './model-availability';
import { ContextRing, ContextUsage } from './ContextUsage';
import { contextSummary, SkillsDialog, type ThreadContext } from './SkillsDialog';
import { completerPageStep, matchSkills, skillCountLabel } from './skillCompletions';
import { ThreadDirectory, useDismiss } from './hooks';
import { fileToken, lastSentText, useFileMatches, useGrowWithText } from './composerAssist';
import {
  briefMentionToken,
  composerText,
  matchBriefs,
  matchThreads,
  mentionQuery,
  mentionToken,
  shownOffset,
  type MentionCandidate,
} from './threadMentions';
import { useWaitOwner } from './afterConfirmed';
import { confirmedLatest, NotCreated } from './provisional';
import {
  clearFirstRoute,
  clearSent,
  composerDraft,
  sentRev,
  useComposerDraft,
  useComposerPosition,
} from './composerDrafts';
import { peerThreadsStore, rowsStore } from './rows';
import { track } from './usage';
import type { Attachment, Config, Item, Thread, ThreadStats } from './types';

const CONTEXT_RETRY_MS = 1_000;
const CONTEXT_RETRY_MAX_MS = 30_000;
const CONTEXT_RETRIES = 6;

const noContext: ThreadContext = { docs: [], skills: [], invalidSkills: [] };
const NO_SKILLS: ThreadContext['skills'] = [];
const NO_MENTION_CANDIDATES: MentionCandidate[] = [];

export interface ThreadComposerHandle {
  quote(selected: string): void;
  fill(prompt: string): void;
}

export interface ThreadComposerProps {
  thread: Thread;
  hasDetails: boolean;
  stats?: ThreadStats;
  ownerOffline: boolean;
  config: Config;
  model: string;
  modelHost?: string;
  provisional: boolean;
  composerLocked: boolean;
  submittingThis: boolean;
  launchIsCommitted: boolean;
  autoFocusComposer: boolean;
  openPalette(select?: string, anchor?: DOMRect): void;
  openDocument(document: string): void;
  fail(error: unknown): void;
  fileDrop?: (target: FileDropTarget) => () => void;
  threadDrop?: (threadId: string, recipient: ThreadDropRecipient) => () => void;
  discard?(threadId: string): void;
  chooseFolder?(thread: Thread): void;
  stopping: boolean;
  live: boolean;
  devDebug: boolean;
  openNextMessageDebug?(): void;
  chatFontSize: number;
  items: Item[];
  all: readonly PendingSend[];
  queuedCount: number;
  outstandingCount: number;
  hasOpenNeed: boolean;
  hasPendingApproval: boolean;
  hasDockDecision: boolean;
  historyLoaded: boolean;
  hasEarlierHistory: boolean;
  restoring: boolean;
  rememberingOpen: boolean;
  timing: ReactNode;
  handleRef: RefObject<ThreadComposerHandle | null>;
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
  if (!text.includes('/')) return [];
  return [...text.matchAll(/(?:^|\s)\/([a-z0-9-]+)(?=\s|$)/gi)].map((match) => match[1]);
}

function Chevron() {
  return (
    <svg className="chevron" viewBox="0 0 10 10" width="9" height="9" aria-hidden="true">
      <path d="M2 3.5 5 6.5 8 3.5" fill="none" stroke="currentColor" strokeWidth="1.4" />
    </svg>
  );
}

/**
 * Isolated composer + footer: owns live draft state, autosizing, mention/skill
 * completions, file drops, and tab suggestions so typing never re-renders
 * `ThreadChat` or `Transcript`.
 */
export const ThreadComposer = memo(function ThreadComposer(props: ThreadComposerProps) {
  return <ThreadComposerInner {...props} />;
});

function ThreadComposerInner({
  thread,
  hasDetails,
  stats,
  ownerOffline,
  config,
  model,
  modelHost,
  provisional,
  composerLocked,
  submittingThis,
  launchIsCommitted,
  autoFocusComposer,
  openPalette,
  openDocument,
  fail,
  fileDrop,
  threadDrop,
  discard,
  chooseFolder,
  stopping,
  live,
  devDebug,
  openNextMessageDebug,
  chatFontSize,
  items,
  all,
  queuedCount,
  outstandingCount,
  hasOpenNeed,
  hasPendingApproval,
  hasDockDecision,
  historyLoaded,
  hasEarlierHistory,
  restoring,
  rememberingOpen,
  timing,
  handleRef,
}: ThreadComposerProps) {
  const createFailed = thread.provisional?.failed;
  /** The thread a send was refused for, as its host never created it: said in the composer, never silently. */
  const [notSent, setNotSent] = useState<string>();
  const [contents, updateDraft] = useComposerDraft(thread, fail);
  const { text: draft, attachments } = contents;

  // A pasted or dropped file shows in the tray the instant it lands, with a
  // link to it in the text where it was put; the upload to the host runs
  // behind them, and Send waits only for uploads still in flight.
  const [uploading, setUploading] = useState<Upload[]>([]);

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
          if (current.attachments.some((heldFile) => sameContent(heldFile.path, file.path)))
            return current;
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
    labelText: string,
    landed: Promise<LandedFile | undefined>,
    turn: Promise<unknown>,
  ) {
    return attachFound(
      { id: `linked:${uploadTarget(id)}`, name: labelText, mediaType: mediaTypeOf(labelText) },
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

  // An edit that removes a file's last link takes the file out, and one
  // that links it again, as an undo does, brings it back. A link to a file
  // the message never had, as in a message pasted from another thread or
  // after the window lost what was cut, brings that file too, once the
  // thread's host has it.
  const setDraft = (text: string) => {
    let wanted: LinkedContent[] = [];
    let before = '';
    updateDraft((current) => {
      const nextAttachments = relinkFiles(
        current.attachments,
        current.text,
        text,
        shelf(thread.id),
        true,
      );
      for (const file of current.attachments) {
        if (!nextAttachments.includes(file)) {
          dropPreview(file.path);
          dropAttachmentPreview(file.path, fileHost(thread) ?? null);
        }
      }
      wanted = newlyLinked(nextAttachments, current.text, text);
      before = current.text;
      return { text, attachments: nextAttachments };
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

  const [context, setContext] = useState<ThreadContext>();
  const docs = context?.docs ?? noContext.docs;
  const skills = context?.skills ?? noContext.skills;
  const [showSkills, setShowSkills] = useState(false);
  const [completion, setCompletion] = useState<Completion>();
  const directory = useContext(ThreadDirectory);
  /** Owns the held send's model switch while the thread is being created: it ends with this view of it. */
  const modelWaits = useWaitOwner(thread.id);
  const [usageOpen, setUsageOpen] = useState(false);
  const read = useMemo(() => new Set(stats?.skillsRead ?? []), [stats?.skillsRead]);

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

  const composer = useComposerPosition(thread.id, autoFocusComposer);
  useGrowWithText(composer, draft, chatFontSize);
  const sendAfterTurn = config.sendAfterTurn?.enabled ?? false;
  const sendMode = sendMessageMode.use();
  const sendKey = effectiveSendKeyLabel(config, sendMode, draft);
  const afterTurnKey = label(config, 'send_after_turn');
  const filePicker = useRef<HTMLInputElement>(null);
  const setupState = thread.setup?.state;
  useEffect(() => {
    if (provisional) return;
    let current = true;
    let retry: number | undefined;
    const load = (attemptNumber: number) => {
      call<ThreadContext>('context', { threadId: thread.id })
        .then((nextContext) => {
          if (current) setContext(nextContext);
        })
        .catch((error: unknown) => {
          if (!current) return;
          if (!isLinkError(error)) return fail(error);
          if (attemptNumber === CONTEXT_RETRIES)
            return fail(new Error(`Reading this thread's skills failed: ${String(error)}`));
          retry = window.setTimeout(
            () => load(attemptNumber + 1),
            Math.min(CONTEXT_RETRY_MAX_MS, CONTEXT_RETRY_MS * 2 ** attemptNumber),
          );
        });
    };
    load(0);
    return () => {
      current = false;
      window.clearTimeout(retry);
    };
  }, [thread.id, thread.cwd, thread.remote, setupState, provisional, fail]);

  const mentioned = useMemo(() => {
    if (!draft.includes('/') || skills.length === 0) return NO_SKILLS;
    const mentions = new Set(slashMentions(draft));
    if (mentions.size === 0) return NO_SKILLS;
    const matched = skills.filter((skill) => mentions.has(skill.name));
    return matched.length === 0 ? NO_SKILLS : matched;
  }, [draft, skills]);

  const skillsSummary = useMemo(
    () =>
      contextSummary({
        context,
        loaded: stats ? docs.length + read.size : undefined,
        attached: mentioned.length,
        ownerOffline,
      }),
    [context, stats, docs.length, read.size, mentioned.length, ownerOffline],
  );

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
  // Enrich the `@` directory once when the mention popup opens (or directory changes),
  // rather than mapping thousands of threads on every keystroke.
  const mentionDirectory = useMemo(() => {
    if (!mentionOpen) return NO_MENTION_CANDIDATES;
    const local = rowsStore.get().threads;
    const peers = peerThreadsStore.get();
    const peerById = peers.length
      ? new Map(peers.map((entry) => [entry.id, entry.lastUsedAt]))
      : undefined;
    return directory.map((candidate) => {
      const liveAt = local.get(candidate.id)?.lastUsedAt ?? peerById?.get(candidate.id);
      return liveAt !== undefined && liveAt !== candidate.lastUsedAt
        ? { ...candidate, lastUsedAt: liveAt }
        : candidate;
    });
  }, [mentionOpen, directory]);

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
            mentionDirectory,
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

  const setDraftLatest = useRef(setDraft);
  useLayoutEffect(() => {
    setDraftLatest.current = setDraft;
  });

  useImperativeHandle(
    handleRef,
    () => ({
      quote,
      fill(prompt: string) {
        setDraftLatest.current(prompt);
        requestAnimationFrame(() => {
          composer.current?.focus({ preventScroll: true });
          composer.current?.setSelectionRange(prompt.length, prompt.length);
        });
      },
    }),
    [quote, composer],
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

  const draftRef = useRef(draft);
  const attachmentsRef = useRef(attachments);
  useLayoutEffect(() => {
    draftRef.current = draft;
    attachmentsRef.current = attachments;
  }, [draft, attachments]);

  async function attach(given: Iterable<AttachInput>, waitForActiveSend = true, append = false) {
    const incoming = [...given].map((file) => ({
      file,
      id: crypto.randomUUID(),
      name: file.name || 'pasted.png',
    }));
    for (const { id } of incoming) beginUpload(id, thread.id);
    // A picture writes nothing into the text: it shows in the tray as "Image N", which the
    // message can name (`@Image 1`) and which links it by that name as it is sent
    // (`withPictureLinks`). Any other file is linked where it was put.
    const pictures = new Set<string>(
      incoming.filter(({ file }) => isPicture(attachmentMediaType(file))).map(({ id }) => id),
    );
    const others = incoming.filter(({ id }) => !pictures.has(id));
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
        const heldFiles = shelf(thread.id);
        // The same content is one file: the one the message has, or had
        // before its link was deleted, whatever extension it came with.
        const attached = saved && current.attachments.find((a) => sameContent(a.path, saved.path));
        const file = attached ?? (saved && (shelved(heldFiles, saved.path) ?? saved));
        settleUpload(id, file && { path: file.path, name: file.name });
        // A file whose link was deleted while it uploaded stays out, ready for an undo.
        const isLinked = !!file && (pictures.has(id) || linksFile(current.text, id, file.path));
        if (file && !attached && !isLinked) shelve(heldFiles, file);
        kept = isLinked ? file?.path : undefined;
        const added =
          file && pictures.has(id) ? { ...file, name: nextImageName(current.attachments) } : file;
        return {
          ...current,
          text: settle(current.text, id, file).text,
          attachments:
            !added || attached || !isLinked ? current.attachments : [...current.attachments, added],
        };
      });
      return kept;
    };
    const run = async () => {
      try {
        await launchCommitted();
        if (waitForSend) await waitForSend;
      } catch (error) {
        for (const { id, file } of incoming) {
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
      for (const { file, id, name } of incoming) {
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

  /**
   * Writes a link to each file at the caret, or after the text when the
   * message box does not have the focus, as for a drop. Returns false when
   * the box is locked, as while a message is sent, and took none.
   */
  function linkFiles(pendingFiles: { id: string; name: string }[], append = false) {
    const input = composer.current;
    if (!input || input.readOnly) return false;
    if (!pendingFiles.length) return true;
    const links = uploadLinks(pendingFiles, draftRef.current);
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
        attach: (dropped) => void attachLatest.current(dropped).catch(fail),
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
        attach: (dropped) => void attachLatest.current(dropped, true, true).catch(fail),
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

  const composerBox = useRef<HTMLElement>(null);
  const closeSkills = useCallback(() => {
    setShowSkills(false);
    composer.current?.focus({ preventScroll: true });
  }, [composer]);

  // Tab suggestions (`draftSuggestion.ts`): on by default on this device
  // (quiet until a model is chosen). The thread's owner answers, by its own
  // model setting: this computer's daemon for its own threads, a linked host
  // for its threads.
  const suggestNext = suggestMyNextMessage.use() === 'on';
  const backgroundWork = backgroundWorkWaiting(thread);
  const reply = useMemo(
    () =>
      suggestNext && historyLoaded
        ? suggestionReply(items, hasEarlierHistory, backgroundWork)
        : undefined,
    [items, suggestNext, historyLoaded, hasEarlierHistory, backgroundWork],
  );
  const [composing, setComposing] = useState(false);
  const local = modelHost === undefined;
  const idleReason = idleBlockReason(thread);
  const blockedOnOutstanding = !backgroundWork && outstandingCount > 0;
  const suggestionEligible =
    !composerLocked &&
    !ending &&
    !idleReason &&
    !all.length &&
    !queuedCount &&
    !blockedOnOutstanding &&
    !hasOpenNeed &&
    !hasPendingApproval &&
    !hasDockDecision;
  const suggestionComposerBusy = composing || Boolean(completion);
  const suggestionPaneVisible =
    !ownerOffline &&
    !restoring &&
    !usageOpen &&
    !showSkills &&
    !rememberingOpen &&
    !uploading.length;
  const suggestionBlockReason = composerLocked
    ? 'composer_locked'
    : ending
      ? 'turn_ending'
      : idleReason
        ? idleReason
        : all.length || queuedCount
          ? 'queued_messages'
          : blockedOnOutstanding
            ? 'outstanding_requests'
            : hasOpenNeed
              ? 'open_need'
              : hasPendingApproval
                ? 'pending_approval'
                : hasDockDecision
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
                            : usageOpen || showSkills || rememberingOpen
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
    const attachedFiles = current.attachments;
    const clearedRev = sentRev(thread.id);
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
          attachments: attachedFiles,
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
    clearSent(thread.id, { text: current.text, attachments: attachedFiles }, clearedRev);
    // The message reads its pictures from the host; the composer's copies go unless it still holds them.
    const kept = new Set(composerDraft(thread).attachments.map((attachment) => attachment.path));
    for (const file of attachedFiles) {
      if (!kept.has(file.path)) {
        dropPreview(file.path);
        dropAttachmentPreview(file.path, fileHost(thread) ?? null);
      }
    }
  }

  const removeAttachment = useCallback(
    (attachment: Attachment) => {
      updateDraft((current) => ({
        text: unlinkFile(current.text, attachment.path),
        attachments: current.attachments.filter((a) => !sameContent(a.path, attachment.path)),
      }));
      dropPreview(attachment.path);
      dropAttachmentPreview(attachment.path, fileHost(thread) ?? null);
    },
    [updateDraft, thread],
  );

  return (
    <>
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
        <ComposerControls
          thread={thread}
          config={config}
          model={model}
          modelHost={modelHost}
          modelHostName={modelHostName}
          unavailable={unavailable}
          windowText={windowText}
          chosenWindow={chosenWindow}
          hasDetails={hasDetails}
          stats={stats}
          ownerOffline={ownerOffline}
          usageOpen={usageOpen}
          setUsageOpen={setUsageOpen}
          setShowSkills={setShowSkills}
          skillsSummary={skillsSummary}
          openPalette={openPalette}
          composerBox={composerBox}
        />
        <ComposerAttachments
          attachments={attachments}
          uploading={uploading}
          locked={composerLocked}
          remove={removeAttachment}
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
                        option.kind === 'file' || option.kind === 'brief' || option.kind === 'image'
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
                (e.relatedTarget instanceof Node && completerRef.current?.contains(e.relatedTarget))
              )
                return;
              setCompletion(undefined);
            }}
            onCompositionStart={() => setComposing(true)}
            onCompositionEnd={() => setComposing(false)}
            onPaste={(e) => {
              const pasted = [...e.clipboardData.files];
              if (pasted.length) {
                e.preventDefault();
                void attach(pasted).catch(fail);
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
              const picked = Array.from(e.currentTarget.files ?? []);
              e.currentTarget.value = '';
              void attach(picked).catch(fail);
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
        {timing}
      </div>
    </>
  );
}

const ComposerControls = memo(function ComposerControls({
  thread,
  config,
  model,
  modelHost,
  modelHostName,
  unavailable,
  windowText,
  chosenWindow,
  hasDetails,
  stats,
  ownerOffline,
  usageOpen,
  setUsageOpen,
  setShowSkills,
  skillsSummary,
  openPalette,
  composerBox,
}: {
  thread: Thread;
  config: Config;
  model: string;
  modelHost?: string;
  modelHostName?: string;
  unavailable?: Availability;
  windowText?: string;
  chosenWindow?: string;
  hasDetails: boolean;
  stats?: ThreadStats;
  ownerOffline: boolean;
  usageOpen: boolean;
  setUsageOpen: (next: boolean | ((open: boolean) => boolean)) => void;
  setShowSkills: (next: boolean) => void;
  skillsSummary: string;
  openPalette(select?: string, anchor?: DOMRect): void;
  composerBox: RefObject<HTMLElement | null>;
}) {
  const contextAnchor = useRef<HTMLSpanElement>(null);
  useDismiss(usageOpen, contextAnchor, () => setUsageOpen(false));
  return (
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
        open={() => openPalette(undefined, composerBox.current?.getBoundingClientRect())}
      />
      <ReferralChip config={config} current={model} linked={!!modelHost} />
      {/* Once the details load, also with only a replica's while the owner is
        offline and no reading is kept: the ring is the way to the skills list. */}
      {hasDetails && (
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
  );
});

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
  hostName: name,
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
        {host ? `on ${name ?? host}` : 'here'}.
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
  window: chosenWindow,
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
      {chosenWindow && (
        <small className="model-button-window" title="Context window">
          {chosenWindow}
        </small>
      )}
    </span>
  );
}
