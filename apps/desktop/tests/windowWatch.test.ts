import { describe, expect, it, vi } from 'vitest';
import { type WindowFit, cornerInset, watchWindow, watchWindowFit } from '../src/windowWatch';

function fixture(fullscreen = false) {
  const changed = vi.fn();
  const failed = vi.fn();
  const unlisten = vi.fn();
  let resize = () => {};
  const window = {
    isFullscreen: vi.fn(async () => fullscreen),
    onResized: vi.fn(async (update: () => void) => {
      resize = update;
      return unlisten;
    }),
  };
  const stop = watchWindow(
    [(update) => window.onResized(update)],
    () => window.isFullscreen(),
    changed,
    failed,
  );
  return { window, changed, failed, unlisten, stop, resize: () => resize() };
}

async function flush() {
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();
}

describe('window state watch', () => {
  it('reads the initial state after subscribing and follows entry and exit', async () => {
    const state = fixture();
    await flush();
    expect(state.changed.mock.calls).toEqual([[false]]);
    state.window.isFullscreen.mockResolvedValueOnce(true);
    state.resize();
    await flush();
    state.window.isFullscreen.mockResolvedValueOnce(false);
    state.resize();
    await flush();
    expect(state.changed.mock.calls).toEqual([[false], [true], [false]]);
    state.stop();
    expect(state.unlisten).toHaveBeenCalledOnce();
    state.resize();
    await flush();
    expect(state.changed).toHaveBeenCalledTimes(3);
  });

  it('handles starting while already fullscreen', async () => {
    const state = fixture(true);
    await flush();
    expect(state.changed).toHaveBeenCalledWith(true);
    state.stop();
  });

  it('ignores an older query completing after a newer resize', async () => {
    const state = fixture();
    await flush();
    let resolve: (value: boolean) => void = () => {};
    state.window.isFullscreen.mockImplementationOnce(
      () =>
        new Promise<boolean>((done) => {
          resolve = done;
        }),
    );
    state.resize();
    state.resize();
    await flush();
    expect(state.changed).toHaveBeenCalledTimes(2);
    resolve(true);
    await flush();
    expect(state.changed).toHaveBeenCalledTimes(2);
    expect(state.changed).toHaveBeenLastCalledWith(false);
    state.stop();
  });

  it('cleans up a subscription that completes after disposal', async () => {
    const state = fixture();
    state.stop();
    await flush();
    expect(state.unlisten).toHaveBeenCalledOnce();
    expect(state.window.isFullscreen).not.toHaveBeenCalled();
    expect(state.changed).not.toHaveBeenCalled();
  });

  it('reports a failed native fullscreen query', async () => {
    const state = fixture();
    const error = new Error('Native fullscreen query failed');
    state.window.isFullscreen.mockRejectedValueOnce(error);
    await flush();
    expect(state.failed).toHaveBeenCalledWith(error);
    expect(state.changed).not.toHaveBeenCalled();
    state.stop();
  });
});

describe('window watch subscriptions', () => {
  it('reports a failed subscription and still releases the others on disposal', async () => {
    const stop = vi.fn();
    const error = new Error('listen failed');
    const failed = vi.fn();
    const read = vi.fn(async () => true);
    const dispose = watchWindow(
      [async () => stop, () => Promise.reject(error)],
      read,
      vi.fn(),
      failed,
    );
    await flush();
    expect(failed).toHaveBeenCalledWith(error);
    expect(read).not.toHaveBeenCalled();
    dispose();
    expect(stop).toHaveBeenCalledOnce();
  });
});

describe('display corners', () => {
  it('insets only for corners rounder than the status bar is tall above the edge', () => {
    expect(cornerInset(0)).toBe(0);
    expect(cornerInset(5)).toBe(0);
    // The PROLED panel's 31 pt corner clips 14 pt in at the content's base.
    expect(cornerInset(31)).toBe(25);
    expect(cornerInset(62)).toBeGreaterThan(cornerInset(31));
  });

  it('follows the window on and off rounded corners and into the camera band', async () => {
    let resize = () => {};
    let move = () => {};
    const window = {
      onResized: vi.fn(async (update: () => void) => {
        resize = update;
        return () => {};
      }),
      onMoved: vi.fn(async (update: () => void) => {
        move = update;
        return () => {};
      }),
    };
    const zoomed: WindowFit = { corners: { left: 31, right: 31 }, fullScreen: 'none', band: null };
    const read = vi.fn(async () => zoomed);
    const values = new Map<string, string>();
    const root = {
      setProperty: (name: string, value: string) => values.set(name, value),
    } as unknown as CSSStyleDeclaration;
    const changed = vi.fn();
    const failed = vi.fn();
    const stop = watchWindowFit(window, read, root, changed, failed);
    await flush();
    expect(values.get('--display-corner-left')).toBe('25px');
    expect(values.get('--display-corner-right')).toBe('25px');
    expect(changed).toHaveBeenLastCalledWith('none');

    read.mockResolvedValueOnce({ corners: { left: 0, right: 31 }, fullScreen: 'none', band: null });
    move();
    await flush();
    expect(values.get('--display-corner-left')).toBe('0px');
    expect(values.get('--display-corner-right')).toBe('25px');

    // Edge to edge on the PROLED panel: the 45 pt menu bar band, island at 838.5–897.5.
    read.mockResolvedValueOnce({
      corners: { left: 31, right: 31 },
      fullScreen: 'edge',
      band: { height: 45, islandLeft: 838.5, islandRight: 897.5 },
    });
    resize();
    await flush();
    expect(changed).toHaveBeenLastCalledWith('edge');
    expect(values.get('--band-height')).toBe('45px');
    expect(values.get('--island-left')).toBe('830.5px');
    expect(values.get('--island-width')).toBe('75px');

    // The lid closes and the window lands on an external monitor.
    read.mockResolvedValueOnce({ corners: { left: 0, right: 0 }, fullScreen: 'edge', band: null });
    move();
    await flush();
    expect(changed).toHaveBeenLastCalledWith('native');
    expect(failed).not.toHaveBeenCalled();
    stop();
  });
});
