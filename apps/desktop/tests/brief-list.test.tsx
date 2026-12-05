// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { BriefList } from '../src/BriefList';
import { resetBriefStateForTest } from '../src/briefState';
import type { PlanIndex } from '../src/planStore';
import { localTimestamp } from '../src/Timestamp';
import type { PlanSummary, Thread, Warp } from '../src/types';

vi.mock('../src/api', () => ({
  workflow: vi.fn(async () => ({})),
  isLinkError: () => false,
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root;
let container: HTMLDivElement;

beforeEach(() => {
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.mocked(workflow).mockReset();
  vi.mocked(workflow).mockResolvedValue({});
  localStorage.clear();
  resetBriefStateForTest();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const thread = (id: string, title: string, warp: string | null) =>
  ({ id, title, status: 'idle', warp }) as unknown as Thread;

const artifact = (
  id: string,
  threadId: string,
  title: string,
  createdAt: string,
  at: string,
  options: { kind?: PlanSummary['kind']; unread?: boolean; archived?: boolean } = {},
): PlanSummary => ({
  id,
  threadId,
  kind: options.kind ?? 'brief',
  title,
  summary: '',
  revision: 1,
  at,
  createdAt,
  unread: options.unread,
  archived: options.archived,
});

const index: PlanIndex = {
  threads: [thread('chief', 'Brief captain', 'w1'), thread('research', 'Research', null)],
  warps: [{ id: 'w1', name: 'Staff', color: 2 } as Warp],
  plans: [
    artifact('b1', 'chief', 'Hourly brief 09:00', '2026-11-24T09:00:00Z', '2026-11-24T09:05:00Z', {
      unread: true,
    }),
    artifact('b2', 'research', 'Code documents', '2026-11-20T12:00:00Z', '2026-11-25T01:00:00Z', {
      unread: false,
    }),
    artifact('b3', 'chief', 'Hourly brief 10:00', '2026-11-24T10:00:00Z', '2026-11-24T10:01:00Z', {
      unread: true,
    }),
    artifact('b4', 'chief', 'Old archived report', '2026-11-19T08:00:00Z', '2026-11-19T08:15:00Z', {
      unread: false,
      archived: true,
    }),
    artifact('p1', 'chief', 'A plan', '2026-11-25T00:00:00Z', '2026-11-25T00:00:00Z', {
      kind: 'plan',
    }),
  ],
};

const titles = () =>
  [...container.querySelectorAll('.file-list-entry .brief-title')].map((cell) => cell.textContent);

const filterButton = (label: string) =>
  [...container.querySelectorAll<HTMLButtonElement>('.brief-filters button')].find((button) =>
    button.textContent?.startsWith(label),
  )!;

const archivedToggle = () =>
  container.querySelector<HTMLButtonElement>('button.brief-archive-toggle')!;

it('lists active briefs newest first with Warp, Thread, Title, and Time columns, aligned SVG sort chevron, and thread filter', () => {
  const open = vi.fn();
  const openInNewTab = vi.fn();
  act(() =>
    root.render(
      <BriefList
        index={index}
        error=""
        retry={vi.fn()}
        threadId="chief"
        open={open}
        openInNewTab={openInNewTab}
      />,
    ),
  );
  expect(titles()).toEqual(['Code documents', 'Hourly brief 10:00', 'Hourly brief 09:00']);
  // Briefs header matches PlanList's `.index-heading` icon + h1 format.
  const pageHeader = container.querySelector('.brief-list > .index-heading');
  expect(pageHeader?.querySelector('h1')?.textContent).toBe('Briefs');
  expect(pageHeader?.querySelector('h1 > svg.brief-index-icon')).not.toBeNull();
  const columnLabels = [...container.querySelectorAll<HTMLButtonElement>('th button')].map(
    (b) => b.querySelector('span')?.textContent,
  );
  expect(columnLabels).toEqual(['Warp', 'Thread', 'Title', 'Time']);
  expect(
    [...container.querySelectorAll('.file-list-entry [data-column="warp"]')].map(
      (cell) => cell.textContent,
    ),
  ).toEqual(['—', 'Staff', 'Staff']);
  expect(
    [...container.querySelectorAll('.file-list-entry [data-column="thread"]')].map(
      (cell) => cell.textContent,
    ),
  ).toEqual(['Research', 'Brief captain', 'Brief captain']);
  // Single Time column includes the clock time of day and renders an inline SVG sort icon.
  expect(container.querySelector('.file-list-entry [data-column="at"] time')?.textContent).toBe(
    localTimestamp('2026-11-25T01:00:00Z', 'datetime'),
  );
  const timeHeader = container.querySelector('th[aria-sort="descending"]')!;
  expect(timeHeader.querySelector('.file-list-sort-icon')).not.toBeNull();

  // Unread titles carry `.is-unread`; read titles do not.
  const titleSpans = [...container.querySelectorAll('.file-list-entry .brief-title')];
  expect(titleSpans[0].classList.contains('is-unread')).toBe(false);
  expect(titleSpans[1].classList.contains('is-unread')).toBe(true);

  const header = (label: string) =>
    [...container.querySelectorAll<HTMLButtonElement>('th button')].find(
      (button) => button.querySelector('span')?.textContent === label,
    )!;
  act(() => header('Title').click());
  expect(titles()).toEqual(['Code documents', 'Hourly brief 09:00', 'Hourly brief 10:00']);
  act(() => header('Time').click());
  expect(titles()).toEqual(['Code documents', 'Hourly brief 10:00', 'Hourly brief 09:00']);

  const allThreads = [...container.querySelectorAll('label')]
    .find((label) => label.textContent?.includes('All threads'))!
    .querySelector('input')!;
  act(() => allThreads.click());
  expect(titles()).toEqual(['Hourly brief 10:00', 'Hourly brief 09:00']);

  // Ordinary row click opens in-place; Cmd-click opens in a new tab.
  const firstRow = container.querySelector<HTMLElement>('.file-list-entry')!;
  act(() => firstRow.click());
  expect(open).toHaveBeenCalledWith(expect.objectContaining({ id: 'b3' }), ['b3', 'b1']);
  act(() => firstRow.dispatchEvent(new MouseEvent('click', { bubbles: true, metaKey: true })));
  expect(openInNewTab).toHaveBeenCalledWith(expect.objectContaining({ id: 'b3' }), ['b3', 'b1']);

  // Re-enable All threads and verify unknown threads sort last (like missing Warps), not first.
  act(() => allThreads.click());
  const withUnknown: PlanIndex = {
    ...index,
    plans: [
      ...index.plans,
      artifact(
        'b-missing-owner',
        'gone-thread',
        'Orphan brief',
        '2026-11-22T10:00:00Z',
        '2026-11-22T10:00:00Z',
      ),
    ],
  };
  act(() =>
    root.render(
      <BriefList
        index={withUnknown}
        error=""
        retry={vi.fn()}
        threadId="chief"
        open={open}
        openInNewTab={openInNewTab}
      />,
    ),
  );
  act(() => header('Thread').click());
  expect(
    [...container.querySelectorAll('.file-list-entry [data-column="thread"]')].map(
      (cell) => cell.textContent,
    ),
  ).toEqual(['Brief captain', 'Brief captain', 'Research', '—']);
  act(() => header('Thread').click());
  expect(
    [...container.querySelectorAll('.file-list-entry [data-column="thread"]')].map(
      (cell) => cell.textContent,
    ),
  ).toEqual(['Research', 'Brief captain', 'Brief captain', '—']);

  // Typing a search query ranks by fuzzy score and hides the sort chevron.
  const searchInput = container.querySelector<HTMLInputElement>('input[type="search"]')!;
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  act(() => {
    setter.call(searchInput, 'Hourly');
    searchInput.dispatchEvent(new Event('input', { bubbles: true }));
  });
  expect(container.querySelector('.file-list-sort-icon')).toBeNull();
});

it('separates Archived from [All | Unread], removes the mail read/unread icon, and supports row icon actions', async () => {
  const referenceBrief = vi.fn();
  const openInNewTab = vi.fn();
  act(() =>
    root.render(
      <BriefList
        index={index}
        error=""
        retry={vi.fn()}
        threadId="chief"
        open={vi.fn()}
        openInNewTab={openInNewTab}
        referenceBrief={referenceBrief}
      />,
    ),
  );
  // No three-dots menu button, no mail read/unread row icon, and no "Open Brief captain" action.
  expect(container.querySelector('button[aria-haspopup="menu"]')).toBeNull();
  expect(container.querySelector('button[aria-label*="as read"]')).toBeNull();
  expect(container.querySelector('button[aria-label*="as unread"]')).toBeNull();
  expect(container.textContent).not.toContain('Open Brief captain');

  // [All | Unread] segmented filter is separated from the standalone Archived toggle button.
  expect(container.querySelectorAll('.brief-filters button')).toHaveLength(2);
  expect(filterButton('All').textContent).toContain('3');
  expect(filterButton('Unread').textContent).toContain('2');
  expect(archivedToggle().textContent).toContain('Archived');
  expect(archivedToggle().textContent).toContain('1');
  expect(archivedToggle().closest('.brief-filters')).toBeNull();

  act(() => filterButton('Unread').click());
  expect(titles()).toEqual(['Hourly brief 10:00', 'Hourly brief 09:00']);

  // Clicking Archived enters Archived view; clicking Archived again returns to previous active filter (Unread).
  act(() => archivedToggle().click());
  expect(archivedToggle().getAttribute('aria-pressed')).toBe('true');
  expect(filterButton('Unread').getAttribute('aria-pressed')).toBe('false');
  expect(titles()).toEqual(['Old archived report']);

  // Unarchive b4 via inline icon button.
  await act(async () =>
    container
      .querySelector<HTMLButtonElement>('button[aria-label="Unarchive Old archived report"]')!
      .click(),
  );
  expect(workflow).toHaveBeenCalledWith('chief', 'set_brief_state', {
    id: 'b4',
    archived: false,
  });

  // Toggling Archived off returns to Unread, then switching to All shows all active briefs.
  act(() => archivedToggle().click());
  expect(filterButton('Unread').getAttribute('aria-pressed')).toBe('true');
  act(() => filterButton('All').click());

  act(() =>
    container
      .querySelector<HTMLButtonElement>('button[aria-label="Link Code documents to chat"]')!
      .click(),
  );
  expect(referenceBrief).toHaveBeenCalledWith(expect.objectContaining({ id: 'b2' }));

  act(() =>
    container
      .querySelector<HTMLButtonElement>('button[aria-label="Open Code documents in new tab"]')!
      .click(),
  );
  expect(openInNewTab).toHaveBeenCalledWith(
    expect.objectContaining({ id: 'b2' }),
    expect.arrayContaining(['b2', 'b3', 'b1']),
  );
});

it('supports row selection checkboxes, Select all (with indeterminate state), and bulk Archive/Mark read/Mark unread', async () => {
  const open = vi.fn();
  act(() =>
    root.render(<BriefList index={index} error="" retry={vi.fn()} threadId="chief" open={open} />),
  );
  const selectAll = container.querySelector<HTMLInputElement>('input[aria-label="Select all"]')!;
  const b2Check = container.querySelector<HTMLInputElement>(
    'input[aria-label="Select Code documents"]',
  )!;
  const b3Check = container.querySelector<HTMLInputElement>(
    'input[aria-label="Select Hourly brief 10:00 (unread)"]',
  )!;

  // Selecting one row does not open the brief and sets Select all to indeterminate.
  act(() => b2Check.click());
  expect(open).not.toHaveBeenCalled();
  expect(selectAll.checked).toBe(false);
  expect(selectAll.indeterminate).toBe(true);
  expect(container.querySelector('.brief-bulk-count')?.textContent).toBe('1 selected');

  // Bulk Mark unread on read brief b2.
  const bulkButton = (label: string) =>
    [...container.querySelectorAll<HTMLButtonElement>('.brief-bulk-actions button')].find(
      (b) => b.textContent === label,
    )!;
  await act(async () => bulkButton('Mark unread').click());
  expect(workflow).toHaveBeenCalledWith('research', 'set_brief_state', { id: 'b2', unread: true });
  expect(container.querySelector('.brief-bulk-actions')).toBeNull();

  // Select all checks every visible row; bulk Mark read updates ONLY the 2 unread briefs (b1, b3),
  // skipping already-read b2, and restores keyboard focus instead of dropping to document.body.
  vi.mocked(workflow).mockClear();
  act(() => selectAll.click());
  expect(selectAll.checked).toBe(true);
  expect(selectAll.indeterminate).toBe(false);
  expect(b3Check.checked).toBe(true);
  expect(container.querySelector('.brief-bulk-count')?.textContent).toBe('3 selected');
  const markReadBtn = bulkButton('Mark read');
  markReadBtn.focus();
  await act(async () => markReadBtn.click());
  await act(async () => {
    await new Promise((resolve) => requestAnimationFrame(() => resolve(undefined)));
  });
  expect(document.activeElement).not.toBe(document.body);
  expect(workflow).toHaveBeenCalledTimes(2);
  expect(workflow).toHaveBeenCalledWith('chief', 'set_brief_state', { id: 'b1', unread: false });
  expect(workflow).toHaveBeenCalledWith('chief', 'set_brief_state', { id: 'b3', unread: false });

  // Search scopes Select all and bulk Archive strictly to visible matching rows.
  vi.mocked(workflow).mockClear();
  const searchInput = container.querySelector<HTMLInputElement>('input[type="search"]')!;
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  act(() => {
    setter.call(searchInput, 'Hourly');
    searchInput.dispatchEvent(new Event('input', { bubbles: true }));
  });
  act(() => selectAll.click());
  expect(container.querySelector('.brief-bulk-count')?.textContent).toBe('2 selected');
  await act(async () => bulkButton('Archive').click());
  expect(workflow).toHaveBeenCalledTimes(2);
  expect(workflow).toHaveBeenCalledWith('chief', 'set_brief_state', { id: 'b3', archived: true });
  expect(workflow).toHaveBeenCalledWith('chief', 'set_brief_state', { id: 'b1', archived: true });
});

it('falls back to localStorage when an older daemon does not support set_brief_state', async () => {
  const legacyIndex: PlanIndex = {
    ...index,
    plans: index.plans.map((plan) =>
      plan.id === 'b2' ? { ...plan, unread: undefined, archived: undefined } : plan,
    ),
  };
  vi.mocked(workflow).mockRejectedValueOnce(
    new Error('Unknown River Pilot operation: set_brief_state'),
  );
  act(() =>
    root.render(
      <BriefList index={legacyIndex} error="" retry={vi.fn()} threadId="chief" open={vi.fn()} />,
    ),
  );
  await act(async () =>
    container
      .querySelector<HTMLButtonElement>('button[aria-label="Archive Code documents"]')!
      .click(),
  );
  expect(titles()).toEqual(['Hourly brief 10:00', 'Hourly brief 09:00']);
  act(() => archivedToggle().click());
  expect(titles()).toEqual(['Code documents', 'Old archived report']);
});

it('resizes only left fixed columns (Warp and Thread), ignores stale Time widths, and resets on double-click', () => {
  // Stale Time width persisted by an older build must be ignored because Time is not resizable.
  localStorage.setItem('river-pilot-brief-hidden-columns-widths', JSON.stringify({ at: 260 }));
  act(() =>
    root.render(
      <BriefList index={index} error="" retry={vi.fn()} threadId="chief" open={vi.fn()} />,
    ),
  );
  const headers = [...container.querySelectorAll<HTMLTableCellElement>('th')];
  // Column 0 is the Select-all checkbox column; Warp, Thread, Title, Time follow.
  const warpHeader = headers[1];
  const threadHeader = headers[2];
  const titleHeader = headers[3];
  const timeHeader = headers[4];
  expect(warpHeader.querySelector('.file-list-resize')).not.toBeNull();
  expect(threadHeader.querySelector('.file-list-resize')).not.toBeNull();
  expect(titleHeader.querySelector('.file-list-resize')).toBeNull();
  // Time sits to the right of the flexible Title column, so it has no resize handle and keeps its default width.
  expect(timeHeader.querySelector('.file-list-resize')).toBeNull();
  expect(timeHeader.style.width).toBe('124px');

  warpHeader.getBoundingClientRect = () => DOMRect.fromRect({ x: 0, y: 0, width: 104, height: 26 });
  const handle = warpHeader.querySelector<HTMLSpanElement>('.file-list-resize')!;

  // Secondary button press is ignored.
  act(() => {
    handle.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 2, clientX: 104 }));
    window.dispatchEvent(new MouseEvent('pointermove', { bubbles: true, clientX: 250 }));
    window.dispatchEvent(new MouseEvent('pointerup', { bubbles: true, clientX: 250 }));
  });
  expect(warpHeader.style.width).toBe('104px');

  act(() => {
    handle.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0, clientX: 104 }));
    window.dispatchEvent(new MouseEvent('pointermove', { bubbles: true, clientX: 220 }));
    window.dispatchEvent(new MouseEvent('pointerup', { bubbles: true, clientX: 220 }));
  });
  expect(warpHeader.style.width).toBe('220px');
  expect(JSON.parse(localStorage.getItem('river-pilot-brief-hidden-columns-widths')!)).toEqual({
    at: 260,
    warp: 220,
  });

  act(() => {
    handle.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
  });
  expect(warpHeader.style.width).toBe('232px');

  act(() => {
    handle.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
  });
  expect(warpHeader.style.width).toBe('104px');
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
