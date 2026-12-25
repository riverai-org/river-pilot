import {
  type KeyboardEvent,
  memo,
  useCallback,
  useContext,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import {
  answerDraftKey,
  answerPictures,
  answerUploads,
  declineUpload,
  dropAnswerDraft,
  forgetResolvedAnswer,
  readAnswerDraft,
  restoreAnswerPictures,
  setAnswerPictures,
  takeBackUploads,
  uploadPictures,
  useAnswerUploads,
} from './answerUploads';
import { attachmentMediaType } from './attachmentPreviews';
import { ComposerAttachments, type Upload } from './ComposerAttachments';
import {
  Actions,
  DaemonCapabilities,
  FileHost,
  FileThread,
  Recommendation,
  recommendedOptions,
} from './hooks';
import { useOwnerSupports } from './HostChip';
import { ThreadRepositories } from './githubRepositories';
import { ChatFontSize, ChatTextDirection, chatDir } from './chatTypography';
import { fitTextHeight } from './composerAssist';
import { withoutCitationMarkers } from './citationMarkers';
import { Markdown } from './Markdown';
import { copyRichSelection } from './richCopy';
import { MarkdownLabel } from './MarkdownLabel';
import { MessageAttachments } from './MessageAttachments';
import { KeyConfig, imeKey, pressed } from './keys';
import {
  isModEnter,
  questionKeyHintParts,
  resolveMessageKey,
  sendMessageMode,
} from './sendMessage';
import { answerRefused, dismissAnswer, settleAnswer, useAnswerState } from './outbox';
import {
  formNoteToSend,
  restoreFormNote,
  setFormNote,
  settleFormNote,
  useFormNote,
} from './formNotes';
import { focusElsewhereInPane } from './splitView';
import type { Answer, Attachment, Item, Question } from './types';

const noQuestions: Question[] = [];
const noSelected: readonly string[] = [];

/** Delay before persisting typed answer text to localStorage; flushed on blur/attach/unmount. */
const DRAFT_SAVE_DELAY_MS = 250;

/** Card-level answer metadata kept in React state; live text stays isolated in `QuestionAnswerInput`. */
interface QuestionMeta {
  selected: readonly string[];
  skipped?: boolean;
  hasText: boolean;
  /** The text last pushed into `QuestionAnswerInput` on mount, refusal restore, or skip-clear. */
  seedText: string;
  seedVersion: number;
}

const emptyMeta: QuestionMeta = {
  selected: noSelected,
  hasText: false,
  seedText: '',
  seedVersion: 0,
};

/**
 * Latest unflushed debounced draft per question key (`river-pilot:question:<thread>:<q>`),
 * owned by the card instance that scheduled it. Lets a replacement card mounted in the same
 * render (e.g. navigating back to Inbox before unmount cleanup runs) read live edits without
 * waiting for the 250 ms timer or cleanup write.
 */
const pendingDrafts = new Map<string, { answer: Answer; owner: object }>();

function readInitialDrafts(
  threadId: string,
  questions: readonly Question[],
  fail: (error: unknown) => void,
): { texts: Record<string, string>; meta: Record<string, QuestionMeta> } {
  const texts: Record<string, string> = {};
  const meta: Record<string, QuestionMeta> = {};
  for (const question of questions) {
    const keptKey = `river-pilot:question:${threadId}:${question.id}`;
    const pending = pendingDrafts.get(keptKey);
    let selected: readonly string[] = noSelected;
    let text = '';
    let skipped = false;
    if (pending) {
      selected = pending.answer.selected;
      text = pending.answer.text;
      skipped = pending.answer.skipped === true;
    } else {
      const saved = readAnswerDraft(keptKey);
      if (saved) {
        try {
          const parsed: unknown = JSON.parse(saved);
          if (
            parsed &&
            typeof parsed === 'object' &&
            'selected' in parsed &&
            Array.isArray(parsed.selected) &&
            parsed.selected.every((s: unknown) => typeof s === 'string') &&
            'text' in parsed &&
            typeof parsed.text === 'string'
          ) {
            selected = parsed.selected;
            text = parsed.text;
            skipped = 'skipped' in parsed && parsed.skipped === true;
          }
        } catch (error) {
          fail(error);
        }
      }
    }
    texts[question.id] = text;
    meta[question.id] = {
      selected,
      ...(skipped ? { skipped: true } : {}),
      hasText: text.trim().length > 0,
      seedText: text,
      seedVersion: 0,
    };
  }
  return { texts, meta };
}

/** The daemon capability a thread's owner lists when an answer may carry pictures. */
export const ANSWER_ATTACHMENTS = 'answer_attachments';

/** The pictures an answer takes: those a model reads as an image, which leaves SVG out. */
const ANSWER_PICTURES = ['image/png', 'image/jpeg', 'image/gif', 'image/webp'];

/**
 * `answer` with `attachments` as its pictures: the field is absent for none.
 * The card holds an answer without its pictures, which every card of the
 * question shares (`answerPictures`); they join it as it is sent.
 */
function withAttachments(answer: Answer, attachments: readonly Attachment[]): Answer {
  const next: Answer = { selected: answer.selected, text: answer.text };
  if (answer.skipped) next.skipped = true;
  else if (attachments.length) next.attachments = [...attachments];
  return next;
}

/** Where a question card puts the caret: its chosen option, else its first option or answer. */
export function answerControl(card: Element | null | undefined) {
  return (
    card?.querySelector<HTMLElement>('.question-option[aria-pressed="true"]') ??
    card?.querySelector<HTMLElement>('.question-option, textarea')
  );
}

/**
 * What Explain sends to the question's thread, quoting every question of the batch. A host
 * that pauses on a question skips it on any message, so the thread is asked to put it again
 * if it is no longer open.
 */
/**
 * Ignore, on a question card or on a decision's row in the dock: tells the
 * thread the user skips the decision. One action, so one name, whichever
 * offers it; `ignore` is how that place does it.
 */
export function ignoreDecisionClicked(ignore: () => void) {
  ignore();
}

/**
 * Puts a newline in an answer box where the `newline` key asks for one: a plain
 * Enter does it natively, any other binding here. The key goes no further.
 */
function newline(
  event: KeyboardEvent<HTMLTextAreaElement>,
  keys: Parameters<typeof resolveMessageKey>[0],
  mode: Parameters<typeof resolveMessageKey>[1],
  write: (text: string) => void,
) {
  if (resolveMessageKey(keys, mode, event.currentTarget.value, event.nativeEvent) !== 'newline')
    return;
  event.stopPropagation();
  if (event.key === 'Enter' && !event.metaKey && !event.ctrlKey && !event.altKey) return;
  event.preventDefault();
  event.currentTarget.setRangeText(
    '\n',
    event.currentTarget.selectionStart,
    event.currentTarget.selectionEnd,
    'end',
  );
  write(event.currentTarget.value);
}

export function explainPrompt(item: Item): string {
  const asked = item.request?.questions?.map((question) => question.question) ?? [];
  const questions = asked.length ? asked : [item.text];
  const [these, them] =
    questions.length > 1 ? ['these questions', 'them'] : ['this question', 'it'];
  const quoted = questions.map(
    (question) => `> ${withoutCitationMarkers(question).replace(/\n+/g, '\n> ')}`,
  );
  return `Give me more context on ${these}, and ask ${them} again if no longer open:\n\n${quoted.join('\n\n')}`;
}

export const QuestionCard = memo(function QuestionCard({
  item,
  cwd,
  openDocument,
  fail,
  autoFocus = false,
  collapsedByDefault = false,
  alwaysOpen = false,
}: {
  item: Item;
  cwd?: string;
  openDocument?(path: string): void;
  fail(error: unknown): void;
  autoFocus?: boolean;
  collapsedByDefault?: boolean;
  /** Open whatever was saved: a decision in its transcript has no other way to show its form. */
  alwaysOpen?: boolean;
}) {
  const actions = useContext(Actions);
  const questions = item.request?.questions ?? noQuestions;
  /** Set when the questions were asked as one form, which takes a note for all of them. */
  const asked = item.request?.form;
  const key = `river-pilot:question:${item.threadId}:${item.id}`;
  const [submittedNote, setSubmittedNote] = useState<string>();
  const direction = chatDir(useContext(ChatTextDirection));
  const [initial] = useState(() => readInitialDrafts(item.threadId, questions, fail));
  const textsRef = useRef<Record<string, string>>(initial.texts);
  const [meta, setMeta] = useState<Record<string, QuestionMeta>>(initial.meta);
  const draftTimers = useRef<Map<string, ReturnType<typeof setTimeout>>>(new Map());
  const dirtyDrafts = useRef<Set<string>>(new Set());
  const draftOwner = useRef({});
  const [chosen, setChosen] = useState<boolean | undefined>(() =>
    localStorage.getItem(`${key}:expanded`) === 'true'
      ? true
      : localStorage.getItem(`${key}:collapsed`) === 'true'
        ? false
        : undefined,
  );
  const expanded = alwaysOpen || (chosen ?? !collapsedByDefault);
  const form = useRef<HTMLFormElement>(null);
  const submitting = useRef(false);
  const keys = useContext(KeyConfig);
  const sendMode = sendMessageMode.use();
  const outgoing = useAnswerState(item.threadId, item.id);
  const [submitted, setSubmitted] = useState<Record<string, Answer>>();
  const refused = outgoing?.state === 'refused' ? outgoing : undefined;
  const held = outgoing && outgoing.state !== 'refused' ? outgoing.answers : undefined;
  const reply = held ?? (refused ? undefined : submitted);
  const [restored, setRestored] = useState<string>();
  if (refused && item.state === 'pending' && restored !== refused.id) {
    setRestored(refused.id);
    setMeta((current) =>
      Object.fromEntries(
        Object.entries(refused.answers).map(([question, answer]) => [
          question,
          {
            selected: answer.selected,
            ...(answer.skipped ? { skipped: true } : {}),
            hasText: answer.text.trim().length > 0,
            seedText: answer.text,
            seedVersion: (current[question]?.seedVersion ?? 0) + 1,
          },
        ]),
      ),
    );
    setSubmitted(undefined);
  }
  const host = useContext(FileHost);
  const sending = outgoing?.state === 'saving';
  const latest = useRef({ item, meta, host, fail, reply, sending });
  useLayoutEffect(() => {
    latest.current = { item, meta, host, fail, reply, sending };
  });
  const clearDraftTimer = useCallback((question: string) => {
    const timer = draftTimers.current.get(question);
    if (timer !== undefined) {
      clearTimeout(timer);
      draftTimers.current.delete(question);
    }
  }, []);
  const dropDraftSave = useCallback(
    (question: string) => {
      clearDraftTimer(question);
      dirtyDrafts.current.delete(question);
      pendingDrafts.delete(`river-pilot:question:${latest.current.item.threadId}:${question}`);
    },
    [clearDraftTimer],
  );
  const writeDraftNow = useCallback(
    (question: string, answer: Answer) => {
      dropDraftSave(question);
      const { item: currentItem, fail: reportError } = latest.current;
      try {
        localStorage.setItem(
          answerDraftKey(`river-pilot:question:${currentItem.threadId}:${question}`),
          JSON.stringify(answer),
        );
      } catch (error) {
        reportError(error);
      }
    },
    [dropDraftSave],
  );
  const currentAnswerOf = useCallback((question: string): Answer => {
    const { item: currentItem, meta: currentMeta } = latest.current;
    const state = currentMeta[question] ?? emptyMeta;
    const keptKey = `river-pilot:question:${currentItem.threadId}:${question}`;
    if (state.skipped && answerPictures(keptKey).length > 0) return { selected: [], text: '' };
    const text = textsRef.current[question] ?? '';
    return state.skipped
      ? { selected: [], text: '', skipped: true }
      : { selected: [...state.selected], text };
  }, []);
  const flushDraft = useCallback(
    (question: string) => {
      if (!dirtyDrafts.current.has(question)) return;
      clearDraftTimer(question);
      const { item: currentItem, reply: currentReply, sending: currentSending } = latest.current;
      const keptKey = `river-pilot:question:${currentItem.threadId}:${question}`;
      const pending = pendingDrafts.get(keptKey);
      if (pending && pending.owner !== draftOwner.current) {
        dirtyDrafts.current.delete(question);
        return;
      }
      if (currentItem.state !== 'pending' || (currentReply && !currentSending)) {
        dirtyDrafts.current.delete(question);
        if (pending?.owner === draftOwner.current) pendingDrafts.delete(keptKey);
        return;
      }
      writeDraftNow(question, currentAnswerOf(question));
    },
    [clearDraftTimer, currentAnswerOf, writeDraftNow],
  );
  const flushAllDrafts = useCallback(() => {
    for (const question of [...dirtyDrafts.current]) flushDraft(question);
  }, [flushDraft]);
  const syncSeedTexts = useCallback(() => {
    setMeta((current) => {
      let changed = false;
      const next: Record<string, QuestionMeta> = { ...current };
      for (const [question, text] of Object.entries(textsRef.current)) {
        const existing = next[question] ?? emptyMeta;
        if (existing.seedText !== text) {
          next[question] = {
            ...existing,
            seedText: text,
            seedVersion: existing.seedVersion + 1,
          };
          changed = true;
        }
      }
      return changed ? next : current;
    });
  }, []);
  const scheduleDraftSave = useCallback(
    (question: string) => {
      clearDraftTimer(question);
      dirtyDrafts.current.add(question);
      const keptKey = `river-pilot:question:${latest.current.item.threadId}:${question}`;
      pendingDrafts.set(keptKey, { answer: currentAnswerOf(question), owner: draftOwner.current });
      draftTimers.current.set(
        question,
        setTimeout(() => {
          draftTimers.current.delete(question);
          const {
            item: currentItem,
            reply: currentReply,
            sending: currentSending,
          } = latest.current;
          const pending = pendingDrafts.get(keptKey);
          if (pending && pending.owner !== draftOwner.current) {
            dirtyDrafts.current.delete(question);
            return;
          }
          if (currentItem.state !== 'pending' || (currentReply && !currentSending)) {
            dirtyDrafts.current.delete(question);
            if (pending?.owner === draftOwner.current) pendingDrafts.delete(keptKey);
            return;
          }
          // Retain dirty status while a save is in flight so a failed save can still flush it.
          if (currentSending) return;
          writeDraftNow(question, currentAnswerOf(question));
        }, DRAFT_SAVE_DELAY_MS),
      );
    },
    [clearDraftTimer, currentAnswerOf, writeDraftNow],
  );
  const restoredTexts = useRef<string>(undefined);
  useLayoutEffect(() => {
    if (!refused || item.state !== 'pending' || restoredTexts.current === refused.id) return;
    restoredTexts.current = refused.id;
    for (const question of new Set([...dirtyDrafts.current, ...Object.keys(refused.answers)]))
      dropDraftSave(question);
    textsRef.current = Object.fromEntries(
      Object.entries(refused.answers).map(([question, answer]) => [question, answer.text]),
    );
  }, [refused, item.state, dropDraftSave]);
  // If another card's save failed and brought the form back, restore live text and flush dirty drafts.
  const wasReplying = useRef(Boolean(reply));
  useEffect(() => {
    if (wasReplying.current && !reply && item.state === 'pending') {
      syncSeedTexts();
      flushAllDrafts();
    }
    wasReplying.current = Boolean(reply);
  }, [reply, item.state, syncSeedTexts, flushAllDrafts]);
  // A refused answer's pictures come back with it, once, whichever card shows it.
  useEffect(() => {
    if (!refused || item.state !== 'pending') return;
    for (const [question, answer] of Object.entries(refused.answers))
      restoreAnswerPictures(
        refused.id,
        `river-pilot:question:${item.threadId}:${question}`,
        answer.attachments ?? [],
      );
  }, [refused, item.state, item.threadId]);
  // Its note comes back through the form's note store, once per refusal.
  useEffect(() => {
    if (refused && item.state === 'pending') restoreFormNote(item, refused.id, refused.note);
  }, [refused, item]);
  useEffect(() => {
    if (refused && item.state !== 'pending') void dismissAnswer(refused.id).catch(fail);
  }, [refused, item.state, fail]);
  useEffect(() => {
    if (item.state !== 'pending') {
      for (const question of questions) dropDraftSave(question.id);
      for (const question of [...dirtyDrafts.current]) dropDraftSave(question);
      settleAnswer(item.threadId, item.id);
    }
  }, [item.state, item.threadId, item.id, outgoing, questions, dropDraftSave]);
  // An answer left unsent for a question answered another way can never be sent. The
  // window lets go of it as it hears of the item; this covers one it only ever loaded.
  useEffect(() => forgetResolvedAnswer(item), [item]);
  useEffect(() => {
    window.addEventListener('pagehide', flushAllDrafts);
    return () => {
      window.removeEventListener('pagehide', flushAllDrafts);
      flushAllDrafts();
    };
  }, [flushAllDrafts]);
  /** Dismissed on this device ahead of the host's echo. */
  const [explained, setExplained] = useState(false);
  /** The key a question's unsent answer is kept under, which names its pictures and uploads too. */
  const kept = (question: string) => `river-pilot:question:${item.threadId}:${question}`;
  // An answer's pictures are held outside the card, which folds away and returns.
  useAnswerUploads();
  // A picture is an answer. Every card of a question shares its pictures, so one
  // added in another card takes the place of a skip chosen in this one.
  const unanswered = questions.findIndex((question) => {
    const state = meta[question.id] ?? emptyMeta;
    const pictures = answerPictures(kept(question.id));
    if (pictures.length > 0) return false;
    if (state.skipped) return false;
    if (state.selected.length > 0) return false;
    return !state.hasText;
  });
  const complete = questions.length > 0 && unanswered === -1;
  // Pictures are saved on the thread's host, so they are offered where the card
  // knows that host (its files are the thread's) and both this window's daemon,
  // which carries the answer, and that host take them.
  const ownFiles = useContext(FileThread) === item.threadId;
  const carried = useContext(DaemonCapabilities).includes(ANSWER_ATTACHMENTS);
  const taken = useOwnerSupports(host ?? undefined, ANSWER_ATTACHMENTS);
  const attachable = ownFiles && carried && taken;
  // An answer written where pictures were taken, shown where they are not: the
  // host would be refused the answer, so it is not sent until they are taken out.
  const stranded =
    ownFiles && !attachable && questions.some((each) => answerPictures(kept(each.id)).length > 0);
  const busy = questions.some((each) => answerUploads(kept(each.id)).uploading.length > 0);
  useEffect(() => {
    if (!autoFocus || sending || item.state !== 'pending') return;
    const card = form.current?.parentElement;
    const target = expanded ? answerControl(card) : card?.querySelector<HTMLElement>('summary');
    if (card && focusElsewhereInPane(card)) return;
    target?.focus({ preventScroll: true });
  }, [autoFocus, expanded, item.state, sending]);
  const onTextChange = useCallback(
    (question: string, text: string) => {
      textsRef.current[question] = text;
      const nextHasText = text.trim().length > 0;
      const current = latest.current.meta[question] ?? emptyMeta;
      if (current.hasText !== nextHasText || current.skipped) {
        const next: QuestionMeta = {
          ...current,
          skipped: undefined,
          hasText: nextHasText,
        };
        latest.current.meta = { ...latest.current.meta, [question]: next };
        setMeta((prev) => {
          const existing = prev[question] ?? emptyMeta;
          if (existing.hasText === nextHasText && !existing.skipped) return prev;
          return {
            ...prev,
            [question]: {
              ...existing,
              skipped: undefined,
              hasText: nextHasText,
            },
          };
        });
      }
      scheduleDraftSave(question);
    },
    [scheduleDraftSave],
  );
  const onSelectOption = useCallback(
    (question: string, option: string, multiple: boolean) => {
      const current = latest.current.meta[question] ?? emptyMeta;
      const selected = current.selected.includes(option)
        ? current.selected.filter((value) => value !== option)
        : multiple
          ? [...current.selected, option]
          : [option];
      const text = textsRef.current[question] ?? '';
      const next: QuestionMeta = {
        ...current,
        selected,
        skipped: undefined,
        hasText: text.trim().length > 0,
      };
      latest.current.meta = { ...latest.current.meta, [question]: next };
      setMeta((prev) => ({ ...prev, [question]: next }));
      writeDraftNow(question, { selected: [...selected], text });
    },
    [writeDraftNow],
  );
  const onToggleSkip = useCallback(
    (question: string) => {
      const { item: currentItem, meta: currentMeta } = latest.current;
      const keptKey = `river-pilot:question:${currentItem.threadId}:${question}`;
      const current = currentMeta[question] ?? emptyMeta;
      const wasSkipped = !!current.skipped && answerPictures(keptKey).length === 0;
      const nextSkipped = !wasSkipped;
      // A skip takes no pictures: those it holds go, and those still on their way are taken back.
      if (nextSkipped) {
        takeBackUploads(keptKey);
        setAnswerPictures(keptKey, []);
      }
      textsRef.current[question] = '';
      const next: QuestionMeta = {
        selected: noSelected,
        ...(nextSkipped ? { skipped: true } : {}),
        hasText: false,
        seedText: '',
        seedVersion: current.seedVersion + 1,
      };
      latest.current.meta = { ...currentMeta, [question]: next };
      setMeta((prev) => ({ ...prev, [question]: next }));
      writeDraftNow(
        question,
        nextSkipped ? { selected: [], text: '', skipped: true } : { selected: [], text: '' },
      );
    },
    [writeDraftNow],
  );
  const onRemovePicture = useCallback((question: string, picture: Attachment) => {
    const keptKey = `river-pilot:question:${latest.current.item.threadId}:${question}`;
    setAnswerPictures(
      keptKey,
      answerPictures(keptKey).filter((heldPicture) => heldPicture.path !== picture.path),
    );
  }, []);
  /** Saves `files` on the thread's host; each joins `question`'s answer as it lands, in order. */
  const onAttach = useCallback(
    (question: string, files: File[]) => {
      const { item: currentItem, meta: currentMeta, host: currentHost } = latest.current;
      const keptKey = `river-pilot:question:${currentItem.threadId}:${question}`;
      const pictures = files.filter((file) => ANSWER_PICTURES.includes(attachmentMediaType(file)));
      const current = currentMeta[question] ?? emptyMeta;
      const wasSkipped = !!current.skipped && answerPictures(keptKey).length === 0;
      // A picture is an answer: it takes the place of a skip.
      if (pictures.length && wasSkipped) {
        textsRef.current[question] = '';
        const next: QuestionMeta = {
          selected: noSelected,
          hasText: false,
          seedText: '',
          seedVersion: current.seedVersion + 1,
        };
        latest.current.meta = { ...currentMeta, [question]: next };
        setMeta((prev) => ({ ...prev, [question]: next }));
        writeDraftNow(question, { selected: [], text: '' });
      } else {
        // Flush any debounced text edit before `setAnswerPictures` migrates the draft key.
        flushDraft(question);
      }
      declineUpload(
        keptKey,
        pictures.length < files.length
          ? 'Only PNG, JPEG, GIF and WebP pictures can be added to an answer.'
          : '',
      );
      uploadPictures(keptKey, pictures, currentHost ?? undefined);
    },
    [flushDraft, writeDraftNow],
  );
  async function submit() {
    if (busy || stranded) return;
    if (!complete) {
      const field = form.current?.querySelectorAll('fieldset')[unanswered];
      field?.querySelector<HTMLElement>('.question-option, textarea')?.focus();
      return;
    }
    await send(
      Object.fromEntries(
        questions.map((question) => [
          question.id,
          withAttachments(currentAnswerOf(question.id), answerPictures(kept(question.id))),
        ]),
      ),
    );
  }
  async function send(answers: Record<string, Answer>) {
    if (submitting.current) return;
    submitting.current = true;
    // Flush dirty drafts and sync seedText before `saving` unmounts the inputs,
    // so a delayed failed save remounts with the live text and keeps the draft.
    flushAllDrafts();
    syncSeedTexts();
    // Send waits for every picture, so only Ignore finds one still on its way.
    for (const question of questions) takeBackUploads(kept(question.id));
    try {
      // A form's note goes with whichever reply is sent, Ignore included: what was
      // typed reaches the thread.
      // The note as it stands now, whichever card or the dock last changed it.
      const noted = formNoteToSend(item);
      const id = await actions.answer(
        item.threadId,
        item.id,
        answers,
        ...(noted === undefined ? [] : [noted]),
      );
      // A refusal can arrive before the save returns; it must not be undone: it has
      // brought the answer back to the form, and its pictures with it.
      const accepted = typeof id !== 'string' || !answerRefused(id);
      if (accepted) {
        setSubmitted(answers);
        setSubmittedNote(noted);
      }
      // The outbox holds the answer now, pictures and all.
      for (const question of questions) {
        dropDraftSave(question.id);
        dropAnswerDraft(kept(question.id), accepted);
        declineUpload(kept(question.id), '');
      }
      // The outbox holds the note now; one typed, cleared or brought back since stays.
      if (accepted) settleFormNote(item, noted);
      localStorage.removeItem(`${key}:collapsed`);
      localStorage.removeItem(`${key}:expanded`);
    } catch (error) {
      syncSeedTexts();
      flushAllDrafts();
      fail(error);
    } finally {
      submitting.current = false;
    }
  }
  function explain() {
    setExplained(true);
    actions.explain(item.threadId, explainPrompt(item)).catch((error: unknown) => {
      setExplained(false);
      fail(error);
    });
  }
  if (item.state !== 'pending' || reply)
    return (
      <AnsweredQuestion
        item={item}
        answers={item.state === 'pending' ? reply : undefined}
        note={
          item.state === 'pending' && reply ? (held ? outgoing?.note : submittedNote) : undefined
        }
        cwd={cwd}
        openDocument={openDocument}
        fail={fail}
      />
    );
  const body = (
    <form
      ref={form}
      onKeyDown={(event) => {
        if (
          imeKey(event.nativeEvent) ||
          sending ||
          !(event.target instanceof Node) ||
          !event.currentTarget.contains(event.target)
        )
          return;
        if (
          event.target instanceof Element &&
          event.target.closest('.markdown a, .markdown button, .markdown input')
        )
          return;
        // Enter on a skip control, or on a picture or the button that adds one,
        // activates that control, not the form.
        const skip =
          event.target instanceof Element
            ? event.target.closest<HTMLButtonElement>(
                '.question-skip, .question-skip-all, .question-explain, .question-attach, .tray button',
              )
            : null;
        if (skip) {
          if (event.key === 'Enter') {
            event.preventDefault();
            event.stopPropagation();
            if (!event.repeat) skip.click();
          }
          return;
        }
        const textarea = event.target instanceof HTMLTextAreaElement ? event.target : null;
        const shouldSend = textarea
          ? resolveMessageKey(keys, sendMode, textarea.value, event.nativeEvent) === 'send'
          : pressed(keys, 'send', event.nativeEvent) ||
            (sendMode !== 'enter' && isModEnter(event.nativeEvent));
        if (shouldSend) {
          event.preventDefault();
          event.stopPropagation();
          if (event.repeat) return;
          void submit();
        }
      }}
      onSubmit={(event) => {
        event.preventDefault();
        void submit();
      }}
    >
      {questions.map((question) => {
        const state = meta[question.id] ?? emptyMeta;
        const pictures = answerPictures(kept(question.id));
        const uploads = answerUploads(kept(question.id));
        const skipped = !!state.skipped && pictures.length === 0;
        const selected = state.skipped && pictures.length > 0 ? noSelected : state.selected;
        return (
          <QuestionFields
            key={question.id}
            question={question}
            at={item.at}
            cwd={cwd}
            openDocument={openDocument}
            selected={selected}
            skipped={skipped}
            seedText={state.seedText}
            seedVersion={state.seedVersion}
            sending={sending}
            expanded={expanded}
            skippable={questions.length > 1}
            inForm={!!asked}
            onTextChange={onTextChange}
            onTextBlur={flushDraft}
            onSelectOption={onSelectOption}
            onToggleSkip={onToggleSkip}
            pictures={pictures}
            onRemovePicture={onRemovePicture}
            onAttach={attachable ? onAttach : undefined}
            uploading={uploads.uploading}
            declined={uploads.declined}
            fail={fail}
          />
        );
      })}
      {asked && <FormNoteInput item={item} dir={direction} disabled={sending} />}
      {stranded && (
        <p className="question-attach-declined" role="alert">
          Pictures cannot be sent to this thread’s host right now. Take them out to send your answer
          without them.
        </p>
      )}
      {refused && (
        <p className="question-refused" role="alert">
          Not answered: {refused.error}
        </p>
      )}
      <div className="question-reply">
        <button
          className="primary"
          disabled={sending || !complete || busy || stranded}
          type="submit"
        >
          {sending ? 'Sending…' : 'Send'}
        </button>
        <button
          type="button"
          className="question-skip-all"
          disabled={sending}
          title="Tell the thread you are skipping this; it carries on and does not ask again"
          onClick={() =>
            ignoreDecisionClicked(
              () =>
                void send(
                  Object.fromEntries(
                    questions.map((question) => [
                      question.id,
                      { selected: [], text: '', skipped: true },
                    ]),
                  ),
                ),
            )
          }
        >
          Ignore
        </button>
        <button
          type="button"
          className="question-explain"
          disabled={sending || explained}
          title="Ask the thread for more context"
          onClick={() => {
            explain();
          }}
        >
          {explained ? 'Asked' : 'Explain'}
        </button>
      </div>
      <p className="question-key-hint">{questionKeyHintParts(keys, sendMode).join(' · ')}</p>
    </form>
  );
  return (
    <details
      className="question-card"
      data-question={item.id}
      aria-label="Agent question"
      open={expanded}
      onToggle={(event) => {
        const open = event.currentTarget.open;
        if (open === expanded) return;
        setChosen(open);
        try {
          localStorage.setItem(`${key}:${open ? 'expanded' : 'collapsed'}`, 'true');
          localStorage.removeItem(`${key}:${open ? 'collapsed' : 'expanded'}`);
        } catch (error) {
          fail(error);
        }
      }}
    >
      <summary
        className="question-heading"
        title={expanded ? 'Collapse question' : 'Expand question'}
      >
        {expanded && (
          <span>
            {asked ? withoutCitationMarkers(asked.title) : 'Input needed'}
            {questions.length > 1 ? ` · ${questions.length} questions` : ''}
          </span>
        )}
        <span className="question-preview">
          {expanded ? '' : withoutCitationMarkers(item.text)}
        </span>
        {item.request?.blocking !== false && <span className="question-paused">Blocking</span>}
        <svg className="chevron" viewBox="0 0 12 12" width="12" height="12" aria-hidden="true">
          <path
            d={expanded ? 'm3 4.5 3 3 3-3' : 'm3 7.5 3-3 3 3'}
            fill="none"
            stroke="currentColor"
            strokeWidth="1.4"
          />
        </svg>
      </summary>
      {body}
    </details>
  );
});

/**
 * A question once answered: the question, each choice and the free text,
 * in one compact card. `answers` is the user's submitted reply while the
 * host has not resolved the question yet; otherwise the item's own answers.
 */
function AnsweredQuestion({
  item,
  answers,
  note,
  cwd,
  openDocument,
  fail,
}: {
  item: Item;
  answers?: Record<string, Answer>;
  /** A form's note sent with `answers`; otherwise the item's own. */
  note?: string;
  /** Dismissed on this device; the host has not echoed it yet. */
  cwd?: string;
  openDocument?(path: string): void;
  fail(error: unknown): void;
}) {
  const references = useContext(ThreadRepositories);
  const dir = chatDir(useContext(ChatTextDirection));
  const questions = item.request?.questions ?? noQuestions;
  const answerOf = (question: Question) => answers?.[question.id] ?? question.answer;
  const skipped = questions.every((question) => answerOf(question)?.skipped);
  const notAnswered = item.request?.dismissed;
  const asked = item.request?.form;
  const formNote = answers ? note : asked?.note;
  return (
    <section className="question-answered" aria-label="Answered question">
      <p className="question-heading">
        {notAnswered ? 'Not answered' : skipped ? 'Skipped' : 'Answered'}
        {asked && <> · {withoutCitationMarkers(asked.title)}</>}
        {item.from && <> by thread {item.from} on your behalf</>}
      </p>
      {item.request?.skipReason && (
        <p className="question-skip-reason">{item.request.skipReason}</p>
      )}
      {questions.map((question) => {
        const answer = answerOf(question);
        const value = answer?.skipped
          ? 'Skipped'
          : [...(answer?.selected ?? []).map(withoutCitationMarkers), answer?.text ?? '']
              .filter((part) => part.trim())
              .join(' · ');
        return (
          <div key={question.id} className="question-answered-row">
            <div
              className="markdown question-answered-question"
              dir={dir}
              onCopy={copyRichSelection}
            >
              <Markdown
                text={withoutCitationMarkers(question.question)}
                at={item.at}
                cwd={cwd}
                {...references}
                openDocument={openDocument}
              />
            </div>
            {value && (
              <p className="question-answered-value" dir={dir}>
                {value}
              </p>
            )}
            <MessageAttachments attachments={answer?.attachments ?? []} fail={fail} />
          </div>
        );
      })}
      {formNote && (
        <p className="question-answered-note" dir={dir}>
          <strong>Note:</strong> {formNote}
        </p>
      )}
    </section>
  );
}

/** A radio for a single-answer question, a checkbox for a multi-select one. */
function ChoiceMark({ multiple, checked }: { multiple: boolean; checked: boolean }) {
  return (
    <svg className="question-option-mark" viewBox="0 0 16 16" aria-hidden="true">
      {multiple ? (
        <>
          <rect x="1.25" y="1.25" width="13.5" height="13.5" rx="3" />
          {checked && <path d="m4.6 8.3 2.3 2.3 4.6-4.9" />}
        </>
      ) : (
        <>
          <circle cx="8" cy="8" r="6.75" />
          {checked && <circle className="question-option-dot" cx="8" cy="8" r="3.25" />}
        </>
      )}
    </svg>
  );
}

/**
 * One form's note box: subscribes to `formNotes` locally so typing a note
 * never re-renders the enclosing `QuestionCard` or its Markdown/options.
 */
const FormNoteInput = memo(function FormNoteInput({
  item,
  dir,
  disabled,
}: {
  item: Item;
  dir: 'ltr' | 'rtl' | 'auto' | undefined;
  disabled: boolean;
}) {
  const note = useFormNote(item);
  const keys = useContext(KeyConfig);
  const sendMode = sendMessageMode.use();
  return (
    <label className="question-note">
      <span>Note for the whole form (optional)</span>
      <textarea
        dir={dir}
        value={note}
        rows={2}
        disabled={disabled}
        placeholder="Anything that applies to every answer…"
        onChange={(event) => setFormNote(item, event.target.value)}
        onKeyDown={(event) => {
          if (!imeKey(event.nativeEvent))
            newline(event, keys, sendMode, (text) => setFormNote(item, text));
        }}
      />
    </label>
  );
});

const QuestionPrompt = memo(function QuestionPrompt({
  id,
  question,
  at,
  cwd,
  openDocument,
  dir,
}: {
  id: string;
  question: string;
  at?: string;
  cwd?: string;
  openDocument?(path: string): void;
  dir: 'ltr' | 'rtl' | 'auto' | undefined;
}) {
  const references = useContext(ThreadRepositories);
  const text = useMemo(() => withoutCitationMarkers(question), [question]);
  return (
    <div id={id} className="question-prompt markdown" dir={dir} onCopy={copyRichSelection}>
      <Markdown text={text} at={at} cwd={cwd} {...references} openDocument={openDocument} />
    </div>
  );
});

const QuestionAttachments = memo(function QuestionAttachments({
  questionId,
  pictures,
  uploading,
  sending,
  onRemovePicture,
  fail,
}: {
  questionId: string;
  pictures: readonly Attachment[];
  uploading: readonly Upload[];
  sending: boolean;
  onRemovePicture(questionId: string, picture: Attachment): void;
  fail(error: unknown): void;
}) {
  const remove = useCallback(
    (picture: Attachment) => onRemovePicture(questionId, picture),
    [onRemovePicture, questionId],
  );
  return (
    <ComposerAttachments
      attachments={pictures}
      uploading={uploading}
      locked={sending}
      remove={remove}
      fail={fail}
    />
  );
});

/**
 * Isolated answer textarea: owns live text state and skips `fitTextHeight`'s
 * off-flow mirror reflow on keystrokes that cannot change the box's height
 * (same-line typing, single-line edits at min-height, or typing past max-height).
 */
const QuestionAnswerInput = memo(function QuestionAnswerInput({
  questionId,
  hasOptions,
  dir,
  expanded,
  seedText,
  seedVersion,
  onTextChange,
  onTextBlur,
  onAttach,
  onEscapeToOption,
}: {
  questionId: string;
  hasOptions: boolean;
  dir: 'ltr' | 'rtl' | 'auto' | undefined;
  expanded: boolean;
  seedText: string;
  seedVersion: number;
  onTextChange(questionId: string, text: string): void;
  onTextBlur(questionId: string): void;
  onAttach?(questionId: string, files: File[]): void;
  onEscapeToOption(): void;
}) {
  const keys = useContext(KeyConfig);
  const sendMode = sendMessageMode.use();
  const fontSize = useContext(ChatFontSize);
  const input = useRef<HTMLTextAreaElement>(null);
  const [text, setText] = useState(seedText);
  const [seenVersion, setSeenVersion] = useState(seedVersion);
  if (seedVersion !== seenVersion) {
    setSeenVersion(seedVersion);
    setText(seedText);
  }
  const previous = useRef<{ text: string; expanded: boolean; fontSize: number } | undefined>(
    undefined,
  );
  const baseHeight = useRef(0);
  const fitState = useRef({ atMin: false, atMax: false });
  useLayoutEffect(() => {
    const element = input.current;
    if (!expanded || !element) {
      previous.current = { text, expanded, fontSize };
      return;
    }
    const prev = previous.current;
    previous.current = { text, expanded, fontSize };
    if (prev && prev.fontSize !== fontSize) baseHeight.current = 0;
    if (prev && prev.expanded && prev.fontSize === fontSize && element.clientHeight > 0) {
      const fits = element.scrollHeight <= element.clientHeight;
      const appended = text.length > prev.text.length && text.startsWith(prev.text);
      if (fits && element.style.height && (appended || fitState.current.atMin)) return;
      if (!fits && fitState.current.atMax) return;
    }
    fitTextHeight(element, 2);
    if (element.clientHeight > 0) {
      const fitted = parseFloat(element.style.height) || 0;
      const style = getComputedStyle(element);
      const maxH = parseFloat(style.maxHeight);
      const minH = parseFloat(style.minHeight) || 0;
      if (!text && fitted > 0) baseHeight.current = fitted;
      fitState.current = {
        atMin: fitted > 0 && fitted <= Math.max(minH, baseHeight.current),
        atMax: Number.isFinite(maxH) && fitted >= maxH,
      };
    }
  }, [text, expanded, fontSize]);
  const write = (next: string) => {
    setText(next);
    onTextChange(questionId, next);
  };
  return (
    <textarea
      ref={input}
      dir={dir}
      aria-label="Your answer"
      placeholder={hasOptions ? 'Answer or details…' : 'Your answer…'}
      value={text}
      rows={1}
      onChange={(event) => write(event.target.value)}
      onBlur={() => onTextBlur(questionId)}
      onPaste={(event) => {
        const files = [...event.clipboardData.files];
        if (!onAttach || !files.length) return;
        event.preventDefault();
        onAttach(questionId, files);
      }}
      onKeyDown={(event) => {
        if (imeKey(event.nativeEvent)) return;
        newline(event, keys, sendMode, write);
        if (event.key === 'Escape' && hasOptions) {
          event.preventDefault();
          event.stopPropagation();
          onEscapeToOption();
        }
      }}
    />
  );
});

const QuestionFields = memo(function QuestionFields({
  question,
  at,
  cwd,
  openDocument,
  selected,
  skipped,
  seedText,
  seedVersion,
  sending,
  expanded,
  skippable,
  inForm,
  onTextChange,
  onTextBlur,
  onSelectOption,
  onToggleSkip,
  pictures,
  onRemovePicture,
  onAttach,
  uploading,
  declined,
  fail,
}: {
  question: Question;
  /** When the question was asked. */
  at?: string;
  cwd?: string;
  openDocument?(path: string): void;
  selected: readonly string[];
  skipped: boolean;
  seedText: string;
  seedVersion: number;
  sending: boolean;
  expanded: boolean;
  skippable: boolean;
  /** One of a form's questions, whose own recommendation no card line shows. */
  inForm: boolean;
  onTextChange(questionId: string, text: string): void;
  onTextBlur(questionId: string): void;
  onSelectOption(questionId: string, option: string, multiple: boolean): void;
  onToggleSkip(questionId: string): void;
  /** The pictures the answer will carry. */
  pictures: readonly Attachment[];
  onRemovePicture(questionId: string, picture: Attachment): void;
  /** Adds pictures to the answer; absent where the thread's host takes none. */
  onAttach?(questionId: string, files: File[]): void;
  /** Pictures on their way to the host. */
  uploading: readonly Upload[];
  /** Why the last file given was not added. */
  declined?: string;
  fail(error: unknown): void;
}) {
  const dir = chatDir(useContext(ChatTextDirection));
  const contextRecommended = useContext(Recommendation);
  const recommended = useMemo(
    () =>
      new Set(
        (contextRecommended?.length ? contextRecommended : recommendedOptions(question)).map(
          withoutCitationMarkers,
        ),
      ),
    [contextRecommended, question],
  );
  const picker = useRef<HTMLInputElement>(null);
  const fieldset = useRef<HTMLFieldSetElement>(null);
  const promptId = useId();
  const focusFirstOption = useCallback(() => {
    fieldset.current?.querySelector<HTMLButtonElement>('.question-option')?.focus();
  }, []);
  return (
    <fieldset
      ref={fieldset}
      aria-labelledby={promptId}
      disabled={sending}
      onKeyDown={(event) => {
        if (
          sending ||
          imeKey(event.nativeEvent) ||
          !(event.target instanceof Node) ||
          !event.currentTarget.contains(event.target) ||
          event.target instanceof HTMLTextAreaElement ||
          (event.target instanceof Element &&
            event.target.closest('.markdown a, .markdown button, .markdown input')) ||
          event.metaKey ||
          event.ctrlKey ||
          event.altKey ||
          event.repeat
        )
          return;
        const index = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ'.indexOf(event.key.toUpperCase());
        const option = event.key.length === 1 && index >= 0 ? question.options?.[index] : undefined;
        if (option === undefined) return;
        event.preventDefault();
        event.stopPropagation();
        onSelectOption(question.id, option, !!question.multiple);
        fieldset.current?.querySelectorAll<HTMLButtonElement>('.question-option')[index]?.focus();
      }}
    >
      <QuestionPrompt
        id={promptId}
        question={question.question}
        at={at}
        cwd={cwd}
        openDocument={openDocument}
        dir={dir}
      />
      {inForm && !question.options?.length && recommended.size > 0 && (
        <p className="question-recommendation">
          <strong>Recommended:</strong>{' '}
          {recommendedOptions(question).map(withoutCitationMarkers).join(', ')}
        </p>
      )}
      {!!question.options?.length && (
        <p className="question-selection-hint">
          {question.multiple ? 'Select all that apply' : 'Choose one'}
          {question.multiple && selected.length > 0 && (
            <span className="question-selection-count">
              {' · '}
              {selected.length} selected
            </span>
          )}
        </p>
      )}
      <div className="question-options">
        {question.options?.map((option, index) => {
          const checked = selected.includes(option);
          const cleanOption = withoutCitationMarkers(option);
          const isRecommended = recommended.has(cleanOption);
          return (
            <button
              key={option}
              type="button"
              className="question-option"
              aria-pressed={checked}
              data-recommended={isRecommended || undefined}
              onClick={() => {
                onSelectOption(question.id, option, !!question.multiple);
              }}
            >
              <ChoiceMark multiple={!!question.multiple} checked={checked} />
              <span className="markdown" dir={dir}>
                <MarkdownLabel text={cleanOption} />
              </span>
              {isRecommended && <span className="question-option-recommended">Recommended</span>}
              <kbd className="question-option-key">
                {'ABCDEFGHIJKLMNOPQRSTUVWXYZ'[index] ?? index + 1}
              </kbd>
            </button>
          );
        })}
        {skippable && (
          <button
            type="button"
            className="question-skip"
            aria-pressed={skipped}
            onClick={() => {
              onToggleSkip(question.id);
            }}
          >
            <span>Skip this question</span>
          </button>
        )}
      </div>
      <div className="question-reply">
        <QuestionAnswerInput
          questionId={question.id}
          hasOptions={!!question.options?.length}
          dir={dir}
          expanded={expanded}
          seedText={seedText}
          seedVersion={seedVersion}
          onTextChange={onTextChange}
          onTextBlur={onTextBlur}
          onAttach={onAttach}
          onEscapeToOption={focusFirstOption}
        />
        {onAttach && (
          <>
            <input
              ref={picker}
              type="file"
              accept={ANSWER_PICTURES.join(',')}
              multiple
              hidden
              onChange={(event) => {
                const files = Array.from(event.currentTarget.files ?? []);
                event.currentTarget.value = '';
                if (files.length) onAttach(question.id, files);
              }}
            />
            <button
              type="button"
              className="question-attach"
              aria-label="Add pictures to your answer"
              title="Add pictures"
              onClick={() => {
                picker.current?.click();
              }}
            >
              <svg viewBox="0 0 24 24" width="14" height="14" aria-hidden="true">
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
          </>
        )}
      </div>
      <QuestionAttachments
        questionId={question.id}
        pictures={pictures}
        uploading={uploading}
        sending={sending}
        onRemovePicture={onRemovePicture}
        fail={fail}
      />
      {declined && (
        <p className="question-attach-declined" role="alert">
          {declined}
        </p>
      )}
    </fieldset>
  );
});
