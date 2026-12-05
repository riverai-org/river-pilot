import { listen } from '@tauri-apps/api/event';
import { peerThreadsStore, rowsStore, warpsOf } from '../rows';
import type { Item, RuntimeEvent, Thread } from '../types';

/**
 * The fleet as Sortie's Overview draws it: every thread in play, by warp and
 * by state, and a few minutes of what the fleet has been doing. It is read
 * from the window's own rows and from the linked hosts' threads the app keeps
 * beside them, so it is every thread the window shows whether or not the list
 * does, and it is kept only while the window wears Sortie.
 *
 * Once a second it notes, for each warp, how many agents are in flight and
 * how many steps they reported since the last note. Nothing is stored: the
 * notes are the last four minutes, in memory, and go with the theme.
 */

export type FleetState = 'run' | 'relay' | 'hold' | 'fault' | 'done' | 'idle';

export interface FleetAgent {
  id: string;
  state: FleetState;
  /** The thread that acts for the user. */
  chief: boolean;
}

export interface FleetWarp {
  /** The warp's id, or nothing for the threads in no warp. */
  key: string;
  name: string;
  /** Its place in the theme's warp colours, or -1 for the threads in no warp. */
  color: number;
  agents: FleetAgent[];
}

/** One second of the fleet: for each warp, its agents in flight and the steps they reported. */
export interface FeedNote {
  at: number;
  warps: Map<string, { up: number; reports: number }>;
  holds: number;
}

/** News of the fleet: an agent has gone to work, finished, now waits on the user, or has failed. */
export type FleetNews = 'launch' | 'done' | 'hold' | 'fault';

const NOTE_MS = 1000;
const NOTES = 240;
/** Text arriving a frame at a time is one step, not one a frame. */
const STEP_GAP_MS = 350;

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

/** The fleet now: the threads in no warp first, then each warp in the list's order. */
export function fleetNow(): FleetWarp[] {
  const rows = rowsStore.get();
  const loose: FleetWarp = { key: '', name: 'Unwarped', color: -1, agents: [] };
  const warps = new Map<string, FleetWarp>(
    warpsOf(rows).map((warp) => [
      warp.id,
      { key: warp.id, name: warp.name, color: warp.color, agents: [] },
    ]),
  );
  // A linked host's thread stands beside this host's, as the window shows them together; one
  // this host has a row for is that row.
  const threads = [
    ...rows.threads.values(),
    ...peerThreadsStore.get().filter((thread) => !rows.threads.has(thread.id)),
  ]
    .filter((thread) => !thread.deleted && thread.placement === 'active')
    .sort((a, b) => a.position - b.position || a.id.localeCompare(b.id));
  for (const thread of threads)
    ((thread.warp && warps.get(thread.warp)) || loose).agents.push({
      id: thread.id,
      state: stateOf(thread),
      chief: thread.delegate === true,
    });
  return [loose, ...warps.values()].filter((warp) => warp.agents.length > 0);
}

const notes: FeedNote[] = [];
const reported = new Map<string, number>();
const pending = new Map<string, number>();
const tools = new Map<string, string>();
const states = new Map<string, FleetState>();
const hearers = new Set<(news: FleetNews, id: string) => void>();
let total = 0;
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

/** The last four minutes, oldest first. */
export const fleetFeed = (): readonly FeedNote[] => notes;
/** When `id` last reported a step, by the page's clock, or long ago. */
export const reportedAt = (id: string) => reported.get(id) ?? -1e9;
/** Steps reported since the watch began. */
export const fleetReports = () => total;

function step(id: string) {
  const now = performance.now();
  if (now - (reported.get(id) ?? -1e9) < STEP_GAP_MS) return;
  reported.set(id, now);
  pending.set(id, (pending.get(id) ?? 0) + 1);
  total += 1;
}

function note() {
  const rows = rowsStore.get();
  const fleet = fleetNow();
  const warps = new Map<string, { up: number; reports: number }>();
  let holds = 0;
  for (const warp of fleet) {
    let up = 0;
    let reports = 0;
    for (const agent of warp.agents) {
      if (agent.state === 'run' || agent.state === 'relay') up++;
      if (agent.state === 'hold') holds++;
      reports += pending.get(agent.id) ?? 0;
    }
    warps.set(warp.key, { up, reports });
  }
  pending.clear();
  notes.push({ at: performance.now(), warps, holds });
  if (notes.length > NOTES) notes.shift();
  // A thread that is gone is not remembered.
  const peers = new Set(peerThreadsStore.get().map((thread) => thread.id));
  for (const id of reported.keys())
    if (!rows.threads.has(id) && !peers.has(id)) reported.delete(id);
}

export function stopFleet() {
  stop?.();
  stop = undefined;
}

export function startFleet() {
  if (stop) return;
  // Only a window with a host behind it has a fleet; a test's document has neither.
  if (!('__TAURI_INTERNALS__' in window)) return;
  // A step is an item row of the thread's, a change in the tools it has running, or, for a
  // linked host's thread, an event or a frame of what it is writing.
  for (const thread of rowsStore.get().threads.values()) states.set(thread.id, stateOf(thread));
  for (const thread of peerThreadsStore.get()) states.set(thread.id, stateOf(thread));
  /** Takes a thread as it now is: a step where its tools changed, and news where its state did. */
  const take = (thread: Thread, found: boolean) => {
    const running = (thread.runningTools ?? []).join(' ');
    if (tools.has(thread.id) && tools.get(thread.id) !== running) step(thread.id);
    tools.set(thread.id, running);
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
    for (const item of changes.items) step(item.threadId);
    noteAsks(changes.items);
    // Rows replaced wholesale are the fleet as found again.
    for (const thread of changes.threads) take(thread, changes.everything === true);
    for (const id of changes.deletedThreads) {
      asked.delete(id);
      tools.delete(id);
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
    for (const id of peered)
      if (!now.has(id) && !local.has(id)) {
        tools.delete(id);
        states.delete(id);
      }
    peered = now;
  });
  const heard = [
    listen<{ threadId: string }>('river-pilot-live', ({ payload }) => step(payload.threadId)),
    listen<RuntimeEvent>('river-pilot-event', ({ payload }) => {
      if (payload.kind === 'item' || payload.kind === 'call' || payload.kind === 'command')
        step(payload.threadId);
      // A linked host's messages come this way, not as rows.
      noteAsks([...(payload.item ? [payload.item] : []), ...(payload.items ?? [])]);
    }),
  ];
  note();
  const timer = window.setInterval(note, NOTE_MS);
  stop = () => {
    window.clearInterval(timer);
    unwatch();
    unpeer();
    for (const one of heard) void one.then((unlisten) => unlisten()).catch(() => undefined);
    notes.length = 0;
    reported.clear();
    pending.clear();
    tools.clear();
    asked.clear();
    states.clear();
    total = 0;
  };
}
