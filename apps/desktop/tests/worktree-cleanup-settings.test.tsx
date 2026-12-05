// @vitest-environment jsdom
import { act, StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act as action, backend } from '../src/api';
import { RUN_POLL_MS, WorktreeCleanupSettings } from '../src/WorktreeCleanupSettings';
import { defaultConfig, type WorktreeCleanup, type WorktreeCleanupReport } from '../src/types';

vi.mock('../src/api', () => ({ act: vi.fn(), backend: vi.fn() }));

const report: WorktreeCleanupReport = {
  manual: false,
  startedAt: new Date(Date.now() - 12 * 60_000).toISOString(),
  finishedAt: new Date(Date.now() - 12 * 60_000).toISOString(),
  removed: 1,
  kept: 1,
  failed: 0,
  entries: [
    {
      path: '/work/repo-merged',
      branch: 'river-pilot/merged',
      threads: [{ id: 't1', title: 'Merged work' }],
      outcome: 'removed',
      reason: 'PR #12 merged',
      pullRequest: 'https://github.com/o/r/pull/12',
    },
    {
      path: '/work/repo-dirty',
      branch: 'river-pilot/dirty',
      threads: [{ id: 't2', title: 'Dirty work' }],
      outcome: 'kept',
      reason: 'Has uncommitted changes (2 files)',
    },
  ],
};

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  vi.useRealTimers();
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

const render = (current: WorktreeCleanup) =>
  act(async () =>
    root.render(
      <StrictMode>
        <WorktreeCleanupSettings current={current} />
      </StrictMode>,
    ),
  );

const choose = (select: HTMLSelectElement, value: string) =>
  act(async () => {
    select.value = value;
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });

it('is off by default and shows its details only once on', async () => {
  vi.mocked(backend).mockResolvedValue(null);
  vi.mocked(action).mockResolvedValue(undefined);
  await render(defaultConfig.worktreeCleanup!);
  const toggle = container.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
  expect(toggle.checked).toBe(false);
  expect(container.querySelector('select')).toBeNull();
  expect(container.textContent).not.toContain('Clean up now');
  await act(async () => toggle.click());
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { worktreeCleanup: { merged: true } },
  });
  await render({ ...defaultConfig.worktreeCleanup!, merged: true });
  expect(container.querySelectorAll('select')).toHaveLength(2);
  expect(container.textContent).toContain('Not checked yet');
});

it('saves the wait and the keep rule, and lists the last check with its reasons', async () => {
  vi.mocked(backend).mockImplementation(async (method) =>
    method === 'worktree_cleanup_report' ? report : null,
  );
  vi.mocked(action).mockResolvedValue(undefined);
  await render({ merged: true, afterHours: 24, keep: 'uncommittedChanges' });
  const [wait, keep] = [...container.querySelectorAll('select')];
  expect(wait.value).toBe('24');
  await choose(wait, '168');
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { worktreeCleanup: { afterHours: 168 } },
  });
  await choose(keep, 'anyLocalFiles');
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { worktreeCleanup: { keep: 'anyLocalFiles' } },
  });
  expect(container.textContent).toContain(
    'Last checked 12 minutes ago: 1 worktree removed, 1 kept.',
  );
  const rows = [...container.querySelectorAll('.worktree-cleanup-report li')];
  expect(rows.map((row) => row.getAttribute('data-outcome'))).toEqual(['removed', 'kept']);
  expect(rows[0].textContent).toContain('repo-merged');
  expect(rows[1].textContent).toContain('Has uncommitted changes (2 files)');
  expect(rows[1].textContent).toContain('Dirty work');
});

it('keeps a wait set in the file as its own choice', async () => {
  vi.mocked(backend).mockResolvedValue(null);
  await render({ merged: true, afterHours: 5, keep: 'uncommittedChanges' });
  const wait = container.querySelector('select')!;
  expect(wait.value).toBe('5');
  expect(wait.selectedOptions[0].textContent).toBe('5 hours');
});

it('runs a check in the background, shows its report once it lands, and keeps a refusal in the form', async () => {
  vi.useFakeTimers();
  let landed: WorktreeCleanupReport | null = null;
  vi.mocked(backend).mockImplementation(async (method) => {
    if (method === 'worktree_cleanup_report') return landed;
    throw new Error('Turn on Remove merged worktrees first');
  });
  await render({ merged: true, afterHours: 24, keep: 'uncommittedChanges' });
  const run = [...container.querySelectorAll('button')].find(
    (button) => button.textContent === 'Clean up now',
  )!;
  await act(async () => run.click());
  expect(backend).toHaveBeenCalledWith('worktree_cleanup_run', {});
  expect(container.querySelector('[role="alert"]')?.textContent).toContain('Turn on');
  vi.mocked(backend).mockImplementation(async (method) =>
    method === 'worktree_cleanup_report' ? landed : {},
  );
  await act(async () => run.click());
  expect(container.querySelector('[role="alert"]')).toBeNull();
  expect(container.textContent).toContain('Checking worktrees…');
  await act(async () => vi.advanceTimersByTimeAsync(RUN_POLL_MS));
  expect(container.textContent).toContain('Checking worktrees…');
  landed = report;
  await act(async () => vi.advanceTimersByTimeAsync(RUN_POLL_MS));
  expect(container.textContent).not.toContain('Checking worktrees…');
  expect(container.textContent).toContain('1 worktree removed');
});

it('says why the last check failed', async () => {
  vi.mocked(backend).mockResolvedValue({
    ...report,
    removed: 0,
    kept: 0,
    entries: [],
    error: 'git worktree list failed',
  });
  await render({ merged: true, afterHours: 24, keep: 'uncommittedChanges' });
  expect(container.textContent).toContain('failed: git worktree list failed');
});

it('shows a failed save in the form and the saved value again', async () => {
  vi.mocked(backend).mockResolvedValue(null);
  vi.mocked(action).mockRejectedValue(new Error('worktree cleanup patch rejected'));
  await render({ merged: true, afterHours: 24, keep: 'uncommittedChanges' });
  const wait = container.querySelector('select')!;
  await choose(wait, '72');
  expect(container.querySelector('[role="alert"]')?.textContent).toContain('patch rejected');
  expect(wait.value).toBe('24');
});
