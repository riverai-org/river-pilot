import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from '../src/api';
import { canRestore, restoreThreads, resumeThread, ResumeThread } from '../src/SessionRestore';
import type { Thread } from '../src/types';

vi.mock('../src/api', () => ({ act: vi.fn() }));

const thread = (id: string, patch: Partial<Thread> = {}): Thread => ({
  id,
  title: id,
  cwd: '/repo',
  model: 'test',
  effort: '',
  window: 0,
  contextWindow: null,
  instructions: '',
  placement: 'active',
  hold: '',
  position: 0,
  draft: '',
  document: '',
  scroll: 0,
  status: 'disconnected',
  unread: false,
  untitled: false,
  queuePaused: true,
  warp: null,
  ...patch,
});

beforeEach(() => vi.resetAllMocks());

describe('session restore', () => {
  it('offers interrupted active and backlog threads, including unfinished children and quota-cooled persistent threads', () => {
    expect(canRestore(thread('active'))).toBe(true);
    expect(canRestore(thread('backlog', { placement: 'backlog' }))).toBe(true);
    expect(canRestore(thread('child', { parent: 'parent', delegation: 'working' }))).toBe(true);
    expect(
      canRestore(
        thread('quota', {
          status: 'failed',
          persistent: { tickSecs: 3600, failures: 1, retryAfter: '2030-01-01T05:00:00Z' },
          sleep: {
            until: '2030-01-01T05:00:00Z',
            reminder: 'tick',
            pending: false,
            tick: true,
          },
        }),
      ),
    ).toBe(true);
    expect(
      canRestore(
        thread('quota-sleeping', {
          status: 'failed',
          persistent: { tickSecs: 3600, failures: 1, retryAfter: '2030-01-01T05:00:00Z' },
          sleep: {
            until: '2030-01-01T05:00:00Z',
            reminder: 'Check back',
            pending: false,
            tick: false,
          },
        }),
      ),
    ).toBe(false);
  });

  it.each<Partial<Thread>>([
    { status: 'idle' },
    { status: 'running' },
    { status: 'waiting' },
    { status: 'delegating' },
    { status: 'failed' },
    { status: 'killed' },
    { placement: 'retired' },
    { hold: 'Leave this alone' },
    { sleep: { until: '2030-01-01T00:00:00Z', reminder: 'Later', pending: false } },
    { setup: { state: 'preparing', detail: 'Preparing checkout' } },
    { setup: { state: 'failed', detail: 'Checkout failed' } },
    { delegation: 'finished' },
  ])('leaves ineligible threads alone: %j', (patch) => {
    expect(canRestore(thread('skip', patch))).toBe(false);
  });

  it('offers an individual resume only while the thread is eligible', () => {
    const render = (value: Thread) =>
      renderToStaticMarkup(createElement(ResumeThread, { thread: value, fail: vi.fn() }));
    expect(render(thread('old'))).toContain('aria-label="Resume thread"');
    expect(render(thread('old', { status: 'running' }))).toBe('');
    expect(render(thread('old', { hold: 'Wait' }))).toBe('');
    expect(act).not.toHaveBeenCalled();
  });

  it('shares an in-flight request between bulk restore and individual resume', async () => {
    let finish: () => void = () => {};
    vi.mocked(act).mockImplementationOnce(() => new Promise<void>((resolve) => (finish = resolve)));
    const restored = vi.fn();
    const bulk = restoreThreads([thread('shared')], restored);
    const single = resumeThread('shared');
    expect(act).toHaveBeenCalledTimes(1);
    finish();
    await single;
    expect(await bulk).toEqual([]);
    expect(restored).toHaveBeenCalledWith('shared');
  });

  it('allows retrying a failed resume', async () => {
    vi.mocked(act).mockRejectedValueOnce(new Error('Not connected')).mockResolvedValueOnce(null);
    await expect(resumeThread('retry')).rejects.toThrow('Not connected');
    await resumeThread('retry');
    expect(act).toHaveBeenCalledTimes(2);
  });

  it('starts every restoration without waiting for another thread and reports partial failure', async () => {
    let finish: () => void = () => {};
    vi.mocked(act)
      .mockImplementationOnce(() => new Promise<void>((resolve) => (finish = resolve)))
      .mockRejectedValueOnce(new Error('Workspace unavailable'))
      .mockResolvedValueOnce(null);
    const restored = vi.fn();
    const result = restoreThreads([thread('slow'), thread('failed'), thread('ready')], restored);
    expect(act).toHaveBeenCalledTimes(3);
    await vi.waitFor(() => expect(restored).toHaveBeenCalledWith('ready'));
    expect(restored).not.toHaveBeenCalledWith('slow');
    finish();
    expect(await result).toEqual(['failed: Error: Workspace unavailable']);
    expect(restored.mock.calls.flat()).toEqual(['ready', 'slow']);
    for (const [action] of vi.mocked(act).mock.calls) {
      expect(action).toMatchObject({
        action: 'resume',
      });
    }
    expect(
      new Set(vi.mocked(act).mock.calls.map(([action]) => 'request' in action && action.request))
        .size,
    ).toBe(3);
  });
});
