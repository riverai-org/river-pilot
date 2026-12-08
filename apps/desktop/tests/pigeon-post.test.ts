// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import {
  clearPigeons,
  createPigeonPost,
  flightPath,
  flightTime,
  flyPigeon,
  PIGEON_MAX_AGE_MS,
} from '../src/pigeonPost';
import type { Item } from '../src/types';

interface MockFlight {
  onfinish: (() => void) | null;
  oncancel: (() => void) | null;
  cancel: ReturnType<typeof vi.fn>;
}

const message = (patch: Partial<Item>): Item =>
  ({ id: 'm1', threadId: 'b', kind: 'peer', text: 'hi', state: 'complete', ...patch }) as Item;

function mockAnimate() {
  const flights: MockFlight[] = [];
  const animate = vi.fn(() => {
    const flight: MockFlight = {
      onfinish: null,
      oncancel: null,
      cancel: vi.fn(),
    };
    flights.push(flight);
    return flight;
  });
  HTMLElement.prototype.animate = animate as unknown as HTMLElement['animate'];
  return { animate, flights };
}

function setVisibility(state: DocumentVisibilityState) {
  Object.defineProperty(document, 'visibilityState', {
    configurable: true,
    value: state,
  });
}

function row(thread: string, top: number, shown = true) {
  const element = document.createElement('div');
  element.className = 'thread-row';
  element.dataset.thread = thread;
  element.getBoundingClientRect = () =>
    (shown
      ? { left: 10, top, width: 200, height: 30, bottom: top + 30, right: 210 }
      : { left: 0, top: 0, width: 0, height: 0, bottom: 0, right: 0 }) as DOMRect;
  document.querySelector('.sidebar')!.append(element);
}

let reduced = false;
beforeEach(() => {
  reduced = false;
  setVisibility('visible');
  vi.stubGlobal('matchMedia', () => ({ matches: reduced }));
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  const sidebar = document.createElement('aside');
  sidebar.className = 'sidebar';
  sidebar.getBoundingClientRect = () => ({ top: 0, bottom: 800 }) as DOMRect;
  document.body.append(sidebar);
});
afterEach(() => {
  clearPigeons();
  setVisibility('visible');
  document.body.replaceChildren();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it('flies from one end to the other, bowing out to the right and facing its heading', () => {
  const path = flightPath({ x: 40, y: 100 }, { x: 40, y: 400 });
  expect(path[0]).toMatchObject({ x: 40, y: 100 });
  expect(path.at(-1)).toMatchObject({ x: 40, y: 400 });
  expect(Math.max(...path.map((point) => point.x))).toBeGreaterThan(80);
  expect(path[1].facing, 'it heads out to the right first').toBe(1);
  expect(path.at(-2)!.facing, 'and comes back facing left').toBe(-1);
});

it('takes its time, longer for longer hops', () => {
  expect(flightTime(0)).toBeGreaterThanOrEqual(2700);
  expect(flightTime(300)).toBeGreaterThan(flightTime(50));
  expect(flightTime(10_000)).toBe(5400);
});

it('flies a pigeon between the two rows and clears it when it lands', () => {
  row('a', 100);
  row('b', 400);
  const flight = { onfinish: null as (() => void) | null, oncancel: null };
  const animate = vi.fn(() => flight);
  HTMLElement.prototype.animate = animate as unknown as HTMLElement['animate'];
  const bird = flyPigeon('a', 'b')!;
  expect(document.querySelector('.pigeon-post svg')).not.toBeNull();
  const [frames] = animate.mock.calls[0] as unknown as [{ opacity: number }[]];
  expect(frames[0].opacity).toBe(0);
  expect(frames.at(-1)!.opacity).toBe(0);
  flight.onfinish!();
  expect(bird.isConnected).toBe(false);
});

it('stays grounded under Reduce Motion or when a row is absent or collapsed', () => {
  row('a', 100);
  row('b', 400);
  expect(flyPigeon('a', 'hidden')).toBeUndefined();
  row('folded', 0, false);
  expect(flyPigeon('a', 'folded'), 'a row in a collapsed warp has no box').toBeUndefined();
  reduced = true;
  expect(flyPigeon('a', 'b')).toBeUndefined();
  expect(document.querySelector('.pigeon-post')).toBeNull();
});

it('flies once per message between two different threads', () => {
  const fly = vi.fn();
  const post = createPigeonPost(fly);
  post(message({ from: 'a' }));
  post(message({ from: 'a', text: 'hi again' }));
  post(message({ id: 'm2', from: undefined, kind: 'user' }));
  post(message({ id: 'm3', from: 'b' }));
  expect(fly).toHaveBeenCalledTimes(1);
  expect(fly).toHaveBeenCalledWith('a', 'b');
});

it('flies for fresh events, minor forward clock skew, and missing or unparseable timestamps', () => {
  const now = Date.parse('2026-12-08T12:00:00.000Z');
  const fly = vi.fn();
  const post = createPigeonPost(fly, { now: () => now });

  post(message({ id: 'fresh', from: 'a', at: new Date(now - 2_000).toISOString() }));
  post(message({ id: 'boundary', from: 'a', at: new Date(now - PIGEON_MAX_AGE_MS).toISOString() }));
  post(message({ id: 'ahead', from: 'a', at: new Date(now + 4_000).toISOString() }));
  post(message({ id: 'missing', from: 'a', at: undefined }));
  post(message({ id: 'unparseable', from: 'a', at: 'not-a-timestamp' }));

  expect(fly).toHaveBeenCalledTimes(5);
});

it('skips stale catch-up events older than the freshness window', () => {
  const now = Date.parse('2026-12-08T12:00:00.000Z');
  const fly = vi.fn();
  const post = createPigeonPost(fly, { now: () => now });

  post(
    message({
      id: 'just-stale',
      from: 'a',
      at: new Date(now - PIGEON_MAX_AGE_MS - 1).toISOString(),
    }),
  );
  // Simulate a sleep/reconnect catch-up burst of tens of old messages plus one fresh message.
  for (let i = 0; i < 30; i += 1) {
    post(
      message({
        id: `sleep-${i}`,
        from: 'a',
        at: new Date(now - (i + 1) * 60_000).toISOString(),
      }),
    );
  }
  post(message({ id: 'live-after-catchup', from: 'c', at: new Date(now - 500).toISOString() }));

  expect(fly).toHaveBeenCalledTimes(1);
  expect(fly).toHaveBeenCalledWith('c', 'b');
});

it('does not queue or burst pigeons while the window is hidden, and resumes live flights after wake', () => {
  const base = Date.parse('2026-12-08T12:00:00.000Z');
  vi.useFakeTimers({ now: base });
  row('a', 100);
  row('b', 400);
  const { animate, flights } = mockAnimate();
  const post = createPigeonPost();

  // Start one live pigeon, then hide the window.
  post(message({ id: 'before-hide', from: 'a', at: new Date(base).toISOString() }));
  expect(document.querySelectorAll('.pigeon-post')).toHaveLength(1);
  expect(flights).toHaveLength(1);

  setVisibility('hidden');
  document.dispatchEvent(new Event('visibilitychange'));
  expect(flights[0].cancel).toHaveBeenCalledTimes(1);
  expect(document.querySelectorAll('.pigeon-post')).toHaveLength(0);

  // Fresh messages arriving while hidden must be skipped and not accumulate.
  for (let i = 0; i < 15; i += 1) {
    post(message({ id: `hidden-${i}`, from: 'a', at: new Date(base + i * 100).toISOString() }));
  }
  expect(flyPigeon('a', 'b')).toBeUndefined();
  expect(animate).toHaveBeenCalledTimes(1);
  expect(document.querySelectorAll('.pigeon-post')).toHaveLength(0);

  // Regaining visibility must not replay hidden messages, even if re-delivered.
  setVisibility('visible');
  document.dispatchEvent(new Event('visibilitychange'));
  post(message({ id: 'hidden-0', from: 'a', at: new Date(base).toISOString() }));
  expect(animate).toHaveBeenCalledTimes(1);

  // Live pigeons after wake work normally again.
  vi.setSystemTime(base + 30_000);
  post(message({ id: 'after-wake', from: 'a', at: new Date(base + 29_800).toISOString() }));
  expect(animate).toHaveBeenCalledTimes(2);
  expect(document.querySelectorAll('.pigeon-post')).toHaveLength(1);
  flights[1].onfinish!();
  expect(document.querySelectorAll('.pigeon-post')).toHaveLength(0);
});

it('keeps a live visible pigeon flying across a quick window focus switch', () => {
  const base = Date.parse('2026-12-08T12:00:00.000Z');
  vi.useFakeTimers({ now: base });
  row('a', 100);
  row('b', 400);
  const { flights } = mockAnimate();

  const bird = flyPigeon('a', 'b')!;
  expect(bird.isConnected).toBe(true);

  // Advance 100ms while visible (frames tick normally), then focus fires.
  vi.advanceTimersByTime(100);
  window.dispatchEvent(new Event('focus'));
  expect(flights[0].cancel).not.toHaveBeenCalled();
  expect(bird.isConnected).toBe(true);

  // Even 1.5s into a ~3.2s visible flight, switching focus back does not drop it.
  vi.advanceTimersByTime(1_400);
  window.dispatchEvent(new Event('focus'));
  expect(flights[0].cancel).not.toHaveBeenCalled();
  expect(bird.isConnected).toBe(true);

  flights[0].onfinish!();
  expect(bird.isConnected).toBe(false);
});

it('drops suspended pigeons on focus or next frame after a wall-clock sleep jump', () => {
  const base = Date.parse('2026-12-08T12:00:00.000Z');
  vi.useFakeTimers({ now: base });
  row('a', 100);
  row('b', 400);
  const { flights } = mockAnimate();

  // Case 1: focus fires after laptop sleep (wall clock jumps while frames stayed frozen).
  const sleptBeforeFocus = flyPigeon('a', 'b')!;
  vi.setSystemTime(base + 60_000);
  window.dispatchEvent(new Event('focus'));
  expect(flights[0].cancel).toHaveBeenCalledTimes(1);
  expect(sleptBeforeFocus.isConnected).toBe(false);

  // Case 2: neither visibilitychange nor focus fires — next animation frame after wake drops it.
  const wakeBase = base + 60_000;
  const sleptWithoutFocus = flyPigeon('a', 'b')!;
  expect(sleptWithoutFocus.isConnected).toBe(true);
  vi.setSystemTime(wakeBase + 5_000);
  vi.advanceTimersToNextTimer();
  expect(flights[1].cancel).toHaveBeenCalledTimes(1);
  expect(sleptWithoutFocus.isConnected).toBe(false);

  // Case 3: a fresh event arrives right after a sleep jump before focus/rAF fires.
  const secondWake = wakeBase + 10_000;
  vi.setSystemTime(secondWake);
  const post = createPigeonPost();
  post(message({ id: 'pre-sleep', from: 'a', at: new Date(secondWake).toISOString() }));
  expect(document.querySelectorAll('.pigeon-post')).toHaveLength(1);

  const afterSecondSleep = secondWake + 120_000;
  vi.setSystemTime(afterSecondSleep);
  post(
    message({
      id: 'post-sleep-live',
      from: 'a',
      at: new Date(afterSecondSleep - 200).toISOString(),
    }),
  );
  expect(flights[2].cancel).toHaveBeenCalledTimes(1);
  expect(flights[3].cancel).not.toHaveBeenCalled();
  expect(document.querySelectorAll('.pigeon-post')).toHaveLength(1);

  // Next frame must keep the newly launched post-sleep pigeon alive.
  vi.advanceTimersByTime(100);
  expect(flights[3].cancel).not.toHaveBeenCalled();
  expect(document.querySelectorAll('.pigeon-post')).toHaveLength(1);
});

it('prunes an expired unfinished pigeon without cancelling a newer live flight', () => {
  const base = Date.parse('2026-12-08T12:00:00.000Z');
  vi.useFakeTimers({ now: base });
  row('a', 100);
  row('b', 400);
  const { flights } = mockAnimate();

  const older = flyPigeon('a', 'b')!;
  vi.advanceTimersByTime(2_500);
  const newer = flyPigeon('a', 'b')!;

  // Advance past the older flight's duration + grace while frames keep ticking.
  vi.advanceTimersByTime(2_000);
  expect(flights[0].cancel).toHaveBeenCalledTimes(1);
  expect(older.isConnected).toBe(false);
  expect(flights[1].cancel).not.toHaveBeenCalled();
  expect(newer.isConnected).toBe(true);
});
