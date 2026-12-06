import type { PendingSend } from './outbox';

/**
 * How a delivered message to a thread settles. `signal`: the thread's owner,
 * and this window's daemon between them, say where each message a window
 * sent stands (`request_outcomes`): its transcript item when the owner takes
 * it, a `canceled` when the user takes it off the queue, and an answer when
 * asked. Such a message settles only on one of those. A queue row going
 * missing is not one: the host takes a message off its queue as it hands it
 * to the agent too, and the window can see the row go a frame or a batch
 * before the item arrives. `legacy`: an older daemon on the way says none of
 * that, and a message its queue lists is settled, as before. `undefined`
 * while the window cannot tell (a thread it has not loaded, an owner whose
 * link is down).
 */
export type Settling = 'signal' | 'legacy' | undefined;

/** A message the host took that the window still shows. */
export interface DeliveredMessage {
  /** The form it is shown in: as sent, or as its owner's queue last listed it. */
  readonly send: PendingSend;
  /** When the window heard it delivered. */
  readonly at: number;
  /** When its owner first said it took it, with no item seen here. */
  readonly acceptedAt?: number;
}

/**
 * What the window knows of the messages it delivered, written only by
 * `reduceDelivered`: every source (a frame of rows, a peer's event, a
 * bootstrap's or a peer read's snapshot, a capability report, an owner's
 * answer, a timer) reports to it, and none writes this directly.
 */
export interface DeliveredState {
  /** Delivered messages not settled yet. */
  readonly messages: ReadonlyMap<string, DeliveredMessage>;
  /**
   * The form a queue last listed each message this window is still sending
   * in, heard before the window heard it delivered: the form it is shown in
   * once delivered.
   */
  readonly listedBefore: ReadonlyMap<string, PendingSend>;
  /** How each thread's delivered messages settle, as last known. */
  readonly modes: ReadonlyMap<string, 'signal' | 'legacy'>;
  /**
   * Messages seen settled, by their item or a cancel, newest last, so a
   * delivery or a listing heard later does not show one again. The newest
   * `SETTLED_KEPT`.
   */
  readonly settled: ReadonlySet<string>;
}

/** More than one window sends in a session. */
export const SETTLED_KEPT = 1000;

export const emptyDelivered: DeliveredState = {
  messages: new Map(),
  listedBefore: new Map(),
  modes: new Map(),
  settled: new Set(),
};

export type DeliveredEvent =
  /** The window heard message `id` delivered, sent as `send`. */
  | { kind: 'delivered'; id: string; send: PendingSend; at: number }
  /**
   * Queue listings, oldest first, as a frame of rows, a peer's queue events,
   * or a snapshot and the events after it carry them: each message takes
   * the form the last of them lists it in. A listing without a message
   * changes nothing of it. `sending`: the messages this window is still
   * sending, whose listed form it keeps for their delivery.
   */
  | {
      kind: 'listed';
      sends: readonly PendingSend[];
      sending: ReadonlySet<string>;
      unloaded?: ReadonlySet<string>;
    }
  /** Messages a queue lists, for a view that has no form for them (`acknowledgeListed`). */
  | { kind: 'listedIds'; ids: readonly string[]; unloaded?: ReadonlySet<string> }
  /** Messages whose transcript item the window has. */
  | { kind: 'received'; ids: readonly string[] }
  /** Messages the user took off a queue. */
  | { kind: 'canceled'; ids: readonly string[] }
  /** Threads that are gone. */
  | { kind: 'threadsGone'; threads: readonly string[] }
  /** What thread `threadId`'s owner and this window's daemon run now: `undefined` keeps the last known. */
  | { kind: 'capability'; threadId: string; settling: Settling }
  /** A grace passed since message `id` was delivered. */
  | { kind: 'expired'; id: string }
  /**
   * The owner's word on where thread `threadId`'s messages stand. With
   * `accepted`, a message it took `grace` or more after it first said so
   * settles too.
   */
  | {
      kind: 'outcomes';
      threadId: string;
      outcomes: Readonly<Record<string, string>>;
      accepted: boolean;
      at: number;
      grace: number;
    }
  /** Forgets listed forms of messages this window no longer sends (`keep` is what it does). */
  | { kind: 'keepListed'; keep: ReadonlySet<string> };

/** How thread `threadId`'s delivered messages settle, as last known. */
export const modeOf = (state: DeliveredState, threadId: string): Settling =>
  state.modes.get(threadId);

/** The one writer of `DeliveredState`: returns `state` itself when `event` changes nothing. */
export function reduceDelivered(state: DeliveredState, event: DeliveredEvent): DeliveredState {
  switch (event.kind) {
    case 'delivered': {
      const listedAs = state.listedBefore.get(event.id);
      const listedBefore = listedAs ? without(state.listedBefore, [event.id]) : state.listedBefore;
      if (state.messages.has(event.id) || state.settled.has(event.id))
        return listedBefore === state.listedBefore ? state : { ...state, listedBefore };
      const messages = new Map(state.messages);
      messages.set(event.id, {
        send: { ...(listedAs ?? event.send), state: 'delivered' },
        at: event.at,
      });
      return { ...state, messages, listedBefore };
    }
    case 'listed': {
      if (!event.sends.length) return state;
      let messages: Map<string, DeliveredMessage> | undefined;
      let listedBefore: Map<string, PendingSend> | undefined;
      for (const send of event.sends) {
        const id = send.item.id;
        if (state.settled.has(id)) continue;
        const entry = (messages ?? state.messages).get(id);
        if (entry) {
          messages ??= new Map(state.messages);
          // An older owner says nothing but its queue: the listing settles it once the transcript's first page has loaded.
          if (
            modeOf(state, send.item.threadId) === 'legacy' &&
            !event.unloaded?.has(send.item.threadId)
          )
            messages.delete(id);
          else messages.set(id, { ...entry, send: { ...send, state: 'delivered' } });
        } else if (event.sending.has(id)) {
          listedBefore ??= new Map(state.listedBefore);
          listedBefore.set(id, send);
        }
      }
      if (!messages && !listedBefore) return state;
      return {
        ...state,
        messages: messages ?? state.messages,
        listedBefore: listedBefore ?? state.listedBefore,
      };
    }
    case 'listedIds': {
      const legacy = event.ids.filter((id) => {
        const entry = state.messages.get(id);
        return (
          entry &&
          modeOf(state, entry.send.item.threadId) === 'legacy' &&
          !event.unloaded?.has(entry.send.item.threadId)
        );
      });
      return legacy.length ? { ...state, messages: without(state.messages, legacy) } : state;
    }
    case 'received':
    case 'canceled': {
      if (!event.ids.length) return state;
      return {
        ...state,
        messages: without(state.messages, event.ids),
        settled: noted(state.settled, event.ids),
      };
    }
    case 'threadsGone': {
      if (!event.threads.length) return state;
      const gone = new Set(event.threads);
      const ids = [...state.messages]
        .filter(([, { send }]) => gone.has(send.item.threadId))
        .map(([id]) => id);
      const known = event.threads.filter((thread) => state.modes.has(thread));
      if (!ids.length && !known.length) return state;
      return {
        ...state,
        messages: ids.length ? without(state.messages, ids) : state.messages,
        modes: known.length ? without(state.modes, known) : state.modes,
      };
    }
    case 'capability': {
      if (event.settling === undefined || state.modes.get(event.threadId) === event.settling)
        return state;
      const modes = new Map(state.modes);
      modes.set(event.threadId, event.settling);
      return { ...state, modes };
    }
    case 'expired': {
      const entry = state.messages.get(event.id);
      if (!entry || modeOf(state, entry.send.item.threadId) !== 'legacy') return state;
      return { ...state, messages: without(state.messages, [event.id]) };
    }
    case 'outcomes': {
      const gone: string[] = [];
      let messages: Map<string, DeliveredMessage> | undefined;
      for (const [id, entry] of state.messages) {
        if (entry.send.item.threadId !== event.threadId || !(id in event.outcomes)) continue;
        const stands = event.outcomes[id];
        if (stands === 'canceled' || stands === 'gone') gone.push(id);
        else if (event.accepted && stands === 'accepted') {
          messages ??= new Map(state.messages);
          if (entry.acceptedAt === undefined) messages.set(id, { ...entry, acceptedAt: event.at });
          else if (event.at - entry.acceptedAt >= event.grace) messages.delete(id);
        }
      }
      if (!gone.length && !messages) return state;
      for (const id of gone) (messages ??= new Map(state.messages)).delete(id);
      return {
        ...state,
        messages: messages ?? state.messages,
        settled: gone.length ? noted(state.settled, gone) : state.settled,
      };
    }
    case 'keepListed': {
      const dropped = [...state.listedBefore.keys()].filter((id) => !event.keep.has(id));
      return dropped.length
        ? { ...state, listedBefore: without(state.listedBefore, dropped) }
        : state;
    }
  }
}

function without<K, V>(map: ReadonlyMap<K, V>, keys: readonly K[]): ReadonlyMap<K, V> {
  if (!keys.some((key) => map.has(key))) return map;
  const next = new Map(map);
  for (const key of keys) next.delete(key);
  return next;
}

function noted(settled: ReadonlySet<string>, ids: readonly string[]): ReadonlySet<string> {
  const next = new Set(settled);
  for (const id of ids) {
    next.delete(id);
    next.add(id);
  }
  for (const id of next) {
    if (next.size <= SETTLED_KEPT) break;
    next.delete(id);
  }
  return next;
}
