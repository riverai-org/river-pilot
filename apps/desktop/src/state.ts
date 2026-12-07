import type { Command } from './api';
import type { Action, Item, RuntimeEvent, Snapshot, Thread } from './types';

export function isControlItem(item: Item) {
  return item.kind === 'system' || item.kind === 'question' || item.kind === 'approval';
}

/** Totals loaded after startup; a live edit event that already raised a thread's count wins. */
export function applyMetadataEvent(state: Snapshot, event: RuntimeEvent): Snapshot {
  if (
    (event.kind === 'item' || event.kind === 'notification') &&
    event.item &&
    !isMetadataItem(event.item)
  ) {
    if (event.item.kind !== 'tool') return state;
    const items = state.items.filter(
      (item) => item.threadId !== event.threadId || item.id !== event.item?.id,
    );
    return items.length === state.items.length ? state : { ...state, items };
  }
  return applyEvent(
    state,
    event.items ? { ...event, items: event.items.filter(isMetadataItem) } : event,
  );
}

function isMetadataItem(item: Item) {
  return (
    isControlItem(item) ||
    (item.kind === 'tool' && (item.state === 'pending' || item.state === 'running'))
  );
}

const deletedThreads = new Set<string>();

/** Remembers for this session that thread `id` was deleted, so nothing later shows it again. */
export function markDeleted(id: string) {
  deletedThreads.add(id);
}

export function wasDeleted(id: string) {
  return deletedThreads.has(id);
}

export function applyEvent(state: Snapshot, event: RuntimeEvent): Snapshot {
  if (event.thread?.deleted || (event.kind === 'threadDeleted' && event.deleted))
    markDeleted(event.threadId);
  if (wasDeleted(event.threadId))
    event = {
      kind: 'threadDeleted',
      threadId: event.threadId,
      outstandingRequests: event.outstandingRequests,
    };
  if (event.outstandingRequests)
    state = { ...state, outstandingRequests: event.outstandingRequests };
  if (event.kind === 'call') return state;
  if (event.kind === 'inbox') {
    const inboxPending = { ...state.inboxPending };
    if (event.pending) inboxPending[event.threadId] = event.pending;
    else delete inboxPending[event.threadId];
    return { ...state, inboxPending };
  }
  if (event.kind === 'retry') {
    const discarded = new Set(event.discarded);
    return {
      ...state,
      threads: state.threads.map((thread) =>
        thread.id === event.threadId ? { ...thread, retry: event.retry } : thread,
      ),
      items: discarded.size
        ? state.items.filter((item) => item.threadId !== event.threadId || !discarded.has(item.id))
        : state.items,
    };
  }
  if (event.kind === 'threadDeleted')
    return {
      ...state,
      needsHuman: state.needsHuman?.filter((need) => need.threadId !== event.threadId),
      repoUrls: Object.fromEntries(
        Object.entries(state.repoUrls ?? {}).filter(([id]) => id !== event.threadId),
      ),
      alerts: Object.fromEntries(
        Object.entries(state.alerts).filter(([id]) => id !== event.threadId),
      ),
      inboxPending: Object.fromEntries(
        Object.entries(state.inboxPending ?? {}).filter(([id]) => id !== event.threadId),
      ),
      activity: Object.fromEntries(
        Object.entries(state.activity).filter(([id]) => id !== event.threadId),
      ),
      outstandingRequests: state.outstandingRequests?.filter(
        (request) => request.callerId !== event.threadId && request.threadId !== event.threadId,
      ),
      threads: state.threads.filter((thread) => thread.id !== event.threadId),
      items: state.items.filter((item) => item.threadId !== event.threadId),
      queued: state.queued.filter((message) => message.threadId !== event.threadId),
    };
  if (event.activity) {
    const current = state.activity[event.threadId];
    if (current && current.edits >= event.activity.edits) return state;
    return { ...state, activity: { ...state.activity, [event.threadId]: event.activity } };
  }
  if (event.queued)
    return {
      ...state,
      queued: [
        ...state.queued.filter((message) => message.threadId !== event.threadId),
        ...event.queued,
      ],
    };
  if (event.thread)
    return {
      ...state,
      items: event.items
        ? [...state.items.filter((item) => item.threadId !== event.threadId), ...event.items]
        : state.items,
      threads: [...state.threads.filter((t) => t.id !== event.threadId), event.thread].sort(
        (a, b) => a.position - b.position || a.id.localeCompare(b.id),
      ),
    };
  const threads = state.threads.map((thread) =>
    thread.id !== event.threadId
      ? thread
      : {
          ...thread,
          ...(event.kind === 'compacting' ? { compacting: event.compacting } : {}),
          ...(event.kind === 'tools'
            ? { runningTools: event.running, waitingOnTools: event.waiting }
            : {}),
          ...(event.status
            ? {
                status: event.status,
                ...(!['running', 'waiting', 'delegating'].includes(event.status)
                  ? { compacting: false, runningTools: [], waitingOnTools: false }
                  : {}),
              }
            : {}),
        },
  );
  let items = state.items;
  let alerts = state.alerts;
  if (event.item) {
    const index = items.findIndex(
      (item) => item.id === event.item?.id && item.threadId === event.threadId,
    );
    const previous = items[index];
    if (previous && isControlItem(previous) && previous.state === 'resolved') return state;
    if (event.item.kind === 'system') {
      const delta =
        Number(event.item.state !== 'resolved') -
        Number(previous?.kind === 'system' && previous.state !== 'resolved');
      if (delta) {
        alerts = { ...alerts, [event.threadId]: (alerts[event.threadId] ?? 0) + delta };
        if (alerts[event.threadId] === 0) delete alerts[event.threadId];
      }
    }
    items =
      index < 0
        ? [...items, event.item]
        : items.map((item, i) =>
            i === index ? { ...event.item!, at: item.at ?? event.item!.at } : item,
          );
  }
  if (event.status && ['idle', 'failed', 'disconnected', 'killed'].includes(event.status)) {
    items = items.map((item) => {
      if (item.threadId !== event.threadId) return item;
      if (item.kind === 'approval' && item.state === 'pending')
        return { ...item, state: 'resolved' };
      if ((item.kind === 'reasoning' || item.kind === 'assistant') && item.state === 'running')
        return { ...item, state: 'complete' };
      return item;
    });
  }
  return { ...state, threads, items, alerts };
}

/**
 * An edit the user made that the host has not confirmed yet. The interface
 * applies it to its own state on the same frame and sends it. An answer that
 * names a revision holds it until a row that new arrives (`rowIncludes`); one
 * that names none settles it. A refusal reverts it, and a dead link keeps it
 * pending for replay. Only field edits live here: they are idempotent, so
 * sending one twice after a reconnect is harmless.
 */
export interface Intent {
  id: string;
  threadId: string;
  action: Action;
  at: number;
  /** The touched fields as they were before this edit, for a refusal. */
  before?: Partial<Thread>;
  /** The row revision the host's answer wrote; the edit shows until a row this new arrives. */
  rev?: number;
  /** The host's own revision a move's answer wrote, which that row must reach too. */
  hubRev?: number;
  /** When the edit was first sent; one waiting its turn behind another has not been. */
  sentAt?: number;
  /**
   * Whether it goes as a command (`commandOf`), chosen at its first send and
   * kept for every repeat, so a repeat is always the same command or none.
   * A command its owner refuses, as one too old or a daemon rolled back
   * would, is refused like any edit: whether it ran is unknown.
   */
  command?: boolean;
}

/**
 * The capability a daemon lists when it runs `action` as a command, for an
 * action a phone may not send (`command_capability` in core's `action.rs`).
 */
export function commandCapability(action: Action): string | undefined {
  switch (action.action) {
    case 'set_title':
      return 'command_set_title';
    case 'set_placement':
      return 'command_set_placement';
    default:
      return undefined;
  }
}

/**
 * How long after the user made an edit it may still go as a command: an
 * owner refuses one made more than 24 hours from its clock (`Command::fresh`
 * in core's `receipts.rs`), and this leaves an hour for the clocks to differ.
 */
export const COMMAND_FOR_MS = 23 * 60 * 60 * 1000;

/**
 * Whether `intent` goes as a command at `now`: only to the daemon that owns
 * its thread (`owner` absent or `self`) and lists its capability, and only
 * within `COMMAND_FOR_MS` of the edit. Otherwise it goes as the bare action.
 */
export function sendsCommand(
  intent: Intent,
  owner: string | undefined,
  self: string,
  capabilities: readonly string[],
  now: number,
): boolean {
  const capability = commandCapability(intent.action);
  return (
    capability !== undefined &&
    (owner === undefined || owner === self) &&
    capabilities.includes(capability) &&
    now - intent.at < COMMAND_FOR_MS
  );
}

/** Whether `reply` is a receipt's answer to a repeated command: the thread's revision, no row. */
export function isRepeated(reply: unknown): boolean {
  return (reply as { repeated?: unknown } | null)?.repeated === true;
}

/** `state` showing the host's row of `id` with the edits still pending laid over it. */
export function showingHost(
  state: Snapshot,
  held: Map<string, Thread>,
  pending: Map<string, Intent>,
  id: string,
): Snapshot {
  const host = held.get(id);
  if (!host) return state;
  const next = {
    ...state,
    threads: state.threads.map((entry) => (entry.id === id ? host : entry)),
  };
  const mine = [...pending.values()].filter((intent) => intent.threadId === id);
  return mine.length ? reapplyPending(next, mine) : next;
}

/** The command `intent` goes as: its own id and time, the same on every repeat. */
export function commandOf(intent: Intent): Command | undefined {
  return intent.command ? { id: intent.id, at: intent.at } : undefined;
}

/** Whether `intent` may be sent again after a lost answer: its owner runs a command once. */
export function repeatable(intent: Intent): boolean {
  return intent.command === true || resendable(intent.action);
}

/** The revision of `threadId`'s row an act answer carries; none from an owner before `rev`. */
export function writtenRev(reply: unknown, threadId: string): number | undefined {
  const row = reply as { id?: unknown; rev?: unknown } | null;
  return row?.id === threadId && typeof row.rev === 'number' && row.rev > 0 ? row.rev : undefined;
}

/** Whether `thread`, a row from the host, includes the write `intent`'s act made. */
export function rowIncludes(intent: Intent, thread: Thread): boolean {
  if (intent.rev === undefined) return false;
  // An owner saves a detach without counting a revision, so a row shows it by its fields.
  if (intent.action.action === 'make_independent') return !thread.parent && !thread.delegation;
  return (thread.rev ?? 0) >= intent.rev && (thread.hubRev ?? 0) >= (intent.hubRev ?? 0);
}

/**
 * The intents `thread` settles: each it includes, and each older edit to the
 * same fields one of those supersedes, which until then a refusal falls back to.
 */
export function settledBy(pending: Iterable<Intent>, thread: Thread): Intent[] {
  const mine = [...pending].filter((intent) => intent.threadId === thread.id);
  const landed = mine.filter((intent) => rowIncludes(intent, thread));
  const settles = (newer: Intent, intent: Intent) =>
    newer === intent || (newer.at > intent.at && supersedes(newer, intent));
  return mine.filter((intent) => landed.some((newer) => settles(newer, intent)));
}

/** Whether running `action` twice leaves what one run does: not a move or a tick re-armed. */
export function resendable(action: Action): boolean {
  switch (action.action) {
    case 'move_thread':
    case 'assign_warp':
    case 'set_persistent':
      return false;
    default:
      return isLocalAction(action);
  }
}

/** Holds `thread` as the host's newest row of it and settles the intents it includes. */
export function receiveRow(
  held: Map<string, Thread>,
  pending: Map<string, Intent>,
  thread: Thread,
) {
  held.set(thread.id, thread);
  for (const settled of settledBy(pending.values(), thread)) pending.delete(settled.id);
}

/**
 * Records the host's answer to `intent`. One that names no revision settles
 * it: no row can tell it landed. One that names a revision settles what the
 * row held for its thread already includes. A move answers with a list whose
 * row names the owner's `rev` and the host's `hubRev`, from hosts that count them.
 */
export function receiveAnswer(
  held: Map<string, Thread>,
  pending: Map<string, Intent>,
  intent: Intent,
  reply: unknown,
) {
  const moved = Array.isArray(reply)
    ? (reply as Thread[]).find((row) => row.id === intent.threadId)
    : undefined;
  if (moved?.hubRev !== undefined) {
    intent.rev = moved.rev ?? 0;
    intent.hubRev = moved.hubRev;
  } else {
    intent.rev = writtenRev(reply, intent.threadId);
  }
  // A detach waits for a row that shows it, whatever revision its answer names.
  if (intent.action.action === 'make_independent') intent.rev ??= 0;
  if (intent.rev === undefined) {
    // Settled on its answer, with the older edits it supersedes: a host that
    // names no revision may have answered them for a host that did.
    for (const older of [...pending.values()])
      if (older.threadId === intent.threadId && older.at < intent.at && supersedes(intent, older))
        pending.delete(older.id);
    pending.delete(intent.id);
    return;
  }
  // A row that settles this edit settles the older ones it supersedes, so it
  // must be as new as any of theirs: a hub-local reorder after a warp change
  // still waits on the owner's row with the warp.
  for (const older of pending.values())
    if (older.threadId === intent.threadId && older.at < intent.at && supersedes(intent, older)) {
      intent.rev = Math.max(intent.rev, older.rev ?? 0);
      if (older.hubRev !== undefined) intent.hubRev = Math.max(intent.hubRev ?? 0, older.hubRev);
    }
  const row = held.get(intent.threadId);
  if (!row) return;
  for (const settled of settledBy(pending.values(), row)) pending.delete(settled.id);
}

/**
 * Settles every answered edit that waits on a `hubRev`, for a host that no
 * longer names one (rolled back to a build before it): it was answered, and
 * its row may never come. Returns their threads.
 */
export function settleWithoutHubRev(pending: Map<string, Intent>): Set<string> {
  const threads = new Set<string>();
  for (const intent of [...pending.values()])
    if ((intent.hubRev ?? 0) > 0) {
      pending.delete(intent.id);
      threads.add(intent.threadId);
    }
  return threads;
}

/** The threads with an edit sent at or before `due` that has not settled. */
export function unconfirmedThreads(pending: Iterable<Intent>, due: number): Set<string> {
  const threads = new Set<string>();
  for (const intent of pending)
    if (intent.sentAt !== undefined && intent.sentAt <= due) threads.add(intent.threadId);
  return threads;
}

/**
 * Unconfirmed `set_flag(..., enabled: true)` flags per thread: flags applied
 * optimistically ahead of the daemon's confirmation (`intent.rev === undefined`).
 */
export function pendingThreadFlags(pending: Iterable<Intent>): Map<string, Set<string>> {
  const sorted = [...pending]
    .filter((intent) => intent.action.action === 'set_flag' && intent.rev === undefined)
    .sort((a, b) => a.at - b.at);
  const byThread = new Map<string, Set<string>>();
  for (const intent of sorted) {
    if (intent.action.action !== 'set_flag') continue;
    let flags = byThread.get(intent.threadId);
    if (intent.action.enabled) {
      if (!flags) {
        flags = new Set();
        byThread.set(intent.threadId, flags);
      }
      flags.add(intent.action.flag);
    } else if (flags) {
      flags.delete(intent.action.flag);
      if (flags.size === 0) byThread.delete(intent.threadId);
    }
  }
  return byThread;
}

/** `state` once the host refused `intent`: the host's row with the edits still pending over it. */
export function refuse(
  state: Snapshot,
  held: Map<string, Thread>,
  pending: Map<string, Intent>,
  intent: Intent,
): Snapshot {
  pending.delete(intent.id);
  const host = held.get(intent.threadId);
  const base = host
    ? { ...state, threads: state.threads.map((t) => (t.id === intent.threadId ? host : t)) }
    : revertIntent(state, intent, intent.before);
  const rest = [...pending.values()]
    .filter((entry) => entry.threadId === intent.threadId)
    .sort((a, b) => a.at - b.at);
  return reapplyPending(base, rest);
}

/** Whether `newer` writes every field `older` does. */
function supersedes(newer: Intent, older: Intent): boolean {
  const fields = touchedFields(newer.action);
  const written = touchedFields(older.action);
  return written.length > 0 && written.every((field) => fields.includes(field));
}

/** Actions the reducer can apply ahead of the host. */
export type LocalAction = Extract<
  Action,
  {
    action:
      | 'set_title'
      | 'set_placement'
      | 'set_hold'
      | 'set_model'
      | 'set_unread'
      | 'assign_warp'
      | 'move_thread'
      | 'set_persistent'
      | 'set_delegate'
      | 'set_flag'
      | 'set_instructions'
      | 'open_document'
      | 'dismiss_alert'
      | 'dismiss_error'
      | 'make_independent';
  }
>;

export function isLocalAction(action: Action): action is LocalAction {
  switch (action.action) {
    case 'set_title':
    case 'set_placement':
    case 'set_hold':
    case 'set_model':
    case 'set_unread':
    case 'assign_warp':
    case 'move_thread':
    case 'set_persistent':
    case 'set_delegate':
    case 'set_flag':
    case 'set_instructions':
    case 'open_document':
    case 'dismiss_alert':
    case 'dismiss_error':
    case 'make_independent':
      return true;
    default:
      return false;
  }
}

/** The state the host will produce for `action`, applied to `state` now. */
export function applyIntent(state: Snapshot, action: LocalAction): Snapshot {
  const id = action.id;
  const patch = (change: (thread: Thread) => Thread): Snapshot => {
    let changed = false;
    const threads = state.threads.map((thread) => {
      if (thread.id !== id) return thread;
      const next = change(thread);
      if (next !== thread) changed = true;
      return next;
    });
    return changed ? { ...state, threads } : state;
  };
  switch (action.action) {
    case 'set_title':
      return patch((thread) =>
        thread.title === action.title
          ? thread
          : { ...thread, title: action.title, untitled: false },
      );
    case 'set_placement':
      return patch((thread) =>
        thread.placement === action.placement ? thread : { ...thread, placement: action.placement },
      );
    case 'set_hold':
      return patch((thread) =>
        thread.hold === action.hold ? thread : { ...thread, hold: action.hold },
      );
    case 'set_model':
      return patch((thread) => ({
        ...thread,
        model: action.model,
        effort: action.effort,
        ...(action.contextWindow !== undefined ? { contextWindow: action.contextWindow } : {}),
        ...(action.window !== undefined ? { window: action.window } : {}),
      }));
    case 'set_unread':
      return patch((thread) =>
        thread.unread === action.unread ? thread : { ...thread, unread: action.unread },
      );
    case 'assign_warp':
      return patch((thread) =>
        thread.warp === action.warp ? thread : { ...thread, warp: action.warp },
      );
    case 'move_thread':
      return patch((thread) =>
        thread.position === action.position && thread.warp === action.warp
          ? thread
          : { ...thread, position: action.position, warp: action.warp },
      );
    case 'set_persistent':
      return patch((thread) => ({
        ...thread,
        persistent: action.persistent ? { tickSecs: action.persistent.tickSecs } : undefined,
      }));
    case 'set_delegate':
      return patch((thread) =>
        thread.delegate === action.delegate ? thread : { ...thread, delegate: action.delegate },
      );
    case 'set_flag':
      return patch((thread) => {
        const current = thread.flags ?? [];
        const has = current.includes(action.flag);
        if (has === action.enabled) return thread;
        const next = action.enabled
          ? [...current, action.flag].sort()
          : current.filter((flag) => flag !== action.flag);
        return { ...thread, flags: next.length ? next : undefined };
      });
    case 'set_instructions':
      return patch((thread) =>
        thread.instructions === action.instructions
          ? thread
          : { ...thread, instructions: action.instructions },
      );
    case 'open_document':
      return patch((thread) =>
        thread.document === action.document ? thread : { ...thread, document: action.document },
      );
    case 'make_independent':
      return patch((thread) =>
        thread.parent || thread.delegation ? { ...thread, parent: null, delegation: null } : thread,
      );
    case 'dismiss_alert':
    case 'dismiss_error': {
      const items = state.items.filter(
        (item) =>
          item.threadId !== id ||
          item.id !== action.item ||
          item.kind !== 'system' ||
          item.state === 'resolved',
      );
      if (items.length === state.items.length) return state;
      const alerts = { ...state.alerts };
      if (alerts[id] !== undefined) {
        alerts[id] -= 1;
        if (alerts[id] <= 0) delete alerts[id];
      }
      return { ...state, items, alerts };
    }
  }
}

/**
 * Re-applies the intents still pending for a thread over the state the
 * host just sent, so a confirmation of an earlier edit does not undo a
 * later one still in flight.
 */
export function reapplyPending(state: Snapshot, pending: Iterable<Intent>): Snapshot {
  let next = state;
  for (const intent of pending)
    if (isLocalAction(intent.action)) next = applyIntent(next, intent.action);
  return next;
}

/**
 * Whether `thread` shows unread. The thread on screen in a focused window
 * (`viewing`) never does, whatever its host says, unless the user marked it
 * unread there (`marked`).
 */
export function shownUnread(thread: Thread, viewing?: string, marked?: string): boolean {
  return thread.unread && (thread.id !== viewing || thread.id === marked);
}

/** `state` with every thread in `reading` shown read. */
export function holdReads(state: Snapshot, reading: ReadonlySet<string>): Snapshot {
  if (!reading.size) return state;
  let changed = false;
  const threads = state.threads.map((thread) => {
    if (!thread.unread || !reading.has(thread.id)) return thread;
    changed = true;
    return { ...thread, unread: false };
  });
  return changed ? { ...state, threads } : state;
}

/**
 * Tracks confirmed `dismiss_alert` keys (`threadId\0itemId`) -> whether the
 * alert has been observed open in the host's rows/snapshot. Reconciles against
 * `items` from the latest derived snapshot: keeps a key until it was seen open
 * and then disappeared (or `resolvedItems` explicitly resolved it, or `reset`
 * replaced every row).
 */
export function pruneDismissedAlerts(
  dismissed: Map<string, boolean>,
  items: readonly Item[],
  resolvedItems: readonly Item[] = [],
  reset = false,
): void {
  if (!dismissed.size) return;
  for (const item of resolvedItems) {
    if (item.kind === 'system' && item.state === 'resolved') {
      dismissed.delete(`${item.threadId}\0${item.id}`);
    }
  }
  if (!dismissed.size) return;
  const open = new Set(
    items
      .filter((item) => item.kind === 'system' && item.state !== 'resolved')
      .map((item) => `${item.threadId}\0${item.id}`),
  );
  for (const [key, seenOpen] of dismissed) {
    if (open.has(key)) {
      if (!seenOpen) dismissed.set(key, true);
    } else if (seenOpen || reset) {
      dismissed.delete(key);
    }
  }
}

/**
 * `state` with system alerts whose `dismiss_alert` RPC the host has already
 * confirmed removed, until the replicated row catches up and drops them.
 */
export function hideDismissedAlerts(state: Snapshot, dismissed: ReadonlySet<string>): Snapshot {
  if (!dismissed.size) return state;
  let next = state;
  for (const key of dismissed) {
    const sep = key.indexOf('\0');
    if (sep < 0) continue;
    next = applyIntent(next, {
      action: 'dismiss_alert',
      id: key.slice(0, sep),
      item: key.slice(sep + 1),
    });
  }
  return next;
}

/** A thread's state as it was before `intent`, for reverting a refusal. */
export function revertIntent(
  state: Snapshot,
  intent: Intent,
  before: Partial<Thread> | undefined,
): Snapshot {
  if (!before) return state;
  // Only revert fields the intent touched; later edits to other fields stay.
  const touched = touchedFields(intent.action);
  const threads = state.threads.map((thread) => {
    if (thread.id !== intent.threadId) return thread;
    const restored = { ...thread };
    for (const field of touched) {
      if (field in before) (restored as Record<string, unknown>)[field] = before[field];
    }
    return restored;
  });
  return { ...state, threads };
}

/**
 * The touched fields' authoritative values before an intent: the host's
 * value, not an earlier pending edit's optimistic one. For a field an
 * older pending intent already touched, that intent's `before` is the
 * authority.
 */
export function baseBefore(
  thread: Thread | undefined,
  action: Action,
  pending: Intent[],
): Partial<Thread> {
  if (!thread) return {};
  const before: Partial<Thread> = {};
  const oldestFirst = [...pending].sort((a, b) => a.at - b.at);
  for (const field of touchedFields(action)) {
    const earlier = oldestFirst.find((entry) => entry.before && field in entry.before);
    (before as Record<string, unknown>)[field] = earlier ? earlier.before?.[field] : thread[field];
  }
  return before;
}

function touchedFields(action: Action): (keyof Thread)[] {
  switch (action.action) {
    case 'set_title':
      return ['title', 'untitled'];
    case 'set_placement':
      return ['placement'];
    case 'set_hold':
      return ['hold'];
    case 'set_model':
      return ['model', 'effort', 'contextWindow', 'window'];
    case 'set_unread':
      return ['unread'];
    case 'assign_warp':
      return ['warp'];
    case 'move_thread':
      return ['position', 'warp'];
    case 'set_persistent':
      return ['persistent'];
    case 'set_delegate':
      return ['delegate'];
    case 'set_flag':
      return ['flags'];
    case 'set_instructions':
      return ['instructions'];
    case 'open_document':
      return ['document'];
    case 'make_independent':
      return ['parent', 'delegation'];
    default:
      return [];
  }
}

/** Deferred intents are kept per host: an edit made against an unreachable
 * host A must never be submitted to host B. */
function storageKey(host: string | undefined): string {
  return `river-pilot-pending-intents:${host ?? 'local'}`;
}

/** Intents that could not reach the host, kept for replay after a reconnect. */
export function loadDeferred(storage: Storage, host: string | undefined): Intent[] {
  try {
    return JSON.parse(storage.getItem(storageKey(host)) ?? '[]') as Intent[];
  } catch {
    return [];
  }
}

export function saveDeferred(storage: Storage, host: string | undefined, intents: Intent[]) {
  if (intents.length) storage.setItem(storageKey(host), JSON.stringify(intents));
  else storage.removeItem(storageKey(host));
}

/** A readable one-line reason for an inline refusal note. */
export function refusalNote(action: Action, error: unknown): string {
  const what: Record<string, string> = {
    set_title: 'rename',
    set_placement: 'move',
    set_hold: 'hold change',
    set_model: 'model change',
    set_unread: 'read-state change',
    assign_warp: 'warp change',
    move_thread: 'move',
    set_persistent: 'persistence change',
    set_delegate: 'delegation change',
    set_flag: 'flag change',
    set_instructions: 'instructions change',
    open_document: 'document change',
    dismiss_alert: 'dismissal',
    dismiss_error: 'dismissal',
    make_independent: 'move out of its parent thread',
  };
  return `Host refused the ${what[action.action] ?? action.action}: ${String(error)}`;
}

/** `state` without the threads in `closing`, which the window shows closed ahead of their host. */
export function hideClosing(state: Snapshot, closing: ReadonlySet<string>): Snapshot {
  if (!closing.size || !state.threads.some((thread) => closing.has(thread.id))) return state;
  return { ...state, threads: state.threads.filter((thread) => !closing.has(thread.id)) };
}
