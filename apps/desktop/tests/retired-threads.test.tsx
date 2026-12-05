// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { RetiredThreads } from '../src/RetiredThreads';
import { retiredThreadGroups, threadTree } from '../src/threadTree';
import type { Thread } from '../src/types';

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
const now = new Date(2026, 9, 12, 12);
const threads: Thread[] = Array.from({ length: 46 }, (_, index) => ({
  id: String(index),
  title: `Thread ${index}`,
  cwd: '/repo',
  model: 'test',
  effort: '',
  window: 0,
  contextWindow: null,
  instructions: '',
  placement: 'retired',
  hold: '',
  position: index,
  draft: '',
  document: '',
  scroll: 0,
  status: 'idle',
  unread: false,
  untitled: false,
  queuePaused: false,
  warp: null,
  lastUsedAt: new Date(index < 23 ? now : new Date(2026, 8, 12, 12)).toISOString(),
}));

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

async function render(selected: string | null = null, items = threads) {
  await act(async () =>
    root.render(
      <RetiredThreads groups={retiredThreadGroups(threadTree(items), [], now)} selected={selected}>
        {(segments) =>
          segments.flatMap((segment) =>
            segment.branches.map((branch) => (
              <div key={branch.thread.id} data-thread={branch.thread.id}>
                {branch.thread.title}
                {branch.children.map((child) => (
                  <span key={child.thread.id} data-thread={child.thread.id}>
                    {child.thread.title}
                  </span>
                ))}
              </div>
            )),
          )
        }
      </RetiredThreads>,
    ),
  );
}

it('pages each date group independently in batches of ten without dropping or duplicating threads', async () => {
  await render();
  const groups = container.querySelectorAll('section');
  const ids = (group: Element) =>
    [...group.querySelectorAll('[data-thread]')].map((row) => row.getAttribute('data-thread'));
  expect(ids(groups[0])).toEqual(threads.slice(0, 10).map((thread) => thread.id));
  expect(ids(groups[1])).toEqual(threads.slice(23, 33).map((thread) => thread.id));
  await act(async () => groups[0].querySelector('button')!.click());
  expect(ids(groups[0])).toEqual(threads.slice(0, 20).map((thread) => thread.id));
  expect(ids(groups[1])).toHaveLength(10);
  await act(async () => groups[0].querySelector('button')!.click());
  expect(ids(groups[0])).toEqual(threads.slice(0, 23).map((thread) => thread.id));
  expect(groups[0].querySelector('button')).toBeNull();
  expect(groups[1].querySelector('button')).not.toBeNull();
});

it('renders date labels as headings, not competing collapse controls', async () => {
  await render();
  const heading = container.querySelector('h3')!;
  await act(async () => heading.click());
  expect(container.querySelectorAll('[data-thread]')).toHaveLength(20);
  expect(container.querySelector('[aria-expanded]')).toBeNull();
});

it('reveals the selected family beyond the first page and keeps its children attached', async () => {
  const child = { ...threads[22], id: 'child', parent: '22' };
  await render('child', [...threads, child]);
  expect(container.querySelector('[data-thread="22"] [data-thread="child"]')).not.toBeNull();
  expect(container.querySelectorAll('section')[0].querySelectorAll('[data-thread]')).toHaveLength(
    24,
  );
  expect(container.querySelectorAll('section')[1].querySelectorAll('[data-thread]')).toHaveLength(
    10,
  );
});
