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
  /** The first item of the work a span read from `turns` rows stands for; it holds no entries. */
  itemId?: string;
  /** The seqs of the first and last item of the work a span read from `turns` rows stands for. */
  seqs?: { seq: number; through: number };
}

/** A run of work in a `turns` row: the tool calls, reasoning and notices between two entries. */
export interface TurnWork {
  kind: 'work';
  id: string;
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
): (Item | CollapsedSpan)[] {
  const copies = new Map(held.map((item) => [item.id, item]));
  const listed = new Set(turns.map((entry) => entry.id));
  let through = -Infinity;
  const rows: (Item | CollapsedSpan)[] = [];
  for (const entry of turns) {
    through = Math.max(through, entry.kind === 'work' ? entry.through : (entry.seq ?? through));
    if (entry.kind === 'work')
      rows.push({
        kind: 'collapsed',
        id: `collapsed-${entry.id}`,
        itemId: entry.id,
        seqs: { seq: entry.seq, through: entry.through },
        entries: [],
        events: entry.events,
        startAt: entry.startAt ?? undefined,
        endAt: entry.endAt ?? undefined,
        active: entry.unfinished > 0,
        lastTool: entry.lastTool ?? undefined,
      });
    else if (copies.has(entry.id)) rows.push(copies.get(entry.id)!);
    else if (entry.state === 'complete' || entry.state === 'resolved')
      rows.push({ ...entry, message: withText(entry), threadId });
  }
  for (const item of held)
    if (!listed.has(item.id) && item.kind !== 'tool' && (item.seq ?? Infinity) > through)
      rows.push(item);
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
      span = {
        kind: 'collapsed',
        id: `collapsed-${entry.id}`,
        itemId: entry.id,
        entries: [],
        events: 0,
        active: false,
      };
      result.push(span);
      lastSpan = span;
    }
    span.entries.push(entry);
    span.events += items.length;
    for (const item of items) {
      if (item.state === 'running' || item.state === 'pending') unfinished = true;
      if (item.at && (!span.startAt || Date.parse(item.at) < Date.parse(span.startAt)))
        span.startAt = item.at;
      const end = item.doneAt ?? item.at;
      if (end && (!span.endAt || Date.parse(end) > Date.parse(span.endAt))) span.endAt = end;
      if (item.kind === 'tool' && item.tool?.name) span.lastTool = item.tool.name;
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
