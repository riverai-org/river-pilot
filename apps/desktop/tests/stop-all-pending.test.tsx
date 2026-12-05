// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { pendingToast } from '../src/stopAll';
import { showToast, Toast } from '../src/Toast';

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it('keeps Stop All’s pending line up, never over a newer line', () => {
  const bar = document.createElement('div');
  document.body.append(bar);
  const host = document.createElement('div');
  document.body.append(host);
  const root = createRoot(host);
  act(() => {
    root.render(<Toast />);
  });
  const status = () => document.querySelector('[role="status"]')?.textContent ?? null;
  let end = () => {};
  act(() => {
    end = pendingToast('Stopping all threads…', bar);
  });
  expect(status()).toBe('Stopping all threads…');
  // A daemon that takes a while: the line stays up past one toast's moment.
  act(() => {
    vi.advanceTimersByTime(4000);
  });
  expect(status()).toBe('Stopping all threads…');
  // Another line meanwhile survives the pending line's next refresh…
  act(() => {
    showToast('Copied the link', bar);
  });
  act(() => {
    vi.advanceTimersByTime(1600);
  });
  expect(status()).toBe('Copied the link');
  // …and the pending line does not come back over it or after it.
  act(() => {
    vi.advanceTimersByTime(6000);
  });
  expect(status()).toBeNull();
  end();
  act(() => {
    root.unmount();
  });
  host.remove();
  bar.remove();
});
