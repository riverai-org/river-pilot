// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { THREAD_TOOLTIP_DELAY_MS } from '../src/ThreadTooltip';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { OpenThread, ThreadTitles } from '../src/hooks';
import { ThreadWaits, groupWaits, threadWaitLabel } from '../src/ThreadWaits';
import { applyMetadataEvent } from '../src/state';
import type { OutstandingRequest, Snapshot } from '../src/types';

const request: OutstandingRequest = {
  id: 'mirror-request',
  callerId: 'cluster',
  threadId: 'mirror',
  state: 'queued',
  summary: 'Enable the mirror and measure image pulls.',
};
const titles = { mirror: 'Image mirror', monitoring: '監視' };

const storage = new Map<string, string>();

beforeEach(() => {
  storage.clear();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
  });
});
afterEach(() => vi.unstubAllGlobals());

it('groups requests per thread with counts and the worst state', () => {
  const requests: OutstandingRequest[] = [
    request,
    { ...request, id: 'mirror-active', state: 'active' },
    { ...request, id: 'monitoring-queued', threadId: 'monitoring' },
    { ...request, id: 'mirror-late' },
  ];
  expect(groupWaits(requests, new Set())).toEqual([
    {
      threadId: 'mirror',
      state: 'active',
      requests: [
        { id: 'mirror-request', state: 'queued', summary: request.summary },
        { id: 'mirror-active', state: 'active', summary: request.summary },
        { id: 'mirror-late', state: 'queued', summary: request.summary },
      ],
    },
    {
      threadId: 'monitoring',
      state: 'queued',
      requests: [{ id: 'monitoring-queued', state: 'queued', summary: request.summary }],
    },
  ]);
  const blocked = groupWaits(requests, new Set(['mirror', 'monitoring']));
  expect(blocked[0].state).toBe('question');
  expect(blocked[0].requests.map((entry) => entry.state)).toEqual(['queued', 'question', 'queued']);
  expect(blocked[1].state).toBe('queued');
});

it('names unique target threads rather than counting requests', () => {
  expect(threadWaitLabel([request, { ...request, id: 'second' }], titles)).toBe(
    'Waiting on Image mirror',
  );
  expect(threadWaitLabel([request, { ...request, threadId: 'monitoring' }], titles)).toBe(
    'Waiting on Image mirror + 1 more',
  );
  expect(threadWaitLabel([request], {})).toBe('Waiting on Unavailable thread');
});

it('publishes queue and completion updates without losing thread metadata', () => {
  const state: Snapshot = { threads: [], items: [], queued: [], activity: {}, alerts: {} };
  const queued = applyMetadataEvent(state, {
    kind: 'queue',
    threadId: 'mirror',
    queued: [],
    outstandingRequests: [request],
  });
  expect(queued.outstandingRequests).toEqual([request]);
  const completed = applyMetadataEvent(queued, {
    kind: 'status',
    threadId: 'mirror',
    status: 'idle',
    outstandingRequests: [],
  });
  expect(completed.outstandingRequests).toEqual([]);
  expect(completed.alerts).toBe(state.alerts);
});

it('shows one chip per thread, opens the peer, expands to requests, and removes completed waits', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  const open = vi.fn();
  const render = (requests: OutstandingRequest[], names = titles, blocked = new Set<string>()) =>
    act(async () =>
      root.render(
        <OpenThread.Provider value={open}>
          <ThreadTitles.Provider value={names}>
            <ThreadWaits threadId="cluster" requests={requests} blocked={blocked} />
          </ThreadTitles.Provider>
        </OpenThread.Provider>,
      ),
    );
  const chips = () => [...container.querySelectorAll<HTMLButtonElement>('.thread-wait-chip')];
  try {
    await render([request, { ...request, id: 'second', state: 'active' }]);
    expect(chips().map((chip) => chip.textContent)).toEqual(['Image mirror×2']);
    const tooltip = document.getElementById(chips()[0].getAttribute('aria-describedby')!)!;
    expect(tooltip.querySelector('strong')?.textContent).toBe('Image mirror');
    expect([...tooltip.querySelectorAll(':scope > div')].map((line) => line.textContent)).toEqual([
      'Request active',
      'mirror-request · request queued',
      'second · request active',
    ]);
    expect(tooltip.querySelector('.thread-tooltip-warp')).toBeNull();
    expect(chips()[0].hasAttribute('title')).toBe(false);
    expect(chips()[0].dataset.state).toBe('active');
    expect(container.querySelector('[data-request-id]')).toBeNull();
    await act(async () => chips()[0].click());
    expect(open).toHaveBeenCalledWith('mirror');
    expect(container.querySelector('details')!.open).toBe(false);
    const details = container.querySelector('details')!;
    await act(async () => {
      details.open = true;
      details.dispatchEvent(new Event('toggle'));
    });
    expect(
      [...container.querySelectorAll('[data-request-id]')].map(
        (row) => (row as HTMLElement).dataset.requestId,
      ),
    ).toEqual(['mirror-request', 'second']);
    expect(container.textContent).toContain('Request queued');
    expect(container.querySelector('.thread-wait-summary')?.textContent).toBe(request.summary);
    expect(storage.get('river-pilot:thread-waits:cluster')).toBe('open');
    await render(
      [request, { ...request, id: 'second', state: 'active' }],
      titles,
      new Set(['mirror']),
    );
    expect(chips()[0].dataset.state).toBe('question');
    expect(chips()[0].querySelector('.thread-branch-attention')).not.toBeNull();
    expect(container.textContent).toContain('Waiting on a question');
    await render([request], { mirror: '', monitoring: '' });
    expect(chips()[0].disabled).toBe(true);
    expect(chips()[0].textContent).toBe('Unavailable thread');
    expect(chips()[0].title).toBe('Unavailable thread: mirror\nmirror-request · request queued');
    expect(tooltip.querySelector('strong')?.textContent).toBe('Unavailable thread: mirror');
    await render([]);
    expect(container.children).toHaveLength(0);
  } finally {
    await act(async () => root.unmount());
    container.remove();
  }
});

it('caps legacy titles in one row of chips and reveals the full title on hover and focus', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.useFakeTimers();
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  const title = 'Worker: implement the full feature and run every validation before reporting back';
  const showPopover = vi.fn();
  const hidePopover = vi.fn();
  try {
    await act(async () =>
      root.render(
        <OpenThread.Provider value={vi.fn()}>
          <ThreadTitles.Provider value={{ mirror: title, monitoring: 'Monitoring' }}>
            <ThreadWaits
              threadId="cluster"
              requests={[request, { ...request, id: 'other', threadId: 'monitoring' }]}
              blocked={new Set()}
            />
          </ThreadTitles.Provider>
        </OpenThread.Provider>,
      ),
    );
    const chip = container.querySelector<HTMLButtonElement>('.thread-wait-chip')!;
    const row = container.querySelector('.thread-wait-chips')!;
    expect(getComputedStyle(row).display).toBe('inline-flex');
    expect(getComputedStyle(row).flexWrap).toBe('nowrap');
    expect(getComputedStyle(chip).maxWidth).toBe('28ch');
    const label = chip.querySelector('span')!;
    expect(getComputedStyle(label).textOverflow).toBe('ellipsis');
    expect(getComputedStyle(label).overflow).toBe('hidden');
    expect(getComputedStyle(label).whiteSpace).toBe('nowrap');
    expect(label.textContent).toBe(title);
    const tooltip = document.getElementById(chip.getAttribute('aria-describedby')!)!;
    tooltip.showPopover = showPopover;
    tooltip.hidePopover = hidePopover;
    expect(tooltip.getAttribute('role')).toBe('tooltip');
    expect(tooltip.querySelector('strong')?.textContent).toBe(title);
    chip.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
    await act(async () => vi.advanceTimersByTime(THREAD_TOOLTIP_DELAY_MS));
    expect(showPopover).toHaveBeenCalledTimes(1);
    chip.dispatchEvent(new MouseEvent('mouseout', { bubbles: true }));
    expect(hidePopover).toHaveBeenCalledTimes(1);
    chip.focus();
    await act(async () => vi.advanceTimersByTime(THREAD_TOOLTIP_DELAY_MS));
    expect(showPopover).toHaveBeenCalledTimes(2);
  } finally {
    await act(async () => root.unmount());
    container.remove();
    style.remove();
    vi.useRealTimers();
  }
});

it('restores the saved expansion per thread', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  storage.set('river-pilot:thread-waits:cluster', 'open');
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  try {
    await act(async () =>
      root.render(
        <ThreadTitles.Provider value={titles}>
          <ThreadWaits threadId="cluster" requests={[request]} blocked={new Set()} />
        </ThreadTitles.Provider>,
      ),
    );
    expect(container.querySelector('details')!.open).toBe(true);
    expect(container.querySelector('[data-request-id="mirror-request"]')).not.toBeNull();
  } finally {
    await act(async () => root.unmount());
    container.remove();
  }
});
