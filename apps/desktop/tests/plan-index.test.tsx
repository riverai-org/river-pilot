// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { PlanIndex } from '../src/planStore';
import type { Artifact } from '../src/types';

const workflow = vi.fn();
const listeners = new Map<string, (event: { payload: unknown }) => void>();
vi.mock('../src/api', async () => {
  const { isLinkError, LinkError } = await import('../src/linkError');
  return { workflow: (...args: unknown[]) => workflow(...args), isLinkError, LinkError };
});
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, callback: (event: { payload: unknown }) => void) => {
    listeners.set(name, callback);
    return vi.fn();
  }),
}));

type Deferred<T> = ReturnType<typeof deferred<T>>;
let store: typeof import('../src/planStore');
let root: Root;
let container: HTMLDivElement;
let indexRequests: Deferred<PlanIndex>[];
let planRequests: (Deferred<Artifact | null> & { id: string })[];

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((accept, fail) => {
    resolve = accept;
    reject = fail;
  });
  return { promise, resolve, reject };
}

function plan(revision: number, id = 'plan', threadId = 'owner'): Artifact {
  return {
    id,
    threadId,
    kind: 'plan',
    title: `Plan revision ${revision}`,
    summary: '',
    text: 'Keep loaded plans visible during background refreshes.',
    revision,
    at: '2026-10-12T12:00:00Z',
  };
}

function index(revision: number): PlanIndex {
  return { plans: [plan(revision)], threads: [], warps: [] };
}

const noThreads: PlanIndex['threads'] = [];
const noWarps: PlanIndex['warps'] = [];

function IndexProbe({ enabled = true }: { enabled?: boolean }) {
  const { index, error } = store.usePlanIndex(enabled, noThreads, noWarps);
  return (
    <>
      <output>{index?.plans[0]?.revision}</output>
      {error && <p role="alert">{error}</p>}
    </>
  );
}

function PlanProbe({ id = 'plan' }: { id?: string }) {
  const plans = store.usePlans([id]);
  const { plan, error, offline } = plans.plan(id);
  return (
    <>
      <output data-missing={plan === null}>{plan?.revision}</output>
      {error && (
        <p role="alert" data-offline={offline}>
          {error}
        </p>
      )}
      <button onClick={() => plans.retry(id)}>Retry</button>
    </>
  );
}

const output = () => container.querySelector('output')!;
const alert = () => container.querySelector<HTMLElement>('[role="alert"]');

let rows: typeof import('../src/rows');
let seq = 0;
/** `count` artifact rows of `thread` changed in the daemon's log. */
function changed(thread = 'background-thread', count = 1, key?: string) {
  for (let event = 0; event < count; event++) {
    seq += 1;
    rows.rowsStore.apply({
      entries: [{ tbl: 'artifacts', key: key ?? `plan-${seq}`, thread, seq, row: { body: {} } }],
      through: seq,
    });
  }
}

beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.resetModules();
  workflow.mockReset();
  listeners.clear();
  localStorage.clear();
  indexRequests = [];
  planRequests = [];
  workflow.mockImplementation((_thread: string, operation: string, input: { id: string }) => {
    if (operation === 'plans') {
      const request = deferred<PlanIndex>();
      indexRequests.push(request);
      return request.promise;
    }
    const request = { ...deferred<Artifact | null>(), id: input.id };
    planRequests.push(request);
    return request.promise;
  });
  store = await import('../src/planStore');
  rows = await import('../src/rows');
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

it('fetches an open plan by id and never downloads the plans index', async () => {
  await act(async () => root.render(<PlanProbe />));
  expect(workflow).toHaveBeenCalledExactlyOnceWith('', 'plan', { id: 'plan' });
  await act(async () => planRequests[0].resolve(plan(1)));
  expect(output().textContent).toBe('1');
  expect(indexRequests).toHaveLength(0);
});

it('paints a plan while every other thread keeps changing during a slow reply', async () => {
  await act(async () => root.render(<PlanProbe />));
  await act(async () => changed('background-thread', 100));
  expect(planRequests).toHaveLength(1);
  await act(async () => planRequests[0].resolve(plan(1)));
  expect(output().textContent).toBe('1');
  expect(planRequests).toHaveLength(2);
  await act(async () => planRequests[1].resolve(plan(1)));
  await act(async () => changed('background-thread', 100));
  expect(planRequests).toHaveLength(2);
  await act(async () => changed('owner', 100));
  expect(planRequests).toHaveLength(3);
  await act(async () => planRequests[2].resolve(plan(2)));
  expect(output().textContent).toBe('2');
});

it('renders a plan seen before from the cache at once, then refreshes it', async () => {
  await act(async () => root.render(<PlanProbe />));
  await act(async () => planRequests[0].resolve(plan(1)));
  vi.resetModules();
  listeners.clear();
  store = await import('../src/planStore');
  rows = await import('../src/rows');
  await act(async () => root.render(<PlanProbe key="restarted" />));
  expect(output().textContent).toBe('1');
  expect(planRequests).toHaveLength(2);
  await act(async () => planRequests[1].resolve(plan(2)));
  expect(output().textContent).toBe('2');
});

it('refetches nothing on remount when no host change arrived', async () => {
  await act(async () => root.render(<PlanProbe />));
  await act(async () => planRequests[0].resolve(plan(1)));
  await act(async () => root.render(null));
  await act(async () => root.render(<PlanProbe />));
  expect(output().textContent).toBe('1');
  expect(planRequests).toHaveLength(1);
  await act(async () => root.render(null));
  await act(async () => changed('owner'));
  await act(async () => root.render(<PlanProbe />));
  expect(planRequests).toHaveLength(2);
});

it('says a plan is missing once the host answers null', async () => {
  await act(async () => root.render(<PlanProbe />));
  await act(async () => planRequests[0].resolve(null));
  expect(output().dataset.missing).toBe('true');
});

it('shows a failed load with the reason and retries on request', async () => {
  await act(async () => root.render(<PlanProbe />));
  const { LinkError } = await import('../src/api');
  await act(async () => planRequests[0].reject(new LinkError('Disconnected from vm')));
  expect(alert()?.textContent).toBe('Disconnected from vm');
  expect(alert()?.dataset.offline).toBe('true');
  await act(async () => container.querySelector('button')!.click());
  expect(planRequests).toHaveLength(2);
  await act(async () => planRequests[1].resolve(plan(1)));
  expect(output().textContent).toBe('1');
  expect(alert()).toBeNull();
});

it('reloads after a resync from the link', async () => {
  await act(async () => root.render(<PlanProbe />));
  await act(async () => planRequests[0].resolve(plan(1)));
  await act(async () => listeners.get('river-pilot-resync')!({ payload: null }));
  expect(planRequests).toHaveLength(2);
});

it('falls back to the index against a daemon without the plan operation', async () => {
  await act(async () => root.render(<PlanProbe />));
  await act(async () => planRequests[0].reject(new Error('Unknown River Pilot operation: plan')));
  expect(indexRequests).toHaveLength(1);
  await act(async () => indexRequests[0].resolve(index(3)));
  expect(output().textContent).toBe('3');
  expect(alert()).toBeNull();
});

it('fetches the index only while enabled', async () => {
  await act(async () => root.render(<IndexProbe enabled={false} />));
  expect(indexRequests).toHaveLength(0);
  await act(async () => root.render(<IndexProbe />));
  expect(indexRequests).toHaveLength(1);
});

it('coalesces a burst of changes into one in-flight request and one trailing refresh', async () => {
  await act(async () => root.render(<IndexProbe />));
  await act(async () => changed('background-thread', 100));
  expect(indexRequests).toHaveLength(1);
  await act(async () => indexRequests[0].resolve(index(1)));
  expect(indexRequests).toHaveLength(2);
  expect(output().textContent).toBe('1');
  await act(async () => indexRequests[1].resolve(index(2)));
  expect(indexRequests).toHaveLength(2);
  expect(output().textContent).toBe('2');
});

it('never refetches the index for thread or warp row changes', async () => {
  vi.useFakeTimers();
  try {
    await act(async () => root.render(<IndexProbe />));
    expect(workflow).toHaveBeenCalledExactlyOnceWith('', 'plans', { summaries: true });
    await act(async () => indexRequests[0].resolve(index(1)));
    for (let change = 0; change < 50; change++) {
      seq += 1;
      await act(async () =>
        rows.rowsStore.apply({
          entries: [
            {
              tbl: change % 2 ? 'threads' : 'warps',
              key: `row-${change}`,
              thread: 'owner',
              seq,
              row: { body: { id: `row-${change}` } },
            },
          ],
          through: seq,
        }),
      );
      await act(async () => vi.advanceTimersByTimeAsync(rows.SETTLE_MS));
    }
    expect(indexRequests).toHaveLength(1);
  } finally {
    vi.useRealTimers();
  }
});

const owner = (id: string, title: string) => ({ id, title }) as PlanIndex['threads'][number];

function OwnerProbe({ threads }: { threads: PlanIndex['threads'] }) {
  const { index } = store.usePlanIndex(true, threads, noWarps);
  return <output>{index?.threads.map((thread) => thread.title).join(',')}</output>;
}

it("takes plan owners from the window's threads, peers included, then from the reply", async () => {
  const shown = [owner('owner', 'Shown owner'), owner('peer', 'Peer owner')];
  await act(async () => root.render(<OwnerProbe threads={shown} />));
  await act(async () =>
    indexRequests[0].resolve({
      plans: [plan(1), plan(1, 'peer-plan', 'peer'), plan(1, 'replica-plan', 'replica')],
      threads: [owner('owner', 'Stale owner'), owner('replica', 'Replica owner')],
      warps: [],
    }),
  );
  expect(output().textContent).toBe('Shown owner,Peer owner,Replica owner');
  await act(async () =>
    root.render(<OwnerProbe threads={[owner('owner', 'Renamed owner'), shown[1]]} />),
  );
  expect(output().textContent).toBe('Renamed owner,Peer owner,Replica owner');
  expect(indexRequests).toHaveLength(1);
});

it('keeps the index and its refresh error visible until a later refresh succeeds', async () => {
  await act(async () => root.render(<IndexProbe />));
  await act(async () => indexRequests[0].resolve(index(1)));
  await act(async () => changed());
  await act(async () => indexRequests[1].reject(new Error('Plan index unavailable')));
  expect(output().textContent).toBe('1');
  expect(alert()?.textContent).toContain('unavailable');
  await act(async () => changed());
  await act(async () => indexRequests[2].resolve(index(2)));
  expect(output().textContent).toBe('2');
  expect(alert()).toBeNull();
});

it('stops trailing index work once nothing watches it', async () => {
  await act(async () => root.render(<IndexProbe />));
  await act(async () => changed('background-thread', 10));
  await act(async () => root.render(null));
  await act(async () => indexRequests[0].resolve(index(1)));
  expect(indexRequests).toHaveLength(1);
  await act(async () => root.render(<IndexProbe />));
  expect(indexRequests).toHaveLength(2);
});

it('refreshes a reopened index that was current after a later change', async () => {
  await act(async () => root.render(<IndexProbe />));
  await act(async () => indexRequests[0].resolve(index(1)));
  await act(async () => root.render(<IndexProbe enabled={false} />));
  await act(async () => root.render(<IndexProbe />));
  expect(indexRequests).toHaveLength(1);
  await act(async () => changed());
  expect(indexRequests).toHaveLength(2);
  await act(async () => indexRequests[1].resolve(index(2)));
  expect(output().textContent).toBe('2');
});

function TwoPlans() {
  const plans = store.usePlans(['plan', 'other']);
  return (
    <>
      <output>{plans.plan('plan').plan?.title}</output>
      <output>{plans.plan('other').plan?.title}</output>
      {(plans.plan('plan').error || plans.plan('other').error) && <p role="alert" />}
    </>
  );
}

it('falls back to the index for every plan an older daemon refuses at once', async () => {
  await act(async () => root.render(<TwoPlans />));
  expect(planRequests).toHaveLength(2);
  await act(async () => {
    planRequests[0].reject(new Error('Unknown River Pilot operation: plan'));
    planRequests[1].reject(new Error('Unknown River Pilot operation: plan'));
  });
  expect(indexRequests).toHaveLength(2);
  await act(async () => {
    for (const request of indexRequests)
      request.resolve({ plans: [plan(1), plan(1, 'other')], threads: [], warps: [] });
  });
  const outputs = [...container.querySelectorAll('output')].map((node) => node.textContent);
  expect(outputs).toEqual(['Plan revision 1', 'Plan revision 1']);
  expect(alert()).toBeNull();
});

it('retries an older daemon fallback with a fresh index after it failed', async () => {
  await act(async () => root.render(<PlanProbe />));
  await act(async () => planRequests[0].reject(new Error('Unknown River Pilot operation: plan')));
  await act(async () => indexRequests[0].reject(new Error('Plan index unavailable')));
  expect(alert()?.textContent).toContain('unavailable');
  await act(async () => container.querySelector('button')!.click());
  expect(indexRequests).toHaveLength(2);
  await act(async () => indexRequests[1].resolve(index(4)));
  expect(output().textContent).toBe('4');
});

it('paints an older daemon fallback while other threads keep changing', async () => {
  await act(async () => root.render(<PlanProbe />));
  await act(async () => planRequests[0].reject(new Error('Unknown River Pilot operation: plan')));
  await act(async () => changed('background-thread', 10));
  await act(async () => indexRequests[0].resolve(index(5)));
  expect(output().textContent).toBe('5');
});

it('keeps each host its own plan cache', async () => {
  (await import('../src/hosts')).setHostsForTest({ self: { id: 'source', name: 'source' } });
  await act(async () => root.render(<PlanProbe />));
  await act(async () => planRequests[0].resolve(plan(1)));
  vi.resetModules();
  listeners.clear();
  (await import('../src/hosts')).setHostsForTest({
    self: { id: 'destination', name: 'destination' },
  });
  store = await import('../src/planStore');
  rows = await import('../src/rows');
  await act(async () => root.render(<PlanProbe key="destination" />));
  expect(output().textContent).toBe('');
  await act(async () => planRequests[1].resolve(plan(7)));
  vi.resetModules();
  listeners.clear();
  (await import('../src/hosts')).setHostsForTest({ self: { id: 'source', name: 'source' } });
  store = await import('../src/planStore');
  rows = await import('../src/rows');
  await act(async () => root.render(<PlanProbe key="source" />));
  expect(output().textContent).toBe('1');
});

it('follows a delegated plan to its new owner after the refresh that moved it failed', async () => {
  await act(async () => root.render(<PlanProbe />));
  await act(async () => planRequests[0].resolve(plan(1)));
  await act(async () => changed('owner'));
  await act(async () => planRequests[1].reject(new Error('database is locked')));
  expect(alert()?.textContent).toContain('locked');
  await act(async () => changed('delegate'));
  expect(planRequests).toHaveLength(3);
  await act(async () => planRequests[2].resolve(plan(2, 'plan', 'delegate')));
  expect(output().textContent).toBe('2');
  await act(async () => changed('owner'));
  expect(planRequests).toHaveLength(3);
});

it('retries a failed plan when its tab mounts again', async () => {
  await act(async () => root.render(<PlanProbe />));
  await act(async () => planRequests[0].reject(new Error('database is locked')));
  await act(async () => root.render(null));
  await act(async () => root.render(<PlanProbe />));
  expect(planRequests).toHaveLength(2);
});

it('treats an unreachable owner as offline with its name, never as a missing plan', async () => {
  await act(async () => root.render(<PlanProbe />));
  const { LinkError } = await import('../src/api');
  await act(async () =>
    planRequests[0].reject(new LinkError('vm-ada unreachable: vm-ada is offline')),
  );
  expect(output().dataset.missing).toBe('false');
  expect(alert()?.textContent).toContain('vm-ada unreachable');
  expect(alert()?.dataset.offline).toBe('true');
});

it('reloads when a linked host finishes syncing, so plans of a recovered owner appear', async () => {
  await act(async () => root.render(<PlanProbe />));
  await act(async () => planRequests[0].resolve(plan(1)));
  await act(async () => listeners.get('river-pilot-peer-synced')!({ payload: { host: 'vm' } }));
  expect(planRequests).toHaveLength(2);
});

it('resolves plan references on demand when unwatched, coalesces concurrent lookups, refreshes when stale, and retries after error', async () => {
  expect(store.currentPlanReference('plan')).toBeUndefined();

  // Cold unwatched index: two concurrent lookups share one `plans` fetch.
  const first = store.resolvePlanReference('plan');
  const second = store.resolvePlanReference('other');
  expect(indexRequests).toHaveLength(1);
  indexRequests[0].resolve({
    plans: [plan(1, 'plan-1111', 'owner-1'), plan(1, 'other-2222', 'owner-2')],
    threads: [],
    warps: [],
  });
  await expect(first).resolves.toMatchObject({ id: 'plan-1111', threadId: 'owner-1' });
  await expect(second).resolves.toMatchObject({ id: 'other-2222', threadId: 'owner-2' });

  // Warm current index serves synchronous lookups without another IPC call.
  expect(store.currentPlanReference('plan-1111')).toMatchObject({
    id: 'plan-1111',
    threadId: 'owner-1',
  });
  await expect(store.resolvePlanReference('plan-1111')).resolves.toMatchObject({
    id: 'plan-1111',
  });
  expect(indexRequests).toHaveLength(1);

  // Artifact changes while unwatched mark the index stale without starting background fetches.
  changed('owner-3');
  expect(indexRequests).toHaveLength(1);
  expect(store.currentPlanReference('plan-1111')).toBeUndefined();

  // Next lookup refreshes once on demand and finds the newly created plan.
  const fresh = store.resolvePlanReference('new-3333');
  expect(indexRequests).toHaveLength(2);
  indexRequests[1].resolve({
    plans: [plan(1, 'plan-1111', 'owner-1'), plan(1, 'new-3333', 'owner-3')],
    threads: [],
    warps: [],
  });
  await expect(fresh).resolves.toMatchObject({ id: 'new-3333', threadId: 'owner-3' });

  // A failed refresh rejects for the caller and is retried on the next lookup.
  changed('owner-4');
  const failed = store.resolvePlanReference('later-4444');
  expect(indexRequests).toHaveLength(3);
  indexRequests[2].reject(new Error('temporary outage'));
  await expect(failed).rejects.toThrow('temporary outage');

  const retried = store.resolvePlanReference('later-4444');
  expect(indexRequests).toHaveLength(4);
  indexRequests[3].resolve({
    plans: [plan(1, 'later-4444', 'owner-4')],
    threads: [],
    warps: [],
  });
  await expect(retried).resolves.toMatchObject({ id: 'later-4444', threadId: 'owner-4' });
});

it('waits for an in-flight warm-but-stale refresh instead of reading the superseded index', async () => {
  const initial = store.resolvePlanReference('plan-1111');
  indexRequests[0].resolve({
    plans: [plan(1, 'plan-1111', 'owner-1')],
    threads: [],
    warps: [],
  });
  await expect(initial).resolves.toMatchObject({ id: 'plan-1111', threadId: 'owner-1' });

  // Invalidate the warm index and start resolving a newly created plan.
  changed('owner-2');
  const first = store.resolvePlanReference('plan-2222');
  expect(indexRequests).toHaveLength(2);
  // While the replacement fetch is in flight, synchronous lookup does not trust the old index.
  expect(store.currentPlanReference('plan-1111')).toBeUndefined();

  // A second concurrent lookup for the new plan shares the in-flight refresh rather than returning undefined.
  const second = store.resolvePlanReference('plan-2222');
  expect(indexRequests).toHaveLength(2);

  indexRequests[1].resolve({
    plans: [plan(1, 'plan-1111', 'owner-1'), plan(1, 'plan-2222', 'owner-2')],
    threads: [],
    warps: [],
  });
  await expect(first).resolves.toMatchObject({ id: 'plan-2222', threadId: 'owner-2' });
  await expect(second).resolves.toMatchObject({ id: 'plan-2222', threadId: 'owner-2' });
});

it('refreshes once more when an artifact changes mid-flight during an unwatched lookup', async () => {
  const first = store.resolvePlanReference('plan-a');
  expect(indexRequests).toHaveLength(1);
  // A second plan lands while the first fetch is in flight, and another lookup asks for it.
  changed('owner-b', 1, 'plan-b');
  const second = store.resolvePlanReference('plan-b');
  expect(indexRequests).toHaveLength(1);

  indexRequests[0].resolve({
    plans: [plan(1, 'plan-a', 'owner-a')],
    threads: [],
    warps: [],
  });
  await expect(first).resolves.toMatchObject({ id: 'plan-a', threadId: 'owner-a' });
  await vi.waitFor(() => expect(indexRequests).toHaveLength(2));

  indexRequests[1].resolve({
    plans: [plan(1, 'plan-a', 'owner-a'), plan(1, 'plan-b', 'owner-b')],
    threads: [],
    warps: [],
  });
  await expect(second).resolves.toMatchObject({ id: 'plan-b', threadId: 'owner-b' });
});

it('resolves from the first completed watched fetch even while unrelated artifacts keep changing', async () => {
  await act(async () => root.render(<IndexProbe />));
  expect(indexRequests).toHaveLength(1);

  // Unrelated artifact churn lands during the watched fetch.
  changed('noisy-thread', 1, 'unrelated-1');
  const lookup = store.resolvePlanReference('target-1111');
  expect(indexRequests).toHaveLength(1);

  // First response contains the target, while the watcher immediately starts a follow-up refresh
  // and unrelated churn continues during every refresh.
  await act(async () => {
    indexRequests[0].resolve({
      plans: [plan(1, 'target-1111', 'owner-1'), plan(1, 'unrelated-1', 'noisy-thread')],
      threads: [],
      warps: [],
    });
  });
  expect(indexRequests).toHaveLength(2);
  changed('noisy-thread', 1, 'unrelated-2');

  // Target lookup completes from fetch #1 without waiting for the watcher's second fetch.
  await expect(lookup).resolves.toMatchObject({ id: 'target-1111', threadId: 'owner-1' });

  // Clean up background watcher refreshes.
  await act(async () => {
    indexRequests[1].resolve({
      plans: [plan(1, 'target-1111', 'owner-1'), plan(1, 'unrelated-2', 'noisy-thread')],
      threads: [],
      warps: [],
    });
  });
  await vi.waitFor(() => expect(indexRequests).toHaveLength(3));
  await act(async () => {
    indexRequests[2].resolve({
      plans: [plan(1, 'target-1111', 'owner-1'), plan(1, 'unrelated-2', 'noisy-thread')],
      threads: [],
      warps: [],
    });
  });
});

it('revalidates a matching stale snapshot when the target is trashed, transferred, or becomes ambiguous mid-flight', async () => {
  // 1. Trashed mid-flight: stale untrashed match must not be returned.
  const trashedLookup = store.resolvePlanReference('target-trash');
  expect(indexRequests).toHaveLength(1);
  changed('owner-1', 1, 'target-trash');
  indexRequests[0].resolve({
    plans: [plan(1, 'target-trash', 'owner-1')],
    threads: [],
    warps: [],
  });
  await vi.waitFor(() => expect(indexRequests).toHaveLength(2));
  indexRequests[1].resolve({
    plans: [{ ...plan(2, 'target-trash', 'owner-1'), trashed: true }],
    threads: [],
    warps: [],
  });
  await expect(trashedLookup).resolves.toBeUndefined();

  // 2. Ownership transferred mid-flight: must return the new owner, not the superseded one.
  changed('owner-1', 1, 'target-move');
  const moveLookup = store.resolvePlanReference('target-move');
  expect(indexRequests).toHaveLength(3);
  changed('owner-2', 1, 'target-move');
  indexRequests[2].resolve({
    plans: [plan(1, 'target-move', 'owner-1')],
    threads: [],
    warps: [],
  });
  await vi.waitFor(() => expect(indexRequests).toHaveLength(4));
  indexRequests[3].resolve({
    plans: [plan(2, 'target-move', 'owner-2')],
    threads: [],
    warps: [],
  });
  await expect(moveLookup).resolves.toMatchObject({ id: 'target-move', threadId: 'owner-2' });

  // 3. Prefix becomes ambiguous mid-flight: must return undefined instead of the first twin.
  changed('owner-a', 1, 'c0ffee00-0000-4000-8000-000000000001');
  const prefixLookup = store.resolvePlanReference('c0ffee00');
  expect(indexRequests).toHaveLength(5);
  changed('owner-b', 1, 'c0ffee00-0000-4000-8000-000000000002');
  indexRequests[4].resolve({
    plans: [plan(1, 'c0ffee00-0000-4000-8000-000000000001', 'owner-a')],
    threads: [],
    warps: [],
  });
  await vi.waitFor(() => expect(indexRequests).toHaveLength(6));
  indexRequests[5].resolve({
    plans: [
      plan(1, 'c0ffee00-0000-4000-8000-000000000001', 'owner-a'),
      plan(1, 'c0ffee00-0000-4000-8000-000000000002', 'owner-b'),
    ],
    threads: [],
    warps: [],
  });
  await expect(prefixLookup).resolves.toBeUndefined();
});

it('revalidates key-less peer changes for the owner or prefix without starving unrelated full-ID lookups', async () => {
  // Unrelated peer thread churn does not block an exact full-ID match owned by another thread.
  const exactLookup = store.resolvePlanReference('exact-1111');
  expect(indexRequests).toHaveLength(1);
  rows.rowsStore.peer({ threadId: 'noisy-peer', changed: true });
  indexRequests[0].resolve({
    plans: [plan(1, 'exact-1111', 'local-owner')],
    threads: [],
    warps: [],
  });
  await expect(exactLookup).resolves.toMatchObject({ id: 'exact-1111', threadId: 'local-owner' });
  expect(indexRequests).toHaveLength(1);

  // Key-less peer change on the matched owner thread forces revalidation.
  const ownerLookup = store.resolvePlanReference('peer-plan-1');
  expect(indexRequests).toHaveLength(2);
  rows.rowsStore.peer({ threadId: 'peer-owner', changed: true });
  indexRequests[1].resolve({
    plans: [plan(1, 'peer-plan-1', 'peer-owner')],
    threads: [],
    warps: [],
  });
  await vi.waitFor(() => expect(indexRequests).toHaveLength(3));
  indexRequests[2].resolve({
    plans: [{ ...plan(2, 'peer-plan-1', 'peer-owner'), trashed: true }],
    threads: [],
    warps: [],
  });
  await expect(ownerLookup).resolves.toBeUndefined();
});

it('revalidates prefix lookups once under key-less peer updates and fails closed when the final fetch is still invalidated', async () => {
  // 1. A key-less peer event that introduces a colliding twin mid-flight is caught on revalidation.
  const ambiguous = store.resolvePlanReference('feed1234');
  expect(indexRequests).toHaveLength(1);
  rows.rowsStore.peer({ threadId: 'peer-b', changed: true });
  indexRequests[0].resolve({
    plans: [plan(1, 'feed1234-0000-4000-8000-000000000001', 'local-owner')],
    threads: [],
    warps: [],
  });
  await vi.waitFor(() => expect(indexRequests).toHaveLength(2));
  indexRequests[1].resolve({
    plans: [
      plan(1, 'feed1234-0000-4000-8000-000000000001', 'local-owner'),
      plan(1, 'feed1234-0000-4000-8000-000000000002', 'peer-b'),
    ],
    threads: [],
    warps: [],
  });
  await expect(ambiguous).resolves.toBeUndefined();

  // 2. A single peer burst during fetch #1 followed by a clean revalidation succeeds.
  rows.rowsStore.peer({ threadId: 'noisy-peer', changed: true });
  const recovered = store.resolvePlanReference('cafe1234');
  expect(indexRequests).toHaveLength(3);
  rows.rowsStore.peer({ threadId: 'noisy-peer', changed: true });
  indexRequests[2].resolve({
    plans: [plan(1, 'cafe1234-0000-4000-8000-000000000001', 'local-owner')],
    threads: [],
    warps: [],
  });
  await vi.waitFor(() => expect(indexRequests).toHaveLength(4));
  indexRequests[3].resolve({
    plans: [plan(1, 'cafe1234-0000-4000-8000-000000000001', 'local-owner')],
    threads: [],
    warps: [],
  });
  await expect(recovered).resolves.toMatchObject({
    id: 'cafe1234-0000-4000-8000-000000000001',
    threadId: 'local-owner',
  });

  // 3. Recurring key-less peer activity that still invalidates the final revalidation fetch
  //    terminates cleanly without returning an unverified/potentially collided match.
  rows.rowsStore.peer({ threadId: 'noisy-peer', changed: true });
  const unresolvedPeer = store.resolvePlanReference('beef5678');
  expect(indexRequests).toHaveLength(5);
  rows.rowsStore.peer({ threadId: 'noisy-peer', changed: true });
  indexRequests[4].resolve({
    plans: [plan(1, 'beef5678-0000-4000-8000-000000000001', 'local-owner')],
    threads: [],
    warps: [],
  });
  await vi.waitFor(() => expect(indexRequests).toHaveLength(6));
  // Another key-less peer notification lands during the final permitted fetch too.
  rows.rowsStore.peer({ threadId: 'noisy-peer', changed: true });
  indexRequests[5].resolve({
    plans: [plan(1, 'beef5678-0000-4000-8000-000000000001', 'local-owner')],
    threads: [],
    warps: [],
  });
  await expect(unresolvedPeer).resolves.toBeUndefined();
  expect(indexRequests).toHaveLength(6);

  // 4. Direct target invalidations on every fetch up to the retry cap fail closed too
  //    (never return a stale trashed or transferred snapshot from the final fetch).
  changed('owner-1', 1, 'churn-target');
  const unresolvedDirect = store.resolvePlanReference('churn-target');
  for (let i = 6; i < 10; i++) {
    await vi.waitFor(() => expect(indexRequests).toHaveLength(i + 1));
    changed('owner-next', 1, 'churn-target');
    indexRequests[i].resolve({
      plans: [plan(i, 'churn-target', 'stale-owner')],
      threads: [],
      warps: [],
    });
  }
  await expect(unresolvedDirect).resolves.toBeUndefined();
  expect(indexRequests).toHaveLength(10);
});

it('stops revalidation immediately when the caller cancels before the in-flight fetch settles', async () => {
  let cancelled = false;
  const lookup = store.resolvePlanReference('cancel-1', () => cancelled);
  expect(indexRequests).toHaveLength(1);
  // Target changes mid-flight, which would normally trigger a second fetch.
  changed('owner-1', 1, 'cancel-1');
  cancelled = true;
  indexRequests[0].resolve({
    plans: [plan(1, 'cancel-1', 'owner-1')],
    threads: [],
    warps: [],
  });
  await expect(lookup).resolves.toBeUndefined();
  expect(indexRequests).toHaveLength(1);
});

it('bounds background prefetch concurrency, yields to explicit user loads, and deduplicates in-flight requests', async () => {
  // Queue 4 cold briefs: only 2 start concurrently (bounded concurrency).
  store.prefetchBriefs([
    { id: 'b1', revision: 1, threadId: 't1' },
    { id: 'b2', revision: 1, threadId: 't2' },
    { id: 'b3', revision: 1, threadId: 't3' },
    { id: 'b4', revision: 1, threadId: 't4' },
  ]);
  expect(planRequests.map((req) => req.id)).toEqual(['b1', 'b2']);

  // Mounting a user view for already-in-flight b1 reuses the in-flight request (no duplicate IPC)
  // and pauses starting b3/b4 until user-priority load settles.
  await act(async () => root.render(<PlanProbe id="b1" />));
  expect(planRequests.map((req) => req.id)).toEqual(['b1', 'b2']);

  // b2 finishes while user is still waiting on b1: b3 must NOT start yet (yields to b1).
  await act(async () => planRequests[1].resolve({ ...plan(1, 'b2', 't2'), kind: 'brief' }));
  expect(planRequests.map((req) => req.id)).toEqual(['b1', 'b2']);

  // Once user-selected b1 resolves, b1 paints and remaining prefetches (b3, b4) drain up to 2.
  await act(async () => planRequests[0].resolve({ ...plan(1, 'b1', 't1'), kind: 'brief' }));
  expect(output().textContent).toBe('1');
  expect(planRequests.map((req) => req.id)).toEqual(['b1', 'b2', 'b3', 'b4']);
});

it('triggers background refresh without clearing cached content when a newer revision appears in the index', async () => {
  function CombinedProbe() {
    const { index: idx } = store.usePlanIndex(true, noThreads, noWarps);
    const open = store.usePlans(['b-rev']);
    const entry = open.plan('b-rev');
    return (
      <>
        <output data-index-rev={idx?.plans[0]?.revision}>{entry.plan?.revision ?? 'empty'}</output>
      </>
    );
  }

  await act(async () => root.render(<CombinedProbe />));
  await act(async () => {
    indexRequests[0].resolve({
      plans: [{ ...plan(1, 'b-rev', 'owner'), kind: 'brief' }],
      threads: [],
      warps: [],
    });
    planRequests[0].resolve({ ...plan(1, 'b-rev', 'owner'), kind: 'brief' });
  });
  expect(output().textContent).toBe('1');

  // Index refreshes with revision 2 for b-rev (e.g. from a linked peer where no local row event fired).
  await act(async () => listeners.get('river-pilot-resync')!({ payload: null }));
  await act(async () => {
    indexRequests[1].resolve({
      plans: [{ ...plan(2, 'b-rev', 'owner'), kind: 'brief' }],
      threads: [],
      warps: [],
    });
  });
  // Cached revision 1 stays rendered while revision 2 fetch is in flight.
  expect(output().textContent).toBe('1');
  expect(planRequests.length).toBeGreaterThanOrEqual(2);
  await act(async () =>
    planRequests[planRequests.length - 1].resolve({ ...plan(2, 'b-rev', 'owner'), kind: 'brief' }),
  );
  expect(output().textContent).toBe('2');
});

it('falls back to legacy plans index when a background prefetch hits Unknown operation before the brief opens', async () => {
  store.prefetchBriefs([{ id: 'legacy-brief', revision: 1, threadId: 'owner' }]);
  expect(planRequests.map((req) => req.id)).toEqual(['legacy-brief']);
  await act(async () => planRequests[0].reject(new Error('Unknown River Pilot operation: plan')));
  expect(indexRequests).toHaveLength(0);

  // Opening the brief later must still run the legacy `plans` fallback instead of hanging.
  await act(async () => root.render(<PlanProbe id="legacy-brief" />));
  expect(indexRequests).toHaveLength(1);
  await act(async () =>
    indexRequests[0].resolve({
      plans: [{ ...plan(1, 'legacy-brief', 'owner'), kind: 'brief' }],
      threads: [],
      warps: [],
    }),
  );
  expect(output().textContent).toBe('1');
  expect(alert()).toBeNull();
});

it('reconciles mutable unread/archived flags from the current index when hydrating a cached brief at the same revision', async () => {
  // Seed localStorage cache with revision 1 archived=true, unread=false.
  await act(async () => root.render(<PlanProbe id="flagged-brief" />));
  await act(async () =>
    planRequests[0].resolve({
      ...plan(1, 'flagged-brief', 'owner'),
      kind: 'brief',
      archived: true,
      unread: false,
    }),
  );
  await act(async () => root.render(null));

  // Simulate a fresh window reload where another host unarchived and marked it unread at revision 1.
  vi.resetModules();
  listeners.clear();
  store = await import('../src/planStore');
  rows = await import('../src/rows');

  function FlaggedProbe({ openBrief }: { openBrief: boolean }) {
    store.usePlanIndex(true, noThreads, noWarps);
    const open = store.usePlans(openBrief ? ['flagged-brief'] : []);
    const item = openBrief ? open.plan('flagged-brief').plan : undefined;
    return (
      <output data-archived={String(item?.archived)} data-unread={String(item?.unread)}>
        {item?.revision ?? ''}
      </output>
    );
  }

  await act(async () => root.render(<FlaggedProbe openBrief={false} />));
  await act(async () =>
    indexRequests[0].resolve({
      plans: [
        {
          ...plan(1, 'flagged-brief', 'owner'),
          kind: 'brief',
          archived: false,
          unread: true,
        },
      ],
      threads: [],
      warps: [],
    }),
  );

  // Hydrate via prefetchBriefs without an IPC call, then open: flags must match the current index.
  const callsBeforeHydrate = planRequests.length;
  store.prefetchBriefs([{ id: 'flagged-brief', revision: 1, threadId: 'owner' }]);
  expect(planRequests).toHaveLength(callsBeforeHydrate);

  await act(async () => root.render(<FlaggedProbe openBrief />));
  expect(output().textContent).toBe('1');
  expect(output().dataset.archived).toBe('false');
  expect(output().dataset.unread).toBe('true');
});

it('persists a prefetched brief to localStorage when the user opens it so it survives reload', async () => {
  // Prefetch completes in the background without writing to localStorage yet.
  store.prefetchBriefs([{ id: 'prefetched-brief', revision: 2, threadId: 'owner' }]);
  expect(planRequests.map((req) => req.id)).toEqual(['prefetched-brief']);
  await act(async () =>
    planRequests[0].resolve({
      ...plan(2, 'prefetched-brief', 'owner'),
      kind: 'brief',
      unread: false,
      archived: false,
    }),
  );

  // User opens the prefetched brief: renders at once with no extra IPC and persists to localStorage.
  const callsBeforeOpen = planRequests.length;
  await act(async () => root.render(<PlanProbe id="prefetched-brief" />));
  expect(output().textContent).toBe('2');
  expect(planRequests).toHaveLength(callsBeforeOpen);

  // Reloading the app renders the previously opened prefetched brief from localStorage immediately.
  vi.resetModules();
  listeners.clear();
  store = await import('../src/planStore');
  rows = await import('../src/rows');
  await act(async () => root.render(<PlanProbe key="reloaded" id="prefetched-brief" />));
  expect(output().textContent).toBe('2');
});

it('protects retained open tabs from LRU memory eviction when adding a 65th uncached tab', async () => {
  function MultiTabProbe({ ids }: { ids: readonly string[] }) {
    const open = store.usePlans(ids);
    return <output>{open.plan('keep-open').plan?.title ?? 'missing'}</output>;
  }

  // Open `keep-open` first so it is the oldest entry in the in-memory Map.
  await act(async () => root.render(<MultiTabProbe ids={['keep-open']} />));
  await act(async () => planRequests[0].resolve(plan(1, 'keep-open', 'owner')));
  expect(output().textContent).toBe('Plan revision 1');

  // Fill the in-memory cache to capacity (64 total entries) via background prefetches,
  // and clear localStorage so eviction would lose the loaded body if it happened.
  for (let i = 1; i <= 63; i += 2) {
    const batch = [{ id: `fill-${i}`, revision: 1, threadId: 'owner' }];
    if (i + 1 <= 63) batch.push({ id: `fill-${i + 1}`, revision: 1, threadId: 'owner' });
    const start = planRequests.length;
    store.prefetchBriefs(batch);
    await act(async () => {
      for (let j = start; j < planRequests.length; j++) {
        planRequests[j].resolve(plan(1, planRequests[j].id, 'owner'));
      }
    });
  }
  localStorage.clear();

  // Adding a 65th uncached tab while `keep-open` stays open must NOT evict `keep-open`.
  await act(async () => root.render(<MultiTabProbe ids={['keep-open', 'extra-65']} />));
  expect(output().textContent).toBe('Plan revision 1');
});

it('keeps watcher counts balanced across duplicate tab IDs ([A] -> [A, A] -> [] -> [A])', async () => {
  function DupProbe({ ids }: { ids: readonly string[] }) {
    const open = store.usePlans(ids);
    return <output>{open.plan('dup-brief').plan?.revision ?? 'empty'}</output>;
  }

  await act(async () => root.render(<DupProbe ids={['dup-brief']} />));
  await act(async () =>
    planRequests[0].resolve({ ...plan(1, 'dup-brief', 'owner'), kind: 'brief' }),
  );
  expect(output().textContent).toBe('1');

  // Same brief open in both inline and standalone tabs, then both closed, then reopened after an update.
  await act(async () => root.render(<DupProbe ids={['dup-brief', 'dup-brief']} />));
  await act(async () => root.render(<DupProbe ids={[]} />));
  await act(async () => changed('owner', 1, 'dup-brief'));
  await act(async () => root.render(<DupProbe ids={['dup-brief']} />));

  // Reopening must trigger a refresh (proving watcher count is 1, never <= 0).
  expect(planRequests).toHaveLength(2);
  await act(async () =>
    planRequests[1].resolve({ ...plan(2, 'dup-brief', 'owner'), kind: 'brief' }),
  );
  expect(output().textContent).toBe('2');
});
