import type { Item } from './types';

/**
 * Pigeon post: when one thread messages another, a tiny pixel pigeon carrying
 * a scroll flies from the sender's sidebar row to the recipient's. Purely
 * decorative; it never blocks input and skips itself under Reduce Motion,
 * while the window is hidden, for stale catch-up events, or when either row is
 * not shown.
 */

/**
 * Maximum age of an item's own timestamp (`item.at`) for a pigeon to fly.
 * Older items arrive from sleep catch-up, reconnect replay, or history sync.
 */
export const PIGEON_MAX_AGE_MS = 10_000;

/**
 * Wall-clock gap between animation frames (or since the last frame on wake)
 * indicating rendering was suspended (for example across laptop sleep).
 */
const WAKE_GAP_MS = 2_500;

/** Grace past a flight's duration before pruning an unfinished animation as stale. */
const FLIGHT_GRACE_MS = 1_000;

// 13×7 sprites facing right, two wing frames. w wing, b body, e eye, o beak,
// s scroll, t scroll tie, f feet.
const UP = [
  '...ww........',
  '..www....bb..',
  '.wwww...bbeb.',
  'bbbbbbbbbbbbo',
  '.bbbbbbbbb.ss',
  '..bbbbbbb..ts',
  '...f...f...ss',
];
const DOWN = [
  '.............',
  '.........bb..',
  '........bbeb.',
  'bbbbbbbbbbbbo',
  '.bwwwwbbbb.ss',
  '..bwwwwbb..ts',
  '...wf..f...ss',
];
const COLORS: Record<string, string> = {
  w: '#666c75',
  b: '#9ba1a9',
  e: '#1d2026',
  o: '#e3913f',
  s: '#efe8d2',
  t: '#c0473a',
  f: '#d9775a',
};

function frame(rows: string[], className: string): string {
  const rects = rows.flatMap((row, y) =>
    [...row].flatMap((cell, x) =>
      COLORS[cell] ? [`<rect x="${x}" y="${y}" width="1" height="1" fill="${COLORS[cell]}"/>`] : [],
    ),
  );
  return `<g class="${className}">${rects.join('')}</g>`;
}

const SPRITE = `<svg viewBox="0 0 13 7" width="20" height="11" shape-rendering="crispEdges" aria-hidden="true">${frame(UP, 'pigeon-up')}${frame(DOWN, 'pigeon-down')}</svg>`;

export interface Point {
  x: number;
  y: number;
}

/**
 * Points along the flight from `from` to `to`: a curve bowing out to the
 * right of both ends, so a hop between stacked sidebar rows arcs into view.
 * Each point carries the heading the pigeon faces there.
 */
export function flightPath(from: Point, to: Point, steps = 24): (Point & { facing: 1 | -1 })[] {
  const distance = Math.hypot(to.x - from.x, to.y - from.y);
  const control = {
    x: Math.max(from.x, to.x) + Math.min(160, Math.max(56, distance * 0.5)),
    y: (from.y + to.y) / 2 - 16,
  };
  const at = (t: number): Point => ({
    x: (1 - t) ** 2 * from.x + 2 * (1 - t) * t * control.x + t ** 2 * to.x,
    y: (1 - t) ** 2 * from.y + 2 * (1 - t) * t * control.y + t ** 2 * to.y,
  });
  return Array.from({ length: steps + 1 }, (_, index) => {
    const t = index / steps;
    const point = at(t);
    const ahead = at(Math.min(1, t + 0.02));
    const behind = at(Math.max(0, t - 0.02));
    return { ...point, facing: ahead.x - behind.x < 0 ? -1 : 1 };
  });
}

/** How long a flight lasts, in milliseconds: slow enough to watch, longer for longer hops. */
export function flightTime(distance: number): number {
  return Math.min(5400, Math.max(2700, 2100 + distance * 3.6));
}

/** Where a thread's sidebar row sends or receives a pigeon, kept inside the sidebar. */
function perch(thread: string): Point | undefined {
  const row = document.querySelector(`.thread-row[data-thread="${CSS.escape(thread)}"]`);
  if (!row) return undefined;
  const rect = row.getBoundingClientRect();
  // A row inside a collapsed warp stays mounted with no layout box.
  if (rect.width === 0 || rect.height === 0) return undefined;
  const sidebar = row.closest('.sidebar')?.getBoundingClientRect();
  const y = rect.top + rect.height / 2;
  return {
    x: rect.left + Math.min(40, rect.width / 2),
    y: sidebar ? Math.min(sidebar.bottom - 12, Math.max(sidebar.top + 12, y)) : y,
  };
}

interface ActiveFlight {
  bird: HTMLElement;
  flight: Animation;
  startedAt: number;
  duration: number;
}

const activeFlights = new Set<ActiveFlight>();
let watching = false;
let lastFrameAt = 0;
let frameId: number | undefined;

function isDocumentHidden(): boolean {
  return typeof document !== 'undefined' && document.visibilityState === 'hidden';
}

function isStaleTimestamp(at: string | undefined, now: number, maxAgeMs: number): boolean {
  if (!at) return false;
  const eventMs = Date.parse(at);
  return Number.isFinite(eventMs) && now - eventMs > maxAgeMs;
}

function cancelFlight(entry: ActiveFlight) {
  if (!activeFlights.delete(entry)) return;
  entry.flight.onfinish = null;
  entry.flight.oncancel = null;
  entry.flight.cancel?.();
  entry.bird.remove();
}

function stopWatching() {
  if (!watching) return;
  watching = false;
  if (typeof document !== 'undefined') {
    document.removeEventListener('visibilitychange', onVisibilityChange);
  }
  if (typeof window !== 'undefined') {
    window.removeEventListener('focus', onWakeCheck);
    window.removeEventListener('pageshow', onWakeCheck);
  }
  if (frameId !== undefined && typeof cancelAnimationFrame === 'function') {
    cancelAnimationFrame(frameId);
    frameId = undefined;
  }
}

/** Cancels and removes all in-flight pigeons (on hide, wake after sleep, or teardown). */
export function clearPigeons() {
  for (const entry of [...activeFlights]) cancelFlight(entry);
  stopWatching();
}

function pruneStaleFlights(now: number) {
  if (activeFlights.size === 0) return;
  if (isDocumentHidden() || now - lastFrameAt > WAKE_GAP_MS) {
    clearPigeons();
    return;
  }
  for (const entry of [...activeFlights]) {
    if (!entry.bird.isConnected || now - entry.startedAt > entry.duration + FLIGHT_GRACE_MS) {
      cancelFlight(entry);
    }
  }
  if (activeFlights.size === 0) stopWatching();
}

function onVisibilityChange() {
  // Any flight alive while hiding or returning from hidden was paused off-screen.
  clearPigeons();
}

function onWakeCheck() {
  pruneStaleFlights(Date.now());
}

function scheduleFrame() {
  if (!watching || frameId !== undefined || typeof requestAnimationFrame !== 'function') return;
  frameId = requestAnimationFrame(() => {
    frameId = undefined;
    if (!watching) return;
    const now = Date.now();
    pruneStaleFlights(now);
    if (activeFlights.size > 0) {
      lastFrameAt = now;
      scheduleFrame();
    }
  });
}

function startWatching(now: number) {
  if (watching) return;
  watching = true;
  lastFrameAt = now;
  if (typeof document !== 'undefined') {
    document.addEventListener('visibilitychange', onVisibilityChange);
  }
  if (typeof window !== 'undefined') {
    window.addEventListener('focus', onWakeCheck);
    window.addEventListener('pageshow', onWakeCheck);
  }
  scheduleFrame();
}

/** Sends one pigeon from `from`'s row to `to`'s, if the window and both rows are shown. */
export function flyPigeon(from: string, to: string): HTMLElement | undefined {
  if (isDocumentHidden()) return undefined;
  if (matchMedia('(prefers-reduced-motion: reduce)').matches) return undefined;
  const now = Date.now();
  pruneStaleFlights(now);
  const start = perch(from);
  const end = perch(to);
  if (!start || !end) return undefined;
  const bird = document.createElement('div');
  bird.className = 'pigeon-post';
  bird.innerHTML = SPRITE;
  document.body.append(bird);
  const path = flightPath(start, end);
  const distance = Math.hypot(end.x - start.x, end.y - start.y);
  const duration = flightTime(distance);
  const flight = bird.animate(
    path.map((point, index) => ({
      transform: `translate(${point.x - 10}px, ${point.y - 6}px) scaleX(${point.facing})`,
      opacity: index === 0 || index === path.length - 1 ? 0 : 1,
    })),
    { duration, easing: 'ease-in-out' },
  );
  const entry: ActiveFlight = { bird, flight, startedAt: now, duration };
  const finish = () => {
    if (!activeFlights.delete(entry)) return;
    bird.remove();
    if (activeFlights.size === 0) stopWatching();
  };
  flight.onfinish = finish;
  flight.oncancel = finish;
  activeFlights.add(entry);
  startWatching(now);
  return bird;
}

export interface PigeonPostOptions {
  /** Maximum age of `item.at` in milliseconds. Defaults to `PIGEON_MAX_AGE_MS`. */
  maxAgeMs?: number;
  /** Clock for freshness checks. Defaults to `Date.now`. */
  now?: () => number;
  /** Visibility check; skips pigeons while hidden. Defaults to `document.visibilityState === 'hidden'`. */
  isHidden?: () => boolean;
}

/**
 * Watches transcript events for messages one thread sent another and flies
 * a pigeon for each fresh, visible message, once per message.
 */
export function createPigeonPost(fly = flyPigeon, options?: PigeonPostOptions) {
  const maxAgeMs = options?.maxAgeMs ?? PIGEON_MAX_AGE_MS;
  const now = options?.now ?? Date.now;
  const isHidden = options?.isHidden ?? isDocumentHidden;
  const seen = new Set<string>();
  return (item: Item) => {
    if (!item.from || item.from === item.threadId || seen.has(item.id)) return;
    seen.add(item.id);
    if (seen.size > 500) seen.delete(seen.values().next().value!);
    pruneStaleFlights(Date.now());
    if (isHidden() || isStaleTimestamp(item.at, now(), maxAgeMs)) return;
    fly(item.from, item.threadId);
  };
}
