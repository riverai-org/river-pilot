/**
 * Deterministic two-way matching between Needs-you decision cards
 * (`NeedsHuman`) and interactive `<section data-rp-questions>` cards inside
 * Rich HTML briefs (`brief:<briefId>`).
 */

import { withoutCitationMarkers } from './citationMarkers';
import {
  isPlainObject,
  MAX_PAGE_REPLY_DATA_BYTES,
  MAX_PAGE_REPLY_TEXT_BYTES,
  MAX_PAGE_REPLY_TEXT_CHARS,
} from './pageBridge';
import type { Answer, NeedsHuman } from './types';

/** Serialized decision state pushed to a brief iframe via `river-pilot.decisions.sync`. */
export interface BriefDecisionSyncEntry {
  needId: string;
  questionId?: string;
  questionIds?: string[];
  title: string;
  question: string;
  options: string[];
  multiple?: boolean;
  referencesBrief: boolean;
  state: 'open' | 'answered' | 'skipped' | 'dismissed' | 'withdrawn';
  /** Original `needId` when this entry represents a replaced question item so explicitly `questionId`-bound cards can invalidate stale optimistic tokens. */
  replacesNeedId?: string;
  answer?: {
    selected: string[];
    text: string;
    skipped?: boolean;
  };
  resolvedAt?: string;
  resolution?: string;
}

export interface BriefSubmissionQuestion {
  id: string;
  question: string;
  selected: string[];
  text: string;
  skipped: boolean;
  options?: string[];
  needId?: string;
  decisionId?: string;
  questionId?: string;
}

export type MatchedDecisionResolution =
  | {
      kind: 'answer';
      briefQuestionId: string;
      need: NeedsHuman;
      questionItemId: string;
      answers: Record<string, Answer>;
    }
  | {
      kind: 'dismiss';
      briefQuestionId: string;
      need: NeedsHuman;
    };

export interface BriefSubmissionMatchResult {
  resolutions: MatchedDecisionResolution[];
  unmatched: BriefSubmissionQuestion[];
  matchedCount: number;
  /** Number of questions in this submission already completed on an earlier partial attempt. */
  skippedCompletedCount: number;
  totalCount: number;
  note: string;
  /** Non-empty when a user note was entered on Send but no matched native answer carried it (e.g. all linked questions were skipped). */
  unattachedNote: string;
  cardId?: string;
  cardFp?: string;
}

const BRIEF_REF_RE = /\bbrief:([0-9a-zA-Z_-]+)/gi;
const LEADING_TAGS_RE = /^(?:\s*\[[^\]]+\]\s*)+/;
const INLINE_QUALIFIER_RE = /\s*(?:\([^)]*\)|\[[^\]]*\]|（[^）]*）|【[^】]*】)/g;
const HEAD_CHOICE_CODE_RE = /^(?:[^\s]+\s+)?([a-z]|\d{1,2})$/i;
const BARE_CHOICE_CODE_RE = /^([a-z]|\d{1,2})$/i;

function splitHeadAndBody(cleaned: string): [string, string] | null {
  let depth = 0;
  for (let i = 0; i < cleaned.length; i += 1) {
    const ch = cleaned[i];
    if (ch === '(' || ch === '[' || ch === '（' || ch === '【') {
      depth += 1;
      continue;
    }
    if (ch === ')' || ch === ']' || ch === '）' || ch === '】') {
      if (depth > 0) {
        depth -= 1;
        continue;
      }
      // Top-level closing paren `)` acting as an option delimiter (e.g. `A) Canary`).
      if (ch === ')' && i + 1 < cleaned.length && /\s/.test(cleaned[i + 1])) {
        const head = cleaned.slice(0, i).trim();
        const body = cleaned.slice(i + 1).trim();
        if (head && body) return [head, body];
      }
      continue;
    }
    if (depth > 0) continue;
    if (ch === ':' || ch === '：' || ch === '—' || ch === '–') {
      const head = cleaned.slice(0, i).trim();
      const body = cleaned.slice(i + 1).trim();
      if (head && body) return [head, body];
    } else if (ch === '.' && i + 1 < cleaned.length && /\s/.test(cleaned[i + 1])) {
      const head = cleaned.slice(0, i).trim();
      const body = cleaned.slice(i + 1).trim();
      if (head && body) return [head, body];
    } else if (
      ch === '-' &&
      i > 0 &&
      i + 1 < cleaned.length &&
      /\s/.test(cleaned[i - 1]) &&
      /\s/.test(cleaned[i + 1])
    ) {
      const head = cleaned.slice(0, i).trim();
      const body = cleaned.slice(i + 1).trim();
      if (head && body) return [head, body];
    }
  }
  return null;
}

/**
 * Returns `true` when `text` contains a `brief:<ref>` reference matching
 * `briefId` exactly (case-insensitive) or, unless `fullIdOnly`, via a
 * unique-length (8+ hex/UUID char) prefix of `briefId`.
 */
export function briefReferenceMatches(
  text: string | undefined,
  briefId: string | undefined,
  fullIdOnly = false,
): boolean {
  if (!text || !briefId) return false;
  const target = briefId.trim().toLowerCase();
  if (!target) return false;
  const targetHex = target.replace(/-/g, '');
  BRIEF_REF_RE.lastIndex = 0;
  let match = BRIEF_REF_RE.exec(text);
  while (match) {
    const token = match[1].toLowerCase();
    if (token === target) return true;
    if (!fullIdOnly && token.length >= 8 && /^[0-9a-f-]+$/i.test(token)) {
      if (target.startsWith(token)) return true;
      const tokenHex = token.replace(/-/g, '');
      if (tokenHex.length >= 8 && targetHex.startsWith(tokenHex)) return true;
    }
    match = BRIEF_REF_RE.exec(text);
  }
  return false;
}

/** Whether a Needs-you decision card references `brief:<briefId>` in its URL or context. */
export function needReferencesBrief(
  need: NeedsHuman,
  briefId: string | undefined,
  fullIdOnly = false,
): boolean {
  if (!briefId) return false;
  return (
    briefReferenceMatches(need.url, briefId, fullIdOnly) ||
    briefReferenceMatches(need.context, briefId, fullIdOnly) ||
    briefReferenceMatches(need.declaration?.context, briefId, fullIdOnly)
  );
}

/**
 * Whether a decision card links to the brief `briefId` written on `threadId`
 * by naming it. A card on the brief's own thread may name an 8+ character
 * prefix; a card on any other thread must name the full ID, which is unique
 * across threads and hosts where a prefix is not.
 */
export function needLinksBrief(need: NeedsHuman, briefId: string, threadId: string): boolean {
  return needReferencesBrief(need, briefId, need.threadId !== threadId);
}

/**
 * Normalizes a question headline for cross-surface matching: removes citation
 * markers, leading `[Lane][type][Pn]` bracket tags, leading punctuation, and
 * collapses whitespace case-insensitively.
 */
export function normalizeQuestionText(raw: string): string {
  return withoutCitationMarkers(raw)
    .replace(LEADING_TAGS_RE, '')
    .replace(/^[:\-—–\s]+/, '')
    .replace(/\s+/g, ' ')
    .trim()
    .toLowerCase();
}

function stripTrailingQuestionPunct(text: string): string {
  return text.replace(/[?.!？。！]+$/, '').trim();
}

export function questionTextsMatch(a: string, b: string): boolean {
  const na = normalizeQuestionText(a);
  const nb = normalizeQuestionText(b);
  if (!na || !nb) return false;
  if (na === nb) return true;
  const pa = stripTrailingQuestionPunct(na);
  const pb = stripTrailingQuestionPunct(nb);
  return Boolean(pa && pb && pa === pb);
}

interface ParsedOption {
  full: string;
  prefix: string | null;
  body: string;
}

function cleanOptionStructural(raw: string): string {
  return withoutCitationMarkers(raw)
    .replace(/\*\*|__|`/g, '')
    .replace(/\s+/g, ' ')
    .trim();
}

/**
 * Language-independent structural option parser: strips citation markers and
 * Markdown emphasis, splits on the first top-level structural delimiter
 * (`:`, `：`, `. `, `) `, `—`, `–`, ` - `), and strips parenthetical/bracketed
 * annotations ONLY from a short choice-code prefix (`head`) while preserving
 * all semantic qualifiers inside the option `body`.
 */
export function parseOptionLabel(raw: string): ParsedOption {
  const cleaned = cleanOptionStructural(raw);
  const full = cleaned.toLowerCase();
  const split = splitHeadAndBody(cleaned);
  if (split) {
    const head = split[0].replace(INLINE_QUALIFIER_RE, '').replace(/\s+/g, ' ').trim();
    const body = split[1].replace(/\s+/g, ' ').trim().toLowerCase();
    const code = HEAD_CHOICE_CODE_RE.exec(head);
    if (code) {
      return { full, prefix: code[1].toLowerCase(), body };
    }
    return { full, prefix: null, body: full };
  }
  // Without a structural delimiter, only recognize a standalone choice code
  // (e.g. `"A"`, `"A (Recommended)"`, `"1"`), never descriptive multi-word
  // names like `"Python 3"` vs `"Ruby 3"`.
  const headOnly = cleaned.replace(INLINE_QUALIFIER_RE, '').replace(/\s+/g, ' ').trim();
  const codeOnly = BARE_CHOICE_CODE_RE.exec(headOnly);
  if (codeOnly) {
    return { full, prefix: codeOnly[1].toLowerCase(), body: '' };
  }
  return { full, prefix: null, body: full };
}

/**
 * Maps `source` option label onto a matching entry in `targets`:
 * 1. Exact string match
 * 2. Case-insensitive structurally normalized full match
 * 3. Unique normalized body match after a structural delimiter
 * 4. Unique structural choice-code match (`a`, `b`, `1`, `2`, ...)
 */
export function matchOptionLabel(source: string, targets: readonly string[]): string | undefined {
  if (!targets.length) return undefined;
  const exact = targets.find((t) => t === source);
  if (exact !== undefined) return exact;

  const parsedSource = parseOptionLabel(source);
  const parsedTargets = targets.map((raw) => ({ raw, parsed: parseOptionLabel(raw) }));

  const fullMatches = parsedTargets.filter((entry) => entry.parsed.full === parsedSource.full);
  if (fullMatches.length === 1) return fullMatches[0].raw;

  if (parsedSource.body) {
    const bodyMatches = parsedTargets.filter(
      (entry) => entry.parsed.body && entry.parsed.body === parsedSource.body,
    );
    if (bodyMatches.length === 1) return bodyMatches[0].raw;
  }

  if (parsedSource.prefix) {
    // Only fall back to choice-code matching when at least one side omits a
    // descriptive body (e.g. `"Option A"` <-> `"A (Recommended): Canary"`),
    // never overriding conflicting descriptive text (`"A: Do not deploy"` vs `"A: Deploy"`).
    const prefixMatches = parsedTargets.filter(
      (entry) =>
        entry.parsed.prefix === parsedSource.prefix && (!parsedSource.body || !entry.parsed.body),
    );
    if (prefixMatches.length === 1) return prefixMatches[0].raw;
  }

  return undefined;
}

/** True when two option lists have the same cardinality (>= 2) and match bijectively. */
export function optionListsMatch(a: readonly string[], b: readonly string[]): boolean {
  if (a.length < 2 || a.length !== b.length) return false;
  const used = new Set<string>();
  for (const opt of a) {
    const matched = matchOptionLabel(opt, b);
    if (!matched || used.has(matched)) return false;
    used.add(matched);
  }
  return used.size === b.length;
}

function isLinkableDecisionCard(need: NeedsHuman): boolean {
  if (need.kind !== 'decision' && need.kind !== 'question') return false;
  if (need.declaredKind === 'pr_approval' || need.declaredKind === 'action') return false;
  // Never link multi-question `ask_question` items onto a single brief question,
  // which would silently skip the remaining questions in the item.
  const qCount = need.question?.request?.questions?.length;
  if (qCount !== undefined && qCount !== 1) return false;
  // Nor a form, even of one question: its card carries a note for the whole form,
  // which a brief's answer would leave behind. A resolved card comes without its
  // question item, so its declaration says it too.
  if (
    need.question?.request?.form ||
    need.declaration?.kind === 'form' ||
    need.declaration?.questions?.length
  )
    return false;
  return true;
}

function extractAnswerFromMap(
  answers: Record<string, Answer>,
  questionIds?: readonly string[],
): { selected: string[]; text: string; skipped?: boolean } | undefined {
  if (questionIds && questionIds.length > 1) return undefined;
  const ordered = questionIds?.length
    ? questionIds.map((id) => answers[id]).filter((entry): entry is Answer => entry !== undefined)
    : Object.values(answers);
  const first = ordered[0];
  if (!first) return undefined;
  return {
    selected: [...first.selected],
    text: first.text,
    ...(first.skipped ? { skipped: true } : {}),
  };
}

function needQuestionId(need: NeedsHuman): string | undefined {
  return need.question?.id ?? need.questionId ?? need.itemId;
}

function needQuestionIds(need: NeedsHuman): string[] {
  return need.question?.request?.questions?.map((q) => q.id) ?? [];
}

function needQuestionText(need: NeedsHuman): string {
  return (
    need.question?.request?.questions?.[0]?.question ??
    need.declaration?.question ??
    need.question?.text ??
    need.title
  );
}

function needOptions(need: NeedsHuman): string[] {
  return need.question?.request?.questions?.[0]?.options ?? need.declaration?.options ?? [];
}

function needMultiple(need: NeedsHuman): boolean {
  return Boolean(
    need.question?.request?.questions?.[0]?.multiple ?? need.declaration?.multiple ?? false,
  );
}

function needMatchesExplicitIds(
  need: NeedsHuman,
  explicitIds: ReadonlySet<string> | undefined,
): boolean {
  if (!explicitIds?.size) return false;
  if (explicitIds.has(need.id)) return true;
  const qItemId = needQuestionId(need);
  if (qItemId && explicitIds.has(qItemId)) return true;
  for (const qid of needQuestionIds(need)) {
    if (explicitIds.has(qid)) return true;
  }
  return false;
}

/**
 * Extracts explicit `decisionId`, `needId`, and `questionId` tokens declared
 * in `<section data-rp-questions>` JSON blocks inside a brief's HTML so
 * `buildDecisionSyncEntries` can include explicitly linked cards without
 * exposing unrelated decisions on the same thread.
 */
export function extractBriefExplicitDecisionIds(html: string): ReadonlySet<string> {
  const ids = new Set<string>();
  for (const card of extractBriefCardDescriptors(html)) {
    for (const id of [card.decisionId, card.needId, card.questionId]) {
      if (id) ids.add(id);
    }
    for (const q of card.questions) {
      for (const id of [q.id, q.decisionId, q.needId, q.questionId]) {
        if (id) ids.add(id);
      }
    }
  }
  return ids;
}

export interface BriefCardQuestionDescriptor {
  id: string;
  question: string;
  options: string[];
  needId?: string;
  decisionId?: string;
  questionId?: string;
}

export interface BriefCardDescriptor {
  cardId?: string;
  decisionId?: string;
  needId?: string;
  questionId?: string;
  questions: BriefCardQuestionDescriptor[];
}

/**
 * Extracts declarative `<section data-rp-questions>` card descriptors from a
 * brief's HTML so host submission matching can run Passes 1-3 globally across
 * every card in the brief (matching `syncAllCardsDecisions` in `briefHtml.ts`).
 */
export function extractBriefCardDescriptors(html: string): BriefCardDescriptor[] {
  const cards: BriefCardDescriptor[] = [];
  if (!html.includes('data-rp-questions')) return cards;
  try {
    const doc = new DOMParser().parseFromString(html, 'text/html');
    const usedCardIds = new Set<string>();
    const allocateCardId = (raw: string): string => {
      const base = raw.trim() || 'card';
      if (!usedCardIds.has(base)) {
        usedCardIds.add(base);
        return base;
      }
      let n = 2;
      while (usedCardIds.has(`${base}-${n}`)) n += 1;
      const id = `${base}-${n}`;
      usedCardIds.add(id);
      return id;
    };
    const containers = [...doc.querySelectorAll('[data-rp-questions]')];
    for (let fallbackIndex = 0; fallbackIndex < containers.length; fallbackIndex += 1) {
      const container = containers[fallbackIndex];
      const script = container.querySelector('script[type="application/json"]');
      if (!script?.textContent) continue;
      let parsed: unknown;
      try {
        parsed = JSON.parse(script.textContent);
      } catch {
        continue;
      }
      const rawList = Array.isArray(parsed)
        ? parsed
        : isPlainObject(parsed) && Array.isArray(parsed.questions)
          ? parsed.questions
          : [];
      const questions: BriefCardQuestionDescriptor[] = [];
      for (let i = 0; i < rawList.length; i += 1) {
        const raw = rawList[i];
        if (!isPlainObject(raw)) continue;
        const question = typeof raw.question === 'string' ? raw.question.trim() : '';
        if (!question) continue;
        const options = Array.isArray(raw.options)
          ? raw.options.filter((o): o is string => typeof o === 'string' && o.trim().length > 0)
          : [];
        questions.push({
          id: readOptionalId(raw, 'id') ?? `q${i + 1}`,
          question,
          options,
          ...(readOptionalId(raw, 'needId') ? { needId: readOptionalId(raw, 'needId') } : {}),
          ...(readOptionalId(raw, 'decisionId')
            ? { decisionId: readOptionalId(raw, 'decisionId') }
            : {}),
          ...(readOptionalId(raw, 'questionId')
            ? { questionId: readOptionalId(raw, 'questionId') }
            : {}),
        });
      }
      if (!questions.length) continue;
      const specObj = isPlainObject(parsed) ? parsed : {};
      const rawCardId =
        readOptionalId(specObj, 'id') ??
        (container.getAttribute('data-rp-questions')?.trim() || `card-${fallbackIndex + 1}`);
      const cardId = allocateCardId(rawCardId);
      cards.push({
        cardId,
        ...(readOptionalId(specObj, 'decisionId')
          ? { decisionId: readOptionalId(specObj, 'decisionId') }
          : {}),
        ...(readOptionalId(specObj, 'needId') ? { needId: readOptionalId(specObj, 'needId') } : {}),
        ...(readOptionalId(specObj, 'questionId')
          ? { questionId: readOptionalId(specObj, 'questionId') }
          : {}),
        questions,
      });
    }
  } catch {
    // Ignore DOMParser errors in non-DOM environments.
  }
  return cards;
}

/**
 * Builds the `river-pilot.decisions.sync` payload for a brief (`brief:<briefId>`)
 * on `threadId`, combining live `needsHuman`, persisted `resolvedNeeds`, and
 * optimistic in-flight `heldAnswers` from `outbox.ts`. Only decisions that
 * link the brief (`needLinksBrief`), or on `threadId` match an explicit ID
 * declared by the brief, are included so unrelated decisions never enter the frame.
 */
export function buildDecisionSyncEntries(
  briefId: string,
  threadId: string,
  needs: readonly NeedsHuman[],
  heldAnswers: ReadonlyMap<string, Record<string, Answer>> = new Map(),
  explicitIds?: ReadonlySet<string>,
  refusedQuestionIds?: ReadonlySet<string>,
): BriefDecisionSyncEntry[] {
  const relevant = needs.filter(
    (need) =>
      isLinkableDecisionCard(need) &&
      (needLinksBrief(need, briefId, threadId) ||
        (need.threadId === threadId && needMatchesExplicitIds(need, explicitIds))),
  );
  // Deduplicate by need.id: prefer an open (unresolved) entry over a resolved
  // one, and among resolved entries prefer the newest resolvedAt.
  const byId = new Map<string, NeedsHuman>();
  for (const need of relevant) {
    if (
      need.resolved &&
      need.resolution &&
      need.resolution !== 'answered' &&
      need.resolution !== 'not answered' &&
      need.resolution !== 'resolved_by_thread'
    ) {
      continue;
    }
    const existing = byId.get(need.id);
    if (!existing) {
      byId.set(need.id, need);
      continue;
    }
    if (existing.resolved && !need.resolved) {
      byId.set(need.id, need);
    } else if (
      existing.resolved &&
      need.resolved &&
      (need.resolvedAt ?? '') > (existing.resolvedAt ?? '')
    ) {
      byId.set(need.id, need);
    }
  }

  const entries: Array<{ tier: number; entry: BriefDecisionSyncEntry }> = [];
  for (const need of byId.values()) {
    const qItemId = needQuestionId(need);
    const qIds = needQuestionIds(need);
    const held = qItemId ? heldAnswers.get(qItemId) : undefined;
    let state: BriefDecisionSyncEntry['state'] = 'open';
    let answer: BriefDecisionSyncEntry['answer'];

    if (held) {
      const extracted = extractAnswerFromMap(held, qIds);
      if (extracted) {
        state = extracted.skipped ? 'skipped' : 'answered';
        answer = extracted;
      }
    } else if (need.question?.state === 'resolved') {
      if (need.question.request?.skipReason) {
        // Agent withdrawal or card replacement (`resolve_need` / `replaced`):
        // emit explicit `withdrawn` so stale optimistic tokens invalidate
        // without falsely marking open cards Skipped.
        state = 'withdrawn';
      } else if (need.question.request?.dismissed) {
        state = 'skipped';
        answer = { selected: [], text: '', skipped: true };
      } else {
        const firstAns = need.question.request?.questions?.[0]?.answer;
        if (firstAns) {
          state = firstAns.skipped ? 'skipped' : 'answered';
          answer = {
            selected: [...firstAns.selected],
            text: firstAns.text,
            ...(firstAns.skipped ? { skipped: true } : {}),
          };
        } else {
          state = 'skipped';
          answer = { selected: [], text: '', skipped: true };
        }
      }
    } else if (need.resolved) {
      if (need.resolution === 'resolved_by_thread') {
        state = 'withdrawn';
      } else if (need.resolution === 'not answered') {
        state = 'skipped';
        answer = { selected: [], text: '', skipped: true };
      } else if (need.answer) {
        state = need.answer.skipped ? 'skipped' : 'answered';
        answer = {
          selected: [...need.answer.selected],
          text: need.answer.text,
          ...(need.answer.skipped ? { skipped: true } : {}),
        };
      } else {
        state = 'answered';
        answer = { selected: [], text: '' };
      }
    } else if (need.dismissed) {
      state = 'dismissed';
    }

    // Priority tier:
    //   0 = active open decision
    //   1 = active decision with optimistic/pending local answer (beats historical resolutions even without resolvedAt)
    //   2 = historical answered/skipped/dismissed decision (ordered newest resolvedAt first)
    //   3 = explicit agent withdrawal (invalidates stale optimistic tokens without superseding real answers)
    const activeTier =
      state === 'open' ? 0 : state === 'withdrawn' ? 3 : !need.resolved || Boolean(held) ? 1 : 2;

    const replacedMatch = /^(.*):replaced:[^:]+$/.exec(need.id);
    entries.push({
      tier: activeTier,
      entry: {
        needId: need.id,
        ...(replacedMatch ? { replacesNeedId: replacedMatch[1] } : {}),
        ...(qItemId ? { questionId: qItemId } : {}),
        ...(qIds.length ? { questionIds: qIds } : {}),
        title: need.title,
        question: needQuestionText(need),
        options: needOptions(need),
        ...(needMultiple(need) ? { multiple: true } : {}),
        referencesBrief: replacedMatch ? false : needLinksBrief(need, briefId, threadId),
        state,
        ...(answer ? { answer } : {}),
        ...(need.resolvedAt ? { resolvedAt: need.resolvedAt } : {}),
        ...(need.resolution ? { resolution: need.resolution } : {}),
      },
    });
  }

  if (refusedQuestionIds?.size) {
    const representedQuestions = new Set<string>();
    for (const item of entries) {
      if (item.entry.questionId) representedQuestions.add(item.entry.questionId);
    }
    for (const qid of refusedQuestionIds) {
      if (representedQuestions.has(qid)) continue;
      if (explicitIds?.size && !explicitIds.has(qid)) continue;
      entries.push({
        tier: 3,
        entry: {
          needId: `decision:${threadId}:replaced:${qid}`,
          questionId: qid,
          title: '',
          question: '',
          options: [],
          referencesBrief: false,
          state: 'withdrawn',
        },
      });
    }
  }

  entries.sort(
    (a, b) =>
      a.tier - b.tier ||
      (b.entry.resolvedAt ?? '').localeCompare(a.entry.resolvedAt ?? '') ||
      a.entry.needId.localeCompare(b.entry.needId),
  );

  // Deduplicate by `questionId` after priority sorting so live and fetched
  // records for the same replaced/resolved question item never emit duplicate
  // entries that would cause unique-match checks in the iframe to reject both.
  const seenQuestionIds = new Set<string>();
  const deduped: BriefDecisionSyncEntry[] = [];
  for (const item of entries) {
    if (item.entry.questionId) {
      if (seenQuestionIds.has(item.entry.questionId)) continue;
      seenQuestionIds.add(item.entry.questionId);
    }
    deduped.push(item.entry);
  }
  return deduped;
}

function readOptionalId(obj: Record<string, unknown>, key: string): string | undefined {
  const val = obj[key];
  return typeof val === 'string' && val.trim() ? val.trim() : undefined;
}

function parseSubmissionQuestions(
  action: 'send' | 'ignore',
  data: Record<string, unknown>,
): {
  questions: BriefSubmissionQuestion[];
  cardDecisionId?: string;
  cardNeedId?: string;
  cardQuestionId?: string;
  briefQuestionCount?: number;
  note: string;
  cardId?: string;
  cardFp?: string;
} {
  const cardDecisionId = readOptionalId(data, 'decisionId');
  const cardNeedId = readOptionalId(data, 'needId');
  const cardQuestionId = readOptionalId(data, 'questionId');
  const cardId = readOptionalId(data, 'cardId');
  const cardFp = readOptionalId(data, 'cardFp');
  const note = typeof data.note === 'string' ? data.note.trim() : '';
  const briefQuestionCount =
    typeof data.briefQuestionCount === 'number' && Number.isInteger(data.briefQuestionCount)
      ? data.briefQuestionCount
      : undefined;

  const questions: BriefSubmissionQuestion[] = [];
  if (action === 'send' && Array.isArray(data.answers)) {
    for (let i = 0; i < data.answers.length; i += 1) {
      const raw = data.answers[i];
      if (!isPlainObject(raw)) continue;
      const id = readOptionalId(raw, 'id') ?? `q${i + 1}`;
      const question = typeof raw.question === 'string' ? raw.question.trim() : '';
      const selected = Array.isArray(raw.selected)
        ? raw.selected.filter((s): s is string => typeof s === 'string' && s.trim().length > 0)
        : [];
      const text = typeof raw.text === 'string' ? raw.text.trim() : '';
      const skipped = raw.skipped === true;
      const options = Array.isArray(raw.options)
        ? raw.options.filter((o): o is string => typeof o === 'string' && o.trim().length > 0)
        : undefined;
      questions.push({
        id,
        question,
        selected,
        text,
        skipped,
        ...(options?.length ? { options } : {}),
        ...(readOptionalId(raw, 'needId') ? { needId: readOptionalId(raw, 'needId') } : {}),
        ...(readOptionalId(raw, 'decisionId')
          ? { decisionId: readOptionalId(raw, 'decisionId') }
          : {}),
        ...(readOptionalId(raw, 'questionId')
          ? { questionId: readOptionalId(raw, 'questionId') }
          : {}),
      });
    }
  } else if (action === 'ignore') {
    if (Array.isArray(data.items) && data.items.length > 0) {
      for (let i = 0; i < data.items.length; i += 1) {
        const raw = data.items[i];
        if (!isPlainObject(raw)) continue;
        const id = readOptionalId(raw, 'id') ?? `q${i + 1}`;
        const question = typeof raw.question === 'string' ? raw.question.trim() : '';
        const options = Array.isArray(raw.options)
          ? raw.options.filter((o): o is string => typeof o === 'string' && o.trim().length > 0)
          : undefined;
        questions.push({
          id,
          question,
          selected: [],
          text: '',
          skipped: true,
          ...(options?.length ? { options } : {}),
          ...(readOptionalId(raw, 'needId') ? { needId: readOptionalId(raw, 'needId') } : {}),
          ...(readOptionalId(raw, 'decisionId')
            ? { decisionId: readOptionalId(raw, 'decisionId') }
            : {}),
          ...(readOptionalId(raw, 'questionId')
            ? { questionId: readOptionalId(raw, 'questionId') }
            : {}),
        });
      }
    } else if (Array.isArray(data.questions)) {
      for (let i = 0; i < data.questions.length; i += 1) {
        const q = data.questions[i];
        if (typeof q !== 'string' || !q.trim()) continue;
        questions.push({
          id: `q${i + 1}`,
          question: q.trim(),
          selected: [],
          text: '',
          skipped: true,
        });
      }
    }
  }

  return {
    questions,
    cardDecisionId,
    cardNeedId,
    cardQuestionId,
    briefQuestionCount,
    note,
    cardId,
    cardFp,
  };
}

function hasExplicitTarget(
  q: BriefSubmissionQuestion,
  cardIds: { decisionId?: string; needId?: string; questionId?: string },
  isSingleQuestionCard: boolean,
): boolean {
  return Boolean(
    q.needId ||
    q.decisionId ||
    q.questionId ||
    (isSingleQuestionCard && (cardIds.needId || cardIds.decisionId || cardIds.questionId)),
  );
}

function matchesExplicitId(
  q: BriefSubmissionQuestion,
  cardIds: { decisionId?: string; needId?: string; questionId?: string },
  need: NeedsHuman,
  isSingleQuestionCard: boolean,
): boolean {
  const qItemId = needQuestionId(need);
  const qIds = needQuestionIds(need);
  const ids = [
    q.needId,
    q.decisionId,
    q.questionId,
    ...(isSingleQuestionCard ? [cardIds.needId, cardIds.decisionId, cardIds.questionId] : []),
  ].filter((v): v is string => Boolean(v));
  for (const id of ids) {
    if (id === need.id || (qItemId && id === qItemId) || qIds.includes(id)) return true;
  }
  if (q.id === need.id || (qItemId && q.id === qItemId) || qIds.includes(q.id)) return true;
  return false;
}

function matchesQuestionText(q: BriefSubmissionQuestion, need: NeedsHuman): boolean {
  if (!q.question) return false;
  const nText = needQuestionText(need);
  return questionTextsMatch(q.question, nText) || questionTextsMatch(q.question, need.title);
}

function matchesOptionsOnly(q: BriefSubmissionQuestion, need: NeedsHuman): boolean {
  const nOpts = needOptions(need);
  return Boolean(q.options?.length && nOpts.length && optionListsMatch(q.options, nOpts));
}

/**
 * Matches a `<section data-rp-questions>` Send/Ignore submission against open
 * Needs-you decision cards on `threadId`, or on another thread when they name
 * the brief by full ID (`needLinksBrief`), using strict global multi-pass
 * priority (explicit IDs -> brief-referencing text -> thread text ->
 * unambiguous brief-referencing options / 1:1 singleton) and constructs
 * validated native `answer_question` / `dismiss_need` payloads.
 *
 * Questions whose `id` is already in `completedQuestionIds` (from an earlier
 * partial mixed attempt of the same nonce) are omitted from both `resolutions`
 * and `unmatched` so retries never duplicate already-answered decisions into chat.
 */
export function matchBriefSubmissionToOpenNeeds(
  briefId: string,
  threadId: string,
  action: 'send' | 'ignore',
  data: unknown,
  needs: readonly NeedsHuman[],
  heldAnswers: ReadonlyMap<string, Record<string, Answer>> = new Map(),
  completedQuestionIds?: ReadonlySet<string>,
  briefCards?: readonly BriefCardDescriptor[],
): BriefSubmissionMatchResult | null {
  if (!isPlainObject(data)) return null;
  const parsed = parseSubmissionQuestions(action, data);
  if (!parsed.questions.length) return null;

  const activeQuestions = completedQuestionIds?.size
    ? parsed.questions.filter((q) => !completedQuestionIds.has(q.id))
    : parsed.questions;
  const skippedCompletedCount = parsed.questions.length - activeQuestions.length;

  const linkable = (need: NeedsHuman) =>
    isLinkableDecisionCard(need) &&
    (need.threadId === threadId || needLinksBrief(need, briefId, threadId));
  const openCandidates = needs.filter((need) => {
    if (need.resolved || need.dismissed || !linkable(need)) return false;
    if (need.question) {
      if (need.question.state !== 'pending') return false;
      if (heldAnswers.has(need.question.id)) return false;
      return need.question.request?.questions?.length === 1;
    }
    // Legacy decision card without a question item can only be dismissed on Ignore.
    return action === 'ignore';
  });

  const noteDelivered = data.noteDelivered === true;
  const effectiveNote = noteDelivered ? '' : parsed.note;

  if (!openCandidates.length || !activeQuestions.length) {
    // When all questions were already completed (e.g. Q1 answered via Needs you,
    // Q2 skipped natively) and the separate note failed to save, preserve the
    // note so retry delivers it; if the note was already delivered on an earlier
    // attempt, `noteDelivered` or `HtmlPreview` deduplicates it cleanly.
    const unattachedNote =
      action === 'send' &&
      activeQuestions.length === 0 &&
      skippedCompletedCount > 0 &&
      effectiveNote
        ? effectiveNote
        : '';
    return {
      resolutions: [],
      unmatched: activeQuestions,
      matchedCount: 0,
      skippedCompletedCount,
      totalCount: parsed.questions.length,
      note: effectiveNote,
      unattachedNote,
      cardId: parsed.cardId,
      cardFp: parsed.cardFp,
    };
  }

  const cardIds = {
    decisionId: parsed.cardDecisionId,
    needId: parsed.cardNeedId,
    questionId: parsed.cardQuestionId,
  };
  const isSingleQuestionCard = parsed.questions.length === 1;
  const briefRefPool = openCandidates.filter((need) => needReferencesBrief(need, briefId));

  // Build global matching slots across the submitted card AND any sibling cards
  // in the brief so Passes 1-3 match identically to `syncAllCardsDecisions` in
  // `briefHtml.ts`. Sibling cards reserve their explicit/text matches first and
  // participate in option-only uniqueness checks so a second Yes/No card cannot
  // hijack another card's decision.
  interface MatchSlot {
    submittedIndex: number | null;
    q: BriefSubmissionQuestion;
    slotCardIds: { decisionId?: string; needId?: string; questionId?: string };
    slotSingleCard: boolean;
  }
  const submittedSlots: MatchSlot[] = activeQuestions.map((q, idx) => ({
    submittedIndex: idx,
    q,
    slotCardIds: cardIds,
    slotSingleCard: isSingleQuestionCard,
  }));

  const allSlots: MatchSlot[] = [];
  let siblingCardsIncluded = 0;
  if (briefCards?.length) {
    // Identify which declarative card corresponds to the submitted card so we
    // place all cards in exact document order (matching `syncAllCardsDecisions`
    // in `briefHtml.ts` regardless of which card submitted) and hydrate each
    // submitted question's full untruncated text/options/bindings.
    let matchedSubmittedCardIdx = -1;
    if (parsed.cardId) {
      matchedSubmittedCardIdx = briefCards.findIndex((card) => card.cardId === parsed.cardId);
    }
    if (matchedSubmittedCardIdx < 0) {
      matchedSubmittedCardIdx = briefCards.findIndex(
        (card) =>
          card.questions.length === parsed.questions.length &&
          card.questions.every(
            (cq, qi) =>
              cq.id === parsed.questions[qi].id &&
              (questionTextsMatch(cq.question, parsed.questions[qi].question) ||
                questionTextsMatch(
                  trimToPageBounds(cq.question, 160, 480),
                  parsed.questions[qi].question,
                )),
          ),
      );
    }
    if (matchedSubmittedCardIdx >= 0) {
      const submittedCard = briefCards[matchedSubmittedCardIdx];
      const byQid = new Map(submittedCard.questions.map((cq) => [cq.id, cq]));
      for (const slot of submittedSlots) {
        const desc =
          byQid.get(slot.q.id) ??
          (slot.submittedIndex !== null ? submittedCard.questions[slot.submittedIndex] : undefined);
        if (!desc) continue;
        slot.q = {
          ...slot.q,
          question: desc.question,
          ...(!slot.q.options?.length && desc.options.length ? { options: desc.options } : {}),
          ...(!slot.q.needId && desc.needId ? { needId: desc.needId } : {}),
          ...(!slot.q.decisionId && desc.decisionId ? { decisionId: desc.decisionId } : {}),
          ...(!slot.q.questionId && desc.questionId ? { questionId: desc.questionId } : {}),
        };
      }
    }
    for (let ci = 0; ci < briefCards.length; ci += 1) {
      if (ci === matchedSubmittedCardIdx) {
        allSlots.push(...submittedSlots);
        continue;
      }
      const card = briefCards[ci];
      siblingCardsIncluded += card.questions.length;
      const sibIds = {
        decisionId: card.decisionId,
        needId: card.needId,
        questionId: card.questionId,
      };
      const sibSingle = card.questions.length === 1;
      for (const cq of card.questions) {
        allSlots.push({
          submittedIndex: null,
          q: {
            id: cq.id,
            question: cq.question,
            selected: [],
            text: '',
            skipped: false,
            options: cq.options,
            needId: cq.needId,
            decisionId: cq.decisionId,
            questionId: cq.questionId,
          },
          slotCardIds: sibIds,
          slotSingleCard: sibSingle,
        });
      }
    }
    if (matchedSubmittedCardIdx < 0) allSlots.push(...submittedSlots);
  } else {
    allSlots.push(...submittedSlots);
  }
  const hasUnknownSiblingQuestions =
    parsed.briefQuestionCount !== undefined &&
    parsed.briefQuestionCount > parsed.questions.length + siblingCardsIncluded;

  const claimed = new Set<string>();
  const matchedSlot = new Map<number, NeedsHuman>();

  const tryUniqueMatch = (
    slotIdx: number,
    pool: readonly NeedsHuman[],
    predicate: (need: NeedsHuman) => boolean,
  ): boolean => {
    const hits = pool.filter((need) => !claimed.has(need.id) && predicate(need));
    if (hits.length !== 1) return false;
    claimed.add(hits[0].id);
    matchedSlot.set(slotIdx, hits[0]);
    return true;
  };

  // Pass 1: Explicit IDs reserved across all brief questions first. Explicit
  // targets (including a `q.id` that identifies a known linkable decision,
  // even after it resolves) are binding and never fall through to
  // heuristically retarget another decision card.
  const threadAllDecisions = needs.filter(linkable);
  const explicitTargetSlots = new Set<number>();
  for (let i = 0; i < allSlots.length; i += 1) {
    const slot = allSlots[i];
    const qIdTargetsKnownDecision = threadAllDecisions.some((need) => {
      const qItemId = needQuestionId(need);
      return (
        slot.q.id === need.id ||
        (qItemId !== undefined && slot.q.id === qItemId) ||
        needQuestionIds(need).includes(slot.q.id)
      );
    });
    if (
      hasExplicitTarget(slot.q, slot.slotCardIds, slot.slotSingleCard) ||
      qIdTargetsKnownDecision
    ) {
      explicitTargetSlots.add(i);
    }
    tryUniqueMatch(i, openCandidates, (need) =>
      matchesExplicitId(slot.q, slot.slotCardIds, need, slot.slotSingleCard),
    );
  }

  // Pass 2 & Pass 3: Heuristic brief-referencing text, option-list, and 1:1
  // singleton matching. Disabled when unseen programmatic sibling cards exist
  // whose explicit bindings could otherwise be stolen by heuristic matching.
  if (!hasUnknownSiblingQuestions) {
    // Pass 2: Brief-referencing exact/normalized question text matches across
    // all cards. Both candidate->slot and slot->candidate must be unique so
    // duplicate question texts across separate sections never cross-match
    // ambiguously regardless of which card submits. Also reserve sibling slots
    // matching already-resolved brief decisions by text (mirroring
    // `syncAllCardsDecisions`) so resolved sections do not block option-only
    // matching for an open sibling section.
    const textCandidates = new Map<number, NeedsHuman>();
    const textCandidateCounts = new Map<string, number>();
    for (let i = 0; i < allSlots.length; i += 1) {
      if (matchedSlot.has(i) || explicitTargetSlots.has(i)) continue;
      const hits = briefRefPool.filter(
        (need) => !claimed.has(need.id) && matchesQuestionText(allSlots[i].q, need),
      );
      if (hits.length === 1) {
        textCandidates.set(i, hits[0]);
        textCandidateCounts.set(hits[0].id, (textCandidateCounts.get(hits[0].id) ?? 0) + 1);
      }
    }
    for (const [slotIdx, candidate] of textCandidates) {
      if (textCandidateCounts.get(candidate.id) === 1 && !claimed.has(candidate.id)) {
        claimed.add(candidate.id);
        matchedSlot.set(slotIdx, candidate);
      }
    }

    const resolvedBriefRefPool = threadAllDecisions
      .filter(
        (need) =>
          (need.resolved ||
            need.dismissed ||
            Boolean(need.question && heldAnswers.has(need.question.id))) &&
          needReferencesBrief(need, briefId) &&
          (!need.resolution ||
            need.resolution === 'answered' ||
            need.resolution === 'not answered' ||
            need.resolution === 'resolved_by_thread'),
      )
      .sort((a, b) => (b.resolvedAt ?? '').localeCompare(a.resolvedAt ?? ''));
    const resolvedBoundSlots = new Set<number>();
    if (resolvedBriefRefPool.length > 0) {
      const resolvedTextCandidates = new Map<number, NeedsHuman>();
      const resolvedTextCounts = new Map<string, number>();
      for (let i = 0; i < allSlots.length; i += 1) {
        if (matchedSlot.has(i) || explicitTargetSlots.has(i)) continue;
        const hits = resolvedBriefRefPool.filter(
          (need) => !claimed.has(need.id) && matchesQuestionText(allSlots[i].q, need),
        );
        if (hits.length >= 1) {
          resolvedTextCandidates.set(i, hits[0]);
          resolvedTextCounts.set(hits[0].id, (resolvedTextCounts.get(hits[0].id) ?? 0) + 1);
        }
      }
      for (const [slotIdx, candidate] of resolvedTextCandidates) {
        if (resolvedTextCounts.get(candidate.id) === 1 && !claimed.has(candidate.id)) {
          claimed.add(candidate.id);
          resolvedBoundSlots.add(slotIdx);
          if (allSlots[slotIdx].submittedIndex === null) {
            matchedSlot.set(slotIdx, candidate);
          }
        }
      }
    }

    // Pass 3: Brief-referencing option-list matches (strictly unambiguous across
    // ALL brief questions) and 1:1 singleton. Skip slots already bound to a
    // resolved decision by text so editing an answered card never falls through
    // to answer a different open decision.
    const optionCandidates = new Map<number, NeedsHuman[]>();
    const optionCandidateCounts = new Map<string, number>();
    for (let i = 0; i < allSlots.length; i += 1) {
      if (matchedSlot.has(i) || explicitTargetSlots.has(i) || resolvedBoundSlots.has(i)) continue;
      const hits = briefRefPool.filter(
        (need) => !claimed.has(need.id) && matchesOptionsOnly(allSlots[i].q, need),
      );
      if (hits.length === 1) {
        optionCandidates.set(i, hits);
        optionCandidateCounts.set(hits[0].id, (optionCandidateCounts.get(hits[0].id) ?? 0) + 1);
      }
    }
    for (const [slotIdx, hits] of optionCandidates) {
      const candidate = hits[0];
      if (optionCandidateCounts.get(candidate.id) === 1 && !claimed.has(candidate.id)) {
        claimed.add(candidate.id);
        matchedSlot.set(slotIdx, candidate);
      }
    }

    if (
      isSingleQuestionCard &&
      allSlots.length === 1 &&
      !matchedSlot.has(0) &&
      !explicitTargetSlots.has(0) &&
      !resolvedBoundSlots.has(0) &&
      (parsed.briefQuestionCount === undefined || parsed.briefQuestionCount === 1)
    ) {
      const remainingBriefRefs = briefRefPool.filter((need) => !claimed.has(need.id));
      if (remainingBriefRefs.length === 1) {
        claimed.add(remainingBriefRefs[0].id);
        matchedSlot.set(0, remainingBriefRefs[0]);
      }
    }
  }

  const matchedByIndex = new Map<number, NeedsHuman>();
  for (const [slotIdx, hit] of matchedSlot) {
    const submittedIdx = allSlots[slotIdx].submittedIndex;
    if (submittedIdx !== null) matchedByIndex.set(submittedIdx, hit);
  }

  const matchedPairs: Array<{ q: BriefSubmissionQuestion; need: NeedsHuman }> = [];
  const unmatched: BriefSubmissionQuestion[] = [];
  for (let i = 0; i < activeQuestions.length; i += 1) {
    const hit = matchedByIndex.get(i);
    if (hit) matchedPairs.push({ q: activeQuestions[i], need: hit });
    else unmatched.push(activeQuestions[i]);
  }

  const attachNoteToMatched = Boolean(effectiveNote && unmatched.length === 0);
  let noteAttachedToNative = false;
  const resolutions: MatchedDecisionResolution[] = [];

  for (const { q, need } of matchedPairs) {
    if (!need.question) {
      resolutions.push({ kind: 'dismiss', briefQuestionId: q.id, need });
      continue;
    }
    const rq = need.question.request!.questions![0];
    const answersMap: Record<string, Answer> = {};
    if (action === 'ignore' || q.skipped) {
      answersMap[rq.id] = { selected: [], text: '', skipped: true };
    } else {
      const targetOptions = rq.options ?? [];
      const mappedSelected: string[] = [];
      const unmappedLabels: string[] = [];
      for (const chosen of q.selected) {
        const mapped = targetOptions.length ? matchOptionLabel(chosen, targetOptions) : undefined;
        if (mapped) {
          if (!mappedSelected.includes(mapped)) mappedSelected.push(mapped);
        } else {
          unmappedLabels.push(chosen);
        }
      }
      let finalSelected = mappedSelected;
      if (!rq.multiple && mappedSelected.length > 1) {
        finalSelected = [mappedSelected[0]];
        unmappedLabels.push(...mappedSelected.slice(1));
      }
      const textParts = [
        ...unmappedLabels,
        q.text,
        attachNoteToMatched ? effectiveNote : '',
      ].filter((part) => part.trim().length > 0);
      const finalText = textParts.join('\n').trim();
      if (finalSelected.length === 0 && !finalText) {
        answersMap[rq.id] = { selected: [], text: '', skipped: true };
      } else {
        answersMap[rq.id] = { selected: finalSelected, text: finalText };
        if (attachNoteToMatched && effectiveNote) noteAttachedToNative = true;
      }
    }
    resolutions.push({
      kind: 'answer',
      briefQuestionId: q.id,
      need,
      questionItemId: need.question.id,
      answers: answersMap,
    });
  }

  const unattachedNote =
    action === 'send' && attachNoteToMatched && !noteAttachedToNative ? effectiveNote : '';

  return {
    resolutions,
    unmatched,
    matchedCount: matchedPairs.length,
    skippedCompletedCount,
    totalCount: parsed.questions.length,
    note: effectiveNote,
    unattachedNote,
    cardId: parsed.cardId,
    cardFp: parsed.cardFp,
  };
}

/**
 * Human-readable summary of one matched decision resolution for the trusted
 * host confirmation stripe. A card on another thread than the brief's
 * (`threadId`) names its thread.
 */
export function describeDecisionResolution(
  resolution: MatchedDecisionResolution,
  threadId: string,
): string {
  const { need } = resolution;
  const title = `“${withoutCitationMarkers(need.title).trim()}”${
    need.threadId === threadId ? '' : ` on ${need.threadTitle}`
  }`;
  if (resolution.kind === 'dismiss') {
    return `Ignore ${title}`;
  }
  const first = Object.values(resolution.answers)[0];
  if (!first || first.skipped) {
    return `Ignore ${title}`;
  }
  const value = [...first.selected, first.text.trim()].filter(Boolean).join(' · ');
  return `Answer ${title}: ${value}`;
}

const utf8Encoder = new TextEncoder();

function utf8ByteLength(text: string): number {
  return utf8Encoder.encode(text).length;
}

function trimToPageBounds(raw: string, maxChars: number, maxBytes: number): string {
  const chars = [...raw];
  let out =
    chars.length > maxChars
      ? `${chars
          .slice(0, maxChars - 1)
          .join('')
          .trimEnd()}…`
      : raw;
  if (utf8ByteLength(out) <= maxBytes) return out;
  let lo = 0;
  let hi = [...out].length;
  const arr = [...out];
  while (lo < hi) {
    const mid = Math.ceil((lo + hi) / 2);
    const candidate = `${arr
      .slice(0, Math.max(0, mid - 1))
      .join('')
      .trimEnd()}…`;
    if (utf8ByteLength(candidate) <= maxBytes) lo = mid;
    else hi = mid - 1;
  }
  out = `${arr
    .slice(0, Math.max(0, lo - 1))
    .join('')
    .trimEnd()}…`;
  return out;
}

/**
 * Formats the remaining unlinked brief-only questions (or an unattached note
 * when all linked questions were skipped) into a bounded page reply text +
 * structured data payload for `submitOutbox`, respecting `MAX_PAGE_REPLY_*` limits.
 */
export function formatUnmatchedBriefReply(
  action: 'send' | 'ignore',
  match: BriefSubmissionMatchResult,
): { text: string; data: Record<string, unknown> } {
  if (action === 'ignore') {
    const qs = match.unmatched.map((q) => q.question).filter(Boolean);
    const rawText =
      qs.length === 1 ? `Ignored: ${qs[0]}` : `Ignored ${match.unmatched.length} questions`;
    const text = trimToPageBounds(rawText, MAX_PAGE_REPLY_TEXT_CHARS, MAX_PAGE_REPLY_TEXT_BYTES);
    const base = {
      action: 'ignore',
      skipped: true,
      ...(match.cardId ? { cardId: match.cardId } : {}),
      ...(match.cardFp ? { cardFp: match.cardFp } : {}),
    };
    const boundedQs: string[] = [];
    for (const q of qs) {
      const candidate = [...boundedQs, q];
      if (
        utf8ByteLength(JSON.stringify({ ...base, questions: candidate })) >
        MAX_PAGE_REPLY_DATA_BYTES
      ) {
        break;
      }
      boundedQs.push(q);
    }
    return {
      text,
      data: { ...base, questions: boundedQs },
    };
  }
  const lines: string[] = [];
  const labelLimit =
    match.unmatched.length > 1
      ? Math.max(24, Math.min(80, Math.floor(1400 / match.unmatched.length)))
      : 80;
  for (const q of match.unmatched) {
    const parts = [...q.selected, q.text].filter(Boolean);
    const val = q.skipped ? 'Skipped' : parts.join(' · ');
    if (match.unmatched.length > 1 && q.question) {
      const qChars = [...q.question];
      const shortQ =
        qChars.length > labelLimit
          ? `${qChars
              .slice(0, labelLimit - 1)
              .join('')
              .trimEnd()}…`
          : q.question;
      lines.push(`${shortQ}: ${val || '—'}`);
    } else if (val) {
      lines.push(val);
    }
  }
  const noteToInclude = match.unmatched.length > 0 ? match.note : match.unattachedNote;
  if (noteToInclude) {
    lines.push(lines.length > 0 ? `Additional note: ${noteToInclude}` : noteToInclude);
  }
  const text = trimToPageBounds(
    lines.join('\n') || 'Answered brief questions',
    MAX_PAGE_REPLY_TEXT_CHARS,
    MAX_PAGE_REPLY_TEXT_BYTES,
  );
  const buildData = (includeQuestion: boolean): Record<string, unknown> => ({
    action: 'send',
    ...(match.cardId ? { cardId: match.cardId } : {}),
    ...(match.cardFp ? { cardFp: match.cardFp } : {}),
    answers: match.unmatched.map((q) => ({
      id: q.id,
      ...(includeQuestion && q.question
        ? { question: trimToPageBounds(q.question, 160, 480) }
        : {}),
      selected: q.selected,
      ...(q.text ? { text: q.text } : {}),
      ...(q.skipped ? { skipped: true } : {}),
    })),
    ...(noteToInclude ? { note: noteToInclude } : {}),
  });
  let data = buildData(true);
  if (utf8ByteLength(JSON.stringify(data)) > MAX_PAGE_REPLY_DATA_BYTES) {
    data = buildData(false);
  }
  if (utf8ByteLength(JSON.stringify(data)) > MAX_PAGE_REPLY_DATA_BYTES) {
    data = {
      action: 'send',
      ...(match.cardId ? { cardId: match.cardId } : {}),
      ...(match.cardFp ? { cardFp: match.cardFp } : {}),
      ...(noteToInclude ? { note: trimToPageBounds(noteToInclude, 1000, 2000) } : {}),
    };
  }
  return { text, data };
}
