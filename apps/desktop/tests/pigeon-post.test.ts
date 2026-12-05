// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { createPigeonPost, flightPath, flightTime, flyPigeon } from '../src/pigeonPost';
import type { Item } from '../src/types';

const message = (patch: Partial<Item>): Item =>
  ({ id: 'm1', threadId: 'b', kind: 'peer', text: 'hi', state: 'complete', ...patch }) as Item;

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
  vi.stubGlobal('matchMedia', () => ({ matches: reduced }));
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  const sidebar = document.createElement('aside');
  sidebar.className = 'sidebar';
  sidebar.getBoundingClientRect = () => ({ top: 0, bottom: 800 }) as DOMRect;
  document.body.append(sidebar);
});
afterEach(() => {
  document.body.replaceChildren();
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
