import { invoke } from '@tauri-apps/api/core';
import { createPortal } from 'react-dom';
import {
  useContext,
  useEffect,
  useEffectEvent,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from 'react';
import { textMatcher, type FindStatus, type TextIndex } from './findInChat';
import { registerFrameFind } from './frameFind';
import { onFrameKey } from './frameKeys';
import { backend, workflow } from './api';
import { Actions, DaemonCapabilities, FileHost, FileThread, ThreadTitles } from './hooks';
import { ownerSupports, useOwnerSupports } from './HostChip';
import { ThreadReference } from './ThreadReference';
import { fileArgs, hostsSnapshot, selfHostId, subscribeHosts } from './hosts';
import { hostInvoke } from './provisional';
import type { TranscriptPage } from './transcripts';
import { KeyConfig } from './keys';
import { openLink, opensLink } from './openLink';
import { useLinkOpeners } from './useLinkOpeners';
import {
  briefIdFromPagePath,
  CANONICAL_DOCUMENT_PATHS_CAPABILITY,
  canonicalPagePath,
  decidePage,
  formatExplainReply,
  GESTURE_REPORT_WAIT_MS,
  GestureGate,
  isBriefPagePath,
  isPlainObject,
  lapsePageReplies,
  MAX_PAGE_REPLY_DATA_BYTES,
  pageDecision,
  pageDecisionPersisted,
  pageEpoch,
  pageGrantsVersion,
  PageRateLimiter,
  parsePageMessage,
  previewDocumentPath,
  subscribePageGrants,
  type PageGrant,
  type ParsedPageMessage,
} from './pageBridge';
import {
  buildDecisionSyncEntries,
  describeDecisionResolution,
  extractBriefCardDescriptors,
  extractBriefExplicitDecisionIds,
  formatUnmatchedBriefReply,
  matchBriefSubmissionToOpenNeeds,
  needLinksBrief,
  type BriefCardDescriptor,
  type MatchedDecisionResolution,
} from './briefDecisions';
import { keptScroll, rememberScroll } from './keptScroll';
import { onPagePreview, WORKSPACE_FRAME_INTERACT } from './pagePreview';
import {
  answerRefused,
  answerSnapshot,
  outboxSnapshot,
  REQUEST_OUTCOMES,
  retrySubmission,
  submit as submitOutbox,
  useThreadHeldAnswerValues,
  useThreadRefusedAnswerQuestionIds,
} from './outbox';
import { quotePreviewSelection, type QuoteTarget } from './QuoteSelection';
import { report } from './report';
import { peerThreadsStore, rowsStore } from './rows';
import type { Answer, Item, NeedsHuman } from './types';

/** What `page_preview_open` answers: the session, its URL, and the SHA-256 of the bytes it serves. */
interface PreviewOpen {
  session: string;
  url: string;
  sha256: string;
}

/** The preview the frame shows, with the document it was opened for, so a reply names that one. */
interface ShownPreview extends PreviewOpen {
  name: string;
  /** The file's path, absolute where its folder is known. */
  path: string;
  /** The file's host; `null` for this machine. */
  host: string | null;
}

/** A reply a page posted on a click, on its way to the thread or waiting to be. */
interface PageReplyDraft {
  /** The outbox request id, kept across retries so the host deduplicates them. */
  id: string;
  /** The preview session the page that sent it ran in. */
  session: string;
  /** The rate limit's key: the document's host and path. */
  key: string;
  /** The thread it goes to. */
  threadId: string;
  /** The file's host, `null` for this machine, and path, which its answer is for. */
  host: string | null;
  path: string;
  /** `pageEpoch` as the page sent it: a reset of the page's answer since lets it lapse. */
  epoch: string;
  text: string;
  data?: unknown;
  /** Optional bounded correlation token echoed in `river-pilot.ack`. */
  nonce?: string;
  /** Stable digest of user-authored brief answers/note (omitting retry-only `completedQuestionIds`) stored alongside the standard `payloadKey` for backwards-compatible ledger matching. */
  stablePayloadKey?: string;
  /** Matched open decision cards remaining to resolve for this draft. */
  linkedResolutions?: MatchedDecisionResolution[];
  /** All originally matched decision cards for this draft so host Retry can re-run refused answers. */
  allLinkedResolutions?: MatchedDecisionResolution[];
  /** Linked resolution IDs already submitted by this draft itself (distinguishes own retries from external answers). */
  submittedResolutionIds?: Set<string>;
  /** True once the brief-only chat half of a mixed draft has been submitted. */
  chatSubmitted?: boolean;
  /** True when every submitted question was backed by a matched open decision card (no outbox send). */
  skipOutbox?: boolean;
}

class StaleLinkedDecisionError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'StaleLinkedDecisionError';
  }
}

function singleAnswerMatches(
  actual: { selected?: readonly string[]; text?: string; skipped?: boolean } | undefined,
  expected: Answer | undefined,
): boolean {
  if (!actual || !expected) return false;
  if (Boolean(actual.skipped) !== Boolean(expected.skipped)) return false;
  if ((actual.text ?? '').trim() !== expected.text.trim()) return false;
  const aSel = actual.selected ?? [];
  if (aSel.length !== expected.selected.length) return false;
  return aSel.every((val, idx) => val === expected.selected[idx]);
}

function answerMapsMatch(
  actual: Record<string, Answer>,
  expected: Record<string, Answer>,
): boolean {
  const keys = Object.keys(expected);
  if (Object.keys(actual).length !== keys.length) return false;
  return keys.every((key) => singleAnswerMatches(actual[key], expected[key]));
}

/**
 * Stable payload digest for `<section data-rp-questions>` submissions that
 * ignores retry-only `completedQuestionIds` bookkeeping and summary text so
 * partial retries for the same nonce always keep the same ledger identity.
 */
function stableReplyPayloadKey(text: string, data: unknown): string {
  if (
    isPlainObject(data) &&
    (data.action === 'send' || data.action === 'ignore') &&
    (Array.isArray(data.answers) || Array.isArray(data.items) || Array.isArray(data.questions))
  ) {
    return replyPayloadKey('', {
      action: data.action,
      ...(typeof data.cardId === 'string' ? { cardId: data.cardId } : {}),
      ...(typeof data.cardFp === 'string' ? { cardFp: data.cardFp } : {}),
      ...(typeof data.decisionId === 'string' ? { decisionId: data.decisionId } : {}),
      ...(typeof data.needId === 'string' ? { needId: data.needId } : {}),
      ...(typeof data.questionId === 'string' ? { questionId: data.questionId } : {}),
      ...(Array.isArray(data.answers) ? { answers: data.answers } : {}),
      ...(Array.isArray(data.items) ? { items: data.items } : {}),
      ...(Array.isArray(data.questions) ? { questions: data.questions } : {}),
      ...(typeof data.note === 'string' ? { note: data.note } : {}),
    });
  }
  return replyPayloadKey(text, data);
}

/** What a page hears back about a reply. */
type PageAck = 'sent' | 'dismissed' | 'limited' | 'failed';

const MAX_RECORDED_ACKS_PER_DOC = 32;
const MAX_RECORDED_ACK_DOCS = 256;
const MAX_ACK_LEDGER_BYTES = 128 * 1024;
const ACK_LEDGER_STORAGE_KEY = 'river-pilot-brief-ack-ledger';
interface BriefCardRecoveryMeta {
  cardId: string;
  cardAction: 'send' | 'ignore' | 'explain';
  cardFp?: string;
}
interface RecordedNonceAck {
  status: PageAck;
  nonce: string;
  /** Fixed-size 128-bit digest of `(text, data)` so reused nonces with different payloads never collide. */
  payloadKey?: string;
  /** Optional stable digest of user-authored brief answers/note for partial-retry correlation across `completedQuestionIds` changes (kept alongside `payloadKey` for backwards compatibility). */
  stableKey?: string;
  /** Host-side decision-card identity so recovery succeeds even if a crash precedes the iframe's async localStorage flush. */
  card?: BriefCardRecoveryMeta;
  /** Linked decisions resolved by this ack; revalidated on reload so a later refusal downgrades `'sent'` to `'failed'`. */
  linkedNeeds?: PendingLinkedNeed[];
  /** True when the chat/outbox half of a mixed submission already succeeded, so a post-crash retry after linked refusal never duplicates chat. */
  chatDelivered?: boolean;
}
interface PendingLinkedNeed {
  needId: string;
  questionItemId?: string;
  /** The decision card's thread; absent means the brief's thread. */
  threadId?: string;
}
interface PersistedPendingRequest {
  nonce: string;
  requestId: string;
  payloadKey?: string;
  stableKey?: string;
  card?: BriefCardRecoveryMeta;
  /** Linked decisions submitted with this mixed request; reload recovery only promotes `'sent'` once none are refused or still open. */
  linkedNeeds?: PendingLinkedNeed[];
}

function parseCardMeta(raw: unknown): BriefCardRecoveryMeta | undefined {
  if (!isPlainObject(raw)) return undefined;
  if (typeof raw.cardId !== 'string' || !raw.cardId) return undefined;
  const action = raw.cardAction ?? raw.action;
  if (action !== 'send' && action !== 'ignore' && action !== 'explain') return undefined;
  return {
    cardId: raw.cardId,
    cardAction: action,
    ...(typeof raw.cardFp === 'string' && raw.cardFp ? { cardFp: raw.cardFp } : {}),
  };
}
interface CompletedLinkedRecord {
  briefQuestionId: string;
  needId: string;
  questionItemId?: string;
  threadId?: string;
}
const completedNonceAcks = new Map<string, RecordedNonceAck[]>();
const persistedPendingRequests = new Map<string, PersistedPendingRequest[]>();
/** Completed linked brief questions per `(docKey, nonce)` with need/question identity so refused answers invalidate cleanly. */
const completedLinkedQuestions = new Map<string, CompletedLinkedRecord[]>();
/** A daemon runs the `resolved_decisions` workflow (`crate::link::RESOLVED_DECISIONS`). */
const RESOLVED_DECISIONS = 'resolved_decisions';

/** The linked hosts this window can ask for resolved decisions, one id a line. */
function resolvingPeers(hub: readonly string[]): string {
  return hostsSnapshot()
    .hosts.flatMap((link) =>
      link.id && ownerSupports(link.id, RESOLVED_DECISIONS, hub) ? [link.id] : [],
    )
    .join('\n');
}
/** Cached per-thread resolved decision cards loaded via `resolved_decisions`. */
const resolvedDecisionsCache = new Map<string, NeedsHuman[]>();
/** Threads deleted in this session whose late unmount/async callbacks must never recreate ledger entries. */
const deletedAckThreads = new Set<string>();
let completedAcksLoaded = false;
const inFlightNonces = new Map<string, Set<string>>();
const activeDocAckListeners = new Map<
  string,
  Set<
    (
      status: PageAck,
      nonce: string,
      originSession: string,
      card?: BriefCardRecoveryMeta,
      chatDelivered?: boolean,
    ) => void
  >
>();

function ackDocKey(threadId: string | undefined, host: string | null, path: string): string {
  return threadId && path ? `${threadId}\0${host ?? 'local'}\0${path}` : '';
}

function ackKeyThreadId(key: string): string {
  const sep = key.indexOf('\0');
  return sep > 0 ? key.slice(0, sep) : '';
}

/** Fixed-size 128-bit (32 hex char) digest of reply `(text, data)` so ledger storage stays strictly bounded. */
function replyPayloadKey(text: string, data: unknown): string {
  let raw: string;
  try {
    raw = `${text}\0${data === undefined ? '' : JSON.stringify(data)}`;
  } catch {
    raw = text;
  }
  let h1 = 0x811c9dc5;
  let h2 = 0x9e3779b1;
  let h3 = 0x85ebca77;
  let h4 = 0xc2b2ae3d;
  for (let i = 0; i < raw.length; i += 1) {
    const ch = raw.charCodeAt(i);
    h1 = Math.imul(h1 ^ ch, 0x01000193);
    h2 = Math.imul(h2 ^ (ch + i), 0x85ebca6b);
    h3 = Math.imul(h3 ^ (ch ^ (h1 >>> 16)), 0xc2b2ae35);
    h4 = Math.imul(h4 ^ (ch + (h2 >>> 13)), 0x27d4eb2f);
  }
  return [h1, h2, h3, h4].map((v) => (v >>> 0).toString(16).padStart(8, '0')).join('');
}

function loadCompletedNonceAcks(): void {
  if (completedAcksLoaded) return;
  completedAcksLoaded = true;
  try {
    if (typeof localStorage === 'undefined') return;
    const raw = localStorage.getItem(ACK_LEDGER_STORAGE_KEY);
    if (!raw) return;
    const parsed: unknown = JSON.parse(raw);
    if (!isPlainObject(parsed)) return;
    if (isPlainObject(parsed.acks)) {
      for (const [docKey, entries] of Object.entries(parsed.acks)) {
        if (!Array.isArray(entries)) continue;
        const valid: RecordedNonceAck[] = [];
        for (const item of entries) {
          if (
            isPlainObject(item) &&
            typeof item.nonce === 'string' &&
            (item.status === 'sent' ||
              item.status === 'dismissed' ||
              item.status === 'limited' ||
              item.status === 'failed')
          ) {
            const card = parseCardMeta(item.card);
            const linkedNeeds = Array.isArray(item.linkedNeeds)
              ? item.linkedNeeds.filter(
                  (ln): ln is PendingLinkedNeed =>
                    isPlainObject(ln) && typeof ln.needId === 'string' && ln.needId.length > 0,
                )
              : undefined;
            valid.push({
              status: item.status,
              nonce: item.nonce,
              ...(typeof item.payloadKey === 'string' ? { payloadKey: item.payloadKey } : {}),
              ...(typeof item.stableKey === 'string' ? { stableKey: item.stableKey } : {}),
              ...(card ? { card } : {}),
              ...(linkedNeeds?.length ? { linkedNeeds } : {}),
              ...(item.chatDelivered === true ? { chatDelivered: true } : {}),
            });
          }
        }
        if (valid.length) completedNonceAcks.set(docKey, valid.slice(-MAX_RECORDED_ACKS_PER_DOC));
      }
    }
    if (isPlainObject(parsed.pending)) {
      for (const [docKey, entries] of Object.entries(parsed.pending)) {
        if (!Array.isArray(entries)) continue;
        const valid: PersistedPendingRequest[] = [];
        for (const item of entries) {
          if (
            isPlainObject(item) &&
            typeof item.nonce === 'string' &&
            typeof item.requestId === 'string'
          ) {
            const card = parseCardMeta(item.card);
            const linkedNeeds = Array.isArray(item.linkedNeeds)
              ? item.linkedNeeds.filter(
                  (ln): ln is PendingLinkedNeed =>
                    isPlainObject(ln) && typeof ln.needId === 'string' && ln.needId.length > 0,
                )
              : undefined;
            valid.push({
              nonce: item.nonce,
              requestId: item.requestId,
              ...(typeof item.payloadKey === 'string' ? { payloadKey: item.payloadKey } : {}),
              ...(typeof item.stableKey === 'string' ? { stableKey: item.stableKey } : {}),
              ...(card ? { card } : {}),
              ...(linkedNeeds?.length ? { linkedNeeds } : {}),
            });
          }
        }
        if (valid.length)
          persistedPendingRequests.set(docKey, valid.slice(-MAX_RECORDED_ACKS_PER_DOC));
      }
    }
    if (isPlainObject(parsed.linked)) {
      for (const [linkedKey, entries] of Object.entries(parsed.linked)) {
        if (!Array.isArray(entries)) continue;
        const clean: CompletedLinkedRecord[] = [];
        for (const entry of entries) {
          if (
            isPlainObject(entry) &&
            typeof entry.briefQuestionId === 'string' &&
            entry.briefQuestionId &&
            typeof entry.needId === 'string' &&
            entry.needId
          ) {
            clean.push({
              briefQuestionId: entry.briefQuestionId,
              needId: entry.needId,
              ...(typeof entry.questionItemId === 'string' && entry.questionItemId
                ? { questionItemId: entry.questionItemId }
                : {}),
              ...(typeof entry.threadId === 'string' && entry.threadId
                ? { threadId: entry.threadId }
                : {}),
            });
          }
        }
        if (clean.length) completedLinkedQuestions.set(linkedKey, clean.slice(-32));
      }
    }
  } catch {
    // Ignore storage availability errors.
  }
}

/** Writes completed acks and pending `nonce -> requestId` mappings in one atomic, byte-bounded storage update. */
function persistAckLedger(): boolean {
  try {
    if (typeof localStorage === 'undefined') return false;
    if (
      completedNonceAcks.size === 0 &&
      persistedPendingRequests.size === 0 &&
      completedLinkedQuestions.size === 0
    ) {
      localStorage.removeItem(ACK_LEDGER_STORAGE_KEY);
      return true;
    }
    const serialize = () => {
      const acks: Record<string, RecordedNonceAck[]> = {};
      for (const [key, list] of completedNonceAcks) acks[key] = list;
      const pending: Record<string, PersistedPendingRequest[]> = {};
      for (const [key, list] of persistedPendingRequests) pending[key] = list;
      const linked: Record<string, CompletedLinkedRecord[]> = {};
      for (const [key, list] of completedLinkedQuestions) linked[key] = list;
      return JSON.stringify({ acks, pending, linked });
    };
    let encoded = serialize();
    while (encoded.length > MAX_ACK_LEDGER_BYTES && completedNonceAcks.size > 1) {
      const oldest = completedNonceAcks.keys().next().value;
      if (oldest === undefined) break;
      completedNonceAcks.delete(oldest);
      encoded = serialize();
    }
    if (encoded.length > MAX_ACK_LEDGER_BYTES) return false;
    localStorage.setItem(ACK_LEDGER_STORAGE_KEY, encoded);
    return true;
  } catch {
    return false;
  }
}

/**
 * Returns the request UUID for `(docKey, nonce, payloadKey)`, creating and
 * best-effort persisting one if absent. Returns `null` only when the target
 * thread was deleted (or the key/nonce is empty). When `localStorage` refuses
 * persistence (disabled or quota exceeded), keeps the mapping in memory so
 * sends and in-session retries still work rather than looping on failure.
 */
function hasUnsettledLinkedNeeds(
  threadId: string,
  linkedNeeds: readonly PendingLinkedNeed[] | undefined,
  threadNeeds: readonly NeedsHuman[],
): boolean {
  if (!linkedNeeds?.length) return false;
  for (const entry of linkedNeeds) {
    if (entry.questionItemId) {
      const outboxState = answerSnapshot(entry.threadId ?? threadId, entry.questionItemId);
      if (outboxState?.state === 'refused') return true;
      if (outboxState) continue;
    }
    const stillOpen = threadNeeds.some(
      (need) =>
        need.id === entry.needId &&
        !need.resolved &&
        !need.dismissed &&
        (!entry.questionItemId ||
          (need.question?.state === 'pending' && need.question.id === entry.questionItemId)),
    );
    if (stillOpen) return true;
  }
  return false;
}

function ledgerKeyMatches(
  entry: { payloadKey?: string; stableKey?: string },
  payloadKey: string,
  stableKey?: string,
): boolean {
  if (entry.payloadKey === undefined || entry.payloadKey === payloadKey) return true;
  if (stableKey && (entry.stableKey === stableKey || entry.payloadKey === stableKey)) return true;
  return false;
}

function getOrRecordNonceRequestId(
  docKey: string,
  nonce: string,
  payloadKey: string,
  card?: BriefCardRecoveryMeta,
  linkedNeeds?: readonly PendingLinkedNeed[],
  stableKey?: string,
): string | null {
  if (!docKey || !nonce || deletedAckThreads.has(ackKeyThreadId(docKey))) return null;
  loadCompletedNonceAcks();
  const list = persistedPendingRequests.get(docKey) ?? [];
  const existing = list.find(
    (entry) => entry.nonce === nonce && ledgerKeyMatches(entry, payloadKey, stableKey),
  );
  if (existing) {
    let updated = false;
    if (linkedNeeds?.length && !existing.linkedNeeds?.length) {
      existing.linkedNeeds = [...linkedNeeds];
      updated = true;
    }
    if (stableKey && !existing.stableKey) {
      existing.stableKey = stableKey;
      updated = true;
    }
    if (updated) persistAckLedger();
    return existing.requestId;
  }
  const requestId = crypto.randomUUID();
  const next = [
    ...list.filter((entry) => entry.nonce !== nonce),
    {
      nonce,
      requestId,
      payloadKey,
      ...(stableKey ? { stableKey } : {}),
      ...(card ? { card } : {}),
      ...(linkedNeeds?.length ? { linkedNeeds: [...linkedNeeds] } : {}),
    },
  ].slice(-MAX_RECORDED_ACKS_PER_DOC);
  persistedPendingRequests.delete(docKey);
  persistedPendingRequests.set(docKey, next);
  while (persistedPendingRequests.size > MAX_RECORDED_ACK_DOCS) {
    const oldest = persistedPendingRequests.keys().next().value;
    if (oldest !== undefined) persistedPendingRequests.delete(oldest);
    else break;
  }
  persistAckLedger();
  return requestId;
}

function reconcilePendingRequestsWithOutbox(
  docKey: string,
  threadId: string,
  threadNeeds: readonly NeedsHuman[],
): PersistedPendingRequest[] {
  loadCompletedNonceAcks();
  const pending = persistedPendingRequests.get(docKey);
  if (!pending?.length) return [];
  const outbox = outboxSnapshot(threadId);
  const byId = new Map(outbox.map((entry) => [entry.item.id, entry]));
  const inFlight = inFlightNonces.get(docKey);
  const unresolved: PersistedPendingRequest[] = [];
  for (const entry of [...pending]) {
    const { nonce, requestId, payloadKey, stableKey, card, linkedNeeds } = entry;
    if (inFlight?.has(nonce)) continue;
    const found = byId.get(requestId);
    if (!found) {
      unresolved.push(entry);
      continue;
    }
    if (found.state === 'saving') continue;
    if (found.state === 'failed') {
      recordNonceAck(docKey, 'failed', nonce, '', false, payloadKey, card, linkedNeeds, false, stableKey);
    } else if (hasUnsettledLinkedNeeds(threadId, linkedNeeds, threadNeeds)) {
      recordNonceAck(docKey, 'failed', nonce, '', false, payloadKey, card, linkedNeeds, true, stableKey);
    } else {
      recordNonceAck(docKey, 'sent', nonce, '', true, payloadKey, card, linkedNeeds, true, stableKey);
    }
  }
  return unresolved;
}

function linkedProgressKey(docKey: string, nonce: string | undefined): string {
  return docKey && nonce ? `${docKey}\0${nonce}` : '';
}

function getCompletedLinkedQuestions(
  docKey: string,
  nonce: string | undefined,
  threadId: string,
  threadNeeds: readonly NeedsHuman[],
): ReadonlySet<string> {
  const key = linkedProgressKey(docKey, nonce);
  if (!key) return new Set();
  loadCompletedNonceAcks();
  const list = completedLinkedQuestions.get(key);
  if (!list?.length) return new Set();
  const stillValid: CompletedLinkedRecord[] = [];
  let pruned = false;
  for (const entry of list) {
    if (entry.questionItemId) {
      const outboxState = answerSnapshot(entry.threadId ?? threadId, entry.questionItemId);
      if (outboxState?.state === 'refused') {
        pruned = true;
        continue;
      }
      if (!outboxState) {
        const stillOpen = threadNeeds.some(
          (need) =>
            need.id === entry.needId &&
            !need.resolved &&
            !need.dismissed &&
            need.question?.state === 'pending' &&
            need.question.id === entry.questionItemId,
        );
        if (stillOpen) {
          pruned = true;
          continue;
        }
      }
    }
    stillValid.push(entry);
  }
  if (pruned) {
    if (stillValid.length) completedLinkedQuestions.set(key, stillValid);
    else completedLinkedQuestions.delete(key);
    persistAckLedger();
  }
  return new Set(stillValid.map((entry) => entry.briefQuestionId));
}

function recordCompletedLinkedQuestion(
  docKey: string,
  nonce: string | undefined,
  resolution: MatchedDecisionResolution,
): void {
  const key = linkedProgressKey(docKey, nonce);
  if (!key || !resolution.briefQuestionId || deletedAckThreads.has(ackKeyThreadId(docKey))) return;
  loadCompletedNonceAcks();
  const prev = completedLinkedQuestions.get(key) ?? [];
  const filtered = prev.filter((entry) => entry.briefQuestionId !== resolution.briefQuestionId);
  const next: CompletedLinkedRecord = {
    briefQuestionId: resolution.briefQuestionId,
    needId: resolution.need.id,
    ...(resolution.kind === 'answer' ? { questionItemId: resolution.questionItemId } : {}),
    threadId: resolution.need.threadId,
  };
  completedLinkedQuestions.delete(key);
  completedLinkedQuestions.set(key, [...filtered, next].slice(-32));
  while (completedLinkedQuestions.size > MAX_RECORDED_ACK_DOCS) {
    const oldest = completedLinkedQuestions.keys().next().value;
    if (oldest !== undefined) completedLinkedQuestions.delete(oldest);
    else break;
  }
  persistAckLedger();
}

function removeCompletedLinkedQuestion(
  docKey: string,
  nonce: string | undefined,
  briefQuestionId: string,
): void {
  const key = linkedProgressKey(docKey, nonce);
  if (!key) return;
  loadCompletedNonceAcks();
  const prev = completedLinkedQuestions.get(key);
  if (!prev?.length) return;
  const remaining = prev.filter((entry) => entry.briefQuestionId !== briefQuestionId);
  if (remaining.length === prev.length) return;
  if (remaining.length) completedLinkedQuestions.set(key, remaining);
  else completedLinkedQuestions.delete(key);
  persistAckLedger();
}

function setResolvedDecisionsCache(threadId: string, list: NeedsHuman[]): void {
  if (!threadId || deletedAckThreads.has(threadId)) return;
  resolvedDecisionsCache.delete(threadId);
  resolvedDecisionsCache.set(threadId, list);
  while (resolvedDecisionsCache.size > MAX_RECORDED_ACK_DOCS) {
    const oldest = resolvedDecisionsCache.keys().next().value;
    if (oldest !== undefined) resolvedDecisionsCache.delete(oldest);
    else break;
  }
}

/** Removes persisted nonce ack outcomes, pending request mappings, and cached resolved decisions for a deleted thread. */
export function deleteThreadNonceAcks(threadId: string): void {
  if (!threadId) return;
  deletedAckThreads.add(threadId);
  resolvedDecisionsCache.delete(threadId);
  if (deletedAckThreads.size > MAX_RECORDED_ACK_DOCS) {
    const oldest = deletedAckThreads.values().next().value;
    if (oldest !== undefined) deletedAckThreads.delete(oldest);
  }
  loadCompletedNonceAcks();
  const prefix = `${threadId}\0`;
  let changed = false;
  for (const key of [...completedNonceAcks.keys()]) {
    if (key.startsWith(prefix)) {
      completedNonceAcks.delete(key);
      changed = true;
    }
  }
  for (const key of [...persistedPendingRequests.keys()]) {
    if (key.startsWith(prefix)) {
      persistedPendingRequests.delete(key);
      changed = true;
    }
  }
  for (const key of [...completedLinkedQuestions.keys()]) {
    if (key.startsWith(prefix)) {
      completedLinkedQuestions.delete(key);
      changed = true;
    }
  }
  for (const key of [...inFlightNonces.keys()]) {
    if (key.startsWith(prefix)) inFlightNonces.delete(key);
  }
  if (changed) persistAckLedger();
}

/** Test-only helper simulating an app restart by clearing in-memory ack maps. */
export function resetNonceAckCacheForTest(): void {
  completedNonceAcks.clear();
  persistedPendingRequests.clear();
  completedLinkedQuestions.clear();
  resolvedDecisionsCache.clear();
  inFlightNonces.clear();
  deletedAckThreads.clear();
  completedAcksLoaded = false;
}

function addInFlightNonce(key: string, nonce?: string): void {
  if (!key || !nonce) return;
  let set = inFlightNonces.get(key);
  if (!set) {
    set = new Set();
    inFlightNonces.set(key, set);
  }
  set.add(nonce);
  loadCompletedNonceAcks();
  const list = completedNonceAcks.get(key);
  if (list?.length) {
    const filtered = list.filter((entry) => entry.nonce !== nonce || entry.status === 'sent');
    if (filtered.length !== list.length) {
      if (filtered.length) completedNonceAcks.set(key, filtered);
      else completedNonceAcks.delete(key);
      persistAckLedger();
    }
  }
}

function removeInFlightNonce(key: string, nonce?: string): void {
  if (!key || !nonce) return;
  const set = inFlightNonces.get(key);
  if (!set) return;
  set.delete(nonce);
  if (set.size === 0) inFlightNonces.delete(key);
}

function recordNonceAck(
  key: string,
  status: PageAck,
  nonce: string | undefined,
  originSession: string,
  clearPending = false,
  payloadKey?: string,
  card?: BriefCardRecoveryMeta,
  linkedNeeds?: readonly PendingLinkedNeed[],
  chatDelivered = false,
  stableKey?: string,
): void {
  if (!key || !nonce || deletedAckThreads.has(ackKeyThreadId(key))) return;
  loadCompletedNonceAcks();
  const list = completedNonceAcks.get(key) ?? [];
  const prior = list.find((entry) => entry.nonce === nonce);
  const filtered = list.filter((entry) => entry.nonce !== nonce);
  const priorMatchesPayload = Boolean(
    prior &&
      (payloadKey !== undefined
        ? ledgerKeyMatches(prior, payloadKey, stableKey)
        : prior.payloadKey === undefined),
  );
  const keepChatDelivered =
    chatDelivered || (priorMatchesPayload && prior?.chatDelivered === true);
  const keepStableKey = stableKey ?? (priorMatchesPayload ? prior?.stableKey : undefined);
  const mergedLinkedMap = new Map<string, PendingLinkedNeed>();
  if (priorMatchesPayload) {
    for (const entry of prior?.linkedNeeds ?? []) {
      mergedLinkedMap.set(entry.needId, entry);
    }
  }
  // `addInFlightNonce` removes the prior failed ack while a retry is in flight,
  // so merge persisted `completedLinkedQuestions` whenever no conflicting prior
  // payload exists.
  if (!prior || priorMatchesPayload) {
    const progressKey = linkedProgressKey(key, nonce);
    if (progressKey) {
      for (const entry of completedLinkedQuestions.get(progressKey) ?? []) {
        mergedLinkedMap.set(entry.needId, {
          needId: entry.needId,
          ...(entry.questionItemId ? { questionItemId: entry.questionItemId } : {}),
          ...(entry.threadId ? { threadId: entry.threadId } : {}),
        });
      }
    }
  }
  for (const entry of linkedNeeds ?? []) {
    mergedLinkedMap.set(entry.needId, entry);
  }
  const keepLinkedNeeds = [...mergedLinkedMap.values()];
  filtered.push({
    status,
    nonce,
    ...(payloadKey !== undefined ? { payloadKey } : {}),
    ...(keepStableKey ? { stableKey: keepStableKey } : {}),
    ...(card ? { card } : {}),
    ...(keepLinkedNeeds.length ? { linkedNeeds: keepLinkedNeeds } : {}),
    ...(keepChatDelivered ? { chatDelivered: true } : {}),
  });
  if (filtered.length > MAX_RECORDED_ACKS_PER_DOC) {
    filtered.splice(0, filtered.length - MAX_RECORDED_ACKS_PER_DOC);
  }
  completedNonceAcks.delete(key);
  completedNonceAcks.set(key, filtered);
  while (completedNonceAcks.size > MAX_RECORDED_ACK_DOCS) {
    const oldest = completedNonceAcks.keys().next().value;
    if (oldest !== undefined) completedNonceAcks.delete(oldest);
    else break;
  }
  if (clearPending) {
    const pending = persistedPendingRequests.get(key);
    if (pending) {
      const remaining = pending.filter((entry) => entry.nonce !== nonce);
      if (remaining.length) persistedPendingRequests.set(key, remaining);
      else persistedPendingRequests.delete(key);
    }
    const progressKey = linkedProgressKey(key, nonce);
    if (progressKey) completedLinkedQuestions.delete(progressKey);
  }
  persistAckLedger();
  const listeners = activeDocAckListeners.get(key);
  if (listeners) {
    for (const listener of listeners) {
      listener(status, nonce, originSession, card, keepChatDelivered);
    }
  }
}

const pageReplyRateLimiter = new PageRateLimiter();
/**
 * At most this many of a page's replies are failed or being sent at once;
 * past it, its next reply is refused until some are sent or dismissed.
 */
const MAX_QUEUED_REPLIES = 8;

const keyOf = (shown: ShownPreview) => `${shown.host ?? 'local'}:${shown.path}`;

/** The answer key for `shown`'s file replying to `threadId`. */
const grantOf = (shown: ShownPreview, threadId: string): PageGrant => ({
  threadId,
  host: shown.host,
  path: shown.path,
});

const replies = (count: number) => `${count} ${count === 1 ? 'reply' : 'replies'}`;

/**
 * Renders an HTML file interactively in an opaque-origin `river-pilot-page:` frame
 * (`sandbox="allow-scripts"`, never `allow-same-origin`). The file's bytes are
 * served untouched with a strict response CSP that blocks network traffic,
 * nested frames, forms, and `<base>` tags while allowing inline scripts/styles
 * and session-scoped workspace images (`page_preview.rs`). Trusted `<a href>`
 * clicks and `quote_selection` (`⌘E`/`Ctrl+E`) text selections are forwarded
 * from an isolated WebKit script world without mutating the page DOM.
 *
 * When `pageReplies` is opted into in Settings, a page may post one
 * `river-pilot.reply` or `river-pilot.open` per trusted gesture the isolated world saw in
 * the frame, while the frame has the keyboard. The first reply waits while a
 * stripe above the page asks whether to allow it (Always or Never), persisted
 * per `(thread, host, file)` across thread switches, file edits, and restarts
 * until changed; after Always, each reply goes on its own click with the live
 * SHA-256 of the bytes shown. Once answered, an icon in the document's action
 * row shows the answer and switches it.
 */
export function HtmlPreview({
  html,
  scrollKey,
  name,
  path,
  resolvedPath,
  dir,
  host,
  openDocument,
  quoteTarget,
  replyTarget,
  allowScripts = true,
  allowImages = true,
  pageReplies = false,
  pageStateEnabled = true,
  syntheticIdentity = false,
  needsHuman,
  toolbar,
}: {
  html: string;
  /** Where the page's scroll position is kept (`keptScroll.ts`); without it, the page opens at its top. */
  scrollKey?: string;
  name: string;
  /** File path shown as attribution for `river-pilot.reply`; defaults to `name`. */
  path?: string;
  /** Canonical path resolved on the file's host (e.g. `FileDocument.path` with symlinks resolved). */
  resolvedPath?: string;
  dir?: string;
  /** `null`: this machine; absent: resolve from `dir`. */
  host: string | null;
  /** Opens a file the page links to; without it, file links are ignored. */
  openDocument?(path: string): void;
  /** Where text selected in the page quotes to; absent with no chat to quote in. */
  quoteTarget?: QuoteTarget;
  /** Where interactive page replies route; defaults to `quoteTarget`. */
  replyTarget?: QuoteTarget;
  /**
   * Whether the preview's response CSP permits inline scripts. Defaults to
   * `true`; scriptless fallback views pass `false`.
   */
  allowScripts?: boolean;
  /**
   * Whether session-scoped workspace/filesystem images are permitted. Interactive
   * workspace HTML files default to `true`; Rich HTML briefs pass `false` so
   * briefs run inline scripts and native storage without probing files.
   */
  allowImages?: boolean;
  /** Opt-in (`config.pageReplies`) enabling `river-pilot.reply` / `river-pilot.explain` / `river-pilot.open` page messages. */
  pageReplies?: boolean;
  /**
   * Whether persistent `window.localStorage` is enabled for this document.
   * Combined with `canonical_document_paths` unless `syntheticIdentity` is true.
   */
  pageStateEnabled?: boolean;
  /**
   * True for persisted non-filesystem documents with a canonical synthetic path
   * (e.g. `brief:<id>`) that do not rely on filesystem `canonical_document_paths`.
   */
  syntheticIdentity?: boolean;
  /**
   * Needs-you decision cards (open, dismissed, and optionally resolved) used to
   * link interactive `<section data-rp-questions>` cards in Rich HTML briefs
   * bidirectionally with native Needs-you / DecisionDock cards.
   */
  needsHuman?: NeedsHuman[];
  /**
   * The document's action row, where the icon for the page's answer goes;
   * absent, the icon gets a row of its own above the page.
   */
  toolbar?: HTMLElement | null;
}) {
  const actions = useContext(Actions);
  const keys = useContext(KeyConfig);
  const thread = useContext(FileThread);
  const threadHost = useContext(FileHost);
  const titles = useContext(ThreadTitles);
  const hub = useContext(DaemonCapabilities);
  const target = replyTarget ?? quoteTarget;
  const ownerTakesReplies = useOwnerSupports(threadHost ?? undefined, 'page_reply');
  const ownerHasOutcomes = useOwnerSupports(threadHost ?? undefined, REQUEST_OUTCOMES);
  const supportsRequestOutcomes = hub.includes(REQUEST_OUTCOMES) && ownerHasOutcomes;
  // A typed reply goes only where every hop keeps it typed: this window's daemon and the owner.
  const typedReplies = hub.includes('page_reply') && ownerTakesReplies;
  // Persistent preview `localStorage` relies on the file-serving daemon's
  // verified canonical paths (`canonical_document_paths`), except synthetic brief IDs.
  const fileHostCanonicalPaths = useOwnerSupports(
    host ?? undefined,
    CANONICAL_DOCUMENT_PATHS_CAPABILITY,
  );
  const openers = useLinkOpeners(openDocument);

  const frame = useRef<HTMLIFrameElement>(null);
  const selection = useRef('');
  const activeSession = useRef<string | null>(null);
  const findSeq = useRef(0);
  const regexMatcher = useRef<ReturnType<typeof textMatcher> | null>(null);
  const activeFind = useRef<
    | {
        id: number;
        mode: 'literal';
        query: string;
        matchCase: boolean;
        cover: number;
        answered: boolean;
        onStatus: (status: FindStatus) => void;
      }
    | {
        id: number;
        mode: 'regex';
        pattern: RegExp;
        cover: number;
        answered: boolean;
        onStatus: (status: FindStatus) => void;
      }
    | null
  >(null);
  /** Pairs each page message with the trusted gesture in the frame that authorizes it. */
  const [gate] = useState(() => new GestureGate<ParsedPageMessage>());
  const [shown, setShown] = useState<ShownPreview | null>(null);
  /** The page's first reply, held while the stripe asks whether to allow the page. */
  const [asking, setAsking] = useState<PageReplyDraft | null>(null);
  const askingRef = useRef<PageReplyDraft | null>(null);
  /** A linked decision answer held for trusted host UI confirmation of the exact choice. */
  const [confirming, setConfirming] = useState<PageReplyDraft | null>(null);
  const confirmingRef = useRef<PageReplyDraft | null>(null);
  const unacceptedTimers = useRef(new Set<ReturnType<typeof setTimeout>>());
  const acceptedNonces = useRef(new Set<string>());
  useLayoutEffect(() => {
    askingRef.current = asking;
    confirmingRef.current = confirming;
  }, [asking, confirming]);
  /** Replies that could not be saved, kept for Retry. */
  const [failed, setFailed] = useState<PageReplyDraft[]>([]);
  /** The page passed the rate limit in this session: until when. */
  const [limited, setLimited] = useState<{ session: string; until: number } | null>(null);
  /** The page tried to reply in this session to a thread whose host cannot take it. */
  const [unsupported, setUnsupported] = useState<string | null>(null);
  /**
   * Replies on their way to the outbox, by preview session, each holding a
   * place should it fail.
   */
  const sending = useRef(new Map<string, number>());
  /** Replies this preview already told its page were dropped, so it hears that once. */
  const lapsed = useRef(new WeakSet<PageReplyDraft>());
  /** `sending` for the session shown, to draw from. */
  const [sendingShown, setSendingShown] = useState(0);
  const bumpSending = (session: string, by: number) => {
    const count = (sending.current.get(session) ?? 0) + by;
    if (count > 0) sending.current.set(session, count);
    else sending.current.delete(session);
    if (session === activeSession.current) setSendingShown(count);
  };
  const answersVersion = useSyncExternalStore(
    subscribePageGrants,
    pageGrantsVersion,
    pageGrantsVersion,
  );
  const here = pageReplies && shown && target ? shown : null;
  const grant = here && target ? grantOf(here, target.threadId) : null;
  const decision = grant ? pageDecision(grant) : undefined;
  const decisionPersisted = grant && decision ? pageDecisionPersisted(grant) : true;
  /** A reply still standing: its page shows, and its answer has not been reset since. */
  const standing = (draft: PageReplyDraft) =>
    !!shown && draft.session === shown.session && draft.epoch === pageEpoch(draft);
  const ofThisPage = (draft: PageReplyDraft) =>
    !!here && standing(draft) && draft.threadId === target?.threadId;
  const question =
    asking && !decision && (typedReplies || asking.skipOutbox) && ofThisPage(asking)
      ? asking
      : null;
  const pendingConfirm =
    confirming && (typedReplies || confirming.skipOutbox) && ofThisPage(confirming)
      ? confirming
      : null;
  const failedHere = failed.filter(ofThisPage);
  /** No place left: the page's next reply is refused until some are sent or dismissed. */
  const full = !!here && failedHere.length + sendingShown >= MAX_QUEUED_REPLIES;
  const limitedHere = here && limited?.session === here.session ? limited : null;
  const allowed = decision === 'always' && typedReplies;
  const sourcePath = path ?? name;
  const documentPath = previewDocumentPath(sourcePath, dir);
  const canonicalStatePath = canonicalPagePath(
    previewDocumentPath(resolvedPath || sourcePath, dir),
  );
  const stateThreadId = target?.threadId ?? thread;
  const syntheticBrief = syntheticIdentity && !dir && isBriefPagePath(canonicalStatePath);
  const briefId = syntheticBrief ? briefIdFromPagePath(canonicalStatePath) : undefined;
  const [programmaticBindings, setProgrammaticBindings] = useState<{
    session: string;
    ids: string[];
    cards: BriefCardDescriptor[];
  }>({ session: '', ids: [], cards: [] });
  const programmaticBindingsRef = useRef(programmaticBindings);
  useLayoutEffect(() => {
    programmaticBindingsRef.current = programmaticBindings;
  }, [programmaticBindings]);
  const hasBriefQuestions = useMemo(
    () =>
      syntheticBrief &&
      (html.includes('data-rp-questions') ||
        html.includes('RiverPilotBrief') ||
        (shown !== null &&
          programmaticBindings.session === shown.session &&
          (programmaticBindings.ids.length > 0 || programmaticBindings.cards.length > 0))),
    [syntheticBrief, html, shown, programmaticBindings],
  );
  const [fetchedResolved, setFetchedResolved] = useState<{
    threadId: string;
    items: NeedsHuman[];
  }>(() => ({
    threadId: stateThreadId ?? '',
    items:
      hasBriefQuestions && stateThreadId ? (resolvedDecisionsCache.get(stateThreadId) ?? []) : [],
  }));
  const [liveResolved, setLiveResolved] = useState<{ threadId: string; items: NeedsHuman[] }>({
    threadId: stateThreadId ?? '',
    items: [],
  });
  const seenNeedsByQuestion = useRef(new Map<string, NeedsHuman>());
  const prevOpenNeedIds = useRef<Set<string>>(new Set());
  const resolvedFetchSeq = useRef(0);

  // Remember open decision cards seen on this thread, or on another thread
  // that names this brief, so a live resolution arriving via `rowsStore` or
  // `outbox` stays linked with zero gap while `resolved_decisions` refreshes
  // in the background.
  const threadNeeds = useMemo(
    () =>
      syntheticBrief && stateThreadId && needsHuman?.length
        ? needsHuman.filter(
            (need) =>
              need.threadId === stateThreadId ||
              (briefId !== undefined && needLinksBrief(need, briefId, stateThreadId)),
          )
        : [],
    [syntheticBrief, stateThreadId, briefId, needsHuman],
  );
  const openNeedSignature = useMemo(
    () =>
      threadNeeds
        .filter((need) => !need.resolved && !need.dismissed)
        .map((need) => need.id)
        .sort()
        .join('\n'),
    [threadNeeds],
  );

  const refreshResolvedDecisions = useEffectEvent((tid: string) => {
    const seq = ++resolvedFetchSeq.current;
    // `brief` adds resolved cards on other threads that name this brief by
    // full ID; a daemon that predates it ignores it and answers for `tid` alone.
    // Each host answers for its own threads, so with linked hosts the others
    // (this window's daemon among them) are asked too, for their cards on
    // other threads.
    const input = { brief: briefId };
    const peers = resolvingPeers(hub);
    const owner =
      peerThreadsStore.get().find((peer) => peer.id === tid)?.host ||
      rowsStore.get().threads.get(tid)?.host ||
      selfHostId();
    const asked = peers ? [selfHostId(), ...peers.split('\n')].filter((h) => h !== owner) : [];
    const elsewhere = asked.map((host) =>
      workflow<NeedsHuman[]>(tid, 'resolved_decisions', { ...input, host }).then(
        (list) => (Array.isArray(list) ? list.filter((need) => need.threadId !== tid) : []),
        () => [],
      ),
    );
    void Promise.all([workflow<NeedsHuman[]>(tid, 'resolved_decisions', input), ...elsewhere]).then(
      ([owned, ...others]) => {
        if (seq !== resolvedFetchSeq.current || !Array.isArray(owned)) return;
        const list = [...owned];
        const seen = new Set(owned.map((need) => need.id));
        for (const need of others.flat()) {
          if (seen.has(need.id)) continue;
          seen.add(need.id);
          list.push(need);
        }
        setResolvedDecisionsCache(tid, list);
        if (stateThreadId === tid) {
          setFetchedResolved({ threadId: tid, items: list });
          // Drop live entries now covered by authoritative results (by `id` or
          // `questionId`), while retaining live user answers captured from peer
          // item events when an older linked owner lacks `RESOLVED_DECISIONS`
          // and returns `[]`.
          const fetchedIds = new Set(list.map((entry) => entry.id));
          const fetchedQids = new Set(
            list
              .map((entry) => entry.question?.id ?? entry.questionId)
              .filter((qid): qid is string => Boolean(qid)),
          );
          if (fetchedIds.size > 0 || fetchedQids.size > 0) {
            setLiveResolved((current) => {
              if (current.threadId !== tid || !current.items.length) return current;
              const kept = current.items.filter((entry) => {
                if (fetchedIds.has(entry.id)) return false;
                const qid = entry.question?.id ?? entry.questionId;
                return !(qid && fetchedQids.has(qid));
              });
              return kept.length === current.items.length
                ? current
                : { threadId: tid, items: kept };
            });
          }
        }
      },
      () => {
        // Older daemon or offline host: fall back cleanly to live `needsHuman` + `heldAnswers`.
      },
    );
  });

  useEffect(() => {
    if (!hasBriefQuestions || !stateThreadId) return;
    seenNeedsByQuestion.current.clear();
    prevOpenNeedIds.current = new Set();
    refreshResolvedDecisions(stateThreadId);
    return rowsStore.onChanges((changes) => {
      const candidateItems: Item[] = [...changes.items];
      for (const ev of changes.events) {
        if (ev.body?.kind === 'item' && isPlainObject(ev.body.item)) {
          candidateItems.push(ev.body.item as unknown as Item);
        }
      }
      let sawResolvedQuestion = false;
      for (const item of candidateItems) {
        if (item.kind !== 'question' || item.state !== 'resolved') continue;
        // Another thread's question counts only as a linked card seen naming this brief.
        const prior = seenNeedsByQuestion.current.get(item.id);
        if (item.threadId !== stateThreadId && item.threadId !== prior?.threadId) continue;
        sawResolvedQuestion = true;
        // Agent withdrawals (`resolve_need`) and replacements set `request.skipReason`
        // with a synthetic skipped answer. Record withdrawals under `prior.id` and
        // replacements under `decision:${prior.threadId}:replaced:${item.id}`
        // (matching `Store::resolved_decisions`) so live and fetched records
        // share one identity without colliding with the new open replacement card.
        const skipReason = item.request?.skipReason;
        const isReplacement = Boolean(skipReason && skipReason.includes('replaced'));
        if (prior) {
          const resolvedNeed: NeedsHuman = {
            ...prior,
            id: isReplacement ? `decision:${prior.threadId}:replaced:${item.id}` : prior.id,
            question: item,
            resolved: true,
            resolution: skipReason
              ? 'resolved_by_thread'
              : item.request?.dismissed
                ? 'not answered'
                : 'answered',
            resolvedAt: item.doneAt ?? new Date().toISOString(),
            answer: skipReason
              ? undefined
              : item.request?.dismissed
                ? { selected: [], text: '', skipped: true }
                : item.request?.questions?.[0]?.answer,
          };
          setLiveResolved((current) => {
            const base = current.threadId === stateThreadId ? current.items : [];
            return {
              threadId: stateThreadId,
              items: [...base.filter((entry) => entry.id !== resolvedNeed.id), resolvedNeed],
            };
          });
        }
      }
      // Any thread loading again from a snapshot may be a linked host coming
      // back with cards on its threads.
      const snapshotReloaded =
        changes.everything === true ||
        Boolean(changes.reloaded?.length) ||
        Boolean(
          changes.touched.get('items')?.has(stateThreadId) &&
            changes.items.length === 0 &&
            changes.events.length === 0,
        );
      if (sawResolvedQuestion || snapshotReloaded) refreshResolvedDecisions(stateThreadId);
    });
  }, [hasBriefQuestions, stateThreadId, briefId]);

  // A linked host coming up holds cards this brief may not have heard of yet.
  const peers = useSyncExternalStore(
    subscribeHosts,
    () => resolvingPeers(hub),
    () => resolvingPeers(hub),
  );
  const askedPeers = useRef(peers);
  useEffect(() => {
    if (askedPeers.current === peers) return;
    askedPeers.current = peers;
    if (hasBriefQuestions && stateThreadId) refreshResolvedDecisions(stateThreadId);
  }, [peers, hasBriefQuestions, stateThreadId]);

  useEffect(() => {
    if (!hasBriefQuestions || !stateThreadId) return;
    const currentOpen = new Set<string>();
    for (const need of threadNeeds) {
      const qid = need.question?.id ?? need.questionId ?? need.itemId;
      if (qid) seenNeedsByQuestion.current.set(qid, need);
      if (!need.resolved && !need.dismissed) currentOpen.add(need.id);
    }
    let dropped = false;
    for (const priorId of prevOpenNeedIds.current) {
      if (!currentOpen.has(priorId)) {
        dropped = true;
        break;
      }
    }
    prevOpenNeedIds.current = currentOpen;
    if (dropped) refreshResolvedDecisions(stateThreadId);
  }, [hasBriefQuestions, stateThreadId, threadNeeds, openNeedSignature]);

  const activeFetchedResolved = useMemo(
    () =>
      hasBriefQuestions && stateThreadId
        ? fetchedResolved.threadId === stateThreadId
          ? fetchedResolved.items
          : (resolvedDecisionsCache.get(stateThreadId) ?? [])
        : [],
    [hasBriefQuestions, stateThreadId, fetchedResolved],
  );
  const activeLiveResolved = useMemo(
    () =>
      hasBriefQuestions && stateThreadId && liveResolved.threadId === stateThreadId
        ? liveResolved.items
        : [],
    [hasBriefQuestions, stateThreadId, liveResolved],
  );
  // This thread and the threads of cards elsewhere that name this brief: their
  // outbox answers show in the brief.
  const linkedThreadIds = useMemo(() => {
    if (!hasBriefQuestions || !stateThreadId) return [];
    const ids = new Set([stateThreadId]);
    for (const need of [...threadNeeds, ...activeFetchedResolved]) {
      if (briefId && needLinksBrief(need, briefId, stateThreadId)) ids.add(need.threadId);
    }
    return [...ids];
  }, [hasBriefQuestions, stateThreadId, briefId, threadNeeds, activeFetchedResolved]);
  const heldAnswers = useThreadHeldAnswerValues(linkedThreadIds);

  const briefCardDescriptors = useMemo(() => {
    const prog =
      shown && programmaticBindings.session === shown.session ? programmaticBindings.cards : [];
    // Once the iframe runtime has registered its mounted cards (covering both
    // programmatic and declarative cards with their exact allocated `cardId`s),
    // prefer that authoritative list over static HTML extraction so mixed
    // mounts never duplicate or collide on anonymous `card-1` IDs.
    if (prog.length > 0) return prog;
    const base = hasBriefQuestions ? extractBriefCardDescriptors(html) : [];
    return base.length ? base : undefined;
  }, [hasBriefQuestions, html, shown, programmaticBindings]);
  const explicitDecisionIds = useMemo(() => {
    const base = hasBriefQuestions ? new Set(extractBriefExplicitDecisionIds(html)) : new Set<string>();
    if (shown && programmaticBindings.session === shown.session) {
      for (const id of programmaticBindings.ids) base.add(id);
    }
    return base.size > 0 ? base : undefined;
  }, [hasBriefQuestions, html, shown, programmaticBindings]);

  // A card gone from Needs you may still have an answer the host refuses: the
  // question IDs the brief holds (synced this session, or registered from its
  // saved answers after a reload) keep that refusal reaching it.
  const refusedQuestionIds = useThreadRefusedAnswerQuestionIds(
    linkedThreadIds,
    explicitDecisionIds,
  );
  const decisionSyncEntries = useMemo(() => {
    if (!hasBriefQuestions || !briefId || !stateThreadId) return [];
    // Live resolved items from `rowsStore` / `rowsStore.peer` supersede a lagging
    // open `needsHuman` snapshot of the exact same `question.id` immediately.
    const liveByQuestionId = new Map<string, NeedsHuman>();
    for (const resolved of activeLiveResolved) {
      const qid = resolved.question?.id ?? resolved.questionId;
      if (qid) liveByQuestionId.set(qid, resolved);
    }
    const effectiveThreadNeeds = threadNeeds.map((need) => {
      const qid = need.question?.id ?? need.questionId;
      return !need.resolved && qid && liveByQuestionId.has(qid) ? liveByQuestionId.get(qid)! : need;
    });
    const combined = [...effectiveThreadNeeds, ...activeLiveResolved, ...activeFetchedResolved];
    return buildDecisionSyncEntries(
      briefId,
      stateThreadId,
      combined,
      heldAnswers,
      explicitDecisionIds,
      refusedQuestionIds,
    );
  }, [
    hasBriefQuestions,
    briefId,
    stateThreadId,
    threadNeeds,
    activeLiveResolved,
    activeFetchedResolved,
    heldAnswers,
    explicitDecisionIds,
    refusedQuestionIds,
  ]);

  const decisionSyncKey = useMemo(
    () => (decisionSyncEntries.length ? JSON.stringify(decisionSyncEntries) : ''),
    [decisionSyncEntries],
  );
  const decisionSyncEntriesRef = useRef(decisionSyncEntries);
  useLayoutEffect(() => {
    decisionSyncEntriesRef.current = decisionSyncEntries;
  }, [decisionSyncEntries]);

  // Retain every native `questionId` ever synced to this brief session so an
  // implicitly linked question whose need disappears on a snapshot-only
  // reconnect still receives its refusal invalidation from `refusedQuestionIds`.
  useEffect(() => {
    if (!shown || !decisionSyncEntries.length) return;
    const syncedQids: string[] = [];
    for (const entry of decisionSyncEntries) {
      if (entry.questionId) syncedQids.push(entry.questionId);
    }
    if (!syncedQids.length) return;
    setProgrammaticBindings((prev) => {
      const baseIds = prev.session === shown.session ? prev.ids : [];
      const baseSet = new Set(baseIds);
      const added = syncedQids.filter((id) => !baseSet.has(id));
      if (!added.length) return prev;
      const mergedIds = [...baseIds, ...added].slice(0, 128);
      const baseCards = prev.session === shown.session ? prev.cards : [];
      const next = { session: shown.session, ids: mergedIds, cards: baseCards };
      programmaticBindingsRef.current = next;
      return next;
    });
  }, [shown, decisionSyncEntries]);

  const storageAllowed =
    allowScripts &&
    pageStateEnabled &&
    (syntheticBrief || fileHostCanonicalPaths) &&
    Boolean(stateThreadId);
  const storageThreadId = storageAllowed ? stateThreadId : undefined;
  const storagePath = storageAllowed ? canonicalStatePath : undefined;

  useLayoutEffect(
    () => () => {
      for (const timer of unacceptedTimers.current) clearTimeout(timer);
      unacceptedTimers.current.clear();
      for (const abandoned of [askingRef.current, confirmingRef.current]) {
        if (abandoned?.nonce) {
          recordNonceAck(
            ackDocKey(abandoned.threadId, abandoned.host, abandoned.path),
            'dismissed',
            abandoned.nonce,
            abandoned.session,
          );
        }
      }
    },
    [],
  );

  const reportOpenError = useEffectEvent((error: unknown) => report(error, thread));

  useLayoutEffect(() => {
    let cancelled = false;
    const args =
      allowScripts && allowImages ? fileArgs(dir ?? '', host === null ? null : { host }) : null;
    void invoke<PreviewOpen>('page_preview_open', {
      html,
      cwd: args?.cwd || null,
      host: args?.host ?? null,
      ...(allowScripts ? {} : { allowScripts: false }),
      ...(allowImages ? {} : { allowImages: false }),
      ...(storageThreadId && storagePath
        ? {
            storage: {
              host: host ?? null,
              threadId: storageThreadId,
              canonicalPath: storagePath,
            },
          }
        : {}),
    }).then(
      (opened) => {
        if (cancelled) {
          void invoke('page_preview_close', { session: opened.session }).catch((error: unknown) =>
            console.debug('closing cancelled preview session', opened.session, error),
          );
          return;
        }
        activeSession.current = opened.session;
        selection.current = '';
        gate.reset(Date.now());
        setAsking((held) => (held?.session === opened.session ? held : null));
        setConfirming((held) => (held?.session === opened.session ? held : null));
        setFailed((list) => list.filter((draft) => draft.session === opened.session));
        setLimited(null);
        setUnsupported(null);
        setSendingShown(sending.current.get(opened.session) ?? 0);
        setShown({
          ...opened,
          name,
          path: documentPath,
          host,
        });
      },
      (error: unknown) => {
        if (!cancelled) reportOpenError(error);
      },
    );
    return () => {
      cancelled = true;
    };
  }, [
    html,
    dir,
    host,
    name,
    allowScripts,
    allowImages,
    documentPath,
    storageThreadId,
    storagePath,
    gate,
  ]);

  // Close each displayed preview session after React commits its iframe unmount.
  const shownSession = shown?.session;
  useEffect(() => {
    if (!shownSession) return;
    return () => {
      if (activeSession.current === shownSession) activeSession.current = null;
      void invoke('page_preview_close', { session: shownSession }).catch((error: unknown) =>
        console.debug('closing preview session', shownSession, error),
      );
    };
  }, [shownSession]);

  const handleLink = useEffectEvent((href: string, external = false) => {
    const linkOpeners = external ? { ...openers, externalBrowser: true } : openers;
    if (!opensLink(href, linkOpeners)) return;
    void openLink(href, linkOpeners).catch((error: unknown) => report(error, thread));
  });

  const acknowledge = (
    session: string,
    status: PageAck,
    nonce?: string,
    recordKey?: string,
    clearPending = false,
    payloadKey?: string,
    card?: BriefCardRecoveryMeta,
    linkedNeeds?: readonly PendingLinkedNeed[],
    chatDelivered = false,
    stableKey?: string,
  ) => {
    if (recordKey && nonce)
      recordNonceAck(
        recordKey,
        status,
        nonce,
        session,
        clearPending,
        payloadKey,
        card,
        linkedNeeds,
        chatDelivered,
        stableKey,
      );
    if (activeSession.current !== session) return;
    frame.current?.contentWindow?.postMessage(
      {
        type: 'river-pilot.ack',
        status,
        ...(nonce ? { nonce } : {}),
        ...((status === 'failed' || status === 'dismissed') && chatDelivered
          ? { chatDelivered: true }
          : {}),
        ...(card
          ? {
              cardId: card.cardId,
              cardAction: card.cardAction,
              ...(card.cardFp ? { cardFp: card.cardFp } : {}),
            }
          : {}),
      },
      '*',
    );
  };

  const checkLinkedResolutionStatus = (
    draft: PageReplyDraft,
    resolution: MatchedDecisionResolution,
  ): 'open' | 'already_matched' | 'stale_conflict' => {
    if (resolution.kind === 'answer') {
      const matchingNeed = threadNeeds.find((need) => need.id === resolution.need.id);
      if (matchingNeed && !matchingNeed.resolved && !matchingNeed.dismissed) {
        if (
          matchingNeed.version !== resolution.need.version ||
          matchingNeed.question?.id !== resolution.questionItemId
        ) {
          return 'stale_conflict';
        }
      }
      const synced = decisionSyncEntriesRef.current.find(
        (entry) => entry.needId === resolution.need.id,
      );
      const expectedFirst = Object.values(resolution.answers)[0];
      const syncedIsAuthoritativeNonOpen =
        synced !== undefined && synced.state !== 'open' && !heldAnswers.has(resolution.questionItemId);
      if (syncedIsAuthoritativeNonOpen) {
        if (synced.state === 'withdrawn') return 'stale_conflict';
        return singleAnswerMatches(
          synced.answer ??
            (synced.state === 'skipped' || synced.state === 'dismissed'
              ? { selected: [], text: '', skipped: true }
              : undefined),
          expectedFirst,
        )
          ? 'already_matched'
          : 'stale_conflict';
      }
      const outboxState = answerSnapshot(resolution.need.threadId, resolution.questionItemId);
      if (outboxState?.state === 'saving' || outboxState?.state === 'waiting') {
        return answerMapsMatch(outboxState.answers, resolution.answers)
          ? 'already_matched'
          : 'stale_conflict';
      }
      if (
        matchingNeed &&
        !matchingNeed.resolved &&
        !matchingNeed.dismissed &&
        matchingNeed.question?.state === 'pending'
      ) {
        return 'open';
      }
      if (outboxState?.state === 'refused') return 'stale_conflict';
      if (draft.submittedResolutionIds?.has(resolution.questionItemId)) return 'already_matched';
      return 'stale_conflict';
    }
    const matchingNeed = threadNeeds.find((need) => need.id === resolution.need.id);
    if (matchingNeed && !matchingNeed.resolved && !matchingNeed.dismissed) {
      return matchingNeed.version === resolution.need.version ? 'open' : 'stale_conflict';
    }
    if (draft.submittedResolutionIds?.has(resolution.need.id)) return 'already_matched';
    const synced = decisionSyncEntriesRef.current.find(
      (entry) => entry.needId === resolution.need.id,
    );
    if (synced && (synced.state === 'dismissed' || synced.state === 'skipped')) {
      return 'already_matched';
    }
    return 'stale_conflict';
  };

  /**
   * Saves `draft` to the outbox as a page reply, within the rate limit. The
   * page hears `sent` once it is saved, `limited` past the limit, and `failed`
   * when saving failed, the reply then kept for Retry. False when it did not go.
   */
  const send = (draft: PageReplyDraft): boolean => {
    if (!shown) return false;
    const docKey = ackDocKey(draft.threadId, draft.host, draft.path);
    const payloadKey = replyPayloadKey(draft.text, draft.data);
    const stableKey = draft.stablePayloadKey;
    const cardMeta = parseCardMeta(draft.data);
    if (draft.nonce) {
      loadCompletedNonceAcks();
      const completedHit = completedNonceAcks
        .get(docKey)
        ?.find(
          (entry) =>
            entry.nonce === draft.nonce &&
            entry.status === 'sent' &&
            ledgerKeyMatches(entry, payloadKey, stableKey) &&
            !hasUnsettledLinkedNeeds(draft.threadId, entry.linkedNeeds, threadNeeds),
        );
      if (completedHit) {
        setFailed((list) => list.filter((kept) => kept.nonce !== draft.nonce));
        acknowledge(
          draft.session,
          'sent',
          draft.nonce,
          docKey,
          true,
          payloadKey,
          cardMeta,
          completedHit.linkedNeeds,
          completedHit.chatDelivered === true,
          stableKey ?? completedHit.stableKey,
        );
        return true;
      }
      // If a previous attempt already delivered the chat half before a crash
      // and a linked-answer refusal downgraded the ack to `failed`, do not
      // resend the chat reply on retry.
      if (
        !draft.skipOutbox &&
        completedNonceAcks
          .get(docKey)
          ?.some(
            (entry) =>
              entry.nonce === draft.nonce &&
              entry.chatDelivered === true &&
              ledgerKeyMatches(entry, payloadKey, stableKey),
          )
      ) {
        draft.chatSubmitted = true;
      }
    }
    if (draft.nonce && inFlightNonces.get(docKey)?.has(draft.nonce)) {
      return true;
    }
    if (!pageReplyRateLimiter.record(draft.key)) {
      setLimited({ session: draft.session, until: pageReplyRateLimiter.retryAt(draft.key) });
      acknowledge(draft.session, 'limited', draft.nonce, docKey, false, payloadKey, cardMeta);
      return false;
    }
    let requestId = draft.id;
    const linkedNeedsForPending: PendingLinkedNeed[] | undefined = draft.allLinkedResolutions?.length
      ? draft.allLinkedResolutions.map((resolution) => ({
          needId: resolution.need.id,
          ...(resolution.kind === 'answer' ? { questionItemId: resolution.questionItemId } : {}),
          threadId: resolution.need.threadId,
        }))
      : undefined;
    if (draft.nonce) {
      if (deletedAckThreads.has(draft.threadId)) {
        acknowledge(draft.session, 'failed', draft.nonce, docKey, false, payloadKey, cardMeta);
        return false;
      }
      if (!draft.skipOutbox) {
        requestId =
          getOrRecordNonceRequestId(
            docKey,
            draft.nonce,
            payloadKey,
            cardMeta,
            linkedNeedsForPending,
            stableKey,
          ) ?? draft.id;
      }
    }
    const existingOutbox = draft.skipOutbox
      ? undefined
      : outboxSnapshot(draft.threadId).find((entry) => entry.item.id === requestId);
    if (existingOutbox?.state === 'saving') {
      return true;
    }
    const hasLinkedResolutions = Boolean(
      draft.allLinkedResolutions?.length || draft.linkedResolutions?.length,
    );
    if (existingOutbox && existingOutbox.state !== 'failed' && !hasLinkedResolutions) {
      if (draft.nonce) {
        setFailed((list) => list.filter((kept) => kept.nonce !== draft.nonce));
      }
      acknowledge(draft.session, 'sent', draft.nonce, docKey, true, payloadKey, cardMeta);
      return true;
    }
    bumpSending(draft.session, 1);
    addInFlightNonce(docKey, draft.nonce);
    // The machine the file is on, named outright so the reply's source opens there.
    const recordedHost = shown.host ?? (selfHostId() || undefined);
    const runDraft = async () => {
      const submittedLinked: MatchedDecisionResolution[] = [];
      const submittedAnswerIds = new Map<string, string>();
      const candidateResolutions = draft.allLinkedResolutions ?? draft.linkedResolutions ?? [];
      if (candidateResolutions.length) {
        const remaining: MatchedDecisionResolution[] = [];
        let firstError: unknown;
        for (const resolution of candidateResolutions) {
          const status = checkLinkedResolutionStatus(draft, resolution);
          if (status === 'stale_conflict') {
            throw new StaleLinkedDecisionError(
              'Decision was already updated or answered differently.',
            );
          }
          if (status === 'already_matched') {
            submittedLinked.push(resolution);
            continue;
          }
          removeCompletedLinkedQuestion(docKey, draft.nonce, resolution.briefQuestionId);
          try {
            if (resolution.kind === 'answer') {
              const answerId = await actions.answer(
                resolution.need.threadId,
                resolution.questionItemId,
                resolution.answers,
              );
              if (typeof answerId === 'string' && answerId) {
                submittedAnswerIds.set(resolution.questionItemId, answerId);
              }
              (draft.submittedResolutionIds ??= new Set()).add(resolution.questionItemId);
            } else {
              await actions.act({
                action: 'dismiss_need',
                id: resolution.need.threadId,
                need: resolution.need.id,
                version: resolution.need.version,
              });
              (draft.submittedResolutionIds ??= new Set()).add(resolution.need.id);
            }
            submittedLinked.push(resolution);
            recordCompletedLinkedQuestion(docKey, draft.nonce, resolution);
          } catch (error) {
            remaining.push(resolution);
            if (firstError === undefined) firstError = error;
          }
        }
        draft.linkedResolutions = remaining;
        if (firstError !== undefined) throw firstError;
      }
      if (!draft.skipOutbox && !draft.chatSubmitted) {
        if (existingOutbox && existingOutbox.state !== 'failed') {
          draft.chatSubmitted = true;
        } else if (existingOutbox?.state === 'failed') {
          await retrySubmission(requestId);
          draft.chatSubmitted = true;
        } else {
          await submitOutbox(
            {
              id: requestId,
              threadId: draft.threadId,
              prompt: `From ${shown.name}: ${draft.text}`,
              skills: [],
              attachments: [],
              delivery: 'steer',
              page: {
                ...(recordedHost ? { host: recordedHost } : {}),
                path: shown.path,
                sha256: shown.sha256,
                text: draft.text,
                ...(draft.data !== undefined ? { data: draft.data } : {}),
                // The user allowed the page, not this text, which they never saw.
                reviewed: false,
              },
            },
            null,
          );
          draft.chatSubmitted = true;
        }
      }
      // Revalidate every submitted linked answer before acknowledging `sent`:
      // another client may have answered differently (or the owner may have
      // refused and cleaned up the outbox entry) while chat was saving.
      const refusedNow: MatchedDecisionResolution[] = [];
      for (const resolution of submittedLinked) {
        if (resolution.kind !== 'answer') continue;
        const answerId = submittedAnswerIds.get(resolution.questionItemId);
        const wasRefused =
          (answerId !== undefined && answerRefused(answerId)) ||
          answerSnapshot(resolution.need.threadId, resolution.questionItemId)?.state === 'refused';
        const postStatus = checkLinkedResolutionStatus(draft, resolution);
        if (postStatus === 'stale_conflict') {
          removeCompletedLinkedQuestion(docKey, draft.nonce, resolution.briefQuestionId);
          throw new StaleLinkedDecisionError(
            'Decision was already updated or answered differently.',
          );
        }
        if (wasRefused) {
          refusedNow.push(resolution);
        }
      }
      if (refusedNow.length > 0) {
        for (const resolution of refusedNow) {
          removeCompletedLinkedQuestion(docKey, draft.nonce, resolution.briefQuestionId);
        }
        draft.linkedResolutions = refusedNow;
        draft.skipOutbox = true;
        throw new Error('Linked decision answer was refused by the thread host.');
      }
    };
    void runDraft().then(
      () => {
        bumpSending(draft.session, -1);
        removeInFlightNonce(docKey, draft.nonce);
        if (draft.nonce) {
          setFailed((list) => list.filter((kept) => kept.nonce !== draft.nonce));
        }
        acknowledge(
          draft.session,
          'sent',
          draft.nonce,
          docKey,
          true,
          payloadKey,
          cardMeta,
          linkedNeedsForPending,
          draft.chatSubmitted === true,
          stableKey,
        );
      },
      (error: unknown) => {
        bumpSending(draft.session, -1);
        removeInFlightNonce(docKey, draft.nonce);
        if (error instanceof StaleLinkedDecisionError) {
          acknowledge(
            draft.session,
            'dismissed',
            draft.nonce,
            docKey,
            !draft.chatSubmitted,
            payloadKey,
            cardMeta,
            linkedNeedsForPending,
            draft.chatSubmitted === true,
            stableKey,
          );
          return;
        }
        report(error, draft.threadId);
        // A reset of the page's answer while it was on its way dropped it: the
        // page hears so, and nothing is kept for Retry.
        if (draft.epoch !== pageEpoch(draft)) {
          lapsed.current.add(draft);
          acknowledge(draft.session, 'dismissed', draft.nonce, docKey, true, payloadKey, cardMeta);
          return;
        }
        // Kept for Retry; bytes the preview no longer shows take none of its
        // places, and replies a reset dropped go as this one comes.
        if (draft.session === activeSession.current)
          setFailed((list) => [
            ...list.filter(
              (kept) =>
                kept.session === draft.session &&
                kept.epoch === pageEpoch(kept) &&
                (!draft.nonce || kept.nonce !== draft.nonce),
            ),
            draft,
          ]);
        acknowledge(
          draft.session,
          'failed',
          draft.nonce,
          docKey,
          false,
          payloadKey,
          cardMeta,
          linkedNeedsForPending,
          draft.chatSubmitted === true,
          stableKey,
        );
      },
    );
    return true;
  };

  /**
   * Takes a page message a gesture authorized, while replies are on, the frame
   * shows that session, and the frame has the keyboard.
   */
  const accept = useEffectEvent((message: ParsedPageMessage, session: string) => {
    const targetFrame = frame.current;
    if (!pageReplies || !shown || shown.session !== session || !targetFrame) return;
    if (document.activeElement !== targetFrame) return;
    if (message.type === 'river-pilot.open') {
      handleLink(message.url);
      return;
    }
    const nonce = message.nonce;
    if (nonce) acceptedNonces.current.add(nonce);
    if (!target || target.locked) {
      if (nonce) acknowledge(session, 'failed', nonce);
      return;
    }
    const answer = pageDecision(grantOf(shown, target.threadId));
    // Never: the page's replies are ignored, without a word, until allowed again.
    if (answer === 'never') {
      acknowledge(session, 'dismissed', nonce);
      return;
    }
    // Direction 2: When a Rich HTML brief submits `<section data-rp-questions>`
    // (`send` or `ignore`) whose questions match open Needs-you decision card(s)
    // on `target.threadId`, resolve those decision cards natively via
    // `actions.answer` / `dismiss_need` (through the same Always/Never consent,
    // lock, and rate-limit gates) so DecisionDock & Needs you close immediately
    // without sending a duplicate `From <brief>:` outbox message.
    const docKeyForMatch = ackDocKey(target.threadId, shown.host, shown.path);
    const completedIds = new Set(
      getCompletedLinkedQuestions(docKeyForMatch, nonce, target.threadId, threadNeeds),
    );
    if (
      message.type === 'river-pilot.reply' &&
      isPlainObject(message.data) &&
      Array.isArray(message.data.completedQuestionIds)
    ) {
      for (const id of message.data.completedQuestionIds) {
        if (typeof id === 'string' && id.trim()) completedIds.add(id.trim());
      }
    }
    const linkedMatch =
      syntheticBrief &&
      briefId &&
      message.type === 'river-pilot.reply' &&
      (message.action === 'send' || message.action === 'ignore')
        ? matchBriefSubmissionToOpenNeeds(
            briefId,
            target.threadId,
            message.action,
            message.data,
            [...threadNeeds, ...activeLiveResolved, ...activeFetchedResolved],
            heldAnswers,
            completedIds,
            briefCardDescriptors,
          )
        : null;
    if (
      message.type === 'river-pilot.reply' &&
      linkedMatch &&
      linkedMatch.matchedCount === 0 &&
      linkedMatch.skippedCompletedCount > 0 &&
      linkedMatch.unmatched.length === 0 &&
      !linkedMatch.unattachedNote
    ) {
      const payloadKey = replyPayloadKey(message.text, message.data);
      const cardMeta = parseCardMeta(message.data);
      acknowledge(session, 'sent', nonce, docKeyForMatch, true, payloadKey, cardMeta);
      return;
    }
    const isFullyLinked = Boolean(
      message.type === 'river-pilot.reply' &&
        linkedMatch &&
        linkedMatch.matchedCount > 0 &&
        linkedMatch.unmatched.length === 0 &&
        !linkedMatch.unattachedNote,
    );
    if (!typedReplies && !isFullyLinked) {
      setUnsupported(session);
      if (nonce) acknowledge(session, 'failed', nonce);
      return;
    }
    const explained =
      message.type === 'river-pilot.explain'
        ? formatExplainReply(shown.name, message.questions, message.text, {
            cardId: message.cardId,
            cardFp: message.cardFp,
          })
        : null;
    const mixedUnmatched =
      linkedMatch &&
      (linkedMatch.matchedCount > 0 || linkedMatch.skippedCompletedCount > 0) &&
      (linkedMatch.unmatched.length > 0 || Boolean(linkedMatch.unattachedNote)) &&
      message.type === 'river-pilot.reply' &&
      (message.action === 'send' || message.action === 'ignore')
        ? formatUnmatchedBriefReply(message.action, linkedMatch)
        : null;
    const replyText = explained
      ? explained.text
      : mixedUnmatched
        ? mixedUnmatched.text
        : (message as { text: string }).text;
    const rawReplyData = explained
      ? explained.data
      : mixedUnmatched
        ? mixedUnmatched.data
        : message.type === 'river-pilot.reply' && message.action === 'ignore'
          ? {
              ...(isPlainObject(message.data) ? message.data : {}),
              action: 'ignore',
              skipped: true,
            }
          : message.type === 'river-pilot.reply' && message.action && isPlainObject(message.data)
            ? { action: message.action, ...message.data }
            : message.type === 'river-pilot.reply'
              ? message.data
              : undefined;
    const replyData =
      rawReplyData !== undefined &&
      !explained &&
      message.type === 'river-pilot.reply' &&
      new TextEncoder().encode(JSON.stringify(rawReplyData)).length > MAX_PAGE_REPLY_DATA_BYTES
        ? message.data
        : rawReplyData;
    const stablePayloadKey =
      message.type === 'river-pilot.reply'
        ? stableReplyPayloadKey(message.text, message.data)
        : undefined;
    const draft: PageReplyDraft = {
      id: crypto.randomUUID(),
      session,
      key: keyOf(shown),
      threadId: target.threadId,
      host: shown.host,
      path: shown.path,
      epoch: pageEpoch(grantOf(shown, target.threadId)),
      text: replyText,
      ...(replyData !== undefined ? { data: replyData } : {}),
      ...(nonce ? { nonce } : {}),
      ...(stablePayloadKey ? { stablePayloadKey } : {}),
      ...(linkedMatch && linkedMatch.matchedCount > 0
        ? {
            linkedResolutions: [...linkedMatch.resolutions],
            allLinkedResolutions: [...linkedMatch.resolutions],
            ...(isFullyLinked ? { skipOutbox: true } : {}),
          }
        : {}),
    };
    const placesTaken = failedHere.length + (sending.current.get(session) ?? 0);
    // Native Needs-you decision answers ALWAYS require trusted host UI review
    // of the exact matched decision(s) and chosen answer(s), even if the brief
    // already holds a reply-only `Always` grant.
    if (draft.linkedResolutions?.length) {
      if ((asking && ofThisPage(asking)) || (confirming && ofThisPage(confirming))) {
        if (nonce) acknowledge(session, 'dismissed', nonce);
        return;
      }
      if (placesTaken >= MAX_QUEUED_REPLIES) {
        if (nonce) acknowledge(session, 'failed', nonce);
        return;
      }
      setConfirming(draft);
      return;
    }
    if (answer === 'always') {
      if (placesTaken >= MAX_QUEUED_REPLIES) {
        if (nonce) acknowledge(session, 'failed', nonce);
        return;
      }
      send(draft);
      return;
    }
    // Unanswered: the first reply waits for the answer, and later ones until then are not taken.
    if ((asking && ofThisPage(asking)) || (confirming && ofThisPage(confirming))) {
      if (nonce) acknowledge(session, 'dismissed', nonce);
      return;
    }
    if (placesTaken >= MAX_QUEUED_REPLIES) {
      if (nonce) acknowledge(session, 'failed', nonce);
      return;
    }
    setAsking(draft);
  });

  const scrolled = useEffectEvent((top: number) => {
    if (scrollKey) rememberScroll(scrollKey, top);
  });

  /** A trusted gesture the isolated world saw in the frame at `at`. */
  const gestured = useEffectEvent((session: string, at: number) => {
    if (!pageReplies || !shown || shown.session !== session) return;
    if (document.activeElement !== frame.current) return;
    const message = gate.gesture(at, Date.now());
    if (message) accept(message, session);
  });

  useLayoutEffect(() => {
    if (!shown) return;
    return onPagePreview(shown.session, (event) => {
      if (event.kind === 'link') handleLink(event.href, event.external === true);
      else if (event.kind === 'selection') selection.current = event.text;
      else if (event.kind === 'scroll') scrolled(event.top);
      else if (event.kind === 'interact') {
        if (frame.current?.closest('.document-pane')) {
          window.dispatchEvent(new Event(WORKSPACE_FRAME_INTERACT));
        }
        gestured(event.session, event.at);
      } else if (event.kind === 'escape') {
        if (frame.current && document.activeElement === frame.current) {
          window.dispatchEvent(
            new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
          );
        }
      } else if (event.kind === 'find') {
        const current = activeFind.current;
        if (current && current.id === event.id) {
          current.answered = true;
          current.onStatus({
            count: event.count,
            current: event.current,
            more: event.more === true,
          });
        }
      } else if (event.kind === 'find_text') {
        const current = activeFind.current;
        if (!current || current.mode !== 'regex' || current.id !== event.id) return;
        const matcher = (regexMatcher.current ??= textMatcher());
        const textIndex = {
          text: event.text,
          nodes: [],
          starts: [],
          lengths: [],
          data: [],
          maps: [],
        } satisfies TextIndex;
        void matcher.find(current.pattern, [{ key: event.revision, index: textIndex }]).then(
          (outcome) => {
            if (activeFind.current !== current) return;
            if (!outcome) return;
            if ('error' in outcome) {
              current.answered = true;
              if (activeSession.current === shown.session) {
                frame.current?.contentWindow?.postMessage({ type: 'river-pilot.findClear' }, '*');
              }
              current.onStatus(outcome);
              return;
            }
            const first = outcome[0];
            if (activeSession.current !== shown.session) return;
            frame.current?.contentWindow?.postMessage(
              {
                type: 'river-pilot.findApply',
                id: current.id,
                revision: event.revision,
                offsets: first?.offsets ?? [],
                more: Boolean(first?.more) || event.truncated === true,
                cover: current.cover,
              },
              '*',
            );
          },
          (error: unknown) => {
            if (activeFind.current !== current) return;
            current.answered = true;
            current.onStatus({ error: 'Find failed' });
            void report(error);
          },
        );
      }
    });
  }, [shown]);

  useLayoutEffect(() => {
    const targetFrame = frame.current;
    if (!targetFrame || !shown) return;
    activeFind.current = null;
    const post = (message: Record<string, unknown>) => {
      if (activeSession.current !== shown.session || frame.current !== targetFrame) return;
      targetFrame.contentWindow?.postMessage(message, '*');
    };
    const clear = () => {
      activeFind.current = null;
      regexMatcher.current?.dispose();
      regexMatcher.current = null;
      post({ type: 'river-pilot.findClear' });
    };
    const unregister = registerFrameFind(targetFrame, {
      search(query, options, pattern, { cover }, onStatus) {
        const id = ++findSeq.current;
        if (!options.regex) {
          regexMatcher.current?.dispose();
          regexMatcher.current = null;
          const entry = {
            id,
            mode: 'literal' as const,
            query,
            matchCase: options.matchCase,
            cover,
            answered: false,
            onStatus,
          };
          activeFind.current = entry;
          post({
            type: 'river-pilot.find',
            id,
            query,
            matchCase: options.matchCase,
            cover,
          });
          return () => {
            if (activeFind.current === entry) activeFind.current = null;
          };
        }
        const entry = {
          id,
          mode: 'regex' as const,
          pattern,
          cover,
          answered: false,
          onStatus,
        };
        activeFind.current = entry;
        post({ type: 'river-pilot.findRead', id, cover });
        return () => {
          if (activeFind.current === entry) {
            activeFind.current = null;
            regexMatcher.current?.dispose();
            regexMatcher.current = null;
          }
        };
      },
      step(delta, { cover }) {
        const current = activeFind.current;
        if (!current) return;
        current.cover = cover;
        post({ type: 'river-pilot.findStep', id: current.id, delta, cover });
      },
      clear,
    });
    return () => {
      unregister();
      activeFind.current = null;
      regexMatcher.current?.dispose();
      regexMatcher.current = null;
    };
  }, [shown]);

  const pressed = useEffectEvent((event: KeyboardEvent, targetFrame: HTMLIFrameElement) =>
    quotePreviewSelection(
      keys,
      event,
      selection.current,
      () => {
        selection.current = '';
        targetFrame.contentWindow?.postMessage({ type: 'river-pilot.clearSelection' }, '*');
      },
      quoteTarget,
    ),
  );

  useLayoutEffect(() => {
    const targetFrame = frame.current;
    if (!targetFrame || !shown) return;
    return onFrameKey(targetFrame, (event) => pressed(event, targetFrame));
  }, [shown]);

  const syncAckLedgerToFrame = useEffectEvent((targetFrame: HTMLIFrameElement) => {
    if (!shown || !stateThreadId) return;
    const docKey = ackDocKey(stateThreadId, shown.host, shown.path);
    if (!docKey) return;
    const unresolvedAfterOutbox = reconcilePendingRequestsWithOutbox(
      docKey,
      stateThreadId,
      threadNeeds,
    );
    const replayAndSync = () => {
      if (activeSession.current !== shown.session || frame.current !== targetFrame) return;
      const recordedAcks = completedNonceAcks.get(docKey);
      const activeSet = inFlightNonces.get(docKey);
      if (recordedAcks?.length) {
        let downgraded = false;
        for (const ack of recordedAcks) {
          if (activeSet?.has(ack.nonce)) continue;
          let status = ack.status;
          if (
            status === 'sent' &&
            hasUnsettledLinkedNeeds(stateThreadId, ack.linkedNeeds, threadNeeds)
          ) {
            status = 'failed';
            ack.status = 'failed';
            downgraded = true;
          }
          targetFrame.contentWindow?.postMessage(
            {
              type: 'river-pilot.ack',
              status,
              nonce: ack.nonce,
              ...((status === 'failed' || status === 'dismissed') && ack.chatDelivered
                ? { chatDelivered: true }
                : {}),
              ...(ack.card
                ? {
                    cardId: ack.card.cardId,
                    cardAction: ack.card.cardAction,
                    ...(ack.card.cardFp ? { cardFp: ack.card.cardFp } : {}),
                  }
                : {}),
            },
            '*',
          );
        }
        if (downgraded) persistAckLedger();
      }
      targetFrame.contentWindow?.postMessage(
        {
          type: 'river-pilot.ack.sync',
          activeNonces: [...(inFlightNonces.get(docKey) ?? [])],
        },
        '*',
      );
      if (syntheticBrief && briefId && stateThreadId) {
        let entries = decisionSyncEntriesRef.current;
        const reg = programmaticBindingsRef.current;
        if (reg.session === shown.session && reg.ids.length > 0) {
          const mergedIds = new Set(explicitDecisionIds ?? []);
          for (const id of reg.ids) mergedIds.add(id);
          const liveByQuestionId = new Map<string, NeedsHuman>();
          for (const resolved of activeLiveResolved) {
            const qid = resolved.question?.id ?? resolved.questionId;
            if (qid) liveByQuestionId.set(qid, resolved);
          }
          const effectiveThreadNeeds = threadNeeds.map((need) => {
            const qid = need.question?.id ?? need.questionId;
            return !need.resolved && qid && liveByQuestionId.has(qid)
              ? liveByQuestionId.get(qid)!
              : need;
          });
          entries = buildDecisionSyncEntries(
            briefId,
            stateThreadId,
            [...effectiveThreadNeeds, ...activeLiveResolved, ...activeFetchedResolved],
            heldAnswers,
            mergedIds,
            refusedQuestionIds,
          );
        }
        if (entries.length > 0) {
          targetFrame.contentWindow?.postMessage(
            {
              type: 'river-pilot.decisions.sync',
              decisions: entries,
            },
            '*',
          );
        }
      }
    };
    if (unresolvedAfterOutbox.length > 0) {
      const recordReconciledChatDelivery = (entry: PersistedPendingRequest) => {
        if (hasUnsettledLinkedNeeds(stateThreadId, entry.linkedNeeds, threadNeeds)) {
          recordNonceAck(
            docKey,
            'failed',
            entry.nonce,
            '',
            false,
            entry.payloadKey,
            entry.card,
            entry.linkedNeeds,
            true,
            entry.stableKey,
          );
        } else {
          recordNonceAck(
            docKey,
            'sent',
            entry.nonce,
            '',
            true,
            entry.payloadKey,
            entry.card,
            entry.linkedNeeds,
            true,
            entry.stableKey,
          );
        }
      };
      const reconcileRemote = async () => {
        const ids = unresolvedAfterOutbox.map((entry) => entry.requestId);
        if (supportsRequestOutcomes) {
          const outcomes = await backend<Record<string, string>>('request_outcomes', {
            threadId: stateThreadId,
            ids,
          });
          for (const entry of unresolvedAfterOutbox) {
            const stands = outcomes?.[entry.requestId];
            if (stands === 'queued' || stands === 'accepted') {
              recordReconciledChatDelivery(entry);
            } else if (stands === 'canceled') {
              recordNonceAck(
                docKey,
                'dismissed',
                entry.nonce,
                '',
                true,
                entry.payloadKey,
                entry.card,
              );
            }
          }
          return;
        }
        // Fallback for older daemons lacking `request_outcomes`: check live and
        // snapshot `queued` rows (supported by all daemon versions for local and
        // linked peer threads), then paginate `transcript_page` until every
        // unresolved ID is accounted for or the transcript is exhausted.
        const remaining = new Map(unresolvedAfterOutbox.map((e) => [e.requestId, e]));
        for (const row of rowsStore.get().queued.values()) {
          if (row.threadId !== stateThreadId) continue;
          const entry = remaining.get(row.id);
          if (entry) {
            recordReconciledChatDelivery(entry);
            remaining.delete(entry.requestId);
          }
        }
        if (remaining.size > 0) {
          try {
            const snap = await invoke<{
              queued?: Array<{ id?: string; threadId?: string }>;
            }>('snapshot');
            for (const row of snap?.queued ?? []) {
              if (row?.threadId !== stateThreadId || !row.id) continue;
              const entry = remaining.get(row.id);
              if (entry) {
                recordReconciledChatDelivery(entry);
                remaining.delete(entry.requestId);
              }
            }
          } catch {
            // Ignore `snapshot` errors and continue checking transcript pages.
          }
        }
        let before: number | null = null;
        for (let pageIdx = 0; pageIdx < 10 && remaining.size > 0; pageIdx += 1) {
          const page: TranscriptPage | undefined = await hostInvoke<TranscriptPage>(
            'transcript_page',
            {
              threadId: stateThreadId,
              before,
            },
          );
          for (const item of page?.items ?? []) {
            const entry = remaining.get(item.id);
            if (entry) {
              recordReconciledChatDelivery(entry);
              remaining.delete(entry.requestId);
            }
          }
          if (page?.before === null || page?.before === undefined || page.before === before) break;
          before = page.before;
        }
      };
      void reconcileRemote()
        .catch(() => {
          // Offline/unreachable host: fall through to `ack.sync`, preserving recovered nonces.
        })
        .finally(replayAndSync);
      return;
    }
    replayAndSync();
  });

  const handlePageMessage = useEffectEvent((event: MessageEvent) => {
    const targetFrame = frame.current;
    if (!targetFrame || !shown || event.source !== targetFrame.contentWindow) return;
    // Preview iframes run in an opaque `"null"` origin (`sandbox="allow-scripts"`).
    if (event.origin !== 'null') return;
    const raw = event.data as { type?: unknown } | null;
    if (raw?.type === 'river-pilot.decisions.register') {
      if (!syntheticBrief) return;
      const rawBindings = (raw as { bindings?: unknown }).bindings;
      const validBindings = Array.isArray(rawBindings)
        ? rawBindings
            .filter((id): id is string => typeof id === 'string' && id.trim().length > 0)
            .map((id) => id.trim())
            .slice(0, 128)
        : [];
      const rawCards = (raw as { cards?: unknown }).cards;
      const validCards: BriefCardDescriptor[] = [];
      if (Array.isArray(rawCards)) {
        for (const item of rawCards.slice(0, 32)) {
          if (!isPlainObject(item) || !Array.isArray(item.questions)) continue;
          const qs = item.questions
            .slice(0, 32)
            .filter((q): q is Record<string, unknown> => isPlainObject(q))
            .map((q, qi) => ({
              id: typeof q.id === 'string' && q.id.trim() ? q.id.trim() : `q${qi + 1}`,
              question: typeof q.question === 'string' ? q.question.trim() : '',
              options: Array.isArray(q.options)
                ? q.options.filter((o): o is string => typeof o === 'string' && o.trim().length > 0)
                : [],
              ...(typeof q.needId === 'string' && q.needId.trim()
                ? { needId: q.needId.trim() }
                : {}),
              ...(typeof q.decisionId === 'string' && q.decisionId.trim()
                ? { decisionId: q.decisionId.trim() }
                : {}),
              ...(typeof q.questionId === 'string' && q.questionId.trim()
                ? { questionId: q.questionId.trim() }
                : {}),
            }))
            .filter((q) => q.question.length > 0);
          if (!qs.length) continue;
          validCards.push({
            ...(typeof item.cardId === 'string' && item.cardId.trim()
              ? { cardId: item.cardId.trim() }
              : {}),
            ...(typeof item.decisionId === 'string' && item.decisionId.trim()
              ? { decisionId: item.decisionId.trim() }
              : {}),
            ...(typeof item.needId === 'string' && item.needId.trim()
              ? { needId: item.needId.trim() }
              : {}),
            ...(typeof item.questionId === 'string' && item.questionId.trim()
              ? { questionId: item.questionId.trim() }
              : {}),
            questions: qs,
          });
        }
      }
      if (validBindings.length > 0 || validCards.length > 0) {
        const prev = programmaticBindingsRef.current;
        const baseIds = prev.session === shown.session ? prev.ids : [];
        const mergedIds = [...new Set([...baseIds, ...validBindings])].slice(0, 128);
        const baseCards = prev.session === shown.session ? prev.cards : [];
        const cardMap = new Map<string, BriefCardDescriptor>();
        for (const c of [...baseCards, ...validCards]) {
          if (c.cardId) cardMap.set(c.cardId, c);
        }
        const mergedCards = [...cardMap.values()].slice(0, 32);
        const next = { session: shown.session, ids: mergedIds, cards: mergedCards };
        programmaticBindingsRef.current = next;
        setProgrammaticBindings(next);
      }
      return;
    }
    if (raw?.type === 'river-pilot.ack.sync.request') {
      syncAckLedgerToFrame(targetFrame);
      return;
    }
    if (!pageReplies) return;
    const message = parsePageMessage(event.data);
    if (!message) return;
    // A page without the keyboard speaks for no gesture, now or to come.
    if (document.activeElement !== targetFrame) {
      if (message.type !== 'river-pilot.open' && message.nonce) {
        acknowledge(shown.session, 'failed', message.nonce);
      }
      return;
    }
    const taken = gate.message(message, Date.now());
    if (taken) {
      accept(taken, shown.session);
      return;
    }
    if (message.type !== 'river-pilot.open' && message.nonce) {
      const pendingNonce = message.nonce;
      const pendingSession = shown.session;
      acceptedNonces.current.delete(pendingNonce);
      const timer = setTimeout(() => {
        unacceptedTimers.current.delete(timer);
        if (acceptedNonces.current.has(pendingNonce)) return;
        acknowledge(pendingSession, 'failed', pendingNonce);
      }, GESTURE_REPORT_WAIT_MS + 50);
      unacceptedTimers.current.add(timer);
    }
  });

  useLayoutEffect(() => {
    if (!shown) return;
    const listener = (event: MessageEvent) => handlePageMessage(event);
    window.addEventListener('message', listener);
    return () => window.removeEventListener('message', listener);
  }, [shown]);

  // Direction 1: Push linked decision card states into open Rich HTML briefs
  // whenever Needs-you decisions, optimistic outbox answers, or resolved
  // decisions change.
  useEffect(() => {
    if (!syntheticBrief || !shown || !decisionSyncKey) return;
    if (activeSession.current !== shown.session) return;
    frame.current?.contentWindow?.postMessage(
      {
        type: 'river-pilot.decisions.sync',
        decisions: decisionSyncEntriesRef.current,
      },
      '*',
    );
  }, [syntheticBrief, shown, decisionSyncKey]);

  // Forward nonce-bearing acks that originated from an earlier session of the
  // same document (e.g. user switched away or toggled theme before submission finished).
  useEffect(() => {
    if (!shown || !stateThreadId) return;
    const key = ackDocKey(stateThreadId, shown.host, shown.path);
    if (!key) return;
    const listener = (
      status: PageAck,
      nonce: string,
      originSession: string,
      card?: BriefCardRecoveryMeta,
      chatDelivered?: boolean,
    ) => {
      if (originSession === shown.session || activeSession.current !== shown.session) return;
      frame.current?.contentWindow?.postMessage(
        {
          type: 'river-pilot.ack',
          status,
          nonce,
          ...((status === 'failed' || status === 'dismissed') && chatDelivered
          ? { chatDelivered: true }
          : {}),
          ...(card
            ? {
                cardId: card.cardId,
                cardAction: card.cardAction,
                ...(card.cardFp ? { cardFp: card.cardFp } : {}),
              }
            : {}),
        },
        '*',
      );
    };
    let set = activeDocAckListeners.get(key);
    if (!set) {
      set = new Set();
      activeDocAckListeners.set(key, set);
    }
    set.add(listener);
    return () => {
      set.delete(listener);
      if (set.size === 0) activeDocAckListeners.delete(key);
    };
  }, [shown, stateThreadId]);

  const handleFrameLoad = () => {
    const targetFrame = frame.current;
    if (!targetFrame || !targetFrame.isConnected || !shown) return;
    if (activeSession.current !== shown.session) return;
    const top = scrollKey ? keptScroll(scrollKey) : 0;
    if (top) targetFrame.contentWindow?.postMessage({ type: 'river-pilot.scroll', top }, '*');
    const pendingFind = activeFind.current;
    if (pendingFind && !pendingFind.answered) {
      if (pendingFind.mode === 'literal') {
        targetFrame.contentWindow?.postMessage(
          {
            type: 'river-pilot.find',
            id: pendingFind.id,
            query: pendingFind.query,
            matchCase: pendingFind.matchCase,
            cover: pendingFind.cover,
          },
          '*',
        );
      } else {
        targetFrame.contentWindow?.postMessage(
          {
            type: 'river-pilot.findRead',
            id: pendingFind.id,
            cover: pendingFind.cover,
          },
          '*',
        );
      }
    }
  };

  /**
   * After any reset of pending replies (blocking, revoking, a thread switch
   * while unanswered, turning replies off, another preview), and after every
   * reply held or kept commits, tells the page once of each of its replies the
   * reset dropped. They stay in state, standing no more: nothing shows, counts,
   * or sends them, and the next reply held or failed replaces or prunes them.
   */
  const tellLapsed = useEffectEvent(() => {
    if (!shown) return;
    for (const draft of [
      ...(asking ? [asking] : []),
      ...(confirming ? [confirming] : []),
      ...failed,
    ]) {
      if (draft.session !== shown.session || standing(draft) || lapsed.current.has(draft)) continue;
      lapsed.current.add(draft);
      acknowledge(
        draft.session,
        'dismissed',
        draft.nonce,
        ackDocKey(draft.threadId, draft.host, draft.path),
      );
    }
  });
  useEffect(() => tellLapsed(), [answersVersion, asking, confirming, failed, shown]);

  // Turning replies off or on, or the keyboard leaving the frame, voids every
  // gesture before it and every waiting message; turning them off also drops
  // any replies held or kept for Retry while keeping saved page choices dormant.
  const wasPageReplies = useRef(pageReplies);
  useEffect(() => {
    const turnedOff = wasPageReplies.current && !pageReplies;
    wasPageReplies.current = pageReplies;
    gate.reset(Date.now());
    if (turnedOff) lapsePageReplies();
  }, [pageReplies, gate]);
  useEffect(() => {
    const targetFrame = frame.current;
    if (!targetFrame || !shown) return;
    const left = (event: FocusEvent) => {
      if (event.type === 'blur' || event.target !== targetFrame) gate.reset(Date.now());
    };
    targetFrame.addEventListener('blur', left);
    document.addEventListener('focusin', left, true);
    return () => {
      targetFrame.removeEventListener('blur', left);
      document.removeEventListener('focusin', left, true);
    };
  }, [shown, gate]);

  // The rate limit's notice goes once its window frees a place.
  const limitedUntil = limitedHere?.until ?? 0;
  useEffect(() => {
    if (!limitedUntil) return;
    const timer = setTimeout(
      () => setLimited((current) => (current?.until === limitedUntil ? null : current)),
      Math.max(0, limitedUntil - Date.now()),
    );
    return () => clearTimeout(timer);
  }, [limitedUntil]);

  // Switching threads drops any unanswered or failed reply held for the previous
  // thread without revoking its saved Always/Never choice.
  const grantThread = useRef<string | undefined>(undefined);
  const shownHost = shown?.host ?? null;
  const shownPath = shown?.path;
  useEffect(() => {
    const previous = grantThread.current;
    grantThread.current = target?.threadId;
    if (previous && previous !== target?.threadId && shownPath !== undefined)
      lapsePageReplies({ threadId: previous, host: shownHost, path: shownPath });
  }, [target?.threadId, shownHost, shownPath]);

  const reportPersistFailure = (threadId: string, action: 'allow' | 'block') => {
    void report(
      new Error(
        `Could not save the page reply permission (${action}) for ${shown?.name ?? name} to local storage; this choice applies for this session only.`,
      ),
      threadId,
    );
  };

  const answerAlways = () => {
    if (!shown || !question || !target || target.locked) return;
    if (!decidePage(grantOf(shown, question.threadId), 'always')) {
      reportPersistFailure(question.threadId, 'allow');
    }
    setAsking(null);
    send(question);
  };

  const answerNever = () => {
    if (!shown || !question) return;
    if (!decidePage(grantOf(shown, question.threadId), 'never')) {
      reportPersistFailure(question.threadId, 'block');
    }
    setAsking(null);
    acknowledge(
      question.session,
      'dismissed',
      question.nonce,
      ackDocKey(question.threadId, question.host, question.path),
    );
  };

  /** Switches the page's answer between Always and Never. */
  const toggleReplies = () => {
    if (!grant || !decision) return;
    if (decision === 'always') {
      // A reset first: replies kept for Retry lapse with the leave they were sent under.
      lapsePageReplies(grant);
      if (!decidePage(grant, 'never')) reportPersistFailure(grant.threadId, 'block');
    } else if (!decidePage(grant, 'always')) {
      reportPersistFailure(grant.threadId, 'allow');
    }
  };

  const confirmLinked = () => {
    if (!shown || !pendingConfirm || !target || target.locked) return;
    const resolutions =
      pendingConfirm.allLinkedResolutions ?? pendingConfirm.linkedResolutions ?? [];
    if (
      resolutions.some(
        (resolution) => checkLinkedResolutionStatus(pendingConfirm, resolution) === 'stale_conflict',
      )
    ) {
      cancelLinked();
      return;
    }
    if (!pendingConfirm.skipOutbox && decision !== 'always') {
      if (!decidePage(grantOf(shown, pendingConfirm.threadId), 'always')) {
        reportPersistFailure(pendingConfirm.threadId, 'allow');
      }
    }
    setConfirming(null);
    send(pendingConfirm);
  };

  const cancelLinked = () => {
    if (!shown || !pendingConfirm) return;
    setConfirming(null);
    acknowledge(
      pendingConfirm.session,
      'dismissed',
      pendingConfirm.nonce,
      ackDocKey(pendingConfirm.threadId, pendingConfirm.host, pendingConfirm.path),
    );
  };

  const blockFromLinked = () => {
    if (!shown || !pendingConfirm) return;
    if (!decidePage(grantOf(shown, pendingConfirm.threadId), 'never')) {
      reportPersistFailure(pendingConfirm.threadId, 'block');
    }
    setConfirming(null);
    acknowledge(
      pendingConfirm.session,
      'dismissed',
      pendingConfirm.nonce,
      ackDocKey(pendingConfirm.threadId, pendingConfirm.host, pendingConfirm.path),
    );
  };

  const retryFailed = () => {
    // Only while the page is still allowed to reply (or retrying fully-linked decisions), and the thread takes it.
    if (!target || target.locked) return;
    if (!allowed && !failedHere.every((draft) => draft.skipOutbox)) return;
    const retrying = failedHere;
    setFailed((list) => list.filter((draft) => !retrying.includes(draft)));
    for (const draft of retrying) if (!send(draft)) setFailed((list) => [...list, draft]);
  };

  const dismissFailed = () => {
    const dismissing = failedHere;
    setFailed((list) => list.filter((draft) => !dismissing.includes(draft)));
    for (const draft of dismissing)
      acknowledge(
        draft.session,
        'dismissed',
        draft.nonce,
        ackDocKey(draft.threadId, draft.host, draft.path),
      );
  };

  const closeUnsupported = () => {
    setUnsupported(null);
  };

  const repliesToggle =
    here && decision && typedReplies ? (
      <button
        type="button"
        className="html-preview-replies-toggle"
        aria-pressed={allowed}
        aria-label={allowed ? 'Page replies allowed' : 'Page replies blocked'}
        data-tooltip={
          allowed
            ? decisionPersisted
              ? `Replies allowed: ${here.name} can send messages to this thread when you click in it. Remembered across edits and restarts; click to block.`
              : `Replies allowed for this session only: ${here.name} can send messages to this thread when you click in it, but this choice could not be saved to local storage. Click to block.`
            : decisionPersisted
              ? `Replies blocked: River Pilot ignores the messages ${here.name} sends to this thread. Remembered across edits and restarts; click to allow.`
              : `Replies blocked for this session only: River Pilot ignores the messages ${here.name} sends to this thread, but this choice could not be saved to local storage. Click to allow.`
        }
        onClick={toggleReplies}
      >
        <RepliesIcon blocked={!allowed} />
      </button>
    ) : null;

  return (
    <>
      {repliesToggle &&
        (toolbar ? (
          createPortal(repliesToggle, toolbar)
        ) : (
          <div className="html-preview-toolbar">{repliesToggle}</div>
        ))}
      {pendingConfirm && here && (
        <div
          className="html-preview-permission html-preview-decision-confirm"
          role="region"
          aria-label="Confirm decision answer"
        >
          <RepliesIcon className="html-preview-permission-icon" />
          <span className="html-preview-permission-question">
            {(pendingConfirm.linkedResolutions ?? [])
              .map((resolution) => describeDecisionResolution(resolution, pendingConfirm.threadId))
              .join('; ')}
            {!pendingConfirm.skipOutbox && pendingConfirm.text
              ? ` · Also send reply: ${pendingConfirm.text}`
              : ''}
          </span>
          <span className="html-preview-permission-actions">
            <button
              type="button"
              className="primary"
              disabled={!target || target.locked}
              onClick={confirmLinked}
            >
              {!pendingConfirm.skipOutbox && decision !== 'always'
                ? 'Always & Confirm'
                : 'Confirm'}
            </button>
            <button type="button" onClick={cancelLinked}>
              Cancel
            </button>
            {!pendingConfirm.skipOutbox && decision !== 'always' && (
              <button type="button" onClick={blockFromLinked}>
                Never
              </button>
            )}
          </span>
        </div>
      )}
      {question && here && (
        <div className="html-preview-permission" role="region" aria-label="Page permission">
          <RepliesIcon className="html-preview-permission-icon" />
          <span className="html-preview-permission-question">
            {syntheticBrief && target ? (
              question.linkedResolutions?.length ? (
                <>
                  Allow this brief to answer decisions and send replies to{' '}
                  <ThreadReference id={target.threadId} label={titles[target.threadId]} />?
                </>
              ) : (
                <>
                  Allow this brief to send replies to{' '}
                  <ThreadReference id={target.threadId} label={titles[target.threadId]} />?
                </>
              )
            ) : (
              'Allow this page to interact with chat?'
            )}
          </span>
          <span
            className="html-preview-permission-info"
            role="img"
            tabIndex={0}
            aria-label="About page replies"
            data-tooltip={`${here.name} runs sandboxed and offline: it cannot reach the web, your files, or River Pilot. It can send replies to this thread when you click or press a key inside it. Each reply shows "From ${here.name}" in the chat, and the agent is told it came from the page. Your choice is remembered for this ${syntheticBrief ? 'brief' : 'file'} in this thread across ${syntheticBrief ? 'brief' : 'file'} edits, thread switches, and restarts until you change it with the replies icon.`}
          >
            i
          </span>
          <span className="html-preview-permission-actions">
            <button
              type="button"
              className="primary"
              disabled={!target || target.locked}
              onClick={answerAlways}
            >
              Always
            </button>
            <button type="button" onClick={answerNever}>
              Never
            </button>
          </span>
        </div>
      )}
      {here && limitedHere && (
        <p className="html-preview-notice" role="status">
          This page sent 5 replies in the last minute. Its next reply can go shortly.
        </p>
      )}
      {here && failedHere.length > 0 && (
        <p className="html-preview-notice" role="alert">
          <span>River Pilot could not send {replies(failedHere.length)} from this page.</span>
            <button
              type="button"
              className="link"
              disabled={
                !target ||
                target.locked ||
                (!allowed && !failedHere.every((draft) => draft.skipOutbox))
              }
              onClick={retryFailed}
            >
            Retry
          </button>
          <button
            type="button"
            className="html-preview-notice-close"
            aria-label="Dismiss"
            onClick={dismissFailed}
          >
            ×
          </button>
        </p>
      )}
      {full && (
        <p className="html-preview-notice" role="status">
          {replies(MAX_QUEUED_REPLIES)} from this page are still being sent or waiting to be
          retried. It can reply again once they are sent or dismissed.
        </p>
      )}
      {here && unsupported === here.session && !typedReplies && (
        <p className="html-preview-notice" role="status">
          <span>This thread’s host cannot take page replies yet.</span>
          <button
            type="button"
            className="html-preview-notice-close"
            aria-label="Dismiss"
            onClick={closeUnsupported}
          >
            ×
          </button>
        </p>
      )}
      {shown && (
        <iframe
          ref={frame}
          key={shown.session}
          className="html-preview"
          title={`Preview of ${name}`}
          // Scripts run in a unique opaque origin (`river-pilot-page:`), never sharing
          // River Pilot's origin, storage, DOM, or `__TAURI_INTERNALS__`.
          sandbox="allow-scripts"
          referrerPolicy="no-referrer"
          src={shown.url}
          onLoad={handleFrameLoad}
        />
      )}
    </>
  );
}

/** A speech bubble: a page talking to the chat; struck through while it may not. */
function RepliesIcon({ blocked = false, className }: { blocked?: boolean; className?: string }) {
  return (
    <svg viewBox="0 0 16 16" className={className} aria-hidden="true">
      <path d="M3 3h10a1 1 0 0 1 1 1v6a1 1 0 0 1-1 1H7.5L4.5 13.5V11H3a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1Z" />
      {blocked && <path d="M2 1.5 14.5 14" />}
    </svg>
  );
}
