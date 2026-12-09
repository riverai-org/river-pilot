import { listen } from '@tauri-apps/api/event';
import type { Batch } from '../rows';
import type { Item, RuntimeEvent } from '../types';
import { chance, FRAME_MS, LABEL_FACE } from './draw';
import { stateOfThread } from './fleet';
import { chatSmall, laidOut, pairedWith, peekPlace, promptBeside, shapeOf } from './placing';
import { typed } from './typed';
import { onVersion, sortieVersion } from './version';
import { onDisplay, onOtherPane, onWatch, setWatch, sortieWatching, toggleWatch } from './watch';

/**
 * Sortie's display: the fleet drawn as a console would draw it, behind the
 * conversation. A ring stands over a hex floor, one corner for each warp; a
 * line drops from each corner to that warp's relay and fans out to its
 * agents, each a cell on the floor in the colour of its state. The figure
 * turns in steps, a mark climbs an agent's line each time it reports, and a
 * launch spreads over the cells round it. Beside the text are its readouts:
 * a bar for each warp's load, and counts of what waits on the user or failed.
 *
 * It is drawn as such a display looks when filmed: everything bright bleeds
 * light into the dark round it.
 *
 * It reads what the window already shows: the thread list's rows, their
 * warps and their states. It asks the host for nothing and keeps nothing but
 * what it draws, so it cannot disagree with the list beside it; a thread the
 * list does not show is not in the figure.
 *
 * The fleet's readouts are the Chief of Staff's, set only on the chief's own
 * thread.
 *
 * In the `default` version the figure is the open thread's own turn. Its ring
 * has twelve places, and each step the thread takes, a thought,
 * a tool's call or words written, takes the next place round it under its
 * own words: the thought's heading, what the tool was called for, how the
 * reply begins. Its cells are as many as the step was long, a tool's burning
 * until it answers, and a ring goes out over the floor from each new step.
 * The thirteenth step takes the first one's place. Beside the text is that
 * turn's own readout: what it is doing. The conversation's text is left as it is.
 *
 * The drawing is one canvas behind the conversation, redrawn eleven times a
 * second on a timer and never on an interaction's path. It stops while the
 * window is hidden, holds still for whoever asked for less motion, and draws
 * coarser if a frame ever takes too long.
 */

type State = 'run' | 'relay' | 'hold' | 'fault' | 'done' | 'idle';

interface Agent {
  id: string;
  state: State;
  selected: boolean;
  chief: boolean;
  /** Its cell on the floor. */
  q: number;
  r: number;
  /** When it last reported, for the mark on its line. */
  pulse: number;
  /** When its state last changed, for the cells that light round it. */
  changed: number;
  /** A step in its own time, so the fleet never moves as one. */
  phase: number;
}

interface Warp {
  key: string;
  name: string;
  color: string;
  agents: Agent[];
  /** Where it stands round the ring. */
  angle: number;
  /** Its middle on the floor. */
  x: number;
  z: number;
  /** When one of its agents last reported, for its bar. */
  pulse: number;
}

type Point = [x: number, y: number, scale: number];

/** What a step of the open thread was: a thought, a tool's call, or words written. */
type Step = 'thought' | 'tool' | 'word';
/** A step of the open thread's turn as the figure stands it. */
interface Stood {
  /** Its item's id. */
  key: string;
  step: Step;
  /** Its own words, short: what the figure labels it with. */
  words: string;
  /** A tool that has not answered yet. */
  busy: boolean;
  /** How many cells it takes, by how long it was. */
  size: number;
  /** Its place round the ring. */
  place: number;
  at: number;
}
/** The places round the ring of a turn: its last dozen steps. */
const PLACES = 12;
/**
 * The order the places are taken in: each as far round the ring as it can be from those taken
 * before it, so a turn of a few steps stands all round the ring and not in one corner of it.
 */
const SPREAD = [0, 6, 3, 9, 1, 7, 4, 10, 2, 8, 5, 11];
/** How long a step's ring takes to cross the floor. */
const RING_MS = 1500;
/** What in a reply takes a press. */
const PRESSED = 'a, button, [role="button"], [role="link"]';
/** How long the crossing between the chat and the display takes. */
const FADE_MS = 220;
/** Watched, how long the figure's lines take to be drawn out from the prompt. */
const GROW_MS = 1500;
/** Watched, how high the ring's middle stands, of the ring's own height. */
const HUB_RISE = 1.32;
/** Watched, how wide the ring is, of the floor. */
const WATCH_RING = 0.48;
/** Watched, how much of the pane's height the end of the latest reply may take. */
const REPLY_ROOM = 0.34;
/** How large the figure behind the conversation is, of what the pane could hold. */
const PANE_FIGURE = 0.9;
/** How far lower than the message box's head the figure is set, so its floor runs off the pane's foot. */
const FLOOR_UNDER = 56;
/** How much of the figure is left behind the conversation, by mode. */
const FULL_FIGURE_DARK = 0.37;
const FULL_FIGURE_LIGHT = 0.34;
/** How much more of it is taken away under the text, and how far to each side that eases off. */
const FULL_TEXT_MASK = 0.45;
const FULL_TEXT_FEATHER = 120;

/** A line of text made short: one line, cut with a mark that it was. */
function short(text: string, most: number) {
  const flat = text
    .replace(/[*_`#>]+/g, '')
    .replace(/\s+/g, ' ')
    .trim();
  return flat.length > most ? `${flat.slice(0, most - 1).trimEnd()}…` : flat;
}

/** How much of a step's words is kept, and how they are set by it: so many letters a line, so many lines. */
const STEP_WORDS = 76;
const STEP_LINE = 38;
const STEP_LINES = 2;

/** What an item is as a step of thinking, if it is one. */
function stepOf(item: Item): Step | undefined {
  if (item.kind === 'reasoning') return 'thought';
  if (item.kind === 'tool') return 'tool';
  if (item.kind === 'assistant') return 'word';
  return undefined;
}

/** A step's own words: a thought's heading, what a tool was called for, how a reply begins. */
function wordsOf(item: Item, step: Step) {
  if (step === 'tool') {
    const said = item.tool?.arguments;
    const given = said && typeof said === 'object' ? (said as Record<string, unknown>) : {};
    const why = ['description', 'command', 'path', 'file_path', 'pattern', 'query', 'url']
      .map((name) => given[name])
      .find((value): value is string => typeof value === 'string' && value.trim() !== '');
    return short(`${item.tool?.name ?? 'tool'}${why ? ` · ${why}` : ''}`, STEP_WORDS);
  }
  const heading = step === 'thought' ? /\*\*(.+?)\*\*/.exec(item.text)?.[1] : undefined;
  return short(heading ?? item.text, STEP_WORDS);
}

/** How many cells a step takes: one, and more the longer it ran or read. */
function sizeOf(item: Item, step: Step) {
  const long = step === 'tool' ? (item.tool?.output?.length ?? 0) / 160 : item.text.length / 130;
  return 1 + Math.min(4, Math.floor(long));
}

/** A floor cell's size: its middle to a corner. */
const CELL = 30;
/** One turn of the figure. */
const TURN_MS = 72_000;
const ROOT3 = Math.sqrt(3);
/** The six cells round a cell. */
const AROUND = [
  [1, 0],
  [0, 1],
  [-1, 1],
  [-1, 0],
  [0, -1],
  [1, -1],
];

/** A floor cell's six corners, from its middle. */
const CORNER_X = [0, 1, 2, 3, 4, 5].map(
  (corner) => Math.cos((Math.PI / 3) * corner + Math.PI / 6) * CELL,
);
const CORNER_Z = [0, 1, 2, 3, 4, 5].map(
  (corner) => Math.sin((Math.PI / 3) * corner + Math.PI / 6) * CELL,
);

/** The cells round a middle, nearest first: the middle, then ring by ring. */
const SPIRAL: [number, number][] = (() => {
  const cells: [number, number][] = [[0, 0]];
  for (let ring = 1; ring <= 6; ring++) {
    let q = 0;
    let r = -ring;
    for (const [dq, dr] of AROUND)
      for (let step = 0; step < ring; step++) {
        cells.push([q, r]);
        q += dq;
        r += dr;
      }
  }
  return cells;
})();

/** A cell's middle on the floor. */
const cellAt = (q: number, r: number): [number, number] => [
  CELL * ROOT3 * (q + r / 2),
  CELL * 1.5 * r,
];

/** The cell a point on the floor is in. */
function cellOf(x: number, z: number): [number, number] {
  const r = z / (CELL * 1.5);
  const q = x / (CELL * ROOT3) - r / 2;
  // Rounded as a cube coordinate, so the nearest cell wins on every side.
  let rq = Math.round(q);
  let rr = Math.round(r);
  const rs = Math.round(-q - r);
  const dq = Math.abs(rq - q);
  const dr = Math.abs(rr - r);
  const ds = Math.abs(rs + q + r);
  if (dq > dr && dq > ds) rq = -rr - rs;
  else if (dr > ds) rr = -rq - rs;
  return [rq, rr];
}

function stateOf(row: HTMLElement): State {
  const status = row.dataset.status;
  if (status === 'running') return 'run';
  if (status === 'delegating') return 'relay';
  if (status === 'waiting') return 'hold';
  if (status === 'failed' || status === 'disconnected' || status === 'killed') return 'fault';
  return 'unread' in row.dataset ? 'done' : 'idle';
}

/** The fleet as the thread list shows it now, each agent keeping the time it had. */
function readFleet(before: Map<string, Agent>, pulses: Map<string, number>, fallback: string) {
  const warps = new Map<string, Warp>();
  for (const row of document.querySelectorAll<HTMLElement>('.sidebar .thread-row[data-thread]')) {
    const id = row.dataset.thread;
    if (!id) continue;
    const box = row.closest<HTMLElement>('.warp');
    const key = box?.dataset.warp ?? '';
    let warp = warps.get(key);
    if (!warp) {
      warp = {
        key,
        name: (box?.querySelector('.warp-name')?.textContent ?? 'Unwarped').trim(),
        color: (box && getComputedStyle(box).getPropertyValue('--warp').trim()) || fallback,
        agents: [],
        angle: 0,
        x: 0,
        z: 0,
        pulse: pulses.get(key) ?? -1e9,
      };
      warps.set(key, warp);
    }
    const was = before.get(id);
    warp.agents.push({
      id,
      // A row that says nothing of its thread's state (a split's rows do not) is not an idle
      // thread: the thread's own state is asked for.
      state: ('status' in row.dataset ? undefined : stateOfThread(id)) ?? stateOf(row),
      selected: row.classList.contains('selected'),
      chief: row.querySelector('.thread-delegate') !== null,
      q: 0,
      r: 0,
      pulse: was?.pulse ?? -1e9,
      changed: was?.changed ?? -1e9,
      phase: was?.phase ?? Math.random(),
    });
  }
  return stand([...warps.values()]);
}

/** Stands warps round the ring in their order, each taking the cells round its own middle. */
function stand(fleet: Warp[]) {
  const reach = Math.max(8, Math.ceil(fleet.length * 1.25));
  const taken = new Set<string>();
  fleet.forEach((warp, at) => {
    warp.angle = (at / Math.max(fleet.length, 1)) * Math.PI * 2 - Math.PI / 2;
    const [mq, mr] = cellOf(
      Math.cos(warp.angle) * reach * CELL * 1.5,
      Math.sin(warp.angle) * reach * CELL * 1.5,
    );
    [warp.x, warp.z] = cellAt(mq, mr);
    let next = 0;
    for (const agent of warp.agents) {
      for (; next < SPIRAL.length; next++) {
        const [dq, dr] = SPIRAL[next];
        const cell = `${mq + dq},${mr + dr}`;
        if (taken.has(cell)) continue;
        taken.add(cell);
        agent.q = mq + dq;
        agent.r = mr + dr;
        next++;
        break;
      }
    }
  });
  return fleet;
}

let stop: (() => void) | undefined;
/** What the last frames cost, for whoever measures: milliseconds a frame, and how the display has cut back. */
const cost = { mean: 0, worst: 0, scale: 0, haze: true, every: 0 };

/** The display's cost on this machine: the mean and worst milliseconds of its recent frames. */
export function consoleCost() {
  return { ...cost };
}

export function stopConsole() {
  stop?.();
  stop = undefined;
}

export function startConsole() {
  if (stop) return;
  const root = document.documentElement;
  // Only a window with a host behind it has a fleet; a test's document has neither.
  if (!('__TAURI_INTERNALS__' in window)) return;
  const canvas = document.createElement('canvas');
  const ctx = canvas.getContext('2d');
  // The light a bright line bleeds: the picture drawn small, twice, and laid back over itself.
  const near = document.createElement('canvas');
  const far = document.createElement('canvas');
  const nearCtx = near.getContext('2d');
  const farCtx = far.getContext('2d');
  if (!ctx || !nearCtx || !farCtx) return;
  canvas.className = 'sortie-console';
  canvas.setAttribute('aria-hidden', 'true');
  document.body.append(canvas);
  // The figure small, among the readouts: a picture of what is behind the text, and the button
  // that puts the text out of its way (`watch.ts`). The display draws the picture; the button is
  // laid over it, clear, for the press and the keyboard.
  const small = document.createElement('canvas');
  const smallCtx = small.getContext('2d');
  const peek = document.createElement('button');
  peek.type = 'button';
  peek.className = 'sortie-peek';
  peek.hidden = true;
  peek.setAttribute('aria-label', 'Watch the display');
  peek.addEventListener('click', toggleWatch);
  document.body.append(peek);
  // Watched, the prompt the thread is answering heads the display, set as the chat sets it: a
  // copy of its bubble, in a pane of its own over the display (sortie.css).
  const asked = document.createElement('div');
  asked.className = 'sortie-asked';
  asked.hidden = true;
  asked.setAttribute('aria-hidden', 'true');
  const askedIn = document.createElement('article');
  askedIn.className = 'message user';
  asked.append(askedIn);
  document.body.append(asked);
  let askedOf: Element | undefined;
  let askedText = '';
  // Both are written out a letter at a time (`typed.ts`), the prompt as its turn starts and the
  // reply as it comes.
  const askedTyped = typed(askedIn);
  // Watched, the figure's lines are drawn out from the prompt once it is written: from when,
  // or not yet.
  let grownFrom: number | 'wait' | undefined;
  // The open thread's latest prompt as last seen, and whose thread that was: a new one is what
  // the figure is drawn out from again, in the chat as in the display.
  let seenPrompt: Element | undefined;
  let seenIn: string | undefined;
  let wasWatched = false;
  // How far the display is turned to, from the chat (0) to the display (1): it crosses over a
  // moment, not at once.
  let turnedTo = 0;
  let turnedAt = 0;
  let back = 0;
  // And its latest reply stands on the message box, likewise a copy of what the chat drew.
  const replied = document.createElement('div');
  replied.className = 'sortie-replied';
  replied.hidden = true;
  replied.setAttribute('aria-hidden', 'true');
  const repliedIn = document.createElement('article');
  replied.append(repliedIn);
  document.body.append(replied);
  let repliedOf: Element | undefined;
  let reply = '';
  const repliedTyped = typed(repliedIn);
  /** How many parts the reply had when its copy was taken (`shapeOf`). */
  let replyShape = -1;
  // What can be pressed in the reply can be pressed in its copy (sortie.css lets those take the
  // press): the press is passed to the same thing in the chat's own reply, found by its place.
  replied.addEventListener('click', (event) => {
    const copy = repliedIn.firstElementChild;
    const hit = event.target instanceof Element ? event.target.closest(PRESSED) : null;
    if (!hit || !copy || !repliedOf || !copy.contains(hit)) return;
    event.preventDefault();
    event.stopPropagation();
    const own = pairedWith(copy, hit, repliedOf);
    if (own instanceof HTMLElement && own.matches(PRESSED)) own.click();
    // The reply has changed its shape under the copy: the copy is taken again, and the press,
    // which has nothing it can be sure of, is let go.
    else replyShape = -1;
  });
  const noReply = () => {
    if (replied.hidden) return;
    replied.hidden = true;
    repliedTyped.clear();
    repliedOf = undefined;
    reply = '';
  };
  /** Takes the prompt down alone: a thread an agent set to work has a reply and no prompt. */
  const noAsked = () => {
    if (asked.hidden) return;
    asked.hidden = true;
    askedTyped.clear();
    askedOf = undefined;
    askedText = '';
  };
  const noWords = () => {
    noReply();
    noAsked();
  };
  const noPeek = () => {
    delete root.dataset.sortieEye;
    delete root.dataset.sortieChat;
    if (peek.hidden) return;
    peek.hidden = true;
    delete root.dataset.sortiePeek;
  };
  root.dataset.sortieConsole = '';

  const still = matchMedia('(prefers-reduced-motion: reduce)');
  const started = performance.now();
  /** The open thread's turn as the display has seen it: its steps, and their rings. */
  const turn = {
    id: '',
    up: false,
    steps: 0,
    /** Its last steps, oldest first, and whether the figure has yet to stand them. */
    trail: [] as Stood[],
    stale: true,
    rings: [] as { at: number; step: Step }[],
  };
  /** The turn's steps as the figure draws them: a place each, as a warp has a corner. */
  let stood: Warp[] = [];
  const rest = () => {
    turn.up = false;
    turn.rings.length = 0;
    turn.trail.length = 0;
    turn.stale = true;
    delete root.dataset.sortieUnder;
  };
  // In `calm` there is no display: it is taken down a moment after the version is chosen
  // (`wear.ts`), and until then it draws nothing.
  let off = false;
  // Watched, the figure is whole and at its full strength; another thread ends the watch.
  const unwatched = onWatch(() => redraw());
  let watchedThread: string | undefined;
  const noChat = () => {
    if (!('sortieChat' in root.dataset)) return;
    delete root.dataset.sortieChat;
    for (const name of ['x', 'y', 'k', 'clip']) root.style.removeProperty(`--sortie-chat-${name}`);
  };
  const unversion = onVersion(() => {
    off = sortieVersion() === 'calm';
    if (off) {
      delete root.dataset.sortieUnder;
      canvas.style.display = 'none';
      noWords();
      noPeek();
    } else redraw();
  });
  let fleet: Warp[] = [];
  let agents = new Map<string, Agent>();
  let dirty = true;
  // Line art under a haze needs no more than one and a half pixels to the point.
  let scale = Math.min(devicePixelRatio || 1, 1.5);
  let timer = 0;
  /** The light bleed, which is the first thing to go on a machine that cannot keep up. */
  let haze = true;
  /** How long a frame is given: the beat, or twice it once nothing else is left to cut. */
  let every = FRAME_MS;
  const spent: number[] = [];
  let ended = false;
  /** The floor's cells for the fleet's size: each an x, a z, and how far out it is. */
  const floor = { span: 0, cells: [] as number[] };
  const warpPulses = new Map<string, number>();
  const ink = {
    canvas: '#000',
    accent: '#f80',
    text: '#fff',
    warn: '#fd0',
    error: '#f46',
    hold: '#f43',
    ok: '#3e9',
    asked: '#b9a0ff',
  };

  const readInk = () => {
    const style = getComputedStyle(root);
    const value = (name: string, otherwise: string) =>
      style.getPropertyValue(name).trim() || otherwise;
    ink.canvas = value('--canvas', ink.canvas);
    ink.accent = value('--accent', ink.accent);
    ink.text = value('--text', ink.text);
    ink.warn = value('--warning', ink.warn);
    ink.error = value('--error', ink.error);
    // The list's own colour for what waits on the user, which Sortie makes its red.
    ink.hold = value('--needs-you', ink.hold);
    ink.ok = value('--unread', ink.ok);
    ink.asked = value('--sortie-asked', ink.asked);
  };
  readInk();

  /** Reads the list again, and marks what changed in it since the last reading. */
  const read = () => {
    dirty = false;
    const before = agents;
    fleet = readFleet(before, warpPulses, ink.accent);
    agents = new Map(fleet.flatMap((warp) => warp.agents.map((agent) => [agent.id, agent])));
    // The first reading is the fleet as found: nothing in it is news.
    if (before.size === 0) return;
    const now = performance.now();
    for (const agent of agents.values()) {
      const was = before.get(agent.id)?.state;
      if (was === agent.state) continue;
      agent.pulse = now;
      agent.changed = now;
    }
  };

  /** Which thread the list shows as open, as of the last look. */
  let opened: string | undefined;
  let soon = 0;
  /**
   * Draws on the next frame, not at the timer's next beat: the thread that is open has changed,
   * or the version has, and what belongs to the old one is not left standing for a beat.
   */
  const redraw = () => {
    window.cancelAnimationFrame(soon);
    soon = window.requestAnimationFrame(() => {
      if (ended || off || document.hidden) return;
      follow();
      if (dirty) read();
      draw(performance.now());
    });
  };
  /**
   * A turn's figure stands under the end of the text, so it goes with the text as that is scrolled:
   * on every frame of the scrolling, not at the timer's beat, which would have it jump after.
   */
  const scrolled = () => {
    // The message box is solid again the moment text goes under it: on the frame of the
    // scrolling, not at the timer's next beat, when the text would show through it meanwhile.
    delete root.dataset.sortieUnder;
    redraw();
  };
  document.addEventListener('scroll', scrolled, { capture: true, passive: true });

  // Watched, the figure is turned by hand, as the Overview's is: a drag across the pane spins it
  // by as much as the drag is long, on top of its own turning, and let go while it is moving it
  // keeps turning and runs down over a second or so.
  let turned = 0;
  let spinReach = 300;
  let drag: { x: number; far: number; at: number } | undefined;
  let speed = 0;
  let coasting = 0;
  const coast = (last: number) => {
    coasting = window.requestAnimationFrame((now) => {
      if (ended || drag) return;
      const passed = Math.min(50, now - last);
      turned += speed * passed;
      speed *= Math.exp(-passed / 450);
      draw(now);
      if (Math.abs(speed) > 0.00004) coast(now);
      else speed = 0;
    });
  };
  const spun = (event: PointerEvent) => {
    if (!drag) return;
    const by = event.clientX - drag.x;
    const passed = Math.max(1, event.timeStamp - drag.at);
    drag.x = event.clientX;
    drag.at = event.timeStamp;
    drag.far += Math.abs(by);
    // The near side goes the way the hand does.
    const turn = by / spinReach;
    turned += turn;
    speed = speed * 0.6 + (turn / passed) * 0.4;
    redraw();
  };
  const letGo = (event: PointerEvent) => {
    if (!drag) return;
    // A hand that stopped before it let go has left the figure where it is.
    if (drag.far <= 4 || event.timeStamp - drag.at > 80 || still.matches) speed = 0;
    drag = undefined;
    delete root.dataset.sortieSpin;
    window.removeEventListener('pointermove', spun);
    window.removeEventListener('pointerup', letGo);
    window.removeEventListener('pointercancel', letGo);
    if (speed !== 0) coast(performance.now());
  };
  const held = (event: PointerEvent) => {
    if (event.button !== 0 || !sortieWatching()) return;
    // A press in the other pane of a split is that pane's: the watch ends at once, before the
    // pane's focus is seen to move, and the press is left to do what it does there.
    if (onOtherPane(event.target, watchedThread)) {
      setWatch(false);
      return;
    }
    if (!onDisplay(event.target, watchedThread)) return;
    window.cancelAnimationFrame(coasting);
    speed = 0;
    drag = { x: event.clientX, far: 0, at: event.timeStamp };
    root.dataset.sortieSpin = '';
    window.addEventListener('pointermove', spun);
    window.addEventListener('pointerup', letGo);
    window.addEventListener('pointercancel', letGo);
    // The press is the figure's: no text is picked up by the drag.
    event.preventDefault();
  };
  document.addEventListener('pointerdown', held);

  // The reply at the display's foot shows its end; the wheel over it rolls it back to its start.
  // It is rolled from here, the reply itself taking no presses, so a drag across it still turns
  // the figure. Left at its end, it keeps to its end as more of it comes.
  let replyAtEnd = true;
  const rolled = (event: WheelEvent) => {
    if (replied.hidden || !sortieWatching()) return;
    const edge = replied.getBoundingClientRect();
    if (
      event.clientX < edge.left ||
      event.clientX > edge.right ||
      event.clientY < edge.top ||
      event.clientY > edge.bottom
    )
      return;
    replied.scrollTop += event.deltaY;
    replyAtEnd = replied.scrollHeight - replied.scrollTop - replied.clientHeight < 4;
    if (replied.scrollTop > 0) replied.dataset.above = '';
    else delete replied.dataset.above;
  };
  document.addEventListener('wheel', rolled, { passive: true });
  const watch = new MutationObserver(() => {
    dirty = true;
    const now = document.querySelector<HTMLElement>('.sidebar .thread-row.selected')?.dataset
      .thread;
    if (now === opened) return;
    opened = now;
    redraw();
  });
  let watched: Element | null = null;
  const follow = () => {
    const list = document.querySelector('.sidebar');
    if (list === watched) return;
    watch.disconnect();
    watched = list;
    if (list)
      watch.observe(list, {
        subtree: true,
        childList: true,
        attributes: true,
        attributeFilter: ['data-status', 'data-unread', 'class', 'data-collapsed'],
      });
    dirty = true;
  };
  const mode = new MutationObserver(readInk);
  mode.observe(root, { attributeFilter: ['data-theme', 'data-palette', 'style'] });

  // An agent's step on the host is a report up its line. Text arriving a frame at a time is one
  // report, not one a frame: an agent is heard again only once its mark is well on its way.
  const report = (id: string) => {
    const agent = agents.get(id);
    if (!agent) return;
    const now = performance.now();
    if (now - agent.pulse < 350) return;
    agent.pulse = now;
    for (const warp of fleet)
      if (warp.agents.includes(agent)) {
        warp.pulse = now;
        warpPulses.set(warp.key, now);
      }
  };
  /** A step of the open thread's turn takes its place in the figure, or changes in it. */
  const note = (item: Item | undefined) => {
    if (!item || !turn.up || item.threadId !== turn.id) return;
    const step = stepOf(item);
    if (!step) return;
    const words = wordsOf(item, step);
    if (!words) return;
    const busy = step === 'tool' && item.state === 'running';
    const size = sizeOf(item, step);
    const was = turn.trail.find((one) => one.key === item.id);
    if (was) {
      if (was.words === words && was.busy === busy && was.size === size) return;
      was.words = words;
      was.busy = busy;
      was.size = size;
    } else {
      const now = performance.now();
      turn.trail.push({
        key: item.id,
        step,
        words,
        busy,
        size,
        place: SPREAD[turn.steps % PLACES],
        at: now,
      });
      if (turn.trail.length > PLACES) turn.trail.shift();
      turn.steps += 1;
      turn.rings.push({ at: now, step });
      if (turn.rings.length > 8) turn.rings.shift();
    }
    turn.stale = true;
  };
  /** The turn's steps stood round the ring: a place each, its cells as many as it was long. */
  const standTurn = () => {
    const before = new Map(stood.flatMap((warp) => warp.agents.map((agent) => [agent.id, agent])));
    const newest = turn.trail[turn.trail.length - 1];
    const places: Warp[] = Array.from({ length: PLACES }, (_, at) => ({
      key: `place-${at}`,
      name: '',
      color: ink.text,
      agents: [],
      angle: 0,
      x: 0,
      z: 0,
      pulse: -1e9,
    }));
    for (const one of turn.trail) {
      const warp = places[one.place];
      const state: State = one.busy ? 'run' : 'done';
      warp.name = one.words;
      warp.color = one.step === 'tool' ? ink.warn : one.step === 'thought' ? ink.text : ink.ok;
      warp.pulse = one.at;
      warp.agents = Array.from({ length: one.size }, (_, nth) => {
        const id = `${one.key}#${nth}`;
        const was = before.get(id);
        return {
          id,
          state,
          selected: one === newest && nth === 0,
          chief: false,
          q: 0,
          r: 0,
          pulse: was?.pulse ?? one.at,
          // A cell that is new, or whose tool has just answered, lights the cells round it.
          changed: was?.state === state ? was.changed : performance.now(),
          phase: was?.phase ?? Math.random(),
        };
      });
    }
    return stand(places);
  };
  // This machine's agents report in rows, an item row for each step, and in the frames of what
  // they are writing; a linked host's agents report in events.
  const heard = [
    listen<Batch>('river-pilot-rows', ({ payload }) => {
      const stepped = new Set<string>();
      for (const entry of payload.entries) {
        if (entry.tbl !== 'items' || !entry.thread) continue;
        stepped.add(entry.thread);
        // An item's row holds the item as its body.
        if (entry.thread === turn.id) note(entry.row?.body as Item | undefined);
      }
      for (const id of stepped) report(id);
    }),
    listen<{ threadId: string; item?: Item }>('river-pilot-live', ({ payload }) => {
      report(payload.threadId);
      note(payload.item);
    }),
    listen<RuntimeEvent>('river-pilot-event', ({ payload }) => {
      if (payload.kind === 'item' || payload.kind === 'call' || payload.kind === 'command')
        report(payload.threadId);
      if (payload.threadId !== turn.id) return;
      note(payload.item);
      for (const item of payload.items ?? []) note(item);
    }),
  ];

  /** Where the display is, and what of the pane it must stay clear of. */
  /**
   * The thread pane the display is of: the focused one of a split, or the only one. Its text, its
   * message box, its prompt and its reply are that pane's own, never another's beside it. A
   * page in the conversation's place (the inbox, history, pull requests) has no such pane, and
   * so no display to turn to.
   */
  const ownPane = () => {
    const main = document.querySelector('main.conversation');
    return (
      main?.querySelector<HTMLElement>('.thread-pane[data-focused]') ??
      main?.querySelector<HTMLElement>('.thread-pane') ??
      undefined
    );
  };
  const place = () => {
    const main = document.querySelector('main.conversation');
    const pane = main?.getBoundingClientRect();
    if (!main || !pane || pane.width < 240 || pane.height < 200) return undefined;
    // Under a workspace tab in its place the chat is still there, and takes nothing: its display
    // is not to be seen over what covers it.
    if (main.hasAttribute('inert')) return undefined;
    const thread = ownPane();
    const own = thread ?? main;
    // The Overview has a picture of the fleet of its own: two at once is one too many.
    if (document.querySelector('.status-board.overview')) return undefined;
    const read = own
      .querySelector('.messages-content, .thread-starters, .destination-header')
      ?.closest<HTMLElement>('.messages-content, .thread-starters, section');
    // Where a thread's text lies is taken from the layout, not from where it is drawn: turned to
    // the display it is drawn small in a corner (sortie.css), and its pane may since have been
    // moved or resized.
    const sides = thread?.getBoundingClientRect();
    const laid = thread && read ? laidOut(read, thread) : undefined;
    const text =
      sides && laid
        ? new DOMRect(sides.left + laid.left, sides.top + laid.top, laid.width, laid.height)
        : read?.getBoundingClientRect();
    // The tab strip lies over the pane's top: what is drawn in a corner starts under it.
    const strip = document.querySelector('.workspace-header')?.getBoundingClientRect();
    const under =
      strip && strip.left < pane.right && strip.right > pane.left && strip.top <= pane.top + 4
        ? Math.max(0, strip.bottom - pane.top)
        : 0;
    // The message box stands on the pane's foot; the figure keeps above it.
    const input = own.querySelector('.conversation-dock .composer')?.getBoundingClientRect();
    const dock = own.querySelector('.conversation-dock')?.getBoundingClientRect();
    const over = dock && dock.height > 0 ? Math.max(0, pane.bottom - dock.top) : 0;
    // What is set small when the display is turned to is the pane's transcript, which a split
    // starts under the pane's own header: where it lies as laid out, whatever is done to it since.
    const scroll = thread?.querySelector<HTMLElement>('.transcript-scroll');
    const transcript =
      sides && scroll
        ? {
            left: sides.left - pane.left + scroll.offsetLeft,
            top: sides.top - pane.top + scroll.offsetTop,
            width: scroll.offsetWidth,
            height: scroll.offsetHeight,
          }
        : undefined;
    return { pane, text, under, over, input, own: sides, transcript };
  };

  const draw = (now: number) => {
    // The thread that is open, as the list shows it. The chief's own thread is the fleet's.
    // In a split it is the focused pane's thread, which the list marks no row for.
    const paned = ownPane()?.dataset.paneThread;
    const open =
      (paned ? agents.get(paned) : undefined) ??
      [...agents.values()].find((agent) => agent.selected);
    const openId = paned ?? open?.id ?? '';
    const chiefOpen = open?.chief === true;
    // The open thread's turn, in every version: it is up while that thread's own turn runs, not
    // while it only waits on those it handed work to.
    // A split pane's thread has no row of its own in the list to say so: its state is the
    // thread's own.
    const atWork = ((paned ? stateOfThread(paned) : undefined) ?? open?.state) === 'run';
    const watched = sortieWatching();
    // Whether the display has just been turned to: what is there already is shown whole.
    const entered = watched && !wasWatched;
    if (watched !== wasWatched) {
      turnedAt = now;
      // The chat comes back as the display's words came: not at once (sortie.css).
      window.clearTimeout(back);
      if (watched) delete root.dataset.sortieBack;
      else {
        root.dataset.sortieBack = '';
        back = window.setTimeout(() => delete root.dataset.sortieBack, FADE_MS + 80);
      }
    }
    wasWatched = watched;
    const fadeTo = watched ? 1 : 0;
    if (still.matches) turnedTo = fadeTo;
    else if (turnedTo !== fadeTo) {
      const by = Math.max(0, now - turnedAt) / FADE_MS;
      turnedTo = watched ? Math.min(1, turnedTo + by) : Math.max(0, turnedTo - by);
      turnedAt = now;
      // Every frame of the crossing is drawn, not only the timer's beats.
      if (turnedTo !== fadeTo) redraw();
    }
    if (!watched) watchedThread = undefined;
    else if (watchedThread === undefined) watchedThread = openId;
    else if (watchedThread !== openId) {
      // Another thread, or the other pane of a split.
      setWatch(false);
      return;
    }
    if (atWork && (!turn.up || turn.id !== openId)) {
      turn.up = true;
      turn.id = openId;
      turn.steps = 0;
      turn.trail.length = 0;
      turn.stale = true;
      turn.rings.length = 0;
    } else if (!atWork) turn.up = false;
    // A new prompt in the open thread is what the figure is drawn out from again, and one sent
    // into a turn under way starts the figure again: what grows from here on is what answers it.
    // A prompt first seen, as a thread is opened, is no news.
    const prompts = ownPane()?.querySelectorAll('.messages-content > .message.user .bubble') ?? [];
    const prompt: Element | undefined = prompts[prompts.length - 1];
    if (seenIn !== openId) {
      seenIn = openId;
      seenPrompt = prompt;
      grownFrom = undefined;
    } else if (prompt !== seenPrompt) {
      seenPrompt = prompt;
      if (prompt) {
        grownFrom = 'wait';
        if (turn.up) {
          turn.steps = 0;
          turn.trail.length = 0;
          turn.stale = true;
          turn.rings.length = 0;
        }
      }
    }
    // In the display the lines wait until the prompt is written out; in the chat they start now.
    if (grownFrom === 'wait' && !watched) grownFrom = now;
    // The figure stays the open thread's turn after the turn ends, as it left it; a turn of some
    // other thread's is not this one's, and is let go.
    if (!turn.up && turn.id !== openId) {
      turn.id = openId;
      turn.steps = 0;
      turn.trail.length = 0;
      turn.stale = true;
      turn.rings.length = 0;
    }
    const where = place();
    if (!where) {
      // No conversation is in sight (the Overview, a page): there is no display to turn to.
      if (watched) setWatch(false);
      canvas.style.display = 'none';
      noWords();
      noPeek();
      return;
    }
    const { pane, under, over, input } = where;
    // A page in the conversation's place has no thread to turn the display to.
    if (!where.own && watched) {
      setWatch(false);
      return;
    }
    const text = where.text;
    const width = Math.round(pane.width);
    const height = Math.round(pane.height);
    const foot = height - over;
    canvas.style.display = '';
    canvas.style.left = `${pane.left}px`;
    canvas.style.top = `${pane.top}px`;
    canvas.style.width = `${width}px`;
    canvas.style.height = `${height}px`;
    if (
      canvas.width !== Math.round(width * scale) ||
      canvas.height !== Math.round(height * scale)
    ) {
      canvas.width = Math.round(width * scale);
      canvas.height = Math.round(height * scale);
    }
    ctx.setTransform(scale, 0, 0, scale, 0, 0);
    ctx.clearRect(0, 0, width, height);
    const dark = root.dataset.theme === 'dark';
    const moving = !still.matches;
    // The figure steps: time moves one beat at a go, and each step has its own chances.
    const step = moving ? Math.floor((now - started) / FRAME_MS) : 0;
    const t = step * FRAME_MS;

    const count = { run: 0, relay: 0, hold: 0, fault: 0, done: 0, idle: 0 };
    for (const agent of agents.values()) count[agent.state]++;
    const total = agents.size;
    const inFlight = count.run + count.relay;

    // What the figure stands: the open thread's turn, a place to a step.
    if (turn.stale) {
      stood = standTurn();
      turn.stale = false;
    }
    const shown = stood;
    /** The turn's latest step, whose cell its line and its rings start from. */
    const newest = shown.flatMap((warp) => warp.agents).find((agent) => agent.selected);

    // The floor reaches a little past the outermost warp.
    const reach = Math.max(8, Math.ceil(shown.length * 1.25));
    const span = (reach + 6) * CELL * 1.5;
    const ringHeight = span * 0.5;
    const yaw = (t / TURN_MS) * Math.PI * 2 + 0.5 + turned;
    spinReach = Math.max(120, width * 0.25);
    const pitch = 0.44;
    const cosY = Math.cos(yaw);
    const sinY = Math.sin(yaw);
    const cosP = Math.cos(pitch);
    const sinP = Math.sin(pitch);
    const depth = span * 2.5;
    // Where the figure stands: over the whole pane.
    const standTop = under;
    // Watched, it leaves room over the ring for its lifted middle and the prompt beside that.
    const figureScale = PANE_FIGURE;
    // The message box lets the figure show through only while no text is under it: scrolled back,
    // the text runs beneath the box, which is then solid again (sortie.css).
    if (watched || !where.text || where.text.bottom - pane.top <= foot + 2)
      root.dataset.sortieUnder = '';
    else delete root.dataset.sortieUnder;
    const focal =
      (Math.min(width, (foot - standTop) * 1.7) * figureScale * 1.08 * depth) / (2 * span);
    const cx = width / 2;
    // It stands a little lower than the message box's head, its floor running under the box
    // and off the pane's foot.
    const cy = foot + FLOOR_UNDER - (foot - standTop) * 0.38 * figureScale;
    const project = (x: number, y: number, z: number): Point | undefined => {
      const x1 = x * cosY - z * sinY;
      const z1 = x * sinY + z * cosY;
      const y2 = y * cosP + z1 * sinP;
      const z2 = -y * sinP + z1 * cosP + depth;
      if (z2 < depth * 0.2) return undefined;
      const k = focal / z2;
      return [cx + x1 * k, cy - y2 * k, k];
    };
    /** A stroke with a soft edge: wide and faint under thin and bright. The light it bleeds is laid on later. */
    const lit = (color: string, alpha: number, thin = 1) => {
      ctx.strokeStyle = color;
      if (dark) {
        ctx.globalAlpha = alpha * 0.2;
        ctx.lineWidth = thin * 4;
        ctx.stroke();
      }
      ctx.globalAlpha = alpha;
      ctx.lineWidth = thin;
      ctx.stroke();
      ctx.globalAlpha = 1;
    };
    const line = (a?: Point, b?: Point) => {
      if (!a || !b) return;
      ctx.moveTo(a[0], a[1]);
      ctx.lineTo(b[0], b[1]);
    };
    // Watched, the lines are drawn out from the prompt's point after the prompt is written: first
    // those from it to the ring, then the ring round, then what falls from the ring to the floor.
    const grown =
      !moving || grownFrom === undefined
        ? 1
        : grownFrom === 'wait'
          ? 0
          : Math.min(1, (now - grownFrom) / GROW_MS);
    const stage = (from: number, to: number) =>
      Math.max(0, Math.min(1, (grown - from) / (to - from)));
    const [spokes, round, fall] = [stage(0, 0.35), stage(0.3, 0.7), stage(0.62, 1)];
    /** As much of a line, from its start, as has been drawn. */
    const part = (a: Point | undefined, b: Point | undefined, much: number) => {
      if (!a || !b || much <= 0) return;
      const far = Math.min(1, much);
      ctx.moveTo(a[0], a[1]);
      ctx.lineTo(a[0] + (b[0] - a[0]) * far, a[1] + (b[1] - a[1]) * far);
    };
    /** A cell's six corners on the floor, as the eye sees them. */
    const hexagon = (x: number, z: number, size: number) => {
      const corners: (Point | undefined)[] = [];
      for (let corner = 0; corner < 6; corner++) {
        const angle = (Math.PI / 3) * corner + Math.PI / 6;
        corners.push(project(x + Math.cos(angle) * size, 0, z + Math.sin(angle) * size));
      }
      return corners;
    };
    const trace = (corners: (Point | undefined)[]) => {
      if (corners.some((corner) => !corner)) return false;
      corners.forEach((corner, at) => {
        if (at === 0) ctx.moveTo(corner![0], corner![1]);
        else ctx.lineTo(corner![0], corner![1]);
      });
      ctx.closePath();
      return true;
    };

    // How words are set, for everything drawn from here on.
    const spaced = ctx as CanvasRenderingContext2D & { letterSpacing?: string };
    if ('letterSpacing' in spaced) spaced.letterSpacing = '1px';
    ctx.textBaseline = 'middle';

    // The floor: three sides of every cell, so no side is drawn twice, fainter the farther out.
    // Its cells are worked out once for a fleet's size.
    if (floor.span !== span) {
      floor.span = span;
      floor.cells.length = 0;
      const reachCells = Math.ceil(span / (CELL * 1.5));
      for (let r = -reachCells; r <= reachCells; r++)
        for (let q = -reachCells - Math.min(0, r); q <= reachCells - Math.max(0, r); q++) {
          const [x, z] = cellAt(q, r);
          const out = Math.hypot(x, z) / span;
          if (out < 1.01) floor.cells.push(x, z, out);
        }
    }
    // The floor is swept by the open thread's steps, from the latest one's cell.
    const rings = [new Path2D(), new Path2D(), new Path2D()];
    const [openX, openZ] = newest ? cellAt(newest.q, newest.r) : [0, 0];
    const stepped = turn.rings.filter((ring) => now - ring.at < RING_MS && now >= ring.at);
    const steps: Record<Step, Path2D> | undefined =
      stepped.length > 0
        ? { thought: new Path2D(), tool: new Path2D(), word: new Path2D() }
        : undefined;
    const sx = [0, 0, 0, 0, 0, 0];
    const sy = [0, 0, 0, 0, 0, 0];
    for (let at = 0; at < floor.cells.length; at += 3) {
      const x = floor.cells[at];
      const z = floor.cells[at + 1];
      const out = floor.cells[at + 2];
      // The step whose ring is on this cell, if one is.
      let on: Step | undefined;
      if (steps) {
        const from = Math.hypot(x - openX, z - openZ) / span;
        for (const ring of stepped)
          if (Math.abs(from - ((now - ring.at) / RING_MS) * 1.6) <= 0.04) on = ring.step;
      }
      // Four corners draw three sides; a cell a ring is on draws all six.
      const sides = on ? 6 : 4;
      let seen = true;
      for (let corner = 0; corner < sides; corner++) {
        const x0 = x + CORNER_X[corner];
        const z0 = z + CORNER_Z[corner];
        const x1 = x0 * cosY - z0 * sinY;
        const z1 = x0 * sinY + z0 * cosY;
        const z2 = z1 * cosP + depth;
        if (z2 < depth * 0.2) {
          seen = false;
          break;
        }
        const k = focal / z2;
        sx[corner] = cx + x1 * k;
        sy[corner] = cy - z1 * sinP * k;
      }
      if (!seen) continue;
      const path = rings[out < 0.45 ? 0 : out < 0.75 ? 1 : 2];
      path.moveTo(sx[0], sy[0]);
      path.lineTo(sx[1], sy[1]);
      path.lineTo(sx[2], sy[2]);
      path.lineTo(sx[3], sy[3]);
      if (on && steps) {
        const lit2 = steps[on];
        lit2.moveTo(sx[0], sy[0]);
        for (let corner = 1; corner < 6; corner++) lit2.lineTo(sx[corner], sy[corner]);
        lit2.closePath();
      }
    }
    const strokePath = (path: Path2D, color: string, alpha: number, thin: number) => {
      ctx.strokeStyle = color;
      if (dark) {
        ctx.globalAlpha = alpha * 0.2;
        ctx.lineWidth = thin * 4;
        ctx.stroke(path);
      }
      ctx.globalAlpha = alpha;
      ctx.lineWidth = thin;
      ctx.stroke(path);
      ctx.globalAlpha = 1;
    };
    [0.34, 0.2, 0.1].forEach((alpha, ring) =>
      strokePath(rings[ring], ink.ok, alpha * (dark ? 1 : 0.8), 0.75),
    );
    if (steps) {
      strokePath(steps.word, ink.ok, 0.8, 1.25);
      strokePath(steps.tool, ink.warn, 0.85, 1.25);
      strokePath(steps.thought, ink.text, 0.8, 1.25);
    }

    // The ring, a corner to a warp, and each warp's line down to its relay.
    // Watched, it is wider: nearer over the cells its lines fall to, with less bare air round it.
    const ringSpan = span * WATCH_RING;
    const corners = shown.map((warp) =>
      project(Math.cos(warp.angle) * ringSpan, ringHeight, Math.sin(warp.angle) * ringSpan),
    );
    const relays = shown.map((warp) => project(warp.x * 0.82, ringHeight * 0.46, warp.z * 0.82));
    if (corners.length > 1) {
      ctx.beginPath();
      corners.forEach((corner, at) =>
        part(corner, corners[(at + 1) % corners.length], round * corners.length - at),
      );
      lit(ink.text, 0.9, 1.25);
      // A second ring inside the first turns the other way, in dashes.
      ctx.beginPath();
      const dashes = 36;
      for (let dash = 0; dash < dashes * round; dash += 2) {
        const a0 = (dash / dashes) * Math.PI * 2 - yaw * 2.5;
        const a1 = ((dash + 1) / dashes) * Math.PI * 2 - yaw * 2.5;
        line(
          project(Math.cos(a0) * ringSpan * 0.55, ringHeight, Math.sin(a0) * ringSpan * 0.55),
          project(Math.cos(a1) * ringSpan * 0.55, ringHeight, Math.sin(a1) * ringSpan * 0.55),
        );
      }
      lit(ink.accent, 0.8, 1);
    }
    // Watched, the middle is lifted over the ring, a peak the lines fall away from, so the prompt
    // written beside it stands clear of them.
    const middle = project(0, ringHeight * HUB_RISE, 0);

    // Lines: every agent to its relay, dim; those at work, brighter.
    shown.forEach((warp, at) => {
      // A place no step has taken yet is a bare corner of the ring.
      if (warp.agents.length === 0) return;
      const relay = relays[at];
      ctx.beginPath();
      part(corners[at], relay, fall);
      part(middle, corners[at], spokes);
      lit(warp.color, 0.75, 1.25);
      for (const [states, alpha] of [
        [['idle', 'done'], 0.16],
        [['relay'], 0.4],
        [['hold'], 0.9],
        [['fault'], 0.7],
      ] as const) {
        ctx.beginPath();
        for (const agent of warp.agents) {
          if (!(states as readonly State[]).includes(agent.state)) continue;
          const [x, z] = cellAt(agent.q, agent.r);
          part(relay, project(x, 0, z), stage(0.8, 1));
        }
        lit(
          states[0] === 'hold' ? ink.hold : states[0] === 'fault' ? ink.error : warp.color,
          alpha,
          1,
        );
      }
      const working = warp.agents.filter((agent) => agent.state === 'run');
      working.forEach((agent) => {
        const [x, z] = cellAt(agent.q, agent.r);
        ctx.beginPath();
        part(relay, project(x, 0, z), stage(0.8, 1));
        lit(ink.warn, 0.8, 1);
      });
    });

    // The latest step's own line, from the ring's middle to its cell: bright as it lands.
    if (newest) {
      ctx.beginPath();
      part(middle, project(openX, 0, openZ), fall);
      const landing = now - newest.pulse < 400;
      lit(ink.text, landing ? 0.95 : 0.4, landing ? 2 : 1.25);
    }

    // Agents: a cell each, filled by its state. What just changed lights the cells round it for a moment.
    // (Watched, once the lines have reached the floor.)
    for (const warp of grown >= 0.8 ? shown : [])
      for (const agent of warp.agents) {
        const [x, z] = cellAt(agent.q, agent.r);
        const boil = moving ? 0.78 + 0.22 * chance(step * 0.61 + agent.phase * 300) : 0.9;
        // A step's cells are its own colour, burning while its tool has yet to answer.
        const color = warp.color;
        const fill = agent.state === 'run' ? 0.75 * boil : 0.42;
        const since = now - agent.changed;
        if (moving && since >= 0 && since < 900) {
          // A launch or a landing spreads: more of the cells round it each step, then none.
          const share = since / 900;
          ctx.beginPath();
          let drawn = false;
          SPIRAL.slice(1, 19).forEach(([dq, dr], nth) => {
            if (chance(step * 2.3 + nth * 17 + agent.phase * 50) > 0.75 - share * 0.5) return;
            const [nx, nz] = cellAt(agent.q + dq, agent.r + dr);
            if (trace(hexagon(nx, nz, CELL * 0.82))) drawn = true;
          });
          if (drawn) {
            ctx.globalAlpha = 0.5 * (1 - share);
            ctx.fillStyle = color;
            ctx.fill();
            ctx.globalAlpha = 1;
          }
        }
        ctx.beginPath();
        if (!trace(hexagon(x, z, CELL * 0.82))) continue;
        // A report shows on the cell too: for two steps it is white.
        const fresh = moving && now - agent.pulse < FRAME_MS * 2;
        ctx.globalAlpha = fresh ? 0.95 : fill;
        ctx.fillStyle = fresh ? ink.text : color;
        ctx.fill();
        lit(color, 1, agent.selected ? 2 : 1);
        if (agent.selected) {
          ctx.beginPath();
          if (trace(hexagon(x, z, CELL * 1.25))) lit(ink.text, 0.9, 1.25);
        }
      }

    // Reports: a mark climbing from an agent to its relay and on to the ring.
    if (moving && grown >= 1)
      shown.forEach((warp, at) => {
        const relay = relays[at];
        const corner = corners[at];
        if (!relay || !corner) return;
        for (const agent of warp.agents) {
          // An agent at work reports now and then even where the host says nothing of its steps.
          const idle = 2600 + agent.phase * 2400;
          const since =
            agent.state === 'run'
              ? Math.min(now - agent.pulse, (t + agent.phase * idle) % idle)
              : now - agent.pulse;
          if (since < 0 || since > 900) continue;
          const [x, z] = cellAt(agent.q, agent.r);
          const base = project(x, 0, z);
          if (!base) continue;
          const along = since / 900;
          const [from, to, share] =
            along < 0.6 ? [base, relay, along / 0.6] : [relay, corner, (along - 0.6) / 0.4];
          const px = from[0] + (to[0] - from[0]) * share;
          const py = from[1] + (to[1] - from[1]) * share;
          ctx.fillStyle = ink.text;
          ctx.globalAlpha = dark ? 0.35 : 0.2;
          ctx.fillRect(px - 5, py - 5, 10, 10);
          ctx.globalAlpha = 1;
          ctx.fillRect(px - 2, py - 2, 4, 4);
        }
      });

    // Each step's words at its relay.
    const face = (size: number) => `700 ${size}px ${LABEL_FACE}`;
    // A step's words give way to a later step's: the latest is set first, and each one after
    // moves down a line at a time until it is clear of those set, or is left out.
    const set: [left: number, top: number, right: number, bottom: number][] = [];
    const order = shown.map((_, at) => at);
    order.sort((a, b) => shown[b].pulse - shown[a].pulse);
    // The steps' words are the display's: over the chat the figure is lines alone.
    (watched && grown >= 1 ? order : []).forEach((at) => {
      const warp = shown[at];
      const relay = relays[at];
      if (!relay) return;
      // The ring's corners and the relays are small cells of the step's own colour.
      const dot = warp.color;
      const taken = warp.agents.length > 0;
      const corner = corners[at];
      if (corner && (!moving || !taken || chance(step * 0.5 + at * 3.3) > 0.25)) {
        // A corner of the ring is a small lit cell of its own, blinking out of step with the rest.
        ctx.beginPath();
        for (let side = 0; side < 6; side++) {
          const angle = (Math.PI / 3) * side;
          const px = corner[0] + Math.cos(angle) * 5;
          const py = corner[1] + Math.sin(angle) * 3;
          if (side === 0) ctx.moveTo(px, py);
          else ctx.lineTo(px, py);
        }
        ctx.closePath();
        lit(dot, taken ? 1 : 0.3, 1.25);
      }
      if (!taken) return;
      // A step is named with its own words while the turn runs. Once it has ended and its reply
      // is written at the display's foot, the steps' words give the reply the pane.
      const words = turn.up || replied.hidden ? warp.name.toUpperCase() : '';
      const points = Math.max(10.5, Math.min(12, 11 * relay[2] * 1.3));
      ctx.font = face(points);
      const level = relay[1] - 8;
      if (words) {
        ctx.fillStyle = warp.color;
        ctx.globalAlpha = !warp.agents[0].selected ? 0.8 : 0.95;
        ctx.textAlign = 'left';
        // A step's words run to a few short lines under one another, broken between words.
        const lines: string[] = [];
        for (const word of words.split(' ')) {
          const last = lines[lines.length - 1];
          if (last !== undefined && `${last} ${word}`.length <= STEP_LINE)
            lines[lines.length - 1] = `${last} ${word}`;
          else lines.push(word);
        }
        if (lines.length > STEP_LINES) {
          lines.length = STEP_LINES;
          lines[STEP_LINES - 1] = `${lines[STEP_LINES - 1].replace(/…$/, '')}…`;
        }
        // The latest step's words are set first and whole; an earlier step's give way to them,
        // down to one line, and are left out where even that would run over words already set.
        const boxOf = (count: number) => {
          const wide = Math.max(...lines.slice(0, count).map((one) => ctx.measureText(one).width));
          const left = relay[0] + 8;
          return [left, level - 8, left + wide, level - 8 + count * points * 1.3] as const;
        };
        const clear2 = ([l, t, r, b]: readonly [number, number, number, number]) =>
          !set.some(([sl, st, sr, sb]) => l < sr + 6 && r > sl - 6 && t < sb + 2 && b > st - 2);
        let count = lines.length;
        while (count > 0 && !clear2(boxOf(count))) count--;
        if (count > 0) {
          if (count < lines.length) lines[count - 1] = `${lines[count - 1].replace(/…$/, '')}…`;
          set.push([...boxOf(count)]);
          lines
            .slice(0, count)
            .forEach((one, nth) => ctx.fillText(one, relay[0] + 8, level + nth * points * 1.3));
        }
        ctx.textAlign = 'left';
        ctx.globalAlpha = 1;
      }
      // The relay itself is a small cell.
      ctx.beginPath();
      for (let side = 0; side < 6; side++) {
        const angle = (Math.PI / 3) * side;
        const px = relay[0] + Math.cos(angle) * 5;
        const py = relay[1] + Math.sin(angle) * 3.4;
        if (side === 0) ctx.moveTo(px, py);
        else ctx.lineTo(px, py);
      }
      ctx.closePath();
      ctx.globalAlpha = 0.35;
      ctx.fillStyle = dot;
      ctx.fill();
      lit(dot, 1, 1.25);
    });

    // The small picture is taken from the figure while it is whole, before it is made faint.
    // It heads the readouts at the pane's right.
    const sides = where.own
      ? {
          left: Math.max(0, where.own.left - pane.left),
          right: Math.min(width, where.own.right - pane.left),
        }
      : undefined;
    // They stand under the tab strip, and under a split pane's own header.
    const head = Math.max(under, where.transcript?.top ?? 0);
    const peekBox =
      smallCtx && sides
        ? peekPlace(sides, text ? text.right - pane.left : undefined, head + 14, foot)
        : undefined;
    const peeking = peekBox !== undefined;
    const peekWide = peekBox?.wide ?? 0;
    const peekTall = peekBox?.tall ?? 0;
    const peekTop = peekBox?.top ?? 0;
    const peekLeft = peekBox?.left ?? 0;
    if (peeking && smallCtx) {
      if (small.width !== Math.round(peekWide * scale)) {
        small.width = Math.round(peekWide * scale);
        small.height = Math.round(peekTall * scale);
      }
      const tall = foot - standTop;
      // All of the figure, as large as the box holds, standing on the box's foot.
      const fit = Math.min(peekWide / width, peekTall / Math.max(tall, 1));
      smallCtx.setTransform(1, 0, 0, 1, 0, 0);
      smallCtx.clearRect(0, 0, small.width, small.height);
      smallCtx.drawImage(
        canvas,
        0,
        standTop * scale,
        width * scale,
        tall * scale,
        ((peekWide - width * fit) / 2) * scale,
        (peekTall - tall * fit) * scale,
        width * fit * scale,
        tall * fit * scale,
      );
    }
    if (turnedTo < 1) {
      // The figure is the ground of the pane, the text's too, so all of it is faint: some of
      // what is drawn is taken away again, and no colour is laid over the column that is read.
      ctx.globalCompositeOperation = 'destination-out';
      ctx.globalAlpha = (1 - (dark ? FULL_FIGURE_DARK : FULL_FIGURE_LIGHT)) * (1 - turnedTo);
      ctx.fillStyle = '#000';
      ctx.fillRect(0, 0, width, height);
      // Under the column that is read it is fainter still, and comes back slowly to either side,
      // so there is no edge to see.
      if (text && text.width > 0) {
        const left = text.left - pane.left - FULL_TEXT_FEATHER;
        const right = text.right - pane.left + FULL_TEXT_FEATHER;
        const edge = Math.min(0.5, (FULL_TEXT_FEATHER * 1.5) / Math.max(right - left, 1));
        const mask = ctx.createLinearGradient(left, 0, right, 0);
        mask.addColorStop(0, 'rgba(0, 0, 0, 0)');
        mask.addColorStop(edge, '#000');
        mask.addColorStop(1 - edge, '#000');
        mask.addColorStop(1, 'rgba(0, 0, 0, 0)');
        ctx.globalAlpha = FULL_TEXT_MASK * (1 - turnedTo);
        ctx.fillStyle = mask;
        ctx.fillRect(left, 0, right - left, height);
      }
      ctx.globalAlpha = 1;
      ctx.globalCompositeOperation = 'source-over';
    }

    // The small picture, at the head of the right margin, lit while the text is out of its way.
    if (peeking) {
      ctx.beginPath();
      ctx.roundRect(peekLeft, peekTop, peekWide, peekTall, 5);
      ctx.fillStyle = ink.canvas;
      ctx.globalAlpha = 0.85;
      ctx.fill();
      ctx.globalAlpha = 1;
      // Watched, what is small is the text instead: the column that is read, its foot, set in
      // the box by the stylesheet from what is said here.
      if (!watched) ctx.drawImage(small, peekLeft, peekTop, peekWide, peekTall);
      const small1 =
        watched && peekBox && where.transcript && text && text.width > 0
          ? chatSmall(
              peekBox,
              where.transcript,
              { left: text.left - pane.left, width: text.width },
              foot,
            )
          : undefined;
      if (small1) {
        root.style.setProperty('--sortie-chat-k', String(small1.k));
        root.style.setProperty('--sortie-chat-x', `${small1.x}px`);
        root.style.setProperty('--sortie-chat-y', `${small1.y}px`);
        root.style.setProperty(
          '--sortie-chat-clip',
          small1.clip.map((side) => `${side}px`).join(' '),
        );
        root.dataset.sortieChat = '';
      } else noChat();
      ctx.beginPath();
      ctx.roundRect(peekLeft, peekTop, peekWide, peekTall, 5);
      lit(watched ? ink.accent : ink.ok, 1, watched ? 2 : 1.5);
      ctx.font = face(9);
      ctx.fillStyle = watched ? ink.accent : ink.ok;
      ctx.fillText(watched ? 'CHAT · ESC' : 'DISPLAY', peekLeft + 8, peekTop + 12);
      delete root.dataset.sortieEye;
      peek.style.left = `${pane.left + peekLeft}px`;
      peek.style.top = `${pane.top + peekTop}px`;
      peek.style.width = `${peekWide}px`;
      peek.style.height = `${peekTall}px`;
      if (peek.hidden) {
        peek.hidden = false;
        root.dataset.sortiePeek = '';
      }
      if (peek.getAttribute('aria-pressed') !== String(watched)) {
        peek.setAttribute('aria-pressed', String(watched));
        peek.title = watched ? 'Bring the text back (Esc)' : 'Hide the text and watch the display';
      }
    } else {
      noPeek();
      noChat();
      // The display is up with no room for its picture: the eye in the title bar stands in.
      if (where.own) root.dataset.sortieEye = '';
    }

    // Watched, the thread is still said: its prompt at the head of the display, as the chat sets
    // it, and its latest reply at the foot, over the message box, in the display's own letters.
    if (watched && text && text.width > 0) {
      const thread = ownPane()?.querySelector('.messages-content');
      // Both keep to the message box's own edges, wherever the window puts it.
      const along = input ? [input.left, input.width] : [text.left, text.width];
      if (prompt) {
        const said = prompt.textContent ?? '';
        if (prompt !== askedOf || said !== askedText) {
          // Written out when it is new; there already as the display is turned to, it is whole.
          const there = entered;
          askedTyped.set(prompt.cloneNode(true), now, prompt === askedOf);
          if (there) askedTyped.step(now, true);
          askedOf = prompt;
          askedText = said;
        }
        askedTyped.step(now, !moving);
        if (grownFrom === 'wait' && askedTyped.done()) grownFrom = now;
        // The prompt is what the figure grows from: it is written beside the middle of the ring,
        // where the figure's lines meet, its last line level with that point, which is marked
        // in the prompt's own colour. Where that point is not over the thread's own pane (the other
        // pane of a split), or there is no room beside it there, the prompt heads its pane.
        const hub = middle;
        const beside =
          hub && sides
            ? promptBeside(hub[0], sides, peeking ? peekLeft : sides.right, along[1] * 0.6)
            : undefined;
        if (hub && beside !== undefined) {
          ctx.beginPath();
          ctx.arc(hub[0], hub[1], 4, 0, Math.PI * 2);
          ctx.fillStyle = ink.asked;
          ctx.fill();
          ctx.beginPath();
          ctx.arc(hub[0], hub[1], 8, 0, Math.PI * 2);
          lit(ink.asked, 0.9, 1.25);
          const room = Math.max(0, Math.min((foot - under) * 0.3, hub[1] + 11 - under - 8));
          asked.style.left = `${pane.left + hub[0] + 16}px`;
          asked.style.top = `${pane.top + hub[1] + 11 - room}px`;
          asked.style.width = `${beside}px`;
          asked.style.height = `${room}px`;
          asked.style.maxHeight = '';
          asked.dataset.rooted = '';
        } else {
          asked.style.left = `${along[0]}px`;
          asked.style.top = `${pane.top + head + 14}px`;
          asked.style.width = `${along[1]}px`;
          asked.style.height = '';
          asked.style.maxHeight = `${Math.max(0, (foot - under) * 0.3)}px`;
          delete asked.dataset.rooted;
        }
        asked.hidden = false;
      } else noAsked();
      const replies = thread?.querySelectorAll(
        ':scope > .message:not(.user, .peer, .trace, .error, .recovery)',
      );
      // Its words, not the time and the buttons under them, set as the reply sets them: a copy
      // of what the chat drew, in the display's own letters and colour (sortie.css), its end
      // on the message box.
      const last = replies?.[replies.length - 1];
      // A reply from before the prompt is not its answer: the foot waits for one that is.
      const answers =
        last !== undefined &&
        (!prompt ||
          (prompt.compareDocumentPosition(last) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0);
      const words = (answers && last?.querySelector('.markdown')) || undefined;
      const latest = words?.textContent ?? '';
      if (words && latest) {
        const shape = shapeOf(words);
        // The copy is taken again when the reply's words change, and when its parts do without
        // them: a link made of what was plain text moves what comes after it.
        if (words !== repliedOf || latest !== reply || shape !== replyShape) {
          replyShape = shape;
          repliedIn.className = last?.className ?? 'message';
          if (words !== repliedOf) replyAtEnd = true;
          const there = entered;
          repliedTyped.set(words.cloneNode(true), now, words === repliedOf);
          if (there) repliedTyped.step(now, true);
          repliedOf = words;
          reply = latest;
        }
        repliedTyped.step(now, !moving);
        const room = Math.max(0, (foot - under) * REPLY_ROOM);
        replied.style.left = `${along[0]}px`;
        replied.style.top = `${pane.top + foot - 12 - room}px`;
        replied.style.width = `${along[1]}px`;
        replied.style.height = `${room}px`;
        replied.hidden = false;
        if (replyAtEnd) {
          replied.scrollTop = replied.scrollHeight;
          if (replied.scrollTop > 0) replied.dataset.above = '';
          else delete replied.dataset.above;
        }
      } else noReply();
    } else noWords();

    // Label boxes, where the pane has room beside the text for them.
    const gutter = text ? Math.max(0, text.left - pane.left) : width / 2;
    const size = (lines: [string, number][]) => {
      let wide = 0;
      let tall = 14;
      for (const [words, points] of lines) {
        ctx.font = face(points);
        wide = Math.max(wide, ctx.measureText(words).width);
        tall += points * 1.15;
      }
      return [wide + 16, tall] as const;
    };
    const box = (
      x: number,
      y: number,
      lines: [string, number][],
      color: string,
      options: { filled?: boolean; right?: boolean } = {},
    ) => {
      const [wide, tall] = size(lines);
      const left = options.right ? x - wide : x;
      ctx.beginPath();
      ctx.roundRect(left, y, wide, tall, 5);
      ctx.fillStyle = options.filled ? color : ink.canvas;
      ctx.globalAlpha = options.filled ? 0.95 : 0.7;
      ctx.fill();
      ctx.globalAlpha = 1;
      lit(color, 1, 1.5);
      // A second line inside the first, as such a label is drawn.
      ctx.beginPath();
      ctx.roundRect(left + 3, y + 3, wide - 6, tall - 6, 3);
      lit(color, 0.35, 0.75);
      let at = y + 8;
      for (const [words, points] of lines) {
        ctx.font = face(points);
        ctx.fillStyle = options.filled ? ink.canvas : color;
        ctx.globalAlpha = 1;
        ctx.fillText(words, left + 8, at + points * 0.55);
        at += points * 1.15;
      }
      ctx.globalAlpha = 1;
      return tall;
    };
    const pad3 = (value: number) => String(value).padStart(3, '0');

    // A thread's own readouts stand beside it while it is at work; the fleet's, where they are shown.
    const watching = turn.up && open !== undefined;
    // The readouts keep clear of the message box.
    const stackFoot = input ? input.top - pane.top : foot;
    if (gutter >= 150 && fleet.length > 0 && (chiefOpen || watching)) {
      let y = under + 14;
      const latest = turn.trail[turn.trail.length - 1];
      /** The tool the turn is waiting on, if it is: the last one called that has not answered. */
      const waiting = [...turn.trail].reverse().find((one) => one.busy);
      // The Chief's own turn is in its conversation and its figure's standing, so it takes no box.
      if (watching && !chiefOpen)
        y +=
          8 +
          box(
            14,
            y,
            [
              [
                waiting
                  ? `RUNNING ${waiting.words.split(' · ')[0].toUpperCase().slice(0, 16)}`
                  : 'THINKING',
                15,
              ],
              // Under it, the step it is on, in that step's own words, as far as the margin has room.
              ...(latest
                ? ([
                    [
                      short(
                        (
                          waiting?.words.split(' · ').slice(1).join(' · ') || latest.words
                        ).toUpperCase(),
                        Math.max(8, Math.floor((gutter - 46) / 6.2)),
                      ),
                      9,
                    ],
                  ] as [string, number][])
                : []),
            ],
            ink.accent,
          );

      // A turn's own readouts stand alone, but on the chief's thread, where the fleet's load and
      // the Chief's figure stay up through its turn.
      if (!watching || chiefOpen) {
        // Each warp's load, under the Chief's figure: a column of segments, as many lit as the
        // share of its agents in flight.
        const load = () => {
          const columns = fleet.slice(0, Math.max(1, Math.floor((gutter - 44) / 11)));
          // Never narrower than its own name.
          const wide = Math.max(columns.length * 11 + 13, 46);
          ctx.beginPath();
          ctx.roundRect(14, y, wide, 98, 5);
          ctx.fillStyle = ink.canvas;
          ctx.globalAlpha = 0.7;
          ctx.fill();
          ctx.globalAlpha = 1;
          lit(ink.ok, 1, 1.5);
          ctx.font = face(9);
          ctx.fillStyle = ink.ok;
          ctx.fillText('LOAD', 22, y + 12);
          columns.forEach((warp, at) => {
            const up = warp.agents.filter(
              ({ state }) => state === 'run' || state === 'relay',
            ).length;
            const share = warp.agents.length > 0 ? up / warp.agents.length : 0;
            const full = up > 0 ? Math.max(1, Math.round(share * 10)) : 0;
            const hot = moving && now - warp.pulse < 220;
            for (let segment = 0; segment < 10; segment++) {
              const on = segment < full;
              // The topmost lit segment never settles.
              const top = segment === full - 1;
              ctx.globalAlpha = on
                ? hot
                  ? 1
                  : top && moving
                    ? 0.6 + 0.4 * chance(step * 0.9 + at)
                    : 0.85
                : 0.14;
              ctx.fillStyle = on && hot ? ink.text : warp.color;
              ctx.fillRect(22 + at * 11, y + 86 - segment * 7, 8, 5);
            }
          });
          ctx.globalAlpha = 1;
        };

        // The Chief of Staff's own figure: rings turning about three arms, and each arm a ladder
        // whose rungs fill with what it counts: the fleet in flight, what waits on the user, and
        // what has finished and not been read.
        const chief = [...agents.values()].find((agent) => agent.chief);
        const side = Math.min(gutter - 28, 176);
        const room = stackFoot - y - 44;
        if (chief && side >= 120 && room >= side) {
          const ex = 14 + side / 2;
          const ey = y + side / 2;
          const reach = side / 2 - 8;
          ctx.beginPath();
          ctx.roundRect(14, y, side, side, 5);
          ctx.fillStyle = ink.canvas;
          ctx.globalAlpha = 0.7;
          ctx.fill();
          ctx.globalAlpha = 1;
          lit(ink.ok, 1, 1.5);
          // Six rings of dashes, each turning against the one inside it, the outer ones slower.
          for (let ring = 0; ring < 6; ring++) {
            const radius = reach * (0.38 + ring * 0.124);
            const dashes = 12 + ring * 6;
            const turn = moving
              ? (t / 30_000) * Math.PI * 2 * (ring % 2 ? -1 : 1) * (1 - ring * 0.1)
              : 0;
            ctx.beginPath();
            for (let dash = 0; dash < dashes; dash++) {
              // A gap in every fourth place, a different place on each ring.
              if ((dash + ring) % 4 === 3) continue;
              const from = (dash / dashes) * Math.PI * 2 + turn;
              const to = ((dash + 0.68) / dashes) * Math.PI * 2 + turn;
              ctx.moveTo(ex + Math.cos(from) * radius, ey + Math.sin(from) * radius);
              ctx.arc(ex, ey, radius, from, to);
            }
            lit(ink.ok, 0.42 + ring * 0.08, ring === 5 ? 2 : 1.25);
          }
          // Three arms a third of a turn apart, each leaning the same way round.
          const arms: [number, string][] = [
            [total > 0 ? Math.ceil((4 * inFlight) / total) : 0, ink.warn],
            [Math.min(4, count.hold), ink.hold],
            [total > 0 ? Math.ceil((4 * count.done) / total) : 0, ink.ok],
          ];
          arms.forEach(([lit4, color], arm) => {
            ctx.save();
            ctx.translate(ex, ey);
            ctx.rotate((arm * Math.PI * 2) / 3);
            const wide = reach * 0.3;
            const from = reach * 0.1;
            const rung = (reach * 0.56) / 4;
            const lean = wide * 0.58;
            for (let nth = 0; nth < 4; nth++) {
              const near = -(from + nth * rung);
              const far = near - rung * 0.84;
              ctx.beginPath();
              ctx.moveTo(reach * 0.07, near);
              ctx.lineTo(reach * 0.07, far);
              ctx.lineTo(reach * 0.07 + wide, far + lean);
              ctx.lineTo(reach * 0.07 + wide, near + lean);
              ctx.closePath();
              ctx.fillStyle = nth < lit4 ? color : ink.canvas;
              ctx.globalAlpha = nth < lit4 ? 0.9 : 0.85;
              ctx.fill();
              ctx.globalAlpha = 1;
              lit(ink.accent, 0.95, 1.25);
            }
            ctx.restore();
          });
          // Where the arms meet.
          ctx.beginPath();
          for (let corner = 0; corner < 6; corner++) {
            const angle = (Math.PI / 3) * corner + Math.PI / 6;
            const px = ex + Math.cos(angle) * reach * 0.09;
            const py = ey + Math.sin(angle) * reach * 0.09;
            if (corner === 0) ctx.moveTo(px, py);
            else ctx.lineTo(px, py);
          }
          ctx.closePath();
          ctx.fillStyle = ink.accent;
          ctx.fill();
          const standing =
            chief.state === 'hold'
              ? 'NEEDS YOUR ORDER'
              : chief.state === 'run'
                ? 'DIRECTING'
                : chief.state === 'relay'
                  ? 'FLEET IN HAND'
                  : chief.state === 'fault'
                    ? 'SIGNAL LOST'
                    : 'ON WATCH';
          y +=
            side +
            6 +
            8 +
            box(
              14,
              y + side + 6,
              [
                ['CHIEF OF STAFF', 12],
                [standing, 9],
              ],
              chief.state === 'hold' ? ink.hold : chief.state === 'fault' ? ink.error : ink.accent,
            );
        }
        // The load keeps clear of the message box as the figure does.
        if (stackFoot - y >= 98 + 8) load();

        // Across from them, only what asks for the user: the fleet in flight is the figure's first arm.
        let ry = under + 14 + (peeking ? peekTall + 8 : 0);
        if (count.hold > 0) {
          const hold: [string, number][] = [
            ['AWAITING YOUR ORDER', 9],
            [pad3(count.hold), 26],
          ];
          box(width - 14, ry, hold, ink.hold, { right: true, filled: true });
          ry += 8 + size(hold)[1];
        }
        if (count.fault > 0)
          box(
            width - 14,
            ry,
            [
              ['FAULT', 9],
              [pad3(count.fault), 20],
            ],
            ink.error,
            { right: true },
          );
      }
    }

    // Light bleed, at night: the picture laid back over itself, soft and softer.
    if (dark && haze) {
      const w = canvas.width;
      const h = canvas.height;
      const nearW = Math.max(1, w >> 2);
      const nearH = Math.max(1, h >> 2);
      if (near.width !== nearW || near.height !== nearH) {
        near.width = nearW;
        near.height = nearH;
      }
      const farW = Math.max(1, w >> 4);
      const farH = Math.max(1, h >> 4);
      if (far.width !== farW || far.height !== farH) {
        far.width = farW;
        far.height = farH;
      }
      nearCtx.clearRect(0, 0, nearW, nearH);
      nearCtx.drawImage(canvas, 0, 0, nearW, nearH);
      farCtx.clearRect(0, 0, farW, farH);
      farCtx.drawImage(near, 0, 0, farW, farH);
      ctx.save();
      ctx.setTransform(1, 0, 0, 1, 0, 0);
      ctx.globalCompositeOperation = 'lighter';
      ctx.imageSmoothingEnabled = true;
      ctx.imageSmoothingQuality = 'high';
      ctx.globalAlpha = 0.2;
      ctx.drawImage(near, 0, 0, w, h);
      ctx.globalAlpha = 0.3;
      ctx.drawImage(far, 0, 0, w, h);
      ctx.restore();
    }

    canvas.style.opacity = '1';
  };

  const frame = () => {
    if (ended) return;
    timer = window.setTimeout(frame, still.matches ? 1000 : every);
    if (document.hidden || off) return;
    follow();
    if (dirty) read();
    const began = performance.now();
    draw(began);
    // A machine that cannot keep up gives things up in turn, the least missed first: the light
    // bleed, then the fine pixels, then every other frame. It is asked again each two dozen frames.
    spent.push(performance.now() - began);
    if (spent.length < 24) return;
    cost.mean = spent.reduce((sum, ms) => sum + ms, 0) / spent.length;
    cost.worst = Math.max(...spent);
    spent.length = 0;
    if (cost.mean > 9) {
      if (haze) haze = false;
      else if (scale > 1) scale = 1;
      else every = FRAME_MS * 2;
    }
    cost.scale = scale;
    cost.haze = haze;
    cost.every = every;
  };
  frame();

  stop = () => {
    ended = true;
    window.clearTimeout(timer);
    window.cancelAnimationFrame(soon);
    document.removeEventListener('scroll', scrolled, { capture: true });
    document.removeEventListener('pointerdown', held);
    document.removeEventListener('wheel', rolled);
    window.removeEventListener('pointermove', spun);
    window.removeEventListener('pointerup', letGo);
    window.removeEventListener('pointercancel', letGo);
    window.cancelAnimationFrame(coasting);
    window.clearTimeout(back);
    delete root.dataset.sortieBack;
    delete root.dataset.sortieSpin;
    watch.disconnect();
    mode.disconnect();
    for (const heardOne of heard)
      void heardOne.then((unlisten) => unlisten()).catch(() => undefined);
    canvas.remove();
    peek.remove();
    delete root.dataset.sortiePeek;
    delete root.dataset.sortieEye;
    asked.remove();
    replied.remove();
    noChat();
    unversion();
    unwatched();
    rest();
    delete root.dataset.sortieConsole;
  };
}
