// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { PlanIndex } from '../src/planStore';
import type { PlanSummary, Thread } from '../src/types';

vi.mock('../src/api', async () => {
  const { isLinkError, LinkError } = await import('../src/linkError');
  return { workflow: vi.fn(), act: vi.fn(), isLinkError, LinkError };
});

const { PlanList } = await import('../src/PlanList');

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root;
let container: HTMLDivElement;

beforeEach(() => {
  localStorage.clear();
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const thread = (id: string, title: string, extra: Partial<Thread> = {}) =>
  ({ id, title, status: 'idle', warp: null, ...extra }) as unknown as Thread;

const plan = (id: string, threadId: string, title: string, summary = ''): PlanSummary => ({
  id,
  threadId,
  kind: 'plan',
  title,
  summary,
  revision: 1,
  at: '2026-11-05T12:00:00Z',
  state: 'active',
});

const index: PlanIndex = {
  threads: [
    thread('relay', 'Relay reconnects'),
    thread('ios', 'River Pilot iOS lane'),
    thread('vm', 'Warm cache on the VM', { peerOnly: true }),
  ],
  plans: [
    plan('p1', 'relay', 'Backoff with jitter', 'Bound every relay wait'),
    plan('p2', 'ios', 'First TestFlight build', 'Signing and upload'),
    plan('p3', 'vm', 'Prefetch weights', 'Peer-owned plan'),
  ],
  warps: [],
};

function render(data = index) {
  act(() =>
    root.render(
      <PlanList
        index={data}
        error=""
        retry={() => {}}
        threadId="relay"
        open={() => {}}
        create={() => {}}
        delegate
      />,
    ),
  );
}

const search = () => container.querySelector<HTMLInputElement>('input[aria-label="Search plans"]')!;
const titles = () =>
  [...container.querySelectorAll('tbody tr td[data-column=title] strong')].map(
    (node) => node.textContent,
  );

function type(text: string) {
  act(() => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
    setter.call(search(), text);
    search().dispatchEvent(new Event('input', { bubbles: true }));
  });
}

it('filters plans by title, overview and owner thread title, case-insensitively', () => {
  render();
  expect(titles()).toEqual(['Backoff with jitter', 'First TestFlight build', 'Prefetch weights']);

  type('TESTFLIGHT');
  expect(titles()).toEqual(['First TestFlight build']);

  type('relay wait');
  expect(titles()).toEqual(['Backoff with jitter']);

  type('warm cache');
  expect(titles(), 'a peer-owned plan matches on its owner thread title').toEqual([
    'Prefetch weights',
  ]);
});

it('clears with Escape and with the clear button', () => {
  render();
  type('jitter');
  expect(titles()).toEqual(['Backoff with jitter']);

  const escape = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
  act(() => {
    search().dispatchEvent(escape);
  });
  expect(escape.defaultPrevented).toBe(true);
  expect(search().value).toBe('');
  expect(titles()).toHaveLength(3);

  const idle = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
  act(() => {
    search().dispatchEvent(idle);
  });
  expect(idle.defaultPrevented, 'an empty box leaves Escape to the pane').toBe(false);

  type('jitter');
  act(() =>
    container.querySelector<HTMLButtonElement>('button[aria-label="Clear search"]')!.click(),
  );
  expect(search().value).toBe('');
  expect(titles()).toHaveLength(3);
  expect(container.querySelector('button[aria-label="Clear search"]')).toBeNull();
});

it('says no plans match when the term matches nothing', () => {
  render();
  type('nothing like this');
  expect(titles()).toEqual([]);
  expect(container.textContent).toContain('No plans match');
  expect(container.textContent).not.toContain('No plans yet');
});

it('keeps focus in the search box when a plan with an open comment reappears', () => {
  render();
  const comment = () =>
    container.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Revision request for First TestFlight build"]',
    );
  act(() =>
    container
      .querySelector<HTMLButtonElement>('button[aria-label="Actions for First TestFlight build"]')!
      .click(),
  );
  act(() =>
    Array.from(document.querySelectorAll<HTMLButtonElement>('[role=menuitem]'))
      .find((b) => b.textContent === 'Comment…')!
      .click(),
  );
  expect(document.activeElement).toBe(comment());

  act(() => search().focus());
  type('jitter');
  expect(comment()).toBeNull();
  type('');
  expect(comment()).not.toBeNull();
  expect(document.activeElement).toBe(search());
});

it('lists files most recently edited first, sorts headers, saves columns, and ranks fuzzy matches', () => {
  const data = {
    ...index,
    plans: [
      { ...plan('b', 'ios', 'Newer file'), createdAt: '2026-11-10', at: '2026-11-10' },
      {
        ...plan('a', 'relay', 'Far traces'),
        revision: 2,
        createdAt: '2026-11-01',
        at: '2026-11-20',
      },
      { ...plan('c', 'vm', 'FTR notes'), createdAt: '2026-11-02', at: '2026-11-02' },
    ],
  };
  render(data);
  const headers = () => Array.from(container.querySelectorAll<HTMLElement>('th button'));
  expect(headers().map((b) => b.textContent)).toEqual(['Title', 'Warp', 'Created', 'Edited']);
  expect(container.querySelectorAll('tbody tr')).toHaveLength(3);
  expect(container.querySelector('th[aria-sort=descending]')?.textContent).toBe('Edited');
  expect(titles()).toEqual(['Far traces', 'Newer file', 'FTR notes']);
  act(() => headers()[0].click());
  expect(titles()).toEqual(['Far traces', 'FTR notes', 'Newer file']);
  act(() => headers()[0].click());
  expect(titles()).toEqual(['Newer file', 'FTR notes', 'Far traces']);
  act(() => container.querySelector<HTMLButtonElement>('[aria-label="Choose columns"]')!.click());
  act(() =>
    Array.from(container.querySelectorAll('fieldset label'))
      .find((l) => l.textContent === 'Warp')!
      .querySelector('input')!
      .click(),
  );
  expect(headers().map((b) => b.textContent)).not.toContain('Warp');
  act(() => root.render(null));
  render(data);
  expect(container.querySelector('td[data-column=warp]')).toBeNull();
  type('ftr');
  expect(titles()).toEqual(['FTR notes', 'Far traces']);
});
