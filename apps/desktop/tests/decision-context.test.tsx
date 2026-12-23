// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { DecisionContext } from '../src/DecisionContext';

let container: HTMLDivElement;
let root: Root;
let height = 0;
let resized: (() => void) | undefined;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      constructor(callback: () => void) {
        resized = callback;
      }
      observe() {}
      disconnect() {}
    },
  );
  // jsdom lays nothing out: the context is as tall as the test says.
  vi.spyOn(HTMLElement.prototype, 'scrollHeight', 'get').mockImplementation(() => height);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const render = () =>
  act(async () =>
    root.render(
      <DecisionContext className="dock-context" collapsed={92}>
        <p>Why this is asked.</p>
      </DecisionContext>,
    ),
  );
const text = () => container.querySelector<HTMLElement>('.decision-context-text')!;
const more = () => container.querySelector<HTMLButtonElement>('.decision-context-more');

it('shows a short context whole, with nothing to open', async () => {
  height = 60;
  await render();
  expect(more()).toBeNull();
  expect(text().style.maxHeight).toBe('');
  expect(text().dataset.cut).toBeUndefined();
});

it('shows a context only a little over the cut whole', async () => {
  height = 92 + 40;
  await render();
  expect(more()).toBeNull();
});

it('cuts a long context to its first lines until the reader opens it', async () => {
  height = 900;
  await render();
  expect(text().style.maxHeight).toBe('92px');
  expect(text().dataset.cut).toBe('true');
  expect(more()!.textContent).toBe('Show more');
  expect(more()!.getAttribute('aria-expanded')).toBe('false');
  expect(more()!.getAttribute('aria-controls')).toBe(text().id);

  await act(async () => more()!.click());
  expect(text().style.maxHeight).toBe('');
  expect(text().dataset.cut).toBeUndefined();
  expect(more()!.textContent).toBe('Show less');
  expect(more()!.getAttribute('aria-expanded')).toBe('true');

  await act(async () => more()!.click());
  expect(text().style.maxHeight).toBe('92px');
});

it('cuts a context that grows long after it was first shown', async () => {
  height = 60;
  await render();
  expect(more()).toBeNull();
  height = 900;
  await act(async () => resized!());
  expect(more()!.textContent).toBe('Show more');
});
