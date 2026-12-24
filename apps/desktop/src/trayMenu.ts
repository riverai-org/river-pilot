import { shownNeed } from './citationMarkers';
import { needControlKey, openNeeds, type HumanNeed } from './NeedsYou';
import type { Item, NeedsHuman, Thread } from './types';

export type TrayBadge = 'none' | 'unread' | 'needs_you';

export interface TrayNeedItem {
  id: string;
  label: string;
  threadId: string;
  itemId?: string;
}

export interface TrayThreadItem {
  id: string;
  label: string;
}

export interface TrayStatePayload {
  badge: TrayBadge;
  needsCount: number;
  unreadCount: number;
  needs: TrayNeedItem[];
  recent: TrayThreadItem[];
}

export interface TrayOpenTarget {
  threadId: string;
  itemId?: string;
  needId?: string;
}

/** Maximum Needs-you entries sent to the native tray (top 5 inline, remainder under More). */
export const TRAY_MAX_NEEDS = 15;
/** Maximum recent threads sent to the native tray (top 3 inline, remainder under More). */
export const TRAY_MAX_RECENT = 13;
/** Soft character cap for single-line native menu labels. */
export const TRAY_LABEL_MAX_CHARS = 48;

const EMPTY_ITEMS: readonly Item[] = [];
const EMPTY_CLOSABLE: ReadonlySet<string> = new Set();
const EMPTY_HELD: ReadonlyMap<string, ReadonlySet<string>> = new Map();
const EMPTY_RESOLVED: ReadonlySet<string> = new Set();

export interface PendingTrayControl {
  id: string;
  threadId: string;
  kind: 'question' | 'approval';
  title: string;
  at: string;
}

/**
 * Extracts only pending in-thread question/approval controls as a compact
 * string key so `App` can skip recomputing the full tray snapshot during
 * streaming text/tool updates.
 */
export function pendingTrayControlsKey(items: readonly Item[]): string {
  const pending: PendingTrayControl[] = [];
  for (const item of items) {
    if ((item.kind !== 'question' && item.kind !== 'approval') || item.state !== 'pending')
      continue;
    pending.push({
      id: item.id,
      threadId: item.threadId,
      kind: item.kind,
      title: item.request?.form?.title || item.request?.questions?.[0]?.question || item.text || '',
      at: item.at ?? '',
    });
  }
  return pending.length ? JSON.stringify(pending) : '';
}

const PRIORITY_RANK: Record<NonNullable<NeedsHuman['priority']>, number> = {
  p0: 0,
  p1: 1,
  p2: 2,
  p3: 3,
};

function priorityRank(priority: NeedsHuman['priority']): number {
  return priority ? PRIORITY_RANK[priority] : 4;
}

function pausesAgent(kind: HumanNeed['kind']): boolean {
  return kind === 'question' || kind === 'approval';
}

/** Collapses whitespace/newlines and truncates to `maxChars` Unicode code points with `…`. */
export function formatTrayLabel(
  raw: string,
  fallback: string,
  maxChars = TRAY_LABEL_MAX_CHARS,
): string {
  const collapsed = raw.replace(/\s+/g, ' ').trim();
  const text = collapsed || fallback;
  const chars = Array.from(text);
  if (chars.length <= maxChars) return text;
  if (maxChars <= 1) return '…';
  return `${chars
    .slice(0, maxChars - 1)
    .join('')
    .trimEnd()}…`;
}

function heldQuestion(
  need: HumanNeed,
  heldAnswers: ReadonlyMap<string, ReadonlySet<string>>,
): boolean {
  const held = heldAnswers.get(need.threadId);
  if (!held?.size) return false;
  if (need.kind === 'question' && need.itemId) return held.has(need.itemId);
  if (need.kind === 'decision' && need.question?.state === 'pending') {
    return held.has(need.question.id);
  }
  return false;
}

export interface BuildTrayStateInput {
  threads: readonly Thread[];
  needsHuman: readonly NeedsHuman[];
  /** Authoritative closable thread IDs returned by the daemon's `views` command. */
  closableIds?: ReadonlySet<string>;
  items?: readonly Item[];
  pendingControls?: readonly PendingTrayControl[];
  heldAnswers?: ReadonlyMap<string, ReadonlySet<string>>;
  resolvedControls?: ReadonlySet<string>;
  isUnread(thread: Thread): boolean;
}

/**
 * Projects the current window state into the system tray snapshot:
 * - Notification badge (`needs_you` > `unread` > `none`)
 * - Open Needs-you items ordered most urgent / newest first
 * - Recent non-deleted, non-retired threads ordered by `lastUsedAt` descending
 */
export function buildTrayState({
  threads,
  needsHuman,
  closableIds = EMPTY_CLOSABLE,
  items = EMPTY_ITEMS,
  pendingControls,
  heldAnswers = EMPTY_HELD,
  resolvedControls = EMPTY_RESOLVED,
  isUnread,
}: BuildTrayStateInput): TrayStatePayload {
  const threadsById = new Map<string, Thread>();
  for (const thread of threads) threadsById.set(thread.id, thread);

  const seenControlKeys = new Set<string>();
  type RankedNeed = {
    item: TrayNeedItem;
    pauses: boolean;
    priority: number;
    since: string;
  };
  const rankedNeeds: RankedNeed[] = [];

  for (const need of openNeeds(needsHuman)) {
    const controlKey = needControlKey(need);
    if (controlKey && resolvedControls.has(controlKey)) continue;
    if (heldQuestion(need, heldAnswers)) continue;
    if (controlKey) seenControlKeys.add(controlKey);

    const clean = shownNeed(need);
    const threadTitle = clean.threadTitle || threadsById.get(need.threadId)?.title || '';
    const label = formatTrayLabel(clean.title || threadTitle, 'Needs you');
    const itemId = need.question?.id ?? need.itemId;
    rankedNeeds.push({
      item: {
        id: need.id,
        label,
        threadId: need.threadId,
        ...(itemId ? { itemId } : {}),
      },
      pauses: pausesAgent(need.kind),
      priority: priorityRank(need.priority),
      since: need.since ?? '',
    });
  }

  // Catch pending in-thread questions/approvals whose `needsHuman` snapshot has not arrived yet.
  const fallbackControls: readonly PendingTrayControl[] =
    pendingControls ??
    items.flatMap((item): PendingTrayControl[] =>
      (item.kind === 'question' || item.kind === 'approval') && item.state === 'pending'
        ? [
            {
              id: item.id,
              threadId: item.threadId,
              kind: item.kind,
              title:
                item.request?.form?.title ||
                item.request?.questions?.[0]?.question ||
                item.text ||
                '',
              at: item.at ?? '',
            },
          ]
        : [],
    );

  for (const item of fallbackControls) {
    const owner = threadsById.get(item.threadId);
    if (!owner || owner.deleted || owner.placement === 'retired') continue;
    const controlKey = `${item.threadId}\0${item.kind}:${item.id}`;
    if (seenControlKeys.has(controlKey) || resolvedControls.has(controlKey)) continue;
    if (item.kind === 'question' && heldAnswers.get(item.threadId)?.has(item.id)) continue;
    seenControlKeys.add(controlKey);

    const rawTitle = item.title || owner.title;
    rankedNeeds.push({
      item: {
        id: `item:${item.threadId}:${item.id}`,
        label: formatTrayLabel(rawTitle, owner.title || 'Needs you'),
        threadId: item.threadId,
        itemId: item.id,
      },
      pauses: true,
      priority: 4,
      since: item.at,
    });
  }

  rankedNeeds.sort(
    (a, b) =>
      Number(b.pauses) - Number(a.pauses) ||
      a.priority - b.priority ||
      b.since.localeCompare(a.since) ||
      a.item.id.localeCompare(b.item.id),
  );

  const liveThreads = threads.filter(
    (thread) => !thread.deleted && thread.placement !== 'retired' && !thread.provisional?.failed,
  );

  let unreadCount = 0;
  for (const thread of liveThreads) {
    if (isUnread(thread)) unreadCount += 1;
  }

  const recent = liveThreads
    .filter((thread) => !(thread.untitled && (closableIds.has(thread.id) || thread.closable)))
    .sort(
      (a, b) =>
        (b.lastUsedAt ?? '').localeCompare(a.lastUsedAt ?? '') ||
        a.position - b.position ||
        a.id.localeCompare(b.id),
    )
    .slice(0, TRAY_MAX_RECENT)
    .map((thread) => ({
      id: thread.id,
      label: formatTrayLabel(thread.title, 'New thread'),
    }));

  const needsCount = rankedNeeds.length;
  const badge: TrayBadge = needsCount > 0 ? 'needs_you' : unreadCount > 0 ? 'unread' : 'none';

  return {
    badge,
    needsCount,
    unreadCount,
    needs: rankedNeeds.slice(0, TRAY_MAX_NEEDS).map((entry) => entry.item),
    recent,
  };
}

/** Stable serialization key used to skip no-op native tray updates. */
export function trayStateKey(payload: TrayStatePayload): string {
  return JSON.stringify(payload);
}
