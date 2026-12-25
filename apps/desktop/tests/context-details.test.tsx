// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { SETTLE_MS, rowsStore } from '../src/rows';
import {
  DETAILS_CACHE_LIMIT,
  DETAILS_FLOOR_MS,
  refreshDetailsNow,
  resetWarmDetailsForTest,
  useDetails,
} from '../src/ThreadHeader';
import type { RuntimeEvent, ThreadDetails } from '../src/types';

const pending = vi.hoisted(() => ({
  requests: [] as ((details: ThreadDetails) => void)[],
  listeners: new Map<string, (event: { payload: unknown }) => void>(),
}));
vi.mock('../src/api', () => ({
  workflow: () => new Promise<ThreadDetails>((resolve) => pending.requests.push(resolve)),
}));
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (name: string, listener: (event: { payload: unknown }) => void) => {
    pending.listeners.set(name, listener);
    return () => pending.listeners.delete(name);
  },
}));

it('keeps live compaction counts through stale refreshes and accepts fresh snapshots', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.useFakeTimers();
  const container = document.createElement('div');
  const root = createRoot(container);
  function Probe() {
    const { details } = useDetails('thread');
    return <span>{details?.stats.compactions}</span>;
  }
  const details = (compactions: number) => ({ stats: { compactions } }) as ThreadDetails;
  let seq = 0;
  const emit = async (payload: RuntimeEvent) => {
    seq += 1;
    await act(async () =>
      rowsStore.apply({
        entries: [
          {
            tbl: 'events',
            key: String(seq),
            thread: payload.threadId,
            seq,
            row: { body: payload },
          },
        ],
        through: seq,
      }),
    );
  };
  const settle = () =>
    act(async () => {
      seq += 1;
      rowsStore.apply({
        entries: [{ tbl: 'prs', key: `pr-${seq}`, thread: 'thread', seq, row: { body: {} } }],
        through: seq,
      });
      await vi.advanceTimersByTimeAsync(SETTLE_MS + DETAILS_FLOOR_MS);
    });
  try {
    await act(async () => root.render(<Probe />));
    await emit({ threadId: 'thread', kind: 'compaction', compactions: 41 });
    await act(async () => pending.requests.shift()!(details(40)));
    expect(container.textContent).toBe('41');
    await settle();
    await emit({ threadId: 'thread', kind: 'compaction', compactions: 42 });
    expect(container.textContent).toBe('42');
    await act(async () => pending.requests.shift()!(details(41)));
    expect(container.textContent).toBe('42');
    await emit({ threadId: 'other', kind: 'compaction', compactions: 100 });
    expect(container.textContent).toBe('42');
    await settle();
    await act(async () => pending.requests.shift()!(details(43)));
    await emit({ threadId: 'thread', kind: 'compaction', compactions: 43 });
    expect(container.textContent).toBe('43');
    await settle();
    await act(async () => pending.requests.shift()!(details(43)));
    expect(pending.requests).toHaveLength(0);
  } finally {
    await act(async () => root.unmount());
    vi.unstubAllGlobals();
    vi.useRealTimers();
  }
});

let row = 1000;
const event = (payload: RuntimeEvent) =>
  act(async () => {
    row += 1;
    rowsStore.apply({
      entries: [
        {
          tbl: 'events',
          key: String(row),
          thread: payload.threadId,
          seq: row,
          row: { body: payload },
        },
      ],
      through: row,
    });
  });

it('keeps a provider count that arrives before the first details load', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const container = document.createElement('div');
  const root = createRoot(container);
  function Probe() {
    const { details } = useDetails('early');
    return <span>{details?.stats.usage?.used ?? 'none'}</span>;
  }
  try {
    await act(async () => root.render(<Probe />));
    await event({ threadId: 'early', kind: 'usage', used: 27200, window: 272000 });
    await act(async () =>
      pending.requests.shift()!({ stats: { usage: null, context: null } } as ThreadDetails),
    );
    expect(container.textContent).toBe('27200');
  } finally {
    await act(async () => root.unmount());
    vi.unstubAllGlobals();
  }
});

it('replays only the events that arrived after the accepted first details request', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.useFakeTimers();
  const container = document.createElement('div');
  const root = createRoot(container);
  function Probe() {
    const { details } = useDetails('resynced');
    return (
      <span>
        {details?.stats.compactions}:{details?.stats.usage?.used ?? 'none'}
      </span>
    );
  }
  try {
    await act(async () => root.render(<Probe />));
    await event({ threadId: 'resynced', kind: 'compaction', compactions: 41 });
    await act(async () => {
      rowsStore.invalidate();
      await vi.advanceTimersByTimeAsync(SETTLE_MS + DETAILS_FLOOR_MS);
    });
    await act(async () =>
      pending.requests.shift()!({ stats: { compactions: 40 } } as ThreadDetails),
    );
    await act(async () => vi.advanceTimersByTimeAsync(SETTLE_MS + DETAILS_FLOOR_MS));
    await act(async () =>
      pending.requests.shift()!({
        stats: { compactions: 42, usage: { used: 1000, window: 272000 }, context: null },
      } as unknown as ThreadDetails),
    );
    expect(container.textContent).toBe('42:1000');
    expect(pending.requests).toHaveLength(0);
  } finally {
    await act(async () => root.unmount());
    vi.unstubAllGlobals();
    vi.useRealTimers();
  }
});

it('marks a reply from the hub replica as owner offline and refetches when hosts change until the owner answers', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const container = document.createElement('div');
  const root = createRoot(container);
  function Probe() {
    const { details } = useDetails('peer-thread');
    return (
      <span>{details?.ownerOffline ? 'owner offline' : details?.stats.skillsRead.join(',')}</span>
    );
  }
  const details = (skillsRead: string[], ownerOffline?: boolean) =>
    ({ thread: { host: 'vm' }, stats: { skillsRead }, ownerOffline }) as ThreadDetails;
  const hosts = (state: 'reconnecting' | 'connected', rttMs: number) =>
    act(async () =>
      pending.listeners.get('river-pilot-hosts')!({
        payload: {
          hosts: [
            { id: 'vm', state },
            { id: 'other', state: 'connected', rttMs },
          ],
        },
      }),
    );
  vi.useFakeTimers();
  let seq = 2_000_000;
  const prsChanged = () =>
    act(async () => {
      seq += 1;
      rowsStore.apply({
        entries: [
          { tbl: 'prs', key: `peer-pr-${seq}`, thread: 'peer-thread', seq, row: { body: {} } },
        ],
        through: seq,
      });
      await vi.advanceTimersByTimeAsync(SETTLE_MS + DETAILS_FLOOR_MS);
    });
  try {
    await act(async () => root.render(<Probe />));
    await act(async () => pending.requests.shift()!(details(['release'])));
    expect(container.textContent).toBe('release');
    await hosts('connected', 12);
    expect(pending.requests).toHaveLength(0);
    await prsChanged();
    await act(async () => pending.requests.shift()!(details([], true)));
    expect(container.textContent).toBe('owner offline');
    await hosts('reconnecting', 12);
    await hosts('reconnecting', 16);
    expect(pending.requests).toHaveLength(0);
    await hosts('connected', 16);
    await act(async () => pending.requests.shift()!(details(['release', 'ship'])));
    expect(container.textContent).toBe('release,ship');
  } finally {
    await act(async () => root.unmount());
    vi.useRealTimers();
    vi.unstubAllGlobals();
  }
});

it('keeps live usage that arrives between asking for details and the reply', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const container = document.createElement('div');
  const root = createRoot(container);
  function Probe() {
    const { details } = useDetails('thread');
    return <span>{details?.stats.usage?.used ?? 'none'}</span>;
  }
  try {
    await act(async () => root.render(<Probe />));
    expect(pending.requests).toHaveLength(1);
    await act(async () =>
      rowsStore.apply({
        entries: [
          {
            tbl: 'events',
            key: 'usage-between',
            thread: 'thread',
            seq: 3_000_001,
            row: {
              body: {
                threadId: 'thread',
                kind: 'usage',
                used: 27200,
                estimated: false,
                window: 272000,
                trigger: 197600,
              },
            },
          },
        ],
        through: 3_000_001,
      }),
    );
    await act(async () => pending.requests.shift()!({ stats: {} } as ThreadDetails));
    expect(container.textContent).toBe('27200');
  } finally {
    await act(async () => root.unmount());
    vi.unstubAllGlobals();
  }
});

it('never supersedes a details reply slower than the refetch floor while rows keep changing', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.useFakeTimers();
  const container = document.createElement('div');
  const root = createRoot(container);
  function Probe() {
    const { details } = useDetails('slow');
    return <span>{details?.stats.compactions ?? 'none'}</span>;
  }
  let seq = 5000;
  const touch = () =>
    act(async () => {
      seq += 1;
      rowsStore.apply({
        entries: [{ tbl: 'prs', key: `slow-${seq}`, thread: 'slow', seq, row: { body: {} } }],
        through: seq,
      });
      await vi.advanceTimersByTimeAsync(SETTLE_MS);
    });
  try {
    await act(async () => root.render(<Probe />));
    await act(async () =>
      pending.requests.shift()!({ stats: { compactions: 1 } } as ThreadDetails),
    );
    await act(async () => vi.advanceTimersByTimeAsync(DETAILS_FLOOR_MS));
    await touch();
    await act(async () => vi.advanceTimersByTimeAsync(1));
    expect(pending.requests).toHaveLength(1);
    for (let second = 0; second < 15; second++) {
      await touch();
      await act(async () => vi.advanceTimersByTimeAsync(1_000));
    }
    expect(pending.requests).toHaveLength(1);
    await act(async () =>
      pending.requests.shift()!({ stats: { compactions: 2 } } as ThreadDetails),
    );
    expect(container.textContent).toBe('2');
  } finally {
    pending.requests.length = 0;
    await act(async () => root.unmount());
    vi.unstubAllGlobals();
    vi.useRealTimers();
  }
});

it("refetches at once, past the floor, when the user's own action changed the details", async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.useFakeTimers();
  const container = document.createElement('div');
  const root = createRoot(container);
  function Probe() {
    const { details } = useDetails('acted');
    return <span>{details?.stats.compactions ?? 'none'}</span>;
  }
  const reply = (compactions: number) =>
    act(async () => pending.requests.shift()!({ stats: { compactions } } as ThreadDetails));
  try {
    await act(async () => root.render(<Probe />));
    await reply(1);
    expect(pending.requests).toHaveLength(0);
    await act(async () => refreshDetailsNow('acted'));
    expect(pending.requests).toHaveLength(1);
    await act(async () => refreshDetailsNow('acted'));
    expect(pending.requests).toHaveLength(1);
    await reply(2);
    expect(pending.requests).toHaveLength(1);
    await reply(3);
    expect(container.textContent).toBe('3');
    await act(async () => refreshDetailsNow('other'));
    expect(pending.requests).toHaveLength(0);
  } finally {
    pending.requests.length = 0;
    await act(async () => root.unmount());
    vi.unstubAllGlobals();
    vi.useRealTimers();
  }
});

it('keeps warmDetails LRU capacity at 64 threads to match transcript retention', () => {
  expect(DETAILS_CACHE_LIMIT).toBe(64);
});

it('caps warmDetails and useDetails cached entries to an LRU of DETAILS_CACHE_LIMIT threads', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  resetWarmDetailsForTest();
  const container = document.createElement('div');
  const root = createRoot(container);
  const snapshots: Array<number | undefined> = [];
  function Probe({ id }: { id: string }) {
    const { details } = useDetails(id);
    snapshots.push(details?.stats.compactions);
    return <span>{details?.stats.compactions ?? 'cold'}</span>;
  }
  const visit = async (id: string, compactions: number) => {
    await act(async () => root.render(<Probe id={id} />));
    await act(async () => pending.requests.shift()!({ stats: { compactions } } as ThreadDetails));
  };
  try {
    // Fill exactly DETAILS_CACHE_LIMIT threads (t-0 .. t-15).
    for (let i = 0; i < DETAILS_CACHE_LIMIT; i++) {
      await visit(`lru-${i}`, i + 1);
    }
    // Revisit lru-0 so it becomes MRU; lru-1 is now the oldest (LRU).
    await visit('lru-0', 100);
    // Visiting one more thread must evict lru-1 while keeping lru-0 and lru-2..15.
    await visit('lru-overflow', 999);

    // Returning to lru-1 starts cold (evicted from both local cached and warmDetails).
    snapshots.length = 0;
    await act(async () => root.render(<Probe id="lru-1" />));
    expect(snapshots[0]).toBeUndefined();
    expect(container.textContent).toBe('cold');
    await act(async () =>
      pending.requests.shift()!({ stats: { compactions: 202 } } as ThreadDetails),
    );

    // Returning to lru-0 renders warm immediately on the first frame (not evicted).
    snapshots.length = 0;
    await act(async () => root.render(<Probe id="lru-0" />));
    expect(snapshots[0]).toBe(100);
    await act(async () =>
      pending.requests.shift()!({ stats: { compactions: 100 } } as ThreadDetails),
    );

    // A freshly mounted consumer also sees warmDetails capped to DETAILS_CACHE_LIMIT
    // (lru-2 was evicted when lru-1 was re-inserted above).
    await act(async () => root.unmount());
    const fresh = createRoot(container);
    try {
      snapshots.length = 0;
      await act(async () => fresh.render(<Probe id="lru-2" />));
      expect(snapshots[0]).toBeUndefined();
      await act(async () =>
        pending.requests.shift()!({ stats: { compactions: 3 } } as ThreadDetails),
      );
    } finally {
      await act(async () => fresh.unmount());
    }
  } finally {
    pending.requests.length = 0;
    resetWarmDetailsForTest();
    vi.unstubAllGlobals();
  }
});

it('deduplicates details RPCs and shares live updates across concurrent consumers of the same thread', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  resetWarmDetailsForTest();
  pending.requests.length = 0;
  const container = document.createElement('div');
  const root = createRoot(container);
  function Consumer({ label }: { label: string }) {
    const { details } = useDetails('shared-thread');
    return <span data-consumer={label}>{details?.stats.usage?.used ?? 'none'}</span>;
  }
  try {
    await act(async () =>
      root.render(
        <>
          <Consumer label="chat" />
          <Consumer label="pane" />
          <Consumer label="status" />
        </>,
      ),
    );
    // Three simultaneous consumers share exactly one details RPC.
    expect(pending.requests).toHaveLength(1);
    await act(async () =>
      pending.requests.shift()!({
        stats: { usage: { used: 1200, window: 200_000 }, context: null },
      } as unknown as ThreadDetails),
    );
    expect(container.querySelector('[data-consumer="chat"]')?.textContent).toBe('1200');
    expect(container.querySelector('[data-consumer="pane"]')?.textContent).toBe('1200');
    expect(container.querySelector('[data-consumer="status"]')?.textContent).toBe('1200');
    // Live usage updates fan out to all consumers without issuing another RPC.
    await event({ threadId: 'shared-thread', kind: 'usage', used: 2400, window: 200_000 });
    expect(container.querySelector('[data-consumer="chat"]')?.textContent).toBe('2400');
    expect(container.querySelector('[data-consumer="pane"]')?.textContent).toBe('2400');
    expect(pending.requests).toHaveLength(0);
  } finally {
    pending.requests.length = 0;
    await act(async () => root.unmount());
    resetWarmDetailsForTest();
    vi.unstubAllGlobals();
  }
});

it('rejects stale replies from an earlier acquisition so A -> B -> A never overwrites fresher details', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  resetWarmDetailsForTest();
  pending.requests.length = 0;
  const container = document.createElement('div');
  const root = createRoot(container);
  function Probe({ id }: { id: string }) {
    const { details } = useDetails(id);
    return <span>{details?.stats.compactions ?? 'none'}</span>;
  }
  try {
    await act(async () => root.render(<Probe id="reacquire-a" />));
    const staleReplyA = pending.requests.shift()!;
    await act(async () => root.render(<Probe id="reacquire-b" />));
    pending.requests.shift()!({ stats: { compactions: 1 } } as ThreadDetails);
    await act(async () => root.render(<Probe id="reacquire-a" />));
    const freshReplyA = pending.requests.shift()!;

    // Newer acquisition resolves first with compactions = 9.
    await act(async () => freshReplyA({ stats: { compactions: 9 } } as ThreadDetails));
    expect(container.textContent).toBe('9');

    // Older acquisition resolves late with compactions = 2 — must be dropped, not written to warmDetails.
    await act(async () => staleReplyA({ stats: { compactions: 2 } } as ThreadDetails));
    expect(container.textContent).toBe('9');

    // A subsequent live event must keep the fresh details (compactions = 9), not the dropped stale reply.
    await event({ threadId: 'reacquire-a', kind: 'usage', used: 500, window: 200_000 });
    expect(container.textContent).toBe('9');
  } finally {
    pending.requests.length = 0;
    await act(async () => root.unmount());
    resetWarmDetailsForTest();
    vi.unstubAllGlobals();
  }
});

it('never evicts an actively subscribed thread from warmDetails when visiting more than DETAILS_CACHE_LIMIT other threads', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  resetWarmDetailsForTest();
  pending.requests.length = 0;
  const container = document.createElement('div');
  const root = createRoot(container);
  function Split({ other }: { other: string }) {
    const pinned = useDetails('pinned-pane');
    const visiting = useDetails(other);
    return (
      <span data-pinned={pinned.details?.stats.usage?.used ?? 'none'}>
        {visiting.details?.stats.compactions ?? 'cold'}
      </span>
    );
  }
  try {
    await act(async () => root.render(<Split other="visit-0" />));
    await act(async () =>
      pending.requests.shift()!({
        stats: { usage: { used: 111, window: 200_000 }, compactions: 1 },
      } as unknown as ThreadDetails),
    );
    await act(async () =>
      pending.requests.shift()!({ stats: { compactions: 10 } } as ThreadDetails),
    );

    // Visit DETAILS_CACHE_LIMIT + 4 distinct threads in the other pane while pinned-pane stays mounted.
    for (let i = 1; i <= DETAILS_CACHE_LIMIT + 4; i++) {
      await act(async () => root.render(<Split other={`visit-${i}`} />));
      await act(async () =>
        pending.requests.shift()!({ stats: { compactions: 10 + i } } as ThreadDetails),
      );
    }

    // Pinned pane still holds its details and still receives live usage events.
    expect(container.querySelector('span')?.getAttribute('data-pinned')).toBe('111');
    await event({ threadId: 'pinned-pane', kind: 'usage', used: 222, window: 200_000 });
    expect(container.querySelector('span')?.getAttribute('data-pinned')).toBe('222');
  } finally {
    pending.requests.length = 0;
    await act(async () => root.unmount());
    resetWarmDetailsForTest();
    vi.unstubAllGlobals();
  }
});
