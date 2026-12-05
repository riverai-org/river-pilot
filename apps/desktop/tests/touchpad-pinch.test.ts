// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';

const listen = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/event', () => ({ listen }));

import { clearDebugErrors, debugErrors } from '../src/report';
import { pinchReplayer, replayTouchpadPinches, type TouchpadPinch } from '../src/touchpadPinch';

type Seen = { type: string; on: string; scale: number; clientX: number; clientY: number };

describe('touchpad pinches from the host', () => {
  afterEach(() => {
    document.body.replaceChildren();
    listen.mockReset();
    clearDebugErrors();
  });

  function page() {
    const viewer = document.createElement('div');
    viewer.id = 'viewer';
    const image = document.createElement('img');
    image.id = 'image';
    viewer.append(image);
    const other = document.createElement('p');
    other.id = 'other';
    document.body.append(viewer, other);
    const seen: Seen[] = [];
    const listener = (event: Event) => {
      const pinch = event as Event & { scale: number; clientX: number; clientY: number };
      seen.push({
        type: event.type,
        on: (event.target as Element).id,
        scale: pinch.scale,
        clientX: pinch.clientX,
        clientY: pinch.clientY,
      });
      event.preventDefault();
    };
    for (const type of ['gesturestart', 'gesturechange', 'gestureend'])
      viewer.addEventListener(type, listener);
    return { viewer, image, other, seen };
  }

  /** A pinch in a web view as wide as the page, so its pixels are CSS pixels. */
  const pinch = (
    phase: TouchpadPinch['phase'],
    scale: number,
    x = 40,
    y = 30,
    width = 1000,
  ): TouchpadPinch => ({ phase, scale, x, y, width });
  const pageWidth = () => 1000;

  it('replays a pinch as WebKit gesture events at the element where it began', () => {
    const { image, other, seen } = page();
    // The pointer drifts off the image mid-pinch; the gesture stays with the image.
    const under = [image, other, other, other];
    const replay = pinchReplayer(() => under.shift() ?? null, pageWidth);
    replay(pinch('begin', 1));
    replay(pinch('update', 1.25, 41, 31));
    replay(pinch('update', 1.5, 42, 32));
    replay(pinch('end', 1.5, 42, 32));
    expect(seen).toEqual([
      { type: 'gesturestart', on: 'image', scale: 1, clientX: 40, clientY: 30 },
      { type: 'gesturechange', on: 'image', scale: 1.25, clientX: 41, clientY: 31 },
      { type: 'gesturechange', on: 'image', scale: 1.5, clientX: 42, clientY: 32 },
      { type: 'gestureend', on: 'image', scale: 1.5, clientX: 42, clientY: 32 },
    ]);
  });

  it("reads the web view's pixels as CSS pixels by the page's width", () => {
    const { image, seen } = page();
    const points: [number, number][] = [];
    // A 1000-pixel web view showing an 800-pixel-wide page: the window's zoom
    // and the desktop's font DPI together make a CSS pixel 1.25 of its pixels.
    const replay = pinchReplayer(
      (x, y) => {
        points.push([x, y]);
        return image;
      },
      () => 800,
    );
    replay(pinch('begin', 1, 500, 200));
    replay(pinch('update', 2, 500, 200));
    expect(points).toEqual([[400, 160]]);
    expect(seen.map(({ clientX, clientY }) => [clientX, clientY])).toEqual([
      [400, 160],
      [400, 160],
    ]);
  });

  it('ends a pinch at the nearest ancestor still on the page when its element leaves', () => {
    const { image, seen } = page();
    const replay = pinchReplayer(() => image, pageWidth);
    replay(pinch('begin', 1));
    // The viewer shows another image in this one's place.
    image.remove();
    replay(pinch('update', 1.5));
    replay(pinch('end', 1.5));
    expect(seen.map(({ type, on }) => [type, on])).toEqual([
      ['gesturestart', 'image'],
      ['gesturechange', 'viewer'],
      ['gestureend', 'viewer'],
    ]);
  });

  it('sends nothing for a pinch it never saw begin, and ends a cancelled one', () => {
    const { image, seen } = page();
    const replay = pinchReplayer(() => image, pageWidth);
    replay(pinch('update', 2));
    replay(pinch('end', 2));
    expect(seen).toEqual([]);

    replay(pinch('begin', 1));
    replay(pinch('cancel', 1.1));
    replay(pinch('update', 3));
    expect(seen.map(({ type, scale }) => [type, scale])).toEqual([
      ['gesturestart', 1],
      ['gestureend', 1.1],
    ]);
  });

  it('lets a pinch begun over nothing, or whose page is gone, pass', () => {
    const { viewer, image, seen } = page();
    pinchReplayer(() => null, pageWidth)(pinch('begin', 1));
    const replay = pinchReplayer(() => image, pageWidth);
    replay(pinch('begin', 1));
    viewer.remove();
    replay(pinch('update', 2));
    replay(pinch('end', 2));
    expect(seen.map(({ type }) => type)).toEqual(['gesturestart']);
  });

  it('makes cancelable, bubbling events, as WebKit does', () => {
    const { image } = page();
    const events: Event[] = [];
    document.addEventListener('gesturestart', (event) => events.push(event));
    pinchReplayer(() => image, pageWidth)(pinch('begin', 1));
    expect(events).toHaveLength(1);
    expect(events[0].cancelable).toBe(true);
    // The viewer's listener took it on its way up.
    expect(events[0].defaultPrevented).toBe(true);
  });

  it('listens for the host until stopped, even when stopped before it listens', async () => {
    let registered!: (unlisten: () => void) => void;
    listen.mockReturnValue(new Promise((resolve) => (registered = resolve)));
    const stop = replayTouchpadPinches();
    stop();
    await vi.waitFor(() =>
      expect(listen).toHaveBeenCalledWith('river-pilot-touchpad-pinch', expect.any(Function)),
    );
    const unlisten = vi.fn();
    registered(unlisten);
    await vi.waitFor(() => expect(unlisten).toHaveBeenCalledOnce());
  });

  it('reports a failure to stop listening', async () => {
    listen.mockResolvedValue(() => Promise.reject(new Error('unlisten IPC failed')));
    const stop = replayTouchpadPinches();
    await vi.waitFor(() => expect(listen).toHaveBeenCalled());
    stop();
    await vi.waitFor(() => expect(debugErrors().at(-1)).toContain('unlisten IPC failed'));
  });

  it('reports a failure to listen, and stops cleanly after it', async () => {
    listen.mockRejectedValue(new Error('no event plugin'));
    const stop = replayTouchpadPinches();
    await vi.waitFor(() => expect(debugErrors().at(-1)).toContain('no event plugin'));
    stop();
  });
});
