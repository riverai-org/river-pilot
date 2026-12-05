// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { beforeEach, afterEach, expect, it, vi } from 'vitest';
import { openUrl } from '@tauri-apps/plugin-opener';
import { workflow } from '../src/api';
import { SETTLE_MAX_MS, SETTLE_MS, rowsStore, type Entry } from '../src/rows';
import { DETAILS_FLOOR_MS, useDetails } from '../src/ThreadHeader';
import {
  SidebarPullRequests,
  ThreadPullRequests,
  pullRequestStatus,
} from '../src/ThreadPullRequests';
import type { PullRequest } from '../src/types';

vi.mock('../src/api', () => ({ workflow: vi.fn() }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn(async () => {}) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));

const now = Date.parse('2026-10-03T01:00:00Z');
let seq = 0;
/** A batch of the daemon's log: each PR's row as written, or its id once the row is gone. */
const prsRows = (...prs: (PullRequest | string)[]) => ({
  entries: prs.map((pr) => {
    seq += 1;
    return typeof pr === 'string'
      ? { tbl: 'prs', key: pr, thread: 'one', seq, row: null }
      : { tbl: 'prs', key: pr.id, thread: pr.threadId, seq, row: { body: pr } };
  }),
  through: seq,
});
/** `prs` rows changed in the daemon's log, and the quiet window passed. */
const prsChanged = async (...prs: (PullRequest | string)[]) => {
  rowsStore.apply(prsRows(...prs));
  await vi.advanceTimersByTimeAsync(SETTLE_MS);
};
/** Every row was replaced, as a bootstrap does, and the quiet window passed. */
const rowsReplaced = async () => {
  rowsStore.invalidate();
  await vi.advanceTimersByTimeAsync(SETTLE_MS);
};
const fail = vi.fn();
let root: Root;
let container: HTMLDivElement;
function pr(number: number, patch: Partial<PullRequest> = {}): PullRequest {
  return {
    id: `pr-${number}`,
    threadId: 'one',
    url: `https://github.com/acme/river-pilot/pull/${number}`,
    title: `Feature ${number}`,
    number,
    state: 'OPEN',
    isDraft: false,
    headRefName: 'feature',
    headRefOid: 'abc',
    baseRefName: 'main',
    reviewDecision: '',
    checks: 'passed',
    mergeable: 'MERGEABLE',
    mergedAt: null,
    error: null,
    lastCheckedAt: new Date(now).toISOString(),
    ...patch,
  };
}

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  Object.assign(HTMLElement.prototype, { hidePopover: vi.fn() });
  vi.useFakeTimers();
  vi.setSystemTime(now);
  vi.clearAllMocks();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  Reflect.deleteProperty(HTMLElement.prototype, 'hidePopover');
  vi.useRealTimers();
});

async function render(prs: PullRequest[]) {
  const threads = ['one', 'two'].map((id) => ({ id, title: id }));
  vi.mocked(workflow).mockResolvedValue({ prs, threads });
  await act(async () =>
    root.render(
      <SidebarPullRequests fail={fail}>
        <ThreadPullRequests threadId="one" />
        <ThreadPullRequests threadId="two" />
      </SidebarPullRequests>,
    ),
  );
}

it.each([
  [{}, 'passed', false],
  [{ checks: 'failed' }, 'failed', false],
  [{ checks: 'pending' }, 'pending', false],
  [{ checks: 'pending', isDraft: true }, 'unknown', false],
  [{ checks: 'pending', lastCheckedAt: new Date(now - 121_000).toISOString() }, 'pending', true],
  [{ checks: 'pending', error: 'offline' }, 'pending', true],
  [{ checks: 'none' }, 'unknown', false],
  [{ isDraft: true }, 'unknown', false],
  [{ state: 'MERGED' }, 'merged', false],
  [{ state: 'CLOSED' }, 'closed', false],
  [{ state: 'CLOSED', lastCheckedAt: new Date(now - 121_000).toISOString() }, 'closed', true],
  [{ state: 'MERGED', lastCheckedAt: new Date(now - 121_000).toISOString() }, 'merged', false],
  [{ state: 'UNKNOWN' }, 'unknown', false],
  [{ error: 'offline' }, 'passed', true],
  [{ lastCheckedAt: '' }, 'passed', true],
  [{ lastCheckedAt: new Date(now - 121_000).toISOString() }, 'passed', true],
] as const)('distinguishes PR status %j', (patch, tone, stale) => {
  const status = pullRequestStatus(pr(1, patch), now);
  expect([status.tone, status.stale]).toEqual([tone, stale]);
});

it("keeps a PR chip's tone when its observation goes stale, and marks it stale", async () => {
  await render([pr(1, { checks: 'failed' })]);
  const icon = container.querySelector('.thread-pr-more .thread-pr-icon')!;
  expect(icon.classList.contains('failed')).toBe(true);
  expect(icon.classList.contains('stale')).toBe(false);
  await act(async () => vi.advanceTimersByTimeAsync(150_000));
  expect(container.querySelector('.thread-pr-more .thread-pr-icon')).toBe(icon);
  expect(icon.classList.contains('failed')).toBe(true);
  expect(icon.classList.contains('stale')).toBe(true);
});

it('keeps closed and draft states ahead of failed checks, and a stale one its last tone', () => {
  const checks = 'failed';
  for (const status of [
    pullRequestStatus(pr(1, { checks }), now, true),
    pullRequestStatus(pr(1, { checks, error: 'offline' }), now),
  ])
    expect([status.tone, status.stale]).toEqual(['failed', true]);
  expect(pullRequestStatus(pr(1, { checks, state: 'CLOSED' }), now).tone).toBe('closed');
  expect(pullRequestStatus(pr(1, { checks, isDraft: true }), now).tone).toBe('unknown');
});

it.each([
  [['failed', 'passed', 'pending', 'none'], 'failed'],
  [['passed', 'pending', 'none'], 'passed'],
  [['pending', 'none'], 'pending'],
  [['none', 'none'], 'unknown'],
] as const)(
  'prioritizes red, green, yellow, then gray for multiple PRs: %j',
  async (checks, tone) => {
    await render(checks.map((checks, index) => pr(index + 1, { checks })));
    expect(
      container.querySelector('.thread-pr-more .thread-pr-icon')?.classList.contains(tone),
    ).toBe(true);
  },
);

it('renders nothing for threads without attached PRs and uses one shared index request', async () => {
  await render([]);
  expect(container.children).toHaveLength(0);
  expect(workflow).toHaveBeenCalledExactlyOnceWith('', 'pr_index');
});

it('counts open PRs and drafts across repositories, excluding merged and closed PRs', async () => {
  const otherRepo = pr(1, { url: 'https://github.com/acme/sdk/pull/1' });
  await render([
    pr(9, { state: 'CLOSED' }),
    pr(8, { state: 'MERGED' }),
    pr(2, { isDraft: true }),
    otherRepo,
    pr(1),
    pr(3, { threadId: 'two' }),
    pr(4, { threadId: 'two', state: 'MERGED' }),
  ]);
  const groups = container.querySelectorAll('.thread-prs');
  expect(groups[0].querySelectorAll(':scope > a')).toHaveLength(0);
  expect(groups[0].querySelectorAll(':scope > button')).toHaveLength(1);
  expect(
    [...groups[0].querySelectorAll('.thread-pr-popover a')].map((link) =>
      link.getAttribute('href'),
    ),
  ).toEqual([pr(1).url, pr(2).url, otherRepo.url]);
  expect(groups[0].querySelector('.thread-pr-count')?.textContent).toBe('3');
  expect(groups[0].querySelector('.thread-pr-popover')?.textContent).toContain('Draft');
  expect(groups[1].querySelector('.thread-pr-count')).toBeNull();
  expect(groups[1].querySelector(':scope > a')).toBeNull();
  expect(groups[1].querySelector(':scope > button')).not.toBeNull();
  expect(groups[1].querySelector('.thread-pr-popover a')?.getAttribute('href')).toBe(pr(3).url);
});

it('hides the sidebar indicator when only historical PRs remain', async () => {
  await render([pr(1)]);
  expect(container.querySelector('a')).not.toBeNull();
  await act(async () =>
    prsChanged(pr(1, { state: 'MERGED' }), pr(2, { state: 'CLOSED', isDraft: true })),
  );
  expect(container.children).toHaveLength(0);
  expect(workflow).toHaveBeenCalledExactlyOnceWith('', 'pr_index');
});

it.each(['MERGED', 'CLOSED'])(
  'releases Escape and resets the menu when its last PR becomes %s',
  async (state) => {
    await render([pr(1)]);
    await act(async () => {
      container
        .querySelector('.thread-pr-popover')!
        .dispatchEvent(Object.assign(new Event('toggle'), { newState: 'open' }));
    });
    expect(container.querySelector('button')?.getAttribute('aria-expanded')).toBe('true');
    await act(async () => prsChanged(pr(1, { state })));
    expect(container.children).toHaveLength(0);
    const escape = new KeyboardEvent('keydown', { key: 'Escape', cancelable: true });
    window.dispatchEvent(escape);
    expect(escape.defaultPrevented).toBe(false);
    await act(async () => prsChanged(pr(1).id, pr(2)));
    expect(container.querySelector('button')?.getAttribute('aria-expanded')).toBe('false');
  },
);

it('caps the overlaid count without losing the full count or any PR links', async () => {
  await render(Array.from({ length: 100 }, (_, index) => pr(index + 1)));
  expect(container.querySelector('.thread-pr-count')?.textContent).toBe('99+');
  expect(container.querySelector('button')?.getAttribute('aria-label')).toBe(
    '100 open pull requests',
  );
  expect(container.querySelectorAll('.thread-pr-popover a')).toHaveLength(100);
});

it('opens a menu even for one PR, then opens the selected PR and surfaces opener failures', async () => {
  await render([pr(1)]);
  await act(async () => container.querySelector('button')!.click());
  expect(openUrl).not.toHaveBeenCalled();
  expect(container.querySelector('.thread-pr-popover a')?.getAttribute('href')).toBe(pr(1).url);
  await act(async () => container.querySelector('a')!.click());
  expect(openUrl).toHaveBeenCalledWith(pr(1).url);
  vi.mocked(openUrl).mockRejectedValueOnce(new Error('Cannot open browser'));
  await act(async () => container.querySelector('a')!.click());
  expect(fail).toHaveBeenCalledWith(expect.objectContaining({ message: 'Cannot open browser' }));
});

it('updates attached links after changes and marks an aging status stale without another event', async () => {
  await render([pr(1)]);
  const trigger = container.querySelector('.thread-pr-more')!;
  expect(container.querySelector('a')?.classList.contains('passed')).toBe(true);
  expect(trigger.getAttribute('aria-label')).toBe('1 open pull request');
  await act(async () => vi.advanceTimersByTime(150_000));
  expect(container.querySelector('a')?.classList.contains('passed')).toBe(true);
  expect(container.querySelector('a .thread-pr-icon')?.classList.contains('stale')).toBe(true);
  expect(trigger.getAttribute('aria-label')).toBe('1 open pull request · status stale');
  expect(trigger.getAttribute('title')).toBe('1 open pull request · status stale');
  await act(async () =>
    prsChanged(
      pr(1).id,
      pr(2, { checks: 'failed', lastCheckedAt: new Date(Date.now()).toISOString() }),
    ),
  );
  expect(container.querySelector('a')?.getAttribute('href')).toBe(pr(2).url);
  expect(container.querySelector('a')?.classList.contains('failed')).toBe(true);
  expect(workflow).toHaveBeenCalledExactlyOnceWith('', 'pr_index');
});

it('coalesces changes during an index request and then reads the latest attachments', async () => {
  await render([pr(1)]);
  let resolve!: (value: { prs: PullRequest[] }) => void;
  const response = new Promise<{ prs: PullRequest[] }>((done) => {
    resolve = done;
  });
  vi.mocked(workflow).mockReturnValueOnce(response).mockResolvedValue({ prs: [] });
  await act(async () => rowsReplaced());
  expect(workflow).toHaveBeenCalledTimes(2);
  await act(async () => {
    for (let index = 0; index < 10; index++) rowsStore.apply(prsRows(pr(1)));
    await vi.advanceTimersByTimeAsync(SETTLE_MS);
  });
  expect(workflow).toHaveBeenCalledTimes(2);
  await act(async () => resolve({ prs: [pr(1)] }));
  await act(async () => vi.advanceTimersByTimeAsync(SETTLE_MS));
  expect(workflow).toHaveBeenCalledTimes(3);
  expect(container.querySelector('a')).toBeNull();
});

it('retains links and their tone, marked stale, when index refresh fails', async () => {
  await render([pr(1)]);
  vi.mocked(workflow).mockRejectedValueOnce(new Error('PR index unavailable'));
  await act(async () => rowsReplaced());
  expect(container.querySelector('a')?.getAttribute('href')).toBe(pr(1).url);
  expect(container.querySelector('a')?.classList.contains('passed')).toBe(true);
  expect(container.querySelector('a .thread-pr-icon')?.classList.contains('stale')).toBe(true);
  expect(container.querySelector('.thread-pr-more')?.getAttribute('aria-label')).toBe(
    '1 open pull request · status stale',
  );
  expect(fail).toHaveBeenCalled();
});

const threads = Array.from({ length: 17 }, (_, n) => `thread-${n}`);
let floodSeq = 1_000_000;
const entry = (tbl: string, thread: string): Entry => ({
  tbl,
  key: tbl === 'items' ? JSON.stringify([thread, `item-${floodSeq}`]) : `${tbl}-${thread}`,
  thread,
  seq: floodSeq,
  row: { body: { id: `item-${floodSeq}`, threadId: thread, kind: 'assistant', state: 'complete' } },
});

it('churn on running threads and a changed PR refetch no index, and each open record once per quiet window', async () => {
  vi.mocked(workflow).mockImplementation(async (_thread: string, operation: string) =>
    operation === 'pr_index' ? { prs: [] } : { prs: [], stats: {} },
  );
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.useFakeTimers();
  const root = createRoot(document.createElement('div'));
  function Header({ id }: { id: string }) {
    useDetails(id);
    return null;
  }
  await act(async () =>
    root.render(
      <SidebarPullRequests fail={vi.fn()}>
        {threads.map((id) => (
          <ThreadPullRequests key={id} threadId={id} />
        ))}
        <Header id="thread-0" />
        <Header id="thread-1" />
      </SidebarPullRequests>,
    ),
  );
  const calls = (operation: string) =>
    vi.mocked(workflow).mock.calls.filter(([, op]) => op === operation).length;
  const before = { index: calls('pr_index'), details: calls('details') };

  for (let tick = 0; tick < 60; tick++) {
    floodSeq += 1;
    rowsStore.apply({
      entries: threads.flatMap((id) => [entry('threads', id), entry('items', id)]),
      through: floodSeq,
    });
    await act(async () => vi.advanceTimersByTimeAsync(50));
  }
  await act(async () => vi.advanceTimersByTimeAsync(SETTLE_MS));
  expect(calls('pr_index')).toBe(before.index);
  expect(calls('details')).toBe(before.details);

  // The same churn from a peer: its events and `river-pilot-changed` pass through.
  for (let tick = 0; tick < 60; tick++) {
    for (const threadId of threads) {
      rowsStore.peer({ threadId, changed: true });
      rowsStore.peer({ threadId, event: { kind: 'status', threadId, status: 'running' } });
    }
    await act(async () => vi.advanceTimersByTimeAsync(50));
  }
  await act(async () => vi.advanceTimersByTimeAsync(SETTLE_MS));
  expect(calls('pr_index')).toBe(before.index);
  const quietWindows = Math.ceil((60 * 50) / SETTLE_MAX_MS) + 1;
  expect(calls('details') - before.details).toBeLessThanOrEqual(2 * quietWindows);
  before.details = calls('details');

  floodSeq += 1;
  rowsStore.apply({
    entries: threads.flatMap((id) => [entry('events', id), entry('prs', id)]),
    through: floodSeq,
  });
  await act(async () => vi.advanceTimersByTimeAsync(SETTLE_MS));
  expect(calls('pr_index')).toBe(before.index);
  await act(async () => vi.advanceTimersByTimeAsync(DETAILS_FLOOR_MS));
  expect(calls('details') - before.details).toBe(2);
  await act(async () => root.unmount());
  vi.useRealTimers();
});
