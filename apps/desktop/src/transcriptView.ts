import { createContext } from 'react';
import type { PeerRow } from './peerRows';
import type { WorkRun } from './WorkBlock';
import type { Attachment, Item } from './types';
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
  /**
   * The turn's last span while work is unfinished, or its busy background
   * tail; never while the thread runs nothing (`live`), whatever the states
   * of the copies the window holds, one of which may have missed its end.
   */
  active: boolean;
  /** The name of the span's latest tool call. */
  lastTool?: string;
  /** The span's latest tool call, when the span holds its items. */
  lastCall?: Item;
  /** The first item of the work a span read from `turns` rows stands for; it holds no entries. */
  itemId?: string;
  /** The seqs of the first and last item of the work a span read from `turns` rows stands for. */
  seqs?: { seq: number; through: number };
  /** The videos the work a span read from `turns` rows stands for attached, newest last. */
  videos?: Attachment[];
  /** The running calls the window holds in the work of a span whose items are not read. */
  runningCalls?: string[];
  /**
   * The last seq before the row after a span read from `turns` rows: an
   * active span reads its items up to it, taking in calls made since its row
   * was written. Absent for the transcript's last span.
   */
  readTo?: number;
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
  /** The videos the run's tool calls attached, newest last (`VIDEOS` in `core/src/turns.rs`). */
  videos?: Attachment[];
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
 * A thread's turns as its transcript shows them: each item entry, or the
 * window's own copy of it, and each run of work as a span with no entries,
 * which opens to its work once its items are read. An entry
 * still running or pending shows only as the window's copy: a streaming
 * reply's row holds no text, and an approval or a question is answered from
 * the whole item, not one cut at 1 KiB. Held items newer than every row
 * follow, those `isUpdate` folds as spans of their own. Tool calls among them
 * follow only when the rows are the transcript (`whole`); before the items
 * load, the item load shows them. No span is active unless `live`, the
 * thread running a turn or a tool call.
 */
export function fromTurns(
  threadId: string,
  turns: readonly TurnEntry[],
  held: readonly Item[],
  busy = false,
  whole = false,
  live = true,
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
      if (entry.videos?.length) span.videos = [...(span.videos ?? []), ...entry.videos];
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
    // An entry the window holds a newer copy of that is no longer shown, as a
    // reply turned background, folds into the work until its row is refolded.
    if (whole && copy && !isUpdate(copy)) {
      if (!span) {
        span = newSpan(copy.id);
        rows.push(span);
      }
      if (copy.seq !== undefined)
        span.seqs = { seq: span.seqs?.seq ?? copy.seq, through: copy.seq };
      includeItem(span, copy);
      continue;
    }
    span = undefined;
    if (copy) rows.push(copy);
    else if (entry.state === 'complete' || entry.state === 'resolved')
      rows.push({ ...entry, message: withText(entry), threadId });
  }
  for (const item of held) {
    if (
      listed.has(item.id) ||
      (item.kind === 'tool' && !whole && !isUpdate(item)) ||
      (item.seq ?? Infinity) <= through
    )
      continue;
    if (isBlankReply(item)) continue;
    if (!isUpdate(item)) {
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
  if (whole) activeAsCollapsed(rows, busy);
  else if (span && busy) span.active = true;
  if (!live) for (const row of rows) if (row.kind === 'collapsed') row.active = false;
  return rows;
}

/**
 * Marks the spans of `rows`, the transcript, active as `collapseUpdates` does
 * the spans of items: only each turn's last span, while anything in the turn is unfinished
 * or, for the newest turn of a busy thread, while that span ends the rows.
 */
function activeAsCollapsed(rows: (Item | CollapsedSpan)[], busy: boolean) {
  let last: CollapsedSpan | undefined;
  let unfinished = false;
  const finishTurn = (open: boolean) => {
    if (last) last.active = unfinished || (open && rows.at(-1) === last);
    last = undefined;
    unfinished = false;
  };
  for (const row of rows) {
    if (row.kind === 'collapsed') {
      unfinished ||= row.active;
      row.active = false;
      last = row;
    } else if (row.kind === 'user' && messageOf(row).type !== 'notice') finishTurn(false);
  }
  finishTurn(busy);
}

const settledCopies = new WeakMap<Item, Item>();

/**
 * `items`, for a thread that runs no turn, with each call the window holds as
 * running that the thread does not list in `running` shown finished: it has
 * ended, though the window may have missed the event that said so. Each such
 * item keeps one copy, so unchanged items keep their identity. `stale` names them.
 */
export function settleCalls(
  items: Item[],
  running: ReadonlySet<string> | undefined,
): { items: Item[]; stale: Item[] } {
  const stale = items.filter(
    (item) =>
      item.kind === 'tool' &&
      (item.state === 'running' || item.state === 'pending') &&
      !running?.has(item.id),
  );
  if (!stale.length) return { items, stale };
  const settled = (item: Item) => {
    let copy = settledCopies.get(item);
    if (!copy) settledCopies.set(item, (copy = { ...item, state: 'complete' }));
    return copy;
  };
  const ended = new Set(stale);
  return { items: items.map((item) => (ended.has(item) ? settled(item) : item)), stale };
}

/** The bytes at which a `turns` row cuts a string (`HEAD` in `core/src/turns.rs`). */
const HEAD = 1024;
const encoder = new TextEncoder();

/**
 * `next`, a row's entries from the change log, with each string the row
 * cut back whole where `held`, the thread's entries the window already
 * holds, has it whole: a row read whole (`full`) that the tail then sends
 * again keeps what the window read. A cut string is the first `HEAD`
 * bytes of the whole one, cut at a character. Only a held copy of the same
 * item write (`rev`), and for the text one of the length the row names
 * (`textBytes`), lends its strings, and a running reply its text so far.
 */
export function keepWhole(
  next: TurnEntry[],
  held: ReadonlyMap<string, TurnEntry> | undefined,
): TurnEntry[] {
  if (!held?.size) return next;
  return next.map((entry) => {
    if (entry.kind === 'work') return entry;
    const old = held.get(entry.id);
    if (!old || old.kind === 'work' || old.rev !== entry.rev) return entry;
    // A row holds no running text; a whole read of the same write does.
    if (entry.state === 'running' && old.state === 'running' && !entry.text && old.text)
      return { ...entry, text: old.text };
    const cutBytes = (entry as { textBytes?: number }).textBytes;
    if (cutBytes !== undefined && cutBytes !== encoder.encode(old.text).length) return entry;
    const whole = uncut(entry, old) as typeof entry & { textBytes?: number };
    if (whole !== entry && whole.text !== entry.text) delete whole.textBytes;
    return whole;
  });
}

/**
 * Whether a `turns` row may hold `entry` cut: its text names a cut length
 * (`textBytes`), or some other string is as long as a cut leaves one, such
 * as a created plan's card output. A string that long and whole reads once
 * more, needlessly.
 */
export function mayBeCut(entry: TurnEntry): boolean {
  if (entry.kind === 'work') return false;
  if ((entry as { textBytes?: number }).textBytes !== undefined) return true;
  const cutLength = (value: unknown): boolean => {
    if (typeof value === 'string')
      return (
        value.length > (HEAD - 4) / 4 &&
        value.length <= HEAD &&
        encoder.encode(value).length > HEAD - 4 &&
        encoder.encode(value).length <= HEAD
      );
    if (Array.isArray(value)) return value.some(cutLength);
    if (value && typeof value === 'object') return Object.values(value).some(cutLength);
    return false;
  };
  return cutLength(entry);
}

function uncut(cut: unknown, whole: unknown): unknown {
  if (typeof cut === 'string')
    return typeof whole === 'string' &&
      whole.length > cut.length &&
      whole.startsWith(cut) &&
      encoder.encode(cut).length > HEAD - 4
      ? whole
      : cut;
  if (!cut || typeof cut !== 'object' || !whole || typeof whole !== 'object') return cut;
  if (Array.isArray(cut)) {
    if (!Array.isArray(whole)) return cut;
    let changed = false;
    const result = cut.map((value, index) => {
      const restored = uncut(value, whole[index]);
      changed ||= restored !== value;
      return restored;
    });
    return changed ? result : cut;
  }
  let result: Record<string, unknown> | undefined;
  for (const [key, value] of Object.entries(cut)) {
    const restored = uncut(value, (whole as Record<string, unknown>)[key]);
    if (restored !== value) (result ??= { ...(cut as Record<string, unknown>) })[key] = restored;
  }
  return result ?? cut;
}

/** The items a thread's `turns` rows show, other than its work, as whole items. */
export function turnItems(threadId: string, turns: readonly TurnEntry[]): Item[] {
  const items: Item[] = [];
  for (const entry of turns)
    if (entry.kind !== 'work') items.push({ ...entry, message: withText(entry), threadId });
  return items;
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
  let prevLive = true;
  let prevRows: (Item | CollapsedSpan)[] = [];
  let prevCheckpoints: CollapseCheckpoint[] = [INITIAL_COLLAPSE_CHECKPOINT];

  return (entries: TranscriptEntry[], busy: boolean, live = true): (Item | CollapsedSpan)[] => {
    if (entries === prevEntries && busy === prevBusy && live === prevLive) {
      return prevRows;
    }
    // Every settled span's `active` depends on `live`: start over when it changes.
    if (live !== prevLive) {
      prevEntries = [];
      prevRows = [];
      prevCheckpoints = [INITIAL_COLLAPSE_CHECKPOINT];
      prevLive = live;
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
        setSpanActive(lastSpanRow, live && (unfinished || (active && openSpanRow === lastSpanRow)));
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
    prevLive = live;
    prevRows = result;
    prevCheckpoints = checkpoints;
    return result;
  };
}

/**
 * The transcript's rows: each item `isUpdate` keeps, and every run of other
 * entries between them as one span that opens to show them. No span is
 * active unless `live`, the thread running a turn or a tool call.
 */
export function collapseUpdates(
  entries: TranscriptEntry[],
  busy: boolean,
  live = true,
): (Item | CollapsedSpan)[] {
  const result: (Item | CollapsedSpan)[] = [];
  let span: CollapsedSpan | undefined;
  let lastSpan: CollapsedSpan | undefined;
  let unfinished = false;
  const finishTurn = (active: boolean) => {
    if (lastSpan) lastSpan.active = live && (unfinished || (active && span === lastSpan));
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
