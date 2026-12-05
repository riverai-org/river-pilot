// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { openUrl } from '@tauri-apps/plugin-opener';
import { workflow } from '../src/api';
import { prGroup, prSegments } from '../src/prGroups';
import { followPrIndex, type PrIndex } from '../src/prIndex';
import { prMergeTokens } from '../src/prMergeTokens';
import { PR_PAGE, PullRequestsPage } from '../src/PullRequestsPage';
import type { PullRequest } from '../src/types';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));
vi.mock('../src/api', () => ({ workflow: vi.fn() }));
vi.mock('../src/prIndex', () => ({ followPrIndex: vi.fn(() => () => {}) }));
vi.mock('../src/ThreadHeader', () => ({
  CopyValue: ({ children, value }: { children?: React.ReactNode; value: string }) => (
    <button data-copy={value}>{children ?? value}</button>
  ),
  refreshDetailsNow: vi.fn(),
}));

const pr = (number: number, threadId: string, extra: Partial<PullRequest> = {}) =>
  ({
    id: `pr-${number}`,
    threadId,
    url: `https://github.com/owner/repo/pull/${number}`,
    title: `Change ${number}`,
    number,
    state: 'OPEN',
    isDraft: false,
    headRefName: `branch-${number}`,
    baseRefName: 'main',
    reviewDecision: '',
    checks: 'passed',
    mergeable: 'MERGEABLE',
    mergedAt: null,
    lastCheckedAt: new Date().toISOString(),
    error: null,
    ...extra,
  }) as PullRequest;
const queued = { state: 'queued', position: 2, entryState: 'QUEUED', enqueuedAt: '' } as const;
const threads = [
  { id: 'a', title: 'First thread' },
  { id: 'b', title: 'Second thread' },
];

let container: HTMLElement;
let root: Root;
const openThread = vi.fn();
const fail = vi.fn();
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.mocked(workflow).mockResolvedValue(undefined);
  vi.mocked(openUrl).mockResolvedValue(undefined);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});
const show = async (index: PrIndex) => {
  vi.mocked(followPrIndex).mockImplementation((publish) => {
    publish(index);
    return () => {};
  });
  await act(async () => root.render(<PullRequestsPage openThread={openThread} fail={fail} />));
};
const rows = () => [...container.querySelectorAll<HTMLElement>('.prs-row')];
const numbers = () => rows().map((row) => row.querySelector('.prs-number')!.textContent);
const button = (text: string) =>
  [...container.querySelectorAll('button')].find((each) => each.textContent === text)!;
const press = (key: string) =>
  act(async () =>
    container
      .querySelector('.prs-list')!
      .dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true })),
  );

it('puts a pull request in the group its reported state names', () => {
  expect(prGroup(pr(1, 'a', { readyToMerge: true }))).toBe('ready');
  expect(prGroup(pr(2, 'a', { readyToMerge: true, mergeQueue: queued }))).toBe('flight');
  expect(prGroup(pr(3, 'a', { checks: 'failed' }))).toBe('blocked');
  expect(prGroup(pr(4, 'a', { reviewDecision: 'CHANGES_REQUESTED' }))).toBe('blocked');
  expect(prGroup(pr(5, 'a', { mergeable: 'CONFLICTING' }))).toBe('blocked');
  expect(prGroup(pr(6, 'a', { unresolvedReviews: 2 }))).toBe('blocked');
  expect(prGroup(pr(7, 'a', { checks: 'pending' }))).toBe('flight');
  expect(
    prGroup(pr(8, 'a', { autoMerge: { enabledAt: '', enabledBy: '', mergeMethod: 'SQUASH' } })),
  ).toBe('flight');
  expect(prGroup(pr(9, 'a', { reviewDecision: 'REVIEW_REQUIRED' }))).toBe('other');
  expect(prGroup(pr(10, 'a', { isDraft: true }))).toBe('other');
});

it('never calls a pull request ready or blocked against the words its row shows', () => {
  const cases = [
    pr(1, 'a', { readyToMerge: true }),
    pr(2, 'a', { checks: 'failed' }),
    pr(3, 'a', { checkDetails: [{ name: 'test', state: 'failed', link: '' }] }),
    pr(4, 'a', { reviewDecision: 'CHANGES_REQUESTED' }),
    pr(5, 'a', { mergeStateStatus: 'DIRTY' }),
    pr(6, 'a', { unresolvedReviews: 1 }),
    pr(7, 'a', { reviewDecision: 'REVIEW_REQUIRED' }),
    pr(8, 'a', { checks: 'pending' }),
  ];
  for (const each of cases) {
    const kinds = prMergeTokens(each).map((token) => token.kind);
    expect(prGroup(each) === 'ready').toBe(kinds.includes('ready'));
    if (prGroup(each) === 'blocked')
      expect(kinds.some((kind) => ['failed', 'review', 'merge'].includes(kind))).toBe(true);
  }
});

it('offers a segment only for a state some pull request is in', () => {
  const names = (prs: PullRequest[]) => prSegments(prs).map((segment) => segment.name);
  expect(names([])).toEqual(['Open']);
  expect(names([pr(1, 'a'), pr(2, 'a', { state: 'CLOSED' })])).toEqual(['Open', 'Closed']);
  expect(names([pr(1, 'a', { state: 'MERGED' }), pr(2, 'a', { state: 'CLOSED' })])).toEqual([
    'Open',
    'Merged',
    'Closed',
  ]);
});

it('lists open pull requests by group and shows the first one beside them', async () => {
  await show({
    threads,
    prs: [
      pr(1, 'a', { reviewDecision: 'REVIEW_REQUIRED' }),
      pr(2, 'b', { mergeQueue: queued }),
      pr(3, 'b', { checks: 'failed' }),
      pr(4, 'a', { readyToMerge: true }),
      pr(5, 'a', { state: 'MERGED' }),
    ],
  });
  expect(followPrIndex).toHaveBeenCalledWith(expect.any(Function), expect.any(Function), true);
  expect(
    [...container.querySelectorAll('.prs-group')].map((group) => [
      group.getAttribute('aria-label'),
      [...group.querySelectorAll('.prs-number')].map((number) => number.textContent),
    ]),
  ).toEqual([
    ['Ready to merge', ['#4']],
    ['Blocked', ['#3']],
    ['In flight', ['#2']],
    ['Not ready', ['#1']],
  ]);
  expect(
    [...container.querySelectorAll('.segmented button')].map((each) => each.textContent),
  ).toEqual(['Open', 'Merged']);
  const detail = container.querySelector<HTMLElement>('.prs-detail')!;
  expect(detail.dataset.pr).toBe(rows()[0].dataset.pr);
  expect(rows()[0].getAttribute('aria-selected')).toBe('true');
  expect(workflow).not.toHaveBeenCalled();
});

it('shows the selected pull request: its thread, branch, checks by name, and its actions', async () => {
  const checks = [
    { name: 'test', state: 'passed' as const, link: 'https://ci.example/test' },
    { name: 'typecheck', state: 'failed' as const, link: '' },
  ];
  await show({
    threads,
    prs: [
      pr(1, 'a', { readyToMerge: true }),
      pr(2, 'b', { checks: 'failed', checkDetails: checks }),
    ],
  });
  await act(async () => rows()[1].click());
  const detail = container.querySelector<HTMLElement>('.prs-detail')!;
  expect(detail.dataset.pr).toBe(rows()[1].dataset.pr);
  expect(detail.querySelector('[data-copy="branch-2"]')).not.toBeNull();
  expect(
    [...detail.querySelectorAll<HTMLElement>('.prs-checks li')].map((item) => [
      item.children[1].textContent,
      item.dataset.check,
    ]),
  ).toEqual([
    ['test', 'passed'],
    ['typecheck', 'failed'],
  ]);
  await act(async () => button('test').click());
  await act(async () => button('Open on GitHub').click());
  expect(vi.mocked(openUrl).mock.calls).toEqual([
    ['https://ci.example/test'],
    ['https://github.com/owner/repo/pull/2'],
  ]);
  expect(detail.querySelector('[data-copy="https://github.com/owner/repo/pull/2"]')).not.toBeNull();
  await act(async () => button('Open thread').click());
  expect(openThread.mock.calls).toEqual([['b']]);
  await act(async () => button('Detach').click());
  expect(vi.mocked(workflow).mock.calls).toEqual([
    ['b', 'detach_pr', { url: 'https://github.com/owner/repo/pull/2' }],
  ]);
});

it('moves the selection with the arrow keys and opens its thread on Enter', async () => {
  await show({ threads, prs: [pr(1, 'a', { readyToMerge: true }), pr(2, 'b'), pr(3, 'a')] });
  await press('ArrowDown');
  expect(rows().map((row) => row.getAttribute('aria-selected'))).toEqual([
    'false',
    'true',
    'false',
  ]);
  expect(document.activeElement).toBe(rows()[1]);
  await press('End');
  await press('ArrowDown');
  expect(document.activeElement).toBe(rows()[2]);
  await press('ArrowUp');
  await press('Enter');
  expect(openThread.mock.calls).toEqual([['b']]);
});

it('lists another state when its segment is chosen', async () => {
  await show({ threads, prs: [pr(1, 'a'), pr(2, 'b', { state: 'MERGED' })] });
  expect(numbers()).toEqual(['#1']);
  await act(async () => button('Merged').click());
  expect(numbers()).toEqual(['#2']);
  expect(container.querySelector('.prs-group h2')).toBeNull();
  expect(container.querySelector<HTMLElement>('.prs-detail')!.dataset.pr).toBe(
    rows()[0].dataset.pr,
  );
});

it('draws a bounded number of rows and more on request', async () => {
  const prs = Array.from({ length: PR_PAGE + 30 }, (_, index) => pr(index + 1, 'a'));
  await show({ threads, prs });
  expect(rows()).toHaveLength(PR_PAGE);
  await act(async () => button('Show 30 more').click());
  expect(rows()).toHaveLength(PR_PAGE + 30);
});

it('refreshes each owning thread once', async () => {
  await show({ threads, prs: [pr(1, 'a'), pr(2, 'b'), pr(3, 'b')] });
  await act(async () => button('Refresh').click());
  expect(vi.mocked(workflow).mock.calls.map(([thread, operation]) => [thread, operation])).toEqual([
    ['a', 'refresh_prs'],
    ['b', 'refresh_prs'],
  ]);
});

it('reports a failed read instead of showing it, and says the list is unavailable', async () => {
  const error = new Error('offline');
  vi.mocked(followPrIndex).mockImplementation((...follow) => {
    follow[1](error);
    return () => {};
  });
  await act(async () => root.render(<PullRequestsPage openThread={openThread} fail={fail} />));
  expect(fail).toHaveBeenCalledWith(error);
  expect(container.querySelector('[role="status"]')).not.toBeNull();
  expect(container.textContent).not.toContain('offline');
});
