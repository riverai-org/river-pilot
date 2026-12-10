// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { openUrl } from '@tauri-apps/plugin-opener';
import { Activity } from '../src/Activity';
import { historyReport } from '../src/lab/fixtures/history';
import type { Thread } from '../src/types';
import { workSummary } from '../src/workLog';

const threads = [
  { id: 'a', title: 'Welcome', warp: null },
  { id: 'b', title: 'Fix formatDuration rounding', warp: null },
  { id: 'c', title: 'Explain the extrema search', warp: null },
  { id: 'd', title: 'Tide table JSON output', warp: null },
] as Thread[];
const report = historyReport(threads);
const copied = vi.hoisted(() => ({ text: '' }));

vi.mock('../src/api', () => ({ workflow: vi.fn(async () => report) }));
vi.mock('../src/rows', () => ({ watchRows: () => () => {} }));
vi.mock('../src/clipboard', () => ({
  copyText: vi.fn(async (text: string) => {
    copied.text = text;
  }),
}));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));

let root: Root;
let view: HTMLElement;
const select = vi.fn();

beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  view = document.createElement('div');
  document.body.append(view);
  root = createRoot(view);
  await act(async () =>
    root.render(
      <Activity
        select={select}
        dates={{ from: '2026-11-10', to: '2026-11-16' }}
        setDates={() => {}}
      />,
    ),
  );
});
afterEach(async () => {
  await act(async () => root.unmount());
  view.remove();
  vi.unstubAllGlobals();
});

const rows = () => [...view.querySelectorAll('.work-entry')];
const days = () => [...view.querySelectorAll('.work-day')];
const button = (within: Element, name: string) =>
  [...within.querySelectorAll('button')].find((item) => item.textContent === name)!;
const click = (target: Element) =>
  act(async () => {
    target.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  });
async function search(value: string) {
  const input = view.querySelector<HTMLInputElement>('input[type="search"]')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

it('lists results under their day, newest day first, and opens the thread of a row', async () => {
  expect(days().map((day) => day.querySelectorAll('.work-entry').length)).toEqual([2, 3, 2]);
  expect(days().map((day) => day.querySelectorAll('.work-pr').length)).toEqual([0, 2, 0]);
  await click(rows()[0].querySelector('.work-owner')!);
  expect(select).toHaveBeenCalledWith('c');
});

it('filters rows as the search field changes and says when nothing matches', async () => {
  await search('tide table');
  expect(rows()).toHaveLength(2);
  expect(view.querySelector('.work-empty')).toBeNull();
  await search('no such result');
  expect(rows()).toHaveLength(0);
  expect(view.querySelector('.work-results .work-empty')).not.toBeNull();
  await search('');
  expect(rows()).toHaveLength(7);
});

it('offers only the kinds in the data and narrows to the chosen one', async () => {
  const kinds = view.querySelector('.work-filters [role="group"]')!;
  // All, then the six result kinds and merges that the report holds.
  expect(kinds.querySelectorAll('button')).toHaveLength(8);
  await click(button(kinds, 'Merges'));
  expect(rows()).toHaveLength(1);
  expect(button(kinds, 'Merges').getAttribute('aria-pressed')).toBe('true');
  await search('formatDuration');
  expect(rows()).toHaveLength(1);
  await click(button(kinds, 'Bugs'));
  expect(rows().map((row) => row.querySelector('.work-owner')?.textContent)).toEqual([
    'Fix formatDuration rounding',
  ]);
});

it('previews the text that Copy for summary puts on the clipboard', async () => {
  const preview = view.querySelector('.work-preview pre')!;
  await click(button(view, 'Copy for summary'));
  expect(copied.text).toBe(workSummary(report));
  expect(preview.textContent).toBe(copied.text);
  await search('tide table');
  expect(preview.textContent).toBe(copied.text);
});

it('opens merged PR pills and evidence URLs in the browser without toggling details', async () => {
  vi.mocked(openUrl).mockClear();
  const prLink = view.querySelector<HTMLAnchorElement>('a.work-pr')!;
  const details = prLink.closest('details')!;
  expect(prLink.getAttribute('rel')).toBe('noopener noreferrer');
  expect(details.open).toBe(false);
  await click(prLink);
  expect(openUrl).toHaveBeenCalledExactlyOnceWith(prLink.getAttribute('href'));
  expect(details.open).toBe(false);

  // Clicking the thread owner button inside summary opens the thread without toggling details.
  const ownerButton = details.querySelector<HTMLButtonElement>('.work-owner')!;
  expect(ownerButton.type).toBe('button');
  await click(ownerButton);
  expect(details.open).toBe(false);

  // Evidence URLs render as semantic links with safe rel attributes.
  const evidenceLink = details.querySelector<HTMLAnchorElement>(
    '.work-evidence a.work-evidence-link',
  )!;
  expect(evidenceLink.getAttribute('rel')).toBe('noopener noreferrer');
  await click(evidenceLink);
  expect(openUrl).toHaveBeenLastCalledWith(evidenceLink.getAttribute('href'));
});
