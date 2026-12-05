import { afterEach, describe, expect, it, vi } from 'vitest';
import { coalesceToFrame } from '../src/nextFrame';

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

function frames() {
  const pending = new Map<number, FrameRequestCallback>();
  let next = 0;
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
    pending.set(++next, callback);
    return next;
  });
  vi.stubGlobal('cancelAnimationFrame', (id: number) => pending.delete(id));
  return () => {
    const due = [...pending.values()];
    pending.clear();
    for (const callback of due) callback(performance.now());
  };
}

describe('coalesceToFrame', () => {
  it('runs a burst of requests once, on the next frame', () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    const paint = frames();
    const flush = vi.fn();
    const show = coalesceToFrame(flush);
    for (let n = 0; n < 500; n++) show.request();
    expect(flush).not.toHaveBeenCalled();
    paint();
    expect(flush).toHaveBeenCalledTimes(1);
    vi.advanceTimersByTime(1_000);
    expect(flush).toHaveBeenCalledTimes(1);
    show.request();
    paint();
    expect(flush).toHaveBeenCalledTimes(2);
  });

  it('runs anyway when frames are paused, as in a hidden window', () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    frames();
    const flush = vi.fn();
    const show = coalesceToFrame(flush, 250);
    show.request();
    show.request();
    vi.advanceTimersByTime(249);
    expect(flush).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(flush).toHaveBeenCalledTimes(1);
  });

  it('runs nothing once cancelled', () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    const paint = frames();
    const flush = vi.fn();
    const show = coalesceToFrame(flush);
    show.request();
    show.cancel();
    paint();
    vi.advanceTimersByTime(1_000);
    expect(flush).not.toHaveBeenCalled();
  });
});
