// @vitest-environment jsdom
import { act, createElement } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { RunningWork } from '../src/RunningWork';
import type { Item, Thread } from '../src/types';

const call: Item = {
  id: 'call',
  threadId: 'thread',
  kind: 'tool',
  state: 'running',
  text: '',
  tool: { name: 'bash', arguments: { command: 'npm test' } },
};
const thread = {
  id: 'thread',
  title: 'Thread',
  status: 'running',
  runningTools: ['call'],
} as Thread;

const observed = new Set<Element>();
let notify: IntersectionObserverCallback = () => {};
let container: HTMLDivElement;
let scroller: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'IntersectionObserver',
    class {
      constructor(callback: IntersectionObserverCallback) {
        notify = callback;
      }
      observe(target: Element) {
        observed.add(target);
      }
      unobserve(target: Element) {
        observed.delete(target);
      }
      disconnect() {
        observed.clear();
      }
    },
  );
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  scroller = document.createElement('div');
  container = document.createElement('div');
  document.body.append(scroller, container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  scroller.remove();
  container.remove();
  vi.unstubAllGlobals();
});

it('follows a running call’s cell as the span holding it opens and closes', async () => {
  await act(async () =>
    root.render(
      createElement(RunningWork, {
        thread,
        items: [call],
        scroller: { current: scroller },
        fail: () => {},
        showItem: () => {},
      }),
    ),
  );
  const count = () => container.querySelector<HTMLButtonElement>('.running-count')!;
  expect(count().title).toBe('1 out of view');
  expect(observed.size).toBe(0);
  // Rows without calls come and go without a look for cells.
  const lookups = vi.spyOn(scroller, 'querySelector');
  await act(async () => {
    scroller.append(document.createElement('p'), document.createTextNode('streamed'));
    await Promise.resolve();
  });
  expect(lookups).not.toHaveBeenCalled();
  lookups.mockRestore();

  // Opening the span mounts the call's cell, with the transcript's items unchanged.
  const cell = document.createElement('div');
  cell.dataset.callId = 'call';
  await act(async () => {
    scroller.append(cell);
    await Promise.resolve();
  });
  expect([...observed]).toEqual([cell]);
  await act(async () =>
    notify(
      [{ target: cell, isIntersecting: true } as unknown as IntersectionObserverEntry],
      {} as IntersectionObserver,
    ),
  );
  expect(count().title).toBe('Show running tool calls');

  // Closing it removes the cell: the call is out of view again.
  await act(async () => {
    cell.remove();
    await Promise.resolve();
  });
  expect(observed.size).toBe(0);
  expect(count().title).toBe('1 out of view');
});

it('hands Jump to a call in no rendered span to the transcript, which reads the rows back to it', async () => {
  const showItem = vi.fn();
  await act(async () =>
    root.render(
      createElement(RunningWork, {
        thread,
        items: [call],
        scroller: { current: scroller },
        fail: () => {},
        showItem,
      }),
    ),
  );
  await act(async () => container.querySelector<HTMLButtonElement>('.running-count')!.click());
  const jump = [...document.querySelectorAll<HTMLButtonElement>('.running-row button')].find(
    (button) => button.textContent === 'Jump',
  )!;
  await act(async () => jump.click());
  expect(showItem).toHaveBeenCalledWith('call');
});

it('opens the span holding a call and shows the call when its items arrive, however late', async () => {
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) =>
    setTimeout(() => callback(performance.now()), 0),
  );
  const span = document.createElement('details');
  span.className = 'work-block';
  span.dataset.runningCalls = 'call';
  scroller.append(span);
  const scrolled = vi.fn();
  Element.prototype.scrollIntoView = scrolled;
  const showItem = vi.fn();
  try {
    await act(async () =>
      root.render(
        createElement(RunningWork, {
          thread,
          items: [call],
          scroller: { current: scroller },
          fail: () => {},
          showItem,
        }),
      ),
    );
    await act(async () => container.querySelector<HTMLButtonElement>('.running-count')!.click());
    const jump = [...document.querySelectorAll<HTMLButtonElement>('.running-row button')].find(
      (button) => button.textContent === 'Jump',
    )!;
    await act(async () => jump.click());
    expect(span.open).toBe(true);
    for (let wait = 0; wait < 200; wait++)
      await act(async () => new Promise((resolve) => setTimeout(resolve, 0)));
    const cell = document.createElement('div');
    cell.dataset.callId = 'call';
    await act(async () => {
      span.append(cell);
      await Promise.resolve();
    });
    expect(showItem).not.toHaveBeenCalled();
    expect(scrolled.mock.contexts).toEqual([cell]);
  } finally {
    delete (Element.prototype as { scrollIntoView?: unknown }).scrollIntoView;
    span.remove();
  }
});
