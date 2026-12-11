import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { setHostsForTest } from '../src/hosts';
import {
  PEER_INDEX_BACKOFF_MAX_MS,
  PEER_INDEX_FLOOR_MS,
  PR_INDEX_PAGE_BYTES,
  PR_INDEX_PAGED_CAPABILITY,
  completeHosts,
  followPrIndex,
  type PrIndex,
} from '../src/prIndex';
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
const hosts = (
  id: string,
  state: 'connected' | 'reconnecting' | 'removed',
  capabilities?: string[],
) =>
  setHostsForTest({
    self: { id: 'mac', name: 'mac' },
    hosts:
      state === 'removed'
        ? []
        : [
            {
              id,
              name: id,
              state,
              synced: true,
              ...(capabilities ? { daemon: { capabilities } } : {}),
            },
          ],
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
  expect(asksOf('busy'), 'F3: paces follow-up from completion time, not start time').toBe(1);
  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS - 1);
  expect(asksOf('busy'), 'still inside completion-time floor').toBe(1);
  await vi.advanceTimersByTimeAsync(1);
  expect(asksOf('busy'), 'the changes during the request ask once more after the floor').toBe(2);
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

it('backs off after a timed-out request with changes queued, never runs two in flight, and resets on success', async () => {
  const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
  const defer = () => {
    let resolve!: (value: PrIndex) => void;
    let reject!: (error: Error) => void;
    const promise = new Promise<PrIndex>((res, rej) => {
      resolve = res;
      reject = rej;
    });
    return { promise, resolve, reject };
  };
  let pending = defer();
  answers.timeoutHost = pending.promise;
  hosts('timeoutHost', 'connected');
  const shown: PrIndex[] = [];
  const stop = followPrIndex((value) => shown.push(value), vi.fn(), true);
  await vi.advanceTimersByTimeAsync(0);
  expect(asksOf('timeoutHost')).toBe(1);

  // Changes and peer-synced arriving during a 30 s timeout never start a second in-flight call.
  await vi.advanceTimersByTimeAsync(15_000);
  emit('river-pilot-changed', 'vm-thread');
  emit('river-pilot-peer-synced', { host: 'timeoutHost' });
  expect(asksOf('timeoutHost'), 'force must not bypass an in-flight request').toBe(1);

  // The request times out after 30 s (> PEER_INDEX_FLOOR_MS): it must back off instead of refiring immediately.
  await vi.advanceTimersByTimeAsync(15_000);
  const next1 = defer();
  answers.timeoutHost = next1.promise;
  pending.reject(new Error('[link] peer did not answer within 30s'));
  pending = next1;
  await vi.advanceTimersByTimeAsync(0);
  expect(asksOf('timeoutHost'), 'no immediate refire after a 30 s timeout').toBe(1);

  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS - 1);
  expect(asksOf('timeoutHost'), 'still waiting out the first failure backoff').toBe(1);
  await vi.advanceTimersByTimeAsync(1);
  expect(asksOf('timeoutHost'), 'retries after the first backoff window').toBe(2);

  // A second consecutive timeout doubles the backoff (20 s).
  await vi.advanceTimersByTimeAsync(30_000);
  emit('river-pilot-changed', 'vm-thread');
  const next2 = defer();
  answers.timeoutHost = next2.promise;
  pending.reject(new Error('[link] peer did not answer within 30s'));
  pending = next2;
  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS * 2 - 1);
  expect(asksOf('timeoutHost'), 'second failure backs off twice as long').toBe(2);
  await vi.advanceTimersByTimeAsync(1);
  expect(asksOf('timeoutHost')).toBe(3);

  // Further failures cap at PEER_INDEX_BACKOFF_MAX_MS.
  for (const expectedDelay of [PEER_INDEX_FLOOR_MS * 4, PEER_INDEX_BACKOFF_MAX_MS]) {
    emit('river-pilot-changed', 'vm-thread');
    const next = defer();
    answers.timeoutHost = next.promise;
    pending.reject(new Error('[link] peer did not answer within 30s'));
    pending = next;
    await vi.advanceTimersByTimeAsync(expectedDelay - 1);
    const before = asksOf('timeoutHost');
    await vi.advanceTimersByTimeAsync(1);
    expect(asksOf('timeoutHost')).toBe(before + 1);
  }

  // Once a request succeeds, backoff resets: normal floor pacing resumes and a subsequent failure
  // starts back at PEER_INDEX_FLOOR_MS (10 s), not PEER_INDEX_BACKOFF_MAX_MS (60 s).
  const settledAsks = asksOf('timeoutHost');
  pending.resolve(index([pr('9', 'vm-thread')], ['vm-thread']));
  await vi.advanceTimersByTimeAsync(0);
  expect(shownIds(shown)).toEqual(['1', '9']);

  const afterSuccess = defer();
  answers.timeoutHost = afterSuccess.promise;
  emit('river-pilot-changed', 'vm-thread');
  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS);
  expect(asksOf('timeoutHost'), 'normal floor pacing resumes after success').toBe(settledAsks + 1);

  await vi.advanceTimersByTimeAsync(30_000);
  emit('river-pilot-changed', 'vm-thread');
  const postResetRetry = defer();
  answers.timeoutHost = postResetRetry.promise;
  afterSuccess.reject(new Error('[link] peer did not answer within 30s'));
  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS - 1);
  expect(asksOf('timeoutHost'), 'post-success failure still waits the initial backoff').toBe(
    settledAsks + 1,
  );
  await vi.advanceTimersByTimeAsync(1);
  expect(asksOf('timeoutHost'), 'backoff reset to initial floor after success, not 60 s cap').toBe(
    settledAsks + 2,
  );
  postResetRetry.resolve(index([pr('10', 'vm-thread')], ['vm-thread']));
  await vi.advanceTimersByTimeAsync(0);
  expect(shownIds(shown)).toEqual(['1', '10']);

  stop();
  warn.mockRestore();
});

it('F3: paces a slow successful reply from completion time even when changes queued during it', async () => {
  let resolveSlow!: (value: PrIndex) => void;
  answers.slowOk = new Promise((done) => (resolveSlow = done));
  hosts('slowOk', 'connected');
  const shown: PrIndex[] = [];
  const stop = followPrIndex((value) => shown.push(value), vi.fn());
  await vi.advanceTimersByTimeAsync(0);
  expect(asksOf('slowOk')).toBe(1);

  // Request runs longer than PEER_INDEX_FLOOR_MS while change events arrive.
  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS * 2);
  emit('river-pilot-changed', 'vm-thread');
  answers.slowOk = index([pr('22', 'vm-thread')], ['vm-thread']);
  resolveSlow(index([pr('21', 'vm-thread')], ['vm-thread']));
  await vi.advanceTimersByTimeAsync(0);
  expect(shownIds(shown)).toEqual(['1', '21']);
  expect(asksOf('slowOk'), 'must not refire immediately when slow reply succeeds').toBe(1);

  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS - 1);
  expect(asksOf('slowOk'), 'must wait the full floor from completion time').toBe(1);
  await vi.advanceTimersByTimeAsync(1);
  expect(asksOf('slowOk'), 'fires once the completion-time floor elapses').toBe(2);
  await vi.advanceTimersByTimeAsync(0);
  expect(shownIds(shown)).toEqual(['1', '22']);
  stop();
});

it('F4: reconnect peer-synced respects pacing and backoff on a flapping link while recovering cleanly after idle', async () => {
  const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
  // Part A: flapping link after a successful read does not bypass the floor.
  answers.flapOk = index([pr('30', 'vm-thread')], ['vm-thread']);
  hosts('flapOk', 'connected');
  const stopOk = followPrIndex(vi.fn(), vi.fn());
  await vi.advanceTimersByTimeAsync(0);
  expect(asksOf('flapOk')).toBe(1);
  for (let flap = 0; flap < 5; flap++) {
    await vi.advanceTimersByTimeAsync(1_000);
    emit('river-pilot-peer-synced', { host: 'flapOk' });
  }
  await vi.advanceTimersByTimeAsync(0);
  expect(asksOf('flapOk'), 'repeated peer-synced flaps inside floor do not hammer the host').toBe(
    1,
  );
  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS - 5_000);
  expect(asksOf('flapOk'), 'coalesced into one poll after the floor').toBe(2);

  // Clean reconnect after being quiet past the floor fires immediately.
  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS + 5_000);
  emit('river-pilot-peer-synced', { host: 'flapOk' });
  await vi.advanceTimersByTimeAsync(0);
  expect(asksOf('flapOk'), 'clean reconnect past the floor refreshes immediately').toBe(3);
  stopOk();

  // Part B: flapping link while failing allows one cold-start probe, then strictly obeys backoff.
  answers.flapErr = new Error('link flapping');
  hosts('flapErr', 'connected');
  const stopErr = followPrIndex(vi.fn(), vi.fn());
  await vi.advanceTimersByTimeAsync(0);
  expect(asksOf('flapErr')).toBe(1);
  // First cold-start peer-synced gets one probe (which also fails -> 20 s backoff).
  await vi.advanceTimersByTimeAsync(1_000);
  emit('river-pilot-peer-synced', { host: 'flapErr' });
  await vi.advanceTimersByTimeAsync(0);
  expect(asksOf('flapErr'), 'one cold-start reconnect probe before first success').toBe(2);
  // Subsequent flaps during the 20 s failure backoff must NOT bypass retryAt.
  for (let flap = 0; flap < 5; flap++) {
    await vi.advanceTimersByTimeAsync(2_000);
    emit('river-pilot-peer-synced', { host: 'flapErr' });
  }
  await vi.advanceTimersByTimeAsync(0);
  expect(asksOf('flapErr'), 'flapping peer-synced must not bypass failure backoff').toBe(2);
  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS * 2 - 10_000 - 1);
  expect(asksOf('flapErr'), 'still waiting out 20 s backoff').toBe(2);
  await vi.advanceTimersByTimeAsync(1);
  expect(asksOf('flapErr'), 'retries once backoff expires').toBe(3);
  stopErr();
  warn.mockRestore();
});

it('paginates pr_index with maxBytes/cursor and reuses per-page since deltas on peers advertising pr_index_paged', async () => {
  hosts('pagedVm', 'connected', [PR_INDEX_PAGED_CAPABILITY]);
  const calls: Record<string, unknown>[] = [];
  let page2Title = 'Merged 2';
  vi.mocked(workflow).mockImplementation(async (_thread, operation, rawInput) => {
    expect(operation).toBe('pr_index');
    const input = (rawInput ?? {}) as Record<string, unknown>;
    if (!input.host) return index([pr('1', 'mac-thread')], ['mac-thread']);
    calls.push(input);
    if (!input.cursor) {
      if (input.since === 'tok-p1') {
        return { delta: true, token: 'tok-p1', changes: {} };
      }
      return {
        prs: [pr('10', 'vm-a')],
        threads: [{ id: 'vm-a', title: 'VM A' }],
        nextCursor: '2026-12-10T01:00:00Z\x1f10',
        token: 'tok-p1',
      };
    }
    expect(input.cursor).toBe('2026-12-10T01:00:00Z\x1f10');
    if (input.since === 'tok-p2') {
      return {
        delta: true,
        token: 'tok-p2-v2',
        changes: {
          prs: {
            key: 'id',
            rows: [{ ...pr('11', 'vm-b'), state: 'MERGED', title: page2Title }],
          },
        },
      };
    }
    return {
      prs: [{ ...pr('11', 'vm-b'), state: 'MERGED', title: page2Title }],
      threads: [{ id: 'vm-b', title: 'VM B' }],
      nextCursor: null,
      token: 'tok-p2',
    };
  });

  const shown: PrIndex[] = [];
  const stop = followPrIndex((value) => shown.push(value), vi.fn(), true);
  await vi.advanceTimersByTimeAsync(0);
  expect(calls).toEqual([
    { host: 'pagedVm', maxBytes: PR_INDEX_PAGE_BYTES },
    { host: 'pagedVm', maxBytes: PR_INDEX_PAGE_BYTES, cursor: '2026-12-10T01:00:00Z\x1f10' },
  ]);
  expect(shownIds(shown)).toEqual(['1', '10', '11']);

  // On the next refresh after the floor, each page passes its `since` token and applies the delta.
  page2Title = 'Merged 2 (updated)';
  emit('river-pilot-changed', 'vm-b');
  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS);
  expect(calls.slice(2)).toEqual([
    { host: 'pagedVm', maxBytes: PR_INDEX_PAGE_BYTES, since: 'tok-p1' },
    {
      host: 'pagedVm',
      maxBytes: PR_INDEX_PAGE_BYTES,
      cursor: '2026-12-10T01:00:00Z\x1f10',
      since: 'tok-p2',
    },
  ]);
  expect(shown.at(-1)!.prs.find((row) => row.id === '11')?.title).toBe('Merged 2 (updated)');
  stop();
});

it('never sends maxBytes, cursor, or since to an older peer lacking pr_index_paged even when it returns a token', async () => {
  hosts('oldVm', 'connected', ['pr_preview']);
  const calls: Record<string, unknown>[] = [];
  vi.mocked(workflow).mockImplementation(async (_thread, _op, rawInput) => {
    const input = (rawInput ?? {}) as Record<string, unknown>;
    if (!input.host) return index([pr('1', 'mac-thread')], ['mac-thread']);
    calls.push(input);
    return { ...index([pr('2', 'vm-thread')], ['vm-thread']), token: 'legacy-tok' };
  });
  const shown: PrIndex[] = [];
  const stop = followPrIndex((value) => shown.push(value), vi.fn(), true);
  await vi.advanceTimersByTimeAsync(0);
  emit('river-pilot-changed', 'vm-thread');
  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS);
  expect(calls).toEqual([{ host: 'oldVm' }, { host: 'oldVm' }]);
  expect(shownIds(shown)).toEqual(['1', '2']);
  stop();
});

it('rejects a cyclic cursor rather than publishing a truncated index as complete', async () => {
  const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
  hosts('cyclicVm', 'connected', [PR_INDEX_PAGED_CAPABILITY]);
  vi.mocked(workflow).mockImplementation(async (_thread, _op, rawInput) => {
    const input = (rawInput ?? {}) as Record<string, unknown>;
    if (!input.host) return index([pr('1', 'mac-thread')], ['mac-thread']);
    return {
      prs: [pr('2', 'vm-thread')],
      threads: [{ id: 'vm-thread', title: 'VM' }],
      nextCursor: 'loop-cursor',
      token: 'tok-loop',
    };
  });
  const shown: PrIndex[] = [];
  const stop = followPrIndex((value) => shown.push(value), vi.fn(), true);
  await vi.advanceTimersByTimeAsync(0);
  expect(shownIds(shown)).toEqual(['1']);
  expect(completeHosts()).not.toContain('cyclicVm');
  stop();
  warn.mockRestore();
});

it('Gap 2: never marks a filtered peer pr_index (paged or unpaged) as complete, and revokes completeness if a later refresh is filtered', async () => {
  hosts('filteredVm', 'connected', [PR_INDEX_PAGED_CAPABILITY]);
  let page2Filtered = false;
  vi.mocked(workflow).mockImplementation(async (_thread, operation, rawInput) => {
    expect(operation).toBe('pr_index');
    const input = (rawInput ?? {}) as Record<string, unknown>;
    if (!input.host) return index([pr('1', 'mac-thread')], ['mac-thread']);
    if (!input.cursor) {
      return {
        prs: [pr('10', 'vm-a')],
        threads: [{ id: 'vm-a', title: 'VM A' }],
        nextCursor: '10',
      };
    }
    return {
      prs: [pr('11', 'vm-b')],
      threads: [{ id: 'vm-b', title: 'VM B' }],
      nextCursor: null,
      ...(page2Filtered ? { filtered: true } : {}),
    };
  });

  const shown: PrIndex[] = [];
  const stop = followPrIndex((value) => shown.push(value), vi.fn(), true);
  await vi.advanceTimersByTimeAsync(0);
  expect(shownIds(shown)).toEqual(['1', '10', '11']);
  expect(completeHosts()).toContain('filteredVm');

  // Later refresh marks page 2 filtered -> host stays in shown PRs, but is removed from completeHosts().
  page2Filtered = true;
  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS + 100);
  emit('river-pilot-changed', 'vm-b');
  await vi.advanceTimersByTimeAsync(0);
  expect(completeHosts()).not.toContain('filteredVm');
  expect(shownIds(shown)).toEqual(['1', '10', '11']);
  stop();
});

it('Gap 2: unpaged legacy peer returning filtered=true is excluded from completeHosts', async () => {
  hosts('legacyFilteredVm', 'connected', []);
  vi.mocked(workflow).mockImplementation(async (_thread, _op, rawInput) => {
    const input = (rawInput ?? {}) as Record<string, unknown>;
    if (!input.host) return index([pr('1', 'mac-thread')], ['mac-thread']);
    return {
      prs: [pr('10', 'vm-a')],
      threads: [{ id: 'vm-a', title: 'VM A' }],
      filtered: true,
    };
  });
  const stop = followPrIndex(() => {}, vi.fn(), true);
  await vi.advanceTimersByTimeAsync(0);
  expect(completeHosts()).not.toContain('legacyFilteredVm');
  stop();
});

it('mixed-version: new desktop + old hub (rejects pr_index_paged) + new peer falls back cleanly to unpaged pr_index and caches hub capability', async () => {
  hosts('newPeerViaOldHub', 'connected', [PR_INDEX_PAGED_CAPABILITY]);
  const calls: Record<string, unknown>[] = [];
  vi.mocked(workflow).mockImplementation(async (_thread, operation, rawInput) => {
    expect(operation).toBe('pr_index');
    const input = (rawInput ?? {}) as Record<string, unknown>;
    if (!input.host) return index([pr('1', 'mac-thread')], ['mac-thread']);
    calls.push(input);
    if ('maxBytes' in input || 'cursor' in input) {
      throw new Error(
        `The daemon on hub cannot run ${PR_INDEX_PAGED_CAPABILITY}; update it with \`river-pilot daemon install hub\``,
      );
    }
    return index([pr('20', 'vm-a')], ['vm-a']);
  });

  const shown: PrIndex[] = [];
  const stop = followPrIndex((value) => shown.push(value), vi.fn(), true);
  await vi.advanceTimersByTimeAsync(0);
  expect(shownIds(shown)).toEqual(['1', '20']);
  expect(completeHosts()).toContain('newPeerViaOldHub');
  // First attempt tried paged and immediately fell back to unpaged; second refresh goes straight
  // to unpaged without repeating the rejected paged request.
  expect(calls).toEqual([
    { host: 'newPeerViaOldHub', maxBytes: PR_INDEX_PAGE_BYTES },
    { host: 'newPeerViaOldHub' },
  ]);

  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS + 100);
  emit('river-pilot-changed', 'vm-a');
  await vi.advanceTimersByTimeAsync(0);
  expect(calls.slice(2)).toEqual([{ host: 'newPeerViaOldHub' }]);

  // Once the hub upgrades and advertises `pr_index_paged` in `river-pilot-attach`, paged resumes.
  emit('river-pilot-attach', { daemon: { capabilities: [PR_INDEX_PAGED_CAPABILITY] } });
  vi.mocked(workflow).mockImplementation(async (_thread, _op, rawInput) => {
    const input = (rawInput ?? {}) as Record<string, unknown>;
    if (!input.host) return index([pr('1', 'mac-thread')], ['mac-thread']);
    calls.push(input);
    return {
      prs: [pr('20', 'vm-a')],
      threads: [{ id: 'vm-a', title: 'VM A' }],
      nextCursor: null,
    };
  });
  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS + 100);
  emit('river-pilot-changed', 'vm-a');
  await vi.advanceTimersByTimeAsync(0);
  expect(calls.slice(3)).toEqual([{ host: 'newPeerViaOldHub', maxBytes: PR_INDEX_PAGE_BYTES }]);
  stop();
});

it('mixed-version: one peer rejecting pr_index_paged neither disables another peer nor prevents recovery on peer sync', async () => {
  setHostsForTest({
    self: { id: 'mac', name: 'mac' },
    hosts: [
      {
        id: 'peerA',
        name: 'peerA',
        state: 'connected',
        synced: true,
        daemon: { version: 'v1', capabilities: [PR_INDEX_PAGED_CAPABILITY] },
      },
      {
        id: 'peerB',
        name: 'peerB',
        state: 'connected',
        synced: true,
        daemon: { version: 'v2', capabilities: [PR_INDEX_PAGED_CAPABILITY] },
      },
    ],
  });
  let peerARejectsPaged = true;
  const callsByHost: Record<string, Record<string, unknown>[]> = { peerA: [], peerB: [] };
  vi.mocked(workflow).mockImplementation(async (_thread, operation, rawInput) => {
    expect(operation).toBe('pr_index');
    const input = (rawInput ?? {}) as Record<string, unknown>;
    if (!input.host) return index([pr('1', 'mac-thread')], ['mac-thread']);
    const host = String(input.host);
    callsByHost[host].push(input);
    if (host === 'peerA' && peerARejectsPaged && ('maxBytes' in input || 'cursor' in input)) {
      throw new Error(`The daemon on peerA cannot run ${PR_INDEX_PAGED_CAPABILITY}`);
    }
    if ('maxBytes' in input) {
      return {
        prs: [pr(host === 'peerA' ? '10' : '20', `${host}-t`)],
        threads: [{ id: `${host}-t`, title: host }],
        nextCursor: null,
        token: `tok-${host}`,
      };
    }
    return index([pr('10', 'peerA-t')], ['peerA-t']);
  });

  const shown: PrIndex[] = [];
  const stop = followPrIndex((value) => shown.push(value), vi.fn(), true);
  await vi.advanceTimersByTimeAsync(0);
  // peerA fell back to unpaged, while peerB kept using paged unaffected!
  expect(callsByHost.peerA).toEqual([
    { host: 'peerA', maxBytes: PR_INDEX_PAGE_BYTES },
    { host: 'peerA' },
  ]);
  expect(callsByHost.peerB).toEqual([{ host: 'peerB', maxBytes: PR_INDEX_PAGE_BYTES }]);

  // Periodic unchanged `river-pilot-attach` pong events from a capable hub must preserve peerA's
  // cached fallback instead of repeatedly retrying the rejected paged request.
  emit('river-pilot-attach', {
    daemon: { host: 'hub', version: 'v2', capabilities: [PR_INDEX_PAGED_CAPABILITY] },
  });
  emit('river-pilot-changed', 'peerA-t');
  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS);
  const callsAfterAttachTransition = callsByHost.peerA.length;
  emit('river-pilot-attach', {
    daemon: { host: 'hub', version: 'v2', capabilities: [PR_INDEX_PAGED_CAPABILITY] },
  });
  emit('river-pilot-changed', 'peerA-t');
  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS);
  expect(callsByHost.peerA.slice(callsAfterAttachTransition)).toEqual([{ host: 'peerA' }]);
  expect(callsByHost.peerB.at(-1)).toEqual({
    host: 'peerB',
    maxBytes: PR_INDEX_PAGE_BYTES,
    since: 'tok-peerB',
  });

  // Once peerA recovers (peer sync fires without any local `river-pilot-attach` event),
  // peerA resumes paged requests automatically on the next poll!
  peerARejectsPaged = false;
  const callsBeforeSync = callsByHost.peerA.length;
  emit('river-pilot-peer-synced', { host: 'peerA' });
  await vi.advanceTimersByTimeAsync(PEER_INDEX_FLOOR_MS);
  expect(callsByHost.peerA.slice(callsBeforeSync)).toEqual([
    { host: 'peerA', maxBytes: PR_INDEX_PAGE_BYTES },
  ]);
  stop();
});

it('Gap 2 pacing: a filtered peer that already fetched its full index respects the 10 s floor when another closed view opens', async () => {
  hosts('filteredPacedVm', 'connected', [PR_INDEX_PAGED_CAPABILITY]);
  let hostCalls = 0;
  vi.mocked(workflow).mockImplementation(async (_thread, _op, rawInput) => {
    const input = (rawInput ?? {}) as Record<string, unknown>;
    if (!input.host) return index([pr('1', 'mac-thread')], ['mac-thread']);
    hostCalls += 1;
    return {
      prs: [pr('10', 'vm-a')],
      threads: [{ id: 'vm-a', title: 'VM A' }],
      nextCursor: null,
      filtered: true,
    };
  });
  const stop1 = followPrIndex(() => {}, vi.fn(), true);
  await vi.advanceTimersByTimeAsync(0);
  expect(hostCalls).toBe(1);
  expect(completeHosts()).not.toContain('filteredPacedVm');
  stop1();

  // Reopening a closed view inside the 10 s floor must NOT bypass the floor for a filtered peer
  // that already holds a full (`mode === 'all'`) index.
  await vi.advanceTimersByTimeAsync(1_000);
  const stop2 = followPrIndex(() => {}, vi.fn(), true);
  await vi.advanceTimersByTimeAsync(0);
  expect(hostCalls).toBe(1);
  stop2();
});
