import { invoke } from '@tauri-apps/api/core';
import { useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import { isPicture } from './attachmentPreviews';
import { attachmentLinks, sameContent } from './attachmentReferences';
import { cachedComposerDraft, type ComposerDraft } from './composerDrafts';
import { submittingNow } from './outbox';
import { storedPreference } from './storedPreference';
import type { Item, Thread } from './types';
import { interruptedSince, messageOf } from './userMessage';

export const suggestMyNextMessage = storedPreference('river-pilot-suggest-next-message', (saved) =>
  saved === 'off' ? 'off' : 'on',
);

export const showInlineTabStatus = storedPreference(
  'river-pilot-debug-inline-tab-status',
  (saved) => (saved === 'on' ? 'on' : 'off'),
);

export interface DraftSuggestionDebugState {
  threadId: string;
  replyId?: string;
  replySeq?: number;
  enabled: boolean;
  phase: 'disabled' | 'blocked' | 'generating' | 'ready' | 'none' | 'timeout' | 'accepted';
  reason?: string;
  completionModel?: string;
  draftState: 'ready' | 'uploading' | 'occupied';
  previewText?: string;
  startedAt?: number;
  latencyMs?: number;
  updatedAt: number;
}

const debugStates = new Map<string, DraftSuggestionDebugState>();
const debugListeners = new Set<() => void>();

function publishDebugState(next: DraftSuggestionDebugState) {
  const prev = debugStates.get(next.threadId);
  if (
    prev &&
    prev.replyId === next.replyId &&
    prev.replySeq === next.replySeq &&
    prev.enabled === next.enabled &&
    prev.phase === next.phase &&
    prev.reason === next.reason &&
    prev.completionModel === next.completionModel &&
    prev.draftState === next.draftState &&
    prev.previewText === next.previewText &&
    prev.latencyMs === next.latencyMs
  )
    return;
  debugStates.set(next.threadId, next);
  if (debugStates.size > 64) {
    const oldest = debugStates.keys().next().value;
    if (oldest !== undefined) debugStates.delete(oldest);
  }
  for (const listener of debugListeners) listener();
}

const subscribeDebug = (listener: () => void) => {
  debugListeners.add(listener);
  return () => debugListeners.delete(listener);
};

const subscribeNoop = () => () => {};

export function useDraftSuggestionDebug(threadId?: string): DraftSuggestionDebugState | undefined {
  return useSyncExternalStore(threadId ? subscribeDebug : subscribeNoop, () =>
    threadId ? debugStates.get(threadId) : undefined,
  );
}

export function clearDraftSuggestionDebug() {
  debugStates.clear();
  for (const listener of debugListeners) listener();
}

type Reply = { id: string; seq: number };

function isTrailingCompletedMeta(item: Item): boolean {
  if (item.state !== 'complete') return false;
  if (item.kind === 'tool' || item.kind === 'reasoning') return true;
  return item.kind === 'assistant' && !item.text.trim() && !item.reply && !item.notification;
}

function isAssistantReplyBase(item: Item | undefined): item is Item & { seq: number } {
  return !!(
    item &&
    item.kind === 'assistant' &&
    !item.to &&
    item.display !== 'background' &&
    item.state === 'complete' &&
    item.seq &&
    item.text.trim()
  );
}

/** A reply must still be the end of a human turn, not a partial answer, peer message, or tick. */
export function suggestionReply(
  items: readonly Item[],
  hasEarlier: boolean,
  backgroundWork = false,
): Reply | undefined {
  // Trailing completed bookkeeping tools, reasoning, or silent empty assistant items
  // do not supersede the assistant's final human-facing message.
  let index = items.length - 1;
  while (index >= 0 && isTrailingCompletedMeta(items[index])) {
    index -= 1;
  }
  let last = items[index];
  if (backgroundWork && last?.kind === 'tool') {
    // Background tools launched after an explicit reply or notify_user handoff (e.g. watch_pr)
    // do not supersede that handoff, while plain pre-tool narration never qualifies.
    while (index >= 0 && (items[index].kind === 'tool' || isTrailingCompletedMeta(items[index]))) {
      index -= 1;
    }
    last = items[index];
    if (!isAssistantReplyBase(last) || (!last.reply && !last.notification)) return;
  } else if (
    !isAssistantReplyBase(last) ||
    (!backgroundWork && !last.reply && !last.notification)
  ) {
    return;
  }
  const reply = { id: last.id, seq: last.seq };
  let user: Item | undefined;
  for (let i = index - 1; i >= 0; i -= 1) {
    const candidate = items[i];
    if (candidate.kind !== 'user') continue;
    // An interrupted-turn recovery notice resumes an earlier turn; keep walking back to its origin.
    if (!candidate.scheduled && !candidate.from && interruptedSince(candidate)) continue;
    user = candidate;
    break;
  }
  // A tool-heavy turn can push its prompt off the latest page. The host checks the
  // original request and caller by ID before contacting the provider.
  if (!user) return hasEarlier ? reply : undefined;
  if (user.scheduled || user.from) return;
  const message = messageOf(user);
  if (message.type === 'text') return reply;
  // Allow human answers (selected options, free-text answers, mixed, or skips). The host
  // validates the resolved question by ID and never sends decision-card Q&A text to the model.
  if (
    message.type === 'answer' &&
    !message.from &&
    message.questions.length > 0 &&
    message.questions.every(({ answer }) =>
      answer
        ? answer.skipped
          ? !answer.selected.length && !answer.text
          : answer.selected.length > 0 || !!answer.text
        : false,
    )
  )
    return reply;
}

function failedPrOnlyNudge(nudge: Thread['nudge']): boolean {
  const task = nudge?.task;
  return !!task && task.split(' / ').every((part) => /^PR #\d+: checks failed$/.test(part));
}

/** Thread is not actively sampling, but still has background tools or delegated children running. */
export function backgroundWorkWaiting(thread: Thread): boolean {
  return (
    (thread.status === 'running' &&
      !!thread.waitingOnTools &&
      (thread.runningTools?.length ?? 0) > 0) ||
    (thread.status === 'delegating' &&
      !thread.waitingOnTools &&
      !(thread.runningTools?.length ?? 0))
  );
}

export function idleBlockReason(thread: Thread): string | undefined {
  const backgroundWork = backgroundWorkWaiting(thread);
  if (thread.status !== 'idle' && !backgroundWork) return `thread_${thread.status}`;
  if (thread.placement === 'retired') return 'retired';
  if (thread.deleted) return 'deleted';
  if (thread.movedTo) return 'moved';
  if (thread.setup) return 'setup_in_progress';
  if (thread.retry) return 'retrying';
  if (thread.peerOnly) return 'peer_only';
  if (thread.reminder) return 'has_reminder';
  if (thread.published) return 'published';
  if (thread.stoppedByAll) return 'stopped';
  if (thread.compacting) return 'compacting';
  if (!backgroundWork && (thread.waitingOnTools || thread.runningTools?.length))
    return 'running_tools';
  if (thread.sleep && !(thread.persistent && thread.sleep.tick && !thread.sleep.pending))
    return 'sleeping';
  if (
    thread.nudge &&
    (thread.status === 'idle' || !!thread.nudge.task) &&
    !failedPrOnlyNudge(thread.nudge)
  )
    return 'unfinished_nudge';
  if (thread.dreaming) return 'dreaming';
  if (thread.queuePaused) return 'queue_paused';
  return undefined;
}

export function idleForSuggestion(thread: Thread) {
  return !idleBlockReason(thread);
}

const observeVisibility = (changed: () => void) => {
  document.addEventListener('visibilitychange', changed);
  return () => document.removeEventListener('visibilitychange', changed);
};
const visible = () => document.visibilityState === 'visible';

// The host cuts off inference at eight seconds; allow its IPC reply to arrive.
// The window waits nine seconds. Confirmed by the maintainer, Nov 30, 2026.
export const SUGGESTION_WAIT_MS = 9_000;

type Context = {
  threadId: string;
  replyId: string;
  replySeq: number;
  completionModel: string | undefined;
  backgroundWork: boolean;
};
type Ticket = { context: Context; draft: ComposerDraft };
type Settled = {
  context: Context;
  text: string | null;
  reason?: string;
  latencyMs?: number;
};
function unchanged({ context, draft }: Ticket) {
  return (
    visible() &&
    cachedComposerDraft(context.threadId) === draft &&
    !submittingNow(context.threadId) &&
    suggestMyNextMessage.get() === 'on'
  );
}

// Image chips can accompany a suggested prompt. Wait for an upload to settle
// before offering Tab, and leave any text the user wrote alone.
function suggestionDraftState({ text, attachments }: ComposerDraft) {
  if (attachments.some((file) => !isPicture(file.mediaType))) return 'occupied';
  if (!text) return 'ready';
  const links = attachmentLinks(text);
  if (!links.length) return 'occupied';
  let end = 0;
  let waiting = false;
  for (const link of links) {
    if (text.slice(end, link.start).trim()) return 'occupied';
    end = link.end;
    if (!attachments.some((file) => sameContent(file.path, link.target))) waiting = true;
  }
  if (text.slice(end).trim()) return 'occupied';
  return waiting ? 'uploading' : 'ready';
}

export function useDraftSuggestion(
  threadId: string,
  reply: Reply | undefined,
  completionModel: string | undefined,
  eligible: boolean,
  paneVisible: boolean,
  draft: ComposerDraft,
  composerBusy = false,
  blockReason?: string,
  backgroundWork = false,
) {
  const replyId = reply?.id;
  const replySeq = reply?.seq;
  const shown = useSyncExternalStore(observeVisibility, visible);
  const enabled = suggestMyNextMessage.use() === 'on';
  const state = useMemo(() => suggestionDraftState(draft), [draft]);
  // A new selection, a new visit, or settling from background work to idle revalidates
  // with the host. Older and remote hosts select their own model; an explicitly empty
  // local setting has no preview.
  const context = useMemo(
    () =>
      enabled &&
      eligible &&
      paneVisible &&
      shown &&
      completionModel !== '' &&
      replyId !== undefined &&
      replySeq !== undefined
        ? { threadId, replyId, replySeq, completionModel, backgroundWork }
        : null,
    [
      enabled,
      threadId,
      replyId,
      replySeq,
      completionModel,
      backgroundWork,
      eligible,
      paneVisible,
      shown,
    ],
  );
  const ticket = useMemo(
    () => (context && state === 'ready' && !composerBusy ? { context, draft } : null),
    [context, state, draft, composerBusy],
  );
  const live = useRef<Ticket | null>(null);
  const settled = useRef<Settled | null>(null);
  const acceptedFor = useRef<Context | null>(null);
  const [preview, setPreview] = useState<{
    context: Context;
    text: string;
  } | null>(null);
  useLayoutEffect(() => {
    const base = {
      threadId,
      replyId,
      replySeq,
      enabled,
      completionModel,
      draftState: state,
      updatedAt: Date.now(),
    } as const;
    if (!enabled) {
      publishDebugState({ ...base, phase: 'disabled', reason: 'tab_completion_off' });
      return;
    }
    if (completionModel === '') {
      publishDebugState({ ...base, phase: 'disabled', reason: 'no_model_configured' });
      return;
    }
    if (replyId === undefined || replySeq === undefined) {
      publishDebugState({ ...base, phase: 'blocked', reason: blockReason ?? 'no_eligible_reply' });
      return;
    }
    if (state === 'occupied') {
      const accepted = context !== null && acceptedFor.current === context;
      const previewText =
        accepted && settled.current?.context === context
          ? (settled.current.text ?? undefined)
          : undefined;
      publishDebugState({
        ...base,
        phase: accepted ? 'accepted' : 'blocked',
        reason: accepted ? 'accepted_into_draft' : 'draft_occupied',
        previewText,
      });
      return;
    }
    if (state === 'uploading') {
      publishDebugState({ ...base, phase: 'blocked', reason: 'attachment_uploading' });
      return;
    }
    acceptedFor.current = null;
    if (!ticket) {
      const reason = !eligible
        ? (blockReason ?? 'not_eligible')
        : composerBusy
          ? (blockReason ?? 'composer_busy')
          : !shown
            ? 'window_hidden'
            : !paneVisible
              ? (blockReason ?? 'pane_not_ready')
              : 'not_eligible';
      publishDebugState({ ...base, phase: 'blocked', reason });
      return;
    }
    live.current = ticket;
    const cached = settled.current?.context === ticket.context ? settled.current : null;
    if (cached) {
      publishDebugState({
        ...base,
        phase: cached.text ? 'ready' : 'none',
        reason: cached.reason,
        previewText: cached.text ?? undefined,
        latencyMs: cached.latencyMs,
      });
      return () => {
        live.current = null;
      };
    }
    let active = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    // Defer IPC until after the commit; Strict Mode's probe unmount gets no request.
    queueMicrotask(() => {
      if (!active || live.current !== ticket || !unchanged(ticket)) return;
      const start = performance.now();
      const startedAt = Date.now();
      publishDebugState({ ...base, phase: 'generating', startedAt, updatedAt: startedAt });
      timer = setTimeout(() => {
        if (live.current !== ticket) return;
        live.current = null;
        publishDebugState({
          ...base,
          phase: 'timeout',
          reason: 'desktop_timeout',
          startedAt,
          latencyMs: SUGGESTION_WAIT_MS,
          updatedAt: Date.now(),
        });
      }, SUGGESTION_WAIT_MS);
      const finish = (text: string | null) => {
        clearTimeout(timer);
        if (live.current !== ticket || !unchanged(ticket)) return;
        const elapsed = performance.now() - start;
        const latencyMs = Math.round(elapsed);
        if (elapsed >= SUGGESTION_WAIT_MS) {
          live.current = null;
          publishDebugState({
            ...base,
            phase: 'timeout',
            reason: 'desktop_timeout',
            startedAt,
            latencyMs,
            updatedAt: Date.now(),
          });
          return;
        }
        // Linked hosts can still return the old review-question or serialized-card format.
        const prompt = typeof text === 'string' ? text.trim() : '';
        const show = prompt && !/^[{["`¿]|[?？؟]$/u.test(prompt);
        const reason = show ? undefined : prompt ? 'filtered_output' : 'host_returned_none';
        const previewText = show ? prompt : null;
        settled.current = { context: ticket.context, text: previewText, reason, latencyMs };
        publishDebugState({
          ...base,
          phase: show ? 'ready' : 'none',
          reason,
          previewText: previewText ?? undefined,
          startedAt,
          latencyMs,
          updatedAt: Date.now(),
        });
        if (show) setPreview({ context: ticket.context, text: prompt });
      };
      void invoke<string | null>('suggest_next_message', {
        threadId,
        replySeq: ticket.context.replySeq,
      }).then(finish, () => finish(null));
    });
    return () => {
      active = false;
      live.current = null;
      clearTimeout(timer);
    };
  }, [
    threadId,
    replyId,
    replySeq,
    enabled,
    completionModel,
    state,
    eligible,
    paneVisible,
    shown,
    composerBusy,
    blockReason,
    context,
    ticket,
  ]);

  const text = preview && ticket && preview.context === ticket.context ? preview.text : null;
  function accept(insert: (text: string) => boolean) {
    if (!text || !ticket || live.current !== ticket || !unchanged(ticket) || !insert(text))
      return false;
    acceptedFor.current = ticket.context;
    publishDebugState({
      threadId,
      replyId: ticket.context.replyId,
      replySeq: ticket.context.replySeq,
      enabled,
      phase: 'accepted',
      reason: 'accepted_into_draft',
      completionModel,
      draftState: state,
      previewText: text,
      updatedAt: Date.now(),
    });
    live.current = null;
    return true;
  }
  return { text, accept };
}
