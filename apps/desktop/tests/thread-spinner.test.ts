import { afterEach, expect, it, vi } from 'vitest';
import { animateThreadSpinners } from '../src/threadSpinner';

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it('uses one clock for all spinners, including drag clones and restored elements', () => {
  vi.useFakeTimers();
  let now = 0;
  vi.stubGlobal('performance', { now: () => now });
  const original = { setAttribute: vi.fn() };
  const clone = { setAttribute: vi.fn() };
  let arcs = [original];
  vi.stubGlobal('document', { querySelectorAll: () => arcs });
  const stopFirst = animateThreadSpinners();
  const stopSecond = animateThreadSpinners();
  expect(vi.getTimerCount()).toBe(1);
  try {
    now = 200;
    vi.advanceTimersByTime(34);
    const initial = original.setAttribute.mock.lastCall![1];
    arcs = [original, clone];
    now = 500;
    vi.advanceTimersByTime(34);
    expect(original.setAttribute.mock.lastCall![1]).not.toBe(initial);
    expect(clone.setAttribute.mock.lastCall).toEqual(original.setAttribute.mock.lastCall);
    arcs = [original];
    now = 900;
    vi.advanceTimersByTime(34);
    expect(original.setAttribute.mock.lastCall![1]).not.toBe(clone.setAttribute.mock.lastCall![1]);
  } finally {
    stopFirst();
    stopSecond();
  }
  expect(vi.getTimerCount()).toBe(0);
  const restart = animateThreadSpinners();
  expect(vi.getTimerCount()).toBe(1);
  restart();
  expect(vi.getTimerCount()).toBe(0);
});
