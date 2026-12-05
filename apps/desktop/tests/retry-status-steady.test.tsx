// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { listen } from '@tauri-apps/api/event';
import { RetryStatus } from '../src/RetryStatus';
import { ThreadChat } from '../src/ThreadChat';
import { followOutbox } from '../src/outbox';
import { createTranscriptCache } from '../src/transcripts';
import { defaultConfig, type RetryState, type Thread } from '../src/types';

vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
}));

const start = new Date('2026-10-01T12:00:00Z').getTime();
let container: HTMLDivElement;
let root: Root;

beforeEach(async () => {
  vi.useFakeTimers();
  vi.setSystemTime(start);
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('localStorage', { getItem: () => null, setItem() {}, removeItem() {} });
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.stubGlobal('matchMedia', () => ({
    matches: true,
    addEventListener() {},
    removeEventListener() {},
  }));
  vi.mocked(listen).mockImplementation(async () => () => {});
  await followOutbox();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.useRealTimers();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

const retry = (attempt: number, inMs: number): RetryState => ({
  attempt,
  maxAttempts: 4,
  retryAt: new Date(Date.now() + inMs).toISOString(),
  reason: 'Provider unavailable',
});

const status = () => container.querySelector<HTMLElement>('.retry-status');

it('keeps the retry line and its shimmer mounted, with the right countdown, when the next attempt is scheduled', async () => {
  const draw = (state: RetryState) => act(async () => root.render(<RetryStatus retry={state} />));
  await draw(retry(1, 2000));
  const line = status()!;
  const shimmer = line.querySelector('.shimmer')!;
  await act(async () => vi.advanceTimersByTime(2200));
  await draw(retry(2, 3000));
  expect(status()).toBe(line);
  expect(line.querySelector('.shimmer')).toBe(shimmer);
  expect(line.textContent).toBe('Retrying · attempt 2 of 4 · in 3s');
});

it('announces each attempt once, not every second of its countdown', async () => {
  const draw = (state: RetryState) => act(async () => root.render(<RetryStatus retry={state} />));
  await draw(retry(1, 3000));
  const label = () => status()!.getAttribute('aria-label');
  expect(label()).toBe('Retrying · attempt 1 of 4');
  expect(status()!.textContent).toBe('Retrying · attempt 1 of 4 · in 3s');
  await act(async () => vi.advanceTimersByTime(1000));
  expect(status()!.textContent).toBe('Retrying · attempt 1 of 4 · in 2s');
  expect(label()).toBe('Retrying · attempt 1 of 4');
  await draw(retry(2, 3000));
  expect(label()).toBe('Retrying · attempt 2 of 4');
});

it('keeps the chat retry line mounted across attempts', async () => {
  const thread: Thread = {
    id: crypto.randomUUID(),
    title: 'Chat',
    cwd: '/tmp',
    model: '',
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
    status: 'running',
    unread: false,
    untitled: false,
    queuePaused: false,
    warp: null,
  };
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [],
    before: null,
  }));
  await transcripts.ensure(thread.id);
  const draw = (state: RetryState) =>
    act(async () =>
      root.render(
        <ThreadChat
          thread={{ ...thread, retry: state }}
          transcripts={transcripts}
          controlItems={[]}
          queued={[]}
          detailsError=""
          save={vi.fn(async () => thread)}
          fail={vi.fn()}
          config={defaultConfig}
          openPalette={vi.fn()}
        />,
      ),
    );
  await draw(retry(1, 2000));
  const line = status()!;
  expect(line).not.toBeNull();
  const shimmer = line.querySelector('.shimmer')!;
  await act(async () => vi.advanceTimersByTime(2200));
  await draw(retry(2, 3000));
  expect(status()).toBe(line);
  expect(line.querySelector('.shimmer')).toBe(shimmer);
});
