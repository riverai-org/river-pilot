// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { SETTLE_MS, rowsStore } from '../src/rows';
import { DETAILS_FLOOR_MS, refreshDetailsNow, useDetails } from '../src/ThreadHeader';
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
    ({ stats: { skillsRead }, ownerOffline }) as ThreadDetails;
  const hosts = () => act(async () => pending.listeners.get('river-pilot-hosts')!({ payload: {} }));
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
    await hosts();
    expect(pending.requests).toHaveLength(0);
    await prsChanged();
    await act(async () => pending.requests.shift()!(details([], true)));
    expect(container.textContent).toBe('owner offline');
    await hosts();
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
