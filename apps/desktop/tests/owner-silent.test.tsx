// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { OwnerSilent } from '../src/hooks';
import { useNow } from '../src/Trace';

function Clock() {
  return <span>{useNow(true)}</span>;
}

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it('holds every live clock still while the host is silent, and resumes it when the host answers', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.useFakeTimers({ now: 1_000_000 });
  const container = document.createElement('div');
  const root = createRoot(container);
  const render = (silent: boolean) =>
    act(() =>
      root.render(
        <OwnerSilent.Provider value={silent}>
          <Clock />
        </OwnerSilent.Provider>,
      ),
    );
  await render(true);
  const held = container.textContent;
  await act(async () => void vi.advanceTimersByTime(5_000));
  expect(container.textContent).toBe(held);
  await render(false);
  await act(async () => void vi.advanceTimersByTime(2_000));
  expect(Number(container.textContent)).toBeGreaterThan(Number(held));
  act(() => root.unmount());
});
