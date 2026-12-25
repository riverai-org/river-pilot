import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { useMemo, useSyncExternalStore } from 'react';
import { backend } from './api';
import { launchCommitted } from './compose';
import { Cancelled, confirmed, hostInvoke } from './provisional';
import {
  checkFirstRoute,
  clearFirstRoute,
  currentComposeHosts,
  showsComposeHost,
} from './composerDrafts';
import { subscribeHosts } from './hosts';
import { report } from './report';
import {
  emptyDelivered,
  reduceDelivered,
  type DeliveredEvent,
  type DeliveredState,
  type Settling,
} from './deliveredState';
import { rowsStore } from './rows';
import type { TranscriptCache } from './transcripts';
import { subscribeTurnReads, turnsFirstReadPending } from './useTurns';
import type {
  Answer,
  Attachment,
  Item,
  PageReply,
  QueuedMessage,
  RuntimeEvent,
  Skill,
} from './types';

export type Delivery = 'queue' | 'steer' | 'now';

/**
 * Where a sent message stands until the host's transcript or queue shows
 * it. `saving`: on its way into the durable outbox; `waiting`: in the
 * outbox for its turn; `delivering`: handed to the host; `delivered`: the
 * host committed it; `failed`: not delivered, waiting for Retry.
 */
export type SendState = 'saving' | 'waiting' | 'delivering' | 'delivered' | 'failed';

export interface PendingSend {
  item: Item;
  state: SendState;
  delivery: Delivery;
  error?: string;
  /** Failed without the host's answer: it may have arrived, so it is never shown as not sent. */
  unconfirmed?: boolean;
}

/** An outbox entry as the compose store reports it. */
export interface StoredSend {
  id: string;
  host: string;
  threadId: string;
  prompt: string;
  skills: Skill[];
  attachments: Attachment[];
  delivery: Delivery;
  createdAt: string;
  failed?: string;
  unconfirmed?: boolean;
  state: 'waiting' | 'delivering' | 'failed';
  page?: PageReply;
}

/** An answer in the outbox: the host has not acknowledged it yet. */
export interface StoredAnswer {
  id: string;
  host: string;
  threadId: string;
  question: string;
  answers: Record<string, Answer>;
  /** The note for the whole form, when the question was asked as one. */
  note?: string;
  createdAt: string;
  /** Why the host refused it; it waits for a resubmission or a dismissal. */
  failed?: string;
}

/**
 * Where an answer stands until the host resolves its question. `saving`:
 * on its way into the durable outbox; `waiting`: in the outbox, handed to
 * the host until it answers; `refused`: the host refused it, and it stays
 * in the outbox until the question is submitted again or it is dismissed.
 */
export type AnswerState =
  | { state: 'saving' | 'waiting'; answers: Record<string, Answer>; note?: string }
  | {
      state: 'refused';
      id: string;
      error: string;
      answers: Record<string, Answer>;
      note?: string;
    };

type ComposeEvent =
  | { kind: 'outbox'; pending: StoredSend[]; answers?: StoredAnswer[] }
  | { kind: 'delivered'; id: string; threadId: string };

/**
 * How long a delivered message stays shown if the host never lists it. The
 * host's frames normally take it over first, however far they lag its answer.
 * For an owner that says where its messages stand (`request_outcomes`), this
 * long after delivery the window asks it instead, and asks again while the
 * message waits in its queue.
 */
const DELIVERED_GRACE_MS = 120_000;

export type { Settling } from './deliveredState';
let settlingOf: (threadId: string) => Settling = () => 'legacy';

/** The daemon capability `signal` settling takes, on this window's daemon and the thread's owner. */
export const REQUEST_OUTCOMES = 'request_outcomes';

/**
 * Sets how the window tells how a thread's delivered messages settle, and
 * reports it for every thread with one: what the window's daemon runs may
 * have changed.
 */
export function followOutcomes(settling: (threadId: string) => Settling) {
  settlingOf = settling;
  for (const thread of threadsDelivered()) reportSettling(thread);
}

/**
 * Reports how thread `thread`'s owner and this window's daemon settle its
 * messages now (`DeliveredEvent` `capability`), and returns it: `undefined`
 * while the window cannot tell, which keeps the last known.
 */
function reportSettling(thread: string): Settling {
  const now = settlingOf(thread);
  dispatch({ kind: 'capability', threadId: thread, settling: now });
  return now;
}

/** What the window knows of the messages it delivered: written only through `dispatch`. */
let deliveredState: DeliveredState = emptyDelivered;

type ObservedTranscripts = Pick<TranscriptCache, 'get' | 'observe'>;
const transcriptCaches = new Map<ObservedTranscripts, { count: number; stop: () => void }>();
const deferredReceived = new Map<string, Set<string>>();

/**
 * Whether any registered transcript cache has started reading `threadId`'s
 * first page and has not landed it yet, or keeps rows back until a page after
 * a dropped link (`transcripts.ts` buffers incoming item rows until that page
 * resolves, so settling `deliveredState` early would hide the only visible
 * copy of a message sent meanwhile), or its first whole read of rows has not
 * landed (`useTurns`), behind which a thread shown from its rows hides its items.
 */
function buffersRows(threadId: string): boolean {
  if (turnsFirstReadPending(threadId)) return true;
  for (const cache of transcriptCaches.keys()) {
    const state = cache.get(threadId);
    if (state.holding || (!state.loaded && (state.loading || state.error !== undefined)))
      return true;
  }
  return false;
}

function flushDeferredReceived(threadId: string) {
  if (buffersRows(threadId)) return;
  const held = deferredReceived.get(threadId);
  if (!held?.size) return;
  deferredReceived.delete(threadId);
  dispatch({ kind: 'received', ids: [...held] });
}

/**
 * Registers a `TranscriptCache` so `followOutbox` keeps acknowledged sends in
 * `deliveredState` while a thread's initial transcript page is still pending
 * (`!loaded`), flushing deferred user-item receipts as soon as `loaded` turns
 * `true` (or the cache entry is dropped).
 */
export function followTranscripts(cache: ObservedTranscripts): () => void {
  const existing = transcriptCaches.get(cache);
  if (existing) {
    existing.count += 1;
  } else {
    const stopCache = cache.observe((threadId) => flushDeferredReceived(threadId));
    const stopTurns = subscribeTurnReads(() => {
      for (const threadId of [...deferredReceived.keys()]) flushDeferredReceived(threadId);
    });
    const stop = () => {
      stopCache();
      stopTurns();
    };
    transcriptCaches.set(cache, { count: 1, stop });
  }
  return () => {
    const current = transcriptCaches.get(cache);
    if (!current) return;
    current.count -= 1;
    if (current.count > 0) return;
    current.stop();
    transcriptCaches.delete(cache);
    for (const threadId of [...deferredReceived.keys()]) flushDeferredReceived(threadId);
  };
}

function dispatch(event: DeliveredEvent) {
  const next = reduceDelivered(deliveredState, event);
  if (next === deliveredState) return;
  const shown = next.messages !== deliveredState.messages;
  deliveredState = next;
  if (shown) changed();
}

const empty: PendingSend[] = [];
let stored: StoredSend[] = [];
let heard = false;
const local = new Map<string, PendingSend>();
/**
 * The owners of messages still waiting for their thread's host, by thread:
 * each message owns its wait, which `withdrawSends` ends.
 */
const unsent = new Map<string, Set<AbortController>>();
const views = new Map<string, PendingSend[]>();
/** When this window sent each message, kept after it leaves the outbox so it keeps its place. */
const sentAt = new Map<string, number>();

function noteSent(id: string, at: string) {
  const time = Date.parse(at);
  if (!sentAt.has(id) && !Number.isNaN(time)) sentAt.set(id, time);
}

/** When this window sent message `id`, in ms since the epoch; undefined for one it did not send. */
export const sentTime = (id: string) => sentAt.get(id);

/** Orders this window's outbox by when it sent each message, whichever part holds it. */
function inSendOrder(sends: PendingSend[]): PendingSend[] {
  const time = (send: PendingSend) => sentAt.get(send.item.id) ?? -Infinity;
  return sends.length < 2 ? sends : [...sends].sort((a, b) => time(a) - time(b));
}
let storedAnswers: StoredAnswer[] = [];
const savingAnswers = new Map<
  string,
  { id: string; answers: Record<string, Answer>; note?: string }
>();
const refusedAnswers = new Set<string>();
const answerStates = new Map<string, AnswerState | undefined>();
let answerStateHosts: ReadonlySet<string> | undefined;
/** Answers delivered out of the outbox, shown as answered until their question resolves. */
const deliveredAnswers = new Map<string, StoredAnswer>();
const listeners = new Set<() => void>();
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  const hosts = subscribeHosts(listener);
  return () => {
    listeners.delete(listener);
    hosts();
  };
};

function changed() {
  views.clear();
  answerStates.clear();
  for (const listener of listeners) listener();
}

function storedItem(entry: StoredSend): PendingSend {
  return {
    item: {
      id: entry.id,
      threadId: entry.threadId,
      kind: 'user',
      state: 'complete',
      text: entry.prompt,
      message: {
        type: 'text',
        text: entry.prompt,
        ...(entry.page ? { page: entry.page } : {}),
      },
      attachments: entry.attachments,
      at: entry.createdAt,
    },
    state: entry.state,
    delivery: entry.delivery,
    error: entry.failed,
    unconfirmed: entry.unconfirmed,
  };
}

function applyStored(pending: StoredSend[], answers: StoredAnswer[] = []) {
  const kept = new Set(pending.map((entry) => entry.id));
  // A send leaves the outbox only once delivered; this snapshot can arrive before its delivered event.
  for (const entry of stored) {
    if (!kept.has(entry.id) && entry.state !== 'failed') markDelivered(entry.id, storedItem(entry));
  }
  const keptAnswers = new Set(answers.map((answer) => answer.id));
  for (const answer of storedAnswers) {
    if (!keptAnswers.has(answer.id) && answer.failed === undefined) markAnswerDelivered(answer);
  }
  stored = pending;
  dispatch({ kind: 'keepListed', keep: new Set([...kept, ...local.keys()]) });
  storedAnswers = answers;
  for (const entry of pending) {
    local.delete(entry.id);
    noteSent(entry.id, entry.createdAt);
  }
  for (const answer of answers) {
    const key = answerKey(answer.threadId, answer.question);
    if (savingAnswers.get(key)?.id === answer.id) savingAnswers.delete(key);
    if (answer.failed !== undefined) refusedAnswers.add(answer.id);
  }
  changed();
}

/** Whether the host refused the answer saved under `id`. */
export const answerRefused = (id: string) => refusedAnswers.has(id);

const answerKey = (threadId: string, question: string) => `${threadId}\u0000${question}`;

/**
 * Follows the outbox; call before reading its snapshot. Every change
 * publishes the whole outbox, so once one arrives it supersedes any
 * snapshot read alongside it. A delivered message is shown until the
 * host's frames settle it, whichever thread is on screen: its transcript
 * item, its cancel (`Settling`), or its thread going; for an older owner,
 * its queue listing it. Until then a message the queue listed is shown as
 * the queue last listed it, its edits and the turn it went to included. A
 * bootstrap or a peer's snapshot replaces rows without saying what changed,
 * so the window asks the owners then.
 */
export async function followOutbox() {
  rowsStore.onChanges((changes) => {
    const peer = changes.events.map(({ body }) => body as unknown as RuntimeEvent);
    const userItems = [
      ...changes.items.map((item) => ({
        id: item.id,
        threadId: item.threadId,
        kind: item.kind,
      })),
      ...peer.flatMap((event) =>
        event.item
          ? [
              {
                id: event.item.id,
                threadId: event.item.threadId || event.threadId,
                kind: event.item.kind,
              },
            ]
          : [],
      ),
    ].filter((item) => item.kind === 'user');
    const items: string[] = [];
    for (const item of userItems) {
      if (buffersRows(item.threadId)) {
        let held = deferredReceived.get(item.threadId);
        if (!held) {
          held = new Set();
          deferredReceived.set(item.threadId, held);
        }
        held.add(item.id);
      } else {
        items.push(item.id);
      }
    }
    const canceled = [
      ...(changes.requests ?? [])
        .filter((request) => request.outcome === 'canceled')
        .map((request) => request.id),
      ...peer.flatMap((event) => (event.kind === 'queue' ? (event.canceled ?? []) : [])),
    ];
    const listed = [...changes.queued, ...peer.flatMap((event) => event.queued ?? [])];
    const gone = [
      ...changes.deletedThreads,
      ...peer.filter((event) => event.kind === 'threadDeleted').map((event) => event.threadId),
    ];
    for (const threadId of gone) deferredReceived.delete(threadId);
    for (const id of canceled) {
      for (const [threadId, held] of deferredReceived) {
        held.delete(id);
        if (!held.size) deferredReceived.delete(threadId);
      }
    }
    dispatch({ kind: 'received', ids: items });
    dispatch({ kind: 'canceled', ids: canceled });
    if (listed.length) {
      const listedThreads = [...new Set(listed.map((message) => message.threadId))];
      for (const thread of listedThreads) reportSettling(thread);
      const unloaded = new Set(listedThreads.filter((thread) => buffersRows(thread)));
      dispatch({
        kind: 'listed',
        sends: listed.map(queuedSend),
        sending: new Set([...local.keys(), ...stored.map((send) => send.id)]),
        unloaded,
      });
    }
    dispatch({ kind: 'threadsGone', threads: gone });
    if (changes.everything) reconcile(threadsDelivered(), false);
    if (changes.reloaded) reconcile(changes.reloaded, false);
  });
  await listen<ComposeEvent>('river-pilot-compose', ({ payload }) => {
    if (payload.kind === 'outbox') {
      heard = true;
      applyStored(payload.pending, payload.answers);
      return;
    }
    const entry = stored.find((send) => send.id === payload.id);
    const send = entry ? storedItem(entry) : local.get(payload.id);
    local.delete(payload.id);
    stored = stored.filter((send) => send.id !== payload.id);
    if (send) markDelivered(payload.id, send);
    changed();
  });
}

function markDelivered(id: string, send: PendingSend) {
  const before = deliveredState.messages.has(id);
  dispatch({ kind: 'delivered', id, send, at: Date.now() });
  if (!before && deliveredState.messages.has(id)) expireLater(id);
}

function expireLater(id: string) {
  setTimeout(() => {
    const entry = deliveredState.messages.get(id);
    if (!entry) return;
    const thread = entry.send.item.threadId;
    if (buffersRows(thread)) {
      expireLater(id);
      return;
    }
    reportSettling(thread);
    dispatch({ kind: 'expired', id });
    if (!deliveredState.messages.has(id)) return;
    // Long since delivered with no item seen, as when the window was away as
    // it arrived: the owner's word that it took the message, twice a grace
    // apart, settles it too. Once may be a moment before its item arrives.
    void reconciled(thread, true).finally(() => {
      if (deliveredState.messages.has(id)) expireLater(id);
    });
  }, DELIVERED_GRACE_MS);
}

/** The threads with a delivered message not settled yet. */
const threadsDelivered = () => [
  ...new Set([...deliveredState.messages.values()].map(({ send }) => send.item.threadId)),
];

/**
 * Asks the owners of `threads` where their delivered messages stand, and
 * settles each that is canceled or gone. With `accepted`, it settles one
 * the owner said it took a grace or more ago too, and notes when it first
 * said so of the rest it took.
 */
function reconcile(threads: readonly string[], accepted: boolean) {
  for (const thread of threads) void reconciled(thread, accepted);
}

const asking = new Set<string>();

/** The most message ids one `request_outcomes` call asks about, as the daemon takes them. */
const OUTCOMES_PER_CALL = 256;

async function reconciled(thread: string, accepted: boolean) {
  // Asked only of an owner, and through a daemon, known to answer now: one
  // the window cannot tell yet is asked once it can (`expireLater` keeps trying).
  if (reportSettling(thread) !== 'signal') return;
  const ids = [...deliveredState.messages]
    .filter(([, { send }]) => send.item.threadId === thread)
    .map(([id]) => id);
  if (!ids.length || asking.has(thread)) return;
  asking.add(thread);
  try {
    const outcomes: Record<string, string> = {};
    for (let at = 0; at < ids.length; at += OUTCOMES_PER_CALL)
      Object.assign(
        outcomes,
        await backend<Record<string, string>>('request_outcomes', {
          threadId: thread,
          ids: ids.slice(at, at + OUTCOMES_PER_CALL),
        }),
      );
    dispatch({
      kind: 'outcomes',
      threadId: thread,
      outcomes,
      accepted,
      at: Date.now(),
      grace: DELIVERED_GRACE_MS,
    });
  } catch (error) {
    void report(error, thread);
  } finally {
    asking.delete(thread);
  }
}

function markAnswerDelivered(answer: StoredAnswer) {
  deliveredAnswers.set(answerKey(answer.threadId, answer.question), answer);
}

/** Forgets the delivered answer for `question` once the host has resolved it. */
export function settleAnswer(threadId: string, question: string) {
  if (deliveredAnswers.delete(answerKey(threadId, question))) changed();
}

/** Forgets every delivered answer, as a fresh window would start. */
export function forgetDeliveredAnswers() {
  deliveredAnswers.clear();
  changed();
}

/** The outbox as read at startup, unless a published change already superseded it. */
export function loadOutbox(pending: StoredSend[], answers: StoredAnswer[] = []) {
  if (!heard) applyStored(pending, answers);
}

/**
 * The answer this Mac holds for a question until the host resolves it:
 * shown as answered from the frame of Submit, across reconnects and
 * restarts, or the host's refusal.
 */
export function answerSnapshot(threadId: string, question: string): AnswerState | undefined {
  const hosts = currentComposeHosts();
  if (hosts !== answerStateHosts) {
    answerStates.clear();
    answerStateHosts = hosts;
  }
  const key = answerKey(threadId, question);
  if (answerStates.has(key)) return answerStates.get(key);
  const saving = savingAnswers.get(key);
  const shown = (answer: StoredAnswer | undefined) =>
    answer !== undefined && hosts !== undefined && showsComposeHost(answer.host, hosts);
  const held = storedAnswers.find(
    (answer) => shown(answer) && answer.threadId === threadId && answer.question === question,
  );
  const delivered = deliveredAnswers.get(key);
  const noted = (note: string | undefined) => (note ? { note } : {});
  const state: AnswerState | undefined = saving
    ? { state: 'saving', answers: saving.answers, ...noted(saving.note) }
    : held?.failed !== undefined
      ? {
          state: 'refused',
          id: held.id,
          error: held.failed,
          answers: held.answers,
          ...noted(held.note),
        }
      : held
        ? { state: 'waiting', answers: held.answers, ...noted(held.note) }
        : delivered && shown(delivered)
          ? { state: 'waiting', answers: delivered.answers, ...noted(delivered.note) }
          : undefined;
  answerStates.set(key, state);
  return state;
}

/**
 * The answers this Mac holds for `question` that the host has not refused, by
 * question id, and when they reached the outbox; no time while they are still
 * on their way into it.
 */
export function heldAnswer(
  threadId: string,
  question: string,
): { answers: Record<string, Answer>; note?: string; sentAt?: string } | undefined {
  const state = answerSnapshot(threadId, question);
  if (!state || state.state === 'refused') return undefined;
  const stored =
    storedAnswers.find((answer) => answer.threadId === threadId && answer.question === question) ??
    deliveredAnswers.get(answerKey(threadId, question));
  return {
    answers: state.answers,
    ...(state.note ? { note: state.note } : {}),
    sentAt: stored?.createdAt,
  };
}

export function useAnswerState(threadId: string, question: string) {
  return useSyncExternalStore(subscribe, () => answerSnapshot(threadId, question));
}

/** The questions in `threadId` this Mac holds an answer for that the host has not refused. */
export function useHeldAnswers(threadId: string): ReadonlySet<string> {
  const snapshot = () => {
    const questions = new Set<string>();
    for (const answer of storedAnswers) {
      if (answer.threadId === threadId) questions.add(answer.question);
    }
    for (const answer of deliveredAnswers.values()) {
      if (answer.threadId === threadId) questions.add(answer.question);
    }
    for (const key of savingAnswers.keys()) {
      const sep = key.indexOf('\u0000');
      if (sep >= 0 && key.slice(0, sep) === threadId) questions.add(key.slice(sep + 1));
    }
    return [...questions]
      .filter((question) => {
        const state = answerSnapshot(threadId, question);
        return state !== undefined && state.state !== 'refused';
      })
      .sort()
      .join('\u0000');
  };
  const held = useSyncExternalStore(subscribe, snapshot, snapshot);
  return useMemo(() => new Set(held ? held.split('\u0000') : []), [held]);
}

/**
 * The unrefused answers this Mac holds for questions in `threadIds`, keyed by
 * question item id. Lets an open Rich HTML brief reflect an answer submitted
 * from Needs you or DecisionDock on the very next frame (<16 ms).
 */
export function useThreadHeldAnswerValues(
  threadIds: readonly string[],
): ReadonlyMap<string, Record<string, Answer>> {
  const snapshot = () => {
    if (!threadIds.length) return '';
    const questions = new Map<string, string>();
    for (const answer of storedAnswers) {
      if (threadIds.includes(answer.threadId)) questions.set(answer.question, answer.threadId);
    }
    for (const answer of deliveredAnswers.values()) {
      if (threadIds.includes(answer.threadId)) questions.set(answer.question, answer.threadId);
    }
    for (const key of savingAnswers.keys()) {
      const sep = key.indexOf('\u0000');
      if (sep >= 0 && threadIds.includes(key.slice(0, sep))) {
        questions.set(key.slice(sep + 1), key.slice(0, sep));
      }
    }
    if (!questions.size) return '';
    const entries: Array<[string, Record<string, Answer>]> = [];
    for (const [question, threadId] of [...questions].sort(([a], [b]) => a.localeCompare(b))) {
      const state = answerSnapshot(threadId, question);
      if (state && state.state !== 'refused') entries.push([question, state.answers]);
    }
    return entries.length ? JSON.stringify(entries) : '';
  };
  const raw = useSyncExternalStore(subscribe, snapshot, snapshot);
  return useMemo(() => {
    const map = new Map<string, Record<string, Answer>>();
    if (!raw) return map;
    for (const [question, answers] of JSON.parse(raw) as Array<[string, Record<string, Answer>]>) {
      map.set(question, answers);
    }
    return map;
  }, [raw]);
}

/**
 * Question item IDs in `threadIds`, or among `questionIds` on any thread,
 * whose local outbox answer was refused by the owning host. Lets a reopened
 * Rich HTML brief invalidate a stale optimistic answer even when the replaced
 * question was overwritten or the owner predates `resolved_decisions`.
 */
export function useThreadRefusedAnswerQuestionIds(
  threadIds: readonly string[],
  questionIds?: ReadonlySet<string>,
): ReadonlySet<string> {
  const snapshot = () => {
    if (!threadIds.length) return '';
    const ids: string[] = [];
    for (const answer of storedAnswers) {
      if (!threadIds.includes(answer.threadId) && !questionIds?.has(answer.question)) continue;
      if (answerSnapshot(answer.threadId, answer.question)?.state === 'refused') {
        ids.push(answer.question);
      }
    }
    return ids.length ? [...new Set(ids)].sort().join('\u0000') : '';
  };
  const raw = useSyncExternalStore(subscribe, snapshot, snapshot);
  return useMemo(() => new Set(raw ? raw.split('\u0000') : []), [raw]);
}

/**
 * Every `(threadId, questionId)` pair this Mac holds an unrefused answer for,
 * keyed by `threadId`. Keeps sidebar badge counts in step with each thread's
 * DecisionDock from the frame of Submit before the host confirms.
 */
export function useAllHeldAnswers(): ReadonlyMap<string, ReadonlySet<string>> {
  const snapshot = () => {
    if (!storedAnswers.length && !deliveredAnswers.size && !savingAnswers.size) return '';
    const keys = new Set<string>();
    for (const answer of storedAnswers) keys.add(answerKey(answer.threadId, answer.question));
    for (const key of deliveredAnswers.keys()) keys.add(key);
    for (const key of savingAnswers.keys()) keys.add(key);
    const active = [...keys]
      .filter((key) => {
        const sep = key.indexOf('\u0000');
        if (sep < 0) return false;
        const state = answerSnapshot(key.slice(0, sep), key.slice(sep + 1));
        return state !== undefined && state.state !== 'refused';
      })
      .sort();
    return active.length ? JSON.stringify(active) : '';
  };
  const held = useSyncExternalStore(subscribe, snapshot, snapshot);
  return useMemo(() => {
    const byThread = new Map<string, Set<string>>();
    if (!held) return byThread;
    for (const key of JSON.parse(held) as string[]) {
      const sep = key.indexOf('\u0000');
      if (sep < 0) continue;
      const threadId = key.slice(0, sep);
      const question = key.slice(sep + 1);
      let questions = byThread.get(threadId);
      if (!questions) {
        questions = new Set();
        byThread.set(threadId, questions);
      }
      questions.add(question);
    }
    return byThread;
  }, [held]);
}

/**
 * Shows the answer at once and puts it in the durable outbox, once the
 * launch is committed so a rollback cannot strand it. Resolves with the
 * answer's outbox id once it is on disk; the outbox hands it to the host
 * from there.
 */
export async function submitAnswer(
  threadId: string,
  question: string,
  answers: Record<string, Answer>,
  note?: string,
) {
  const key = answerKey(threadId, question);
  const id = crypto.randomUUID();
  const noted = note?.trim() ? { note: note.trim() } : {};
  savingAnswers.set(key, { id, answers, ...noted });
  changed();
  try {
    await launchCommitted();
    await hostInvoke('compose_answer', { answer: { id, threadId, question, answers, ...noted } });
    return id;
  } finally {
    if (savingAnswers.get(key)?.id === id) {
      savingAnswers.delete(key);
      changed();
    }
  }
}

/** Removes a refused answer whose question was resolved another way. */
export const dismissAnswer = (id: string) => invoke('compose_dismiss_answer', { id });

/** Every message for `thread` not yet shown by the host, oldest first. */
export function outboxSnapshot(thread: string): PendingSend[] {
  let view = views.get(thread);
  if (view) return view;
  const seen = new Set<string>();
  view = [];
  for (const entry of stored) {
    if (entry.threadId !== thread) continue;
    seen.add(entry.id);
    view.push(storedItem(entry));
  }
  for (const { send } of deliveredState.messages.values()) {
    if (send.item.threadId === thread && !seen.has(send.item.id)) {
      seen.add(send.item.id);
      view.push(send);
    }
  }
  for (const send of local.values()) {
    if (send.item.threadId === thread && !seen.has(send.item.id)) view.push(send);
  }
  view = view.length ? inSendOrder(view) : empty;
  views.set(thread, view);
  return view;
}

export function useOutbox(thread: string) {
  return useSyncExternalStore(subscribe, () => outboxSnapshot(thread));
}

/** Forgets delivered messages the host's transcript now shows. */
export function acknowledge(ids: readonly string[]) {
  dispatch({ kind: 'received', ids });
}

/**
 * Forgets delivered messages the host's queue now lists, for an owner that
 * does not say where its messages stand: the queue is all it has to go on.
 */
export function acknowledgeListed(ids: readonly string[]) {
  const threads = ids.flatMap((id) => {
    const entry = deliveredState.messages.get(id);
    return entry ? [entry.send.item.threadId] : [];
  });
  const uniqueThreads = [...new Set(threads)];
  for (const thread of uniqueThreads) reportSettling(thread);
  const unloaded = new Set(uniqueThreads.filter((thread) => buffersRows(thread)));
  dispatch({ kind: 'listedIds', ids, unloaded });
}

/**
 * Whether thread `id` holds a message this window has not handed to its
 * host yet: one the host took is held there, not lost with the thread's
 * window.
 */
export function holdsUnsent(id: string): boolean {
  return outboxSnapshot(id).some((send) => send.state !== 'delivered');
}

export interface Submission {
  id: string;
  threadId: string;
  prompt: string;
  skills: Skill[];
  attachments: Attachment[];
  delivery: Delivery;
  page?: PageReply;
}

/**
 * Shows the message at once and puts it in the durable outbox, clearing
 * the stored composer at `clearedRev`. Resolves once the message is on
 * disk; the outbox delivers it from there, across reconnects and restarts.
 */
const submitting = new Map<string, Promise<boolean>>();
const followUps = new Map<string, Promise<void>>();

/**
 * Runs one send for `threadId` at a time, across remounts of its view. A
 * Send pressed while another is still reading or saving the composer runs
 * once that one succeeds and reads the composer then: the first send
 * cleared the text it sent, so the same text is never sent twice, and text
 * entered meanwhile is sent instead of dropped.
 */
export function oneSendAtATime(threadId: string, send: () => Promise<void>): Promise<void> {
  // Capture any in-flight `set_flag` dependency immediately when Send is pressed,
  // before pre-send awaits (uploads, model availability), so an enabling toggle
  // that fails during those waits aborts this send instead of leaking unprotected.
  const pendingEntry = pendingFlagChanges.get(threadId);
  const flagGate = pendingEntry && pendingEntry.intents.size > 0 ? flagsSettled(threadId) : null;
  flagGate?.catch(() => {});
  const run = (gate: Promise<void> | null) => {
    const pending = pendingFlagChanges.get(threadId);
    const currentGate = pending && pending.intents.size > 0 ? flagsSettled(threadId) : null;
    const ready = gate && currentGate ? Promise.all([gate, currentGate]) : (gate ?? currentGate);
    const running = ready ? ready.then(() => send()) : send();
    const settled = running.then(
      () => true,
      () => false,
    );
    const entry = settled.then((sent) => {
      if (submitting.get(threadId) === entry) submitting.delete(threadId);
      changed();
      return sent;
    });
    submitting.set(threadId, entry);
    changed();
    return running;
  };
  const current = submitting.get(threadId);
  if (current) {
    const waiting = followUps.get(threadId);
    if (waiting) return waiting;
    const next = current.then((sent) => {
      followUps.delete(threadId);
      if (!sent) return;
      return run(flagGate);
    });
    followUps.set(threadId, next);
    return next;
  }
  return run(flagGate);
}

/**
 * Whether a send for `threadId` is still reading or saving the composer;
 * the composer takes no edits until it is done, so a failed save leaves
 * exactly what was sent in it.
 */
export function useSubmitting(threadId: string) {
  return useSyncExternalStore(subscribe, () => submitting.has(threadId));
}

/** `useSubmitting`, read once outside a render. */
export function submittingNow(threadId: string) {
  return submitting.has(threadId);
}

const uploads = new Map<string, Set<Promise<void>>>();

/**
 * Tracks an attachment upload for `threadId` until it lands in the draft,
 * across remounts of its view, so a send can wait for it.
 */
export function trackUpload(threadId: string, upload: Promise<void>) {
  const running = uploads.get(threadId) ?? new Set();
  uploads.set(threadId, running);
  running.add(upload);
  const done = () => {
    running.delete(upload);
    if (!running.size) uploads.delete(threadId);
  };
  upload.then(done, done);
}

/** Resolves once every upload for `threadId` has landed or failed. */
export const uploadsSettled = (threadId: string) =>
  Promise.allSettled([...(uploads.get(threadId) ?? [])]);

/** Whether a file is still uploading into `threadId`'s composer. */
export const uploading = (threadId: string) => uploads.has(threadId);

/**
 * Resolves once no send for `threadId` is reading or saving the composer,
 * including a Send waiting behind another, so a file attached meanwhile
 * stays in the draft instead of going out with that send.
 */
export const submissionSettled = (threadId: string): Promise<unknown> =>
  followUps.get(threadId)?.catch(() => {}) ?? submitting.get(threadId) ?? Promise.resolve();

/** A pending `set_flag` intent for this thread was refused before the message could send. */
export class FlagChangeFailed extends Error {
  constructor(
    readonly threadId: string,
    cause?: unknown,
  ) {
    super(
      `Message not sent because a pending thread flag change failed: ${String(cause ?? 'unknown error')}`,
      { cause },
    );
    this.name = 'FlagChangeFailed';
  }
}

interface FlagBarrier {
  intents: Set<string>;
  waiters: Set<{ settle: (error?: FlagChangeFailed) => void }>;
}

const pendingFlagChanges = new Map<string, FlagBarrier>();

/** Holds outgoing sends on `threadId` until the `set_flag` intent `intentId` settles. */
export function beginFlagChange(threadId: string, intentId: string) {
  let entry = pendingFlagChanges.get(threadId);
  if (!entry) {
    entry = { intents: new Set(), waiters: new Set() };
    pendingFlagChanges.set(threadId, entry);
  }
  entry.intents.add(intentId);
}

/** Releases `intentId`; resolves waiting sends once no `set_flag` intents remain for `threadId`. */
export function confirmFlagChange(threadId: string, intentId: string) {
  const entry = pendingFlagChanges.get(threadId);
  if (!entry) return;
  entry.intents.delete(intentId);
  if (entry.intents.size > 0) return;
  pendingFlagChanges.delete(threadId);
  const waiters = [...entry.waiters];
  entry.waiters.clear();
  for (const waiter of waiters) waiter.settle();
}

/** Rejects waiting sends when enabling a flag failed so prompts never send unprotected. */
export function failFlagChange(
  threadId: string,
  intentId: string,
  enabled: boolean,
  cause: unknown,
) {
  const entry = pendingFlagChanges.get(threadId);
  if (!entry) return;
  entry.intents.delete(intentId);
  if (enabled) {
    const error = new FlagChangeFailed(threadId, cause);
    const waiters = [...entry.waiters];
    entry.waiters.clear();
    if (entry.intents.size === 0) pendingFlagChanges.delete(threadId);
    for (const waiter of waiters) waiter.settle(error);
    return;
  }
  if (entry.intents.size === 0) {
    pendingFlagChanges.delete(threadId);
    const waiters = [...entry.waiters];
    entry.waiters.clear();
    for (const waiter of waiters) waiter.settle();
  }
}

/** Waits until every in-flight `set_flag` intent on `threadId` confirms on the daemon. */
export function flagsSettled(threadId: string, signal?: AbortSignal): Promise<void> {
  const entry = pendingFlagChanges.get(threadId);
  if (!entry || entry.intents.size === 0) return Promise.resolve();
  if (signal?.aborted) return Promise.reject(new DOMException('Aborted', 'AbortError'));
  return new Promise<void>((resolve, reject) => {
    const waiter = {
      settle: (error?: FlagChangeFailed) => {
        signal?.removeEventListener('abort', onAbort);
        if (error) reject(error);
        else resolve();
      },
    };
    const onAbort = () => {
      entry.waiters.delete(waiter);
      reject(new DOMException('Aborted', 'AbortError'));
    };
    entry.waiters.add(waiter);
    signal?.addEventListener('abort', onAbort, { once: true });
  });
}

export async function submit(submission: Submission, clearedRev: number | null) {
  const { id, threadId, prompt, attachments, delivery, page } = submission;
  const at = new Date().toISOString();
  noteSent(id, at);
  local.set(id, {
    item: {
      id,
      threadId,
      kind: 'user',
      state: 'complete',
      text: prompt,
      message: { type: 'text', text: prompt, ...(page ? { page } : {}) },
      attachments,
      at,
    },
    state: 'saving',
    delivery,
  });
  changed();
  // The message owns its wait for the thread's host: it ends when the host
  // confirms the thread, or the thread is discarded (`withdrawSends`).
  const owner = new AbortController();
  const owners = unsent.get(threadId) ?? new Set<AbortController>();
  owners.add(owner);
  unsent.set(threadId, owners);
  try {
    // The outbox asks the thread's host for the thread: a thread this window
    // is creating sends once its host has confirmed it (`provisional.ts`),
    // and waits for any pending `set_flag` intent to confirm before sending.
    await confirmed(threadId, owner.signal);
    await flagsSettled(threadId, owner.signal);
    if (!(await checkFirstRoute(threadId)) || owner.signal.aborted) throw new Cancelled(threadId);
    await hostInvoke('compose_send', { message: submission, clearedRev });
    clearFirstRoute(threadId);
  } catch (error) {
    local.delete(id);
    changed();
    throw error;
  } finally {
    owners.delete(owner);
    if (!owners.size && unsent.get(threadId) === owners) unsent.delete(threadId);
  }
}

/** Ends the waits of messages sent to `threadId` before its host had it, as the thread is discarded. */
export function withdrawSends(threadId: string) {
  for (const owner of unsent.get(threadId) ?? []) owner.abort();
}

export const retrySubmission = (id: string) => invoke('compose_retry', { id });

/** Removes a failed message from the outbox. */
export const dismissSubmission = (id: string) => invoke('compose_dismiss', { id });

const settling = new Set<string>();

/**
 * Removes failed messages the host's transcript or queue already shows:
 * the host took them, and only the answer was lost. Each id once at a time.
 */
export function settleHeld(ids: readonly string[]) {
  for (const id of ids) {
    if (settling.has(id)) continue;
    settling.add(id);
    void dismissSubmission(id)
      .catch((error: unknown) =>
        console.error('Removing a delivered message from the outbox', error),
      )
      .finally(() => settling.delete(id));
  }
}

/**
 * The messages a thread shows as not yet in its transcript: the host's queue
 * in the host's order, then this window's sends the host does not list yet,
 * in the order they were sent. A message the host lists is always drawn from
 * its queue row, so it is shown exactly once and never trades places as it
 * moves from the outbox to the host.
 */
export function pendingSends(
  queued: readonly QueuedMessage[],
  outbox: readonly PendingSend[],
  received: ReadonlySet<string>,
): PendingSend[] {
  const listed = queued
    .filter(
      (message) =>
        !received.has(message.id) &&
        // A row a released client left in its editor shows, whoever sent it, so it can be released.
        ((!message.from && !message.scheduled && !message.interruptedAt) ||
          message.state === 'editing'),
    )
    .map(queuedSend);
  const shown = new Set(listed.map((send) => send.item.id));
  const rest = outbox.filter((send) => !received.has(send.item.id) && !shown.has(send.item.id));
  if (!rest.length) return listed;
  // A message this window sent keeps its place among the queue's rows by
  // when it was sent, as when it leaves the queue a batch before its item.
  const rows: PendingSend[] = [];
  let next = 0;
  for (const row of listed) {
    const at = sentAt.get(row.item.id);
    while (
      at !== undefined &&
      next < rest.length &&
      (sentAt.get(rest[next].item.id) ?? -Infinity) < at
    )
      rows.push(rest[next++]);
    rows.push(row);
  }
  return [...rows, ...rest.slice(next)];
}

/** A queue row as a message the thread shows: its turn, or waiting for the next. */
function queuedSend(message: QueuedMessage): PendingSend {
  return {
    item: queuedItem(message),
    state: 'delivered',
    delivery: message.steer || message.answerTo || message.state === 'sending' ? 'steer' : 'queue',
  };
}

export function queuedItem(message: QueuedMessage): Item {
  return {
    id: message.id,
    threadId: message.threadId,
    kind: 'user',
    state: 'complete',
    text: message.prompt,
    attachments: message.attachments,
    from: message.from,
    answerTo: message.answerTo,
    message:
      message.message?.type === 'text' || message.message?.type === 'request'
        ? { ...message.message, text: message.prompt }
        : message.message,
  };
}

const NO_ORPHANS: StoredSend[] = [];
let orphanCache:
  | {
      stored: StoredSend[];
      threadIds: ReadonlySet<string>;
      hosts?: ReadonlySet<string>;
      orphans: StoredSend[];
    }
  | undefined;

/**
 * Outbox messages for a host this window shows whose thread no longer
 * exists, as when another client closed it before delivery. They fail on
 * delivery and stay until the user restores or dismisses them.
 */
let refusedCache:
  { stored: StoredAnswer[]; hosts: ReadonlySet<string>; refused: StoredAnswer[] } | undefined;
const NO_ANSWERS: readonly StoredAnswer[] = [];

/** Refused answers for a host this window shows, which wait for a resubmission or a dismissal. */
export function useRefusedAnswers(): readonly StoredAnswer[] {
  const snapshot = () => {
    const hosts = currentComposeHosts();
    if (hosts === undefined) return NO_ANSWERS;
    if (refusedCache?.stored !== storedAnswers || refusedCache.hosts !== hosts)
      refusedCache = {
        stored: storedAnswers,
        hosts,
        refused: storedAnswers.filter(
          (answer) => showsComposeHost(answer.host, hosts) && answer.failed !== undefined,
        ),
      };
    return refusedCache.refused;
  };
  return useSyncExternalStore(subscribe, snapshot, snapshot);
}

export function useOrphanSubmissions(threadIds: ReadonlySet<string>): readonly StoredSend[] {
  return useSyncExternalStore(subscribe, () => {
    const hosts = currentComposeHosts();
    if (hosts === undefined) return NO_ORPHANS;
    if (
      orphanCache?.stored !== stored ||
      orphanCache.threadIds !== threadIds ||
      orphanCache.hosts !== hosts
    )
      orphanCache = {
        stored,
        threadIds,
        hosts,
        orphans: stored.filter(
          (entry) => showsComposeHost(entry.host, hosts) && !threadIds.has(entry.threadId),
        ),
      };
    return orphanCache.orphans;
  });
}
