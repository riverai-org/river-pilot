// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { WarpSummary } from '../src/App';

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

let style: HTMLStyleElement;
let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  container = document.createElement('div');
  container.className = 'warp-header';
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  style.remove();
});

/** The summary's leaves in the order they show, by class and data-shape. */
function shown() {
  const summary = container.querySelector('.warp-summary')!;
  return [...summary.querySelectorAll('.thread-needs-human, .warp-count')]
    .sort((a, b) => Number(getComputedStyle(a).order) - Number(getComputedStyle(b).order))
    .map((element) => (element as HTMLElement).dataset.shape ?? element.className);
}

it.each([
  { needs: 0, waiting: 0 },
  { needs: 2, waiting: 0 },
  { needs: 0, waiting: 1 },
  { needs: 2, waiting: 1 },
])(
  'keeps the working count last in the warp header (needs you: $needs, waiting: $waiting)',
  async ({ needs, waiting }) => {
    await act(async () =>
      root.render(
        <WarpSummary
          name="Release"
          activity={{ running: 3, waiting }}
          needs={needs}
          expand={() => {}}
        />,
      ),
    );
    const order = shown();
    expect(order.at(-1)).toBe('arc');
    expect(order).toEqual([
      ...(needs ? ['thread-needs-human'] : []),
      ...(waiting ? ['diamond'] : []),
      'arc',
    ]);
    const summary = container.querySelector('.warp-summary')!;
    expect(summary.lastElementChild?.lastElementChild?.getAttribute('data-shape')).toBe('arc');
  },
);

it('expands the warp from its Needs you badge', async () => {
  const expand = vi.fn();
  await act(async () =>
    root.render(<WarpSummary name="Release" activity={undefined} needs={1} expand={expand} />),
  );
  const badge = container.querySelector<HTMLButtonElement>('.thread-needs-human')!;
  expect(badge.getAttribute('aria-label')).toBe('1 needs you in Release · Expand');
  await act(async () => badge.click());
  expect(expand).toHaveBeenCalledOnce();
});
