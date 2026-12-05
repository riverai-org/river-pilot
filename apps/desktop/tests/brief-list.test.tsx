// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { BriefList } from '../src/BriefList';
import type { PlanIndex } from '../src/planStore';
import type { PlanSummary, Thread, Warp } from '../src/types';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root;
let container: HTMLDivElement;

beforeEach(() => {
  localStorage.clear();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

const thread = (id: string, title: string, warp: string | null) =>
  ({ id, title, status: 'idle', warp }) as unknown as Thread;

const artifact = (
  id: string,
  threadId: string,
  title: string,
  createdAt: string,
  at: string,
  kind: PlanSummary['kind'] = 'brief',
): PlanSummary => ({ id, threadId, kind, title, summary: '', revision: 1, at, createdAt });

const index: PlanIndex = {
  threads: [thread('chief', 'Chief of staff', 'w1'), thread('research', 'Research', null)],
  warps: [{ id: 'w1', name: 'Staff', color: 2 } as Warp],
  plans: [
    artifact('b1', 'chief', 'Hourly brief 09:00', '2026-11-24T09:00:00Z', '2026-11-24T09:05:00Z'),
    artifact('b2', 'research', 'Code documents', '2026-11-20T12:00:00Z', '2026-11-25T01:00:00Z'),
    artifact('b3', 'chief', 'Hourly brief 10:00', '2026-11-24T10:00:00Z', '2026-11-24T10:01:00Z'),
    artifact('p1', 'chief', 'A plan', '2026-11-25T00:00:00Z', '2026-11-25T00:00:00Z', 'plan'),
  ],
};

const titles = () =>
  [...container.querySelectorAll('.file-list-entry .brief-title')].map((cell) => cell.textContent);

it('lists only briefs, last edited first, and sorts by any column', () => {
  const open = vi.fn();
  act(() =>
    root.render(<BriefList index={index} error="" retry={vi.fn()} threadId="chief" open={open} />),
  );
  expect(titles()).toEqual(['Code documents', 'Hourly brief 10:00', 'Hourly brief 09:00']);
  expect(
    [...container.querySelectorAll('.file-list-entry [data-column="warp"]')].map(
      (cell) => cell.textContent,
    ),
  ).toEqual(['—', 'Staff', 'Staff']);

  const header = (label: string) =>
    [...container.querySelectorAll<HTMLButtonElement>('th button')].find(
      (button) => button.textContent === label,
    )!;
  act(() => header('Created').click());
  expect(titles()).toEqual(['Hourly brief 10:00', 'Hourly brief 09:00', 'Code documents']);
  act(() => header('Title').click());
  expect(titles()).toEqual(['Code documents', 'Hourly brief 09:00', 'Hourly brief 10:00']);

  const allThreads = [...container.querySelectorAll('label')]
    .find((label) => label.textContent?.includes('All threads'))!
    .querySelector('input')!;
  act(() => allThreads.click());
  expect(titles()).toEqual(['Hourly brief 09:00', 'Hourly brief 10:00']);

  act(() => container.querySelector<HTMLElement>('.file-list-entry')!.click());
  expect(open).toHaveBeenCalledWith(expect.objectContaining({ id: 'b1' }));
});

it('keeps the cached rows under a failed refresh and names unreachable hosts, each with Retry', () => {
  const retry = vi.fn();
  const partial = { ...index, unreachable: [{ name: 'vm-1', error: 'not answering' }] };
  act(() =>
    root.render(
      <BriefList index={partial} error="link down" retry={retry} threadId="chief" open={vi.fn()} />,
    ),
  );
  expect(container.querySelector('[role="alert"]')?.textContent).toContain('link down');
  expect(container.querySelector('[role="status"]')?.textContent).toContain('vm-1 unreachable');
  expect(titles()).toHaveLength(3);
  const retries = [...container.querySelectorAll('button')].filter(
    (b) => b.textContent === 'Retry',
  );
  expect(retries).toHaveLength(2);
  act(() => retries.forEach((button) => button.click()));
  expect(retry).toHaveBeenCalledTimes(2);
});
