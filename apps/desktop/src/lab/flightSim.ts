import { emit, listen } from '@tauri-apps/api/event';
import type { Batch, Entry } from '../rows';
import type { Item, NeedsHuman, RuntimeEvent, Thread, ThreadActivity } from '../types';
import {
  askItem,
  askNeed,
  decisionItem,
  decisionNeed,
  FLIGHT_OPEN,
  FLIGHT_STEPS_TAKEN,
  flightPlan,
  flightStep,
  stepItem,
  type FlightAsk,
  type FlightStep,
} from './fixtures/flight';
import type { Scene } from './scenes';

/**
 * Keeps the `flight` scene moving: on a timer it sends the window what a
 * daemon with a lab's worth of agents would, so threads launch, call tools,
 * stop to ask, fail, finish and are taken up again, leads hand work out and
 * read what comes back, the Chief of Staff posts decisions and has them
 * settled, and the open thread goes on working. It runs for as long as the
 * page does and holds no more after an hour than after a minute.
 *
 * What it sends is what the window listens for. A thread's row, and a waiting
 * thread's open item, go as `river-pilot-rows`, the change log a daemon tails to
 * its app; what waits on the user as `river-pilot-needs-human`; edit totals as
 * `river-pilot-activity`. The open thread's steps go as `river-pilot-event` items, with
 * a reply's first words on `river-pilot-live`. A daemon sends `river-pilot-event` only
 * for a linked host's threads, its own going as rows; the transcript takes
 * both alike, and an event is what a theme's display hears a step by.
 *
 * The scene is the lab's host, so it answers as of now: the simulation keeps
 * its rows, its snapshot and the transcripts it writes to current, and a
 * window that reads them again finds what it was last sent.
 */

/** A script's handle on the simulation, as `window.__riverPilotLab.flight`. */
export interface Flight {
  /** Goes on from where it stopped. */
  start(): void;
  stop(): void;
  /**
   * Several things at once: one thread finishes, one fails, one asks, others
   * launch in their places, and a decision is posted.
   */
  burst(): void;
}

const SECOND = 1000;
/** How long after one tick the next comes: something happens on each. */
const TICK_MS = [300, 900] as const;
/** How many events one tick may send, so a burst of them never fills a frame. */
const EVENTS_A_TICK = 4;
/** Threads with a turn under way, the status bar's count: kept within these. */
const RUNNING = { min: 35, max: 38 };
/** How many threads may wait on the user at once. */
const WAITING = 2;
/** A lead keeps at least this many of its subthreads at work. */
const HANDED_MIN = 3;
/** The share of turns that end failed. */
const FAILS = 0.07;
/** How many decisions the Chief of Staff holds open: below, it posts; above, one is settled. */
const DECISIONS = { min: 3, max: 6 };
/** The open thread's transcript holds this many items; the oldest go, a few at a time. */
const TRANSCRIPT = { items: 80, trim: 16 };
/** The open thread's turn ends after about this many steps, and it is at rest this many seconds. */
const OPEN_TURN = { steps: 8, rest: 9 };

/** A thread's row as a daemon writes it: `activeTurn` is the host's, and the window does not name it. */
type Row = Thread & { activeTurn?: boolean };

type Role = 'chief' | 'staff' | 'lead' | 'sub' | 'worker' | 'open';

interface Agent {
  role: Role;
  /** Its row as last sent. A change makes a new one: the window holds the one it was sent. */
  thread: Row;
  /** When what it is doing ends, on the simulation's clock: its turn, its wait, or its rest. */
  due: number;
  /** What it waits on the user for, while it does. */
  ask?: { ask: FlightAsk; item: Item };
}

const between = (low: number, high: number) => low + Math.random() * (high - low);
const seconds = (low: number, high: number) => between(low, high) * SECOND;
const pick = <T>(list: readonly T[]): T | undefined =>
  list[Math.floor(Math.random() * list.length)];
const stamp = (ahead = 0) => new Date(Date.now() + ahead).toISOString();

/** The files a thread at work is taken to edit, in the order it gets to them. */
const FILES = ['train/loop.py', 'train/config.py', 'data/loader.py', 'evals/harness.py'];

const turn = { status: 'running', activeTurn: true } as const;
/** A row with no tool call under way. */
const settled = () => ({ runningTools: [], waitingOnTools: false });
const itemKey = (item: Item) => JSON.stringify([item.threadId, item.id]);

/** Builds the simulation of `scene` without starting it. */
function flight(scene: Scene): Flight {
  const base = scene.commands.rows as Batch;
  const snapshot = scene.commands.snapshot as { threads: Thread[]; needsHuman?: NeedsHuman[] };
  let seq = base.through;
  let needs = snapshot.needsHuman ?? [];
  const agents = new Map<string, Agent>();
  /** Rows the simulation leaves as they are: the warps and the backlog. */
  const rest: Entry[] = [];
  /** The items open now, by row key: what a waiting thread stops on, and decisions posted since. */
  const open = new Map<string, Item>();
  const activity: Record<string, ThreadActivity> = {};

  // The simulation's own clock stands still while the page is hidden or the
  // simulation is stopped, so neither is followed by everything coming due at once.
  let lost = 0;
  let since: number | undefined = performance.now();
  const clock = () => (since ?? performance.now()) - lost;
  const held = (on: boolean) => {
    if (on) since ??= performance.now();
    else if (since !== undefined) {
      lost += performance.now() - since;
      since = undefined;
    }
  };

  const leads = new Set(
    base.entries.flatMap((entry) => {
      const parent = entry.tbl === 'threads' && (entry.row?.body as Thread | undefined)?.parent;
      return parent ? [parent] : [];
    }),
  );
  for (const entry of base.entries) {
    const thread = entry.tbl === 'threads' ? (entry.row?.body as Row | undefined) : undefined;
    if (entry.tbl === 'items' && entry.row)
      open.set(entry.key, { ...(entry.row.body as Item), seq: entry.row.seq as number });
    else if (!thread || thread.placement !== 'active') rest.push(entry);
    else {
      const role: Role =
        thread.id === FLIGHT_OPEN
          ? 'open'
          : thread.delegate
            ? 'chief'
            : thread.persistent
              ? 'staff'
              : leads.has(thread.id)
                ? 'lead'
                : thread.parent
                  ? 'sub'
                  : 'worker';
      // Staggered, so the first seconds are as busy as the rest.
      const due =
        thread.status === 'waiting'
          ? seconds(6, 14)
          : role === 'chief'
            ? seconds(12, 25)
            : role === 'lead'
              ? seconds(15, 50)
              : role === 'staff'
                ? thread.status === 'running'
                  ? seconds(5, 12)
                  : seconds(15, 80)
                : thread.status === 'running'
                  ? seconds(3, 70)
                  : thread.status === 'failed'
                    ? seconds(20, 120)
                    : thread.delegation
                      ? seconds(3, 12)
                      : thread.unread
                        ? seconds(5, 90)
                        : seconds(0, 60);
      agents.set(thread.id, { role, thread, due });
    }
  }
  for (const agent of agents.values()) {
    if (agent.thread.status !== 'waiting') continue;
    const asks = flightPlan.asks[agent.thread.warp ?? ''] ?? [];
    for (const ask of asks) {
      const item = open.get(itemKey(askItem(agent.thread.id, ask, '')));
      if (item) agent.ask = { ask, item };
    }
  }

  // What one tick changes, sent together when it ends.
  const changed = new Set<Agent>();
  const written: Item[] = [];
  const events: RuntimeEvent[] = [];
  const frames: { threadId: string; item: Item }[] = [];
  let needsChanged = false;
  let edited = false;
  /** The batches sent from here, to tell them from the lab host's own. */
  const mine = new WeakSet<Batch>();

  const set = (agent: Agent, change: Partial<Row>) => {
    agent.thread = { ...agent.thread, ...change };
    changed.add(agent);
  };
  const count = (test: (agent: Agent) => boolean) => {
    let found = 0;
    for (const agent of agents.values()) if (test(agent)) found += 1;
    return found;
  };
  const some = (test: (agent: Agent) => boolean) => [...agents.values()].filter(test);
  const flying = (agent: Agent) => agent.thread.status === 'running';
  const waiting = (agent: Agent) => agent.thread.status === 'waiting';
  /** A subthread its lead still counts on: at work, or stopped on a question. */
  const handedTo = (lead: string) => (agent: Agent) =>
    agent.thread.parent === lead && (flying(agent) || waiting(agent));

  /** The host's page of `threadId`'s transcript, with `item` in its place. */
  const keep = (item: Item) => {
    const page = scene.transcripts[item.threadId];
    if (!page) return;
    scene.transcripts[item.threadId] = {
      ...page,
      items: [...page.items.filter((each) => each.id !== item.id), item].sort(
        (a, b) => (a.seq ?? 0) - (b.seq ?? 0),
      ),
    };
  };
  /** Writes `item`'s row: it is open while it waits, and gone from the open items once it does not. */
  const write = (item: Item) => {
    written.push(item);
    keep(item);
    if (item.state === 'pending') open.set(itemKey(item), item);
    else open.delete(itemKey(item));
  };
  const answered = (item: Item, choice: (options: string[]) => string): Item => ({
    ...item,
    state: 'resolved',
    doneAt: stamp(),
    request: item.request && {
      ...item.request,
      questions: item.request.questions?.map((asked) => ({
        ...asked,
        answer: { selected: [choice(asked.options ?? [])], text: '' },
      })),
    },
  });

  const cursors = new Map<string, number>();
  /** The next task of `pool` that no thread of `warp` is on, or `current` when all are taken. */
  const nextTask = (
    key: string,
    pool: string[] | undefined,
    warp: string | null,
    current: string,
  ) => {
    if (!pool?.length) return current;
    const taken = new Set(
      some((agent) => agent.thread.warp === warp).map((agent) => agent.thread.title),
    );
    const from = cursors.get(key) ?? 0;
    for (let step = 0; step < pool.length; step++) {
      const title = pool[(from + step) % pool.length];
      if (taken.has(title)) continue;
      cursors.set(key, (from + step + 1) % pool.length);
      return title;
    }
    return current;
  };

  /** A thread takes up a new task: a lead's subthread from its lead, any other from its warp's. */
  const launch = (agent: Agent, now: number) => {
    const { id, parent, warp, title } = agent.thread;
    const handed = agent.role === 'sub' && parent;
    const task = handed
      ? nextTask(handed, flightPlan.handed[handed], warp, title)
      : nextTask(warp ?? '', flightPlan.next[warp ?? ''], warp, title);
    set(agent, { ...turn, ...settled(), title: task, unread: false, lastUsedAt: stamp() });
    if (handed) set(agent, { delegation: 'working' });
    agent.due = now + seconds(25, 100);
    if (activity[id]) {
      delete activity[id];
      edited = true;
    }
  };
  /**
   * A lead whose subthreads at work fall short hands out more: to one it has
   * accepted, else to one that just reported.
   */
  const reinforce = (lead: string, now: number) => {
    while (count(handedTo(lead)) < HANDED_MIN) {
      const spare = some((agent) => agent.thread.parent === lead && !handedTo(lead)(agent));
      const next =
        spare.find((agent) => agent.thread.delegation === 'finished') ?? spare.find(Boolean);
      if (!next) return;
      launch(next, now);
    }
  };
  /** A turn ends: unread until someone looks, or failed. A subthread reports to its lead instead. */
  const finish = (agent: Agent, now: number, failed = false) => {
    const lead = agent.role === 'sub' ? agent.thread.parent : undefined;
    set(agent, {
      ...settled(),
      status: failed ? 'failed' : 'idle',
      activeTurn: false,
      lastUsedAt: stamp(),
    });
    set(agent, lead ? { delegation: 'result_ready' } : { unread: true });
    agent.due = now + (lead ? seconds(3, 9) : failed ? seconds(50, 150) : seconds(40, 110));
    if (lead) reinforce(lead, now);
  };
  /** A thread stops on an approval or a question, and Needs you lists it. */
  const ask = (agent: Agent, now: number) => {
    const choice = pick(flightPlan.asks[agent.thread.warp ?? ''] ?? []);
    if (!choice) return;
    set(agent, { ...settled(), status: 'waiting' });
    const item = { ...askItem(agent.thread.id, choice, stamp()), seq: ++seq };
    agent.ask = { ask: choice, item };
    agent.due = now + seconds(6, 14);
    write(item);
    needs = [...needs, askNeed(agent.thread, choice, item)];
    needsChanged = true;
  };
  /** The user answers, as far as the thread can tell, and it goes on. */
  const answer = (agent: Agent, now: number) => {
    const asked = agent.ask?.item;
    if (asked) {
      write(answered(asked, ([first = '']) => first));
      needs = needs.filter((need) => need.threadId !== asked.threadId || need.itemId !== asked.id);
      needsChanged = true;
    }
    agent.ask = undefined;
    set(agent, turn);
    agent.due = now + seconds(15, 50);
  };

  let posted = needs.filter((need) => need.kind === 'decision').length;
  /** The Chief of Staff posts its next decision, or has its oldest settled the way it recommended. */
  const decide = (post?: boolean) => {
    const waitingOn = needs.filter((need) => need.kind === 'decision' && need.question);
    const posts =
      post ??
      (waitingOn.length < DECISIONS.max &&
        (waitingOn.length <= DECISIONS.min || Math.random() < 0.5));
    const { decisions } = flightPlan;
    if (posts) {
      for (let step = 0; step < decisions.length; step++) {
        const next = decisions[(posted + step) % decisions.length];
        if (waitingOn.some((need) => need.itemId === next.id)) continue;
        posted += step + 1;
        const item = { ...decisionItem(next, stamp()), seq: ++seq };
        write(item);
        needs = [...needs, decisionNeed(next, item)];
        break;
      }
    } else {
      const [oldest] = waitingOn;
      if (!oldest?.question) return;
      write(answered(oldest.question, ([first = '']) => oldest.recommendation ?? first));
      needs = needs.filter((need) => need !== oldest);
    }
    needsChanged = true;
  };

  /**
   * Whether `agent` moves on by itself when its time comes. A thread of no
   * lead that failed, or finished and was read, is at rest instead: it waits
   * to be taken up when the count of threads at work calls for one.
   */
  const moves = ({ role, thread }: Agent) =>
    role !== 'open' &&
    (role !== 'worker' ||
      (thread.status !== 'failed' && (thread.status !== 'idle' || thread.unread)));
  const advance = (agent: Agent, now: number) => {
    const { role, thread } = agent;
    if (role === 'worker' || role === 'sub') {
      if (thread.status === 'waiting') answer(agent, now);
      else if (thread.status === 'running')
        finish(agent, now, Math.random() < FAILS && role === 'worker');
      else if (thread.delegation === 'result_ready') {
        // Its lead accepts the result, and its row leaves the list until it is handed more.
        set(agent, { delegation: 'finished' });
        agent.due = now + seconds(4, 18);
      } else if (role === 'sub') launch(agent, now);
      else {
        // Someone looked: read, and at rest for a while.
        set(agent, { unread: false });
        agent.due = now + seconds(20, 90);
      }
    } else if (thread.status === 'running') {
      // A turn of its own ends: a lead and the Chief of Staff wait on others
      // again, a helper arms its next tick.
      const pause =
        role === 'staff' ? seconds(40, 120) : role === 'lead' ? seconds(30, 70) : seconds(18, 40);
      set(
        agent,
        role === 'staff'
          ? {
              ...settled(),
              status: 'idle',
              activeTurn: false,
              lastUsedAt: stamp(),
              sleep: { until: stamp(pause), reminder: 'tick', pending: false, tick: true },
            }
          : { ...settled(), status: 'delegating', activeTurn: false },
      );
      agent.due = now + pause;
    } else {
      // A helper's tick, a lead reading what came back, or the Chief of Staff with a decision.
      if (role === 'chief') decide();
      set(agent, role === 'staff' ? { ...turn, sleep: null } : turn);
      agent.due = now + (role === 'staff' ? seconds(6, 14) : seconds(3, 8));
    }
  };

  /** A tool call starts or ends in a thread at work, which the status bar counts. */
  const tools = (agent: Agent) => {
    const { id, runningTools = [] } = agent.thread;
    const next = runningTools.length === 1 ? (Math.random() < 0.2 ? 2 : 0) : 1;
    set(agent, {
      runningTools: Array.from({ length: next }, (_, index) => `${id}-tool-${index}`),
      waitingOnTools: next > 0 && Math.random() < 0.7,
    });
  };
  /** A thread at work edits a file, and its totals grow. */
  const edit = (agent: Agent) => {
    const was = activity[agent.thread.id] ?? { edits: 0, added: 0, removed: 0, files: [] };
    activity[agent.thread.id] = {
      edits: was.edits + 1,
      added: was.added + Math.round(between(2, 40)),
      removed: was.removed + Math.round(between(0, 14)),
      files: was.files.length < FILES.length ? [...was.files, FILES[was.files.length]] : was.files,
    };
    edited = true;
  };

  /**
   * Threads whose turn the simulation may start or end to keep the count: not
   * the open thread, nor a lead or a helper.
   */
  const crew = (agent: Agent) => agent.role === 'worker' || agent.role === 'sub';
  /** Where the count of threads at work heads: it drifts between its bounds over a couple of minutes. */
  const target = (now: number) =>
    Math.round(
      (RUNNING.min + RUNNING.max) / 2 + ((RUNNING.max - RUNNING.min) / 2) * Math.sin(now / 19_000),
    );
  /** A thread at rest to take up next: one whose rest is over, else the one longest at rest. */
  const rested = (now: number) => {
    const idle = some((agent) => !moves(agent) && agent.role === 'worker');
    return (
      pick(idle.filter((agent) => agent.due <= now)) ??
      idle.sort((a, b) => a.due - b.due)[0] ??
      some((agent) => agent.role === 'worker' && agent.thread.status === 'idle')[0]
    );
  };
  /** The thread at work nearest its end, where ending it leaves its lead enough at work. */
  const nearest = () =>
    some(
      (agent) =>
        crew(agent) &&
        flying(agent) &&
        (agent.role === 'worker' || count(handedTo(agent.thread.parent ?? '')) > HANDED_MIN),
    ).sort((a, b) => a.due - b.due)[0];
  /** Brings the count of threads at work back within its bounds. */
  const balance = (now: number) => {
    const aim = target(now);
    for (let running = count(flying); running < aim; running++) {
      const next = rested(now);
      if (!next) break;
      launch(next, now);
    }
    for (let running = count(flying); running > RUNNING.max; running--) {
      const next = nearest();
      if (!next) break;
      finish(next, now);
    }
  };

  // The open thread: one step after another, a tool call running for a while before it answers.
  let step = FLIGHT_STEPS_TAKEN;
  let next = 0;
  let call: { step: FlightStep; item: Item } | undefined;
  let saying: Item | undefined;
  /** Its turn ends after a run of steps and it is at rest a while, as a thread is between requests. */
  let taken = 0;
  let resting = false;
  const say = (item: Item) => {
    events.push({ threadId: FLIGHT_OPEN, kind: 'item', item });
    keep(item);
  };
  const work = (now: number) => {
    const worker = agents.get(FLIGHT_OPEN);
    if (!worker || now < next) return;
    if (resting) {
      resting = false;
      set(worker, turn);
    }
    if (call) {
      say(stepItem(step, call.step, call.item.seq ?? 0, call.item.at ?? stamp(), stamp()));
      set(worker, settled());
      call = undefined;
    } else if (saying) {
      say({ ...saying, doneAt: stamp() });
      saying = undefined;
      if (taken >= OPEN_TURN.steps) {
        taken = 0;
        resting = true;
        step += 1;
        set(worker, { ...settled(), status: 'idle', activeTurn: false });
        next = now + OPEN_TURN.rest * seconds(0.8, 1.2);
        return;
      }
    } else {
      const todo = flightStep(step);
      if (todo.kind === 'tool') {
        const item = stepItem(step, todo, ++seq, stamp());
        say(item);
        set(worker, { runningTools: [item.id], waitingOnTools: true });
        next = now + todo.seconds * seconds(0.6, 1.1);
        call = { step: todo, item };
        return;
      }
      const item = stepItem(step, todo, ++seq, stamp(), stamp());
      if (todo.kind === 'line') {
        // A reply's first words arrive while the model writes the rest.
        const half = item.text.indexOf(' ', item.text.length / 2);
        frames.push({
          threadId: FLIGHT_OPEN,
          item: { ...item, state: 'running', doneAt: undefined, text: item.text.slice(0, half) },
        });
        saying = item;
        next = now + seconds(0.4, 0.8);
        return;
      }
      say(item);
    }
    step += 1;
    taken += 1;
    next = now + seconds(0.5, 1.5);
  };
  /**
   * Drops the oldest steps once the transcript is full, as a host discards a
   * retried call's; the request stays.
   */
  const trim = () => {
    const page = scene.transcripts[FLIGHT_OPEN];
    if (!page || page.items.length <= TRANSCRIPT.items) return;
    const gone = page.items.slice(1, 1 + TRANSCRIPT.trim);
    scene.transcripts[FLIGHT_OPEN] = {
      ...page,
      items: [page.items[0], ...page.items.slice(1 + TRANSCRIPT.trim)],
    };
    events.push({
      threadId: FLIGHT_OPEN,
      kind: 'retry',
      retry: null,
      discarded: gone.map((item) => item.id),
    });
  };

  const threadEntry = ({ thread }: Agent, at: number): Entry => ({
    seq: at,
    tbl: 'threads',
    key: thread.id,
    thread: thread.id,
    row: { id: thread.id, body: thread },
  });
  // An item keeps its place in the transcript, its own `seq`, however often its row is written.
  const itemEntry = (item: Item, at: number): Entry => ({
    seq: at,
    tbl: 'items',
    key: itemKey(item),
    thread: item.threadId,
    row: { seq: item.seq, body: item },
  });
  /** Sends what this tick changed: the rows in one batch, then the few events beside them. */
  const flush = () => {
    let sent = 0;
    const send = (event: string, payload: unknown) => {
      sent += 1;
      void emit(event, payload);
    };
    const entries = [
      ...[...changed].map((agent) => threadEntry(agent, ++seq)),
      ...written.map((item) => itemEntry(item, ++seq)),
    ];
    changed.clear();
    written.length = 0;
    if (entries.length) {
      const batch: Batch = { entries, through: seq, generation: base.generation };
      mine.add(batch);
      send('river-pilot-rows', batch);
    }
    if (needsChanged) send('river-pilot-needs-human', needs);
    needsChanged = false;
    for (const frame of frames.splice(0)) send('river-pilot-live', frame);
    for (const event of events.splice(0)) send('river-pilot-event', event);
    // The least pressing wait for a tick with room: old steps to drop, and edit totals.
    if (sent < EVENTS_A_TICK) {
      trim();
      for (const event of events.splice(0)) send('river-pilot-event', event);
    }
    if (edited && sent < EVENTS_A_TICK) {
      edited = false;
      send('river-pilot-activity', { ...activity });
    }
  };

  // The lab's host as of now, for a window that reads its rows or its snapshot again.
  const threads = () => [
    ...[...agents.values()].map(({ thread }) => thread),
    ...rest.flatMap((entry) =>
      entry.tbl === 'threads' && entry.row ? [entry.row.body as Thread] : [],
    ),
  ];
  Object.defineProperties(scene.commands, {
    rows: {
      enumerable: true,
      get: (): Batch => ({
        ...base,
        through: seq,
        entries: [
          ...rest,
          ...[...agents.values()].map((agent) => threadEntry(agent, seq)),
          ...[...open.values()].map((item) => itemEntry(item, seq)),
        ],
      }),
    },
    snapshot: {
      enumerable: true,
      get: () => ({ ...snapshot, threads: threads(), needsHuman: needs }),
    },
  });

  let nextAsk = seconds(5, 10);
  let nextEdit = seconds(4, 8);
  const happen = (now: number) => {
    // What has come due, the longest overdue first, and a tool call starting or ending somewhere.
    const due = some((agent) => agent.due <= now && moves(agent)).sort((a, b) => a.due - b.due);
    for (const agent of due.slice(0, 2)) advance(agent, now);
    const busy = some((agent) => flying(agent) && agent.role !== 'open' && !changed.has(agent));
    for (let turns = due.length ? 1 : 2; turns > 0; turns--) {
      const agent = pick(busy);
      if (agent && !changed.has(agent)) tools(agent);
    }
    if (now >= nextAsk && count(waiting) < WAITING) {
      const agent = pick(busy.filter((each) => crew(each) && !changed.has(each)));
      if (agent) ask(agent, now);
      nextAsk = now + seconds(7, 16);
    }
    if (now >= nextEdit) {
      const agent = pick(busy);
      if (agent) edit(agent);
      nextEdit = now + seconds(6, 12);
    }
    balance(now);
    work(now);
  };

  /** The window has its rows and listens: its thread list shows, or it has been up a while without one. */
  let shown: number | undefined;
  const listening = () => {
    if (document.querySelector('.thread-row[data-thread]')) return true;
    if (document.querySelector('.app')) shown ??= performance.now();
    return shown !== undefined && performance.now() - shown > 1500;
  };

  let timer: number | undefined;
  let running = false;
  const tick = () => {
    timer = undefined;
    if (!running) return;
    const away = document.hidden || !listening();
    held(away);
    if (!away) {
      happen(clock());
      flush();
    }
    timer = window.setTimeout(tick, away ? 500 : between(...TICK_MS));
  };

  // A thread dragged in the lab is moved by the lab's host, from the rows it
  // started with: its new place is taken from there, and the row goes out
  // again as it stands now.
  void listen<Batch>('river-pilot-rows', ({ payload }) => {
    if (mine.has(payload)) return;
    for (const entry of payload.entries) {
      const agent = entry.tbl === 'threads' ? agents.get(entry.key) : undefined;
      const moved = entry.row?.body as Thread | undefined;
      if (agent && moved) set(agent, { position: moved.position, warp: moved.warp });
    }
    flush();
  });

  return {
    start() {
      if (running) return;
      running = true;
      timer = window.setTimeout(tick, 0);
    },
    stop() {
      running = false;
      window.clearTimeout(timer);
      held(true);
    },
    burst() {
      if (!listening()) return;
      const now = clock();
      // One thread of no lead fails; of the others at work, one finishes and one stops to ask.
      const busy = some((agent) => crew(agent) && flying(agent)).sort(() => Math.random() - 0.5);
      const failing = busy.find((agent) => agent.role === 'worker');
      const [done, asking] = busy.filter((agent) => agent !== failing);
      if (failing) finish(failing, now, true);
      if (done) finish(done, now);
      // Room for one more to wait: the one longest waiting is answered first.
      const stuck = some(waiting).sort((a, b) => a.due - b.due);
      if (stuck.length >= WAITING) answer(stuck[0], now);
      if (asking) ask(asking, now);
      decide(true);
      // Others launch in their places.
      balance(now);
      flush();
      // The next tick keeps its distance, so the two never land in one frame.
      if (running) {
        window.clearTimeout(timer);
        timer = window.setTimeout(tick, between(...TICK_MS));
      }
    },
  };
}

/**
 * Starts the simulation of `scene` and returns what stops it. `lab`, the
 * lab's `window.__riverPilotLab`, gets its controls as `flight`.
 */
export function startFlight(scene: Scene, lab?: object): () => void {
  const controls = flight(scene);
  if (lab) Object.assign(lab, { flight: controls });
  controls.start();
  return controls.stop;
}
