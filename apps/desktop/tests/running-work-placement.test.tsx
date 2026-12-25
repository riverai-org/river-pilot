// @vitest-environment jsdom
import { act, createElement } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { RunningWork } from '../src/RunningWork';
import type { Item, Thread } from '../src/types';

const tools: Item[] = Array.from({ length: 12 }, (_, index) => ({
  id: `tool-${index}`,
  threadId: 'thread',
  kind: 'tool',
  state: 'running',
  text: '',
  tool: { name: 'bash', arguments: { command: `sleep ${index}` } },
}));
const thread = {
  id: 'thread',
  title: 'Thread',
  status: 'running',
  runningTools: tools.map((item) => item.id),
} as Thread;

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'IntersectionObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  Object.defineProperty(window, 'innerWidth', { configurable: true, value: 800 });
  Object.defineProperty(window, 'innerHeight', { configurable: true, value: 600 });
  vi.spyOn(HTMLElement.prototype, 'scrollHeight', 'get').mockReturnValue(400);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

async function openAt(top: number) {
  await act(async () =>
    root.render(
      createElement(RunningWork, {
        thread,
        items: tools,
        scroller: { current: null },
        fail: () => {},
        showItem: () => {},
      }),
    ),
  );
  const trigger = container.querySelector<HTMLButtonElement>('.running-count')!;
  trigger.getBoundingClientRect = () =>
    ({ top, bottom: top + 16, left: 600, right: 700, width: 100, height: 16 }) as DOMRect;
  await act(async () => trigger.click());
  return document.querySelector<HTMLElement>('.running-popover')!;
}

it('opens above a trigger with room above, within the window', async () => {
  const menu = await openAt(500);
  expect(container.contains(menu)).toBe(false);
  expect(menu.style.position).toBe('fixed');
  expect(menu.style.bottom).toBe(`${600 - 500 + 6}px`);
  expect(menu.style.maxHeight).toBe('260px');
  expect(Number.parseFloat(menu.style.left) + Number.parseFloat(menu.style.width)).toBe(700);
});

it('opens below a trigger near the top of a short transcript, never past the window', async () => {
  const menu = await openAt(40);
  expect(menu.style.top).toBe(`${40 + 16 + 6}px`);
  expect(menu.style.bottom).toBe('');
  expect(Number.parseFloat(menu.style.maxHeight)).toBeLessThanOrEqual(600 - 62 - 8);
  expect(menu.querySelectorAll('.running-row button')).toHaveLength(24);
});
