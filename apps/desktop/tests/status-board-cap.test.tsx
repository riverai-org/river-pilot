// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { ThreadTitles } from '../src/hooks';
import { StatusBoard, forgetStatusActivity, heldStatusRows } from '../src/StatusBoard';
import { rowsStore } from '../src/rows';
import { CAP } from '../src/statusBoardCap';
import type { ActivityCursor, ActivityEvent, StatusActivity, StatusStats } from '../src/types';

// tests/status-board.test.tsx pages to a smaller cap; this file pages one
// case to the cap Live history ships with, so a bug only that value shows is
// still caught. Its setup is that file's, cut to what the case uses.

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));
vi.mock('../src/api', () => ({ workflow: vi.fn() }));
vi.mock('../src/PlanList', () => ({ PlanList: () => null }));
vi.mock('../src/planStore', () => ({
  usePlanIndex: () => ({ index: undefined, error: '', retry: () => {} }),
  usePlans: () => ({ plan: () => ({ error: '', offline: false }), retry: () => {} }),
}));

const stats: StatusStats = {
  threads: { running: 0, waiting: 0, idle: 0, failed: 0 },
  warpsActive: 0,
  prs: { open: 0, green: 0, awaitingApproval: 0 },
  questionsPending: 0,
  workersSpawnedToday: 0,
  prsMergedToday: 0,
};
const event = (index: number, patch: Partial<ActivityEvent> = {}): ActivityEvent => ({
  id: `journal:${-index}`,
  at: new Date(Date.UTC(2026, 9, 20, 12, 0, 0) - index * 1000).toISOString(),
  cursor: {
    at: new Date(Date.UTC(2026, 9, 20, 12, 0, 0) - index * 1000).toISOString(),
    source: 0,
    id: -index,
  },
  kind: 'created',
  actorThread: { id: 'actor', title: 'Actor' },
  recordThreadId: 'record-owner',
  parts: [
    { kind: 'thread', id: 'actor', label: 'Actor', title: 'Actor' },
    { kind: 'text', label: 'created' },
    { kind: 'thread', id: 'record-owner', label: 'Created thread' },
  ],
  sourceText: `Source record ${index}`,
  ...patch,
});
const times = new Map<string, number>();
const timeOf = (at: string) => {
  let time = times.get(at);
  if (time === undefined) times.set(at, (time = Date.parse(at)));
  return time;
};
const placeOrder = (left: ActivityCursor, right: ActivityCursor) =>
  timeOf(left.at) - timeOf(right.at) || left.source - right.source || left.id - right.id;
/** A daemon without per-host places whose `count` rows are held in memory, newest first. */
const olderDaemon = (count: number) => {
  const all = Array.from({ length: count }, (_, index) => event(index));
  const answer = (input: unknown): StatusActivity => {
    const before = (input as { before?: ActivityCursor | null }).before;
    const rest = before ? all.filter((row) => placeOrder(row.cursor, before) < 0) : all;
    const events = rest.slice(0, 100);
    return { events, before: rest.length > 100 ? events.at(-1)!.cursor : null, stats, host: 'mac' };
  };
  return Object.assign(answer, { all });
};
/** A daemon of `count` rows that also gains newer rows above them. */
const growingDaemon = (count: number) => {
  const daemon = olderDaemon(count);
  let made = 0;
  const grow = (rows: number) => {
    const newer = Array.from({ length: rows }, (_, index) =>
      event(-1 - made - index, { id: `new:${made + index}` }),
    );
    made += rows;
    daemon.all.unshift(...newer.toReversed());
  };
  return Object.assign(daemon, { grow });
};

let container: HTMLDivElement;
let root: Root;
const topObservers = new Set<(entries: { isIntersecting: boolean }[]) => void>();

beforeEach(() => {
  forgetStatusActivity();
  topObservers.clear();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'IntersectionObserver',
    class {
      callback: (entries: { isIntersecting: boolean }[]) => void;
      constructor(callback: (entries: { isIntersecting: boolean }[]) => void) {
        this.callback = callback;
      }
      observe() {
        topObservers.add(this.callback);
      }
      disconnect() {
        topObservers.delete(this.callback);
      }
    },
  );
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockImplementation(function (
    this: HTMLElement,
  ) {
    if (this.classList.contains('status-split')) return 840;
    return this.classList.contains('status-history') ? 480 : 0;
  });
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
    this: HTMLElement,
  ) {
    if (this.classList.contains('status-board')) return new DOMRect(0, 0, 400, 900);
    if (this.classList.contains('status-split')) return new DOMRect(0, 60, 400, this.clientHeight);
    if (this.classList.contains('status-resizer')) return new DOMRect(0, 0, 400, 14);
    return new DOMRect();
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const render = () =>
  act(async () =>
    root.render(
      <ThreadTitles.Provider value={{}}>
        <StatusBoard
          needs={[]}
          threads={[]}
          warps={[]}
          openThread={vi.fn()}
          filesOf={() => ({ host: null, openDocument: vi.fn() })}
          openEvent={vi.fn()}
          openWarp={vi.fn()}
          openMilestone={vi.fn()}
          fail={vi.fn()}
        />
      </ThreadTitles.Provider>,
    ),
  );
const rows = () => [...container.querySelectorAll<HTMLElement>('[data-status-id]')];
const history = () => container.querySelector<HTMLDivElement>('.status-history')!;
const scrollTo = (top: number) =>
  act(async () => {
    history().scrollTop = top;
    history().dispatchEvent(new Event('scroll'));
  });
const topVisible = (visible: boolean) =>
  act(async () => {
    for (const observe of topObservers) observe([{ isIntersecting: visible }]);
  });
const settle = async () => {
  for (let round = 0; round < 40; round++) await act(async () => {});
};
const tick = async () => act(async () => vi.advanceTimersByTimeAsync(121));
const extent = () =>
  parseFloat(container.querySelector<HTMLElement>('.status-events')!.style.height);
let seq = 0;
/** A row changed in the daemon's log, which refreshes Live history. */
const changed = () =>
  act(async () => {
    rowsStore.apply({
      entries: [
        {
          tbl: 'journal',
          key: `journal-${++seq}`,
          thread: 'thread',
          seq,
          row: { body: { id: `journal-${seq}`, threadId: 'thread', kind: 'assistant' } },
        },
      ],
      through: seq,
    });
  });

// Reaches the cap as rows arrive below rather than by paging older a page
// at a time, so it trims at the real cap in a fraction of a second.
it('reads back every row a trim at the real cap dropped, though a late row was left first', async () => {
  vi.useFakeTimers();
  const daemon = growingDaemon(100);
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) =>
    (input as { local?: boolean } | undefined)?.local ? new Promise(() => {}) : daemon(input),
  );
  await render();
  daemon.all.splice(50, 0, event(49.5, { id: 'late' }));
  await changed();
  await tick();
  await settle();
  expect(rows().at(-1)!.dataset.statusId).toBe('late');
  daemon.grow(CAP / 2);
  await changed();
  await tick();
  await settle();
  await scrollTo(extent() - 480);
  daemon.grow(CAP / 2 - 1);
  await changed();
  await tick();
  await settle();
  expect(heldStatusRows()).toBe(CAP);
  await scrollTo(0);
  await topVisible(true);
  expect(vi.mocked(workflow).mock.lastCall?.[2]).toMatchObject({
    before: { ...event(0).cursor, id: event(0).cursor.id + 1 },
  });
});
