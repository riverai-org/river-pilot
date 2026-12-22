// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import {
  OVERVIEW_PAGE,
  OverviewCards,
  OverviewThreads,
  overviewCounts,
  overviewRows,
  sortOverviewRows,
} from '../src/Overview';
import { openNeeds } from '../src/NeedsYou';
import type { NeedsHuman, Thread } from '../src/types';

const thread = (id: string, extra: Partial<Thread> = {}) =>
  ({
    id,
    title: `Thread ${id}`,
    model: 'gpt-5.5',
    status: 'idle',
    placement: 'active',
    unread: false,
    queuePaused: false,
    lastUsedAt: '2026-11-17T10:00:00Z',
    ...extra,
  }) as Thread;
const need = (kind: NeedsHuman['kind'], threadId: string, extra: Partial<NeedsHuman> = {}) =>
  ({
    id: `${kind}-${threadId}`,
    kind,
    dismissed: false,
    version: 'v1',
    title: 'Pick one',
    threadId,
    threadTitle: threadId,
    url: `thread:${threadId}`,
    since: '2026-11-17T10:00:00Z',
    ...extra,
  }) as NeedsHuman;

let container: HTMLElement;
let root: Root;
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
const listed = () =>
  [...container.querySelectorAll<HTMLElement>('tbody tr')].map((row) => row.dataset.thread);
const header = (column: string) =>
  container.querySelector<HTMLButtonElement>(`th[data-column="${column}"] button`)!;

it('orders threads by what needs attention, then by the newest used', () => {
  const threads = [
    thread('idle-old', { lastUsedAt: '2026-11-16T10:00:00Z' }),
    thread('idle-new'),
    thread('working', { status: 'running' }),
    thread('delegating', { status: 'delegating' }),
    thread('failed', { status: 'failed' }),
    thread('asking'),
    thread('retired', { placement: 'retired' }),
    thread('deleted', { deleted: true }),
  ];
  const rows = overviewRows(threads, [need('approval', 'asking')], () => 'This Mac');
  const order = sortOverviewRows(rows, { column: 'state', descending: false });
  expect(order.map((row) => row.thread.id)).toEqual([
    'asking',
    'failed',
    'working',
    'delegating',
    'idle-new',
    'idle-old',
  ]);
  expect(order[0].asking).toBe(true);
});

it('does not count a dismissed question as asking', () => {
  const [row] = overviewRows(
    [thread('a')],
    [need('question', 'a', { dismissed: true })],
    () => 'This Mac',
  );
  expect(row.asking).toBe(false);
});

it('counts working, needs you and waiting from the threads and needs it is given', () => {
  const threads = [
    thread('a', { status: 'running' }),
    thread('b', { status: 'running', waitingOnTools: true, runningTools: ['shell'] }),
    thread('c', { status: 'delegating' }),
    thread('d', { status: 'running', placement: 'retired' }),
  ];
  const needs = [need('question', 'a'), need('approval', 'b'), need('decision', 'c')];
  expect(overviewCounts(threads, needs)).toEqual({
    working: 2,
    onTools: 1,
    needsYou: 3,
    questions: 1,
    approvals: 1,
    waiting: 1,
  });
});

it('counts the same open needs as the sidebar badge when only decisions wait', () => {
  const needs = [
    need('decision', 'a'),
    need('decision', 'b'),
    need('decision', 'c', { dismissed: true }),
  ];
  expect(overviewCounts([thread('a'), thread('b')], needs).needsYou).toBe(2);
  expect(openNeeds(needs)).toHaveLength(2);
});

it('draws a bounded number of rows however many threads there are, and more on request', async () => {
  const threads = Array.from({ length: 320 }, (_, index) => thread(String(index)));
  await act(async () =>
    root.render(<OverviewThreads threads={threads} needs={[]} openThread={vi.fn()} />),
  );
  expect(listed()).toHaveLength(OVERVIEW_PAGE);
  await act(async () => container.querySelector<HTMLButtonElement>('.overview-more')!.click());
  expect(listed()).toHaveLength(OVERVIEW_PAGE * 2);
});

it('sorts by a clicked header, reverses on the second click, and marks the sorted column', async () => {
  const threads = [
    thread('b', { title: 'Beta', status: 'running' }),
    thread('a', { title: 'Alpha' }),
    thread('c', { title: 'Gamma', status: 'failed' }),
  ];
  await act(async () =>
    root.render(<OverviewThreads threads={threads} needs={[]} openThread={vi.fn()} />),
  );
  expect(listed()).toEqual(['c', 'b', 'a']);
  expect(header('state').closest('th')!.getAttribute('aria-sort')).toBe('ascending');
  await act(async () => header('title').click());
  expect(listed()).toEqual(['a', 'b', 'c']);
  expect(header('state').closest('th')!.hasAttribute('aria-sort')).toBe(false);
  await act(async () => header('title').click());
  expect(listed()).toEqual(['c', 'b', 'a']);
  expect(header('title').closest('th')!.getAttribute('aria-sort')).toBe('descending');
});

it('opens a thread from its row, and once from the title button that Enter presses', async () => {
  const openThread = vi.fn();
  await act(async () =>
    root.render(
      <OverviewThreads
        threads={[thread('a'), thread('b')]}
        needs={[]}
        activity={{ a: { edits: 1, added: 10, removed: 2, files: [] } }}
        openThread={openThread}
      />,
    ),
  );
  const row = (id: string) => container.querySelector<HTMLElement>(`tr[data-thread="${id}"]`)!;
  await act(async () => row('b').querySelector<HTMLElement>('[data-column="host"]')!.click());
  await act(async () => row('a').querySelector<HTMLButtonElement>('button')!.click());
  expect(openThread.mock.calls).toEqual([['b'], ['a']]);
  expect(row('a').querySelector('.added')!.textContent).toBe('+10');
  expect(row('b').querySelector('.added')).toBeNull();
});

it('gives the title the only unsized column, and a table wide enough that it cannot collapse', async () => {
  const sheet = document.createElement('style');
  sheet.textContent = readFileSync('src/overview.css', 'utf8');
  document.head.append(sheet);
  try {
    await act(async () =>
      root.render(
        <OverviewThreads
          threads={[thread('a', { title: 'Fix the rounding' })]}
          needs={[]}
          openThread={vi.fn()}
        />,
      ),
    );
    const cells = [...container.querySelectorAll<HTMLElement>('tbody tr > td')];
    const columns = cells.map((cell) => cell.dataset.column);
    expect(columns).toEqual(['indicator', 'title', 'state', 'host', 'model', 'changes', 'used']);
    expect(
      [...container.querySelectorAll<HTMLElement>('thead th')].map((cell) => cell.dataset.column),
    ).toEqual(columns);
    const style = (column: string) =>
      getComputedStyle(cells.find((cell) => cell.dataset.column === column)!);
    const width = (column: string) => parseFloat(style(column).width);
    const title = cells[1];
    expect(title.querySelector('button')!.textContent).toBe('Fix the rounding');
    expect(Number.isNaN(width('title'))).toBe(true);
    expect(style('title').display).not.toBe('none');
    expect(style('title').textOverflow).toBe('ellipsis');
    const sized = columns.filter((column) => column !== 'title').map((column) => width(column!));
    expect(sized.every((each) => each > 0)).toBe(true);
    // Indicator, state and last used never hide: what the table's floor leaves is the title's.
    const floor = parseFloat(getComputedStyle(container.querySelector('table')!).minWidth);
    const kept = width('indicator') + width('state') + width('used');
    expect(floor - kept).toBeGreaterThan(Math.max(...sized));
    // Last used and Changes have room for their labels and counts without clipping by default.
    expect(width('used')).toBeGreaterThanOrEqual(96);
    expect(width('changes')).toBeGreaterThanOrEqual(108);
    expect(getComputedStyle(container.querySelector('.overview-table')!).scrollbarGutter).toBe(
      'stable',
    );
  } finally {
    sheet.remove();
  }
});

it('opens the Inbox and Pull requests from their cards', async () => {
  const open = vi.fn();
  await act(async () =>
    root.render(
      <OverviewCards
        threads={[thread('a', { status: 'running' })]}
        needs={[need('question', 'a')]}
        prs={{ open: 4, green: 1 }}
        open={open}
      />,
    ),
  );
  const value = (stat: string) =>
    container.querySelector(`[data-stat="${stat}"] strong`)!.textContent;
  expect(['working', 'needs-you', 'waiting', 'prs-open'].map(value)).toEqual(['1', '1', '0', '4']);
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[data-stat="needs-you"]')!.click(),
  );
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[data-stat="prs-open"]')!.click(),
  );
  expect(open.mock.calls).toEqual([['inbox'], ['prs']]);
});
