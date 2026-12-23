import { listen } from '@tauri-apps/api/event';
import { peerThreadsStore, rowsStore } from '../rows';
import type { Item, RuntimeEvent, Thread } from '../types';

/**
 * The fleet as Sortie hears it: what each thread in play is doing, and the
 * news when one goes to work, finishes, waits on the user or fails. It is read
 * from the window's own rows and from the linked hosts' threads the app keeps
 * beside them, so it is every thread the window shows whether or not the list
 * does, and it is kept only while the window wears Sortie. Nothing is stored.
 */

export type FleetState = 'run' | 'relay' | 'hold' | 'fault' | 'done' | 'idle';

/** News of the fleet: an agent has gone to work, finished, now waits on the user, or has failed. */
export type FleetNews = 'launch' | 'done' | 'hold' | 'fault';

function stateOf(thread: Thread): FleetState {
  if (thread.status === 'running') return 'run';
  if (thread.status === 'delegating') return 'relay';
  if (thread.status === 'waiting') return 'hold';
  if (thread.status === 'failed' || thread.status === 'disconnected' || thread.status === 'killed')
    return 'fault';
  return thread.unread ? 'done' : 'idle';
}

/** What `id` is doing, by its own row or, a linked host's thread, the app's copy of it. */
export function stateOfThread(id: string): FleetState | undefined {
  const thread =
    rowsStore.get().threads.get(id) ?? peerThreadsStore.get().find((one) => one.id === id);
  return thread ? stateOf(thread) : undefined;
}

const states = new Map<string, FleetState>();
const hearers = new Set<(news: FleetNews, id: string) => void>();
let stop: (() => void) | undefined;

/**
 * Hears the fleet's news as it happens, and of which thread. What the fleet was found doing
 * when the watch began is not news.
 */
export function onFleetNews(hearer: (news: FleetNews, id: string) => void) {
  hearers.add(hearer);
  return () => {
    hearers.delete(hearer);
  };
}

/**
 * Whose words each thread's turn answers, by the last message put to it: the user's own, or
 * another's (an agent's request or report, an answer passed on, the scheduler's tick). A thread
 * no message has been seen put to is not known to answer the user.
 */
const asked = new Map<string, boolean>();

/** Takes the messages among `items` as what their threads now answer. */
export function noteAsks(items: readonly Item[]) {
  for (const item of items)
    if (item.kind === 'user') asked.set(item.threadId, !item.from && !item.scheduled);
    else if (item.kind === 'peer') asked.set(item.threadId, false);
}

/** Whether the turn `id` is on, or has just ended, answers the user's own prompt. */
export const askedByUser = (id: string) => asked.get(id) === true;

export function stopFleet() {
  stop?.();
  stop = undefined;
}

export function startFleet() {
  if (stop) return;
  // Only a window with a host behind it has a fleet; a test's document has neither.
  if (!('__TAURI_INTERNALS__' in window)) return;
  for (const thread of rowsStore.get().threads.values()) states.set(thread.id, stateOf(thread));
  for (const thread of peerThreadsStore.get()) states.set(thread.id, stateOf(thread));
  /** Takes a thread as it now is: news where its state changed. */
  const take = (thread: Thread, found: boolean) => {
    const was = states.get(thread.id);
    const now = stateOf(thread);
    states.set(thread.id, now);
    // The fleet as found again is not news, and a thread put away has none.
    if (found || !was || was === now || thread.deleted) return;
    if (thread.placement !== 'active') return;
    const working = (state: FleetState) => state === 'run' || state === 'relay';
    const news: FleetNews | undefined =
      now === 'hold'
        ? 'hold'
        : now === 'fault'
          ? 'fault'
          : working(was) && (now === 'done' || now === 'idle')
            ? 'done'
            : !working(was) && working(now)
              ? 'launch'
              : undefined;
    if (news) for (const hearer of hearers) hearer(news, thread.id);
    // The prompt is answered: what the thread does next of its own accord answers no one.
    if (news === 'done') asked.delete(thread.id);
  };
  const unwatch = rowsStore.onChanges((changes) => {
    noteAsks(changes.items);
    // Rows replaced wholesale are the fleet as found again.
    for (const thread of changes.threads) take(thread, changes.everything === true);
    for (const id of changes.deletedThreads) {
      asked.delete(id);
      states.delete(id);
    }
  });
  // A linked host's threads are not rows: the app says when they change, all of them at once. One
  // seen for the first time is the fleet as found; one no longer among them is forgotten, unless
  // this host has a row for it.
  let peered = new Set(peerThreadsStore.get().map((thread) => thread.id));
  const unpeer = peerThreadsStore.subscribe(() => {
    const local = rowsStore.get().threads;
    const now = new Set<string>();
    for (const thread of peerThreadsStore.get()) {
      now.add(thread.id);
      if (!local.has(thread.id)) take(thread, !peered.has(thread.id));
    }
    for (const id of peered) if (!now.has(id) && !local.has(id)) states.delete(id);
    peered = now;
  });
  // A linked host's messages come this way, not as rows.
  const heard = listen<RuntimeEvent>('river-pilot-event', ({ payload }) => {
    noteAsks([...(payload.item ? [payload.item] : []), ...(payload.items ?? [])]);
  });
  stop = () => {
    unwatch();
    unpeer();
    void heard.then((unlisten) => unlisten()).catch(() => undefined);
    asked.clear();
    states.clear();
  };
}
