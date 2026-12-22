import { createContext } from 'react';
import type { PeerRow } from './peerRows';
import type { WorkRun } from './WorkBlock';
import type { Item } from './types';
import { messageOf } from './userMessage';

/** Text read from `turns` rows, any string of which may be cut at 1 KiB: nothing in it offers a copy. */
export const CutText = createContext(false);

export type TranscriptEntry = Item | WorkRun | PeerRow;

/** A contiguous run of background transcript entries. */
export interface CollapsedSpan {
  kind: 'collapsed';
  id: string;
  entries: TranscriptEntry[];
  events: number;
  startAt?: string;
  endAt?: string;
  /** The turn's last span while work is unfinished, or its busy background tail. */
  active: boolean;
  /** The name of the span's latest tool call. */
  lastTool?: string;
  /** The span's latest tool call, when the span holds its items. */
  lastCall?: Item;
  /** The first item of the work a span read from `turns` rows stands for; it holds no entries. */
  itemId?: string;
  /** The seqs of the first and last item of the work a span read from `turns` rows stands for. */
  seqs?: { seq: number; through: number };
}

/** A run of work in a `turns` row: the tool calls, reasoning and notices between two entries. */
export interface TurnWork {
  kind: 'work';
  id: string;
  /** First sequence of the source row, retained when the window flattens rows. */
  rowSeq?: number;
  seq: number;
  through: number;
  events: number;
  startAt?: string | null;
  endAt?: string | null;
  unfinished: number;
  lastTool?: string | null;
}

/**
 * One entry of a `turns` row (`core/src/turns.rs`): an item as the row holds
 * it, with every string cut at 1 KiB and no thread id, or a run of work.
 */
export type TurnEntry = Omit<Item, 'threadId'> | TurnWork;

/** Only skip a whole, text-only reply. A cut preview may omit the visible text. */
export function isBlankReply(item: Omit<Item, 'threadId'>): boolean {
  return (
    item.kind === 'assistant' &&
    !item.attachments?.length &&
    !item.needs?.length &&
    !item.answers &&
    !item.to &&
    !('textBytes' in item) &&
    !/[^\p{White_Space}\p{Default_Ignorable_Code_Point}]/u.test(item.text)
  );
}

/**
 * A thread's turns as its transcript shows them before its items load: each
 * item entry, or the window's own copy of it, and each run of work as a span
 * with no entries, which opens to its work once the items load. An entry
 * still running or pending shows only as the window's copy: a streaming
 * reply's row holds no text, and an approval or a question is answered from
 * the whole item, not one cut at 1 KiB. Held items newer than every row
 * follow, but not tools, whose work the rows count.
 */
export function fromTurns(
  threadId: string,
  turns: readonly TurnEntry[],
  held: readonly Item[],
  busy = false,
): (Item | CollapsedSpan)[] {
  const copies = new Map(held.map((item) => [item.id, item]));
  const listed = new Set(turns.map((entry) => entry.id));
  let through = -Infinity;
  const rows: (Item | CollapsedSpan)[] = [];
  let span: CollapsedSpan | undefined;
  let lastEventRow: number | undefined;
  let skippedReply = false;
  for (const entry of turns) {
    through = Math.max(through, entry.kind === 'work' ? entry.through : (entry.seq ?? through));
    if (entry.kind === 'work') {
      // A row break every 64 items must not give hidden reasoning its own
      // header. Keep separate previews for real page breaks, but join work
      // split only by an invisible reply, just as the loaded transcript does.
      const joinAcrossReply = skippedReply && lastEventRow === entry.rowSeq;
      if (!span || (!joinAcrossReply && span.events > 0 && entry.events > 0)) {
        span = newSpan(entry.id);
        span.seqs = { seq: entry.seq, through: entry.through };
        rows.push(span);
      } else if (span.seqs) span.seqs.through = entry.through;
      span.events += entry.events;
      span.active ||= entry.unfinished > 0;
      span.lastTool = entry.lastTool ?? span.lastTool;
      includeTime(span, entry.startAt, entry.endAt);
      if (entry.events > 0) lastEventRow = entry.rowSeq;
      skippedReply = false;
      continue;
    }
    const copy = copies.get(entry.id);
    if (isBlankReply(copy ?? entry)) {
      skippedReply = true;
      continue;
    }
    span = undefined;
    if (copy) rows.push(copy);
    else if (entry.state === 'complete' || entry.state === 'resolved')
      rows.push({ ...entry, message: withText(entry), threadId });
  }
  for (const item of held) {
    if (listed.has(item.id) || item.kind === 'tool' || (item.seq ?? Infinity) <= through) continue;
    if (isBlankReply(item)) continue;
    if (item.kind === 'reasoning') {
      if (!span) {
        span = newSpan(item.id);
        rows.push(span);
      }
      if (item.seq !== undefined)
        span.seqs = { seq: span.seqs?.seq ?? item.seq, through: item.seq };
      span.active ||= item.state === 'running' || item.state === 'pending';
      includeItem(span, item);
    } else {
      span = undefined;
      rows.push(item);
    }
  }
  if (span && busy) span.active = true;
  return rows;
}

/** A row drops the copy of an item's text its `message` holds; this puts it back. */
function withText(entry: Omit<Item, 'threadId'>): Item['message'] {
  const { message } = entry;
  if (!message) return message;
  if (message.type === 'text' || message.type === 'request')
    return { ...message, text: entry.text };
  return message;
}

/** Tools whose result is a document the user keeps seeing, as a card in the transcript. */
export const CREATED_DOCUMENTS: Record<string, 'plan' | 'brief'> = {
  create_plan: 'plan',
  create_brief: 'brief',
};

/** The document a `create_plan` or `create_brief` call saved, or undefined while it runs or
 * when it failed. */
export function createdPlan(
  item: Item,
): { id: string; title: string; summary: string } | undefined {
  if (!CREATED_DOCUMENTS[item.tool?.name ?? ''] || item.state !== 'complete' || !item.tool?.output)
    return;
  try {
    const plan: unknown = JSON.parse(item.tool.output);
    if (
      plan &&
      typeof plan === 'object' &&
      'id' in plan &&
      typeof plan.id === 'string' &&
      'title' in plan &&
      typeof plan.title === 'string' &&
      'summary' in plan &&
      typeof plan.summary === 'string'
    )
      return { id: plan.id, title: plan.title, summary: plan.summary };
  } catch {
    return;
  }
}

/** What the transcript keeps visible between collapsed spans. */
export function isUpdate(item: Item): boolean {
  switch (item.kind) {
    case 'user': {
      const type = messageOf(item).type;
      return type !== 'request' && type !== 'notice';
    }
    case 'assistant':
      return item.display !== 'background';
    case 'question':
    case 'approval':
    case 'error':
    case 'system':
      return true;
    case 'tool':
      // A plan this thread created is a result, shown as its card.
      return !item.originThreadId && createdPlan(item) !== undefined;
    default:
      return false;
  }
}

function newSpan(id: string): CollapsedSpan {
  return {
    kind: 'collapsed',
    id: `collapsed-${id}`,
    itemId: id,
    entries: [],
    events: 0,
    active: false,
  };
}

function includeTime(span: CollapsedSpan, start?: string | null, end?: string | null) {
  if (start && (!span.startAt || Date.parse(start) < Date.parse(span.startAt)))
    span.startAt = start;
  if (end && (!span.endAt || Date.parse(end) > Date.parse(span.endAt))) span.endAt = end;
}

function includeItem(span: CollapsedSpan, item: Item) {
  if (item.kind !== 'reasoning' || item.text.trim()) span.events++;
  includeTime(span, item.at, item.doneAt ?? item.at);
  if (item.kind === 'tool' && item.tool?.name) {
    span.lastTool = item.tool.name;
    span.lastCall = item;
  }
}

interface CollapseCheckpoint {
  rowCount: number;
  openSpanRow: number;
  openSpanStartEntry: number;
  lastSpanRow: number;
  unfinished: boolean;
}

const INITIAL_COLLAPSE_CHECKPOINT: CollapseCheckpoint = {
  rowCount: 0,
  openSpanRow: -1,
  openSpanStartEntry: -1,
  lastSpanRow: -1,
  unfinished: false,
};

/**
 * Incremental version of `collapseUpdates` that reuses settled prefix rows
 * (both items and `CollapsedSpan` objects) by reference identity when only
 * the tail of `entries` changes, avoiding O(N) recomputation per streamed token.
 */
export function createUpdateCollapser() {
  let prevEntries: readonly TranscriptEntry[] = [];
  let prevBusy = false;
  let prevRows: (Item | CollapsedSpan)[] = [];
  let prevCheckpoints: CollapseCheckpoint[] = [INITIAL_COLLAPSE_CHECKPOINT];

  return (entries: TranscriptEntry[], busy: boolean): (Item | CollapsedSpan)[] => {
    if (entries === prevEntries && busy === prevBusy) {
      return prevRows;
    }

    let common = 0;
    const minLen = Math.min(prevEntries.length, entries.length);
    while (common < minLen && prevEntries[common] === entries[common]) common++;

    if (common === entries.length && common === prevEntries.length && busy === prevBusy) {
      return prevRows;
    }

    const atCommon = prevCheckpoints[common] ?? INITIAL_COLLAPSE_CHECKPOINT;
    const nextEntry = entries[common];
    const closesOpenSpan =
      nextEntry !== undefined &&
      nextEntry.kind !== 'work' &&
      nextEntry.kind !== 'peers' &&
      isUpdate(nextEntry);
    // Reuse an open span at `common` only if the previous run did NOT append
    // `prevEntries[common]` into that same span (e.g., a running `create_plan`
    // or `create_brief` transitioning into a completed document card).
    const spanEndedAtCommon = prevCheckpoints[common + 1]?.openSpanRow !== atCommon.openSpanRow;
    const resumeEntry =
      atCommon.openSpanRow !== -1 && !(closesOpenSpan && spanEndedAtCommon)
        ? atCommon.openSpanStartEntry
        : common;
    const start = prevCheckpoints[resumeEntry] ?? INITIAL_COLLAPSE_CHECKPOINT;

    const result: (Item | CollapsedSpan)[] =
      start.rowCount > 0 ? prevRows.slice(0, start.rowCount) : [];
    const checkpoints: CollapseCheckpoint[] = prevCheckpoints.slice(0, resumeEntry + 1);

    let span: CollapsedSpan | undefined;
    let openSpanRow = -1;
    let openSpanStartEntry = -1;
    let lastSpanRow = start.lastSpanRow;
    let unfinished = start.unfinished;

    const setSpanActive = (rowIdx: number, active: boolean) => {
      const target = result[rowIdx] as CollapsedSpan;
      if (target.active !== active) {
        result[rowIdx] = { ...target, active };
      }
    };

    const finishTurn = (active: boolean) => {
      if (lastSpanRow !== -1) {
        setSpanActive(lastSpanRow, unfinished || (active && openSpanRow === lastSpanRow));
      }
      span = undefined;
      openSpanRow = -1;
      openSpanStartEntry = -1;
      lastSpanRow = -1;
      unfinished = false;
    };

    for (let i = resumeEntry; i < entries.length; i++) {
      const entry = entries[i];
      if (entry.kind === 'user' && messageOf(entry).type !== 'notice') finishTurn(false);
      if (entry.kind !== 'work' && entry.kind !== 'peers' && isUpdate(entry)) {
        span = undefined;
        openSpanRow = -1;
        openSpanStartEntry = -1;
        result.push(entry);
      } else {
        const items = entry.kind === 'work' || entry.kind === 'peers' ? entry.items : [entry];
        if (!span) {
          if (lastSpanRow !== -1) setSpanActive(lastSpanRow, false);
          span = newSpan(entry.id);
          openSpanRow = result.length;
          openSpanStartEntry = i;
          lastSpanRow = openSpanRow;
          result.push(span);
        }
        span.entries.push(entry);
        for (const item of items) {
          if (item.state === 'running' || item.state === 'pending') unfinished = true;
          includeItem(span, item);
        }
      }
      checkpoints.push({
        rowCount: result.length,
        openSpanRow,
        openSpanStartEntry,
        lastSpanRow,
        unfinished,
      });
    }
    finishTurn(busy);

    prevEntries = entries;
    prevBusy = busy;
    prevRows = result;
    prevCheckpoints = checkpoints;
    return result;
  };
}

/**
 * The transcript's rows: each item `isUpdate` keeps, and every run of other
 * entries between them as one span that opens to show them.
 */
export function collapseUpdates(
  entries: TranscriptEntry[],
  busy: boolean,
): (Item | CollapsedSpan)[] {
  const result: (Item | CollapsedSpan)[] = [];
  let span: CollapsedSpan | undefined;
  let lastSpan: CollapsedSpan | undefined;
  let unfinished = false;
  const finishTurn = (active: boolean) => {
    if (lastSpan) lastSpan.active = unfinished || (active && span === lastSpan);
    span = undefined;
    lastSpan = undefined;
    unfinished = false;
  };
  for (const entry of entries) {
    if (entry.kind === 'user' && messageOf(entry).type !== 'notice') finishTurn(false);
    if (entry.kind !== 'work' && entry.kind !== 'peers' && isUpdate(entry)) {
      span = undefined;
      result.push(entry);
      continue;
    }
    const items = entry.kind === 'work' || entry.kind === 'peers' ? entry.items : [entry];
    if (!span) {
      span = newSpan(entry.id);
      result.push(span);
      lastSpan = span;
    }
    span.entries.push(entry);
    for (const item of items) {
      if (item.state === 'running' || item.state === 'pending') unfinished = true;
      includeItem(span, item);
    }
  }
  finishTurn(busy);
  return result;
}

/**
 * The reply that concludes each turn that did work: the turn's last assistant
 * message after its last run of work. A turn still running has none yet.
 */
export function turnConclusions(entries: TranscriptEntry[], busy: boolean): Set<string> {
  const conclusions = new Set<string>();
  let worked = false;
  let last: string | undefined;
  const finishTurn = () => {
    if (worked && last) conclusions.add(last);
    worked = false;
    last = undefined;
  };
  for (const entry of entries) {
    if (entry.kind === 'user' && messageOf(entry).type !== 'notice') finishTurn();
    else if (entry.kind === 'work') {
      worked = true;
      last = undefined;
    } else if (entry.kind === 'assistant' && entry.display !== 'background') last = entry.id;
  }
  if (!busy) finishTurn();
  return conclusions;
}
