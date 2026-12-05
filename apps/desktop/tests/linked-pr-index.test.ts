import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { setHostsForTest } from '../src/hosts';
import { PEER_INDEX_FLOOR_MS, followPrIndex, type PrIndex } from '../src/prIndex';
import type { PullRequest } from '../src/types';

const listeners = vi.hoisted(() => new Map<string, Set<(event: { payload: unknown }) => void>>());
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, handler: (event: { payload: unknown }) => void) => {
    const handlers = listeners.get(name) ?? new Set();
    listeners.set(name, handlers);
    handlers.add(handler);
    return () => handlers.delete(handler);
  }),
}));
vi.mock('../src/api', () => ({ workflow: vi.fn(), backend: vi.fn() }));

const emit = (name: string, payload: unknown) =>
  listeners.get(name)?.forEach((handler) => handler({ payload }));
const pr = (id: string, threadId: string) =>
  ({ id, threadId, url: `https://github.com/o/r/pull/${id}`, state: 'OPEN' }) as PullRequest;
const index = (prs: PullRequest[], threads: string[]): PrIndex => ({
  prs,
  threads: threads.map((id) => ({ id, title: id })),
});
const hosts = (id: string, state: 'connected' | 'reconnecting' | 'removed') =>
  setHostsForTest({
    self: { id: 'mac', name: 'mac' },
    hosts: state === 'removed' ? [] : [{ id, name: id, state, synced: true }],
  });
const shownIds = (shown: PrIndex[]) =>
  shown
    .at(-1)
    ?.prs.map((row) => row.id)
    .sort();
const asksOf = (host: string) =>
  vi
    .mocked(workflow)
    .mock.calls.filter(([, , input]) => (input as { host?: string })?.host === host).length;
let answers: Record<string, PrIndex | Promise<PrIndex> | Error>;

beforeEach(() => {
  vi.useFakeTimers();
  answers = { mac: index([pr('1', 'mac-thread')], ['mac-thread']) };
  vi.mocked(workflow).mockImplementation(async (_thread, operation, input) => {
    expect(operation).toBe('pr_index');
    const answer = answers[(input as { host?: string } | undefined)?.host ?? 'mac'];
    if (answer instanceof Error) throw answer;
    return answer;
  });
});

afterEach(() => {
  vi.mocked(workflow).mockReset();
  setHostsForTest({});
  vi.useRealTimers();
});

it("shows this daemon's PRs at once and adds a connected host's when it answers", async () => {
  let answer!: (value: PrIndex) => void;
  answers.slow = new Promise((done) => (answer = done));
  hosts('slow', 'connected');
  const shown: PrIndex[] = [];
  const stop = followPrIndex((value) => shown.push(value), vi.fn());
  await vi.advanceTimersByTimeAsync(0);
  expect(shownIds(shown)).toEqual(['1']);
  answer(index([pr('2', 'vm-thread')], ['vm-thread']));
  await vi.advanceTimersByTimeAsync(0);
  expect(shownIds(shown)).toEqual(['1', '2']);
  expect(
    shown
      .at(-1)!
      .threads.map((thread) => thread.id)
      .sort(),
  ).toEqual(['mac-thread', 'vm-thread']);
  stop();
});

it('keeps the last list of a host that goes offline or stops answering, and drops a removed one', async () => {
  answers.away = index([pr('2', 'vm-thread')], ['vm-thread']);
  hosts('away', 'connected');
  const shown: PrIndex[] = [];
  const stop = followPrIndex((value) => shown.push(value), vi.fn());
  await vi.advanceTimersByTimeAsync(0);
  expect(shownIds(shown)).toEqual(['1', '2']);
  hosts('away', 'reconnecting');
  emit('river-pilot-changed', 'mac-thread');
  await vi.advanceTimersByTimeAsync(0);
  expect(shownIds(shown)).toEqual(['1', '2']);
  hosts('away', 'connected');
  answers.away = new Error('away is not answering');
  emit('river-pilot-changed', 'vm-thread');
  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS);
  expect(asksOf('away')).toBe(2);
  expect(shownIds(shown)).toEqual(['1', '2']);
  hosts('away', 'removed');
  await vi.advanceTimersByTimeAsync(0);
  expect(shownIds(shown)).toEqual(['1']);
  stop();
});

it('asks a host at most once per floor and once after, one request at a time for every view', async () => {
  let answer!: (value: PrIndex) => void;
  answers.busy = new Promise((done) => (answer = done));
  hosts('busy', 'connected');
  const sidebar: PrIndex[] = [];
  const list: PrIndex[] = [];
  const stopSidebar = followPrIndex((value) => sidebar.push(value), vi.fn());
  const stopList = followPrIndex((value) => list.push(value), vi.fn());
  await vi.advanceTimersByTimeAsync(0);
  expect(asksOf('busy')).toBe(1);
  for (let change = 0; change < 3; change++) emit('river-pilot-changed', 'vm-thread');
  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS * 2);
  expect(asksOf('busy'), 'no second request while the first is unanswered').toBe(1);
  answers.busy = index([pr('3', 'vm-thread')], ['vm-thread']);
  answer(index([pr('2', 'vm-thread')], ['vm-thread']));
  await vi.advanceTimersByTimeAsync(0);
  expect(asksOf('busy'), 'the changes during the request ask once more after it').toBe(2);
  await vi.advanceTimersByTimeAsync(0);
  expect(shownIds(sidebar)).toEqual(['1', '3']);
  expect(shownIds(list)).toEqual(['1', '3']);
  emit('river-pilot-changed', 'vm-thread');
  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS / 2);
  expect(asksOf('busy'), 'inside the floor').toBe(2);
  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS);
  expect(asksOf('busy'), 'once after the floor').toBe(3);
  stopSidebar();
  stopList();
});

it('asks a host again as soon as it finishes syncing, inside the floor', async () => {
  hosts('syncing', 'connected');
  answers.syncing = new Error('Not connected');
  const shown: PrIndex[] = [];
  const stop = followPrIndex((value) => shown.push(value), vi.fn());
  await vi.advanceTimersByTimeAsync(0);
  expect(shownIds(shown)).toEqual(['1']);
  answers.syncing = index([pr('2', 'vm-thread')], ['vm-thread']);
  emit('river-pilot-peer-synced', { host: 'syncing' });
  await vi.advanceTimersByTimeAsync(0);
  expect(asksOf('syncing')).toBe(2);
  expect(shownIds(shown)).toEqual(['1', '2']);
  stop();
});

it('asks a host for its open PRs only, and for every PR while a view lists closed ones', async () => {
  answers.vm = index([pr('2', 'vm-thread')], ['vm-thread']);
  hosts('vm', 'connected');
  const lastAsk = () =>
    vi
      .mocked(workflow)
      .mock.calls.filter(([, , input]) => (input as { host?: string })?.host === 'vm')
      .at(-1)?.[2];
  const stopSidebar = followPrIndex(vi.fn(), vi.fn());
  await vi.advanceTimersByTimeAsync(0);
  expect(lastAsk()).toEqual({ host: 'vm', openOnly: true });
  const stopClosed = followPrIndex(vi.fn(), vi.fn(), true);
  await vi.advanceTimersByTimeAsync(0);
  expect(lastAsk()).toEqual({ host: 'vm' });
  stopClosed();
  stopSidebar();
});
